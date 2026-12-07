use super::*;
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

#[cfg(any(test, target_os = "macos"))]
use std::{collections::HashMap, ffi::OsString};

#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

/// Minimum time between intermediate progress results sent to the UI.
/// Only applies to permanent delete, which processes files one at a time.
/// Non-permanent trash is a single batched OS call with no intermediate
/// progress.
const PROGRESS_SEND_INTERVAL: Duration = Duration::from_millis(80);

#[cfg(target_os = "linux")]
const GIO_TRASH_ARG_BUDGET: usize = 128 * 1024;

#[cfg(target_os = "linux")]
const GIO_TRASH_COMMAND_OVERHEAD: usize = "gio".len() + 1 + "trash".len() + 1 + "--".len() + 1;

pub(in crate::background_jobs) struct TrashPool {
    shared: Arc<TrashShared>,
    workers: Vec<thread::JoinHandle<()>>,
}

struct TrashShared {
    state: Mutex<TrashState>,
    available: Condvar,
    cancelled: AtomicBool,
    cancel_token: AtomicU64,
}

struct TrashState {
    pending: Option<TrashRequest>,
    active: bool,
    closed: bool,
}

struct TrashRunResult {
    committed: Vec<TrashCommit>,
    uncertain_roots: Vec<PathBuf>,
    errors: Vec<String>,
    warnings: Vec<String>,
    stopped_early: bool,
}

impl TrashPool {
    pub(in crate::background_jobs) fn new(result_tx: mpsc::Sender<JobResult>) -> Self {
        let shared = Arc::new(TrashShared {
            state: Mutex::new(TrashState {
                pending: None,
                active: false,
                closed: false,
            }),
            available: Condvar::new(),
            cancelled: AtomicBool::new(false),
            cancel_token: AtomicU64::new(0),
        });
        let shared_worker = Arc::clone(&shared);
        let worker = thread::spawn(move || {
            while let Some(request) = TrashShared::pop(&shared_worker) {
                TrashShared::set_active(&shared_worker, true);
                let TrashRunResult {
                    committed,
                    uncertain_roots,
                    errors,
                    warnings,
                    stopped_early,
                } = run_trash(
                    &request,
                    &result_tx,
                    &shared_worker.cancelled,
                    &shared_worker.cancel_token,
                );
                let completed = committed.len();
                TrashShared::set_active(&shared_worker, false);

                let verb = if request.permanent {
                    "Permanently deleted"
                } else {
                    "Trashed"
                };
                let total = request.targets.len();
                let single_name = (total == 1).then(|| request.targets[0].name.as_str());
                let mut status = if stopped_early && errors.is_empty() {
                    match completed {
                        0 => "Trash cancelled".to_string(),
                        1 => format!("Trash cancelled — {verb} 1 item"),
                        n => format!("Trash cancelled — {verb} {n} items"),
                    }
                } else if stopped_early {
                    // Cancelled but some items also errored — surface the errors.
                    // Errors can come from either the direct remove path or staged
                    // cleanup, so use a neutral label rather than "cleanup error".
                    let base = match completed {
                        0 => "Trash cancelled".to_string(),
                        1 => format!("Trash cancelled — {verb} 1 item"),
                        n => format!("Trash cancelled — {verb} {n} items"),
                    };
                    format!("{base}; {} error(s) — first: {}", errors.len(), errors[0])
                } else if errors.is_empty() {
                    match (completed, single_name) {
                        (0, _) => "Nothing was deleted".to_string(),
                        (1, Some(name)) => format!("{verb} \"{name}\""),
                        (n, _) => format!("{verb} {n} items"),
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
                if !warnings.is_empty() && request.permanent {
                    status = format!("{status}; {}", format_delete_warnings(&warnings));
                } else if !warnings.is_empty() {
                    let warning = format_restore_metadata_warning(verb, completed, &warnings);
                    status = if !stopped_early && errors.is_empty() && completed > 0 {
                        warning
                    } else {
                        format!("{status}; {warning}")
                    };
                }

                if result_tx
                    .send(JobResult::Trash(TrashBuild {
                        token: request.token,
                        completed,
                        done: true,
                        stopped_early,
                        status: Some(status),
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

    pub(in crate::background_jobs) fn submit(&self, request: TrashRequest) -> bool {
        let mut state = lock_unpoison(&self.shared.state);
        if state.closed {
            return false;
        }
        state.pending = Some(request);
        self.shared.available.notify_one();
        true
    }

    /// Signal the worker to stop after the current item if it is processing
    /// the trash request with the given token.  A concurrent or future request
    /// with a different token is unaffected.
    pub(in crate::background_jobs) fn cancel_trash(&self, token: u64) {
        self.shared.cancel_token.store(token, Ordering::Relaxed);
    }

    pub(in crate::background_jobs) fn has_pending_work(&self) -> bool {
        let state = lock_unpoison(&self.shared.state);
        state.pending.is_some() || state.active
    }
}

impl Drop for TrashPool {
    fn drop(&mut self) {
        {
            let mut state = lock_unpoison(&self.shared.state);
            state.closed = true;
            // Do NOT clear `pending` and do NOT set `cancelled`: the worker must
            // finish any in-flight and queued requests completely before exiting.
            // Setting `cancelled` here (as PastePool does) would abandon targets
            // mid-batch and leave them neither deleted nor untouched, which is
            // worse than a momentary delay on exit.
        }
        self.shared.available.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl TrashShared {
    fn pop(shared: &Arc<Self>) -> Option<TrashRequest> {
        let mut state = lock_unpoison(&shared.state);
        loop {
            // Drain any queued request before honoring the close signal so
            // that a pending job submitted just before shutdown is not lost.
            if let Some(request) = state.pending.take() {
                return Some(request);
            }
            if state.closed {
                return None;
            }
            state = wait_unpoison(&shared.available, state);
        }
    }

    fn set_active(shared: &Arc<Self>, active: bool) {
        lock_unpoison(&shared.state).active = active;
    }
}

fn run_trash(
    request: &TrashRequest,
    result_tx: &mpsc::Sender<JobResult>,
    cancelled: &AtomicBool,
    cancel_token: &AtomicU64,
) -> TrashRunResult {
    if request.permanent {
        run_permanent_delete(request, result_tx, cancelled, cancel_token)
    } else {
        run_trash_batch(request, cancelled, cancel_token)
    }
}

fn validated_subtree(target: &crate::file_operations::TrashTarget) -> Result<bool, String> {
    let metadata = fs::symlink_metadata(&target.path)
        .map_err(|error| format!("Could not inspect \"{}\": {error}", target.name))?;
    let subtree = metadata.file_type().is_dir();
    if subtree != target.is_dir {
        return Err(format!(
            "Could not remove \"{}\": target changed after safety check",
            target.name
        ));
    }
    Ok(subtree)
}

/// Formats permanent-delete warnings the same way the restore worker does:
/// the failure count and the first affected item.
fn format_delete_warnings(warnings: &[String]) -> String {
    if warnings.len() == 1 {
        format!("warning: {}", warnings[0])
    } else {
        format!("{} warnings — first: {}", warnings.len(), warnings[0])
    }
}

fn format_restore_metadata_warning(verb: &str, completed: usize, warnings: &[String]) -> String {
    let subject = match completed {
        1 => format!("{verb} 1 item"),
        n => format!("{verb} {n} items"),
    };
    if warnings.len() == 1 {
        format!(
            "{subject}; restore metadata could not be saved: {}",
            warnings[0]
        )
    } else {
        format!(
            "{subject}; {} restore metadata warnings — first: {}",
            warnings.len(),
            warnings[0]
        )
    }
}

/// Delete each target permanently.
///
/// Directories are first renamed into a staging area on the same filesystem
/// (O(1), atomic), committed immediately, then deleted in parallel background
/// workers with bounded concurrency. Staging cleanup failure does not revoke
/// the verified removal from the original path. Files are removed in-place.
fn run_permanent_delete(
    request: &TrashRequest,
    result_tx: &mpsc::Sender<JobResult>,
    cancelled: &AtomicBool,
    cancel_token: &AtomicU64,
) -> TrashRunResult {
    let staging = staging_dir();
    let mut staged: Vec<(String, PathBuf)> = Vec::new();
    let mut committed = Vec::new();
    let mut uncertain_roots = Vec::new();
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut stopped_early = false;
    let mut last_progress_at = None;
    #[cfg(target_os = "macos")]
    let restore_origins_trash_dir = macos_restore_origins_trash_dir();
    #[cfg(target_os = "macos")]
    let mut deleted_names = Vec::new();
    let recycle_bin = crate::filesystem::recycle_bin_dir();

    for target in &request.targets {
        if cancelled.load(Ordering::Relaxed)
            || cancel_token.load(Ordering::Relaxed) == request.token
        {
            stopped_early = true;
            break;
        }

        let subtree = match validated_subtree(target) {
            Ok(subtree) => subtree,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let committed_before = committed.len();
        let removed_from_original_location = if subtree {
            match staging
                .as_ref()
                .and_then(|staging| rename_into_staging(&target.path, staging))
            {
                Some(staged_path) => {
                    let verified = match fs::symlink_metadata(&target.path) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                        Ok(_) => {
                            errors.push(format!(
                                "Could not verify deletion of \"{}\": the original path is still present",
                                target.name
                            ));
                            uncertain_roots.push(target.path.clone());
                            false
                        }
                        Err(error) => {
                            errors.push(format!(
                                "Could not verify deletion of \"{}\": {error}",
                                target.name
                            ));
                            uncertain_roots.push(target.path.clone());
                            false
                        }
                    };
                    staged.push((target.name.clone(), staged_path));
                    verified
                }
                None => match fs::remove_dir_all(&target.path) {
                    Ok(()) => true,
                    Err(error) => finish_failed_permanent_delete(
                        target,
                        subtree,
                        error,
                        &mut errors,
                        &mut uncertain_roots,
                    ),
                },
            }
        } else {
            match fs::remove_file(&target.path) {
                Ok(()) => true,
                Err(error) => finish_failed_permanent_delete(
                    target,
                    subtree,
                    error,
                    &mut errors,
                    &mut uncertain_roots,
                ),
            }
        };
        if removed_from_original_location {
            committed.push(TrashCommit {
                source: target.path.clone(),
                destination: None,
                subtree,
            });
            #[cfg(target_os = "macos")]
            collect_deleted_restore_origin(
                &target.path,
                restore_origins_trash_dir.as_deref(),
                &mut deleted_names,
            );
            if recycle_bin
                .as_deref()
                .is_some_and(|bin| crate::filesystem::is_recycle_bin_entry_in(&target.path, bin))
                && let Err(error) = crate::filesystem::remove_info_sidecar(&target.path)
            {
                warnings.push(format!(
                    "Deleted \"{}\", but could not remove its Recycle Bin metadata: {error}",
                    target.name
                ));
            }
        }

        if !send_trash_progress(
            result_tx,
            request.token,
            committed.len(),
            committed.get(committed_before),
            &mut last_progress_at,
        ) {
            break;
        }
    }

    for name in run_staged_cleanup(staged) {
        warnings.push(format!(
            "Deleted \"{name}\", but could not reclaim its staged contents"
        ));
    }

    #[cfg(target_os = "macos")]
    if let Err(error) = remove_deleted_restore_origins(&deleted_names) {
        errors.push(format!("Could not update Trash restore metadata: {error}"));
    }

    TrashRunResult {
        committed,
        uncertain_roots,
        errors,
        warnings,
        stopped_early,
    }
}

fn finish_failed_permanent_delete(
    target: &crate::file_operations::TrashTarget,
    subtree: bool,
    delete_error: std::io::Error,
    errors: &mut Vec<String>,
    uncertain_roots: &mut Vec<PathBuf>,
) -> bool {
    match fs::symlink_metadata(&target.path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            errors.push(format!(
                "Could not verify deletion of \"{}\": deletion reported {delete_error}, but the path disappeared",
                target.name
            ));
            uncertain_roots.push(target.path.clone());
            false
        }
        Ok(_) => {
            errors.push(format!(
                "Could not delete \"{}\": {delete_error}",
                target.name
            ));
            if subtree {
                uncertain_roots.push(target.path.clone());
            }
            false
        }
        Err(verification_error) => {
            errors.push(format!(
                "Could not verify deletion of \"{}\" after {delete_error}: {verification_error}",
                target.name
            ));
            uncertain_roots.push(target.path.clone());
            false
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_restore_origins_trash_dir() -> Option<PathBuf> {
    crate::elevated_session::trash_home_dir().map(|home| home.join(".Trash"))
}

#[cfg(any(test, target_os = "macos"))]
fn collect_deleted_restore_origin(
    path: &Path,
    trash_dir: Option<&Path>,
    deleted_names: &mut Vec<String>,
) {
    if trash_dir.is_some_and(|trash_dir| path.parent() == Some(trash_dir))
        && let Some(name) = path.file_name().and_then(|name| name.to_str())
    {
        deleted_names.push(name.to_owned());
    }
}

#[cfg(target_os = "macos")]
fn remove_deleted_restore_origins(names: &[String]) -> Result<(), String> {
    use crate::elevated_session::{InvocationContext, Request};

    if names.is_empty() {
        return Ok(());
    }
    match crate::elevated_session::context() {
        InvocationContext::Normal | InvocationContext::RootSession => {
            let refs = names.iter().map(String::as_str).collect::<Vec<_>>();
            crate::filesystem::remove_restore_origins(&refs);
            Ok(())
        }
        InvocationContext::Elevated(user) => {
            let response = crate::elevated_session::run_as_invoking_user(
                user,
                &Request::RemoveRestoreOrigins(names.to_vec()),
            )?;
            if let Some(error) = response.error {
                return Err(error);
            }
            if let Some(warning) = response.warning {
                return Err(warning);
            }
            if response.completed != names.len() {
                return Err("helper did not remove all restore origins".to_string());
            }
            Ok(())
        }
        InvocationContext::ElevatedUnresolved => Err("could not resolve invoking user".to_string()),
    }
}

/// Returns the path used as a staging area for rename-first directory deletion.
///
/// Uses a PID-scoped subdirectory of the XDG data dir:
/// `~/.local/share/elio/cleanup/{pid}/` on Linux.  Scoping by PID means the
/// startup sweep can identify and reclaim entries from *previous* sessions by
/// checking whether the subdirectory name matches the current PID, with no
/// risk of a false positive from a file whose base name happens to embed the
/// same number.  The parent dir (`cleanup/`) is on the same filesystem as the
/// home trash so `rename(2)` never crosses a device boundary.
fn staging_root_for(data_dir: Option<PathBuf>, effective_uid: u32) -> Option<PathBuf> {
    if effective_uid == 0 {
        return None;
    }
    data_dir.map(|dir| dir.join("elio").join("cleanup"))
}

fn staging_root() -> Option<PathBuf> {
    #[cfg(unix)]
    let effective_uid = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let effective_uid = 1;
    staging_root_for(dirs::data_dir(), effective_uid)
}

fn staging_dir() -> Option<PathBuf> {
    let pid = std::process::id();
    staging_root().map(|root| root.join(pid.to_string()))
}

/// Atomically moves `path` into `staging`, giving it a unique name.
/// Returns `None` if the staging directory cannot be created or the rename
/// fails (e.g. cross-device — should not happen given `staging_dir()`'s
/// placement, but handled defensively).
fn rename_into_staging(path: &Path, staging: &Path) -> Option<PathBuf> {
    fs::create_dir_all(staging).ok()?;
    let base = path.file_name().and_then(|n| n.to_str()).unwrap_or("dir");
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dest = staging.join(format!("{base}-{pid}-{nanos}"));
    fs::rename(path, &dest).ok()?;
    Some(dest)
}

/// Deletes all staged directories using a bounded worker pool.
/// Cap: `min(available_parallelism, 4)`.
///
/// Returns the original names of directories whose hidden staged contents
/// could not be reclaimed. Their original source paths remain committed.
fn run_staged_cleanup(staged: Vec<(String, PathBuf)>) -> Vec<String> {
    if staged.is_empty() {
        return Vec::new();
    }
    let cap = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(4)
        .min(staged.len());

    let (tx, rx) = mpsc::channel::<(String, PathBuf)>();
    let rx = Arc::new(Mutex::new(rx));
    let (err_tx, err_rx) = mpsc::channel::<String>();

    let workers: Vec<_> = (0..cap)
        .map(|_| {
            let rx = Arc::clone(&rx);
            let err_tx = err_tx.clone();
            thread::spawn(move || {
                while let Ok((name, path)) = rx.lock().unwrap().recv() {
                    if let Err(error) = fs::remove_dir_all(&path)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        let _ = err_tx.send(name);
                    }
                }
            })
        })
        .collect();
    drop(err_tx);

    for item in staged {
        let _ = tx.send(item);
    }
    drop(tx);

    for worker in workers {
        let _ = worker.join();
    }

    err_rx.iter().collect()
}

/// Spawns a background thread that sweeps any PID subdirectories left in the
/// staging root from sessions that were killed before cleanup could finish.
/// Best-effort: errors are silently ignored.
pub(in crate::background_jobs) fn sweep_staging_on_startup() {
    let current_pid = std::process::id();
    let Some(cleanup_root) = staging_root() else {
        return;
    };
    // If cleanup_root/{current_pid}/ already exists at startup it must be a
    // leftover from a previous session whose PID the OS reused.  Delete it
    // synchronously now, before this session ever calls rename_into_staging,
    // so the async sweep (which skips the current-pid subdir to avoid racing
    // with live staged deletes) cannot leave it behind.
    let current_pid_dir = cleanup_root.join(current_pid.to_string());
    if current_pid_dir.exists() {
        let _ = fs::remove_dir_all(&current_pid_dir);
    }
    thread::spawn(move || sweep_staging_dir(&cleanup_root, current_pid));
}

/// Sweeps PID subdirectories inside `cleanup_root` that do not match
/// `current_pid` and whose owner process is no longer running.
///
/// Each session writes into `cleanup_root/{pid}/`.  Before deleting a
/// directory whose name is a PID other than `current_pid`, the sweep checks
/// whether a process with that PID still exists.  If it does, the directory
/// belongs to a concurrently running instance and must not be touched.  Only
/// directories whose owning process is confirmed dead are removed.
///
/// The current-pid subdir is skipped entirely: it may be populated by a
/// concurrent permanent delete in this session, and any stale dir with the
/// same PID was already removed synchronously in `sweep_staging_on_startup`.
/// Best-effort: individual entry errors are silently ignored.
fn sweep_staging_dir(cleanup_root: &Path, current_pid: u32) {
    let current_pid_str = current_pid.to_string();
    let Ok(entries) = fs::read_dir(cleanup_root) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == current_pid_str {
            continue;
        }
        // Only remove directories whose owning process is dead.  This prevents
        // one instance from deleting another live instance's staged dirs.
        if let Ok(pid) = name.parse::<u32>()
            && pid_is_alive(pid)
        {
            continue;
        }
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        }
    }
}

/// Returns `true` if a process with `pid` is currently running.
///
/// On Unix, `kill(pid, 0)` probes for process existence without delivering a
/// signal: it returns 0 if the process exists (even if we lack permission to
/// signal it — `EPERM` still means the process is alive).
///
/// On non-Unix platforms, conservatively returns `true` so the sweep never
/// deletes a directory it cannot safely prove is stale.  Those directories
/// will be reclaimed on a future run once the OS has recycled the PID.
#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    // SAFETY: kill(2) is async-signal-safe and has no preconditions beyond a
    // valid pid_t value.  Signal 0 never delivers a signal.
    let ret = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if ret == 0 {
        return true;
    }
    // ESRCH means no such process; any other error (e.g. EPERM) means it exists.
    // Use std::io::Error::last_os_error() to read errno portably across all
    // Unix platforms (Linux, macOS, FreeBSD) rather than a glibc-specific symbol.
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn pid_is_alive(_pid: u32) -> bool {
    true
}

/// Move all targets to the OS trash in a single batched operation.
fn run_trash_batch(
    request: &TrashRequest,
    cancelled: &AtomicBool,
    cancel_token: &AtomicU64,
) -> TrashRunResult {
    if cancelled.load(Ordering::Relaxed) || cancel_token.load(Ordering::Relaxed) == request.token {
        return TrashRunResult {
            committed: Vec::new(),
            uncertain_roots: Vec::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
            stopped_early: true,
        };
    }
    if let Some(error) = request
        .targets
        .iter()
        .find_map(|target| validated_subtree(target).err())
    {
        return TrashRunResult {
            committed: Vec::new(),
            uncertain_roots: Vec::new(),
            errors: vec![error],
            warnings: Vec::new(),
            stopped_early: false,
        };
    }

    let paths = request
        .targets
        .iter()
        .map(|target| target.path.as_path())
        .collect::<Vec<_>>();
    #[cfg(unix)]
    if let Some(result) = trash_as_invoking_user(&paths) {
        return result;
    }

    let (committed, uncertain_roots, errors, warnings) = match trash_with_system_backend(&paths) {
        TrashBatchBackendResult::Completed(committed) => {
            (committed, Vec::new(), Vec::new(), Vec::new())
        }
        #[cfg(any(test, target_os = "macos"))]
        TrashBatchBackendResult::CompletedWithWarning { committed, warning } => {
            (committed, Vec::new(), Vec::new(), vec![warning])
        }
        TrashBatchBackendResult::Failed {
            committed,
            uncertain_roots,
            error,
        } => (committed, uncertain_roots, vec![error], Vec::new()),
    };
    TrashRunResult {
        committed,
        uncertain_roots,
        errors,
        warnings,
        stopped_early: false,
    }
}

#[derive(Debug, Eq, PartialEq)]
enum TrashBatchBackendResult {
    Completed(Vec<TrashCommit>),
    #[cfg(any(test, target_os = "macos"))]
    CompletedWithWarning {
        committed: Vec<TrashCommit>,
        warning: String,
    },
    Failed {
        committed: Vec<TrashCommit>,
        uncertain_roots: Vec<PathBuf>,
        error: String,
    },
}

#[cfg(unix)]
fn trash_as_invoking_user(paths: &[&Path]) -> Option<TrashRunResult> {
    use crate::elevated_session::{InvocationContext, Request};

    match crate::elevated_session::context() {
        InvocationContext::Normal | InvocationContext::RootSession => None,
        InvocationContext::ElevatedUnresolved => Some(TrashRunResult {
            committed: Vec::new(),
            uncertain_roots: Vec::new(),
            errors: vec!["Could not resolve invoking user; nothing was trashed".to_string()],
            warnings: Vec::new(),
            stopped_early: false,
        }),
        InvocationContext::Elevated(user) => {
            let owned = paths.iter().map(|path| (*path).to_path_buf()).collect();
            let response =
                crate::elevated_session::run_as_invoking_user(user, &Request::Trash(owned));
            Some(match response {
                Ok(response) => TrashRunResult {
                    committed: response.committed,
                    uncertain_roots: response.uncertain_roots,
                    errors: response.error.into_iter().collect(),
                    warnings: response.warning.into_iter().collect(),
                    stopped_early: false,
                },
                Err(error) => TrashRunResult {
                    committed: Vec::new(),
                    uncertain_roots: paths.iter().map(|path| (*path).to_path_buf()).collect(),
                    errors: vec![format!("Could not trash items: {error}")],
                    warnings: Vec::new(),
                    stopped_early: false,
                },
            })
        }
    }
}

#[cfg(unix)]
pub(crate) fn run_user_trash_helper(paths: &[PathBuf]) -> crate::elevated_session::Response {
    let refs: Vec<_> = paths.iter().map(PathBuf::as_path).collect();
    let (committed, uncertain_roots, error, warning) = match trash_with_system_backend(&refs) {
        TrashBatchBackendResult::Completed(committed) => (committed, Vec::new(), None, None),
        #[cfg(any(test, target_os = "macos"))]
        TrashBatchBackendResult::CompletedWithWarning { committed, warning } => {
            (committed, Vec::new(), None, Some(warning))
        }
        TrashBatchBackendResult::Failed {
            committed,
            uncertain_roots,
            error,
        } => (committed, uncertain_roots, Some(error), None),
    };
    crate::elevated_session::Response {
        completed: committed.len(),
        error,
        warning,
        committed,
        uncertain_roots,
    }
}

fn trash_with_system_backend(paths: &[&Path]) -> TrashBatchBackendResult {
    #[cfg(target_os = "linux")]
    return trash_with_gio_first(paths);

    #[cfg(target_os = "macos")]
    return trash_with_macos_finder(paths);

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let pending = trash_commits(paths);
        match trash_with_crate(paths) {
            Ok(()) => TrashBatchBackendResult::Completed(pending),
            Err(error) => TrashBatchBackendResult::Failed {
                committed: Vec::new(),
                uncertain_roots: pending.into_iter().map(|commit| commit.source).collect(),
                error,
            },
        }
    }
}

fn trash_commits(paths: &[&Path]) -> Vec<TrashCommit> {
    paths
        .iter()
        .map(|path| TrashCommit {
            source: (*path).to_path_buf(),
            destination: None,
            subtree: fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir()),
        })
        .collect()
}

fn trash_with_crate(paths: &[&Path]) -> Result<(), String> {
    ::trash::delete_all(paths.iter().copied()).map_err(|error| error.to_string())
}

#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TrashEntryIdentity {
    device: u64,
    inode: u64,
}

#[cfg(any(test, target_os = "macos"))]
type TrashSnapshot = HashMap<OsString, TrashEntryIdentity>;

#[cfg(any(test, target_os = "macos"))]
#[derive(Debug, Eq, PartialEq)]
enum TrashNameCorrelationError {
    Missing,
    Ambiguous(usize),
}

/// Correlates one source with the single newly-created Trash entry carrying
/// the same stable filesystem identity. Names are treated as opaque; Finder's
/// collision naming scheme is never parsed or guessed.
#[cfg(any(test, target_os = "macos"))]
fn correlate_trash_name(
    before: &TrashSnapshot,
    after: &TrashSnapshot,
    source: TrashEntryIdentity,
) -> Result<OsString, TrashNameCorrelationError> {
    let mut matches = after
        .iter()
        .filter(|(name, identity)| !before.contains_key(*name) && **identity == source)
        .map(|(name, _)| name.clone());
    let Some(name) = matches.next() else {
        return Err(TrashNameCorrelationError::Missing);
    };
    let additional = matches.count();
    if additional == 0 {
        Ok(name)
    } else {
        Err(TrashNameCorrelationError::Ambiguous(additional + 1))
    }
}

#[cfg(target_os = "macos")]
fn trash_with_macos_finder(paths: &[&Path]) -> TrashBatchBackendResult {
    let mut committed = trash_commits(paths);
    let trash_dir = crate::elevated_session::trash_home_dir().map(|home| home.join(".Trash"));
    let before = trash_dir
        .as_deref()
        .ok_or_else(|| "could not determine the selected user's Trash directory".to_string())
        .and_then(macos_trash_snapshot);
    let source_identities = paths
        .iter()
        .map(|path| {
            macos_file_identity(path)
                .map_err(|error| format!("could not identify {:?} before Trash: {error}", path))
        })
        .collect::<Vec<_>>();

    if let Err(error) = trash_with_crate(paths) {
        return TrashBatchBackendResult::Failed {
            committed: Vec::new(),
            uncertain_roots: committed.into_iter().map(|commit| commit.source).collect(),
            error,
        };
    }

    let mut warnings = Vec::new();
    let mut origins = Vec::new();
    match (trash_dir.as_deref(), before) {
        (_, Err(error)) => warnings.push(error),
        (Some(trash_dir), Ok(before)) => match macos_trash_snapshot(trash_dir) {
            Err(error) => warnings.push(error),
            Ok(after) => {
                for (index, (path, identity)) in paths.iter().zip(source_identities).enumerate() {
                    let identity = match identity {
                        Ok(identity) => identity,
                        Err(error) => {
                            warnings.push(error);
                            continue;
                        }
                    };
                    let actual_name = match correlate_trash_name(&before, &after, identity) {
                        Ok(name) => name,
                        Err(TrashNameCorrelationError::Missing) => {
                            warnings.push(format!("for {:?}: no matching new Trash entry", path));
                            continue;
                        }
                        Err(TrashNameCorrelationError::Ambiguous(count)) => {
                            warnings.push(format!(
                                "for {:?}: {count} matching new Trash entries",
                                path
                            ));
                            continue;
                        }
                    };
                    committed[index].destination = Some(trash_dir.join(&actual_name));
                    let Ok(actual_name) = actual_name.into_string() else {
                        warnings.push(format!("for {:?}: Trash name is not valid UTF-8", path));
                        continue;
                    };
                    origins.push((actual_name, (*path).to_path_buf()));
                }
            }
        },
        (None, Ok(_)) => unreachable!("a snapshot requires a Trash directory"),
    }

    if !origins.is_empty() {
        match crate::filesystem::save_restore_origins_checked(&origins) {
            Ok(rejected) => {
                for path in rejected {
                    warnings.push(format!("for {path:?}: original path is not valid UTF-8"));
                }
            }
            Err(error) => warnings.push(format!("could not save Trash origins: {error}")),
        }
    }

    finish_macos_trash(committed, warnings)
}

#[cfg(any(test, target_os = "macos"))]
fn finish_macos_trash(
    committed: Vec<TrashCommit>,
    warnings: Vec<String>,
) -> TrashBatchBackendResult {
    if warnings.is_empty() {
        TrashBatchBackendResult::Completed(committed)
    } else {
        TrashBatchBackendResult::CompletedWithWarning {
            committed,
            warning: warnings.join("; "),
        }
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn macos_file_identity(path: &Path) -> Result<TrashEntryIdentity, String> {
    use std::os::unix::fs::MetadataExt;

    fs::symlink_metadata(path)
        .map(|metadata| TrashEntryIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
        .map_err(|error| error.to_string())
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn macos_trash_snapshot(trash_dir: &Path) -> Result<TrashSnapshot, String> {
    let entries = match fs::read_dir(trash_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TrashSnapshot::new());
        }
        Err(error) => return Err(format!("could not read {:?}: {error}", trash_dir)),
    };
    let mut snapshot = TrashSnapshot::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("could not read {:?}: {error}", trash_dir))?;
        let identity = macos_file_identity(&entry.path())
            .map_err(|error| format!("could not identify {:?}: {error}", entry.path()))?;
        snapshot.insert(entry.file_name(), identity);
    }
    Ok(snapshot)
}

#[cfg(target_os = "linux")]
#[derive(Debug, Eq, PartialEq)]
enum GioTrashCommandResult {
    Completed,
    Unavailable,
    Failed(String),
}

#[cfg(target_os = "linux")]
fn trash_with_gio_first(paths: &[&Path]) -> TrashBatchBackendResult {
    trash_with_gio_runner(paths, run_gio_trash_command, trash_with_crate)
}

#[cfg(target_os = "linux")]
fn trash_with_gio_runner<G, F>(
    paths: &[&Path],
    mut run_gio: G,
    mut run_fallback: F,
) -> TrashBatchBackendResult
where
    G: FnMut(&[&Path]) -> GioTrashCommandResult,
    F: FnMut(&[&Path]) -> Result<(), String>,
{
    let pending = trash_commits(paths);
    for range in gio_trash_chunks(paths) {
        match run_gio(&paths[range.clone()]) {
            GioTrashCommandResult::Completed => {}
            GioTrashCommandResult::Unavailable => {
                return finish_gio_unavailable_fallback(
                    pending,
                    range.start,
                    "gio trash is not available",
                    |paths| run_fallback(paths),
                );
            }
            GioTrashCommandResult::Failed(error) => {
                return finish_gio_failure_fallback(pending, range, &error, |paths| {
                    run_fallback(paths)
                });
            }
        }
    }
    TrashBatchBackendResult::Completed(pending)
}

#[cfg(target_os = "linux")]
fn finish_gio_unavailable_fallback<F>(
    mut pending: Vec<TrashCommit>,
    remaining_start: usize,
    gio_error: &str,
    mut run_fallback: F,
) -> TrashBatchBackendResult
where
    F: FnMut(&[&Path]) -> Result<(), String>,
{
    let remaining = pending.split_off(remaining_start);
    finish_with_fallback(remaining, pending, Vec::new(), gio_error, |paths| {
        run_fallback(paths)
    })
}

#[cfg(target_os = "linux")]
fn finish_gio_failure_fallback<F>(
    mut pending: Vec<TrashCommit>,
    failed_range: std::ops::Range<usize>,
    gio_error: &str,
    mut run_fallback: F,
) -> TrashBatchBackendResult
where
    F: FnMut(&[&Path]) -> Result<(), String>,
{
    let mut affected = pending.split_off(failed_range.start);
    let untouched = affected.split_off(failed_range.len());
    let mut remaining = Vec::with_capacity(affected.len() + untouched.len());
    let mut uncertain_roots = Vec::new();

    for commit in affected {
        match fs::symlink_metadata(&commit.source) {
            Ok(_) => remaining.push(commit),
            Err(_) => uncertain_roots.push(commit.source),
        }
    }
    remaining.extend(untouched);
    finish_with_fallback(remaining, pending, uncertain_roots, gio_error, |paths| {
        run_fallback(paths)
    })
}

#[cfg(target_os = "linux")]
fn finish_with_fallback<F>(
    remaining: Vec<TrashCommit>,
    mut committed: Vec<TrashCommit>,
    mut uncertain_roots: Vec<PathBuf>,
    gio_error: &str,
    mut run_fallback: F,
) -> TrashBatchBackendResult
where
    F: FnMut(&[&Path]) -> Result<(), String>,
{
    if remaining.is_empty() {
        return if uncertain_roots.is_empty() {
            TrashBatchBackendResult::Completed(committed)
        } else {
            TrashBatchBackendResult::Failed {
                committed,
                uncertain_roots,
                error: format!("Could not verify all trashed items: {gio_error}"),
            }
        };
    }

    let paths = remaining
        .iter()
        .map(|commit| commit.source.as_path())
        .collect::<Vec<_>>();
    match run_fallback(&paths) {
        Ok(()) => {
            committed.extend(remaining);
            if uncertain_roots.is_empty() {
                TrashBatchBackendResult::Completed(committed)
            } else {
                TrashBatchBackendResult::Failed {
                    committed,
                    uncertain_roots,
                    error: format!("Could not verify all trashed items: {gio_error}"),
                }
            }
        }
        Err(fallback_error) => {
            uncertain_roots.extend(remaining.into_iter().map(|commit| commit.source));
            TrashBatchBackendResult::Failed {
                committed,
                uncertain_roots,
                error: format!(
                    "Could not trash all items: {gio_error}; fallback failed: {fallback_error}"
                ),
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn run_gio_trash_command(paths: &[&Path]) -> GioTrashCommandResult {
    if paths.is_empty() {
        return GioTrashCommandResult::Completed;
    }

    let output = Command::new("gio")
        .arg("trash")
        .arg("--")
        .args(paths)
        .stdin(Stdio::null())
        .output();

    match output {
        Ok(output) if output.status.success() => GioTrashCommandResult::Completed,
        Ok(output) => GioTrashCommandResult::Failed(format!(
            "gio trash failed{}",
            command_output_message(&output.stderr, &output.stdout)
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            GioTrashCommandResult::Unavailable
        }
        Err(error) => GioTrashCommandResult::Failed(format!("could not start gio trash: {error}")),
    }
}

#[cfg(target_os = "linux")]
fn command_output_message(stderr: &[u8], stdout: &[u8]) -> String {
    let bytes = if stderr.is_empty() { stdout } else { stderr };
    let text = String::from_utf8_lossy(bytes).trim().to_string();
    if text.is_empty() {
        String::new()
    } else {
        format!(": {text}")
    }
}

#[cfg(target_os = "linux")]
fn gio_trash_chunks(paths: &[&Path]) -> Vec<std::ops::Range<usize>> {
    gio_trash_chunks_with_budget(paths, GIO_TRASH_ARG_BUDGET)
}

#[cfg(target_os = "linux")]
fn gio_trash_chunks_with_budget(paths: &[&Path], budget: usize) -> Vec<std::ops::Range<usize>> {
    if paths.is_empty() {
        return Vec::new();
    }

    let budget = budget.max(GIO_TRASH_COMMAND_OVERHEAD + 1);
    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut used = GIO_TRASH_COMMAND_OVERHEAD;

    for (index, path) in paths.iter().enumerate() {
        let arg_len = gio_trash_arg_len(path);
        if index > start && used + arg_len > budget {
            ranges.push(start..index);
            start = index;
            used = GIO_TRASH_COMMAND_OVERHEAD;
        }
        used += arg_len;
    }

    ranges.push(start..paths.len());
    ranges
}

#[cfg(target_os = "linux")]
fn gio_trash_arg_len(path: &Path) -> usize {
    use std::os::unix::ffi::OsStrExt;

    path.as_os_str().as_bytes().len() + 1
}

/// Send an intermediate permanent-delete result. Plain progress is throttled,
/// but each verified commit is sent immediately so staged cleanup cannot delay
/// its semantic event. Returns `false` if the receiver has been dropped.
fn send_trash_progress(
    result_tx: &mpsc::Sender<JobResult>,
    token: u64,
    completed: usize,
    committed: Option<&TrashCommit>,
    last_progress_at: &mut Option<Instant>,
) -> bool {
    let now = Instant::now();
    let due = committed.is_some()
        || last_progress_at.is_none_or(|t| now.duration_since(t) >= PROGRESS_SEND_INTERVAL);
    if due {
        *last_progress_at = Some(now);
        return result_tx
            .send(JobResult::Trash(TrashBuild {
                token,
                completed,
                done: false,
                stopped_early: false,
                status: None,
                committed: committed.into_iter().cloned().collect(),
                uncertain_roots: Vec::new(),
            }))
            .is_ok();
    }
    true
}

#[cfg(test)]
#[path = "tests/trash_delete.rs"]
mod tests;
