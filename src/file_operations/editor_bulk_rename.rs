use super::FileOperationsState;
use super::bulk_rename::BulkRenameItem;
#[cfg(unix)]
use anyhow::Context;
use anyhow::{Result, bail};
use std::{
    collections::HashSet,
    fs,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(unix)]
pub(crate) struct BulkRenameEditorSession {
    pub(crate) root: PathBuf,
    pub(crate) temp_path: PathBuf,
    pub(crate) expected_temp_owner: Option<libc::uid_t>,
    pub(crate) items: Vec<BulkRenameItem>,
}

pub(crate) struct EditorRenameConfirmOverlay {
    pub(crate) items: Vec<BulkRenameItem>,
    pub(crate) new_names: Vec<String>,
    pub(crate) root: PathBuf,
    pub(crate) scroll: usize,
    pub(crate) confirmed: bool,
    pub(crate) error: Option<String>,
}
#[cfg(unix)]
use std::{
    env,
    io::{Read, Write},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
};

#[cfg(unix)]
const MAX_EDITOR_RENAME_BYTES: u64 = 1024 * 1024;

#[cfg(unix)]
pub(crate) struct EditorBulkRenameLaunch {
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
    pub(crate) session: BulkRenameEditorSession,
}

#[cfg(unix)]
pub(crate) enum EditorRenameReview {
    Ready,
    Status(String),
}

pub(crate) struct BulkRenameCompletion {
    pub(crate) changed_old_paths: Vec<PathBuf>,
    pub(crate) duplicate_rename_pairs: Vec<(PathBuf, PathBuf)>,
    pub(crate) reselect_path: Option<PathBuf>,
    pub(crate) status: String,
    pub(crate) settled_renames: Vec<RenameOp>,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct BulkRenameFailure {
    pub(crate) status: String,
    pub(crate) reconciliation_roots: Vec<PathBuf>,
}

impl std::fmt::Display for BulkRenameFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.status)
    }
}

impl std::error::Error for BulkRenameFailure {}

impl FileOperationsState {
    pub(crate) fn editor_rename_confirm_overlay_mut(
        &mut self,
    ) -> Option<&mut EditorRenameConfirmOverlay> {
        self.editor_rename_confirm.as_mut()
    }

    #[cfg(unix)]
    pub(crate) fn prepare_editor_bulk_rename(
        &mut self,
        selected_paths: Vec<PathBuf>,
    ) -> Result<EditorBulkRenameLaunch> {
        let root = common_root(&selected_paths);
        let rows = selected_paths
            .iter()
            .map(|path| {
                path.strip_prefix(&root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        let invoking_user = editor_temp_owner(crate::elevated_session::context())?;
        let expected_temp_owner = invoking_user.map(|(uid, _)| uid);
        let temp_path = create_temp_file(&rows, invoking_user)?;
        let (program, mut args) = editor_command();
        args.push(temp_path.to_string_lossy().into_owned());

        self.close_rename_overlays();
        Ok(EditorBulkRenameLaunch {
            program,
            args,
            session: BulkRenameEditorSession {
                root,
                temp_path,
                expected_temp_owner,
                items: selected_paths
                    .into_iter()
                    .map(bulk_rename_item_from_path)
                    .collect(),
            },
        })
    }

    #[cfg(unix)]
    pub(crate) fn finish_editor_bulk_rename(
        &mut self,
        session: BulkRenameEditorSession,
        launch_result: std::io::Result<std::process::ExitStatus>,
    ) -> Result<EditorRenameReview> {
        let BulkRenameEditorSession {
            root,
            temp_path,
            expected_temp_owner,
            items,
        } = session;

        let result = (|| -> Result<EditorRenameReview> {
            match launch_result {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    return Ok(EditorRenameReview::Status(format!(
                        "Editor exited with {status}"
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(EditorRenameReview::Status("Editor not found".to_string()));
                }
                Err(error) => {
                    return Ok(EditorRenameReview::Status(format!(
                        "Could not run editor: {error}"
                    )));
                }
            }

            let edited = read_editor_rename_file(&temp_path, expected_temp_owner)
                .with_context(|| format!("failed to read {}", temp_path.display()))?;
            let mut new_rows: Vec<String> = edited.lines().map(str::to_owned).collect();
            if edited.ends_with('\n') && new_rows.last().is_some_and(String::is_empty) {
                new_rows.pop();
            }

            if new_rows.len() != items.len() {
                return Ok(EditorRenameReview::Status(format!(
                    "Editor rename aborted: expected {} line{}, got {}",
                    items.len(),
                    if items.len() == 1 { "" } else { "s" },
                    new_rows.len()
                )));
            }

            let original_rows = items
                .iter()
                .map(|item| {
                    item.path
                        .strip_prefix(&root)
                        .unwrap_or(&item.path)
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>();
            if new_rows == original_rows {
                return Ok(EditorRenameReview::Status("No files renamed".to_string()));
            }

            match build_rename_plan(&items, &new_rows, Some(&root)) {
                Ok(plan) if plan.is_empty() => {
                    Ok(EditorRenameReview::Status("No files renamed".to_string()))
                }
                Ok(_) => {
                    self.editor_rename_confirm = Some(EditorRenameConfirmOverlay {
                        items,
                        new_names: new_rows,
                        root,
                        scroll: 0,
                        confirmed: true,
                        error: None,
                    });
                    Ok(EditorRenameReview::Ready)
                }
                Err(errors) => Ok(EditorRenameReview::Status(editor_validation_status(
                    &errors,
                ))),
            }
        })();

        let _ = fs::remove_file(&temp_path);
        result
    }

    pub(crate) fn prepare_bulk_rename_plan(&mut self) -> Option<Vec<RenameOp>> {
        prepare_bulk_rename_overlay(&mut self.bulk_rename)
    }

    pub(crate) fn apply_prepared_bulk_rename(
        &mut self,
        plan: Vec<RenameOp>,
    ) -> std::result::Result<BulkRenameCompletion, BulkRenameFailure> {
        let Some(current) = self.prepare_bulk_rename_plan() else {
            let reason = self
                .bulk_rename
                .as_ref()
                .and_then(|overlay| overlay.line_errors.get(overlay.cursor_line))
                .and_then(Option::as_ref)
                .cloned()
                .unwrap_or_else(|| "Rename changed during safety check; review and retry".into());
            return Err(rename_failure(reason, Vec::new()));
        };
        if current != plan {
            return Err(rename_failure(
                "Rename changed during safety check; review and retry".into(),
                Vec::new(),
            ));
        }
        let completion = apply_rename_plan(plan)?;
        self.bulk_rename = None;
        Ok(completion)
    }

    pub(crate) fn prepare_editor_rename_plan(
        &self,
    ) -> std::result::Result<Option<Vec<RenameOp>>, String> {
        let Some(overlay) = &self.editor_rename_confirm else {
            return Ok(None);
        };
        build_rename_plan(&overlay.items, &overlay.new_names, Some(&overlay.root))
            .map(Some)
            .map_err(|errors| editor_validation_status(&errors))
    }

    pub(crate) fn apply_prepared_editor_rename(
        &mut self,
        plan: Vec<RenameOp>,
    ) -> std::result::Result<BulkRenameCompletion, BulkRenameFailure> {
        match self.prepare_editor_rename_plan() {
            Ok(Some(current)) if current == plan => {}
            Err(error) => return Err(rename_failure(error, Vec::new())),
            _ => {
                return Err(rename_failure(
                    "Rename changed during safety check; review and retry".into(),
                    Vec::new(),
                ));
            }
        }
        let completion = apply_rename_plan(plan)?;
        self.editor_rename_confirm = None;
        Ok(completion)
    }

    #[cfg(unix)]
    fn close_rename_overlays(&mut self) {
        self.create = None;
        self.rename = None;
        self.trash = None;
        self.restore = None;
        self.bulk_rename = None;
        self.editor_rename_confirm = None;
    }
}

pub(super) fn prepare_bulk_rename_overlay(
    overlay: &mut Option<super::bulk_rename::BulkRenameOverlay>,
) -> Option<Vec<RenameOp>> {
    let rename = overlay.as_mut()?;
    match build_rename_plan(&rename.items, &rename.new_names, rename.root.as_deref()) {
        Ok(ops) => Some(ops),
        Err(errors) => {
            if let Some(error_line) = errors.iter().position(Option::is_some) {
                rename.line_errors = errors;
                rename.cursor_line = error_line;
                rename.cursor_col = rename
                    .cursor_col
                    .min(rename.new_names[error_line].chars().count());
                rename.preferred_col = rename.cursor_col;
            }
            None
        }
    }
}

fn apply_rename_plan(
    ops: Vec<RenameOp>,
) -> std::result::Result<BulkRenameCompletion, BulkRenameFailure> {
    let applied = apply_rename_ops(&ops)?;
    let status = rename_status(&ops, &applied);
    Ok(BulkRenameCompletion {
        changed_old_paths: ops.iter().map(|op| op.old_path.clone()).collect(),
        duplicate_rename_pairs: ops
            .iter()
            .map(|op| (op.old_path.clone(), op.new_path.clone()))
            .collect(),
        reselect_path: applied.last_new_path,
        status,
        settled_renames: ops,
    })
}

fn editor_validation_status(errors: &[Option<String>]) -> String {
    errors
        .iter()
        .enumerate()
        .find_map(|(index, error)| {
            error
                .as_ref()
                .map(|error| format!("Editor rename aborted: line {}: {}", index + 1, error))
        })
        .unwrap_or_else(|| "Editor rename aborted".to_string())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RenameOp {
    pub(crate) old_path: PathBuf,
    original_label: String,
    new_label: String,
    pub(crate) new_path: PathBuf,
    pub(crate) affects_subtree: bool,
}

#[derive(Debug, Default)]
struct AppliedRenames {
    renamed: usize,
    last_new_path: Option<PathBuf>,
}

struct StagedRename<'a> {
    op: &'a RenameOp,
    temp_path: PathBuf,
    temp_dir: PathBuf,
}

fn build_rename_plan(
    items: &[BulkRenameItem],
    new_names: &[String],
    root: Option<&Path>,
) -> std::result::Result<Vec<RenameOp>, Vec<Option<String>>> {
    let count = items.len();
    let mut errors = vec![None; count];
    if new_names.len() != count {
        if !errors.is_empty() {
            errors[0] = Some(format!(
                "Expected {} name{}, got {}",
                count,
                if count == 1 { "" } else { "s" },
                new_names.len()
            ));
        }
        return Err(errors);
    }

    let renaming_paths: HashSet<&Path> = items.iter().map(|item| item.path.as_path()).collect();
    let mut seen_new_paths = HashSet::new();
    let mut ops = Vec::with_capacity(count);

    for (index, (item, new_name)) in items.iter().zip(new_names.iter()).enumerate() {
        let new_name = normalized_new_name(new_name, root);
        let target = match target_path(item, new_name, root) {
            Ok(path) => path,
            Err(message) => {
                errors[index] = Some(message);
                continue;
            }
        };
        let metadata = match fs::symlink_metadata(&item.path) {
            Ok(metadata) => metadata,
            Err(error) => {
                errors[index] = Some(format!("Could not inspect source: {error}"));
                continue;
            }
        };
        let affects_subtree = metadata.file_type().is_dir();
        let target_exists = match path_entry_exists(&target) {
            Ok(exists) => exists,
            Err(error) => {
                errors[index] = Some(format!("Could not inspect destination: {error}"));
                continue;
            }
        };
        let error = if !seen_new_paths.insert(target.clone()) {
            Some(format!("\"{}\" appears more than once", new_name))
        } else if affects_subtree && target.starts_with(&item.path) && target != item.path {
            Some("Cannot move a folder inside itself".into())
        } else if target.parent().is_some_and(|parent| !parent.is_dir()) {
            Some("Destination folder does not exist".into())
        } else if target_exists && !renaming_paths.contains(target.as_path()) {
            Some(format!("\"{}\" already exists", new_name))
        } else {
            None
        };
        if let Some(message) = error {
            errors[index] = Some(message);
        } else if target != item.path {
            ops.push(RenameOp {
                old_path: item.path.clone(),
                original_label: display_label(item, root),
                new_label: new_name.to_string(),
                new_path: target,
                affects_subtree,
            });
        }
    }
    if errors.iter().any(Option::is_some) {
        Err(errors)
    } else {
        Ok(ops)
    }
}

fn normalized_new_name<'a>(new_name: &'a str, root: Option<&Path>) -> &'a str {
    if root.is_some() {
        new_name
    } else {
        new_name.trim()
    }
}

fn target_path(
    item: &BulkRenameItem,
    new_name: &str,
    root: Option<&Path>,
) -> std::result::Result<PathBuf, String> {
    if new_name.is_empty() {
        return Err("Name cannot be empty".to_string());
    }

    if let Some(root) = root {
        validate_relative_path(new_name)?;
        return Ok(root.join(new_name));
    }

    if new_name.contains('/') || (cfg!(windows) && new_name.contains('\\')) {
        return Err("Name cannot contain a path separator".to_string());
    }
    Ok(renamed_path(&item.path, new_name))
}

fn validate_relative_path(value: &str) -> std::result::Result<(), String> {
    let path = Path::new(value);
    if path.is_absolute() {
        return Err("Path must be relative".to_string());
    }
    let mut saw_component = false;
    for component in path.components() {
        match component {
            Component::Normal(part) if !part.is_empty() => saw_component = true,
            _ => return Err("Path cannot contain . or ..".to_string()),
        }
    }
    if saw_component {
        Ok(())
    } else {
        Err("Name cannot be empty".to_string())
    }
}

fn path_entry_exists(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn revalidate_rename_ops(ops: &[RenameOp]) -> std::result::Result<(), BulkRenameFailure> {
    let sources: HashSet<&Path> = ops.iter().map(|op| op.old_path.as_path()).collect();
    for op in ops {
        let metadata = fs::symlink_metadata(&op.old_path).map_err(|error| {
            rename_failure(
                format!("Could not rename \"{}\": {error}", op.original_label),
                Vec::new(),
            )
        })?;
        if metadata.file_type().is_dir() != op.affects_subtree {
            return Err(rename_failure(
                format!("Could not rename \"{}\": source changed", op.original_label),
                Vec::new(),
            ));
        }
        if op.new_path.parent().is_some_and(|parent| !parent.is_dir()) {
            return Err(rename_failure(
                "Destination folder does not exist".into(),
                Vec::new(),
            ));
        }
        let destination_exists = path_entry_exists(&op.new_path).map_err(|error| {
            rename_failure(
                format!("Could not inspect destination: {error}"),
                Vec::new(),
            )
        })?;
        if destination_exists && !sources.contains(op.new_path.as_path()) {
            return Err(rename_failure(
                format!("\"{}\" already exists", op.new_label),
                Vec::new(),
            ));
        }
    }
    Ok(())
}

fn apply_rename_ops(ops: &[RenameOp]) -> std::result::Result<AppliedRenames, BulkRenameFailure> {
    revalidate_rename_ops(ops)?;
    if ops.is_empty() {
        return Ok(AppliedRenames::default());
    }

    let mut staged = Vec::with_capacity(ops.len());
    for (index, op) in ops.iter().enumerate() {
        let temp_dir = match unique_temp_sibling_dir(&op.old_path, index) {
            Ok(path) => path,
            Err(error) => {
                let mut roots = Vec::new();
                rollback_staged(&staged, &mut roots);
                return Err(rename_failure(error.to_string(), roots));
            }
        };
        let temp_path = temp_dir.join(path_name(&op.old_path));
        if let Err(error) = fs::rename(&op.old_path, &temp_path) {
            let mut roots = Vec::new();
            rollback_staged(&staged, &mut roots);
            let _ = fs::remove_dir(&temp_dir);
            return Err(rename_failure(
                format!("Could not rename \"{}\": {error}", op.original_label),
                roots,
            ));
        }
        staged.push(StagedRename {
            op,
            temp_path,
            temp_dir,
        });
    }

    let mut applied = AppliedRenames::default();
    let mut applied_ops: Vec<&RenameOp> = Vec::with_capacity(ops.len());
    for staged_rename in &staged {
        let op = staged_rename.op;
        if let Err(error) = fs::rename(&staged_rename.temp_path, &op.new_path) {
            let mut roots = Vec::new();
            rollback_applied(&applied_ops, &mut roots);
            rollback_staged_remaining(&staged, applied_ops.len(), &mut roots);
            return Err(rename_failure(
                format!("Could not rename \"{}\": {error}", op.original_label),
                roots,
            ));
        }
        let _ = fs::remove_dir(&staged_rename.temp_dir);
        applied_ops.push(op);
        applied.renamed += 1;
        applied.last_new_path = Some(op.new_path.clone());
    }
    Ok(applied)
}

fn rollback_rename(from: &Path, to: &Path) -> bool {
    matches!(path_entry_exists(to), Ok(false)) && fs::rename(from, to).is_ok()
}

fn rollback_staged(staged: &[StagedRename<'_>], roots: &mut Vec<PathBuf>) {
    for staged_rename in staged.iter().rev() {
        if !rollback_rename(&staged_rename.temp_path, &staged_rename.op.old_path) {
            push_reconciliation_roots(staged_rename.op, roots);
        }
        let _ = fs::remove_dir(&staged_rename.temp_dir);
    }
}

fn rollback_staged_remaining(staged: &[StagedRename<'_>], start: usize, roots: &mut Vec<PathBuf>) {
    for staged_rename in staged.iter().skip(start).rev() {
        if !rollback_rename(&staged_rename.temp_path, &staged_rename.op.old_path) {
            push_reconciliation_roots(staged_rename.op, roots);
        }
        let _ = fs::remove_dir(&staged_rename.temp_dir);
    }
}

fn rollback_applied(applied: &[&RenameOp], roots: &mut Vec<PathBuf>) {
    for op in applied.iter().rev() {
        if !rollback_rename(&op.new_path, &op.old_path) {
            push_reconciliation_roots(op, roots);
        }
    }
}

fn push_reconciliation_roots(op: &RenameOp, roots: &mut Vec<PathBuf>) {
    for path in [&op.old_path, &op.new_path] {
        let root = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(path);
        if !roots.iter().any(|existing| existing == root) {
            roots.push(root.to_path_buf());
        }
    }
}

fn rename_failure(status: String, reconciliation_roots: Vec<PathBuf>) -> BulkRenameFailure {
    let status = if reconciliation_roots.is_empty() {
        status
    } else {
        format!("{status}; some paths could not be restored")
    };
    BulkRenameFailure {
        status,
        reconciliation_roots,
    }
}

fn unique_temp_sibling_dir(path: &Path, index: usize) -> Result<PathBuf> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    for attempt in 0..1000usize {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let candidate = parent.join(format!(
            ".elio-rename-{}-{now}-{index}-{attempt}",
            std::process::id()
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700));
                }
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    bail!(
        "Could not create temporary rename path for {}",
        path.display()
    )
}

fn rename_status(ops: &[RenameOp], applied: &AppliedRenames) -> String {
    match applied.renamed {
        0 => "No files renamed".to_string(),
        1 => {
            let op = ops.first().expect("single rename op should exist");
            format!("Renamed \"{}\" → \"{}\"", op.original_label, op.new_label)
        }
        n => format!("Renamed {} items", n),
    }
}

fn display_label(item: &BulkRenameItem, root: Option<&Path>) -> String {
    root.and_then(|root| item.path.strip_prefix(root).ok())
        .unwrap_or_else(|| Path::new(&item.original_name))
        .to_string_lossy()
        .into_owned()
}

#[cfg(unix)]
fn bulk_rename_item_from_path(path: PathBuf) -> BulkRenameItem {
    let original_name = path_name(&path);
    let is_dir = path.is_dir();
    BulkRenameItem {
        path,
        original_name,
        is_dir,
    }
}

fn path_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

fn renamed_path(path: &Path, new_name: &str) -> PathBuf {
    path.parent()
        .map(|parent| parent.join(new_name))
        .unwrap_or_else(|| PathBuf::from(new_name))
}

#[cfg(any(test, unix))]
fn common_root(paths: &[PathBuf]) -> PathBuf {
    let mut components: Vec<_> = paths
        .first()
        .and_then(|path| path.parent())
        .map(|path| path.components().collect::<Vec<_>>())
        .unwrap_or_default();

    for path in paths.iter().skip(1) {
        let parent_components: Vec<_> = path
            .parent()
            .map(|parent| parent.components().collect())
            .unwrap_or_default();
        let common_len = components
            .iter()
            .zip(parent_components.iter())
            .take_while(|(a, b)| a == b)
            .count();
        components.truncate(common_len);
    }

    let mut root = PathBuf::new();
    for component in components {
        root.push(component.as_os_str());
    }
    if root.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        root
    }
}

#[cfg(unix)]
fn editor_temp_owner(
    context: &crate::elevated_session::InvocationContext,
) -> Result<Option<(libc::uid_t, libc::gid_t)>> {
    match context {
        crate::elevated_session::InvocationContext::Normal
        | crate::elevated_session::InvocationContext::RootSession => Ok(None),
        crate::elevated_session::InvocationContext::Elevated(user) => {
            Ok(Some((user.uid, user.gid)))
        }
        crate::elevated_session::InvocationContext::ElevatedUnresolved => {
            bail!("could not resolve invoking user")
        }
    }
}

#[cfg(unix)]
fn create_temp_file(
    rows: &[String],
    invoking_user: Option<(libc::uid_t, libc::gid_t)>,
) -> Result<PathBuf> {
    let base = if invoking_user.is_some() {
        PathBuf::from("/tmp")
    } else {
        env::temp_dir()
    };
    for attempt in 0..1000u32 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = base.join(format!(
            "elio-bulk-rename-{}-{now}-{attempt}.txt",
            std::process::id()
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        if invoking_user.is_some() {
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                let result = (|| -> Result<()> {
                    file.write_all(rows.join("\n").as_bytes())?;
                    file.write_all(b"\n")?;
                    if let Some((uid, gid)) = invoking_user {
                        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
                            return Err(std::io::Error::last_os_error().into());
                        }
                        if unsafe { libc::fchown(file.as_raw_fd(), uid, gid) } != 0 {
                            return Err(std::io::Error::last_os_error().into());
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    bail!("Could not create temporary rename file")
}

#[cfg(unix)]
fn read_editor_rename_file(path: &Path, expected_owner: Option<libc::uid_t>) -> Result<String> {
    let Some(expected_owner) = expected_owner else {
        return Ok(fs::read_to_string(path)?);
    };

    use std::os::unix::fs::MetadataExt;

    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("edited rename document is not a regular file");
    }
    if metadata.uid() != expected_owner {
        bail!("edited rename document has unexpected owner");
    }
    if metadata.mode() & 0o022 != 0 {
        bail!("edited rename document is writable by another user");
    }
    if metadata.len() > MAX_EDITOR_RENAME_BYTES {
        bail!("edited rename document is too large");
    }

    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_EDITOR_RENAME_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_EDITOR_RENAME_BYTES {
        bail!("edited rename document is too large");
    }
    String::from_utf8(bytes).context("edited rename document is not valid UTF-8")
}

#[cfg(unix)]
fn editor_command() -> (String, Vec<String>) {
    for key in ["VISUAL", "EDITOR"] {
        if let Some(value) =
            crate::elevated_session::env_var(key).and_then(|value| value.into_string().ok())
        {
            let tokens = crate::opening::tokenize_command(&value);
            if let Some((program, args)) = split_program_args(tokens) {
                return (program, args);
            }
        }
    }
    ("vi".to_string(), Vec::new())
}

#[cfg(unix)]
fn split_program_args(tokens: Vec<String>) -> Option<(String, Vec<String>)> {
    let mut tokens = tokens.into_iter();
    let program = tokens.next()?;
    Some((program, tokens.collect()))
}

#[cfg(test)]
#[path = "tests/editor_bulk_rename_unit.rs"]
mod tests;

impl FileOperationsState {
    pub fn editor_rename_confirm_is_open(&self) -> bool {
        self.editor_rename_confirm.is_some()
    }

    pub fn editor_rename_confirm_count(&self) -> usize {
        self.editor_rename_confirm
            .as_ref()
            .map_or(0, |overlay| overlay.items.len())
    }

    pub fn editor_rename_confirm_scroll(&self) -> usize {
        self.editor_rename_confirm
            .as_ref()
            .map_or(0, |overlay| overlay.scroll)
    }

    pub fn editor_rename_confirm_row(&self, index: usize) -> Option<(String, String)> {
        let overlay = self.editor_rename_confirm.as_ref()?;
        let item = overlay.items.get(index)?;
        let old = item
            .path
            .strip_prefix(&overlay.root)
            .unwrap_or(&item.path)
            .to_string_lossy()
            .into_owned();
        let new = overlay.new_names.get(index)?.clone();
        Some((old, new))
    }

    pub fn editor_rename_confirm_title(&self) -> String {
        match self.editor_rename_confirm_count() {
            1 => "Confirm rename?".to_string(),
            count => format!("Confirm {count} renames?"),
        }
    }

    pub fn editor_rename_confirmed(&self) -> bool {
        self.editor_rename_confirm
            .as_ref()
            .is_some_and(|overlay| overlay.confirmed)
    }

    pub fn editor_rename_confirm_error(&self) -> Option<&str> {
        self.editor_rename_confirm
            .as_ref()
            .and_then(|overlay| overlay.error.as_deref())
    }

    pub(crate) fn dismiss_editor_rename_confirm(&mut self) {
        self.editor_rename_confirm = None;
    }

    pub(crate) fn scroll_editor_rename_confirm(&mut self, delta: isize) {
        if let Some(overlay) = &mut self.editor_rename_confirm {
            let max_scroll = overlay.items.len().saturating_sub(1);
            overlay.scroll = overlay.scroll.saturating_add_signed(delta).min(max_scroll);
        }
    }
}
