//! Steps shared by the command line and the TUI: update, build, compare, activate, commit.
//!
//! Each step is a plain function; the caller decides what to ask between steps.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::actions::lock::{self, InputChange};
use crate::actions::nix::{self, Activation, ClosureDiffItem, DiffKind, SystemClosureDiff};
use crate::actions::{FlakeContext, Target, git};
use crate::config::Config;

/// A finished build waiting for a decision.
#[derive(Debug, Clone)]
pub struct Built {
    pub target: Target,
    pub path: PathBuf,
    /// Revision the build came from; None for the working tree.
    pub rev: Option<String>,
    pub diff: Result<SystemClosureDiff, String>,
    pub lock_changes: Vec<InputChange>,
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

/// Build a target and compare it with what is in use now.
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

pub fn build(
    ctx: &FlakeContext,
    config: &Config,
    target: &Target,
    rev: Option<&str>,
    lock_changes: Vec<InputChange>,
) -> Result<Built> {
    let nom = nix::nom_program(config.general.nom);
    let path = nix::build(ctx, target, rev, nom.as_deref())?;
    let before = nix::current_closure(target.kind);
    let diff = match &before {
        Some(before) => compare(before, &path, target),
        None => Err("Nothing is active yet for this configuration".to_string()),
    };
    Ok(Built {
        target: target.clone(),
        path,
        rev: rev.map(str::to_string),
        diff,
        lock_changes,
    })
}

/// Activate a build and note in the journal which commit it came from.
/// Activate a build and record it. Returns a warning when activation partly failed.
pub fn activate(ctx: &FlakeContext, built: &Built, mode: Activation) -> Result<Option<String>> {
    let warning = nix::activate(ctx, &built.target, &built.path, mode)?;
    let (commit, dirty) = match (&built.rev, ctx.is_git) {
        (Some(rev), _) => (Some(rev.clone()), false),
        (None, true) => (
            git::head(&ctx.flake_dir).ok().flatten(),
            git::has_uncommitted_changes(&ctx.flake_dir).unwrap_or(true),
        ),
        (None, false) => (None, false),
    };
    let entry = crate::state::Entry {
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
        let entry = crate::state::Entry {
            store_path: path.display().to_string(),
            commit: Some(head.clone()),
            dirty: scope == CommitScope::LockOnly
                || git::has_uncommitted_changes(&ctx.flake_dir).unwrap_or(true),
            ..crate::state::Entry::default()
        };
        if let Err(error) = crate::state::append(&entry) {
            crate::term::warn(&format!("Could not update the Flaker history: {error:#}"));
        }
    }
    Ok(Some(head))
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
    fn rebuild_message_names_host_and_packages() {
        let built = Built {
            target: Target::nixos("box"),
            path: PathBuf::from("/nix/store/x"),
            rev: None,
            diff: Ok(SystemClosureDiff {
                items: vec![item("firefox", DiffKind::Updated)],
                is_identical_closure: false,
                size: None,
            }),
            lock_changes: Vec::new(),
        };
        let message = suggested_message(Some(&built), &[], "box");
        assert!(message.starts_with("box: firefox 1 → 2\n\nPackages:\n  firefox 1 → 2"));
        assert_eq!(suggested_message(None, &[], "box"), "box: rebuild");
    }
}
