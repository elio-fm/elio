use super::FileOperationsState;
use super::archive_extraction::{ArchivePasswordOverlay, ArchivePasswordPurpose};
use crate::archive::{
    ArchiveEncryption, CreateArchiveFormat, CreateArchiveOptions, normalize_archive_output_name,
};
use crate::filesystem::EntryKind;
use std::path::PathBuf;

pub(crate) struct ArchiveCreateProgress {
    pub(crate) completed: usize,
    pub(crate) total: usize,
    pub(crate) percent: Option<u8>,
}

#[derive(Clone, Debug)]
pub(crate) struct ArchiveCreateRequest {
    pub(crate) token: u64,
    pub(crate) cwd: PathBuf,
    pub(crate) sources: Vec<PathBuf>,
    pub(crate) output_name: String,
    pub(crate) options: CreateArchiveOptions,
}

#[derive(Debug)]
pub(crate) struct ArchiveCreateOverlay {
    pub(crate) picker: ArchivePicker,
    pub(crate) source_scroll: usize,
    pub(crate) input: String,
    pub(crate) cursor_col: usize,
    pub(crate) options: CreateArchiveOptions,
    pub(crate) error: Option<String>,
}

fn archive_create_default_cursor_col(name: &str) -> usize {
    let base = name.strip_suffix(".zip").unwrap_or(name);
    base.chars().count()
}

fn archive_create_effective_format(overlay: &ArchiveCreateOverlay) -> Option<CreateArchiveFormat> {
    normalize_archive_output_name(&overlay.input)
        .map(|(_, format)| format)
        .ok()
}

impl FileOperationsState {
    pub(crate) fn archive_creation_in_progress(&self) -> bool {
        self.archive_create_progress.is_some()
    }

    pub(crate) fn archive_create_overlay_mut(&mut self) -> Option<&mut ArchiveCreateOverlay> {
        self.archive_create.as_mut()
    }

    pub(crate) fn dismiss_archive_create(&mut self) {
        self.archive_create = None;
    }

    pub(crate) fn open_archive_create_prompt(
        &mut self,
        sources: Vec<PathBuf>,
        default_name: String,
    ) {
        let mut picker = ArchivePicker {
            rows: sources
                .into_iter()
                .map(|path| {
                    let directory = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
                    ArchiveRow::new(path, directory, &[])
                })
                .collect(),
            ..Default::default()
        };
        let mut error = None;
        if picker.rows.len() == 1
            && let Err(err) = picker.expand(0)
        {
            error = Some(format!(
                "Could not read {}: {err}",
                picker.rows[0].path.display()
            ));
        }
        // Collapsing a populated root must not disable navigation back into it.
        picker.selectable = picker.rows.len() > 1;
        let options = CreateArchiveOptions::default();
        picker.update_counts(&options.selection);
        self.trash = None;
        self.restore = None;
        self.archive_password = None;
        self.create = None;
        self.rename = None;
        self.bulk_rename = None;
        self.copy = None;
        self.archive_create = Some(ArchiveCreateOverlay {
            picker,
            source_scroll: 0,
            cursor_col: archive_create_default_cursor_col(&default_name),
            input: default_name,
            options,
            error,
        });
    }

    pub(crate) fn confirm_archive_create(
        &mut self,
        cwd: &std::path::Path,
    ) -> Option<ArchiveCreateRequest> {
        let overlay = self.archive_create.as_mut()?;
        let (output_name, format) = match normalize_archive_output_name(&overlay.input) {
            Ok(normalized) => normalized,
            Err(error) => {
                overlay.error = Some(error.to_string());
                return None;
            }
        };
        let sources = overlay
            .picker
            .rows
            .iter()
            .filter(|row| row.branches.is_empty())
            .map(|row| row.path.clone())
            .collect();
        if overlay.options.encryption.is_password_set() && !format.supports_encryption() {
            overlay.error = None;
            return None;
        }
        let plan = match crate::archive::plan_create_archive(
            cwd,
            sources,
            &output_name,
            overlay.options.clone(),
        ) {
            Ok(plan) => plan,
            Err(error) => {
                overlay.error = Some(error.to_string());
                return None;
            }
        };
        let token = self.archive_create_token.wrapping_add(1);
        self.archive_create_token = token;
        self.archive_create_progress = Some(ArchiveCreateProgress {
            completed: 0,
            total: 0,
            percent: None,
        });
        self.archive_create_source_cwd = Some(cwd.to_path_buf());
        self.archive_create_path = Some(plan.output_path);
        Some(ArchiveCreateRequest {
            token,
            cwd: cwd.to_path_buf(),
            sources: plan.sources,
            output_name,
            options: plan.options,
        })
    }

    pub(crate) fn accept_archive_create_submission(&mut self) {
        self.archive_create = None;
    }

    pub(crate) fn reject_archive_create_submission(&mut self) {
        self.archive_create_progress = None;
        self.archive_create_source_cwd = None;
        self.archive_create_path = None;
    }

    pub(crate) fn archive_create_job_is_current(&self, token: u64) -> bool {
        token == self.archive_create_token
    }

    pub(crate) fn update_archive_create_progress(
        &mut self,
        completed: usize,
        total: usize,
        percent: Option<u8>,
    ) {
        if let Some(progress) = &mut self.archive_create_progress {
            progress.completed = completed;
            progress.total = total;
            progress.percent = percent;
        }
    }

    pub(crate) fn finish_archive_create_job(&mut self) -> Option<PathBuf> {
        self.archive_create_progress = None;
        self.archive_create_path = None;
        self.archive_create_source_cwd.take()
    }

    pub(crate) fn cancel_archive_create_job(&mut self) -> Option<u64> {
        self.archive_create_progress.take()?;
        Some(self.archive_create_token)
    }

    #[cfg(test)]
    pub(crate) fn set_archive_create_progress_for_test(&mut self, completed: usize, total: usize) {
        self.archive_create_progress = Some(ArchiveCreateProgress {
            completed,
            total,
            percent: None,
        });
    }

    pub(crate) fn open_archive_create_password_prompt(&mut self) {
        let Some(overlay) = &self.archive_create else {
            return;
        };
        let password_set = overlay.options.encryption.is_password_set();
        let Some(format) = archive_create_effective_format(overlay) else {
            if !password_set {
                self.show_archive_password_format_hint();
            }
            return;
        };
        if !format.supports_encryption() {
            if !password_set {
                self.show_archive_password_format_hint();
            }
            return;
        }
        let input = match &overlay.options.encryption {
            ArchiveEncryption::Password(password) => password.as_str().to_string(),
            ArchiveEncryption::None => String::new(),
        };
        self.archive_password = Some(ArchivePasswordOverlay {
            purpose: ArchivePasswordPurpose::Create,
            cursor_col: input.chars().count(),
            input,
            visible: false,
            error: None,
        });
    }

    fn show_archive_password_format_hint(&mut self) {
        if let Some(overlay) = &mut self.archive_create {
            overlay.error = Some("Use ZIP or 7Z for passwords".to_string());
        }
    }

    pub(crate) fn remove_archive_create_password(&mut self) -> bool {
        if let Some(overlay) = &mut self.archive_create
            && overlay.options.encryption.is_password_set()
        {
            overlay.options.encryption = ArchiveEncryption::None;
            overlay.error = None;
            return true;
        }
        false
    }

    pub fn archive_create_progress(&self) -> Option<(usize, usize)> {
        self.archive_create_progress
            .as_ref()
            .map(|progress| (progress.completed, progress.total))
    }

    pub fn archive_create_percent(&self) -> Option<u8> {
        self.archive_create_progress.as_ref()?.percent
    }

    pub fn archive_create_is_open(&self) -> bool {
        self.archive_create.is_some()
    }

    pub fn archive_create_input(&self) -> &str {
        self.archive_create
            .as_ref()
            .map_or("", |overlay| overlay.input.as_str())
    }

    pub fn archive_create_cursor_col(&self) -> usize {
        self.archive_create
            .as_ref()
            .map_or(0, |overlay| overlay.cursor_col)
    }

    pub fn archive_create_error(&self) -> Option<&str> {
        self.archive_create
            .as_ref()
            .and_then(|overlay| overlay.error.as_deref())
    }

    pub fn archive_create_protection_label(&self) -> &'static str {
        let Some(overlay) = &self.archive_create else {
            return "";
        };
        if overlay.options.encryption.is_password_set() {
            "Password set"
        } else {
            ""
        }
    }

    pub fn archive_create_protection_hint(&self) -> &'static str {
        let Some(overlay) = &self.archive_create else {
            return "";
        };
        match archive_create_effective_format(overlay) {
            Some(format) if format.supports_encryption() => {
                if overlay.options.encryption.is_password_set() {
                    "Alt+P change  Alt+R remove"
                } else {
                    "Alt+P add password"
                }
            }
            Some(_) | None => {
                if overlay.options.encryption.is_password_set() {
                    "Switch format or remove"
                } else {
                    ""
                }
            }
        }
    }

    pub fn archive_create_title(&self) -> String {
        let Some(overlay) = &self.archive_create else {
            return "Create archive".to_string();
        };
        let files = overlay.picker.root_files;
        let dirs = overlay.picker.root_dirs;
        match (files, dirs) {
            (0, 0) => "Create archive".to_string(),
            (1, 0) => "Create archive from 1 file".to_string(),
            (0, 1) => "Create archive from 1 folder".to_string(),
            (f, 0) => format!("Create archive from {f} files"),
            (0, d) => format!("Create archive from {d} folders"),
            (f, d) => format!(
                "Create archive from {f} file{} and {d} folder{}",
                if f == 1 { "" } else { "s" },
                if d == 1 { "" } else { "s" },
            ),
        }
    }

    pub fn archive_create_source_scroll(&self, visible_rows: usize) -> usize {
        self.archive_create
            .as_ref()
            .map_or(0, |overlay| overlay.scroll_top(visible_rows))
    }

    pub(crate) fn archive_create_overlay(&self) -> Option<&ArchiveCreateOverlay> {
        self.archive_create.as_ref()
    }
}

#[derive(Debug, Default)]
pub(crate) struct ArchivePicker {
    pub(crate) selectable: bool,
    pub(crate) focused: bool,
    pub(crate) selected_rows: usize,
    root_files: usize,
    root_dirs: usize,
    pub(crate) rows: Vec<ArchiveRow>,
    pub(crate) cursor: usize,
}

#[derive(Debug)]
pub(crate) struct ArchiveRow {
    pub(crate) path: PathBuf,
    // Each level records whether the branch continues to a later sibling.
    pub(crate) branches: Vec<bool>,
    pub(crate) kind: EntryKind,
    pub(crate) expanded: bool,
}

impl ArchiveRow {
    pub(crate) fn marker_column(&self, width: u16) -> usize {
        3 * self.branches.len().min(width as usize / 6)
    }

    pub(crate) fn label(&self) -> String {
        let mut name = self
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if self.kind == EntryKind::Directory {
            name.push('/');
        }
        name
    }

    fn new(path: PathBuf, directory: bool, branches: &[bool]) -> Self {
        Self {
            path,
            branches: branches.to_vec(),
            kind: if directory {
                EntryKind::Directory
            } else {
                EntryKind::File
            },
            expanded: false,
        }
    }
}

impl ArchivePicker {
    fn update_counts(&mut self, selection: &crate::archive::ArchiveSelection) {
        self.selected_rows = 0;
        self.root_dirs = 0;
        self.root_files = 0;
        for row in &self.rows {
            if !selection.includes(&row.path) {
                continue;
            }
            self.selected_rows += 1;
            if row.branches.is_empty() {
                match row.kind {
                    EntryKind::Directory => self.root_dirs += 1,
                    EntryKind::File => self.root_files += 1,
                }
            }
        }
    }

    fn expand(&mut self, index: usize) -> std::io::Result<()> {
        let row = &mut self.rows[index];
        if row.kind != EntryKind::Directory
            || row.expanded
            || !std::fs::symlink_metadata(&row.path)?.is_dir()
        {
            return Ok(());
        }
        let mut branches = row.branches.clone();
        branches.push(true);
        let mut children = std::fs::read_dir(&row.path)?
            .map(|entry| {
                let entry = entry?;
                Ok(ArchiveRow::new(
                    entry.path(),
                    entry.file_type()?.is_dir(),
                    &branches,
                ))
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        children.sort_by(|a, b| {
            (a.kind != EntryKind::Directory, &a.path)
                .cmp(&(b.kind != EntryKind::Directory, &b.path))
        });
        if let Some(last) = children.last_mut() {
            last.branches[row.branches.len()] = false;
        }
        row.expanded = true;
        let next = index + 1;
        self.rows.splice(next..next, children);
        Ok(())
    }

    fn subtree_end(&self) -> usize {
        let depth = self.rows[self.cursor].branches.len();
        let next = self.cursor + 1;
        next + self.rows[next..]
            .iter()
            .take_while(|row| row.branches.len() > depth)
            .count()
    }

    fn collapse(&mut self) {
        if self.rows[self.cursor].expanded {
            let end = self.subtree_end();
            self.rows[self.cursor].expanded = false;
            self.rows.drain(self.cursor + 1..end);
        }
    }

    fn go_parent(&mut self) {
        let depth = self.rows[self.cursor].branches.len();
        if let Some(parent) = self.rows[..self.cursor]
            .iter()
            .rposition(|r| r.branches.len() < depth)
        {
            self.cursor = parent;
        }
    }
}

impl ArchiveCreateOverlay {
    pub(crate) fn scroll_top(&self, visible: usize) -> usize {
        let top = self
            .source_scroll
            .min(self.picker.rows.len().saturating_sub(visible));
        if !self.picker.focused {
            return top;
        }
        let cursor = self.picker.cursor;
        top.clamp(cursor.saturating_sub(visible.saturating_sub(1)), cursor)
    }

    pub(crate) fn pick_key(&mut self, action: crate::config::Action, visible: usize) {
        self.pick(action, visible);
        if action == crate::config::Action::ToggleSelection {
            let next = self.picker.subtree_end();
            if next < self.picker.rows.len() {
                self.picker.cursor = next;
                self.source_scroll = self.scroll_top(visible);
            }
        }
    }

    pub(crate) fn pick(&mut self, action: crate::config::Action, visible: usize) {
        use crate::config::Action;
        let picker = &mut self.picker;
        let selection = &mut self.options.selection;
        self.error = None;
        let previous_len = picker.rows.len();
        match action {
            Action::NavUp => picker.cursor = picker.cursor.saturating_sub(1),
            Action::NavDown => picker.cursor = (picker.cursor + 1).min(picker.rows.len() - 1),
            Action::JumpFirst => picker.cursor = 0,
            Action::JumpLast => picker.cursor = picker.rows.len() - 1,
            Action::PageUp => picker.cursor = picker.cursor.saturating_sub(visible),
            Action::PageDown => {
                picker.cursor = (picker.cursor + visible).min(picker.rows.len() - 1)
            }
            Action::NavRight | Action::OpenOrEnter => {
                if let Err(error) = picker.expand(picker.cursor) {
                    self.error = Some(error.to_string());
                }
            }
            Action::NavLeft => picker.collapse(),
            Action::GoParent => picker.go_parent(),
            Action::SelectAll => selection.set_all(true),
            Action::ClearSelection => selection.set_all(false),
            Action::ToggleSelection => selection.toggle(&picker.rows[picker.cursor].path),
            _ => return,
        }
        if picker.rows.len() != previous_len
            || matches!(
                action,
                Action::ToggleSelection | Action::ClearSelection | Action::SelectAll
            )
        {
            picker.update_counts(selection);
        }
        self.source_scroll = self.scroll_top(visible);
    }
}

impl FileOperationsState {
    pub(crate) fn archive_picker_overlay(&self) -> Option<&ArchiveCreateOverlay> {
        self.archive_create.as_ref().filter(|o| o.picker.focused)
    }
}
