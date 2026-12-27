use crate::{
    app::{App, ScreenRegions},
    theme::{self, Palette},
    ui::helpers,
};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

/// Rows of the match list below the input. The list keeps this height while
/// typing, so the prompt does not jump around.
const MATCH_LIST_ROWS: u16 = 8;
/// The input box, the footer line and the panel's own padding.
const FIXED_ROWS: u16 = 3 + 1 + 2;

const REPLACE_ON: &str = "󰄵";
const REPLACE_OFF: &str = "󰄱";
const REPLACE_LABEL: &str = "Replace selection";

/// Draws the "select by pattern" prompt. It uses the rename panel's slot, as
/// only one of these prompts can be open at a time.
pub(in crate::ui) fn render_pattern_select_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    let Some((pattern, cursor)) = app.pattern_select_input() else {
        return;
    };
    let replace = app.pattern_select_replaces().unwrap_or(false);
    let list_rows = MATCH_LIST_ROWS.min(area.height.saturating_sub(FIXED_ROWS + 2));
    let popup_width = area.width.saturating_sub(8).clamp(40, 64);
    let popup = helpers::centered_rect(area, popup_width, FIXED_ROWS + list_rows);
    state.rename_panel = Some(popup);

    frame.render_widget(Clear, popup);
    frame.render_widget(
        helpers::panel_block(" Select by pattern ", palette.chrome_alt, palette),
        popup,
    );

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(list_rows),
            Constraint::Length(1),
        ])
        .split(helpers::inner_with_padding(popup));

    render_input(frame, rows[0], pattern, cursor, palette);

    let matches = app.pattern_select_matches(usize::from(list_rows));
    if let Some((entries, total)) = &matches {
        render_match_list(frame, rows[1], entries, *total, palette);
    }
    render_footer(
        frame,
        rows[2],
        matches.map(|(_, total)| total),
        replace,
        palette,
    );
}

fn render_input(frame: &mut Frame<'_>, area: Rect, pattern: &str, cursor: usize, palette: Palette) {
    frame.render_widget(
        helpers::rounded_block(palette.path_bg, palette.border),
        area,
    );
    let input_area = area.inner(Margin {
        horizontal: 1,
        vertical: 1,
    });
    let (visible_text, visible_cursor) = helpers::input_window(pattern, cursor, input_area.width);
    let input = Span::styled(
        visible_text,
        Style::default()
            .fg(palette.text)
            .add_modifier(Modifier::BOLD),
    );
    frame.render_widget(
        Paragraph::new(input).style(Style::default().bg(palette.path_bg).fg(palette.text)),
        input_area,
    );
    let cursor_x =
        (input_area.x + visible_cursor).min(input_area.x + input_area.width.saturating_sub(1));
    frame.set_cursor_position((cursor_x, input_area.y));
}

/// Lists the first matches. When more match than fit, the last row says how
/// many are left out.
fn render_match_list(
    frame: &mut Frame<'_>,
    area: Rect,
    entries: &[&crate::filesystem::Entry],
    total: usize,
    palette: Palette,
) {
    let rows = usize::from(area.height);
    if rows == 0 {
        return;
    }
    let shown = if total > rows {
        rows - 1
    } else {
        entries.len()
    };
    let name_width = usize::from(area.width.saturating_sub(4)).max(8);
    let mut lines: Vec<Line<'_>> = entries[..shown]
        .iter()
        .map(|entry| {
            let appearance = theme::resolve_entry(entry);
            Line::from(vec![
                Span::raw(" "),
                Span::styled(appearance.icon, Style::default().fg(appearance.color)),
                Span::raw(" "),
                Span::styled(
                    helpers::clamp_label(&entry.name, name_width),
                    Style::default().fg(theme::entry_name_color(&appearance, palette)),
                ),
            ])
        })
        .collect();
    if total > shown {
        lines.push(Line::from(Span::styled(
            format!("   … {} more", total - shown),
            Style::default().fg(palette.muted),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(palette.chrome_alt)),
        area,
    );
}

/// The match count on the left, the replace checkbox on the right.
fn render_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    total: Option<usize>,
    replace: bool,
    palette: Palette,
) {
    let style = Style::default().bg(palette.chrome_alt);
    let (count, count_color) = match total {
        None => (String::new(), palette.muted),
        Some(0) => (" No matches".to_string(), palette.accent),
        Some(1) => (" 1 match".to_string(), palette.muted),
        Some(count) => (format!(" {count} matches"), palette.muted),
    };
    let checkbox = Line::from(vec![
        Span::styled(
            if replace { REPLACE_ON } else { REPLACE_OFF },
            Style::default().fg(if replace {
                palette.accent
            } else {
                palette.muted
            }),
        ),
        Span::styled(
            format!(" {REPLACE_LABEL} "),
            Style::default().fg(palette.text),
        ),
        Span::styled("Tab ", Style::default().fg(palette.muted)),
    ]);
    let checkbox_width = u16::try_from(checkbox.width()).unwrap_or(area.width);
    let [count_area, checkbox_area] = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(0), Constraint::Length(checkbox_width)])
        .areas(area);
    frame.render_widget(
        Paragraph::new(count).style(style.fg(count_color)),
        count_area,
    );
    frame.render_widget(Paragraph::new(checkbox).style(style), checkbox_area);
}
