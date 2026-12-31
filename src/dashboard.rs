//! The Home screen: what this computer needs, as cards with one action each,
//! and the software installed on it.
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::actions::lock::LockedInput;
use crate::actions::nix::{self, Generation};
use crate::actions::{FlakeContext, Target, TargetKind, git, run_silent};
use crate::config::Config;
use crate::flow;
use crate::state::Entry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Bad,
    Info,
}

/// What Enter does on a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardAction {
    Update,
    Apply,
    ShowChanges,
    ShowHistory,
    ShowUpdates,
    Clean,
    Doctor,
    /// Make the configuration's files those of this commit again.
    Restore(String),
    UseTarget(Target),
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub title: String,
    pub note: String,
    pub tone: Tone,
    pub detail: Vec<String>,
    pub action: CardAction,
    /// Shown as "⏎ <label>".
    pub action_label: &'static str,
}

impl Card {
    fn new(tone: Tone, title: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            note: note.into(),
            tone,
            detail: Vec::new(),
            action: CardAction::Nothing,
            action_label: "",
        }
    }

    fn on_enter(mut self, label: &'static str, action: CardAction) -> Self {
        self.action_label = label;
        self.action = action;
        self
    }

    fn with(mut self, line: impl Into<String>) -> Self {
        self.detail.push(line.into());
        self
    }
}

/// Everything the cards are computed from.
pub struct Facts<'a> {
    pub ctx: &'a FlakeContext,
    pub config: &'a Config,
    pub host: &'a str,
    pub nixos_version: Option<&'a str>,
    pub kernel: Option<&'a str>,
    pub inputs: &'a [(String, Option<LockedInput>)],
    pub generations: &'a [Generation],
    pub journal: &'a std::collections::HashMap<String, Entry>,
    pub repo: Option<&'a git::RepoStatus>,
    pub targets: &'a [Target],
    /// The closure running now, and the one the machine starts with.
    pub running: Option<PathBuf>,
    pub default: Option<PathBuf>,
}

const DAY: i64 = 24 * 60 * 60;

fn machine(facts: &Facts<'_>) -> Card {
    let current = facts.generations.iter().find(|g| g.current);
    let title = match facts.ctx.target.kind {
        TargetKind::Nixos => format!(
            "{} · NixOS {}",
            facts.host,
            facts
                .nixos_version
                .map(|v| v.split('.').take(2).collect::<Vec<_>>().join("."))
                .unwrap_or_else(|| "?".to_string())
        ),
        TargetKind::Home => format!("{} · Home Manager", facts.host),
    };
    let note = current.map_or_else(
        || "no generations yet".to_string(),
        |g| {
            format!(
                "generation {}{}",
                g.number,
                g.created
                    .map(|t| format!(", applied {} ago", crate::timefmt::age(t)))
                    .unwrap_or_default()
            )
        },
    );
    let mut card = Card::new(Tone::Info, title, note).on_enter("history", CardAction::ShowHistory);
    if let Some(version) = facts.nixos_version {
        card = card.with(format!("NixOS {version}"));
    }
    if let Some(kernel) = facts.kernel {
        card = card.with(format!("kernel {kernel}"));
    }
    card = card
        .with(format!("configuration {}", facts.ctx.target.display()))
        .with(format!("flake {}", facts.ctx.flake_ref));
    if let Some(entry) =
        current.and_then(|g| facts.journal.get(&g.store_path.display().to_string()))
        && !entry.summary.is_empty()
    {
        card = card.with(format!("last change: {}", entry.summary));
    }
    card
}

fn updates(facts: &Facts<'_>, now: i64) -> Card {
    let mut dated: Vec<(&str, i64)> = facts
        .inputs
        .iter()
        .filter_map(|(name, input)| {
            let input = input.as_ref()?;
            (input.follows.is_none())
                .then_some(())
                .and(input.last_modified.map(|t| (name.as_str(), t)))
        })
        .collect();
    dated.sort_by_key(|(_, time)| *time);
    let nixpkgs = dated
        .iter()
        .find(|(name, _)| *name == "nixpkgs")
        .or_else(|| dated.iter().find(|(name, _)| name.starts_with("nixpkgs")))
        .copied();
    let Some((name, time)) = nixpkgs.or_else(|| dated.last().copied()) else {
        return Card::new(Tone::Info, "No locked inputs", "nothing to update")
            .on_enter("inputs", CardAction::ShowUpdates);
    };
    let days = now.saturating_sub(time) / DAY;
    let tone = match days {
        0..=13 => Tone::Good,
        14..=45 => Tone::Warn,
        _ => Tone::Bad,
    };
    let title = match days {
        0 => format!("{name} is from today"),
        1 => format!("{name} is 1 day old"),
        days => format!("{name} is {days} days old"),
    };
    let mut card = Card::new(
        tone,
        title,
        "u updates flake.lock · U also builds and applies",
    )
    .on_enter("update", CardAction::Update);
    for (input, time) in &dated {
        let days = now.saturating_sub(*time) / DAY;
        let unit = if days == 1 { "day" } else { "days" };
        card = card.with(format!("{input:<20} {days} {unit}"));
    }
    card
}

fn configuration(facts: &Facts<'_>) -> Card {
    let Some(repo) = facts.repo else {
        return Card::new(Tone::Info, "Configuration", facts.ctx.flake_ref.clone())
            .on_enter("apply", CardAction::Apply)
            .with("Not a Git checkout: changes are not tracked.");
    };
    // What the closures were built from, as Flaker recorded it.
    let entry =
        |closure: &Option<PathBuf>| facts.journal.get(&closure.as_ref()?.display().to_string());
    let applied = entry(&facts.default);
    let drift = applied.and_then(|entry| flow::drift(facts.ctx, facts.journal, entry));
    let matches = drift.as_ref().is_some_and(|drift| drift.matches);
    let undone = drift.as_ref().filter(|drift| drift.went_back);
    let runs_default = facts.running == facts.default;
    let runs_untried = !runs_default
        && entry(&facts.running)
            .and_then(|entry| flow::drift(facts.ctx, facts.journal, entry))
            .is_some_and(|drift| drift.matches);

    let mut card = if matches && !runs_default {
        Card::new(
            Tone::Info,
            "The configuration starts with the next boot",
            "another generation is running now",
        )
        .on_enter("history", CardAction::ShowHistory)
    } else if matches && repo.is_dirty() {
        Card::new(
            Tone::Info,
            "The system runs the configuration",
            format!("{} file(s) not committed; c commits", repo.changes.len()),
        )
        .on_enter("show changes", CardAction::ShowChanges)
    } else if matches {
        Card::new(
            Tone::Good,
            "The system runs the committed configuration",
            "nothing to apply",
        )
        .on_enter("history", CardAction::ShowHistory)
    } else if runs_untried {
        Card::new(
            Tone::Warn,
            "The configuration is only active until the next reboot",
            "s keeps it",
        )
        .on_enter("apply", CardAction::Apply)
    } else if repo.is_dirty() {
        Card::new(
            Tone::Warn,
            format!(
                "{} changed file(s) in the configuration",
                repo.changes.len()
            ),
            if undone.is_some() {
                "s applies them and what going back undid"
            } else {
                "s applies them; c commits"
            },
        )
        .on_enter("show changes", CardAction::ShowChanges)
    } else if let (Some(_), Some(commit)) = (undone, applied.and_then(|entry| entry.commit.clone()))
    {
        Card::new(
            Tone::Warn,
            "The system went back, the configuration did not",
            format!(
                "the system is at {}; s would apply the newer changes again",
                git::short(&commit)
            ),
        )
        .on_enter("bring the configuration back", CardAction::Restore(commit))
    } else if applied.is_some() {
        Card::new(
            Tone::Warn,
            "The configuration differs from the system",
            "s builds and applies it",
        )
        .on_enter("apply", CardAction::Apply)
    } else {
        Card::new(
            Tone::Info,
            "Configuration is committed",
            "not applied through Flaker yet",
        )
        .on_enter("apply", CardAction::Apply)
    };
    if let Some(drift) = &drift
        && !drift.matches
        && !drift.pending.is_empty()
    {
        card = card.with(if drift.went_back {
            "In the configuration, but not in the system:"
        } else {
            "Commits since the last apply:"
        });
        for commit in drift.pending.iter().take(8) {
            card = card.with(format!("  {}", commit.line()));
        }
        if drift.pending.len() > 8 {
            card = card.with(format!(
                "  … and {} more",
                drift.pending.len().saturating_sub(8)
            ));
        }
    }
    for change in repo.changes.iter().take(8) {
        card = card.with(format!("{} {}", change.code, change.path));
    }
    if repo.ahead > 0 {
        card = card.with(format!("{} commit(s) not pushed (P pushes)", repo.ahead));
    }
    if repo.behind > 0 {
        card = card.with(format!("{} commit(s) to pull (p pulls)", repo.behind));
    }
    card
}

fn reboot() -> Option<Card> {
    let parts = crate::doctor::reboot_parts()?;
    (!parts.is_empty()).then(|| {
        Card::new(
            Tone::Warn,
            "Reboot to finish the update",
            format!("new {}", parts.join(", ")),
        )
        .with("The running kernel is older than the applied configuration.")
        .with("Everything else is already active; reboot when convenient.")
    })
}

fn failed_services() -> Option<Card> {
    let (system, user) = crate::doctor::failed_units();
    if system.is_empty() && user.is_empty() {
        return None;
    }
    let mut card = Card::new(
        Tone::Bad,
        format!(
            "{} service(s) failed",
            system.len().saturating_add(user.len())
        ),
        system
            .iter()
            .chain(&user)
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
            .join(", "),
    )
    .on_enter("diagnose", CardAction::Doctor);
    for unit in &system {
        card = card.with(format!("{unit}: journalctl -b -e -u {unit}"));
    }
    for unit in &user {
        card = card.with(format!("{unit}: journalctl --user -b -e -u {unit}"));
    }
    Some(card)
}

fn storage(facts: &Facts<'_>) -> Card {
    let count = facts.generations.len();
    let keep = facts.config.clean.keep;
    let disk = crate::doctor::disk();
    let low = disk.is_some_and(|(available, total)| crate::doctor::space_is_low(available, total));
    let many = count > keep.saturating_add(10);
    let tone = if low {
        Tone::Bad
    } else if many {
        Tone::Warn
    } else {
        Tone::Good
    };
    let title = disk.map_or_else(
        || "Disk space unknown".to_string(),
        |(available, _)| format!("{} free", crate::doctor::gib(available)),
    );
    let note = format!(
        "{count} generation(s){}",
        if many || low { ", x cleans up" } else { "" }
    );
    let mut card = Card::new(tone, title, note).on_enter("clean up", CardAction::Clean);
    if let Some((available, total)) = disk {
        card = card.with(format!(
            "{} of {} free on /nix",
            crate::doctor::gib(available),
            crate::doctor::gib(total)
        ));
    }
    card.with(format!(
        "Cleaning keeps the newest {keep} generations, the current and the booted one."
    ))
}

fn target_card(facts: &Facts<'_>) -> Option<Card> {
    if facts.targets.len() < 2 {
        return None;
    }
    let index = facts
        .targets
        .iter()
        .position(|t| *t == facts.ctx.target)
        .unwrap_or(0);
    let next = facts
        .targets
        .get(index.saturating_add(1) % facts.targets.len())?
        .clone();
    let mut card = Card::new(
        Tone::Info,
        format!("Managing {}", facts.ctx.target.display()),
        format!("⏎ switches to {}", next.display()),
    )
    .on_enter("switch configuration", CardAction::UseTarget(next));
    for target in facts.targets {
        card = card.with(target.display());
    }
    Some(card)
}

/// The cards, most urgent first after the machine itself.
pub fn cards(facts: &Facts<'_>) -> Vec<Card> {
    let now = crate::timefmt::now();
    let mut urgent: Vec<Card> = Vec::new();
    urgent.extend(failed_services());
    urgent.extend(reboot());
    let mut cards = vec![machine(facts)];
    cards.append(&mut urgent);
    cards.push(configuration(facts));
    cards.push(updates(facts, now));
    cards.push(storage(facts));
    cards.extend(target_card(facts));
    cards
}

/// Where an installed package comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    System,
    Home,
}

/// What a package is, judged by what it installs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// Has a launcher entry in `share/applications`.
    App,
    /// Puts commands on PATH.
    Tool,
    Font,
    /// Icons, cursors, GTK/Qt themes.
    Theme,
    /// Libraries, drivers, data and other system parts.
    Other,
}

impl Kind {
    pub const fn title(self) -> &'static str {
        match self {
            Self::App => "Applications",
            Self::Tool => "Command-line tools",
            Self::Font => "Fonts",
            Self::Theme => "Themes & icons",
            Self::Other => "Libraries & system parts",
        }
    }
}

/// A launcher entry: what the desktop shows for an application.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Launcher {
    pub name: String,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub version: Option<String>,
    pub origin: Origin,
    pub kind: Kind,
    /// Visible launcher entries, for applications.
    pub launchers: Vec<Launcher>,
    /// The main output when installed, else the first one.
    pub path: PathBuf,
    /// Extra outputs installed alongside, e.g. `man`, `bin`.
    pub outputs: Vec<String>,
}

/// `acl-2.4.0-man` → (`acl`, `2.4.0`, `man`); `firefox-150.0` → (`firefox`, `150.0`, none).
/// The version starts at the first dash-separated part that begins with a digit.
pub fn split_store_name(name: &str) -> (String, Option<String>, Option<String>) {
    let parts: Vec<&str> = name.split('-').collect();
    let starts_with_digit = |part: &&str| part.chars().next().is_some_and(|c| c.is_ascii_digit());
    let Some(first) = parts
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, part)| starts_with_digit(part))
        .map(|(index, _)| index)
    else {
        return (name.to_string(), None, None);
    };
    let mut end = parts.len();
    let mut output = None;
    if end > first.saturating_add(1)
        && let Some(last) = parts.last()
        && !starts_with_digit(last)
    {
        output = Some((*last).to_string());
        end = end.saturating_sub(1);
    }
    let pkg = parts.get(..first).unwrap_or_default().join("-");
    let version = parts.get(first..end).unwrap_or_default().join("-");
    (pkg, Some(version), output)
}

/// Store entries of a profile that are plumbing, not software.
fn is_internal(name: &str, version: Option<&str>) -> bool {
    version.is_none()
        && (name.contains('.')
            || matches!(
                name,
                "home-configuration-reference-manpage" | "cleanup" | "link" | "empty-directory"
            ))
}

/// The `[Desktop Entry]` of a launcher file, unless it is hidden from menus.
pub fn parse_launcher(text: &str) -> Option<Launcher> {
    let mut launcher = Launcher::default();
    let mut in_entry = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "Name" => launcher.name = value.trim().to_string(),
            "Comment" => launcher.comment = Some(value.trim().to_string()),
            "NoDisplay" | "Hidden" if value.trim() == "true" => return None,
            "Type" if value.trim() != "Application" => return None,
            _ => {}
        }
    }
    (!launcher.name.is_empty()).then_some(launcher)
}

fn has_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// Sorts a package into a kind by looking at its store path.
fn classify(package: &mut Package) {
    let root = package.path.clone();
    let mut launchers: Vec<Launcher> = std::fs::read_dir(root.join("share/applications"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "desktop"))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| parse_launcher(&text))
        .collect();
    launchers.sort_by(|a, b| a.name.cmp(&b.name));
    launchers.dedup_by(|a, b| a.name == b.name);
    package.kind = if !launchers.is_empty() {
        Kind::App
    } else if has_entries(&root.join("bin")) {
        Kind::Tool
    } else if has_entries(&root.join("share/fonts")) {
        Kind::Font
    } else if has_entries(&root.join("share/icons")) || has_entries(&root.join("share/themes")) {
        Kind::Theme
    } else {
        Kind::Other
    };
    package.launchers = launchers;
}

impl Package {
    /// What the list shows: the launcher name for an application.
    pub fn label(&self) -> &str {
        match self.launchers.as_slice() {
            [only] if self.kind == Kind::App => &only.name,
            _ => &self.name,
        }
    }

    /// Programs the package puts on PATH.
    pub fn programs(&self) -> Vec<String> {
        let mut programs: Vec<String> = std::fs::read_dir(self.path.join("bin"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect();
        programs.sort();
        programs
    }
}

/// Packages from store paths such as `/nix/store/<hash>-firefox-150.0`, one per package.
pub fn packages_from(paths: &str, origin: Origin) -> Vec<Package> {
    let mut packages: Vec<Package> = Vec::new();
    for line in paths.lines() {
        let path = Path::new(line.trim());
        let Some((_, store_name)) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|base| base.split_once('-'))
        else {
            continue;
        };
        let (name, version, output) = split_store_name(store_name);
        if is_internal(&name, version.as_deref()) {
            continue;
        }
        if let Some(existing) = packages
            .iter_mut()
            .find(|p| p.name == name && p.version == version)
        {
            match output {
                Some(output) => existing.outputs.push(output),
                // The main output wins as the path shown; earlier outputs are listed already.
                None => existing.path = path.to_path_buf(),
            }
            continue;
        }
        packages.push(Package {
            name,
            version,
            origin,
            path: path.to_path_buf(),
            outputs: output.into_iter().collect(),
            kind: Kind::Other,
            launchers: Vec::new(),
        });
    }
    packages
}

/// Groups by kind, then alphabetically by what the list shows.
pub fn sort_packages(packages: &mut [Package]) {
    packages.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.label().to_lowercase().cmp(&b.label().to_lowercase()))
            .then(a.origin.cmp(&b.origin))
    });
}

fn references(path: &Path) -> String {
    run_silent(
        Command::new("nix-store")
            .args(["-q", "--references"])
            .arg(path),
    )
    .ok()
    .filter(|output| output.status.success())
    .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    .unwrap_or_default()
}

/// Installed software: `environment.systemPackages` and Home Manager's `home.packages`.
pub fn installed() -> Vec<Package> {
    let mut packages = packages_from(
        &references(Path::new("/run/current-system/sw")),
        Origin::System,
    );
    if let Some(home) = nix::current_home() {
        // Ask for the profile itself, not for a path inside the generation.
        if let Ok(home_path) = std::fs::canonicalize(home.join("home-path")) {
            packages.extend(packages_from(&references(&home_path), Origin::Home));
        }
    }
    packages.iter_mut().for_each(classify);
    sort_packages(&mut packages);
    packages.dedup_by(|a, b| a.path == b.path);
    packages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_are_named_versioned_and_merged() {
        let out = "/nix/store/aaa-firefox-150.0\n/nix/store/bbb-nixos-help\n\n\
                   /nix/store/ccc-acl-2.4.0-man\n/nix/store/ddd-acl-2.4.0-bin\n\
                   /nix/store/eee-acl-2.4.0\n/nix/store/fff-hm-session-vars.sh\n";
        let packages = packages_from(out, Origin::System);
        let names: Vec<&str> = packages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["firefox", "nixos-help", "acl"]);
        assert_eq!(packages[0].version.as_deref(), Some("150.0"));
        assert_eq!(packages[1].version, None);
        assert_eq!(packages[2].path, PathBuf::from("/nix/store/eee-acl-2.4.0"));
        assert_eq!(packages[2].outputs, ["man", "bin"]);
    }

    #[test]
    fn launchers_skip_hidden_entries() {
        let shown = "[Desktop Entry]\nType=Application\nName=Firefox\nComment=Browse the web\n\
                     [Desktop Action new]\nName=New Window\n";
        assert_eq!(
            parse_launcher(shown),
            Some(Launcher {
                name: "Firefox".into(),
                comment: Some("Browse the web".into())
            })
        );
        assert_eq!(
            parse_launcher("[Desktop Entry]\nName=Helper\nNoDisplay=true\n"),
            None
        );
        assert_eq!(parse_launcher("[Desktop Entry]\nType=Link\nName=x\n"), None);
    }

    #[test]
    fn packages_group_by_kind() {
        let mut packages = packages_from(
            "/nix/store/a-zsh-5.9\n/nix/store/b-firefox-150.0\n/nix/store/c-awk-1.0\n",
            Origin::System,
        );
        packages[1].kind = Kind::App;
        packages[0].kind = Kind::Tool;
        packages[2].kind = Kind::Tool;
        sort_packages(&mut packages);
        let names: Vec<&str> = packages.iter().map(Package::label).collect();
        assert_eq!(names, ["firefox", "awk", "zsh"]);
    }

    #[test]
    fn store_names_split_into_name_version_output() {
        let split = |s: &str| split_store_name(s);
        assert_eq!(
            split("glibc-2.44-79-bin"),
            ("glibc".into(), Some("2.44-79".into()), Some("bin".into()))
        );
        assert_eq!(
            split("bash-interactive-5.3p20"),
            ("bash-interactive".into(), Some("5.3p20".into()), None)
        );
        assert_eq!(split("nixos-version"), ("nixos-version".into(), None, None));
        assert_eq!(
            split("python3.14-libvirt-python-12.8.0"),
            (
                "python3.14-libvirt-python".into(),
                Some("12.8.0".into()),
                None
            )
        );
    }

    fn input(age_days: i64, now: i64) -> Option<LockedInput> {
        Some(LockedInput {
            kind: "github".to_string(),
            last_modified: Some(now - age_days * DAY),
            ..LockedInput::default()
        })
    }

    #[test]
    fn update_card_follows_nixpkgs_age() {
        let ctx = crate::actions::FlakeContext {
            flake_dir: PathBuf::from("/etc/nixos"),
            flake_ref: "/etc/nixos".to_string(),
            nixos_hosts: vec!["box".to_string()],
            home_configs: Vec::new(),
            target: Target::nixos("box"),
            is_git: false,
            needs_sudo: false,
            nix_args: Vec::new(),
        };
        let config = Config::default();
        let now = 1_800_000_000;
        let journal = std::collections::HashMap::new();
        let make = |inputs: &[(String, Option<LockedInput>)]| {
            let facts = Facts {
                ctx: &ctx,
                config: &config,
                host: "box",
                nixos_version: Some("26.11.20261217.d33083e"),
                kernel: None,
                inputs,
                generations: &[],
                journal: &journal,
                repo: None,
                targets: &[],
                running: None,
                default: None,
            };
            (updates(&facts, now), machine(&facts))
        };
        let fresh = [
            ("nixpkgs".to_string(), input(3, now)),
            ("hm".to_string(), input(90, now)),
        ];
        let (card, machine) = make(&fresh);
        assert_eq!(card.tone, Tone::Good);
        assert_eq!(card.title, "nixpkgs is 3 days old");
        assert_eq!(card.action, CardAction::Update);
        assert_eq!(machine.title, "box · NixOS 26.11");
        let stale = [("nixpkgs".to_string(), input(60, now))];
        assert_eq!(make(&stale).0.tone, Tone::Bad);
    }

    /// A repository with a commit per title, and a journal that applied each of them.
    fn applied_history(
        titles: &[&str],
    ) -> (
        crate::test_support::TempDir,
        Vec<String>,
        std::collections::HashMap<String, Entry>,
    ) {
        let dir = crate::test_support::TempDir::new();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&dir)
                .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        let mut hashes = Vec::new();
        let mut journal = std::collections::HashMap::new();
        for title in titles {
            std::fs::write(dir.join("flake.nix"), title).unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", title]);
            let hash = git(&["rev-parse", "HEAD"]);
            let store_path = format!("/nix/store/{title}");
            journal.insert(
                store_path.clone(),
                Entry {
                    store_path,
                    mode: "switch".to_string(),
                    commit: Some(hash.clone()),
                    ..Entry::default()
                },
            );
            hashes.push(hash);
        }
        (dir, hashes, journal)
    }

    #[test]
    fn configuration_card_tells_going_back_from_new_commits() {
        let (dir, hashes, mut journal) = applied_history(&["one", "two", "three"]);
        let ctx = crate::actions::FlakeContext {
            flake_dir: dir.to_path_buf(),
            flake_ref: dir.display().to_string(),
            nixos_hosts: vec!["box".to_string()],
            home_configs: Vec::new(),
            target: Target::nixos("box"),
            is_git: true,
            needs_sudo: false,
            nix_args: Vec::new(),
        };
        let config = Config::default();
        let card =
            |journal: &std::collections::HashMap<String, Entry>, running: &str, default: &str| {
                let repo = git::status(&dir).unwrap();
                configuration(&Facts {
                    ctx: &ctx,
                    config: &config,
                    host: "box",
                    nixos_version: None,
                    kernel: None,
                    inputs: &[],
                    generations: &[],
                    journal,
                    repo: Some(&repo),
                    targets: &[],
                    running: Some(PathBuf::from(format!("/nix/store/{running}"))),
                    default: Some(PathBuf::from(format!("/nix/store/{default}"))),
                })
            };
        assert_eq!(card(&journal, "three", "three").tone, Tone::Good);

        // The system went back to the first configuration; the files did not.
        let back = card(&journal, "one", "one");
        assert_eq!(back.action, CardAction::Restore(hashes[0].clone()));
        let detail = back.detail.join("\n");
        assert!(
            detail.contains("three") && detail.contains("two"),
            "{detail}"
        );

        // Applied for the next boot, or an older generation chosen in the boot menu.
        assert!(card(&journal, "one", "three").title.contains("next boot"));
        // Tried with `test`: running, but not what the machine starts with.
        let tried = card(&journal, "three", "one");
        assert!(tried.title.contains("until the next reboot"));
        assert_eq!(tried.action, CardAction::Apply);

        // Commits that were never applied are simply new.
        journal.remove("/nix/store/two");
        journal.remove("/nix/store/three");
        let new = card(&journal, "one", "one");
        assert_eq!(new.action, CardAction::Apply);
        assert!(new.detail.iter().any(|line| line.contains("three")));

        // Files brought back without a commit describe the system all the same.
        git::restore_files(&dir, false, &hashes[0]).unwrap();
        let uncommitted = card(&journal, "one", "one");
        assert_eq!(uncommitted.title, "The system runs the configuration");
    }
}
