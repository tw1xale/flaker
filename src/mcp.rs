//! `flaker mcp`: a Model Context Protocol server on stdin/stdout for agents.
//!
//! The tools read the system and build configurations; none activates one,
//! edits files or asks for sudo. Applying stays with the person, who gets the
//! exact command to run. Builds run as the user through the Nix daemon.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::actions::lock::{self, LockedInput};
use crate::actions::nix::{self, ClosureDiffItem, DiffKind};
use crate::actions::search::{self, Scope};
use crate::actions::{FlakeContext, Overrides, TargetKind, git};
use crate::config::Config;
use crate::dashboard::{self, Facts, Tone};

const PROTOCOL: &str = "2025-06-18";
const KNOWN_PROTOCOLS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

const INSTRUCTIONS: &str = "Flaker inspects and builds the NixOS configuration of this computer. \
Start with `status`. To change the system: edit the configuration files yourself, run `build` \
to check that it evaluates and to see which packages change, then give the person the \
`apply` command from the result. These tools never activate a configuration or use sudo.";

/// The protocol's own stdin and stdout, moved aside so that nothing a child
/// process or a stray print writes can corrupt the message stream.
struct Channel {
    input: BufReader<File>,
    output: File,
}

unsafe extern "C" {
    fn dup(fd: i32) -> i32;
    fn dup2(old: i32, new: i32) -> i32;
}

fn take_stdio() -> Result<Channel> {
    let devnull = File::open("/dev/null").context("Cannot open /dev/null")?;
    // SAFETY: dup/dup2 only duplicate descriptors this process owns (0, 1, 2 and
    // /dev/null); the returned descriptors are checked and owned by `File`s.
    unsafe {
        let input = dup(0);
        let output = dup(1);
        if input < 0 || output < 0 {
            bail!("Cannot duplicate stdin/stdout");
        }
        if dup2(devnull.as_raw_fd(), 0) < 0 || dup2(2, 1) < 0 {
            bail!("Cannot redirect stdin/stdout");
        }
        Ok(Channel {
            input: BufReader::new(File::from_raw_fd(input)),
            output: File::from_raw_fd(output),
        })
    }
}

pub fn serve(config: &Config, overrides: &Overrides) -> Result<()> {
    let mut channel = take_stdio()?;
    let server = Server::new(config, overrides);
    let mut line = String::new();
    loop {
        line.clear();
        if channel.input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => server.handle(&message),
            Err(error) => Some(failure(
                Value::Null,
                -32700,
                &format!("Parse error: {error}"),
            )),
        };
        if let Some(reply) = reply {
            let mut text = serde_json::to_string(&reply)?;
            text.push('\n');
            channel.output.write_all(text.as_bytes())?;
            channel.output.flush()?;
        }
    }
}

fn failure(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

struct Server<'a> {
    config: &'a Config,
    /// The configuration, or why there is none; tools report the latter.
    ctx: Result<FlakeContext, String>,
}

impl<'a> Server<'a> {
    fn new(config: &'a Config, overrides: &Overrides) -> Self {
        let ctx = crate::actions::detect_flake_context_with(config, overrides)
            .map(|mut ctx| {
                // Reading and building need no root; activation is not offered.
                ctx.needs_sudo = false;
                ctx
            })
            .map_err(|error| format!("{error:#}"));
        Self { config, ctx }
    }

    /// The reply to one message; notifications get none.
    fn handle(&self, message: &Value) -> Option<Value> {
        let id = message.get("id").cloned()?;
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let asked = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(PROTOCOL);
                let version = if KNOWN_PROTOCOLS.contains(&asked) {
                    asked
                } else {
                    PROTOCOL
                };
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "flaker", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS,
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools": tools()}),
            "tools/call" => self.call(&params),
            _ => return Some(failure(id, -32601, &format!("Unknown method {method}"))),
        };
        Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    fn call(&self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params.get("arguments").cloned().unwrap_or(Value::Null);
        let outcome = match name {
            "doctor" => Ok(self.doctor()),
            _ => match &self.ctx {
                Ok(ctx) => self.run_tool(ctx, name, &args),
                Err(error) => Err(anyhow::anyhow!("{error}")),
            },
        };
        match outcome {
            Ok(value) => json!({
                "content": [{"type": "text", "text": pretty(&value)}],
                "structuredContent": value,
                "isError": false,
            }),
            Err(error) => json!({
                "content": [{"type": "text", "text": format!("{error:#}")}],
                "isError": true,
            }),
        }
    }

    fn run_tool(&self, ctx: &FlakeContext, name: &str, args: &Value) -> Result<Value> {
        let text = |key: &str| args.get(key).and_then(Value::as_str);
        let flag = |key: &str| args.get(key).and_then(Value::as_bool).unwrap_or(false);
        match name {
            "status" => Ok(self.status(ctx)),
            "generations" => Ok(generations(ctx)),
            "inputs" => inputs(ctx),
            "software" => Ok(software(text("kind"))),
            "changes" => changes(ctx),
            "search" => {
                let query = text("query").context("search needs a query")?;
                let scope = if flag("options") {
                    Scope::Options
                } else {
                    Scope::Packages
                };
                search_tool(ctx, scope, query, flag("local"))
            }
            "cache_check" => cache_check(ctx, text("commit")),
            "build" => build(ctx, self.config, text("commit")),
            _ => bail!("Unknown tool {name}"),
        }
    }

    fn doctor(&self) -> Value {
        let error;
        let ctx = match &self.ctx {
            Ok(ctx) => Ok(ctx),
            Err(message) => {
                error = anyhow::anyhow!("{message}");
                Err(&error)
            }
        };
        let checks = crate::doctor::run(ctx, self.config);
        let list: Vec<Value> = checks
            .iter()
            .map(|check| {
                json!({
                    "level": format!("{:?}", check.level).to_lowercase(),
                    "title": check.title,
                    "detail": check.detail,
                })
            })
            .collect();
        json!({"checks": list})
    }

    fn status(&self, ctx: &FlakeContext) -> Value {
        let lock = lock::read_lock(&ctx.flake_dir).unwrap_or_default();
        let inputs: Vec<(String, Option<LockedInput>)> = lock
            .iter()
            .map(|(name, input)| (name.clone(), Some(input.clone())))
            .collect();
        let generations = nix::profile_path(ctx.target.kind)
            .and_then(|profile| nix::list_generations(&profile).ok())
            .unwrap_or_default();
        let journal = crate::state::load();
        let repo = ctx
            .is_git
            .then(|| git::status(&ctx.flake_dir).ok())
            .flatten();
        let host = whoami::fallible::hostname().unwrap_or_default();
        let version = read_trimmed("/run/current-system/nixos-version");
        let kernel = read_trimmed("/proc/sys/kernel/osrelease");
        let targets = ctx.targets();
        let cards = dashboard::cards(&Facts {
            ctx,
            config: self.config,
            host: &host,
            nixos_version: version.as_deref(),
            kernel: kernel.as_deref(),
            inputs: &inputs,
            generations: &generations,
            journal: &journal,
            repo: repo.as_ref(),
            targets: &targets,
            running: nix::current_closure(ctx.target.kind),
            default: nix::default_closure(ctx.target.kind),
        });
        let attention: Vec<Value> = cards
            .iter()
            .map(|card| {
                json!({
                    "tone": tone(card.tone),
                    "title": card.title,
                    "note": card.note,
                    "detail": card.detail,
                })
            })
            .collect();
        json!({
            "host": host,
            "nixos_version": version,
            "kernel": kernel,
            "configuration": ctx.flake_dir,
            "target": ctx.target.display(),
            "targets": targets.iter().map(crate::actions::Target::display).collect::<Vec<_>>(),
            "generation": generations.iter().find(|g| g.current).map(|g| g.number),
            "git": repo.as_ref().map(|repo| json!({
                "branch": repo.branch,
                "ahead": repo.ahead,
                "behind": repo.behind,
                "changes": repo.changes.iter().map(|c| format!("{} {}", c.code, c.path)).collect::<Vec<_>>(),
            })),
            "cards": attention,
            "apply": apply_commands(ctx, self.config, None),
        })
    }
}

fn read_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

const fn tone(tone: Tone) -> &'static str {
    match tone {
        Tone::Good => "good",
        Tone::Warn => "warning",
        Tone::Bad => "problem",
        Tone::Info => "info",
    }
}

/// Quote a word for the shell the person pastes the command into.
fn shell_word(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/-._+:=,%".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// What the person runs to apply; agents hand these over instead of running them.
/// They select the same configuration, commit and nix arguments as this server does.
fn apply_commands(ctx: &FlakeContext, config: &Config, commit: Option<&str>) -> Value {
    let mut flaker = format!("flaker -f {}", shell_word(&ctx.flake_ref));
    let home = ctx.target.kind == TargetKind::Home;
    let usual = if home {
        crate::actions::pick_home(&ctx.home_configs)
    } else {
        Some(crate::actions::pick_host(&ctx.nixos_hosts))
    };
    if home {
        flaker.push_str(" --home");
    }
    if usual.as_deref() != Some(ctx.target.name.as_str()) {
        flaker.push_str(&format!(" -H {}", shell_word(&ctx.target.name)));
    }
    // The configuration file applies to the person's command as well.
    let mut extra = String::new();
    if let Some(args) = ctx.nix_args.get(config.general.nix_args.len()..)
        && !args.is_empty()
    {
        extra.push_str(" --");
        for arg in args {
            extra.push_str(&format!(" {}", shell_word(arg)));
        }
    }
    let rev = commit
        .map(|commit| format!(" --rev {}", shell_word(commit)))
        .unwrap_or_default();
    let mut commands = json!({
        "switch": format!("{flaker} switch{rev}{extra}"),
        "update_inputs": format!("{flaker} update{extra}"),
    });
    if !home && let Some(commands) = commands.as_object_mut() {
        for (name, mode) in [("until_reboot", "test"), ("next_boot", "boot")] {
            commands.insert(
                name.to_string(),
                json!(format!("{flaker} {mode}{rev}{extra}")),
            );
        }
    }
    commands
}

fn generations(ctx: &FlakeContext) -> Value {
    let journal = crate::state::load();
    let list: Vec<Value> = nix::profile_path(ctx.target.kind)
        .and_then(|profile| nix::list_generations(&profile).ok())
        .unwrap_or_default()
        .iter()
        .map(|generation| {
            let entry = journal.get(&generation.store_path.display().to_string());
            json!({
                "number": generation.number,
                "created": generation.created,
                "current": generation.current,
                "booted": generation.booted,
                "same_as": generation.same_as,
                "nixos_version": generation.version,
                "kernel": generation.kernel,
                "store_path": generation.store_path,
                "commit": entry.and_then(|e| e.commit.clone()),
                "changes": entry.map(|e| e.summary.clone()),
            })
        })
        .collect();
    json!({"generations": list})
}

fn inputs(ctx: &FlakeContext) -> Result<Value> {
    let lock = lock::read_lock(&ctx.flake_dir)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let list: Vec<Value> = lock
        .iter()
        .map(|(name, input)| {
            json!({
                "name": name,
                "type": input.kind,
                "source": input.owner.as_ref().zip(input.repo.as_ref())
                    .map(|(owner, repo)| format!("{owner}/{repo}"))
                    .or_else(|| input.url.clone()),
                "ref": input.reference,
                "rev": input.rev,
                "age_days": input.last_modified.map(|time| now.saturating_sub(time) / 86_400),
                "follows": input.follows,
            })
        })
        .collect();
    Ok(json!({"inputs": list}))
}

fn software(kind: Option<&str>) -> Value {
    let wanted = kind.map(str::to_lowercase);
    let mut groups: Vec<(dashboard::Kind, Vec<Value>)> = Vec::new();
    for package in dashboard::installed() {
        let title = package.kind.title();
        if wanted
            .as_deref()
            .is_some_and(|wanted| !title.to_lowercase().contains(wanted))
        {
            continue;
        }
        let entry = json!({
            "name": package.name,
            "label": package.label(),
            "version": package.version,
            "from": match package.origin {
                dashboard::Origin::System => "environment.systemPackages",
                dashboard::Origin::Home => "home.packages",
            },
            "description": package.launchers.first().and_then(|l| l.comment.clone()),
        });
        match groups.last_mut() {
            Some((last, items)) if *last == package.kind => items.push(entry),
            _ => groups.push((package.kind, vec![entry])),
        }
    }
    let list: Vec<Value> = groups
        .into_iter()
        .map(|(kind, items)| json!({"group": kind.title(), "packages": items}))
        .collect();
    json!({"groups": list})
}

fn changes(ctx: &FlakeContext) -> Result<Value> {
    if !ctx.is_git {
        return Ok(json!({"git": false, "changes": []}));
    }
    let repo = git::status(&ctx.flake_dir)?;
    let list: Vec<Value> = repo
        .changes
        .iter()
        .map(|change| {
            json!({
                "status": change.code,
                "path": change.path,
                "diff": git::diff_file(&ctx.flake_dir, change).unwrap_or_default(),
            })
        })
        .collect();
    Ok(json!({"git": true, "changes": list}))
}

fn search_tool(ctx: &FlakeContext, scope: Scope, query: &str, local: bool) -> Result<Value> {
    let found = search::search(ctx, scope, query, local)?;
    let hits: Vec<Value> = found
        .hits
        .iter()
        .take(25)
        .map(|hit| {
            json!({
                "name": hit.attr,
                "version_or_type": hit.version,
                "description": hit.description,
                "source": hit.tag,
                "details": hit.extra,
            })
        })
        .collect();
    Ok(json!({"results": hits, "notes": found.notes}))
}

/// The full hash Nix needs for a commit named any way Git understands.
fn full_commit(ctx: &FlakeContext, commit: Option<&str>) -> Result<Option<String>> {
    let Some(commit) = commit else {
        return Ok(None);
    };
    if !ctx.is_git {
        bail!("The configuration is not a Git checkout, so it has no commits");
    }
    git::resolve(&ctx.flake_dir, commit).map(Some)
}

fn cache_check(ctx: &FlakeContext, commit: Option<&str>) -> Result<Value> {
    let commit = full_commit(ctx, commit)?;
    let plan = nix::dry_run(ctx, &ctx.target, commit.as_deref())?;
    Ok(json!({
        "compiled_here": plan.packages(),
        "derivations_to_build": plan.build.len(),
        "downloads": plan.fetch_count,
        "download_size": plan.fetch_size,
    }))
}

/// `nix build` without a terminal: output is kept for the error, not shown.
fn quiet_build(ctx: &FlakeContext, commit: Option<&str>) -> Result<PathBuf> {
    let installable = ctx.installable(&ctx.target, commit);
    let output = Command::new("nix")
        .current_dir(&ctx.flake_dir)
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["build", &installable, "--no-link", "--print-out-paths"])
        .args(&ctx.nix_args)
        .stdin(Stdio::null())
        .output()
        .context("Failed to start nix build")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        bail!(crate::diagnose::with_hints(
            format!(
                "nix build of {} failed ({}):\n{}",
                ctx.target.display(),
                output.status,
                tail_lines(&stderr, 40)
            ),
            &stderr
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .rfind(|line| line.starts_with("/nix/store/"))
        .map(PathBuf::from)
        .context("nix build printed no store path")
}

fn tail_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines
        .get(lines.len().saturating_sub(count)..)
        .unwrap_or_default()
        .join("\n")
}

fn kind_name(kind: &DiffKind) -> &'static str {
    match kind {
        DiffKind::Updated => "updated",
        DiffKind::Added => "added",
        DiffKind::Removed => "removed",
        DiffKind::Rebuilt => "rebuilt",
    }
}

fn change(item: &ClosureDiffItem) -> Value {
    json!({
        "package": item.package,
        "change": kind_name(&item.kind),
        "before": item.before_version,
        "after": item.after_version,
        "size": item.size_delta,
        "because": item.because,
    })
}

fn build(ctx: &FlakeContext, config: &Config, commit: Option<&str>) -> Result<Value> {
    let commit = full_commit(ctx, commit)?;
    let path = quiet_build(ctx, commit.as_deref())?;
    let before = nix::current_closure(ctx.target.kind);
    let diff = before
        .as_deref()
        .map(|before: &Path| nix::closure_diff(before, &path, ctx.target.kind));
    let (identical, size, items) = match diff {
        Some(Ok(diff)) => (
            Some(diff.is_identical_closure),
            nix::size_change(&diff),
            diff.items.iter().map(change).collect::<Vec<_>>(),
        ),
        Some(Err(error)) => (None, None, vec![json!({"error": format!("{error:#}")})]),
        None => (None, None, Vec::new()),
    };
    Ok(json!({
        "store_path": path,
        "target": ctx.target.display(),
        "identical_to_running": identical,
        "closure_size": size,
        "changes": items,
        "boot_default": nix::is_default(ctx.target.kind, &path),
        "commit": commit,
        "apply": apply_commands(ctx, config, commit.as_deref()),
        "applied": false,
    }))
}

fn tools() -> Vec<Value> {
    let none = json!({"type": "object", "properties": {}});
    let commit = json!({
        "type": "object",
        "properties": {
            "commit": {"type": "string", "description": "Use this Git commit (hash, short hash, HEAD~1, tag) instead of the working tree"}
        }
    });
    let read_only = json!({"readOnlyHint": true, "openWorldHint": false});
    vec![
        json!({
            "name": "status",
            "title": "System status",
            "description": "This computer and its configuration: NixOS version, generation, target, Git state, and cards for what needs attention (failed services, reboot, unapplied changes, input age, disk space). Includes the commands the person runs to apply.",
            "inputSchema": none, "annotations": read_only,
        }),
        json!({
            "name": "doctor",
            "title": "Health check",
            "description": "Checks tools, the flake, Git, GitHub token, Home Manager links, failed units, reboot need, disk space and generations. Each check has a level (ok, warn, fail) and fix hints.",
            "inputSchema": none, "annotations": read_only,
        }),
        json!({
            "name": "generations",
            "title": "Generations",
            "description": "System generations, newest first, with the commit and package changes recorded when Flaker applied them.",
            "inputSchema": none, "annotations": read_only,
        }),
        json!({
            "name": "inputs",
            "title": "Flake inputs",
            "description": "Locked flake inputs with source, revision and age in days.",
            "inputSchema": none, "annotations": read_only,
        }),
        json!({
            "name": "software",
            "title": "Installed software",
            "description": "Installed packages grouped into Applications, Command-line tools, Fonts, Themes & icons, Libraries & system parts, with version and whether they come from environment.systemPackages or home.packages.",
            "inputSchema": {"type": "object", "properties": {
                "kind": {"type": "string", "description": "Only this group, e.g. 'applications' or 'fonts'"}
            }},
            "annotations": read_only,
        }),
        json!({
            "name": "changes",
            "title": "Uncommitted changes",
            "description": "Changed files in the configuration's Git checkout, with diffs.",
            "inputSchema": none, "annotations": read_only,
        }),
        json!({
            "name": "search",
            "title": "Search packages or options",
            "description": "Search nixpkgs packages, or NixOS and Home Manager options with options=true, for the channel the flake has locked.",
            "inputSchema": {"type": "object", "required": ["query"], "properties": {
                "query": {"type": "string"},
                "options": {"type": "boolean", "description": "Search options instead of packages"},
                "local": {"type": "boolean", "description": "Search packages with nix search instead of search.nixos.org"}
            }},
            "annotations": {"readOnlyHint": true, "openWorldHint": true},
        }),
        json!({
            "name": "cache_check",
            "title": "Binary cache check",
            "description": "Evaluates the configuration and reports what a build would download and which packages would compile on this machine. Fast; builds nothing.",
            "inputSchema": commit, "annotations": read_only,
        }),
        json!({
            "name": "build",
            "title": "Build without applying",
            "description": "Builds the configuration as the user (no sudo) and compares it with the running system: packages updated, added, removed or rebuilt and why, closure size. Never activates; returns the commands the person runs to apply. Can take minutes.",
            "inputSchema": commit,
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": true},
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(config: &Config) -> Server<'_> {
        Server {
            config,
            ctx: Err("no configuration".to_string()),
        }
    }

    #[test]
    fn initialize_and_list_tools() {
        let config = Config::default();
        let server = server(&config);
        let reply = server
            .handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-03-26"}}))
            .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(reply["result"]["serverInfo"]["name"], "flaker");
        assert!(
            server
                .handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .is_none()
        );
        let tools = server
            .handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
            .unwrap();
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"build") && names.contains(&"status"));
        assert!(!names.iter().any(|name| name.contains("switch")));
    }

    #[test]
    fn apply_commands_select_what_the_server_works_on() {
        use crate::actions::Target;
        let mut config = Config::default();
        config.general.nix_args = vec!["--show-trace".to_string()];
        let mut ctx = FlakeContext {
            flake_dir: PathBuf::from("/etc/nixos"),
            flake_ref: "/etc/nixos".to_string(),
            nixos_hosts: vec!["only".to_string()],
            home_configs: vec!["me@box".to_string()],
            target: Target::nixos("only"),
            is_git: true,
            needs_sudo: false,
            nix_args: config.general.nix_args.clone(),
        };
        let commands = apply_commands(&ctx, &config, None);
        assert_eq!(commands["switch"], "flaker -f /etc/nixos switch");
        assert_eq!(commands["until_reboot"], "flaker -f /etc/nixos test");

        ctx.target = Target::nixos("other");
        ctx.nix_args.push("--impure".to_string());
        assert_eq!(
            apply_commands(&ctx, &config, Some("abc"))["switch"],
            "flaker -f /etc/nixos -H other switch --rev abc -- --impure"
        );

        ctx.flake_ref = "/home/me/my nixos".to_string();
        ctx.target = Target::home("me@box");
        ctx.nix_args.pop();
        let commands = apply_commands(&ctx, &config, None);
        assert_eq!(
            commands["switch"],
            "flaker -f '/home/me/my nixos' --home switch"
        );
        assert!(commands.get("next_boot").is_none());
        assert_eq!(shell_word("it's"), r"'it'\''s'");
    }

    #[test]
    fn tool_errors_are_results_and_unknown_methods_are_errors() {
        let config = Config::default();
        let server = server(&config);
        let reply = server
            .handle(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name": "status"}}))
            .unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("no configuration")
        );
        let reply = server
            .handle(&json!({"jsonrpc": "2.0", "id": 4, "method": "resources/list"}))
            .unwrap();
        assert_eq!(reply["error"]["code"], -32601);
    }
}
