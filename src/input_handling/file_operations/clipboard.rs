use crate::app::App;
use crate::file_operations::ClipOp;
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::path::{Path, PathBuf};

impl App {
    pub(crate) fn yank(&mut self) {
        self.set_clipboard(ClipOp::Yank);
    }

    pub(crate) fn cut(&mut self) {
        self.set_clipboard(ClipOp::Cut);
    }

    fn set_clipboard(&mut self, op: ClipOp) {
        let paths = self.file_browser.selected_or_focused_paths_sorted();
        // A `$R…` entry copied or moved out of the Recycle Bin keeps its opaque
        // stored name, and a move orphans its `$I…` sidecar; restore is the way
        // out. Only Windows has a Recycle Bin, so this never fires elsewhere.
        if paths
            .iter()
            .any(|path| crate::filesystem::is_in_recycle_bin(path))
        {
            self.status = match op {
                ClipOp::Yank => "Cannot yank from the Recycle Bin — restore instead",
                ClipOp::Cut => "Cannot cut from the Recycle Bin — restore instead",
            }
            .to_string();
            return;
        }
        if self.file_operations.set_clipboard(paths, op) {
            self.file_browser.selected_paths.clear();
            self.status.clear();
        }
    }

    pub(crate) fn paste(&mut self) -> Result<()> {
        self.paste_clipboard(false)
    }

    /// Pastes over entries that already exist.
    pub(crate) fn paste_force(&mut self) -> Result<()> {
        self.paste_clipboard(true)
    }

    fn paste_clipboard(&mut self, overwrite: bool) -> Result<()> {
        if crate::filesystem::is_in_recycle_bin(&self.file_browser.cwd) {
            self.status = "Cannot paste into the Recycle Bin".to_string();
            return Ok(());
        }
        let cwd = &self.file_browser.cwd;
        let preparation = if overwrite {
            self.file_operations.prepare_paste_force(cwd)
        } else {
            self.file_operations.prepare_paste(cwd)
        };
        if let Some(request) = preparation.request {
            self.job_scheduler.submit_paste(request);
        }
        if let Some(status) = preparation.status {
            self.status = status;
        }
        Ok(())
    }

    pub(crate) fn paste_system_file_clipboard(&mut self) -> Result<()> {
        #[cfg(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        {
            self.request_system_clipboard_file_read();
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        )))]
        {
            if let Some(clipboard) = crate::system_clipboard::read_files() {
                self.prepare_system_clipboard_paths(
                    &self.file_browser.cwd.clone(),
                    clipboard.paths,
                    match clipboard.operation {
                        crate::system_clipboard::FileClipboardOperation::Copy => ClipOp::Yank,
                        #[cfg(any(
                            windows,
                            target_os = "linux",
                            target_os = "freebsd",
                            target_os = "openbsd",
                            target_os = "netbsd",
                            target_os = "dragonfly"
                        ))]
                        crate::system_clipboard::FileClipboardOperation::Cut => ClipOp::Cut,
                    },
                )?;
            }
        }
        Ok(())
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    fn request_system_clipboard_file_read(&mut self) {
        let token = self.next_system_clipboard_read_token();
        let request = crate::background_jobs::job_requests::SystemClipboardReadRequest::Files {
            token,
            cwd: self.file_browser.cwd.clone(),
        };
        if self.job_scheduler.submit_system_clipboard_read(request) {
            self.status = "Reading clipboard…".to_string();
        } else {
            self.status = "Clipboard unavailable".to_string();
        }
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    pub(crate) fn apply_system_clipboard_file_read(
        &mut self,
        cwd: PathBuf,
        clipboard: Option<crate::system_clipboard::FileClipboard>,
    ) -> bool {
        let Some(clipboard) = clipboard else {
            self.status.clear();
            return true;
        };
        self.prepare_system_clipboard_paths(
            &cwd,
            clipboard.paths,
            match clipboard.operation {
                crate::system_clipboard::FileClipboardOperation::Copy => ClipOp::Yank,
                crate::system_clipboard::FileClipboardOperation::Cut => ClipOp::Cut,
            },
        )
        .unwrap_or_else(|error| {
            self.report_runtime_error("Clipboard paste failed", &error);
            false
        })
    }

    #[cfg(any(unix, test))]
    pub(crate) fn drop_external_paths(&mut self, paths: Vec<PathBuf>, op: ClipOp) -> Result<bool> {
        self.prepare_drag_and_drop_paths(paths, op)
    }

    #[cfg(any(unix, windows, test))]
    fn prepare_system_clipboard_paths(
        &mut self,
        cwd: &Path,
        paths: Vec<PathBuf>,
        op: ClipOp,
    ) -> Result<bool> {
        if crate::filesystem::is_in_recycle_bin(cwd) {
            self.status = "Cannot paste into the Recycle Bin".to_string();
            return Ok(false);
        }
        let preparation = self
            .file_operations
            .prepare_system_clipboard_paste(cwd, paths, op);
        if let Some(request) = preparation.request {
            self.job_scheduler.submit_paste(request);
        }
        // Progress is rendered by the left status-bar chip. Do not leave a
        // stale right-side message competing with it while the transfer runs.
        self.status = preparation.status.unwrap_or_default();
        Ok(preparation.accepted)
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    pub(crate) fn next_system_clipboard_read_token(&mut self) -> u64 {
        self.input.system_clipboard_read_token =
            self.input.system_clipboard_read_token.wrapping_add(1);
        self.input.system_clipboard_read_token
    }

    #[cfg(any(unix, test))]
    fn prepare_drag_and_drop_paths(&mut self, paths: Vec<PathBuf>, op: ClipOp) -> Result<bool> {
        let preparation =
            self.file_operations
                .prepare_drag_and_drop(&self.file_browser.cwd, paths, op);
        if let Some(request) = preparation.request {
            self.job_scheduler.submit_paste(request);
        }
        // Drag-and-drop uses the same progress chip, not a second running
        // message in the right-side status area.
        self.status = preparation.status.unwrap_or_default();
        Ok(preparation.accepted)
    }

    pub(crate) fn link_yanked(&mut self, relative: bool) -> Result<()> {
        if crate::filesystem::is_in_recycle_bin(&self.file_browser.cwd) {
            self.status = "Cannot link into the Recycle Bin".to_string();
            return Ok(());
        }
        let completion = self
            .file_operations
            .create_symlinks(&self.file_browser.cwd, relative)?;
        if completion.created {
            let _ = self.queue_directory_reload(false);
        }
        self.status = completion.status;
        Ok(())
    }

    pub(crate) fn open_copy_overlay(&mut self) {
        let paths = self.file_browser.selected_or_focused_paths_sorted();
        self.open_copy_overlay_for_paths(paths);
    }

    pub(crate) fn copy_items_to_system_clipboard(&mut self) {
        let paths = self.file_browser.selected_or_focused_paths_sorted();
        self.copy_paths_to_system_clipboard(paths);
    }

    pub(crate) fn copy_paths_to_system_clipboard(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            self.status = "Nothing to copy".to_string();
            return;
        }
        // Same reason yank and cut refuse Recycle Bin items: pasted elsewhere
        // they keep their `$R…` name, and a cut orphans the `$I…` sidecar.
        if paths
            .iter()
            .any(|path| crate::filesystem::is_in_recycle_bin(path))
        {
            self.status = "Cannot copy items from the Recycle Bin — restore instead".to_string();
            return;
        }
        self.status = self.file_operations.copy_items_to_system_clipboard(&paths);
    }

    pub(crate) fn open_copy_overlay_for_paths(&mut self, paths: Vec<PathBuf>) {
        if !self
            .file_operations
            .open_copy_overlay(&self.file_browser.cwd, &paths)
        {
            self.status = "Nothing to copy".to_string();
            return;
        }
        self.overlays.help = false;
        self.status.clear();
    }

    fn confirm_copy_index(&mut self, index: usize) {
        if let Some(status) = self.file_operations.confirm_copy_index(index) {
            self.status = status;
        }
    }

    pub(crate) fn handle_copy_key(&mut self, key: KeyEvent) -> Result<()> {
        if crate::config::key_bindings().matches_cancel_key(key) {
            self.file_operations.dismiss_copy();
            return Ok(());
        }

        match key.code {
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Some(index) = self.copy_row_index_for_shortcut(ch) {
                    self.confirm_copy_index(index);
                }
            }
            _ => {}
        }

        Ok(())
    }

    pub(crate) fn handle_copy_mouse(&mut self, mouse: MouseEvent) -> Result<()> {
        if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
            let inside = self
                .input
                .screen_regions
                .copy_panel
                .is_some_and(|panel| panel.contains((mouse.column, mouse.row).into()));
            if !inside {
                self.file_operations.dismiss_copy();
                return Ok(());
            }

            if let Some(hit) = self
                .input
                .screen_regions
                .copy_hits
                .iter()
                .find(|hit| hit.rect.contains((mouse.column, mouse.row).into()))
                .cloned()
            {
                self.confirm_copy_index(hit.index);
            }
        }

        Ok(())
    }

    fn copy_row_index_for_shortcut(&self, ch: char) -> Option<usize> {
        let needle = ch.to_ascii_lowercase();
        self.file_operations.copy_overlay().and_then(|overlay| {
            overlay
                .rows
                .iter()
                .position(|row| row.shortcut.to_ascii_lowercase() == needle)
        })
    }
}
