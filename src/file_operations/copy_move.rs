use super::FileOperationsState;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClipOp {
    Yank,
    Cut,
}

#[derive(Clone, Debug)]
pub(crate) struct Clipboard {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) op: ClipOp,
}

#[derive(Clone, Debug)]
pub(crate) struct PasteProgress {
    pub(crate) completed: usize,
    pub(crate) total: usize,
    pub(crate) percent: Option<u8>,
    pub(crate) op: ClipOp,
    pub(crate) origin: PasteOrigin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PasteOrigin {
    Clipboard,
    SystemClipboard,
    #[cfg(any(unix, test))]
    Drop,
}

impl PasteOrigin {
    pub(crate) fn reselects_destination(self) -> bool {
        match self {
            Self::Clipboard => false,
            Self::SystemClipboard => true,
            #[cfg(any(unix, test))]
            Self::Drop => true,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct QueuedPaste {
    pub(crate) dest_dir: PathBuf,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) op: ClipOp,
    pub(crate) origin: PasteOrigin,
    /// Replace entries that already exist.
    pub(crate) overwrite: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PasteRequest {
    pub(crate) token: u64,
    pub(crate) dest_dir: PathBuf,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) op: ClipOp,
    pub(crate) origin: PasteOrigin,
    /// Replace entries that already exist.
    pub(crate) overwrite: bool,
}

pub(crate) struct PastePreparation {
    pub(crate) request: Option<PasteRequest>,
    pub(crate) status: Option<String>,
}

/// Result of preparing a paste sourced from the operating system clipboard.
pub(crate) struct SystemClipboardPastePreparation {
    pub(crate) accepted: bool,
    pub(crate) request: Option<PasteRequest>,
    pub(crate) status: Option<String>,
}

/// Result of preparing a pointer drag-and-drop transfer.
#[cfg(any(unix, test))]
pub(crate) struct DragDropPreparation {
    pub(crate) accepted: bool,
    pub(crate) request: Option<PasteRequest>,
    pub(crate) status: Option<String>,
}

struct ImportedPathPreparation {
    accepted: bool,
    request: Option<PasteRequest>,
    status: Option<String>,
}

#[derive(Clone, Copy)]
enum ImportedTransferKind {
    SystemClipboard,
    #[cfg(any(unix, test))]
    DragAndDrop,
}

impl ImportedTransferKind {
    fn origin(self) -> PasteOrigin {
        match self {
            Self::SystemClipboard => PasteOrigin::SystemClipboard,
            #[cfg(any(unix, test))]
            Self::DragAndDrop => PasteOrigin::Drop,
        }
    }

    fn empty_status(self) -> &'static str {
        match self {
            Self::SystemClipboard => "Clipboard contains no local files",
            #[cfg(any(unix, test))]
            Self::DragAndDrop => "Drop contains no local files",
        }
    }

    fn self_copy_status(self) -> &'static str {
        match self {
            Self::SystemClipboard => "Cannot paste a folder into itself",
            #[cfg(any(unix, test))]
            Self::DragAndDrop => "Cannot drop a folder into itself",
        }
    }

    fn queued_label(self) -> &'static str {
        match self {
            Self::SystemClipboard => "Queued paste",
            #[cfg(any(unix, test))]
            Self::DragAndDrop => "Queued drop",
        }
    }
}

pub(crate) struct PasteJobCompletion {
    pub(crate) origin: Option<PasteOrigin>,
    pub(crate) dest_dir: Option<PathBuf>,
    pub(crate) next_queued_dest: Option<PathBuf>,
}

impl FileOperationsState {
    /// Yank (copy-mark) the current selection or the focused entry.
    pub(crate) fn set_clipboard(&mut self, paths: Vec<PathBuf>, op: ClipOp) -> bool {
        if paths.is_empty() {
            return false;
        }
        self.clipboard = Some(Clipboard { paths, op });
        true
    }

    pub(crate) fn clear_clipboard(&mut self) {
        self.clipboard = None;
    }

    pub(crate) fn clipboard_has_yanked_paths(&self) -> bool {
        self.clipboard
            .as_ref()
            .is_some_and(|clipboard| clipboard.op == ClipOp::Yank && !clipboard.paths.is_empty())
    }

    pub(crate) fn paste_job_is_current(&self, token: u64) -> bool {
        token == self.paste_token
    }

    pub(crate) fn update_paste_progress(&mut self, completed: usize, percent: Option<u8>) {
        if let Some(progress) = &mut self.paste_progress {
            progress.completed = completed;
            progress.percent = percent;
        }
    }

    pub(crate) fn finish_paste_job(&mut self) -> PasteJobCompletion {
        let origin = self.paste_progress.take().map(|progress| progress.origin);
        PasteJobCompletion {
            origin,
            dest_dir: self.paste_dest_dir.take(),
            next_queued_dest: self
                .queued_pastes
                .front()
                .map(|queued| queued.dest_dir.clone()),
        }
    }

    pub(crate) fn cancel_paste_job(&mut self) -> Option<u64> {
        self.paste_progress.take()?;
        self.queued_pastes.clear();
        Some(self.paste_token)
    }

    /// Paste the clipboard contents into the current directory (async with
    /// progress reporting).
    pub(crate) fn prepare_paste(&mut self, cwd: &Path) -> PastePreparation {
        self.prepare_clipboard_paste(cwd, false)
    }

    /// Like `prepare_paste`, but entries that already exist in `cwd` are
    /// replaced instead of getting a `_N` suffix.
    pub(crate) fn prepare_paste_force(&mut self, cwd: &Path) -> PastePreparation {
        self.prepare_clipboard_paste(cwd, true)
    }

    fn prepare_clipboard_paste(&mut self, cwd: &Path, overwrite: bool) -> PastePreparation {
        if self.paste_progress.is_some() && self.clipboard.is_none() {
            return PastePreparation {
                request: None,
                status: Some(
                    "Paste in progress — yank or cut another item to queue it".to_string(),
                ),
            };
        }

        let Some(request) = self.take_clipboard_paste(cwd, overwrite) else {
            return PastePreparation {
                request: None,
                status: Some("Nothing to paste".to_string()),
            };
        };

        if paste_would_copy_directory_into_itself(&request) {
            self.clipboard = Some(Clipboard {
                paths: request.paths,
                op: request.op,
            });
            return PastePreparation {
                request: None,
                status: Some("Cannot paste a folder into itself".to_string()),
            };
        }

        if self.paste_progress.is_some() {
            self.queued_pastes.push_back(request);
            let pending = self.queued_pastes.len();
            let status = if pending == 1 {
                "Queued paste (1 pending)".to_string()
            } else {
                format!("Queued paste ({pending} pending)")
            };
            return PastePreparation {
                request: None,
                status: Some(status),
            };
        }

        PastePreparation {
            request: Some(self.start_paste_request(request)),
            status: None,
        }
    }

    pub(crate) fn prepare_system_clipboard_paste(
        &mut self,
        cwd: &Path,
        paths: Vec<PathBuf>,
        op: ClipOp,
    ) -> SystemClipboardPastePreparation {
        let preparation =
            self.prepare_imported_paths(cwd, paths, op, ImportedTransferKind::SystemClipboard);
        SystemClipboardPastePreparation {
            accepted: preparation.accepted,
            request: preparation.request,
            status: preparation.status,
        }
    }

    #[cfg(any(unix, test))]
    pub(crate) fn prepare_drag_and_drop(
        &mut self,
        cwd: &Path,
        paths: Vec<PathBuf>,
        op: ClipOp,
    ) -> DragDropPreparation {
        let preparation =
            self.prepare_imported_paths(cwd, paths, op, ImportedTransferKind::DragAndDrop);
        DragDropPreparation {
            accepted: preparation.accepted,
            request: preparation.request,
            status: preparation.status,
        }
    }

    fn prepare_imported_paths(
        &mut self,
        cwd: &Path,
        paths: Vec<PathBuf>,
        op: ClipOp,
        kind: ImportedTransferKind,
    ) -> ImportedPathPreparation {
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| path_entry_exists(path))
            .collect();
        if paths.is_empty() {
            return ImportedPathPreparation {
                accepted: false,
                request: None,
                status: Some(kind.empty_status().to_string()),
            };
        }
        if op == ClipOp::Cut
            && paths.iter().any(|path| {
                path.file_name()
                    .map(|file_name| cwd.join(file_name) == *path)
                    .unwrap_or(false)
            })
        {
            return ImportedPathPreparation {
                accepted: false,
                request: None,
                status: Some("Already here".to_string()),
            };
        }

        let request = QueuedPaste {
            dest_dir: cwd.to_path_buf(),
            paths,
            op,
            origin: kind.origin(),
            overwrite: false,
        };
        if paste_would_copy_directory_into_itself(&request) {
            return ImportedPathPreparation {
                accepted: false,
                request: None,
                status: Some(kind.self_copy_status().to_string()),
            };
        }
        if self.paste_progress.is_some() {
            self.queued_pastes.push_back(request);
            let pending = self.queued_pastes.len();
            let status = if pending == 1 {
                format!("{} (1 pending)", kind.queued_label())
            } else {
                format!("{} ({pending} pending)", kind.queued_label())
            };
            ImportedPathPreparation {
                accepted: true,
                request: None,
                status: Some(status),
            }
        } else {
            ImportedPathPreparation {
                accepted: true,
                request: Some(self.start_paste_request(request)),
                status: None,
            }
        }
    }

    pub(crate) fn start_next_queued_paste(&mut self) -> Option<PasteRequest> {
        let request = self.queued_pastes.pop_front()?;
        Some(self.start_paste_request(request))
    }

    fn take_clipboard_paste(&mut self, cwd: &Path, overwrite: bool) -> Option<QueuedPaste> {
        let clipboard = self.clipboard.take()?;
        if clipboard.paths.is_empty() {
            return None;
        };
        Some(QueuedPaste {
            dest_dir: cwd.to_path_buf(),
            paths: clipboard.paths,
            op: clipboard.op,
            origin: PasteOrigin::Clipboard,
            overwrite,
        })
    }

    fn start_paste_request(&mut self, request: QueuedPaste) -> PasteRequest {
        let token = self.paste_token.wrapping_add(1);
        self.paste_token = token;
        self.paste_progress = Some(PasteProgress {
            completed: 0,
            total: request.paths.len(),
            percent: None,
            op: request.op,
            origin: request.origin,
        });
        self.paste_dest_dir = Some(request.dest_dir.clone());
        PasteRequest {
            token,
            dest_dir: request.dest_dir,
            paths: request.paths,
            op: request.op,
            origin: request.origin,
            overwrite: request.overwrite,
        }
    }
}

fn paste_would_copy_directory_into_itself(request: &QueuedPaste) -> bool {
    request
        .paths
        .iter()
        .any(|path| path.is_dir() && request.dest_dir.starts_with(path))
}

/// Check for a directory entry without following a symbolic link. A dangling
/// link is still a valid item to paste or drop.
fn path_entry_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

impl FileOperationsState {
    /// Returns `(count, op)` for the current clipboard, or `None` if empty.
    pub fn clipboard_info(&self) -> Option<(usize, ClipOp)> {
        self.clipboard.as_ref().map(|c| (c.paths.len(), c.op))
    }

    #[cfg(test)]
    pub(crate) fn clipboard_paths(&self) -> Option<&[PathBuf]> {
        self.clipboard
            .as_ref()
            .map(|clipboard| clipboard.paths.as_slice())
    }

    /// Returns `(completed, total, op)` for an in-progress paste, or `None`.
    pub fn paste_progress(&self) -> Option<(usize, usize, ClipOp)> {
        self.paste_progress
            .as_ref()
            .map(|p| (p.completed, p.total, p.op))
    }

    /// Share of the bytes already copied, when it is known.
    pub fn paste_percent(&self) -> Option<u8> {
        self.paste_progress.as_ref()?.percent
    }

    pub fn queued_paste_count(&self) -> usize {
        self.queued_pastes.len()
    }

    /// Returns the clipboard operation for a specific path, if it is in the
    /// clipboard.
    pub fn clipboard_op_for(&self, path: &Path) -> Option<ClipOp> {
        self.clipboard
            .as_ref()
            .filter(|c| c.paths.iter().any(|p| p == path))
            .map(|c| c.op)
    }
}
