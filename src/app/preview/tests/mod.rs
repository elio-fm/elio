use super::*;
use crate::background_jobs::job_requests::PreviewPriority;
use crate::preview::{
    PreviewContent, PreviewKind, PreviewLineCountKey, PreviewLoadState, PreviewRequestOptions,
    default_code_preview_line_limit,
};
use crate::terminal_images::{ImageProtocol, TerminalIdentity};
use ratatui::text::Line;
use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

mod preview_pane;
mod terminal_image_previews;

fn temp_path(label: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("elio-app-preview-{label}-{unique}"))
}

#[test]
fn preview_weight_zero_disables_preview_work() {
    const SETTING_ENV: &str = "ELIO_TEST_PREVIEW_WEIGHT_ZERO";
    if std::env::var_os(SETTING_ENV).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::preview_weight_zero_disables_preview_work"
                )
                .trim_start_matches("elio::"),
            ])
            .env(SETTING_ENV, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "preview weight zero:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }

    let root = temp_path("preview-weight-zero");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("untrusted.txt"), "untrusted content").unwrap();
    fs::write(root.join("untrusted.pdf"), "%PDF-1.7").unwrap();
    fs::write(root.join("untrusted.png"), "not an image").unwrap();
    let config_path = root.join("config.toml");
    fs::write(
        &config_path,
        "[layout.panes]\nplaces = 20\nfiles = 80\npreview = 0\n",
    )
    .unwrap();
    crate::config::initialize(Some(&config_path)).unwrap();

    let mut app = App::new_at(root.clone()).unwrap();
    let before = app.scheduler_metrics();
    assert_eq!(before.preview_jobs_submitted_high, 0);
    assert_eq!(before.preview_jobs_submitted_low, 0);

    app.refresh_preview();
    app.schedule_preview_prefetch();
    app.refresh_static_image_preloads();
    let after = app.scheduler_metrics();
    assert_eq!(after.preview_jobs_submitted_high, 0);
    assert_eq!(after.preview_jobs_submitted_low, 0);

    app.file_browser.selected = app
        .file_browser
        .entries
        .iter()
        .position(|entry| entry.name == "untrusted.pdf")
        .unwrap();
    app.set_terminal_image_protocol_for_tests(
        ImageProtocol::KittyGraphics,
        TerminalIdentity::Kitty,
    );
    app.preview.pdf.pdf_tools_available = true;
    app.sync_pdf_preview_selection();
    assert!(app.preview.pdf.session.is_none());
    assert!(app.preview.pdf.pending_page_probes.is_empty());
    assert!(app.preview.pdf.pending_renders.is_empty());

    app.file_browser.selected = app
        .file_browser
        .entries
        .iter()
        .position(|entry| entry.name == "untrusted.png")
        .unwrap();
    app.preview.visible = true;
    app.input.screen_regions.preview_content_area = Some(ratatui::layout::Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 20,
    });
    assert!(!app.preview_surface_visible_for_images());
    assert!(app.active_static_image_overlay_request().is_none());
    assert!(app.present_preview_overlay().unwrap().is_empty());

    app.open_duplicate_finder();
    assert!(!app.duplicate_preview_available());
    let duplicate_preview_was_visible = app.duplicate_preview_visible();
    app.toggle_duplicate_preview();
    assert_eq!(
        app.duplicate_preview_visible(),
        duplicate_preview_was_visible
    );
    assert_eq!(app.status, "Preview pane disabled in config");
    assert!(!app.duplicate_preview_rendered());

    app.toggle_preview_pane();
    assert!(!app.preview_visible());
    assert_eq!(app.status, "Preview pane disabled in config");
    app.toggle_fullscreen_preview();
    assert!(!app.preview_visible());
    assert!(!app.preview_fullscreen());
    assert_eq!(app.status, "Preview pane disabled in config");

    drop(app);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn refresh_preview_reuses_stale_cached_preview_while_refreshing() {
    let root = temp_path("stale-refresh");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let source = root.join("main.rs");
    fs::write(&source, "fn main() {}\n").expect("failed to write source file");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    let entry = app
        .selected_entry()
        .cloned()
        .expect("source entry should be selected");
    let variant = app.current_preview_request_options();
    let preview = PreviewContent::new(PreviewKind::Code, vec![Line::from("stale preview")])
        .with_detail("Rust source file");
    let code_line_limit = app.preview_code_line_limit_for_entry(&entry);
    let ffmpeg_available =
        app.terminal_image_overlay_available() && app.preview.media.ffmpeg_available != Some(false);
    app.preview.state.remember_preview(
        &entry,
        &variant,
        code_line_limit,
        code_line_limit,
        ffmpeg_available,
        &preview,
    );
    app.file_browser.entries[app.file_browser.selected].size += 1;

    app.refresh_preview();

    assert_eq!(
        app.preview.state.load_state,
        Some(PreviewLoadState::Refreshing(entry.path.clone()))
    );
    assert_eq!(
        app.preview_header_detail(8).as_deref(),
        Some("Rust source file  •  Refreshing in background")
    );
    assert!(
        app.preview_lines()
            .iter()
            .any(|line| line.to_string() == "stale preview")
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn apply_preview_line_count_result_updates_current_entry_header() {
    let root = temp_path("line-count-update");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let source = root.join("main.rs");
    fs::write(&source, "fn main() {}\n").expect("failed to write source file");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    let entry = app
        .selected_entry()
        .cloned()
        .expect("source entry should be selected");
    let key = PreviewLineCountKey {
        path: entry.path.clone(),
        size: entry.size,
        modified: entry.modified,
    };
    app.preview.state.content =
        PreviewContent::new(PreviewKind::Code, vec![Line::from("fn main() {}")])
            .with_line_coverage(default_code_preview_line_limit(), None, true);
    app.preview.state.content.set_total_line_count_pending(true);
    app.preview.state.pending_line_counts.insert(key.clone());

    assert!(app.apply_preview_line_count_result(
        &entry.path,
        entry.size,
        entry.modified,
        Some(1_500)
    ));
    assert!(!app.preview.state.pending_line_counts.contains(&key));
    let expected = format!("{} / 1,500 lines shown", default_code_preview_line_limit());
    assert_eq!(
        app.preview_header_detail_for_width(8, 40).as_deref(),
        Some(expected.as_str())
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn apply_preview_line_count_result_clears_pending_state_for_current_entry_without_total() {
    let root = temp_path("line-count-clear");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let source = root.join("main.rs");
    fs::write(&source, "fn main() {}\n").expect("failed to write source file");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    let entry = app
        .selected_entry()
        .cloned()
        .expect("source entry should be selected");
    let key = PreviewLineCountKey {
        path: entry.path.clone(),
        size: entry.size,
        modified: entry.modified,
    };
    app.preview.state.content =
        PreviewContent::new(PreviewKind::Code, vec![Line::from("fn main() {}")])
            .with_line_coverage(default_code_preview_line_limit(), None, true);
    app.preview.state.content.set_total_line_count_pending(true);
    app.preview.state.pending_line_counts.insert(key.clone());

    assert!(app.apply_preview_line_count_result(&entry.path, entry.size, entry.modified, None));
    assert!(!app.preview.state.pending_line_counts.contains(&key));
    let expected = format!("{} lines shown", default_code_preview_line_limit());
    assert_eq!(
        app.preview_header_detail_for_width(8, 40).as_deref(),
        Some(expected.as_str())
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn build_preview_request_disables_video_thumbnails_without_image_overlay_support() {
    let root = temp_path("video-request-gating");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let path = root.join("clip.mp4");
    fs::write(&path, b"video").expect("failed to write video fixture");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    let entry = app
        .selected_entry()
        .cloned()
        .expect("video entry should be selected");
    app.set_media_ffprobe_available_for_tests(true);
    app.set_media_ffmpeg_available_for_tests(true);

    let request = app.build_preview_request(
        entry,
        PreviewRequestOptions::Default,
        PreviewPriority::High,
        crate::preview::PreviewWorkClass::Heavy,
    );

    assert!(request.ffprobe_available);
    assert!(!request.ffmpeg_available);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn enabling_image_support_refreshes_startup_video_preview_for_thumbnail() {
    let root = temp_path("startup-video-image-support");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let path = root.join("clip.mp4");
    fs::write(&path, b"video").expect("failed to write video fixture");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    app.set_media_ffprobe_available_for_tests(true);
    app.set_media_ffmpeg_available_for_tests(true);
    assert_eq!(app.preview.state.content.kind, PreviewKind::Video);
    assert!(app.preview.state.content.preview_visual.is_none());
    let before = app.scheduler_metrics();

    app.set_terminal_image_protocol_for_tests(
        ImageProtocol::KittyGraphics,
        TerminalIdentity::Kitty,
    );
    app.refresh_current_media_preview_after_image_support_enabled();

    let after = app.scheduler_metrics();
    assert_eq!(
        after.preview_jobs_submitted_high,
        before.preview_jobs_submitted_high + 1
    );
    assert!(matches!(
        app.preview.state.load_state,
        Some(PreviewLoadState::Placeholder(ref loading_path)) if loading_path == &path
    ));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn cached_startup_video_without_ffmpeg_is_not_reused_after_image_support() {
    let root = temp_path("startup-video-cache-mode");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let path = root.join("clip.mp4");
    fs::write(&path, b"video").expect("failed to write video fixture");

    let mut app = App::new_at(root.clone()).expect("failed to create app");
    let entry = app
        .selected_entry()
        .cloned()
        .expect("video entry should be selected");
    let variant = app.current_preview_request_options();
    let stale_without_thumbnail = PreviewContent::new(PreviewKind::Video, Vec::new());
    app.preview.state.remember_preview(
        &entry,
        &variant,
        default_code_preview_line_limit(),
        default_code_preview_line_limit(),
        false,
        &stale_without_thumbnail,
    );
    app.set_media_ffprobe_available_for_tests(true);
    app.set_media_ffmpeg_available_for_tests(true);
    app.set_terminal_image_protocol_for_tests(
        ImageProtocol::KittyGraphics,
        TerminalIdentity::Kitty,
    );
    let before = app.scheduler_metrics();

    app.refresh_preview();

    let after = app.scheduler_metrics();
    assert_eq!(
        after.preview_jobs_submitted_high,
        before.preview_jobs_submitted_high + 1
    );
    assert!(matches!(
        app.preview.state.load_state,
        Some(PreviewLoadState::Placeholder(ref loading_path)) if loading_path == &path
    ));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn hidden_previews_can_pause_and_resume() {
    const CHILD: &str = "ELIO_TEST_HIDDEN_PREVIEWS";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(module_path!(), "::hidden_previews_can_pause_and_resume")
                    .trim_start_matches("elio::"),
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let root = temp_path("hidden-previews");
    let files = root.join("files");
    fs::create_dir_all(&files).unwrap();
    fs::write(files.join("a.txt"), "first").unwrap();
    fs::write(files.join("b.txt"), "second").unwrap();
    let config_path = root.join("config.toml");
    fs::write(
        &config_path,
        "[ui]\nshow_preview = false\n[preview]\nprepare_while_hidden = false\n",
    )
    .unwrap();
    crate::config::initialize(Some(&config_path)).unwrap();

    let mut app = App::new_at(files).unwrap();
    assert!(!app.preview_visible());
    app.file_browser.selected = 1;
    app.refresh_preview();
    app.schedule_preview_prefetch();
    assert!(app.pending_preview_prefetch_timer().is_none());
    assert_eq!(app.scheduler_metrics().preview_jobs_submitted_high, 0);
    assert_eq!(app.scheduler_metrics().preview_jobs_submitted_low, 0);

    app.toggle_preview_pane();
    assert!(app.preview_visible());
    assert_eq!(app.scheduler_metrics().preview_jobs_submitted_high, 1);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while app.preview.state.load_state.is_some() {
        app.process_background_jobs();
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    app.toggle_preview_pane();
    app.preview.state.prefetch_ready_at = Some(std::time::Instant::now());
    app.process_preview_prefetch_timers();
    assert_eq!(app.scheduler_metrics().preview_jobs_submitted_low, 0);
    app.preview.state.content = PreviewContent::new(PreviewKind::Code, vec![Line::from("partial")])
        .with_line_coverage(default_code_preview_line_limit(), None, true);
    app.sync_current_preview_line_count();
    assert!(app.preview.state.pending_line_counts.is_empty());

    let hits = app.preview.state.metrics.cache_hits;
    app.toggle_fullscreen_preview();
    assert!(app.preview_fullscreen());
    assert_eq!(app.preview.state.metrics.cache_hits, hits + 1);

    app.exit_fullscreen_preview();
    app.open_duplicate_finder();
    assert!(app.preview_visible());
    assert!(!app.duplicate_preview_visible());
    assert!(app.previews_disabled());
    app.toggle_duplicate_preview();
    assert!(app.duplicate_preview_available());
    assert!(!app.previews_disabled());
    app.toggle_duplicate_preview();
    assert!(app.preview_visible());
    app.close_duplicate_finder();

    app.toggle_preview_pane();
    app.open_duplicate_finder();
    app.toggle_duplicate_preview();
    assert!(app.duplicate_preview_available());
    assert!(!app.preview_visible());
    drop(app);
    fs::remove_dir_all(root).unwrap();
}
