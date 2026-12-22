use super::mutation_test_support::*;
use crossterm::event::{KeyCode, KeyEvent};

#[test]
fn confirm_create_creates_files_and_folders_and_reselects_last_created_path() {
    let root = temp_path("create-success");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.open_create_prompt();
    let overlay = app
        .file_operations
        .create
        .as_mut()
        .expect("create overlay should be open");
    overlay.lines = vec!["notes.txt".to_string(), "/docs/".to_string()];
    overlay.line_errors = vec![None; overlay.lines.len()];

    app.confirm_create().expect("create should succeed");

    assert!(app.file_operations.create.is_none());
    assert!(root.join("notes.txt").is_file());
    assert!(root.join("docs").is_dir());

    let (status, reselect_path) = take_pending_status(&mut app);
    assert_eq!(status, "Created 1 file and 1 folder");
    assert_eq!(reselect_path, Some(root.join("docs")));

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn confirm_create_reports_duplicate_names_after_dir_marker_normalization() {
    let root = temp_path("create-duplicates");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.open_create_prompt();
    let overlay = app
        .file_operations
        .create
        .as_mut()
        .expect("create overlay should be open");
    overlay.lines = vec!["logs/".to_string(), "/logs".to_string()];
    overlay.line_errors = vec![None; overlay.lines.len()];

    app.confirm_create()
        .expect("create validation should succeed");

    let overlay = app
        .file_operations
        .create
        .as_ref()
        .expect("create overlay should stay open");
    assert_eq!(overlay.cursor_line, 1);
    assert_eq!(
        overlay.line_errors[1].as_deref(),
        Some("\"logs\" appears more than once")
    );
    assert!(!root.join("logs").exists());
    assert!(app.file_browser.directory_runtime.pending_load.is_none());

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn create_is_refused_in_the_recycle_bin() {
    let bin = temp_path("create-recycle-bin");
    fs::create_dir_all(&bin).expect("failed to create bin");
    let _bin = crate::filesystem::override_recycle_bin_for_test(&bin);
    let mut app = App::new_at(bin.clone()).expect("failed to create app");
    app.file_browser.cwd = bin.clone();

    app.open_create_prompt();

    assert!(app.file_operations.create.is_none());
    assert_eq!(app.status_message(), "Cannot create in the Recycle Bin");
    assert!(!bin.join("new-file.txt").exists());

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(bin).expect("failed to remove bin");
}

fn set_create_lines(app: &mut App, lines: &[&str]) {
    let overlay = app
        .file_operations
        .create
        .as_mut()
        .expect("create overlay should be open");
    overlay.lines = lines.iter().map(|line| line.to_string()).collect();
    overlay.line_errors = vec![None; overlay.lines.len()];
}

#[test]
fn create_folder_prompt_makes_every_line_a_folder() {
    let root = temp_path("create-folder-mode");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.open_create_folder_prompt();
    assert!(app.file_operations.create_folders());
    set_create_lines(&mut app, &["docs", "notes.d", "/assets/"]);
    assert_eq!(app.file_operations.create_title(), "Create 3 folders");

    app.confirm_create().expect("create should succeed");

    assert!(root.join("docs").is_dir());
    assert!(root.join("notes.d").is_dir());
    assert!(root.join("assets").is_dir());
    let (status, _) = take_pending_status(&mut app);
    assert_eq!(status, "Created 3 folders");

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn tab_switches_the_create_prompt_between_files_and_folders() {
    let root = temp_path("create-tab-toggle");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.open_create_prompt();
    assert!(!app.file_operations.create_folders());
    set_create_lines(&mut app, &["src", "build/"]);
    assert_eq!(
        app.file_operations.create_title(),
        "Create 1 file and 1 folder"
    );

    app.handle_create_key(KeyEvent::from(KeyCode::Tab))
        .expect("tab should be handled");
    assert!(app.file_operations.create_folders());
    assert_eq!(app.file_operations.create_title(), "Create 2 folders");
    assert_eq!(app.file_operations.create_line(0), "src");

    app.handle_create_key(KeyEvent::from(KeyCode::Tab))
        .expect("tab should be handled");
    assert!(!app.file_operations.create_folders());

    app.handle_create_key(KeyEvent::from(KeyCode::Tab))
        .expect("tab should be handled");
    app.confirm_create().expect("create should succeed");
    assert!(root.join("src").is_dir());
    assert!(root.join("build").is_dir());

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn files_mode_still_makes_slash_marked_lines_folders() {
    let root = temp_path("create-files-mode-slash");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.open_create_prompt();
    set_create_lines(&mut app, &["readme", "/docs", "logs/"]);

    app.confirm_create().expect("create should succeed");

    assert!(root.join("readme").is_file());
    assert!(root.join("docs").is_dir());
    assert!(root.join("logs").is_dir());

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}
