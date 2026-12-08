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
/// Flaker never rewrites remote history, so this is always a plain push.
pub fn git_push(dir: &Path, needs_sudo: bool) -> Result<bool> {
    if !has_remote(dir)? {
        return Ok(false);
    }
    mutation(dir, needs_sudo, &["push"], "PUSHING TO REMOTE REPOSITORY")?;
    Ok(true)
}

/// Open an interactive Git client (lazygit by default) in the flake directory.
/// For root-owned flakes it runs through sudo with the user's Git identity, so
/// commits made inside the client are not authored by root.
pub fn open_client(dir: &Path, needs_sudo: bool, command: &[&str]) -> Result<()> {
    let (program, args) = command
        .split_first()
        .context("No Git client is configured")?;
    // Resolve with the user's PATH: sudo's secure_path may not contain user profiles.
    let program = crate::actions::find_program(program)?;
    let program = program
        .to_str()
        .context("Git client path is not valid UTF-8")?;
    let mut command = if needs_sudo {
        make_cmd_with_config(program, dir, true, &user_identity(dir)?)
    } else {
        make_cmd(program, dir, false)
    };
    let status = command
        .args(args)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .with_context(|| format!("Failed to start {program}"))?;
    if !status.success() {
        bail!("{program} exited with status {status}");
    }
    Ok(())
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
    fn rebuild_commit_includes_new_files_nix_needs() {
        let repo = Repo::new();
        repo.write("flake.nix", "{}");
        repo.commit("initial");
        repo.write("hosts/new.nix", "{}");
        assert!(commit_changes(&repo.0, false, "rebuild", ".").unwrap());
        assert_eq!(repo.git(&["show", "HEAD:hosts/new.nix"]), "{}");
        assert!(!has_uncommitted_changes(&repo.0).unwrap());
    }

    #[test]
    fn lockfile_commit_leaves_other_edits_in_working_tree() {
        let repo = Repo::new();
        repo.write("flake.lock", "old");
        repo.write("configuration.nix", "old");
        repo.commit("initial");
        repo.write("flake.lock", "new");
        repo.write("configuration.nix", "work in progress");
        assert!(commit_changes(&repo.0, false, "update", "flake.lock").unwrap());
        assert_eq!(repo.git(&["show", "HEAD:configuration.nix"]), "old");
        assert_eq!(
            std::fs::read_to_string(repo.0.join("configuration.nix")).unwrap(),
            "work in progress"
        );
    }

    #[test]
    fn commit_paths_are_literal_not_pathspec_magic() {
        let repo = Repo::new();
        repo.write("flake.lock", "old");
        repo.write("[f]lake.lock", "old");
        repo.commit("initial");
        repo.write("flake.lock", "new");
        repo.write("[f]lake.lock", "new");
        assert!(commit_changes(&repo.0, false, "update", "[f]lake.lock").unwrap());
        assert_eq!(repo.git(&["show", "HEAD:flake.lock"]), "old");
        assert_eq!(repo.git(&["show", "HEAD:[f]lake.lock"]), "new");
    }

    #[test]
    fn push_without_remote_is_skipped() {
        let repo = Repo::new();
        repo.write("flake.nix", "{}");
        repo.commit("initial");
        assert!(!git_push(&repo.0, false).unwrap());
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
