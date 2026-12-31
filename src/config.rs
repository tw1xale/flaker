//! `~/.config/flaker/config.toml`. Unknown keys from older versions (themes,
//! palettes, commit templates) are accepted and ignored.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Where the flake lives and which external programs to use.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneralConfig {
    #[serde(default)]
    pub flake_dir: String,

    #[serde(default)]
    pub flake_target: String,

    /// External Git client command, split on whitespace (no shell). Empty means "lazygit".
    #[serde(default)]
    pub git_client: String,

    /// Editor for flake files. Empty uses $VISUAL, then $EDITOR, then `nano`.
    #[serde(default)]
    pub editor: String,

    /// Render builds with nix-output-monitor when `nom` is installed.
    #[serde(default = "default_true")]
    pub nom: bool,

    /// Extra arguments for every `nix build`, e.g. `["--show-trace"]`.
    #[serde(default)]
    pub nix_args: Vec<String>,

    /// When to check the binary cache before building.
    #[serde(default)]
    pub cache_check: CacheCheck,

    /// Pre-0.3 retention setting; still honoured as `clean.keep_since` when that is unset.
    #[serde(default)]
    pub gc_delete_older_than: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            flake_dir: String::new(),
            flake_target: String::new(),
            git_client: String::new(),
            editor: String::new(),
            nom: true,
            nix_args: Vec::new(),
            cache_check: CacheCheck::default(),
            gc_delete_older_than: String::new(),
        }
    }
}

const fn default_true() -> bool {
    true
}

fn split_command<'a>(command: &'a str, fallback: &'a str) -> Vec<&'a str> {
    let parts: Vec<&str> = command.split_whitespace().collect();
    if parts.is_empty() {
        vec![fallback]
    } else {
        parts
    }
}

impl GeneralConfig {
    /// Program and arguments of the external Git client.
    pub fn git_client_command(&self) -> Vec<&str> {
        split_command(&self.git_client, "lazygit")
    }

    /// Editor command line from the config or the environment.
    pub fn editor_command(&self) -> Vec<String> {
        let configured = if self.editor.trim().is_empty() {
            ["VISUAL", "EDITOR"]
                .iter()
                .filter_map(|name| std::env::var(name).ok())
                .find(|command| !command.trim().is_empty())
                .unwrap_or_default()
        } else {
            self.editor.clone()
        };
        split_command(&configured, "nano")
            .into_iter()
            .map(str::to_string)
            .collect()
    }
}

/// When a build first shows what will be downloaded and what compiled locally.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheCheck {
    /// After inputs were updated: that is when large local builds appear.
    #[default]
    Update,
    Always,
    Never,
}

/// Whether Flaker asks before a Git step, does it unasked, or never does it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    #[default]
    Ask,
    Always,
    Never,
}

/// Git is optional: these settings decide what happens after a successful operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitConfig {
    /// Offer to commit after switch/boot/test/update when the tree has changes.
    #[serde(default)]
    pub commit: Policy,

    /// Push after Flaker made a commit.
    #[serde(default)]
    pub push: Policy,

    /// Fetch before updating inputs so updates start from the latest upstream lock.
    #[serde(default = "default_true")]
    pub fetch_before_update: bool,

    /// Offer `git add -N` for new files, which Nix ignores until Git tracks them.
    #[serde(default = "default_true")]
    pub track_new_files: bool,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            commit: Policy::Ask,
            push: Policy::Ask,
            fetch_before_update: true,
            track_new_files: true,
        }
    }
}

/// Retention for `flaker clean` and the cleanup dialog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanConfig {
    /// Always keep this many newest generations per profile.
    #[serde(default = "default_keep")]
    pub keep: usize,

    /// Also keep generations younger than this age (e.g. "7d", "12h"); empty disables.
    #[serde(default)]
    pub keep_since: Option<String>,

    /// Clean the Home Manager profile too.
    #[serde(default = "default_true")]
    pub home: bool,

    /// Remove `result` out-links and `.direnv` roots in your home directory.
    #[serde(default)]
    pub gcroots: bool,

    /// Run `nix store optimise` afterwards.
    #[serde(default)]
    pub optimise: bool,
}

const fn default_keep() -> usize {
    3
}

impl Default for CleanConfig {
    fn default() -> Self {
        Self {
            keep: default_keep(),
            keep_since: None,
            home: true,
            gcroots: false,
            optimise: false,
        }
    }
}

/// Navigation keys. Action keys are fixed and listed in the help screen (`?`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeybindingsConfig {
    #[serde(default = "default_up")]
    pub up: Vec<String>,

    #[serde(default = "default_down")]
    pub down: Vec<String>,

    #[serde(default = "default_page_up")]
    pub page_up: Vec<String>,

    #[serde(default = "default_page_down")]
    pub page_down: Vec<String>,

    #[serde(default = "default_home")]
    pub home: Vec<String>,

    #[serde(default = "default_end")]
    pub end: Vec<String>,

    #[serde(default = "default_select")]
    pub select: Vec<String>,

    #[serde(default = "default_back")]
    pub back: Vec<String>,

    #[serde(default = "default_quit")]
    pub quit: Vec<String>,

    #[serde(default = "default_clear_input")]
    pub clear_input: Vec<String>,
}

fn keys(list: &[&str]) -> Vec<String> {
    list.iter().map(|key| (*key).to_string()).collect()
}

fn default_up() -> Vec<String> {
    keys(&["Up", "k"])
}

fn default_down() -> Vec<String> {
    keys(&["Down", "j"])
}

fn default_page_up() -> Vec<String> {
    keys(&["PageUp", "Ctrl-u"])
}

fn default_page_down() -> Vec<String> {
    keys(&["PageDown", "Ctrl-d"])
}

fn default_home() -> Vec<String> {
    keys(&["Home", "<"])
}

fn default_end() -> Vec<String> {
    keys(&["End", ">"])
}

fn default_select() -> Vec<String> {
    keys(&["Enter"])
}

fn default_back() -> Vec<String> {
    keys(&["Esc"])
}

fn default_quit() -> Vec<String> {
    keys(&["q", "Ctrl-c"])
}

fn default_clear_input() -> Vec<String> {
    keys(&["Ctrl-u"])
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        Self {
            up: default_up(),
            down: default_down(),
            page_up: default_page_up(),
            page_down: default_page_down(),
            home: default_home(),
            end: default_end(),
            select: default_select(),
            back: default_back(),
            quit: default_quit(),
            clear_input: default_clear_input(),
        }
    }
}

impl KeybindingsConfig {
    fn any(list: &[String], key: &KeyEvent) -> bool {
        list.iter().any(|k| matches_key(key, k))
    }

    pub fn is_up(&self, key: &KeyEvent) -> bool {
        Self::any(&self.up, key)
    }

    pub fn is_down(&self, key: &KeyEvent) -> bool {
        Self::any(&self.down, key)
    }

    pub fn is_page_up(&self, key: &KeyEvent) -> bool {
        Self::any(&self.page_up, key)
    }

    pub fn is_page_down(&self, key: &KeyEvent) -> bool {
        Self::any(&self.page_down, key)
    }

    pub fn is_home(&self, key: &KeyEvent) -> bool {
        Self::any(&self.home, key)
    }

    pub fn is_end(&self, key: &KeyEvent) -> bool {
        Self::any(&self.end, key)
    }

    pub fn is_select(&self, key: &KeyEvent) -> bool {
        Self::any(&self.select, key)
    }

    pub fn is_back(&self, key: &KeyEvent) -> bool {
        Self::any(&self.back, key)
    }

    pub fn is_quit(&self, key: &KeyEvent) -> bool {
        Self::any(&self.quit, key)
    }

    pub fn is_clear_input(&self, key: &KeyEvent) -> bool {
        Self::any(&self.clear_input, key)
    }
}

/// Global Flaker application configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub general: GeneralConfig,

    #[serde(default)]
    pub git: GitConfig,

    #[serde(default)]
    pub clean: CleanConfig,

    #[serde(default)]
    pub keybindings: KeybindingsConfig,
}

impl Config {
    /// Retention age in seconds, from `clean.keep_since` or the legacy setting.
    pub fn keep_since_seconds(&self) -> Option<i64> {
        let configured = self
            .clean
            .keep_since
            .as_deref()
            .unwrap_or(&self.general.gc_delete_older_than);
        crate::timefmt::parse_duration(configured)
    }
}

/// Matches a crossterm KeyEvent against a string such as "Up", "k", "G", "Ctrl-c", "Enter".
///
/// Single letters are case-sensitive so that `g` and `G` can be bound separately.
pub fn matches_key(key: &KeyEvent, key_str: &str) -> bool {
    let s = key_str.trim();

    if let Some(rest) = s.to_lowercase().strip_prefix("ctrl-")
        && let Some(target_char) = rest.chars().next()
        && rest.chars().count() == 1
    {
        return key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char(c) if c.eq_ignore_ascii_case(&target_char));
    }
    let named = [
        ("enter", KeyCode::Enter),
        ("return", KeyCode::Enter),
        ("esc", KeyCode::Esc),
        ("escape", KeyCode::Esc),
        ("tab", KeyCode::Tab),
        ("backspace", KeyCode::Backspace),
        ("space", KeyCode::Char(' ')),
        ("up", KeyCode::Up),
        ("down", KeyCode::Down),
        ("left", KeyCode::Left),
        ("right", KeyCode::Right),
        ("pageup", KeyCode::PageUp),
        ("page_up", KeyCode::PageUp),
        ("pagedown", KeyCode::PageDown),
        ("page_down", KeyCode::PageDown),
        ("home", KeyCode::Home),
        ("end", KeyCode::End),
    ];
    if let Some((_, code)) = named.iter().find(|(name, _)| s.eq_ignore_ascii_case(name)) {
        return key.code == *code;
    }

    !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && s.chars().count() == 1
        && matches!(key.code, KeyCode::Char(c) if s.starts_with(c))
}

const DEFAULT_TEMPLATE: &str = r##"# Flaker configuration
# Location: ~/.config/flaker/config.toml

[general]
# Flake directory or target; empty means automatic discovery.
# Examples: "/etc/nixos", "~/dotfiles", "~/dotfiles#laptop"
flake_dir = ""
flake_target = ""

# Program opened with `g` for history, staging and rollbacks.
git_client = "lazygit"

# Editor for flake files (`e`); empty uses $VISUAL / $EDITOR.
editor = ""

# Show builds through nix-output-monitor when `nom` is installed.
nom = true

# Extra arguments for every nix build, e.g. ["--show-trace", "--impure"].
nix_args = []

# Before building, show what is downloaded and what is compiled locally, and ask
# when packages would be compiled: "update" (after updating inputs), "always", "never".
cache_check = "update"

[git]
# After a successful switch/boot/test/update: "ask", "always" or "never".
commit = "ask"
push = "ask"
# Fetch before updating inputs and warn when the branch is behind.
fetch_before_update = true
# Offer `git add -N` for new files that Nix would otherwise ignore.
track_new_files = true

[clean]
# Newest generations to keep per profile.
keep = 3
# Also keep generations younger than this age, e.g. "7d".
# keep_since = "7d"
home = true
gcroots = false
optimise = false

[keybindings]
up = ["Up", "k"]
down = ["Down", "j"]
page_up = ["PageUp", "Ctrl-u"]
page_down = ["PageDown", "Ctrl-d"]
home = ["Home", "<"]
end = ["End", ">"]
select = ["Enter"]
back = ["Esc"]
quit = ["q", "Ctrl-c"]
"##;

/// Locates or creates the configuration file at ~/.config/flaker/config.toml.
pub fn load_config() -> Config {
    let Some(path) = get_config_path() else {
        return Config::default();
    };
    if path.exists() {
        match std::fs::read_to_string(&path) {
            Ok(content) => match toml::from_str::<Config>(&content) {
                Ok(cfg) => return cfg,
                Err(err) => eprintln!(
                    "Warning: cannot parse {}: {err}\n  Using the default configuration.",
                    path.display()
                ),
            },
            Err(err) => eprintln!(
                "Warning: cannot read {}: {err}\n  Using the default configuration.",
                path.display()
            ),
        }
    } else if let Some(parent) = path.parent() {
        // First run: write a commented default configuration.
        if let Err(err) =
            std::fs::create_dir_all(parent).and_then(|()| std::fs::write(&path, DEFAULT_TEMPLATE))
        {
            eprintln!(
                "Warning: cannot write default configuration {}: {err}",
                path.display()
            );
        }
    }
    Config::default()
}

/// Returns the configuration path, respecting XDG_CONFIG_HOME and legacy locations.
pub fn get_config_path() -> Option<PathBuf> {
    let xdg = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(|xdg| xdg.trim().to_string())
        .filter(|xdg| !xdg.is_empty())
        .map(|xdg| PathBuf::from(xdg).join("flaker").join("config.toml"));
    let home = std::env::var("HOME").ok().map(PathBuf::from);
    let candidates = [
        xdg.clone(),
        home.as_ref().map(|h| h.join(".config/flaker/config.toml")),
        home.as_ref().map(|h| h.join(".config/flaker.toml")),
        home.as_ref().map(|h| h.join(".flaker.toml")),
    ];
    candidates
        .iter()
        .flatten()
        .find(|path| path.exists())
        .cloned()
        .or(xdg)
        .or_else(|| home.map(|h| h.join(".config/flaker/config.toml")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_matches_key_char() {
        let key = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE);
        assert!(matches_key(&key, "k"));
        assert!(!matches_key(&key, "K"));
        assert!(!matches_key(&key, "j"));
    }

    #[test]
    fn test_matches_key_special() {
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert!(matches_key(&up, "Up"));
        assert!(matches_key(&up, "up"));
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches_key(&enter, "Enter"));
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert!(matches_key(&esc, "Esc"));
    }

    #[test]
    fn test_matches_key_ctrl() {
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(matches_key(&ctrl_c, "Ctrl-c"));
        assert!(matches_key(&ctrl_c, "ctrl-C"));
        assert!(!matches_key(&ctrl_c, "c"));
    }

    #[test]
    fn default_template_parses_to_defaults() {
        let cfg: Config = toml::from_str(DEFAULT_TEMPLATE).unwrap();
        assert_eq!(cfg.git.commit, Policy::Ask);
        assert_eq!(cfg.clean.keep, 3);
        assert!(cfg.general.nom);
        assert_eq!(cfg.keybindings.end, ["End", ">"]);
    }

    #[test]
    fn old_configs_with_themes_and_templates_still_load() {
        let cfg: Config = toml::from_str(
            r##"
            [general]
            flake_dir = "/etc/nixos"
            gc_delete_older_than = "14d"

            [theme]
            palette = "nord"

            [palettes.cyber]
            border = "#ff007f"

            [commit_templates]
            rebuild = "chore: rebuild"

            [keybindings]
            enable_quick_digits = true
            back_item_key = "q"
            up = ["Up", "w"]
            "##,
        )
        .unwrap();
        assert_eq!(cfg.general.flake_dir, "/etc/nixos");
        assert_eq!(cfg.keybindings.up, ["Up", "w"]);
        assert_eq!(cfg.keybindings.select, ["Enter"]);
        assert_eq!(cfg.keep_since_seconds(), Some(14 * 86_400));
    }

    #[test]
    fn policies_parse_lowercase() {
        let cfg: Config = toml::from_str("[git]\ncommit = \"never\"\npush = \"always\"").unwrap();
        assert_eq!(cfg.git.commit, Policy::Never);
        assert_eq!(cfg.git.push, Policy::Always);
        assert!(toml::from_str::<Config>("[git]\ncommit = \"sometimes\"").is_err());
    }

    #[test]
    fn git_client_defaults_to_lazygit_and_splits_arguments() {
        let mut general = GeneralConfig::default();
        assert_eq!(general.git_client_command(), ["lazygit"]);
        general.git_client = "  gitui --watcher ".to_string();
        assert_eq!(general.git_client_command(), ["gitui", "--watcher"]);
        general.editor = "hx --vsplit".to_string();
        assert_eq!(general.editor_command(), ["hx", "--vsplit"]);
    }
}
