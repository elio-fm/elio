mod actions;
mod coordination;
mod directory_counts;
mod job_results;
pub(crate) mod preview;
mod screen_regions;
mod scroll_position;
mod selection;
mod state;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use self::actions::open_with::FallbackOpenOutcome;
pub(crate) use self::coordination::{CoordinationState, PendingMutation};
#[cfg(test)]
pub(crate) use self::directory_counts::DIRECTORY_ITEM_COUNT_IDLE_DELAY;
#[cfg(test)]
pub(crate) use self::preview::HIGH_FREQUENCY_PREVIEW_REFRESH_DELAY;
pub use self::screen_regions::{
    CopyHit, DuplicateHit, EntryHit, GoToHit, OpenWithHit, PathHit, ScreenRegions, SearchHit,
    SearchScope, TabHit, ViewMetrics,
};
pub(crate) use self::screen_regions::{ScrollbarDrag, ScrollbarHit, ScrollbarTarget};
pub(crate) use self::scroll_position::scroll_top_for_cursor_with_override;
pub use self::state::App;
pub(crate) use self::state::{
    ClickState, NavigationRepeatKey, PendingTerminalTask, ScrollLane, ScrollState, WheelProfile,
    WheelTarget,
};
