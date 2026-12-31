mod actions;
mod app;
mod cli;
mod config;
mod dashboard;
mod diagnose;
mod doctor;
mod flow;
mod mcp;
mod sigpipe;
mod state;
mod term;
#[cfg(test)]
mod test_support;
mod timefmt;
mod ui;

use anyhow::Result;
use crossterm::{
    cursor::{Hide, Show},
    event::{self, Event},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::io::{self, stdout};

use crate::app::App;
use crate::cli::Command;

/// RAII guard restoring raw mode and the alternate screen on exit or panic.
struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    fn new() -> Result<Self> {
        enable_raw_mode()?;
        if let Err(error) = execute!(stdout(), EnterAlternateScreen, Hide) {
            let _ = disable_raw_mode();
            return Err(error.into());
        }
        Ok(Self { active: true })
    }

    fn restore(&mut self) -> Result<()> {
        if self.active {
            self.active = false;
            restore_terminal()?;
        }
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!("Terminal cleanup failed: {error:#}");
        }
    }
}

fn restore_terminal() -> Result<()> {
    let raw = disable_raw_mode();
    let screen = execute!(stdout(), LeaveAlternateScreen, Show);
    raw?;
    screen?;
    Ok(())
}

fn main() {
    // Exit quietly when output is piped into e.g. `head`, like other Unix tools.
    sigpipe::end_quietly();
    if let Err(error) = run() {
        term::error(&format!("{error:#}"));
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // Validate every argument before loading config or touching terminal state.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("Arguments must be valid UTF-8"))
        })
        .collect::<Result<_>>()?;
    let cli = cli::parse(args)?;
    match cli.command {
        Command::Help => {
            println!("flaker {}", env!("CARGO_PKG_VERSION"));
            print!("{}", cli::HELP);
            return Ok(());
        }
        Command::Version => {
            println!("flaker {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Command::Tui => {}
        _ => return cli::run(cli, &config::load_config()),
    }

    let config = config::load_config();
    let ctx = actions::detect_flake_context_with(&config, &cli.overrides)?;
    let mut app = App::new(config, ctx);

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Err(error) = restore_terminal() {
            eprintln!("Terminal cleanup after panic failed: {error:#}");
        }
        default_hook(info);
    }));

    let mut guard = TerminalGuard::new()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let result = event_loop(&mut terminal, &mut app);
    let cleanup = guard.restore();
    result?;
    cleanup
}

fn event_loop(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> Result<()> {
    while !app.should_quit {
        if let Some(job) = app.pending.take() {
            let result = {
                // One suspension for the whole job, so its steps share the terminal.
                let mut suspender = actions::TerminalSuspender::suspend()?;
                let result = app.run_job(&job);
                if let Err(error) = &result {
                    term::error(&format!("{error:#}"));
                    term::wait_enter()?;
                }
                suspender.resume()?;
                result
            };
            terminal.clear()?;
            app.finish(job, result);
            continue;
        }
        terminal.draw(|frame| ui::draw(frame, app))?;
        if let Event::Key(key) = event::read()? {
            app.handle_key(key);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::actions::{FlakeContext, Target};
    use crate::app::{App, Modal, Section};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;

    fn app() -> App {
        let dir = crate::test_support::TempDir::new();
        std::fs::write(
            dir.join("flake.lock"),
            r#"{"version":7,"root":"root","nodes":{"root":{"inputs":{"nixpkgs":"n"}},"n":{"locked":{"type":"github","owner":"NixOS","repo":"nixpkgs","rev":"abcdef0123","lastModified":1796840808}}}}"#,
        )
        .unwrap();
        let ctx = FlakeContext {
            flake_dir: dir.to_path_buf(),
            flake_ref: dir.display().to_string(),
            nixos_hosts: vec!["box".to_string()],
            home_configs: vec!["me@box".to_string()],
            target: Target::nixos("box"),
            is_git: false,
            needs_sudo: false,
            nix_args: Vec::new(),
        };
        let app = App::new(crate::config::Config::default(), ctx);
        // The directory is only read during construction.
        drop(dir);
        app
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// A configuration with two commits; returns the hash of the first.
    fn app_with_history() -> (crate::test_support::TempDir, App, String) {
        let dir = crate::test_support::TempDir::new();
        git(&dir, &["init", "-q", "-b", "main"]);
        for (key, value) in [
            ("user.name", "T"),
            ("user.email", "t@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            git(&dir, &["config", key, value]);
        }
        for title in ["old", "new"] {
            std::fs::write(dir.join("flake.nix"), title).unwrap();
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", title]);
        }
        let old = git(&dir, &["rev-parse", "HEAD~1"]);
        let mut config = crate::config::Config::default();
        config.git.commit = crate::config::Policy::Ask;
        let ctx = FlakeContext {
            flake_dir: dir.to_path_buf(),
            flake_ref: dir.display().to_string(),
            nixos_hosts: vec!["box".to_string()],
            home_configs: Vec::new(),
            target: Target::nixos("box"),
            is_git: true,
            needs_sudo: false,
            nix_args: Vec::new(),
        };
        let app = App::new(config, ctx);
        (dir, app, old)
    }

    fn generation(app: &App, commit: Option<&str>) -> Box<crate::flow::Built> {
        Box::new(crate::flow::Built {
            target: app.ctx.target.clone(),
            path: std::path::PathBuf::from("/nix/store/old"),
            source: crate::flow::Source::Generation {
                number: 41,
                commit: commit.map(str::to_string),
            },
            diff: Err("not compared".to_string()),
            lock_changes: Vec::new(),
            is_default: false,
            brings_back: Vec::new(),
        })
    }

    #[test]
    fn going_back_offers_to_bring_the_configuration_along() {
        use crate::actions::nix::Activation;
        use crate::app::{Job, JobOutput};
        let (dir, mut app, old) = app_with_history();
        let head = git(&dir, &["rev-parse", "HEAD"]);
        let activated =
            |app: &App, commit| Job::Activate(generation(app, commit), Activation::Switch);

        let job = activated(&app, Some(&old));
        app.finish(job, Ok(JobOutput::Done));
        let screen = render(&app, 100, 30);
        assert!(
            screen.contains("Bring the configuration back too?"),
            "{screen}"
        );
        assert!(screen.contains(&format!("{} new", &head[..7])), "{screen}");
        // Declining leaves everything alone.
        press(&mut app, KeyCode::Char('n'));
        assert!(app.pending.is_none() && app.modal.is_none());
        assert_eq!(git(&dir, &["rev-parse", "HEAD"]), head);

        // Accepting makes a commit on top.
        let job = activated(&app, Some(&old));
        app.finish(job, Ok(JobOutput::Done));
        press(&mut app, KeyCode::Char('y'));
        let job = app.pending.take().unwrap();
        let output = app.run_job(&job);
        app.finish(job, output);
        assert_eq!(
            std::fs::read_to_string(dir.join("flake.nix")).unwrap(),
            "old"
        );
        assert_eq!(git(&dir, &["rev-parse", "HEAD~1"]), head);
        assert!(app.modal.is_none(), "there is no remote to push to");

        // Trying a generation until the next reboot says nothing about the files.
        let job = Job::Activate(generation(&app, Some(&head)), Activation::Test);
        app.finish(job, Ok(JobOutput::Done));
        assert!(app.modal.is_none());

        // Uncommitted work is named, not overwritten.
        std::fs::write(dir.join("flake.nix"), "unsaved").unwrap();
        let job = activated(&app, Some(&head));
        app.finish(job, Ok(JobOutput::Done));
        assert!(matches!(app.modal, Some(Modal::Message { .. })));
        assert!(render(&app, 100, 30).contains("flake.nix"));
        press(&mut app, KeyCode::Esc);

        let job = activated(&app, None);
        app.finish(job, Ok(JobOutput::Done));
        assert!(render(&app, 100, 30).contains("No commit describes generation 41"));
    }

    #[test]
    fn a_running_build_is_still_switched_to_when_the_next_boot_would_drop_it() {
        use crate::actions::nix::{Activation, SystemClosureDiff};
        use crate::app::{Job, Review};
        let mut app = app();
        let review = |app: &App, is_default| {
            let mut built = generation(app, None);
            built.source = crate::flow::Source::WorkingTree;
            built.diff = Ok(SystemClosureDiff {
                items: Vec::new(),
                is_identical_closure: true,
                size: None,
            });
            built.is_default = is_default;
            Modal::Review(Review {
                built,
                mode: Some(Activation::Switch),
                scroll: 0,
                filter: tui_input::Input::default(),
                filtering: false,
            })
        };
        app.modal = Some(review(&app, true));
        press(&mut app, KeyCode::Char('s'));
        assert!(app.pending.is_none());
        app.modal = Some(review(&app, false));
        assert!(render(&app, 120, 30).contains("until the next reboot"));
        press(&mut app, KeyCode::Char('s'));
        assert!(matches!(
            app.pending,
            Some(Job::Activate(_, Activation::Switch))
        ));
    }

    #[test]
    fn long_messages_scroll_to_their_last_line() {
        let mut app = app();
        let mut text: Vec<String> = (0..60).map(|n| format!("line {n}")).collect();
        text.push(format!("{} the-end", "word ".repeat(60)));
        app.modal = Some(Modal::Message {
            title: "Build failed".to_string(),
            text: text.join("\n"),
            error: true,
        });
        let first = render(&app, 80, 24);
        assert!(first.contains("line 0") && !first.contains("the-end"));
        press(&mut app, KeyCode::Down);
        assert!(!render(&app, 80, 24).contains("line 0 "));
        press(&mut app, KeyCode::End);
        assert!(render(&app, 80, 24).contains("the-end"));
        // Moving on past the end does not have to be undone key by key.
        for _ in 0..50 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::PageUp);
        assert!(!render(&app, 80, 24).contains("the-end"));
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.modal_scroll, 0);
    }

    #[test]
    fn an_update_continues_when_the_remote_is_unreachable() {
        use crate::app::{Job, Request};
        let (dir, mut app, _) = app_with_history();
        let gone = dir.join("gone");
        git(
            &dir,
            &["remote", "add", "origin", &gone.display().to_string()],
        );
        git(&dir, &["config", "branch.main.remote", "origin"]);
        git(&dir, &["config", "branch.main.merge", "refs/heads/main"]);
        git(&dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let request = Request {
            update: Some(Vec::new()),
            build: false,
            mode: None,
            rev: None,
        };
        assert!(app.run_job(&Job::FetchOnly).is_err());
        let job = Job::Fetch(request);
        let output = app.run_job(&job);
        app.finish(job, output);
        assert!(matches!(app.pending, Some(Job::Run(_))));
    }

    #[test]
    fn home_manager_cannot_be_built_for_the_next_boot() {
        let mut app = app();
        app.ctx.target = Target::home("me@box");
        press(&mut app, KeyCode::Char('b'));
        assert!(app.pending.is_none());
        assert!(app.toast.is_some());
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn render(app: &App, width: u16, height: u16) -> String {
        let mut terminal = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn sections_without_git_hide_changes() {
        let app = app();
        assert_eq!(
            app.sections(),
            [
                Section::Home,
                Section::Updates,
                Section::Software,
                Section::History
            ]
        );
        assert_eq!(app.section, Section::Home);
        let titles: Vec<&str> = app.cards.iter().map(|c| c.title.as_str()).collect();
        assert!(
            titles.iter().any(|t| t.starts_with("nixpkgs is")),
            "{titles:?}"
        );
        assert!(titles.contains(&"Managing nixos:box"), "{titles:?}");
        assert_eq!(app.targets.len(), 2);
        assert_eq!(app.inputs.len(), 1);
    }

    #[test]
    fn navigation_marks_inputs_and_switches_target() {
        let mut app = app();
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.section, Section::Updates);
        press(&mut app, KeyCode::Char(' '));
        assert!(app.marked.contains("nixpkgs"));
        // The last Home card switches between this machine's configurations.
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Char('>'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.ctx.target, Target::home("me@box"));
        press(&mut app, KeyCode::Char('?'));
        assert!(matches!(app.modal, Some(Modal::Help)));
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
        press(&mut app, KeyCode::Char('q'));
        assert!(app.should_quit);
    }

    #[test]
    fn rebuild_keys_queue_a_build_job() {
        let mut app = app();
        press(&mut app, KeyCode::Char('s'));
        assert!(matches!(
            app.pending,
            Some(crate::app::Job::Run(crate::app::Request {
                build: true,
                ..
            }))
        ));
    }

    #[test]
    fn interface_renders_at_small_and_large_sizes() {
        let mut app = app();
        for (width, height) in [(20, 5), (80, 24), (200, 60)] {
            for section in ["1", "2", "3", "4"] {
                press(&mut app, KeyCode::Char(section.chars().next().unwrap()));
                let screen = render(&app, width, height);
                if width >= 80 {
                    assert!(screen.contains("flaker"), "{screen}");
                }
            }
        }
        press(&mut app, KeyCode::Char('?'));
        assert!(render(&app, 80, 24).contains("Keys"));
    }

    #[test]
    fn long_unicode_search_input_stays_visible_and_does_not_panic() {
        let mut app = app();
        press(&mut app, KeyCode::Char('/'));
        for _ in 0..200 {
            press(&mut app, KeyCode::Char('界'));
        }
        let screen = render(&app, 40, 12);
        assert!(screen.contains('界'));
    }

    #[test]
    fn search_prompt_switches_to_options_and_results_render() {
        use crate::actions::search::{Scope, SearchHit};
        let mut app = app();
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        assert!(render(&app, 80, 20).contains("options"));
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.pending,
            Some(crate::app::Job::Search(Scope::Options, _))
        ));
        app.modal = Some(crate::app::Modal::Results {
            query: "fish".to_string(),
            scope: Scope::Options,
            hits: vec![SearchHit {
                attr: "programs.fish.enable".to_string(),
                version: "boolean".to_string(),
                description: "Whether to enable fish.".to_string(),
                tag: "Home Manager".to_string(),
                extra: vec!["default: false".to_string()],
            }],
            notes: vec!["NixOS options: offline".to_string()],
            cursor: 0,
        });
        for (width, height) in [(100, 30), (30, 8), (12, 4)] {
            let screen = render(&app, width, height);
            if width > 50 {
                assert!(screen.contains("programs.fish.enable"));
                assert!(screen.contains("default: false"));
                assert!(screen.contains("offline"));
            }
        }
    }
}
