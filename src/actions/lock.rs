//! Reading `flake.lock`, describing input changes and suggesting commit messages.
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// The locked state of one direct input of the flake.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockedInput {
    pub kind: String,
    pub owner: Option<String>,
    pub repo: Option<String>,
    pub url: Option<String>,
    pub path: Option<String>,
    pub rev: Option<String>,
    pub reference: Option<String>,
    pub last_modified: Option<i64>,
    pub nar_hash: Option<String>,
    /// Set when the input follows another input instead of being locked itself.
    pub follows: Option<String>,
}

impl LockedInput {
    pub fn short_rev(&self) -> Option<String> {
        self.rev.as_deref().map(|rev| rev.chars().take(7).collect())
    }

    /// Where the input comes from, e.g. `NixOS/nixpkgs` or a URL.
    pub fn source(&self) -> String {
        if let Some(follows) = &self.follows {
            return format!("follows {follows}");
        }
        match (&self.owner, &self.repo, &self.url, &self.path) {
            (Some(owner), Some(repo), _, _) => format!("{owner}/{repo}"),
            (_, _, Some(url), _) => url.clone(),
            (_, _, _, Some(path)) => format!("path:{path}"),
            _ => self.kind.clone(),
        }
    }

    /// GitHub repository the revision belongs to, used for compare links.
    fn github_repo(&self) -> Option<String> {
        if self.kind == "github"
            && let (Some(owner), Some(repo)) = (&self.owner, &self.repo)
        {
            return Some(format!("{owner}/{repo}"));
        }
        let url = self.url.as_deref()?;
        if url.contains("nixos.org") && url.contains("nixos") {
            return Some("NixOS/nixpkgs".to_string());
        }
        let rest = url
            .strip_prefix("https://github.com/")
            .or_else(|| url.strip_prefix("git+https://github.com/"))?;
        let mut parts = rest.split(['/', '?', '.']);
        Some(format!("{}/{}", parts.next()?, parts.next()?))
    }
}

/// Inputs of the flake keyed by their name in `flake.nix`.
pub type Lock = BTreeMap<String, LockedInput>;

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Parse lock file contents into the flake's direct inputs.
pub fn parse_lock(content: &str) -> Result<Lock> {
    let lock: Value = serde_json::from_str(content).context("flake.lock is not valid JSON")?;
    let nodes = lock.get("nodes").context("flake.lock has no nodes")?;
    let root_name = lock.get("root").and_then(Value::as_str).unwrap_or("root");
    let mut inputs = Lock::new();
    let Some(root_inputs) = nodes
        .get(root_name)
        .and_then(|root| root.get("inputs"))
        .and_then(Value::as_object)
    else {
        return Ok(inputs);
    };
    for (name, target) in root_inputs {
        let input = if let Some(path) = target.as_array() {
            LockedInput {
                follows: Some(
                    path.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("/"),
                ),
                ..LockedInput::default()
            }
        } else {
            let node = target.as_str().and_then(|key| nodes.get(key));
            let locked = node.and_then(|node| node.get("locked"));
            let original = node.and_then(|node| node.get("original"));
            let source = locked.or(original).unwrap_or(&Value::Null);
            LockedInput {
                kind: text(source, "type").unwrap_or_default(),
                owner: text(source, "owner"),
                repo: text(source, "repo"),
                url: text(source, "url"),
                path: text(source, "path"),
                rev: text(source, "rev"),
                reference: original.and_then(|o| text(o, "ref")),
                last_modified: source.get("lastModified").and_then(Value::as_i64),
                nar_hash: text(source, "narHash"),
                follows: None,
            }
        };
        inputs.insert(name.clone(), input);
    }
    Ok(inputs)
}

/// Read `flake.lock` of a checkout; a missing file is an empty lock.
pub fn read_lock(dir: &Path) -> Result<Lock> {
    let path = dir.join("flake.lock");
    match fs::read_to_string(&path) {
        Ok(content) => parse_lock(&content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Lock::new()),
        Err(error) => Err(error).with_context(|| format!("Cannot read {}", path.display())),
    }
}

/// Inputs declared in `flake.nix` but missing from the lock (e.g. before the first lock).
pub fn declared_inputs(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("flake.nix"))
        .ok()
        .and_then(|content| super::parse_nix_attribute_names(&content, "inputs").ok())
        .unwrap_or_default()
}

/// How one input changed between two locks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputChange {
    pub name: String,
    pub old: Option<LockedInput>,
    pub new: Option<LockedInput>,
}

impl InputChange {
    /// One line such as `nixpkgs  1a16474 (2026-12-01) → 2b3c4d5 (2026-12-15)`.
    pub fn describe(&self) -> String {
        let side = |input: &Option<LockedInput>| match input {
            None => "∅".to_string(),
            Some(input) if input.follows.is_some() => input.source(),
            Some(input) => {
                let rev = input.short_rev().unwrap_or_else(|| "unlocked".to_string());
                match input.last_modified {
                    Some(time) => format!("{rev} ({})", crate::timefmt::date(time)),
                    None => rev,
                }
            }
        };
        format!("{}: {} → {}", self.name, side(&self.old), side(&self.new))
    }

    /// Compare link for GitHub inputs whose revision changed.
    pub fn compare_url(&self) -> Option<String> {
        let old = self.old.as_ref()?;
        let new = self.new.as_ref()?;
        let repo = new.github_repo()?;
        if old.github_repo()? != repo {
            return None;
        }
        Some(format!(
            "https://github.com/{repo}/compare/{}...{}",
            old.short_rev()?,
            new.short_rev()?
        ))
    }
}

/// Inputs whose locked state differs between `old` and `new`.
pub fn diff_locks(old: &Lock, new: &Lock) -> Vec<InputChange> {
    let mut names: Vec<&String> = old.keys().chain(new.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter_map(|name| {
            let before = old.get(name);
            let after = new.get(name);
            let changed = match (before, after) {
                (Some(a), Some(b)) => {
                    a.rev != b.rev || a.nar_hash != b.nar_hash || a.follows != b.follows
                }
                (None, None) => false,
                _ => true,
            };
            changed.then(|| InputChange {
                name: name.clone(),
                old: before.cloned(),
                new: after.cloned(),
            })
        })
        .collect()
}

/// Commit subject and body describing a lock update.
pub fn commit_message(scope: &str, changes: &[InputChange]) -> String {
    let names: Vec<&str> = changes.iter().map(|c| c.name.as_str()).collect();
    let mut subject = format!("{scope}: update {}", names.join(", "));
    if subject.chars().count() > 72 {
        subject = format!("{scope}: update {} inputs", names.len());
    }
    let mut body = String::new();
    for change in changes {
        body.push_str(&change.describe());
        body.push('\n');
        if let Some(url) = change.compare_url() {
            body.push_str("  ");
            body.push_str(&url);
            body.push('\n');
        }
    }
    if body.is_empty() {
        subject
    } else {
        format!("{subject}\n\n{}", body.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = r#"{"version":7,"root":"root","nodes":{
        "root":{"inputs":{"nixpkgs":"nixpkgs","hm":"hm","alias":["nixpkgs"]}},
        "nixpkgs":{"locked":{"type":"github","owner":"NixOS","repo":"nixpkgs","rev":"1111111aaaa","lastModified":1796840808,"narHash":"a"}},
        "hm":{"locked":{"type":"github","owner":"nix-community","repo":"home-manager","rev":"3333333cccc","narHash":"c"}}
    }}"#;

    const NEW: &str = r#"{"version":7,"root":"root","nodes":{
        "root":{"inputs":{"nixpkgs":"nixpkgs","hm":"hm","alias":["nixpkgs"]}},
        "nixpkgs":{"locked":{"type":"github","owner":"NixOS","repo":"nixpkgs","rev":"2222222bbbb","lastModified":1797840808,"narHash":"b"}},
        "hm":{"locked":{"type":"github","owner":"nix-community","repo":"home-manager","rev":"3333333cccc","narHash":"c"}}
    }}"#;

    #[test]
    fn direct_inputs_and_follows_are_parsed() {
        let lock = parse_lock(OLD).unwrap();
        assert_eq!(lock.len(), 3);
        assert_eq!(lock["alias"].source(), "follows nixpkgs");
        assert_eq!(lock["nixpkgs"].source(), "NixOS/nixpkgs");
        assert_eq!(lock["nixpkgs"].short_rev().as_deref(), Some("1111111"));
    }

    #[test]
    fn renamed_root_node_is_respected() {
        let lock = parse_lock(
            r#"{"version":7,"root":"project","nodes":{"project":{"inputs":{"nixpkgs":"n"}},"n":{"locked":{"type":"github","owner":"NixOS","repo":"nixpkgs","rev":"abcdef"}}}}"#,
        )
        .unwrap();
        assert_eq!(lock.keys().next().map(String::as_str), Some("nixpkgs"));
    }

    #[test]
    fn only_changed_inputs_are_reported_with_compare_links() {
        let changes = diff_locks(&parse_lock(OLD).unwrap(), &parse_lock(NEW).unwrap());
        assert_eq!(changes.len(), 1);
        let change = &changes[0];
        assert_eq!(change.name, "nixpkgs");
        assert!(change.describe().starts_with("nixpkgs: 1111111 ("));
        assert_eq!(
            change.compare_url().as_deref(),
            Some("https://github.com/NixOS/nixpkgs/compare/1111111...2222222")
        );
        let message = commit_message("flake", &changes);
        assert!(message.starts_with("flake: update nixpkgs\n\nnixpkgs: "));
    }

    #[test]
    fn added_and_removed_inputs_are_changes() {
        let mut old = parse_lock(OLD).unwrap();
        let new = parse_lock(NEW).unwrap();
        old.remove("hm");
        let changes = diff_locks(&old, &new);
        assert!(changes.iter().any(|c| c.name == "hm" && c.old.is_none()));
    }

    #[test]
    fn nixos_channel_tarballs_link_to_nixpkgs() {
        let input = LockedInput {
            kind: "tarball".to_string(),
            url: Some("https://releases.nixos.org/nixos/unstable/nixexprs.tar.zst".to_string()),
            ..LockedInput::default()
        };
        assert_eq!(input.github_repo().as_deref(), Some("NixOS/nixpkgs"));
    }

    #[test]
    fn missing_lock_is_empty() {
        let dir = crate::test_support::TempDir::new();
        assert!(read_lock(&dir).unwrap().is_empty());
    }
}
