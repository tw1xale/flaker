//! `flaker doctor`: checks that explain why a rebuild would fail before it does.
use crate::actions::{FlakeContext, TargetKind, find_program, git, lock, nix, run_silent};
use crate::config::Config;
use crate::term::{Tone, paint};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub level: Level,
    pub title: String,
    /// Further lines: what is wrong and how to fix it.
    pub detail: Vec<String>,
}

impl Check {
    fn new(level: Level, title: impl Into<String>) -> Self {
        Self {
            level,
            title: title.into(),
            detail: Vec::new(),
        }
    }

    fn ok(title: impl Into<String>) -> Self {
        Self::new(Level::Ok, title)
    }

    fn warn(title: impl Into<String>) -> Self {
        Self::new(Level::Warn, title)
    }

    fn fail(title: impl Into<String>) -> Self {
        Self::new(Level::Fail, title)
    }

    fn with(mut self, line: impl Into<String>) -> Self {
        self.detail.push(line.into());
        self
    }
}

fn stdout_of(cmd: &mut Command) -> Option<String> {
    run_silent(cmd)
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run every check. Nothing here changes the system or needs sudo.
/// Without a flake (`ctx` is the detection error) the flake checks report that error.
pub fn run(ctx: Result<&FlakeContext, &anyhow::Error>, config: &Config) -> Vec<Check> {
    let mut checks = vec![nix_check()];
    if ctx.is_ok_and(|ctx| !ctx.nixos_hosts.is_empty()) {
        checks.push(rebuild_check());
    }
    if config.general.nom {
        checks.push(match find_program("nom") {
            Ok(_) => Check::ok("nom renders build logs"),
            Err(_) => Check::warn("nom is not installed")
                .with("Builds show plain logs and failed builds get fewer hints.")
                .with("Add pkgs.nix-output-monitor, or set general.nom = false."),
        });
    }
    match ctx {
        Ok(ctx) => {
            checks.push(flake_check(ctx));
            if ctx.is_git {
                checks.push(git_check(ctx));
            }
            checks.push(token_check(Some(ctx)));
        }
        Err(error) => {
            checks.push(
                Check::fail(format!("No flake: {error:#}")).with(
                    "Pass --flake <dir>, set FLAKER_DIR, or general.flake_dir in the config.",
                ),
            );
            checks.push(token_check(None));
        }
    }
    checks.extend(home_links_check());
    checks.push(failed_units_check());
    checks.extend(reboot_check());
    checks.extend(disk_check());
    checks.push(generations_check(config));
    checks
}

fn nix_check() -> Check {
    match stdout_of(Command::new("nix").arg("--version")) {
        Some(version) => Check::ok(version.trim().to_string()),
        None => Check::fail("nix is not available on PATH"),
    }
}

fn rebuild_check() -> Check {
    if find_program("nixos-rebuild").is_err() {
        return Check::fail("nixos-rebuild is not available on PATH");
    }
    if nix::supports_store_path() {
        Check::ok("nixos-rebuild activates the reviewed build (--store-path)")
    } else {
        Check::warn("nixos-rebuild has no --store-path")
            .with("Activation re-evaluates the flake; the result is the same, only slower.")
    }
}

fn flake_check(ctx: &FlakeContext) -> Check {
    if ctx.nixos_hosts.is_empty() && ctx.home_configs.is_empty() {
        return Check::fail(format!("No configurations found in {}", ctx.flake_ref))
            .with("Expected nixosConfigurations.<host> or homeConfigurations.<name>.");
    }
    let mut check = Check::ok(format!(
        "Flake {} · target {}",
        ctx.flake_ref,
        ctx.target.display()
    ));
    if ctx.needs_sudo {
        check = check.with("The flake is not writable by you; changes use sudo.");
    }
    check
}

fn git_check(ctx: &FlakeContext) -> Check {
    let status = match git::status(&ctx.flake_dir) {
        Ok(status) => status,
        Err(error) => return Check::fail(format!("git status failed: {error:#}")),
    };
    let untracked = status.untracked();
    let branch = status.branch.as_deref().unwrap_or("detached HEAD");
    let mut check = Check::ok(format!("Git {branch}: {} change(s)", status.changes.len()));
    if !untracked.is_empty() {
        check = Check::warn(format!(
            "Git {branch}: Nix ignores {} untracked file(s)",
            untracked.len()
        ));
        for path in untracked.iter().take(5) {
            check = check.with(path.clone());
        }
        check = check.with("Track them with `git add -N`; `flaker switch` offers it.");
    }
    if status.behind > 0 {
        check.level = Level::Warn;
        check = check.with(format!(
            "{} commit(s) behind {} as of the last fetch.",
            status.behind,
            status.upstream.as_deref().unwrap_or("upstream")
        ));
    }
    if status.upstream.is_some() && status.ahead > 0 {
        check = check.with(format!("{} commit(s) not pushed.", status.ahead));
    }
    check
}

/// Files a nix.conf pulls in with `include` or `!include`, resolved against its directory.
pub fn includes(conf: &str, dir: &Path) -> Vec<PathBuf> {
    conf.lines()
        .filter_map(|line| {
            let line = line.trim();
            line.strip_prefix("!include")
                .or_else(|| line.strip_prefix("include"))
                .filter(|rest| rest.starts_with(char::is_whitespace))
                .map(str::trim)
        })
        .filter(|path| !path.is_empty())
        .map(|path| dir.join(path))
        .collect()
}

/// Whether `nix config show access-tokens` output holds a token for github.com.
pub fn has_github_token(config_value: &str) -> bool {
    config_value
        .split_whitespace()
        .any(|entry| entry.starts_with("github.com=") && entry.len() > "github.com=".len())
}

fn user_conf_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|dir| dir.join("nix"))
}

fn token_check(ctx: Option<&FlakeContext>) -> Check {
    let github_inputs = ctx
        .and_then(|ctx| lock::read_lock(&ctx.flake_dir).ok())
        .map_or(0, |lock| {
            lock.values().filter(|input| input.kind == "github").count()
        });
    // Never print the value: it holds the token.
    let shown = stdout_of(Command::new("nix").args([
        "--extra-experimental-features",
        "nix-command",
        "config",
        "show",
        "access-tokens",
    ]));
    if shown.as_deref().is_some_and(has_github_token) {
        return Check::ok("A GitHub access token is configured");
    }
    let mut problems = Vec::new();
    let mut confs = vec![PathBuf::from("/etc/nix/nix.conf")];
    confs.extend(user_conf_dir().map(|dir| dir.join("nix.conf")));
    for conf in confs {
        let Ok(text) = fs::read_to_string(&conf) else {
            continue;
        };
        let dir = conf.parent().unwrap_or(Path::new("/"));
        for path in includes(&text, dir) {
            match fs::File::open(&path) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    problems.push(format!(
                        "{} includes {}, which does not exist.",
                        conf.display(),
                        path.display()
                    ))
                }
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    problems.push(format!(
                        "{} is not readable by you; Nix skips it for commands you run. \
                         Make it group-readable, e.g. `sudo chgrp wheel {0} && sudo chmod 640 {0}`.",
                        path.display()
                    ));
                }
                Err(error) => problems.push(format!("{}: {error}", path.display())),
            }
        }
    }
    let level = if github_inputs > 0 || !problems.is_empty() {
        Level::Warn
    } else {
        Level::Ok
    };
    let mut check = Check::new(
        level,
        format!("No GitHub access token ({github_inputs} github: input(s))"),
    );
    if github_inputs > 0 {
        check = check.with(
            "Anonymous GitHub requests are limited to 60 per hour per IP; updates can fail with 403.",
        );
    }
    for problem in problems {
        check = check.with(problem);
    }
    if level == Level::Warn {
        check = check.with("Put `access-tokens = github.com=<token>` in a nix.conf you can read.");
    }
    check
}

/// A link Home Manager made in an older generation that still points into the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleLink {
    pub link: PathBuf,
    pub target: PathBuf,
    pub is_dir: bool,
}

/// Links in `dirs` into a `home-manager-files` path other than `current`.
pub fn stale_links(dirs: &[PathBuf], current: &Path) -> Vec<StaleLink> {
    let mut stale = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let link = entry.path();
            let Ok(target) = fs::read_link(&link) else {
                continue;
            };
            let is_hm = target
                .components()
                .nth(3)
                .and_then(|c| c.as_os_str().to_str())
                .is_some_and(|name| name.ends_with("-home-manager-files"));
            if target.starts_with("/nix/store") && is_hm && !target.starts_with(current) {
                stale.push(StaleLink {
                    is_dir: target.is_dir(),
                    link,
                    target,
                });
            }
        }
    }
    stale.sort_by(|a, b| a.link.cmp(&b.link));
    stale
}

fn home_links_check() -> Option<Check> {
    let current = fs::canonicalize(nix::current_home()?.join("home-files")).ok()?;
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let stale = stale_links(&[home.clone(), home.join(".config")], &current);
    if stale.is_empty() {
        return Some(Check::ok(
            "Home Manager links belong to the current generation",
        ));
    }
    let mut check = Check::warn(format!(
        "{} link(s) from an older Home Manager generation",
        stale.len()
    ));
    let mut dirs = Vec::new();
    for link in stale.iter().take(8) {
        let shown = link.link.strip_prefix(&home).map_or_else(
            |_| link.link.display().to_string(),
            |rest| format!("~/{}", rest.display()),
        );
        check = check.with(format!(
            "{shown}{}",
            if link.is_dir {
                "  (directory: blocks activation)"
            } else {
                ""
            }
        ));
        if link.is_dir {
            dirs.push(shown);
        }
    }
    if !dirs.is_empty() {
        check = check.with(format!(
            "Remove them and switch again: `rm {}` (only the links, not their contents).",
            dirs.join(" ")
        ));
    }
    Some(check)
}

/// Failed systemd units: (system, user).
pub fn failed_units() -> (Vec<String>, Vec<String>) {
    let list = |user: bool| -> Vec<String> {
        let mut cmd = Command::new("systemctl");
        if user {
            cmd.arg("--user");
        }
        cmd.args(["--failed", "--no-legend", "--plain"]);
        stdout_of(&mut cmd)
            .map(|out| {
                out.lines()
                    .filter_map(|line| line.split_whitespace().next())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    (list(false), list(true))
}

fn failed_units_check() -> Check {
    let (system, user) = failed_units();
    if system.is_empty() && user.is_empty() {
        return Check::ok("No failed systemd units");
    }
    let mut check = Check::warn(format!(
        "{} failed systemd unit(s)",
        system.len().saturating_add(user.len())
    ));
    for unit in &system {
        check = check.with(format!("{unit}  → journalctl -b -e -u {unit}"));
    }
    for unit in &user {
        check = check.with(format!(
            "{unit} (user)  → journalctl --user -b -e -u {unit}"
        ));
    }
    check
}

/// Boot parts of the active configuration that differ from the booted one;
/// None when the boot state is unknown.
pub fn reboot_parts() -> Option<Vec<&'static str>> {
    let booted = Path::new("/run/booted-system");
    let current = Path::new("/run/current-system");
    if !booted.exists() {
        return None;
    }
    Some(
        ["kernel", "initrd", "kernel-modules"]
            .into_iter()
            .filter(|part| {
                fs::canonicalize(booted.join(part)).ok()
                    != fs::canonicalize(current.join(part)).ok()
            })
            .collect(),
    )
}

fn reboot_check() -> Option<Check> {
    let changed = reboot_parts()?;
    Some(if changed.is_empty() {
        Check::ok("The running kernel matches the active configuration")
    } else {
        Check::warn("Reboot to use the new kernel").with(format!(
            "The active configuration changed: {}.",
            changed.join(", ")
        ))
    })
}

/// Available and total bytes from `df -P -B1` output.
pub fn parse_df(output: &str) -> Option<(u64, u64)> {
    let fields: Vec<&str> = output.lines().nth(1)?.split_whitespace().collect();
    let total = fields.get(1)?.parse().ok()?;
    let available = fields.get(3)?.parse().ok()?;
    Some((available, total))
}

pub fn gib(bytes: u64) -> String {
    let tenths = bytes / (1024 * 1024 * 1024 / 10);
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

const GIB: u64 = 1024 * 1024 * 1024;

/// Available and total bytes on the file system holding the store.
pub fn disk() -> Option<(u64, u64)> {
    parse_df(&stdout_of(Command::new("df").args([
        "-P",
        "-B1",
        "/nix/store",
    ]))?)
}

/// Free space is short: under 5 GiB or under a tenth of the disk.
pub const fn space_is_low(available: u64, total: u64) -> bool {
    available < 5 * GIB || available < total / 10
}

fn disk_check() -> Option<Check> {
    let (available, total) = disk()?;
    let low = space_is_low(available, total);
    let text = format!("{} free on /nix of {}", gib(available), gib(total));
    Some(match (available < GIB, low) {
        (true, _) => Check::fail(text).with("Builds will fail; run `flaker clean`."),
        (false, true) => Check::warn(text).with("Space is low; `flaker clean -n` shows what goes."),
        _ => Check::ok(text),
    })
}

fn generations_check(config: &Config) -> Check {
    let count = nix::profile_path(TargetKind::Nixos)
        .and_then(|profile| nix::list_generations(&profile).ok())
        .map_or(0, |gens| gens.len());
    let keep = config.clean.keep;
    if count > keep.saturating_add(10) {
        Check::warn(format!("{count} system generations")).with(format!(
            "`flaker clean` keeps the newest {keep}; preview it with -n."
        ))
    } else {
        Check::ok(format!("{count} system generation(s)"))
    }
}

fn mark(level: Level) -> (&'static str, Tone) {
    match level {
        Level::Ok => ("✓", Tone::Green),
        Level::Warn => ("!", Tone::Yellow),
        Level::Fail => ("✗", Tone::Red),
    }
}

/// Print the checks; returns whether any failed.
pub fn print(checks: &[Check]) -> bool {
    for check in checks {
        let (symbol, tone) = mark(check.level);
        println!("{} {}", paint(symbol, tone), check.title);
        for line in &check.detail {
            println!("    {}", paint(line, Tone::Dim));
        }
    }
    let warnings = checks.iter().filter(|c| c.level == Level::Warn).count();
    let failures = checks.iter().filter(|c| c.level == Level::Fail).count();
    println!();
    println!(
        "{} {warnings} warning(s), {failures} problem(s)",
        paint("Summary", Tone::Bold)
    );
    failures > 0
}

/// Plain text for the TUI.
pub fn text(checks: &[Check]) -> String {
    let mut text = String::new();
    for check in checks {
        let (symbol, _) = mark(check.level);
        text.push_str(&format!("{symbol} {}\n", check.title));
        for line in &check.detail {
            text.push_str(&format!("    {line}\n"));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_are_resolved_against_the_conf() {
        let conf = "trusted-users = root\n!include /etc/nix/access-tokens.conf\n\
                    include extra.conf\nincludes-something = 1\n";
        assert_eq!(
            includes(conf, Path::new("/etc/nix")),
            vec![
                PathBuf::from("/etc/nix/access-tokens.conf"),
                PathBuf::from("/etc/nix/extra.conf")
            ]
        );
    }

    #[test]
    fn github_token_detection() {
        assert!(has_github_token("github.com=ghp_abc gitlab.com=x\n"));
        assert!(!has_github_token("\n"));
        assert!(!has_github_token("github.com="));
        assert!(!has_github_token("gitlab.com=x"));
    }

    #[test]
    fn df_output_is_parsed() {
        let out = "Filesystem 1-blocks Used Available Capacity Mounted on\n\
                   /dev/nvme0n1p2 500000000000 300000000000 200000000000 60% /nix\n";
        assert_eq!(parse_df(out), Some((200_000_000_000, 500_000_000_000)));
        assert_eq!(gib(1024 * 1024 * 1024 * 3 / 2), "1.5 GiB");
    }

    #[test]
    fn stale_links_point_into_other_generations() {
        let dir = crate::test_support::TempDir::new();
        let link = |name: &str, target: &str| {
            std::os::unix::fs::symlink(target, dir.join(name)).unwrap();
        };
        link("fish", "/nix/store/old-home-manager-files/.config/fish");
        link("ok", "/nix/store/cur-home-manager-files/.config/ok");
        link("other", "/nix/store/abc-hello/bin/hello");
        fs::write(dir.join("plain"), "").unwrap();
        let stale = stale_links(
            &[dir.to_path_buf()],
            Path::new("/nix/store/cur-home-manager-files"),
        );
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].link, dir.join("fish"));
    }
}
