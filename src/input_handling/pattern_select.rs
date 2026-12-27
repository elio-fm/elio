//! The "select by pattern" prompt: selects every shown item whose name matches
//! a `*` / `?` pattern, either adding to the selection or replacing it.

use super::local_filter::edit_prompt_text;
use super::*;
use crate::file_browser::NamePattern;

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

    /// Whether the prompt is set to replace the selection.
    pub fn pattern_select_replaces(&self) -> Option<bool> {
        self.overlays
            .pattern_select
            .as_ref()
            .map(|prompt| prompt.replace)
    }

    /// The first `limit` shown items that match so far, and how many match in
    /// all. `None` while nothing is typed.
    pub(crate) fn pattern_select_matches(
        &self,
        limit: usize,
    ) -> Option<(Vec<&crate::filesystem::Entry>, usize)> {
        let pattern = NamePattern::new(&self.overlays.pattern_select.as_ref()?.pattern)?;
        let mut shown = Vec::with_capacity(limit);
        let mut total = 0;
        for entry in self.file_browser.matching_entries(&pattern) {
            if shown.len() < limit {
                shown.push(entry);
            }
            total += 1;
        }
        Some((shown, total))
    }

    pub(crate) fn open_pattern_select(&mut self) {
        self.clear_wheel_scroll();
        self.overlays.help = false;
        self.overlays.pattern_select = Some(PatternSelectPrompt {
            replace: crate::config::ui().select_pattern_replace,
            ..PatternSelectPrompt::default()
        });
        self.status.clear();
    }

    pub(crate) fn paste_into_pattern_select(&mut self, text: &str) {
        if let Some(prompt) = &mut self.overlays.pattern_select {
            text_editing::insert_text_at_cursor(&mut prompt.pattern, &mut prompt.cursor, text);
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
        if key.code == KeyCode::Enter {
            self.confirm_pattern_select();
        } else if key.code == KeyCode::Tab && key.modifiers.is_empty() {
            if let Some(prompt) = &mut self.overlays.pattern_select {
                prompt.replace = !prompt.replace;
            }
        } else if let Some(prompt) = &mut self.overlays.pattern_select {
            edit_prompt_text(&mut prompt.pattern, &mut prompt.cursor, key);
        }
    }

    fn confirm_pattern_select(&mut self) {
        let Some(prompt) = self.overlays.pattern_select.take() else {
            return;
        };
        let Some(pattern) = NamePattern::new(&prompt.pattern) else {
            return;
        };
        let result = self.file_browser.select_matching(&pattern, prompt.replace);
        self.status = match result.matched {
            _ if result.blocked => "Cannot select nested paths".to_string(),
            0 => format!("No match for \"{}\"", prompt.pattern.trim()),
            1 => "Selected 1 item".to_string(),
            count => format!("Selected {count} items"),
        };
    }

    /// A click outside the prompt closes it, like the rename prompt.
    pub(crate) fn handle_pattern_select_mouse(&mut self, mouse: MouseEvent) {
        let inside = self
            .input
            .screen_regions
            .rename_panel
            .is_some_and(|panel| panel.contains((mouse.column, mouse.row).into()));
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) && !inside {
            self.overlays.pattern_select = None;
        }
    }
}
