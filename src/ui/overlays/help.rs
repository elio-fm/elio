use crate::app::{App, ScreenRegions, ScrollbarTarget};
use crate::config::{KeyBindings, KeyList};
use crate::{
    theme::Palette,
    ui::{
        helpers,
        scrollbars::{ScrollbarContext, ScrollbarSpec, render_overlay_scrollbar},
    },
};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

const LEFT_SECTION_COUNT: usize = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HelpMode {
    Normal,
    Chooser,
    SaveAs,
}

pub(in crate::ui) fn render_help_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    let mode = if app.save_as_mode() {
        HelpMode::SaveAs
    } else if app.chooser_mode() {
        HelpMode::Chooser
    } else {
        HelpMode::Normal
    };
    let scroll_top = app.overlays.help_scroll;
    let kb = crate::config::key_bindings();
    let keys = HelpKeys::new(kb, mode);

    let navigation_entries = navigation_entries(&keys);
    let tab_entries = tab_entries(&keys);
    let search_tab = KeyEvent::from(KeyCode::Tab);
    let search_scope_key =
        if !kb.matches_cancel_key(search_tab) && !kb.matches_paste_item_key(search_tab) {
            "Tab (in search)"
        } else {
            ""
        };
    let create_mode_key = if kb.matches_cancel_key(search_tab) {
        ""
    } else {
        "Tab (in create)"
    };
    let search_entries = entries([
        keys.action(&kb.search_folders, "search folders"),
        keys.action(&kb.search_files, "search files"),
        e(search_scope_key, "switch files/folders"),
        entry(kb.fuzzy_next_result.to_string(), "next fuzzy result"),
        entry(
            kb.fuzzy_previous_result.to_string(),
            "previous fuzzy result",
        ),
        keys.action(&kb.find_duplicates, "find duplicates"),
        keys.action(&kb.zoxide, "zoxide history"),
    ]);
    let clipboard_entries = clipboard_entries(&keys);
    let files_entries = entries([
        keys.action(&kb.cancel, "cancel / close"),
        keys.action(&kb.create, "create file or folder"),
        keys.action(&kb.create_folder, "create folder"),
        e("/… or …/", "folder in create prompt"),
        e(create_mode_key, "switch files/folders in create"),
        e("Alt/Shift+Enter", "add line in create prompt"),
        keys.action(&kb.trash, "trash (delete if in trash)"),
        keys.action(&kb.delete_permanently, "delete permanently"),
        keys.action(&kb.rename, "rename (bulk if selection)"),
        keys.action(&kb.rename_in_editor, "rename in editor"),
        keys.action_with_suffix(&kb.restore_from_trash, " (in trash)", "restore from trash"),
        keys.action(&kb.extract_archive, "extract archive"),
        keys.action(&kb.create_archive, "create archive"),
        keys.action(&kb.shell, "open shell here"),
        keys.action(&kb.open, "open with default app"),
        keys.action(&kb.open_with, "open with"),
    ]);
    let quit_action = if mode.is_chooser() {
        "cancel chooser"
    } else {
        "quit"
    };
    let quit_without_cd_action = if mode.is_chooser() {
        "cancel chooser"
    } else {
        "quit without cd"
    };
    let view_entries = entries([
        keys.action(&kb.toggle_view, "toggle grid / list"),
        keys.action(&kb.item_details, "item details"),
        e("Ctrl++ / Ctrl+-", "grid zoom in / out"),
        keys.action(&kb.toggle_hidden, "toggle dotfiles"),
        keys.action(&kb.sort, "cycle sort"),
        keys.action(&kb.quit, quit_action),
        keys.action(&kb.quit_without_cd, quit_without_cd_action),
    ]);
    let preview_entries = entries([
        keys.action(&kb.scroll_preview_up, "scroll up"),
        keys.action(&kb.scroll_preview_down, "scroll down"),
        keys.action(&kb.scroll_preview_left, "scroll left"),
        keys.action(&kb.scroll_preview_right, "scroll right"),
        keys.action(&kb.toggle_preview, "toggle preview pane"),
        keys.action(&kb.fullscreen_preview, "fullscreen preview"),
    ]);
    let mouse_entries = vec![
        e("Click", "select item"),
        e("Double-click", double_click_action(mode)),
        e("Wheel", "scroll"),
        e("Shift+Wheel", "scroll sideways"),
    ];
    let sections = vec![
        HelpSection {
            title: "Navigation",
            entries: navigation_entries,
        },
        HelpSection {
            title: "Text Editing",
            entries: entries([
                entry(kb.text_cursor_start.to_string(), "start of line"),
                entry(kb.text_cursor_end.to_string(), "end of line"),
                entry(kb.text_cursor_left.to_string(), "cursor left"),
                entry(kb.text_cursor_right.to_string(), "cursor right"),
            ]),
        },
        HelpSection {
            title: "Mouse",
            entries: mouse_entries,
        },
        HelpSection {
            title: "Preview",
            entries: preview_entries,
        },
        HelpSection {
            title: "View",
            entries: view_entries,
        },
        HelpSection {
            title: "Search",
            entries: search_entries,
        },
        HelpSection {
            title: "Selection & Clipboard",
            entries: clipboard_entries,
        },
        HelpSection {
            title: "File Actions",
            entries: files_entries,
        },
        HelpSection {
            title: "Tabs",
            entries: tab_entries,
        },
    ];
    let mut sections = sections;
    let custom_entries = custom_action_entries(&keys, &crate::config::custom().actions);
    if !custom_entries.is_empty() {
        sections.push(HelpSection {
            title: "Custom Actions",
            entries: custom_entries,
        });
    }

    let normal_width = if area.width >= 92 {
        90
    } else {
        area.width.saturating_sub(4).clamp(44, 90)
    };
    let popup_height = area.height.saturating_sub(2).clamp(9, 37);
    let normal_popup = helpers::centered_rect(area, normal_width, popup_height);
    let normal_inner = helpers::inner_with_padding(normal_popup);
    let wide_layout = wide_help_fits(normal_inner, &sections, palette);
    let compact_scrolls = !wide_layout
        && flowing_help_lines(normal_inner.width, &sections, palette).len()
            > normal_inner.height as usize;
    let popup_width = if compact_scrolls {
        area.width.saturating_sub(4).clamp(44, 100)
    } else {
        normal_width
    };
    let popup = helpers::centered_rect(area, popup_width, popup_height);
    state.help_panel = Some(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Block::new()
            .title(Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    "󰘳",
                    Style::default()
                        .fg(palette.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    mode.title(),
                    Style::default()
                        .fg(palette.accent_text)
                        .add_modifier(Modifier::BOLD),
                ),
            ]))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::default().bg(palette.chrome_alt).fg(palette.text))
            .border_style(Style::default().fg(palette.border)),
        popup,
    );

    let inner = helpers::inner_with_padding(popup);
    if wide_layout {
        render_wide_help(frame, inner, &sections, state, palette);
    } else {
        render_compact_help(frame, inner, &sections, scroll_top, state, palette);
    }
}

fn double_click_action(mode: HelpMode) -> &'static str {
    if matches!(mode, HelpMode::Chooser) {
        "enter folder / choose"
    } else {
        "open item"
    }
}

fn render_wide_help(
    frame: &mut Frame<'_>,
    body: Rect,
    sections: &[HelpSection],
    state: &mut ScreenRegions,
    palette: Palette,
) {
    state.help_scroll_max = 0;
    state.help_rows_visible = body.height as usize;
    let (left, right) = sections.split_at(LEFT_SECTION_COUNT);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(40),
            Constraint::Length(3),
            Constraint::Length(45),
        ])
        .split(body);

    frame.render_widget(
        Paragraph::new(help_column_lines(cols[0].width, left, palette))
            .style(Style::default().bg(palette.chrome_alt).fg(palette.text))
            .wrap(Wrap { trim: false }),
        cols[0],
    );

    let divider_lines: Vec<Line<'static>> =
        vec![
            Line::from(Span::styled(" │ ", Style::default().fg(palette.border)));
            cols[1].height as usize
        ];
    frame.render_widget(
        Paragraph::new(divider_lines).style(Style::default().bg(palette.chrome_alt)),
        cols[1],
    );

    frame.render_widget(
        Paragraph::new(help_column_lines(cols[2].width, right, palette))
            .style(Style::default().bg(palette.chrome_alt).fg(palette.text))
            .wrap(Wrap { trim: false }),
        cols[2],
    );
}

fn wide_help_fits(body: Rect, sections: &[HelpSection], palette: Palette) -> bool {
    if body.width < 88 || sections.len() <= LEFT_SECTION_COUNT {
        return false;
    }

    let (left, right) = sections.split_at(LEFT_SECTION_COUNT);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(40),
            Constraint::Length(3),
            Constraint::Length(45),
        ])
        .split(body);
    let left_lines = help_column_lines(cols[0].width, left, palette).len();
    let right_lines = help_column_lines(cols[2].width, right, palette).len();

    left_lines.max(right_lines) <= body.height as usize
}

fn render_compact_help(
    frame: &mut Frame<'_>,
    body: Rect,
    sections: &[HelpSection],
    scroll_top: usize,
    state: &mut ScreenRegions,
    palette: Palette,
) {
    let visible = body.height as usize;
    let mut content = body;
    let mut lines = flowing_help_lines(content.width, sections, palette);
    let mut total = lines.len();
    let mut scrollbar = None;

    if total > visible.max(1) && body.width >= 6 {
        content.width = body.width.saturating_sub(1);
        scrollbar = Some(Rect {
            x: body.x + content.width,
            y: body.y,
            width: 1,
            height: body.height,
        });
        lines = flowing_help_lines(content.width, sections, palette);
        total = lines.len();
    }

    let max_scroll = total.saturating_sub(visible);
    state.help_scroll_max = max_scroll;
    state.help_rows_visible = visible;
    let scroll_top = scroll_top.min(max_scroll);
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(palette.chrome_alt).fg(palette.text))
            .scroll((scroll_top as u16, 0))
            .wrap(Wrap { trim: false }),
        content,
    );
    if let Some(area) = scrollbar {
        render_overlay_scrollbar(
            frame,
            area,
            ScrollbarSpec::new(total, visible, scroll_top),
            palette,
            ScrollbarContext::new(state, ScrollbarTarget::Help),
        );
    }
}

fn flowing_help_lines(
    width: u16,
    sections: &[HelpSection],
    palette: Palette,
) -> Vec<Line<'static>> {
    if width >= 70 && sections.len() > LEFT_SECTION_COUNT {
        let (left, right) = sections.split_at(LEFT_SECTION_COUNT);
        return two_column_help_lines(width, left, right, palette);
    }
    help_column_lines(width, sections, palette)
}

fn two_column_help_lines(
    width: u16,
    left_sections: &[HelpSection],
    right_sections: &[HelpSection],
    palette: Palette,
) -> Vec<Line<'static>> {
    let gap_width = 3usize;
    let left_width = ((width as usize).saturating_sub(gap_width)) / 2;
    let right_width = (width as usize).saturating_sub(left_width + gap_width);
    let left = help_column_lines(left_width as u16, left_sections, palette);
    let right = help_column_lines(right_width as u16, right_sections, palette);
    let rows = left.len().max(right.len());
    let mut lines = Vec::with_capacity(rows);

    for index in 0..rows {
        let left_line = left.get(index).cloned().unwrap_or_default();
        let right_line = right.get(index).cloned().unwrap_or_default();
        let left_line_width = line_width(&left_line);
        let mut spans = left_line.spans;
        spans.push(Span::raw(
            " ".repeat(left_width.saturating_sub(left_line_width) + gap_width),
        ));
        spans.extend(right_line.spans);
        lines.push(Line::from(spans));
    }

    lines
}

fn line_width(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum()
}

impl HelpMode {
    fn is_chooser(self) -> bool {
        matches!(self, Self::Chooser | Self::SaveAs)
    }

    fn title(self) -> &'static str {
        match self {
            Self::Normal => " Keyboard and mouse controls ",
            Self::Chooser => " Chooser controls ",
            Self::SaveAs => " Save as controls ",
        }
    }
}

struct HelpKeys<'a> {
    kb: &'a KeyBindings,
    mode: HelpMode,
}

impl<'a> HelpKeys<'a> {
    fn new(kb: &'a KeyBindings, mode: HelpMode) -> Self {
        Self { kb, mode }
    }

    fn action(&self, keys: &KeyList, action: &'static str) -> HelpEntry {
        self.entry(self.key(keys), action)
    }

    fn action_with_suffix(
        &self,
        keys: &KeyList,
        suffix: &'static str,
        action: &'static str,
    ) -> HelpEntry {
        let mut key = self.key(keys);
        if !key.is_empty() {
            key.push_str(suffix);
        }
        self.entry(key, action)
    }

    fn pair_action(&self, first: &KeyList, second: &KeyList, action: &'static str) -> HelpEntry {
        self.entry(self.pair(first, second), action)
    }

    fn key(&self, keys: &KeyList) -> String {
        self.effective_keys(keys).to_string()
    }

    fn pair(&self, first: &KeyList, second: &KeyList) -> String {
        format_key_pair(&self.effective_keys(first), &self.effective_keys(second))
    }

    fn effective_keys(&self, keys: &KeyList) -> KeyList {
        if self.mode.is_chooser() {
            keys.without(&self.kb.choose)
        } else {
            keys.clone()
        }
    }

    fn entry(&self, key: String, action: &'static str) -> HelpEntry {
        entry(key, action)
    }
}

fn navigation_entries(keys: &HelpKeys<'_>) -> Vec<HelpEntry> {
    let kb = keys.kb;
    let mut items = vec![
        keys.action(&kb.nav_up, "move up"),
        keys.action(&kb.nav_down, "move down"),
        keys.pair_action(&kb.nav_left, &kb.go_parent, "parent folder"),
        keys.action(&kb.nav_right, "enter folder"),
    ];
    if keys.mode.is_chooser() {
        items.push(e(
            &kb.choose.to_string(),
            if matches!(keys.mode, HelpMode::SaveAs) {
                "save here"
            } else {
                "choose"
            },
        ));
    }
    items.extend([
        keys.action(&kb.open_or_enter, "enter folder / open"),
        keys.action(&kb.go_to, "go-to menu"),
        keys.action(&kb.filter_directory, "filter current dir"),
        keys.action(&kb.jump_first, "first item"),
        keys.action(&kb.jump_last, "last item"),
        keys.pair_action(&kb.page_up, &kb.page_down, "page up / down"),
        keys.pair_action(
            &kb.cycle_places_next,
            &kb.cycle_places_previous,
            "cycle places",
        ),
        keys.pair_action(&kb.history_back, &kb.history_forward, "back / forward"),
    ]);
    entries(items)
}

fn tab_entries(keys: &HelpKeys<'_>) -> Vec<HelpEntry> {
    if keys.mode.is_chooser() {
        return Vec::new();
    }
    let kb = keys.kb;
    entries([
        keys.action(&kb.new_tab, "new tab"),
        keys.action(&kb.close_tab, "close tab"),
        keys.action(&kb.cycle_tabs_next, "next tab"),
        keys.action(&kb.cycle_tabs_previous, "previous tab"),
    ])
    .into_iter()
    .chain(tab_switch_entries(kb))
    .collect()
}

/// One entry per `[custom] actions` entry, with its name (or program).
fn custom_action_entries(
    keys: &HelpKeys<'_>,
    actions: &'static [crate::config::CustomAction],
) -> Vec<HelpEntry> {
    entries(
        actions
            .iter()
            .map(|action| keys.entry(keys.key(&action.keys), action.label.as_str())),
    )
}

fn tab_switch_entries(kb: &KeyBindings) -> Vec<HelpEntry> {
    let values = [
        &kb.switch_tab_1,
        &kb.switch_tab_2,
        &kb.switch_tab_3,
        &kb.switch_tab_4,
        &kb.switch_tab_5,
        &kb.switch_tab_6,
        &kb.switch_tab_7,
        &kb.switch_tab_8,
        &kb.switch_tab_9,
        &kb.switch_tab_10,
    ]
    .map(ToString::to_string);

    if let Some(prefix) = values[0].strip_suffix('1')
        && (1..9).all(|index| values[index] == format!("{prefix}{}", index + 1))
        && values[9] == format!("{prefix}0")
    {
        return vec![entry(format!("{prefix}1–9 / {prefix}0"), "switch to tab")];
    }

    values
        .iter()
        .enumerate()
        .map(|(index, key)| {
            entry(
                if key.is_empty() {
                    "—".to_string()
                } else {
                    key.clone()
                },
                TAB_SWITCH_ACTIONS[index],
            )
        })
        .collect()
}

const TAB_SWITCH_ACTIONS: [&str; 10] = [
    "switch to tab 1",
    "switch to tab 2",
    "switch to tab 3",
    "switch to tab 4",
    "switch to tab 5",
    "switch to tab 6",
    "switch to tab 7",
    "switch to tab 8",
    "switch to tab 9",
    "switch to tab 10",
];

fn clipboard_entries(keys: &HelpKeys<'_>) -> Vec<HelpEntry> {
    let kb = keys.kb;
    let pattern_mode_key = if kb.matches_cancel_key(KeyEvent::from(KeyCode::Tab)) {
        ""
    } else {
        "Tab (in select by pattern)"
    };
    entries([
        keys.action(&kb.toggle_selection, "toggle selection"),
        keys.action(&kb.select_all, "select all"),
        keys.action(&kb.select_pattern, "select by pattern"),
        e(pattern_mode_key, "replace or add to selection"),
        keys.action(&kb.clear_selection, "clear selection"),
        keys.action(&kb.yank, "yank (copy)"),
        keys.action(&kb.cut, "cut"),
        keys.action(&kb.paste, "paste"),
        keys.action(&kb.paste_force, "paste, overwrite existing"),
        keys.action(&kb.copy_to_clipboard, "copy to clipboard"),
        keys.action(&kb.copy_item, "copy item"),
        keys.action(&kb.paste_item, "paste item"),
        keys.action(&kb.symlink_absolute, "symlink absolute"),
        keys.action(&kb.symlink_relative, "symlink relative"),
    ])
}

fn format_key_pair(first: &crate::config::KeyList, second: &crate::config::KeyList) -> String {
    match (first.to_string(), second.to_string()) {
        (first, second) if first.is_empty() => second,
        (first, second) if second.is_empty() => first,
        (first, second) => format!("{first} / {second}"),
    }
}

struct HelpEntry {
    key: String,
    action: &'static str,
}

/// Convenience constructor — accepts anything that converts to a `String` for
/// the key so call sites can pass `&str`, `String`, or `&String` uniformly.
fn e(key: &str, action: &'static str) -> HelpEntry {
    entry(key.to_string(), action)
}

fn entry(key: String, action: &'static str) -> HelpEntry {
    HelpEntry { key, action }
}

fn entries(items: impl IntoIterator<Item = HelpEntry>) -> Vec<HelpEntry> {
    items
        .into_iter()
        .filter(|entry| !entry.key.is_empty())
        .collect()
}

struct HelpSection {
    title: &'static str,
    entries: Vec<HelpEntry>,
}

fn help_column_lines(width: u16, sections: &[HelpSection], palette: Palette) -> Vec<Line<'static>> {
    let content_width = width.max(1) as usize;
    let max_key_width = sections
        .iter()
        .flat_map(|section| section.entries.iter())
        .map(|entry| UnicodeWidthStr::width(entry.key.as_str()))
        .max()
        .unwrap_or(0);
    let gap_width = 2usize;
    let mut key_width = max_key_width.min(17);
    let min_action_width = 14usize.min(content_width.saturating_sub(gap_width + 1));
    if key_width + gap_width + min_action_width > content_width {
        key_width = content_width.saturating_sub(gap_width + min_action_width);
    }
    key_width = key_width
        .max(4)
        .min(content_width.saturating_sub(gap_width + 1));
    let action_width = content_width.saturating_sub(key_width + gap_width).max(1);

    let mut lines = Vec::new();
    let mut has_section = false;
    for section in sections
        .iter()
        .filter(|section| !section.entries.is_empty())
    {
        if has_section {
            lines.push(Line::default());
        }
        has_section = true;
        lines.push(help_section_title(section.title, palette));
        for entry in &section.entries {
            lines.extend(help_entry_lines(entry, key_width, action_width, palette));
        }
    }
    lines
}

fn help_section_title(title: &str, palette: Palette) -> Line<'static> {
    Line::from(vec![Span::styled(
        title.to_string(),
        Style::default()
            .fg(palette.accent)
            .add_modifier(Modifier::BOLD),
    )])
}

fn help_entry_lines(
    entry: &HelpEntry,
    key_width: usize,
    action_width: usize,
    palette: Palette,
) -> Vec<Line<'static>> {
    let mut wrapped_action = wrap_help_action(entry.action, action_width);
    if wrapped_action.is_empty() {
        wrapped_action.push(String::new());
    }

    let key = helpers::clamp_label(&entry.key, key_width);
    let key_padding = " ".repeat(key_width.saturating_sub(UnicodeWidthStr::width(key.as_str())));
    let continuation = " ".repeat(key_width + 2);
    let mut lines = Vec::with_capacity(wrapped_action.len());

    let key_style = Style::default()
        .fg(palette.accent_text)
        .add_modifier(Modifier::BOLD);
    let separator_style = Style::default().fg(palette.muted);
    let key_len = key.chars().count();
    let mut spans: Vec<_> = key
        .chars()
        .enumerate()
        .map(|(i, ch)| {
            let style = if ch == '/' && i > 0 && i + 1 < key_len {
                separator_style
            } else {
                key_style
            };
            Span::styled(ch.to_string(), style)
        })
        .collect();
    spans.extend([
        Span::raw(key_padding),
        Span::raw("  "),
        Span::styled(wrapped_action.remove(0), Style::default().fg(palette.muted)),
    ]);
    lines.push(Line::from(spans));

    for line in wrapped_action {
        lines.push(Line::from(vec![
            Span::raw(continuation.clone()),
            Span::styled(line, Style::default().fg(palette.muted)),
        ]));
    }

    lines
}

fn wrap_help_action(text: &str, width: usize) -> Vec<String> {
    if text.is_empty() || width == 0 {
        return Vec::new();
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;

    for word in text.split_whitespace() {
        let word_width = UnicodeWidthStr::width(word);
        let separator_width = usize::from(!current.is_empty());
        if !current.is_empty() && current_width + separator_width + word_width > width {
            lines.push(current);
            current = word.to_string();
            current_width = word_width;
            continue;
        }

        if !current.is_empty() {
            current.push(' ');
            current_width += 1;
        }
        current.push_str(word);
        current_width += word_width;
    }

    if !current.is_empty() {
        lines.push(current);
    }

    lines
}

#[cfg(test)]
#[path = "tests/help.rs"]
mod tests;
