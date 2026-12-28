//! The "select by pattern" prompt: adds every shown item whose name matches a
//! `*` / `?` pattern to the selection, and lists the matches while typing.

use super::local_filter::edit_prompt_text;
use super::*;
use crate::file_browser::NamePattern;

/// Rows of the match list below the input. The list keeps this height while
/// typing, so the prompt does not jump around.
pub(crate) const PATTERN_SELECT_LIST_ROWS: usize = 8;

/// The rows of the match list that are shown, with the scroll position they
/// start at.
pub(crate) struct PatternSelectView<'a> {
    pub(crate) entries: Vec<&'a crate::filesystem::Entry>,
    pub(crate) total: usize,
    pub(crate) scroll: usize,
}

impl App {
    pub fn pattern_select_is_open(&self) -> bool {
        self.overlays.pattern_select.is_some()
    }

    /// The typed pattern and the cursor position in it, in characters.
    pub fn pattern_select_input(&self) -> Option<(&str, usize)> {
        self.overlays
            .pattern_select
            .as_ref()
            .map(|prompt| (prompt.pattern.as_str(), prompt.cursor))
    }

    /// How many shown items match so far. `None` while nothing is typed.
    pub fn pattern_select_match_count(&self) -> Option<usize> {
        let pattern = NamePattern::new(&self.overlays.pattern_select.as_ref()?.pattern)?;
        Some(self.file_browser.matching_entries(&pattern).count())
    }

    /// The matches shown in a list of `visible_rows` rows, found in one pass
    /// over the items. Only the shown rows are kept. `None` while nothing is
    /// typed.
    pub(crate) fn pattern_select_view(&self, visible_rows: usize) -> Option<PatternSelectView<'_>> {
        let prompt = self.overlays.pattern_select.as_ref()?;
        let pattern = NamePattern::new(&prompt.pattern)?;
        let wanted = prompt.scroll;
        // The rows from `wanted` on, and the last rows seen, in case `wanted`
        // turns out to be past the last full page.
        let mut from_wanted = Vec::with_capacity(visible_rows);
        let mut last = std::collections::VecDeque::with_capacity(visible_rows);
        let mut total = 0;
        for entry in self.file_browser.matching_entries(&pattern) {
            if total >= wanted && from_wanted.len() < visible_rows {
                from_wanted.push(entry);
            }
            if visible_rows > 0 {
                if last.len() == visible_rows {
                    last.pop_front();
                }
                last.push_back(entry);
            }
            total += 1;
        }
        let scroll = wanted.min(total.saturating_sub(visible_rows));
        let entries = if scroll == wanted {
            from_wanted
        } else {
            last.into()
        };
        Some(PatternSelectView {
            entries,
            total,
            scroll,
        })
    }

    /// The height of the match list as last drawn, which is less than
    /// `PATTERN_SELECT_LIST_ROWS` in a short terminal.
    fn pattern_select_visible_rows(&self) -> usize {
        self.input
            .screen_regions
            .pattern_select_list_area
            .map_or(PATTERN_SELECT_LIST_ROWS, |area| usize::from(area.height))
    }

    /// Scrolls the match list by `delta` rows.
    pub(crate) fn scroll_pattern_select_by(&mut self, delta: isize) {
        let visible = self.pattern_select_visible_rows();
        let max_scroll = self
            .pattern_select_match_count()
            .unwrap_or(0)
            .saturating_sub(visible);
        if let Some(prompt) = &mut self.overlays.pattern_select {
            prompt.scroll = prompt
                .scroll
                .min(max_scroll)
                .saturating_add_signed(delta)
                .min(max_scroll);
        }
    }

    /// Scrolls the match list by one page of its visible height.
    fn page_pattern_select(&mut self, direction: isize) {
        let page = self.pattern_select_visible_rows().max(1) as isize;
        self.scroll_pattern_select_by(direction * page);
    }

    pub(crate) fn set_pattern_select_scroll(&mut self, scroll: usize) {
        if let Some(prompt) = &mut self.overlays.pattern_select {
            prompt.scroll = scroll;
        }
    }

    pub(crate) fn open_pattern_select(&mut self) {
        self.clear_wheel_scroll();
        self.overlays.help = false;
        self.overlays.pattern_select = Some(PatternSelectPrompt::default());
        self.status.clear();
    }

    pub(crate) fn paste_into_pattern_select(&mut self, text: &str) {
        if let Some(prompt) = &mut self.overlays.pattern_select {
            text_editing::insert_text_at_cursor(&mut prompt.pattern, &mut prompt.cursor, text);
            prompt.scroll = 0;
        }
    }

    pub(crate) fn handle_pattern_select_key(&mut self, key: KeyEvent) {
        if crate::config::key_bindings().matches_cancel_key(key) {
            self.overlays.pattern_select = None;
            return;
        }
        let Some(key) =
            crate::config::key_bindings().prompt_key(key, crate::config::KeyContext::TextInput)
        else {
            return;
        };
        match key.code {
            KeyCode::Enter => self.confirm_pattern_select(),
            KeyCode::Up => self.scroll_pattern_select_by(-1),
            KeyCode::Down => self.scroll_pattern_select_by(1),
            KeyCode::PageUp => self.page_pattern_select(-1),
            KeyCode::PageDown => self.page_pattern_select(1),
            _ => {
                if let Some(prompt) = &mut self.overlays.pattern_select {
                    let before = prompt.pattern.len();
                    edit_prompt_text(&mut prompt.pattern, &mut prompt.cursor, key);
                    if prompt.pattern.len() != before {
                        // A new pattern shows its matches from the top.
                        prompt.scroll = 0;
                    }
                }
            }
        }
    }

    fn confirm_pattern_select(&mut self) {
        let Some(prompt) = self.overlays.pattern_select.take() else {
            return;
        };
        let Some(pattern) = NamePattern::new(&prompt.pattern) else {
            return;
        };
        let result = self.file_browser.select_matching(&pattern);
        self.status = match result.matched {
            _ if result.blocked => "Cannot select nested paths".to_string(),
            0 => format!("No match for \"{}\"", prompt.pattern.trim()),
            1 => "Selected 1 item".to_string(),
            count => format!("Selected {count} items"),
        };
    }

    /// A click outside the prompt closes it, like the rename prompt. The
    /// wheel scrolls the match list.
    pub(crate) fn handle_pattern_select_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let inside = self
                    .input
                    .screen_regions
                    .rename_panel
                    .is_some_and(|panel| panel.contains((mouse.column, mouse.row).into()));
                if !inside {
                    self.overlays.pattern_select = None;
                }
            }
            MouseEventKind::ScrollUp => self.scroll_pattern_select_by(-1),
            MouseEventKind::ScrollDown => self.scroll_pattern_select_by(1),
            _ => {}
        }
    }
}
