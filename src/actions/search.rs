//! Searching packages and options: search.nixos.org first, the flake's own inputs as fallback.
use crate::actions::lock::{Lock, LockedInput};
use crate::actions::{FlakeContext, find_program, run_silent};
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// What a search looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Packages,
    Options,
}

impl Scope {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Packages => "packages",
            Self::Options => "options",
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Packages => Self::Options,
            Self::Options => Self::Packages,
        }
    }
}

/// One package or option.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchHit {
    /// Attribute path or option name.
    pub attr: String,
    /// Package version, or option type.
    pub version: String,
    pub description: String,
    /// Where it comes from: "NixOS", "Home Manager", or empty for packages.
    pub tag: String,
    /// Further facts: default, example, programs, homepage, declaration.
    pub extra: Vec<String>,
}

const LIMIT: usize = 40;
const BACKEND: &str = "https://search.nixos.org/backend";
// The public, read-only credentials the search.nixos.org web page itself uses.
const CREDENTIALS: &str = "aWVSALXpZv:X8gPHnzL52wFEekuxsfQ9cSh";

/// The nixpkgs input of the lock: `nixpkgs`, else the first `nixpkgs*`.
pub fn nixpkgs_input(lock: &Lock) -> Option<&LockedInput> {
    lock.get("nixpkgs").or_else(|| {
        lock.iter()
            .find(|(name, _)| name.starts_with("nixpkgs"))
            .map(|(_, input)| input)
    })
}

/// The NixOS channel an input follows: `unstable` or a release such as `26.05`.
pub fn channel(input: Option<&LockedInput>) -> String {
    let text = input
        .map(|i| {
            format!(
                "{} {}",
                i.reference.as_deref().unwrap_or_default(),
                i.url.as_deref().unwrap_or_default()
            )
        })
        .unwrap_or_default();
    for marker in ["nixos-", "nixos/", "nixpkgs-", "release-"] {
        for (index, _) in text.match_indices(marker) {
            let rest = text
                .get(index.saturating_add(marker.len())..)
                .unwrap_or_default();
            if rest.starts_with("unstable") {
                return "unstable".to_string();
            }
            let release: String = rest.chars().take(5).collect();
            let bytes = release.as_bytes();
            if bytes.len() == 5
                && bytes.get(2) == Some(&b'.')
                && release.chars().filter(char::is_ascii_digit).count() == 4
                && !rest.get(5..).unwrap_or_default().starts_with("pre")
            {
                return release;
            }
        }
    }
    "unstable".to_string()
}

fn curl(url: &str, body: Option<&str>) -> Result<String> {
    let program = find_program("curl").context("curl is needed for online search")?;
    let mut cmd = Command::new(program);
    cmd.args(["-sS", "--fail-with-body", "-m", "15", "-u", CREDENTIALS])
        .args(["-H", "Content-Type: application/json", url]);
    if body.is_some() {
        cmd.args(["--data-binary", "@-"]);
    }
    cmd.stdin(if body.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("Failed to start curl")?;
    if let (Some(body), Some(mut stdin)) = (body, child.stdin.take()) {
        stdin
            .write_all(body.as_bytes())
            .context("Cannot send the search query")?;
    }
    let output = child.wait_with_output().context("curl failed")?;
    if !output.status.success() {
        bail!(
            "search.nixos.org: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The newest index alias for a channel, e.g. `latest-53-nixos-unstable`.
pub fn newest_alias(aliases_json: &str, channel: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(aliases_json).ok()?;
    let suffix = format!("-nixos-{channel}");
    value
        .as_object()?
        .values()
        .filter_map(|index| index.get("aliases")?.as_object())
        .flat_map(|aliases| aliases.keys())
        .filter_map(|alias| {
            let number: u32 = alias
                .strip_prefix("latest-")?
                .strip_suffix(&suffix)?
                .parse()
                .ok()?;
            Some((number, alias.clone()))
        })
        .max()
        .map(|(_, alias)| alias)
}

fn index(channel: &str) -> Result<String> {
    let aliases = curl(&format!("{BACKEND}/_alias/latest-*-nixos-{channel}"), None)?;
    newest_alias(&aliases, channel)
        .with_context(|| format!("search.nixos.org has no index for nixos-{channel}"))
}

fn query_body(kind: &str, query: &str, fields: &[&str], name_field: &str) -> String {
    let wildcard = format!(
        "*{}*",
        query.split_whitespace().collect::<Vec<_>>().join("*")
    );
    serde_json::json!({
        "size": LIMIT,
        "query": {"bool": {
            "filter": [{"term": {"type": kind}}],
            "must": [{"dis_max": {"tie_breaker": 0.7, "queries": [
                {"multi_match": {
                    "type": "cross_fields",
                    "query": query,
                    "analyzer": "whitespace",
                    "auto_generate_synonyms_phrase_query": false,
                    "operator": "and",
                    "fields": fields,
                }},
                {"wildcard": {name_field: {"value": wildcard, "case_insensitive": true}}},
            ]}}],
        }},
    })
    .to_string()
}

fn text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => items.iter().map(text).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

/// Plain text from the small HTML subset option descriptions use.
pub fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let mut text = out.split_whitespace().collect::<Vec<_>>().join(" ");
    for punctuation in [".", ",", ":", ";", ")"] {
        text = text.replace(&format!(" {punctuation}"), punctuation);
    }
    text
}

/// Hits from a search.nixos.org response, without duplicates.
pub fn parse_backend(json: &str) -> Result<Vec<SearchHit>> {
    let value: serde_json::Value =
        serde_json::from_str(json).context("search.nixos.org returned invalid JSON")?;
    let mut hits: Vec<SearchHit> = Vec::new();
    let docs = value
        .pointer("/hits/hits")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|hit| hit.get("_source"));
    for doc in docs {
        let field = |key: &str| doc.get(key).map(text).unwrap_or_default();
        let hit = if field("type") == "option" {
            let mut extra = Vec::new();
            for (label, key) in [("default", "option_default"), ("example", "option_example")] {
                let value = field(key);
                if !value.is_empty() {
                    extra.push(format!("{label}: {value}"));
                }
            }
            let source = field("option_source");
            if !source.is_empty() {
                extra.push(format!("declared in {source}"));
            }
            SearchHit {
                attr: field("option_name"),
                version: field("option_type"),
                description: strip_html(&field("option_description")),
                tag: "NixOS".to_string(),
                extra,
            }
        } else {
            let mut extra = Vec::new();
            let programs = field("package_programs");
            if !programs.is_empty() {
                extra.push(format!("programs: {programs}"));
            }
            let homepage = field("package_homepage");
            if !homepage.is_empty() {
                extra.push(homepage);
            }
            let license = field("package_license_set");
            if !license.is_empty() {
                extra.push(format!("license: {license}"));
            }
            SearchHit {
                attr: field("package_attr_name"),
                version: field("package_pversion"),
                description: field("package_description"),
                tag: String::new(),
                extra,
            }
        };
        if !hit.attr.is_empty() && !hits.iter().any(|h| h.attr == hit.attr) {
            hits.push(hit);
        }
    }
    Ok(hits)
}

fn online(kind: &str, channel: &str, query: &str) -> Result<Vec<SearchHit>> {
    let (fields, name): (&[&str], &str) = if kind == "option" {
        (
            &[
                "option_name^6",
                "option_name.*^3.6",
                "option_description^1",
                "option_description.*^0.6",
            ],
            "option_name",
        )
    } else {
        (
            &[
                "package_attr_name^9",
                "package_attr_name.*^5.4",
                "package_programs^9",
                "package_programs.*^5.4",
                "package_pname^6",
                "package_pname.*^3.6",
                "package_description^1.3",
                "package_description.*^0.78",
            ],
            "package_attr_name",
        )
    };
    let index = index(channel).or_else(|error| {
        if channel == "unstable" {
            Err(error)
        } else {
            index("unstable")
        }
    })?;
    let response = curl(
        &format!("{BACKEND}/{index}/_search"),
        Some(&query_body(kind, query, fields, name)),
    )?;
    parse_backend(&response)
}

/// The root input that is Home Manager, by repository or by name.
fn home_manager_input(lock: &Lock) -> Option<String> {
    lock.iter()
        .find(|(_, input)| input.repo.as_deref() == Some("home-manager"))
        .or_else(|| {
            lock.iter()
                .find(|(name, _)| name.as_str() == "home-manager")
        })
        .map(|(name, _)| name.clone())
}

/// Home Manager's option documentation for the locked revision (built once, then cached).
fn home_options_json(ctx: &FlakeContext, input: &str) -> Result<PathBuf> {
    let flake = ctx.flake_dir.display().to_string();
    let output = run_silent(
        Command::new("nix")
            .args(["--extra-experimental-features", "nix-command flakes"])
            .args(["build", "--no-link", "--print-out-paths", "--inputs-from"])
            .arg(&flake)
            .arg(format!("{input}#docs-json")),
    )?;
    if !output.status.success() {
        bail!(crate::diagnose::with_hints(
            "Cannot build the Home Manager option list".to_string(),
            &String::from_utf8_lossy(&output.stderr)
        ));
    }
    let root = String::from_utf8_lossy(&output.stdout)
        .lines()
        .rfind(|line| line.starts_with("/nix/store/"))
        .map(PathBuf::from)
        .context("nix build printed no store path")?;
    Ok(root.join("share/doc/home-manager/options.json"))
}

/// Options from a NixOS-style `options.json` whose name or description has every term.
pub fn match_options(json: &str, query: &str, tag: &str) -> Result<Vec<SearchHit>> {
    let value: serde_json::Value =
        serde_json::from_str(json).context("The option list is not valid JSON")?;
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut ranked: Vec<(u8, SearchHit)> = Vec::new();
    for (name, option) in value.as_object().into_iter().flatten() {
        let field = |key: &str| option.get(key).map(text).unwrap_or_default();
        let lname = name.to_lowercase();
        let description = strip_html(&field("description"));
        let ldescription = description.to_lowercase();
        let in_name = terms.iter().all(|term| lname.contains(term.as_str()));
        let anywhere = terms
            .iter()
            .all(|term| lname.contains(term.as_str()) || ldescription.contains(term.as_str()));
        if !anywhere {
            continue;
        }
        let literal = |key: &str| {
            option
                .get(key)
                .map(|v| v.get("text").map_or_else(|| text(v), text))
                .unwrap_or_default()
        };
        let mut extra = Vec::new();
        for (label, key) in [("default", "default"), ("example", "example")] {
            let value = literal(key);
            if !value.is_empty() {
                extra.push(format!("{label}: {value}"));
            }
        }
        if let Some(declaration) = option
            .pointer("/declarations/0/name")
            .and_then(serde_json::Value::as_str)
        {
            extra.push(format!("declared in {declaration}"));
        }
        let segments: Vec<&str> = lname.split('.').collect();
        let whole_segments = terms.iter().all(|term| segments.contains(&term.as_str()));
        let rank = match (whole_segments, in_name) {
            (true, _) => 0,
            (false, true) => 1,
            (false, false) => 2,
        };
        ranked.push((
            rank,
            SearchHit {
                attr: name.clone(),
                version: field("type"),
                description,
                tag: tag.to_string(),
                extra,
            },
        ));
    }
    ranked.sort_by(|(ra, a), (rb, b)| {
        ra.cmp(rb)
            .then(a.attr.len().cmp(&b.attr.len()))
            .then(a.attr.cmp(&b.attr))
    });
    Ok(ranked.into_iter().take(LIMIT).map(|(_, hit)| hit).collect())
}

/// The result of a search, with notes about sources that could not be used.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub hits: Vec<SearchHit>,
    pub notes: Vec<String>,
}

/// Search packages or options.
///
/// Packages come from search.nixos.org for the flake's channel, falling back to `nix search`
/// on the locked nixpkgs. Options combine NixOS (search.nixos.org) with Home Manager options
/// of the locked Home Manager revision.
pub fn search(ctx: &FlakeContext, scope: Scope, query: &str, local: bool) -> Result<Found> {
    let query = query.trim();
    if query.is_empty() {
        bail!("Enter something to search for");
    }
    let lock = crate::actions::lock::read_lock(&ctx.flake_dir).unwrap_or_default();
    let channel = channel(nixpkgs_input(&lock));
    let mut found = Found::default();
    match scope {
        Scope::Packages => {
            let online = if local {
                None
            } else {
                match online("package", &channel, query) {
                    Ok(hits) => Some(hits),
                    Err(error) => {
                        found
                            .notes
                            .push(format!("{error:#}; searched the locked nixpkgs instead"));
                        None
                    }
                }
            };
            found.hits = match online {
                Some(hits) => hits,
                None => crate::actions::nix::search(ctx, query)?,
            };
        }
        Scope::Options => {
            if !ctx.nixos_hosts.is_empty() {
                match online("option", &channel, query) {
                    Ok(hits) => found.hits.extend(hits),
                    Err(error) => found.notes.push(format!("NixOS options: {error:#}")),
                }
            }
            if let Some(input) = home_manager_input(&lock) {
                let hits = home_options_json(ctx, &input).and_then(|path| {
                    let json = std::fs::read_to_string(&path)
                        .with_context(|| format!("Cannot read {}", path.display()))?;
                    match_options(&json, query, "Home Manager")
                });
                match hits {
                    Ok(hits) => found.hits.extend(hits),
                    Err(error) => found.notes.push(format!("Home Manager options: {error:#}")),
                }
            }
            if found.hits.is_empty() && found.notes.is_empty() && ctx.nixos_hosts.is_empty() {
                found.notes.push(
                    "The flake has neither NixOS configurations nor Home Manager".to_string(),
                );
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(reference: Option<&str>, url: Option<&str>) -> LockedInput {
        LockedInput {
            kind: "github".to_string(),
            reference: reference.map(str::to_string),
            url: url.map(str::to_string),
            ..LockedInput::default()
        }
    }

    #[test]
    fn channels_from_refs_and_urls() {
        assert_eq!(
            channel(Some(&input(Some("nixos-unstable"), None))),
            "unstable"
        );
        assert_eq!(channel(Some(&input(Some("nixos-26.05"), None))), "26.05");
        assert_eq!(
            channel(Some(&input(Some("nixpkgs-unstable"), None))),
            "unstable"
        );
        let tarball =
            "https://releases.nixos.org/nixos/unstable/nixos-27.05pre1139489.a349/nixexprs.tar.zst";
        assert_eq!(channel(Some(&input(None, Some(tarball)))), "unstable");
        let release =
            "https://releases.nixos.org/nixos/26.05/nixos-26.05.1234.abcd/nixexprs.tar.xz";
        assert_eq!(channel(Some(&input(None, Some(release)))), "26.05");
        assert_eq!(channel(None), "unstable");
    }

    #[test]
    fn newest_alias_wins() {
        let json = r#"{"a":{"aliases":{"latest-51-nixos-unstable":{}}},
                       "b":{"aliases":{"latest-53-nixos-unstable":{}}},
                       "c":{"aliases":{"latest-60-nixos-26.05":{}}}}"#;
        assert_eq!(
            newest_alias(json, "unstable").as_deref(),
            Some("latest-53-nixos-unstable")
        );
        assert_eq!(newest_alias(json, "25.11"), None);
    }

    #[test]
    fn backend_hits_are_parsed_and_deduplicated() {
        let json = r#"{"hits":{"hits":[
          {"_source":{"type":"package","package_attr_name":"ripgrep","package_pversion":"15.1.0",
            "package_description":"Fast grep","package_programs":["rg"],
            "package_homepage":["https://github.com/BurntSushi/ripgrep"]}},
          {"_source":{"type":"package","package_attr_name":"ripgrep","package_pversion":"15.1.0"}},
          {"_source":{"type":"option","option_name":"programs.fish.enable","option_type":"boolean",
            "option_default":"false","option_example":null,
            "option_description":"<rendered-html><p>Whether to enable &lt;fish&gt;.</p></rendered-html>",
            "option_source":"nixos/modules/programs/fish.nix"}}]}}"#;
        let hits = parse_backend(json).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].extra[0], "programs: rg");
        assert_eq!(hits[1].description, "Whether to enable <fish>.");
        assert_eq!(hits[1].tag, "NixOS");
        assert_eq!(
            hits[1].extra,
            vec![
                "default: false".to_string(),
                "declared in nixos/modules/programs/fish.nix".to_string()
            ]
        );
    }

    #[test]
    fn local_options_rank_name_matches_first() {
        let json = r#"{
          "programs.fish.enable": {"type":"boolean","description":"Whether to enable fish.",
             "default":{"_type":"literalExpression","text":"false"},
             "declarations":[{"name":"<home-manager/modules/programs/fish.nix>"}]},
          "programs.zsh.enable": {"type":"boolean","description":"Like fish, but zsh."},
          "programs.git.enable": {"type":"boolean","description":"Git."}
        }"#;
        let hits = match_options(json, "fish", "Home Manager").unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].attr, "programs.fish.enable");
        assert_eq!(hits[0].extra[0], "default: false");
        assert_eq!(hits[1].attr, "programs.zsh.enable");
        let exact = match_options(json, "fish enable", "HM").unwrap();
        assert_eq!(exact[0].attr, "programs.fish.enable");
        assert_eq!(strip_html("<p>Use <code>x</code> .</p>"), "Use x.");
    }
}
