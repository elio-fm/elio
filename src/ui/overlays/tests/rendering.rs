use crate::{
    app::{App, ScreenRegions, ScrollbarTarget},
    theme,
    ui::{self, helpers},
};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect, style::Modifier};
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
    std::env::temp_dir().join(format!("elio-overlay-{label}-{unique}"))
}

fn draw_ui(terminal: &mut Terminal<TestBackend>, app: &mut App) -> ScreenRegions {
    let mut screen_regions = ScreenRegions::default();
    terminal
        .draw(|frame| ui::render(frame, app, &mut screen_regions))
        .expect("ui should render");
    app.set_screen_regions(screen_regions.clone());
    screen_regions
}

fn wait_for_search_index(app: &mut App) {
    for _ in 0..200 {
        let _ = app.process_background_jobs();
        if app.search_is_open() && !app.search_is_loading() && app.search_candidate_count() > 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out waiting for search index");
}

fn rect_row_text(buffer: &Buffer, rect: Rect, y: u16) -> String {
    (rect.x..rect.x.saturating_add(rect.width))
        .map(|x| buffer[(x, y)].symbol())
        .collect::<String>()
}

fn buffer_text(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn create_overlay_uses_themed_bold_icon_for_live_json_names() {
    let root = temp_path("create-overlay-json-icon");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('a'))))
        .expect("create overlay should open");
    for ch in "i.json".chars() {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(ch))))
            .expect("typing into create overlay should succeed");
    }

    let state = draw_ui(&mut terminal, &mut app);
    let list_area = state
        .create_list_area
        .expect("create list area should be rendered");
    let icon_cell = &terminal.backend().buffer()[(list_area.x, list_area.y)];

    assert_eq!(
        icon_cell.symbol(),
        "",
        "create overlay should resolve the JSON icon while typing",
    );
    assert!(
        icon_cell.modifier.contains(Modifier::BOLD),
        "create overlay icon should use the same bold styling as other file icon surfaces",
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}
#[test]
fn create_overlay_scrolls_to_keep_the_active_line_visible() {
    let root = temp_path("create-overlay-scroll");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('a'))))
        .expect("create overlay should open");
    for index in 0..14 {
        for ch in format!("file-{index:02}.txt").chars() {
            app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(ch))))
                .expect("typing create line should succeed");
        }
        if index < 13 {
            app.handle_event(Event::Key(KeyEvent::new(
                KeyCode::Char('j'),
                KeyModifiers::CONTROL,
            )))
            .expect("inserting another create line should succeed");
        }
    }

    let state = draw_ui(&mut terminal, &mut app);
    let list_area = state
        .create_list_area
        .expect("create overlay should render a list area");

    assert_eq!(
        state.create_scroll_top, 2,
        "create overlay should scroll once the cursor moves past the twelfth visible line"
    );
    assert!(
        rect_row_text(terminal.backend().buffer(), list_area, list_area.y).contains("file-02.txt"),
        "expected the first visible create row to track the computed scroll top"
    );
    assert!(
        rect_row_text(
            terminal.backend().buffer(),
            list_area,
            list_area
                .y
                .saturating_add(list_area.height.saturating_sub(1)),
        )
        .contains("file-13.txt"),
        "expected the active create line to remain visible at the bottom of the list"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn pattern_select_overlay_scrolls_the_matches_with_a_scrollbar() {
    let root = temp_path("pattern-select-overlay-scroll");
    fs::create_dir_all(&root).expect("failed to create temp root");
    for index in 0..12 {
        fs::write(root.join(format!("file-{index:02}.txt")), "content")
            .expect("failed to write test file");
    }
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 30)).expect("terminal should init");
    let panel_text = |terminal: &Terminal<TestBackend>, panel: Rect| {
        (panel.y..panel.bottom())
            .map(|row| rect_row_text(terminal.backend().buffer(), panel, row))
            .collect::<String>()
    };

    app.open_pattern_select();
    app.handle_event(Event::Paste("*.txt".to_string()))
        .expect("paste should succeed");
    let state = draw_ui(&mut terminal, &mut app);
    let panel = state.rename_panel.expect("prompt should render a panel");
    let text = panel_text(&terminal, panel);
    assert!(text.contains("12 matches"), "{text}");
    assert!(
        text.contains("file-00.txt") && text.contains("file-07.txt"),
        "{text}"
    );
    assert!(!text.contains("file-08.txt"), "{text}");
    assert!(!text.contains("more"), "{text}");
    assert!(
        state
            .scrollbar_hits
            .iter()
            .any(|hit| hit.target == ScrollbarTarget::PatternSelect),
        "overflowing matches should draw a scrollbar"
    );

    for _ in 0..4 {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Down)))
            .expect("down should scroll");
    }
    let state = draw_ui(&mut terminal, &mut app);
    let panel = state.rename_panel.expect("prompt should render a panel");
    let text = panel_text(&terminal, panel);
    assert!(
        text.contains("file-04.txt") && text.contains("file-11.txt"),
        "{text}"
    );
    assert!(!text.contains("file-03.txt"), "{text}");

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn pattern_select_scrolls_to_the_last_match_in_a_short_terminal() {
    let root = temp_path("pattern-select-overlay-short");
    fs::create_dir_all(&root).expect("failed to create temp root");
    for index in 0..12 {
        fs::write(root.join(format!("file-{index:02}.txt")), "content")
            .expect("failed to write test file");
    }
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 16)).expect("terminal should init");

    app.open_pattern_select();
    app.handle_event(Event::Paste("*.txt".to_string()))
        .expect("paste should succeed");
    let state = draw_ui(&mut terminal, &mut app);
    let list = state
        .pattern_select_list_area
        .expect("prompt should render its list");
    assert!(list.height < 8, "the list should be cut short: {list:?}");
    app.input.screen_regions = state;

    for _ in 0..20 {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Down)))
            .expect("down should scroll");
    }
    let state = draw_ui(&mut terminal, &mut app);
    let panel = state.rename_panel.expect("prompt should render a panel");
    let text = (panel.y..panel.bottom())
        .map(|row| rect_row_text(terminal.backend().buffer(), panel, row))
        .collect::<String>();
    assert!(text.contains("file-11.txt"), "{text}");

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn pattern_select_overlay_shows_the_match_count_and_closes_on_an_outside_click() {
    let root = temp_path("pattern-select-overlay");
    fs::create_dir_all(&root).expect("failed to create temp root");
    for name in ["a.txt", "b.txt", "c.md"] {
        fs::write(root.join(name), "content").expect("failed to write test file");
    }
    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    app.open_pattern_select();
    for ch in "*.txt".chars() {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(ch))))
            .expect("typing should succeed");
    }
    let state = draw_ui(&mut terminal, &mut app);
    let panel = state.rename_panel.expect("prompt should render a panel");
    let text = (panel.y..panel.bottom())
        .map(|row| rect_row_text(terminal.backend().buffer(), panel, row))
        .collect::<String>();
    assert!(text.contains("*.txt"), "{text}");
    assert!(text.contains("2 matches"), "{text}");
    assert!(text.contains("a.txt") && text.contains("b.txt"), "{text}");
    assert!(!text.contains("c.md"), "{text}");
    assert!(
        !state
            .scrollbar_hits
            .iter()
            .any(|hit| hit.target == ScrollbarTarget::PatternSelect),
        "matches that fit should not draw a scrollbar"
    );

    app.input.screen_regions = state;
    let click = |column, row| {
        Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        })
    };
    app.handle_event(click(panel.x + 1, panel.y + 1))
        .expect("click should be handled");
    assert!(app.pattern_select_is_open());
    app.handle_event(click(0, 0))
        .expect("click should be handled");
    assert!(!app.pattern_select_is_open());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn bulk_rename_overlay_scrolls_to_keep_the_active_row_visible() {
    let root = temp_path("bulk-rename-overlay-scroll");
    fs::create_dir_all(&root).expect("failed to create temp root");
    for index in 0..14 {
        fs::write(root.join(format!("file-{index:02}.txt")), "content")
            .expect("failed to write test file");
    }

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.file_browser.view_mode = crate::file_browser::ViewMode::List;
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    for _ in 0..14 {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(' '))))
            .expect("selection toggle should succeed");
    }
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('r'))))
        .expect("bulk rename overlay should open");
    for _ in 0..13 {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Down)))
            .expect("bulk rename cursor movement should succeed");
    }

    let state = draw_ui(&mut terminal, &mut app);
    let list_area = state
        .bulk_rename_list_area
        .expect("bulk rename overlay should render a list area");

    assert!(
        state.rename_panel.is_some(),
        "bulk rename overlay should keep using the shared rename panel slot"
    );
    assert_eq!(
        state.bulk_rename_scroll_top, 2,
        "bulk rename overlay should scroll once the active row moves past the twelfth visible line"
    );
    assert!(
        rect_row_text(terminal.backend().buffer(), list_area, list_area.y).contains("file-02.txt"),
        "expected the first visible bulk rename row to match the computed scroll top"
    );
    assert!(
        rect_row_text(
            terminal.backend().buffer(),
            list_area,
            list_area
                .y
                .saturating_add(list_area.height.saturating_sub(1)),
        )
        .contains("file-13.txt"),
        "expected the active bulk rename row to remain visible at the bottom of the list"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn archive_create_overlay_adapts_contents_to_short_terminals() {
    let root = temp_path("archive-create-short-terminal");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("source.txt"), "alpha").expect("failed to write source");

    for (height, shows_contents) in [(8, false), (10, true)] {
        let mut app = App::new_at(root.clone()).expect("app should load temp directory");
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('C'))))
            .expect("archive create overlay should open");
        let mut terminal =
            Terminal::new(TestBackend::new(94, height)).expect("terminal should init");

        let state = draw_ui(&mut terminal, &mut app);
        let panel = state
            .archive_create_panel
            .expect("archive create panel should render");

        assert_eq!(
            state.archive_create_list_area.is_some(),
            shows_contents,
            "contents visibility should track whether a complete row fits at height {height}"
        );
        assert!(
            app.collect_popup_rects().contains(&panel),
            "archive creation popup should mask terminal image previews"
        );
        if !shows_contents {
            assert_eq!(panel.height, 6, "compact popup should not leave dead rows");
        }
    }

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn copy_overlay_renders_expected_labels_and_hit_rects() {
    let root = temp_path("copy-overlay-render");
    fs::create_dir_all(root.join("docs")).expect("failed to create docs dir");
    fs::write(root.join("docs/report.final.md"), "hello\n").expect("failed to write temp file");

    let mut app = App::new_at(root.join("docs")).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('c'))))
        .expect("copy overlay should open");

    let state = draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(
        state.copy_panel.is_some(),
        "copy overlay should render a popup panel"
    );
    assert_eq!(
        state.copy_hits.len(),
        5,
        "copy overlay should expose one hit rect per visible row"
    );
    assert!(
        rendered.contains("Copy to clipboard"),
        "expected copy overlay title to be rendered, got: {rendered:?}"
    );
    assert!(
        rendered.contains("i -> item"),
        "expected copy overlay to render the item shortcut row, got: {rendered:?}"
    );
    assert!(
        rendered.contains("c -> name"),
        "expected copy overlay to render the file-name shortcut row, got: {rendered:?}"
    );
    assert!(
        rendered.contains("n -> name w/o"),
        "expected copy overlay to render the name-without-extension shortcut row, got: {rendered:?}"
    );
    assert!(
        rendered.contains("d -> directory"),
        "expected copy overlay to render the directory-path shortcut row, got: {rendered:?}"
    );
    assert!(
        rendered.contains("p -> path"),
        "expected copy overlay to render the file-path shortcut row, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn goto_overlay_renders_expected_labels_and_hit_rects() {
    let root = temp_path("goto-overlay-render");
    fs::create_dir_all(root.join("docs")).expect("failed to create docs dir");
    fs::write(root.join("docs/report.final.md"), "hello\n").expect("failed to write temp file");

    let mut app = App::new_at(root.join("docs")).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(110, 24)).expect("terminal should init");

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('g'))))
        .expect("goto overlay should open");

    let state = draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(
        state.goto_panel.is_some(),
        "goto overlay should render a popup panel"
    );
    assert_eq!(
        state.goto_hits.len(),
        5,
        "goto overlay should expose one hit rect per visible shortcut"
    );
    assert!(
        rendered.contains("Go to"),
        "expected goto overlay title to be rendered, got: {rendered:?}"
    );
    assert!(
        rendered.contains("g -> top"),
        "expected goto overlay to render the top shortcut row, got: {rendered:?}"
    );
    // The label is ".config" on Linux/BSD, "Application Support" on macOS,
    // and "AppData" on Windows — check for "c ->" which is present on all.
    assert!(
        rendered.contains("c ->"),
        "expected goto overlay to render the config shortcut row, got: {rendered:?}"
    );
    assert!(
        rendered.contains("t -> trash"),
        "expected goto overlay to render the trash shortcut row, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn open_with_overlay_renders_expected_hits() {
    let root = temp_path("open-with-overlay-render");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("document.txt"), "hello\n").expect("failed to write temp file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    // Wait for the directory to load so the file entry is visible.
    for _ in 0..100 {
        let _ = app.process_background_jobs();
        if !app.file_browser.entries.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    app.inject_open_with_for_test("Text Editor", "/usr/bin/true", vec![], false);

    let state = draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(
        state.open_with_panel.is_some(),
        "open-with overlay should render a popup panel"
    );
    assert!(
        !state.open_with_hits.is_empty(),
        "open-with overlay should expose at least one hit rect"
    );
    assert!(
        rendered.contains("Open With"),
        "expected open-with title to be rendered, got: {rendered:?}"
    );
    // Shortcut '1' always maps to the first row when apps are found.
    assert!(
        rendered.contains("1 ->"),
        "expected first shortcut row to be rendered, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn open_with_overlay_draws_scrollbar_only_when_rows_overflow() {
    let root = temp_path("open-with-overlay-scrollbar");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("document.txt"), "hello\n").expect("failed to write temp file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 12)).expect("terminal should init");

    app.inject_open_with_for_test("Text Editor", "/usr/bin/true", vec![], false);
    let state = draw_ui(&mut terminal, &mut app);
    let panel = state
        .open_with_panel
        .expect("open-with panel should render");
    let inner = helpers::inner_with_padding(panel);
    let right_column = (inner.y..inner.y + inner.height)
        .map(|y| terminal.backend().buffer()[(inner.x + inner.width - 1, y)].symbol())
        .collect::<String>();
    assert!(
        !right_column.contains('┃'),
        "single-row open-with overlay should not draw a scrollbar"
    );

    app.inject_open_with_rows_for_test(
        (0..20)
            .map(|index| {
                (
                    format!("App {index}"),
                    "/usr/bin/true".to_string(),
                    Vec::new(),
                    false,
                )
            })
            .collect(),
    );
    let state = draw_ui(&mut terminal, &mut app);
    let panel = state
        .open_with_panel
        .expect("open-with panel should render");
    let inner = helpers::inner_with_padding(panel);
    let right_column = (inner.y..inner.y + inner.height)
        .map(|y| terminal.backend().buffer()[(inner.x + inner.width - 1, y)].symbol())
        .collect::<String>();

    assert!(
        right_column.contains('┃'),
        "overflowing open-with overlay should draw a scrollbar thumb"
    );
    assert!(
        right_column.contains('│'),
        "overflowing open-with overlay should draw a scrollbar track"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn trash_overlay_tabs_focus_between_confirm_and_cancel_buttons() {
    let root = temp_path("trash-overlay-focus");
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("draft.txt"), "hello\n").expect("failed to write temp file");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");
    let palette = theme::palette();

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('d'))))
        .expect("trash overlay should open");
    let initial_state = draw_ui(&mut terminal, &mut app);
    let confirm_rect = initial_state
        .trash_confirm_btn
        .expect("trash confirm button should be rendered");
    let cancel_rect = initial_state
        .trash_cancel_btn
        .expect("trash cancel button should be rendered");

    let confirm_cell = &terminal.backend().buffer()[(
        confirm_rect.x.saturating_add(confirm_rect.width / 2),
        confirm_rect.y,
    )];
    let cancel_cell = &terminal.backend().buffer()[(
        cancel_rect.x.saturating_add(cancel_rect.width / 2),
        cancel_rect.y,
    )];
    assert_eq!(
        confirm_cell.bg, palette.selected_bg,
        "confirm button should start focused"
    );
    assert_eq!(
        cancel_cell.bg, palette.chrome_alt,
        "cancel button should start unfocused"
    );

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Tab)))
        .expect("focus toggle should succeed");
    let toggled_state = draw_ui(&mut terminal, &mut app);
    let confirm_cell = &terminal.backend().buffer()[(
        toggled_state
            .trash_confirm_btn
            .expect("confirm button should remain rendered")
            .x
            .saturating_add(confirm_rect.width / 2),
        confirm_rect.y,
    )];
    let cancel_cell = &terminal.backend().buffer()[(
        toggled_state
            .trash_cancel_btn
            .expect("cancel button should remain rendered")
            .x
            .saturating_add(cancel_rect.width / 2),
        cancel_rect.y,
    )];
    assert_eq!(
        confirm_cell.bg, palette.chrome_alt,
        "confirm button should lose focus after tabbing"
    );
    assert_eq!(
        cancel_cell.bg, palette.selected_bg,
        "cancel button should receive focus after tabbing"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn search_overlay_scrolls_selected_results_and_tracks_hit_rects() {
    let root = temp_path("search-overlay-scroll");
    fs::create_dir_all(&root).expect("failed to create temp root");
    for index in 0..12 {
        fs::create_dir_all(root.join(format!("folder-{index:02}")))
            .expect("failed to create search folder");
    }

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");
    let palette = theme::palette();

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('f'))))
        .expect("search overlay should open");
    wait_for_search_index(&mut app);

    let initial_state = draw_ui(&mut terminal, &mut app);
    let search_panel = initial_state
        .search_panel
        .expect("search overlay should render a popup panel");
    assert!(
        initial_state.search_rows_visible > 0,
        "search overlay should expose the visible row budget through frame state"
    );
    let inner = helpers::inner_with_padding(search_panel);
    let results_area = Rect {
        x: inner.x,
        y: inner.y + 4,
        width: inner.width,
        height: inner.height.saturating_sub(4),
    };
    let bottom_row = rect_row_text(
        terminal.backend().buffer(),
        Rect {
            x: results_area.x,
            y: results_area.y + results_area.height.saturating_sub(1),
            width: results_area.width,
            height: 1,
        },
        results_area.y + results_area.height.saturating_sub(1),
    );
    assert!(
        !bottom_row.contains("Enter open")
            && !bottom_row.contains("Esc close")
            && !bottom_row.contains("move"),
        "search results bottom row should not render generic key hints, got: {bottom_row:?}"
    );
    let right_column = (results_area.y..results_area.y + results_area.height)
        .map(|y| terminal.backend().buffer()[(results_area.x + results_area.width - 1, y)].symbol())
        .collect::<String>();
    assert!(
        right_column.contains('┃'),
        "overflowing search overlay should draw a scrollbar thumb"
    );
    assert!(
        right_column.contains('│'),
        "overflowing search overlay should draw a scrollbar track"
    );

    for _ in 0..8 {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Down)))
            .expect("search selection movement should succeed");
    }

    let state = draw_ui(&mut terminal, &mut app);
    let visible_rows = app.search_rows(state.search_rows_visible);
    let selected_offset = visible_rows
        .iter()
        .position(|row| row.selected)
        .expect("search overlay should keep one visible row selected");
    let selected_rect = state
        .search_hits
        .get(selected_offset)
        .expect("search overlay should expose hit rects for visible rows")
        .rect;
    let selected_cell =
        &terminal.backend().buffer()[(selected_rect.x.saturating_add(2), selected_rect.y)];

    assert!(
        visible_rows.first().is_some_and(|row| row.index > 0),
        "search overlay should scroll once the selected result moves past the visible window"
    );
    assert_eq!(
        state.search_hits.len(),
        visible_rows.len(),
        "search hit rects should stay aligned with the rendered visible rows"
    );
    assert_eq!(
        state.search_hits[selected_offset].index, visible_rows[selected_offset].index,
        "search hit rect indexes should stay aligned with the visible search rows"
    );
    assert_eq!(
        selected_cell.bg, palette.selected_bg,
        "selected search rows should keep the focused row background after scrolling"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn help_overlay_keeps_controls_readable_and_drops_auto_reload_row() {
    let root = temp_path("help-overlay-format");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.overlays.help = true;
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("terminal should init");

    draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(
        rendered.contains("Double-click"),
        "expected help overlay to keep the double-click label readable, got: {rendered:?}"
    );
    assert!(
        rendered.contains("open item"),
        "expected help overlay to keep the action text readable, got: {rendered:?}"
    );
    assert!(
        rendered.contains("Ctrl+F"),
        "expected help overlay to keep the file search shortcut visible, got: {rendered:?}"
    );
    assert!(
        rendered.contains("zoxide history"),
        "expected help overlay to list the zoxide shortcut, got: {rendered:?}"
    );
    assert!(
        rendered.contains("/… or …/") && rendered.contains("folder in create prompt"),
        "expected help overlay to show the create prompt folder-name hint, got: {rendered:?}"
    );
    assert!(
        rendered.contains("Alt/Shift+Enter"),
        "expected help overlay to show the current create prompt newline hint, got: {rendered:?}"
    );
    assert!(
        rendered.contains("delete permanently"),
        "expected help overlay to list the permanent delete shortcut, got: {rendered:?}"
    );
    assert!(
        rendered.contains("Wheel              scroll"),
        "expected help overlay to describe wheel routing accurately, got: {rendered:?}"
    );
    assert!(
        rendered.contains("Preview"),
        "expected help overlay to include the Preview section header, got: {rendered:?}"
    );
    assert!(
        rendered.contains("K/Shift+↑") && rendered.contains("J/Shift+↓"),
        "expected help overlay to list the vertical preview scroll keys, got: {rendered:?}"
    );
    assert!(
        rendered.contains("H/Shift+←") && rendered.contains("L/Shift+→"),
        "expected help overlay to list uppercase and Shift+arrow horizontal preview scroll keys, got: {rendered:?}"
    );
    assert!(
        rendered.contains("symlink relative"),
        "expected help overlay to keep the final clipboard entry visible without clipping, got: {rendered:?}"
    );
    assert!(
        rendered.contains("View"),
        "expected help overlay to include the View section header, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("Double clickopen"),
        "help overlay fused the key and action labels together: {rendered:?}"
    );
    assert!(
        !rendered.contains("current folder reloads itself"),
        "help overlay should not list auto-reload as a control: {rendered:?}"
    );
    app.handle_event(Event::Key(KeyCode::Down.into())).unwrap();
    draw_ui(&mut terminal, &mut app);
    assert!(buffer_text(terminal.backend().buffer()).contains("toggle grid / list"));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn compact_help_overlay_scrolls_instead_of_truncating_small_terminals() {
    let root = temp_path("compact-help-overlay");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.overlays.help = true;
    let mut terminal = Terminal::new(TestBackend::new(60, 18)).expect("terminal should init");

    let screen_regions = draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(
        rendered.contains("Navigation"),
        "compact help should start with the first section, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("? / Esc") && !rendered.contains("close help"),
        "compact help should not render an obvious close footer, got: {rendered:?}"
    );
    assert!(
        rendered.contains("┃"),
        "scrollable compact help should draw a right-side scrollbar, got: {rendered:?}"
    );
    assert!(
        screen_regions.help_scroll_max > 0,
        "compact help should publish its real scroll limit"
    );
    let max_scroll = screen_regions.help_scroll_max;
    let page_step = screen_regions.help_rows_visible.saturating_sub(2).max(1);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::End)))
        .expect("End should jump to the bottom of help");
    assert_eq!(
        app.overlays.help_scroll, max_scroll,
        "End should use the real scroll limit instead of an arbitrary sentinel"
    );
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::PageUp)))
        .expect("PageUp should move by a viewport-sized step");
    assert_eq!(
        app.overlays.help_scroll,
        max_scroll.saturating_sub(page_step),
        "PageUp should keep context instead of jumping by a fixed magic number"
    );
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::End)))
        .expect("End should return to the bottom of help");
    draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(
        rendered.contains("open with"),
        "compact help should keep late File Actions entries reachable, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("?/Esc") && !rendered.contains("? / Esc"),
        "compact help should not keep the obvious close hint visible, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn medium_help_overlay_uses_two_columns_before_scrolling() {
    let root = temp_path("medium-help-overlay");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.overlays.help = true;
    let mut terminal = Terminal::new(TestBackend::new(92, 37)).expect("terminal should init");

    let panel = draw_ui(&mut terminal, &mut app).help_panel.unwrap();
    let buffer = terminal.backend().buffer();
    let rendered = buffer_text(buffer);

    assert!(
        rendered.contains("Navigation") && rendered.contains("File Actions"),
        "medium help should use both sides instead of a sparse single column, got: {rendered:?}"
    );
    assert!(
        rendered.contains("create file or folder"),
        "right-side actions should be visible before scrolling, got: {rendered:?}"
    );
    assert!(rendered.contains("Home/Ctrl+A"));
    assert!(rendered.contains("End/Ctrl+E"));
    assert!(rendered.contains("↑/Ctrl+P"));

    let left_column = Rect::new(
        panel.x + 1,
        panel.y + 1,
        panel.width / 2 - 2,
        panel.height - 2,
    );
    let heading = (left_column.y..left_column.bottom())
        .find(|&y| rect_row_text(buffer, left_column, y).starts_with("Text Editing"))
        .expect("Text Editing should appear in the left column");
    assert!(
        rect_row_text(buffer, left_column, heading - 1)
            .trim()
            .is_empty()
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn save_as_prompt_and_contextual_help_register_popup_regions() {
    let root = temp_path("save-as-overlay");
    fs::create_dir_all(&root).unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    app.enable_save_as_mode("draft.txt".into());
    app.overlays.help = true;
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Save as controls"));
    assert!(rendered.contains("save here"));
    assert!(rendered.contains("Double-click"));
    assert!(rendered.contains("open item"));
    assert!(!rendered.contains("enter folder / save here"));
    assert!(!rendered.contains("save here…"));
    app.overlays.help = false;
    app.confirm_chooser();
    draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Save as"));
    assert!(rendered.contains("draft.txt"));
    let panel = app.input.screen_regions.save_as_panel.unwrap();
    assert!(app.collect_popup_rects().contains(&panel));
    assert!(!rendered.contains("Enter save"));
    fs::write(root.join("draft.txt"), "keep").unwrap();
    app.submit_save_as();
    let state = draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(rendered.contains("Overwrite existing file?"));
    assert!(rendered.contains("draft.txt"));
    assert!(rendered.contains("Confirm"));
    assert!(rendered.contains("Cancel"));
    assert!(!rendered.contains("Enter confirm"));
    let overwrite_panel = state.save_as_panel.unwrap();
    assert!(app.collect_popup_rects().contains(&overwrite_panel));
    let cancel = state.save_as_cancel_btn.unwrap();
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: cancel.x,
        row: cancel.y,
        modifiers: KeyModifiers::NONE,
    }))
    .unwrap();
    assert!(!app.chooser.save_as().unwrap().overwrite());

    fs::remove_file(root.join("draft.txt")).unwrap();
    fs::create_dir(root.join("draft.txt")).unwrap();
    app.submit_save_as();
    draw_ui(&mut terminal, &mut app);
    assert!(buffer_text(terminal.backend().buffer()).contains("A directory already has that name"));

    fs::remove_dir(root.join("draft.txt")).unwrap();
    let target = root.join("draft.txt");
    fs::write(&target, "keep").unwrap();
    app.submit_save_as();
    let confirm = draw_ui(&mut terminal, &mut app)
        .save_as_confirm_btn
        .unwrap();
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: confirm.x,
        row: confirm.y,
        modifiers: KeyModifiers::NONE,
    }))
    .unwrap();
    assert_eq!(
        app.take_chooser_exit(),
        Some(crate::chooser::ChooserExit::Confirmed(vec![target]))
    );
    app.chooser.save_as_mut().unwrap().close();
    draw_ui(&mut terminal, &mut app);
    assert!(app.input.screen_regions.save_as_panel.is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn narrow_save_as_overwrite_dialog_keeps_buttons_inside_the_popup() {
    let root = temp_path("narrow-save-as-overwrite");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("draft.txt"), "keep").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    app.enable_save_as_mode("draft.txt".into());
    app.confirm_chooser();
    app.submit_save_as();
    let mut terminal = Terminal::new(TestBackend::new(24, 12)).unwrap();

    let state = draw_ui(&mut terminal, &mut app);
    let panel = state.save_as_panel.unwrap();
    let confirm = state.save_as_confirm_btn.unwrap();
    let cancel = state.save_as_cancel_btn.unwrap();
    let panel_right = panel.x + panel.width;

    assert_eq!(
        panel.height, 6,
        "overwrite dialog should leave a spacer row"
    );
    assert!(confirm.x >= panel.x && confirm.x + confirm.width <= panel_right);
    assert!(cancel.x >= panel.x && cancel.x + cancel.width <= panel_right);
    assert_eq!(confirm.y, cancel.y);
    assert_eq!(
        confirm.y,
        panel.y + 4,
        "buttons should follow the message spacer"
    );
    assert_eq!(confirm.x + confirm.width, cancel.x);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn chooser_help_overlay_uses_chooser_actions_without_changing_esc() {
    let root = temp_path("chooser-help-overlay");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    app.enable_chooser_mode();
    app.overlays.help = true;
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("terminal should init");

    draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());

    assert!(
        rendered.contains("Chooser controls"),
        "expected chooser help title, got: {rendered:?}"
    );
    assert!(
        rendered.contains("choose"),
        "expected chooser help to list choose action, got: {rendered:?}"
    );
    assert!(
        rendered.contains("enter folder / choose"),
        "expected chooser double-click help to fit on one line, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("enter folder / open"),
        "expected chooser help to hide the fully shadowed open-or-enter action, got: {rendered:?}"
    );
    assert!(
        rendered.contains("Esc"),
        "expected chooser help to keep normal Esc behavior visible, got: {rendered:?}"
    );
    assert!(
        rendered.contains("clear selection"),
        "expected chooser help to keep Esc as clear selection, got: {rendered:?}"
    );
    assert!(
        rendered.contains("copy to clipboard"),
        "expected chooser help to keep copy to clipboard visible, got: {rendered:?}"
    );
    assert!(
        rendered.contains("cut"),
        "expected chooser help to keep cut visible, got: {rendered:?}"
    );
    assert!(
        rendered.contains("paste"),
        "expected chooser help to keep paste visible, got: {rendered:?}"
    );

    app.handle_event(Event::Key(KeyCode::End.into())).unwrap();
    draw_ui(&mut terminal, &mut app);
    let rendered = buffer_text(terminal.backend().buffer());
    assert!(
        rendered.contains("cancel chooser"),
        "expected chooser help to relabel quit as cancellation, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("quit without cd"),
        "chooser help should not describe quit_without_cd as normal quit, got: {rendered:?}"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn single_archive_item_keeps_its_icon_without_selection_controls() {
    let root = temp_path("archive-contents");
    fs::create_dir_all(&root).unwrap();
    let path = root.join("main.rs");
    fs::write(&path, "").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
    app.handle_event(Event::Key(KeyCode::Char('C').into()))
        .unwrap();
    let list = draw_ui(&mut terminal, &mut app)
        .archive_create_list_area
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text = buffer_text(buffer);
    assert!(!text.contains("Tab contents"));
    assert!(!rect_row_text(buffer, list, list.y - 1).contains("1/1"));
    let palette = theme::palette();
    let icon = &buffer[(list.x, list.y)];
    assert_eq!(icon.symbol(), theme::path_symbol(&path, false));
    assert_eq!(icon.fg, theme::path_color(&path, false, palette));
    app.handle_event(Event::Key(KeyCode::Tab.into())).unwrap();
    assert!(app.file_operations.archive_picker_overlay().is_none());
    app.handle_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: list.x,
        row: list.y,
        modifiers: KeyModifiers::CONTROL,
    }))
    .unwrap();
    let picker = &app.file_operations.archive_create_overlay().unwrap().picker;
    assert!(!picker.focused);
    assert_eq!(picker.selected_rows, 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn archive_tree_keeps_focus_and_selection_across_name_edits() {
    let root = temp_path("archive-tree");
    fs::create_dir_all(root.join("repo/build")).unwrap();
    fs::write(root.join("repo/build/output"), "").unwrap();
    fs::write(root.join("repo/main.rs"), "").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
    let open = KeyEvent::from(KeyCode::Tab);
    app.handle_event(Event::Key(KeyCode::Char('C').into()))
        .unwrap();
    let initial = draw_ui(&mut terminal, &mut app)
        .archive_create_list_area
        .unwrap();
    assert_eq!(initial.height, 3);
    assert!(buffer_text(terminal.backend().buffer()).contains("Tab contents"));
    assert_eq!(
        terminal.backend().buffer()[(initial.x, initial.y)].fg,
        theme::palette().selection_bar
    );
    assert!(rect_row_text(terminal.backend().buffer(), initial, initial.y + 1).contains("build/"));
    app.handle_event(Event::Key(open)).unwrap();
    let click = MouseEventKind::Down(MouseButton::Left);
    let mouse = |app: &mut App, list: Rect, x: u16, y: u16, kind| {
        app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column: list.x + x,
            row: list.y + y,
            modifiers: KeyModifiers::NONE,
        }))
        .unwrap();
    };
    let list = draw_ui(&mut terminal, &mut app)
        .archive_create_list_area
        .unwrap();
    assert_eq!(list, initial);
    assert!(buffer_text(terminal.backend().buffer()).contains("Tab name  Alt+P add password"));
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Char('p'),
        KeyModifiers::ALT,
    )))
    .unwrap();
    assert!(app.file_operations.archive_password_is_open());
    app.handle_event(Event::Key(KeyCode::Esc.into())).unwrap();
    assert!(app.file_operations.archive_picker_overlay().is_some());
    mouse(&mut app, list, 4, 1, click);
    let list = draw_ui(&mut terminal, &mut app)
        .archive_create_list_area
        .unwrap();
    assert_eq!(list.height, 4);
    mouse(&mut app, list, 10, 3, click);
    let cursor = |app: &App| {
        app.file_operations
            .archive_picker_overlay()
            .unwrap()
            .picker
            .cursor
    };
    assert_eq!(cursor(&app), 3);
    mouse(&mut app, list, 10, 3, MouseEventKind::ScrollUp);
    assert_eq!(cursor(&app), 2);
    mouse(&mut app, list, 6, 2, click);
    assert_eq!(cursor(&app), 2);
    app.handle_event(Event::Key(KeyCode::Tab.into())).unwrap();
    let state = draw_ui(&mut terminal, &mut app);
    assert_eq!(state.archive_create_list_area, Some(list));
    let buffer = terminal.backend().buffer();
    assert!(buffer_text(buffer).contains("repo.zip"));
    assert!(rect_row_text(buffer, list, list.y + 2).contains("output"));
    assert!(buffer_text(buffer).contains(" 3/4 "));
    assert!(rect_row_text(buffer, list, list.y + 1).starts_with(" ├─▌"));
    assert!(rect_row_text(buffer, list, list.y + 2).starts_with(" │  └─ "));
    assert!(rect_row_text(buffer, list, list.y + 3).starts_with(" └─▌"));
    assert_eq!(buffer[(list.x + 1, list.y + 2)].fg, theme::palette().muted);
    app.handle_event(Event::Key(open)).unwrap();
    assert_eq!(cursor(&app), 2);
    assert_eq!(
        draw_ui(&mut terminal, &mut app).archive_create_list_area,
        Some(list)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn create_overlay_shows_folder_icons_and_title_in_folders_mode() {
    let root = temp_path("create-overlay-folder-mode");
    fs::create_dir_all(&root).expect("failed to create temp root");

    let mut app = App::new_at(root.clone()).expect("app should load temp directory");
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).expect("terminal should init");

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('a'))))
        .expect("create overlay should open");
    for ch in "docs".chars() {
        app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(ch))))
            .expect("typing into create overlay should succeed");
    }
    draw_ui(&mut terminal, &mut app);
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("Create 1 file"), "{text}");
    assert!(!text.contains("New items"), "{text}");
    assert!(!text.contains("Tab"), "{text}");

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Tab)))
        .expect("tab should switch the create mode");
    let state = draw_ui(&mut terminal, &mut app);
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("Create 1 folder"), "{text}");
    assert!(!text.contains("New items"), "{text}");
    let list_area = state
        .create_list_area
        .expect("create list area should be rendered");
    let icon_cell = &terminal.backend().buffer()[(list_area.x, list_area.y)];
    assert_eq!(
        icon_cell.symbol(),
        crate::theme::path_symbol(&root.join("docs"), true)
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}
