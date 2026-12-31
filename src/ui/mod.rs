//! Rendering. A status line and tabs on top, a list and its details below,
//! key hints at the bottom. Colors come from the terminal's own palette only.
pub mod detail;
pub mod modal;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Clear, HighlightSpacing, List, ListItem, ListState, Padding, Paragraph,
    },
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

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(Clear, area);
    let [header, tabs, rule, _, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_header(frame, header, app);
    draw_tabs(frame, tabs, rule, app);

    // Cards carry sentences; the other lists are short names.
    let list_width = match app.section {
        Section::Home => (body.width / 2).clamp(30, 64),
        _ => (body.width * 2 / 5).clamp(28, 56),
    };
    let [items, details] =
        Layout::horizontal([Constraint::Length(list_width), Constraint::Fill(1)]).areas(body);
    draw_items(frame, items, app);
    draw_detail(frame, details, app);
    draw_actions(frame, footer, app);

    if let Some(modal) = &app.modal {
        modal::draw(frame, area, app, modal);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let separator = || Span::styled(" · ", style::muted());
    let mut left = vec![
        Span::styled("  ❄ flaker", style::accent().add_modifier(Modifier::BOLD)),
        Span::raw("   "),
        Span::styled(app.info.host.clone(), style::bold()),
    ];
    if app.targets.len() > 1 || app.ctx.target.kind == crate::actions::TargetKind::Home {
        left.push(Span::styled(
            format!(" ({})", app.ctx.target.display()),
            style::muted(),
        ));
    }
    if app.ctx.target.kind == crate::actions::TargetKind::Nixos {
        if let Some(version) = &app.info.nixos_version {
            // 26.11.20261217.d33083e → NixOS 26.11
            let release: Vec<&str> = version.split('.').take(2).collect();
            left.push(separator());
            left.push(Span::styled(
                format!("NixOS {}", release.join(".")),
                style::muted(),
            ));
        }
        left.push(separator());
        left.push(Span::styled(
            format!(
                "generation {}",
                crate::actions::nix::get_system_generation()
            ),
            style::muted(),
        ));
    }

    let mut right = vec![Span::styled(app.ctx.flake_ref.clone(), style::muted())];
    if let Some(repo) = &app.repo {
        right.push(Span::raw("  "));
        right.push(Span::styled(
            repo.branch.as_deref().unwrap_or("detached").to_string(),
            style::special(),
        ));
        if repo.ahead > 0 {
            right.push(Span::styled(format!(" ↑{}", repo.ahead), style::good()));
        }
        if repo.behind > 0 {
            right.push(Span::styled(format!(" ↓{}", repo.behind), style::warn()));
        }
        if repo.is_dirty() {
            right.push(Span::styled(
                format!(" ● {} changed", repo.changes.len()),
                style::warn(),
            ));
        } else {
            right.push(Span::styled(" ✓", style::good()));
        }
    }
    right.push(Span::raw("  "));

    let width = |spans: &[Span]| spans.iter().map(Span::width).sum::<usize>();
    let free = usize::from(area.width).saturating_sub(width(&left));
    let mut spans = left;
    if width(&right) < free {
        spans.push(Span::raw(" ".repeat(free.saturating_sub(width(&right)))));
        spans.extend(right);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Tabs across the top; a rule beneath underlines the active one.
fn draw_tabs(frame: &mut Frame, area: Rect, rule: Rect, app: &App) {
    let mut tabs = vec![Span::raw("  ")];
    let mut underline = vec![Span::styled("──", style::muted())];
    for section in app.sections() {
        let active = section == app.section;
        let count = match section {
            Section::Home => 0,
            other => app.item_count(other),
        };
        let mut label = format!(" {} ", section.title());
        if count > 0 {
            label = format!(" {} {count} ", section.title());
        }
        let label_width = label.chars().count();
        if active {
            tabs.push(Span::styled(
                label,
                style::accent().add_modifier(Modifier::BOLD),
            ));
            underline.push(Span::styled("━".repeat(label_width), style::accent()));
        } else {
            tabs.push(Span::styled(label, style::muted()));
            underline.push(Span::styled("─".repeat(label_width), style::muted()));
        }
        tabs.push(Span::raw("  "));
        underline.push(Span::styled("──", style::muted()));
    }
    let used: usize = underline.iter().map(Span::width).sum();
    underline.push(Span::styled(
        "─".repeat(usize::from(rule.width).saturating_sub(used)),
        style::muted(),
    ));
    frame.render_widget(Paragraph::new(Line::from(tabs)), area);
    frame.render_widget(Paragraph::new(Line::from(underline)), rule);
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
        Section::Software => software_rows(app)
            .into_iter()
            .map(|(_, item)| item)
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
                    Span::styled(
                        // Before the title, which may be cut off.
                        generation
                            .same_as
                            .map(|number| format!("= {number} "))
                            .unwrap_or_default(),
                        style::info(),
                    ),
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

/// Software rows: a heading per kind, then its packages. The index is the
/// package's position in `app.packages`, none for headings.
fn software_rows(app: &App) -> Vec<(Option<usize>, ListItem<'static>)> {
    let mut rows = Vec::new();
    let mut current = None;
    for (index, package) in app.packages.iter().enumerate() {
        if current != Some(package.kind) {
            current = Some(package.kind);
            let count = app
                .packages
                .iter()
                .filter(|p| p.kind == package.kind)
                .count();
            if !rows.is_empty() {
                rows.push((None, ListItem::new(Line::raw(""))));
            }
            rows.push((
                None,
                ListItem::new(Line::from(vec![
                    Span::styled(package.kind.title().to_string(), style::bold()),
                    Span::styled(format!("  {count}"), style::muted()),
                ])),
            ));
        }
        let mut spans = vec![
            Span::raw(package.label().to_string()),
            Span::styled(
                format!(" {}", package.version.clone().unwrap_or_default()),
                style::muted(),
            ),
        ];
        if package.origin == crate::dashboard::Origin::Home {
            spans.push(Span::styled("  home", style::special()));
        }
        rows.push((Some(index), ListItem::new(Line::from(spans))));
    }
    rows
}

/// The list row of the cursor, counting headings in Software.
fn selected_row(app: &App) -> usize {
    let cursor = app.cursor(app.section);
    if app.section != Section::Software {
        return cursor;
    }
    software_rows(app)
        .iter()
        .position(|(index, _)| *index == Some(cursor))
        .unwrap_or(0)
}

fn draw_items(frame: &mut Frame, area: Rect, app: &App) {
    let title = match app.section {
        Section::Home => "This computer".to_string(),
        Section::Software => "Installed software".to_string(),
        Section::Updates if !app.marked.is_empty() => {
            format!("Inputs · {} marked", app.marked.len())
        }
        Section::Updates => "Inputs".to_string(),
        Section::History => "Generations".to_string(),
        Section::Changes => "Uncommitted changes".to_string(),
    };
    let block = Block::default()
        .padding(Padding::new(2, 1, 0, 0))
        .title(Line::styled(
            format!("  {title}"),
            style::accent().add_modifier(Modifier::BOLD),
        ));
    let items = item_lines(app);
    let empty = items.is_empty();
    let inner = block.inner(area);
    let list = List::new(items)
        .block(block)
        .highlight_style(style::accent().add_modifier(Modifier::BOLD))
        .highlight_symbol("▌ ")
        .highlight_spacing(HighlightSpacing::Always);
    let mut state = ListState::default();
    if !empty {
        state.select(Some(selected_row(app)));
    }
    frame.render_stateful_widget(list, area, &mut state);
    if empty {
        let text = match app.section {
            Section::Changes => "Working tree is clean",
            Section::History => "No generations found",
            Section::Software => "No packages found",
            _ => "Nothing here",
        };
        frame.render_widget(
            Paragraph::new(Line::styled(format!("  {text}"), style::muted())),
            inner.inner(Margin::new(0, 1)),
        );
    }
}

fn draw_detail(frame: &mut Frame, area: Rect, app: &App) {
    let title = detail::title(app);
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(style::muted())
        .padding(Padding::new(1, 2, 0, 0))
        .title(Line::styled(format!("  {title}"), style::bold()));
    let inner = block.inner(area);
    let visible = usize::from(inner.height);
    let lines = wrap(app.detail.clone(), usize::from(inner.width));
    let limit = lines.len().saturating_sub(visible);
    app.detail_limit.set(limit);
    let shown: Vec<Line> = lines
        .into_iter()
        .skip(app.detail_scroll.min(limit))
        .take(visible)
        .collect();
    frame.render_widget(Paragraph::new(shown).block(block), area);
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
        Section::Software => vec![
            ("[ ]", "group"),
            ("/", "find software"),
            ("e", "edit config"),
        ],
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
        spans.push(Span::styled(
            format!("  {key}"),
            style::accent().add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!(" {label}"), style::muted()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Break lines that are wider than `width` at spaces, or inside words that are too long.
/// Continuations keep the indentation, so the number of rows is known before drawing.
pub fn wrap(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .flat_map(|line| wrap_line(line, width))
        .collect()
}

fn wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    if width == 0 || line.width() <= width {
        return vec![line];
    }
    let cells: Vec<(&str, Style)> = line
        .spans
        .iter()
        .flat_map(|span| span.content.graphemes(true).map(|g| (g, span.style)))
        .collect();
    let indent = cells
        .iter()
        .take_while(|(g, _)| *g == " ")
        .count()
        .min(width.saturating_sub(2) / 2);
    let mut rows = Vec::new();
    let mut rest = cells.as_slice();
    let mut margin = 0;
    while !rest.is_empty() {
        let room = width.saturating_sub(margin).max(1);
        // The longest start that fits; a character wider than the room still advances.
        let mut end = 0usize;
        let mut used = 0usize;
        for (g, _) in rest {
            used = used.saturating_add(g.width());
            if used > room && end > 0 {
                break;
            }
            end = end.saturating_add(1);
        }
        let (row, next) = if end >= rest.len() {
            (rest, &[][..])
        } else {
            let (head, tail) = rest.split_at(end);
            let after_space = tail.first().is_some_and(|(g, _)| *g == " ");
            let text_starts = head.iter().take_while(|(g, _)| *g == " ").count();
            let space = head
                .iter()
                .rposition(|(g, _)| *g == " ")
                .filter(|at| !after_space && *at > text_starts);
            let cut = space.map_or(end, |at| at.saturating_add(1));
            let (head, tail) = rest.split_at(cut);
            let spaces = tail.iter().take_while(|(g, _)| *g == " ").count();
            (head, tail.get(spaces..).unwrap_or_default())
        };
        let mut spans: Vec<Span<'static>> = Vec::new();
        if margin > 0 {
            spans.push(Span::raw(" ".repeat(margin)));
        }
        for (g, style) in row {
            match spans.last_mut() {
                Some(span) if span.style == *style => {
                    span.content.to_mut().push_str(g);
                }
                _ => spans.push(Span::styled((*g).to_string(), *style)),
            }
        }
        rows.push(Line {
            style: line.style,
            alignment: line.alignment,
            spans,
        });
        rest = next;
        margin = indent;
    }
    rows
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

    fn wrapped(text: &str, width: usize) -> Vec<String> {
        wrap(vec![Line::raw(text.to_string())], width)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn lines_wrap_at_spaces_and_keep_their_indentation() {
        assert_eq!(wrapped("short", 10), ["short"]);
        assert_eq!(wrapped("", 10), [""]);
        assert_eq!(wrapped("one two three", 8), ["one two ", "three"]);
        assert_eq!(wrapped("one two three", 7), ["one two", "three"]);
        assert_eq!(wrapped("  one two three", 9), ["  one two", "  three"]);
        assert_eq!(wrapped("/nix/store/abc", 6), ["/nix/s", "tore/a", "bc"]);
        assert_eq!(wrapped("  /nix/store", 8), ["  /nix/s", "  tore"]);
        assert_eq!(wrapped("界界界", 4), ["界界", "界"]);
        assert_eq!(wrapped("界界", 1), ["界", "界"]);
        assert_eq!(wrapped("anything", 0), ["anything"]);
        for width in 1..30 {
            let text = "    a long line with /some/path/that/does/not/fit and 界界 words";
            let rows = wrapped(text, width);
            assert!(width < 2 || rows.iter().all(|row| Line::raw(row).width() <= width));
            let squeeze = |s: &str| s.split_whitespace().collect::<String>();
            assert_eq!(squeeze(&rows.concat()), squeeze(text), "width {width}");
        }
    }

    #[test]
    fn wrapping_keeps_styles() {
        let line = Line::from(vec![
            Span::styled("bold ", style::bold()),
            Span::raw("and plain text"),
        ])
        .style(style::bad());
        let rows = wrap(vec![line], 9);
        assert_eq!(rows[0].spans[0].style, style::bold());
        assert!(rows.iter().all(|row| row.style == style::bad()));
        assert_eq!(rows.len(), 3);
    }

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
