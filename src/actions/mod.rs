//! Flake discovery and the subprocess helpers every operation is built on.
pub mod git;
pub mod lock;
pub mod nix;
mod nix_syntax;
pub mod search;

pub use nix_syntax::attribute_names as parse_nix_attribute_names;

use anyhow::{Context, Result, bail};
use crossterm::{
    cursor::{Hide, Show},
    event, execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use std::io::{Read, Write, stdout};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::Config;

/// Expands a leading tilde (~) in a path string to the current user home directory.
pub fn expand_tilde(path_str: &str) -> PathBuf {
    if let Some(stripped) = path_str.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(stripped);
        }
    } else if path_str == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home);
    }
    PathBuf::from(path_str)
}

/// What a flake output configures: the whole system or one user's Home Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Nixos,
    Home,
}

impl TargetKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nixos => "nixos",
            Self::Home => "home",
        }
    }
}

/// One buildable configuration of the flake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub kind: TargetKind,
    pub name: String,
}

impl Target {
    pub fn nixos(name: &str) -> Self {
        Self {
            kind: TargetKind::Nixos,
            name: name.to_string(),
        }
    }

    pub fn home(name: &str) -> Self {
        Self {
            kind: TargetKind::Home,
            name: name.to_string(),
        }
    }

    /// Short form such as `nixos:home` used in messages and commit subjects.
    pub fn display(&self) -> String {
        format!("{}:{}", self.kind.label(), self.name)
    }
}

/// Context and configuration of the active flake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlakeContext {
    /// The local checkout of the configuration.
    pub flake_dir: PathBuf,
    /// Flake reference without the `#` selector, e.g. `/etc/nixos` or `github:me/cfg`.
    pub flake_ref: String,
    pub nixos_hosts: Vec<String>,
    pub home_configs: Vec<String>,
    pub target: Target,
    pub is_git: bool,
    pub needs_sudo: bool,
    /// Extra arguments for nix builds: `general.nix_args`, then the command line.
    pub nix_args: Vec<String>,
}

/// Command line selections that take precedence over the configuration file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub flake: Option<String>,
    pub host: Option<String>,
    pub home: bool,
    /// Arguments after `--` and flags such as `--show-trace`, passed to nix.
    pub nix_args: Vec<String>,
}

/// Quote an attribute name for an installable unless it is a plain identifier.
fn attr_name(name: &str) -> String {
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '\''));
    if plain {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// A path as it is written in a URL: everything but plain characters is percent-encoded.
fn url_path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut url = String::new();
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~+@".contains(byte) {
            url.push(char::from(*byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

impl FlakeContext {
    /// Flake reference for a committed revision, or the working tree when `rev` is None.
    pub fn flake_ref_at(&self, rev: Option<&str>) -> String {
        let Some(rev) = rev else {
            return self.flake_ref.clone();
        };
        // Git is fetched from the root of the repository; the flake may be below it.
        let root = git_root(&self.flake_dir).unwrap_or_else(|| self.flake_dir.clone());
        let below = self
            .flake_dir
            .strip_prefix(&root)
            .ok()
            .filter(|below| !below.as_os_str().is_empty())
            .map(|below| format!("dir={}&", url_path(below)))
            .unwrap_or_default();
        format!("git+file://{}?{below}rev={rev}", url_path(&root))
    }

    /// The derivation that `nix build` must realise for a target.
    pub fn installable(&self, target: &Target, rev: Option<&str>) -> String {
        let reference = self.flake_ref_at(rev);
        let name = attr_name(&target.name);
        match target.kind {
            TargetKind::Nixos => {
                format!("{reference}#nixosConfigurations.{name}.config.system.build.toplevel")
            }
            TargetKind::Home => format!("{reference}#homeConfigurations.{name}.activationPackage"),
        }
    }

    /// Every configuration the flake declares statically, system configurations first.
    pub fn targets(&self) -> Vec<Target> {
        let mut targets: Vec<Target> = self.nixos_hosts.iter().map(|h| Target::nixos(h)).collect();
        targets.extend(self.home_configs.iter().map(|h| Target::home(h)));
        if !targets.contains(&self.target) {
            targets.insert(0, self.target.clone());
        }
        targets
    }
}

/// Strips comments (# and //) and quoted strings (" ... ") to prevent brace tracking errors.
pub fn strip_nix_comments_and_strings(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut in_string = false;

    while let Some(c) = chars.next() {
        if in_string {
            if c == '\\' {
                let _ = chars.next();
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '#' || (c == '/' && chars.peek() == Some(&'/')) {
            break;
        } else if c == '"' {
            in_string = true;
        } else {
            out.push(c);
        }
    }
    out
}

fn brace_counts(line: &str) -> (usize, usize) {
    let clean = strip_nix_comments_and_strings(line);
    let opens = clean.chars().filter(|&c| c == '{').count();
    let closes = clean.chars().filter(|&c| c == '}').count();
    (opens, closes)
}

/// Line-based discovery for files the AST parser rejects, e.g. while being edited.
pub fn fallback_parse_flake_configs(content: &str, scope: &str) -> Vec<String> {
    let mut configs = Vec::new();
    let mut in_configs_block = false;
    let mut in_pending_brace = false;
    let mut brace_depth: usize = 0;
    let dotted = format!("{scope}.");

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.starts_with("//") || trimmed.starts_with("/*") {
            continue;
        }

        if let Some((_, rest)) = trimmed.split_once(dotted.as_str()) {
            let name: String = if let Some(unquoted) = rest.strip_prefix('"') {
                unquoted.chars().take_while(|c| *c != '"').collect()
            } else {
                rest.chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                    .collect()
            };
            if !name.is_empty() && !configs.contains(&name) {
                configs.push(name);
            }
        }

        if !in_configs_block {
            if trimmed.starts_with(scope)
                && (trimmed.contains('=') || trimmed.contains('{'))
                && !trimmed.starts_with(dotted.as_str())
            {
                let (opens, closes) = brace_counts(trimmed);
                if opens > 0 {
                    in_configs_block = true;
                    brace_depth = opens.saturating_sub(closes);
                } else {
                    in_pending_brace = true;
                }
            } else if in_pending_brace {
                let (opens, closes) = brace_counts(trimmed);
                if opens > 0 {
                    in_configs_block = true;
                    in_pending_brace = false;
                    brace_depth = opens.saturating_sub(closes);
                }
            }
        } else {
            let (opens, closes) = brace_counts(trimmed);
            if brace_depth == 1
                && let Some((name_part, _)) = trimmed.split_once('=')
            {
                let clean_name = name_part.trim().trim_matches('"');
                let valid_name: String = clean_name
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '@' | '.'))
                    .collect();
                if !valid_name.is_empty() && !configs.contains(&valid_name) {
                    configs.push(valid_name);
                }
            }

            brace_depth = brace_depth.saturating_add(opens).saturating_sub(closes);
            if brace_depth == 0 {
                in_configs_block = false;
            }
        }
    }
    configs
}

/// Best-effort discovery of `<scope>.<name>`: AST parser first, heuristic fallback second.
pub fn parse_flake_outputs(content: &str, scope: &str) -> Vec<String> {
    match parse_nix_attribute_names(content, scope) {
        Ok(names) if !names.is_empty() => names,
        _ => fallback_parse_flake_configs(content, scope),
    }
}

/// System configurations declared in `flake.nix`.
pub fn parse_flake_configs(content: &str) -> Vec<String> {
    parse_flake_outputs(content, "nixosConfigurations")
}

/// The checkout a directory belongs to: the closest ancestor with a `.git`.
pub fn git_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Checks if a given directory is inside a Git repository.
pub fn is_git_repo(dir: &Path) -> bool {
    // Asking Git fails for a subdirectory of a repository owned by somebody else.
    if git_root(dir).is_some() {
        return true;
    }
    Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Checks if file/git operations in this directory require `sudo` privileges.
pub fn check_needs_sudo(dir: &Path) -> bool {
    if let Ok(meta) = std::fs::metadata(dir)
        && meta.uid() == 0
        && libc_getuid() != 0
    {
        return true;
    }
    dir.starts_with("/etc") && libc_getuid() != 0
}

pub fn libc_getuid() -> u32 {
    // SAFETY: POSIX getuid() takes no arguments, cannot fail, and has no memory side effects.
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: Calling POSIX getuid() has no preconditions and is always safe.
    unsafe { getuid() }
}

/// Whether system activation must be elevated with sudo.
pub fn is_root() -> bool {
    libc_getuid() == 0
}

/// Select the first actual flake among the usual configuration locations.
pub fn discover_flake_dir() -> Result<PathBuf> {
    let mut candidates = vec![std::env::current_dir()?];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.extend([
            home.join(".config/nixos"),
            home.join("dotfiles/nixos"),
            home.join("dotfiles"),
            home.join("nixos-config"),
            home.join("nixos"),
        ]);
    }
    candidates.push(PathBuf::from("/etc/nixos"));
    candidates
        .into_iter()
        .find(|dir| dir.join("flake.nix").is_file())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "No flake.nix found. Set FLAKER_DIR or FLAKER_TARGET, or pass --flake <path>."
            )
        })
}

fn hostname() -> String {
    whoami::fallible::hostname().unwrap_or_default()
}

fn username() -> String {
    whoami::fallible::username().unwrap_or_default()
}

/// Choose the system configuration that describes this machine.
pub fn pick_host(configs: &[String]) -> String {
    let host = hostname();
    let user = username();
    let found = |name: &str| !name.is_empty() && configs.iter().any(|c| c == name);
    if found(&host) {
        return host;
    }
    if found(&user) {
        return user;
    }
    if found("default") {
        return "default".to_string();
    }
    if let [only] = configs {
        return only.clone();
    }
    if host.is_empty() {
        "nixos".to_string()
    } else {
        host
    }
}

/// Choose the Home Manager configuration of the current user, if the flake has one.
pub fn pick_home(configs: &[String]) -> Option<String> {
    let user = username();
    let candidates = [format!("{user}@{}", hostname()), user];
    candidates
        .into_iter()
        .find(|name| configs.contains(name))
        .or_else(|| match configs {
            [only] => Some(only.clone()),
            _ => None,
        })
}

/// References such as `github:me/cfg` that name no checkout on this machine.
pub fn is_remote_target(target: &str) -> bool {
    let reference = target
        .split_once('#')
        .map_or(target, |(reference, _)| reference);
    reference.contains(':') && !reference.starts_with("path:")
}

fn absolute_flake_dir(path: &str) -> Result<PathBuf> {
    let expanded = expand_tilde(path);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()?.join(expanded)
    };
    absolute
        .canonicalize()
        .with_context(|| format!("Cannot access flake directory {}", absolute.display()))
}

/// The flake named by the environment, then by the configuration file.
/// An empty variable counts as unset.
fn selected_flake(
    variable: impl Fn(&str) -> Option<String>,
    general: &crate::config::GeneralConfig,
) -> Option<String> {
    [
        "FLAKER_TARGET",
        "FLAKE_TARGET",
        "FLAKER_DIR",
        "FLAKE_DIR",
        "NH_FLAKE",
    ]
    .iter()
    .find_map(|name| non_empty(&variable(name)?))
    .or_else(|| non_empty(&general.flake_target))
    .or_else(|| non_empty(&general.flake_dir))
}

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Find the flake and the configuration to operate on.
///
/// Precedence: command line, `FLAKER_TARGET`, `FLAKER_DIR`, `NH_FLAKE`, then the
/// configuration file.
pub fn detect_flake_context_with(config: &Config, overrides: &Overrides) -> Result<FlakeContext> {
    let mut nix_args = config.general.nix_args.clone();
    nix_args.extend(overrides.nix_args.iter().cloned());
    let explicit = overrides
        .flake
        .clone()
        .or_else(|| selected_flake(|name| std::env::var(name).ok(), &config.general));

    let (reference, selector) = match &explicit {
        Some(target) => match target.split_once('#') {
            Some((reference, selector)) => (Some(reference.to_string()), non_empty(selector)),
            None => (Some(target.clone()), None),
        },
        None => (None, None),
    };
    let selector = overrides.host.clone().or(selector);

    if let Some(reference) = reference.as_deref()
        && is_remote_target(reference)
    {
        bail!(
            "Flaker manages the configuration checked out on this machine; \
             clone {reference} and pass its directory"
        );
    }

    let dir = match reference.as_deref() {
        Some(path) => {
            let path = path.strip_prefix("path:").unwrap_or(path);
            absolute_flake_dir(if path.is_empty() { "." } else { path })?
        }
        None => discover_flake_dir()?,
    };
    let content = std::fs::read_to_string(dir.join("flake.nix"))
        .with_context(|| format!("No readable flake.nix in {}", dir.display()))?;
    let nixos_hosts = parse_flake_configs(&content);
    let home_configs = parse_flake_outputs(&content, "homeConfigurations");

    let target = if overrides.home {
        let name = selector.or_else(|| pick_home(&home_configs)).context(
            "This flake declares no homeConfigurations for the current user. Pass --host <name>.",
        )?;
        Target::home(&name)
    } else {
        Target::nixos(&selector.unwrap_or_else(|| pick_host(&nixos_hosts)))
    };

    Ok(FlakeContext {
        is_git: is_git_repo(&dir),
        needs_sudo: check_needs_sudo(&dir),
        flake_ref: dir.display().to_string(),
        flake_dir: dir,
        nixos_hosts,
        home_configs,
        target,
        nix_args,
    })
}

/// Trust only the repository explicitly selected by the user, for this command.
/// Child Git processes inside Nix receive the same scoped setting, including sudo.
pub fn make_cmd(program: &str, dir: &Path, needs_sudo: bool) -> Command {
    make_cmd_with_config(program, dir, needs_sudo, &[])
}

/// Like [`make_cmd`], with extra Git configuration for privileged Git commands.
/// Under sudo the user's SSH agent is forwarded so pushes use the user's keys.
pub fn make_cmd_with_config(
    program: &str,
    dir: &Path,
    needs_sudo: bool,
    extra_config: &[(&str, String)],
) -> Command {
    let repository = dir.canonicalize().ok().and_then(|path| git_root(&path));
    let mut command = if needs_sudo {
        let mut command = Command::new("sudo");
        command.arg("env");
        if let Some(socket) = std::env::var_os("SSH_AUTH_SOCK") {
            let mut assignment = std::ffi::OsString::from("SSH_AUTH_SOCK=");
            assignment.push(socket);
            command.arg(assignment);
        }
        if let Some(root) = &repository {
            let mut entries: Vec<(&str, String)> = vec![
                ("safe.directory", root.display().to_string()),
                ("core.hooksPath", "/dev/null".to_string()),
            ];
            entries.extend(extra_config.iter().cloned());
            command.arg(format!("GIT_CONFIG_COUNT={}", entries.len()));
            for (index, (key, value)) in entries.iter().enumerate() {
                command.arg(format!("GIT_CONFIG_KEY_{index}={key}"));
                command.arg(format!("GIT_CONFIG_VALUE_{index}={value}"));
            }
        }
        command.arg(program);
        command
    } else {
        let mut command = Command::new(program);
        if let Some(root) = &repository {
            if program == "git" {
                command
                    .arg("-c")
                    .arg(format!("safe.directory={}", root.display()));
            } else if program == "nix" || program == "nixos-rebuild" {
                command
                    .env("GIT_CONFIG_COUNT", "1")
                    .env("GIT_CONFIG_KEY_0", "safe.directory")
                    .env("GIT_CONFIG_VALUE_0", root);
            }
        }
        command
    };
    command.current_dir(dir);
    command
}

/// Locate an executable the way a shell would, using the current user's PATH.
pub fn find_program(name: &str) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_executable = |path: &Path| {
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    if name.contains('/') {
        let path = expand_tilde(name);
        if is_executable(&path) {
            return Ok(path);
        }
    } else if let Some(paths) = std::env::var_os("PATH")
        && let Some(found) = std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|candidate| is_executable(candidate))
    {
        return Ok(found);
    }
    anyhow::bail!(
        "'{name}' was not found in PATH. Add it to your NixOS or Home Manager packages \
         (e.g. environment.systemPackages = [ pkgs.{name} ])."
    )
}

/// Suspend only when a TUI is active; nested command batches stay suspended.
pub struct TerminalSuspender {
    active: bool,
}

impl TerminalSuspender {
    pub fn suspend() -> Result<Self> {
        if !crossterm::terminal::is_raw_mode_enabled()? {
            return Ok(Self { active: false });
        }
        disable_raw_mode().context("Failed to disable terminal raw mode")?;
        if let Err(error) = execute!(stdout(), LeaveAlternateScreen, Show) {
            enable_raw_mode().context("Failed to restore raw mode after suspension failed")?;
            return Err(error.into());
        }
        Ok(Self { active: true })
    }

    pub fn resume(&mut self) -> Result<()> {
        if self.active {
            execute!(stdout(), EnterAlternateScreen, Hide)
                .context("Failed to restore alternate screen")?;
            enable_raw_mode().context("Failed to restore raw mode")?;
            flush_stdin_events()?;
            self.active = false;
        }
        Ok(())
    }
}

impl Drop for TerminalSuspender {
    fn drop(&mut self) {
        // Destructors cannot return errors; the normal path calls resume explicitly.
        if let Err(error) = self.resume() {
            eprintln!("Terminal cleanup failed: {error:#}");
        }
    }
}

pub fn flush_stdin_events() -> Result<()> {
    while event::poll(Duration::from_millis(0))? {
        event::read()?;
    }
    Ok(())
}

/// Runs a command on the real terminal, printing what is being run first.
pub fn run_visible(title: &str, command_desc: &str, cmd: &mut Command) -> Result<ExitStatus> {
    let _suspender = TerminalSuspender::suspend()?;
    crate::term::header(title, command_desc);
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    cmd.status()
        .with_context(|| format!("Failed to start {command_desc}"))
}

/// The last bytes a command printed, kept to explain a failure.
#[derive(Debug, Clone, Default)]
pub struct Tail(Arc<Mutex<Vec<u8>>>);

impl Tail {
    const LIMIT: usize = 64 * 1024;

    fn push(&self, bytes: &[u8]) {
        let Ok(mut buffer) = self.0.lock() else {
            return;
        };
        buffer.extend_from_slice(bytes);
        let excess = buffer.len().saturating_sub(Self::LIMIT);
        if excess > 0 {
            buffer.drain(..excess);
        }
    }

    pub fn text(&self) -> String {
        self.0
            .lock()
            .map(|buffer| String::from_utf8_lossy(&buffer).into_owned())
            .unwrap_or_default()
    }
}

/// Copy everything from `source` to `sink` on a thread, keeping a tail.
pub fn tee<R, W>(mut source: R, mut sink: W, tail: Tail) -> std::thread::JoinHandle<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    std::thread::spawn(move || {
        let mut chunk = [0_u8; 8192];
        loop {
            match source.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    let bytes = chunk.get(..read).unwrap_or_default();
                    tail.push(bytes);
                    // A closed sink must not stop draining, or the child blocks.
                    let _ = sink.write_all(bytes).and_then(|()| sink.flush());
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    })
}

/// Run a visible command while keeping its output for diagnosis.
pub fn run_captured(
    title: &str,
    command_desc: &str,
    cmd: &mut Command,
) -> Result<(ExitStatus, String)> {
    let _suspender = TerminalSuspender::suspend()?;
    crate::term::header(title, command_desc);
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to start {command_desc}"))?;
    let tail = Tail::default();
    let threads: Vec<_> = [
        child
            .stdout
            .take()
            .map(|out| tee(out, std::io::stdout(), tail.clone())),
        child
            .stderr
            .take()
            .map(|err| tee(err, std::io::stderr(), tail.clone())),
    ]
    .into_iter()
    .flatten()
    .collect();
    let status = child
        .wait()
        .with_context(|| format!("Failed to wait for {command_desc}"))?;
    for thread in threads {
        let _ = thread.join();
    }
    Ok((status, tail.text()))
}

/// Run a visible command and turn a non-zero exit status into an error with hints.
pub fn run_checked(title: &str, command_desc: &str, cmd: &mut Command) -> Result<()> {
    let (status, output) = run_captured(title, command_desc, cmd)?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!(crate::diagnose::with_hints(
            format!("{command_desc} exited with {status}"),
            &output
        ))
    }
}

/// Runs a command silently without suspending the TUI or printing headers.
/// Suitable for non-interactive read-only operations.
pub fn run_silent(cmd: &mut Command) -> Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .context("Failed to execute command")
}

/// Like [`run_silent`], with text on the command's stdin.
///
/// The text must fit a pipe buffer or be read before the command writes much itself.
pub fn run_silent_with_input(cmd: &mut Command, input: &str) -> Result<Output> {
    let _pipe = crate::sigpipe::Ignored::new();
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to execute command")?;
    if let Some(mut stdin) = child.stdin.take() {
        // A command that stopped reading says why in its status and stderr.
        let _ = stdin.write_all(input.as_bytes());
    }
    child
        .wait_with_output()
        .context("Failed to execute command")
}

/// `sudo ` when the command will be elevated, for human-readable command lines.
pub const fn sudo_prefix(needs_sudo: bool) -> &'static str {
    if needs_sudo { "sudo " } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_flake_configs_single() {
        let flake = r#"
            outputs = { self, nixpkgs, ... }: {
                nixosConfigurations.my-desktop = nixpkgs.lib.nixosSystem { ... };
            };
        "#;
        let configs = parse_flake_configs(flake);
        assert_eq!(configs, vec!["my-desktop"]);
    }

    #[test]
    fn test_parse_flake_configs_multiple() {
        let flake = r#"
            outputs = { self, nixpkgs, ... }: {
                nixosConfigurations.laptop = nixpkgs.lib.nixosSystem { ... };
                nixosConfigurations.server = nixpkgs.lib.nixosSystem { ... };
                nixosConfigurations.home = nixpkgs.lib.nixosSystem { ... };
            };
        "#;
        let configs = parse_flake_configs(flake);
        assert_eq!(configs, vec!["laptop", "server", "home"]);
    }

    #[test]
    fn test_parse_flake_configs_comments_and_quotes() {
        let flake = r#"
            outputs = { self, nixpkgs, ... }: {
                # nixosConfigurations.commented-out = nixpkgs.lib.nixosSystem { ... };
                // nixosConfigurations.also-commented = nixpkgs.lib.nixosSystem { ... };
                nixosConfigurations."quoted-host" = nixpkgs.lib.nixosSystem { ... };
                nixosConfigurations.normal-host = nixpkgs.lib.nixosSystem { ... };
            };
        "#;
        let configs = parse_flake_configs(flake);
        assert_eq!(configs, vec!["quoted-host", "normal-host"]);
    }

    #[test]
    fn test_parse_flake_configs_block_syntax() {
        let flake = r#"
            outputs = { self, nixpkgs, ... }: {
                nixosConfigurations = {
                    workstation = nixpkgs.lib.nixosSystem { ... };
                    "media-center" = nixpkgs.lib.nixosSystem { ... };
                };
            };
        "#;
        let configs = parse_flake_configs(flake);
        assert_eq!(configs, vec!["workstation", "media-center"]);
    }

    #[test]
    fn home_configurations_are_discovered() {
        let flake = r#"{ outputs = _: {
            nixosConfigurations.box = x;
            homeConfigurations."me@box" = y;
        }; }"#;
        assert_eq!(parse_flake_outputs(flake, "homeConfigurations"), ["me@box"]);
    }

    #[test]
    fn fallback_parser_handles_home_names_in_broken_files() {
        let flake = "homeConfigurations = {\n  \"me@box\" = y;\n";
        assert_eq!(
            fallback_parse_flake_configs(flake, "homeConfigurations"),
            ["me@box"]
        );
    }

    #[test]
    fn installable_quotes_names_that_are_not_identifiers() {
        let ctx = FlakeContext {
            flake_dir: PathBuf::from("/etc/nixos"),
            flake_ref: "/etc/nixos".to_string(),
            nixos_hosts: vec!["box".to_string()],
            home_configs: vec!["me@box".to_string()],
            target: Target::nixos("box"),
            nix_args: Vec::new(),
            is_git: true,
            needs_sudo: false,
        };
        assert_eq!(
            ctx.installable(&Target::nixos("box"), None),
            "/etc/nixos#nixosConfigurations.box.config.system.build.toplevel"
        );
        assert_eq!(
            ctx.installable(&Target::home("me@box"), Some("abc")),
            "git+file:///etc/nixos?rev=abc#homeConfigurations.\"me@box\".activationPackage"
        );
        assert_eq!(ctx.targets().len(), 2);
    }

    #[test]
    fn commits_of_a_flake_below_the_repository_root_name_its_directory() {
        let repo = crate::test_support::TempDir::new();
        let flake = repo.join("my nixos");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&flake).unwrap();
        let mut ctx = FlakeContext {
            flake_ref: flake.display().to_string(),
            flake_dir: flake,
            nixos_hosts: Vec::new(),
            home_configs: Vec::new(),
            target: Target::nixos("box"),
            is_git: true,
            needs_sudo: false,
            nix_args: Vec::new(),
        };
        let root = repo.display();
        assert!(is_git_repo(&ctx.flake_dir));
        assert_eq!(
            ctx.flake_ref_at(Some("abc")),
            format!("git+file://{root}?dir=my%20nixos&rev=abc")
        );
        ctx.flake_dir = repo.to_path_buf();
        assert_eq!(
            ctx.flake_ref_at(Some("abc")),
            format!("git+file://{root}?rev=abc")
        );
    }

    #[test]
    fn environment_selects_the_flake_before_the_configuration_file() {
        let general = crate::config::GeneralConfig {
            flake_target: "/config-target".to_string(),
            flake_dir: "/config-dir".to_string(),
            ..Default::default()
        };
        let select = |variables: &[(&str, &str)]| {
            selected_flake(
                |name| {
                    variables
                        .iter()
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| (*value).to_string())
                },
                &general,
            )
            .unwrap()
        };
        assert_eq!(select(&[]), "/config-target");
        assert_eq!(select(&[("FLAKER_DIR", "/dir")]), "/dir");
        assert_eq!(
            select(&[("FLAKER_DIR", "/dir"), ("NH_FLAKE", "/nh")]),
            "/dir"
        );
        assert_eq!(
            select(&[("FLAKER_TARGET", " "), ("NH_FLAKE", "/nh")]),
            "/nh"
        );
    }

    #[test]
    fn input_reaches_a_command_and_an_early_exit_is_no_error() {
        let output = run_silent_with_input(&mut Command::new("cat"), "text").unwrap();
        assert_eq!(output.stdout, b"text");
        let output = run_silent_with_input(&mut Command::new("true"), &"x".repeat(1 << 20));
        assert!(output.unwrap().status.success());
    }

    #[test]
    fn sudo_git_command_carries_user_identity_and_scoped_trust() {
        let repo = crate::test_support::TempDir::new();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let command = make_cmd_with_config(
            "git",
            &repo,
            true,
            &[("user.name", "Example User".to_string())],
        );
        assert_eq!(command.get_program(), "sudo");
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args.first().map(String::as_str), Some("env"));
        assert!(args.contains(&"GIT_CONFIG_COUNT=3".to_string()), "{args:?}");
        assert!(args.contains(&"GIT_CONFIG_KEY_1=core.hooksPath".to_string()));
        assert!(args.contains(&"GIT_CONFIG_KEY_2=user.name".to_string()));
        assert!(args.contains(&"GIT_CONFIG_VALUE_2=Example User".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("git"));
    }

    #[test]
    fn test_is_git_repo_detection() {
        let temp_dir = crate::test_support::TempDir::new();
        assert!(!is_git_repo(&temp_dir));

        let git_dir = temp_dir.join(".git");
        let _ = std::fs::create_dir_all(&git_dir);
        assert!(is_git_repo(&temp_dir));
    }

    #[test]
    fn find_program_resolves_path_and_rejects_missing_or_non_executable() {
        assert!(find_program("sh").is_ok_and(|path| path.is_absolute()));
        assert!(find_program("flaker-definitely-missing-program").is_err());
        let dir = crate::test_support::TempDir::new();
        let plain = dir.join("not-executable");
        std::fs::write(&plain, "").unwrap();
        assert!(find_program(plain.to_str().unwrap()).is_err());
    }

    #[test]
    fn braces_in_nix_strings_must_not_end_configuration_block() {
        let configs = parse_flake_configs(
            r#"{
  nixosConfigurations = {
    first = build { message = "}"; };
    second = build {};
  };
}"#,
        );
        assert_eq!(configs, vec!["first", "second"]);
    }

    #[test]
    fn tilde_target_must_be_expanded_before_command_execution() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        if let Ok(canonical) = home.canonicalize() {
            assert_eq!(absolute_flake_dir("~").unwrap(), canonical);
        }
        assert_eq!(expand_tilde("~/x"), home.join("x"));
    }

    #[test]
    fn remote_flakes_are_refused() {
        let overrides = Overrides {
            flake: Some("github:me/cfg#box".to_string()),
            ..Overrides::default()
        };
        let error = detect_flake_context_with(&Config::default(), &overrides).unwrap_err();
        assert!(format!("{error}").contains("clone github:me/cfg"));
    }
}
