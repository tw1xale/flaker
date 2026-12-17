//! Right-hand column: details of the selected item.
use ratatui::text::{Line, Span};

use super::style;
use crate::actions::lock::LockedInput;
use crate::actions::{TargetKind, git};
use crate::app::{App, Section};
use crate::timefmt;

pub fn title(app: &App) -> String {
    match app.section {
        Section::Overview => "System".to_string(),
        Section::Inputs => app
            .inputs
            .get(app.cursor(Section::Inputs))
            .map_or_else(|| "Input".to_string(), |(name, _)| name.clone()),
        Section::Generations => app.selected_generation().map_or_else(
            || "Generation".to_string(),
            |g| format!("Generation {}", g.number),
        ),
        Section::Changes => app
            .selected_change()
            .map_or_else(|| "Diff".to_string(), |c| c.path.clone()),
        Section::History => app
            .selected_commit()
            .map_or_else(|| "Commit".to_string(), |c| c.0.chars().take(10).collect()),
    }
}

fn field(name: &str, value: impl Into<String>) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {name:<12}"), style::muted()),
        Span::raw(value.into()),
    ])
}

fn heading(text: &str) -> Line<'static> {
    Line::styled(
        format!(" {text}"),
        style::accent().add_modifier(ratatui::style::Modifier::BOLD),
    )
}

/// Color unified diff text: additions, removals, hunks and file headers.
pub fn diff_lines(text: &str) -> Vec<Line<'static>> {
    text.lines()
        .map(|line| {
            let style = if line.starts_with("+++") || line.starts_with("---") {
                style::bold()
            } else if line.starts_with('+') {
                style::good()
            } else if line.starts_with('-') {
                style::bad()
            } else if line.starts_with("@@") {
                style::info()
            } else if line.starts_with("diff ")
                || line.starts_with("index ")
                || line.starts_with("commit ")
            {
                style::warn()
            } else {
                ratatui::style::Style::new()
            };
            Line::styled(line.replace('\t', "    "), style)
        })
        .collect()
}

fn overview(app: &App) -> Vec<Line<'static>> {
    let ctx = &app.ctx;
    let mut lines = vec![
        Line::raw(""),
        heading("Machine"),
        field("host", app.info.host.clone()),
        field("user", app.info.user.clone()),
    ];
    if let Some(version) = &app.info.nixos_version {
        lines.push(field("NixOS", version.clone()));
    }
    if let Some(kernel) = &app.info.kernel {
        lines.push(field("kernel", kernel.clone()));
    }
    lines.push(field(
        "generation",
        crate::actions::nix::get_system_generation(),
    ));
    lines.push(Line::raw(""));
    lines.push(heading("Flake"));
    lines.push(field("reference", ctx.flake_ref.clone()));
    lines.push(field("target", ctx.target.display()));
    lines.push(field(
        "outputs",
        format!(
            "{} system, {} home",
            ctx.nixos_hosts.len(),
            ctx.home_configs.len()
        ),
    ));
    if ctx.needs_sudo {
        lines.push(field("access", "root-owned (sudo for writes)"));
    }

    if let Some(repo) = &app.repo {
        lines.push(Line::raw(""));
        lines.push(heading("Git"));
        lines.push(field(
            "branch",
            repo.branch
                .clone()
                .unwrap_or_else(|| "detached HEAD".to_string()),
        ));
        if let Some(upstream) = &repo.upstream {
            lines.push(field(
                "upstream",
                format!("{upstream}  ↑{} ↓{}", repo.ahead, repo.behind),
            ));
        }
        lines.push(field("changes", repo.changes.len().to_string()));
        if let Some((hash, subject, time)) = app.commits.first() {
            lines.push(field(
                "last commit",
                format!(
                    "{} {subject} ({})",
                    hash.chars().take(7).collect::<String>(),
                    timefmt::age(*time)
                ),
            ));
        }
    }

    let last = app
        .journal
        .values()
        .filter(|e| e.target == ctx.target.display())
        .max_by_key(|e| e.time);
    if let Some(entry) = last {
        lines.push(Line::raw(""));
        lines.push(heading("Last activation by Flaker"));
        lines.push(field(
            "when",
            format!(
                "{} ({} ago)",
                timefmt::date_time(entry.time),
                timefmt::age(entry.time)
            ),
        ));
        lines.push(field("mode", entry.mode.clone()));
        if let Some(commit) = &entry.commit {
            let dirty = if entry.dirty {
                " + uncommitted changes"
            } else {
                ""
            };
            lines.push(field(
                "built from",
                format!("{}{dirty}", commit.chars().take(10).collect::<String>()),
            ));
        }
        if !entry.summary.is_empty() {
            lines.push(field("packages", entry.summary.clone()));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::styled(
        " s switch · b boot · t test · B build · u update · x clean · ? all keys",
        style::muted(),
    ));
    lines
}

fn input_detail(name: &str, input: Option<&LockedInput>, marked: bool) -> Vec<Line<'static>> {
    let mut lines = vec![Line::raw("")];
    let Some(input) = input else {
        lines.push(field("status", "declared in flake.nix, not locked yet"));
        return lines;
    };
    lines.push(field("source", input.source()));
    if !input.kind.is_empty() {
        lines.push(field("type", input.kind.clone()));
    }
    if let Some(reference) = &input.reference {
        lines.push(field("ref", reference.clone()));
    }
    if let Some(rev) = &input.rev {
        lines.push(field("revision", rev.clone()));
    }
    if let Some(time) = input.last_modified {
        lines.push(field(
            "updated",
            format!("{} ({} ago)", timefmt::date_time(time), timefmt::age(time)),
        ));
    }
    if let Some(hash) = &input.nar_hash {
        lines.push(field("narHash", hash.clone()));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        if marked {
            format!(" ◆ {name} is marked: u updates only marked inputs")
        } else {
            " Space marks inputs; u updates the marked ones (or all if none)".to_string()
        },
        style::muted(),
    ));
    lines
}

fn generation_detail(app: &App) -> Vec<Line<'static>> {
    let Some(generation) = app.selected_generation() else {
        return Vec::new();
    };
    let mut lines = vec![Line::raw("")];
    let state = match (generation.current, generation.booted) {
        (true, true) => "current, booted",
        (true, false) => "current (the machine booted an older generation)",
        (false, true) => "booted",
        (false, false) => "inactive",
    };
    lines.push(field("state", state));
    if let Some(time) = generation.created {
        lines.push(field(
            "created",
            format!("{} ({} ago)", timefmt::date_time(time), timefmt::age(time)),
        ));
    }
    if let Some(version) = &generation.version {
        lines.push(field("NixOS", version.clone()));
    }
    if let Some(kernel) = &generation.kernel {
        lines.push(field("kernel", kernel.clone()));
    }
    lines.push(field(
        "store path",
        generation.store_path.display().to_string(),
    ));
    lines.push(Line::raw(""));
    match app.journal_entry(generation) {
        Some(entry) => {
            lines.push(heading("Built by Flaker"));
            lines.push(field("mode", entry.mode.clone()));
            match &entry.commit {
                Some(commit) => {
                    let subject = if app.ctx.is_git {
                        git::subject(&app.ctx.flake_dir, commit).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    lines.push(field(
                        "commit",
                        format!("{} {subject}", commit.chars().take(10).collect::<String>()),
                    ));
                    if entry.dirty {
                        lines.push(Line::styled(
                            "             built with uncommitted changes on top",
                            style::warn(),
                        ));
                    }
                }
                None => lines.push(field("commit", "not recorded")),
            }
            if !entry.summary.is_empty() {
                lines.push(field("packages", entry.summary.clone()));
            }
        }
        None => lines.push(Line::styled(
            " Not built through Flaker: no commit is linked.",
            style::muted(),
        )),
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        " ⏎ compare with current · a activate · o rebuild its commit",
        style::muted(),
    ));
    lines
}

/// Detail text of the current selection; may run Git for diffs.
pub fn lines(app: &App) -> Vec<Line<'static>> {
    match app.section {
        Section::Overview => overview(app),
        Section::Inputs => match app.inputs.get(app.cursor(Section::Inputs)) {
            Some((name, input)) => input_detail(name, input.as_ref(), app.marked.contains(name)),
            None => vec![Line::styled(" No inputs", style::muted())],
        },
        Section::Generations => {
            if app.ctx.target.kind == TargetKind::Home && app.generations.is_empty() {
                vec![Line::styled(
                    " No Home Manager generations yet",
                    style::muted(),
                )]
            } else {
                generation_detail(app)
            }
        }
        Section::Changes => match app.selected_change() {
            Some(change) => match git::diff_file(&app.ctx.flake_dir, change) {
                Ok(diff) if diff.trim().is_empty() => {
                    vec![Line::styled(" No textual changes", style::muted())]
                }
                Ok(diff) => diff_lines(&diff),
                Err(error) => vec![Line::styled(format!(" {error:#}"), style::bad())],
            },
            None => vec![Line::styled(" Working tree is clean", style::muted())],
        },
        Section::History => match app.selected_commit() {
            Some((hash, _, _)) => match git::show_commit(&app.ctx.flake_dir, hash) {
                Ok(text) => diff_lines(&text),
                Err(error) => vec![Line::styled(format!(" {error:#}"), style::bad())],
            },
            None => vec![Line::styled(" No commits yet", style::muted())],
        },
    }
}
