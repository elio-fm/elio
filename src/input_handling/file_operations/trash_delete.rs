use crate::app::App;
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};

impl App {
    pub(crate) fn open_trash_prompt(&mut self) {
        let targets = self.selected_trash_targets();
        if targets.is_empty() {
            return;
        }
        match crate::file_operations::trash_target_scope(
            &targets,
            &self.file_browser.cwd,
            self.file_browser.in_trash,
        ) {
            crate::file_operations::TrashTargetScope::Normal => {
                self.open_trash_prompt_for_targets(targets, false, true)
            }
            crate::file_operations::TrashTargetScope::Trash => {
                self.open_trash_prompt_for_targets(targets, true, true)
            }
            crate::file_operations::TrashTargetScope::Mixed => {
                self.status = "Selection mixes trash and normal files".to_string();
            }
        }
    }

    pub(crate) fn open_delete_permanently_prompt(&mut self) {
        let targets = self.selected_trash_targets();
        if !targets.is_empty() {
            self.open_trash_prompt_for_targets(targets, true, true);
        }
    }

    pub(crate) fn open_trash_prompt_for_explicit_targets(
        &mut self,
        targets: Vec<crate::file_operations::TrashTarget>,
        permanent: bool,
    ) {
        self.open_trash_prompt_for_targets(targets, permanent, false);
    }

    fn open_trash_prompt_for_targets(
        &mut self,
        targets: Vec<crate::file_operations::TrashTarget>,
        permanent: bool,
        close_duplicates: bool,
    ) {
        self.overlays.help = false;
        self.fuzzy_finder.search = None;
        if close_duplicates {
            self.duplicate_finder.session = None;
        }
        self.file_operations.open_trash_prompt(targets, permanent);
    }

    pub(crate) fn confirm_trash(&mut self) -> Result<()> {
        let mut overlay = match self.file_operations.take_trash_confirmation() {
            crate::file_operations::TrashConfirmation::None => return Ok(()),
            crate::file_operations::TrashConfirmation::InProgress { permanent } => {
                self.status = if permanent {
                    "Delete in progress — press Esc to cancel".to_string()
                } else {
                    "Trash in progress".to_string()
                };
                return Ok(());
            }
            crate::file_operations::TrashConfirmation::Targets(overlay) => overlay,
        };
        let mut targets = Vec::with_capacity(overlay.targets.len());
        for target in &mut overlay.targets {
            match std::fs::symlink_metadata(&target.path) {
                Ok(metadata) => {
                    target.is_dir = metadata.file_type().is_dir();
                    targets.push((target.path.clone(), None, target.is_dir));
                }
                Err(error) => {
                    self.status =
                        format!("Could not check {} before deletion: {error}", target.name);
                    self.file_operations.restore_trash_overlay(overlay);
                    return Ok(());
                }
            }
        }
        self.begin_coordinated(
            if overlay.permanent {
                crate::coordination::protocol::OperationKind::PermanentDelete
            } else {
                crate::coordination::protocol::OperationKind::Trash
            },
            targets,
            crate::app::PendingMutation::Trash(overlay),
        )
    }

    pub(crate) fn handle_trash_key(&mut self, key: KeyEvent) -> Result<()> {
        if crate::config::key_bindings().matches_cancel_key(key) {
            self.file_operations.dismiss_trash();
            return Ok(());
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(t) = self.file_operations.trash_overlay_mut() {
                    t.scroll = t.scroll.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(t) = self.file_operations.trash_overlay_mut() {
                    let visible = t.targets.len().min(8);
                    let max_scroll = t.targets.len().saturating_sub(visible);
                    t.scroll = (t.scroll + 1).min(max_scroll);
                }
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if let Some(t) = self.file_operations.trash_overlay_mut() {
                    t.confirmed = true;
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(t) = self.file_operations.trash_overlay_mut() {
                    t.confirmed = false;
                }
            }
            KeyCode::Tab => {
                if let Some(t) = self.file_operations.trash_overlay_mut() {
                    t.confirmed = !t.confirmed;
                }
            }
            KeyCode::Enter => {
                if self.file_operations.trash_confirmed() {
                    self.confirm_trash()?;
                } else {
                    self.file_operations.dismiss_trash();
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn handle_trash_mouse(&mut self, mouse: MouseEvent) -> Result<()> {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let inside = self
                    .input
                    .screen_regions
                    .trash_panel
                    .is_some_and(|panel| panel.contains((mouse.column, mouse.row).into()));
                if !inside {
                    self.file_operations.dismiss_trash();
                    return Ok(());
                }
                if self
                    .input
                    .screen_regions
                    .trash_confirm_btn
                    .is_some_and(|rect| rect.contains((mouse.column, mouse.row).into()))
                {
                    self.confirm_trash()?;
                } else if self
                    .input
                    .screen_regions
                    .trash_cancel_btn
                    .is_some_and(|rect| rect.contains((mouse.column, mouse.row).into()))
                {
                    self.file_operations.dismiss_trash();
                }
            }
            MouseEventKind::ScrollUp => {
                if let Some(t) = self.file_operations.trash_overlay_mut() {
                    t.scroll = t.scroll.saturating_sub(1);
                }
            }
            MouseEventKind::ScrollDown => {
                if let Some(t) = self.file_operations.trash_overlay_mut() {
                    let visible = t.targets.len().min(8);
                    let max_scroll = t.targets.len().saturating_sub(visible);
                    t.scroll = (t.scroll + 1).min(max_scroll);
                }
            }
            _ => {}
        }
        Ok(())
    }
}
