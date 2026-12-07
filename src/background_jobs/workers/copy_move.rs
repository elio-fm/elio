use super::*;
use crate::file_operations::{ClipOp, PasteOrigin, unique_dest};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Minimum time between intermediate progress results sent to the UI.
/// Prevents a per-file result flood from turning into a constant redraw storm
/// when pasting or trashing large numbers of small files.
const PROGRESS_SEND_INTERVAL: Duration = Duration::from_millis(80);

pub(in crate::background_jobs) struct PastePool {
    shared: Arc<PasteShared>,
    workers: Vec<thread::JoinHandle<()>>,
}

struct PasteShared {
    state: Mutex<PasteState>,
    available: Condvar,
    /// Set by `Drop` — signals the worker to stop for shutdown.
    cancelled: AtomicBool,
    /// Token of the paste the user explicitly cancelled.  The worker stops
    /// when its request token matches this value.  A new paste carries a
    /// different token so it is never accidentally cancelled by an older
    /// cancellation request — no reset needed on new submits.
    cancel_token: AtomicU64,
}

struct PasteState {
    pending: Option<PasteRequest>,
    active: bool,
    closed: bool,
}

struct PasteRunResult {
    completed: usize,
    already_here: usize,
    errors: Vec<String>,
    stopped_early: bool,
    destination_paths: Vec<PathBuf>,
    committed: Vec<PasteCommit>,
    uncertain_roots: Vec<PathBuf>,
}

enum CutMoveError {
    CopiedSourceRemoval(std::io::Error),
    Failed(anyhow::Error),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PathEntryState {
    Present,
    Missing,
    Unknown,
}

impl PastePool {
    pub(in crate::background_jobs) fn new(result_tx: mpsc::Sender<JobResult>) -> Self {
        let shared = Arc::new(PasteShared {
            state: Mutex::new(PasteState {
                pending: None,
                active: false,
                closed: false,
            }),
            available: Condvar::new(),
            cancelled: AtomicBool::new(false),
            cancel_token: AtomicU64::new(0), // 0 = "nothing cancelled" (tokens start at 1)
        });
        let shared_worker = Arc::clone(&shared);
        let worker = thread::spawn(move || {
            while let Some(request) = PasteShared::pop(&shared_worker) {
                PasteShared::set_active(&shared_worker, true);
                let PasteRunResult {
                    completed,
                    already_here,
                    errors,
                    stopped_early,
                    destination_paths,
                    committed,
                    uncertain_roots,
                } = run_paste(
                    &request,
                    &result_tx,
                    &shared_worker.cancelled,
                    &shared_worker.cancel_token,
                );
                PasteShared::set_active(&shared_worker, false);

                let verb = match (request.origin, request.op) {
                    (PasteOrigin::SystemClipboard, ClipOp::Yank) => "Pasted",
                    (_, ClipOp::Yank) => "Copied",
                    (_, ClipOp::Cut) => "Moved",
                };
                let status = if stopped_early {
                    match completed {
                        0 => "Paste cancelled".to_string(),
                        1 => format!("Paste cancelled — {verb} 1 item"),
                        n => format!("Paste cancelled — {verb} {n} items"),
                    }
                } else if errors.is_empty() {
                    match (completed, already_here) {
                        (0, 0) => "Nothing was pasted".to_string(),
                        (0, 1) => "Already here".to_string(),
                        (0, n) => format!("{n} items already here"),
                        (1, 0) => format!("{verb} 1 item"),
                        (n, 0) => format!("{verb} {n} items"),
                        (1, 1) => format!("{verb} 1 item; 1 already here"),
                        (1, n) => format!("{verb} 1 item; {n} already here"),
                        (n, 1) => format!("{verb} {n} items; 1 already here"),
                        (n, skipped) => format!("{verb} {n} items; {skipped} already here"),
                    }
                } else if completed == 0 {
                    if errors.len() == 1 {
                        errors[0].clone()
                    } else {
                        format!("{} errors — first: {}", errors.len(), errors[0])
                    }
                } else {
                    format!(
                        "{verb} {completed} item(s); {} error(s) — first: {}",
                        errors.len(),
                        errors[0]
                    )
                };

                if result_tx
                    .send(JobResult::Paste(PasteBuild {
                        token: request.token,
                        completed,
                        done: true,
                        stopped_early,
                        status: Some(status),
                        destination_paths,
                        committed,
                        uncertain_roots,
                    }))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            shared,
            workers: vec![worker],
        }
    }

    pub(in crate::background_jobs) fn submit(&self, request: PasteRequest) -> bool {
        let mut state = lock_unpoison(&self.shared.state);
        if state.closed {
            return false;
        }
        state.pending = Some(request);
        self.shared.available.notify_one();
        true
    }

    /// Signal the worker to stop after the current item if it is processing
    /// the paste with the given token.  A concurrent or future paste with a
    /// different token is unaffected.
    pub(in crate::background_jobs) fn cancel_paste(&self, token: u64) {
        self.shared.cancel_token.store(token, Ordering::Relaxed);
    }

    pub(in crate::background_jobs) fn has_pending_work(&self) -> bool {
        let state = lock_unpoison(&self.shared.state);
        state.pending.is_some() || state.active
    }
}

impl Drop for PastePool {
    fn drop(&mut self) {
        {
            let mut state = lock_unpoison(&self.shared.state);
            state.closed = true;
            state.pending = None;
        }
        self.shared.cancelled.store(true, Ordering::Relaxed);
        self.shared.available.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl PasteShared {
    fn pop(shared: &Arc<Self>) -> Option<PasteRequest> {
        let mut state = lock_unpoison(&shared.state);
        loop {
            if state.closed {
                return None;
            }
            if let Some(request) = state.pending.take() {
                return Some(request);
            }
            state = wait_unpoison(&shared.available, state);
        }
    }

    fn set_active(shared: &Arc<Self>, active: bool) {
        lock_unpoison(&shared.state).active = active;
    }
}

/// Execute the paste operation, sending throttled intermediate progress
/// results through `result_tx`. Returns completed count, errors, cancellation
/// state, skipped same-location moves, and destination paths actually written.
///
/// `stopped_early` is `true` if the loop was cut short by a cancel flag rather
/// than running to completion.
fn run_paste(
    request: &PasteRequest,
    result_tx: &mpsc::Sender<JobResult>,
    cancelled: &AtomicBool,
    cancel_token: &AtomicU64,
) -> PasteRunResult {
    run_paste_with(request, result_tx, cancelled, cancel_token, move_cut_entry)
}

fn run_paste_with<F>(
    request: &PasteRequest,
    result_tx: &mpsc::Sender<JobResult>,
    cancelled: &AtomicBool,
    cancel_token: &AtomicU64,
    mut move_cut: F,
) -> PasteRunResult
where
    F: FnMut(&Path, &Path, bool) -> std::result::Result<(), CutMoveError>,
{
    let mut completed = 0usize;
    let mut already_here = 0usize;
    let mut destination_paths = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut committed = Vec::new();
    let mut uncertain_roots = Vec::new();
    let mut stopped_early = false;
    // Tracks when we last sent a progress result.  None = never sent, which
    // causes the first update to go through immediately.
    let mut last_progress_at: Option<Instant> = None;

    for (index, src) in request.paths.iter().enumerate() {
        if cancelled.load(Ordering::Relaxed)
            || cancel_token.load(Ordering::Relaxed) == request.token
        {
            stopped_early = true;
            break;
        }
        let Some(native_name) = src.file_name() else {
            errors.push(format!("Cannot determine name for {}", src.display()));
            if !send_paste_progress(result_tx, request.token, completed, &mut last_progress_at) {
                break;
            }
            continue;
        };
        let file_name = native_name.to_string_lossy();
        let source_metadata = match fs::symlink_metadata(src) {
            Ok(metadata) => metadata,
            Err(error) => {
                errors.push(format!("\"{}\" no longer exists: {error}", file_name));
                if !send_paste_progress(result_tx, request.token, completed, &mut last_progress_at)
                {
                    break;
                }
                continue;
            }
        };
        if request.op == ClipOp::Cut {
            let natural = request.dest_dir.join(native_name);
            if natural == *src {
                already_here += 1;
                if !send_paste_progress(result_tx, request.token, completed, &mut last_progress_at)
                {
                    break;
                }
                continue;
            }
        }
        let dest = if request.op == ClipOp::Cut {
            request
                .planned_destinations
                .as_ref()
                .and_then(|paths| paths.get(index))
                .and_then(Option::as_ref)
                .expect("cut destination planned before submission")
                .clone()
        } else {
            unique_dest(&request.dest_dir, native_name, None)
        };

        if source_contains_destination(src, &dest) {
            errors.push(format!("\"{}\" cannot be pasted into itself", file_name));
            if !send_paste_progress(result_tx, request.token, completed, &mut last_progress_at) {
                break;
            }
            continue;
        }

        if request.op == ClipOp::Cut && path_entry_exists(&dest) {
            errors.push(format!(
                "\"{}\" destination changed after approval",
                file_name
            ));
            let _ = send_paste_progress(result_tx, request.token, completed, &mut last_progress_at);
            break;
        }
        let ok = match request.op {
            ClipOp::Yank => match copy_recursive(src, &dest, false) {
                Ok(()) => true,
                Err(e) => {
                    errors.push(format!("\"{}\" could not be copied: {e}", file_name));
                    false
                }
            },
            ClipOp::Cut => match move_cut(src, &dest, source_metadata.file_type().is_dir()) {
                Ok(()) => true,
                Err(CutMoveError::CopiedSourceRemoval(error)) => {
                    errors.push(format!(
                        "\"{}\" was copied but source could not be removed: {error}",
                        file_name
                    ));
                    add_affected_parent_roots(src, &dest, &mut uncertain_roots);
                    false
                }
                Err(CutMoveError::Failed(error)) => {
                    errors.push(format!("\"{}\" could not be moved: {error}", file_name));
                    if path_entry_state(src) != PathEntryState::Present
                        || path_entry_state(&dest) != PathEntryState::Missing
                    {
                        add_affected_parent_roots(src, &dest, &mut uncertain_roots);
                    }
                    false
                }
            },
        };

        if ok {
            completed += 1;
            destination_paths.push(dest.clone());
            if request.op == ClipOp::Cut {
                if path_entry_state(src) == PathEntryState::Missing
                    && path_entry_state(&dest) == PathEntryState::Present
                {
                    committed.push(PasteCommit {
                        source: src.clone(),
                        destination: dest,
                        subtree: source_metadata.file_type().is_dir(),
                    });
                } else {
                    add_affected_parent_roots(src, &dest, &mut uncertain_roots);
                }
            }
        }

        if !send_paste_progress(result_tx, request.token, completed, &mut last_progress_at) {
            break;
        }
    }

    PasteRunResult {
        completed,
        already_here,
        errors,
        stopped_early,
        destination_paths,
        committed,
        uncertain_roots,
    }
}

/// Send a throttled intermediate progress result for the paste worker.
/// Returns `false` if the receiver has been dropped (loop should break).
fn send_paste_progress(
    result_tx: &mpsc::Sender<JobResult>,
    token: u64,
    completed: usize,
    last_progress_at: &mut Option<Instant>,
) -> bool {
    let now = Instant::now();
    let due = last_progress_at.is_none_or(|t| now.duration_since(t) >= PROGRESS_SEND_INTERVAL);
    if due {
        *last_progress_at = Some(now);
        return result_tx
            .send(JobResult::Paste(PasteBuild {
                token,
                completed,
                done: false,
                status: None,
                destination_paths: Vec::new(),
                stopped_early: false,
                committed: Vec::new(),
                uncertain_roots: Vec::new(),
            }))
            .is_ok();
    }
    true
}

fn move_cut_entry(src: &Path, dest: &Path, subtree: bool) -> std::result::Result<(), CutMoveError> {
    match fs::rename(src, dest) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
            move_across_devices_with(src, dest, subtree, remove_source_entry)
        }
        Err(error) => Err(CutMoveError::Failed(error.into())),
    }
}

fn move_across_devices_with<F>(
    src: &Path,
    dest: &Path,
    subtree: bool,
    remove_source: F,
) -> std::result::Result<(), CutMoveError>
where
    F: FnOnce(&Path, bool) -> std::io::Result<()>,
{
    copy_recursive(src, dest, true).map_err(CutMoveError::Failed)?;
    remove_source(src, subtree).map_err(CutMoveError::CopiedSourceRemoval)
}

fn remove_source_entry(src: &Path, subtree: bool) -> std::io::Result<()> {
    if subtree {
        fs::remove_dir_all(src)
    } else {
        fs::remove_file(src)
    }
}

fn add_affected_parent_roots(src: &Path, dest: &Path, roots: &mut Vec<PathBuf>) {
    for path in [src, dest] {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !roots.iter().any(|root| root == parent) {
            roots.push(parent.to_path_buf());
        }
    }
}

/// Recursively copy `src` to `dest`.
fn copy_recursive(src: &Path, dest: &Path, keep_symlinks: bool) -> anyhow::Result<()> {
    let metadata = fs::symlink_metadata(src)
        .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?;
    if metadata.file_type().is_symlink() && (keep_symlinks || !src.exists()) {
        return copy_symlink(src, dest);
    }
    if source_contains_destination(src, dest) {
        anyhow::bail!("Cannot paste a folder into itself");
    }
    if src.is_dir() {
        fs::create_dir(dest)
            .map_err(|e| anyhow::anyhow!("Cannot create directory \"{}\": {e}", dest.display()))?;
        for entry_result in fs::read_dir(src)
            .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?
        {
            let child = entry_result
                .map_err(|e| anyhow::anyhow!("Cannot read entry in \"{}\": {e}", src.display()))?;
            copy_recursive(&child.path(), &dest.join(child.file_name()), keep_symlinks)?;
        }
        // Set after the children are in place, so a read-only folder can still be filled.
        let permissions = fs::metadata(src)
            .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?
            .permissions();
        fs::set_permissions(dest, permissions).map_err(|e| {
            anyhow::anyhow!("Cannot set permissions on \"{}\": {e}", dest.display())
        })?;
    } else {
        let copy_error = |e| {
            anyhow::anyhow!(
                "Cannot copy \"{}\" to \"{}\": {e}",
                src.display(),
                dest.display()
            )
        };
        let mut source = fs::File::open(src).map_err(copy_error)?;
        let mut destination = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .map_err(copy_error)?;
        std::io::copy(&mut source, &mut destination).map_err(copy_error)?;
        let permissions = source.metadata().map_err(copy_error)?.permissions();
        drop(destination);
        fs::set_permissions(dest, permissions).map_err(copy_error)?;
    }
    Ok(())
}

fn source_contains_destination(src: &Path, dest: &Path) -> bool {
    fs::symlink_metadata(src).is_ok_and(|metadata| metadata.file_type().is_dir())
        && dest.starts_with(src)
}

fn path_entry_state(path: &Path) -> PathEntryState {
    match fs::symlink_metadata(path) {
        Ok(_) => PathEntryState::Present,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PathEntryState::Missing,
        Err(_) => PathEntryState::Unknown,
    }
}

fn path_entry_exists(path: &Path) -> bool {
    path_entry_state(path) == PathEntryState::Present
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dest: &Path) -> anyhow::Result<()> {
    let target = fs::read_link(src)
        .map_err(|e| anyhow::anyhow!("Cannot read symbolic link \"{}\": {e}", src.display()))?;
    std::os::unix::fs::symlink(&target, dest).map_err(|e| {
        anyhow::anyhow!(
            "Cannot copy symbolic link \"{}\" to \"{}\": {e}",
            src.display(),
            dest.display()
        )
    })
}

#[cfg(windows)]
fn copy_symlink(src: &Path, dest: &Path) -> anyhow::Result<()> {
    use std::os::windows::fs::FileTypeExt;

    let target = fs::read_link(src)
        .map_err(|e| anyhow::anyhow!("Cannot read symbolic link \"{}\": {e}", src.display()))?;
    let file_type = fs::symlink_metadata(src)
        .map_err(|e| anyhow::anyhow!("Cannot read symbolic link \"{}\": {e}", src.display()))?
        .file_type();
    let create_link = if file_type.is_symlink_dir() {
        std::os::windows::fs::symlink_dir
    } else {
        std::os::windows::fs::symlink_file
    };
    create_link(&target, dest).map_err(|e| {
        anyhow::anyhow!(
            "Cannot copy symbolic link \"{}\" to \"{}\": {e}",
            src.display(),
            dest.display()
        )
    })
}

#[cfg(test)]
#[path = "tests/copy_move.rs"]
mod tests;
