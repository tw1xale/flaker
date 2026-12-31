//! Steps shared by the command line and the TUI: update, build, compare, activate, commit.
//!
//! Each step is a plain function; the caller decides what to ask between steps.
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::actions::lock::{self, InputChange};
use crate::actions::nix::{
    self, Activation, ClosureDiffItem, DiffKind, Generation, SystemClosureDiff,
};
use crate::actions::{FlakeContext, Target, TargetKind, git, sudo_prefix};
use crate::config::Config;
use crate::state::Entry;

/// What a closure was made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The files as they are now, committed or not.
    WorkingTree,
    /// A commit, built without touching the files.
    Commit(String),
    /// A generation that exists already.
    Generation {
        number: u64,
        /// The commit that describes it completely, when one is recorded.
        commit: Option<String>,
    },
}

/// A finished build waiting for a decision.
#[derive(Debug, Clone)]
pub struct Built {
    pub target: Target,
    pub path: PathBuf,
    pub source: Source,
    pub diff: Result<SystemClosureDiff, String>,
    pub lock_changes: Vec<InputChange>,
    /// Whether the machine starts with this closure already.
    pub is_default: bool,
    /// Commits that going back undid and that this build contains again.
    pub brings_back: Vec<git::Commit>,
}

impl Built {
    pub fn is_identical(&self) -> bool {
        self.diff
            .as_ref()
            .is_ok_and(|diff| diff.is_identical_closure)
    }

    pub fn items(&self) -> &[ClosureDiffItem] {
        self.diff.as_ref().map_or(&[], |diff| diff.items.as_slice())
    }

    /// Whether activating would change nothing.
    ///
    /// A closure that merely runs, after `test` or because an older generation was chosen
    /// in the boot menu, still has to be switched to: the next boot would drop it.
    pub fn nothing_to_do(&self, mode: Activation) -> bool {
        self.is_identical()
            && match mode {
                Activation::Switch => self.is_default,
                Activation::Boot => false,
                Activation::Test => true,
            }
    }

    /// One line about a closure that is the running one already.
    pub const fn identical_text(&self) -> &'static str {
        if self.is_default {
            "Identical to what is active now — nothing to activate"
        } else {
            "Identical to what is running, but only until the next reboot — switch keeps it"
        }
    }
}

/// An existing generation as something to activate, compared with what runs now.
pub fn from_generation(target: &Target, generation: &Generation, entry: Option<&Entry>) -> Built {
    let diff = match nix::current_closure(target.kind) {
        Some(before) => compare(&before, &generation.store_path, target),
        None => Err("Nothing is active".to_string()),
    };
    Built {
        target: target.clone(),
        path: generation.store_path.clone(),
        source: Source::Generation {
            number: generation.number,
            commit: entry
                .filter(|entry| !entry.dirty)
                .and_then(|entry| entry.commit.clone()),
        },
        diff,
        lock_changes: Vec::new(),
        is_default: nix::is_default(target.kind, &generation.store_path),
        brings_back: Vec::new(),
    }
}

/// How to undo an update whose build was not wanted or failed.
pub fn undo_update_hint(ctx: &FlakeContext) -> String {
    if ctx.is_git {
        format!(
            "flake.lock stays updated: build again later, or undo with `{}git -C {} restore flake.lock`",
            sudo_prefix(ctx.needs_sudo),
            ctx.flake_dir.display()
        )
    } else {
        "flake.lock stays updated: build again later".to_string()
    }
}

/// Update inputs (all when `inputs` is empty) and report what changed in the lock.
pub fn update_inputs(ctx: &FlakeContext, inputs: &[String]) -> Result<Vec<InputChange>> {
    let old = lock::read_lock(&ctx.flake_dir)?;
    nix::flake_update(ctx, inputs)?;
    let new = lock::read_lock(&ctx.flake_dir)?;
    Ok(lock::diff_locks(&old, &new))
}

/// Compare two closures of a target kind, keeping a failure as text for display.
pub fn compare(before: &Path, after: &Path, target: &Target) -> Result<SystemClosureDiff, String> {
    nix::closure_diff(before, after, target.kind).map_err(|error| format!("{error:#}"))
}

/// Show what a build downloads and compiles, as configured by `general.cache_check`.
///
/// Returns false when packages would be compiled locally and the user declines.
pub fn check_cache(
    ctx: &FlakeContext,
    config: &Config,
    target: &Target,
    after_update: bool,
    yes: bool,
) -> Result<bool> {
    use crate::config::CacheCheck;
    use crate::term::{Tone, paint};
    let wanted = match config.general.cache_check {
        CacheCheck::Always => true,
        CacheCheck::Update => after_update,
        CacheCheck::Never => false,
    };
    if !wanted {
        return Ok(true);
    }
    let plan = match nix::dry_run(ctx, target, None) {
        Ok(plan) => plan,
        // The real build reports evaluation errors with full output.
        Err(error) => {
            crate::term::warn(&format!("{error:#}"));
            return Ok(true);
        }
    };
    let packages = plan.packages();
    if plan.build.is_empty() && plan.fetch_count == 0 {
        crate::term::info("Everything is already in the store");
        return Ok(true);
    }
    println!("{}", paint("Binary cache", Tone::Bold));
    if plan.fetch_count > 0 {
        println!(
            "  download {} path(s){}",
            plan.fetch_count,
            plan.fetch_size
                .as_ref()
                .map(|size| format!(", {size}"))
                .unwrap_or_default()
        );
    }
    println!(
        "  build {} derivation(s), {} of them packages",
        plan.build.len(),
        packages.len()
    );
    for name in packages.iter().take(15) {
        println!("    {} {name}", paint("⚙", Tone::Yellow));
    }
    if packages.len() > 15 {
        println!("    … and {} more", packages.len().saturating_sub(15));
    }
    println!();
    if packages.is_empty() || yes {
        return Ok(true);
    }
    crate::term::confirm(
        &format!(
            "{} package(s) are not in the cache and compile here. Build anyway?",
            packages.len()
        ),
        true,
        None,
    )
}

/// Build a target and compare it with what is in use now.
pub fn build(
    ctx: &FlakeContext,
    config: &Config,
    target: &Target,
    rev: Option<&str>,
    lock_changes: Vec<InputChange>,
) -> Result<Built> {
    let nom = nix::nom_program(config.general.nom);
    let path = nix::build(ctx, target, rev, nom.as_deref()).map_err(|error| {
        if lock_changes.is_empty() {
            error
        } else {
            anyhow::anyhow!("{error:#}\n  hint: {}", undo_update_hint(ctx))
        }
    })?;
    let before = nix::current_closure(target.kind);
    let diff = match &before {
        Some(before) => compare(before, &path, target),
        None => Err("Nothing is active yet for this configuration".to_string()),
    };
    let (source, brings_back) = match rev {
        Some(rev) => (Source::Commit(rev.to_string()), Vec::new()),
        None => (Source::WorkingTree, undone_commits(ctx, target.kind)),
    };
    Ok(Built {
        target: target.clone(),
        is_default: nix::is_default(target.kind, &path),
        path,
        source,
        diff,
        lock_changes,
        brings_back,
    })
}

/// Activate a build and note in the journal which commit it came from.
/// Returns a warning when activation partly failed.
pub fn activate(ctx: &FlakeContext, built: &Built, mode: Activation) -> Result<Option<String>> {
    let warning = nix::activate(ctx, &built.target, &built.path, mode)?;
    let (commit, dirty) = match &built.source {
        Source::Commit(rev) => (Some(rev.clone()), false),
        Source::WorkingTree if ctx.is_git => (
            git::head(&ctx.flake_dir).ok().flatten(),
            git::has_uncommitted_changes(&ctx.flake_dir).unwrap_or(true),
        ),
        Source::WorkingTree => (None, false),
        // What built it is on record already, or unknown; HEAD has nothing to do with it.
        Source::Generation { .. } => return Ok(warning),
    };
    let entry = Entry {
        store_path: built.path.display().to_string(),
        time: crate::timefmt::now(),
        target: built.target.display(),
        mode: mode.verb().to_string(),
        commit,
        dirty,
        summary: package_summary(built.items(), 60),
    };
    if let Err(error) = crate::state::append(&entry) {
        crate::term::warn(&format!("Could not update the Flaker history: {error:#}"));
    }
    Ok(warning)
}

fn item_text(item: &ClosureDiffItem) -> String {
    let version = |v: &Option<String>| v.clone().unwrap_or_default();
    match item.kind {
        DiffKind::Added => format!("+{}", item.package),
        DiffKind::Removed => format!("-{}", item.package),
        DiffKind::Updated => format!(
            "{} {} → {}",
            item.package,
            version(&item.before_version),
            version(&item.after_version)
        ),
        DiffKind::Rebuilt => format!("{} (rebuilt)", item.package),
    }
}

/// Short list such as `firefox 133 → 134, +htop, -vlc`, at most `width` characters.
pub fn package_summary(items: &[ClosureDiffItem], width: usize) -> String {
    let mut ordered: Vec<&ClosureDiffItem> = items
        .iter()
        .filter(|item| item.kind != DiffKind::Rebuilt)
        .collect();
    ordered.sort_by_key(|item| match item.kind {
        DiffKind::Updated => 0,
        DiffKind::Added => 1,
        DiffKind::Removed => 2,
        DiffKind::Rebuilt => 3,
    });
    let mut summary = String::new();
    for (shown, item) in ordered.iter().enumerate() {
        let text = item_text(item);
        let separator = if summary.is_empty() { "" } else { ", " };
        let remaining = ordered.len().saturating_sub(shown);
        let tail = format!(", +{remaining} more");
        let needed = summary
            .chars()
            .count()
            .saturating_add(separator.len())
            .saturating_add(text.chars().count())
            .saturating_add(tail.len());
        if needed > width && !summary.is_empty() {
            summary.push_str(&tail);
            return summary;
        }
        summary.push_str(separator);
        summary.push_str(&text);
    }
    summary
}

/// Commit message proposed after an operation, editable by the user.
pub fn suggested_message(
    built: Option<&Built>,
    lock_changes: &[InputChange],
    host: &str,
) -> String {
    let items = built.map(Built::items).unwrap_or_default();
    let mut message = if lock_changes.is_empty() {
        let summary = package_summary(items, 60);
        if summary.is_empty() {
            format!("{host}: rebuild")
        } else {
            format!("{host}: {summary}")
        }
    } else {
        lock::commit_message("flake", lock_changes)
    };
    let details: Vec<String> = items
        .iter()
        .filter(|item| item.kind != DiffKind::Rebuilt)
        .take(40)
        .map(item_text)
        .collect();
    if !details.is_empty() {
        message.push_str("\n\nPackages:\n");
        for line in details {
            message.push_str("  ");
            message.push_str(&line);
            message.push('\n');
        }
    }
    message.trim_end().to_string()
}

/// What a commit offered now would contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitScope {
    /// Everything in the working tree: it is what was built.
    All,
    /// Only `flake.lock`, after an update without a rebuild.
    LockOnly,
}

/// Files the commit would include, for showing before asking.
pub fn commit_files(ctx: &FlakeContext, scope: CommitScope) -> Result<Vec<String>> {
    if !ctx.is_git {
        return Ok(Vec::new());
    }
    let status = git::status(&ctx.flake_dir)?;
    Ok(status
        .changes
        .into_iter()
        .filter(|change| scope == CommitScope::All || change.path == "flake.lock")
        .map(|change| format!("{} {}", change.code, change.path))
        .collect())
}

/// Commit and link the activated closure to the new commit. Returns the new HEAD.
pub fn commit(
    ctx: &FlakeContext,
    message: &str,
    scope: CommitScope,
    activated: Option<&Path>,
) -> Result<Option<String>> {
    let committed = match scope {
        CommitScope::All => git::commit_all(&ctx.flake_dir, ctx.needs_sudo, message)?,
        CommitScope::LockOnly => {
            git::commit_changes(&ctx.flake_dir, ctx.needs_sudo, message, "flake.lock")?
        }
    };
    if !committed {
        return Ok(None);
    }
    let head = git::head(&ctx.flake_dir)?.context("The new commit cannot be found")?;
    if let Some(path) = activated {
        let entry = Entry {
            store_path: path.display().to_string(),
            commit: Some(head.clone()),
            dirty: scope == CommitScope::LockOnly
                || git::has_uncommitted_changes(&ctx.flake_dir).unwrap_or(true),
            ..Entry::default()
        };
        if let Err(error) = crate::state::append(&entry) {
            crate::term::warn(&format!("Could not update the Flaker history: {error:#}"));
        }
    }
    Ok(Some(head))
}

/// How the configuration relates to the closure in use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Drift {
    /// The files describe exactly this closure.
    pub matches: bool,
    /// Commits the closure does not contain, newest first.
    pub pending: Vec<git::Commit>,
    /// Some of those were in use before: the system went back, the files did not.
    pub went_back: bool,
}

/// Compare the configuration with the closure a journal entry describes.
/// None when no commit describes it or the commit is gone.
pub fn drift(ctx: &FlakeContext, journal: &HashMap<String, Entry>, entry: &Entry) -> Option<Drift> {
    let commit = entry.commit.as_deref().filter(|_| !entry.dirty)?;
    let since = git::since(&ctx.flake_dir, commit).ok()?;
    let went_back = since.commits.iter().any(|pending| {
        journal.values().any(|other| {
            other.store_path != entry.store_path
                && !other.dirty
                && other.mode != Activation::Test.verb()
                && other.commit.as_deref() == Some(pending.hash.as_str())
        })
    });
    Some(Drift {
        matches: since.matches,
        pending: since.commits,
        went_back,
    })
}

/// The journal entry of the closure the machine starts with.
pub fn default_entry(journal: &HashMap<String, Entry>, kind: TargetKind) -> Option<&Entry> {
    journal.get(&nix::default_closure(kind)?.display().to_string())
}

/// Commits that building the working tree would bring back after the system went back.
fn undone_commits(ctx: &FlakeContext, kind: TargetKind) -> Vec<git::Commit> {
    if !ctx.is_git {
        return Vec::new();
    }
    let journal = crate::state::load();
    default_entry(&journal, kind)
        .and_then(|entry| drift(ctx, &journal, entry))
        .filter(|drift| drift.went_back)
        .map(|drift| drift.pending)
        .unwrap_or_default()
}

/// What it takes to make the configuration's files those of a commit again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restore {
    /// They are already.
    Matches,
    /// These uncommitted files would be overwritten, so nothing is touched.
    Blocked(Vec<String>),
    /// Possible; undoes these commits, newest first.
    Ready(Vec<git::Commit>),
}

pub fn plan_restore(ctx: &FlakeContext, commit: &str) -> Result<Restore> {
    // The journal is shared by all configurations, and history can have been rewritten.
    git::resolve(&ctx.flake_dir, commit).with_context(|| {
        format!(
            "Commit {} is not in {}",
            git::short(commit),
            ctx.flake_dir.display()
        )
    })?;
    let since = git::since(&ctx.flake_dir, commit)?;
    if since.matches {
        return Ok(Restore::Matches);
    }
    let blockers = git::restore_blockers(&ctx.flake_dir, commit)?;
    Ok(if blockers.is_empty() {
        Restore::Ready(since.commits)
    } else {
        Restore::Blocked(blockers)
    })
}

/// Commit message for bringing the files back, listing what that undoes.
pub fn restore_message(host: &str, commit: &str, label: &str, undone: &[git::Commit]) -> String {
    let mut message = format!("{host}: go back to {label}");
    let short = git::short(commit);
    if !label.contains(&short) {
        message.push_str(&format!(" ({short})"));
    }
    if !undone.is_empty() {
        message.push_str("\n\nUndoes:");
        for commit in undone.iter().take(40) {
            message.push_str(&format!("\n  {}", commit.line()));
        }
        if undone.len() > 40 {
            message.push_str(&format!(
                "\n  … and {} more",
                undone.len().saturating_sub(40)
            ));
        }
    }
    message
}

/// Make the configuration's files those of `commit` again. With a message this becomes a
/// new commit, whose hash is returned; history is never rewritten.
pub fn restore(ctx: &FlakeContext, commit: &str, message: Option<&str>) -> Result<Option<String>> {
    // Files may have changed since the user was asked.
    match plan_restore(ctx, commit)? {
        Restore::Matches => return Ok(None),
        Restore::Blocked(files) => bail!(
            "Uncommitted changes would be lost, so nothing was touched: {}",
            files.join(", ")
        ),
        Restore::Ready(_) => {}
    }
    git::restore_files(&ctx.flake_dir, ctx.needs_sudo, commit)?;
    let Some(message) = message else {
        return Ok(None);
    };
    git::git_commit_paths(&ctx.flake_dir, ctx.needs_sudo, message, &[".".to_string()])
        .context("The files are back, but committing them failed")?;
    git::head(&ctx.flake_dir)
}

/// Push when a remote exists. Returns false when there is nowhere to push.
pub fn push(ctx: &FlakeContext) -> Result<bool> {
    git::git_push(&ctx.flake_dir, ctx.needs_sudo)
}

/// Fetch (when an upstream is configured) and report how far the branch is behind.
pub fn fetch_status(ctx: &FlakeContext) -> Result<git::RepoStatus> {
    let status = git::status(&ctx.flake_dir)?;
    if status.upstream.is_none() {
        return Ok(status);
    }
    git::fetch(&ctx.flake_dir, ctx.needs_sudo)?;
    git::status(&ctx.flake_dir)
}

/// New files Nix will not see because Git does not track them.
pub fn untracked_files(ctx: &FlakeContext) -> Vec<String> {
    if !ctx.is_git {
        return Vec::new();
    }
    git::status(&ctx.flake_dir)
        .map(|status| status.untracked())
        .unwrap_or_default()
}

/// Whether a commit question makes sense now.
pub fn has_changes(ctx: &FlakeContext) -> bool {
    ctx.is_git && git::has_uncommitted_changes(&ctx.flake_dir).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(package: &str, kind: DiffKind) -> ClosureDiffItem {
        ClosureDiffItem {
            package: package.to_string(),
            before_version: Some("1".to_string()),
            after_version: Some("2".to_string()),
            size_delta: None,
            kind,
            raw: String::new(),
            because: Vec::new(),
            roots: None,
        }
    }

    #[test]
    fn summary_orders_updates_first_and_truncates() {
        let items = [
            item("htop", DiffKind::Added),
            item("firefox", DiffKind::Updated),
            item("vlc", DiffKind::Removed),
            item("bash", DiffKind::Rebuilt),
        ];
        assert_eq!(package_summary(&items, 80), "firefox 1 → 2, +htop, -vlc");
        assert_eq!(package_summary(&items, 20), "firefox 1 → 2, +2 more");
    }

    #[test]
    fn a_running_closure_is_only_settled_when_the_machine_also_starts_with_it() {
        let mut built = Built {
            target: Target::nixos("box"),
            path: PathBuf::from("/nix/store/x"),
            source: Source::WorkingTree,
            diff: Ok(SystemClosureDiff {
                items: Vec::new(),
                is_identical_closure: true,
                size: None,
            }),
            lock_changes: Vec::new(),
            is_default: false,
            brings_back: Vec::new(),
        };
        // As after `flaker test`: switching has to make it permanent.
        assert!(!built.nothing_to_do(Activation::Switch));
        assert!(built.nothing_to_do(Activation::Test));
        built.is_default = true;
        assert!(built.nothing_to_do(Activation::Switch));
        assert!(!built.nothing_to_do(Activation::Boot));
        built.diff = Err("unknown".to_string());
        assert!(!built.nothing_to_do(Activation::Switch));
    }

    #[test]
    fn restore_messages_say_where_to_and_what_is_undone() {
        let undone = [git::Commit {
            hash: "bbbbbbb0000".to_string(),
            subject: "box: +discord".to_string(),
        }];
        assert_eq!(
            restore_message("box", "aaaaaaa0000", "generation 972", &undone),
            "box: go back to generation 972 (aaaaaaa)\n\nUndoes:\n  bbbbbbb box: +discord"
        );
        assert_eq!(
            restore_message("box", "aaaaaaa0000", "aaaaaaa", &[]),
            "box: go back to aaaaaaa"
        );
    }

    #[test]
    fn rebuild_message_names_host_and_packages() {
        let built = Built {
            target: Target::nixos("box"),
            path: PathBuf::from("/nix/store/x"),
            source: Source::WorkingTree,
            diff: Ok(SystemClosureDiff {
                items: vec![item("firefox", DiffKind::Updated)],
                is_identical_closure: false,
                size: None,
            }),
            lock_changes: Vec::new(),
            is_default: false,
            brings_back: Vec::new(),
        };
        let message = suggested_message(Some(&built), &[], "box");
        assert!(message.starts_with("box: firefox 1 → 2\n\nPackages:\n  firefox 1 → 2"));
        assert_eq!(suggested_message(None, &[], "box"), "box: rebuild");
    }
}
