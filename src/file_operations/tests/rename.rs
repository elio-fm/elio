use super::mutation_test_support::*;

#[test]
fn confirm_rename_renames_selected_entry_and_queues_reselect() {
    let root = temp_path("rename-success");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("report.txt"), "draft").expect("failed to write source file");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.open_rename_prompt();
    let overlay = app
        .file_operations
        .rename
        .as_mut()
        .expect("rename overlay should be open");
    assert_eq!(overlay.original_name, "report.txt");
    assert_eq!(overlay.cursor_col, 6);
    overlay.input = "summary.txt".to_string();

    app.confirm_rename().expect("rename should succeed");

    assert!(app.file_operations.rename.is_none());
    assert!(!root.join("report.txt").exists());
    assert!(root.join("summary.txt").is_file());

    let (status, reselect_path) = take_pending_status(&mut app);
    assert_eq!(status, "Renamed \"report.txt\" → \"summary.txt\"");
    assert_eq!(reselect_path, Some(root.join("summary.txt")));

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn cursor_before_extension_skips_hidden_file_prefix_dot() {
    assert_eq!(rename::cursor_before_extension(".env"), 4);
    assert_eq!(rename::cursor_before_extension("report.txt"), 6);
    assert_eq!(rename::cursor_before_extension("archive.tar.gz"), 11);
}

#[test]
fn prepared_rename_freezes_exact_paths_without_mutating() {
    let root = temp_path("rename-prepared");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let source = root.join("source.txt");
    let destination = root.join("destination.txt");
    fs::write(&source, "source").expect("failed to write source");
    let mut state = crate::file_operations::FileOperationsState::default();
    state.open_rename_prompt("source.txt".to_string(), false);
    state
        .rename_overlay_mut()
        .expect("rename overlay should be open")
        .input = "destination.txt".to_string();
    let plan = state
        .prepare_rename_plan(&root, Some(source.clone()))
        .expect("rename should prepare");
    assert_eq!(plan.source, source);
    assert_eq!(plan.destination, destination);
    assert!(!plan.affects_subtree);
    assert!(plan.source.is_file());
    assert!(!plan.destination.exists());
    assert!(state.rename_is_open());
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn preparing_no_op_closes_prompt_without_mutating() {
    let root = temp_path("rename-no-op");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let source = root.join("source.txt");
    fs::write(&source, "source").expect("failed to write source");
    let mut state = crate::file_operations::FileOperationsState::default();
    state.open_rename_prompt("source.txt".to_string(), false);
    assert!(
        state
            .prepare_rename_plan(&root, Some(source.clone()))
            .is_none()
    );
    assert!(!state.rename_is_open());
    assert_eq!(fs::read_to_string(&source).unwrap(), "source");
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn prepared_symlink_rename_does_not_tag_target_subtree() {
    use std::os::unix::fs::symlink;
    let root = temp_path("rename-symlink");
    fs::create_dir_all(root.join("target")).expect("failed to create target");
    let source = root.join("link");
    symlink(root.join("target"), &source).expect("failed to create symlink");
    let mut state = crate::file_operations::FileOperationsState::default();
    state.open_rename_prompt("link".to_string(), true);
    state.rename_overlay_mut().unwrap().input = "renamed-link".to_string();
    let plan = state.prepare_rename_plan(&root, Some(source)).unwrap();
    assert!(!plan.affects_subtree);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn prepared_rename_rejects_destination_drift_before_mutating() {
    let root = temp_path("rename-destination-drift");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let source = root.join("source.txt");
    let destination = root.join("destination.txt");
    fs::write(&source, "source").expect("failed to write source");
    let mut state = crate::file_operations::FileOperationsState::default();
    state.open_rename_prompt("source.txt".to_string(), false);
    state.rename_overlay_mut().unwrap().input = "destination.txt".to_string();
    let plan = state
        .prepare_rename_plan(&root, Some(source.clone()))
        .unwrap();
    fs::write(&destination, "drift").expect("failed to create destination drift");
    assert!(state.apply_rename_plan(&plan).is_none());
    assert_eq!(fs::read_to_string(&source).unwrap(), "source");
    assert_eq!(fs::read_to_string(&destination).unwrap(), "drift");
    assert_eq!(
        state.rename_error(),
        Some("\"destination.txt\" already exists")
    );
    assert!(state.rename_is_open());
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn editing_name_during_preflight_does_not_apply_stale_plan() {
    let root = temp_path("rename-edited-while-checking");
    fs::create_dir_all(&root).unwrap();
    let source = root.join("source.txt");
    fs::write(&source, "draft").unwrap();
    let mut state = crate::file_operations::FileOperationsState::default();
    state.open_rename_prompt("source.txt".into(), false);
    state.rename_overlay_mut().unwrap().input = "first.txt".into();
    let plan = state
        .prepare_rename_plan(&root, Some(source.clone()))
        .unwrap();
    state.rename_overlay_mut().unwrap().input = "second.txt".into();
    assert!(state.apply_rename_plan(&plan).is_none());
    assert!(source.is_file());
    assert!(!root.join("first.txt").exists());
    assert!(
        state
            .rename_error()
            .unwrap()
            .contains("changed during safety check")
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn prepared_rename_rejects_windows_path_escape_before_preflight() {
    let mut state = crate::file_operations::FileOperationsState::default();
    state.open_rename_prompt("source.txt".into(), false);
    for name in [r"sub\other.txt", r"\rooted.txt", "C:relative.txt"] {
        state.rename_overlay_mut().unwrap().input = name.into();
        assert!(state.prepare_rename_names().is_none(), "{name}");
        assert_eq!(state.rename_error(), Some("Name must be a single filename"));
    }
}
