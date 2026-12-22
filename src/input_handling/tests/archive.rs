use super::super::*;
use super::helpers::{
    cleanup_app_temp_root, temp_path, wait_for_directory_load, write_binary_zip_entries,
    write_encrypted_seven_zip_entries, write_encrypted_zip_entries,
};
use std::{fs, io::Read, thread, time::Duration};

#[test]
fn e_extracts_focused_zip_archive() {
    let root = temp_path("extract-zip-key");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let archive = root.join("sample.zip");
    write_binary_zip_entries(&archive, &[("dir/file.txt", b"hello")]);

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should start archive extraction");

    let extracted_file = root.join("dir/file.txt");
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if extracted_file.exists() && app.file_operations.archive_extract_progress().is_none() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert_eq!(fs::read_to_string(&extracted_file).unwrap(), "hello");
    assert_eq!(app.status_message(), "Extracted 1 item to \"dir\"");
    assert_eq!(
        app.selected_entry().map(|entry| entry.path.as_path()),
        Some(root.join("dir").as_path())
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_actions_are_refused_in_the_recycle_bin() {
    let bin = temp_path("archive-recycle-bin");
    fs::create_dir_all(&bin).expect("failed to create bin");
    let _bin = crate::filesystem::override_recycle_bin_for_test(&bin);
    let mut app = App::new_at(bin.clone()).expect("failed to create app");
    app.file_browser.cwd = bin.clone();

    app.open_archive_create_prompt();
    assert!(!app.file_operations.archive_create_is_open());
    assert_eq!(
        app.status_message(),
        "Cannot create an archive in the Recycle Bin"
    );

    app.extract_focused_archive()
        .expect("extract action should be handled");
    assert!(app.file_operations.archive_extract_progress().is_none());
    assert_eq!(app.status_message(), "Cannot extract into the Recycle Bin");

    cleanup_app_temp_root(app, bin);
}

#[test]
fn archive_creation_refuses_recycle_bin_sources() {
    let root = temp_path("archive-recycle-bin-source");
    let bin = temp_path("archive-recycle-bin-source-bin");
    fs::create_dir_all(&root).expect("failed to create root");
    fs::create_dir_all(&bin).expect("failed to create bin");
    let recycled = crate::filesystem::write_test_pair(
        &bin,
        "0A5E05.txt",
        r"C:\Users\someone\report.txt",
        1_710_498_600,
    );
    let _bin = crate::filesystem::override_recycle_bin_for_test(&bin);
    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.file_browser.selected_paths.insert(recycled);

    app.open_archive_create_prompt();

    assert!(!app.file_operations.archive_create_is_open());
    assert_eq!(
        app.status_message(),
        "Cannot archive items from the Recycle Bin — restore instead"
    );

    cleanup_app_temp_root(app, root);
    fs::remove_dir_all(bin).expect("failed to remove bin");
}

#[test]
fn e_extracts_selected_archives_as_one_batch_and_skips_other_files() {
    let root = temp_path("extract-selected-archives");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let alpha = root.join("alpha.zip");
    let beta = root.join("beta.zip");
    let notes = root.join("notes.pdf");
    write_binary_zip_entries(&alpha, &[("file.txt", b"alpha")]);
    write_binary_zip_entries(&beta, &[("file.txt", b"beta")]);
    fs::write(&notes, b"not an archive").expect("failed to write non-archive");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);
    app.file_browser.selected_paths.insert(alpha.clone());
    app.file_browser.selected_paths.insert(beta.clone());
    app.file_browser.selected_paths.insert(notes);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should start batch archive extraction");
    assert!(
        app.file_browser.selected_paths.is_empty(),
        "selected archives should be consumed once extraction starts"
    );

    let alpha_file = root.join("file.txt");
    let beta_file = root.join("file.txt_1");
    for _ in 0..300 {
        let _ = app.process_background_jobs();
        if alpha_file.exists()
            && beta_file.exists()
            && app.file_operations.archive_extract_progress().is_none()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert_eq!(fs::read_to_string(&alpha_file).unwrap(), "alpha");
    assert_eq!(fs::read_to_string(&beta_file).unwrap(), "beta");
    assert_eq!(
        app.status_message(),
        "Extracted 2 archives, skipped 1 non-archive"
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn e_reports_no_archives_selected_for_non_archive_selection() {
    let root = temp_path("extract-no-selected-archives");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let notes = root.join("notes.pdf");
    fs::write(&notes, b"not an archive").expect("failed to write non-archive");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);
    app.file_browser.selected_paths.insert(notes);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should handle non-archive selection");

    assert_eq!(app.status_message(), "No archives selected");
    assert!(app.file_operations.archive_extract_progress().is_none());
    assert_eq!(
        app.file_browser.selected_paths.len(),
        1,
        "selection should stay when extraction does not start"
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn e_skips_password_archive_on_cancel_and_continues_batch() {
    let root = temp_path("extract-skip-password-archive");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let secret = root.join("secret.zip");
    let alpha = root.join("alpha.zip");
    let beta = root.join("beta.zip");
    let password = archive_test_password(&root);
    write_encrypted_zip_entries(&secret, &password, &[("file.txt", b"secret")]);
    write_binary_zip_entries(&alpha, &[("file.txt", b"alpha")]);
    write_binary_zip_entries(&beta, &[("file.txt", b"beta")]);

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);
    app.file_browser.selected_paths.insert(secret.clone());
    app.file_browser.selected_paths.insert(alpha.clone());
    app.file_browser.selected_paths.insert(beta.clone());

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should start batch archive extraction");
    assert!(
        app.file_browser.selected_paths.is_empty(),
        "selected archives should be consumed before the password prompt"
    );
    wait_for_archive_password_prompt(&mut app);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Esc)))
        .expect("esc should skip password archive");

    let alpha_file = root.join("file.txt");
    let beta_file = root.join("file.txt_1");
    for _ in 0..300 {
        let _ = app.process_background_jobs();
        if alpha_file.exists()
            && beta_file.exists()
            && app.file_operations.archive_extract_progress().is_none()
            && !app.file_operations.archive_password_is_open()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert!(!root.join("secret").exists());
    assert_eq!(fs::read_to_string(&alpha_file).unwrap(), "alpha");
    assert_eq!(fs::read_to_string(&beta_file).unwrap(), "beta");
    assert_eq!(app.status_message(), "Extracted 2 archives, 1 skipped");

    cleanup_app_temp_root(app, root);
}

#[test]
fn e_prompts_and_retries_encrypted_seven_zip_archive() {
    let root = temp_path("extract-encrypted-7z-key");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let archive = root.join("sample.7z");
    let password = archive_test_password(&root);
    let wrong_password = format!("{password}-wrong");
    write_encrypted_seven_zip_entries(&archive, &password, &[("dir/file.txt", b"hello")]);

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should start archive extraction");
    wait_for_archive_password_prompt(&mut app);

    assert!(app.file_operations.archive_password_is_open());
    assert_eq!(app.file_operations.archive_password_error(), None);
    assert!(!root.join("sample").exists());

    type_archive_password(&mut app, &wrong_password);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("enter should submit wrong password");
    wait_for_archive_password_prompt(&mut app);

    assert!(app.file_operations.archive_password_is_open());
    assert_eq!(
        app.file_operations.archive_password_error(),
        Some("Wrong password")
    );
    assert_eq!(app.file_operations.archive_password_input(), "");

    type_archive_password(&mut app, &password);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("enter should submit correct password");

    let extracted_file = root.join("dir/file.txt");
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if extracted_file.exists()
            && app.file_operations.archive_extract_progress().is_none()
            && !app.file_operations.archive_password_is_open()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert_eq!(fs::read_to_string(&extracted_file).unwrap(), "hello");
    assert_eq!(app.status_message(), "Extracted 1 item to \"dir\"");
    assert_eq!(
        app.selected_entry().map(|entry| entry.path.as_path()),
        Some(root.join("dir").as_path())
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn e_prompts_and_retries_encrypted_rar_archive() {
    let root = temp_path("extract-encrypted-rar-key");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let archive = root.join("sample.rar");
    let password = archive_test_password(&root);
    let wrong_password = format!("{password}-wrong");
    write_encrypted_seven_zip_entries(&archive, &password, &[("dir/file.txt", b"hello")]);

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should start archive extraction");
    wait_for_archive_password_prompt(&mut app);

    assert!(app.file_operations.archive_password_is_open());
    assert_eq!(app.file_operations.archive_password_error(), None);
    assert!(!root.join("sample").exists());

    type_archive_password(&mut app, &wrong_password);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("enter should submit wrong password");
    wait_for_archive_password_prompt(&mut app);

    assert!(app.file_operations.archive_password_is_open());
    assert_eq!(
        app.file_operations.archive_password_error(),
        Some("Wrong password")
    );
    assert_eq!(app.file_operations.archive_password_input(), "");

    type_archive_password(&mut app, &password);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("enter should submit correct password");

    let extracted_file = root.join("dir/file.txt");
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if extracted_file.exists()
            && app.file_operations.archive_extract_progress().is_none()
            && !app.file_operations.archive_password_is_open()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert_eq!(fs::read_to_string(&extracted_file).unwrap(), "hello");
    assert_eq!(app.status_message(), "Extracted 1 item to \"dir\"");
    assert_eq!(
        app.selected_entry().map(|entry| entry.path.as_path()),
        Some(root.join("dir").as_path())
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn e_prompts_and_retries_encrypted_zip_archive() {
    let root = temp_path("extract-encrypted-zip-key");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let archive = root.join("sample.zip");
    let password = archive_test_password(&root);
    let wrong_password = format!("{password}-wrong");
    write_encrypted_zip_entries(&archive, &password, &[("dir/file.txt", b"hello")]);

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should start archive extraction");
    wait_for_archive_password_prompt(&mut app);

    assert!(app.file_operations.archive_password_is_open());
    assert_eq!(app.file_operations.archive_password_error(), None);
    assert!(!root.join("sample").exists());

    type_archive_password(&mut app, &wrong_password);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("enter should submit wrong password");
    wait_for_archive_password_prompt(&mut app);

    assert!(app.file_operations.archive_password_is_open());
    assert_eq!(
        app.file_operations.archive_password_error(),
        Some("Wrong password")
    );
    assert_eq!(app.file_operations.archive_password_input(), "");

    type_archive_password(&mut app, &password);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("enter should submit correct password");

    let extracted_file = root.join("dir/file.txt");
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if extracted_file.exists()
            && app.file_operations.archive_extract_progress().is_none()
            && !app.file_operations.archive_password_is_open()
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert_eq!(fs::read_to_string(&extracted_file).unwrap(), "hello");
    assert_eq!(app.status_message(), "Extracted 1 item to \"dir\"");
    assert_eq!(
        app.selected_entry().map(|entry| entry.path.as_path()),
        Some(root.join("dir").as_path())
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_password_visibility_can_be_toggled() {
    let root = temp_path("archive-password-visibility");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let archive = root.join("sample.zip");
    let password = archive_test_password(&root);
    write_encrypted_zip_entries(&archive, &password, &[("file.txt", b"hello")]);

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should start archive extraction");
    wait_for_archive_password_prompt(&mut app);

    assert!(!app.file_operations.archive_password_is_visible());
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('v'),
        KeyModifiers::ALT,
    )))
    .expect("visibility binding should be handled");
    assert!(app.file_operations.archive_password_is_visible());
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('v'),
        KeyModifiers::ALT,
    )))
    .expect("visibility binding should toggle back");
    assert!(!app.file_operations.archive_password_is_visible());

    cleanup_app_temp_root(app, root);
}

#[test]
fn e_reports_unsupported_archive_format() {
    let root = temp_path("extract-unsupported-key");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("note.txt"), "hello").expect("failed to write file");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('e'))))
        .expect("e should handle unsupported files");

    assert_eq!(
        app.status_message(),
        "Extraction supports ZIP, 7z, RAR, TAR, TAR.GZ, TAR.XZ, TAR.BZ2, and TAR.ZST"
    );
    assert!(app.file_operations.archive_extract_progress().is_none());

    cleanup_app_temp_root(app, root);
}

#[test]
fn c_create_archive_clears_selection_when_started() {
    let root = temp_path("create-clears-selection");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let alpha = root.join("alpha.txt");
    let beta = root.join("beta.txt");
    fs::write(&alpha, "alpha").expect("failed to write alpha");
    fs::write(&beta, "beta").expect("failed to write beta");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);
    app.file_browser.selected_paths.insert(alpha.clone());
    app.file_browser.selected_paths.insert(beta.clone());

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('C'))))
        .expect("C should open archive creation");
    assert!(app.file_operations.archive_create_is_open());
    assert_eq!(app.file_operations.archive_create_input(), "archive.zip");
    assert_eq!(
        app.file_operations.archive_create_cursor_col(),
        "archive".chars().count()
    );
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("enter should start archive creation");

    assert!(
        app.file_browser.selected_paths.is_empty(),
        "starting archive creation should clear the consumed selection"
    );

    let archive = root.join("archive.zip");
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if archive.exists() && app.file_operations.archive_create_progress().is_none() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert!(archive.exists());
    assert_eq!(app.status_message(), "Created \"archive.zip\"");
    assert_eq!(
        app.selected_entry().map(|entry| entry.path.as_path()),
        Some(archive.as_path())
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_create_password_returns_to_create_overlay_before_creating() {
    let root = temp_path("create-protected-zip");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let alpha = root.join("alpha.txt");
    fs::write(&alpha, "alpha").expect("failed to write alpha");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('C'))))
        .expect("C should open archive creation");
    assert_eq!(app.file_operations.archive_create_protection_label(), "");
    assert_eq!(
        app.file_operations.archive_create_protection_hint(),
        "Alt+P add password"
    );

    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('p'),
        KeyModifiers::ALT,
    )))
    .expect("Alt+P should open password prompt");
    assert!(app.file_operations.archive_password_is_open());
    assert_eq!(
        app.file_operations.archive_password_title_prefix(),
        "New password for"
    );

    let password = archive_test_password(&root);
    type_archive_password(&mut app, &password);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("password Enter should return to create overlay");

    assert!(!app.file_operations.archive_password_is_open());
    assert!(app.file_operations.archive_create_is_open());
    assert!(!root.join("alpha.zip").exists());
    assert_eq!(
        app.file_operations.archive_create_protection_label(),
        "Password set"
    );
    assert_eq!(
        app.file_operations.archive_create_protection_hint(),
        "Alt+P change  Alt+R remove"
    );

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("create Enter should start archive creation");

    let archive = root.join("alpha.txt.zip");
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if archive.exists() && app.file_operations.archive_create_progress().is_none() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert_eq!(app.status_message(), "Created protected \"alpha.txt.zip\"");
    {
        let file = fs::File::open(&archive).expect("archive should exist");
        let mut zip = zip::ZipArchive::new(file).expect("created archive should be a ZIP");
        assert!(zip.by_name("alpha.txt").is_err());
        let mut entry = zip
            .by_name_decrypt("alpha.txt", password.as_bytes())
            .expect("password should decrypt archived file");
        let mut contents = String::new();
        entry
            .read_to_string(&mut contents)
            .expect("encrypted entry should be readable");
        assert_eq!(contents, "alpha");
    }

    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_create_password_can_be_removed_before_creating() {
    let root = temp_path("create-remove-password");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("alpha.txt"), "alpha").expect("failed to write alpha");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('C'))))
        .expect("C should open archive creation");
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('p'),
        KeyModifiers::ALT,
    )))
    .expect("Alt+P should open password prompt");
    type_archive_password(&mut app, &archive_test_password(&root));
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("password Enter should return to create overlay");
    assert_eq!(
        app.file_operations.archive_create_protection_label(),
        "Password set"
    );

    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('r'),
        KeyModifiers::ALT,
    )))
    .expect("Alt+R should remove password");

    assert_eq!(app.file_operations.archive_create_protection_label(), "");
    assert_eq!(
        app.file_operations.archive_create_protection_hint(),
        "Alt+P add password"
    );
    assert_eq!(app.status_message(), "Archive password removed");

    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_create_unsupported_format_disables_password_prompt() {
    for (label, input) in [
        ("create-tar-no-password", "alpha.tar"),
        ("create-unknown-extension-no-password", "alpha.z"),
    ] {
        let (root, mut app) = archive_create_app(label);
        open_archive_create_with_input(&mut app, input);

        assert_eq!(app.file_operations.archive_create_protection_label(), "");
        assert_eq!(app.file_operations.archive_create_protection_hint(), "");
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('p'),
            KeyModifiers::ALT,
        )))
        .expect("Alt+P should be handled");

        assert!(!app.file_operations.archive_password_is_open());
        assert_eq!(
            app.file_operations.archive_create_error(),
            Some("Use ZIP or 7Z for passwords")
        );

        cleanup_app_temp_root(app, root);
    }
}

#[test]
fn archive_create_tar_with_existing_password_shows_actionable_conflict() {
    let (root, mut app) = archive_create_app("create-tar-password-conflict");
    open_archive_create_with_input(&mut app, "alpha.txt.zip");
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('p'),
        KeyModifiers::ALT,
    )))
    .expect("Alt+P should open password prompt");
    type_archive_password(&mut app, &archive_test_password(&root));
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("password Enter should return to create overlay");
    set_archive_create_input(&mut app, "alpha.tar");

    assert_eq!(
        app.file_operations.archive_create_protection_label(),
        "Password set"
    );
    assert_eq!(
        app.file_operations.archive_create_protection_hint(),
        "Switch format or remove"
    );

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("Enter should validate archive creation");
    assert_eq!(app.file_operations.archive_create_error(), None);
    assert_eq!(
        app.file_operations.archive_create_protection_label(),
        "Password set"
    );
    assert_eq!(
        app.file_operations.archive_create_protection_hint(),
        "Switch format or remove"
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn cancel_key_clears_selection_before_cancelling_archive_creation() {
    {
        let root = temp_path("archive-cancel-selection-first-esc");
        fs::create_dir_all(&root).expect("failed to create temp root");
        let alpha = root.join("alpha.txt");
        fs::write(&alpha, "alpha").expect("failed to write alpha");

        let mut app = App::new_at(root.clone()).expect("failed to create app");
        wait_for_directory_load(&mut app);
        app.file_browser.selected_paths.insert(alpha);
        app.file_operations
            .set_archive_create_progress_for_test(0, 1);

        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Esc)))
            .expect("cancel key should be handled");

        assert!(app.file_browser.selected_paths.is_empty());
        assert!(
            app.file_operations.archive_create_progress().is_some(),
            "first cancel key should clear selection instead of cancelling archive creation"
        );

        cleanup_app_temp_root(app, root);
    }
}

#[test]
fn archive_create_contents_list_scrolls_with_mouse_wheel() {
    let root = temp_path("archive-create-scroll");
    fs::create_dir_all(&root).expect("failed to create temp root");
    for index in 0..12 {
        let path = root.join(format!("item-{index}.txt"));
        fs::write(&path, "item").expect("failed to write item");
    }

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);
    for index in 0..12 {
        app.file_browser
            .selected_paths
            .insert(root.join(format!("item-{index}.txt")));
    }

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('C'))))
        .expect("C should open archive creation");
    app.input.screen_regions.archive_create_panel = Some(ratatui::layout::Rect::new(0, 0, 40, 12));
    app.input.screen_regions.archive_create_list_area =
        Some(ratatui::layout::Rect::new(1, 4, 38, 8));

    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 2,
        row: 5,
        modifiers: KeyModifiers::NONE,
    }))
    .expect("scroll down should be handled");

    assert_eq!(app.file_operations.archive_create_source_scroll(8), 1);

    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 2,
        row: 5,
        modifiers: KeyModifiers::NONE,
    }))
    .expect("scroll up should be handled");

    assert_eq!(app.file_operations.archive_create_source_scroll(8), 0);

    cleanup_app_temp_root(app, root);
}

fn archive_create_app(label: &str) -> (std::path::PathBuf, App) {
    let root = temp_path(label);
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("alpha.txt"), "alpha").expect("failed to write alpha");
    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);
    (root, app)
}

fn open_archive_create_with_input(app: &mut App, input: &str) {
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('C'))))
        .expect("C should open archive creation");
    set_archive_create_input(app, input);
}

fn set_archive_create_input(app: &mut App, input: &str) {
    let overlay = app
        .file_operations
        .archive_create_overlay_mut()
        .expect("archive create overlay should be open");
    overlay.input = input.to_string();
    overlay.cursor_col = overlay.input.chars().count();
}

fn archive_test_password(root: &std::path::Path) -> String {
    root.file_name()
        .expect("temp root should have a file name")
        .to_string_lossy()
        .into_owned()
}

fn wait_for_archive_password_prompt(app: &mut App) {
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if app.file_operations.archive_password_is_open()
            && app.file_operations.archive_extract_progress().is_none()
        {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for archive password prompt");
}

fn type_archive_password(app: &mut App, password: &str) {
    for ch in password.chars() {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(ch))))
            .expect("password character should be handled");
    }
}

#[test]
fn builtin_extract_open_plan_extracts_through_the_regular_extractor() {
    let root = temp_path("extract-open-builtin");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let alpha = root.join("alpha.zip");
    let beta = root.join("beta.zip");
    write_binary_zip_entries(&alpha, &[("file.txt", b"alpha")]);
    write_binary_zip_entries(&beta, &[("file.txt", b"beta")]);

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    wait_for_directory_load(&mut app);
    app.file_browser.selected_paths.insert(alpha.clone());
    app.file_browser.selected_paths.insert(beta.clone());

    app.run_open_plans(vec![crate::opening::OpenPlan::Extract {
        paths: vec![alpha, beta],
    }])
    .expect("open plans should run");
    assert!(app.file_operations.archive_extract_progress().is_some());
    assert_eq!(app.status_message(), "");

    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if app.file_operations.archive_extract_progress().is_none() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    wait_for_directory_load(&mut app);

    assert_eq!(fs::read_to_string(root.join("file.txt")).unwrap(), "alpha");
    assert_eq!(fs::read_to_string(root.join("file.txt_1")).unwrap(), "beta");
    assert_eq!(app.status_message(), "Extracted 2 archives");
    assert!(
        app.file_browser.selected_paths.is_empty(),
        "selected archives should be consumed, as with the extract_archive key"
    );

    cleanup_app_temp_root(app, root);
}

#[test]
fn builtin_extract_open_plan_reports_why_it_did_not_start() {
    let bin = temp_path("extract-open-builtin-recycle-bin");
    fs::create_dir_all(&bin).expect("failed to create bin");
    let _bin = crate::filesystem::override_recycle_bin_for_test(&bin);
    let mut app = App::new_at(bin.clone()).expect("failed to create app");
    app.file_browser.cwd = bin.clone();

    app.run_open_plans(vec![crate::opening::OpenPlan::Extract {
        paths: vec![bin.join("sample.zip")],
    }])
    .expect("open plans should run");

    assert!(app.file_operations.archive_extract_progress().is_none());
    assert_eq!(app.status_message(), "Cannot extract into the Recycle Bin");

    cleanup_app_temp_root(app, bin);
}

#[test]
fn archive_picker_open_or_enter_expands_the_focused_folder() {
    let root = temp_path("archive-picker-open");
    let folder = root.join("project/subfolder");
    let file = folder.join("file.txt");
    fs::create_dir_all(&folder).unwrap();
    fs::write(&file, "sample").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    wait_for_directory_load(&mut app);
    for code in [KeyCode::Char('C'), KeyCode::Tab, KeyCode::Down] {
        app.handle_event(Event::Key(code.into())).unwrap();
    }

    let overlay = app.file_operations.archive_create_overlay_mut().unwrap();
    let cursor = overlay.picker.cursor;
    assert_eq!(overlay.picker.rows[cursor].path, folder);
    assert!(!overlay.picker.rows[cursor].expanded);

    overlay.pick_key(crate::config::Action::OpenOrEnter, 8);
    assert!(overlay.picker.rows[cursor].expanded);
    assert_eq!(overlay.picker.rows[cursor + 1].path, file);
    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_picker_excludes_build_tree_and_keeps_project_root() {
    let root = temp_path("archive-picker");
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("target/debug")).unwrap();
    fs::write(repo.join("target/debug/app"), "binary").unwrap();
    fs::write(repo.join("Cargo.toml"), "manifest").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    wait_for_directory_load(&mut app);
    for code in [
        KeyCode::Char('C'),
        KeyCode::Tab,
        KeyCode::Esc,
        KeyCode::Enter,
    ] {
        app.handle_event(Event::Key(code.into())).unwrap();
    }
    assert!(app.file_operations.archive_picker_overlay().is_some());
    assert_eq!(
        app.file_operations.archive_create_error(),
        Some("Select items to archive")
    );
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('a'),
        KeyModifiers::CONTROL,
    )))
    .unwrap();
    for code in [KeyCode::Down, KeyCode::Right, KeyCode::Left, KeyCode::Left] {
        app.handle_event(Event::Key(code.into())).unwrap();
    }
    let picker = &app.file_operations.archive_picker_overlay().unwrap().picker;
    assert_eq!(picker.rows[picker.cursor].path, repo.join("target"));
    assert!(!picker.rows[picker.cursor].expanded);
    for code in [
        KeyCode::Char(' '),
        KeyCode::Backspace,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Tab,
    ] {
        app.handle_event(Event::Key(code.into())).unwrap();
    }
    assert_eq!(app.file_operations.archive_create_input(), "repo.zip");
    assert!(app.file_operations.archive_picker_overlay().is_none());
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )))
    .unwrap();
    assert!(app.file_operations.archive_picker_overlay().is_some());
    app.handle_event(Event::Key(KeyCode::Enter.into())).unwrap();
    assert!(!app.file_operations.archive_create_is_open());
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if app.file_operations.archive_create_progress().is_none() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let archive = zip::ZipArchive::new(fs::File::open(root.join("repo.zip")).unwrap()).unwrap();
    assert_eq!(
        archive
            .file_names()
            .map(|name| name.unwrap())
            .collect::<Vec<_>>(),
        ["repo/", "repo/Cargo.toml"]
    );
    assert!(repo.join("target/debug/app").exists());
    drop(archive);
    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_contents_escape_clears_then_closes() {
    let root = temp_path("archive-escape");
    fs::create_dir_all(root.join("repo/src")).unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    wait_for_directory_load(&mut app);
    for code in [KeyCode::Char('C'), KeyCode::Tab, KeyCode::Left] {
        app.handle_event(Event::Key(code.into())).unwrap();
    }
    assert_eq!(
        app.file_operations
            .archive_picker_overlay()
            .unwrap()
            .picker
            .selected_rows,
        1
    );
    app.handle_event(Event::Key(KeyCode::Esc.into())).unwrap();
    assert_eq!(
        app.file_operations
            .archive_picker_overlay()
            .unwrap()
            .picker
            .selected_rows,
        0
    );
    app.handle_event(Event::Key(KeyCode::Esc.into())).unwrap();
    assert!(!app.file_operations.archive_create_is_open());
    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_multiple_sources_start_collapsed() {
    let root = temp_path("archive-multiple");
    for name in ["one", "two"] {
        fs::create_dir_all(root.join(name).join("nested")).unwrap();
    }
    let mut app = App::new_at(root.clone()).unwrap();
    wait_for_directory_load(&mut app);
    app.file_browser.selected_paths.insert(root.join("one"));
    app.file_browser.selected_paths.insert(root.join("two"));
    app.open_archive_create_prompt();
    let picker = &app.file_operations.archive_create_overlay().unwrap().picker;
    assert_eq!(picker.rows.len(), 2);
    assert!(picker.rows.iter().all(|row| !row.expanded));
    assert_eq!(picker.selected_rows, 2);
    cleanup_app_temp_root(app, root);
}

#[test]
fn archive_keyboard_toggle_advances_past_the_subtree_without_wrapping() {
    let root = temp_path("archive-toggle-advance");
    let repo = root.join("repo");
    fs::create_dir_all(repo.join("a/nested")).unwrap();
    fs::create_dir_all(repo.join("b")).unwrap();
    fs::write(repo.join("c"), "").unwrap();
    fs::write(repo.join("d"), "").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    wait_for_directory_load(&mut app);
    for code in [
        KeyCode::Char('C'),
        KeyCode::Tab,
        KeyCode::Down,
        KeyCode::Right,
    ] {
        app.handle_event(Event::Key(code.into())).unwrap();
    }
    for expected in ["b", "c", "d", "d"] {
        app.handle_event(Event::Key(KeyCode::Char(' ').into()))
            .unwrap();
        let picker = &app.file_operations.archive_picker_overlay().unwrap().picker;
        assert_eq!(picker.rows[picker.cursor].path, repo.join(expected));
    }
    cleanup_app_temp_root(app, root);
}
