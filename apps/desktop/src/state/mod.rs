//! Foreground reactive GPUI state entities for server snapshots and self-updates.
pub mod app_state;
pub mod update_state;

pub use app_state::{ActiveRoute, AppState, QuickRangePreset, TimeRangePreset};
pub use update_state::UpdateState;
