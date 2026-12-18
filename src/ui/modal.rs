//! Dialogs drawn over the three columns.
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};
use tui_input::Input;

use super::{centered, clamp_u16, style};
use crate::actions::nix::{ClosureDiffItem, DiffKind};
use crate::actions::search::Scope;
use crate::app::{App, CommitDialog, Modal, Review};

fn frame_block(title: &str, border: ratatui::style::Style) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(Span::styled(
            format!(" {title} "),
            border.add_modifier(Modifier::BOLD),
        ))
}

fn hints(pairs: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (key, label) in pairs {
        spans.push(Span::styled(format!(" {key} "), style::chip()));
        spans.push(Span::raw(format!(" {label}  ")));
    }
    Line::from(spans)
}

/// Area of a dialog with room for its content, inside the terminal.
fn dialog_area(area: Rect, width: u16, content_lines: usize) -> Rect {
    let height = clamp_u16(content_lines.saturating_add(4)).min(area.height.saturating_sub(2));
    centered(width.min(area.width.saturating_sub(4)), height.max(5), area)
}

/// Body area and bottom hint row inside a block.
fn split(inner: Rect) -> (Rect, Rect) {
    let [body, _, hint] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    (body, hint)
}

fn render_input(frame: &mut Frame, area: Rect, input: &Input, placeholder: &str) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(style::accent());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = usize::from(inner.width.saturating_sub(1));
    let scroll = input.visual_scroll(width);
    let text = if input.value().is_empty() {
        Span::styled(placeholder.to_string(), style::muted())
    } else {
        Span::raw(super::slice_by_column_width(input.value(), scroll, width))
    };
    frame.render_widget(Paragraph::new(Line::from(text)), inner);
    let offset = clamp_u16(input.visual_cursor().saturating_sub(scroll));
    let x = inner.x.saturating_add(offset);
    if x < inner.x.saturating_add(inner.width) {
        frame.set_cursor_position((x, inner.y));
    }
}

pub fn item_line(item: &ClosureDiffItem) -> Line<'static> {
    let version = |v: &Option<String>| v.clone().unwrap_or_default();
    let size = item.size_delta.clone().unwrap_or_default();
    let mut spans = match item.kind {
        DiffKind::Added => vec![
            Span::styled(" + ", style::good()),
            Span::raw(item.package.clone()),
            Span::raw(" "),
            Span::styled(version(&item.after_version), style::good()),
        ],
        DiffKind::Removed => vec![
            Span::styled(" - ", style::bad()),
            Span::raw(item.package.clone()),
            Span::raw(" "),
            Span::styled(version(&item.before_version), style::bad()),
        ],
        DiffKind::Updated => vec![
            Span::styled(" ~ ", style::warn()),
            Span::raw(item.package.clone()),
            Span::raw(" "),
            Span::styled(version(&item.before_version), style::bad()),
            Span::styled(" → ", style::muted()),
            Span::styled(version(&item.after_version), style::good()),
        ],
        DiffKind::Rebuilt => vec![
            Span::styled(" ↻ ", style::info()),
            Span::raw(item.package.clone()),
        ],
    };
    if !size.is_empty() {
        spans.push(Span::styled(format!("  {size}"), style::muted()));
    }
    if let Some(text) = crate::actions::nix::because_text(item) {
        spans.push(Span::styled(format!("  {text}"), style::muted()));
    }
    Line::from(spans)
}

fn draw_review(frame: &mut Frame, area: Rect, review: &Review) {
    let built = &review.built;
    let mut header: Vec<Line> = Vec::new();
    for change in &built.lock_changes {
        header.push(Line::from(vec![
            Span::styled(" ⇡ ", style::special()),
            Span::raw(change.describe()),
        ]));
    }
    match &built.diff {
        Err(error) => header.push(Line::styled(format!(" {error}"), style::warn())),
        Ok(diff) if diff.is_identical_closure => header.push(Line::styled(
            " Identical to what is active — nothing to activate",
            style::good(),
        )),
        Ok(diff) => {
            let count = |kind| diff.items.iter().filter(|i| i.kind == kind).count();
            header.push(Line::from(vec![
                Span::styled(
                    format!(" {} updated", count(DiffKind::Updated)),
                    style::warn(),
                ),
                Span::styled(format!("  {} added", count(DiffKind::Added)), style::good()),
                Span::styled(
                    format!("  {} removed", count(DiffKind::Removed)),
                    style::bad(),
                ),
                Span::styled(
                    format!("  {} rebuilt", count(DiffKind::Rebuilt)),
                    style::info(),
                ),
            ]));
            if let Some(size) = crate::actions::nix::size_change(diff) {
                header.push(Line::from(vec![
                    Span::styled(" closure ", style::muted()),
                    Span::raw(size),
                ]));
            }
        }
    }
    let items = review.visible_items();
    let popup = centered(
        96.min(area.width.saturating_sub(4)),
        area.height.saturating_sub(4),
        area,
    );
    frame.render_widget(Clear, popup);
    let title = match (&built.rev, review.mode) {
        (Some(rev), _) => format!(
            "{} at {}",
            built.target.display(),
            rev.chars().take(7).collect::<String>()
        ),
        (None, Some(mode)) => format!("{} — ready to {}", built.target.display(), mode.verb()),
        (None, None) => format!("{} — build result", built.target.display()),
    };
    let block = frame_block(&title, style::accent());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let [top, filter, list, _, hint] = Layout::vertical([
        Constraint::Length(clamp_u16(header.len())),
        Constraint::Length(if review.filtering || !review.filter.value().is_empty() {
            3
        } else {
            0
        }),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(header), top);
    if filter.height > 0 {
        render_input(frame, filter, &review.filter, "filter packages");
    }
    let visible = usize::from(list.height);
    let scroll = review.scroll.min(items.len().saturating_sub(visible));
    let lines: Vec<Line> = items
        .iter()
        .skip(scroll)
        .take(visible)
        .map(|item| item_line(item))
        .collect();
    frame.render_widget(Paragraph::new(lines), list);

    let activation = match built.target.kind {
        crate::actions::TargetKind::Nixos => {
            vec![("s", "switch"), ("b", "boot"), ("t", "test")]
        }
        crate::actions::TargetKind::Home => vec![("s", "switch")],
    };
    let mut pairs = Vec::new();
    if let Some(mode) = review.mode {
        pairs.push(("⏎", mode.verb()));
    }
    pairs.extend(activation);
    pairs.extend([("/", "filter"), ("esc", "close")]);
    frame.render_widget(Paragraph::new(hints(&pairs)), hint);
}

fn draw_commit(frame: &mut Frame, area: Rect, dialog: &CommitDialog) {
    let body_lines: Vec<&str> = dialog.body.lines().collect();
    let content = dialog
        .files
        .len()
        .min(8)
        .saturating_add(body_lines.len().min(10))
        .saturating_add(7);
    let popup = dialog_area(area, 84, content);
    frame.render_widget(Clear, popup);
    let block = frame_block("Commit", style::special());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let (body, hint) = split(inner);
    let [input, rest] = Layout::vertical([Constraint::Length(3), Constraint::Fill(1)]).areas(body);
    render_input(frame, input, &dialog.subject, "commit subject");

    let mut lines = vec![Line::styled(
        format!(" {} file(s)", dialog.files.len()),
        style::muted(),
    )];
    lines.extend(
        dialog
            .files
            .iter()
            .take(8)
            .map(|f| Line::styled(format!("   {f}"), style::warn())),
    );
    if dialog.files.len() > 8 {
        lines.push(Line::styled(
            format!("   … {} more", dialog.files.len().saturating_sub(8)),
            style::muted(),
        ));
    }
    if !dialog.body.is_empty() {
        lines.push(Line::raw(""));
        let body_style = if dialog.include_body {
            ratatui::style::Style::new()
        } else {
            style::muted().add_modifier(Modifier::CROSSED_OUT)
        };
        lines.extend(
            body_lines
                .iter()
                .take(10)
                .map(|l| Line::styled(format!(" {l}"), body_style)),
        );
    }
    frame.render_widget(Paragraph::new(lines), rest);
    let body_label = if dialog.include_body {
        "drop details"
    } else {
        "keep details"
    };
    frame.render_widget(
        Paragraph::new(hints(&[
            ("⏎", "commit"),
            ("tab", body_label),
            ("esc", "skip"),
        ])),
        hint,
    );
}

fn draw_text(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    lines: Vec<Line<'static>>,
    border: ratatui::style::Style,
    keys: &[(&str, &str)],
) {
    let popup = dialog_area(area, 76, lines.len().saturating_add(2));
    frame.render_widget(Clear, popup);
    let block = frame_block(title, border);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let (body, hint) = split(inner);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
    frame.render_widget(Paragraph::new(hints(keys)), hint);
}

const HELP: &[(&str, &str)] = &[
    ("", "Moving around"),
    (
        "1-5 · tab · h/l",
        "Home · Updates · Software · History · Changes",
    ),
    ("j/k · ↑/↓", "move in the list"),
    ("[ ]", "previous / next group (Software)"),
    ("< / >", "first / last item"),
    ("J/K · ctrl-d/u", "scroll details"),
    ("⏎", "do what the selected card or item says"),
    ("", "Your system"),
    ("s", "apply the configuration: build, review, switch"),
    ("t", "try it until the next reboot"),
    ("b", "use it from the next boot"),
    ("B", "build and review only"),
    ("u · U", "update inputs (marked or all) · and apply"),
    ("␣", "mark an input (Updates)"),
    ("a", "go back to the selected generation (History)"),
    ("o · d", "rebuild / compare the commit of a generation"),
    ("x", "clean old generations and free space"),
    ("/", "find software; tab in the prompt: options"),
    ("!", "doctor: check tools, Git, tokens, Home Manager"),
    ("e", "edit the selected file or the configuration"),
    ("", "Git (when the configuration is a Git checkout)"),
    ("c", "commit with a suggested message"),
    ("f · p · P", "fetch · pull --ff-only · push"),
    ("g", "open lazygit (general.git_client)"),
    ("", "Other"),
    ("r", "reload"),
    ("q", "quit"),
];

fn help_lines() -> Vec<Line<'static>> {
    HELP.iter()
        .map(|(key, text)| {
            if key.is_empty() {
                Line::styled(
                    format!(" {text}"),
                    style::accent().add_modifier(Modifier::BOLD),
                )
            } else {
                Line::from(vec![
                    Span::styled(format!("   {key:<18}"), style::bold()),
                    Span::raw((*text).to_string()),
                ])
            }
        })
        .collect()
}

pub fn draw(frame: &mut Frame, area: Rect, app: &App, modal: &Modal) {
    match modal {
        Modal::Confirm(confirm) => {
            let border = if confirm.danger {
                style::bad()
            } else {
                style::warn()
            };
            let lines = confirm
                .lines
                .iter()
                .map(|l| Line::raw(format!(" {l}")))
                .collect();
            draw_text(
                frame,
                area,
                &confirm.title,
                lines,
                border,
                &[("y", "yes"), ("n", "no")],
            );
        }
        Modal::Review(review) => draw_review(frame, area, review),
        Modal::LockReview(changes) => {
            let mut lines = Vec::new();
            for change in changes {
                lines.push(Line::from(vec![
                    Span::styled(" ⇡ ", style::special()),
                    Span::raw(change.describe()),
                ]));
                if let Some(url) = change.compare_url() {
                    lines.push(Line::styled(format!("   {url}"), style::muted()));
                }
            }
            let mut keys = vec![("s", "build & switch")];
            if app.repo.is_some() {
                keys.push(("c", "commit flake.lock"));
            }
            keys.push(("esc", "later"));
            draw_text(
                frame,
                area,
                "flake.lock updated",
                lines,
                style::special(),
                &keys,
            );
        }
        Modal::Commit(dialog) => draw_commit(frame, area, dialog),
        Modal::Prompt(crate::app::Prompt::Search(scope), input) => {
            let popup = dialog_area(area, 64, 3);
            frame.render_widget(Clear, popup);
            let (title, placeholder, other) = match scope {
                Scope::Packages => ("Search packages", "package name or words", "options"),
                Scope::Options => (
                    "Search NixOS and Home Manager options",
                    "option name or words",
                    "packages",
                ),
            };
            let block = frame_block(title, style::accent());
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let (body, hint) = split(inner);
            render_input(frame, body, input, placeholder);
            frame.render_widget(
                Paragraph::new(hints(&[("⏎", "search"), ("tab", other), ("esc", "cancel")])),
                hint,
            );
        }
        Modal::Results {
            query,
            scope,
            hits,
            notes,
            cursor,
        } => {
            let popup = centered(
                96.min(area.width.saturating_sub(4)),
                area.height.saturating_sub(4),
                area,
            );
            frame.render_widget(Clear, popup);
            let block = frame_block(
                &format!("{} {} for “{query}”", hits.len(), scope.label()),
                style::accent(),
            );
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let (body, hint) = split(inner);
            let note_height = clamp_u16(notes.len()).min(body.height / 2);
            let [notes_area, list_area] =
                Layout::vertical([Constraint::Length(note_height), Constraint::Fill(1)])
                    .areas(body);
            let note_lines: Vec<Line> = notes
                .iter()
                .map(|note| Line::styled(format!(" ! {note}"), style::warn()))
                .collect();
            frame.render_widget(Paragraph::new(note_lines), notes_area);
            let items: Vec<ListItem> = hits
                .iter()
                .enumerate()
                .map(|(index, hit)| {
                    let mut head = vec![
                        Span::styled(format!(" {}", hit.attr), style::bold()),
                        Span::styled(format!("  {}", hit.version), style::good()),
                    ];
                    if !hit.tag.is_empty() {
                        head.push(Span::styled(format!("  {}", hit.tag), style::muted()));
                    }
                    let mut lines = vec![Line::from(head)];
                    if !hit.description.is_empty() {
                        lines.push(Line::styled(
                            format!("   {}", hit.description),
                            style::muted(),
                        ));
                    }
                    if index == *cursor {
                        lines.extend(
                            hit.extra
                                .iter()
                                .map(|line| Line::styled(format!("   {line}"), style::info())),
                        );
                    }
                    ListItem::new(lines)
                })
                .collect();
            let mut state = ListState::default();
            if !hits.is_empty() {
                state.select(Some(*cursor));
            }
            frame.render_stateful_widget(
                List::new(items).highlight_style(style::selected()),
                list_area,
                &mut state,
            );
            let hint_text = hits
                .get(*cursor)
                .map_or_else(String::new, |hit| match scope {
                    Scope::Packages => format!("  add pkgs.{} to your packages", hit.attr),
                    Scope::Options => format!("  {} = …;", hit.attr),
                });
            let mut line = hints(&[("/", "new search"), ("esc", "close")]);
            line.spans.push(Span::styled(hint_text, style::muted()));
            frame.render_widget(Paragraph::new(line), hint);
        }
        Modal::Message { title, text, error } => {
            let border = if *error { style::bad() } else { style::good() };
            let lines = text.lines().map(|l| Line::raw(format!(" {l}"))).collect();
            draw_text(frame, area, title, lines, border, &[("any key", "close")]);
        }
        Modal::Help(scroll) => {
            let lines: Vec<Line> = help_lines().into_iter().skip(*scroll).collect();
            draw_text(
                frame,
                area,
                "Keys",
                lines,
                style::accent(),
                &[("j/k", "scroll"), ("esc", "close")],
            );
        }
    }
}
