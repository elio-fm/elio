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

/// Runs `work` with a meter that is cancelled once `cancel_at` accepts the last
/// reported percentage. Returns the percentages and the result.
fn with_meter<T>(
    cancel_at: impl Fn(u8) -> bool,
    work: impl FnOnce(&PasteMeter<'_>) -> T,
) -> (Vec<u8>, T) {
    let percents = std::cell::RefCell::new(Vec::new());
    let mut emit = |update: PasteUpdate| percents.borrow_mut().extend(update.percent);
    let mut cancelled = || {
        percents
            .borrow()
            .last()
            .is_some_and(|last| cancel_at(*last))
    };
    let initial = PasteUpdate {
        completed: 0,
        percent: None,
    };
    let result = work(&PasteMeter::new(initial, &mut emit, &mut cancelled));
    (percents.into_inner(), result)
}

#[test]
fn duplicate_plain_name_uses_underscore_suffixes() {
    let dir = temp_path("plain");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("example"), "data").expect("failed to write source");
    assert_eq!(unique_dest(&dir, "example"), dir.join("example_1"));
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[test]
fn duplicate_original_skips_to_next_available_suffix() {
    let dir = temp_path("next-available");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("example"), "base").expect("failed to write base file");
    fs::write(dir.join("example_1"), "copy").expect("failed to write suffixed file");
    assert_eq!(unique_dest(&dir, "example"), dir.join("example_2"));
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[test]
fn duplicate_suffixed_name_stays_literal() {
    let dir = temp_path("nested-suffix");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("aur_1"), "report").expect("failed to write source");
    assert_eq!(unique_dest(&dir, "aur_1"), dir.join("aur_1_1"));
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[test]
fn duplicate_suffixed_name_with_extension_stays_literal() {
    let dir = temp_path("nested-suffix-ext");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("aur_1.txt"), "copy").expect("failed to write source");
    assert_eq!(unique_dest(&dir, "aur_1.txt"), dir.join("aur_1_1.txt"));
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[test]
fn copy_recursive_refuses_directory_into_itself() {
    let root = temp_path("copy-into-self");
    let source = root.join("source");
    let dest = source.join("source");
    fs::create_dir_all(&source).expect("failed to create source dir");
    fs::write(source.join("file.txt"), "data").expect("failed to write source file");
    let error = with_meter(
        |_| false,
        |meter| copy_recursive(&source, &dest, false, meter),
    )
    .1
    .expect_err("copy should be rejected");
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

    with_meter(
        |_| false,
        |meter| copy_recursive(&source, &dest, true, meter),
    )
    .1
    .expect("copy should succeed");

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

// `paste_force`: pasting over entries that already exist.

fn force_request(dest_dir: &Path, paths: Vec<PathBuf>, op: ClipOp) -> PasteRequest {
    PasteRequest {
        token: 1,
        dest_dir: dest_dir.to_path_buf(),
        paths,
        op,
        origin: PasteOrigin::Clipboard,
        overwrite: true,
    }
}

fn run_force(request: &PasteRequest) -> (usize, Vec<String>, Vec<PathBuf>) {
    let (tx, _rx) = mpsc::channel();
    let (completed, _, errors, _, destinations) =
        run_paste(request, &tx, &AtomicBool::new(false), &AtomicU64::new(0));
    (completed, errors, destinations)
}

#[test]
fn paste_force_copy_replaces_existing_file() {
    let root = temp_path("force-copy-file");
    let (src_dir, dest_dir) = (root.join("src"), root.join("dest"));
    fs::create_dir_all(&src_dir).expect("failed to create source dir");
    fs::create_dir_all(&dest_dir).expect("failed to create dest dir");
    fs::write(src_dir.join("a.txt"), "new").expect("failed to write source");
    fs::write(dest_dir.join("a.txt"), "old contents").expect("failed to write dest");

    let request = force_request(&dest_dir, vec![src_dir.join("a.txt")], ClipOp::Yank);
    let (completed, errors, destinations) = run_force(&request);

    assert_eq!((completed, errors.len()), (1, 0), "errors: {errors:?}");
    assert_eq!(destinations, vec![dest_dir.join("a.txt")]);
    assert_eq!(fs::read_to_string(dest_dir.join("a.txt")).unwrap(), "new");
    assert!(!dest_dir.join("a_1.txt").exists());
    assert!(src_dir.join("a.txt").exists());
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

#[test]
fn paste_force_move_replaces_existing_file() {
    let root = temp_path("force-move-file");
    let (src_dir, dest_dir) = (root.join("src"), root.join("dest"));
    fs::create_dir_all(&src_dir).expect("failed to create source dir");
    fs::create_dir_all(&dest_dir).expect("failed to create dest dir");
    fs::write(src_dir.join("a.txt"), "new").expect("failed to write source");
    fs::write(dest_dir.join("a.txt"), "old").expect("failed to write dest");

    let request = force_request(&dest_dir, vec![src_dir.join("a.txt")], ClipOp::Cut);
    let (completed, errors, _) = run_force(&request);

    assert_eq!((completed, errors.len()), (1, 0), "errors: {errors:?}");
    assert_eq!(fs::read_to_string(dest_dir.join("a.txt")).unwrap(), "new");
    assert!(!src_dir.join("a.txt").exists());
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

#[test]
fn paste_force_merges_folders() {
    for op in [ClipOp::Yank, ClipOp::Cut] {
        let root = temp_path(&format!("force-merge-{op:?}"));
        let (src_dir, dest_dir) = (root.join("src"), root.join("dest"));
        fs::create_dir_all(src_dir.join("dir/sub")).expect("failed to create source tree");
        fs::create_dir_all(dest_dir.join("dir/sub")).expect("failed to create dest tree");
        fs::write(src_dir.join("dir/sub/same.txt"), "new").expect("failed to write source");
        fs::write(src_dir.join("dir/added.txt"), "added").expect("failed to write source");
        fs::write(dest_dir.join("dir/sub/same.txt"), "old").expect("failed to write dest");
        fs::write(dest_dir.join("dir/kept.txt"), "kept").expect("failed to write dest");

        let request = force_request(&dest_dir, vec![src_dir.join("dir")], op);
        let (completed, errors, _) = run_force(&request);

        assert_eq!(
            (completed, errors.len()),
            (1, 0),
            "{op:?} errors: {errors:?}"
        );
        let read = |path: &str| fs::read_to_string(dest_dir.join(path)).unwrap();
        assert_eq!(read("dir/sub/same.txt"), "new");
        assert_eq!(read("dir/added.txt"), "added");
        assert_eq!(read("dir/kept.txt"), "kept");
        assert_eq!(src_dir.join("dir").exists(), op == ClipOp::Yank);
        fs::remove_dir_all(&root).expect("failed to remove temp root");
    }
}

#[test]
fn paste_force_replaces_entry_of_other_kind() {
    let root = temp_path("force-kind");
    let (src_dir, dest_dir) = (root.join("src"), root.join("dest"));
    fs::create_dir_all(src_dir.join("folder")).expect("failed to create source dir");
    fs::create_dir_all(dest_dir.join("file")).expect("failed to create dest dir");
    fs::write(src_dir.join("folder/inner.txt"), "inner").expect("failed to write source");
    fs::write(src_dir.join("file"), "file").expect("failed to write source");
    fs::write(dest_dir.join("folder"), "in the way").expect("failed to write dest");

    let paths = vec![src_dir.join("folder"), src_dir.join("file")];
    let (completed, errors, _) = run_force(&force_request(&dest_dir, paths, ClipOp::Yank));

    assert_eq!((completed, errors.len()), (2, 0), "errors: {errors:?}");
    assert!(dest_dir.join("folder/inner.txt").is_file());
    assert_eq!(fs::read_to_string(dest_dir.join("file")).unwrap(), "file");
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

#[test]
fn paste_force_copy_into_own_folder_makes_a_copy() {
    let dir = temp_path("force-same-dir");
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    fs::write(dir.join("a.txt"), "data").expect("failed to write source");

    let (completed, errors, _) =
        run_force(&force_request(&dir, vec![dir.join("a.txt")], ClipOp::Yank));

    assert_eq!((completed, errors.len()), (1, 0), "errors: {errors:?}");
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "data");
    assert_eq!(fs::read_to_string(dir.join("a_1.txt")).unwrap(), "data");
    fs::remove_dir_all(&dir).expect("failed to remove temp dir");
}

#[cfg(unix)]
#[test]
fn paste_force_refuses_to_replace_a_hard_link_to_the_source() {
    let root = temp_path("force-hard-link");
    let (src_dir, dest_dir) = (root.join("src"), root.join("dest"));
    fs::create_dir_all(&src_dir).expect("failed to create source dir");
    fs::create_dir_all(&dest_dir).expect("failed to create dest dir");
    fs::write(src_dir.join("a.txt"), "data").expect("failed to write source");
    fs::hard_link(src_dir.join("a.txt"), dest_dir.join("a.txt")).expect("failed to link");

    let (completed, errors, _) = run_force(&force_request(
        &dest_dir,
        vec![src_dir.join("a.txt")],
        ClipOp::Yank,
    ));

    assert_eq!(completed, 0);
    assert!(errors[0].contains("is the same file"), "errors: {errors:?}");
    assert_eq!(fs::read_to_string(src_dir.join("a.txt")).unwrap(), "data");
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

#[test]
fn paste_force_refuses_to_replace_a_folder_holding_the_source() {
    let root = temp_path("force-ancestor");
    fs::create_dir_all(root.join("x")).expect("failed to create dir");
    fs::write(root.join("x/x"), "data").expect("failed to write source");

    let (completed, errors, _) =
        run_force(&force_request(&root, vec![root.join("x/x")], ClipOp::Cut));

    assert_eq!(completed, 0);
    assert!(errors[0].contains("contains it"), "errors: {errors:?}");
    assert_eq!(fs::read_to_string(root.join("x/x")).unwrap(), "data");
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn paste_force_copy_for_move_keeps_symlinks_when_merging_folders() {
    use std::os::unix::fs::symlink;

    let root = temp_path("force-move-links");
    let (source, dest) = (root.join("source"), root.join("dest"));
    fs::create_dir_all(&source).expect("failed to create source dir");
    fs::create_dir_all(&dest).expect("failed to create dest dir");
    fs::write(source.join("real.txt"), "data").expect("failed to write source file");
    symlink("real.txt", source.join("link")).expect("failed to create symlink");
    fs::write(dest.join("link"), "in the way").expect("failed to write dest file");

    with_meter(
        |_| false,
        |meter| copy_overwriting(&source, &dest, true, meter),
    )
    .1
    .expect("copy should succeed");

    assert_eq!(
        fs::read_link(dest.join("link")).expect("link should stay a symlink"),
        PathBuf::from("real.txt")
    );
    assert_eq!(fs::read_to_string(dest.join("real.txt")).unwrap(), "data");
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

fn leftover_temp_names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .expect("failed to read dir")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(".elio-paste-"))
        .collect()
}

#[cfg(unix)]
#[test]
fn paste_force_failed_copy_keeps_existing_entry() {
    use std::os::unix::fs::PermissionsExt;

    // (source is a folder, existing entry is a folder)
    for (src_is_dir, dest_is_dir) in [(false, false), (true, false), (false, true)] {
        let root = temp_path(&format!("force-fail-{src_is_dir}-{dest_is_dir}"));
        let (src_dir, dest_dir) = (root.join("src"), root.join("dest"));
        fs::create_dir_all(&src_dir).expect("failed to create source dir");
        fs::create_dir_all(&dest_dir).expect("failed to create dest dir");
        let src = src_dir.join("item");
        // An unreadable file makes the copy fail: the source itself, or a
        // file inside a source folder after a readable one was copied.
        let unreadable = if src_is_dir {
            fs::create_dir(&src).expect("failed to create source folder");
            fs::write(src.join("a.txt"), "copied first").expect("failed to write source");
            src.join("b.txt")
        } else {
            src.clone()
        };
        fs::write(&unreadable, "new").expect("failed to write source");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000))
            .expect("failed to make source unreadable");
        if fs::read(&unreadable).is_ok() {
            // Running with privileges that ignore file modes.
            fs::remove_dir_all(&root).expect("failed to remove temp root");
            return;
        }
        let existing = dest_dir.join("item");
        let existing_file = if dest_is_dir {
            fs::create_dir(&existing).expect("failed to create dest folder");
            existing.join("old.txt")
        } else {
            existing.clone()
        };
        fs::write(&existing_file, "old").expect("failed to write dest");

        let request = force_request(&dest_dir, vec![src], ClipOp::Yank);
        let (completed, errors, _) = run_force(&request);

        let case = format!("source folder: {src_is_dir}, existing folder: {dest_is_dir}");
        assert_eq!((completed, errors.len()), (0, 1), "{case}: {errors:?}");
        assert_eq!(existing.is_dir(), dest_is_dir, "{case}");
        assert_eq!(fs::read_to_string(&existing_file).unwrap(), "old", "{case}");
        assert!(leftover_temp_names(&dest_dir).is_empty(), "{case}");
        fs::remove_dir_all(&root).expect("failed to remove temp root");
    }
}

#[test]
fn replace_entry_puts_the_original_back_when_placing_fails() {
    let root = temp_path("replace-entry-restore");
    fs::create_dir_all(root.join("item")).expect("failed to create folder");
    fs::write(root.join("item/old.txt"), "old").expect("failed to write file");

    let result = replace_entry(&root.join("item"), |dest| {
        fs::write(dest, "partial")?;
        anyhow::bail!("placing failed")
    });

    assert!(result.is_err());
    assert_eq!(
        fs::read_to_string(root.join("item/old.txt")).unwrap(),
        "old"
    );
    assert!(leftover_temp_names(&root).is_empty());
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}

// Byte-level progress and cancellation.

const BIG: usize = 24 * 1024 * 1024;

fn big_tree(label: &str) -> (PathBuf, PathBuf) {
    let root = temp_path(label);
    let source = root.join("source");
    fs::create_dir_all(source.join("sub")).unwrap();
    fs::write(source.join("small.txt"), "small").unwrap();
    fs::write(source.join("sub/big.bin"), vec![7; BIG]).unwrap();
    (root, source)
}

#[test]
fn copying_a_folder_reports_byte_percentages() {
    let (root, source) = big_tree("percent");
    let dest = root.join("dest");
    let (percents, result) = with_meter(
        |_| false,
        |meter| {
            meter.set_total(tree_bytes(&source, false, meter));
            copy_new(&source, &dest, false, meter)
        },
    );
    result.unwrap();
    assert!(percents.is_sorted(), "{percents:?}");
    assert_eq!(percents.last(), Some(&100));
    assert_eq!(fs::read(dest.join("sub/big.bin")).unwrap(), vec![7; BIG]);
    assert_eq!(fs::read(dest.join("small.txt")).unwrap(), b"small");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelling_inside_a_file_removes_the_partial_copy() {
    let (root, source) = big_tree("cancel-inside");
    let dest = root.join("dest");
    let (_, result) = with_meter(
        |percent| percent >= 1,
        |meter| {
            meter.set_total(BIG as u64);
            copy_new(&source, &dest, false, meter)
        },
    );
    assert!(result.is_err());
    assert!(!dest.exists());
    assert!(source.join("sub/big.bin").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelling_an_overwrite_keeps_the_existing_file() {
    let (root, source) = big_tree("cancel-overwrite");
    let dest = root.join("existing.bin");
    fs::write(&dest, "existing").unwrap();
    let (_, result) = with_meter(
        |percent| percent >= 1,
        |meter| {
            meter.set_total(BIG as u64);
            copy_overwriting(&source.join("sub/big.bin"), &dest, false, meter)
        },
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&dest).unwrap(), b"existing");
    assert!(leftover_temp_names(&root).is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn copy_file_keeps_permissions_and_reads_virtual_files() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_path("copy-file");
    fs::create_dir_all(&root).unwrap();
    let source = root.join("script.sh");
    let dest = root.join("copy.sh");
    fs::write(&source, "#!/bin/sh").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o555)).unwrap();
    let (_, result) = with_meter(|_| false, |meter| copy_file(&source, &dest, meter));
    result.unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"#!/bin/sh");
    let mode = fs::metadata(&dest).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o555);

    // Reports a size of 0, but has content.
    let dest = root.join("version");
    let (_, result) = with_meter(
        |_| false,
        |meter| copy_file(Path::new("/proc/version"), &dest, meter),
    );
    result.unwrap();
    assert_eq!(fs::read(&dest).unwrap(), fs::read("/proc/version").unwrap());

    let empty = root.join("empty");
    fs::write(&empty, "").unwrap();
    let dest = root.join("empty-copy");
    let (_, result) = with_meter(|_| false, |meter| copy_file(&empty, &dest, meter));
    result.unwrap();
    assert_eq!(fs::metadata(&dest).unwrap().len(), 0);
    fs::remove_dir_all(root).unwrap();
}
