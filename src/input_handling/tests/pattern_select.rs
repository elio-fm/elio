use crate::app::App;
use crossterm::event::{Event, KeyCode, KeyEvent};
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

fn app_with_files(label: &str, names: &[&str]) -> (App, PathBuf) {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after unix epoch")
        .as_nanos();
    let root = std::env::temp_dir().join(format!("elio-pattern-select-{label}-{unique}"));
    fs::create_dir_all(&root).expect("directory should be created");
    // Use the canonical form, as navigating does: on Windows the temp directory
    // can have a short 8.3 name, which would not match the paths after set_dir.
    let root = root.canonicalize().expect("directory should canonicalize");
    for name in names {
        fs::write(root.join(name), "").expect("file should be created");
    }
    let app = App::new_at(root.clone()).expect("app should initialize");
    (app, root)
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_event(Event::Key(KeyEvent::from(code)))
        .expect("key should be handled");
}

fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch));
    }
}

fn selected_names(app: &App) -> Vec<String> {
    app.selected_paths_sorted()
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn match_count(app: &App) -> Option<usize> {
    app.pattern_select_matches(0).map(|(_, total)| total)
}

#[test]
fn enter_adds_the_matching_items_to_the_selection() {
    let (mut app, root) = app_with_files(
        "enter",
        &["Config-Linux.txt", "config-mac.txt", "1bela.md", "bela.md"],
    );

    app.open_pattern_select();
    assert_eq!(app.pattern_select_replaces(), Some(false));
    assert_eq!(match_count(&app), None);
    type_text(&mut app, "config*linux.txt");
    assert_eq!(match_count(&app), Some(1));
    press(&mut app, KeyCode::Enter);
    assert!(!app.pattern_select_is_open());
    assert_eq!(selected_names(&app), ["Config-Linux.txt"]);

    app.open_pattern_select();
    type_text(&mut app, "?bela*");
    press(&mut app, KeyCode::Enter);
    assert_eq!(selected_names(&app), ["1bela.md", "Config-Linux.txt"]);
    assert_eq!(app.file_browser.entries.len(), 4);

    fs::remove_dir_all(root).expect("temp directory should be removed");
}

#[test]
fn tab_switches_the_prompt_to_replacing_the_selection() {
    let (mut app, root) = app_with_files("tab", &["a.txt", "b.txt", "c.md"]);
    app.open_pattern_select();
    type_text(&mut app, "*.md");
    press(&mut app, KeyCode::Enter);

    app.open_pattern_select();
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.pattern_select_replaces(), Some(true));
    type_text(&mut app, "a*");
    assert_eq!(app.pattern_select_input(), Some(("a*", 2)));
    press(&mut app, KeyCode::Enter);
    assert_eq!(selected_names(&app), ["a.txt"]);

    app.open_pattern_select();
    assert_eq!(app.pattern_select_replaces(), Some(false));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    type_text(&mut app, "b*");
    press(&mut app, KeyCode::Enter);
    assert_eq!(selected_names(&app), ["a.txt", "b.txt"]);

    fs::remove_dir_all(root).expect("temp directory should be removed");
}

#[test]
fn the_match_list_is_limited_but_counts_every_match() {
    let (mut app, root) = app_with_files("list", &["a1.txt", "a2.txt", "a3.txt", "b.txt"]);
    app.open_pattern_select();
    type_text(&mut app, "a*");
    let (shown, total) = app.pattern_select_matches(2).expect("pattern is typed");
    assert_eq!(total, 3);
    let names: Vec<&str> = shown.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["a1.txt", "a2.txt"]);

    fs::remove_dir_all(root).expect("temp directory should be removed");
}

#[test]
fn items_nested_in_the_selection_are_skipped() {
    let (app, root) = app_with_files("nested", &["a.txt"]);
    drop(app);
    let folder = root.join("folder");
    fs::create_dir_all(&folder).expect("folder should be created");
    fs::write(folder.join("inner.txt"), "").expect("file should be created");
    let mut app = App::new_at(root.clone()).expect("app should initialize");

    app.open_pattern_select();
    type_text(&mut app, "folder");
    press(&mut app, KeyCode::Enter);
    assert_eq!(selected_names(&app), ["folder"]);

    app.set_dir(folder.clone())
        .expect("entering the folder should succeed");
    super::helpers::wait_for_directory_load(&mut app);
    app.open_pattern_select();
    type_text(&mut app, "*.txt");
    press(&mut app, KeyCode::Enter);
    assert_eq!(selected_names(&app), ["folder"]);
    assert_eq!(app.status, "Cannot select nested paths");

    fs::remove_dir_all(root).expect("temp directory should be removed");
}

#[test]
fn escape_and_unmatched_patterns_keep_the_selection() {
    let (mut app, root) = app_with_files("escape", &["a.txt", "b.txt"]);
    app.open_pattern_select();
    type_text(&mut app, "a*");
    press(&mut app, KeyCode::Enter);

    app.open_pattern_select();
    type_text(&mut app, "b*");
    press(&mut app, KeyCode::Esc);
    assert!(!app.pattern_select_is_open());
    assert_eq!(selected_names(&app), ["a.txt"]);

    app.open_pattern_select();
    type_text(&mut app, "x*");
    press(&mut app, KeyCode::Enter);
    assert_eq!(selected_names(&app), ["a.txt"]);
    assert_eq!(app.status, "No match for \"x*\"");

    fs::remove_dir_all(root).expect("temp directory should be removed");
}

#[test]
fn only_items_left_by_the_directory_filter_are_selected() {
    let (mut app, root) = app_with_files("filter", &["one.txt", "two.txt", "one.md"]);
    app.open_local_filter();
    type_text(&mut app, "one");
    press(&mut app, KeyCode::Enter);

    app.open_pattern_select();
    app.handle_event(Event::Paste("*.txt".to_string()))
        .expect("paste should be handled");
    press(&mut app, KeyCode::Enter);
    assert_eq!(selected_names(&app), ["one.txt"]);

    fs::remove_dir_all(root).expect("temp directory should be removed");
}
