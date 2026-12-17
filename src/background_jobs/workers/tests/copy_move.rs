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

    copy_overwriting(&source, &dest, true).expect("copy should succeed");

    assert_eq!(
        fs::read_link(dest.join("link")).expect("link should stay a symlink"),
        PathBuf::from("real.txt")
    );
    assert_eq!(fs::read_to_string(dest.join("real.txt")).unwrap(), "data");
    fs::remove_dir_all(&root).expect("failed to remove temp root");
}
