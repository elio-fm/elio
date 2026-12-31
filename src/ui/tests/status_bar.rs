use super::super::status_bar::{
    compact_footer_summary, git_label_for_width, render_status_bar, status_section_width,
};
use crate::{
    app::{App, ScreenRegions},
    file_operations::ClipOp,
    theme,
    ui::helpers,
};
use crossterm::event::{Event, KeyCode, KeyEvent};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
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
    std::env::temp_dir().join(format!("elio-status-bar-{label}-{unique}"))
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect::<String>()
}

fn render_footer(app: &App, width: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, 1)).expect("terminal should init");
    terminal
        .draw(|frame| render_status_bar(frame, frame.area(), app, theme::palette()))
        .expect("status should render");
    terminal.backend().buffer().clone()
}

#[test]
fn folder_size_chip_tracks_pending_completion_cancellation_and_sort_mode() {
    use crate::filesystem::SortMode;
    use ratatui::style::Modifier;

    let root = temp_path("folder-size-state");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("logo.png"), "png").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    let path = root.join("pending");
    app.file_browser.sort_mode = SortMode::Size;
    app.file_browser
        .folder_sizes
        .begin(1, std::slice::from_ref(&path));

    let buffer = render_footer(&app, 100);
    let rendered = row_text(&buffer, 0);
    assert!(
        rendered.starts_with(" Calculating folder sizes…   1/1  logo.png"),
        "{rendered:?}"
    );
    let palette = theme::palette();
    for x in 0..helpers::display_width(" Calculating folder sizes… ") as u16 {
        assert_eq!(buffer[(x, 0)].bg, palette.progress_bar);
        assert_eq!(buffer[(x, 0)].fg, palette.chip_text);
        assert!(buffer[(x, 0)].modifier.contains(Modifier::BOLD));
    }

    assert!(
        app.file_browser
            .folder_sizes
            .apply(1, path.clone(), Some(0))
    );
    assert!(!row_text(&render_footer(&app, 100), 0).contains("Calculating"));
    app.file_browser
        .folder_sizes
        .begin(2, std::slice::from_ref(&path));
    app.cancel_folder_sizes();
    assert!(!row_text(&render_footer(&app, 100), 0).contains("Calculating"));
    app.file_browser.folder_sizes.begin(3, &[path]);
    for mode in [SortMode::Name, SortMode::Modified] {
        app.file_browser.sort_mode = mode;
        assert!(!row_text(&render_footer(&app, 100), 0).contains("Calculating"));
    }
    drop(app);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn folder_size_chip_preserves_clipboard_selection_and_narrow_summary() {
    let root = temp_path("folder-size-width");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("logo.png"), "png").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('y'))))
        .unwrap();
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(' '))))
        .unwrap();
    app.file_browser.sort_mode = crate::filesystem::SortMode::Size;
    app.file_browser
        .folder_sizes
        .begin(1, &[root.join("pending")]);

    let wide = row_text(&render_footer(&app, 120), 0);
    assert!(wide.contains("1 yanked"), "{wide:?}");
    assert!(wide.contains("1 selected"), "{wide:?}");
    assert!(wide.contains("Calculating folder sizes…"), "{wide:?}");
    assert!(wide.contains("1/1  logo.png"), "{wide:?}");
    for width in [40, 50] {
        let narrow = row_text(&render_footer(&app, width), 0);
        assert!(!narrow.contains("Calculating"), "{narrow:?}");
        assert!(narrow.contains("1 yanked"), "{narrow:?}");
        assert!(narrow.contains("1 selected"), "{narrow:?}");
        assert!(narrow.contains("1/1"), "{narrow:?}");
    }
    drop(app);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn idle_status_keeps_the_message_area_empty() {
    assert_eq!(status_section_width(100, ""), 1);
}

#[test]
fn real_status_messages_expand_to_fit_their_text() {
    assert!(status_section_width(100, "Clipboard helper not found while copying") > 1);
}

#[test]
fn active_system_paste_and_drop_use_only_the_left_progress_chip() {
    let root = temp_path("import-progress-only");
    let destination = root.join("destination");
    let source = root.join("source.txt");
    fs::create_dir_all(&destination).unwrap();
    fs::write(&source, "payload").unwrap();

    let mut system_paste = App::new_at(destination.clone()).unwrap();
    let preparation = system_paste.file_operations.prepare_system_clipboard_paste(
        &destination,
        vec![source.clone()],
        ClipOp::Yank,
    );
    assert!(preparation.accepted && preparation.request.is_some());
    assert_eq!(preparation.status, None);
    system_paste.status.clear();
    let rendered = row_text(&render_footer(&system_paste, 100), 0);
    assert!(rendered.contains("Copying 0/1"), "{rendered:?}");
    assert!(!rendered.contains("Pasting files"), "{rendered:?}");

    let mut drop = App::new_at(destination.clone()).unwrap();
    let preparation =
        drop.file_operations
            .prepare_drag_and_drop(&destination, vec![source], ClipOp::Yank);
    assert!(preparation.accepted && preparation.request.is_some());
    assert_eq!(preparation.status, None);
    drop.status.clear();
    let rendered = row_text(&render_footer(&drop, 100), 0);
    assert!(rendered.contains("Copying 0/1"), "{rendered:?}");
    assert!(!rendered.contains("Dropping files"), "{rendered:?}");

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn narrow_status_messages_truncate_at_the_end() {
    let rendered = helpers::clamp_label("Clipboard helper not found", 18);
    assert_eq!(rendered, "Clipboard helper …");
}

#[test]
fn compact_footer_summary_keeps_position_before_name() {
    assert_eq!(compact_footer_summary("11/17  CHANGELOG.md", 8), "11/17");
    assert_eq!(compact_footer_summary("5/17  src/", 10), "5/17  src/");
    assert_eq!(
        compact_footer_summary("11/17  CHANGELOG.md", 14),
        "11/17  CHA….md"
    );
}

#[test]
fn git_label_uses_the_available_width_before_hiding() {
    assert_eq!(git_label_for_width("chore/footer-cleanup", true, 5), None);
    assert_eq!(
        git_label_for_width("chore/footer-cleanup", true, 8).as_deref(),
        Some(" ch…p *")
    );
    assert_eq!(
        git_label_for_width("chore/footer-cleanup", true, 16).as_deref(),
        Some(" chore/…eanup *")
    );

    let branch = "fix/git-branch-indicator-truncation";
    let label = format!(" {branch} *");
    let width = helpers::display_width(&label);
    assert_eq!(git_label_for_width(branch, true, width), Some(label));
    let truncated = git_label_for_width(branch, true, width - 1).unwrap();
    assert!(truncated.contains('…'));
    assert_eq!(helpers::display_width(&truncated), width - 1);
    assert!(truncated.ends_with(" *"));
}

#[test]
fn git_branch_renders_after_position_summary() {
    let root = temp_path("git-chip");
    fs::create_dir_all(&root).expect("failed to create temp dir");
    fs::write(root.join("logo.png"), "png").expect("failed to write file");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.set_git_branch_for_test(Some("main"));
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(' '))))
        .expect("selection shortcut should succeed");

    let mut terminal = Terminal::new(TestBackend::new(80, 1)).expect("terminal should init");
    terminal
        .draw(|frame| render_status_bar(frame, frame.area(), &app, theme::palette()))
        .expect("status should render");

    let rendered = row_text(terminal.backend().buffer(), 0);
    let label = git_label_for_width("main", false, usize::MAX).unwrap();
    assert!(
        rendered.contains(&format!(" 1 selected   1/1  logo.png  {label}")),
        "status row should place git branch after position summary, got: {rendered:?}"
    );

    app.set_screen_regions(ScreenRegions::default());
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp dir");
}

#[test]
fn dirty_git_branch_renders_star_suffix() {
    let root = temp_path("dirty-git-chip");
    fs::create_dir_all(&root).expect("failed to create temp dir");
    fs::write(root.join("logo.png"), "png").expect("failed to write file");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.set_git_branch_for_test(Some("main"));
    app.set_git_dirty_for_test(true);
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char(' '))))
        .expect("selection shortcut should succeed");

    let mut terminal = Terminal::new(TestBackend::new(80, 1)).expect("terminal should init");
    terminal
        .draw(|frame| render_status_bar(frame, frame.area(), &app, theme::palette()))
        .expect("status should render");

    let rendered = row_text(terminal.backend().buffer(), 0);
    let label = git_label_for_width("main", true, usize::MAX).unwrap();
    assert!(label.ends_with(" *"));
    assert!(
        rendered.contains(&format!(" 1 selected   1/1  logo.png  {label}")),
        "status row should mark dirty git branches, got: {rendered:?}"
    );

    app.set_screen_regions(ScreenRegions::default());
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp dir");
}

#[test]
fn local_filter_renders_as_left_footer_command_line() {
    let root = temp_path("local-filter-footer");
    fs::create_dir_all(&root).expect("failed to create temp dir");
    fs::write(root.join("ubuntu.iso"), "iso").expect("failed to write file");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('/'))))
        .expect("filter shortcut should open filter");
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('u'))))
        .expect("filter input should accept text");

    let mut terminal = Terminal::new(TestBackend::new(40, 1)).expect("terminal should init");
    terminal
        .draw(|frame| render_status_bar(frame, frame.area(), &app, theme::palette()))
        .expect("status should render");

    let rendered = row_text(terminal.backend().buffer(), 0);
    assert!(
        rendered.starts_with("/u"),
        "filter should render on the left footer, got: {rendered:?}"
    );
    terminal.backend_mut().assert_cursor_position((2, 0));

    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .expect("enter should leave filter editing mode");
    terminal
        .draw(|frame| render_status_bar(frame, frame.area(), &app, theme::palette()))
        .expect("status should render");
    let rendered = row_text(terminal.backend().buffer(), 0);
    assert!(
        rendered.starts_with("/u  "),
        "inactive filter should keep a left footer indicator, got: {rendered:?}"
    );

    app.set_screen_regions(ScreenRegions::default());
    drop(app);
    fs::remove_dir_all(root).expect("failed to remove temp dir");
}

#[test]
fn paste_status_chip_shows_queued_count() {
    let src_dir = temp_path("paste-chip-src");
    let dst_dir = temp_path("paste-chip-dst");
    fs::create_dir_all(&src_dir).expect("failed to create source dir");
    fs::create_dir_all(&dst_dir).expect("failed to create destination dir");
    fs::write(src_dir.join("a.txt"), "a").expect("failed to write first file");
    fs::write(src_dir.join("b.txt"), "b").expect("failed to write second file");

    let mut app = App::new_at(src_dir.clone()).expect("failed to create app");
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('y'))))
        .expect("yank shortcut should succeed");
    app.file_browser.cwd = dst_dir.clone();
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('p'))))
        .expect("paste shortcut should succeed");
    app.file_browser.cwd = src_dir.clone();
    app.file_browser.selected = 1;
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('y'))))
        .expect("second yank shortcut should succeed");
    app.file_browser.cwd = dst_dir.clone();
    app.handle_event(Event::Key(KeyEvent::from(KeyCode::Char('p'))))
        .expect("second paste should be queued");

    app.file_browser.sort_mode = crate::filesystem::SortMode::Size;
    app.file_browser
        .folder_sizes
        .begin(1, &[src_dir.join("pending")]);
    let mut terminal = Terminal::new(TestBackend::new(120, 1)).expect("terminal should init");
    terminal
        .draw(|frame| render_status_bar(frame, frame.area(), &app, theme::palette()))
        .expect("status should render");

    let rendered = row_text(terminal.backend().buffer(), 0);
    assert!(
        rendered.contains("(+1 queued)"),
        "status row should show queued paste count, got: {rendered:?}"
    );

    assert!(!rendered.contains("Calculating"), "{rendered:?}");

    app.set_screen_regions(ScreenRegions::default());
    drop(app);
    fs::remove_dir_all(src_dir).expect("failed to remove source dir");
    fs::remove_dir_all(dst_dir).expect("failed to remove destination dir");
}

// `[ui] statusbar_metadata`.
mod statusbar_metadata {
    use super::super::super::status_bar::{
        SummaryPart, compact_summary_parts, footer_summary, git_label_for_width,
    };
    use super::temp_path;
    #[cfg(unix)]
    use crate::filesystem::{format_ls_permissions, format_owner_group};
    use crate::{
        app::App,
        config::StatusbarField::{self, *},
    };
    use std::fs;

    fn texts(parts: &[SummaryPart]) -> Vec<&str> {
        parts.iter().map(|part| part.text.as_str()).collect()
    }

    fn joined(parts: &[SummaryPart], width: usize) -> String {
        compact_summary_parts(parts, width)
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join("  ")
    }

    fn parts(items: &[(StatusbarField, &str)]) -> Vec<SummaryPart> {
        items
            .iter()
            .map(|(field, text)| SummaryPart::new(*field, *text))
            .collect()
    }

    #[test]
    fn fields_follow_the_configured_order() {
        let root = temp_path("statusbar-fields");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("logo.png"), "png").unwrap();
        let app = App::new_at(root.clone()).unwrap();
        let entry = app.selected_entry().unwrap().clone();
        let modified = crate::ui::file_browser_pane::entry_modified(&entry);

        assert_eq!(
            texts(&footer_summary(&app, &[Position, Name, Git])),
            vec!["1/1", "logo.png"],
            "git is skipped outside a Git worktree"
        );
        #[cfg(unix)]
        {
            let permissions = format_ls_permissions(&entry.path).unwrap();
            let owner = format_owner_group(&entry.path).unwrap();
            assert_eq!(
                texts(&footer_summary(&app, &[Permissions, Owner, Modified])),
                vec![permissions.as_str(), owner.as_str(), modified.as_str()]
            );
        }
        // Permissions and owner are Unix-only; elsewhere they are skipped.
        #[cfg(not(unix))]
        assert_eq!(
            texts(&footer_summary(&app, &[Permissions, Owner, Modified])),
            vec![modified.as_str()]
        );
        assert_eq!(
            texts(&footer_summary(&app, &[Size, Name, Position])),
            vec!["3 B", "logo.png", "1/1"]
        );
        assert!(footer_summary(&app, &[]).is_empty());

        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn entry_fields_are_skipped_without_a_focused_entry() {
        let root = temp_path("statusbar-empty");
        fs::create_dir_all(&root).unwrap();
        let app = App::new_at(root.clone()).unwrap();

        let summary = footer_summary(&app, &[Permissions, Owner, Size, Modified, Position]);
        assert_eq!(texts(&summary), vec!["0/0"]);

        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn compaction_shortens_the_name_then_drops_trailing_fields() {
        let summary = parts(&[
            (Permissions, "-rw-r--r--"),
            (Name, "a-rather-long-file-name.txt"),
            (Modified, "2 days ago"),
        ]);
        let full = "-rw-r--r--  a-rather-long-file-name.txt  2 days ago";
        assert_eq!(joined(&summary, 100), full);

        let shortened = joined(&summary, 40);
        assert!(shortened.starts_with("-rw-r--r--  "), "{shortened:?}");
        assert!(shortened.ends_with("  2 days ago"), "{shortened:?}");
        assert!(shortened.contains('…'), "{shortened:?}");
        assert!(crate::ui::helpers::display_width(&shortened) <= 40);

        // Dropping `modified` frees room, which the name gets back.
        assert_eq!(
            joined(&summary, 20),
            format!(
                "-rw-r--r--  {}",
                crate::ui::helpers::truncate_middle("a-rather-long-file-name.txt", 8)
            )
        );
        assert_eq!(joined(&summary, 12), "-rw-r--r--");
        assert_eq!(joined(&[], 10), "");
    }

    #[test]
    fn git_follows_the_configured_order() {
        let root = temp_path("statusbar-git-order");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("logo.png"), "png").unwrap();
        let mut app = App::new_at(root.clone()).unwrap();
        app.set_git_branch_for_test(Some("main"));

        let summary = footer_summary(&app, &[Git, Name, Position]);
        assert_eq!(texts(&summary), vec!["main", "logo.png", "1/1"]);
        let label = git_label_for_width("main", false, usize::MAX).unwrap();
        assert_eq!(joined(&summary, 80), format!("{label}  logo.png  1/1"));

        drop(app);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn compaction_shortens_the_name_before_the_git_branch() {
        let summary = vec![
            SummaryPart::new(Name, "a-rather-long-file-name.txt"),
            SummaryPart::git("feature/status-bar-summary", true),
            SummaryPart::new(Position, "1/1"),
        ];
        let label = git_label_for_width("feature/status-bar-summary", true, usize::MAX).unwrap();
        let full = format!("a-rather-long-file-name.txt  {label}  1/1");
        let full_width = crate::ui::helpers::display_width(&full);
        assert_eq!(joined(&summary, full_width), full);

        // A little less room: the branch gives way first, the name stays whole.
        let tighter = joined(&summary, full_width - 4);
        assert!(
            tighter.starts_with("a-rather-long-file-name.txt  "),
            "{tighter:?}"
        );
        assert!(
            tighter.contains('…') && tighter.ends_with(" *  1/1"),
            "{tighter:?}"
        );

        // Too narrow for everything: trailing fields are dropped first.
        // At 20 columns all three still fit at their shortest; at 15 the
        // position has to go.
        assert_eq!(compact_summary_parts(&summary, 20).len(), 3);
        let narrow = compact_summary_parts(&summary, 15);
        assert_eq!(
            narrow.iter().map(|(field, _)| *field).collect::<Vec<_>>(),
            vec![Name, Git]
        );
        for width in [15, 20, 30] {
            assert!(crate::ui::helpers::display_width(&joined(&summary, width)) <= width);
        }
    }
}

// `[custom] actions` chips.
#[test]
fn custom_action_chips_render_with_their_colors_and_count() {
    use crate::config::{ChipColor, CustomChip};
    use ratatui::style::Color;

    let root = temp_path("custom-chip");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("logo.png"), "png").unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    let chip = CustomChip {
        text: "Converting".to_string(),
        color: Some(ChipColor {
            red: 0xcb,
            green: 0xa6,
            blue: 0xf7,
        }),
        text_color: None,
    };
    let _first = app
        .custom_runs
        .push_running_for_test("convert.sh", Some(chip.clone()), None);
    let _second = app
        .custom_runs
        .push_running_for_test("convert.sh", Some(chip), None);

    let buffer = render_footer(&app, 80);
    let row = row_text(&buffer, 0);
    assert!(row.starts_with(" Converting ×2   1/1  logo.png"), "{row:?}");
    assert!(!row.contains("Running"), "{row:?}");
    let cell = &buffer[(1, 0)];
    assert_eq!(cell.bg, Color::Rgb(0xcb, 0xa6, 0xf7));
    assert_eq!(cell.fg, Color::Black, "light background gets dark text");

    drop(app);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn custom_chip_style_falls_back_to_theme_colors() {
    use super::super::status_bar::custom_chip_style;
    use crate::config::{ChipColor, CustomChip};
    use ratatui::style::Color;

    let palette = theme::palette();
    let chip = |color, text_color| CustomChip {
        text: "x".to_string(),
        color,
        text_color,
    };
    let dark = ChipColor {
        red: 0x10,
        green: 0x10,
        blue: 0x20,
    };

    let default = custom_chip_style(&chip(None, None), palette);
    assert_eq!(default.bg, Some(palette.progress_bar));
    assert_eq!(default.fg, Some(palette.chip_text));

    let on_dark = custom_chip_style(&chip(Some(dark), None), palette);
    assert_eq!(on_dark.fg, Some(Color::White));

    let explicit = custom_chip_style(&chip(Some(dark), Some(dark)), palette);
    assert_eq!(explicit.fg, Some(Color::Rgb(0x10, 0x10, 0x20)));

    let text_only = custom_chip_style(&chip(None, Some(dark)), palette);
    assert_eq!(text_only.bg, Some(palette.progress_bar));
    assert_eq!(text_only.fg, Some(Color::Rgb(0x10, 0x10, 0x20)));
}

#[test]
fn archive_creation_chip_shows_the_byte_percentage_when_known() {
    let root = temp_path("archive-percent");
    fs::create_dir_all(&root).unwrap();
    let mut app = App::new_at(root.clone()).unwrap();
    app.file_operations
        .set_archive_create_progress_for_test(3, 10);
    let rendered = row_text(&render_footer(&app, 100), 0);
    assert!(rendered.contains(" Creating archive 3/10 "), "{rendered:?}");
    assert!(!rendered.contains('%'), "{rendered:?}");

    app.file_operations
        .update_archive_create_progress(3, 10, Some(42));
    let rendered = row_text(&render_footer(&app, 100), 0);
    assert!(
        rendered.contains(" Creating archive 3/10 - 42% "),
        "{rendered:?}"
    );
    drop(app);
    fs::remove_dir_all(root).unwrap();
}
