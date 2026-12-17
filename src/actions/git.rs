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

/// One changed path from `git status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// Two-letter porcelain code: index then worktree, `??` for untracked.
    pub code: String,
    pub path: String,
}

impl FileChange {
    pub fn is_untracked(&self) -> bool {
        self.code == "??"
    }
}

/// Branch, upstream distance and changed files of the checkout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoStatus {
    pub head: Option<String>,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u64,
    pub behind: u64,
    pub changes: Vec<FileChange>,
}

impl RepoStatus {
    pub fn is_dirty(&self) -> bool {
        !self.changes.is_empty()
    }

    pub fn untracked(&self) -> Vec<String> {
        self.changes
            .iter()
            .filter(|c| c.is_untracked())
            .map(|c| c.path.clone())
            .collect()
    }
}

/// Parse `git status --porcelain=v2 --branch -z`.
pub fn parse_status(raw: &[u8]) -> RepoStatus {
    let text = String::from_utf8_lossy(raw);
    let mut status = RepoStatus::default();
    let mut records = text.split('\0');
    while let Some(record) = records.next() {
        if let Some(header) = record.strip_prefix("# ") {
            let (key, value) = header.split_once(' ').unwrap_or((header, ""));
            match key {
                "branch.oid" if value != "(initial)" => status.head = Some(value.to_string()),
                "branch.head" if value != "(detached)" => status.branch = Some(value.to_string()),
                "branch.upstream" => status.upstream = Some(value.to_string()),
                "branch.ab" => {
                    for part in value.split_whitespace() {
                        if let Some(n) = part.strip_prefix('+') {
                            status.ahead = n.parse().unwrap_or(0);
                        } else if let Some(n) = part.strip_prefix('-') {
                            status.behind = n.parse().unwrap_or(0);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        let mut fields = record.splitn(2, ' ');
        let kind = fields.next().unwrap_or("");
        let rest = fields.next().unwrap_or("");
        let change = match kind {
            // 1 XY sub mH mI mW hH hI path
            "1" => rest
                .splitn(8, ' ')
                .collect::<Vec<_>>()
                .split_first()
                .and_then(|(xy, tail)| tail.get(6).map(|path| (xy.to_string(), path.to_string()))),
            // 2 XY sub mH mI mW hH hI Xscore path NUL origPath
            "2" => {
                let parsed = rest.splitn(9, ' ').collect::<Vec<_>>();
                let _original = records.next();
                parsed.split_first().and_then(|(xy, tail)| {
                    tail.get(7).map(|path| (xy.to_string(), path.to_string()))
                })
            }
            // u XY sub m1 m2 m3 mW h1 h2 h3 path
            "u" => rest
                .splitn(10, ' ')
                .collect::<Vec<_>>()
                .split_first()
                .and_then(|(xy, tail)| tail.get(8).map(|path| (xy.to_string(), path.to_string()))),
            "?" => Some(("??".to_string(), rest.to_string())),
            _ => None,
        };
        if let Some((code, path)) = change
            && !path.is_empty()
        {
            status.changes.push(FileChange {
                code: code.replace('.', " "),
                path,
            });
        }
    }
    status
}

/// Current branch, upstream distance (as of the last fetch) and changes.
pub fn status(dir: &Path) -> Result<RepoStatus> {
    let output = checked_output(
        dir,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    )?;
    Ok(parse_status(&output.stdout))
}

/// Make new files visible to Nix without staging their content (`git add -N`).
pub fn intent_to_add(dir: &Path, needs_sudo: bool, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut args = vec!["--literal-pathspecs", "add", "--intent-to-add", "--"];
    args.extend(paths.iter().map(String::as_str));
    mutation(dir, needs_sudo, &args, "TRACKING NEW FILES")
}

/// Stage everything and commit; false when there was nothing to commit.
pub fn commit_all(dir: &Path, needs_sudo: bool, message: &str) -> Result<bool> {
    commit_changes(dir, needs_sudo, message, ".")
}

pub fn fetch(dir: &Path, needs_sudo: bool) -> Result<()> {
    mutation(
        dir,
        needs_sudo,
        &["fetch", "--quiet"],
        "FETCHING FROM REMOTE",
    )
}

/// Integrate upstream commits only when no merge is needed.
pub fn pull_fast_forward(dir: &Path, needs_sudo: bool) -> Result<()> {
    mutation(
        dir,
        needs_sudo,
        &["pull", "--ff-only"],
        "PULLING FROM REMOTE",
    )
}

/// Full hash of HEAD, None in a repository without commits.
pub fn head(dir: &Path) -> Result<Option<String>> {
    let output = run_silent(read_command(dir).args(["rev-parse", "--verify", "-q", "HEAD"]))?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None),
        _ => {
            check_output(&output, "rev-parse")?;
            Ok(None)
        }
    }
}

/// Resolve a revision such as `HEAD~2` or a short hash to a full commit hash.
pub fn resolve(dir: &Path, rev: &str) -> Result<String> {
    let spec = format!("{rev}^{{commit}}");
    let output = checked_output(dir, &["rev-parse", "--verify", "--end-of-options", &spec])?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Subject line of a commit, if it exists.
pub fn subject(dir: &Path, rev: &str) -> Option<String> {
    let output =
        run_silent(read_command(dir).args(["log", "-1", "--format=%s", "--end-of-options", rev]))
            .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Recent history as (hash, subject, unix time) for the log panel.
pub fn recent_commits(dir: &Path, limit: usize) -> Result<Vec<(String, String, i64)>> {
    let count = format!("-{limit}");
    let output = run_silent(read_command(dir).args(["log", &count, "--format=%H%x1f%s%x1f%ct"]))?;
    if !output.status.success() {
        // A repository without commits has no history yet.
        return Ok(Vec::new());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\x1f');
            let hash = parts.next()?.to_string();
            let subject = parts.next()?.to_string();
            let time = parts.next()?.parse().ok()?;
            Some((hash, subject, time))
        })
        .collect())
}

/// Plain-text diff of one changed path against HEAD (new files in full).
pub fn diff_file(dir: &Path, change: &FileChange) -> Result<String> {
    let output = if change.is_untracked() {
        run_silent(read_command(dir).args([
            "diff",
            "--no-color",
            "--no-index",
            "--",
            "/dev/null",
            &change.path,
        ]))?
    } else {
        let output = run_silent(read_command(dir).args([
            "--literal-pathspecs",
            "diff",
            "--no-color",
            "HEAD",
            "--",
            &change.path,
        ]))?;
        if output.status.success() {
            output
        } else {
            // No HEAD yet: show what is staged.
            run_silent(read_command(dir).args([
                "--literal-pathspecs",
                "diff",
                "--no-color",
                "--cached",
                "--",
                &change.path,
            ]))?
        }
    };
    if !matches!(output.status.code(), Some(0 | 1)) {
        check_output(&output, "diff")?;
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Diff of the commit itself, for the history view.
pub fn show_commit(dir: &Path, rev: &str) -> Result<String> {
    let output = checked_output(
        dir,
        &[
            "show",
            "--no-color",
            "--stat",
            "--patch",
            "--end-of-options",
            rev,
        ],
    )?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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

    #[test]
    fn porcelain_v2_status_is_parsed() {
        let raw = b"# branch.oid 0123abcd\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\x001 .M N... 100644 100644 100644 aaa bbb configuration.nix\x002 R. N... 100644 100644 100644 aaa bbb R100 hosts/new name.nix\0hosts/old.nix\0? new.nix\0";
        let status = parse_status(raw);
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!((status.ahead, status.behind), (2, 1));
        let paths: Vec<&str> = status.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            paths,
            ["configuration.nix", "hosts/new name.nix", "new.nix"]
        );
        assert_eq!(status.changes[0].code, " M");
        assert_eq!(status.untracked(), ["new.nix"]);
    }

    #[test]
    fn status_and_intent_to_add_on_real_repository() {
        let repo = Repo::new();
        repo.write("flake.nix", "{}");
        repo.commit("initial");
        repo.write("hosts/new.nix", "{}");
        let before = status(&repo.0).unwrap();
        assert_eq!(before.untracked(), ["hosts/new.nix"]);
        intent_to_add(&repo.0, false, &before.untracked()).unwrap();
        let after = status(&repo.0).unwrap();
        assert!(after.untracked().is_empty());
        assert!(after.is_dirty());
        let head_hash = head(&repo.0).unwrap().unwrap();
        assert_eq!(resolve(&repo.0, "HEAD").unwrap(), head_hash);
        assert_eq!(subject(&repo.0, &head_hash).as_deref(), Some("initial"));
        assert_eq!(recent_commits(&repo.0, 5).unwrap().len(), 1);
        let diff = diff_file(&repo.0, &after.changes[0]).unwrap();
        assert!(diff.contains("hosts/new.nix"), "{diff}");
    }

    #[test]
    fn git_status_failure_must_not_mean_clean_tree() {
        let dir = crate::test_support::TempDir::new();
        std::fs::write(dir.join(".git"), "gitdir: missing-git-dir\n").unwrap();
        assert!(has_uncommitted_changes(&dir).is_err());
        assert!(status(&dir).is_err());
        assert!(has_staged_changes(&dir).is_err());
    }
}
