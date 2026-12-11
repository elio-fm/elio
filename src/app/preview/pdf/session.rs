use super::{
    PDF_PAGE_MIN, PDF_PAGE_STATUS_PREFIX, PDF_SELECTION_ACTIVATION_DELAY, PdfDocumentKey,
    PdfOverlayRequest, PdfPageDimensions, PdfPageKey, PdfRenderKey, PdfSession,
};
use crate::app::App;
use crate::background_jobs::job_requests as jobs;
use crate::background_jobs::job_results as background_job_results;
use crate::file_classification::{self, DocumentFormat};
use crate::filesystem::Entry;
use crate::preview::documents::office_pdf;
use crate::terminal_images::read_png_dimensions;
use std::time::{Duration, Instant};

impl App {
    pub(crate) fn prefetch_visible_nearby_pdf_entries(&mut self, limit: usize) {
        if self.previews_disabled() || !self.preview.pdf.pdf_tools_available {
            return;
        }

        let candidates = self.visible_nearby_pdf_entry_candidates(limit);
        for entry in candidates {
            let Some(request) = self.pdf_overlay_request_for_entry_page(&entry, PDF_PAGE_MIN)
            else {
                continue;
            };
            let page_key = PdfPageKey::from_request(&request);
            if !self.preview.pdf.page_dimensions.contains_key(&page_key)
                && !self.preview.pdf.pending_page_probes.contains(&page_key)
                && !self.preview.pdf.failed_page_probes.contains(&page_key)
                && self.job_scheduler.submit_pdf_probe(
                    jobs::PdfProbeRequest {
                        path: request.path.clone(),
                        size: request.size,
                        modified: request.modified,
                        page: request.page,
                    },
                    jobs::PdfJobPriority::Prefetch,
                )
            {
                self.preview
                    .pdf
                    .pending_page_probes
                    .insert(page_key.clone());
            }

            let Some(placement) = self.overlay_placement_for_request(&request) else {
                continue;
            };
            let render_key = self.pdf_render_key_from_request(&request, placement);
            if self.cached_render_exists(&render_key)
                || self.preview.pdf.pending_renders.contains(&render_key)
                || self.preview.pdf.failed_renders.contains(&render_key)
            {
                continue;
            }

            let sixel_prepare = if self.preview.terminal_images.protocol
                == crate::terminal_images::ImageProtocol::Sixel
            {
                self.cached_terminal_window()
                    .map(|window_size| jobs::SixelPrepareConfig {
                        area_width: placement.image_area.width,
                        area_height: placement.image_area.height,
                        window_size,
                    })
            } else {
                None
            };

            if self.job_scheduler.submit_pdf_render(
                jobs::PdfRenderRequest {
                    path: render_key.path.clone(),
                    size: render_key.size,
                    modified: render_key.modified,
                    page: render_key.page,
                    width_px: render_key.width_px,
                    height_px: render_key.height_px,
                    sixel_prepare,
                },
                jobs::PdfJobPriority::Prefetch,
            ) {
                self.preview.pdf.pending_renders.insert(render_key);
            }
        }
    }

    pub(crate) fn handle_pdf_overlay_resize(&mut self) {
        if self.preview.pdf.session.is_some() {
            self.preview.pdf.activation_ready_at = None;
            self.refresh_pdf_prefetch_window();
        }
    }

    pub(crate) fn process_pdf_preview_timers(&mut self) -> bool {
        let Some(ready_at) = self.preview.pdf.activation_ready_at else {
            return false;
        };
        if Instant::now() < ready_at {
            return false;
        }

        self.preview.pdf.activation_ready_at = None;
        self.preview.pdf.session.is_some()
    }

    pub(crate) fn pending_pdf_preview_timer(&self) -> Option<Duration> {
        self.preview
            .pdf
            .activation_ready_at
            .map(|ready_at| ready_at.saturating_duration_since(Instant::now()))
    }

    pub(crate) fn pdf_preview_header_detail(&self) -> Option<String> {
        let session = self.preview.pdf.session.as_ref()?;
        if !self.terminal_image_overlay_available() {
            return None;
        }

        let page_label = match session.total_pages {
            Some(total_pages) => format!("Page {}/{}", session.current_page, total_pages),
            None => format!("Page {}", session.current_page),
        };
        Some(page_label)
    }

    pub(crate) fn step_pdf_page(&mut self, delta: isize) -> bool {
        let Some(session) = &mut self.preview.pdf.session else {
            return false;
        };

        let previous_page = session.current_page;
        let next_page = if delta.is_negative() {
            session.current_page.saturating_sub(delta.unsigned_abs())
        } else {
            session.current_page.saturating_add(delta as usize)
        };

        let max_page = session.total_pages.unwrap_or(next_page.max(PDF_PAGE_MIN));
        session.current_page = next_page.clamp(PDF_PAGE_MIN, max_page.max(PDF_PAGE_MIN));
        let changed = session.current_page != previous_page;
        if changed {
            self.preview.pdf.last_navigation_direction = delta.signum();
            self.preview.pdf.activation_ready_at = None;
            self.refresh_pdf_prefetch_window();
        }
        changed
    }

    pub(crate) fn sync_pdf_preview_selection(&mut self) {
        self.clear_failed_static_image_state_if_needed();
        if self.previews_disabled()
            || !self.terminal_image_overlay_available()
            || !self.preview.pdf.pdf_tools_available
        {
            self.preview.pdf.session = None;
            self.preview.pdf.activation_ready_at = None;
            self.clear_pending_pdf_work();
            self.clear_pdf_page_status();
            return;
        }

        let Some((document, source)) = self
            .selected_entry()
            .cloned()
            .and_then(|entry| self.pdf_session_target(&entry))
        else {
            self.preview.pdf.session = None;
            self.preview.pdf.activation_ready_at = None;
            self.clear_pending_pdf_work();
            self.clear_pdf_page_status();
            return;
        };

        let should_keep_session = self.preview.pdf.session.as_ref().is_some_and(|session| {
            PdfDocumentKey::from_session(session) == document && session.source == source
        });
        if should_keep_session {
            return;
        }

        self.preview.pdf.session = Some(PdfSession {
            total_pages: self.cached_pdf_total_pages(&document),
            path: document.path,
            size: document.size,
            modified: document.modified,
            current_page: PDF_PAGE_MIN,
            source,
        });
        self.preview.pdf.last_navigation_direction = 0;
        self.preview.pdf.activation_ready_at =
            Some(Instant::now() + PDF_SELECTION_ACTIVATION_DELAY);
        self.refresh_pdf_prefetch_window();
        self.clear_pdf_page_status();
    }

    pub(super) fn active_pdf_overlay_request(&self) -> Option<PdfOverlayRequest> {
        if !self.terminal_image_overlay_available() {
            return None;
        }

        let session = self.preview.pdf.session.as_ref()?;
        let area = self.input.screen_regions.preview_content_area?;
        if area.width == 0 || area.height == 0 {
            return None;
        }

        Some(PdfOverlayRequest {
            path: session.path.clone(),
            size: session.size,
            modified: session.modified,
            page: session.current_page,
            area,
        })
    }

    pub(crate) fn active_pdf_overlay_requested(&self) -> bool {
        self.active_pdf_overlay_request().is_some()
    }

    pub(crate) fn apply_pdf_probe_build(
        &mut self,
        build: background_job_results::PdfProbeBuild,
    ) -> bool {
        let key = PdfPageKey {
            path: build.path.clone(),
            size: build.size,
            modified: build.modified,
            page: build.page,
        };
        self.preview.pdf.pending_page_probes.remove(&key);

        let current_request = self.active_pdf_overlay_request();
        let current_key = current_request.as_ref().map(PdfPageKey::from_request);
        let is_current_key = current_key.as_ref() == Some(&key);
        let current_document = self
            .preview
            .pdf
            .session
            .as_ref()
            .map(PdfDocumentKey::from_session);

        match build.result {
            Ok(result) => {
                self.preview.pdf.failed_page_probes.remove(&key);
                let mut dirty = current_key.as_ref() == Some(&key);
                if let Some(author) = result.author.as_ref() {
                    self.preview
                        .pdf
                        .document_authors
                        .insert(PdfDocumentKey::from_page_key(&key), author.clone());
                }
                if let Some(total_pages) = result.total_pages {
                    let document_key = PdfDocumentKey::from_page_key(&key);
                    self.preview
                        .pdf
                        .document_page_counts
                        .insert(document_key.clone(), total_pages);
                    if current_document.as_ref() == Some(&document_key)
                        && let Some(session) = &mut self.preview.pdf.session
                    {
                        let previous_total = session.total_pages;
                        session.total_pages = Some(total_pages);
                        let clamped_page = session
                            .current_page
                            .clamp(PDF_PAGE_MIN, total_pages.max(PDF_PAGE_MIN));
                        if clamped_page != session.current_page {
                            session.current_page = clamped_page;
                            self.preview.pdf.activation_ready_at = Some(Instant::now());
                            dirty = true;
                        }
                        if previous_total != session.total_pages {
                            dirty = true;
                        }
                    }
                }
                if let (Some(width_pts), Some(height_pts)) = (result.width_pts, result.height_pts) {
                    self.preview.pdf.page_dimensions.insert(
                        key.clone(),
                        PdfPageDimensions {
                            width_pts,
                            height_pts,
                        },
                    );
                    dirty |= current_key.as_ref() == Some(&key);
                }
                self.refresh_pdf_prefetch_window();
                self.prefetch_visible_heavy_preview_entries();
                dirty
            }
            Err(_) => {
                self.preview.pdf.failed_page_probes.insert(key);
                if is_current_key {
                    self.refresh_preview();
                    true
                } else {
                    false
                }
            }
        }
    }

    pub(crate) fn apply_pdf_render_build(
        &mut self,
        build: background_job_results::PdfRenderBuild,
    ) -> bool {
        let key = PdfRenderKey {
            path: build.path.clone(),
            size: build.size,
            modified: build.modified,
            page: build.page,
            width_px: build.width_px,
            height_px: build.height_px,
        };
        self.preview.pdf.pending_renders.remove(&key);
        let is_current_key = self
            .active_pdf_render_key()
            .as_ref()
            .is_some_and(|active| active == &key);

        match build.result {
            Ok(Some(path)) => {
                self.preview.pdf.failed_renders.remove(&key);
                let image_dimensions = read_png_dimensions(&path);
                self.remember_rendered_pdf(key.clone(), path, image_dimensions);
                if let (Some(sixel_dcs), Some(sixel_dcs_key)) =
                    (build.sixel_dcs, build.sixel_dcs_key)
                {
                    self.preview
                        .image
                        .remember_sixel_dcs(sixel_dcs_key, sixel_dcs);
                }
                let dirty = is_current_key;
                self.refresh_pdf_prefetch_window();
                dirty
            }
            Ok(None) | Err(_) => {
                self.preview.pdf.failed_renders.insert(key);
                if is_current_key {
                    self.refresh_preview();
                    true
                } else {
                    false
                }
            }
        }
    }

    fn clear_pdf_page_status(&mut self) {
        if self.status.starts_with(PDF_PAGE_STATUS_PREFIX) {
            self.status.clear();
        }
    }

    fn cached_pdf_total_pages(&self, document: &PdfDocumentKey) -> Option<usize> {
        self.preview.pdf.document_page_counts.get(document).copied()
    }

    /// The PDF to page through for `entry` and, for an office
    /// document, the entry it was converted from. An office document whose
    /// PDF is not ready yet queues the conversion and keeps the built-in
    /// preview until then; failed conversions keep it for good.
    fn pdf_session_target(
        &self,
        entry: &Entry,
    ) -> Option<(PdfDocumentKey, Option<PdfDocumentKey>)> {
        if is_pdf_entry(entry) {
            return Some((PdfDocumentKey::from_entry(entry), None));
        }
        if !self.preview.pdf.office_tools_available
            || entry.is_dir()
            || !office_pdf::is_office_document(&entry.path)
        {
            return None;
        }
        let source = PdfDocumentKey::from_entry(entry);
        if let Some(converted) = self.preview.pdf.office_pdfs.get(&source) {
            return Some((converted.clone(), Some(source)));
        }
        if !self.preview.pdf.failed_office_conversions.contains(&source) {
            self.job_scheduler
                .submit_office_pdf(jobs::OfficePdfRequest {
                    path: source.path,
                    size: source.size,
                    modified: source.modified,
                });
        }
        None
    }

    /// Stores a finished office conversion and switches the
    /// preview over when that document is still selected.
    pub(crate) fn apply_office_pdf_build(
        &mut self,
        build: background_job_results::OfficePdfBuild,
    ) -> bool {
        let source = PdfDocumentKey {
            path: build.path,
            size: build.size,
            modified: build.modified,
        };
        let converted = build.result.ok().and_then(|pdf| {
            let metadata = std::fs::metadata(&pdf).ok()?;
            Some(PdfDocumentKey {
                path: pdf,
                size: metadata.len(),
                modified: metadata.modified().ok(),
            })
        });
        match converted {
            Some(converted) => {
                self.preview
                    .pdf
                    .office_pdfs
                    .insert(source.clone(), converted);
            }
            None => {
                self.preview
                    .pdf
                    .failed_office_conversions
                    .insert(source.clone());
                return false;
            }
        }

        let still_selected = self
            .selected_entry()
            .is_some_and(|entry| PdfDocumentKey::from_entry(entry) == source);
        if still_selected {
            self.refresh_preview();
        }
        still_selected
    }

    /// Whether the PDF session shows `entry` (directly or as a
    /// converted office document).
    pub(super) fn pdf_session_shows(&self, entry: &Entry) -> bool {
        is_pdf_entry(entry)
            || self.preview.pdf.session.as_ref().is_some_and(|session| {
                session.source.as_ref() == Some(&PdfDocumentKey::from_entry(entry))
            })
    }

    pub(super) fn pdf_selection_activation_ready(&self) -> bool {
        self.preview
            .pdf
            .activation_ready_at
            .is_none_or(|ready_at| Instant::now() >= ready_at)
    }

    pub(crate) fn should_defer_pdf_document_preview(&self, entry: &Entry) -> bool {
        self.pdf_session_shows(entry) && self.preview_prefers_pdf_surface()
    }

    pub(super) fn clear_pending_pdf_work(&mut self) {
        self.preview.pdf.pending_page_probes.clear();
        self.preview.pdf.pending_renders.clear();
        self.job_scheduler.clear_pending_pdf_jobs();
    }

    fn pdf_overlay_request_for_entry_page(
        &self,
        entry: &Entry,
        page: usize,
    ) -> Option<PdfOverlayRequest> {
        if !is_pdf_entry(entry) || !self.terminal_image_overlay_available() {
            return None;
        }

        let area = self.input.screen_regions.preview_content_area?;
        if area.width == 0 || area.height == 0 {
            return None;
        }

        Some(PdfOverlayRequest {
            path: entry.path.clone(),
            size: entry.size,
            modified: entry.modified,
            page,
            area,
        })
    }

    fn visible_nearby_pdf_entry_candidates(&self, limit: usize) -> Vec<Entry> {
        let mut candidates = self
            .visible_entry_indices()
            .into_iter()
            .filter(|&index| index != self.file_browser.selected)
            .filter_map(|index| {
                self.file_browser
                    .entries
                    .get(index)
                    .filter(|entry| is_pdf_entry(entry))
                    .cloned()
                    .map(|entry| (index.abs_diff(self.file_browser.selected), entry))
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|(distance, _)| *distance);
        candidates
            .into_iter()
            .map(|(_, entry)| entry)
            .take(limit)
            .collect()
    }
}

fn is_pdf_entry(entry: &Entry) -> bool {
    file_classification::inspect_entry_cached(entry)
        .preview
        .document_format
        == Some(DocumentFormat::Pdf)
}
