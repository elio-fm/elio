use super::helpers;
use crate::app::App;
use crate::config::StatusbarField;
use crate::file_operations::ClipOp;
use crate::filesystem::{format_ls_permissions, format_owner_group};
use crate::theme::Palette;
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

const STATUS_MIN_LEFT_WIDTH: u16 = 24;
const STATUS_RIGHT_PADDING: usize = 2;
const LOCAL_FILTER_INDICATOR_MAX_WIDTH: usize = 24;
const FOOTER_MIN_NAME_WIDTH: usize = 6;
const FOOTER_MIN_GIT_BRANCH_WIDTH: usize = 3;

pub(super) fn render_status_bar(frame: &mut Frame<'_>, area: Rect, app: &App, palette: Palette) {
    helpers::fill_area(frame, area, palette.chrome, palette.text);
    let status_message = app.status_with_custom_runs();
    let status_message = status_message.as_ref();
    let status_width = status_section_width(area.width, status_message);
    let sections = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(STATUS_MIN_LEFT_WIDTH),
            Constraint::Length(status_width),
        ])
        .split(area);

    let right_text = helpers::clamp_label(status_message, sections[1].width as usize);
    if app.local_filter_is_editing() {
        render_local_filter_status(frame, sections[0], app, palette);
        frame.render_widget(
            Paragraph::new(right_text)
                .alignment(Alignment::Right)
                .style(Style::default().bg(palette.chrome).fg(palette.muted)),
            sections[1],
        );
        return;
    }

    let clip = app.file_operations.clipboard_info();
    let sel_count = app.selection_count();
    let paste_prog = app.file_operations.paste_progress();
    let archive_create_prog = app.file_operations.archive_create_progress();
    let archive_prog = app.file_operations.archive_extract_progress();
    let queued_pastes = app.file_operations.queued_paste_count();
    let trash_prog = app.file_operations.trash_progress();
    let restore_prog = app.file_operations.restore_progress();

    // Build the left line: optional progress chips (trash takes priority,
    // then restore, then paste; all take over the clipboard slot), optional
    // selection chip, then the path/position summary.
    let left_line = {
        let mut spans: Vec<Span<'_>> = Vec::new();
        let mut chips_width: u16 = 0;

        if let Some((completed, total, permanent)) = trash_prog {
            let label = if permanent {
                format!(" Deleting {completed}/{total} ")
            } else {
                // Batched trash has no per-item progress; show an
                // indeterminate indicator rather than a misleading 0/N.
                let noun = if total == 1 { "item" } else { "items" };
                format!(" Trashing {total} {noun}… ")
            };
            chips_width += label.len() as u16 + 2;
            spans.push(Span::styled(
                label,
                Style::default()
                    .bg(palette.trash_bar)
                    .fg(palette.chip_text)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        } else if let Some((completed, total)) = restore_prog {
            let noun = if total == 1 { "item" } else { "items" };
            let label = format!(" Restoring {completed}/{total} {noun} ");
            chips_width += label.len() as u16 + 2;
            spans.push(Span::styled(
                label,
                Style::default()
                    .bg(palette.restore_bar)
                    .fg(palette.chip_text)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        } else if let Some((completed, total, op)) = paste_prog {
            let verb = match op {
                ClipOp::Yank => "Copying",
                ClipOp::Cut => "Moving",
            };
            let color = match op {
                ClipOp::Yank => palette.yank_bar,
                ClipOp::Cut => palette.cut_bar,
            };
            let percent = percent_suffix(app.file_operations.paste_percent());
            let label = if queued_pastes == 0 {
                format!(" {verb} {completed}/{total}{percent} ")
            } else {
                format!(" {verb} {completed}/{total}{percent} (+{queued_pastes} queued) ")
            };
            chips_width += label.len() as u16 + 2;
            spans.push(Span::styled(
                label,
                Style::default()
                    .bg(color)
                    .fg(palette.chip_text)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        } else if let Some((completed, total)) = archive_create_prog {
            let label = if total == 0 {
                " Creating archive… ".to_string()
            } else {
                let percent = percent_suffix(app.file_operations.archive_create_percent());
                format!(" Creating archive {completed}/{total}{percent} ")
            };
            chips_width += label.len() as u16 + 2;
            spans.push(Span::styled(
                label,
                Style::default()
                    .bg(palette.progress_bar)
                    .fg(palette.chip_text)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        } else if let Some((completed, total)) = archive_prog {
            let percent = percent_suffix(app.file_operations.archive_extract_percent());
            let label = match total {
                Some(total) => format!(" Extracting {completed}/{total}{percent} "),
                None => " Extracting… ".to_string(),
            };
            chips_width += label.len() as u16 + 2;
            spans.push(Span::styled(
                label,
                Style::default()
                    .bg(palette.progress_bar)
                    .fg(palette.chip_text)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        } else if let Some((clip_count, clip_op)) = clip {
            let (label, color) = match clip_op {
                ClipOp::Yank => (format!(" {clip_count} yanked "), palette.yank_bar),
                ClipOp::Cut => (format!(" {clip_count} cut "), palette.cut_bar),
            };
            chips_width += label.len() as u16 + 2;
            spans.push(Span::styled(
                label,
                Style::default()
                    .bg(color)
                    .fg(palette.chip_text)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        }

        for (chip, count) in app.custom_runs.chips() {
            let label = crate::app::custom_actions::chip_label(chip, count);
            let width = helpers::display_width(&label) as u16 + 2;
            if chips_width + width > sections[0].width {
                break;
            }
            chips_width += width;
            spans.push(Span::styled(
                label,
                custom_chip_style(chip, palette).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        }

        if app.local_filter_has_query() {
            let label = local_filter_indicator(app.local_filter_query());
            chips_width += helpers::display_width(&label) as u16 + 2;
            spans.push(Span::styled(
                label,
                Style::default()
                    .fg(palette.muted)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        }

        if sel_count > 0 {
            let chip = format!(" {sel_count} selected ");
            chips_width += chip.len() as u16 + 2;
            spans.push(Span::styled(
                chip,
                Style::default()
                    .bg(palette.selection_bar)
                    .fg(palette.chip_text)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        }

        let statusbar_fields = crate::config::ui().statusbar_metadata;
        let summary = footer_summary(app, statusbar_fields.as_slice());
        let calculating_label = " Calculating folder sizes… ";
        let calculating_width = helpers::display_width(calculating_label) as u16 + 2;
        // Background sizing must not replace operation, clipboard, or selection
        // chips, or squeeze the useful summary out of the footer.
        let summary_reserve = summary_min_width(&summary);
        if app.file_browser.sort_mode == crate::filesystem::SortMode::Size
            && app.file_browser.folder_sizes.pending > 0
            && trash_prog.is_none()
            && restore_prog.is_none()
            && paste_prog.is_none()
            && archive_create_prog.is_none()
            && archive_prog.is_none()
            && sections[0].width.saturating_sub(chips_width) as usize
                >= calculating_width as usize + summary_reserve
        {
            chips_width += calculating_width;
            spans.push(Span::styled(
                calculating_label,
                Style::default()
                    .bg(palette.progress_bar)
                    .fg(palette.chip_text)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
        }

        let available_after_chips = sections[0].width.saturating_sub(chips_width) as usize;
        for (index, (field, text)) in compact_summary_parts(&summary, available_after_chips)
            .into_iter()
            .enumerate()
        {
            if index > 0 {
                spans.push(Span::raw("  "));
            }
            let color = if field == StatusbarField::Git {
                palette.muted
            } else {
                palette.text
            };
            spans.push(Span::styled(
                text,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ));
        }

        Line::from(spans)
    };
    frame.render_widget(
        Paragraph::new(left_line).style(Style::default().bg(palette.chrome)),
        sections[0],
    );
    frame.render_widget(
        Paragraph::new(right_text)
            .alignment(Alignment::Right)
            .style(Style::default().bg(palette.chrome).fg(palette.muted)),
        sections[1],
    );
}

/// The byte-level part of a progress chip.
fn percent_suffix(percent: Option<u8>) -> String {
    percent.map_or_else(String::new, |percent| format!(" - {percent}%"))
}

/// One field of the footer summary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::ui) struct SummaryPart {
    pub(in crate::ui) field: StatusbarField,
    /// The field's text; for `git`, the branch name.
    pub(in crate::ui) text: String,
    /// Whether the Git worktree has uncommitted changes (`git` only).
    pub(in crate::ui) git_dirty: bool,
}

impl SummaryPart {
    pub(in crate::ui) fn new(field: StatusbarField, text: impl Into<String>) -> Self {
        Self {
            field,
            text: text.into(),
            git_dirty: false,
        }
    }

    pub(in crate::ui) fn git(branch: impl Into<String>, dirty: bool) -> Self {
        Self {
            field: StatusbarField::Git,
            text: branch.into(),
            git_dirty: dirty,
        }
    }

    fn full_text(&self) -> String {
        match self.field {
            StatusbarField::Git => {
                git_label_for_width(&self.text, self.git_dirty, usize::MAX).unwrap_or_default()
            }
            _ => self.text.clone(),
        }
    }

    fn full_width(&self) -> usize {
        helpers::display_width(&self.full_text())
    }

    /// The narrowest this field can be drawn: the name and the Git branch can
    /// be shortened, other fields are shown whole or not at all.
    fn min_width(&self) -> usize {
        let full = self.full_width();
        match self.field {
            StatusbarField::Name => full.min(FOOTER_MIN_NAME_WIDTH),
            StatusbarField::Git => {
                let fixed = full - helpers::display_width(&self.text);
                full.min(fixed + FOOTER_MIN_GIT_BRANCH_WIDTH)
            }
            _ => full,
        }
    }

    fn shrinks(&self) -> bool {
        matches!(self.field, StatusbarField::Name | StatusbarField::Git)
    }

    /// The text fitted into `width`, or `None` when it cannot fit.
    fn render(&self, width: usize) -> Option<String> {
        if width >= self.full_width() {
            return Some(self.full_text());
        }
        match self.field {
            StatusbarField::Git => git_label_for_width(&self.text, self.git_dirty, width),
            _ => Some(helpers::truncate_middle(&self.text, width)),
        }
    }
}

const SUMMARY_SEPARATOR_WIDTH: usize = 2;

/// Builds the footer summary from `[ui] statusbar_metadata`, in the configured
/// order. Entry fields (permissions, owner, size, modified) are only available
/// for a focused entry outside the duplicate finder; elsewhere only position,
/// name and git are shown. Fields without a value are skipped.
pub(in crate::ui) fn footer_summary(app: &App, fields: &[StatusbarField]) -> Vec<SummaryPart> {
    let stock = app.selection_summary();
    let (position, name) = stock
        .split_once("  ")
        .map_or((stock.as_str(), ""), |(position, name)| (position, name));
    let entry = app
        .selected_entry()
        .filter(|_| app.duplicate_finder.session.is_none());

    fields
        .iter()
        .filter_map(|&field| {
            let text = match field {
                StatusbarField::Position => Some(position.to_string()),
                StatusbarField::Name => Some(name.to_string()),
                StatusbarField::Permissions => entry.and_then(|e| format_ls_permissions(&e.path)),
                StatusbarField::Owner => entry.and_then(|e| format_owner_group(&e.path)),
                StatusbarField::Size => {
                    entry.and_then(|e| super::file_browser_pane::entry_detail(app, e))
                }
                StatusbarField::Modified => entry.map(super::file_browser_pane::entry_modified),
                StatusbarField::Git => {
                    return app
                        .git_branch()
                        .filter(|branch| !branch.is_empty())
                        .map(|branch| SummaryPart::git(branch, app.git_dirty()));
                }
            }?;
            (!text.is_empty()).then(|| SummaryPart::new(field, text))
        })
        .collect()
}

fn min_summary_width(parts: &[SummaryPart]) -> usize {
    parts.iter().map(SummaryPart::min_width).sum::<usize>()
        + SUMMARY_SEPARATOR_WIDTH * parts.len().saturating_sub(1)
}

/// The width the summary needs to stay useful: its first field, plus a
/// shortened name when the name comes right after it.
fn summary_min_width(parts: &[SummaryPart]) -> usize {
    match parts {
        [] => 0,
        [_, second, ..] if second.field == StatusbarField::Name => min_summary_width(&parts[..2]),
        [first, ..] => first.min_width(),
    }
}

/// Fits the summary into `width` and returns the fields to draw, in order.
///
/// Fields are dropped from the end until the rest fits with the name and the
/// Git branch at their shortest, so the configured order is also the priority.
/// The width left over then goes to the name first and the branch second, so
/// both are shortened in the middle only as much as needed.
pub(in crate::ui) fn compact_summary_parts(
    parts: &[SummaryPart],
    width: usize,
) -> Vec<(StatusbarField, String)> {
    let mut kept = parts;
    while kept.len() > 1 && min_summary_width(kept) > width {
        kept = &kept[..kept.len() - 1];
    }

    let fixed_width = kept
        .iter()
        .filter(|part| !part.shrinks())
        .map(SummaryPart::full_width)
        .sum::<usize>()
        + SUMMARY_SEPARATOR_WIDTH * kept.len().saturating_sub(1);
    let mut budget = width.saturating_sub(fixed_width);
    let find = |field| kept.iter().find(|part| part.field == field);
    let git_reserve = find(StatusbarField::Git).map_or(0, SummaryPart::min_width);
    let name_width = find(StatusbarField::Name).map(|name| {
        let granted = name.full_width().min(budget.saturating_sub(git_reserve));
        budget -= granted;
        granted
    });
    let git_width = budget;

    kept.iter()
        .filter_map(|part| {
            let text = match part.field {
                StatusbarField::Name => part.render(name_width.unwrap_or(0)),
                StatusbarField::Git => part.render(git_width),
                _ if kept.len() == 1 => part.render(width),
                _ => Some(part.full_text()),
            }?;
            Some((part.field, text))
        })
        .collect()
}

/// Colors of a `[custom] actions` chip: its own colors, else the theme's
/// progress colors. With only a background color, the text is black or white,
/// whichever reads better on it.
pub(in crate::ui) fn custom_chip_style(
    chip: &crate::config::CustomChip,
    palette: Palette,
) -> Style {
    let rgb = |color: crate::config::ChipColor| Color::Rgb(color.red, color.green, color.blue);
    let background = chip.color.map_or(palette.progress_bar, rgb);
    let text = match (chip.text_color, chip.color) {
        (Some(text), _) => rgb(text),
        (None, Some(background)) if background.prefers_dark_text() => Color::Black,
        (None, Some(_)) => Color::White,
        (None, None) => palette.chip_text,
    };
    Style::default().bg(background).fg(text)
}

fn render_local_filter_status(frame: &mut Frame<'_>, area: Rect, app: &App, palette: Palette) {
    if area.width == 0 {
        return;
    }

    let query = app.local_filter_query();
    let text = format!("/{query}");
    let (rendered, cursor_offset) = helpers::input_window(
        &text,
        app.local_filter_cursor().saturating_add(1),
        area.width,
    );
    frame.render_widget(
        Paragraph::new(rendered).style(Style::default().bg(palette.chrome).fg(palette.text)),
        area,
    );

    let cursor_x = area
        .x
        .saturating_add(cursor_offset)
        .min(area.x + area.width.saturating_sub(1));
    frame.set_cursor_position((cursor_x, area.y));
}

fn local_filter_indicator(query: &str) -> String {
    format!(
        "/{}",
        helpers::truncate_middle(query, LOCAL_FILTER_INDICATOR_MAX_WIDTH.saturating_sub(1))
    )
}

pub(in crate::ui) fn status_section_width(total_width: u16, status_message: &str) -> u16 {
    let max_right_width = total_width.saturating_sub(STATUS_MIN_LEFT_WIDTH).max(1);
    if status_message.is_empty() {
        return 1;
    }

    let desired = helpers::display_width(status_message).saturating_add(STATUS_RIGHT_PADDING);
    desired.min(max_right_width as usize).max(1) as u16
}

/// The stock `position  name` summary, compacted like the configurable one.
#[cfg(test)]
pub(in crate::ui) fn compact_footer_summary(summary: &str, width: usize) -> String {
    let parts = match summary.split_once("  ") {
        Some((position, name)) => vec![
            SummaryPart::new(StatusbarField::Position, position),
            SummaryPart::new(StatusbarField::Name, name),
        ],
        None => vec![SummaryPart::new(StatusbarField::Position, summary)],
    };
    compact_summary_parts(&parts, width)
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join("  ")
}

pub(in crate::ui) fn git_label_for_width(
    branch: &str,
    dirty: bool,
    width: usize,
) -> Option<String> {
    let dirty_suffix = if dirty { " *" } else { "" };
    let fixed_width = helpers::display_width(" ") + helpers::display_width(dirty_suffix);
    let branch_width = width.saturating_sub(fixed_width);
    if branch_width < FOOTER_MIN_GIT_BRANCH_WIDTH {
        return None;
    }

    Some(format!(
        " {}{dirty_suffix}",
        helpers::truncate_middle(branch, branch_width)
    ))
}
