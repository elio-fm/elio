use crate::{
    app::{App, ScreenRegions, ScrollbarTarget},
    theme::{self, Palette},
    ui::{
        helpers,
        scrollbars::{
            ScrollbarContext, ScrollbarSpec, render_overlay_scrollbar_on_bg, visible_edit_rows,
        },
    },
};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

pub(in crate::ui) fn render_archive_create_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    let Some(overlay) = app.file_operations.archive_create_overlay() else {
        return;
    };
    let item_count = overlay.picker.rows.len();
    let visible_lines = visible_edit_rows(area, item_count, 8);
    let popup_width = area.width.saturating_sub(8).clamp(40, 68);
    let max_height = (visible_lines + 8).min(area.height.max(4));
    let inner_height = max_height.saturating_sub(2);
    let footer_height = u16::from(inner_height >= 4);
    let content_lines = inner_height
        .saturating_sub(3 + footer_height + 2)
        .min(visible_lines);
    let content_height = if content_lines > 0 {
        content_lines + 2
    } else {
        0
    };
    let popup_height = (3 + content_height + footer_height).saturating_add(2);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(popup_width) / 2,
        y: area.y + area.height.saturating_sub(popup_height) / 2,
        width: popup_width.min(area.width),
        height: popup_height,
    };
    state.archive_create_panel = Some(popup);

    frame.render_widget(Clear, popup);
    frame.render_widget(
        helpers::panel_block(
            &format!(" {} ", app.file_operations.archive_create_title()),
            palette.chrome_alt,
            palette,
        ),
        popup,
    );

    let inner = helpers::inner_with_padding(popup);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(content_height),
            Constraint::Length(footer_height),
        ])
        .split(inner);

    render_name_input(frame, rows[0], app, palette);
    if content_lines > 0 {
        render_contents_list(frame, rows[1], app, state, palette, content_lines as usize);
    }
    if footer_height > 0 {
        render_protection_row(frame, rows[2], app, palette);
    }
}

fn render_protection_row(frame: &mut Frame<'_>, area: Rect, app: &App, palette: Palette) {
    if let Some(error) = app.file_operations.archive_create_error() {
        frame.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(
                helpers::clamp_label(error, area.width as usize),
                Style::default().fg(palette.accent),
            )]))
            .style(Style::default().bg(palette.chrome_alt).fg(palette.text)),
            area,
        );
        return;
    }

    let label = app.file_operations.archive_create_protection_label();
    let tab = match app.file_operations.archive_create_overlay() {
        Some(overlay) if overlay.picker.focused => "Tab name  ",
        Some(overlay) if overlay.picker.selectable => "Tab contents  ",
        _ => "",
    };
    let hint = format!(
        "{tab}{}",
        app.file_operations.archive_create_protection_hint()
    );
    let hint = hint.trim_end();
    let hint_width = hint.chars().count() as u16;
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(0), Constraint::Length(hint_width)])
        .split(area);

    frame.render_widget(
        Paragraph::new(label).style(Style::default().bg(palette.chrome_alt).fg(palette.text)),
        columns[0],
    );
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().bg(palette.chrome_alt).fg(palette.muted)),
        columns[1],
    );
}

fn render_name_input(frame: &mut Frame<'_>, area: Rect, app: &App, palette: Palette) {
    frame.render_widget(
        helpers::rounded_block(palette.path_bg, palette.border),
        area,
    );
    let input_area = area.inner(Margin {
        horizontal: 1,
        vertical: 1,
    });

    let input = app.file_operations.archive_create_input();
    let cursor_col = app.file_operations.archive_create_cursor_col();
    let (visible_text, visible_cursor_col) =
        helpers::input_window(input, cursor_col, input_area.width);

    let line = if input.is_empty() {
        Line::from(Span::styled(
            "archive.zip",
            Style::default().fg(palette.muted),
        ))
    } else {
        Line::from(Span::styled(
            visible_text,
            Style::default()
                .fg(palette.text)
                .add_modifier(Modifier::BOLD),
        ))
    };
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(palette.path_bg).fg(palette.text)),
        input_area,
    );

    let cursor_x =
        (input_area.x + visible_cursor_col).min(input_area.x + input_area.width.saturating_sub(1));
    if app.file_operations.archive_picker_overlay().is_none() {
        frame.set_cursor_position((cursor_x, input_area.y));
    }
}

fn render_contents_list(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
    visible_lines: usize,
) {
    let Some(overlay) = app.file_operations.archive_create_overlay() else {
        return;
    };
    let picker = &overlay.picker;
    let mut block = helpers::rounded_block(palette.path_bg, palette.border);
    if picker.selectable {
        let count = format!(" {}/{} ", picker.selected_rows, picker.rows.len());
        block =
            block.title(Line::styled(count, Style::default().fg(palette.muted)).right_aligned());
    }
    frame.render_widget(block, area);
    let list_area = helpers::inner_with_padding(area);
    state.archive_create_list_area = Some(list_area);
    let show_scrollbar = picker.rows.len() > visible_lines;
    let scrollbar_area = show_scrollbar.then_some(Rect {
        x: list_area.x + list_area.width.saturating_sub(1),
        width: 1,
        ..list_area
    });
    let scroll_top = app
        .file_operations
        .archive_create_source_scroll(visible_lines);
    let row_width = list_area
        .width
        .saturating_sub(if show_scrollbar { 1 } else { 0 });

    let selection = &overlay.options.selection;
    let style = Style::default().bg(palette.path_bg).fg(palette.text);
    let mut lines = Vec::with_capacity(visible_lines);
    for (index, row) in picker
        .rows
        .iter()
        .enumerate()
        .skip(scroll_top)
        .take(visible_lines)
    {
        let focused = picker.focused && index == picker.cursor;
        let appearance = theme::resolve_path(&row.path, row.kind);
        let fg = theme::entry_name_color(&appearance, palette);
        let name = row.label();
        let mut spans = Vec::new();
        if picker.selectable {
            let selected = selection.includes(&row.path);
            let indicator = crate::ui::file_browser_pane::active_indicator_color(
                None, selected, focused, palette,
            );
            let levels = row.marker_column(list_area.width) / 3;
            let branches = &row.branches[row.branches.len() - levels..];
            if let Some((&continues, ancestors)) = branches.split_last() {
                let mut prefix = String::from(" ");
                for &more in ancestors {
                    prefix.push_str(if more { "│  " } else { "   " });
                }
                prefix.push_str(if continues { "├─" } else { "└─" });
                spans.push(Span::styled(prefix, Style::default().fg(palette.muted)));
            }
            spans.push(indicator.map_or(Span::raw(" "), |color| {
                Span::styled("▌", Style::default().fg(color))
            }));
        }
        spans.push(Span::styled(
            appearance.icon,
            Style::default()
                .fg(appearance.color)
                .add_modifier(Modifier::BOLD),
        ));
        let bg = if focused {
            palette.selected_bg
        } else {
            palette.path_bg
        };
        let bg = theme::focused_entry_reverse_background(focused, fg, bg);
        let mut text = Style::default().fg(fg);
        if focused {
            text = text.add_modifier(theme::focused_entry_style().modifiers());
        }
        spans.push(Span::styled(
            format!(" {name}"),
            theme::focused_entry_reverse_style(focused, bg, text),
        ));
        lines.push(ratatui::widgets::ListItem::new(Line::from(spans)).style(style.bg(bg)));
    }
    frame.render_widget(
        ratatui::widgets::List::new(lines),
        Rect {
            width: row_width,
            ..list_area
        },
    );
    if let Some(scrollbar_area) = scrollbar_area {
        render_overlay_scrollbar_on_bg(
            frame,
            scrollbar_area,
            ScrollbarSpec::new(picker.rows.len(), visible_lines, scroll_top),
            palette,
            palette.path_bg,
            ScrollbarContext::new(state, ScrollbarTarget::ArchiveCreate),
        );
    }
}
