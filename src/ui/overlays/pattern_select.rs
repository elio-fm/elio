use crate::{
    app::{App, ScreenRegions},
    theme::Palette,
    ui::helpers,
};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::Span,
    widgets::{Clear, Paragraph},
};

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
    let popup_width = area.width.saturating_sub(8).clamp(40, 64);
    let popup = helpers::centered_rect(area, popup_width, 6);
    state.rename_panel = Some(popup);

    frame.render_widget(Clear, popup);
    frame.render_widget(
        helpers::panel_block(" Select by pattern ", palette.chrome_alt, palette),
        popup,
    );

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Length(1)])
        .split(helpers::inner_with_padding(popup));

    frame.render_widget(
        helpers::rounded_block(palette.path_bg, palette.border),
        rows[0],
    );
    let input_area = rows[0].inner(Margin {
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

    if let Some(count) = app.pattern_select_match_count() {
        let (label, color) = match count {
            0 => ("No matches".to_string(), palette.accent),
            1 => ("1 match".to_string(), palette.muted),
            count => (format!("{count} matches"), palette.muted),
        };
        frame.render_widget(
            Paragraph::new(label).style(Style::default().bg(palette.chrome_alt).fg(color)),
            rows[1],
        );
    }
}
