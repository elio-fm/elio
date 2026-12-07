use super::super::{BrowserTabs, DirectoryViewMemory, FileBrowserState, HistoryEntry};
use std::path::{Path, PathBuf};

fn browser(path: &str) -> FileBrowserState {
    FileBrowserState::new(PathBuf::from(path), false, 2, false)
}

fn tabs_with_parked(parked: FileBrowserState) -> (BrowserTabs, FileBrowserState) {
    let mut tabs = BrowserTabs::new();
    let mut active = browser("/active");
    tabs.open_after_active(&mut active, parked);
    assert!(tabs.activate(&mut active, 0));
    (tabs, active)
}

#[test]
fn closing_the_active_tab_selects_the_previous_tab_or_the_next_first_tab() {
    let mut tabs = BrowserTabs::new();
    let mut active = browser("/one");
    tabs.open_after_active(&mut active, browser("/two"));
    tabs.open_after_active(&mut active, browser("/three"));

    assert_eq!(tabs.active_index(), 2);
    assert!(tabs.close(&mut active, 2));
    assert_eq!(active.cwd, PathBuf::from("/two"));
    assert_eq!(tabs.active_index(), 1);

    assert!(tabs.activate(&mut active, 0));
    assert!(tabs.close(&mut active, 0));
    assert_eq!(active.cwd, PathBuf::from("/two"));
    assert_eq!(tabs.active_index(), 0);
}

#[test]
fn closing_an_inactive_tab_keeps_the_active_browser_and_renumbers_it() {
    let mut tabs = BrowserTabs::new();
    let mut active = browser("/one");
    tabs.open_after_active(&mut active, browser("/two"));
    tabs.open_after_active(&mut active, browser("/three"));

    assert!(!tabs.close(&mut active, 0));
    assert_eq!(active.cwd, PathBuf::from("/three"));
    assert_eq!(tabs.active_index(), 1);
    assert_eq!(tabs.len(), 2);
}

#[test]
fn opening_at_the_end_preserves_existing_tab_positions() {
    let mut tabs = BrowserTabs::new();
    let mut active = browser("/one");
    tabs.open_after_active(&mut active, browser("/two"));
    tabs.open_after_active(&mut active, browser("/three"));
    assert!(tabs.activate(&mut active, 0));

    tabs.open_at_end(&mut active, browser("/four"));

    assert_eq!(tabs.active_index(), 3);
    assert_eq!(
        tabs.cwd_at(&active, 0),
        Some(PathBuf::from("/one").as_path())
    );
    assert_eq!(
        tabs.cwd_at(&active, 1),
        Some(PathBuf::from("/two").as_path())
    );
    assert_eq!(
        tabs.cwd_at(&active, 2),
        Some(PathBuf::from("/three").as_path())
    );
    assert_eq!(
        tabs.cwd_at(&active, 3),
        Some(PathBuf::from("/four").as_path())
    );
}

#[test]
fn cycling_wraps_and_a_single_tab_cannot_be_closed() {
    let mut tabs = BrowserTabs::new();
    let mut active = browser("/one");
    assert!(!tabs.close(&mut active, 0));
    tabs.open_after_active(&mut active, browser("/two"));

    assert!(tabs.cycle(&mut active, 1));
    assert_eq!(active.cwd, PathBuf::from("/one"));
    assert!(tabs.cycle(&mut active, -1));
    assert_eq!(active.cwd, PathBuf::from("/two"));
}

#[test]
fn tab_capacity_is_limited_to_ten() {
    let mut tabs = BrowserTabs::new();
    let mut active = browser("/one");
    while tabs.can_open() {
        tabs.open_after_active(&mut active, browser("/next"));
    }

    assert_eq!(tabs.len(), 10);
    assert!(!tabs.can_open());
}

#[test]
fn parked_paths_under_a_moved_directory_rebase_before_activation() {
    let mut parked = browser("/old/project/src");
    parked.directory_history.back.push(HistoryEntry {
        cwd: PathBuf::from("/old/project/docs"),
        selected_path: Some(PathBuf::from("/old/project/docs/readme")),
    });
    parked.directory_view_memory.insert(
        PathBuf::from("/old/project/src"),
        DirectoryViewMemory {
            selected_path: Some(PathBuf::from("/old/project/src/item")),
            scroll_row: 3,
        },
    );
    parked.toggle_selected_path(PathBuf::from("/old/project/src/selected"));
    let (mut tabs, mut active) = tabs_with_parked(parked);

    tabs.apply_coordination_change(
        Path::new("/old/project"),
        Some(Path::new("/new/project")),
        true,
    );

    assert_eq!(tabs.cwd_at(&active, 1), Some(Path::new("/new/project/src")));
    assert!(tabs.activate(&mut active, 1));
    assert_eq!(active.cwd, PathBuf::from("/new/project/src"));
    assert_eq!(
        active.directory_history.back[0],
        HistoryEntry {
            cwd: PathBuf::from("/new/project/docs"),
            selected_path: Some(PathBuf::from("/new/project/docs/readme")),
        }
    );
    assert_eq!(
        active
            .directory_view_memory
            .get(Path::new("/new/project/src"))
            .and_then(|view| view.selected_path.as_deref()),
        Some(Path::new("/new/project/src/item"))
    );
    assert!(active.is_selected(Path::new("/new/project/src/selected")));
}

#[test]
fn parked_cwd_under_a_deleted_subtree_escapes_and_drops_stale_paths() {
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    let root = std::env::temp_dir().join(format!(
        "elio-tabs-delete-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after the Unix epoch")
            .as_nanos()
    ));
    let source = root.join("removed/nested");
    let kept = root.join("kept");
    fs::create_dir_all(source.join("child")).expect("deleted fixture should be created");
    fs::create_dir_all(&kept).expect("kept fixture should be created");
    let mut parked = FileBrowserState::new(source.join("child"), false, 2, false);
    parked.directory_history.back.extend([
        HistoryEntry {
            cwd: source.join("other"),
            selected_path: None,
        },
        HistoryEntry {
            cwd: kept.clone(),
            selected_path: Some(source.join("file")),
        },
    ]);
    parked
        .directory_view_memory
        .insert(source.join("child"), DirectoryViewMemory::default());
    parked.toggle_selected_path(source.join("file"));
    let (mut tabs, mut active) = tabs_with_parked(parked);
    fs::remove_dir_all(root.join("removed"))
        .expect("deleted directory and its parent should be removed");

    tabs.apply_coordination_change(&source, None, true);

    assert!(tabs.activate(&mut active, 1));
    assert_eq!(active.cwd, root);
    assert_eq!(
        active.directory_history.back,
        vec![HistoryEntry {
            cwd: kept,
            selected_path: None,
        }]
    );
    assert!(active.directory_view_memory.is_empty());
    assert!(active.selected_paths.is_empty());
    fs::remove_dir_all(&active.cwd).expect("deleted fixture should be removed");
}

#[test]
fn deleting_a_file_does_not_move_a_parked_cwd() {
    let mut parked = browser("/work");
    parked.toggle_selected_path(PathBuf::from("/work/deleted.txt"));
    let (mut tabs, mut active) = tabs_with_parked(parked);

    tabs.apply_coordination_change(Path::new("/work/deleted.txt"), None, false);

    assert!(tabs.activate(&mut active, 1));
    assert_eq!(active.cwd, PathBuf::from("/work"));
    assert!(active.selected_paths.is_empty());
}

#[cfg(unix)]
#[test]
fn coordination_never_follows_a_symlink_to_find_a_subtree() {
    use std::{
        fs,
        os::unix::fs::symlink,
        time::{SystemTime, UNIX_EPOCH},
    };

    let root = std::env::temp_dir().join(format!(
        "elio-tabs-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after the Unix epoch")
            .as_nanos()
    ));
    let target = root.join("target");
    let link = root.join("link");
    fs::create_dir_all(target.join("child")).expect("symlink target should be created");
    symlink(&target, &link).expect("test symlink should be created");
    let linked_cwd = link.join("child");
    let (mut tabs, mut active) =
        tabs_with_parked(FileBrowserState::new(linked_cwd.clone(), false, 2, false));

    tabs.apply_coordination_change(&target, Some(&root.join("moved-target")), true);
    tabs.apply_coordination_change(&link, Some(&root.join("moved-link")), false);
    assert!(tabs.activate(&mut active, 1));
    let actual = active.cwd.clone();
    fs::remove_dir_all(&root).expect("symlink fixture should be removed");

    assert_eq!(actual, linked_cwd);
}

#[test]
fn invalidation_preserves_existing_parked_state_and_relocates_deleted_cwd() {
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    let root = std::env::temp_dir().join(format!(
        "elio-tabs-invalidation-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after the Unix epoch")
            .as_nanos()
    ));
    let coordination_root = root.join("target");
    let existing = coordination_root.join("existing");
    let deleted = coordination_root.join("deleted");
    let selected = existing.join("selected");
    fs::create_dir_all(&existing).expect("existing parked directory should be created");
    fs::create_dir_all(&deleted).expect("deleted parked directory should be created");
    fs::write(&selected, b"selected").expect("selected fixture should be written");

    let mut existing_browser = FileBrowserState::new(existing.clone(), false, 2, false);
    existing_browser.directory_view_memory.insert(
        existing.clone(),
        DirectoryViewMemory {
            selected_path: Some(selected.clone()),
            scroll_row: 7,
        },
    );
    existing_browser.toggle_selected_path(selected.clone());
    let mut tabs = BrowserTabs::new();
    let mut active = FileBrowserState::new(root.clone(), false, 2, false);
    tabs.open_after_active(&mut active, existing_browser);
    tabs.open_after_active(
        &mut active,
        FileBrowserState::new(deleted.clone(), false, 2, false),
    );
    assert!(tabs.activate(&mut active, 0));
    fs::remove_dir_all(&deleted).expect("parked directory should be deleted");

    tabs.invalidate_coordination(std::slice::from_ref(&coordination_root));

    assert_eq!(tabs.cwd_at(&active, 1), Some(existing.as_path()));
    assert_eq!(tabs.cwd_at(&active, 2), Some(coordination_root.as_path()));
    assert!(tabs.activate(&mut active, 1));
    assert_eq!(
        active
            .directory_view_memory
            .get(&existing)
            .and_then(|view| view.selected_path.as_deref()),
        Some(selected.as_path())
    );
    assert_eq!(active.directory_view_memory[&existing].scroll_row, 7);
    assert!(active.is_selected(&selected));

    fs::remove_dir_all(root).expect("temporary fixture should be removed");
}

#[test]
fn global_reconnect_escapes_parked_cwds_changed_while_offline() {
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    let root = std::env::temp_dir().join(format!(
        "elio-tabs-reconnect-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after the Unix epoch")
            .as_nanos()
    ));
    let renamed = root.join("renamed");
    let deleted = root.join("deleted");
    fs::create_dir_all(renamed.join("child")).expect("renamed fixture should be created");
    fs::create_dir_all(deleted.join("child")).expect("deleted fixture should be created");

    let mut renamed_browser = FileBrowserState::new(renamed.join("child"), false, 2, false);
    renamed_browser.directory_history.back.push(HistoryEntry {
        cwd: renamed.join("child"),
        selected_path: None,
    });
    renamed_browser
        .directory_view_memory
        .insert(renamed.join("child"), DirectoryViewMemory::default());
    let mut tabs = BrowserTabs::new();
    let mut active = browser("/active");
    tabs.open_after_active(&mut active, renamed_browser);
    tabs.open_after_active(
        &mut active,
        FileBrowserState::new(deleted.join("child"), false, 2, false),
    );
    assert!(tabs.activate(&mut active, 0));

    fs::rename(&renamed, root.join("renamed-new")).expect("parked directory should be renamed");
    fs::remove_dir_all(&deleted).expect("parked directory should be deleted");
    tabs.invalidate_coordination(&[]);

    assert_eq!(tabs.cwd_at(&active, 1), Some(root.as_path()));
    assert_eq!(tabs.cwd_at(&active, 2), Some(root.as_path()));
    assert!(tabs.activate(&mut active, 1));
    assert!(active.directory_history.back.is_empty());
    assert!(active.directory_view_memory.is_empty());
    fs::remove_dir_all(&root).expect("reconnect fixture should be removed");
}
