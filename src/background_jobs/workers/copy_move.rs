use super::*;
use crate::byte_progress::{ByteMeter, ProgressUpdate};
use crate::file_operations::{ClipOp, PasteOrigin};
use std::{
    cell::Cell,
    fs, io,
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
                let (completed, already_here, errors, stopped_early, destination_paths) = run_paste(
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
                    let status = match completed {
                        0 => "Paste cancelled".to_string(),
                        1 => format!("Paste cancelled — {verb} 1 item"),
                        n => format!("Paste cancelled — {verb} {n} items"),
                    };
                    match errors.first() {
                        Some(error) => {
                            format!("{status}; {} error(s) — first: {error}", errors.len())
                        }
                        None => status,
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
                        percent: None,
                        done: true,
                        status: Some(status),
                        destination_paths,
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

    /// Signal the worker to stop if it is processing the paste with the given
    /// token. A copy in progress is abandoned and its partial result removed.  A concurrent or future paste with a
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
) -> (usize, usize, Vec<String>, bool, Vec<PathBuf>) {
    let mut completed = 0usize;
    let mut already_here = 0usize;
    let mut destination_paths = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut stopped_early = false;
    // Tracks when we last sent a progress result.  None = never sent, which
    // causes the first update to go through immediately.
    let mut last_progress_at: Option<Instant> = None;
    let receiver_alive = Cell::new(true);
    let mut emit = |update: PasteUpdate| {
        receiver_alive.set(send_paste_progress(
            result_tx,
            request.token,
            update,
            &mut last_progress_at,
        ));
    };
    let mut is_cancelled = || {
        cancelled.load(Ordering::Relaxed) || cancel_token.load(Ordering::Relaxed) == request.token
    };
    let initial = PasteUpdate {
        completed: 0,
        percent: None,
    };
    let meter = PasteMeter::new(initial, &mut emit, &mut is_cancelled);
    let report = |completed: usize| {
        meter.report(PasteUpdate {
            completed,
            percent: None,
        });
        receiver_alive.get()
    };

    let sizes: Vec<u64> = request
        .paths
        .iter()
        .map(|src| match request.op {
            ClipOp::Yank => tree_bytes(src, false, &meter),
            ClipOp::Cut if move_copies_data(src, &request.dest_dir) => {
                tree_bytes(src, true, &meter)
            }
            ClipOp::Cut => 0,
        })
        .collect();
    meter.set_total(sizes.iter().sum());
    let mut bytes_before = 0u64;

    for (src, size) in request.paths.iter().zip(sizes) {
        if meter.is_cancelled() {
            stopped_early = true;
            break;
        }
        meter.set_done(bytes_before);
        bytes_before += size;
        let Some(file_name) = src.file_name().and_then(|n| n.to_str()) else {
            errors.push(format!("Cannot determine name for {}", src.display()));
            if !report(completed) {
                break;
            }
            continue;
        };

        if !path_entry_exists(src) {
            errors.push(format!("\"{}\" no longer exists", file_name));
            if !report(completed) {
                break;
            }
            continue;
        }

        // For cut: same-dir same-name is a no-op, not a move.
        if request.op == ClipOp::Cut {
            let natural = request.dest_dir.join(file_name);
            if natural == *src {
                already_here += 1;
                if !report(completed) {
                    break;
                }
                continue;
            }
        }

        // paste_force: keep the name and replace what is there, except when
        // that is the source itself (a copy into its own folder).
        let natural = request.dest_dir.join(file_name);
        let dest = if request.overwrite && natural != *src {
            natural
        } else {
            unique_dest(&request.dest_dir, file_name)
        };

        if source_contains_destination(src, &dest) {
            errors.push(format!("\"{}\" cannot be pasted into itself", file_name));
            if !report(completed) {
                break;
            }
            continue;
        }

        let ok = match request.op {
            ClipOp::Yank if request.overwrite => {
                match copy_overwriting(src, &dest, false, &meter) {
                    Ok(()) => true,
                    Err(e) => {
                        errors.push(format!("\"{}\" could not be copied: {e}", file_name));
                        false
                    }
                }
            }
            ClipOp::Cut if request.overwrite => match move_overwriting(src, &dest, &meter) {
                Ok(()) => true,
                Err(e) => {
                    errors.push(format!("\"{}\" could not be moved: {e}", file_name));
                    false
                }
            },
            ClipOp::Yank => match copy_new(src, &dest, false, &meter) {
                Ok(()) => true,
                Err(e) => {
                    errors.push(format!("\"{}\" could not be copied: {e}", file_name));
                    false
                }
            },
            ClipOp::Cut => match fs::rename(src, &dest) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                    match copy_recursive(src, &dest, true, &meter) {
                        Ok(()) => {
                            let del = if src.is_dir() {
                                fs::remove_dir_all(src)
                            } else {
                                fs::remove_file(src)
                            };
                            if let Err(de) = del {
                                errors.push(format!(
                                    "\"{}\" was copied but source could not be removed: {de}",
                                    file_name
                                ));
                            }
                            true
                        }
                        Err(ce) => {
                            let _ = if dest.is_dir() {
                                fs::remove_dir_all(&dest)
                            } else {
                                fs::remove_file(&dest)
                            };
                            errors.push(format!("\"{}\" could not be moved: {ce}", file_name));
                            false
                        }
                    }
                }
                Err(e) => {
                    errors.push(format!("\"{}\" could not be moved: {e}", file_name));
                    false
                }
            },
        };

        if !ok && meter.stopped() {
            // The cancellation itself is not an error, but what could not be
            // undone afterwards is.
            errors.pop_if(|error| error.ends_with("cancelled"));
            if !request.overwrite && path_entry_exists(&dest) {
                errors.push(format!("partial copy left at \"{}\"", dest.display()));
            }
            stopped_early = true;
            break;
        }

        if ok {
            completed += 1;
            destination_paths.push(dest);
        }

        if !report(completed) {
            break;
        }
    }

    (
        completed,
        already_here,
        errors,
        stopped_early,
        destination_paths,
    )
}

#[derive(Clone, Copy)]
struct PasteUpdate {
    completed: usize,
    percent: Option<u8>,
}

impl ProgressUpdate for PasteUpdate {
    fn with_percent(self, percent: Option<u8>) -> Self {
        Self { percent, ..self }
    }
}

type PasteMeter<'a> = ByteMeter<'a, PasteUpdate>;

/// Send a throttled intermediate progress result for the paste worker.
/// Returns `false` if the receiver has been dropped (loop should break).
fn send_paste_progress(
    result_tx: &mpsc::Sender<JobResult>,
    token: u64,
    update: PasteUpdate,
    last_progress_at: &mut Option<Instant>,
) -> bool {
    let now = Instant::now();
    let due = last_progress_at.is_none_or(|t| now.duration_since(t) >= PROGRESS_SEND_INTERVAL);
    if due {
        *last_progress_at = Some(now);
        return result_tx
            .send(JobResult::Paste(PasteBuild {
                token,
                completed: update.completed,
                percent: update.percent,
                done: false,
                status: None,
                destination_paths: Vec::new(),
            }))
            .is_ok();
    }
    true
}

/// Whether a move needs a copy, so that its size is worth measuring. A rename
/// is instant and needs no percentage.
fn move_copies_data(src: &Path, dest_dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        match (fs::symlink_metadata(src), fs::metadata(dest_dir)) {
            (Ok(src), Ok(dest)) => src.dev() != dest.dev(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (src, dest_dir);
        true
    }
}

/// Bytes `copy_recursive` will copy for `path`. Errors count as empty here;
/// the copy itself reports them.
fn tree_bytes(path: &Path, keep_symlinks: bool, meter: &PasteMeter<'_>) -> u64 {
    if meter.is_cancelled() {
        return 0;
    }
    let metadata = if keep_symlinks {
        fs::symlink_metadata(path)
    } else {
        fs::metadata(path)
    };
    match metadata {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|child| tree_bytes(&child.path(), keep_symlinks, meter))
            .sum(),
        Ok(metadata) if metadata.is_file() => metadata.len(),
        _ => 0,
    }
}

/// Return a destination path inside `dir` for an item named `name` that does
/// not collide with any existing file.
fn unique_dest(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !path_entry_exists(&first) {
        return first;
    }
    let base = Path::new(name);
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = base.extension().and_then(|s| s.to_str());
    next_literal_dest(dir, stem, ext)
}

fn next_literal_dest(dir: &Path, stem: &str, ext: Option<&str>) -> PathBuf {
    for i in 1u32.. {
        let path = dir.join(format_copy_name(stem, ext, Some(i)));
        if !path_entry_exists(&path) {
            return path;
        }
    }
    dir.join(format_copy_name(stem, ext, None))
}

fn format_copy_name(stem: &str, ext: Option<&str>, suffix: Option<u32>) -> String {
    let name = match suffix {
        Some(index) => format!("{stem}_{index}"),
        None => stem.to_string(),
    };
    match ext {
        Some(ext) => format!("{name}.{ext}"),
        None => name,
    }
}

/// Copies `src` to the unused path `dest`, removing the partial copy when the
/// operation is cancelled.
fn copy_new(
    src: &Path,
    dest: &Path,
    keep_symlinks: bool,
    meter: &PasteMeter<'_>,
) -> anyhow::Result<()> {
    let result = copy_recursive(src, dest, keep_symlinks, meter);
    if result.is_err() && meter.stopped() {
        discard(dest);
    }
    result
}

/// Recursively copy `src` to `dest`.
fn copy_recursive(
    src: &Path,
    dest: &Path,
    keep_symlinks: bool,
    meter: &PasteMeter<'_>,
) -> anyhow::Result<()> {
    if meter.is_cancelled() {
        anyhow::bail!("cancelled");
    }
    let metadata = fs::symlink_metadata(src)
        .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?;
    if metadata.file_type().is_symlink() && (keep_symlinks || !src.exists()) {
        return copy_symlink(src, dest);
    }
    if source_contains_destination(src, dest) {
        anyhow::bail!("Cannot paste a folder into itself");
    }
    if src.is_dir() {
        fs::create_dir_all(dest)
            .map_err(|e| anyhow::anyhow!("Cannot create directory \"{}\": {e}", dest.display()))?;
        for entry_result in fs::read_dir(src)
            .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?
        {
            let child = entry_result
                .map_err(|e| anyhow::anyhow!("Cannot read entry in \"{}\": {e}", src.display()))?;
            copy_recursive(
                &child.path(),
                &dest.join(child.file_name()),
                keep_symlinks,
                meter,
            )?;
        }
        // Set after the children are in place, so a read-only folder can still be filled.
        let permissions = fs::metadata(src)
            .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?
            .permissions();
        fs::set_permissions(dest, permissions).map_err(|e| {
            anyhow::anyhow!("Cannot set permissions on \"{}\": {e}", dest.display())
        })?;
    } else {
        copy_file(src, dest, meter).map_err(|e| {
            anyhow::anyhow!(
                "Cannot copy \"{}\" to \"{}\": {e}",
                src.display(),
                dest.display()
            )
        })?;
    }
    Ok(())
}

/// Copies a file with its permissions, like `fs::copy`, but in chunks, so that
/// progress is known and the copy can be cancelled.
#[cfg(target_os = "linux")]
fn copy_file(src: &Path, dest: &Path, meter: &PasteMeter<'_>) -> io::Result<()> {
    use std::{
        io::{Read, Write},
        os::{
            fd::AsRawFd,
            unix::fs::{OpenOptionsExt, PermissionsExt},
        },
    };

    const KERNEL_CHUNK: usize = 4 * 1024 * 1024;
    const BUFFER: usize = 1024 * 1024;

    let metadata = fs::metadata(src)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut input = fs::File::open(src)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(metadata.permissions().mode())
        .open(dest)?;
    if output.metadata()?.is_file() {
        output.set_permissions(metadata.permissions())?;
    }

    // Instant copy that shares the data, on filesystems that can (Btrfs, XFS).
    // SAFETY: both descriptors are open for the whole call.
    if unsafe { libc::ioctl(output.as_raw_fd(), libc::FICLONE as _, input.as_raw_fd()) } == 0 {
        return meter.advance(metadata.len());
    }

    let mut copied = false;
    loop {
        // SAFETY: both descriptors are open; null offsets mean the file
        // positions are used and advanced.
        let count = unsafe {
            libc::copy_file_range(
                input.as_raw_fd(),
                std::ptr::null_mut(),
                output.as_raw_fd(),
                std::ptr::null_mut(),
                KERNEL_CHUNK,
                0,
            )
        };
        match count {
            1.. => {
                copied = true;
                meter.advance(count as u64)?;
            }
            0 if copied => return Ok(()),
            // Empty, or a virtual file that only a plain read can copy.
            0 => break,
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if copied {
                    return Err(error);
                }
                // Not supported between these filesystems.
                break;
            }
        }
    }

    let mut buffer = vec![0; BUFFER];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                output.write_all(&buffer[..count])?;
                meter.advance(count as u64)?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Elsewhere the system's own copy is kept: it preserves more than the content
/// (file clones, alternate streams). Progress then moves file by file.
#[cfg(not(target_os = "linux"))]
fn copy_file(src: &Path, dest: &Path, meter: &PasteMeter<'_>) -> io::Result<()> {
    let copied = fs::copy(src, dest)?;
    meter.advance(copied)
}

/// Copies `src` to `dest`, replacing what is there.
/// A folder merges into an existing folder. Anything else is copied next to
/// `dest` first and only then put in its place, so a failed copy leaves the
/// existing entry untouched.
/// `keep_symlinks` is as for `copy_recursive`: set when the copy is a move.
fn copy_overwriting(
    src: &Path,
    dest: &Path,
    keep_symlinks: bool,
    meter: &PasteMeter<'_>,
) -> anyhow::Result<()> {
    let Ok(existing) = fs::symlink_metadata(dest) else {
        return copy_new(src, dest, keep_symlinks, meter);
    };
    ensure_replaceable(src, dest)?;
    let source = fs::symlink_metadata(src)
        .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?;
    let src_is_dir = if keep_symlinks {
        source.is_dir()
    } else {
        src.is_dir()
    };
    if src_is_dir && existing.is_dir() {
        if source_contains_destination(src, dest) {
            anyhow::bail!("Cannot paste a folder into itself");
        }
        for entry_result in fs::read_dir(src)
            .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?
        {
            let child = entry_result
                .map_err(|e| anyhow::anyhow!("Cannot read entry in \"{}\": {e}", src.display()))?;
            copy_overwriting(
                &child.path(),
                &dest.join(child.file_name()),
                keep_symlinks,
                meter,
            )?;
        }
        return Ok(());
    }
    let staged = temp_sibling(dest);
    let result = copy_recursive(src, &staged, keep_symlinks, meter).and_then(|()| {
        if src_is_dir || existing.is_dir() {
            replace_entry(dest, |dest| Ok(fs::rename(&staged, dest)?))
        } else {
            // Renaming over a file or link replaces it atomically.
            fs::rename(&staged, dest)
                .map_err(|e| anyhow::anyhow!("Cannot replace \"{}\": {e}", dest.display()))
        }
    });
    if result.is_err() {
        discard(&staged);
    }
    result
}

/// Moves `src` to `dest`, replacing what is there.
/// A folder merges into an existing folder. Renaming over a file or link
/// replaces it atomically; a folder on either side is swapped with
/// `replace_entry`, so a failed move leaves the existing entry in place.
fn move_overwriting(src: &Path, dest: &Path, meter: &PasteMeter<'_>) -> anyhow::Result<()> {
    let Ok(existing) = fs::symlink_metadata(dest) else {
        return move_entry(src, dest, meter);
    };
    ensure_replaceable(src, dest)?;
    let source = fs::symlink_metadata(src)
        .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?;
    if source.is_dir() && existing.is_dir() {
        if source_contains_destination(src, dest) {
            anyhow::bail!("Cannot paste a folder into itself");
        }
        for entry_result in fs::read_dir(src)
            .map_err(|e| anyhow::anyhow!("Cannot read \"{}\": {e}", src.display()))?
        {
            let child = entry_result
                .map_err(|e| anyhow::anyhow!("Cannot read entry in \"{}\": {e}", src.display()))?;
            move_overwriting(&child.path(), &dest.join(child.file_name()), meter)?;
        }
        return fs::remove_dir(src)
            .map_err(|e| anyhow::anyhow!("Cannot remove \"{}\": {e}", src.display()));
    }
    if source.is_dir() || existing.is_dir() {
        let mut copied = false;
        replace_entry(dest, |dest| {
            copied = rename_or_copy(src, dest, meter)?;
            Ok(())
        })?;
        // The source goes only after the replacement is complete.
        return if copied { remove_source(src) } else { Ok(()) };
    }
    move_entry(src, dest, meter)
}

/// Renames `src` to `dest`, falling back to copy and delete across devices.
fn move_entry(src: &Path, dest: &Path, meter: &PasteMeter<'_>) -> anyhow::Result<()> {
    if rename_or_copy(src, dest, meter)? {
        remove_source(src)?;
    }
    Ok(())
}

/// Renames `src` to `dest`, or copies it across devices; the copy keeps
/// symbolic links and folder permissions, as a plain move does. Returns
/// whether it was copied, in which case the source is still there.
fn rename_or_copy(src: &Path, dest: &Path, meter: &PasteMeter<'_>) -> anyhow::Result<bool> {
    match fs::rename(src, dest) {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            copy_overwriting(src, dest, true, meter)?;
            Ok(true)
        }
        Err(e) => Err(e.into()),
    }
}

fn remove_source(src: &Path) -> anyhow::Result<()> {
    let del = if fs::symlink_metadata(src).is_ok_and(|meta| meta.is_dir()) {
        fs::remove_dir_all(src)
    } else {
        fs::remove_file(src)
    };
    del.map_err(|e| anyhow::anyhow!("copied, but the source could not be removed: {e}"))
}

/// Puts a new entry at `dest` with `place`. The existing entry is renamed
/// aside first, removed once `place` succeeds, and put back if it fails.
fn replace_entry(
    dest: &Path,
    place: impl FnOnce(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let aside = temp_sibling(dest);
    fs::rename(dest, &aside)
        .map_err(|e| anyhow::anyhow!("Cannot replace \"{}\": {e}", dest.display()))?;
    if let Err(e) = place(dest) {
        discard(dest);
        return match fs::rename(&aside, dest) {
            Ok(()) => Err(e),
            Err(restore) => Err(anyhow::anyhow!(
                "{e}; the original item is kept as \"{}\": {restore}",
                aside.display()
            )),
        };
    }
    let removed = if fs::symlink_metadata(&aside).is_ok_and(|meta| meta.is_dir()) {
        fs::remove_dir_all(&aside)
    } else {
        fs::remove_file(&aside)
    };
    removed.map_err(|e| {
        anyhow::anyhow!(
            "replaced, but the old item \"{}\" could not be removed: {e}",
            aside.display()
        )
    })
}

/// A free hidden name next to `path`, for staging a copy or setting an entry
/// aside on the same filesystem.
fn temp_sibling(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    (0u32..)
        .map(|attempt| {
            parent.join(format!(
                ".elio-paste-{}-{nanos}-{attempt}",
                std::process::id()
            ))
        })
        .find(|candidate| !path_entry_exists(candidate))
        .expect("an unused temporary name")
}

/// Removes a partial entry left by a failed copy or move, if there is one.
fn discard(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        let _ = remove_entry(path, &metadata);
    }
}

/// Refuses to replace an entry that is the source itself (through a link) or
/// a folder that contains the source.
fn ensure_replaceable(src: &Path, dest: &Path) -> anyhow::Result<()> {
    if src.starts_with(dest) {
        anyhow::bail!("Cannot replace a folder that contains it");
    }
    if same_file(src, dest) {
        anyhow::bail!("\"{}\" is the same file", dest.display());
    }
    Ok(())
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Compares volume serial number and file index, so hard links match too.
#[cfg(windows)]
fn same_file(a: &Path, b: &Path) -> bool {
    ::same_file::is_same_file(a, b).unwrap_or(false)
}

fn remove_entry(path: &Path, metadata: &fs::Metadata) -> anyhow::Result<()> {
    if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
    .map_err(|e| anyhow::anyhow!("Cannot replace \"{}\": {e}", path.display()))
}

fn source_contains_destination(src: &Path, dest: &Path) -> bool {
    src.is_dir() && dest.starts_with(src)
}

fn path_entry_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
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
