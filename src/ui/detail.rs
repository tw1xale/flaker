//! Right-hand column: details of the selected item.
use ratatui::text::{Line, Span};

use super::style;
use crate::actions::lock::LockedInput;
use crate::actions::{TargetKind, git};
use crate::app::{App, Section};
use crate::dashboard::{Origin, Tone};
use crate::timefmt;

pub fn title(app: &App) -> String {
    match app.section {
        Section::Home => app
            .selected_card()
            .map_or_else(|| "Home".to_string(), |card| card.title.clone()),
        Section::Updates => app
            .inputs
            .get(app.cursor(Section::Updates))
            .map_or_else(|| "Input".to_string(), |(name, _)| name.clone()),
        Section::Software => app
            .selected_package()
            .map_or_else(|| "Package".to_string(), |p| p.label().to_string()),
        Section::History => app.selected_generation().map_or_else(
            || "Generation".to_string(),
            |g| format!("Generation {}", g.number),
        ),
        Section::Changes => app
            .selected_change()
            .map_or_else(|| "Diff".to_string(), |c| c.path.clone()),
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

pub fn tone_style(tone: Tone) -> ratatui::style::Style {
    match tone {
        Tone::Good => style::good(),
        Tone::Warn => style::warn(),
        Tone::Bad => style::bad(),
        Tone::Info => style::info(),
    }
}

fn card_detail(app: &App) -> Vec<Line<'static>> {
    let Some(card) = app.selected_card() else {
        return Vec::new();
    };
    // The title is the pane's own; the note says what to expect.
    let mut lines = vec![
        Line::raw(""),
        Line::styled(format!(" {}", card.note), tone_style(card.tone)),
        Line::raw(""),
    ];
    lines.extend(card.detail.iter().map(|line| Line::raw(format!(" {line}"))));
    if !card.action_label.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(
                " ⏎",
                style::accent().add_modifier(ratatui::style::Modifier::BOLD),
            ),
            Span::raw(format!(" {}", card.action_label)),
        ]));
    }
    lines
}

fn package_detail(app: &App) -> Vec<Line<'static>> {
    let Some(package) = app.selected_package() else {
        return vec![Line::styled(" No packages found", style::muted())];
    };
    let mut lines = vec![Line::raw("")];
    for launcher in &package.launchers {
        if let Some(comment) = &launcher.comment {
            let text = if package.launchers.len() > 1 {
                format!(" {} — {comment}", launcher.name)
            } else {
                format!(" {comment}")
            };
            lines.push(Line::raw(text));
        }
    }
    if lines.len() > 1 {
        lines.push(Line::raw(""));
    }
    lines.extend([
        field("package", package.name.clone()),
        field(
            "version",
            package.version.clone().unwrap_or_else(|| "—".to_string()),
        ),
        field("kind", package.kind.title()),
        field(
            "from",
            match package.origin {
                Origin::System => "environment.systemPackages",
                Origin::Home => "Home Manager (home.packages)",
            },
        ),
    ]);
    if !package.outputs.is_empty() {
        lines.push(field("also", package.outputs.join(", ")));
    }
    let programs = package.programs();
    if !programs.is_empty() {
        lines.push(Line::raw(""));
        lines.push(heading("Programs"));
        for program in programs.iter().take(30) {
            lines.push(Line::raw(format!("   {program}")));
        }
        if programs.len() > 30 {
            lines.push(Line::styled(
                format!("   … and {} more", programs.len().saturating_sub(30)),
                style::muted(),
            ));
        }
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        format!(" {}", package.path.display()),
        style::muted(),
    ));
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        " / finds more software · e edits the configuration",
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
    if let Some(number) = generation.same_as {
        lines.push(field("same as", format!("generation {number}")));
    }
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
                    let subject = match app.commit_subject(commit) {
                        Some(subject) => subject.to_string(),
                        None if app.ctx.is_git => {
                            git::subject(&app.ctx.flake_dir, commit).unwrap_or_default()
                        }
                        None => String::new(),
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
        " ⏎ compare with current · a go back to it (the configuration can follow) · o rebuild its commit",
        style::muted(),
    ));
    lines
}

/// Detail text of the current selection; may run Git for diffs.
pub fn lines(app: &App) -> Vec<Line<'static>> {
    match app.section {
        Section::Home => card_detail(app),
        Section::Updates => match app.inputs.get(app.cursor(Section::Updates)) {
            Some((name, input)) => input_detail(name, input.as_ref(), app.marked.contains(name)),
            None => vec![Line::styled(" No inputs", style::muted())],
        },
        Section::Software => package_detail(app),
        Section::History => {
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
    }
}
