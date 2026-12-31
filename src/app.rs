//! State and key handling of the interactive interface.
//!
//! Long-running work is expressed as a [`Job`] that the main loop runs on the
//! real terminal; [`App::finish`] then decides what to show or ask next.
use crate::dashboard::{Card, CardAction, Package};
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent};
use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use tui_input::Input;
use tui_input::backend::crossterm::EventHandler;

use crate::actions::lock::{self, InputChange, LockedInput};
use crate::actions::nix::{self, Activation, CleanPlan, Generation, SearchHit};
use crate::actions::search::{Found, Scope};
use crate::actions::{FlakeContext, Target, TargetKind, git};
use crate::config::{Config, Policy};
use crate::flow::{self, Built, CommitScope, Restore, Source};

/// Sections listed in the left column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// What this computer needs: status cards.
    Home,
    /// Flake inputs and their age.
    Updates,
    /// Installed programs.
    Software,
    /// Generations with the commits that built them.
    History,
    /// Uncommitted edits to the configuration.
    Changes,
}

impl Section {
    pub const ALL: [Self; 5] = [
        Self::Home,
        Self::Updates,
        Self::Software,
        Self::History,
        Self::Changes,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Updates => "Updates",
            Self::Software => "Software",
            Self::History => "History",
            Self::Changes => "Changes",
        }
    }

    pub const fn needs_git(self) -> bool {
        matches!(self, Self::Changes)
    }
}

/// What the user asked to happen; steps are filled in as the flow advances.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    /// Some(empty) updates every input.
    pub update: Option<Vec<String>>,
    pub build: bool,
    pub mode: Option<Activation>,
    pub rev: Option<String>,
}

/// Work that runs on the real terminal, outside the interface.
#[derive(Debug, Clone)]
pub enum Job {
    Fetch(Request),
    Pull(Request),
    Track(Request, Vec<String>),
    Run(Request),
    Activate(Box<Built>, Activation),
    Commit {
        message: String,
        scope: CommitScope,
        activated: Option<PathBuf>,
    },
    /// Make the configuration's files those of a commit again; committed when there is a message.
    Restore {
        commit: String,
        label: String,
        message: Option<String>,
    },
    Push,
    FetchOnly,
    PullOnly,
    OpenGit,
    Edit(Option<String>),
    Clean(CleanPlan),
    Search(Scope, String),
    Doctor,
}

#[derive(Debug)]
pub enum JobOutput {
    Done,
    Status(git::RepoStatus),
    Built(Box<Built>),
    Updated(Vec<InputChange>),
    Committed(Option<String>),
    Pushed(bool),
    Found(Found),
    Report(Vec<crate::doctor::Check>),
}

/// What a confirmation leads to.
#[derive(Debug, Clone)]
pub enum Action {
    Job(Job),
    AfterSync(Request),
    Close,
}

#[derive(Debug, Clone)]
pub struct Confirm {
    pub title: String,
    pub lines: Vec<String>,
    pub yes: Action,
    pub no: Action,
    pub danger: bool,
}

/// Package changes of a build, waiting for "activate?".
#[derive(Debug, Clone)]
pub struct Review {
    pub built: Box<Built>,
    pub mode: Option<Activation>,
    pub filter: Input,
    pub filtering: bool,
    pub scroll: usize,
}

impl Review {
    pub fn visible_items(&self) -> Vec<&nix::ClosureDiffItem> {
        let needle = self.filter.value().to_lowercase();
        let mut items: Vec<&nix::ClosureDiffItem> = self
            .built
            .items()
            .iter()
            .filter(|item| needle.is_empty() || item.package.to_lowercase().contains(&needle))
            .collect();
        items.sort_by_key(|item| (kind_rank(item.kind), item.package.to_lowercase()));
        items
    }
}

pub const fn kind_rank(kind: nix::DiffKind) -> u8 {
    match kind {
        nix::DiffKind::Updated => 0,
        nix::DiffKind::Added => 1,
        nix::DiffKind::Removed => 2,
        nix::DiffKind::Rebuilt => 3,
    }
}

#[derive(Debug, Clone)]
pub struct CommitDialog {
    pub subject: Input,
    pub body: String,
    pub include_body: bool,
    pub files: Vec<String>,
    pub scope: CommitScope,
    pub activated: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    Search(Scope),
}

#[derive(Debug, Clone)]
pub enum Modal {
    Confirm(Confirm),
    Review(Review),
    LockReview(Vec<InputChange>),
    Commit(CommitDialog),
    Prompt(Prompt, Input),
    Results {
        query: String,
        scope: Scope,
        hits: Vec<SearchHit>,
        /// Sources that could not be searched.
        notes: Vec<String>,
        cursor: usize,
    },
    Message {
        title: String,
        text: String,
        error: bool,
    },
    Help,
}

/// Short note shown in the action bar until the next key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub text: String,
    pub error: bool,
}

/// Facts about the running system shown in the header and overview.
#[derive(Debug, Clone, Default)]
pub struct SystemInfo {
    pub host: String,
    pub nixos_version: Option<String>,
    pub kernel: Option<String>,
}

pub struct App {
    pub config: Config,
    pub ctx: FlakeContext,
    pub info: SystemInfo,
    pub section: Section,
    pub cursors: HashMap<&'static str, usize>,
    pub detail_scroll: usize,
    /// How far the details and the open dialog can scroll, as measured when drawing.
    pub detail_limit: Cell<usize>,
    pub modal_scroll: usize,
    pub modal_limit: Cell<usize>,
    pub detail: Vec<ratatui::text::Line<'static>>,
    pub targets: Vec<Target>,
    pub cards: Vec<Card>,
    pub packages: Vec<Package>,
    pub inputs: Vec<(String, Option<LockedInput>)>,
    pub marked: BTreeSet<String>,
    pub generations: Vec<Generation>,
    pub journal: HashMap<String, crate::state::Entry>,
    pub repo: Option<git::RepoStatus>,
    pub commits: Vec<(String, String, i64)>,
    pub last_built: Option<Box<Built>>,
    pub modal: Option<Modal>,
    pub pending: Option<Job>,
    pub toast: Option<Toast>,
    pub should_quit: bool,
}

fn read_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

impl App {
    pub fn new(config: Config, ctx: FlakeContext) -> Self {
        let info = SystemInfo {
            host: whoami::fallible::hostname().unwrap_or_default(),
            nixos_version: read_trimmed("/run/current-system/nixos-version"),
            kernel: read_trimmed("/proc/sys/kernel/osrelease"),
        };
        let mut app = Self {
            config,
            ctx,
            info,
            section: Section::Home,
            cursors: HashMap::new(),
            detail_scroll: 0,
            detail_limit: Cell::new(0),
            modal_scroll: 0,
            modal_limit: Cell::new(0),
            detail: Vec::new(),
            targets: Vec::new(),
            cards: Vec::new(),
            packages: Vec::new(),
            inputs: Vec::new(),
            marked: BTreeSet::new(),
            generations: Vec::new(),
            journal: HashMap::new(),
            repo: None,
            commits: Vec::new(),
            last_built: None,
            modal: None,
            pending: None,
            toast: None,
            should_quit: false,
        };
        app.refresh();
        app
    }

    /// Reload everything shown from disk, Git and the Nix profiles.
    pub fn refresh(&mut self) {
        self.targets = self.ctx.targets();
        let lock = lock::read_lock(&self.ctx.flake_dir).unwrap_or_default();
        let mut inputs: Vec<(String, Option<LockedInput>)> = lock
            .iter()
            .map(|(name, input)| (name.clone(), Some(input.clone())))
            .collect();
        for name in lock::declared_inputs(&self.ctx.flake_dir) {
            if !lock.contains_key(&name) {
                inputs.push((name, None));
            }
        }
        inputs.sort_by(|a, b| a.0.cmp(&b.0));
        self.inputs = inputs;
        self.marked.retain(|name| lock.contains_key(name));

        self.generations = nix::profile_path(self.ctx.target.kind)
            .and_then(|profile| nix::list_generations(&profile).ok())
            .unwrap_or_default();
        self.journal = crate::state::load();
        if self.ctx.is_git {
            self.repo = git::status(&self.ctx.flake_dir).ok();
            self.commits = git::recent_commits(&self.ctx.flake_dir, 200).unwrap_or_default();
        } else {
            self.repo = None;
            self.commits = Vec::new();
        }
        self.info.nixos_version = read_trimmed("/run/current-system/nixos-version");
        self.packages = crate::dashboard::installed();
        self.cards = crate::dashboard::cards(&crate::dashboard::Facts {
            ctx: &self.ctx,
            config: &self.config,
            host: &self.info.host,
            nixos_version: self.info.nixos_version.as_deref(),
            kernel: self.info.kernel.as_deref(),
            inputs: &self.inputs,
            generations: &self.generations,
            journal: &self.journal,
            repo: self.repo.as_ref(),
            targets: &self.targets,
            running: nix::current_closure(self.ctx.target.kind),
            default: nix::default_closure(self.ctx.target.kind),
        });
        self.clamp_cursors();
        self.update_detail();
    }

    pub fn sections(&self) -> Vec<Section> {
        let git = self.repo.is_some();
        Section::ALL
            .into_iter()
            .filter(|s| git || !s.needs_git())
            .collect()
    }

    pub fn item_count(&self, section: Section) -> usize {
        match section {
            Section::Home => self.cards.len(),
            Section::Updates => self.inputs.len(),
            Section::Software => self.packages.len(),
            Section::History => self.generations.len(),
            Section::Changes => self.repo.as_ref().map_or(0, |r| r.changes.len()),
        }
    }

    pub fn cursor(&self, section: Section) -> usize {
        self.cursors.get(section.title()).copied().unwrap_or(0)
    }

    fn set_cursor(&mut self, section: Section, value: usize) {
        let max = self.item_count(section).saturating_sub(1);
        self.cursors.insert(section.title(), value.min(max));
    }

    fn clamp_cursors(&mut self) {
        for section in Section::ALL {
            self.set_cursor(section, self.cursor(section));
        }
        if !self.sections().contains(&self.section) {
            self.section = Section::Home;
        }
    }

    pub fn selected_generation(&self) -> Option<&Generation> {
        self.generations.get(self.cursor(Section::History))
    }

    pub fn selected_change(&self) -> Option<&git::FileChange> {
        self.repo
            .as_ref()
            .and_then(|r| r.changes.get(self.cursor(Section::Changes)))
    }

    pub fn selected_card(&self) -> Option<&Card> {
        self.cards.get(self.cursor(Section::Home))
    }

    pub fn selected_package(&self) -> Option<&Package> {
        self.packages.get(self.cursor(Section::Software))
    }

    /// The subject of a commit, when it is among the recent ones.
    pub fn commit_subject(&self, hash: &str) -> Option<&str> {
        self.commits
            .iter()
            .find(|(full, _, _)| full.starts_with(hash) || hash.starts_with(full.as_str()))
            .map(|(_, subject, _)| subject.as_str())
    }

    pub fn journal_entry(&self, generation: &Generation) -> Option<&crate::state::Entry> {
        self.journal
            .get(&generation.store_path.display().to_string())
    }

    /// Recompute the right-hand detail text after a selection change.
    pub fn update_detail(&mut self) {
        self.detail_scroll = 0;
        self.detail = crate::ui::detail::lines(self);
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            error: false,
        });
    }

    fn error(&mut self, title: &str, error: &anyhow::Error) {
        self.modal = Some(Modal::Message {
            title: title.to_string(),
            text: format!("{error:#}"),
            error: true,
        });
    }

    // ---- Starting flows ----------------------------------------------------

    fn start(&mut self, request: Request) {
        if request.update.is_some() {
            if self.ctx.is_git
                && let Err(error) = git::ensure_path_clean(&self.ctx.flake_dir, "flake.lock")
            {
                self.error("Update blocked", &error);
                return;
            }
            if self.ctx.is_git
                && self.config.git.fetch_before_update
                && self.repo.as_ref().is_some_and(|r| r.upstream.is_some())
            {
                self.pending = Some(Job::Fetch(request));
                return;
            }
        }
        self.after_sync(request);
    }

    fn after_sync(&mut self, request: Request) {
        if request.build && request.rev.is_none() && self.config.git.track_new_files {
            let untracked = flow::untracked_files(&self.ctx);
            if !untracked.is_empty() {
                let mut lines = vec![
                    "Nix only sees files that Git tracks. These are new:".to_string(),
                    String::new(),
                ];
                lines.extend(untracked.iter().take(12).map(|p| format!("  {p}")));
                if untracked.len() > 12 {
                    lines.push(format!(
                        "  … and {} more",
                        untracked.len().saturating_sub(12)
                    ));
                }
                lines.push(String::new());
                lines.push("Track them with git add -N? Nothing gets staged.".to_string());
                self.modal = Some(Modal::Confirm(Confirm {
                    title: "New files".to_string(),
                    lines,
                    yes: Action::Job(Job::Track(request.clone(), untracked)),
                    no: Action::Job(Job::Run(request)),
                    danger: false,
                }));
                return;
            }
        }
        self.pending = Some(Job::Run(request));
    }

    fn rebuild(&mut self, mode: Option<Activation>) {
        if self.ctx.target.kind == TargetKind::Home
            && matches!(mode, Some(Activation::Boot | Activation::Test))
        {
            self.toast = Some(Toast {
                text: "Home Manager configurations can only be switched (s)".to_string(),
                error: true,
            });
            return;
        }
        self.start(Request {
            build: true,
            mode,
            ..Request::default()
        });
    }

    fn update_inputs(&mut self, then_switch: bool) {
        let inputs: Vec<String> = self.marked.iter().cloned().collect();
        self.start(Request {
            update: Some(inputs),
            build: then_switch,
            mode: then_switch.then_some(Activation::Switch),
            rev: None,
        });
    }

    fn build_commit(&mut self, rev: String, mode: Option<Activation>) {
        self.start(Request {
            build: true,
            mode,
            rev: Some(rev),
            update: None,
        });
    }

    /// Compare a generation with the active one; activation is offered in the review.
    fn review_generation(&mut self) {
        let Some(generation) = self.selected_generation().cloned() else {
            return;
        };
        let entry = self.journal_entry(&generation);
        let built = flow::from_generation(&self.ctx.target, &generation, entry);
        self.modal = Some(Modal::Review(Review {
            built: Box::new(built),
            mode: None,
            filter: Input::default(),
            filtering: false,
            scroll: 0,
        }));
    }

    fn open_commit(
        &mut self,
        scope: CommitScope,
        activated: Option<PathBuf>,
        lock_changes: &[InputChange],
    ) {
        let built = self.last_built.as_deref();
        let suggested = flow::suggested_message(built, lock_changes, &self.ctx.target.name);
        let files = match flow::commit_files(&self.ctx, scope) {
            Ok(files) => files,
            Err(error) => {
                self.error("Cannot read changes", &error);
                return;
            }
        };
        if files.is_empty() {
            self.toast("Nothing to commit");
            return;
        }
        let (subject, body) = suggested.split_once('\n').unwrap_or((&suggested, ""));
        self.modal = Some(Modal::Commit(CommitDialog {
            subject: Input::new(subject.to_string()),
            body: body.trim().to_string(),
            include_body: true,
            files,
            scope,
            activated,
        }));
    }

    /// After a successful operation: ask about a commit according to the policy.
    fn offer_commit(
        &mut self,
        scope: CommitScope,
        activated: Option<PathBuf>,
        lock_changes: &[InputChange],
    ) {
        if self.config.git.commit == Policy::Never || !flow::has_changes(&self.ctx) {
            return;
        }
        if self.config.git.commit == Policy::Always {
            let built = self.last_built.as_deref();
            let message = flow::suggested_message(built, lock_changes, &self.ctx.target.name);
            self.pending = Some(Job::Commit {
                message,
                scope,
                activated,
            });
        } else {
            self.open_commit(scope, activated, lock_changes);
        }
    }

    /// After the system went back to a commit: ask whether the files follow. Otherwise the
    /// next rebuild would silently apply again what was just undone.
    fn offer_restore(&mut self, commit: &str, label: &str) {
        let plan = match flow::plan_restore(&self.ctx, commit) {
            Ok(plan) => plan,
            Err(error) => {
                self.error("The configuration was left as it is", &error);
                return;
            }
        };
        let undone = match plan {
            Restore::Matches => {
                self.toast(format!("The system and the configuration are at {label}"));
                return;
            }
            Restore::Blocked(files) => {
                let mut lines = vec![
                    format!(
                        "The configuration was not brought back to {label}, because these \
                         uncommitted changes would be lost:"
                    ),
                    String::new(),
                ];
                lines.extend(files.iter().map(|file| format!("  {file}")));
                lines.extend([
                    String::new(),
                    "The next rebuild applies the configuration as it is. To bring it back, \
                     commit (c) or discard the changes; the Home tab then offers it again."
                        .to_string(),
                ]);
                self.modal = Some(Modal::Message {
                    title: "The configuration was left as it is".to_string(),
                    text: lines.join("\n"),
                    error: false,
                });
                return;
            }
            Restore::Ready(undone) => undone,
        };
        let with_commit = self.config.git.commit != Policy::Never;
        let mut lines = Vec::new();
        if undone.is_empty() {
            lines.push(format!("The configuration's files are not at {label}."));
        } else {
            lines.push(format!(
                "The configuration still contains what {label} does not:"
            ));
            lines.push(String::new());
            lines.extend(
                undone
                    .iter()
                    .take(12)
                    .map(|commit| format!("  {}", commit.line())),
            );
            if undone.len() > 12 {
                lines.push(format!("  … and {} more", undone.len().saturating_sub(12)));
            }
        }
        lines.push(String::new());
        lines.push("If it stays like this, the next rebuild applies it again.".to_string());
        lines.push(format!(
            "Bring the files back to {label} too? {}",
            if with_commit {
                "This makes a new commit; the history keeps everything."
            } else {
                "The change is left uncommitted."
            }
        ));
        let message = with_commit
            .then(|| flow::restore_message(&self.ctx.target.name, commit, label, &undone));
        self.modal = Some(Modal::Confirm(Confirm {
            title: "Bring the configuration back too?".to_string(),
            lines,
            yes: Action::Job(Job::Restore {
                commit: commit.to_string(),
                label: label.to_string(),
                message,
            }),
            no: Action::Close,
            danger: false,
        }));
    }

    /// What follows once a generation or an older commit is in use.
    fn follow_back(&mut self, source: &Source) {
        if !self.ctx.is_git {
            return;
        }
        match source {
            Source::WorkingTree => {}
            Source::Commit(rev) => self.offer_restore(rev, &git::short(rev)),
            Source::Generation {
                number,
                commit: Some(commit),
            } => self.offer_restore(commit, &format!("generation {number}")),
            Source::Generation {
                number,
                commit: None,
            } => {
                self.modal = Some(Modal::Message {
                    title: "The configuration was left as it is".to_string(),
                    text: format!(
                        "No commit describes generation {number}: it was not built through \
                         Flaker, or with uncommitted changes.\n\nThe configuration's files stay \
                         as they are, so the next rebuild applies them again. To keep this \
                         system, edit them first (e), or bring back an older commit with \
                         `flaker restore <commit>`."
                    ),
                    error: false,
                });
            }
        }
    }

    fn offer_push(&mut self) {
        let has_remote = git::has_remote(&self.ctx.flake_dir).unwrap_or(false);
        if !has_remote {
            return;
        }
        match self.config.git.push {
            Policy::Never => {}
            Policy::Always => self.pending = Some(Job::Push),
            Policy::Ask => {
                let branch = self
                    .repo
                    .as_ref()
                    .and_then(|r| r.upstream.clone())
                    .unwrap_or_else(|| "the remote".to_string());
                self.modal = Some(Modal::Confirm(Confirm {
                    title: "Push".to_string(),
                    lines: vec![format!("Push the new commit to {branch}?")],
                    yes: Action::Job(Job::Push),
                    no: Action::Close,
                    danger: false,
                }));
            }
        }
    }

    fn start_clean(&mut self) {
        let config = &self.config;
        match nix::plan_clean(
            config.clean.keep,
            config.keep_since_seconds(),
            config.clean.home,
            config.clean.gcroots,
            config.clean.optimise,
        ) {
            Ok(plan) if plan.is_empty() && !plan.optimise => {
                let mut lines = plan.summary();
                lines.insert(0, "No old generations or GC roots to remove.".to_string());
                lines.push(String::new());
                lines.push("Collect garbage anyway?".to_string());
                self.modal = Some(Modal::Confirm(Confirm {
                    title: "Clean up".to_string(),
                    lines,
                    yes: Action::Job(Job::Clean(plan)),
                    no: Action::Close,
                    danger: false,
                }));
            }
            Ok(plan) => {
                let mut lines = plan.summary();
                lines.push(String::new());
                lines.push(format!(
                    "Keeps the newest {} and the current generation (set in [clean]).",
                    config.clean.keep
                ));
                self.modal = Some(Modal::Confirm(Confirm {
                    title: "Clean up".to_string(),
                    lines,
                    yes: Action::Job(Job::Clean(plan)),
                    no: Action::Close,
                    danger: true,
                }));
            }
            Err(error) => self.error("Cleanup unavailable", &error),
        }
    }

    // ---- Running jobs ------------------------------------------------------

    /// Execute a job on the real terminal. Called by the main loop.
    pub fn run_job(&self, job: &Job) -> Result<JobOutput> {
        let ctx = &self.ctx;
        Ok(match job {
            // Updating works without the remote; only pulling first is not possible.
            Job::Fetch(_) => match flow::fetch_status(ctx) {
                Ok(status) => JobOutput::Status(status),
                Err(error) => {
                    crate::term::warn(&format!(
                        "Fetch failed, continuing with the local lock: {error:#}"
                    ));
                    JobOutput::Done
                }
            },
            Job::FetchOnly => JobOutput::Status(flow::fetch_status(ctx)?),
            Job::Pull(_) | Job::PullOnly => {
                git::pull_fast_forward(&ctx.flake_dir, ctx.needs_sudo)?;
                JobOutput::Done
            }
            Job::Track(_, files) => {
                git::intent_to_add(&ctx.flake_dir, ctx.needs_sudo, files)?;
                JobOutput::Done
            }
            Job::Run(request) => {
                let changes = match &request.update {
                    Some(inputs) => flow::update_inputs(ctx, inputs)?,
                    None => Vec::new(),
                };
                if !request.build {
                    return Ok(JobOutput::Updated(changes));
                }
                let rev = match &request.rev {
                    Some(rev) => Some(git::resolve(&ctx.flake_dir, rev)?),
                    None => None,
                };
                if rev.is_none()
                    && !flow::check_cache(
                        ctx,
                        &self.config,
                        &ctx.target,
                        request.update.is_some(),
                        false,
                    )?
                {
                    return Ok(JobOutput::Updated(changes));
                }
                JobOutput::Built(Box::new(flow::build(
                    ctx,
                    &self.config,
                    &ctx.target,
                    rev.as_deref(),
                    changes,
                )?))
            }
            Job::Activate(built, mode) => {
                if let Some(warning) = flow::activate(ctx, built, *mode)? {
                    // Still on the real terminal: let the user read it before the TUI returns.
                    crate::term::warn(&warning);
                    let _ = crate::term::wait_enter();
                }
                JobOutput::Done
            }
            Job::Commit {
                message,
                scope,
                activated,
            } => JobOutput::Committed(flow::commit(ctx, message, *scope, activated.as_deref())?),
            Job::Restore {
                commit, message, ..
            } => JobOutput::Committed(flow::restore(ctx, commit, message.as_deref())?),
            Job::Push => JobOutput::Pushed(flow::push(ctx)?),
            Job::OpenGit => {
                crate::cli::open_git(ctx, &self.config)?;
                JobOutput::Done
            }
            Job::Edit(file) => {
                crate::cli::edit(ctx, &self.config, file.as_deref())?;
                JobOutput::Done
            }
            Job::Clean(plan) => {
                nix::execute_clean(plan)?;
                JobOutput::Done
            }
            Job::Search(scope, query) => {
                JobOutput::Found(crate::actions::search::search(ctx, *scope, query, false)?)
            }
            Job::Doctor => JobOutput::Report(crate::doctor::run(Ok(ctx), &self.config)),
        })
    }

    /// Continue a flow after its job ran.
    pub fn finish(&mut self, job: Job, result: Result<JobOutput>) {
        self.refresh();
        self.modal_scroll = 0;
        let output = match result {
            Ok(output) => output,
            Err(error) => {
                let title = match job {
                    Job::Run(Request { build: true, .. }) => {
                        "Build failed — the system is unchanged"
                    }
                    Job::Run(_) => "Update failed",
                    Job::Activate(..) => "Activation failed",
                    Job::Commit { .. } => "Commit failed",
                    Job::Restore { .. } => "The configuration was not brought back",
                    Job::Push => "Push failed",
                    Job::Fetch(_) | Job::FetchOnly => "Fetch failed",
                    Job::Pull(_) | Job::PullOnly => "Pull failed",
                    Job::Clean(_) => "Cleanup failed",
                    Job::Search(..) => "Search failed",
                    _ => "Error",
                };
                self.error(title, &error);
                return;
            }
        };
        match (job, output) {
            (Job::Fetch(request), JobOutput::Status(status)) if status.behind > 0 => {
                self.modal = Some(Modal::Confirm(Confirm {
                    title: "Behind upstream".to_string(),
                    lines: vec![
                        format!(
                            "{} has {} commit(s) you do not have yet.",
                            status.upstream.as_deref().unwrap_or("Upstream"),
                            status.behind
                        ),
                        "Pull them first (fast-forward only)?".to_string(),
                    ],
                    yes: Action::Job(Job::Pull(request.clone())),
                    no: Action::AfterSync(request),
                    danger: false,
                }));
            }
            (Job::Fetch(request) | Job::Pull(request), _) => self.after_sync(request),
            (Job::Track(request, _), _) => self.pending = Some(Job::Run(request)),
            (Job::Run(request), JobOutput::Built(built)) => {
                // Describes the files for a commit message, so only when built from them.
                self.last_built = (built.source == Source::WorkingTree).then(|| built.clone());
                self.modal = Some(Modal::Review(Review {
                    built,
                    mode: request.mode,
                    filter: Input::default(),
                    filtering: false,
                    scroll: 0,
                }));
            }
            (Job::Run(request), JobOutput::Updated(changes))
                if request.build && changes.is_empty() =>
            {
                self.toast("Not built");
            }
            (Job::Run(_), JobOutput::Updated(changes)) => {
                if changes.is_empty() {
                    self.toast("flake.lock is already up to date");
                } else {
                    self.modal = Some(Modal::LockReview(changes));
                }
            }
            (Job::Activate(built, mode), _) => {
                self.toast(format!("{} — {} done", built.target.display(), mode.verb()));
                if built.source == Source::WorkingTree {
                    let activated = Some(built.path.clone());
                    self.offer_commit(CommitScope::All, activated, &built.lock_changes);
                } else if mode != Activation::Test {
                    self.follow_back(&built.source);
                }
            }
            (Job::Commit { .. }, JobOutput::Committed(Some(head))) => {
                self.last_built = None;
                self.toast(format!("Committed {}", git::short(&head)));
                self.offer_push();
            }
            (Job::Restore { label, message, .. }, JobOutput::Committed(head)) => {
                self.last_built = None;
                self.toast(format!("The configuration is back at {label}"));
                if message.is_some() && head.is_some() {
                    self.offer_push();
                }
            }
            (Job::Commit { .. }, _) => self.toast("Nothing to commit"),
            (Job::Push, JobOutput::Pushed(true)) => self.toast("Pushed"),
            (Job::Push, _) => self.toast("No remote configured"),
            (Job::FetchOnly, JobOutput::Status(status)) => {
                self.toast(format!("Fetched: ↑{} ↓{}", status.ahead, status.behind))
            }
            (Job::PullOnly, _) => self.toast("Pulled"),
            (Job::Clean(_), _) => self.toast("Cleanup finished"),
            (Job::Doctor, JobOutput::Report(checks)) => {
                let failed = checks
                    .iter()
                    .any(|check| check.level == crate::doctor::Level::Fail);
                self.modal = Some(Modal::Message {
                    title: "Doctor".to_string(),
                    text: crate::doctor::text(&checks),
                    error: failed,
                });
            }
            (Job::Search(scope, query), JobOutput::Found(found)) => {
                self.modal = Some(Modal::Results {
                    query,
                    scope,
                    hits: found.hits,
                    notes: found.notes,
                    cursor: 0,
                });
            }
            _ => {}
        }
    }

    fn perform(&mut self, action: Action) {
        match action {
            Action::Job(job) => self.pending = Some(job),
            Action::AfterSync(request) => self.after_sync(request),
            Action::Close => {}
        }
    }

    // ---- Keys --------------------------------------------------------------

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != crossterm::event::KeyEventKind::Press {
            return;
        }
        if self
            .modal
            .as_ref()
            .is_some_and(|modal| Self::scrolls(modal) && !Self::answers(modal, key.code))
            && let Some(position) = self.scrolled(&key)
        {
            self.modal_scroll = position;
            return;
        }
        self.toast = None;
        if let Some(modal) = self.modal.take() {
            let position = std::mem::take(&mut self.modal_scroll);
            let was_confirm = matches!(modal, Modal::Confirm(_));
            self.handle_modal_key(modal, key);
            // A key without a meaning leaves the question and its position alone.
            if was_confirm && self.modal.is_some() {
                self.modal_scroll = position;
            }
            return;
        }
        self.handle_main_key(key);
    }

    /// Dialogs that show text which may be longer than the terminal.
    const fn scrolls(modal: &Modal) -> bool {
        matches!(
            modal,
            Modal::Confirm(_) | Modal::LockReview(_) | Modal::Message { .. } | Modal::Help
        )
    }

    /// Keys a dialog waits for win over navigation, whatever the key bindings say.
    const fn answers(modal: &Modal, code: KeyCode) -> bool {
        match modal {
            Modal::Confirm(_) => matches!(
                code,
                KeyCode::Char('y' | 'Y' | 'n' | 'N' | 'q') | KeyCode::Enter | KeyCode::Esc
            ),
            Modal::LockReview(_) => matches!(
                code,
                KeyCode::Char('s' | 'c' | 'q') | KeyCode::Enter | KeyCode::Esc
            ),
            _ => false,
        }
    }

    /// Where a navigation key moves the text of the open dialog; None for other keys.
    fn scrolled(&self, key: &KeyEvent) -> Option<usize> {
        let kb = &self.config.keybindings;
        let limit = self.modal_limit.get();
        let position = self.modal_scroll.min(limit);
        let next = if kb.is_down(key) {
            position.saturating_add(1)
        } else if kb.is_up(key) {
            position.saturating_sub(1)
        } else if kb.is_page_down(key) {
            position.saturating_add(10)
        } else if kb.is_page_up(key) {
            position.saturating_sub(10)
        } else if kb.is_home(key) {
            0
        } else if kb.is_end(key) {
            limit
        } else {
            return None;
        };
        Some(next.min(limit))
    }

    fn scroll_detail(&mut self, delta: isize) {
        let limit = self.detail_limit.get();
        self.detail_scroll = self
            .detail_scroll
            .min(limit)
            .saturating_add_signed(delta)
            .min(limit);
    }

    fn move_cursor(&mut self, delta: isize) {
        let section = self.section;
        let current = self.cursor(section);
        let next = current.saturating_add_signed(delta);
        self.set_cursor(section, next);
        if self.cursor(section) != current {
            self.update_detail();
        }
    }

    /// Software: moves to the next or previous group of packages.
    fn jump_group(&mut self, forward: bool) {
        if self.section != Section::Software {
            return;
        }
        let current = self.cursor(Section::Software);
        let kind_at = |index: usize| self.packages.get(index).map(|p| p.kind);
        let Some(kind) = kind_at(current) else {
            return;
        };
        let start_of = |index: usize| {
            let group = kind_at(index);
            (0..=index)
                .rev()
                .take_while(|i| kind_at(*i) == group)
                .last()
                .unwrap_or(index)
        };
        let target = if forward {
            (current..self.packages.len()).find(|i| kind_at(*i) != Some(kind))
        } else {
            let start = start_of(current);
            match start.checked_sub(1) {
                Some(previous) if start == current => Some(start_of(previous)),
                Some(_) => Some(start),
                None => Some(0),
            }
        };
        if let Some(target) = target {
            self.set_cursor(Section::Software, target);
            self.update_detail();
        }
    }

    fn select_section(&mut self, section: Section) {
        if self.sections().contains(&section) && self.section != section {
            self.section = section;
            self.update_detail();
        }
    }

    fn cycle_section(&mut self, forward: bool) {
        let sections = self.sections();
        let Some(index) = sections.iter().position(|s| *s == self.section) else {
            return;
        };
        let count = sections.len();
        let next = if forward {
            index.saturating_add(1) % count.max(1)
        } else {
            index.checked_sub(1).unwrap_or(count.saturating_sub(1))
        };
        if let Some(section) = sections.get(next) {
            self.select_section(*section);
        }
    }

    fn handle_main_key(&mut self, key: KeyEvent) {
        let kb = self.config.keybindings.clone();
        if kb.is_quit(&key) {
            self.should_quit = true;
            return;
        }
        if kb.is_up(&key) {
            return self.move_cursor(-1);
        }
        if kb.is_down(&key) {
            return self.move_cursor(1);
        }
        if kb.is_home(&key) {
            return self.move_cursor(isize::MIN / 2);
        }
        if kb.is_end(&key) {
            return self.move_cursor(isize::MAX / 2);
        }
        if kb.is_page_down(&key) {
            return self.scroll_detail(10);
        }
        if kb.is_page_up(&key) {
            return self.scroll_detail(-10);
        }
        if kb.is_select(&key) {
            return self.select_item();
        }
        match key.code {
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => self.cycle_section(true),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => self.cycle_section(false),
            KeyCode::Char(c @ '1'..='5') => {
                let index = usize::from(u8::try_from(c).unwrap_or(b'1').saturating_sub(b'1'));
                if let Some(section) = Section::ALL.get(index) {
                    self.select_section(*section);
                }
            }
            KeyCode::Char('J') => self.scroll_detail(1),
            KeyCode::Char('K') => self.scroll_detail(-1),
            KeyCode::Char('?') => self.modal = Some(Modal::Help),
            KeyCode::Char('s') => self.rebuild(Some(Activation::Switch)),
            KeyCode::Char('b') => self.rebuild(Some(Activation::Boot)),
            KeyCode::Char('t') => self.rebuild(Some(Activation::Test)),
            KeyCode::Char('B') => self.rebuild(None),
            KeyCode::Char('u') => self.update_inputs(false),
            KeyCode::Char('U') => self.update_inputs(true),
            KeyCode::Char('x') => self.start_clean(),
            KeyCode::Char('/') => {
                self.modal = Some(Modal::Prompt(
                    Prompt::Search(Scope::Packages),
                    Input::default(),
                ));
            }
            KeyCode::Char('!') => self.pending = Some(Job::Doctor),
            KeyCode::Char('r') | KeyCode::Char('R') => {
                self.refresh();
                self.toast("Refreshed");
            }
            KeyCode::Char('e') => {
                let file = match self.section {
                    Section::Changes => self.selected_change().map(|c| c.path.clone()),
                    _ => None,
                };
                self.pending = Some(Job::Edit(file));
            }
            KeyCode::Char(' ') if self.section == Section::Updates => self.toggle_mark(),
            KeyCode::Char(']') => self.jump_group(true),
            KeyCode::Char('[') => self.jump_group(false),
            KeyCode::Char('a') if self.section == Section::History => self.review_generation(),
            KeyCode::Char('o') => self.build_selected_commit(Some(Activation::Switch)),
            KeyCode::Char('d') => self.build_selected_commit(None),
            _ if self.repo.is_some() => self.handle_git_key(key.code),
            _ => {}
        }
    }

    fn handle_git_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('g') => self.pending = Some(Job::OpenGit),
            KeyCode::Char('c') => self.open_commit(CommitScope::All, None, &[]),
            KeyCode::Char('P') => self.pending = Some(Job::Push),
            KeyCode::Char('p') => self.pending = Some(Job::PullOnly),
            KeyCode::Char('f') => self.pending = Some(Job::FetchOnly),
            _ => {}
        }
    }

    /// Commit behind the selection: the history entry, or what built a generation.
    fn selected_rev(&self) -> Option<String> {
        match self.section {
            Section::History => self
                .selected_generation()
                .and_then(|g| self.journal_entry(g))
                .and_then(|e| e.commit.clone()),
            _ => None,
        }
    }

    fn build_selected_commit(&mut self, mode: Option<Activation>) {
        if self.section != Section::History {
            return;
        }
        match self.selected_rev() {
            Some(rev) => self.build_commit(rev, mode),
            None => self.toast("No commit is known for this generation"),
        }
    }

    fn card_action(&mut self, action: CardAction) {
        match action {
            CardAction::Update => self.update_inputs(false),
            CardAction::Apply => self.rebuild(Some(Activation::Switch)),
            CardAction::ShowChanges => self.select_section(Section::Changes),
            CardAction::ShowHistory => self.select_section(Section::History),
            CardAction::ShowUpdates => self.select_section(Section::Updates),
            CardAction::Clean => self.start_clean(),
            CardAction::Doctor => self.pending = Some(Job::Doctor),
            CardAction::Restore(commit) => self.offer_restore(&commit, &git::short(&commit)),
            CardAction::UseTarget(target) => {
                self.toast(format!("Managing {}", target.display()));
                self.ctx.target = target;
                self.refresh();
            }
            CardAction::Nothing => {}
        }
    }

    fn toggle_mark(&mut self) {
        if let Some((name, _)) = self.inputs.get(self.cursor(Section::Updates)) {
            let name = name.clone();
            if !self.marked.remove(&name) {
                self.marked.insert(name);
            }
            self.move_cursor(1);
            self.update_detail();
        }
    }

    fn select_item(&mut self) {
        match self.section {
            Section::Home => {
                if let Some(action) = self.selected_card().map(|card| card.action.clone()) {
                    self.card_action(action);
                }
            }
            Section::Updates => self.toggle_mark(),
            Section::Software => {
                if let Some(package) = self.selected_package() {
                    let list = match package.origin {
                        crate::dashboard::Origin::System => "environment.systemPackages",
                        crate::dashboard::Origin::Home => "home.packages",
                    };
                    self.modal = Some(Modal::Message {
                        title: package.name.clone(),
                        text: format!(
                            "{} is installed through {list}.\n\n\
                             To remove it, delete it from that list (e opens the configuration),\n\
                             then apply with s. Flaker shows what goes away before applying.",
                            package.name
                        ),
                        error: false,
                    });
                }
            }
            Section::History => self.review_generation(),
            Section::Changes => {
                self.pending = Some(Job::Edit(self.selected_change().map(|c| c.path.clone())))
            }
        }
    }

    fn handle_modal_key(&mut self, modal: Modal, key: KeyEvent) {
        let kb = self.config.keybindings.clone();
        let is_back = kb.is_back(&key);
        match modal {
            Modal::Confirm(confirm) => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => self.perform(confirm.yes),
                KeyCode::Char('n' | 'N') | KeyCode::Esc | KeyCode::Char('q') => {
                    self.perform(confirm.no);
                }
                _ => self.modal = Some(Modal::Confirm(confirm)),
            },
            Modal::Review(mut review) => {
                if review.filtering {
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => review.filtering = false,
                        _ => {
                            review.filter.handle_event(&Event::Key(key));
                            review.scroll = 0;
                        }
                    }
                    self.modal = Some(Modal::Review(review));
                    return;
                }
                let mode = match key.code {
                    KeyCode::Enter | KeyCode::Char('y') => review.mode,
                    KeyCode::Char('s') => Some(Activation::Switch),
                    KeyCode::Char('b') if review.built.target.kind == TargetKind::Nixos => {
                        Some(Activation::Boot)
                    }
                    KeyCode::Char('t') if review.built.target.kind == TargetKind::Nixos => {
                        Some(Activation::Test)
                    }
                    _ => None,
                };
                if let Some(mode) = mode {
                    if review.built.nothing_to_do(mode) {
                        self.toast("Already active — nothing to do");
                        // The files may still be ahead of a generation that is in use.
                        if mode != Activation::Test {
                            self.follow_back(&review.built.source);
                        }
                    } else {
                        self.pending = Some(Job::Activate(review.built, mode));
                    }
                    return;
                }
                let limit = self.modal_limit.get();
                review.scroll = review.scroll.min(limit);
                match key.code {
                    KeyCode::Char('/') => review.filtering = true,
                    KeyCode::Down | KeyCode::Char('j') => {
                        review.scroll = review.scroll.saturating_add(1).min(limit);
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        review.scroll = review.scroll.saturating_sub(1);
                    }
                    KeyCode::PageDown => {
                        review.scroll = review.scroll.saturating_add(10).min(limit);
                    }
                    KeyCode::PageUp => review.scroll = review.scroll.saturating_sub(10),
                    KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q' | 'n') => return,
                    _ => {}
                }
                self.modal = Some(Modal::Review(review));
            }
            Modal::LockReview(changes) => match key.code {
                KeyCode::Char('s') => self.rebuild(Some(Activation::Switch)),
                KeyCode::Char('c') if self.repo.is_some() => {
                    self.open_commit(CommitScope::LockOnly, None, &changes);
                }
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {}
                _ => self.modal = Some(Modal::LockReview(changes)),
            },
            Modal::Commit(mut dialog) => match key.code {
                KeyCode::Esc => self.toast("Not committed"),
                KeyCode::Enter => {
                    let subject = dialog.subject.value().trim().to_string();
                    if subject.is_empty() {
                        self.modal = Some(Modal::Commit(dialog));
                        return;
                    }
                    let message = if dialog.include_body && !dialog.body.is_empty() {
                        format!("{subject}\n\n{}", dialog.body)
                    } else {
                        subject
                    };
                    self.pending = Some(Job::Commit {
                        message,
                        scope: dialog.scope,
                        activated: dialog.activated,
                    });
                }
                KeyCode::Tab => {
                    dialog.include_body = !dialog.include_body;
                    self.modal = Some(Modal::Commit(dialog));
                }
                _ => {
                    if kb.is_clear_input(&key) {
                        dialog.subject.reset();
                    } else {
                        dialog.subject.handle_event(&Event::Key(key));
                    }
                    self.modal = Some(Modal::Commit(dialog));
                }
            },
            Modal::Prompt(prompt, mut input) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let value = input.value().trim().to_string();
                    if !value.is_empty() {
                        match prompt {
                            Prompt::Search(scope) => self.pending = Some(Job::Search(scope, value)),
                        }
                    }
                }
                KeyCode::Tab => {
                    let Prompt::Search(scope) = prompt;
                    self.modal = Some(Modal::Prompt(Prompt::Search(scope.toggled()), input));
                }
                _ => {
                    if kb.is_clear_input(&key) {
                        input.reset();
                    } else {
                        input.handle_event(&Event::Key(key));
                    }
                    self.modal = Some(Modal::Prompt(prompt, input));
                }
            },
            Modal::Results {
                query,
                scope,
                hits,
                notes,
                mut cursor,
            } => {
                if is_back || matches!(key.code, KeyCode::Char('q')) {
                    return;
                }
                if kb.is_down(&key) {
                    cursor = cursor.saturating_add(1).min(hits.len().saturating_sub(1));
                } else if kb.is_up(&key) {
                    cursor = cursor.saturating_sub(1);
                } else if kb.is_page_down(&key) {
                    cursor = cursor.saturating_add(10).min(hits.len().saturating_sub(1));
                } else if kb.is_page_up(&key) {
                    cursor = cursor.saturating_sub(10);
                } else if key.code == KeyCode::Char('/') {
                    self.modal = Some(Modal::Prompt(Prompt::Search(scope), Input::new(query)));
                    return;
                }
                self.modal = Some(Modal::Results {
                    query,
                    scope,
                    hits,
                    notes,
                    cursor,
                });
            }
            // Any other key closes these; scrolling is handled before.
            Modal::Message { .. } | Modal::Help => {}
        }
    }
}
