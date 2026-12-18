//! Rendering. Three columns — sections, items, details — between a status line
//! and an action bar. Colors come from the terminal's own palette only.
pub mod detail;
pub mod modal;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};
use std::sync::OnceLock;

use crate::app::{App, Section};

/// Semantic styles mapped onto the 16 terminal colors.
pub mod style {
    use super::{Color, Modifier, OnceLock, Style};

    fn plain() -> bool {
        static PLAIN: OnceLock<bool> = OnceLock::new();
        *PLAIN.get_or_init(crate::term::color_disabled_by_env)
    }

    fn fg(color: Color) -> Style {
        if plain() {
            Style::new()
        } else {
            Style::new().fg(color)
        }
    }

    pub fn accent() -> Style {
        fg(Color::Cyan)
    }

    pub fn muted() -> Style {
        if plain() {
            Style::new()
        } else {
            Style::new().add_modifier(Modifier::DIM)
        }
    }

    pub fn good() -> Style {
        fg(Color::Green)
    }

    pub fn bad() -> Style {
        fg(Color::Red)
    }

    pub fn warn() -> Style {
        fg(Color::Yellow)
    }

    pub fn info() -> Style {
        fg(Color::Blue)
    }

    pub fn special() -> Style {
        fg(Color::Magenta)
    }

    pub fn bold() -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }

    /// Selected row: inverted, so it works on light and dark themes alike.
    pub fn selected() -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }

    pub fn border(active: bool) -> Style {
        if active { accent() } else { muted() }
    }

    /// Key label in the action bar.
    pub fn chip() -> Style {
        Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
    }
}

pub fn clamp_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

pub fn centered(width: u16, height: u16, area: Rect) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect {
        x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
        y: area
            .y
            .saturating_add(area.height.saturating_sub(height) / 2),
        width,
        height,
    }
}

pub fn block(title: &str, active: bool) -> Block<'static> {
    let title_style = if active {
        style::accent().add_modifier(Modifier::BOLD)
    } else {
        style::bold()
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(style::border(active))
        .title(Span::styled(format!(" {title} "), title_style))
}

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(Clear, area);
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_header(frame, header, app);

    // Cards carry sentences; the other lists are short names.
    let list_width = match app.section {
        Section::Home => (body.width / 2).clamp(28, 64),
        _ => (body.width / 3).clamp(24, 48),
    };
    let [sections, items, details] = Layout::horizontal([
        Constraint::Length(20),
        Constraint::Length(list_width),
        Constraint::Fill(1),
    ])
    .areas(body);
    draw_sections(frame, sections, app);
    draw_items(frame, items, app);
    draw_detail(frame, details, app);
    draw_actions(frame, footer, app);

    if let Some(modal) = &app.modal {
        modal::draw(frame, area, app, modal);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![
        Span::styled(" ❄ flaker ", style::chip().patch(style::accent())),
        Span::raw(" "),
        Span::styled(app.info.host.clone(), style::bold()),
    ];
    if app.targets.len() > 1 || app.ctx.target.kind == crate::actions::TargetKind::Home {
        spans.push(Span::styled(
            format!(" ({})", app.ctx.target.display()),
            style::muted(),
        ));
    }
    let separator = || Span::styled("  ·  ", style::muted());
    if app.ctx.target.kind == crate::actions::TargetKind::Nixos {
        spans.push(separator());
        spans.push(Span::raw(format!(
            "gen {}",
            crate::actions::nix::get_system_generation()
        )));
        if let Some(version) = &app.info.nixos_version {
            spans.push(separator());
            // 26.11.20261217.d33083e → NixOS 26.11
            let release: Vec<&str> = version.split('.').take(2).collect();
            spans.push(Span::styled(
                format!("NixOS {}", release.join(".")),
                style::muted(),
            ));
        }
    }
    if let Some(repo) = &app.repo {
        spans.push(separator());
        spans.push(Span::styled(
            format!(" {}", repo.branch.as_deref().unwrap_or("detached")),
            style::special(),
        ));
        if repo.ahead > 0 {
            spans.push(Span::styled(format!(" ↑{}", repo.ahead), style::good()));
        }
        if repo.behind > 0 {
            spans.push(Span::styled(format!(" ↓{}", repo.behind), style::warn()));
        }
        if repo.is_dirty() {
            spans.push(Span::styled(
                format!("  ● {} changed", repo.changes.len()),
                style::warn(),
            ));
        } else {
            spans.push(Span::styled("  ✓ clean", style::good()));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_sections(frame: &mut Frame, area: Rect, app: &App) {
    let sections = app.sections();
    let block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(style::muted());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = vec![Line::raw("")];
    for (index, section) in Section::ALL.iter().enumerate() {
        if !sections.contains(section) {
            continue;
        }
        let active = *section == app.section;
        let count = app.item_count(*section);
        let marker = if active {
            Span::styled("▌", style::accent())
        } else {
            Span::raw(" ")
        };
        let name_style = if active {
            style::accent().add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        let label = format!(" {} {}", index.saturating_add(1), section.title());
        let width = usize::from(inner.width);
        let count_text = if count > 0 {
            count.to_string()
        } else {
            String::new()
        };
        let padding = width
            .saturating_sub(label.chars().count())
            .saturating_sub(count_text.len())
            .saturating_sub(2);
        lines.push(Line::from(vec![
            marker,
            Span::styled(label, name_style),
            Span::raw(" ".repeat(padding)),
            Span::styled(count_text, style::muted()),
        ]));
    }
    lines.push(Line::raw(""));
    let path = app.ctx.flake_ref.clone();
    let shown: String = if path.chars().count() > usize::from(inner.width).saturating_sub(2) {
        let keep = usize::from(inner.width).saturating_sub(3);
        let skip = path.chars().count().saturating_sub(keep);
        format!("…{}", path.chars().skip(skip).collect::<String>())
    } else {
        path
    };
    lines.push(Line::styled(format!("  {shown}"), style::muted()));
    if app.info.nom {
        lines.push(Line::styled("  nom ✓", style::muted()));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn item_lines(app: &App) -> Vec<ListItem<'static>> {
    match app.section {
        Section::Home => app
            .cards
            .iter()
            .map(|card| {
                let tone = detail::tone_style(card.tone);
                let marker = match card.tone {
                    crate::dashboard::Tone::Good => "✓",
                    crate::dashboard::Tone::Warn => "!",
                    crate::dashboard::Tone::Bad => "✗",
                    crate::dashboard::Tone::Info => "•",
                };
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!(" {marker} "), tone.add_modifier(Modifier::BOLD)),
                        Span::styled(card.title.clone(), style::bold()),
                    ]),
                    Line::styled(format!("   {}", card.note), style::muted()),
                    Line::raw(""),
                ])
            })
            .collect(),
        Section::Software => app
            .packages
            .iter()
            .map(|package| {
                let mut spans = vec![
                    Span::raw(format!(" {}", package.name)),
                    Span::styled(
                        format!(" {}", package.version.clone().unwrap_or_default()),
                        style::muted(),
                    ),
                ];
                if package.origin == crate::dashboard::Origin::Home {
                    spans.push(Span::styled("  home", style::special()));
                }
                ListItem::new(Line::from(spans))
            })
            .collect(),
        Section::Updates => app
            .inputs
            .iter()
            .map(|(name, input)| {
                let marked = app.marked.contains(name);
                let age = input
                    .as_ref()
                    .and_then(|i| i.last_modified)
                    .map(crate::timefmt::age)
                    .unwrap_or_default();
                let follows = input.as_ref().is_some_and(|i| i.follows.is_some());
                ListItem::new(Line::from(vec![
                    Span::styled(if marked { "◆ " } else { "  " }, style::warn()),
                    Span::styled(
                        name.clone(),
                        if follows {
                            style::muted()
                        } else {
                            Style::new()
                        },
                    ),
                    Span::raw(" "),
                    Span::styled(age, style::muted()),
                ]))
            })
            .collect(),
        Section::History => app
            .generations
            .iter()
            .map(|generation| {
                let (marker, marker_style) = if generation.current {
                    ("● ", style::good())
                } else if generation.booted {
                    ("◌ ", style::info())
                } else {
                    ("  ", Style::new())
                };
                let entry = app.journal_entry(generation);
                let linked = entry
                    .and_then(|e| e.commit.as_ref())
                    .map(|c| {
                        app.commit_subject(c)
                            .map_or_else(|| c.chars().take(7).collect::<String>(), str::to_string)
                    })
                    .or_else(|| entry.map(|e| e.summary.clone()))
                    .unwrap_or_default();
                let age = generation
                    .created
                    .map(crate::timefmt::age)
                    .unwrap_or_default();
                ListItem::new(Line::from(vec![
                    Span::styled(marker, marker_style),
                    Span::styled(format!("{:>4}", generation.number), style::bold()),
                    Span::styled(format!(" {age:>4} "), style::muted()),
                    Span::raw(linked),
                ]))
            })
            .collect(),
        Section::Changes => app
            .repo
            .iter()
            .flat_map(|repo| repo.changes.iter())
            .map(|change| {
                let code_style = if change.is_untracked() {
                    style::special()
                } else if change.code.contains('D') {
                    style::bad()
                } else if change.code.starts_with(' ') {
                    style::warn()
                } else {
                    style::good()
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{} ", change.code), code_style),
                    Span::raw(change.path.clone()),
                ]))
            })
            .collect(),
    }
}

fn draw_items(frame: &mut Frame, area: Rect, app: &App) {
    let title = match app.section {
        Section::Home => "This computer".to_string(),
        Section::Software => format!("Software · {}", app.packages.len()),
        Section::Updates if !app.marked.is_empty() => {
            format!("Inputs · {} marked", app.marked.len())
        }
        section => section.title().to_string(),
    };
    let items = item_lines(app);
    let empty = items.is_empty();
    let list = List::new(items)
        .block(block(&title, true))
        .highlight_style(style::selected())
        .highlight_symbol("");
    let mut state = ListState::default();
    if !empty {
        state.select(Some(app.cursor(app.section)));
    }
    frame.render_stateful_widget(list, area, &mut state);
    if empty {
        let inner = block("", true).inner(area);
        let text = match app.section {
            Section::Changes => "Working tree is clean",
            Section::History => "No generations found",
            Section::Software => "No packages found",
            _ => "Nothing here",
        };
        frame.render_widget(
            Paragraph::new(Line::styled(format!(" {text}"), style::muted())),
            inner,
        );
    }
}

fn draw_detail(frame: &mut Frame, area: Rect, app: &App) {
    let title = detail::title(app);
    let paragraph = Paragraph::new(app.detail.clone())
        .block(block(&title, false))
        .wrap(Wrap { trim: false })
        .scroll((clamp_u16(app.detail_scroll), 0));
    frame.render_widget(paragraph, area);
}

/// Key hints relevant to the selected section.
pub fn action_hints(app: &App) -> Vec<(&'static str, &'static str)> {
    let mut hints: Vec<(&str, &str)> = match app.section {
        Section::Home => app
            .selected_card()
            .filter(|card| !card.action_label.is_empty())
            .map(|card| vec![("⏎", card.action_label)])
            .unwrap_or_default(),
        Section::Updates => vec![("␣", "mark"), ("u", "update"), ("U", "update+apply")],
        Section::Software => vec![("/", "find software"), ("e", "edit config")],
        Section::History => vec![
            ("⏎", "compare"),
            ("a", "go back to it"),
            ("o", "rebuild its commit"),
        ],
        Section::Changes => vec![("⏎", "edit"), ("c", "commit")],
    };
    hints.push(("s", "apply"));
    if app.section != Section::Updates {
        hints.push(("u", "update"));
    }
    hints.extend([("t", "try"), ("b", "on boot")]);
    if app.section != Section::Software {
        hints.push(("/", "find"));
    }
    hints.extend([("x", "clean"), ("!", "doctor")]);
    if app.repo.is_some() {
        hints.push(("g", "git"));
    }
    hints.extend([("?", "keys"), ("q", "quit")]);
    hints
}

fn draw_actions(frame: &mut Frame, area: Rect, app: &App) {
    if let Some(toast) = &app.toast {
        let tone = if toast.error {
            style::bad()
        } else {
            style::good()
        };
        let line = Line::from(vec![
            Span::styled(
                if toast.error { " ✗ " } else { " ✓ " },
                tone.add_modifier(Modifier::BOLD),
            ),
            Span::styled(toast.text.clone(), tone),
        ]);
        frame.render_widget(Paragraph::new(line), area);
        return;
    }
    let mut spans = Vec::new();
    let mut used = 0usize;
    for (key, label) in action_hints(app) {
        let width = key
            .chars()
            .count()
            .saturating_add(label.chars().count())
            .saturating_add(4);
        if used.saturating_add(width) > usize::from(area.width) {
            break;
        }
        used = used.saturating_add(width);
        spans.push(Span::styled(format!(" {key} "), style::chip()));
        spans.push(Span::raw(format!(" {label} ")));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Slices a string based on terminal display column boundaries rather than Unicode scalar values.
///
/// Ensures that horizontal scrolling in input fields handles multi-column characters
/// (such as CJK ideographs, emojis, and full-width symbols) correctly without truncating
/// or dropping characters prematurely.
pub fn slice_by_column_width(text: &str, scroll_col: usize, max_col_width: usize) -> String {
    if max_col_width == 0 {
        return String::new();
    }

    let mut current_col: usize = 0;
    let mut visible = String::with_capacity(text.len());
    let mut visible_width: usize = 0;

    for grapheme in unicode_segmentation::UnicodeSegmentation::graphemes(text, true) {
        let ch_width = unicode_width::UnicodeWidthStr::width(grapheme);
        let next_col = current_col.saturating_add(ch_width);

        if next_col <= scroll_col {
            current_col = next_col;
            continue;
        }

        if current_col < scroll_col {
            let remainder = next_col.saturating_sub(scroll_col).min(max_col_width);
            visible.extend(std::iter::repeat_n(' ', remainder));
            visible_width = remainder;
            current_col = next_col;
            continue;
        }

        if visible_width.saturating_add(ch_width) <= max_col_width {
            visible.push_str(grapheme);
            visible_width = visible_width.saturating_add(ch_width);
        } else {
            break;
        }

        current_col = next_col;
    }

    visible
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slice_by_column_width_ascii() {
        let text = "hello world";
        assert_eq!(slice_by_column_width(text, 0, 5), "hello");
        assert_eq!(slice_by_column_width(text, 6, 5), "world");
        assert_eq!(slice_by_column_width(text, 0, 20), "hello world");
    }

    #[test]
    fn test_slice_by_column_width_cjk() {
        // Each '界' has display width 2
        assert_eq!(slice_by_column_width("界ab", 1, 3), " ab");
        assert_eq!(slice_by_column_width("👩‍💻xy", 0, 3), "👩‍💻x");
        let text = "界".repeat(10);
        // max width 6 columns -> 3 characters
        assert_eq!(slice_by_column_width(&text, 0, 6), "界".repeat(3));
        // scroll 4 columns (2 chars), max 6 columns (3 chars) -> 3 characters
        assert_eq!(slice_by_column_width(&text, 4, 6), "界".repeat(3));
    }
}
