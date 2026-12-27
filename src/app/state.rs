use std::{
    env,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use ratatui::layout::Rect;

use super::screen_regions::{ScreenRegions, ScrollbarDrag};
use crate::background_jobs::JobScheduler;
use crate::chooser::ChooserState;
use crate::config::TabDestination;
use crate::duplicate_finder::DuplicateFinderState;
use crate::file_browser::{BrowserTabs, FileBrowserState};
#[cfg(unix)]
use crate::file_operations::BulkRenameEditorSession;
use crate::file_operations::FileOperationsState;
use crate::filesystem::Entry;
use crate::fuzzy_finder::FuzzyFinderState;
use crate::goto_menu::GotoMenu;
use crate::opening::open_with::ApplicationSelection;
use crate::places::PlacesState;
use crate::preview::{PagedPreviewTabState, PreviewRuntime};

#[derive(Clone, Debug)]
pub(crate) struct ClickState {
    pub(crate) path: PathBuf,
    pub(crate) at: Instant,
}

#[derive(Clone, Debug)]
pub(crate) struct ScrollLane {
    pub(crate) pending: isize,
    pub(crate) remainder: isize,
    pub(crate) last_step_at: Option<Instant>,
    pub(crate) last_input_at: Option<Instant>,
    pub(crate) last_input_direction: isize,
    pub(crate) burst_count: u8,
}

impl ScrollLane {
    pub(crate) fn new() -> Self {
        Self {
            pending: 0,
            remainder: 0,
            last_step_at: None,
            last_input_at: None,
            last_input_direction: 0,
            burst_count: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ScrollState {
    pub(crate) horizontal: ScrollLane,
    pub(crate) vertical: ScrollLane,
    pub(crate) preview: ScrollLane,
    pub(crate) preview_horizontal: ScrollLane,
    pub(crate) search: ScrollLane,
}

impl ScrollState {
    pub(crate) const BURST_WINDOW: Duration = Duration::from_millis(150);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WheelTarget {
    Entries,
    Preview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WheelProfile {
    Default,
    HighFrequency,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NavigationRepeatKey {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

/// The "select by pattern" prompt.
#[derive(Clone, Debug, Default)]
pub(crate) struct PatternSelectPrompt {
    pub(crate) pattern: String,
    /// Cursor position in characters.
    pub(crate) cursor: usize,
    /// Whether the matches replace the selection instead of being added to it.
    pub(crate) replace: bool,
}

#[derive(Default)]
pub(crate) struct OverlayState {
    pub(crate) pattern_select: Option<PatternSelectPrompt>,
    pub(crate) goto: Option<GotoMenu>,
    pub(crate) open_with: Option<ApplicationSelection>,
    pub(crate) item_details: Option<crate::item_details::ItemDetails>,
    pub(crate) item_details_scroll: usize,
    pub(crate) item_details_icon_displayed: Option<(Rect, PathBuf, Option<u32>)>,
    pub(crate) item_details_icon_geometry_invalidated: bool,
    pub(crate) help: bool,
    pub(crate) help_scroll: usize,
}

pub(crate) struct InputRuntime {
    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    pub(crate) system_clipboard_read_token: u64,
    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    pub(crate) system_clipboard_text_input_generation: u64,
    pub(crate) screen_regions: ScreenRegions,
    pub(crate) scrollbar_drag: Option<ScrollbarDrag>,
    pub(crate) scrollbar_drag_cancelled_until_release: bool,
    pub(crate) last_click: Option<ClickState>,
    pub(crate) wheel_scroll: ScrollState,
    pub(crate) wheel_profile: WheelProfile,
    pub(crate) last_wheel_target: Option<WheelTarget>,
    // Cursor panel tracked exclusively from MouseEventKind::Moved events.
    // These events come from ?1003h (any-event tracking) and always carry the true
    // cursor position, so this is a reliable fallback when scroll event coordinates
    // are wrong or absent (observed in some Alacritty/Ghostty configurations).
    pub(crate) hover_panel: Option<WheelTarget>,
    pub(crate) browser_wheel_post_burst_pending: bool,
    pub(crate) last_navigation_key: Option<(NavigationRepeatKey, Instant)>,
    pub(crate) last_selection_change_at: Instant,
    /// Tracks when keyboard navigation last moved the selection.
    /// Only updated by `move_vertical_keyboard`, `move_by_keyboard`, and `page`
    /// (all keyboard-only paths), not by direct selection or wheel input, so it
    /// does not interfere with wheel auto-focus routing.
    pub(crate) last_key_nav_at: Instant,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PendingTerminalTask {
    Command {
        program: String,
        args: Vec<String>,
    },
    Commands(Vec<(String, Vec<String>)>),
    #[cfg(unix)]
    EditorBulkRename {
        program: String,
        args: Vec<String>,
        session: BulkRenameEditorSession,
    },
    ShellHere {
        cwd: PathBuf,
    },
    /// A `[custom] actions` entry with `mode = "terminal"`.
    RunCommand {
        program: std::ffi::OsString,
        args: Vec<std::ffi::OsString>,
        cwd: PathBuf,
        /// Status message after a successful run.
        completion: Option<String>,
    },
    Zoxide,
}

pub(crate) struct NewTabTemplate {
    pub(crate) cwd: PathBuf,
    pub(crate) start_in_grid: bool,
    pub(crate) zoom_level: u8,
    pub(crate) sort_mode: crate::filesystem::SortMode,
    pub(crate) show_hidden: bool,
    pub(crate) in_trash: bool,
}

pub(crate) struct PendingNewTabCommand {
    pub(crate) token: u64,
    pub(crate) fallback: Option<TabDestination>,
    pub(crate) template: NewTabTemplate,
    pub(crate) submitted_at: Instant,
    pub(crate) status_shown: bool,
}

pub struct App {
    pub(crate) file_browser: FileBrowserState,
    pub(crate) tabs: BrowserTabs,
    /// Paginated-preview position for each browser tab. The active tab's
    /// position is held in `preview` while it is active.
    pub(crate) paged_preview_tabs: Vec<PagedPreviewTabState>,
    pub(crate) places: PlacesState,
    pub(crate) preview: PreviewRuntime,
    pub(crate) file_operations: FileOperationsState,
    pub(crate) fuzzy_finder: FuzzyFinderState,
    pub(crate) duplicate_finder: DuplicateFinderState,
    pub(crate) overlays: OverlayState,
    pub(crate) job_scheduler: JobScheduler,
    pub(crate) input: InputRuntime,
    pub(crate) status: String,
    pub(crate) pending_goto_command: Option<u64>,
    pub(crate) pending_new_tab_command: Option<PendingNewTabCommand>,
    pub(crate) pending_missing_tab_target: Option<usize>,
    pub(crate) destination_command_token: u64,
    pub(crate) should_quit: bool,
    pub(crate) should_change_directory_on_quit: bool,
    pub(crate) chooser: ChooserState,
    /// Set by features that need direct terminal control. The terminal runtime
    /// drains this, suspends the TUI, runs the task, then restores the TUI.
    pub(crate) pending_terminal_task: Option<PendingTerminalTask>,
    /// `[custom] actions` state: running background actions and an action
    /// waiting for its working directory.
    pub(crate) custom_runs: super::actions::custom_actions::CustomRuns,
}

impl App {
    pub(crate) fn quit(&mut self) {
        self.should_quit = true;
    }

    pub(crate) fn quit_without_cd(&mut self) {
        self.should_change_directory_on_quit = false;
        self.should_quit = true;
    }

    pub fn new() -> Result<Self> {
        let cwd = env::current_dir().context("failed to read current directory")?;
        Self::new_at(cwd)
    }

    pub fn new_at(cwd: PathBuf) -> Result<Self> {
        Self::new_at_startup(cwd, None, false)
    }

    pub(crate) fn new_at_startup(
        cwd: PathBuf,
        start_focus: Option<PathBuf>,
        reveal_hidden_start_focus: bool,
    ) -> Result<Self> {
        let scheduler = JobScheduler::new();
        let mut app = Self {
            file_browser: FileBrowserState::new(
                cwd,
                crate::config::ui().start_in_grid,
                crate::config::ui().grid_zoom,
                crate::config::ui().show_hidden || reveal_hidden_start_focus,
            ),
            tabs: BrowserTabs::new(),
            paged_preview_tabs: vec![PagedPreviewTabState::default()],
            places: PlacesState::new(),
            preview: PreviewRuntime::new(),
            file_operations: FileOperationsState::default(),
            fuzzy_finder: FuzzyFinderState::default(),
            duplicate_finder: DuplicateFinderState::default(),
            overlays: OverlayState::default(),
            job_scheduler: scheduler,
            input: InputRuntime {
                #[cfg(any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                ))]
                system_clipboard_read_token: 0,
                #[cfg(any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                ))]
                system_clipboard_text_input_generation: 0,
                screen_regions: ScreenRegions::default(),
                scrollbar_drag: None,
                scrollbar_drag_cancelled_until_release: false,
                last_click: None,
                wheel_scroll: ScrollState {
                    horizontal: ScrollLane::new(),
                    vertical: ScrollLane::new(),
                    preview: ScrollLane::new(),
                    preview_horizontal: ScrollLane::new(),
                    search: ScrollLane::new(),
                },
                wheel_profile: detect_wheel_profile(),
                last_wheel_target: Some(WheelTarget::Entries),
                hover_panel: None,
                browser_wheel_post_burst_pending: false,
                last_navigation_key: None,
                last_selection_change_at: Instant::now(),
                // Initialize to far past so the first keypress is always Immediate.
                last_key_nav_at: Instant::now() - Duration::from_secs(1),
            },
            status: String::new(),
            pending_goto_command: None,
            pending_new_tab_command: None,
            pending_missing_tab_target: None,
            destination_command_token: 0,
            should_quit: false,
            should_change_directory_on_quit: true,
            chooser: ChooserState::default(),
            pending_terminal_task: None,
            custom_runs: Default::default(),
        };
        app.file_browser.sort_mode = crate::config::ui().default_sort;
        app.file_browser.in_trash = crate::places::path_is_trash(&app.file_browser.cwd);
        let snapshot = crate::filesystem::load_directory_snapshot(
            &app.file_browser.cwd,
            app.effective_show_hidden(),
            app.file_browser.sort_mode,
            crate::config::ui().folders_first,
        )?;
        app.places.refresh();
        app.file_browser.unfiltered_entries = snapshot.entries;
        app.start_folder_sizes();
        app.apply_local_filter_preserving_selection();
        app.file_browser.directory_runtime.fingerprint = snapshot.fingerprint;
        if let Some(start_focus) = start_focus
            && let Some(index) = app
                .file_browser
                .entries
                .iter()
                .position(|entry| entry.path == start_focus)
        {
            app.file_browser.selected = index;
        }
        app.clamp_selection();
        app.sync_scroll();
        app.remember_current_directory_view();
        app.refresh_preview();
        app.reset_directory_watch();
        Ok(app)
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.file_browser.selected_entry()
    }

    /// Whether a rendered overlay owns interaction instead of the file browser.
    /// Keep this in sync with the overlay precedence in `ui::render`.
    pub(crate) fn blocks_file_drag_and_drop(&self) -> bool {
        self.file_operations.trash_is_open()
            || self.file_operations.restore_is_open()
            || self.file_operations.archive_password_is_open()
            || self.chooser.save_as().is_some_and(|save| save.is_open())
            || self.file_operations.archive_create_is_open()
            || self.file_operations.create_is_open()
            || self.file_operations.rename_is_open()
            || self.file_operations.bulk_rename_is_open()
            || self.file_operations.editor_rename_confirm_is_open()
            || self.goto_is_open()
            || self.file_operations.copy_is_open()
            || self.open_with_is_open()
            || self.search_is_open()
            || self.overlays.item_details.is_some()
            || self.overlays.help
            || self.duplicates_is_open()
            || self.pattern_select_is_open()
    }

    pub(crate) fn git_branch(&self) -> Option<&str> {
        self.file_browser.git_branch()
    }

    pub(crate) fn git_dirty(&self) -> bool {
        self.file_browser.git_dirty()
    }

    #[cfg(test)]
    pub(crate) fn set_git_branch_for_test(&mut self, branch: Option<&str>) {
        self.file_browser.set_git_branch_for_test(branch);
    }

    #[cfg(test)]
    pub(crate) fn set_git_dirty_for_test(&mut self, dirty: bool) {
        self.file_browser.set_git_dirty_for_test(dirty);
    }

    pub fn has_pending_auto_reload(&self) -> bool {
        self.file_browser
            .directory_runtime
            .pending_reload_at
            .is_some()
    }

    pub fn has_pending_background_work(&self) -> bool {
        self.file_browser.folder_sizes.pending > 0 || self.job_scheduler.has_pending_work()
    }

    pub(crate) fn browser_wheel_burst_active(&self) -> bool {
        self.input.wheel_profile == WheelProfile::HighFrequency
            && self.fuzzy_finder.search.is_none()
            && self.input.last_wheel_target == Some(WheelTarget::Entries)
            && self
                .input
                .wheel_scroll
                .vertical
                .last_input_at
                .is_some_and(|at| at.elapsed() <= ScrollState::BURST_WINDOW)
    }

    pub(crate) fn pending_browser_wheel_timer(&self) -> Option<Duration> {
        if !self.input.browser_wheel_post_burst_pending {
            return None;
        }
        self.input
            .wheel_scroll
            .vertical
            .last_input_at
            .map(|at| ScrollState::BURST_WINDOW.saturating_sub(at.elapsed()))
    }

    pub(crate) fn process_browser_wheel_timers(&mut self) -> bool {
        if self.input.browser_wheel_post_burst_pending && !self.browser_wheel_burst_active() {
            self.input.browser_wheel_post_burst_pending = false;
            return true;
        }
        false
    }

    #[cfg(test)]
    pub fn scheduler_metrics(&self) -> crate::background_jobs::SchedulerMetricsSnapshot {
        self.job_scheduler.metrics_snapshot()
    }

    #[cfg(test)]
    pub fn preview_metrics(&self) -> crate::preview::PreviewMetricsSnapshot {
        self.preview.state.metrics.snapshot()
    }

    pub fn report_runtime_error(&mut self, context: &str, error: &anyhow::Error) {
        self.status = format!("{context}: {error}");
    }

    pub(crate) fn ffprobe_available(&mut self) -> bool {
        *self
            .preview
            .media
            .ffprobe_available
            .get_or_insert_with(|| crate::terminal_images::command_exists("ffprobe"))
    }

    pub(crate) fn media_ffmpeg_available(&mut self) -> bool {
        *self
            .preview
            .media
            .ffmpeg_available
            .get_or_insert_with(|| crate::terminal_images::command_exists("ffmpeg"))
    }

    #[cfg(test)]
    pub(crate) fn set_media_ffprobe_available_for_tests(&mut self, available: bool) {
        self.preview.media.ffprobe_available = Some(available);
    }

    #[cfg(test)]
    pub(crate) fn set_media_ffmpeg_available_for_tests(&mut self, available: bool) {
        self.preview.media.ffmpeg_available = Some(available);
    }
}

pub(super) fn detect_wheel_profile() -> WheelProfile {
    let term = env::var("TERM").unwrap_or_default().to_ascii_lowercase();
    let term_program = env::var("TERM_PROGRAM")
        .unwrap_or_default()
        .to_ascii_lowercase();

    let is_ghostty = term.contains("ghostty") || term_program.contains("ghostty");
    let is_alacritty = term.contains("alacritty")
        || term_program.contains("alacritty")
        || env::var_os("ALACRITTY_SOCKET").is_some();
    let is_vte = env::var_os("VTE_VERSION").is_some();
    let is_warp = term_program.contains("warp") || env::var_os("WARP_SESSION_ID").is_some();
    if is_ghostty || is_alacritty || is_vte || is_warp {
        WheelProfile::HighFrequency
    } else {
        WheelProfile::Default
    }
}
