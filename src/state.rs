//! A local journal linking activated store paths to the commits they were built from.
//!
//! Stored as JSON lines in `$XDG_STATE_HOME/flaker/history.jsonl`. Git is optional:
//! entries record the commit when one is known and whether the tree was dirty.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub store_path: String,
    #[serde(default)]
    pub time: i64,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub commit: Option<String>,
    /// The working tree had changes that `commit` does not contain.
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub summary: String,
}

pub fn journal_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(base.join("flaker").join("history.jsonl"))
}

fn append_to(path: &Path, entry: &Entry) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Cannot create {}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("Cannot open {}", path.display()))?;
    let line = serde_json::to_string(entry).context("Cannot encode history entry")?;
    writeln!(file, "{line}").with_context(|| format!("Cannot write {}", path.display()))
}

/// Record an activation or a later commit of what was activated.
pub fn append(entry: &Entry) -> Result<()> {
    match journal_path() {
        Some(path) => append_to(&path, entry),
        None => Ok(()),
    }
}

/// Later lines refine earlier ones for the same store path (e.g. a commit made after switching).
fn merge(content: &str) -> HashMap<String, Entry> {
    let mut entries: HashMap<String, Entry> = HashMap::new();
    for line in content.lines() {
        let Ok(entry) = serde_json::from_str::<Entry>(line) else {
            continue;
        };
        match entries.get_mut(&entry.store_path) {
            Some(existing) => {
                if entry.commit.is_some() {
                    existing.commit.clone_from(&entry.commit);
                    existing.dirty = entry.dirty;
                }
                if !entry.summary.is_empty() {
                    existing.summary.clone_from(&entry.summary);
                }
                // Trying a closure again does not make it less applied than it was.
                if !entry.mode.is_empty() && entry.mode != "test" {
                    existing.mode.clone_from(&entry.mode);
                }
                if existing.time == 0 {
                    existing.time = entry.time;
                }
            }
            None => {
                entries.insert(entry.store_path.clone(), entry);
            }
        }
    }
    entries
}

/// Known store paths and what built them.
pub fn load() -> HashMap<String, Entry> {
    journal_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|content| merge(&content))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_commit_refines_activation_entry() {
        let dir = crate::test_support::TempDir::new();
        let path = dir.join("history.jsonl");
        let activation = Entry {
            store_path: "/nix/store/a".to_string(),
            time: 10,
            target: "nixos:box".to_string(),
            mode: "switch".to_string(),
            commit: Some("old".to_string()),
            dirty: true,
            summary: String::new(),
        };
        append_to(&path, &activation).unwrap();
        append_to(
            &path,
            &Entry {
                store_path: "/nix/store/a".to_string(),
                commit: Some("new".to_string()),
                dirty: false,
                summary: "rebuild".to_string(),
                ..Entry::default()
            },
        )
        .unwrap();
        let content = fs::read_to_string(&path).unwrap() + "not json\n";
        let entries = merge(&content);
        let entry = &entries["/nix/store/a"];
        assert_eq!(entry.mode, "switch");
        assert_eq!(entry.commit.as_deref(), Some("new"));
        assert!(!entry.dirty);
        assert_eq!(entry.time, 10);
        assert_eq!(entry.summary, "rebuild");
    }
}
