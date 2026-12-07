use super::*;
use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};

fn temp_path(label: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("elio-paste-{label}-{unique}"))
}

#[test]
fn duplicate_plain_name_uses_underscore_suffixes() {
    let dir = temp_path("plain");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("example"), "data").expect("failed to write source");
    assert_eq!(
        unique_dest(&dir, "example".as_ref(), None),
        dir.join("example_1")
    );
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[test]
fn duplicate_original_skips_to_next_available_suffix() {
    let dir = temp_path("next-available");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("example"), "base").expect("failed to write base file");
    fs::write(dir.join("example_1"), "copy").expect("failed to write suffixed file");
    assert_eq!(
        unique_dest(&dir, "example".as_ref(), None),
        dir.join("example_2")
    );
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[test]
fn duplicate_suffixed_name_stays_literal() {
    let dir = temp_path("nested-suffix");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("aur_1"), "report").expect("failed to write source");
    assert_eq!(
        unique_dest(&dir, "aur_1".as_ref(), None),
        dir.join("aur_1_1")
    );
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[test]
fn duplicate_suffixed_name_with_extension_stays_literal() {
    let dir = temp_path("nested-suffix-ext");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("aur_1.txt"), "copy").expect("failed to write source");
    assert_eq!(
        unique_dest(&dir, "aur_1.txt".as_ref(), None),
        dir.join("aur_1_1.txt")
    );
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[test]
fn copy_recursive_refuses_directory_into_itself() {
    let root = temp_path("copy-into-self");
    let source = root.join("source");
    let dest = source.join("source");
    fs::create_dir_all(&source).expect("failed to create source dir");
    fs::write(source.join("file.txt"), "data").expect("failed to write source file");
    let error = copy_recursive(&source, &dest, false).expect_err("copy should be rejected");
    assert!(
        error
            .to_string()
            .contains("Cannot paste a folder into itself"),
        "unexpected error: {error}"
    );
    assert!(!dest.exists());
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

#[test]
fn source_contains_destination_only_blocks_directory_descendants() {
    let root = temp_path("source-dest-check");
    let source_dir = root.join("source");
    let source_file = root.join("file.txt");
    fs::create_dir_all(&source_dir).expect("failed to create source dir");
    fs::write(&source_file, "data").expect("failed to write source file");
    assert!(source_contains_destination(
        &source_dir,
        &source_dir.join("child")
    ));
    assert!(!source_contains_destination(
        &source_dir,
        &root.join("source_copy")
    ));
    assert!(!source_contains_destination(
        &source_file,
        &source_file.join("child")
    ));
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

#[test]
fn copy_recursive_does_not_overwrite_existing_destination_entry() {
    let root = temp_path("exclusive-copy");
    let source = root.join("source.txt");
    let destination_dir = root.join("destination");
    let destination = destination_dir.join("source.txt");
    fs::create_dir_all(&destination_dir).unwrap();
    fs::write(&source, "source").unwrap();
    fs::write(&destination, "bystander").unwrap();

    assert!(copy_recursive(&source, &destination, false).is_err());
    assert_eq!(fs::read_to_string(source).unwrap(), "source");
    assert_eq!(fs::read_to_string(destination).unwrap(), "bystander");
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn copy_recursive_for_move_keeps_symlinks_and_folder_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let root = temp_path("move-links");
    let source = root.join("source");
    let dest = root.join("dest");
    fs::create_dir_all(source.join("private")).expect("failed to create source dir");
    fs::write(source.join("real.txt"), "data").expect("failed to write source file");
    symlink("real.txt", source.join("link")).expect("failed to create symlink");
    fs::set_permissions(source.join("private"), fs::Permissions::from_mode(0o700))
        .expect("failed to set permissions");

    copy_recursive(&source, &dest, true).expect("copy should succeed");

    assert_eq!(
        fs::read_link(dest.join("link")).expect("link should stay a symlink"),
        PathBuf::from("real.txt")
    );
    let mode = fs::metadata(dest.join("private"))
        .expect("private dir should exist")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

fn cut_request(paths: Vec<PathBuf>, dest_dir: PathBuf, destinations: Vec<PathBuf>) -> PasteRequest {
    PasteRequest {
        token: 1,
        dest_dir,
        paths,
        op: ClipOp::Cut,
        origin: PasteOrigin::Clipboard,
        planned_destinations: Some(destinations.into_iter().map(Some).collect()),
        queued: false,
    }
}

fn run_test_paste(request: &PasteRequest) -> PasteRunResult {
    let (sender, receiver) = mpsc::channel();
    let result = run_paste(
        request,
        &sender,
        &AtomicBool::new(false),
        &AtomicU64::new(0),
    );
    let progress: Vec<_> = receiver
        .try_iter()
        .map(|message| match message {
            JobResult::Paste(build) => build,
            _ => panic!("worker sent another job result"),
        })
        .collect();
    assert!(progress.iter().all(|build| {
        !build.done && build.committed.is_empty() && build.uncertain_roots.is_empty()
    }));
    result
}

#[test]
fn cut_reports_only_verified_partial_moves() {
    let root = temp_path("partial-outcomes");
    let sources = root.join("sources");
    let destination = root.join("destination");
    let moved_source = sources.join("moved");
    let blocked_source = sources.join("blocked.txt");
    let no_op = destination.join("already-here.txt");
    let moved_destination = destination.join("moved");
    let blocked_destination = destination.join("blocked.txt");
    fs::create_dir_all(&moved_source).unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(moved_source.join("child.txt"), "data").unwrap();
    fs::write(&blocked_source, "source").unwrap();
    fs::write(&blocked_destination, "occupied").unwrap();
    fs::write(&no_op, "same").unwrap();
    let request = cut_request(
        vec![moved_source.clone(), no_op.clone(), blocked_source.clone()],
        destination.clone(),
        vec![moved_destination.clone(), no_op, blocked_destination],
    );
    let result = run_test_paste(&request);
    assert_eq!(result.completed, 1);
    assert_eq!(result.already_here, 1);
    assert_eq!(result.errors.len(), 1);
    assert_eq!(
        result.committed,
        vec![PasteCommit {
            source: moved_source.clone(),
            destination: moved_destination.clone(),
            subtree: true,
        }]
    );
    assert!(result.uncertain_roots.is_empty());
    assert!(!moved_source.exists() && moved_destination.join("child.txt").exists());
    assert!(blocked_source.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn changed_cut_destination_stops_later_items_after_verified_success() {
    let root = temp_path("changed-destination");
    let sources = root.join("sources");
    let destination_dir = root.join("destination");
    let first = sources.join("first.txt");
    let changed = sources.join("changed.txt");
    let later = sources.join("later.txt");
    let first_destination = destination_dir.join("first.txt");
    let changed_destination = destination_dir.join("changed.txt");
    let later_destination = destination_dir.join("later.txt");
    fs::create_dir_all(&sources).unwrap();
    fs::create_dir_all(&destination_dir).unwrap();
    fs::write(&first, "first").unwrap();
    fs::write(&changed, "changed source").unwrap();
    fs::write(&later, "later").unwrap();
    let request = cut_request(
        vec![first.clone(), changed.clone(), later.clone()],
        destination_dir,
        vec![
            first_destination.clone(),
            changed_destination.clone(),
            later_destination.clone(),
        ],
    );
    let (sender, _receiver) = mpsc::channel();
    let mut move_calls = 0;

    let result = run_paste_with(
        &request,
        &sender,
        &AtomicBool::new(false),
        &AtomicU64::new(0),
        |src, dest, subtree| {
            move_calls += 1;
            let result = move_cut_entry(src, dest, subtree);
            if result.is_ok() {
                assert!(!src.exists() && dest.exists());
                fs::write(&changed_destination, "bystander").unwrap();
            }
            result
        },
    );

    assert_eq!(move_calls, 1);
    assert_eq!(result.completed, 1);
    assert_eq!(result.errors.len(), 1);
    assert_eq!(result.destination_paths, vec![first_destination.clone()]);
    assert_eq!(
        result.committed,
        vec![PasteCommit {
            source: first.clone(),
            destination: first_destination.clone(),
            subtree: false,
        }]
    );
    assert!(!first.exists());
    assert_eq!(fs::read_to_string(first_destination).unwrap(), "first");
    assert_eq!(fs::read_to_string(changed).unwrap(), "changed source");
    assert_eq!(
        fs::read_to_string(changed_destination).unwrap(),
        "bystander"
    );
    assert_eq!(fs::read_to_string(later).unwrap(), "later");
    assert!(!later_destination.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_cross_device_copy_preserves_racing_bystander_and_reports_roots() {
    let root = temp_path("racing-bystander");
    let source_dir = root.join("sources");
    let destination_dir = root.join("destination");
    let source = source_dir.join("report.txt");
    let destination = destination_dir.join("report.txt");
    fs::create_dir_all(&source_dir).unwrap();
    fs::create_dir_all(&destination_dir).unwrap();
    fs::write(&source, "report").unwrap();
    let request = cut_request(
        vec![source.clone()],
        destination_dir.clone(),
        vec![destination.clone()],
    );
    let (sender, _receiver) = mpsc::channel();

    let result = run_paste_with(
        &request,
        &sender,
        &AtomicBool::new(false),
        &AtomicU64::new(0),
        |src, dest, subtree| {
            fs::create_dir(dest).unwrap();
            fs::write(dest.join("bystander.txt"), "bystander").unwrap();
            move_across_devices_with(src, dest, subtree, |_, _| -> std::io::Result<()> {
                panic!("an exclusive copy must not try to remove its source")
            })
        },
    );

    assert_eq!(result.completed, 0);
    assert_eq!(result.errors.len(), 1);
    assert!(result.committed.is_empty() && result.destination_paths.is_empty());
    assert_eq!(result.uncertain_roots, vec![source_dir, destination_dir]);
    assert_eq!(fs::read_to_string(source).unwrap(), "report");
    assert_eq!(
        fs::read_to_string(destination.join("bystander.txt")).unwrap(),
        "bystander"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn copied_source_removal_failure_is_uncertain_not_committed() {
    let root = temp_path("source-removal-failure");
    let source_dir = root.join("sources");
    let destination_dir = root.join("destination");
    let source = source_dir.join("report.txt");
    let destination = destination_dir.join("report.txt");
    fs::create_dir_all(&source_dir).unwrap();
    fs::create_dir_all(&destination_dir).unwrap();
    fs::write(&source, "report").unwrap();
    let request = cut_request(
        vec![source.clone()],
        destination_dir.clone(),
        vec![destination.clone()],
    );
    let (sender, receiver) = mpsc::channel();
    let result = run_paste_with(
        &request,
        &sender,
        &AtomicBool::new(false),
        &AtomicU64::new(0),
        |src, dest, subtree| {
            move_across_devices_with(src, dest, subtree, |_, _| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "removal denied",
                ))
            })
        },
    );
    assert_eq!(result.completed, 0);
    assert!(result.committed.is_empty() && result.destination_paths.is_empty());
    assert_eq!(result.uncertain_roots, vec![source_dir, destination_dir]);
    assert_eq!(result.errors.len(), 1);
    assert_eq!(fs::read_to_string(source).unwrap(), "report");
    assert_eq!(fs::read_to_string(destination).unwrap(), "report");
    assert!(receiver.try_iter().all(|message| matches!(message, JobResult::Paste(build) if build.committed.is_empty() && build.uncertain_roots.is_empty())));
    fs::remove_dir_all(root).unwrap();
}
