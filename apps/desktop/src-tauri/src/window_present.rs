//! Decides when a Windows window that still has a taskbar button is actually
//! on screen, and brings that window back after a hidden or minimized start.

#[cfg(windows)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PxRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[cfg_attr(not(windows), allow(dead_code))]
const MIN_VISIBLE_WIDTH: i32 = 80;
#[cfg_attr(not(windows), allow(dead_code))]
const MIN_VISIBLE_HEIGHT: i32 = 40;

/// A minimized or hidden window can keep its taskbar button while the frame
/// itself is off every monitor. Recenter only when there is no usable overlap.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn should_recenter(window: PxRect, monitors: &[PxRect]) -> bool {
    if window.width <= 0 || window.height <= 0 {
        return true;
    }
    if monitors.is_empty() {
        return false;
    }
    !monitors.iter().any(|monitor| {
        overlap_len(window.x, window.width, monitor.x, monitor.width) >= MIN_VISIBLE_WIDTH
            && overlap_len(window.y, window.height, monitor.y, monitor.height) >= MIN_VISIBLE_HEIGHT
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn centered_origin(window: PxRect, work_area: PxRect) -> (i32, i32) {
    (
        work_area.x + (work_area.width - window.width) / 2,
        work_area.y + (work_area.height - window.height) / 2,
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
fn overlap_len(origin: i32, length: i32, other_origin: i32, other_length: i32) -> i32 {
    let start = origin.max(other_origin);
    let end = (origin.saturating_add(length)).min(other_origin.saturating_add(other_length));
    end.saturating_sub(start).max(0)
}

static WINDOW_GENERATION: AtomicU64 = AtomicU64::new(0);
#[cfg_attr(not(windows), allow(dead_code))]
static NUDGED_GENERATION: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
static PRESENTING: AtomicBool = AtomicBool::new(false);

pub(crate) fn begin_window() -> u64 {
    WINDOW_GENERATION.fetch_add(1, Ordering::AcqRel) + 1
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn current_generation() -> u64 {
    WINDOW_GENERATION.load(Ordering::Acquire)
}

/// The WebView2 surface created while the window is hidden keeps a zero
/// controller size until a real resize. Nudge once per created window.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn claim_surface_nudge(generation: u64) -> bool {
    NUDGED_GENERATION.swap(generation, Ordering::AcqRel) != generation
}

#[cfg(windows)]
pub(crate) fn schedule_windows_present(window: &tauri::WebviewWindow) {
    use std::time::Duration;

    let generation = current_generation();
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if generation != current_generation() {
            return;
        }
        let presented = window.clone();
        let _ = window.run_on_main_thread(move || {
            if generation != current_generation() {
                return;
            }
            present_on_ui_thread(&presented, generation);
        });
    });
}

#[cfg(windows)]
pub(crate) fn apply_rounded_corners(window: &tauri::WebviewWindow) {
    use std::ffi::c_void;
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
        DWM_WINDOW_CORNER_PREFERENCE,
    };

    let Ok(hwnd) = hwnd_of(window) else {
        return;
    };
    let preference: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
    let hr = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&preference as *const DWM_WINDOW_CORNER_PREFERENCE).cast::<c_void>(),
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
    if hr < 0 {
        tracing::debug!(
            hresult = format_args!("0x{:08x}", hr as u32),
            "skipping Windows 11 rounded corners"
        );
    }
}

#[cfg(windows)]
pub(crate) fn restore_if_minimized(window: &tauri::WebviewWindow) {
    if window.is_minimized().unwrap_or(false) {
        present_on_ui_thread(window, current_generation());
    }
}

#[cfg(windows)]
fn present_on_ui_thread(window: &tauri::WebviewWindow, generation: u64) {
    if PRESENTING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _guard = PresentGuard;
    if let Err(error) = restore_and_foreground(window) {
        tracing::warn!(%error, "failed to restore the main window");
    }
    // WebviewWindow is the window and its single webview; Tauri 2.12 has no
    // separate get_webview on it.
    if let Err(error) = window.show() {
        tracing::warn!(%error, "failed to show the main webview");
    }
    if let Err(error) = move_on_screen(window) {
        tracing::warn!(%error, "failed to move the main window back on screen");
    }
    if claim_surface_nudge(generation) {
        if let Err(error) = nudge_surface(window) {
            tracing::warn!(%error, "failed to refresh the main webview surface");
        }
    }
}

#[cfg(windows)]
struct PresentGuard;

#[cfg(windows)]
impl Drop for PresentGuard {
    fn drop(&mut self) {
        PRESENTING.store(false, Ordering::Release);
    }
}

#[cfg(windows)]
fn restore_and_foreground(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    use windows_sys::Win32::{
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
            SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
        },
    };

    let hwnd = hwnd_of(window)?;
    unsafe {
        let foreground = GetForegroundWindow();
        let foreground_thread = GetWindowThreadProcessId(foreground, std::ptr::null_mut());
        let current_thread = GetCurrentThreadId();
        let attached = foreground_thread != 0
            && foreground_thread != current_thread
            && AttachThreadInput(current_thread, foreground_thread, 1) != 0;
        let command = if IsIconic(hwnd) != 0 {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        let _ = ShowWindow(hwnd, command);
        let _ = SetForegroundWindow(hwnd);
        let _ = BringWindowToTop(hwnd);
        if attached {
            let _ = AttachThreadInput(current_thread, foreground_thread, 0);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn hwnd_of(window: &tauri::WebviewWindow) -> tauri::Result<windows_sys::Win32::Foundation::HWND> {
    Ok(window.hwnd()?.0 as windows_sys::Win32::Foundation::HWND)
}

#[cfg(windows)]
fn move_on_screen(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    use tauri::{PhysicalPosition, Position};

    let position = window.outer_position()?;
    let size = window.outer_size()?;
    let frame = PxRect {
        x: position.x,
        y: position.y,
        width: i32::try_from(size.width).unwrap_or(i32::MAX),
        height: i32::try_from(size.height).unwrap_or(i32::MAX),
    };
    let Some(primary) = window.primary_monitor()? else {
        return Ok(());
    };
    let work = primary.work_area();
    let work_area = PxRect {
        x: work.position.x,
        y: work.position.y,
        width: i32::try_from(work.size.width).unwrap_or(i32::MAX),
        height: i32::try_from(work.size.height).unwrap_or(i32::MAX),
    };
    let monitors = window
        .available_monitors()?
        .into_iter()
        .map(|monitor| {
            let area = monitor.work_area();
            PxRect {
                x: area.position.x,
                y: area.position.y,
                width: i32::try_from(area.size.width).unwrap_or(i32::MAX),
                height: i32::try_from(area.size.height).unwrap_or(i32::MAX),
            }
        })
        .collect::<Vec<_>>();
    if !should_recenter(frame, &monitors) {
        return Ok(());
    }
    let (x, y) = centered_origin(frame, work_area);
    window.set_position(Position::Physical(PhysicalPosition::new(x, y)))
}

#[cfg(windows)]
fn nudge_surface(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    use tauri::{PhysicalSize, Size};

    let size = window.inner_size()?;
    let width = size.width.max(1);
    let height = size.height.max(1);
    window.set_size(Size::Physical(PhysicalSize::new(
        width,
        height.saturating_add(1),
    )))?;
    window.set_size(Size::Physical(PhysicalSize::new(width, height)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> PxRect {
        PxRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn keeps_a_window_that_is_usable_on_its_monitor() {
        let window = rect(100, 80, 820, 558);
        let monitors = [rect(0, 0, 1920, 1080)];
        assert!(!should_recenter(window, &monitors));
    }

    #[test]
    fn recenters_a_window_that_only_leaves_a_sliver_on_screen() {
        let window = rect(-800, 100, 820, 558);
        let monitors = [rect(0, 0, 1920, 1080)];
        assert!(should_recenter(window, &monitors));
    }

    #[test]
    fn recenters_a_window_that_misses_every_monitor() {
        let window = rect(-2000, -1000, 820, 558);
        let monitors = [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
        assert!(should_recenter(window, &monitors));
    }

    #[test]
    fn keeps_the_current_position_when_no_monitor_can_be_queried() {
        assert!(!should_recenter(rect(0, 0, 820, 558), &[]));
    }

    #[test]
    fn recenters_a_zero_sized_window() {
        assert!(should_recenter(rect(0, 0, 0, 0), &[rect(0, 0, 1920, 1080)]));
    }

    #[test]
    fn centers_within_the_work_area() {
        assert_eq!(
            centered_origin(rect(0, 0, 820, 558), rect(0, 40, 1920, 1040)),
            (550, 281)
        );
    }

    #[test]
    fn nudges_the_webview_surface_once_for_each_created_window() {
        let first = begin_window();
        let second = begin_window();
        assert!(claim_surface_nudge(second));
        assert!(!claim_surface_nudge(second));
        assert!(claim_surface_nudge(first));
    }
}
