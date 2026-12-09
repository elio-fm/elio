#[cfg(unix)]
use super::super::file_browser_pane::symlink_target_detail;
use super::super::file_browser_pane::{
    active_indicator_color, compact_entry_name_spans, focused_tile_content_bg, grid_tile_metadata,
    render_compact_list_row, render_compact_list_row_with_metadata,
};
use super::super::helpers;
use super::super::pane_layout::resolve_pane_layout;
use super::super::places_pane::render_places_pane;
use super::super::scrollbars::split_scrollbar_area;
use crate::app::{App, ScreenRegions};
use crate::config::PaneWeights;
use crate::file_operations::ClipOp;
use crate::places::{PlaceItem, PlaceKind, PlaceRow};
use crate::preview::default_code_preview_line_limit;
use crate::theme;
use crate::ui;
use crossterm::event::{Event, KeyCode, KeyEvent};
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

fn temp_path(label: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("elio-browser-{label}-{unique}"))
}

fn draw_ui(terminal: &mut Terminal<TestBackend>, app: &mut App) -> ScreenRegions {
    let mut screen_regions = ScreenRegions::default();
    terminal
        .draw(|frame| ui::render(frame, app, &mut screen_regions))
        .expect("ui should render");
    app.set_screen_regions(screen_regions.clone());
    screen_regions
}

#[test]
fn browser_tab_strip_exposes_activate_hit_regions_only_with_multiple_tabs() {
    let root = temp_path("tab-strip");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal should init");

    let one_tab = draw_ui(&mut terminal, &mut app);
    assert!(one_tab.tab_hits.is_empty());

    app.new_tab().expect("new tab should open");
    let tabs = draw_ui(&mut terminal, &mut app);
    assert_eq!(tabs.tab_hits.len(), 2);
    assert!(tabs.tab_hits[1].activate_rect.x > tabs.tab_hits[0].activate_rect.x);
    assert_eq!(tabs.tab_hits[1].index, 1);
    let active = tabs.tab_hits[1].activate_rect;
    assert_eq!(
        terminal.backend().buffer()[(active.x, active.y)].bg,
        theme::palette().selected_bg,
        "the active tab should use the same selection color as focused rows"
    );

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn browser_tab_strip_spans_the_preview_when_panes_are_side_by_side() {
    let root = temp_path("shared-tab-strip");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.new_tab().expect("new tab should open");
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal should init");

    let regions = draw_ui(&mut terminal, &mut app);
    let entries = regions.entries_panel.expect("browser panel should render");
    let preview = regions.preview_panel.expect("preview panel should render");
    let tab_y = entries.y.saturating_sub(1);

    assert_eq!(
        entries.y, preview.y,
        "panes should align below the tab strip"
    );
    assert_eq!(
        terminal.backend().buffer()[(preview.x, tab_y)].symbol(),
        " ",
        "the tab-strip background should continue across the preview pane"
    );

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn browser_tab_strip_distributes_width_across_folder_names() {
    let root = temp_path("tab-strip-folders");
    let first = root.join("first");
    let selected = root.join("selected_folder_with_a_very_long_name");
    fs::create_dir_all(&first).expect("failed to create first directory");
    fs::create_dir_all(&selected).expect("failed to create selected directory");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.cwd = first;
    app.new_tab().expect("new tab should open");
    app.file_browser.cwd = selected;
    let mut terminal = Terminal::new(TestBackend::new(25, 30)).expect("terminal should init");

    let regions = draw_ui(&mut terminal, &mut app);
    let entries = regions.entries_panel.expect("browser panel should render");
    let tab_row = rect_row_text(
        terminal.backend().buffer(),
        Rect::new(entries.x, entries.y.saturating_sub(1), entries.width, 1),
        entries.y.saturating_sub(1),
    );
    assert!(tab_row.contains("1 first"), "tab row: {tab_row:?}");
    assert!(tab_row.contains('…'), "tab row: {tab_row:?}");
    assert!(
        !tab_row.contains("selected_folder_with_a_very_long_name"),
        "long folder names should yield space to the other tabs"
    );

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn browser_tab_strip_keeps_every_tab_identifiable_at_a_narrow_width() {
    let root = temp_path("tab-strip-narrow-folders");
    let elio = root.join("elio");
    fs::create_dir_all(&elio).expect("failed to create tab directory");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.cwd = elio;
    for _ in 1..5 {
        app.new_tab().expect("new tab should open");
    }
    let mut terminal = Terminal::new(TestBackend::new(40, 30)).expect("terminal should init");

    let regions = draw_ui(&mut terminal, &mut app);
    let entries = regions.entries_panel.expect("browser panel should render");
    let tab_row = rect_row_text(
        terminal.backend().buffer(),
        Rect::new(entries.x, entries.y.saturating_sub(1), entries.width, 1),
        entries.y.saturating_sub(1),
    );
    for tab in 1..=5 {
        assert!(
            tab_row.contains(&format!("{tab} el…")),
            "tab {tab} should retain a compact folder label: {tab_row:?}"
        );
    }

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn browser_tab_strip_calls_the_trash_root_trash() {
    let root = temp_path("tab-strip-trash");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.in_trash = true;
    app.new_tab().expect("new tab should open");
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal should init");

    let regions = draw_ui(&mut terminal, &mut app);
    let entries = regions.entries_panel.expect("browser panel should render");
    let tab_row = rect_row_text(
        terminal.backend().buffer(),
        Rect::new(entries.x, entries.y.saturating_sub(1), entries.width, 1),
        entries.y.saturating_sub(1),
    );
    assert!(tab_row.contains("1 Trash"));
    assert!(tab_row.contains("2 Trash"));

    app.file_browser.directory_runtime.watch = None;
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp root");
}

fn wait_for_directory_counts(app: &mut App) {
    for _ in 0..100 {
        let _ = app.process_directory_item_count_timer();
        let _ = app.process_background_jobs();
        let all_visible_directory_counts_loaded = app
            .file_browser
            .entries
            .iter()
            .filter(|entry| entry.is_dir())
            .all(|entry| app.directory_item_count_label(entry).is_some());
        if all_visible_directory_counts_loaded {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out waiting for directory counts");
}

fn wait_for_background_preview(app: &mut App) {
    for _ in 0..200 {
        if app.process_background_jobs() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out waiting for background preview");
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect::<String>()
}

fn rect_row_text(buffer: &Buffer, rect: Rect, y: u16) -> String {
    (rect.x..rect.x.saturating_add(rect.width))
        .map(|x| buffer[(x, y)].symbol())
        .collect::<String>()
}

fn buffer_text(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| row_text(buffer, y))
        .collect::<Vec<_>>()
        .join("\n")
}

fn line_text(line: &ratatui::text::Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>()
}

fn rect_inside(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x.saturating_add(inner.width) <= outer.x.saturating_add(outer.width)
        && inner.y.saturating_add(inner.height) <= outer.y.saturating_add(outer.height)
}

#[test]
fn wide_browser_layout_keeps_entries_and_preview_side_by_side() {
    let root = temp_path("wide-browser-layout");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("report.txt"), "hello\nworld\n").expect("failed to write temp file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal should init");

    let state = draw_ui(&mut terminal, &mut app);
    let entries_panel = state
        .entries_panel
        .expect("entries panel should be rendered");
    let preview_panel = state
        .preview_panel
        .expect("preview panel should be rendered");
    let sidebar_rect = state
        .sidebar_hits
        .first()
        .map(|hit| hit.rect)
        .expect("sidebar should expose at least one hit rect");

    assert!(
        sidebar_rect.x.saturating_add(sidebar_rect.width) <= entries_panel.x,
        "wide layout should keep the sidebar to the left of the entries panel"
    );
    assert_eq!(
        entries_panel.y, preview_panel.y,
        "wide layout should align entries and preview panels on the same row"
    );
    assert_eq!(
        entries_panel.height, preview_panel.height,
        "wide layout should keep entries and preview panels at the same height"
    );
    assert!(
        entries_panel.x.saturating_add(entries_panel.width) <= preview_panel.x,
        "wide layout should place the preview panel to the right of the entries panel"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_browser_layout_keeps_entries_and_preview_side_by_side() {
    let root = temp_path("compact-browser-layout");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("report.txt"), "hello\nworld\n").expect("failed to write temp file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(66, 30)).expect("terminal should init");

    let state = draw_ui(&mut terminal, &mut app);
    let entries_panel = state
        .entries_panel
        .expect("entries panel should be rendered");
    let preview_panel = state
        .preview_panel
        .expect("preview panel should be rendered");

    assert!(
        entries_panel.x.saturating_add(entries_panel.width) <= preview_panel.x,
        "compact layout should keep the preview panel to the right of the entries panel"
    );
    assert_eq!(
        entries_panel.y, preview_panel.y,
        "compact layout should keep entries and preview aligned on the same row"
    );
    assert_eq!(
        entries_panel.height, preview_panel.height,
        "compact layout should keep entries and preview at the same height"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn item_details_overlay_renders_file_and_preview_metadata() {
    let root = temp_path("item-details-overlay");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let path = root.join("notes.txt");
    fs::write(&path, "hello").expect("failed to write temp file");

    let entry = crate::filesystem::entry_from_path(path, "notes.txt".to_string())
        .expect("entry should load");
    let details = crate::item_details::ItemDetails::from_entry(
        &entry,
        crate::terminal_images::ImageProtocol::None,
        None,
        crate::item_details::PreviewMetadata {
            document_author: Some("Example Author".to_string()),
            document_page_count: Some("3".to_string()),
            audio_artist: Some("Example Artist".to_string()),
            audio_album: Some("Example Album".to_string()),
            archive_entry_count: Some(14),
            archive_unpacked_size: Some(57_300_000),
            archive_password_protected: Some(false),
            ..crate::item_details::PreviewMetadata::default()
        },
    );
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.overlays.item_details = Some(details);

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal should init");
    let state = draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(state.item_details_panel.is_some());
    for expected in [
        "Item details",
        "notes.txt",
        "Text file",
        "Example Author",
        "3",
        "Example Artist",
        "Example Album",
        "14 items",
        "57.3 MB",
        "Password",
    ] {
        assert!(
            rendered.contains(expected),
            "item details overlay should render {expected:?}:\n{rendered}"
        );
    }
    assert!(rendered.contains("Created"));
    assert!(rendered.contains("Modified"));
    assert!(!rendered.contains("Document created"));
    assert!(!rendered.contains("Document modified"));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn short_item_details_overlay_scrolls_to_the_final_rows() {
    let root = temp_path("short-item-details-overlay");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let path = root.join("archive.zip");
    fs::write(&path, "archive").expect("failed to write temp archive");
    let entry = crate::filesystem::entry_from_path(path, "archive.zip".to_string())
        .expect("entry should load");
    let details = crate::item_details::ItemDetails::from_entry(
        &entry,
        crate::terminal_images::ImageProtocol::None,
        None,
        crate::item_details::PreviewMetadata {
            archive_entry_count: Some(14),
            archive_unpacked_size: Some(57_300_000),
            archive_password_protected: Some(false),
            document_author: Some("Example Author".to_owned()),
            document_page_count: Some("123".to_owned()),
            ..crate::item_details::PreviewMetadata::default()
        },
    );
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.overlays.item_details = Some(details);
    let mut terminal = Terminal::new(TestBackend::new(40, 12)).expect("terminal should init");

    let state = draw_ui(&mut terminal, &mut app);
    assert!(state.item_details_scroll_max > 0);
    assert!(
        state
            .scrollbar_hits
            .iter()
            .any(|hit| hit.target == crate::app::ScrollbarTarget::ItemDetails)
    );

    app.overlays.item_details_scroll = state.item_details_scroll_max;
    let _state = draw_ui(&mut terminal, &mut app);
    assert!(buffer_text(terminal.backend().buffer()).contains("Location"));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn item_details_directory_size_updates_from_calculating_to_total() {
    let root = temp_path("item-details-directory-summary");
    let directory = root.join("folder");
    fs::create_dir_all(&directory).expect("failed to create test folder");
    let entry = crate::filesystem::entry_from_path(directory.clone(), "folder".to_owned())
        .expect("folder entry should load");
    let details = crate::item_details::ItemDetails::from_entry(
        &entry,
        crate::terminal_images::ImageProtocol::None,
        None,
        crate::item_details::PreviewMetadata::default(),
    );
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.overlays.item_details = Some(details);
    app.preview.state.directory_stats = Some(crate::preview::PreviewDirectoryStatsState::Loading {
        token: 1,
        path: directory.clone(),
    });
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal should init");

    let _state = draw_ui(&mut terminal, &mut app);
    assert!(buffer_text(terminal.backend().buffer()).contains("Calculating…"));

    app.preview.state.directory_stats =
        Some(crate::preview::PreviewDirectoryStatsState::Complete {
            token: 1,
            path: directory,
            stats: crate::filesystem::DirectoryStats {
                item_count: 3,
                folder_count: 1,
                file_count: 2,
                total_size_bytes: 1_500,
            },
        });
    let _state = draw_ui(&mut terminal, &mut app);
    assert!(buffer_text(terminal.backend().buffer()).contains("3 items • 1.5 kB"));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn item_details_renders_symlink_and_broken_target_details() {
    use std::os::unix::fs::symlink;

    let root = temp_path("item-details-symlink-target");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let target = root.join("target.txt");
    let linked = root.join("linked.txt");
    let broken = root.join("broken.txt");
    fs::write(&target, "target").expect("failed to write target");
    symlink("target.txt", &linked).expect("failed to create symlink");
    symlink("missing.txt", &broken).expect("failed to create broken symlink");

    for (path, expected) in [(&linked, "target.txt"), (&broken, "missing.txt")] {
        let entry = crate::filesystem::entry_from_path(
            path.to_path_buf(),
            path.file_name().unwrap().to_string_lossy().into_owned(),
        )
        .expect("symlink entry should load");
        let details = crate::item_details::ItemDetails::from_entry(
            &entry,
            crate::terminal_images::ImageProtocol::None,
            None,
            crate::item_details::PreviewMetadata::default(),
        );
        let mut app = App::new_at(root.clone()).expect("app should load temp directory");
        app.overlays.item_details = Some(details);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal should init");
        let _state = draw_ui(&mut terminal, &mut app);
        let rendered = buffer_text(terminal.backend().buffer());
        assert!(rendered.contains("Link target"));
        assert!(rendered.contains(expected));
    }

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn item_details_renders_trash_origin_and_timestamp() {
    let root = temp_path("item-details-trash-metadata");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let path = root.join("notes.txt");
    fs::write(&path, "notes").expect("failed to write test item");
    let entry = crate::filesystem::entry_from_path(path, "notes.txt".to_owned())
        .expect("entry should load");
    let mut details = crate::item_details::ItemDetails::from_entry(
        &entry,
        crate::terminal_images::ImageProtocol::None,
        None,
        crate::item_details::PreviewMetadata::default(),
    );
    details.original_location = Some(PathBuf::from("/original/notes.txt"));
    details.trashed_at = Some(SystemTime::now());
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.overlays.item_details = Some(details);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal should init");

    let _state = draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Original location"));
    assert!(rendered.contains("/original"));
    assert!(rendered.contains("Trashed"));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn list_view_ignores_grid_zoom_levels() {
    let root = temp_path("list-view-ignores-grid-zoom");
    fs::create_dir_all(&root).expect("failed to create temp root");
    for name in ["a.txt", "b.txt", "c.txt"] {
        fs::write(root.join(name), name).expect("failed to write temp file");
    }

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.view_mode = crate::file_browser::ViewMode::List;
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    app.file_browser.zoom_level = 0;
    let compact = draw_ui(&mut terminal, &mut app);

    app.file_browser.zoom_level = 2;
    let zoomed = draw_ui(&mut terminal, &mut app);

    assert_eq!(compact.metrics.rows_visible, zoomed.metrics.rows_visible);
    assert_eq!(
        compact
            .entry_hits
            .first()
            .expect("row should exist")
            .rect
            .height,
        zoomed
            .entry_hits
            .first()
            .expect("row should exist")
            .rect
            .height,
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn wide_browser_layout_uses_default_sidebar_width() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 140,
            height: 20,
        },
        None,
        true,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");
    let preview = layout.preview.expect("preview should be visible");

    assert_eq!(sidebar.width, 18);
    assert_eq!(sidebar.width + entries.width + preview.width, 140);
}

#[test]
fn narrowing_horizontal_browser_layout_starts_shrinking_sidebar_early() {
    for (width, expected_sidebar_width) in [
        (104, 18),
        (100, 18),
        (96, 18),
        (95, 17),
        (88, 16),
        (80, 14),
        (72, 12),
        (68, 11),
        (64, 5),
        (56, 5),
        (46, 5),
    ] {
        let layout = resolve_pane_layout(
            Rect {
                x: 0,
                y: 0,
                width,
                height: 20,
            },
            None,
            true,
            false,
        );

        assert_eq!(
            layout.places.expect("sidebar should be visible").width,
            expected_sidebar_width
        );
    }
}

#[test]
fn narrow_legacy_layout_keeps_preview_without_starving_files() {
    for (width, height, expect_sidebar, expect_stacked) in [
        (54, 24, true, true),
        (45, 24, true, true),
        (39, 28, true, true),
        (46, 20, true, false),
        (45, 23, true, false),
        (20, 18, false, true),
    ] {
        let layout = resolve_pane_layout(
            Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            None,
            true,
            false,
        );

        let entries = layout.file_browser.expect("entries should be visible");
        let preview = layout.preview.expect("preview should be visible");
        assert_eq!(layout.places.is_some(), expect_sidebar, "width {width}");
        if let Some(sidebar) = layout.places {
            assert_eq!(sidebar.width, 5, "width {width}");
        }
        if expect_stacked {
            assert_eq!(entries.x, preview.x, "width {width} should stay stacked");
            assert!(
                preview.y > entries.y,
                "width {width} should keep preview below files"
            );
            assert_eq!(entries.width, preview.width);
        } else {
            assert_eq!(
                entries.y, preview.y,
                "width {width} should remain horizontal"
            );
            assert_eq!(
                layout.places.map_or(0, |sidebar| sidebar.width) + entries.width + preview.width,
                width
            );
        }
    }
}

#[test]
fn weighted_layout_splits_three_panes_across_the_available_width() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 140,
            height: 20,
        },
        Some(PaneWeights {
            places: 10,
            files: 45,
            preview: 45,
        }),
        true,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");
    let preview = layout.preview.expect("preview should be visible");

    assert!(sidebar.width >= 16);
    assert!(entries.width >= 28);
    assert!(preview.width >= 24);
    assert_eq!(sidebar.width + entries.width + preview.width, 140);
    assert_eq!(sidebar.x.saturating_add(sidebar.width), entries.x);
    assert_eq!(entries.x.saturating_add(entries.width), preview.x);
}

#[test]
fn weighted_layout_can_hide_the_sidebar() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 110,
            height: 20,
        },
        Some(PaneWeights {
            places: 0,
            files: 60,
            preview: 50,
        }),
        true,
        false,
    );

    let entries = layout.file_browser.expect("entries should be visible");
    let preview = layout.preview.expect("preview should be visible");

    assert_eq!(layout.places, None);
    assert!(entries.width >= 28);
    assert!(preview.width >= 24);
    assert_eq!(entries.width, 60);
    assert_eq!(preview.width, 50);
    assert_eq!(entries.x.saturating_add(entries.width), preview.x);
}

#[test]
fn weighted_layout_hides_the_preview_when_requested() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 20,
        },
        Some(PaneWeights {
            places: 15,
            files: 85,
            preview: 0,
        }),
        true,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");

    assert_eq!(layout.preview, None);
    assert!(sidebar.width >= 16);
    assert!(entries.width >= 28);
    assert_eq!(sidebar.width + entries.width, 100);
}

#[test]
fn fullscreen_preview_uses_body_without_browser_panes() {
    let area = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 20,
    };
    let layout = resolve_pane_layout(area, None, true, true);

    assert_eq!(layout.places, None);
    assert_eq!(layout.file_browser, None);
    assert_eq!(layout.preview, Some(area));
}

#[test]
fn preview_toggle_hides_preview_without_collapsing_legacy_sidebar() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 20,
        },
        None,
        false,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");

    assert_eq!(layout.preview, None);
    assert_eq!(sidebar.width, 18);
    assert_eq!(sidebar.width + entries.width, 100);
}

#[test]
fn preview_toggle_keeps_icon_sidebar_at_stacked_breakpoint_width() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 21,
            height: 20,
        },
        None,
        false,
        false,
    );

    let sidebar = layout.places.expect("icon sidebar should stay visible");
    let entries = layout.file_browser.expect("entries should be visible");

    assert_eq!(layout.preview, None);
    assert_eq!(sidebar.width, 5);
    assert_eq!(entries.width, 16);
}

#[test]
fn preview_toggle_hides_preview_without_changing_config_weights() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 20,
        },
        Some(PaneWeights {
            places: 15,
            files: 40,
            preview: 45,
        }),
        false,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");

    assert_eq!(layout.preview, None);
    assert_eq!(sidebar.width + entries.width, 100);
}

#[test]
fn weighted_layout_uses_horizontal_layout_when_visible_panes_fit_minimums() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 120,
            height: 20,
        },
        Some(PaneWeights {
            places: 10,
            files: 45,
            preview: 45,
        }),
        true,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");
    let preview = layout.preview.expect("preview should be visible");

    assert!(sidebar.width >= 16);
    assert!(entries.width >= 28);
    assert!(preview.width >= 24);
    assert_eq!(entries.y, preview.y);
    assert_eq!(entries.height, preview.height);
    assert_eq!(sidebar.width + entries.width + preview.width, 120);
}

#[test]
fn weighted_layout_stacks_preview_when_width_is_tight_and_height_is_sufficient() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 60,
            height: 20,
        },
        Some(PaneWeights {
            places: 10,
            files: 45,
            preview: 45,
        }),
        true,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");
    let preview = layout.preview.expect("preview should be visible");

    assert!(sidebar.width >= 16);
    assert_eq!(entries.x, preview.x);
    assert_eq!(entries.width, preview.width);
    assert_eq!(entries.height, 11);
    assert_eq!(preview.height, 9);
}

#[test]
fn weighted_stacked_layout_respects_file_and_preview_height_weights() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 60,
            height: 60,
        },
        Some(PaneWeights {
            places: 10,
            files: 30,
            preview: 70,
        }),
        true,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");
    let preview = layout.preview.expect("preview should be visible");

    assert!(sidebar.width >= 16);
    assert_eq!(entries.x, preview.x);
    assert_eq!(entries.width, preview.width);
    assert_eq!(entries.height, 23);
    assert_eq!(preview.height, 37);
}

#[test]
fn weighted_stacked_layout_can_favor_files_over_preview() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 60,
            height: 60,
        },
        Some(PaneWeights {
            places: 10,
            files: 70,
            preview: 30,
        }),
        true,
        false,
    );

    let entries = layout.file_browser.expect("entries should be visible");
    let preview = layout.preview.expect("preview should be visible");

    assert_eq!(entries.x, preview.x);
    assert_eq!(entries.width, preview.width);
    assert_eq!(entries.height, 39);
    assert_eq!(preview.height, 21);
}

#[test]
fn weighted_layout_avoids_stacking_when_height_is_too_limited() {
    let layout = resolve_pane_layout(
        Rect {
            x: 0,
            y: 0,
            width: 60,
            height: 14,
        },
        Some(PaneWeights {
            places: 10,
            files: 45,
            preview: 45,
        }),
        true,
        false,
    );

    let sidebar = layout.places.expect("sidebar should be visible");
    let entries = layout.file_browser.expect("entries should be visible");

    assert!(sidebar.width >= 16);
    assert_eq!(layout.preview, None);
    assert_eq!(entries.y, 0);
    assert_eq!(entries.height, 14);
}

#[test]
fn sidebar_clamps_long_labels_when_width_is_tight() {
    let root = temp_path("sidebar-clamp");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.places.rows = vec![PlaceRow::Item(PlaceItem::new(
        PlaceKind::Downloads,
        "Downloads Directory",
        "D",
        root.clone(),
        root.clone(),
    ))];

    let mut terminal = Terminal::new(TestBackend::new(14, 5)).expect("terminal should init");
    let mut screen_regions = ScreenRegions::default();
    terminal
        .draw(|frame| {
            render_places_pane(
                frame,
                frame.area(),
                &app,
                &mut screen_regions,
                theme::palette(),
            );
        })
        .expect("sidebar should render");

    let rendered = buffer_text(terminal.backend().buffer());
    assert!(
        rendered.contains("D Download…"),
        "expected the narrow sidebar to use a one-cell icon gap and clamp long labels, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn sidebar_uses_icons_only_at_icon_width() {
    let root = temp_path("sidebar-icon-only");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.places.rows = vec![
        PlaceRow::Section { title: "Devices" },
        PlaceRow::Item(PlaceItem::new(
            PlaceKind::Downloads,
            "Downloads Directory",
            "D",
            root.clone(),
            root.clone(),
        )),
    ];

    let mut terminal = Terminal::new(TestBackend::new(5, 5)).expect("terminal should init");
    let mut screen_regions = ScreenRegions::default();
    terminal
        .draw(|frame| {
            render_places_pane(
                frame,
                frame.area(),
                &app,
                &mut screen_regions,
                theme::palette(),
            );
        })
        .expect("sidebar should render");

    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("D"));
    assert!(!rendered.contains("Places"));
    assert!(!rendered.contains("Devices"));
    assert!(!rendered.contains("Down"));
    assert_eq!(screen_regions.sidebar_hits.len(), 1);
    assert_eq!(screen_regions.sidebar_hits[0].path, root);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn sidebar_sections_render_without_creating_click_targets() {
    let root = temp_path("sidebar-sections");
    let drive = root.join("usb");
    fs::create_dir_all(&drive).expect("failed to create temp dirs");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.places.rows = vec![
        PlaceRow::Section { title: "Devices" },
        PlaceRow::Item(PlaceItem::new(
            PlaceKind::Device { removable: true },
            "Vacation",
            "U",
            drive.clone(),
            drive.clone(),
        )),
    ];

    let mut terminal = Terminal::new(TestBackend::new(18, 6)).expect("terminal should init");
    let mut screen_regions = ScreenRegions::default();
    terminal
        .draw(|frame| {
            render_places_pane(
                frame,
                frame.area(),
                &app,
                &mut screen_regions,
                theme::palette(),
            );
        })
        .expect("sidebar should render");

    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Devices"));
    assert!(
        row_text(terminal.backend().buffer(), 1).contains("│ Devices"),
        "section labels should align with the panel title, got: {rendered:?}"
    );
    assert_eq!(screen_regions.sidebar_hits.len(), 1);
    assert_eq!(screen_regions.sidebar_hits[0].path, drive);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn sidebar_marks_symlinked_place_active_by_identity_path() {
    use std::os::unix::fs::symlink;

    let root = temp_path("sidebar-symlink-active");
    let target = root.join("target");
    let linked = root.join("linked");
    fs::create_dir_all(&target).expect("failed to create target dir");
    symlink(&target, &linked).expect("failed to create sidebar symlink");

    let target_identity = target.canonicalize().expect("target should canonicalize");
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.cwd = target_identity.clone();
    app.places.rows = vec![PlaceRow::Item(PlaceItem::new(
        PlaceKind::Custom,
        "Linked",
        "L",
        linked.clone(),
        target_identity,
    ))];

    let mut terminal = Terminal::new(TestBackend::new(18, 4)).expect("terminal should init");
    let mut screen_regions = ScreenRegions::default();
    terminal
        .draw(|frame| {
            render_places_pane(
                frame,
                frame.area(),
                &app,
                &mut screen_regions,
                theme::palette(),
            );
        })
        .expect("sidebar should render");

    assert!(
        row_text(terminal.backend().buffer(), 1).contains("▌"),
        "symlinked sidebar place should render as active"
    );
    assert_eq!(screen_regions.sidebar_hits.len(), 1);
    assert_eq!(screen_regions.sidebar_hits[0].path, linked);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn split_scrollbar_area_only_reserves_a_column_when_width_allows() {
    let tight = Rect {
        x: 3,
        y: 4,
        width: 5,
        height: 7,
    };
    let (content, scrollbar) = split_scrollbar_area(tight);
    assert_eq!(content, tight);
    assert_eq!(scrollbar, None);

    let roomy = Rect {
        x: 8,
        y: 2,
        width: 6,
        height: 9,
    };
    let (content, scrollbar) = split_scrollbar_area(roomy);
    let scrollbar = scrollbar.expect("wide enough areas should reserve a scrollbar column");
    assert_eq!(content.width, 5);
    assert_eq!(scrollbar.width, 1);
    assert_eq!(content.height, roomy.height);
    assert_eq!(scrollbar.height, roomy.height);
    assert_eq!(scrollbar.x, content.x.saturating_add(content.width));
}

#[test]
fn grid_view_keeps_entry_hits_inside_the_entries_panel() {
    let root = temp_path("grid-layout-hits");
    fs::create_dir_all(&root).expect("failed to create temp root");
    for index in 0..12 {
        fs::write(root.join(format!("item-{index:02}.txt")), "content\n")
            .expect("failed to write temp file");
    }

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.view_mode = crate::file_browser::ViewMode::Grid;
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal should init");

    let state = draw_ui(&mut terminal, &mut app);
    let entries_panel = state
        .entries_panel
        .expect("entries panel should be rendered");

    assert!(
        state.metrics.cols >= 2,
        "wide grid layouts should expose multiple columns through view metrics"
    );
    assert!(
        !state.entry_hits.is_empty(),
        "grid rendering should expose hit rects for visible entries"
    );
    for hit in &state.entry_hits {
        assert!(
            rect_inside(entries_panel, hit.rect),
            "entry hit {:?} should stay inside the entries panel {:?}",
            hit.rect,
            entries_panel
        );
    }

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn grid_view_only_bolds_the_focused_entry_name() {
    let root = temp_path("grid-focused-name-weight");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("focused.txt"), "focused\n").expect("failed to create focused file");
    fs::write(root.join("other.txt"), "other\n").expect("failed to create other file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.view_mode = crate::file_browser::ViewMode::Grid;
    let focused_index = app.file_browser.selected;
    let other_index = app
        .file_browser
        .entries
        .iter()
        .position(|entry| entry.name == "other.txt")
        .expect("other entry should be present");
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal should init");

    let state = draw_ui(&mut terminal, &mut app);
    let buffer = terminal.backend().buffer();
    let name_is_bold = |entry_index: usize, first_char: &str| {
        let rect = state.entry_hits[entry_index].rect;
        let x = (rect.x..rect.x.saturating_add(rect.width))
            .find(|&x| buffer[(x, rect.y)].symbol() == first_char)
            .expect("entry name should be rendered in its tile");
        buffer[(x, rect.y)]
            .modifier
            .contains(ratatui::style::Modifier::BOLD)
    };

    assert!(name_is_bold(focused_index, "f"));
    assert!(!name_is_bold(other_index, "o"));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn grid_view_uses_focus_background_for_the_entire_tile() {
    let root = temp_path("grid-focused-tile");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("focused.txt"), "focused\n").expect("failed to create focused file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.view_mode = crate::file_browser::ViewMode::Grid;
    let focused_index = app.file_browser.selected;
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal should init");

    let state = draw_ui(&mut terminal, &mut app);
    let rect = state.entry_hits[focused_index].rect;
    let buffer = terminal.backend().buffer();

    assert_eq!(buffer[(rect.x, rect.y)].bg, theme::palette().selected_bg);
    for y in rect.y..rect.y.saturating_add(rect.height) {
        assert_eq!(buffer[(rect.x, y)].symbol(), "▌");
        assert_eq!(buffer[(rect.x, y)].fg, theme::palette().selected_border);
    }
    assert_eq!(
        buffer[(rect.x, rect.y.saturating_add(1))].bg,
        focused_tile_content_bg(theme::palette().selected_bg)
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn grid_view_marks_space_selected_entry_with_a_full_height_indicator() {
    let root = temp_path("grid-focus-and-selection");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("focused.txt"), "focused\n").expect("failed to create focused file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.view_mode = crate::file_browser::ViewMode::Grid;
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(' '))))
        .expect("space selection should succeed");
    let focused_index = app.file_browser.selected;
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal should init");

    let state = draw_ui(&mut terminal, &mut app);
    let rect = state.entry_hits[focused_index].rect;
    let buffer = terminal.backend().buffer();

    assert_eq!(buffer[(rect.x, rect.y)].bg, theme::palette().selected_bg);
    for y in rect.y..rect.y.saturating_add(rect.height) {
        assert_eq!(buffer[(rect.x, y)].symbol(), "▌");
        assert_eq!(buffer[(rect.x, y)].fg, theme::palette().selection_bar);
    }

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn transparent_focus_indicator_is_hidden_without_affecting_mark_indicators() {
    let palette = crate::theme::Palette {
        selected_border: Color::Reset,
        selection_bar: Color::Green,
        yank_bar: Color::Blue,
        cut_bar: Color::Red,
        ..theme::palette()
    };

    assert_eq!(active_indicator_color(None, false, true, palette), None);
    assert_eq!(
        active_indicator_color(None, true, true, palette),
        Some(Color::Green)
    );
    assert_eq!(
        active_indicator_color(Some(ClipOp::Yank), true, true, palette),
        Some(Color::Blue)
    );
    assert_eq!(
        active_indicator_color(Some(ClipOp::Cut), true, true, palette),
        Some(Color::Red)
    );
}

#[test]
fn preview_title_row_is_cleared_when_switching_to_shorter_names() {
    let root = temp_path("preview-title");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(
        root.join("a-this-is-a-very-long-preview-marker-name.txt"),
        "first\n",
    )
    .expect("failed to write long file");
    fs::write(root.join("b.txt"), "second\n").expect("failed to write short file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    let initial_state = draw_ui(&mut terminal, &mut app);
    let preview_panel = initial_state
        .preview_panel
        .expect("preview panel should be rendered");
    let initial_title = rect_row_text(terminal.backend().buffer(), preview_panel, preview_panel.y);
    assert!(
        initial_title.contains("a-this-is-a-very"),
        "expected initial preview title row to show the long file name, got: {initial_title:?}"
    );

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Down)))
        .expect("selection change should succeed");
    let second_state = draw_ui(&mut terminal, &mut app);
    let second_preview_panel = second_state
        .preview_panel
        .expect("preview panel should still be rendered");
    let second_title = rect_row_text(
        terminal.backend().buffer(),
        second_preview_panel,
        second_preview_panel.y,
    );

    assert!(
        second_title.contains("b.txt"),
        "expected second preview title row to show the shorter file name, got: {second_title:?}"
    );
    assert!(
        !second_title.contains("a-this-is-a-very"),
        "stale preview title text remained after rerender: {second_title:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
#[cfg(not(windows))] // Windows rejects filenames containing \r
fn filenames_with_control_characters_are_rendered_safely() {
    let root = temp_path("control-char-name");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("bad\rname.c"), "int main(void) { return 0; }\n")
        .expect("failed to write control-char file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(
        rendered.contains("bad^Mname.c"),
        "expected control characters to be sanitized in the UI, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn preview_panel_does_not_repeat_generic_metadata() {
    let root = temp_path("preview-details");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("report.txt"), "hello\n").expect("failed to write temp file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(
        !rendered.contains("Type     "),
        "preview panel should not repeat generic type metadata, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("Size     "),
        "preview panel should not repeat generic size metadata, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("Modified "),
        "preview panel should not repeat generic modified metadata, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn entries_and_preview_panels_keep_top_border_segments() {
    let root = temp_path("panel-top-borders");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("report.txt"), "hello\nworld\n").expect("failed to write temp file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    let state = draw_ui(&mut terminal, &mut app);
    let entries_panel = state
        .entries_panel
        .expect("entries panel should be rendered");
    let preview_panel = state
        .preview_panel
        .expect("preview panel should be rendered");

    let entries_top = row_text(terminal.backend().buffer(), entries_panel.y);
    let preview_top = row_text(terminal.backend().buffer(), preview_panel.y);

    assert!(
        entries_top.contains("─"),
        "expected entries panel to keep top border segments, got: {entries_top:?}"
    );
    assert!(
        preview_top.contains("─"),
        "expected preview panel to keep top border segments, got: {preview_top:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn preview_header_detail_uses_compact_labels_before_final_clamp() {
    let root = temp_path("preview-header-clamp");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let total_lines = default_code_preview_line_limit() + 40;
    // Short lines so all total_lines fit within 64 KiB (source_line_count is
    // immediately known), but total_lines exceeds the 800-line cap so
    // line truncation fires and the header shows the semantic coverage.
    let contents = (1..=total_lines)
        .map(|index| format!("line {index} {}", "word ".repeat(3)))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(root.join("report.txt"), contents).expect("failed to write temp file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(64, 28)).expect("terminal should init");
    wait_for_background_preview(&mut app);

    let state = draw_ui(&mut terminal, &mut app);
    let preview_panel = state
        .preview_panel
        .expect("preview panel should be rendered");
    let header_row = row_text(terminal.backend().buffer(), preview_panel.y + 1);

    assert!(
        header_row.contains("Text"),
        "expected preview header row to contain the section label, got: {header_row:?}"
    );
    let expected_line_coverage = format!("{} / {total_lines}", default_code_preview_line_limit());
    assert!(
        header_row.contains(&expected_line_coverage),
        "expected preview header row to show semantic line coverage, got: {header_row:?}"
    );
    assert!(
        !header_row.contains(&format!("{}-line cap", default_code_preview_line_limit())),
        "expected preview header row to avoid internal cap wording, got: {header_row:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn directory_preview_header_drops_contents_label_before_item_count() {
    let root = temp_path("directory-preview-header-tight");
    let folder = root.join("folder");
    fs::create_dir_all(&folder).expect("failed to create folder");
    for index in 0..27 {
        fs::write(folder.join(format!("child-{index}.txt")), "x")
            .expect("failed to write child file");
    }

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut narrow = Terminal::new(TestBackend::new(60, 24)).expect("terminal should init");
    wait_for_background_preview(&mut app);

    let state = draw_ui(&mut narrow, &mut app);
    let preview_panel = state
        .preview_panel
        .expect("preview panel should be rendered");
    let narrow_header = row_text(narrow.backend().buffer(), preview_panel.y + 1);
    assert!(
        narrow_header.contains("27 items"),
        "expected tight directory header to keep the item count, got: {narrow_header:?}"
    );
    assert!(
        !narrow_header.contains("Contents"),
        "expected tight directory header to drop the less useful section label, got: {narrow_header:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn visible_directory_rows_show_cached_item_counts() {
    let root = temp_path("directory-counts");
    let photos = root.join("photos");
    fs::create_dir_all(&photos).expect("failed to create folder");
    fs::write(photos.join("one.jpg"), "a").expect("failed to write first file");
    fs::write(photos.join("two.jpg"), "b").expect("failed to write second file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    draw_ui(&mut terminal, &mut app);
    wait_for_directory_counts(&mut app);
    draw_ui(&mut terminal, &mut app);

    let rendered = buffer_text(terminal.backend().buffer());
    assert!(
        rendered.contains("2 items"),
        "expected visible directory rows to show cached item counts, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_entry_name_padding_does_not_inherit_underlining() {
    let root = temp_path("underlined-compact-name-padding");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("src"), "").expect("failed to create entry");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.name == "src")
        .expect("entry should be present");
    let spans = compact_entry_name_spans(
        entry,
        20,
        None,
        false,
        Style::default().add_modifier(Modifier::UNDERLINED),
        Style::default(),
    );

    assert_eq!(spans[0].content, "src");
    assert!(spans[0].style.add_modifier.contains(Modifier::UNDERLINED));
    assert_eq!(spans[1].content, " ".repeat(17));
    assert!(!spans[1].style.add_modifier.contains(Modifier::UNDERLINED));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_use_resolved_icon_colors_for_names_when_enabled() {
    let root = temp_path("colored-compact-list-name");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("main.rs"), "fn main() {}\n").expect("failed to create Rust file");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.name == "main.rs")
        .expect("Rust file should be present");
    let appearance = theme::resolve_browser_entry(entry);
    let mut palette = theme::palette();
    palette.colored_names = true;
    let line = render_compact_list_row(&app, entry, false, 80, palette);
    let name = line
        .spans
        .iter()
        .find(|span| span.content.trim_end() == entry.name)
        .expect("compact row should contain the entry name");

    assert_eq!(name.style.fg, Some(appearance.color));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn selected_cut_compact_list_rows_keep_resolved_name_colors_and_bold() {
    let root = temp_path("selected-cut-compact-list-name");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("main.rs"), "fn main() {}\n").expect("failed to create Rust file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.cut();
    let entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.name == "main.rs")
        .expect("Rust file should be present");
    let appearance = theme::resolve_browser_entry(entry);
    let mut palette = theme::palette();
    palette.colored_names = true;
    let line = render_compact_list_row(&app, entry, true, 80, palette);
    let name = line
        .spans
        .iter()
        .find(|span| span.content.trim_end() == entry.name)
        .expect("compact row should contain the entry name");

    assert_eq!(name.style.fg, Some(appearance.color));
    assert!(
        name.style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD)
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_keep_metadata_visible_for_wide_names() {
    let root = temp_path("wide-list-metadata");
    let series = root.join("北斗の拳究極版北斗の拳究極版北斗の拳究極版北斗の拳究極版");
    fs::create_dir_all(&series).expect("failed to create series folder");
    for index in 0..10 {
        fs::write(series.join(format!("chapter-{index}.txt")), "x")
            .expect("failed to write child file");
    }

    let epub_path = root.join("北斗の拳究極版北斗の拳究極版北斗の拳究極版北斗の拳究極版13.epub");
    let epub = fs::File::create(&epub_path).expect("failed to create epub");
    epub.set_len(13_000_000).expect("failed to size epub");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    draw_ui(&mut terminal, &mut app);
    wait_for_directory_counts(&mut app);
    let state = draw_ui(&mut terminal, &mut app);
    let entries_panel = state
        .entries_panel
        .expect("entries panel should be rendered");

    let rows = (entries_panel.y..entries_panel.y.saturating_add(entries_panel.height))
        .map(|y| rect_row_text(terminal.backend().buffer(), entries_panel, y))
        .collect::<Vec<_>>();
    let rendered = rows.join("\n");
    let folder_row = rows
        .iter()
        .find(|row| row.contains("10 items"))
        .expect("folder row should keep its item count visible");
    let epub_row = rows
        .iter()
        .find(|row| row.contains("13 MB"))
        .expect("epub row should keep its size visible");

    assert!(
        rendered.contains("10 items") && rendered.contains("13 MB"),
        "expected wide-name rows to keep full metadata visible, got: {rendered:?}"
    );
    assert!(
        folder_row.contains("10 items"),
        "expected wide directory rows to keep the item count visible, got: {folder_row:?}"
    );
    assert!(
        epub_row.contains("13 MB"),
        "expected wide epub rows to keep the file size visible, got: {epub_row:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_do_not_push_metadata_into_a_far_right_column() {
    let root = temp_path("wide-list-column-spacing");
    let file_path = root.join("north-star-chronicles-deluxe-edition-volume-13.cbz");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let file = fs::File::create(&file_path).expect("failed to create test file");
    file.set_len(13_000_000).expect("failed to size test file");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let entry = app
        .file_browser
        .entries
        .first()
        .expect("entry should be present");
    let rendered = line_text(&render_compact_list_row(
        &app,
        entry,
        true,
        220,
        theme::palette(),
    ));
    let detail_index = rendered
        .find("13 MB")
        .expect("wide compact row should keep the size metadata visible");
    let detail_column = helpers::display_width(&rendered[..detail_index]);
    let trailing_gap = 220usize.saturating_sub(helpers::display_width(&rendered));

    assert!(
        detail_column > 90,
        "expected wide compact-row metadata to move toward the right edge, got: {rendered:?}"
    );
    assert!(
        trailing_gap <= 1,
        "expected wide compact-row metadata to stay near the right edge, got trailing_gap={trailing_gap} row={rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_hide_metadata_early_on_tight_widths() {
    let root = temp_path("compact-list-priority");
    let file_path = root.join("north-star-chronicles-deluxe-edition.cbz");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let file = fs::File::create(&file_path).expect("failed to create test file");
    file.set_len(13_000_000).expect("failed to size test file");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let entry = app
        .file_browser
        .entries
        .first()
        .expect("entry should be present");
    let rendered = line_text(&render_compact_list_row(
        &app,
        entry,
        true,
        24,
        theme::palette(),
    ));

    assert!(
        rendered.contains("north"),
        "expected the compact row to preserve the file name, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("13 MB"),
        "expected the compact row to hide size metadata first, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("ago"),
        "expected the compact row to hide modified metadata first, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
fn permissions_test_app(label: &str) -> (PathBuf, App) {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_path(label);
    fs::create_dir_all(&root).expect("failed to create temp root");
    let file_path = root.join("notes.txt");
    fs::write(&file_path, "hello").expect("failed to write test file");
    fs::set_permissions(&file_path, fs::Permissions::from_mode(0o640))
        .expect("failed to set test file permissions");
    let app = App::new_at(root.clone()).expect("app should load temp directory");
    (root, app)
}

#[cfg(unix)]
#[test]
fn compact_list_rows_hide_permissions_by_default() {
    let (root, app) = permissions_test_app("compact-list-permissions-default");
    let entry = app
        .file_browser
        .entries
        .first()
        .expect("entry should be present");

    let rendered = line_text(&render_compact_list_row(
        &app,
        entry,
        false,
        120,
        theme::palette(),
    ));
    assert!(
        rendered.contains("5 B") && rendered.contains("ago"),
        "expected the default size and modified columns, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("-rw-r-----"),
        "expected permissions to be opt-in, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn compact_list_rows_follow_the_configured_metadata_order() {
    use crate::config::MetadataField::{Modified, Permissions, Size};

    let (root, app) = permissions_test_app("compact-list-metadata-order");
    let entry = app
        .file_browser
        .entries
        .first()
        .expect("entry should be present");
    let render = |width, metadata: &[_]| {
        line_text(&render_compact_list_row_with_metadata(
            &app,
            entry,
            false,
            width,
            theme::palette(),
            metadata,
        ))
    };

    let appended = render(120, &[Size, Modified, Permissions]);
    let size_index = appended.find("5 B").expect("size column should be shown");
    let modified_index = appended
        .find("ago")
        .expect("modified column should be shown");
    let permissions_index = appended
        .find("-rw-r-----")
        .expect("permissions column should be shown");
    assert!(
        size_index < modified_index && modified_index < permissions_index,
        "expected size, modified, permissions order, got: {appended:?}"
    );

    let reordered = render(120, &[Permissions, Size]);
    let permissions_index = reordered
        .find("-rw-r-----")
        .expect("permissions column should be shown");
    let size_index = reordered.find("5 B").expect("size column should be shown");
    assert!(
        permissions_index < size_index,
        "expected permissions before size, got: {reordered:?}"
    );
    assert!(
        !reordered.contains("ago"),
        "expected the unlisted modified column to be hidden, got: {reordered:?}"
    );

    let empty = render(120, &[]);
    assert!(
        !empty.contains("5 B") && !empty.contains("ago") && !empty.contains("-rw-r-----"),
        "expected no metadata columns, got: {empty:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn compact_list_rows_drop_trailing_metadata_first_on_tight_widths() {
    use crate::config::MetadataField::{Modified, Permissions, Size};

    let (root, app) = permissions_test_app("compact-list-metadata-priority");
    let entry = app
        .file_browser
        .entries
        .first()
        .expect("entry should be present");
    let render = |width, metadata: &[_]| {
        line_text(&render_compact_list_row_with_metadata(
            &app,
            entry,
            false,
            width,
            theme::palette(),
            metadata,
        ))
    };

    let medium = render(52, &[Size, Modified, Permissions]);
    assert!(
        medium.contains("5 B") && medium.contains("ago"),
        "expected the leading columns to stay visible, got: {medium:?}"
    );
    assert!(
        !medium.contains("-rw-r-----"),
        "expected the last configured column to be hidden first, got: {medium:?}"
    );

    let reordered = render(52, &[Permissions, Modified, Size]);
    assert!(
        reordered.contains("-rw-r-----") && reordered.contains("ago"),
        "expected the leading columns to stay visible, got: {reordered:?}"
    );
    assert!(
        !reordered.contains("5 B"),
        "expected the last configured column to be hidden first, got: {reordered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn grid_tiles_show_configured_metadata_up_to_the_zoom_line_count() {
    use crate::config::MetadataField::{Modified, Permissions, Size};

    let (root, app) = permissions_test_app("grid-tile-metadata");
    let entry = app
        .file_browser
        .entries
        .first()
        .expect("entry should be present");
    let default = [Size, Modified];

    let zoom0 = grid_tile_metadata(&app, entry, &default, 1);
    assert_eq!(zoom0, vec!["5 B".to_string()]);
    let zoom1 = grid_tile_metadata(&app, entry, &default, 2);
    assert_eq!(zoom1.len(), 2);
    assert_eq!(zoom1[0], "5 B");
    assert!(zoom1[1].ends_with("ago"), "got: {zoom1:?}");

    let all = grid_tile_metadata(&app, entry, &[Permissions, Modified, Size], 4);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0], "-rw-r-----");
    assert!(all[1].ends_with("ago"), "got: {all:?}");
    assert_eq!(all[2], "5 B");

    assert!(grid_tile_metadata(&app, entry, &[], 4).is_empty());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn symlink_list_rows_expose_target_detail_inline() {
    use std::os::unix::fs::symlink;

    let root = temp_path("symlink-list-detail");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let target_label = PathBuf::from("target.txt");
    let target = root.join(&target_label);
    let linked = root.join("linked.txt");
    fs::write(&target, "hello").expect("failed to write target");
    symlink(&target_label, &linked).expect("failed to create symlink");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.name == "linked.txt")
        .expect("linked entry should be visible");

    assert!(entry.is_symlink());
    let expected_detail = format!("-> {}", target_label.display());
    assert_eq!(
        symlink_target_detail(entry).as_deref(),
        Some(expected_detail.as_str())
    );
    let line = render_compact_list_row(&app, entry, true, 80, theme::palette());
    let rendered = line_text(&line);
    assert!(
        rendered.contains("linked.txt -> target.txt"),
        "expected compact row to show the symlink target inline, got: {rendered:?}"
    );
    assert_eq!(
        line.spans
            .iter()
            .find(|span| span.content.as_ref() == " -> target.txt")
            .and_then(|span| span.style.fg),
        Some(theme::palette().muted),
        "expected compact row to dim the symlink target"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn symlink_list_rows_sanitize_link_names_and_targets() {
    use std::os::unix::fs::symlink;

    let root = temp_path("symlink-list-sanitized");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let target_label = PathBuf::from("bad\rtarget.txt");
    let target = root.join(&target_label);
    let link_name = "bad\u{1b}link.txt";
    let linked = root.join(link_name);
    fs::write(&target, "hello").expect("failed to write target");
    symlink(&target_label, &linked).expect("failed to create symlink");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.name == link_name)
        .expect("linked entry should be visible");

    assert_eq!(
        symlink_target_detail(entry).as_deref(),
        Some("-> bad^Mtarget.txt")
    );
    let rendered = line_text(&render_compact_list_row(
        &app,
        entry,
        true,
        80,
        theme::palette(),
    ));
    assert!(
        rendered.contains("bad^[link.txt -> bad^Mtarget.txt"),
        "expected compact row to sanitize symlink names and targets, got: {rendered:?}"
    );
    assert!(!rendered.contains('\r'));
    assert!(!rendered.contains('\u{1b}'));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[cfg(unix)]
#[test]
fn broken_symlink_list_rows_expose_broken_target_detail() {
    use std::os::unix::fs::symlink;

    let root = temp_path("broken-symlink-list-detail");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let missing = PathBuf::from("../real/code/missing.rs");
    symlink(&missing, root.join("broken_link_with_known_ext.rs"))
        .expect("failed to create symlink");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.name == "broken_link_with_known_ext.rs")
        .expect("broken symlink entry should be visible");

    assert!(entry.is_broken_symlink());
    let expected_detail = format!("broken -> {}", missing.display());
    assert_eq!(
        symlink_target_detail(entry).as_deref(),
        Some(expected_detail.as_str())
    );
    let line = render_compact_list_row(&app, entry, true, 80, theme::palette());
    let rendered = line_text(&line);
    assert!(
        rendered.contains("broken_link_with_known_ext.rs -> ../real/code/missing.rs"),
        "expected compact row to show the broken symlink target inline, got: {rendered:?}"
    );
    assert_eq!(
        line.spans
            .iter()
            .find(|span| span.content.as_ref() == " -> ../real/code/missing.rs")
            .and_then(|span| span.style.fg),
        Some(theme::palette().muted),
        "expected compact row to dim the broken symlink target"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_hide_file_metadata_at_consistent_widths() {
    let root = temp_path("compact-list-file-thresholds");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let small = root.join("small.bin");
    let small_file = fs::File::create(&small).expect("failed to create small file");
    small_file.set_len(512).expect("failed to size small file");

    let large = root.join("large.cbz");
    let large_file = fs::File::create(&large).expect("failed to create large file");
    large_file
        .set_len(13_000_000)
        .expect("failed to size large file");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let small_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == small)
        .expect("small entry should be present");
    let large_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == large)
        .expect("large entry should be present");

    let small_row = line_text(&render_compact_list_row(
        &app,
        small_entry,
        true,
        29,
        theme::palette(),
    ));
    let large_row = line_text(&render_compact_list_row(
        &app,
        large_entry,
        true,
        29,
        theme::palette(),
    ));

    assert!(
        !small_row.contains("512 B") && !large_row.contains("13 MB"),
        "expected file metadata to hide consistently at the same narrow width, got small={small_row:?} large={large_row:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_hide_directory_metadata_at_consistent_widths() {
    let root = temp_path("compact-list-directory-thresholds");
    let short = root.join("short-count");
    let long = root.join("long-count");
    fs::create_dir_all(&short).expect("failed to create short-count dir");
    fs::create_dir_all(&long).expect("failed to create long-count dir");

    for index in 0..10 {
        fs::write(short.join(format!("child-{index}.txt")), "x")
            .expect("failed to write short-count child");
    }
    for index in 0..100 {
        fs::write(long.join(format!("child-{index}.txt")), "x")
            .expect("failed to write long-count child");
    }

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");
    draw_ui(&mut terminal, &mut app);
    wait_for_directory_counts(&mut app);

    let short_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == short)
        .expect("short-count entry should be present");
    let long_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == long)
        .expect("long-count entry should be present");

    let short_row = line_text(&render_compact_list_row(
        &app,
        short_entry,
        true,
        32,
        theme::palette(),
    ));
    let long_row = line_text(&render_compact_list_row(
        &app,
        long_entry,
        true,
        32,
        theme::palette(),
    ));

    assert!(
        !short_row.contains("10 items") && !long_row.contains("100 items"),
        "expected directory counts to hide consistently at the same narrow width, got short={short_row:?} long={long_row:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_align_file_and_directory_metadata_columns() {
    let root = temp_path("compact-list-alignment");
    let folder = root.join("folder");
    let file_path = root.join("movie.mkv");
    fs::create_dir_all(&folder).expect("failed to create folder");
    for index in 0..10 {
        fs::write(folder.join(format!("child-{index}.txt")), "x")
            .expect("failed to write folder child");
    }
    fs::create_dir_all(&root).expect("failed to create temp root");
    let file = fs::File::create(&file_path).expect("failed to create file");
    file.set_len(13_000_000).expect("failed to size file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");
    draw_ui(&mut terminal, &mut app);
    wait_for_directory_counts(&mut app);

    let folder_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == folder)
        .expect("folder entry should be present");
    let file_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == file_path)
        .expect("file entry should be present");

    let folder_row = line_text(&render_compact_list_row(
        &app,
        folder_entry,
        true,
        90,
        theme::palette(),
    ));
    let file_row = line_text(&render_compact_list_row(
        &app,
        file_entry,
        true,
        90,
        theme::palette(),
    ));

    let folder_modified_index = folder_row
        .find("ago")
        .expect("folder row should show modified metadata");
    let file_modified_index = file_row
        .find("ago")
        .expect("file row should show modified metadata");
    let folder_modified_column = helpers::display_width(&folder_row[..folder_modified_index]);
    let file_modified_column = helpers::display_width(&file_row[..file_modified_index]);

    assert_eq!(
        folder_modified_column, file_modified_column,
        "expected file and directory modified columns to align, got folder={folder_row:?} file={file_row:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_align_directory_count_nouns_for_singular_and_plural() {
    let root = temp_path("compact-list-directory-count-alignment");
    let single = root.join("single");
    let many = root.join("many");
    fs::create_dir_all(&single).expect("failed to create single dir");
    fs::create_dir_all(&many).expect("failed to create many dir");
    fs::write(single.join("child-0.txt"), "x").expect("failed to write single child");
    for index in 0..10 {
        fs::write(many.join(format!("child-{index}.txt")), "x")
            .expect("failed to write many child");
    }

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");
    draw_ui(&mut terminal, &mut app);
    wait_for_directory_counts(&mut app);

    let single_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == single)
        .expect("single entry should be present");
    let many_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == many)
        .expect("many entry should be present");

    let single_row = line_text(&render_compact_list_row(
        &app,
        single_entry,
        true,
        90,
        theme::palette(),
    ));
    let many_row = line_text(&render_compact_list_row(
        &app,
        many_entry,
        true,
        90,
        theme::palette(),
    ));

    let single_item_index = single_row
        .find("item")
        .expect("single row should show singular item count");
    let many_item_index = many_row
        .find("items")
        .expect("many row should show plural item count");
    let single_item_column = helpers::display_width(&single_row[..single_item_index]);
    let many_item_column = helpers::display_width(&many_row[..many_item_index]);

    assert_eq!(
        single_item_column, many_item_column,
        "expected singular and plural directory counts to align, got single={single_row:?} many={many_row:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_list_rows_align_file_size_units_for_small_and_large_sizes() {
    let root = temp_path("compact-list-file-size-alignment");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let small_path = root.join("small.bin");
    let large_path = root.join("large.bin");
    let small_file = fs::File::create(&small_path).expect("failed to create small file");
    small_file.set_len(68).expect("failed to size small file");
    let large_file = fs::File::create(&large_path).expect("failed to create large file");
    large_file
        .set_len(3_720)
        .expect("failed to size large file");

    let app = App::new_at(root.clone()).expect("app should load temp directory");
    let small_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == small_path)
        .expect("small entry should be present");
    let large_entry = app
        .file_browser
        .entries
        .iter()
        .find(|entry| entry.path == large_path)
        .expect("large entry should be present");

    let small_row = line_text(&render_compact_list_row(
        &app,
        small_entry,
        true,
        90,
        theme::palette(),
    ));
    let large_row = line_text(&render_compact_list_row(
        &app,
        large_entry,
        true,
        90,
        theme::palette(),
    ));

    let small_unit_index = small_row
        .rfind(" B ")
        .map(|index| index + 1)
        .expect("small row should show byte unit");
    let large_unit_index = large_row
        .rfind(" kB")
        .map(|index| index + 1)
        .expect("large row should show kilobyte unit");
    let small_unit_column = helpers::display_width(&small_row[..small_unit_index]);
    let large_unit_column = helpers::display_width(&large_row[..large_unit_index]);

    assert_eq!(
        small_unit_column, large_unit_column,
        "expected small and large file size units to align, got small={small_row:?} large={large_row:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}
