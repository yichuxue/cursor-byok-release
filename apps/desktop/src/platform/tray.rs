//! System tray icon and menu (`tray-icon` + `muda`).
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
#[cfg(any(target_os = "windows", test))]
use tray_icon::{MouseButton, MouseButtonState};

const OPEN_ID: &str = "tray-open";
const QUIT_ID: &str = "tray-quit";

#[cfg(target_os = "macos")]
const TRAY_PNG: &[u8] = include_bytes!("../../icons/tray-macos.png");
#[cfg(not(target_os = "macos"))]
const TRAY_PNG: &[u8] = include_bytes!("../../icons/32x32.png");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    OpenWindow,
    Quit,
}

pub struct SystemTray {
    _tray: TrayIcon,
}

impl SystemTray {
    pub fn create() -> Result<Self, String> {
        let decoded = image::load_from_memory(TRAY_PNG)
            .map_err(|error| format!("failed to decode tray icon: {error}"))?
            .into_rgba8();
        let (width, height) = decoded.dimensions();
        let icon = Icon::from_rgba(decoded.into_raw(), width, height)
            .map_err(|error| format!("invalid tray RGBA icon: {error}"))?;

        let open = MenuItem::with_id(OPEN_ID, "打开 Cursor BYOK", true, None);
        let sep = PredefinedMenuItem::separator();
        let quit = MenuItem::with_id(QUIT_ID, "退出", true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &sep, &quit])
            .map_err(|error| format!("failed to build tray menu: {error}"))?;

        let builder = TrayIconBuilder::new()
            .with_tooltip("Cursor BYOK")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(cfg!(target_os = "macos"));
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(icon);
        let tray = builder
            .build()
            .map_err(|error| format!("failed to create system tray: {error}"))?;

        Ok(Self { _tray: tray })
    }
}

pub fn poll_tray_commands() -> Option<TrayCommand> {
    while let Ok(event) = MenuEvent::receiver().try_recv() {
        match event.id().as_ref() {
            OPEN_ID => return Some(TrayCommand::OpenWindow),
            QUIT_ID => return Some(TrayCommand::Quit),
            _ => {}
        }
    }
    while let Ok(event) = TrayIconEvent::receiver().try_recv() {
        if is_windows_tray_open_event(&event) {
            return Some(TrayCommand::OpenWindow);
        }
    }
    None
}

fn is_windows_tray_open_event(event: &TrayIconEvent) -> bool {
    #[cfg(target_os = "windows")]
    {
        tray_event_opens_window_on_windows(event)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = event;
        false
    }
}

#[cfg(any(target_os = "windows", test))]
fn tray_event_opens_window_on_windows(event: &TrayIconEvent) -> bool {
    matches!(
        event,
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        }
    )
}

#[cfg(test)]
mod tests {
    use tray_icon::{Rect, TrayIconId, dpi::PhysicalPosition};

    use super::*;

    #[test]
    fn windows_left_click_release_and_double_click_open_main_window() {
        let click_up = TrayIconEvent::Click {
            id: TrayIconId::new("tray"),
            position: PhysicalPosition::new(0.0, 0.0),
            rect: Rect::default(),
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
        };
        let click_down = TrayIconEvent::Click {
            id: TrayIconId::new("tray"),
            position: PhysicalPosition::new(0.0, 0.0),
            rect: Rect::default(),
            button: MouseButton::Left,
            button_state: MouseButtonState::Down,
        };
        let right_click = TrayIconEvent::Click {
            id: TrayIconId::new("tray"),
            position: PhysicalPosition::new(0.0, 0.0),
            rect: Rect::default(),
            button: MouseButton::Right,
            button_state: MouseButtonState::Up,
        };
        let double_click = TrayIconEvent::DoubleClick {
            id: TrayIconId::new("tray"),
            position: PhysicalPosition::new(0.0, 0.0),
            rect: Rect::default(),
            button: MouseButton::Left,
        };

        assert!(tray_event_opens_window_on_windows(&click_up));
        assert!(tray_event_opens_window_on_windows(&double_click));
        assert!(!tray_event_opens_window_on_windows(&click_down));
        assert!(!tray_event_opens_window_on_windows(&right_click));
    }
}
