//! Building, activating, comparing and cleaning NixOS and Home Manager generations.
use crate::actions::{
    FlakeContext, Tail, Target, TargetKind, TerminalSuspender, find_program, make_cmd,
    run_captured, run_checked, run_silent, sudo_prefix, tee,
};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const NIX_FEATURES: [&str; 2] = ["--extra-experimental-features", "nix-command flakes"];
pub const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// Reads the current active NixOS system generation number (read-only, no sudo).
pub fn get_system_generation() -> String {
    if let Ok(target) = fs::read_link(SYSTEM_PROFILE)
        && let Some(number) = generation_number(&target, "system")
    {
        return number.to_string();
    }
    "N/A".to_string()
}

/// How a freshly built configuration is put into use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// Activate now and make it the boot default.
    Switch,
    /// Make it the boot default without activating.
    Boot,
    /// Activate now without touching the boot menu.
    Test,
}

impl Activation {
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Switch => "switch",
            Self::Boot => "boot",
            Self::Test => "test",
        }
    }

    pub const fn describe(self) -> &'static str {
        match self {
            Self::Switch => "activate now and on boot",
            Self::Boot => "use on next boot",
            Self::Test => "activate until reboot",
        }
    }
}

/// The profile holding generations of a target kind.
pub fn profile_path(kind: TargetKind) -> Option<PathBuf> {
    match kind {
        TargetKind::Nixos => Some(PathBuf::from(SYSTEM_PROFILE)),
        TargetKind::Home => {
            let state = state_home();
            let candidates = [
                state.map(|s| s.join("nix/profiles/home-manager")),
                whoami::fallible::username().ok().map(|user| {
                    PathBuf::from(format!(
                        "/nix/var/nix/profiles/per-user/{user}/home-manager"
                    ))
                }),
            ];
            let mut candidates = candidates.into_iter().flatten();
            let first = candidates.next();
            candidates
                .find(|path| path.symlink_metadata().is_ok())
                .or(first)
        }
    }
}

fn state_home() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
}

/// The Home Manager generation activated last.
///
/// Home Manager records it in `gcroots/current-home` both standalone and as a NixOS
/// module; the profile is only advanced by standalone `home-manager switch`.
pub fn current_home() -> Option<PathBuf> {
    state_home()
        .and_then(|state| fs::canonicalize(state.join("home-manager/gcroots/current-home")).ok())
        .or_else(|| profile_path(TargetKind::Home).and_then(|p| fs::canonicalize(p).ok()))
}

/// The closure currently in use for a target kind, if any.
pub fn current_closure(kind: TargetKind) -> Option<PathBuf> {
    match kind {
        TargetKind::Nixos => fs::canonicalize("/run/current-system").ok(),
        TargetKind::Home => current_home(),
    }
}

/// The closure the next start of the machine uses. Home Manager has no such notion:
/// what was activated last stays.
pub fn default_closure(kind: TargetKind) -> Option<PathBuf> {
    match kind {
        TargetKind::Nixos => fs::canonicalize(SYSTEM_PROFILE).ok(),
        TargetKind::Home => current_home(),
    }
}

/// Whether `path` stays in use after a reboot. False after `test`, or when an older
/// generation was chosen in the boot menu.
pub fn is_default(kind: TargetKind, path: &Path) -> bool {
    kind == TargetKind::Home
        || default_closure(kind)
            .is_some_and(|default| fs::canonicalize(path).is_ok_and(|path| path == default))
}

/// Whether `nom` should render build output: configured on and installed.
pub fn nom_program(enabled: bool) -> Option<PathBuf> {
    enabled.then(|| find_program("nom").ok()).flatten()
}

/// Building runs as the user: the Nix daemon writes the store, so a root-owned
/// checkout needs sudo only when Nix has to add inputs to `flake.lock`.
fn build_needs_sudo(ctx: &FlakeContext) -> bool {
    if !ctx.needs_sudo {
        return false;
    }
    let locked = crate::actions::lock::read_lock(&ctx.flake_dir).unwrap_or_default();
    crate::actions::lock::declared_inputs(&ctx.flake_dir)
        .iter()
        .any(|input| !locked.contains_key(input))
}

/// Build a target with a single `nix build` and return the resulting store path.
///
/// With `rev`, the configuration is built from that commit; the working tree is untouched.
pub fn build(
    ctx: &FlakeContext,
    target: &Target,
    rev: Option<&str>,
    nom: Option<&Path>,
) -> Result<PathBuf> {
    let installable = ctx.installable(target, rev);
    let sudo = build_needs_sudo(ctx);
    let mut cmd = make_cmd("nix", &ctx.flake_dir, sudo);
    cmd.args(NIX_FEATURES)
        .args(["build", &installable, "--no-link", "--print-out-paths"])
        .args(&ctx.nix_args);
    if nom.is_some() {
        cmd.args(["--log-format", "internal-json", "-v"]);
    }
    let description = format!(
        "{}nix build {installable}{}{}",
        sudo_prefix(sudo),
        extra_args(&ctx.nix_args),
        if nom.is_some() { " |& nom --json" } else { "" }
    );
    let title = match rev {
        Some(rev) => format!("BUILDING {} AT {}", target.display(), short(rev)),
        None => format!("BUILDING {}", target.display()),
    };

    let _suspender = TerminalSuspender::suspend()?;
    crate::term::header(&title, &description);
    // nom may stop before the build does; that must not end Flaker.
    let _pipe = crate::sigpipe::Ignored::new();
    cmd.stdin(Stdio::inherit()).stdout(Stdio::piped());
    cmd.stderr(if nom.is_some() {
        Stdio::piped()
    } else {
        Stdio::inherit()
    });
    let mut child = cmd.spawn().context("Failed to start nix build")?;
    // nom renders the log; a copy is kept to explain a failure.
    let tail = Tail::default();
    let mut forward = None;
    let mut monitor = match (nom, child.stderr.take()) {
        (Some(nom), Some(stderr)) => {
            let mut monitor = Command::new(nom)
                .arg("--json")
                .stdin(Stdio::piped())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .context("Failed to start nom")?;
            if let Some(input) = monitor.stdin.take() {
                forward = Some(tee(stderr, input, tail.clone()));
            }
            Some(monitor)
        }
        _ => None,
    };
    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() {
        out.read_to_string(&mut stdout)
            .context("Cannot read the build result")?;
    }
    let status = child.wait().context("Failed to wait for nix build")?;
    if let Some(forward) = forward {
        let _ = forward.join();
    }
    if let Some(monitor) = monitor.as_mut() {
        // nom only renders output; the build status is what matters.
        let shown = monitor.wait().is_ok_and(|status| status.success());
        if !shown && status.success() {
            crate::term::warn("nom stopped early; the build itself finished");
        }
    }
    if !status.success() {
        bail!(crate::diagnose::with_hints(
            format!("nix build of {} failed ({status})", target.display()),
            &tail.text()
        ));
    }
    let path = stdout
        .lines()
        .map(str::trim)
        .rfind(|line| line.starts_with("/nix/store/"))
        .context("nix build printed no store path")?;
    Ok(PathBuf::from(path))
}

/// ` --show-trace --impure` for a command line shown to the user.
fn extra_args(args: &[String]) -> String {
    args.iter().map(|arg| format!(" {arg}")).collect()
}

/// What a build needs: paths substituted from caches and derivations built here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildPlan {
    /// Store path names (without hash) of derivations built locally.
    pub build: Vec<String>,
    pub fetch_count: usize,
    /// "350.20 MiB download, 1.30 GiB unpacked" as Nix reports it.
    pub fetch_size: Option<String>,
}

/// Configuration plumbing NixOS and Home Manager always build; cheap and never cached.
fn is_plumbing(name: &str) -> bool {
    const PREFIXES: [&str; 16] = [
        "nixos-system-",
        "unit-",
        "system-",
        "etc",
        "home-manager-",
        "hm_",
        "hm-",
        "activate",
        "X-Restart-Triggers-",
        "dbus-",
        "initrd-",
        "boot.json",
        "man-cache",
        "user-environment",
        "check-",
        "users-groups",
    ];
    const SUFFIXES: [&str; 9] = [
        ".conf",
        ".json",
        ".service",
        ".target",
        ".socket",
        ".timer",
        ".sh",
        ".toml",
        "completions",
    ];
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        || !name.contains(|c: char| c.is_ascii_digit())
}

impl BuildPlan {
    /// Derivations that look like real packages: compiled here, possibly for a long time.
    pub fn packages(&self) -> Vec<&str> {
        self.build
            .iter()
            .map(String::as_str)
            .filter(|name| !is_plumbing(name))
            .collect()
    }
}

fn store_name(path: &str) -> Option<String> {
    let base = path.trim().strip_prefix("/nix/store/")?;
    let (_, name) = base.split_once('-')?;
    Some(name.strip_suffix(".drv").unwrap_or(name).to_string())
}

/// Parse the report of `nix build --dry-run`.
pub fn parse_dry_run(output: &str) -> BuildPlan {
    #[derive(PartialEq)]
    enum Section {
        None,
        Build,
        Fetch,
    }
    let mut plan = BuildPlan::default();
    let mut section = Section::None;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.ends_with("will be built:") {
            section = Section::Build;
        } else if trimmed.contains("will be fetched") {
            section = Section::Fetch;
            plan.fetch_size = trimmed
                .split_once('(')
                .and_then(|(_, rest)| rest.rsplit_once(')'))
                .map(|(size, _)| size.to_string());
        } else if trimmed.starts_with("/nix/store/") {
            match section {
                Section::Build => plan.build.extend(store_name(trimmed)),
                Section::Fetch => plan.fetch_count = plan.fetch_count.saturating_add(1),
                Section::None => {}
            }
        } else if !trimmed.is_empty() {
            section = Section::None;
        }
    }
    plan
}

/// Evaluate a target and ask Nix what building it would download and compile.
pub fn dry_run(ctx: &FlakeContext, target: &Target, rev: Option<&str>) -> Result<BuildPlan> {
    let installable = ctx.installable(target, rev);
    let sudo = build_needs_sudo(ctx);
    let mut cmd = make_cmd("nix", &ctx.flake_dir, sudo);
    cmd.args(NIX_FEATURES)
        .args(["build", &installable, "--dry-run", "--no-link"])
        .args(&ctx.nix_args);
    crate::term::info(&format!(
        "Checking the binary cache: {}nix build {installable} --dry-run",
        sudo_prefix(sudo)
    ));
    let output = cmd
        .stdin(Stdio::inherit())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("Failed to run nix build --dry-run")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!(crate::diagnose::with_hints(
            format!("Evaluating {} failed:\n{}", target.display(), stderr.trim()),
            &stderr
        ));
    }
    Ok(parse_dry_run(&stderr))
}

fn short(rev: &str) -> String {
    rev.chars().take(7).collect()
}

/// Whether this nixos-rebuild can activate a pre-built closure (`--store-path`).
pub fn supports_store_path() -> bool {
    run_silent(Command::new("nixos-rebuild").arg("--help"))
        .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("--store-path"))
}

/// Put a built closure into use.
///
/// Returns a warning when the configuration is active but something in it failed,
/// e.g. a systemd unit that did not start.
pub fn activate(
    ctx: &FlakeContext,
    target: &Target,
    path: &Path,
    mode: Activation,
) -> Result<Option<String>> {
    match target.kind {
        TargetKind::Nixos => activate_nixos(ctx, path, mode),
        TargetKind::Home => {
            if mode != Activation::Switch {
                bail!("Home Manager configurations can only be switched");
            }
            let script = path.join("activate");
            let mut cmd = Command::new(&script);
            cmd.current_dir(&ctx.flake_dir);
            run_checked(
                &format!("ACTIVATING {}", target.display()),
                &script.display().to_string(),
                &mut cmd,
            )?;
            Ok(None)
        }
    }
}

/// `switch-to-configuration` exits with 4 when the new configuration is active
/// but some units failed to start.
const UNITS_FAILED: i32 = 4;

fn activate_nixos(ctx: &FlakeContext, path: &Path, mode: Activation) -> Result<Option<String>> {
    let elevate = !crate::actions::is_root();
    let (mut cmd, description) = if supports_store_path() {
        let mut cmd = make_cmd("nixos-rebuild", &ctx.flake_dir, elevate);
        cmd.args([mode.verb(), "--store-path"]).arg(path);
        let description = format!(
            "{}nixos-rebuild {} --store-path {}",
            sudo_prefix(elevate),
            mode.verb(),
            path.display()
        );
        (cmd, description)
    } else {
        // An older nixos-rebuild would build the working tree again, which is not what
        // was reviewed when going back or building a commit. Do its two steps instead.
        if mode != Activation::Test {
            set_system_profile(path, elevate)?;
        }
        let script = path.join("bin/switch-to-configuration");
        let mut cmd = make_cmd(&script.display().to_string(), Path::new("/"), elevate);
        cmd.arg(mode.verb());
        let description = format!(
            "{}{} {}",
            sudo_prefix(elevate),
            script.display(),
            mode.verb()
        );
        (cmd, description)
    };
    let title = match mode {
        Activation::Switch => "SWITCHING SYSTEM",
        Activation::Boot => "SETTING BOOT DEFAULT",
        Activation::Test => "TEST-ACTIVATING SYSTEM",
    };
    let (status, output) = run_captured(title, &description, &mut cmd)?;
    if status.success() {
        return Ok(None);
    }
    let message = format!("{description} exited with {status}");
    if status.code() == Some(UNITS_FAILED) && mode != Activation::Boot {
        return Ok(Some(crate::diagnose::with_hints(
            "The new configuration is active, but some units failed".to_string(),
            &output,
        )));
    }
    bail!(crate::diagnose::with_hints(message, &output))
}

/// Make a closure the newest system generation.
fn set_system_profile(path: &Path, elevate: bool) -> Result<()> {
    let mut cmd = make_cmd("nix", Path::new("/"), elevate);
    cmd.args(NIX_FEATURES)
        .args(["build", "--no-link", "--profile", SYSTEM_PROFILE])
        .arg(path);
    run_checked(
        "ADDING A SYSTEM GENERATION",
        &format!(
            "{}nix build --no-link --profile {SYSTEM_PROFILE} {}",
            sudo_prefix(elevate),
            path.display()
        ),
        &mut cmd,
    )
}

/// Update all inputs, or only the named ones.
pub fn flake_update(ctx: &FlakeContext, inputs: &[String]) -> Result<()> {
    let mut cmd = make_cmd("nix", &ctx.flake_dir, ctx.needs_sudo);
    cmd.args(NIX_FEATURES)
        .args(["flake", "update"])
        .args(&ctx.nix_args);
    if !inputs.is_empty() {
        cmd.arg("--").args(inputs);
    }
    let description = format!(
        "{}nix flake update{}{}",
        sudo_prefix(ctx.needs_sudo),
        if inputs.is_empty() { "" } else { " " },
        inputs.join(" ")
    );
    run_checked("UPDATING FLAKE INPUTS", &description, &mut cmd)
}

/// One entry of a profile, e.g. `/nix/var/nix/profiles/system-412-link`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    pub number: u64,
    pub link: PathBuf,
    pub store_path: PathBuf,
    pub created: Option<i64>,
    pub current: bool,
    pub booted: bool,
    pub version: Option<String>,
    pub kernel: Option<String>,
    /// The first generation with the same closure, when this one went back to it.
    pub same_as: Option<u64>,
}

fn generation_number(link_name: &Path, profile_name: &str) -> Option<u64> {
    let name = link_name.file_name()?.to_str()?;
    name.strip_prefix(profile_name)?
        .strip_prefix('-')?
        .strip_suffix("-link")?
        .parse()
        .ok()
}

/// List the generations of a profile, newest first.
pub fn list_generations(profile: &Path) -> Result<Vec<Generation>> {
    let (Some(dir), Some(profile_name)) = (
        profile.parent(),
        profile.file_name().and_then(|n| n.to_str()),
    ) else {
        bail!("Invalid profile path {}", profile.display());
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("Cannot read {}", dir.display())),
    };
    let current_link = fs::read_link(profile).ok();
    let current_number = current_link
        .as_deref()
        .and_then(|link| generation_number(link, profile_name));
    let booted = fs::canonicalize("/run/booted-system").ok();

    let mut generations = Vec::new();
    for entry in entries {
        let entry = entry.context("Cannot read profile entry")?;
        let link = entry.path();
        let Some(number) = generation_number(&link, profile_name) else {
            continue;
        };
        let Ok(store_path) = fs::read_link(&link) else {
            continue;
        };
        let created = link
            .symlink_metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(crate::timefmt::unix);
        let version = fs::read_to_string(store_path.join("nixos-version"))
            .ok()
            .map(|v| v.trim().to_string());
        let kernel = fs::read_link(store_path.join("kernel")).ok().and_then(|k| {
            k.parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .and_then(|n| n.split_once('-'))
                .map(|(_, rest)| rest.to_string())
        });
        generations.push(Generation {
            booted: booted.as_deref() == Some(store_path.as_path()),
            current: current_number == Some(number),
            number,
            link,
            store_path,
            created,
            version,
            kernel,
            same_as: None,
        });
    }
    generations.sort_by_key(|g| std::cmp::Reverse(g.number));
    mark_repeated(&mut generations);
    Ok(generations)
}

/// Going back adds a generation with a closure that exists already; note which one.
fn mark_repeated(generations: &mut [Generation]) {
    let mut first: HashMap<PathBuf, u64> = HashMap::new();
    for generation in generations.iter() {
        first
            .entry(generation.store_path.clone())
            .and_modify(|number| *number = generation.number.min(*number))
            .or_insert(generation.number);
    }
    for generation in generations {
        generation.same_as = first
            .get(&generation.store_path)
            .copied()
            .filter(|number| *number < generation.number);
    }
}

/// The generation to go back to when none is named.
///
/// Going back adds a new generation, so the one numbered just below may be the very
/// system that was left. What counts is what came before the current closure first
/// appeared; doing this repeatedly goes further back instead of back and forth.
pub fn previous_generation(generations: &[Generation]) -> Option<&Generation> {
    let current = generations.iter().find(|g| g.current)?;
    let first = current.same_as.unwrap_or(current.number);
    generations
        .iter()
        .filter(|g| g.number < first)
        .max_by_key(|g| g.number)
}

/// What a cleanup will remove.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanPlan {
    pub system: Vec<Generation>,
    pub home: Vec<Generation>,
    /// Out-links such as `~/project/result` that keep store paths alive.
    pub gcroots: Vec<PathBuf>,
    pub optimise: bool,
}

impl CleanPlan {
    pub fn is_empty(&self) -> bool {
        self.system.is_empty() && self.home.is_empty() && self.gcroots.is_empty()
    }

    pub fn summary(&self) -> Vec<String> {
        let list = |generations: &[Generation]| {
            generations
                .iter()
                .map(|g| g.number.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut lines = Vec::new();
        if !self.system.is_empty() {
            lines.push(format!(
                "System generations to delete ({}): {}",
                self.system.len(),
                list(&self.system)
            ));
        }
        if !self.home.is_empty() {
            lines.push(format!(
                "Home Manager generations to delete ({}): {}",
                self.home.len(),
                list(&self.home)
            ));
        }
        for root in &self.gcroots {
            lines.push(format!("GC root to remove: {}", root.display()));
        }
        lines.push("Then: collect garbage (nix store gc)".to_string());
        if !self.system.is_empty() {
            lines.push("Then: refresh boot menu entries".to_string());
        }
        if self.optimise {
            lines.push("Then: deduplicate the store (nix store optimise)".to_string());
        }
        lines
    }
}

/// Generations beyond the newest `keep`, older than `keep_since` seconds, never the current one.
pub fn select_old_generations(
    generations: &[Generation],
    keep: usize,
    keep_since: Option<i64>,
    now: i64,
) -> Vec<Generation> {
    generations
        .iter()
        .enumerate()
        .filter(|(index, generation)| {
            let recent = keep_since.is_some_and(|age| {
                generation
                    .created
                    .is_some_and(|created| now.saturating_sub(created) < age)
            });
            *index >= keep && !generation.current && !generation.booted && !recent
        })
        .map(|(_, generation)| generation.clone())
        .collect()
}

/// User-owned `result` out-links and direnv roots registered as GC roots.
pub fn stale_gcroots() -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let uid = crate::actions::libc_getuid();
    let Ok(entries) = fs::read_dir("/nix/var/nix/gcroots/auto") else {
        return Vec::new();
    };
    let mut roots: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| fs::read_link(entry.path()).ok())
        .filter(|root| {
            let named_result = root
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "result" || n.starts_with("result-"));
            let direnv = root.components().any(|c| c.as_os_str() == ".direnv");
            root.starts_with(&home)
                && (named_result || direnv)
                && root
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.file_type().is_symlink() && meta.uid() == uid)
        })
        .collect();
    roots.sort();
    roots
}

/// Build a cleanup plan from retention settings.
pub fn plan_clean(
    keep: usize,
    keep_since: Option<i64>,
    include_home: bool,
    include_gcroots: bool,
    optimise: bool,
) -> Result<CleanPlan> {
    let now = crate::timefmt::now();
    let system = select_old_generations(
        &list_generations(Path::new(SYSTEM_PROFILE))?,
        keep,
        keep_since,
        now,
    );
    let home = match profile_path(TargetKind::Home) {
        Some(profile) if include_home => {
            select_old_generations(&list_generations(&profile)?, keep, keep_since, now)
        }
        _ => Vec::new(),
    };
    Ok(CleanPlan {
        system,
        home,
        gcroots: if include_gcroots {
            stale_gcroots()
        } else {
            Vec::new()
        },
        optimise,
    })
}

/// Execute a cleanup plan: drop profile links, collect garbage, refresh the boot menu.
pub fn execute_clean(plan: &CleanPlan) -> Result<()> {
    let elevate = !crate::actions::is_root();
    let root = Path::new("/");
    if !plan.system.is_empty() {
        let mut cmd = make_cmd("rm", root, elevate);
        cmd.arg("--").args(plan.system.iter().map(|g| &g.link));
        run_checked(
            "DELETING SYSTEM GENERATIONS",
            &format!(
                "{}rm {} generation link(s)",
                sudo_prefix(elevate),
                plan.system.len()
            ),
            &mut cmd,
        )?;
    }
    for generation in &plan.home {
        fs::remove_file(&generation.link)
            .with_context(|| format!("Cannot remove {}", generation.link.display()))?;
    }
    for gcroot in &plan.gcroots {
        fs::remove_file(gcroot).with_context(|| format!("Cannot remove {}", gcroot.display()))?;
    }

    let mut gc = make_cmd("nix", root, elevate);
    gc.args(NIX_FEATURES).args(["store", "gc"]);
    run_checked(
        "COLLECTING GARBAGE",
        &format!("{}nix store gc", sudo_prefix(elevate)),
        &mut gc,
    )?;

    if !plan.system.is_empty() {
        // Boot entries of deleted generations would point at collected paths. The script
        // makes its own system the default, so it has to be that of the profile: the
        // running one may be older (after `boot`) or temporary (after `test`).
        let switch = Path::new(SYSTEM_PROFILE).join("bin/switch-to-configuration");
        let mut boot = make_cmd(&switch.display().to_string(), root, elevate);
        boot.arg("boot");
        run_checked(
            "REFRESHING BOOT MENU",
            &format!("{}{} boot", sudo_prefix(elevate), switch.display()),
            &mut boot,
        )?;
    }

    if plan.optimise {
        let mut optimise = make_cmd("nix", root, elevate);
        optimise.args(NIX_FEATURES).args(["store", "optimise"]);
        run_checked(
            "DEDUPLICATING STORE",
            &format!("{}nix store optimise", sudo_prefix(elevate)),
            &mut optimise,
        )?;
    }
    Ok(())
}

/// One package found by `nix search`.
pub use crate::actions::search::SearchHit;

/// Nixpkgs as locked by the flake, so results match what a rebuild would install.
pub fn nixpkgs_reference(ctx: &FlakeContext) -> String {
    let lock = crate::actions::lock::read_lock(&ctx.flake_dir).unwrap_or_default();
    match crate::actions::search::nixpkgs_input(&lock) {
        Some(input) if input.kind == "github" => match (&input.owner, &input.repo, &input.rev) {
            (Some(owner), Some(repo), Some(rev)) => format!("github:{owner}/{repo}/{rev}"),
            _ => "nixpkgs".to_string(),
        },
        Some(input) if input.kind == "tarball" => match (&input.url, &input.nar_hash) {
            (Some(url), Some(hash)) => format!("{url}?narHash={hash}"),
            _ => "nixpkgs".to_string(),
        },
        _ => "nixpkgs".to_string(),
    }
}

pub fn parse_search(json: &str) -> Result<Vec<SearchHit>> {
    let value: serde_json::Value =
        serde_json::from_str(json).context("nix search returned invalid JSON")?;
    let mut hits: Vec<SearchHit> = value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(attr, info)| {
            let field = |key: &str| {
                info.get(key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            // legacyPackages.<system>.<attr> → <attr>
            let short = attr.splitn(3, '.').nth(2).unwrap_or(attr).to_string();
            SearchHit {
                attr: short,
                version: field("version"),
                description: field("description"),
                ..SearchHit::default()
            }
        })
        .collect();
    hits.sort_by(|a, b| a.attr.cmp(&b.attr));
    Ok(hits)
}

/// Search the flake's nixpkgs for packages matching all query words.
pub fn search(ctx: &FlakeContext, query: &str) -> Result<Vec<SearchHit>> {
    let reference = nixpkgs_reference(ctx);
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        bail!("Enter a package name to search for");
    }
    let _suspender = TerminalSuspender::suspend()?;
    crate::term::header(
        "SEARCHING NIXPKGS",
        &format!("nix search {reference} {} --json", terms.join(" ")),
    );
    let output = Command::new("nix")
        .args(NIX_FEATURES)
        .args(["search", &reference])
        .args(&terms)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .context("Failed to run nix search")?;
    // `nix search` exits 1 when nothing matches.
    if !output.status.success() && output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    parse_search(&String::from_utf8_lossy(&output.stdout))
}

/// Type of difference in closure packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Added,
    Removed,
    Updated,
    Rebuilt,
}

/// Represents an individual package change between two Nix closures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosureDiffItem {
    pub package: String,
    pub before_version: Option<String>,
    pub after_version: Option<String>,
    pub size_delta: Option<String>,
    pub kind: DiffKind,
    pub raw: String,
    /// For rebuilt packages: the dependencies that changed and caused the rebuild.
    pub because: Vec<String>,
    /// For rebuilt packages: the package's store paths before and after.
    pub roots: Option<(PathBuf, PathBuf)>,
}

/// Strips ANSI escape sequences from strings safely without dropping valid text.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if let Some(&next) = chars.peek() {
                if next == '[' {
                    chars.next();
                    for c2 in chars.by_ref() {
                        if (0x40..=0x7E).contains(&u32::from(c2)) {
                            break;
                        }
                    }
                } else if next == ']' {
                    chars.next();
                    for c2 in chars.by_ref() {
                        if c2 == '\x07' || c2 == '\x1b' {
                            if c2 == '\x1b' && chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                } else if next == '(' || next == ')' {
                    chars.next();
                    chars.next();
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parses the output of `nix store diff-closures`.
pub fn parse_diff_closures_output(output: &str) -> Vec<ClosureDiffItem> {
    let mut items = Vec::new();
    for line in output.lines() {
        let cleaned = strip_ansi(line);
        let trimmed = cleaned.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("warning:")
            || trimmed.starts_with("error:")
            || trimmed.starts_with("trace:")
            || trimmed.starts_with("note:")
            || trimmed.starts_with("evaluating ")
            || trimmed.starts_with("this derivation")
            || trimmed.starts_with("building")
        {
            continue;
        }

        let Some((pkg, rest)) = trimmed.split_once(':') else {
            continue;
        };
        let package = pkg.trim().to_string();
        let rest = rest.trim();

        let arrow_split = rest.split_once('→').or_else(|| rest.split_once("->"));
        if let Some((left, right)) = arrow_split {
            let left = left.trim();
            let right = right.trim();

            let (new_ver, size_delta) = if let Some((ver_part, size_part)) = right.rsplit_once(',')
            {
                let sp = size_part.trim();
                if sp.contains('B') || sp.starts_with('+') || sp.starts_with('-') {
                    (ver_part.trim(), Some(sp.to_string()))
                } else {
                    (right, None)
                }
            } else {
                (right, None)
            };

            let kind = if left == "∅" || left.is_empty() {
                DiffKind::Added
            } else if new_ver == "∅" || new_ver.is_empty() {
                DiffKind::Removed
            } else {
                DiffKind::Updated
            };

            let before_version = if left == "∅" || left.is_empty() {
                None
            } else {
                Some(left.to_string())
            };
            let after_version = if new_ver == "∅" || new_ver.is_empty() {
                None
            } else {
                Some(new_ver.to_string())
            };

            items.push(ClosureDiffItem {
                package,
                before_version,
                after_version,
                size_delta,
                kind,
                raw: trimmed.to_string(),
                because: Vec::new(),
                roots: None,
            });
        } else {
            items.push(ClosureDiffItem {
                package,
                before_version: None,
                after_version: None,
                size_delta: if !rest.is_empty() {
                    Some(rest.to_string())
                } else {
                    None
                },
                kind: DiffKind::Rebuilt,
                raw: trimmed.to_string(),
                because: Vec::new(),
                roots: None,
            });
        }
    }
    items
}

/// Runs `nix store diff-closures` between two store paths (read-only, no sudo).
pub fn diff_closures(before: &Path, after: &Path) -> Result<Vec<ClosureDiffItem>> {
    let mut cmd = Command::new("nix");
    cmd.args([
        "--extra-experimental-features",
        "nix-command flakes",
        "store",
        "diff-closures",
        &before.to_string_lossy(),
        &after.to_string_lossy(),
    ]);

    let output = run_silent(&mut cmd).context("Failed to execute nix store diff-closures")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("nix store diff-closures exited with error: {stderr}");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_diff_closures_output(&stdout))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemClosureDiff {
    pub items: Vec<ClosureDiffItem>,
    pub is_identical_closure: bool,
    /// Closure sizes in bytes, before and after.
    pub size: Option<(u64, u64)>,
}

// Size display deliberately rounds integers to one decimal place, never for control flow.
#[expect(
    clippy::as_conversions,
    reason = "rounding byte counts for display only"
)]
fn format_size_delta(bytes_diff: i64) -> Option<String> {
    if bytes_diff == 0 {
        return None;
    }
    let abs_d = bytes_diff.unsigned_abs();
    let sign = if bytes_diff > 0 { '+' } else { '-' };
    if abs_d < 1024 {
        Some(format!("{sign}{abs_d} B"))
    } else if abs_d < 1024 * 1024 {
        Some(format!("{sign}{:.1} KiB", abs_d as f64 / 1024.0))
    } else {
        Some(format!("{sign}{:.1} MiB", abs_d as f64 / (1024.0 * 1024.0)))
    }
}

pub fn parse_pkg_name_and_version(pkg_str: &str) -> (String, Option<String>) {
    if let Some((name, ver)) = pkg_str.rsplit_once('-')
        && ver.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return (name.to_string(), Some(ver.to_string()));
    }
    (pkg_str.to_string(), None)
}

/// Discovers packages rebuilt in system-path (`sw/bin`, `sw/sbin`) that `nix store diff-closures`
/// may have omitted because their version did not change and size delta was under 8 KiB.
#[cfg(test)]
pub fn find_rebuilt_system_packages(
    before: &Path,
    after: &Path,
    existing_items: &[ClosureDiffItem],
) -> Result<Vec<ClosureDiffItem>> {
    find_rebuilt_packages(before, after, existing_items, &["sw/bin", "sw/sbin"])
}

/// Like [`find_rebuilt_system_packages`] for any profile layout, e.g. `home-path/bin`.
pub fn find_rebuilt_packages(
    before: &Path,
    after: &Path,
    existing_items: &[ClosureDiffItem],
    executable_dirs: &[&str],
) -> Result<Vec<ClosureDiffItem>> {
    let mut rebuilts = Vec::new();
    let mut seen_packages: std::collections::HashSet<String> = existing_items
        .iter()
        .map(|item| item.package.to_lowercase())
        .collect();

    for sub in executable_dirs {
        let dir_before = before.join(sub);
        let dir_after = after.join(sub);

        // System profiles need not expose both bin and sbin.
        let entries = match fs::read_dir(&dir_after) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("Cannot read system profile executables"),
        };

        for entry in entries {
            let entry = entry.context("Cannot read system profile entry")?;
            let path_before = dir_before.join(entry.file_name());
            // A single dangling or unreadable link must not hide the whole comparison.
            if let Some(item) = rebuilt_item(&path_before, &entry.path(), &mut seen_packages) {
                rebuilts.push(item);
            }
        }
    }

    Ok(rebuilts)
}

/// Describes one executable whose store path changed without a version change.
/// The size delta is that of the executable itself, not of the whole package.
fn rebuilt_item(
    path_before: &Path,
    path_after: &Path,
    seen_packages: &mut std::collections::HashSet<String>,
) -> Option<ClosureDiffItem> {
    if !path_before.is_symlink() || !path_after.is_symlink() {
        return None;
    }
    if fs::read_link(path_before).ok()? == fs::read_link(path_after).ok()? {
        return None;
    }
    let canon_before = fs::canonicalize(path_before).ok()?;
    let canon_after = fs::canonicalize(path_after).ok()?;
    if canon_before == canon_after {
        return None;
    }

    let store_dir = canon_after.components().find_map(|c| {
        let s = c.as_os_str().to_string_lossy();
        (s.len() > 33 && s.chars().nth(32) == Some('-')).then(|| s.to_string())
    })?;
    let (_hash, pkg_name_ver) = store_dir.split_once('-')?;
    let (pkg_name, version) = parse_pkg_name_and_version(pkg_name_ver);
    if !seen_packages.insert(pkg_name.to_lowercase()) {
        return None;
    }

    let len_before = fs::metadata(&canon_before).ok()?.len();
    let len_after = fs::metadata(&canon_after).ok()?.len();
    let delta = i128::from(len_after).checked_sub(i128::from(len_before))?;
    let size_delta = format_size_delta(i64::try_from(delta).ok()?);
    let ver_str = version.as_deref().unwrap_or("rebuilt").to_string();
    Some(ClosureDiffItem {
        raw: format!("{pkg_name}: {ver_str}"),
        package: pkg_name,
        before_version: version.clone(),
        after_version: version,
        size_delta,
        kind: DiffKind::Rebuilt,
        because: Vec::new(),
        // Only real store paths can be asked for their references.
        roots: store_dir_of(&canon_before)
            .zip(store_dir_of(&canon_after))
            .map(|(before, after)| {
                (
                    Path::new("/nix/store").join(before),
                    Path::new("/nix/store").join(after),
                )
            }),
    })
}

/// `<hash>-<name>` of a path inside the store.
fn store_dir_of(path: &Path) -> Option<String> {
    let mut components = path.strip_prefix("/nix/store").ok()?.components();
    components
        .next()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
}

/// The name of a store path without its hash: `/nix/store/abc-glibc-2.44` → `glibc-2.44`.
fn without_hash(path: &str) -> &str {
    let base = path.rsplit('/').next().unwrap_or(path);
    base.split_once('-').map_or(base, |(_, name)| name)
}

/// References and closure sizes from `nix path-info --json`, in either of its shapes.
pub fn parse_path_info(json: &str) -> HashMap<String, (Vec<String>, Option<u64>)> {
    let value: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let entry = |info: &serde_json::Value| {
        let references = info
            .get("references")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(|reference| {
                // Format 2 lists bare `<hash>-<name>` names.
                if reference.starts_with('/') {
                    reference.to_string()
                } else {
                    format!("/nix/store/{reference}")
                }
            })
            .collect();
        let size = info.get("closureSize").and_then(serde_json::Value::as_u64);
        (references, size)
    };
    match value {
        serde_json::Value::Object(map) => map
            .iter()
            .filter(|(_, info)| info.is_object())
            .map(|(path, info)| (path.clone(), entry(info)))
            .collect(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|info| Some((info.get("path")?.as_str()?.to_string(), entry(info))))
            .collect(),
        _ => HashMap::new(),
    }
}

fn path_info(paths: &[&Path], closure_size: bool) -> HashMap<String, (Vec<String>, Option<u64>)> {
    if paths.is_empty() {
        return HashMap::new();
    }
    let mut cmd = Command::new("nix");
    cmd.args(NIX_FEATURES).args(["path-info", "--json"]);
    if closure_size {
        cmd.arg("-S");
    }
    cmd.args(paths);
    run_silent(&mut cmd)
        .ok()
        .filter(|output| output.status.success())
        .map(|output| parse_path_info(&String::from_utf8_lossy(&output.stdout)))
        .unwrap_or_default()
}

/// Direct dependencies whose store path changed between two builds of a package.
pub fn changed_references(before: &[String], after: &[String], own: &str) -> Vec<String> {
    let old: std::collections::HashSet<&str> = before.iter().map(String::as_str).collect();
    let mut changed: Vec<String> = after
        .iter()
        .filter(|reference| !old.contains(reference.as_str()))
        .map(|reference| without_hash(reference).to_string())
        .filter(|name| name != own)
        .collect();
    changed.sort();
    changed.dedup();
    changed
}

/// "via glibc-2.44, openssl-3.5 +2" for a rebuilt package whose cause is known.
pub fn because_text(item: &ClosureDiffItem) -> Option<String> {
    const SHOWN: usize = 3;
    if item.because.is_empty() {
        return None;
    }
    let names: Vec<&str> = item
        .because
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect();
    let more = item.because.len().saturating_sub(SHOWN);
    Some(format!(
        "via {}{}",
        names.join(", "),
        if more > 0 {
            format!(" +{more}")
        } else {
            String::new()
        }
    ))
}

/// "20.8 GiB → 20.9 GiB (+120.0 MiB)"
pub fn size_change(diff: &SystemClosureDiff) -> Option<String> {
    let (before, after) = diff.size?;
    let delta = i64::try_from(after)
        .ok()?
        .checked_sub(i64::try_from(before).ok()?)?;
    Some(format!(
        "{} → {}{}",
        human_size(before),
        human_size(after),
        format_size_delta(delta).map_or_else(String::new, |d| format!(" ({d})"))
    ))
}

// Display only: rounding to one decimal place.
#[expect(
    clippy::as_conversions,
    reason = "rounding byte counts for display only"
)]
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len().saturating_sub(1) {
        value /= 1024.0;
        unit = unit.saturating_add(1);
    }
    format!("{value:.1} {}", UNITS.get(unit).copied().unwrap_or("B"))
}

/// Fill in why each rebuilt package was rebuilt, with one `nix path-info` call.
fn explain_rebuilds(items: &mut [ClosureDiffItem]) {
    const MAX: usize = 400;
    let roots: Vec<&Path> = items
        .iter()
        .filter_map(|item| item.roots.as_ref())
        .take(MAX)
        .flat_map(|(before, after)| [before.as_path(), after.as_path()])
        .collect();
    let info = path_info(&roots, false);
    for item in items.iter_mut() {
        let Some((before, after)) = &item.roots else {
            continue;
        };
        let refs = |path: &PathBuf| {
            info.get(&path.display().to_string())
                .map(|(r, _)| r.clone())
        };
        if let (Some(old), Some(new)) = (refs(before), refs(after)) {
            let own = without_hash(&after.display().to_string()).to_string();
            item.because = changed_references(&old, &new, &own);
        }
    }
}

/// Computes closure diff between two system closures (or paths).
#[cfg(test)]
pub fn get_closure_diff_between(
    before_closure: &Path,
    after_closure: &Path,
) -> Result<SystemClosureDiff> {
    closure_diff(before_closure, after_closure, TargetKind::Nixos)
}

/// Package-level difference between two closures of the given kind.
pub fn closure_diff(
    before_closure: &Path,
    after_closure: &Path,
    kind: TargetKind,
) -> Result<SystemClosureDiff> {
    let before_closure =
        fs::canonicalize(before_closure).context("Cannot resolve previous closure")?;
    let after_closure = fs::canonicalize(after_closure).context("Cannot resolve new closure")?;
    let is_identical_closure = before_closure == after_closure;

    if is_identical_closure {
        return Ok(SystemClosureDiff {
            items: Vec::new(),
            is_identical_closure: true,
            size: None,
        });
    }

    let mut items = diff_closures(&before_closure, &after_closure)?;
    let executable_dirs: &[&str] = match kind {
        TargetKind::Nixos => &["sw/bin", "sw/sbin"],
        TargetKind::Home => &["home-path/bin"],
    };
    let mut rebuilts =
        find_rebuilt_packages(&before_closure, &after_closure, &items, executable_dirs)?;
    explain_rebuilds(&mut rebuilts);
    items.extend(rebuilts);

    let sizes = path_info(&[&before_closure, &after_closure], true);
    let size_of = |path: &Path| sizes.get(&path.display().to_string()).and_then(|(_, s)| *s);
    let size = size_of(&before_closure).zip(size_of(&after_closure));

    Ok(SystemClosureDiff {
        items,
        is_identical_closure: false,
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_closure_diff_between_nonexistent() {
        let p1 = Path::new("/nonexistent/path/1");
        let p2 = Path::new("/nonexistent/path/2");
        assert!(get_closure_diff_between(p1, p2).is_err());
    }

    #[test]
    fn test_parse_diff_closures_output() {
        let sample = r#"
antigravity-ide: 2.5.5 → ∅, -720.7 MiB
electron: 43.4.1 → 43.5.1
electron-unwrapped: 43.4.1 → 43.5.1, 2.4 MiB
kdeconnect-kde: ∅ → 20.08.2, +6599.7 KiB
flaker: 138.4 KiB
fish: 4.9.2, 4.9.2_fish → 4.9.3, 4.9.3_fish
warning: some warning
"#;
        let items = parse_diff_closures_output(sample);
        assert_eq!(items.len(), 6);

        // 1. antigravity-ide (Removed)
        assert_eq!(items[0].package, "antigravity-ide");
        assert_eq!(items[0].kind, DiffKind::Removed);
        assert_eq!(items[0].before_version.as_deref(), Some("2.5.5"));
        assert_eq!(items[0].after_version, None);
        assert_eq!(items[0].size_delta.as_deref(), Some("-720.7 MiB"));

        // 2. electron (Updated, no size)
        assert_eq!(items[1].package, "electron");
        assert_eq!(items[1].kind, DiffKind::Updated);
        assert_eq!(items[1].before_version.as_deref(), Some("43.4.1"));
        assert_eq!(items[1].after_version.as_deref(), Some("43.5.1"));
        assert_eq!(items[1].size_delta, None);

        // 3. electron-unwrapped (Updated, with size)
        assert_eq!(items[2].package, "electron-unwrapped");
        assert_eq!(items[2].kind, DiffKind::Updated);
        assert_eq!(items[2].size_delta.as_deref(), Some("2.4 MiB"));

        // 4. kdeconnect-kde (Added)
        assert_eq!(items[3].package, "kdeconnect-kde");
        assert_eq!(items[3].kind, DiffKind::Added);
        assert_eq!(items[3].before_version, None);
        assert_eq!(items[3].after_version.as_deref(), Some("20.08.2"));
        assert_eq!(items[3].size_delta.as_deref(), Some("+6599.7 KiB"));

        // 5. flaker (Rebuilt)
        assert_eq!(items[4].package, "flaker");
        assert_eq!(items[4].kind, DiffKind::Rebuilt);
        assert_eq!(items[4].size_delta.as_deref(), Some("138.4 KiB"));

        // 6. fish (Multiple versions in tag)
        assert_eq!(items[5].package, "fish");
        assert_eq!(items[5].kind, DiffKind::Updated);
        assert_eq!(
            items[5].before_version.as_deref(),
            Some("4.9.2, 4.9.2_fish")
        );
        assert_eq!(items[5].after_version.as_deref(), Some("4.9.3, 4.9.3_fish"));
    }

    #[test]
    fn test_parse_diff_closures_output_ansi_and_traces() {
        let sample = "\x1b[32mfirefox\x1b[0m: 134.0 → 135.0, +12.4 MiB\ntrace: something evaluating\nnote: nix note\n";
        let items = parse_diff_closures_output(sample);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].package, "firefox");
        assert_eq!(items[0].before_version.as_deref(), Some("134.0"));
        assert_eq!(items[0].after_version.as_deref(), Some("135.0"));
        assert_eq!(items[0].size_delta.as_deref(), Some("+12.4 MiB"));
    }

    #[test]
    fn test_parse_diff_closures_output_ascii_arrow() {
        let sample = "bash: 5.2p26 -> 5.2p32, +4.2 KiB\n";
        let items = parse_diff_closures_output(sample);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].package, "bash");
        assert_eq!(items[0].before_version.as_deref(), Some("5.2p26"));
        assert_eq!(items[0].after_version.as_deref(), Some("5.2p32"));
        assert_eq!(items[0].size_delta.as_deref(), Some("+4.2 KiB"));
        assert_eq!(items[0].kind, DiffKind::Updated);

        let sample_added = "zsh: -> 5.9, +1.2 MiB\n";
        let items_added = parse_diff_closures_output(sample_added);
        assert_eq!(items_added.len(), 1);
        assert_eq!(items_added[0].package, "zsh");
        assert_eq!(items_added[0].kind, DiffKind::Added);
        assert_eq!(items_added[0].before_version, None);
        assert_eq!(items_added[0].after_version.as_deref(), Some("5.9"));
    }

    #[test]
    fn test_strip_ansi_comprehensive() {
        assert_eq!(strip_ansi("\x1b[32mhello\x1b[0m world"), "hello world");
        assert_eq!(
            strip_ansi("\x1b]0;ignored title\x07actual text"),
            "actual text"
        );
        assert_eq!(
            strip_ansi("\x1b]0;ignored title\x1b\\actual text"),
            "actual text"
        );
        assert_eq!(strip_ansi("plain text"), "plain text");
        assert_eq!(strip_ansi(""), "");
    }

    #[test]
    fn test_parse_pkg_name_and_version() {
        assert_eq!(
            parse_pkg_name_and_version("flaker-0.2.0"),
            ("flaker".to_string(), Some("0.2.0".to_string()))
        );
        assert_eq!(
            parse_pkg_name_and_version("libunistring-1.4.2"),
            ("libunistring".to_string(), Some("1.4.2".to_string()))
        );
        assert_eq!(
            parse_pkg_name_and_version("system-path"),
            ("system-path".to_string(), None)
        );
    }

    #[test]
    fn test_format_size_delta() {
        assert_eq!(format_size_delta(0), None);
        assert_eq!(format_size_delta(200), Some("+200 B".to_string()));
        assert_eq!(format_size_delta(-907), Some("-907 B".to_string()));
        assert_eq!(format_size_delta(15360), Some("+15.0 KiB".to_string()));
    }

    #[test]
    fn test_find_rebuilt_system_packages_mock() {
        let base = crate::test_support::TempDir::new();
        let sys1 = base.join("sys1");
        let sys2 = base.join("sys2");

        let store_flaker1 =
            base.join("store/11111111111111111111111111111111-flaker-0.2.0/bin/flaker");
        let store_flaker2 =
            base.join("store/22222222222222222222222222222222-flaker-0.2.0/bin/flaker");
        let _ = fs::create_dir_all(store_flaker1.parent().unwrap());
        let _ = fs::create_dir_all(store_flaker2.parent().unwrap());
        fs::write(&store_flaker1, b"v1").unwrap();
        fs::write(&store_flaker2, b"v2-longer").unwrap();

        let sw1_bin = sys1.join("sw/bin");
        let sw2_bin = sys2.join("sw/bin");
        let _ = fs::create_dir_all(&sw1_bin);
        let _ = fs::create_dir_all(&sw2_bin);

        let _ = std::os::unix::fs::symlink(&store_flaker1, sw1_bin.join("flaker"));
        let _ = std::os::unix::fs::symlink(&store_flaker2, sw2_bin.join("flaker"));

        let rebuilts = find_rebuilt_system_packages(&sys1, &sys2, &[]).unwrap();

        assert_eq!(rebuilts.len(), 1);
        assert_eq!(rebuilts[0].package, "flaker");
        assert_eq!(rebuilts[0].after_version, Some("0.2.0".to_string()));
        assert_eq!(rebuilts[0].kind, DiffKind::Rebuilt);
        assert_eq!(rebuilts[0].size_delta, Some("+7 B".to_string()));
    }

    #[test]
    fn test_failed_closure_comparison_must_propagate() {
        let temp_dir = crate::test_support::TempDir::new();
        let before = temp_dir.join("non-store-before");
        let after = temp_dir.join("non-store-after");
        let _ = std::fs::create_dir_all(&before);
        let _ = std::fs::create_dir_all(&after);

        let result = get_closure_diff_between(&before, &after);
        assert!(
            result.is_err(),
            "expected comparison error for non-store paths, received {result:?}"
        );
    }

    #[test]
    fn generations_are_listed_newest_first_with_current_marker() {
        let dir = crate::test_support::TempDir::new();
        for number in [1, 2, 10] {
            let store = dir.join(format!("store-{number}"));
            fs::create_dir_all(&store).unwrap();
            fs::write(store.join("nixos-version"), format!("26.11.{number}\n")).unwrap();
            std::os::unix::fs::symlink(&store, dir.join(format!("system-{number}-link"))).unwrap();
        }
        std::os::unix::fs::symlink("system-2-link", dir.join("system")).unwrap();
        fs::write(dir.join("system-x-link"), "").unwrap();
        let generations = list_generations(&dir.join("system")).unwrap();
        let numbers: Vec<u64> = generations.iter().map(|g| g.number).collect();
        assert_eq!(numbers, [10, 2, 1]);
        assert!(generations[1].current && !generations[0].current);
        assert!(generations.iter().all(|g| g.same_as.is_none()));
        assert_eq!(generations[0].version.as_deref(), Some("26.11.10"));
    }

    #[test]
    fn going_back_repeatedly_never_returns_to_what_was_left() {
        let dir = crate::test_support::TempDir::new();
        // 4 went back to 2, 6 went back to 2 again after trying 5.
        let closures = [(1, "a"), (2, "b"), (3, "c"), (4, "b"), (5, "d"), (6, "b")];
        for (number, closure) in closures {
            let store = dir.join(closure);
            fs::create_dir_all(&store).unwrap();
            std::os::unix::fs::symlink(&store, dir.join(format!("system-{number}-link"))).unwrap();
        }
        let previous = |current: u64| {
            let link = dir.join("system");
            let _ = fs::remove_file(&link);
            std::os::unix::fs::symlink(format!("system-{current}-link"), &link).unwrap();
            let generations = list_generations(&link).unwrap();
            previous_generation(&generations).map(|g| g.number)
        };
        assert_eq!(previous(6), Some(1));
        assert_eq!(previous(5), Some(4));
        assert_eq!(previous(3), Some(2));
        assert_eq!(previous(1), None);
        let generations = list_generations(&dir.join("system")).unwrap();
        let repeated: Vec<Option<u64>> = generations.iter().map(|g| g.same_as).collect();
        assert_eq!(repeated, [Some(2), None, Some(2), None, None, None]);
    }

    #[test]
    fn cleanup_keeps_newest_current_and_recent_generations() {
        let generation = |number: u64, created: i64, current: bool| Generation {
            number,
            link: PathBuf::from(format!("system-{number}-link")),
            store_path: PathBuf::new(),
            created: Some(created),
            current,
            booted: false,
            version: None,
            kernel: None,
            same_as: None,
        };
        let now = 100 * 86_400;
        let generations = [
            generation(5, now - 86_400, false),
            generation(4, now - 2 * 86_400, false),
            generation(3, now - 30 * 86_400, true),
            generation(2, now - 40 * 86_400, false),
            generation(1, now - 50 * 86_400, false),
        ];
        let numbers = |selected: Vec<Generation>| -> Vec<u64> {
            selected.into_iter().map(|g| g.number).collect()
        };
        assert_eq!(
            numbers(select_old_generations(&generations, 1, None, now)),
            [4, 2, 1]
        );
        assert_eq!(
            numbers(select_old_generations(
                &generations,
                1,
                Some(7 * 86_400),
                now
            )),
            [2, 1]
        );
        assert!(select_old_generations(&generations, 10, None, now).is_empty());
    }

    #[test]
    fn search_results_use_short_attribute_names() {
        let hits = parse_search(
            r#"{"legacyPackages.x86_64-linux.htop":{"pname":"htop","version":"3.4.1","description":"process viewer"},
                "legacyPackages.x86_64-linux.btop":{"pname":"btop","version":"1.4","description":""}}"#,
        )
        .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].attr, "btop");
        assert_eq!(hits[1].version, "3.4.1");
    }
    #[test]
    fn dry_run_report_is_parsed() {
        let out = "warning: Git tree is dirty\n\
            these 4 derivations will be built:\n\
              /nix/store/aaa-hello-2.12.3_fish-completions.drv\n\
              /nix/store/bbb-unit-polkit.service.drv\n\
              /nix/store/ccc-firefox-150.0.drv\n\
              /nix/store/ddd-nixos-system-box-26.11.drv\n\
            these 2 paths will be fetched (63.4 KiB download, 273.0 KiB unpacked):\n\
              /nix/store/eee-hello-2.12.3\n\
              /nix/store/fff-zlib-1.3\n";
        let plan = parse_dry_run(out);
        assert_eq!(plan.build.len(), 4);
        assert_eq!(plan.fetch_count, 2);
        assert_eq!(
            plan.fetch_size.as_deref(),
            Some("63.4 KiB download, 273.0 KiB unpacked")
        );
        assert_eq!(plan.packages(), vec!["firefox-150.0"]);
        let single = parse_dry_run("this derivation will be built:\n  /nix/store/x-foo-1.0.drv\n");
        assert_eq!(single.packages(), vec!["foo-1.0"]);
    }

    #[test]
    fn path_info_in_both_formats() {
        let object =
            r#"{"/nix/store/a-foo-1":{"references":["/nix/store/b-glibc-2.44"],"closureSize":10}}"#;
        let array = r#"[{"path":"/nix/store/a-foo-1","references":["b-glibc-2.44"]}]"#;
        let from_object = parse_path_info(object);
        assert_eq!(
            from_object.get("/nix/store/a-foo-1"),
            Some(&(vec!["/nix/store/b-glibc-2.44".to_string()], Some(10)))
        );
        let from_array = parse_path_info(array);
        assert_eq!(
            from_array.get("/nix/store/a-foo-1").map(|(r, _)| r.clone()),
            Some(vec!["/nix/store/b-glibc-2.44".to_string()])
        );
        assert!(parse_path_info("not json").is_empty());
    }

    #[test]
    fn rebuild_causes_are_changed_references() {
        let before = vec![
            "/nix/store/1-glibc-2.44".to_string(),
            "/nix/store/2-zlib-1.3".to_string(),
            "/nix/store/3-foo-1".to_string(),
        ];
        let after = vec![
            "/nix/store/4-glibc-2.44".to_string(),
            "/nix/store/2-zlib-1.3".to_string(),
            "/nix/store/5-foo-1".to_string(),
        ];
        let changed = changed_references(&before, &after, "foo-1");
        assert_eq!(changed, vec!["glibc-2.44".to_string()]);
        let item = ClosureDiffItem {
            package: "foo".to_string(),
            before_version: None,
            after_version: None,
            size_delta: None,
            kind: DiffKind::Rebuilt,
            raw: String::new(),
            because: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            roots: None,
        };
        assert_eq!(because_text(&item).as_deref(), Some("via a, b, c +1"));
    }

    #[test]
    fn closure_size_change_is_readable() {
        let diff = SystemClosureDiff {
            items: Vec::new(),
            is_identical_closure: false,
            size: Some((
                2 * 1024 * 1024 * 1024,
                2 * 1024 * 1024 * 1024 + 5 * 1024 * 1024,
            )),
        };
        assert_eq!(
            size_change(&diff).as_deref(),
            Some("2.0 GiB → 2.0 GiB (+5.0 MiB)")
        );
        assert_eq!(human_size(512), "512.0 B");
    }
}
