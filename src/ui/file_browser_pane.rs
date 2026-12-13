use super::helpers;
use super::scrollbars::{
    ScrollbarContext, ScrollbarSpec, render_browser_scrollbar, split_scrollbar_area,
};
use crate::app::{App, EntryHit, ScreenRegions, ScrollbarTarget, ViewMetrics};
use crate::config::{self, DateFormat, MetadataField};
use crate::file_browser::ViewMode;
use crate::file_operations::ClipOp;
use crate::filesystem::{
    Entry, format_ls_permissions, format_size, format_size_parts, format_time_absolute,
    format_time_ago, sanitize_terminal_text, symlink_target_display_label,
};
use crate::theme::{self, Palette};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};
use std::path::Path;

const MAX_TAB_FOLDER_LABEL_WIDTH: usize = 18;
const PREFERRED_TAB_FOLDER_LABEL_WIDTH: usize = 4;
const MIN_TAB_FOLDER_LABEL_WIDTH: usize = 2;

pub(super) fn render_file_browser_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    render_browser(frame, area, app, state, palette);
}

pub(super) fn render_tab_strip(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    helpers::fill_area(frame, area, palette.bg, palette.text);
    let tab_count = app.tabs.len();
    let numbers: Vec<_> = (1..=tab_count).map(|number| number.to_string()).collect();
    let folders: Vec<_> = (0..tab_count)
        .map(|index| {
            if app
                .tabs
                .is_trash_at(&app.file_browser, index)
                .unwrap_or(false)
            {
                "Trash".to_string()
            } else {
                app.tabs
                    .cwd_at(&app.file_browser, index)
                    .map(tab_folder_label)
                    .unwrap_or_default()
            }
        })
        .collect();
    let bare_width = |index: usize| helpers::display_width(numbers[index].as_str()) as u16 + 2;
    let used_by_numbers: u16 = (0..tab_count).map(bare_width).sum();
    let mut label_widths = vec![0; tab_count];
    let label_caps: Vec<_> = folders
        .iter()
        .map(|folder| helpers::display_width(folder).min(MAX_TAB_FOLDER_LABEL_WIDTH))
        .collect();
    let mut remaining = usize::from(area.width.saturating_sub(used_by_numbers));
    let minimum_label_width = (MIN_TAB_FOLDER_LABEL_WIDTH..=PREFERRED_TAB_FOLDER_LABEL_WIDTH)
        .rev()
        .find(|&minimum| {
            label_caps
                .iter()
                .map(|&cap| if cap > 0 { cap.min(minimum) + 1 } else { 0 })
                .sum::<usize>()
                <= remaining
        });

    // Give each tab a readable name before widening any one of them. When
    // space is tight, reduce every label together rather than dropping all
    // names at once. Long folder names are capped and share leftover columns
    // fairly.
    if let Some(minimum_label_width) = minimum_label_width {
        for (width, &cap) in label_widths.iter_mut().zip(&label_caps) {
            if cap > 0 {
                *width = cap.min(minimum_label_width);
                remaining -= *width + 1;
            }
        }
        while remaining > 0 {
            let Some(index) = (0..tab_count)
                .filter(|&index| label_widths[index] < label_caps[index])
                .min_by_key(|&index| {
                    (
                        label_widths[index],
                        usize::from(index != app.tabs.active_index()),
                        index,
                    )
                })
            else {
                break;
            };
            label_widths[index] += 1;
            remaining -= 1;
        }
    }

    let mut spans = Vec::new();
    let mut x = area.x;
    let right = area.x.saturating_add(area.width);
    for index in 0..tab_count {
        let label = if label_widths[index] > 0 {
            format!(
                "{} {}",
                numbers[index],
                helpers::clamp_label(&folders[index], label_widths[index])
            )
        } else {
            numbers[index].clone()
        };
        let width = helpers::display_width(label.as_str()) as u16 + 2;
        if x.saturating_add(width) > right {
            break;
        }
        let active = app.tabs.is_active(index);
        let style = if active {
            Style::default()
                .bg(palette.selected_bg)
                .fg(palette.text)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(palette.panel_alt).fg(palette.text)
        };
        spans.push(Span::styled(format!(" {label} "), style));
        state.tab_hits.push(crate::app::TabHit {
            activate_rect: Rect {
                x,
                y: area.y,
                width,
                height: 1,
            },
            index,
        });
        x = x.saturating_add(width);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(palette.bg)),
        area,
    );
}

fn tab_folder_label(path: &Path) -> String {
    sanitize_terminal_text(
        &path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy(),
    )
}

fn render_browser(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    state.entries_panel = Some(area);
    let path_text = helpers::stable_path_label(
        &app.file_browser.cwd,
        area.width.saturating_sub(10) as usize,
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .style(Style::default().bg(palette.panel_alt).fg(palette.text))
        .border_style(Style::default().fg(palette.border));
    frame.render_widget(&block, area);
    helpers::render_panel_title(
        frame,
        area,
        Line::from(vec![
            Span::styled(
                " 󰉖 ",
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                path_text,
                Style::default()
                    .fg(palette.accent_text)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
        ]),
    );
    let inner = block.inner(area);
    helpers::fill_area(frame, inner, palette.panel_alt, palette.text);

    if app.file_browser.view_mode == ViewMode::Grid {
        render_grid_view(frame, inner, app, state, palette);
    } else {
        render_list_view(frame, inner, app, state, palette);
    }
}

pub(super) fn entry_detail(app: &App, entry: &Entry) -> Option<String> {
    if let Some(target) = symlink_target_detail(entry) {
        Some(target)
    } else if entry.is_dir() {
        app.directory_item_count_label(entry)
    } else {
        Some(format_size(entry.size))
    }
}

pub(super) fn entry_modified(entry: &Entry) -> String {
    entry
        .modified
        .map(|time| match config::ui().date_format {
            DateFormat::Relative => format_time_ago(time),
            DateFormat::Absolute => format_time_absolute(time),
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn directory_secondary(app: &App, entry: &Entry) -> String {
    if let Some(target) = symlink_target_detail(entry) {
        let mut parts = vec![target];
        if !entry.is_broken_symlink()
            && let Some(count) = app.directory_item_count_label(entry)
        {
            parts.push(count);
        }
        parts.push(entry_modified(entry));
        return parts.join("  •  ");
    }

    match app.directory_item_count_label(entry) {
        Some(count) => format!("{count}  •  {}", entry_modified(entry)),
        None => entry_modified(entry),
    }
}

pub(super) fn symlink_target_detail(entry: &Entry) -> Option<String> {
    let target = symlink_target_label(entry)?;
    Some(if entry.is_broken_symlink() {
        format!("broken -> {target}")
    } else {
        format!("-> {target}")
    })
}

fn symlink_target_label(entry: &Entry) -> Option<String> {
    entry.symlink.as_ref().map(symlink_target_display_label)
}

fn render_list_view(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    let (content_area, scrollbar_area) = split_scrollbar_area(area);

    helpers::fill_area(frame, content_area, palette.panel_alt, palette.text);
    if let Some(sb) = scrollbar_area {
        helpers::fill_area(frame, sb, palette.panel_alt, palette.border);
    }

    const ROW_HEIGHT: u16 = 1;
    let row_height = ROW_HEIGHT;
    state.metrics = ViewMetrics {
        cols: 1,
        rows_visible: (content_area.height / row_height.max(1)).max(1) as usize,
    };

    if app.file_browser.entries.is_empty() {
        let message = if app.local_filter_has_query() {
            "No matches"
        } else {
            "This folder is empty"
        };
        helpers::render_empty_state(frame, content_area, message, palette);
        return;
    }

    for (visible_index, entry_index) in (app.file_browser.scroll_row
        ..app.file_browser.entries.len())
        .take(state.metrics.rows_visible)
        .enumerate()
    {
        let entry = &app.file_browser.entries[entry_index];
        let row = Rect {
            x: content_area.x,
            y: content_area.y + visible_index as u16 * row_height,
            width: content_area.width,
            height: row_height,
        };
        let selected = entry_index == app.file_browser.selected;
        let multi_selected = app.is_selected(&entry.path);
        let clip_op = app.file_operations.clipboard_op_for(&entry.path);
        let appearance = theme::resolve_browser_entry(entry);
        let icon_color = appearance.color;
        let entry_text_color = theme::entry_name_color(&appearance, palette);
        let bg = theme::focused_entry_reverse_background(
            selected,
            entry_text_color,
            if selected {
                palette.selected_bg
            } else {
                palette.panel_alt
            },
        );
        if row_height == 1 {
            frame.render_widget(
                Paragraph::new(render_compact_list_row(
                    app, entry, selected, row.width, palette,
                ))
                .style(theme::focused_entry_reverse_style(
                    selected,
                    bg,
                    Style::default().bg(bg).fg(palette.text),
                )),
                row,
            );
        } else {
            // All mark states take priority over the cursor colour for the bar —
            // the cursor position is already communicated by the row background.
            let indicator_color =
                active_indicator_color(clip_op, multi_selected, selected, palette);
            let columns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(row);
            frame.render_widget(
                Paragraph::new(if indicator_color.is_some() {
                    "▌"
                } else {
                    " "
                })
                .alignment(Alignment::Left)
                .style(Style::default().bg(bg).fg(indicator_color.unwrap_or(bg))),
                columns[0],
            );
            let secondary = if entry.is_dir() {
                directory_secondary(app, entry)
            } else if row_height >= 3 {
                format!(
                    "{}  •  {}",
                    entry_detail(app, entry).unwrap_or_default(),
                    entry_modified(entry)
                )
            } else {
                entry_detail(app, entry).unwrap_or_default()
            };
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(vec![
                        Span::styled(
                            appearance.icon,
                            theme::focused_entry_reverse_style(
                                selected,
                                bg,
                                Style::default().fg(icon_color).add_modifier(Modifier::BOLD),
                            ),
                        ),
                        Span::raw(" "),
                        Span::styled(
                            helpers::clamp_label(&entry.name, row.width.saturating_sub(8) as usize),
                            theme::focused_entry_reverse_style(
                                selected,
                                bg,
                                Style::default()
                                    .fg(entry_text_color)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ),
                    ]),
                    Line::from(vec![
                        Span::raw("  "),
                        Span::styled(
                            secondary,
                            theme::focused_entry_reverse_style(
                                selected,
                                bg,
                                Style::default().fg(palette.muted),
                            ),
                        ),
                    ]),
                ])
                .style(theme::focused_entry_reverse_style(
                    selected,
                    bg,
                    Style::default().bg(bg).fg(palette.text),
                )),
                columns[1],
            );
        }
        state.entry_hits.push(EntryHit {
            rect: row,
            index: entry_index,
        });
    }

    if let Some(sb) = scrollbar_area {
        render_browser_scrollbar(
            frame,
            sb,
            ScrollbarSpec::new(
                app.file_browser.entries.len(),
                state.metrics.rows_visible,
                app.file_browser.scroll_row,
            ),
            palette,
            ScrollbarContext::new(state, ScrollbarTarget::Browser),
        );
    }
}

pub(super) fn render_compact_list_row(
    app: &App,
    entry: &Entry,
    selected: bool,
    row_width: u16,
    palette: Palette,
) -> Line<'static> {
    render_compact_list_row_with_metadata(
        app,
        entry,
        selected,
        row_width,
        palette,
        config::ui().list_metadata(row_width).as_slice(),
    )
}

pub(super) fn render_compact_list_row_with_metadata(
    app: &App,
    entry: &Entry,
    selected: bool,
    row_width: u16,
    palette: Palette,
    metadata: &[MetadataField],
) -> Line<'static> {
    const COMPACT_PREFIX_WIDTH: usize = 4;
    const COMPACT_NAME_MIN_WIDTH: usize = 18;
    const COMPACT_NAME_SOFT_MAX_WIDTH: usize = 56;
    const COMPACT_DETAIL_SLOT_WIDTH: usize = 10;
    const COMPACT_RELATIVE_MODIFIED_SLOT_WIDTH: usize = 10;
    const COMPACT_ABSOLUTE_MODIFIED_SLOT_WIDTH: usize = 12;
    const COMPACT_PERMISSIONS_SLOT_WIDTH: usize = 10;
    const COMPACT_METADATA_GAP: &str = "  ";
    const COMPACT_MAX_TRAILING_GAP: usize = 1;
    const COMPACT_SYMLINK_INLINE_MIN_WIDTH: usize = 12;

    let multi_selected = app.is_selected(&entry.path);
    let clip_op = app.file_operations.clipboard_op_for(&entry.path);
    // All mark states take priority over the cursor colour for the bar — the
    // cursor position is already communicated by the row background.
    let indicator_color = active_indicator_color(clip_op, multi_selected, selected, palette);
    let marker_color = indicator_color.unwrap_or(palette.panel_alt);
    let appearance = theme::resolve_browser_entry(entry);
    let icon = appearance.icon;
    let name_color = theme::entry_name_color(&appearance, palette);
    let background = theme::focused_entry_reverse_background(
        selected,
        name_color,
        if selected {
            palette.selected_bg
        } else {
            palette.panel_alt
        },
    );
    let icon_style = theme::focused_entry_reverse_style(
        selected,
        background,
        Style::default()
            .fg(appearance.color)
            .add_modifier(Modifier::BOLD),
    );
    let name_style = theme::focused_entry_reverse_style(
        selected,
        background,
        Style::default().fg(name_color).add_modifier(if selected {
            theme::focused_entry_style().modifiers()
        } else {
            Modifier::empty()
        }),
    );
    let muted_style = theme::focused_entry_reverse_style(
        selected,
        background,
        Style::default().fg(palette.muted),
    );
    let marker_style =
        if indicator_color.is_some() && selected && theme::focused_entry_style().reversed {
            Style::default()
                .fg(marker_color)
                .bg(background)
                .remove_modifier(Modifier::REVERSED)
        } else {
            Style::default().fg(marker_color)
        };
    let available_width = row_width.saturating_sub(COMPACT_PREFIX_WIDTH as u16).max(1) as usize;
    let min_name_width = available_width.min(COMPACT_NAME_MIN_WIDTH);
    let symlink_target = symlink_target_label(entry);
    let show_inline_symlink_target =
        symlink_target.is_some() && available_width >= COMPACT_SYMLINK_INLINE_MIN_WIDTH;
    let modified_slot_width = match config::ui().date_format {
        DateFormat::Relative => COMPACT_RELATIVE_MODIFIED_SLOT_WIDTH,
        DateFormat::Absolute => COMPACT_ABSOLUTE_MODIFIED_SLOT_WIDTH,
    };

    // Columns follow the configured order, which is also their priority: each
    // one is shown only while the name keeps its minimum width, and once one
    // does not fit, the rest are dropped too. A column is only formatted after
    // it is known to fit, so disabled or hidden fields cost nothing. Fields
    // without a value for this entry (for example a folder whose item count is
    // still loading) are skipped without reserving space.
    let mut reserved_metadata_width = 0usize;
    let mut metadata_columns = Vec::new();
    if !show_inline_symlink_target {
        for &field in metadata {
            let slot_width = match field {
                MetadataField::Size => COMPACT_DETAIL_SLOT_WIDTH,
                MetadataField::Modified => modified_slot_width,
                MetadataField::Permissions => COMPACT_PERMISSIONS_SLOT_WIDTH,
            };
            let column_width = COMPACT_METADATA_GAP.len() + slot_width;
            if available_width
                < min_name_width
                    .saturating_add(reserved_metadata_width)
                    .saturating_add(column_width)
            {
                break;
            }
            let text = match field {
                MetadataField::Size => compact_entry_detail(app, entry, COMPACT_DETAIL_SLOT_WIDTH),
                MetadataField::Modified => Some(pad_left(entry_modified(entry), slot_width)),
                MetadataField::Permissions => format_ls_permissions(&entry.path),
            };
            if let Some(text) = text {
                reserved_metadata_width = reserved_metadata_width.saturating_add(column_width);
                metadata_columns.push(text);
            }
        }
    }

    let max_name_width = available_width
        .saturating_sub(reserved_metadata_width)
        .max(1);
    let trailing_gap_width = max_name_width
        .saturating_sub(COMPACT_NAME_SOFT_MAX_WIDTH)
        .min(COMPACT_MAX_TRAILING_GAP);
    let name_width = max_name_width
        .saturating_sub(trailing_gap_width)
        .max(min_name_width);
    let marker = if indicator_color.is_some() {
        Span::styled("▌", marker_style)
    } else {
        // A transparent marker must not introduce an explicit reset style:
        // child spans override the reversed style used for a focused row.
        Span::raw(" ")
    };
    let mut spans = vec![
        marker,
        Span::raw(" "),
        Span::styled(icon.to_string(), icon_style),
        Span::raw(" "),
    ];
    spans.extend(compact_entry_name_spans(
        entry,
        name_width,
        symlink_target.as_deref(),
        show_inline_symlink_target,
        name_style,
        muted_style,
    ));
    for column in metadata_columns {
        spans.push(Span::raw(COMPACT_METADATA_GAP));
        spans.push(Span::styled(column, muted_style));
    }

    Line::from(spans)
}

pub(super) fn compact_entry_name_spans(
    entry: &Entry,
    width: usize,
    symlink_target: Option<&str>,
    show_symlink_target: bool,
    name_style: Style,
    muted_style: Style,
) -> Vec<Span<'static>> {
    if show_symlink_target && let Some(target) = symlink_target {
        // Broken links already carry the error state through icon/color, so keep
        // the inline suffix focused on the target path.
        let suffix = format!(" -> {target}");
        return compact_symlink_name_spans(&entry.name, &suffix, width, name_style, muted_style);
    }

    let label = helpers::clamp_label(&entry.name, width);
    let padding = width.saturating_sub(helpers::display_width(&label));
    vec![
        Span::styled(label, name_style),
        Span::raw(" ".repeat(padding)),
    ]
}

fn compact_symlink_name_spans(
    name: &str,
    suffix: &str,
    width: usize,
    name_style: Style,
    muted_style: Style,
) -> Vec<Span<'static>> {
    const MIN_NAME_WIDTH: usize = 4;
    const MIN_SUFFIX_WIDTH: usize = 8;

    let name = sanitize_terminal_text(name);
    let suffix = sanitize_terminal_text(suffix);

    if width < MIN_NAME_WIDTH + MIN_SUFFIX_WIDTH {
        let label = helpers::truncate_middle(&format!("{name}{suffix}"), width);
        let padding = width.saturating_sub(helpers::display_width(&label));
        return vec![
            Span::styled(label, name_style),
            Span::raw(" ".repeat(padding)),
        ];
    }

    let name_width = helpers::display_width(&name);
    let suffix_width = helpers::display_width(&suffix);
    let (name_text, suffix_text) = if name_width + suffix_width <= width {
        (name, suffix)
    } else {
        let suffix_slot = suffix_width
            .min((width / 2).max(MIN_SUFFIX_WIDTH))
            .min(width.saturating_sub(MIN_NAME_WIDTH));
        let name_slot = width.saturating_sub(suffix_slot).max(MIN_NAME_WIDTH);
        (
            helpers::clamp_label(&name, name_slot),
            clamp_symlink_suffix(&suffix, suffix_slot),
        )
    };

    let used_width = helpers::display_width(&name_text) + helpers::display_width(&suffix_text);
    let mut spans = vec![
        Span::styled(name_text, name_style),
        Span::styled(suffix_text, muted_style),
    ];
    if used_width < width {
        spans.push(Span::raw(" ".repeat(width - used_width)));
    }
    spans
}

fn clamp_symlink_suffix(suffix: &str, width: usize) -> String {
    const ARROW: &str = " -> ";

    if helpers::display_width(suffix) <= width {
        return suffix.to_string();
    }

    let arrow_width = helpers::display_width(ARROW);
    if width <= arrow_width + 1 {
        return helpers::clamp_label(suffix, width);
    }

    let target = suffix.strip_prefix(ARROW).unwrap_or(suffix);
    format!(
        "{ARROW}{}",
        helpers::truncate_middle(target, width.saturating_sub(arrow_width))
    )
}

fn pad_left(mut text: String, width: usize) -> String {
    let visible = helpers::display_width(&text);
    if visible >= width {
        return helpers::clamp_label(&text, width);
    }
    text = format!("{}{}", " ".repeat(width - visible), text);
    text
}

fn pad_right(text: String, width: usize) -> String {
    let visible = helpers::display_width(&text);
    if visible >= width {
        return helpers::clamp_label(&text, width);
    }
    format!("{text}{}", " ".repeat(width - visible))
}

fn compact_entry_detail(app: &App, entry: &Entry, width: usize) -> Option<String> {
    if entry.is_broken_symlink() {
        Some(helpers::clamp_label("broken", width))
    } else if entry.is_symlink() {
        Some(helpers::clamp_label("link", width))
    } else if entry.is_dir() {
        app.directory_item_count_value(entry)
            .map(|count| format_compact_directory_count(count, width))
    } else {
        Some(format_compact_file_size(entry.size, width))
    }
}

fn format_compact_directory_count(count: usize, width: usize) -> String {
    const NOUN_WIDTH: usize = 5;
    let quantity_width = width.saturating_sub(NOUN_WIDTH + 1);
    let quantity = format_compact_directory_quantity(count, quantity_width);
    let noun = if count == 1 { "item" } else { "items" };
    format_compact_measure(quantity, noun, width, NOUN_WIDTH)
}

fn format_compact_directory_quantity(count: usize, width: usize) -> String {
    let count = count as u64;
    let exact = count.to_string();
    if helpers::display_width(&exact) <= width {
        return exact;
    }

    for (divisor, suffix) in [
        (1_000_000_000_000u64, "T"),
        (1_000_000_000u64, "B"),
        (1_000_000u64, "M"),
        (1_000u64, "K"),
    ] {
        if count < divisor {
            continue;
        }

        let whole = count / divisor;
        if whole < 10 && width >= 4 {
            let tenth = (count % divisor) * 10 / divisor;
            if tenth > 0 {
                let decimal = format!("{whole}.{tenth}{suffix}");
                if helpers::display_width(&decimal) <= width {
                    return decimal;
                }
            }
        }

        let compact = format!("{whole}{suffix}");
        if helpers::display_width(&compact) <= width {
            return compact;
        }
    }

    helpers::clamp_label(&exact, width)
}

fn format_compact_file_size(size: u64, width: usize) -> String {
    const UNIT_WIDTH: usize = 2;

    let (quantity, unit) = format_size_parts(size);
    format_compact_measure(quantity, unit, width, UNIT_WIDTH)
}

fn format_compact_measure(
    quantity: String,
    suffix: &str,
    width: usize,
    suffix_width: usize,
) -> String {
    if width <= suffix_width + 1 {
        return helpers::clamp_label(&format!("{quantity} {suffix}"), width);
    }

    let quantity_width = width - suffix_width - 1;
    let quantity = if helpers::display_width(&quantity) > quantity_width {
        helpers::clamp_label(&quantity, quantity_width)
    } else {
        pad_left(quantity, quantity_width)
    };

    format!("{quantity} {}", pad_right(suffix.to_string(), suffix_width))
}

#[derive(Clone, Copy)]
struct GridZoomSpec {
    tile_width_hint: u16,
    min_tile_width: u16,
    tile_height: u16,
    gap_x: u16,
    gap_y: u16,
    padding_x: u16,
    emphasize_icon: bool,
    show_kind_hint: bool,
}

fn grid_zoom_spec(zoom: u8) -> GridZoomSpec {
    match zoom {
        0 => GridZoomSpec {
            tile_width_hint: 16,
            min_tile_width: 14,
            tile_height: 2,
            gap_x: 1,
            gap_y: 1,
            padding_x: 1,
            emphasize_icon: false,
            show_kind_hint: false,
        },
        1 => GridZoomSpec {
            tile_width_hint: 20,
            min_tile_width: 18,
            tile_height: 3,
            gap_x: 1,
            gap_y: 1,
            padding_x: 1,
            emphasize_icon: false,
            show_kind_hint: false,
        },
        2 => GridZoomSpec {
            tile_width_hint: 24,
            min_tile_width: 21,
            tile_height: 5,
            gap_x: 2,
            gap_y: 1,
            padding_x: 2,
            emphasize_icon: true,
            show_kind_hint: false,
        },
        _ => GridZoomSpec {
            tile_width_hint: 24,
            min_tile_width: 21,
            tile_height: 5,
            gap_x: 2,
            gap_y: 1,
            padding_x: 2,
            emphasize_icon: true,
            show_kind_hint: false,
        },
    }
}

fn render_grid_view(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    let (content_area, scrollbar_area) = split_scrollbar_area(area);

    helpers::fill_area(frame, content_area, palette.panel_alt, palette.text);
    if let Some(sb) = scrollbar_area {
        helpers::fill_area(frame, sb, palette.panel_alt, palette.border);
    }

    let spec = grid_zoom_spec(app.file_browser.zoom_level);
    let gap_x = spec.gap_x;
    let gap_y = spec.gap_y;
    let cols = ((content_area.width + gap_x) / (spec.tile_width_hint + gap_x)).max(1) as usize;
    let total_gap_x = gap_x.saturating_mul(cols.saturating_sub(1) as u16);
    let tile_width =
        (content_area.width.saturating_sub(total_gap_x) / cols as u16).max(spec.min_tile_width);
    let rows_visible = ((content_area.height + gap_y) / (spec.tile_height + gap_y)).max(1) as usize;
    state.metrics = ViewMetrics { cols, rows_visible };

    if app.file_browser.entries.is_empty() {
        let message = if app.local_filter_has_query() {
            "No matches"
        } else {
            "This folder is empty"
        };
        helpers::render_empty_state(frame, content_area, message, palette);
        return;
    }

    let start = app.file_browser.scroll_row * cols;
    let limit = rows_visible * cols;

    for (visible_index, entry_index) in (start..app.file_browser.entries.len())
        .take(limit)
        .enumerate()
    {
        let row = visible_index / cols;
        let col = visible_index % cols;
        let tile_x = content_area.x + col as u16 * (tile_width + gap_x);
        let tile_y = content_area.y + row as u16 * (spec.tile_height + gap_y);
        // Last column in each row absorbs the integer-division remainder so there
        // is no dead pixel strip along the right edge of the content area.
        let actual_tile_width = if col == cols - 1 {
            (content_area.x + content_area.width).saturating_sub(tile_x)
        } else {
            tile_width
        };
        let rect = Rect {
            x: tile_x,
            y: tile_y,
            width: actual_tile_width,
            height: spec.tile_height,
        };
        let entry = &app.file_browser.entries[entry_index];
        let tile_state = TileState {
            selected: entry_index == app.file_browser.selected,
            multi_selected: app.is_selected(&entry.path),
            clip_op: app.file_operations.clipboard_op_for(&entry.path),
        };
        render_tile(frame, rect, app, entry, tile_state, palette, spec);
        state.entry_hits.push(EntryHit {
            rect,
            index: entry_index,
        });
    }

    if let Some(sb) = scrollbar_area {
        let total_rows = app.file_browser.entries.len().div_ceil(cols);
        render_browser_scrollbar(
            frame,
            sb,
            ScrollbarSpec::new(total_rows, rows_visible, app.file_browser.scroll_row),
            palette,
            ScrollbarContext::new(state, ScrollbarTarget::Browser),
        );
    }
}

struct TileState {
    selected: bool,
    multi_selected: bool,
    clip_op: Option<ClipOp>,
}

pub(super) fn focused_tile_content_bg(focused_bg: Color) -> Color {
    const DARKEN_WEIGHT: u16 = 32;

    match focused_bg {
        Color::Rgb(red, green, blue) => {
            let remaining = 255 - DARKEN_WEIGHT;
            Color::Rgb(
                (u16::from(red) * remaining / 255) as u8,
                (u16::from(green) * remaining / 255) as u8,
                (u16::from(blue) * remaining / 255) as u8,
            )
        }
        _ => focused_bg,
    }
}

pub(super) fn active_indicator_color(
    clip_op: Option<ClipOp>,
    multi_selected: bool,
    selected: bool,
    palette: Palette,
) -> Option<Color> {
    let color = if clip_op == Some(ClipOp::Yank) {
        Some(palette.yank_bar)
    } else if clip_op == Some(ClipOp::Cut) {
        Some(palette.cut_bar)
    } else if multi_selected {
        Some(palette.selection_bar)
    } else if selected {
        Some(palette.selected_border)
    } else {
        None
    };

    color.filter(|color| *color != Color::Reset)
}

fn render_tile(
    frame: &mut Frame<'_>,
    rect: Rect,
    app: &App,
    entry: &Entry,
    tile_state: TileState,
    palette: Palette,
    spec: GridZoomSpec,
) {
    let TileState {
        selected,
        multi_selected,
        clip_op,
    } = tile_state;
    let appearance = theme::resolve_browser_entry(entry);
    let icon_color = appearance.color;
    let background = palette.surface;
    // The full-height indicator distinguishes focus or a marked/clipboard state,
    // while a marked/clipboard color takes priority when states overlap.
    let indicator_color = active_indicator_color(clip_op, multi_selected, selected, palette);
    let band_fg = palette.text;
    let band_icon = icon_color;
    let band_name_fg = theme::entry_name_color(&appearance, palette);
    let band_bg = theme::focused_entry_reverse_background(
        selected,
        band_name_fg,
        if selected {
            palette.selected_bg
        } else {
            palette.elevated
        },
    );
    let content_bg = if selected {
        focused_tile_content_bg(band_bg)
    } else {
        palette.surface
    };

    frame.render_widget(
        Block::default().style(Style::default().bg(background).fg(palette.text)),
        rect,
    );

    // ── Band (top row: icon + filename) ──────────────────────────────────────
    let band = Rect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: 1,
    };
    frame.render_widget(
        Block::default().style(Style::default().bg(band_bg).fg(band_fg)),
        band,
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                appearance.icon,
                theme::focused_entry_reverse_style(
                    selected,
                    band_bg,
                    Style::default().fg(band_icon).add_modifier(
                        Modifier::BOLD
                            | if spec.emphasize_icon {
                                Modifier::ITALIC
                            } else {
                                Modifier::empty()
                            },
                    ),
                ),
            ),
            Span::raw(" "),
            Span::styled(
                helpers::clamp_label(&entry.name, band.width.saturating_sub(5) as usize),
                theme::focused_entry_reverse_style(
                    selected,
                    band_bg,
                    Style::default().fg(band_name_fg).add_modifier(if selected {
                        theme::focused_entry_style().modifiers()
                    } else {
                        Modifier::empty()
                    }),
                ),
            ),
        ]))
        .style(theme::focused_entry_reverse_style(
            selected,
            band_bg,
            Style::default().bg(band_bg).fg(band_fg),
        )),
        band.inner(Margin {
            horizontal: 1,
            vertical: 0,
        }),
    );

    // ── Content body (below band) ─────────────────────────────────────────────
    let content = Rect {
        x: rect.x,
        y: rect.y.saturating_add(1),
        width: rect.width,
        height: rect.height.saturating_sub(1),
    };
    let content_inner = content.inner(Margin {
        horizontal: spec.padding_x,
        vertical: 0,
    });
    let mut lines = Vec::new();
    if spec.show_kind_hint {
        lines.push(Line::from(Span::styled(
            entry_kind_hint(entry),
            theme::focused_entry_reverse_style(
                selected,
                content_bg,
                Style::default().fg(icon_color),
            ),
        )));
    }
    let metadata_lines = grid_tile_metadata(
        app,
        entry,
        config::ui().metadata.as_slice(),
        (content.height as usize).saturating_sub(lines.len()),
    );
    lines.extend(metadata_lines.into_iter().map(|text| {
        Line::from(Span::styled(
            text,
            theme::focused_entry_reverse_style(
                selected,
                content_bg,
                Style::default().fg(palette.muted),
            ),
        ))
    }));
    if content.height > 0 {
        frame.render_widget(
            Block::default().style(Style::default().bg(content_bg).fg(palette.text)),
            content,
        );
        frame.render_widget(
            Paragraph::new(lines).style(theme::focused_entry_reverse_style(
                selected,
                content_bg,
                Style::default().bg(content_bg).fg(palette.text),
            )),
            content_inner,
        );
    }
    if let Some(indicator_color) = indicator_color {
        frame.render_widget(
            Paragraph::new("▌\n".repeat(rect.height as usize))
                .style(Style::default().fg(indicator_color)),
            Rect {
                x: rect.x,
                y: rect.y,
                width: 1,
                height: rect.height,
            },
        );
    }
}

/// Returns the metadata lines for a grid tile in the configured order, one field
/// per line, stopping once `max_lines` are filled so fields that would not be
/// visible at the current zoom level are never read or formatted. Fields
/// without a value for this entry are skipped and the next one moves up.
pub(super) fn grid_tile_metadata(
    app: &App,
    entry: &Entry,
    metadata: &[MetadataField],
    max_lines: usize,
) -> Vec<String> {
    metadata
        .iter()
        .filter_map(|field| match field {
            MetadataField::Size => entry_detail(app, entry),
            MetadataField::Modified => Some(entry_modified(entry)),
            MetadataField::Permissions => format_ls_permissions(&entry.path),
        })
        .take(max_lines)
        .collect()
}

fn entry_kind_hint(entry: &Entry) -> &'static str {
    if entry.is_broken_symlink() {
        "Broken link"
    } else if entry.is_symlink() {
        "Open link"
    } else if entry.is_dir() {
        "Open folder"
    } else {
        "Open file"
    }
}
