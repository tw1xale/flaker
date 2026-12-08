use crate::actions::{make_cmd, make_cmd_with_config, run_silent, run_visible};
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::{Command, Output};

fn read_command(dir: &Path) -> Command {
    make_cmd("git", dir, false)
}

fn checked_output(dir: &Path, args: &[&str]) -> Result<Output> {
    let output = run_silent(read_command(dir).args(args))?;
    check_output(&output, args.first().copied().unwrap_or("command"))?;
    Ok(output)
}

fn check_output(output: &Output, operation: &str) -> Result<()> {
    if !output.status.success() {
        bail!(
            "git {operation} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn diff_status(output: &Output) -> Result<bool> {
    match output.status.code() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => {
            check_output(output, "diff")?;
            bail!("git diff returned an unexpected status")
        }
    }
}

/// Identity the invoking user would commit with, so sudo commits are not authored by root.
fn user_identity(dir: &Path) -> Result<Vec<(&'static str, String)>> {
    let mut identity = Vec::new();
    for key in ["user.name", "user.email"] {
        let output = run_silent(read_command(dir).args(["config", "--get", key]))?;
        match output.status.code() {
            Some(0) => {
                let value = String::from_utf8(output.stdout)
                    .with_context(|| format!("Git {key} is not UTF-8"))?;
                let value = value.trim();
                if !value.is_empty() {
                    identity.push((key, value.to_string()));
                }
            }
            Some(1) => {}
            _ => check_output(&output, "config")?,
        }
    }
    Ok(identity)
}

fn git_command(dir: &Path, needs_sudo: bool) -> Result<Command> {
    if needs_sudo {
        Ok(make_cmd_with_config("git", dir, true, &user_identity(dir)?))
    } else {
        Ok(make_cmd("git", dir, false))
    }
}

fn mutation(dir: &Path, needs_sudo: bool, args: &[&str], title: &str) -> Result<()> {
    let mut command = git_command(dir, needs_sudo)?;
    command.args(args);
    let prefix = if needs_sudo { "sudo " } else { "" };
    let status = run_visible(
        title,
        &format!("{prefix}git {}", args.join(" ")),
        &mut command,
    )?;
    if !status.success() {
        bail!("git {} exited with status {status}", args.join(" "));
    }
    Ok(())
}

/// Stage exactly the supplied literal path, including a tracked deletion.
pub fn git_add(dir: &Path, needs_sudo: bool, path: &str) -> Result<()> {
    mutation(
        dir,
        needs_sudo,
        &["--literal-pathspecs", "add", "-A", "--", path],
        "STAGING CHANGES",
    )
}

/// Only diff exit 1 indicates a change; other failures must stop the workflow.
#[cfg(test)]
pub fn has_staged_changes(dir: &Path) -> Result<bool> {
    let output = run_silent(read_command(dir).args(["diff", "--cached", "--quiet"]))?;
    diff_status(&output)
}

/// Include staged, unstaged and untracked changes, propagating repository errors.
pub fn has_uncommitted_changes(dir: &Path) -> Result<bool> {
    let output = checked_output(
        dir,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    Ok(!output.stdout.is_empty())
}

/// Check only a literal path, so unrelated edits cannot trigger a restore commit.
pub fn path_has_changes(dir: &Path, path: &str) -> Result<bool> {
    let output = checked_output(
        dir,
        &[
            "--literal-pathspecs",
            "status",
            "--porcelain=v1",
            "-z",
            "--",
            path,
        ],
    )?;
    Ok(!output.stdout.is_empty())
}

pub fn ensure_clean(dir: &Path) -> Result<()> {
    if has_uncommitted_changes(dir)? {
        bail!(
            "Commit or save your local changes before restoring or rewriting history. No files were changed."
        );
    }
    Ok(())
}

/// Protect existing edits to a path while allowing unrelated staged work.
pub fn ensure_path_clean(dir: &Path, path: &str) -> Result<()> {
    let output = checked_output(
        dir,
        &[
            "--literal-pathspecs",
            "status",
            "--porcelain=v1",
            "-z",
            "--",
            path,
        ],
    )?;
    if !output.stdout.is_empty() {
        bail!("Save the existing changes to '{path}' before updating it. No files were changed.");
    }
    Ok(())
}

/// Stage and commit the selected scope, leaving unrelated index entries untouched.
/// Return false only when this scope has no changes relative to HEAD.
pub fn commit_changes(dir: &Path, needs_sudo: bool, message: &str, path: &str) -> Result<bool> {
    git_add(dir, needs_sudo, path)?;
    let output = run_silent(read_command(dir).args([
        "--literal-pathspecs",
        "diff",
        "--cached",
        "--quiet",
        "--",
        path,
    ]))?;
    if !diff_status(&output)? {
        return Ok(false);
    }
    git_commit_paths(dir, needs_sudo, message, &[path.to_string()])?;
    Ok(true)
}

/// Preserve unrelated staged and unstaged changes during a scoped commit.
pub fn git_commit_paths(
    dir: &Path,
    needs_sudo: bool,
    message: &str,
    paths: &[String],
) -> Result<()> {
    if paths.is_empty() {
        bail!("No paths were selected for the commit");
    }
    let mut args = vec![
        "--literal-pathspecs",
        "commit",
        "--only",
        "-m",
        message,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    mutation(dir, needs_sudo, &args, "COMMITTING SELECTED FILES")
}

pub fn has_remote(dir: &Path) -> Result<bool> {
    let output = checked_output(dir, &["remote"])?;
    Ok(!output.stdout.is_empty())
}

/// Respect tracking, pushRemote and refspec settings instead of assuming origin.
pub fn git_push(dir: &Path, needs_sudo: bool, force: bool) -> Result<bool> {
    if !has_remote(dir)? {
        return Ok(false);
    }
    let args = if force {
        vec!["push", "--force-with-lease"]
    } else {
        vec!["push"]
    };
    mutation(dir, needs_sudo, &args, "PUSHING TO REMOTE REPOSITORY")?;
    Ok(true)
}

/// Bound synchronous history loading to keep filtering responsive.
pub fn get_recent_commits(dir: &Path) -> Result<Vec<String>> {
    let output = checked_output(
        dir,
        &[
            "log",
            "-n",
            "200",
            "--color=never",
            "--format=%h%x1f%cr%x1f%s",
        ],
    )?;
    let stdout = String::from_utf8(output.stdout).context("Commit history is not UTF-8")?;
    Ok(stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\x1f');
            let hash = parts.next()?;
            let date = parts.next()?;
            let message = parts.next()?;
            Some(format!("{hash} │ {date:<14} │ {message}"))
        })
        .collect())
}

/// Unstaged and staged diffs, followed by a list of untracked files Nix cannot see yet.
pub fn get_diff(dir: &Path) -> Result<String> {
    let unstaged = checked_output(dir, &["diff", "--color=never", "--", "."])?;
    let staged = checked_output(dir, &["diff", "--cached", "--color=never", "--", "."])?;
    let untracked = checked_output(
        dir,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ],
    )?;
    let mut combined = String::from_utf8(unstaged.stdout).context("Working diff is not UTF-8")?;
    if !combined.is_empty() && !staged.stdout.is_empty() {
        combined.push('\n');
    }
    combined.push_str(&String::from_utf8(staged.stdout).context("Staged diff is not UTF-8")?);
    let untracked = nul_paths(&untracked.stdout)?;
    if !untracked.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str("Untracked files (staged on commit):\n");
        for path in untracked {
            combined.push_str("  ");
            combined.push_str(&path);
            combined.push('\n');
        }
    }
    Ok(combined)
}

/// Top-level directory of the repository containing `dir`.
pub fn repository_root(dir: &Path) -> Result<String> {
    let output = checked_output(dir, &["rev-parse", "--show-toplevel"])?;
    Ok(String::from_utf8(output.stdout)
        .context("Repository path is not UTF-8")?
        .trim()
        .to_string())
}

/// `reset --hard` affects the whole repository, so refuse while any edit could be lost.
pub fn git_reset_hard(dir: &Path, needs_sudo: bool, hash: &str) -> Result<()> {
    ensure_clean(dir)?;
    mutation(
        dir,
        needs_sudo,
        &["reset", "--hard", hash],
        "HARD RESETTING REPOSITORY",
    )
}

/// Restore the exact tracked snapshot, including removal of newer paths.
pub fn git_checkout_files(dir: &Path, needs_sudo: bool, hash: &str) -> Result<()> {
    ensure_clean(dir)?;
    mutation(
        dir,
        needs_sudo,
        &[
            "restore",
            "--source",
            hash,
            "--staged",
            "--worktree",
            "--",
            ".",
        ],
        "RESTORING REPOSITORY SNAPSHOT",
    )
}

pub fn get_commit_diff(dir: &Path, hash: &str) -> Result<String> {
    if hash.is_empty() {
        bail!("A commit must be selected");
    }
    let output = checked_output(
        dir,
        &[
            "show",
            "--stat",
            "--patch",
            "--diff-merges=first-parent",
            "--relative",
            "--color=never",
            hash,
            "--",
            ".",
        ],
    )?;
    String::from_utf8(output.stdout).context("Commit diff is not UTF-8")
}

/// Preserve exact paths rather than parsing Git's C-quoted display format.
pub fn get_commit_files(dir: &Path, hash: &str) -> Result<Vec<String>> {
    if hash.is_empty() {
        bail!("A commit must be selected");
    }
    let output = checked_output(
        dir,
        &[
            "show",
            "--pretty=",
            "--name-only",
            "--no-renames",
            "--diff-merges=first-parent",
            "--relative",
            "-z",
            hash,
            "--",
            ".",
        ],
    )?;
    nul_paths(&output.stdout)
}

fn nul_paths(bytes: &[u8]) -> Result<Vec<String>> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            String::from_utf8(path.to_vec()).context(
                "This repository contains a non-UTF-8 filename; refusing to use a modified path",
            )
        })
        .collect()
}

pub fn head(dir: &Path) -> Result<String> {
    let output = checked_output(dir, &["rev-parse", "--verify", "HEAD"])?;
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

pub fn is_head_commit(dir: &Path, hash: &str) -> Result<bool> {
    let output = checked_output(
        dir,
        &["rev-parse", "--verify", &format!("{hash}^{{commit}}")],
    )?;
    Ok(String::from_utf8(output.stdout)?.trim() == head(dir)?)
}

pub fn has_parent_commit(dir: &Path, hash: &str) -> Result<bool> {
    let output = checked_output(dir, &["rev-list", "--parents", "-n", "1", hash, "--"])?;
    Ok(String::from_utf8(output.stdout)?.split_whitespace().count() > 1)
}

pub fn is_file_identical_to_head(dir: &Path, hash: &str, file: &str) -> Result<bool> {
    let output = run_silent(read_command(dir).args([
        "--literal-pathspecs",
        "diff",
        "--quiet",
        "HEAD",
        hash,
        "--",
        file,
    ]))?;
    Ok(!diff_status(&output)?)
}

pub fn is_commit_identical_to_head(dir: &Path, hash: &str) -> Result<bool> {
    let output = run_silent(read_command(dir).args(["diff", "--quiet", "HEAD", hash, "--"]))?;
    Ok(!diff_status(&output)?)
}

pub fn get_file_diff_from_commit(dir: &Path, hash: &str, file: &str) -> Result<String> {
    let target = if is_head_commit(dir, hash)? && has_parent_commit(dir, hash)? {
        format!("{hash}~1")
    } else {
        hash.to_string()
    };
    let output = checked_output(
        dir,
        &[
            "--literal-pathspecs",
            "diff",
            "--color=never",
            "HEAD",
            &target,
            "--",
            file,
        ],
    )?;
    String::from_utf8(output.stdout).context("File diff is not UTF-8")
}

/// Restore an old file or its absence if the selected commit predates its addition.
pub fn git_restore_file(dir: &Path, needs_sudo: bool, target: &str, file: &str) -> Result<()> {
    ensure_path_clean(dir, file)?;
    mutation(
        dir,
        needs_sudo,
        &[
            "--literal-pathspecs",
            "restore",
            "--source",
            target,
            "--staged",
            "--worktree",
            "--",
            file,
        ],
        "RESTORING FILE FROM COMMIT",
    )
}

pub fn git_restore_patch(
    dir: &Path,
    needs_sudo: bool,
    target: &str,
    file: Option<&str>,
) -> Result<()> {
    ensure_clean(dir)?;
    let mut args = vec![
        "--literal-pathspecs",
        "restore",
        "--source",
        target,
        "--patch",
        "--staged",
        "--worktree",
        "--",
    ];
    args.push(file.unwrap_or("."));
    mutation(dir, needs_sudo, &args, "INTERACTIVE PATCH RESTORATION")
}

/// Paths changed by a restore relative to HEAD and the selected flake directory.
pub fn changed_paths(dir: &Path) -> Result<Vec<String>> {
    let output = checked_output(
        dir,
        &[
            "diff",
            "HEAD",
            "--name-only",
            "--no-renames",
            "-z",
            "--relative",
            "--",
            ".",
        ],
    )?;
    nul_paths(&output.stdout)
}

/// Create the replacement before changing HEAD, including when trees are equal.
/// A compare-and-swap rejects concurrent history updates without losing work.
pub fn trim_history(dir: &Path, needs_sudo: bool, target: &str, message: &str) -> Result<()> {
    ensure_clean(dir)?;
    let old_head = head(dir)?;
    let target_output = checked_output(
        dir,
        &["rev-parse", "--verify", &format!("{target}^{{commit}}")],
    )?;
    let target = String::from_utf8(target_output.stdout)?.trim().to_string();
    if target == old_head {
        bail!("Select a commit before HEAD to trim history");
    }
    let ancestor =
        run_silent(read_command(dir).args(["merge-base", "--is-ancestor", &target, &old_head]))?;
    if !ancestor.status.success() {
        bail!("The selected commit must be an ancestor of HEAD");
    }
    let tree_output = checked_output(dir, &["rev-parse", "HEAD^{tree}"])?;
    let tree = String::from_utf8(tree_output.stdout)?.trim().to_string();
    let mut command = git_command(dir, needs_sudo)?;
    command.args(["commit-tree", &tree, "-p", &target, "-m", message]);
    let signing =
        run_silent(read_command(dir).args(["config", "--bool", "--get", "commit.gpgsign"]))?;
    match signing.status.code() {
        Some(0) if signing.stdout == b"true\n" => {
            command.arg("-S");
        }
        Some(0 | 1) => {}
        _ => {
            check_output(&signing, "config")?;
        }
    }
    let output = run_silent(&mut command)?;
    check_output(&output, "commit-tree")?;
    let new_head = String::from_utf8(output.stdout)?.trim().to_string();
    mutation(
        dir,
        needs_sudo,
        &[
            "update-ref",
            "-m",
            "flaker: compact history",
            "HEAD",
            &new_head,
            &old_head,
        ],
        "COMPACTING COMMIT HISTORY",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Repo(PathBuf);

    impl Repo {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "flaker-git-audit-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let repo = Self(dir);
            repo.git(&["init", "-b", "main"]);
            repo.git(&["config", "user.name", "Flaker Test"]);
            repo.git(&["config", "user.email", "test@example.invalid"]);
            repo.git(&["config", "commit.gpgsign", "false"]);
            repo.git(&["config", "core.hooksPath", "/dev/null"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .current_dir(&self.0)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }

        fn write(&self, path: &str, content: &str) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }

        fn commit(&self, message: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-m", message]);
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn commit_files_are_relative_to_selected_flake_and_exclude_siblings() {
        let repo = Repo::new();
        repo.write("nixos/flake.nix", "{}");
        repo.write("outside.txt", "keep");
        repo.commit("initial");
        assert_eq!(
            get_commit_files(&repo.0.join("nixos"), "HEAD").unwrap(),
            ["flake.nix"]
        );
    }

    #[test]
    fn file_names_remain_literal_even_with_newlines_and_pathspec_magic() {
        let repo = Repo::new();
        let name = "odd\n[abc]*.nix";
        repo.write(name, "old");
        repo.commit("initial");
        repo.write(name, "new");
        repo.commit("change");
        assert_eq!(get_commit_files(&repo.0, "HEAD").unwrap(), [name]);
        assert!(
            get_file_diff_from_commit(&repo.0, "HEAD", name)
                .unwrap()
                .contains("-new")
        );
    }

    #[test]
    fn restoring_a_rename_commits_both_paths() {
        let repo = Repo::new();
        repo.write("before", "contents");
        repo.commit("initial");
        repo.git(&["mv", "before", "after"]);
        repo.commit("rename");
        assert_eq!(
            get_commit_files(&repo.0, "HEAD").unwrap(),
            ["after", "before"]
        );
        git_checkout_files(&repo.0, false, "HEAD~1").unwrap();
        let paths = changed_paths(&repo.0).unwrap();
        assert_eq!(paths, ["after", "before"]);
        git_commit_paths(&repo.0, false, "restore", &paths).unwrap();
        assert!(repo.git(&["diff", "HEAD~2", "HEAD"]).is_empty());
        assert!(!has_uncommitted_changes(&repo.0).unwrap());
    }

    #[test]
    fn snapshot_restore_stays_inside_selected_flake() {
        let repo = Repo::new();
        repo.write("nixos/flake.nix", "old");
        repo.write("outside.txt", "old");
        repo.commit("initial");
        repo.write("nixos/flake.nix", "new");
        repo.write("outside.txt", "new");
        repo.commit("change");
        git_checkout_files(&repo.0.join("nixos"), false, "HEAD~1").unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.0.join("outside.txt")).unwrap(),
            "new"
        );
        assert_eq!(
            std::fs::read_to_string(repo.0.join("nixos/flake.nix")).unwrap(),
            "old"
        );
    }
    #[test]
    fn hard_reset_refuses_to_discard_uncommitted_work() {
        let repo = Repo::new();
        repo.write("flake.nix", "old");
        repo.commit("initial");
        repo.write("flake.nix", "new");
        repo.commit("change");
        repo.write("other.txt", "work in progress");
        repo.git(&["add", "other.txt"]);
        assert!(git_reset_hard(&repo.0, false, "HEAD~1").is_err());
        assert_eq!(
            std::fs::read_to_string(repo.0.join("other.txt")).unwrap(),
            "work in progress"
        );
        assert_eq!(
            std::fs::read_to_string(repo.0.join("flake.nix")).unwrap(),
            "new"
        );
    }

    #[test]
    fn diff_lists_untracked_files() {
        let repo = Repo::new();
        repo.write("flake.nix", "{}");
        repo.commit("initial");
        repo.write("hosts/new.nix", "{}");
        let diff = get_diff(&repo.0).unwrap();
        assert!(diff.contains("Untracked files"), "{diff}");
        assert!(diff.contains("hosts/new.nix"), "{diff}");
    }

    #[test]
    fn lockfile_commit_preserves_unrelated_staged_changes() {
        let repo = Repo::new();
        repo.write("flake.lock", "old");
        repo.write("notes.txt", "old");
        repo.commit("initial");
        repo.write("notes.txt", "new");
        repo.git(&["add", "notes.txt"]);
        assert!(!commit_changes(&repo.0, false, "update", "flake.lock").unwrap());
        repo.write("flake.lock", "new");
        assert!(commit_changes(&repo.0, false, "update", "flake.lock").unwrap());
        assert_eq!(repo.git(&["show", "HEAD:notes.txt"]), "old");
        assert_eq!(
            repo.git(&["diff", "--cached", "--name-only"]).trim(),
            "notes.txt"
        );
        assert_eq!(repo.git(&["show", "HEAD:flake.lock"]), "new");
    }
}
