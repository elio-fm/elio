use crate::{
    app::{App, ScreenRegions, ScrollbarTarget},
    input_handling::{PATTERN_SELECT_LIST_ROWS, PatternSelectView},
    theme::{self, Palette},
    ui::{
        helpers,
        scrollbars::{ScrollbarContext, ScrollbarSpec, render_overlay_scrollbar_on_bg},
    },
};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

/// The match count line, the input box and the list's border, plus the
/// panel's own padding.
const CHROME_ROWS: u16 = 1 + 3 + 2 + 2;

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
    let list_rows = (PATTERN_SELECT_LIST_ROWS as u16)
        .min(area.height.saturating_sub(CHROME_ROWS + 2))
        .max(1);
    let popup_width = area.width.saturating_sub(8).clamp(40, 64);
    let popup = helpers::centered_rect(area, popup_width, CHROME_ROWS + list_rows);
    state.rename_panel = Some(popup);

    frame.render_widget(Clear, popup);
    frame.render_widget(
        helpers::panel_block(" Select by pattern ", palette.chrome_alt, palette),
        popup,
    );

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Length(list_rows + 2),
        ])
        .split(helpers::inner_with_padding(popup));

    let view = app.pattern_select_view(usize::from(list_rows));
    render_match_count(
        frame,
        rows[0],
        view.as_ref().map(|view| view.total),
        palette,
    );
    render_input(frame, rows[1], pattern, cursor, palette);
    render_match_list(frame, rows[2], view.as_ref(), state, palette);
}

/// The match count, as a chip like the result count of the fuzzy finder.
fn render_match_count(frame: &mut Frame<'_>, area: Rect, total: Option<usize>, palette: Palette) {
    let label = match total {
        None => "type a pattern".to_string(),
        Some(0) => "no matches".to_string(),
        Some(1) => "1 match".to_string(),
        Some(count) => format!("{count} matches"),
    };
    frame.render_widget(
        Paragraph::new(Line::from(helpers::chip_span(
            &label,
            palette.accent_soft,
            palette.accent_text,
            true,
        )))
        .style(Style::default().bg(palette.chrome_alt)),
        area,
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

/// The matches in a fixed-height list that scrolls, with a scrollbar when
/// they do not fit, like the trash and delete prompt.
fn render_match_list(
    frame: &mut Frame<'_>,
    area: Rect,
    view: Option<&PatternSelectView<'_>>,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    frame.render_widget(
        helpers::rounded_block(palette.path_bg, palette.border),
        area,
    );
    let list_area = area.inner(Margin {
        horizontal: 1,
        vertical: 1,
    });
    state.pattern_select_list_area = Some(list_area);
    let Some(view) = view else {
        return;
    };
    let visible = usize::from(list_area.height);
    let show_scrollbar = view.total > visible;
    let row_width = list_area
        .width
        .saturating_sub(if show_scrollbar { 2 } else { 0 });
    let name_width = usize::from(row_width.saturating_sub(2)).max(8);

    for (row_offset, entry) in view.entries.iter().enumerate() {
        let appearance = theme::resolve_entry(entry);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(appearance.icon, Style::default().fg(appearance.color)),
                Span::raw(" "),
                Span::styled(
                    helpers::clamp_label(&entry.name, name_width),
                    Style::default().fg(theme::entry_name_color(&appearance, palette)),
                ),
            ]))
            .style(Style::default().bg(palette.path_bg)),
            Rect {
                x: list_area.x,
                y: list_area.y + row_offset as u16,
                width: row_width,
                height: 1,
            },
        );
    }

    if show_scrollbar {
        render_overlay_scrollbar_on_bg(
            frame,
            Rect {
                x: list_area.x + list_area.width.saturating_sub(1),
                y: list_area.y,
                width: 1,
                height: list_area.height,
            },
            ScrollbarSpec::new(view.total, visible, view.scroll),
            palette,
            palette.path_bg,
            ScrollbarContext::new(state, ScrollbarTarget::PatternSelect),
        );
    }
}
