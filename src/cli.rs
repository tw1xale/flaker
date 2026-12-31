//! Command line interface: every TUI action is also a scriptable subcommand.
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

use crate::actions::lock::InputChange;
use crate::actions::nix::{self, Activation, ClosureDiffItem, DiffKind, Generation};
use crate::actions::search::Scope;
use crate::actions::{FlakeContext, Overrides, TargetKind, git};
use crate::config::{Config, Policy};
use crate::flow::{self, Built, CommitScope, Restore, Source};
use crate::term::{self, Tone, paint};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RebuildArgs {
    /// None builds without activating.
    pub mode: Option<Activation>,
    /// Some(empty) updates every input first.
    pub update: Option<Vec<String>>,
    pub rev: Option<String>,
    pub yes: bool,
    pub commit: Option<bool>,
    pub message: Option<String>,
    pub push: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateArgs {
    pub inputs: Vec<String>,
    pub yes: bool,
    pub commit: Option<bool>,
    pub message: Option<String>,
    pub push: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollbackArgs {
    /// None goes back to what was in use before the current configuration.
    pub generation: Option<u64>,
    /// Bring the configuration's files back too: Some decides without asking.
    pub restore: Option<bool>,
    pub yes: bool,
    pub commit: Option<bool>,
    pub message: Option<String>,
    pub push: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreArgs {
    /// None means the commit the system was built from.
    pub rev: Option<String>,
    pub yes: bool,
    pub commit: Option<bool>,
    pub message: Option<String>,
    pub push: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanArgs {
    pub keep: Option<usize>,
    pub keep_since: Option<String>,
    pub home: Option<bool>,
    pub gcroots: Option<bool>,
    pub optimise: Option<bool>,
    pub dry_run: bool,
    pub yes: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Tui,
    Help,
    Version,
    Rebuild(RebuildArgs),
    Update(UpdateArgs),
    Diff(Vec<String>),
    Generations,
    Rollback(RollbackArgs),
    Restore(RestoreArgs),
    Clean(CleanArgs),
    Search {
        query: String,
        scope: Scope,
        local: bool,
    },
    Hosts,
    Doctor,
    Mcp,
    Git,
    Edit(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    pub overrides: Overrides,
    pub command: Command,
}

pub const HELP: &str = "\
flaker — manage a NixOS flake: build, switch, update, clean, and commit when you want to.

USAGE:
    flaker [OPTIONS]                   Open the interactive interface
    flaker [OPTIONS] <COMMAND> [ARGS]

COMMANDS:
    switch | boot | test               Build, show what changes, then activate
    build                              Build and show what would change
        -u, --update                   Update all inputs first
        -i, --input <NAME>             Update only this input first (repeatable)
        -r, --rev <REV>                Build a commit instead of the working tree
        -y, --yes                      Do not ask (activate, commit, push)
        -m, --message <MSG>            Commit message instead of the suggested one
            --commit | -n, --no-commit Commit without asking / never commit
            --push   |     --no-push   Push without asking / never push
    update [INPUT...]                  Update inputs and show the lock changes
    diff [REV [REV]]                   Package changes: working tree, a commit or two commits
    gens                               List generations with the commits that built them
    rollback [GEN]                     Go back to the generation before the current system, or to
                                       GEN, and offer to bring the configuration back with it
            --restore | --no-restore   Bring the files back without asking / leave them
    restore [REV]                      Bring the configuration's files back to the commit the
                                       system was built from (or REV), as a new commit
    clean                              Delete old generations and collect garbage
        -k, --keep <N>                 Newest generations to keep (default 3)
        -K, --keep-since <AGE>         Also keep generations younger than AGE (e.g. 7d)
            --gcroots / --no-gcroots   Also remove result/.direnv roots in $HOME
            --optimise                 Deduplicate the store afterwards
            --no-home                  Leave Home Manager generations alone
        -n, --dry-run                  Only show what would be removed
    search <QUERY>                     Search packages on search.nixos.org for the flake's channel
        -o, --options                  Search NixOS and Home Manager options instead
            --local                    Search the locked nixpkgs with nix search (offline)
    option <QUERY>                     Search NixOS and Home Manager options (= search -o)
    hosts                              List configurations in the flake
    doctor                             Check the setup: tools, Git, tokens, Home Manager, disk
    mcp                                Serve tools to AI agents over stdio (MCP); never applies
    git                                Open the Git client (lazygit) in the flake
    edit [FILE]                        Open the flake (or a file in it) in your editor

OPTIONS:
    -f, --flake <DIR>                  Configuration directory on this machine, optionally #name
    -H, --host <NAME>                  Configuration name (default: this host)
        --home                         Operate on a Home Manager configuration
        --show-trace, --impure, --offline, -L
                                       Passed to nix builds
    -- <ARGS>                          Pass everything after -- to nix builds
    -h, --help                         Print help
    -V, --version                      Print version

ENVIRONMENT:
    FLAKER_TARGET / FLAKER_DIR / NH_FLAKE select the flake; NO_COLOR disables color.
";

struct Tokens {
    items: std::vec::IntoIter<String>,
}

impl Tokens {
    fn value(&mut self, flag: &str, inline: Option<String>) -> Result<String> {
        match inline {
            Some(value) => Ok(value),
            None => self
                .items
                .next()
                .with_context(|| format!("{flag} needs a value")),
        }
    }
}

fn parse_number<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T> {
    value
        .parse()
        .map_err(|_| anyhow::anyhow!("{flag} expects a number, got '{value}'"))
}

/// The long name of an option that only some commands take; empty for global ones.
fn canonical(flag: &str) -> &'static str {
    match flag {
        "-o" | "--options" => "--options",
        "--local" => "--local",
        "-y" | "--yes" => "--yes",
        "-n" => "-n",
        "--dry-run" => "--dry-run",
        "-k" | "--keep" => "--keep",
        "-K" | "--keep-since" => "--keep-since",
        "--gcroots" | "--no-gcroots" => "--gcroots",
        "--optimise" | "--optimize" => "--optimise",
        "--no-home" => "--no-home",
        "-u" | "--update" => "--update",
        "-i" | "--input" | "--update-input" => "--input",
        "-r" | "--rev" => "--rev",
        "-m" | "--message" => "--message",
        "--commit" | "--no-commit" => "--commit",
        "--push" | "--no-push" => "--push",
        "--restore" | "--no-restore" => "--restore",
        _ => "",
    }
}

/// Refuse options the command does not take. Ignoring them would be dangerous:
/// `flaker switch --dry-run` must not switch.
fn check_options(command: &str, used: &[(&'static str, String)]) -> Result<()> {
    const COMMIT: [&str; 5] = ["--yes", "--message", "--commit", "-n", "--push"];
    let own: &[&str] = match command {
        // The question for help or the version answers everything else.
        "help" | "version" => return Ok(()),
        "switch" | "boot" | "test" | "build" => &["--update", "--input", "--rev"],
        "update" | "up" => &["--update", "--input"],
        "rollback" => &["--restore"],
        "clean" => &[
            "--yes",
            "-n",
            "--dry-run",
            "--keep",
            "--keep-since",
            "--gcroots",
            "--optimise",
            "--no-home",
        ],
        "search" | "option" | "options" => &["--options", "--local"],
        _ => &[],
    };
    let commits = matches!(
        command,
        "switch" | "boot" | "test" | "build" | "update" | "up" | "rollback" | "restore"
    );
    for (name, written) in used {
        if name.is_empty() || own.contains(name) || (commits && COMMIT.contains(name)) {
            continue;
        }
        if command == "tui" {
            bail!("{written} needs a command. Use --help for usage.");
        }
        let instead = match (*name, command) {
            ("--dry-run", "switch" | "boot" | "test" | "build") => {
                " `flaker build` shows what would change without activating."
            }
            _ => " Use --help for usage.",
        };
        bail!("{written} does not apply to '{command}'.{instead}");
    }
    Ok(())
}

/// Parse arguments after the program name.
pub fn parse(args: Vec<String>) -> Result<Cli> {
    let mut overrides = Overrides::default();
    let mut tokens = Tokens {
        items: args.into_iter(),
    };
    let mut command_name: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut rebuild = RebuildArgs::default();
    let mut clean = CleanArgs::default();
    let mut search_options = false;
    let mut search_local = false;
    let mut restore: Option<bool> = None;
    let mut used: Vec<(&'static str, String)> = Vec::new();

    while let Some(arg) = tokens.items.next() {
        if !arg.starts_with('-') || arg == "-" {
            if command_name.is_none() {
                command_name = Some(arg);
            } else {
                positional.push(arg);
            }
            continue;
        }
        if arg == "--" {
            overrides.nix_args.extend(tokens.items.by_ref());
            break;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                (flag.to_string(), Some(value.to_string()))
            }
            _ => (arg.clone(), None),
        };
        // Options of single commands; whether the command takes them is checked below.
        used.push((canonical(&flag), arg.clone()));
        match flag.as_str() {
            "-h" | "--help" => command_name = Some("help".to_string()),
            "-V" | "--version" => command_name = Some("version".to_string()),
            "-f" | "--flake" => overrides.flake = Some(tokens.value(&flag, inline)?),
            "-H" | "--host" => overrides.host = Some(tokens.value(&flag, inline)?),
            "--home" => overrides.home = true,
            "--show-trace" | "--impure" | "--offline" | "-L" | "--print-build-logs" => {
                overrides.nix_args.push(arg.clone());
            }
            "-o" | "--options" => search_options = true,
            "--local" => search_local = true,
            "-y" | "--yes" => {
                rebuild.yes = true;
                clean.yes = true;
            }
            // -n is --dry-run for clean and --no-commit for everything else.
            "-n" => {
                clean.dry_run = true;
                rebuild.commit = Some(false);
            }
            "--dry-run" => clean.dry_run = true,
            "-k" | "--keep" => {
                clean.keep = Some(parse_number(&flag, &tokens.value(&flag, inline)?)?)
            }
            "-K" | "--keep-since" => {
                let age = tokens.value(&flag, inline)?;
                if crate::timefmt::parse_duration(&age).is_none() {
                    bail!("--keep-since expects an age such as 7d, 12h or 2w, got '{age}'");
                }
                clean.keep_since = Some(age);
            }
            "--gcroots" => clean.gcroots = Some(true),
            "--no-gcroots" => clean.gcroots = Some(false),
            "--optimise" | "--optimize" => clean.optimise = Some(true),
            "--no-home" => clean.home = Some(false),
            "-u" | "--update" => {
                rebuild.update.get_or_insert_with(Vec::new);
            }
            "-i" | "--input" | "--update-input" => {
                let input = tokens.value(&flag, inline)?;
                rebuild.update.get_or_insert_with(Vec::new).push(input);
            }
            "-r" | "--rev" => rebuild.rev = Some(tokens.value(&flag, inline)?),
            "-m" | "--message" => rebuild.message = Some(tokens.value(&flag, inline)?),
            "--commit" => rebuild.commit = Some(true),
            "--no-commit" => rebuild.commit = Some(false),
            "--push" => rebuild.push = Some(true),
            "--no-push" => rebuild.push = Some(false),
            "--restore" => restore = Some(true),
            "--no-restore" => restore = Some(false),
            _ => bail!("Unknown option '{arg}'. Use --help for usage."),
        }
    }

    let no_positional = |name: &str, positional: &[String]| -> Result<()> {
        if positional.is_empty() {
            Ok(())
        } else {
            bail!("'{name}' takes no arguments: {}", positional.join(" "))
        }
    };
    let name = command_name.unwrap_or_else(|| "tui".to_string());
    check_options(&name, &used)?;
    let command = match name.as_str() {
        "tui" => Command::Tui,
        "help" => Command::Help,
        "version" => Command::Version,
        "switch" | "boot" | "test" | "build" => {
            no_positional(&name, &positional)?;
            if rebuild.rev.is_some() && rebuild.update.is_some() {
                bail!("--rev builds a commit as it is; it cannot be combined with an update");
            }
            rebuild.mode = match name.as_str() {
                "switch" => Some(Activation::Switch),
                "boot" => Some(Activation::Boot),
                "test" => Some(Activation::Test),
                _ => None,
            };
            Command::Rebuild(rebuild)
        }
        "update" | "up" => {
            let mut inputs = rebuild.update.unwrap_or_default();
            inputs.extend(positional);
            Command::Update(UpdateArgs {
                inputs,
                yes: rebuild.yes,
                commit: rebuild.commit,
                message: rebuild.message,
                push: rebuild.push,
            })
        }
        "diff" => {
            if positional.len() > 2 {
                bail!("'diff' takes at most two revisions");
            }
            Command::Diff(positional)
        }
        "gens" | "generations" => {
            no_positional(&name, &positional)?;
            Command::Generations
        }
        "rollback" => {
            let generation = match positional.as_slice() {
                [] => None,
                [number] => Some(parse_number("rollback", number)?),
                _ => bail!("'rollback' takes one generation number"),
            };
            Command::Rollback(RollbackArgs {
                generation,
                restore,
                yes: rebuild.yes,
                commit: rebuild.commit,
                message: rebuild.message,
                push: rebuild.push,
            })
        }
        "restore" => {
            let rev = match positional.as_slice() {
                [] => None,
                [rev] => Some(rev.clone()),
                _ => bail!("'restore' takes one revision"),
            };
            Command::Restore(RestoreArgs {
                rev,
                yes: rebuild.yes,
                commit: rebuild.commit,
                message: rebuild.message,
                push: rebuild.push,
            })
        }
        "clean" => {
            no_positional(&name, &positional)?;
            Command::Clean(clean)
        }
        "search" | "option" | "options" => {
            if positional.is_empty() {
                bail!("'{name}' needs a query");
            }
            let scope = if search_options || name != "search" {
                Scope::Options
            } else {
                Scope::Packages
            };
            Command::Search {
                query: positional.join(" "),
                scope,
                local: search_local,
            }
        }
        "hosts" => {
            no_positional(&name, &positional)?;
            Command::Hosts
        }
        "doctor" => {
            no_positional(&name, &positional)?;
            Command::Doctor
        }
        "mcp" => {
            no_positional(&name, &positional)?;
            Command::Mcp
        }
        "git" => {
            no_positional(&name, &positional)?;
            Command::Git
        }
        "edit" => match positional.as_slice() {
            [] => Command::Edit(None),
            [file] => Command::Edit(Some(file.clone())),
            _ => bail!("'edit' takes one file"),
        },
        other => bail!("Unknown command '{other}'. Use --help for usage."),
    };
    Ok(Cli { overrides, command })
}

fn ask(question: &str, yes: bool, default_yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    term::confirm(question, default_yes, None)
}

/// Decide a Git step from an explicit flag, the policy, and an interactive answer.
fn decide(flag: Option<bool>, policy: Policy, yes: bool, question: &str) -> Result<bool> {
    match (flag, policy) {
        (Some(answer), _) => Ok(answer),
        (None, Policy::Never) => Ok(false),
        (None, Policy::Always) => Ok(true),
        (None, Policy::Ask) => ask(question, yes, true),
    }
}

pub fn print_lock_changes(changes: &[InputChange]) {
    if changes.is_empty() {
        term::info("flake.lock did not change");
        return;
    }
    println!("{}", paint("Input changes", Tone::Bold));
    for change in changes {
        println!("  {} {}", paint("~", Tone::Yellow), change.describe());
        if let Some(url) = change.compare_url() {
            println!("    {}", paint(&url, Tone::Dim));
        }
    }
    println!();
}

fn diff_line(item: &ClosureDiffItem) -> String {
    let version = |v: &Option<String>| v.clone().unwrap_or_default();
    let size = item
        .size_delta
        .as_ref()
        .map(|size| format!("  {}", paint(size, Tone::Dim)))
        .unwrap_or_default();
    match item.kind {
        DiffKind::Added => format!(
            "  {} {} {}{size}",
            paint("+", Tone::Green),
            item.package,
            paint(&version(&item.after_version), Tone::Green)
        ),
        DiffKind::Removed => format!(
            "  {} {} {}{size}",
            paint("-", Tone::Red),
            item.package,
            paint(&version(&item.before_version), Tone::Red)
        ),
        DiffKind::Updated => format!(
            "  {} {} {} → {}{size}",
            paint("~", Tone::Yellow),
            item.package,
            paint(&version(&item.before_version), Tone::Red),
            paint(&version(&item.after_version), Tone::Green)
        ),
        DiffKind::Rebuilt => format!(
            "  {} {}{size}{}",
            paint("↻", Tone::Blue),
            item.package,
            nix::because_text(item)
                .map(|text| format!("  {}", paint(&text, Tone::Dim)))
                .unwrap_or_default()
        ),
    }
}

pub fn print_built(built: &Built) {
    if !built.lock_changes.is_empty() {
        print_lock_changes(&built.lock_changes);
    }
    println!(
        "{} {}",
        paint("Built", Tone::Bold),
        paint(&built.path.display().to_string(), Tone::Dim)
    );
    if !built.brings_back.is_empty() {
        term::warn(
            "The system went back earlier, the configuration did not. This build also contains:",
        );
        print_commits(&built.brings_back);
    }
    match &built.diff {
        Err(error) => term::warn(&format!("No package comparison: {error}")),
        Ok(diff) if diff.is_identical_closure => term::info(built.identical_text()),
        Ok(diff) if diff.items.is_empty() => term::info("No package changes"),
        Ok(diff) => {
            let count = |kind| diff.items.iter().filter(|i| i.kind == kind).count();
            println!(
                "{} {} updated, {} added, {} removed, {} rebuilt",
                paint("Packages", Tone::Bold),
                count(DiffKind::Updated),
                count(DiffKind::Added),
                count(DiffKind::Removed),
                count(DiffKind::Rebuilt)
            );
            if let Some(size) = nix::size_change(diff) {
                println!("{} {size}", paint("Closure", Tone::Bold));
            }
            let mut items: Vec<&ClosureDiffItem> = diff.items.iter().collect();
            items.sort_by_key(|item| (item.kind as u8, item.package.to_lowercase()));
            for item in items {
                println!("{}", diff_line(item));
            }
        }
    }
    println!();
}

fn print_commits(commits: &[git::Commit]) {
    for commit in commits.iter().take(20) {
        println!("    {}", commit.line());
    }
    if commits.len() > 20 {
        println!("    … and {} more", commits.len().saturating_sub(20));
    }
}

/// Offer `git add -N` for files Nix would ignore.
fn track_new_files(ctx: &FlakeContext, config: &Config, yes: bool) -> Result<()> {
    if !config.git.track_new_files {
        return Ok(());
    }
    let untracked = flow::untracked_files(ctx);
    if untracked.is_empty() {
        return Ok(());
    }
    term::warn("Nix only sees files Git tracks. New files:");
    for path in untracked.iter().take(20) {
        println!("    {path}");
    }
    if untracked.len() > 20 {
        println!("    … and {} more", untracked.len().saturating_sub(20));
    }
    if ask(
        "Track them for this build (git add -N, nothing is staged)?",
        yes,
        true,
    )? {
        git::intent_to_add(&ctx.flake_dir, ctx.needs_sudo, &untracked)?;
    }
    Ok(())
}

/// Fetch first and offer a fast-forward pull when the branch is behind upstream.
fn sync_before_update(ctx: &FlakeContext, config: &Config, yes: bool) -> Result<()> {
    if !ctx.is_git || !config.git.fetch_before_update {
        return Ok(());
    }
    let status = match flow::fetch_status(ctx) {
        Ok(status) => status,
        Err(error) => {
            term::warn(&format!(
                "Fetch failed, continuing with the local lock: {error:#}"
            ));
            return Ok(());
        }
    };
    if status.behind > 0 {
        term::warn(&format!(
            "The branch is {} commit(s) behind {}",
            status.behind,
            status.upstream.as_deref().unwrap_or("upstream")
        ));
        if ask("Pull them first (git pull --ff-only)?", yes, true)? {
            git::pull_fast_forward(&ctx.flake_dir, ctx.needs_sudo)?;
        }
    }
    Ok(())
}

fn update_step(
    ctx: &FlakeContext,
    config: &Config,
    inputs: &[String],
    yes: bool,
) -> Result<Vec<InputChange>> {
    if ctx.is_git {
        git::ensure_path_clean(&ctx.flake_dir, "flake.lock")?;
    }
    sync_before_update(ctx, config, yes)?;
    let changes = flow::update_inputs(ctx, inputs)?;
    print_lock_changes(&changes);
    Ok(changes)
}

#[derive(Debug, Clone, Copy)]
struct GitChoice<'a> {
    commit: Option<bool>,
    push: Option<bool>,
    message: Option<&'a str>,
    yes: bool,
}

fn offer_commit(
    ctx: &FlakeContext,
    config: &Config,
    choice: GitChoice<'_>,
    scope: CommitScope,
    suggested: &str,
    activated: Option<&Path>,
) -> Result<()> {
    if !ctx.is_git {
        return Ok(());
    }
    let files = flow::commit_files(ctx, scope)?;
    if files.is_empty() {
        return Ok(());
    }
    println!("{}", paint("Uncommitted changes", Tone::Bold));
    for file in files.iter().take(20) {
        println!("    {file}");
    }
    if !decide(choice.commit, config.git.commit, choice.yes, "Commit them?")? {
        return Ok(());
    }
    let message = match choice.message {
        Some(message) => message.to_string(),
        None => {
            let (subject, body) = suggested.split_once('\n').unwrap_or((suggested, ""));
            let subject = if choice.yes || config.git.commit == Policy::Always {
                subject.to_string()
            } else {
                term::ask_line("Commit message:", subject)?
            };
            format!(
                "{subject}{}{}",
                if body.is_empty() { "" } else { "\n" },
                body
            )
        }
    };
    match flow::commit(ctx, &message, scope, activated)? {
        Some(head) => committed(ctx, config, choice, &head),
        None => {
            term::info("Nothing to commit");
            Ok(())
        }
    }
}

/// Report a new commit and offer to push it.
fn committed(ctx: &FlakeContext, config: &Config, choice: GitChoice<'_>, head: &str) -> Result<()> {
    term::success(&format!("Committed {}", git::short(head)));
    if git::has_remote(&ctx.flake_dir)?
        && decide(choice.push, config.git.push, choice.yes, "Push?")?
    {
        flow::push(ctx)?;
        term::success("Pushed");
    }
    Ok(())
}

/// Offer to make the configuration's files those of `commit` again. Returns false when
/// uncommitted changes are in the way.
fn offer_restore(
    ctx: &FlakeContext,
    config: &Config,
    commit: &str,
    label: &str,
    restore: Option<bool>,
    choice: GitChoice<'_>,
) -> Result<bool> {
    let undone = match flow::plan_restore(ctx, commit)? {
        Restore::Matches => {
            term::success(&format!("The configuration matches {label}"));
            return Ok(true);
        }
        Restore::Blocked(files) => {
            term::warn(&format!(
                "The configuration was not brought back to {label}: these changes would be lost"
            ));
            for file in files.iter().take(20) {
                println!("    {file}");
            }
            if files.len() > 20 {
                println!("    … and {} more", files.len().saturating_sub(20));
            }
            term::info(
                "The next rebuild applies the configuration as it is. Commit or discard the \
                 changes, then run `flaker restore`",
            );
            return Ok(false);
        }
        Restore::Ready(undone) => undone,
    };
    // Without a commit the files change but the history does not mention it.
    let with_commit = choice.commit.unwrap_or(config.git.commit != Policy::Never);
    println!();
    if undone.is_empty() {
        println!("The configuration is not at {label}.");
    } else {
        println!(
            "{}",
            paint(
                &format!("The configuration still contains what {label} does not"),
                Tone::Bold
            )
        );
        print_commits(&undone);
    }
    println!("If it stays like this, the next rebuild applies it again.");
    let question = format!(
        "Bring the configuration back to {label} ({})?",
        if with_commit {
            "as a new commit; the history keeps everything"
        } else {
            "left uncommitted"
        }
    );
    let wanted = match restore {
        Some(wanted) => wanted,
        None => ask(&question, choice.yes, true)?,
    };
    if !wanted {
        term::info("The configuration was left alone; `flaker restore` brings it back later");
        return Ok(true);
    }
    let message = choice.message.map_or_else(
        || flow::restore_message(&ctx.target.name, commit, label, &undone),
        str::to_string,
    );
    match flow::restore(ctx, commit, with_commit.then_some(message.as_str()))? {
        Some(head) => committed(ctx, config, choice, &head)?,
        None => term::success(&format!(
            "The configuration is back at {label}, uncommitted"
        )),
    }
    Ok(true)
}

/// Home Manager has no boot menu and nothing temporary. Say so before a long build.
fn check_mode(ctx: &FlakeContext, mode: Option<Activation>) -> Result<()> {
    if let Some(mode @ (Activation::Boot | Activation::Test)) = mode
        && ctx.target.kind == TargetKind::Home
    {
        bail!(
            "'{}' is for NixOS; Home Manager configurations can only be switched",
            mode.verb()
        );
    }
    Ok(())
}

fn rebuild(ctx: &FlakeContext, config: &Config, args: &RebuildArgs) -> Result<()> {
    check_mode(ctx, args.mode)?;
    let lock_changes = match &args.update {
        Some(inputs) => update_step(ctx, config, inputs, args.yes)?,
        None => Vec::new(),
    };
    let rev = match &args.rev {
        Some(rev) => Some(git::resolve(&ctx.flake_dir, rev)?),
        None => {
            track_new_files(ctx, config, args.yes)?;
            None
        }
    };
    if rev.is_none()
        && !flow::check_cache(ctx, config, &ctx.target, args.update.is_some(), args.yes)?
    {
        if lock_changes.is_empty() {
            term::info("Not built");
        } else {
            term::info(&format!("Not built. {}", flow::undo_update_hint(ctx)));
        }
        return Ok(());
    }
    let built = flow::build(ctx, config, &ctx.target, rev.as_deref(), lock_changes)?;
    print_built(&built);

    let mut activated = None;
    if let Some(mode) = args.mode {
        if built.nothing_to_do(mode) {
            term::info("Already active; skipping activation");
        } else if ask(
            &format!("Activate {} ({})?", built.target.display(), mode.describe()),
            args.yes,
            true,
        )? {
            match flow::activate(ctx, &built, mode)? {
                Some(warning) => term::warn(&warning),
                None => term::success(&format!("{} done", mode.verb())),
            }
            activated = Some(built.path.clone());
        } else {
            term::info("Not activated");
            return Ok(());
        }
    }
    if let (Source::Commit(rev), Some(Activation::Switch | Activation::Boot)) =
        (&built.source, args.mode)
        && !git::since(&ctx.flake_dir, rev).is_ok_and(|since| since.matches)
    {
        term::info(&format!(
            "The configuration's files were not touched: the next rebuild applies them again. \
             `flaker restore {}` makes them match",
            git::short(rev)
        ));
    }
    // A plain build only previews; commits follow activations and lock updates.
    if built.source == Source::WorkingTree
        && (activated.is_some() || !built.lock_changes.is_empty())
    {
        let suggested =
            flow::suggested_message(Some(&built), &built.lock_changes, &ctx.target.name);
        offer_commit(
            ctx,
            config,
            GitChoice {
                commit: args.commit,
                push: args.push,
                message: args.message.as_deref(),
                yes: args.yes,
            },
            CommitScope::All,
            &suggested,
            activated.as_deref(),
        )?;
    }
    Ok(())
}

fn update(ctx: &FlakeContext, config: &Config, args: &UpdateArgs) -> Result<()> {
    let changes = update_step(ctx, config, &args.inputs, args.yes)?;
    if changes.is_empty() {
        return Ok(());
    }
    let suggested = flow::suggested_message(None, &changes, &ctx.target.name);
    offer_commit(
        ctx,
        config,
        GitChoice {
            commit: args.commit,
            push: args.push,
            message: args.message.as_deref(),
            yes: args.yes,
        },
        CommitScope::LockOnly,
        &suggested,
        None,
    )?;
    term::info("Run `flaker switch` to build and activate the update");
    Ok(())
}

fn diff(ctx: &FlakeContext, config: &Config, revs: &[String]) -> Result<()> {
    let resolve = |rev: &String| -> Result<String> { git::resolve(&ctx.flake_dir, rev) };
    let built = match revs {
        [] => flow::build(ctx, config, &ctx.target, None, Vec::new())?,
        [rev] => flow::build(ctx, config, &ctx.target, Some(&resolve(rev)?), Vec::new())?,
        [old, new] => {
            let old_rev = resolve(old)?;
            let new_rev = resolve(new)?;
            let old_built = flow::build(ctx, config, &ctx.target, Some(&old_rev), Vec::new())?;
            let mut new_built = flow::build(ctx, config, &ctx.target, Some(&new_rev), Vec::new())?;
            new_built.diff = flow::compare(&old_built.path, &new_built.path, &ctx.target);
            new_built.lock_changes =
                crate::actions::lock::diff_locks(&lock_at(ctx, &old_rev), &lock_at(ctx, &new_rev));
            new_built
        }
        _ => bail!("'diff' takes at most two revisions"),
    };
    print_built(&built);
    Ok(())
}

/// `flake.lock` as of a commit; empty when the file did not exist.
fn lock_at(ctx: &FlakeContext, rev: &str) -> crate::actions::lock::Lock {
    git::file_at(&ctx.flake_dir, rev, "flake.lock")
        .and_then(|content| crate::actions::lock::parse_lock(&content).ok())
        .unwrap_or_default()
}

fn profile_for(kind: TargetKind) -> Result<PathBuf> {
    nix::profile_path(kind).context("Cannot locate the profile for this configuration")
}

pub fn generation_line(
    generation: &Generation,
    journal: &std::collections::HashMap<String, crate::state::Entry>,
    ctx: &FlakeContext,
) -> String {
    let marker = if generation.current {
        paint("●", Tone::Green)
    } else if generation.booted {
        paint("◌", Tone::Blue)
    } else {
        " ".to_string()
    };
    let date = generation
        .created
        .map(crate::timefmt::date)
        .unwrap_or_default();
    let commit = journal
        .get(&generation.store_path.display().to_string())
        .and_then(|entry| {
            entry.commit.as_ref().map(|commit| {
                let short: String = commit.chars().take(7).collect();
                let subject = if ctx.is_git {
                    git::subject(&ctx.flake_dir, commit).unwrap_or_default()
                } else {
                    String::new()
                };
                let dirty = if entry.dirty { "+dirty" } else { "" };
                format!("{}{dirty} {subject}", paint(&short, Tone::Yellow))
            })
        })
        .unwrap_or_default();
    let repeated = generation
        .same_as
        .map(|number| paint(&format!("  = {number}"), Tone::Dim))
        .unwrap_or_default();
    format!(
        "{marker} {:>5}  {date}  {:<24} {:<10} {commit}{repeated}",
        generation.number,
        generation.version.as_deref().unwrap_or(""),
        generation.kernel.as_deref().unwrap_or("")
    )
}

fn generations(ctx: &FlakeContext) -> Result<()> {
    let generations = nix::list_generations(&profile_for(ctx.target.kind)?)?;
    let journal = crate::state::load();
    if generations.is_empty() {
        term::info("No generations found");
    }
    for generation in &generations {
        println!("{}", generation_line(generation, &journal, ctx));
    }
    Ok(())
}

fn rollback(ctx: &FlakeContext, config: &Config, args: &RollbackArgs) -> Result<()> {
    let generations = nix::list_generations(&profile_for(ctx.target.kind)?)?;
    let chosen = match args.generation {
        Some(number) => generations
            .iter()
            .find(|g| g.number == number)
            .with_context(|| format!("There is no generation {number}; see `flaker gens`"))?,
        None => nix::previous_generation(&generations).context(
            "Nothing older than the current configuration is left; \
             name a generation from `flaker gens`",
        )?,
    };
    let journal = crate::state::load();
    let entry = journal.get(&chosen.store_path.display().to_string());
    let built = flow::from_generation(&ctx.target, chosen, entry);
    print_built(&built);
    if built.nothing_to_do(Activation::Switch) {
        term::info(&format!("Generation {} is already active", chosen.number));
    } else if ask(
        &format!("Switch to generation {}?", chosen.number),
        args.yes,
        true,
    )? {
        match flow::activate(ctx, &built, Activation::Switch)? {
            Some(warning) => term::warn(&warning),
            None => term::success(&format!("Generation {} is active", chosen.number)),
        }
    } else {
        return Ok(());
    }
    if !ctx.is_git || args.restore == Some(false) {
        return Ok(());
    }
    let label = format!("generation {}", chosen.number);
    let Source::Generation {
        commit: Some(commit),
        ..
    } = &built.source
    else {
        term::warn(&format!(
            "No commit describes {label}, so the configuration stays as it is: \
             the next rebuild applies it again"
        ));
        return Ok(());
    };
    let choice = GitChoice {
        commit: args.commit,
        push: args.push,
        message: args.message.as_deref(),
        yes: args.yes,
    };
    // The system is back either way; the files are a second step that may not be possible.
    offer_restore(ctx, config, commit, &label, args.restore, choice)
        .context("The system went back, but the configuration did not")?;
    Ok(())
}

fn restore(ctx: &FlakeContext, config: &Config, args: &RestoreArgs) -> Result<()> {
    if !ctx.is_git {
        bail!(
            "{} is not a Git checkout, so there is nothing to bring back",
            ctx.flake_dir.display()
        );
    }
    let commit = match &args.rev {
        Some(rev) => git::resolve(&ctx.flake_dir, rev)?,
        None => {
            let journal = crate::state::load();
            flow::default_entry(&journal, ctx.target.kind)
                .filter(|entry| !entry.dirty)
                .and_then(|entry| entry.commit.clone())
                .context(
                    "No commit describes the current system; name one: `flaker restore <REV>`",
                )?
        }
    };
    let choice = GitChoice {
        commit: args.commit,
        push: args.push,
        message: args.message.as_deref(),
        yes: args.yes,
    };
    if !offer_restore(ctx, config, &commit, &git::short(&commit), None, choice)? {
        bail!("The configuration was not changed");
    }
    Ok(())
}

fn clean(config: &Config, args: &CleanArgs) -> Result<()> {
    let keep_since = match &args.keep_since {
        Some(age) => crate::timefmt::parse_duration(age),
        None => config.keep_since_seconds(),
    };
    let plan = nix::plan_clean(
        args.keep.unwrap_or(config.clean.keep),
        keep_since,
        args.home.unwrap_or(config.clean.home),
        args.gcroots.unwrap_or(config.clean.gcroots),
        args.optimise.unwrap_or(config.clean.optimise),
    )?;
    for line in plan.summary() {
        println!("  {line}");
    }
    if args.dry_run {
        return Ok(());
    }
    if ask("Run this cleanup?", args.yes, false)? {
        nix::execute_clean(&plan)?;
        term::success("Cleanup finished");
    }
    Ok(())
}

fn search(ctx: &FlakeContext, query: &str, scope: Scope, local: bool) -> Result<()> {
    let found = crate::actions::search::search(ctx, scope, query, local)?;
    for note in &found.notes {
        term::warn(note);
    }
    if found.hits.is_empty() {
        term::info(&format!("No {} found", scope.label()));
    }
    for hit in found.hits.iter().rev() {
        let tag = if hit.tag.is_empty() {
            String::new()
        } else {
            format!("  {}", paint(&hit.tag, Tone::Dim))
        };
        println!(
            "{} {}{tag}",
            paint(&hit.attr, Tone::Bold),
            paint(&hit.version, Tone::Green)
        );
        if !hit.description.is_empty() {
            println!("    {}", hit.description);
        }
        for line in &hit.extra {
            println!("    {}", paint(line, Tone::Dim));
        }
    }
    Ok(())
}

fn hosts(ctx: &FlakeContext) {
    println!("{}", paint(&ctx.flake_ref, Tone::Dim));
    for target in ctx.targets() {
        let marker = if target == ctx.target {
            paint("●", Tone::Green)
        } else {
            " ".to_string()
        };
        println!("{marker} {}", target.display());
    }
}

/// Open the configured editor on a path inside the flake.
pub fn edit(ctx: &FlakeContext, config: &Config, file: Option<&str>) -> Result<()> {
    let path = match file {
        Some(file) => ctx.flake_dir.join(file),
        None => ctx.flake_dir.join("flake.nix"),
    };
    let command = config.general.editor_command();
    let (program, args) = command.split_first().context("No editor configured")?;
    let program = crate::actions::find_program(program)?;
    let mut cmd = if ctx.needs_sudo {
        // sudoedit runs the user's own editor on a temporary copy.
        let mut editor = vec![program.display().to_string()];
        editor.extend(args.iter().cloned());
        let mut cmd = std::process::Command::new("sudoedit");
        cmd.env("SUDO_EDITOR", editor.join(" "));
        cmd
    } else {
        let mut cmd = std::process::Command::new(&program);
        cmd.args(args);
        cmd
    };
    cmd.current_dir(&ctx.flake_dir).arg(&path);
    let _suspender = crate::actions::TerminalSuspender::suspend()?;
    let status = cmd
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .context("Failed to start the editor")?;
    if !status.success() {
        bail!("The editor exited with {status}");
    }
    Ok(())
}

pub fn open_git(ctx: &FlakeContext, config: &Config) -> Result<()> {
    if !ctx.is_git {
        bail!("No Git repository found in {}", ctx.flake_dir.display());
    }
    let _suspender = crate::actions::TerminalSuspender::suspend()?;
    git::open_client(
        &ctx.flake_dir,
        ctx.needs_sudo,
        &config.general.git_client_command(),
    )
}

/// Run a non-interactive-interface command.
pub fn run(cli: Cli, config: &Config) -> Result<()> {
    if cli.command == Command::Mcp {
        return crate::mcp::serve(config, &cli.overrides);
    }
    let detected = crate::actions::detect_flake_context_with(config, &cli.overrides);
    if cli.command == Command::Doctor {
        let checks = crate::doctor::run(detected.as_ref(), config);
        if crate::doctor::print(&checks) {
            bail!("doctor found problems");
        }
        return Ok(());
    }
    let ctx = detected?;
    match &cli.command {
        Command::Tui | Command::Help | Command::Version | Command::Doctor | Command::Mcp => Ok(()),
        Command::Rebuild(args) => rebuild(&ctx, config, args),
        Command::Update(args) => update(&ctx, config, args),
        Command::Diff(revs) => diff(&ctx, config, revs),
        Command::Generations => generations(&ctx),
        Command::Rollback(args) => rollback(&ctx, config, args),
        Command::Restore(args) => restore(&ctx, config, args),
        Command::Clean(args) => clean(config, args),
        Command::Search {
            query,
            scope,
            local,
        } => search(&ctx, query, *scope, *local),
        Command::Hosts => {
            hosts(&ctx);
            Ok(())
        }
        Command::Git => open_git(&ctx, config),
        Command::Edit(file) => edit(&ctx, config, file.as_deref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(line: &str) -> Result<Cli> {
        parse(line.split_whitespace().map(str::to_string).collect())
    }

    #[test]
    fn no_arguments_open_the_tui() {
        assert_eq!(parse_str("").unwrap().command, Command::Tui);
        assert_eq!(parse_str("--help").unwrap().command, Command::Help);
        assert_eq!(parse_str("-V").unwrap().command, Command::Version);
    }

    #[test]
    fn switch_with_update_inputs_and_message() {
        let cli = parse(
            [
                "switch",
                "-i",
                "nixpkgs",
                "--input=hm",
                "-m",
                "my message",
                "-y",
                "-H",
                "box",
            ]
            .map(str::to_string)
            .to_vec(),
        )
        .unwrap();
        assert_eq!(cli.overrides.host.as_deref(), Some("box"));
        let Command::Rebuild(args) = cli.command else {
            panic!("expected rebuild");
        };
        assert_eq!(args.mode, Some(Activation::Switch));
        assert_eq!(
            args.update,
            Some(vec!["nixpkgs".to_string(), "hm".to_string()])
        );
        assert_eq!(args.message.as_deref(), Some("my message"));
        assert!(args.yes);
    }

    #[test]
    fn build_has_no_activation_and_update_all_is_empty_list() {
        let Command::Rebuild(args) = parse_str("build -u").unwrap().command else {
            panic!("expected rebuild");
        };
        assert_eq!(args.mode, None);
        assert_eq!(args.update, Some(Vec::new()));
    }

    #[test]
    fn update_collects_positional_inputs() {
        let Command::Update(args) = parse_str("update nixpkgs hm --no-commit").unwrap().command
        else {
            panic!("expected update");
        };
        assert_eq!(args.inputs, ["nixpkgs", "hm"]);
        assert_eq!(args.commit, Some(false));
    }

    #[test]
    fn clean_options_and_dry_run() {
        let Command::Clean(args) = parse_str("clean -k 5 -K 7d --gcroots -n").unwrap().command
        else {
            panic!("expected clean");
        };
        assert_eq!(args.keep, Some(5));
        assert_eq!(args.keep_since.as_deref(), Some("7d"));
        assert_eq!(args.gcroots, Some(true));
        assert!(args.dry_run);
        assert!(parse_str("clean -K soon").is_err());
        assert!(parse_str("clean -k many").is_err());
    }

    #[test]
    fn invalid_usage_is_rejected() {
        assert!(parse_str("frobnicate").is_err());
        assert!(parse_str("switch extra").is_err());
        assert!(parse_str("--flake").is_err());
        assert!(parse_str("diff a b c").is_err());
        assert!(parse_str("--bogus").is_err());
        assert!(parse_str("search").is_err());
    }

    #[test]
    fn diff_and_rollback_take_revisions_and_numbers() {
        assert_eq!(
            parse_str("diff HEAD~1 HEAD").unwrap().command,
            Command::Diff(vec!["HEAD~1".to_string(), "HEAD".to_string()])
        );
        assert_eq!(
            parse_str("rollback 41").unwrap().command,
            Command::Rollback(RollbackArgs {
                generation: Some(41),
                ..RollbackArgs::default()
            })
        );
        assert_eq!(
            parse_str("rollback -y --no-restore").unwrap().command,
            Command::Rollback(RollbackArgs {
                restore: Some(false),
                yes: true,
                ..RollbackArgs::default()
            })
        );
        assert_eq!(
            parse_str("restore HEAD~2 -n").unwrap().command,
            Command::Restore(RestoreArgs {
                rev: Some("HEAD~2".to_string()),
                commit: Some(false),
                ..RestoreArgs::default()
            })
        );
        assert!(parse_str("rollback latest").is_err());
    }

    #[test]
    fn options_of_other_commands_are_refused_instead_of_ignored() {
        for line in [
            "switch --dry-run -y",
            "update --dry-run",
            "rollback --dry-run",
            "gens -y",
            "clean --commit",
            "restore --restore",
            "diff -r HEAD",
            "search --push x",
            "-y",
            "switch -u -r HEAD",
        ] {
            assert!(parse_str(line).is_err(), "{line}");
        }
        let error = parse_str("switch --dry-run").unwrap_err().to_string();
        assert!(error.contains("flaker build"), "{error}");
        assert_eq!(
            parse_str("switch --dry-run --help").unwrap().command,
            Command::Help
        );
    }

    #[test]
    fn short_n_depends_on_the_command_wherever_it_stands() {
        let Command::Clean(args) = parse_str("-n clean -y").unwrap().command else {
            panic!("expected clean");
        };
        assert!(args.dry_run);
        let Command::Rebuild(args) = parse_str("-n switch").unwrap().command else {
            panic!("expected rebuild");
        };
        assert_eq!(args.commit, Some(false));
    }

    #[test]
    fn global_flake_option_anywhere() {
        let cli = parse_str("gens --flake /etc/nixos#box --home").unwrap();
        assert_eq!(cli.overrides.flake.as_deref(), Some("/etc/nixos#box"));
        assert!(cli.overrides.home);
        assert_eq!(cli.command, Command::Generations);
    }
    #[test]
    fn nix_arguments_pass_through() {
        let cli = parse_str("switch --show-trace -L -- --option cores 4").unwrap();
        assert_eq!(
            cli.overrides.nix_args,
            vec!["--show-trace", "-L", "--option", "cores", "4"]
        );
        assert!(matches!(cli.command, Command::Rebuild(_)));
    }

    #[test]
    fn search_scopes() {
        assert_eq!(
            parse_str("search ripgrep").unwrap().command,
            Command::Search {
                query: "ripgrep".to_string(),
                scope: Scope::Packages,
                local: false
            }
        );
        assert_eq!(
            parse_str("option fish enable").unwrap().command,
            Command::Search {
                query: "fish enable".to_string(),
                scope: Scope::Options,
                local: false
            }
        );
        assert_eq!(
            parse_str("search -o --local x").unwrap().command,
            Command::Search {
                query: "x".to_string(),
                scope: Scope::Options,
                local: true
            }
        );
    }
}
