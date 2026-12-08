use crate::theme::Theme;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};

/// Renders a scrollable text pager for generation history with dynamic keybinding hint and themed colors.
pub fn render_pager(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    content_lines: &[String],
    scroll_offset: usize,
    footer_hint: &str,
    theme: &Theme,
) {
    let popup_area = Rect {
        x: area.x.saturating_add(1),
        y: area.y.saturating_add(1),
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(2),
    };

    frame.render_widget(Clear, popup_area);

    let block = Block::default()
        .title(Span::styled(
            format!("  {title}  "),
            Style::default()
                .fg(theme.header_title)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border));

    let inner = block.inner(popup_area);
    frame.render_widget(block, popup_area);

    let [content_area, footer_area] = Layout::vertical([
        Constraint::Min(1),    // Text content
        Constraint::Length(1), // Footer / Navigation hint
    ])
    .areas(inner);

    let visible_height = usize::from(content_area.height);
    let visible_lines: Vec<Line> = content_lines
        .iter()
        .skip(scroll_offset)
        .take(visible_height)
        .map(|raw_line| {
            Line::from(Span::styled(
                expand_tabs(raw_line, 4),
                Style::default().fg(theme.text),
            ))
        })
        .collect();

    let paragraph = Paragraph::new(visible_lines);
    frame.render_widget(paragraph, content_area);

    let footer_p = Paragraph::new(Line::from(vec![Span::styled(
        footer_hint,
        Style::default().fg(theme.faint_hint),
    )]))
    .alignment(Alignment::Right);
    frame.render_widget(footer_p, footer_area);
}

/// Expands tab characters into spaces based on standard tab stops and strips harmful control characters.
///
/// Ensures terminal cursor alignment remains in sync with Ratatui's buffer coordinate system,
/// preventing text overflow past widget boundaries and ghost artifacts from skipped cells.
fn expand_tabs(line: &str, tab_width: usize) -> String {
    if !line.contains('\t')
        && !line.contains('\r')
        && !line.chars().any(|c| u32::from(c) < 32 && c != '\n')
    {
        return line.to_string();
    }

    let tab_width = std::num::NonZeroUsize::new(tab_width).unwrap_or(std::num::NonZeroUsize::MIN);
    let mut result = String::with_capacity(line.len().saturating_add(16));
    let mut col: usize = 0;

    for grapheme in unicode_segmentation::UnicodeSegmentation::graphemes(line, true) {
        match grapheme {
            "\t" => {
                let spaces = tab_width.get().saturating_sub(col % tab_width);
                for _ in 0..spaces {
                    result.push(' ');
                }
                col = col.saturating_add(spaces);
            }
            "\n" | "\r\n" => {
                result.push('\n');
                col = 0;
            }
            "\r" => {
                // Strip carriage returns
            }
            c if c.chars().any(|ch| u32::from(ch) < 32) => {
                // Sanitize non-printable control characters that could disrupt terminal cursor
                result.push(' ');
                col = col.saturating_add(1);
            }
            c => {
                result.push_str(c);
                col = col.saturating_add(unicode_width::UnicodeWidthStr::width(c));
            }
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::expand_tabs;

    #[test]
    fn control_characters_cannot_reach_the_terminal() {
        assert_eq!(expand_tabs("a\tb", 4), "a   b");
        assert_eq!(expand_tabs("x\x1b[2Jy\r", 4), "x [2Jy");
        assert_eq!(expand_tabs("plain", 4), "plain");
    }
}
