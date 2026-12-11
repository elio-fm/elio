use super::super::*;
use super::helpers::*;
use crate::app::ScreenRegions;
use crate::filesystem::{Entry, EntryKind};
use image::{Rgba, RgbaImage};

#[test]
fn pdf_preview_page_navigation_clamps_to_document_bounds() {
    let mut app = App::new_at(std::env::temp_dir()).expect("app should initialize");
    configure_terminal_image_support(&mut app);
    app.preview.pdf.pdf_tools_available = true;
    app.preview.pdf.session = Some(PdfSession {
        path: PathBuf::from("demo.pdf"),
        size: 1,
        modified: None,
        current_page: 2,
        total_pages: Some(3),
        source: None,
    });

    assert!(app.step_pdf_page(1));
    assert_eq!(
        app.preview
            .pdf
            .session
            .as_ref()
            .map(|session| session.current_page),
        Some(3)
    );
    assert!(!app.step_pdf_page(1));
    assert_eq!(
        app.preview
            .pdf
            .session
            .as_ref()
            .map(|session| session.current_page),
        Some(3)
    );
    assert!(app.step_pdf_page(-2));
    assert_eq!(
        app.preview
            .pdf
            .session
            .as_ref()
            .map(|session| session.current_page),
        Some(1)
    );
    assert!(app.status.is_empty());
}

#[test]
fn present_pdf_overlay_waits_for_selection_activation_before_queueing_probe() {
    let (mut app, root) = build_pdf_overlay_test_app("activation-delay");
    app.preview.pdf.activation_ready_at = Some(Instant::now() + Duration::from_secs(5));

    app.present_preview_overlay()
        .expect("presenting a delayed PDF overlay should not fail");

    assert!(app.preview.pdf.pending_page_probes.is_empty());
    assert!(!app.job_scheduler.has_pending_work());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn preview_geometry_change_requests_full_screen_clear_for_displayed_sixel_pdf() {
    let (mut app, root) = build_selected_pdf_app("sixel-preview-geometry-clear");
    app.preview.terminal_images.protocol = ImageProtocol::Sixel;
    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    app.preview.pdf.page_dimensions.insert(
        PdfPageKey::from_request(&request),
        PdfPageDimensions {
            width_pts: 612.0,
            height_pts: 792.0,
        },
    );
    let placement = app
        .overlay_placement_for_request(&request)
        .expect("PDF placement should be available");
    app.preview.pdf.displayed = Some(DisplayedPdfPreview::from_request(&request, placement));

    app.set_screen_regions(ScreenRegions {
        preview_content_area: Some(Rect {
            y: request.area.y.saturating_add(1),
            height: request.area.height.saturating_sub(1),
            ..request.area
        }),
        ..ScreenRegions::default()
    });

    assert!(app.take_pending_resize_clear());
    assert!(!app.pdf_overlay_displayed());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn present_pdf_overlay_encodes_missing_sixel_dcs_for_cached_render() {
    let (mut app, root) = build_pdf_overlay_test_app("sixel-cached-render-dcs");
    app.preview.terminal_images.protocol = ImageProtocol::Sixel;
    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    app.preview.pdf.page_dimensions.insert(
        PdfPageKey::from_request(&request),
        PdfPageDimensions {
            width_pts: 612.0,
            height_pts: 792.0,
        },
    );
    let placement = app
        .overlay_placement_for_request(&request)
        .expect("PDF placement should be available");
    let render_key = app.pdf_render_key_from_request(&request, placement);
    let rendered = root.join("cached-page.png");
    RgbaImage::from_pixel(8, 8, Rgba([32, 128, 224, 255]))
        .save(&rendered)
        .expect("test PNG should be written");
    app.remember_rendered_pdf(
        render_key,
        rendered,
        Some(RenderedImageDimensions {
            width_px: 8,
            height_px: 8,
        }),
    );

    let output = app
        .present_preview_overlay()
        .expect("cached PDF should be presented with Sixel");

    assert!(!output.is_empty());
    assert!(app.pdf_overlay_displayed());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn present_pdf_overlay_queues_current_probe_only_once() {
    let (mut app, root) = build_pdf_overlay_test_app("probe-queue");
    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    let key = PdfPageKey::from_request(&request);

    app.present_preview_overlay()
        .expect("presenting a PDF overlay should not fail");
    app.present_preview_overlay()
        .expect("retrying a PDF overlay should not fail");

    assert_eq!(app.preview.pdf.pending_page_probes.len(), 1);
    assert!(app.preview.pdf.pending_page_probes.contains(&key));
    assert!(app.job_scheduler.has_pending_work());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn iterm_modal_pdf_resize_requeues_render_after_display_state_clear() {
    let (mut app, root) = build_pdf_overlay_test_app("iterm-modal-resize-render");
    configure_iterm_image_support(&mut app);
    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    app.preview.pdf.page_dimensions.insert(
        PdfPageKey::from_request(&request),
        PdfPageDimensions {
            width_pts: 612.0,
            height_pts: 792.0,
        },
    );
    let placement = app
        .overlay_placement_for_request(&request)
        .expect("PDF placement should be available");
    app.preview.pdf.displayed = Some(DisplayedPdfPreview::from_request(&request, placement));
    app.inject_open_with_for_test("Preview", "/usr/bin/true", vec![], false);

    app.handle_terminal_image_resize();
    app.expire_terminal_image_resize_settle_for_tests();
    configure_iterm_image_support(&mut app);
    assert!(
        app.take_pending_resize_clear(),
        "iTerm resize should clear stale PDF image geometry before redraw"
    );
    assert!(!app.pdf_overlay_displayed());

    let popup = Rect {
        x: 4,
        y: 5,
        width: 24,
        height: 8,
    };
    assert!(app.should_repaint_iterm_inline_under_modal(&[popup]));
    let out = app
        .present_preview_overlay_behind_modal()
        .expect("controlled PDF repaint should not fail");

    assert!(
        out.is_empty(),
        "PDF render is not cached yet, so the modal path should queue work"
    );
    let render_key = app
        .active_pdf_render_key()
        .expect("active PDF render key should be available");
    assert!(app.preview.pdf.pending_renders.contains(&render_key));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn process_pdf_preview_timers_releases_selection_activation_once() {
    let (mut app, root) = build_pdf_overlay_test_app("activation-timer");
    app.preview.pdf.activation_ready_at = Some(Instant::now() - Duration::from_millis(1));

    assert!(app.process_pdf_preview_timers());
    assert!(!app.process_pdf_preview_timers());
    assert!(app.preview.pdf.activation_ready_at.is_none());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn pdf_prefetch_pages_prefers_backward_order_after_reverse_navigation() {
    let (mut app, root) = build_pdf_overlay_test_app("prefetch-backward-order");
    let session = app
        .preview
        .pdf
        .session
        .as_mut()
        .expect("PDF session should exist");
    session.current_page = 4;
    session.total_pages = Some(6);
    app.preview.pdf.last_navigation_direction = -1;

    assert_eq!(app.pdf_prefetch_probe_pages(), vec![3, 2, 5]);
    assert_eq!(app.pdf_prefetch_render_pages(), vec![3, 2, 5]);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn sync_pdf_preview_selection_reuses_cached_total_page_count() {
    let root = temp_root("cached-page-count");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let mut app = App::new_at(root.clone()).expect("app should initialize");
    let entry = Entry {
        path: root.join("cached.pdf"),
        name: "cached.pdf".to_string(),
        name_key: "cached.pdf".to_string(),
        kind: EntryKind::File,
        symlink: None,
        size: 64,
        modified: None,
        readonly: false,
    };
    app.file_browser.entries = vec![entry.clone()];
    app.file_browser.selected = 0;
    configure_terminal_image_support(&mut app);
    app.preview.pdf.pdf_tools_available = true;
    app.preview
        .pdf
        .document_page_counts
        .insert(PdfDocumentKey::from_entry(&entry), 12);

    app.sync_pdf_preview_selection();

    assert_eq!(
        app.preview
            .pdf
            .session
            .as_ref()
            .and_then(|session| session.total_pages),
        Some(12)
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn sync_pdf_preview_selection_prefetches_forward_probe_window_when_page_count_is_known() {
    let root = temp_root("selection-probe-prefetch");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let mut app = App::new_at(root.clone()).expect("app should initialize");
    let entry = Entry {
        path: root.join("queued.pdf"),
        name: "queued.pdf".to_string(),
        name_key: "queued.pdf".to_string(),
        kind: EntryKind::File,
        symlink: None,
        size: 64,
        modified: None,
        readonly: false,
    };
    app.file_browser.entries = vec![entry.clone()];
    app.file_browser.selected = 0;
    configure_terminal_image_support(&mut app);
    app.preview.pdf.pdf_tools_available = true;
    app.preview
        .pdf
        .document_page_counts
        .insert(PdfDocumentKey::from_entry(&entry), 12);

    app.sync_pdf_preview_selection();

    assert_eq!(
        app.preview.pdf.pending_page_probes,
        [PDF_PAGE_MIN, 2, 3]
            .into_iter()
            .map(|page| PdfPageKey {
                path: entry.path.clone(),
                size: entry.size,
                modified: entry.modified,
                page,
            })
            .collect()
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn sync_pdf_preview_selection_queues_initial_probe_for_current_page() {
    let root = temp_root("selection-probe");
    fs::create_dir_all(&root).expect("failed to create temp root");
    let mut app = App::new_at(root.clone()).expect("app should initialize");
    let entry = Entry {
        path: root.join("queued.pdf"),
        name: "queued.pdf".to_string(),
        name_key: "queued.pdf".to_string(),
        kind: EntryKind::File,
        symlink: None,
        size: 64,
        modified: None,
        readonly: false,
    };
    app.file_browser.entries = vec![entry.clone()];
    app.file_browser.selected = 0;
    configure_terminal_image_support(&mut app);
    app.preview.pdf.pdf_tools_available = true;

    app.sync_pdf_preview_selection();

    let key = PdfPageKey {
        path: entry.path,
        size: entry.size,
        modified: entry.modified,
        page: PDF_PAGE_MIN,
    };
    // The worker may finish before this assertion; pending probes remain until
    // their result is applied, so they record that the scheduler accepted it.
    assert!(app.preview.pdf.pending_page_probes.contains(&key));
    assert!(!app.preview.pdf.failed_page_probes.contains(&key));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn stale_iterm_pdf_overlay_erases_preview_body_before_dropping_display_state() {
    let (mut app, root) = build_pdf_overlay_test_app("iterm-pdf-stale-overlay-erase");
    configure_iterm_image_support(&mut app);
    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    app.preview.pdf.page_dimensions.insert(
        PdfPageKey::from_request(&request),
        PdfPageDimensions {
            width_pts: 595.0,
            height_pts: 842.0,
        },
    );
    let placement = app
        .overlay_placement_for_request(&request)
        .expect("PDF placement should be available");
    app.preview.pdf.displayed = Some(DisplayedPdfPreview::from_request(&request, placement));
    app.input.screen_regions.preview_body_area = Some(Rect {
        x: 1,
        y: 2,
        width: 56,
        height: 28,
    });
    app.preview.pdf.session = None;

    let erase = String::from_utf8(app.iterm_pre_draw_erase())
        .expect("iTerm erase output should be valid UTF-8");
    assert!(
        erase.contains("\x1b[3;2H"),
        "a stale PDF should erase from the top-left of the complete preview body"
    );
    assert!(
        app.take_pending_resize_clear(),
        "stale inline images should reset ratatui's diff buffer before redraw"
    );
    assert!(
        !app.pdf_overlay_displayed(),
        "stale PDF display state should be dropped after its old pixels are erased"
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn preview_uses_image_overlay_only_for_current_render_target() {
    let (mut app, root) = build_pdf_overlay_test_app("overlay-match");
    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    let key = PdfPageKey::from_request(&request);
    app.preview.pdf.page_dimensions.insert(
        key,
        PdfPageDimensions {
            width_pts: 595.0,
            height_pts: 842.0,
        },
    );
    let placement = app
        .overlay_placement_for_request(&request)
        .expect("overlay placement should be available");
    let render_key = request.render_key(placement);
    app.preview.pdf.rendered_page_dimensions.insert(
        render_key,
        RenderedImageDimensions {
            width_px: placement.render_width_px,
            height_px: placement.render_height_px,
        },
    );
    app.preview.pdf.displayed = Some(DisplayedPdfPreview::from_request(&request, placement));

    assert!(app.preview_uses_image_overlay());

    app.preview
        .pdf
        .session
        .as_mut()
        .expect("PDF session should exist")
        .current_page = 2;

    assert!(!app.preview_uses_image_overlay());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn step_pdf_page_queues_render_immediately_when_dimensions_are_cached() {
    let (mut app, root) = build_pdf_overlay_test_app("page-step-render");
    let next_request = PdfOverlayRequest {
        path: root.join("demo.pdf"),
        size: 128,
        modified: None,
        page: 2,
        area: app
            .input
            .screen_regions
            .preview_content_area
            .expect("preview content area should be set"),
    };
    app.preview.pdf.page_dimensions.insert(
        PdfPageKey::from_request(&next_request),
        PdfPageDimensions {
            width_pts: 612.0,
            height_pts: 792.0,
        },
    );
    app.preview
        .pdf
        .session
        .as_mut()
        .expect("PDF session should exist")
        .total_pages = Some(3);

    assert!(app.step_pdf_page(1));

    let active_request = app
        .active_pdf_overlay_request()
        .expect("updated PDF overlay request should be available");
    let placement = app
        .overlay_placement_for_request(&active_request)
        .expect("overlay placement should be available");
    let render_key = active_request.render_key(placement);
    assert!(app.preview.pdf.pending_renders.contains(&render_key));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn handle_pdf_overlay_resize_prunes_stale_render_variant_and_queues_new_current_render() {
    let (mut app, root) = build_pdf_overlay_test_app("resize-render-prune");
    app.preview.terminal_images.window = Some(TerminalWindowSize {
        cells_width: 100,
        cells_height: 50,
        pixels_width: 1000,
        pixels_height: 1000,
    });
    app.input.screen_regions.preview_content_area = Some(Rect {
        x: 2,
        y: 3,
        width: 16,
        height: 8,
    });

    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    let page_key = PdfPageKey::from_request(&request);
    app.preview.pdf.page_dimensions.insert(
        page_key,
        PdfPageDimensions {
            width_pts: 612.0,
            height_pts: 792.0,
        },
    );
    let old_placement = app
        .overlay_placement_for_request(&request)
        .expect("original placement should be available");
    let old_render_key = request.render_key(old_placement);
    app.preview
        .pdf
        .pending_renders
        .insert(old_render_key.clone());

    app.input.screen_regions.preview_content_area = Some(Rect {
        x: 2,
        y: 3,
        width: 64,
        height: 32,
    });
    app.handle_pdf_overlay_resize();

    let resized_request = app
        .active_pdf_overlay_request()
        .expect("resized PDF overlay request should be available");
    let resized_placement = app
        .overlay_placement_for_request(&resized_request)
        .expect("resized placement should be available");
    let resized_render_key = resized_request.render_key(resized_placement);

    assert_ne!(old_render_key, resized_render_key);
    assert!(app.preview.pdf.activation_ready_at.is_none());
    assert!(!app.preview.pdf.pending_renders.contains(&old_render_key));
    assert!(
        app.preview
            .pdf
            .pending_renders
            .contains(&resized_render_key)
    );

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn step_pdf_page_prunes_stale_probe_window_and_prefetches_forward_pages() {
    let (mut app, root) = build_pdf_overlay_test_app("page-step-prune");
    let session = app
        .preview
        .pdf
        .session
        .as_mut()
        .expect("PDF session should exist");
    session.current_page = 2;
    session.total_pages = Some(5);

    for page in [1, 2, 3] {
        app.preview.pdf.pending_page_probes.insert(PdfPageKey {
            path: root.join("demo.pdf"),
            size: 128,
            modified: None,
            page,
        });
    }

    assert!(app.step_pdf_page(1));

    assert!(!app.preview.pdf.pending_page_probes.contains(&PdfPageKey {
        path: root.join("demo.pdf"),
        size: 128,
        modified: None,
        page: 1,
    }));
    assert!(app.preview.pdf.pending_page_probes.contains(&PdfPageKey {
        path: root.join("demo.pdf"),
        size: 128,
        modified: None,
        page: 2,
    }));
    assert!(app.preview.pdf.pending_page_probes.contains(&PdfPageKey {
        path: root.join("demo.pdf"),
        size: 128,
        modified: None,
        page: 3,
    }));
    assert!(app.preview.pdf.pending_page_probes.contains(&PdfPageKey {
        path: root.join("demo.pdf"),
        size: 128,
        modified: None,
        page: 4,
    }));
    assert!(app.preview.pdf.pending_page_probes.contains(&PdfPageKey {
        path: root.join("demo.pdf"),
        size: 128,
        modified: None,
        page: 5,
    }));

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn pdf_preview_placeholder_message_stays_silent_while_loading() {
    let (mut app, root) = build_pdf_overlay_test_app("placeholder");

    assert_eq!(app.preview_overlay_placeholder_message(), None);

    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    let page_key = PdfPageKey::from_request(&request);
    app.preview.pdf.page_dimensions.insert(
        page_key,
        PdfPageDimensions {
            width_pts: 595.0,
            height_pts: 842.0,
        },
    );
    let placement = app
        .overlay_placement_for_request(&request)
        .expect("overlay placement should be available");
    app.preview
        .pdf
        .pending_renders
        .insert(request.render_key(placement));

    assert_eq!(app.preview_overlay_placeholder_message(), None);

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn preview_prefers_pdf_surface_falls_back_after_overlay_failure() {
    let (mut app, root) = build_pdf_overlay_test_app("fallback");
    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    let page_key = PdfPageKey::from_request(&request);
    app.preview.pdf.failed_page_probes.insert(page_key);

    assert!(!app.preview_prefers_pdf_surface());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn refresh_preview_uses_blank_pdf_surface_preview_when_active() {
    let (mut app, root) = build_selected_pdf_app("skip-pdf-metadata");
    let before = app.scheduler_metrics();

    app.refresh_preview();

    let after = app.scheduler_metrics();
    assert_eq!(
        after.preview_jobs_submitted_high,
        before.preview_jobs_submitted_high
    );
    assert_eq!(app.preview.state.content.kind, PreviewKind::Document);
    assert_eq!(
        app.preview.state.content.detail.as_deref(),
        Some("PDF document")
    );
    assert!(app.preview.state.content.lines.is_empty());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn refresh_preview_restores_pdf_metadata_fallback_after_probe_failure() {
    let (mut app, root) = build_selected_pdf_app("pdf-fallback-preview");
    app.preview.pdf.activation_ready_at = Some(Instant::now());
    let request = app
        .active_pdf_overlay_request()
        .expect("PDF overlay request should be available");
    app.preview
        .pdf
        .failed_page_probes
        .insert(PdfPageKey::from_request(&request));

    app.refresh_preview();

    assert!(!app.preview_prefers_pdf_surface());
    assert!(!app.preview.state.content.lines.is_empty());

    fs::remove_dir_all(root).expect("failed to remove temp root");
}

#[test]
fn sync_pdf_preview_selection_clears_stale_pdf_page_status() {
    let mut app = App::new_at(std::env::temp_dir()).expect("app should initialize");
    app.status = "PDF page 3/10".to_string();
    configure_terminal_image_support(&mut app);
    app.preview.pdf.pdf_tools_available = true;

    app.sync_pdf_preview_selection();

    assert!(app.status.is_empty());
}

/// Office documents with a selected `report.docx` and a fake
/// converted PDF that lives outside the browsed folder.
fn build_selected_office_app(label: &str) -> (App, PathBuf, PathBuf) {
    let root = temp_root(label);
    fs::create_dir_all(&root).expect("failed to create temp root");
    fs::write(root.join("report.docx"), b"PK").expect("failed to write docx placeholder");
    let converted = temp_root(&format!("{label}-converted")).with_extension("pdf");
    fs::write(&converted, b"%PDF-1.7\n").expect("failed to write pdf placeholder");

    let mut app = App::new_at(root.clone()).expect("app should initialize");
    configure_terminal_image_support(&mut app);
    app.preview.pdf.pdf_tools_available = true;
    app.preview.pdf.office_tools_available = true;
    app.input.screen_regions.preview_content_area = Some(Rect {
        x: 2,
        y: 3,
        width: 48,
        height: 20,
    });
    (app, root, converted)
}

fn selected_document_key(app: &App) -> PdfDocumentKey {
    PdfDocumentKey::from_entry(app.selected_entry().expect("an entry should be selected"))
}

#[test]
fn finished_office_conversion_opens_a_pdf_session_for_the_selected_document() {
    let (mut app, root, converted) = build_selected_office_app("office-converted");
    let source = selected_document_key(&app);

    let dirty = app.apply_office_pdf_build(crate::background_jobs::job_results::OfficePdfBuild {
        path: source.path.clone(),
        size: source.size,
        modified: source.modified,
        result: Ok(converted.clone()),
    });

    assert!(dirty);
    let session = app
        .preview
        .pdf
        .session
        .as_ref()
        .expect("session should open");
    assert_eq!(session.path, converted);
    assert_eq!(session.source.as_ref(), Some(&source));
    assert!(app.pdf_session_shows(&app.selected_entry().unwrap().clone()));

    fs::remove_dir_all(root).expect("failed to remove temp root");
    fs::remove_file(converted).expect("failed to remove converted pdf");
}

#[test]
fn failed_office_conversion_keeps_the_builtin_preview() {
    let (mut app, root, converted) = build_selected_office_app("office-failed");
    let source = selected_document_key(&app);

    let dirty = app.apply_office_pdf_build(crate::background_jobs::job_results::OfficePdfBuild {
        path: source.path.clone(),
        size: source.size,
        modified: source.modified,
        result: Err("soffice exited with 1".to_string()),
    });
    app.refresh_preview();

    assert!(!dirty);
    assert!(app.preview.pdf.failed_office_conversions.contains(&source));
    assert!(app.preview.pdf.session.is_none());

    fs::remove_dir_all(root).expect("failed to remove temp root");
    fs::remove_file(converted).expect("failed to remove converted pdf");
}

#[test]
fn office_documents_keep_the_builtin_preview_without_soffice() {
    let (mut app, root, converted) = build_selected_office_app("office-no-soffice");
    let source = selected_document_key(&app);
    app.preview.pdf.office_tools_available = false;
    let metadata = fs::metadata(&converted).expect("converted pdf metadata");
    app.preview.pdf.office_pdfs.insert(
        source,
        PdfDocumentKey {
            path: converted.clone(),
            size: metadata.len(),
            modified: metadata.modified().ok(),
        },
    );

    app.refresh_preview();

    assert!(app.preview.pdf.session.is_none());

    fs::remove_dir_all(root).expect("failed to remove temp root");
    fs::remove_file(converted).expect("failed to remove converted pdf");
}
