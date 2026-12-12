//! Native OS integration: window management, system tray, single-instance lock,
//! login autostart, macOS Dock policy, and external terminal/URL launch.
pub mod autostart;
pub mod macos_dock;
pub mod single_instance;
pub mod terminal;
pub mod tray;
pub mod window;
pub mod window_icon;
