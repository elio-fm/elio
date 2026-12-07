use crate::app::*;
use crate::file_browser::{DirectoryHistoryMode, DirectoryLoadCompletion, PendingDirectoryLoad};
use crate::fuzzy_finder::{
    SearchCache, SearchMatchCacheEntry, SearchState, build_base_search_cache_entry,
    build_search_cache_entry,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn temp_path(label: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after unix epoch")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("elio-searching-{label}-{unique}"));
    std::fs::create_dir_all(&path).ok();
    path.canonicalize().unwrap_or(path)
}

fn base_cache_entry(pool: Vec<usize>) -> SearchMatchCacheEntry {
    build_base_search_cache_entry(pool)
}

fn folder_candidate(root: &std::path::Path, name: &str) -> crate::fuzzy_finder::SearchCandidate {
    crate::fuzzy_finder::SearchCandidate {
        path: root.join(name),
        name: name.to_string(),
        name_key: name.to_lowercase(),
        relative: name.to_string(),
        relative_key: name.to_lowercase(),
        is_dir: true,
        symlink: None,
    }
}

fn wait_for_search_candidates(app: &mut App, expected: usize) {
    for _ in 0..300 {
        let _ = app.process_background_jobs();
        if app.search_is_open()
            && !app.search_is_loading()
            && app.search_candidate_count() == expected
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "timed out waiting for search candidates: expected={}, actual={}, loading={}",
        expected,
        app.search_candidate_count(),
        app.search_is_loading(),
    );
}

#[test]
fn tab_lazily_scans_each_scope_and_reuses_both_completed_indexes() {
    let root = temp_path("scope-toggle");
    fs::create_dir(root.join("needle-folder")).unwrap();
    fs::write(root.join("needle.txt"), "data").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    app.open_fuzzy_finder(SearchScope::Folders).unwrap();
    wait_for_search_candidates(&mut app, 1);
    assert_eq!(app.fuzzy_finder.caches.len(), 1);
    let folders = app.fuzzy_finder.caches[&SearchScope::Folders]
        .candidates
        .clone();
    for ch in "needle".chars() {
        app.handle_search_key(KeyEvent::from(KeyCode::Char(ch)))
            .unwrap();
    }
    app.handle_search_key(KeyEvent::from(KeyCode::Left))
        .unwrap();
    let token = app.fuzzy_finder.token;
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Tab)))
        .unwrap();
    assert!(app.fuzzy_finder.token > token);
    assert!(app.search_is_loading());
    assert_eq!(app.search_scope(), Some(SearchScope::Files));
    assert_eq!(app.search_query(), "needle");
    assert_eq!(app.search_query_cursor(), 5);
    wait_for_search_candidates(&mut app, 1);
    assert_eq!(app.search_rows(10)[0].relative, "needle.txt");
    assert_eq!(app.fuzzy_finder.caches.len(), 2);
    let scanned = app.search_scanned_count();

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Tab)))
        .unwrap();
    assert_eq!(app.search_rows(10)[0].relative, "needle-folder");
    assert_eq!(app.search_scanned_count(), scanned);
    assert!(!app.search_is_loading());
    assert!(Arc::ptr_eq(
        &folders,
        &app.fuzzy_finder.search.as_ref().unwrap().candidates
    ));
    assert_eq!(app.search_query(), "needle");
    assert_eq!(app.search_query_cursor(), 5);

    app.close_search_overlay();
    app.open_fuzzy_finder(SearchScope::Files).unwrap();
    assert!(!app.search_is_loading());
    assert_eq!(app.search_rows(10)[0].relative, "needle.txt");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn switching_back_to_cached_scope_cancels_scan_and_ignores_late_results() {
    use crate::background_jobs::job_results::{JobResult, SearchBatchBuild, SearchBuild};
    let root = temp_path("scope-cancel");
    fs::create_dir(root.join("needle-folder")).unwrap();
    fs::write(root.join("needle.txt"), "data").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    app.open_fuzzy_finder(SearchScope::Folders).unwrap();
    wait_for_search_candidates(&mut app, 1);
    app.toggle_search_scope().unwrap();
    let token = app.fuzzy_finder.token;
    assert!(app.search_is_loading());
    app.toggle_search_scope().unwrap();
    assert!(!app.search_is_loading());
    assert!(app.fuzzy_finder.token > token);
    app.job_scheduler
        .defer_result(JobResult::SearchBatch(SearchBatchBuild {
            token,
            cwd: root.clone(),
            scope: SearchScope::Files,
            show_hidden: app.effective_show_hidden(),
            fingerprint: app.file_browser.directory_runtime.fingerprint,
            batch: crate::fuzzy_finder::SearchIndexBatch {
                candidates: vec![folder_candidate(&root, "stale")],
                stats: Default::default(),
            },
        }));
    app.job_scheduler
        .defer_result(JobResult::Search(SearchBuild {
            token,
            cwd: root.clone(),
            scope: SearchScope::Files,
            show_hidden: app.effective_show_hidden(),
            fingerprint: app.file_browser.directory_runtime.fingerprint,
            result: Err("stale failure".into()),
        }));
    app.process_background_jobs();
    assert!(!app.search_is_loading());
    assert!(app.search_error().is_none());
    assert_eq!(app.search_rows(10)[0].relative, "needle-folder");
    assert_eq!(app.fuzzy_finder.caches.len(), 1);
    app.toggle_search_scope().unwrap();
    wait_for_search_candidates(&mut app, 1);
    assert_eq!(app.search_rows(10)[0].relative, "needle.txt");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn opening_search_restarts_index_when_cache_missing_even_if_loading() {
    let root = temp_path("restarts-index");
    fs::create_dir_all(root.join(".hidden-root/needle")).expect("failed to create temp tree");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.loading = true;
    let previous_token = app.fuzzy_finder.token;

    app.open_fuzzy_finder(SearchScope::Folders)
        .expect("failed to open search");

    assert!(app.fuzzy_finder.loading);
    assert!(app.fuzzy_finder.token > previous_token);

    fs::remove_dir_all(root).expect("failed to remove temp tree");
}

#[test]
fn opening_search_ignores_hidden_cache_when_browser_hides_dotfiles() {
    let root = temp_path("hidden-cache-mismatch");
    fs::create_dir_all(root.join(".hidden-root/needle")).expect("failed to create temp tree");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.file_browser.show_hidden = false;
    app.fuzzy_finder.caches.insert(
        SearchScope::Folders,
        SearchCache {
            cwd: root.clone(),
            show_hidden: true,
            fingerprint: app.file_browser.directory_runtime.fingerprint,
            candidates: Arc::new(vec![crate::fuzzy_finder::SearchCandidate {
                path: root.join(".hidden-root/needle"),
                name: "needle".to_string(),
                name_key: "needle".to_string(),
                relative: ".hidden-root/needle".to_string(),
                relative_key: ".hidden-root/needle".to_string(),
                is_dir: true,
                symlink: None,
            }]),
            stats: crate::fuzzy_finder::SearchIndexStats::default(),
        },
    );

    app.open_fuzzy_finder(SearchScope::Folders)
        .expect("failed to open search");

    assert_eq!(app.search_candidate_count(), 0);
    assert!(app.search_is_loading());

    fs::remove_dir_all(root).expect("failed to remove temp tree");
}

#[test]
fn opening_search_preserves_cached_limit_status() {
    let root = temp_path("cached-limit-status");
    fs::create_dir_all(root.join("needle")).expect("failed to create temp tree");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    let stats = crate::fuzzy_finder::SearchIndexStats {
        visited_nodes: 5_000_000,
        node_limit_reached: true,
        candidate_limit_reached: false,
    };
    app.fuzzy_finder.caches.insert(
        SearchScope::Folders,
        SearchCache {
            cwd: root.clone(),
            show_hidden: app.file_browser.show_hidden,
            fingerprint: app.file_browser.directory_runtime.fingerprint,
            candidates: Arc::new(vec![crate::fuzzy_finder::SearchCandidate {
                path: root.join("needle"),
                name: "needle".to_string(),
                name_key: "needle".to_string(),
                relative: "needle".to_string(),
                relative_key: "needle".to_string(),
                is_dir: true,
                symlink: None,
            }]),
            stats,
        },
    );

    app.open_fuzzy_finder(SearchScope::Folders)
        .expect("failed to open search");

    assert!(!app.search_is_loading());
    assert!(app.search_index_is_limited());
    assert_eq!(app.search_candidate_count(), 1);

    fs::remove_dir_all(root).expect("failed to remove temp tree");
}

#[test]
fn search_rows_keep_full_paths() {
    let root = temp_path("row-full-path");
    let license_path = root.join("nested/LICENSE.md");
    fs::create_dir_all(license_path.parent().unwrap()).expect("failed to create temp tree");
    fs::write(
        &license_path,
        "# SPDX-License-Identifier: Apache-2.0\n\nFixture license notes.\n",
    )
    .expect("failed to write license");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.caches.insert(
        SearchScope::Files,
        SearchCache {
            cwd: root.clone(),
            show_hidden: app.effective_show_hidden(),
            fingerprint: app.file_browser.directory_runtime.fingerprint,
            candidates: Arc::new(vec![crate::fuzzy_finder::SearchCandidate {
                path: license_path.clone(),
                name: "LICENSE.md".to_string(),
                name_key: "license.md".to_string(),
                relative: "nested/LICENSE.md".to_string(),
                relative_key: "nested/license.md".to_string(),
                is_dir: false,
                symlink: None,
            }]),
            stats: crate::fuzzy_finder::SearchIndexStats::default(),
        },
    );

    app.open_fuzzy_finder(SearchScope::Files)
        .expect("failed to open search");
    let rows = app.search_rows(1);

    assert_eq!(rows[0].path, license_path);
    assert_eq!(rows[0].relative, "nested/LICENSE.md");

    fs::remove_dir_all(root).expect("failed to remove temp tree");
}

#[test]
fn search_progress_batch_updates_open_overlay_while_loading() {
    let root = temp_path("progress-batch");
    fs::create_dir_all(&root).expect("failed to create temp tree");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.token = 42;
    app.fuzzy_finder.loading = true;
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: "link".to_string(),
        query_cursor: 4,
        candidates: Arc::new(Vec::new()),
        matches: Vec::new(),
        cached_matches: HashMap::from([(String::new(), base_cache_entry(Vec::new()))]),
        selected: 0,
        scroll: 0,
        loading: true,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    app.job_scheduler
        .defer_result(crate::background_jobs::job_results::JobResult::SearchBatch(
            crate::background_jobs::job_results::SearchBatchBuild {
                token: 42,
                cwd: root.clone(),
                scope: SearchScope::Folders,
                show_hidden: app.file_browser.show_hidden,
                fingerprint: app.file_browser.directory_runtime.fingerprint,
                batch: crate::fuzzy_finder::SearchIndexBatch {
                    candidates: vec![crate::fuzzy_finder::SearchCandidate {
                        path: root.join("linked-folder"),
                        name: "linked-folder".to_string(),
                        name_key: "linked-folder".to_string(),
                        relative: "linked-folder".to_string(),
                        relative_key: "linked-folder".to_string(),
                        is_dir: true,
                        symlink: None,
                    }],
                    stats: crate::fuzzy_finder::SearchIndexStats {
                        visited_nodes: 9,
                        node_limit_reached: false,
                        candidate_limit_reached: false,
                    },
                },
            },
        ));

    assert!(app.process_background_jobs());

    assert!(app.search_is_loading());
    assert_eq!(app.search_candidate_count(), 1);
    assert_eq!(app.search_match_count(), 1);
    assert_eq!(app.search_scanned_count(), 9);
    assert_eq!(app.search_rows(10)[0].relative, "linked-folder");

    fs::remove_dir_all(root).expect("failed to remove temp tree");
}

#[test]
fn search_progress_batches_update_current_query_incrementally() {
    let root = temp_path("progress-batch-query-cache");
    fs::create_dir_all(&root).expect("failed to create temp tree");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.token = 42;
    app.fuzzy_finder.loading = true;
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: "fast".to_string(),
        query_cursor: 4,
        candidates: Arc::new(Vec::new()),
        matches: Vec::new(),
        cached_matches: HashMap::from([
            (String::new(), base_cache_entry(Vec::new())),
            (
                "fast".to_string(),
                build_search_cache_entry(Vec::new(), Vec::new()),
            ),
        ]),
        selected: 0,
        scroll: 0,
        loading: true,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    for (visited_nodes, candidates) in [
        (
            2,
            vec![
                folder_candidate(&root, "alpha"),
                folder_candidate(&root, "fastfetch"),
            ],
        ),
        (3, vec![folder_candidate(&root, "fastlane")]),
    ] {
        app.job_scheduler.defer_result(
            crate::background_jobs::job_results::JobResult::SearchBatch(
                crate::background_jobs::job_results::SearchBatchBuild {
                    token: 42,
                    cwd: root.clone(),
                    scope: SearchScope::Folders,
                    show_hidden: app.file_browser.show_hidden,
                    fingerprint: app.file_browser.directory_runtime.fingerprint,
                    batch: crate::fuzzy_finder::SearchIndexBatch {
                        candidates,
                        stats: crate::fuzzy_finder::SearchIndexStats {
                            visited_nodes,
                            node_limit_reached: false,
                            candidate_limit_reached: false,
                        },
                    },
                },
            ),
        );
        assert!(app.process_background_jobs());
    }

    let search = app
        .fuzzy_finder
        .search
        .as_ref()
        .expect("search should be open");
    assert_eq!(search.candidates.len(), 3);
    assert_eq!(app.search_match_count(), 2);
    let rows = app.search_rows(10);
    let relatives = rows
        .iter()
        .map(|row| row.relative.as_str())
        .collect::<Vec<_>>();
    assert!(relatives.contains(&"fastfetch"));
    assert!(relatives.contains(&"fastlane"));
    assert_eq!(
        search
            .cached_matches
            .get("")
            .expect("base cache should exist")
            .pool,
        vec![0, 1, 2]
    );
    assert_eq!(
        search
            .cached_matches
            .get("fast")
            .expect("query cache should stay warm")
            .pool
            .len(),
        2
    );

    fs::remove_dir_all(root).expect("failed to remove temp tree");
}

#[test]
fn closing_search_cancels_inflight_index_token() {
    let root = temp_path("close-cancels-search");
    fs::create_dir_all(&root).expect("failed to create temp tree");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.token = 42;
    app.fuzzy_finder.loading = true;
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: String::new(),
        query_cursor: 0,
        candidates: Arc::new(Vec::new()),
        matches: Vec::new(),
        cached_matches: HashMap::from([(String::new(), base_cache_entry(Vec::new()))]),
        selected: 0,
        scroll: 0,
        loading: true,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    app.handle_search_key(KeyEvent::from(KeyCode::Esc))
        .expect("closing search should work");

    assert!(!app.search_is_open());
    assert!(!app.fuzzy_finder.loading);
    assert_eq!(app.fuzzy_finder.token, 43);

    app.job_scheduler
        .defer_result(crate::background_jobs::job_results::JobResult::SearchBatch(
            crate::background_jobs::job_results::SearchBatchBuild {
                token: 42,
                cwd: root.clone(),
                scope: SearchScope::Folders,
                show_hidden: app.file_browser.show_hidden,
                fingerprint: app.file_browser.directory_runtime.fingerprint,
                batch: crate::fuzzy_finder::SearchIndexBatch {
                    candidates: vec![folder_candidate(&root, "stale")],
                    stats: crate::fuzzy_finder::SearchIndexStats {
                        visited_nodes: 1,
                        node_limit_reached: false,
                        candidate_limit_reached: false,
                    },
                },
            },
        ));

    assert!(!app.process_background_jobs());
    assert!(!app.search_is_open());

    fs::remove_dir_all(root).expect("failed to remove temp tree");
}

#[test]
fn directory_reload_invalidates_both_closed_search_caches() {
    let root = temp_path("reload-invalidates-cache");
    fs::create_dir_all(root.join("alpha")).expect("failed to create initial folder");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.open_fuzzy_finder(SearchScope::Folders)
        .expect("failed to open search");
    wait_for_search_candidates(&mut app, 1);
    app.toggle_search_scope().unwrap();
    wait_for_search_candidates(&mut app, 0);
    assert_eq!(app.fuzzy_finder.caches.len(), 2);
    app.close_search_overlay();

    fs::create_dir_all(root.join("beta")).expect("failed to create new folder");
    let snapshot =
        crate::filesystem::load_directory_snapshot(&root, false, app.file_browser.sort_mode, true)
            .expect("failed to load directory snapshot");
    app.apply_directory_snapshot(
        PendingDirectoryLoad {
            token: 0,
            target_cwd: root.clone(),
            previous_cwd: root.clone(),
            previous_selected_path: None,
            previous_selection_name: None,
            reselect_path: None,
            history_mode: DirectoryHistoryMode::None,
            refresh_search: false,
            completion: DirectoryLoadCompletion::Keep,
        },
        snapshot,
    );

    assert!(app.fuzzy_finder.caches.is_empty());

    app.open_fuzzy_finder(SearchScope::Folders)
        .expect("failed to reopen search");
    assert!(
        app.search_is_loading(),
        "reopening search should rebuild instead of reusing the stale cache"
    );
    wait_for_search_candidates(&mut app, 2);

    fs::remove_dir_all(root).expect("failed to remove temp tree");
}

#[test]
fn refining_query_rechecks_full_candidate_set() {
    let root = temp_path("query-refine");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    let mut candidates = Vec::new();
    for index in 0..300 {
        let name = format!("f{index:03}");
        candidates.push(crate::fuzzy_finder::SearchCandidate {
            path: root.join(&name),
            name: name.clone(),
            name_key: name.clone(),
            relative: name.clone(),
            relative_key: name,
            is_dir: true,
            symlink: None,
        });
    }
    candidates.push(crate::fuzzy_finder::SearchCandidate {
        path: root.join("fastfetch"),
        name: "fastfetch".to_string(),
        name_key: "fastfetch".to_string(),
        relative: "fastfetch".to_string(),
        relative_key: "fastfetch".to_string(),
        is_dir: true,
        symlink: None,
    });

    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: "f".to_string(),
        query_cursor: 1,
        candidates: Arc::new(candidates),
        matches: Vec::new(),
        cached_matches: HashMap::from([(String::new(), base_cache_entry((0..301).collect()))]),
        selected: 0,
        scroll: 0,
        loading: false,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });
    app.refresh_search_matches("");
    let fastfetch_index = app
        .fuzzy_finder
        .search
        .as_ref()
        .and_then(|search| {
            search
                .candidates
                .iter()
                .position(|candidate| candidate.relative == "fastfetch")
        })
        .expect("fastfetch candidate should exist");
    assert!(
        !app.fuzzy_finder
            .search
            .as_ref()
            .expect("search should be open")
            .matches
            .contains(&fastfetch_index)
    );

    if let Some(search) = &mut app.fuzzy_finder.search {
        search.query = "fastfetch".to_string();
    }
    app.refresh_search_matches("f");

    let search = app
        .fuzzy_finder
        .search
        .as_ref()
        .expect("search should be open");
    assert_eq!(search.matches.first().copied(), Some(fastfetch_index));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn emacs_keys_move_fuzzy_finder_selection_and_scroll() {
    let root = temp_path("emacs-selection");
    fs::create_dir(root.join("note-alpha")).unwrap();
    fs::create_dir(root.join("note-beta")).unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    app.open_fuzzy_finder(SearchScope::Folders).unwrap();
    wait_for_search_candidates(&mut app, 2);
    app.input.screen_regions.search_rows_visible = 1;

    for ch in "note".chars() {
        app.handle_event(Event::Key(KeyCode::Char(ch).into()))
            .unwrap();
    }

    for (ch, expected_row) in [('n', 1), ('n', 1), ('p', 0), ('p', 0)] {
        app.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char(ch),
            KeyModifiers::CONTROL,
        )))
        .unwrap();
        assert_eq!(
            app.fuzzy_finder.search.as_ref().unwrap().selected,
            expected_row
        );
        assert_eq!(app.search_scroll_top(), expected_row);
        assert_eq!(app.search_query(), "note");
    }

    for code in [KeyCode::Home, KeyCode::Down] {
        app.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT)))
            .unwrap();
    }
    assert_eq!(app.search_query_cursor(), 4);
    assert_eq!(app.search_scroll_top(), 0);

    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('a'),
        KeyModifiers::CONTROL,
    )))
    .unwrap();
    assert_eq!(app.search_query_cursor(), 0);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn search_query_cursor_inserts_and_deletes_in_place() {
    let root = temp_path("cursor-edit");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: "fatch".to_string(),
        query_cursor: 2,
        candidates: Arc::new(Vec::new()),
        matches: Vec::new(),
        cached_matches: HashMap::from([(String::new(), base_cache_entry(Vec::new()))]),
        selected: 0,
        scroll: 0,
        loading: false,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    app.handle_search_key(KeyEvent::from(KeyCode::Char('s')))
        .expect("typing should work");
    assert_eq!(app.search_query(), "fastch");
    assert_eq!(app.search_query_cursor(), 3);

    app.handle_search_key(KeyEvent::from(KeyCode::Left))
        .expect("moving cursor should work");
    app.handle_search_key(KeyEvent::from(KeyCode::Delete))
        .expect("delete should work");
    assert_eq!(app.search_query(), "fatch");
    assert_eq!(app.search_query_cursor(), 2);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn search_query_ctrl_arrows_move_across_word_boundaries() {
    let root = temp_path("cursor-word-move");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: "foo bar/baz".to_string(),
        query_cursor: "foo bar/baz".chars().count(),
        candidates: Arc::new(Vec::new()),
        matches: Vec::new(),
        cached_matches: HashMap::from([(String::new(), base_cache_entry(Vec::new()))]),
        selected: 0,
        scroll: 0,
        loading: false,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    app.handle_search_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL))
        .expect("ctrl-left should work");
    assert_eq!(app.search_query_cursor(), 8);

    app.handle_search_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL))
        .expect("ctrl-left should work");
    assert_eq!(app.search_query_cursor(), 4);

    app.handle_search_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL))
        .expect("ctrl-left should work");
    assert_eq!(app.search_query_cursor(), 0);

    app.handle_search_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL))
        .expect("ctrl-right should work");
    assert_eq!(app.search_query_cursor(), 4);

    app.handle_search_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL))
        .expect("ctrl-right should work");
    assert_eq!(app.search_query_cursor(), 8);

    app.handle_search_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL))
        .expect("ctrl-right should work");
    assert_eq!(app.search_query_cursor(), 11);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn search_query_ctrl_backspace_and_delete_remove_word_units() {
    let root = temp_path("cursor-word-delete");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: "foo bar/baz".to_string(),
        query_cursor: 8,
        candidates: Arc::new(Vec::new()),
        matches: Vec::new(),
        cached_matches: HashMap::from([(String::new(), base_cache_entry(Vec::new()))]),
        selected: 0,
        scroll: 0,
        loading: false,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    app.handle_search_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL))
        .expect("ctrl-backspace should work");
    assert_eq!(app.search_query(), "foo baz");
    assert_eq!(app.search_query_cursor(), 4);

    app.handle_search_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL))
        .expect("ctrl-delete should work");
    assert_eq!(app.search_query(), "foo ");
    assert_eq!(app.search_query_cursor(), 4);

    app.handle_search_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL))
        .expect("ctrl-delete at end should work");
    assert_eq!(app.search_query(), "foo ");
    assert_eq!(app.search_query_cursor(), 4);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn search_query_terminal_fallback_word_delete_bindings_work() {
    let root = temp_path("cursor-word-delete-fallbacks");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: "foo bar/baz".to_string(),
        query_cursor: 8,
        candidates: Arc::new(Vec::new()),
        matches: Vec::new(),
        cached_matches: HashMap::from([(String::new(), base_cache_entry(Vec::new()))]),
        selected: 0,
        scroll: 0,
        loading: false,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    app.handle_search_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL))
        .expect("ctrl-h should work as a backspace fallback");
    assert_eq!(app.search_query(), "foo baz");
    assert_eq!(app.search_query_cursor(), 4);

    app.handle_search_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .expect("ctrl-d should be ignored");
    assert_eq!(app.search_query(), "foo baz");
    assert_eq!(app.search_query_cursor(), 4);

    if let Some(search) = &mut app.fuzzy_finder.search {
        search.query = "foo bar baz".to_string();
        search.query_cursor = 4;
    }

    app.handle_search_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT))
        .expect("alt-d should work as a delete fallback");
    assert_eq!(app.search_query(), "foo baz");
    assert_eq!(app.search_query_cursor(), 4);

    if let Some(search) = &mut app.fuzzy_finder.search {
        search.query = "foo bar".to_string();
        search.query_cursor = 7;
    }

    app.handle_search_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL))
        .expect("ctrl-w should work as a backward word delete fallback");
    assert_eq!(app.search_query(), "foo ");
    assert_eq!(app.search_query_cursor(), 4);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn search_rows_ignore_stale_match_indexes() {
    let root = temp_path("stale-match-indexes");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Folders,
        query: String::new(),
        query_cursor: 0,
        candidates: Arc::new(Vec::new()),
        matches: vec![3],
        cached_matches: HashMap::from([(String::new(), base_cache_entry(vec![3]))]),
        selected: 0,
        scroll: 0,
        loading: false,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    assert!(app.search_rows(10).is_empty());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn confirm_search_selection_selects_file_already_in_current_directory() {
    let root = temp_path("search-select-current-file");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let alpha = root.join("alpha.txt");
    let beta = root.join("beta.txt");
    fs::write(&alpha, "alpha").expect("failed to write alpha");
    fs::write(&beta, "beta").expect("failed to write beta");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    assert_eq!(
        app.selected_entry().map(|entry| entry.path.as_path()),
        Some(alpha.as_path())
    );
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Files,
        query: "beta".to_string(),
        query_cursor: 4,
        candidates: Arc::new(vec![crate::fuzzy_finder::SearchCandidate {
            path: beta.clone(),
            name: "beta.txt".to_string(),
            name_key: "beta.txt".to_string(),
            relative: "beta.txt".to_string(),
            relative_key: "beta.txt".to_string(),
            is_dir: false,
            symlink: None,
        }]),
        matches: vec![0],
        cached_matches: HashMap::from([(String::new(), base_cache_entry(vec![0]))]),
        selected: 0,
        scroll: 0,
        loading: false,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    app.confirm_search_selection()
        .expect("search selection should succeed");

    assert!(app.fuzzy_finder.search.is_none());
    assert_eq!(app.file_browser.cwd, root);
    assert_eq!(
        app.selected_entry().map(|entry| entry.path.as_path()),
        Some(beta.as_path())
    );
    assert_eq!(app.status_message(), "Located beta.txt");

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn confirm_search_selection_keeps_overlay_open_when_reveal_fails() {
    let root = temp_path("reveal-fails");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    let missing = root.join("missing/file.txt");
    app.fuzzy_finder.search = Some(SearchState {
        scope: SearchScope::Files,
        query: "missing".to_string(),
        query_cursor: 7,
        candidates: Arc::new(vec![crate::fuzzy_finder::SearchCandidate {
            path: missing,
            name: "file.txt".to_string(),
            name_key: "file.txt".to_string(),
            relative: "missing/file.txt".to_string(),
            relative_key: "missing/file.txt".to_string(),
            is_dir: false,
            symlink: None,
        }]),
        matches: vec![0],
        cached_matches: HashMap::from([(String::new(), base_cache_entry(vec![0]))]),
        selected: 0,
        scroll: 0,
        loading: false,
        error: None,
        stats: crate::fuzzy_finder::SearchIndexStats::default(),
    });

    assert!(app.confirm_search_selection().is_err());
    assert!(app.fuzzy_finder.search.is_some());
    assert_eq!(app.file_browser.cwd, root);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}
