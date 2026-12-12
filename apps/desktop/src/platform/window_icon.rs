//! Applies the embedded application icon to native GPUI top-level windows.
//!
//! GPUI does not expose a window-icon field on `WindowOptions`, and on Windows its
//! registered `WNDCLASSEXW` leaves `hIcon` unset unless populated from Win32 APIs.
//! Setting both class icons (`GCLP_HICON` / `GCLP_HICONSM`) and window icons
//! (`WM_SETICON` for `ICON_BIG` and `ICON_SMALL`) ensures the Windows taskbar
//! button, Alt+Tab switcher, and titlebar system menu always show the Cursor BYOK icon.

#[cfg(any(target_os = "windows", test))]
const ICON_ICO: &[u8] = include_bytes!("../../icons/icon.ico");

pub fn apply_window_icon(window: &gpui::Window) {
    #[cfg(target_os = "windows")]
    {
        windows_impl::apply(window);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
    }
}

/// Selects the raw `RT_ICON` payload from an `.ico` archive that best matches
/// `target_px`: prefers the smallest frame with `width >= target_px`, falling
/// back to the largest frame in the file.
#[cfg(any(target_os = "windows", test))]
fn select_ico_frame(ico: &[u8], target_px: u32) -> Option<&[u8]> {
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let icon_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
    if reserved != 0 || icon_type != 1 || count == 0 || ico.len() < 6 + count * 16 {
        return None;
    }

    let mut best_ge: Option<(u32, &[u8])> = None;
    let mut largest: Option<(u32, &[u8])> = None;

    for index in 0..count {
        let entry = &ico[6 + index * 16..6 + (index + 1) * 16];
        let width = match entry[0] {
            0 => 256_u32,
            w => u32::from(w),
        };
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let end = offset.checked_add(size)?;
        if size == 0 || end > ico.len() {
            continue;
        }
        let payload = &ico[offset..end];

        if width >= target_px && best_ge.is_none_or(|(best_w, _)| width < best_w) {
            best_ge = Some((width, payload));
        }
        if largest.is_none_or(|(max_w, _)| width > max_w) {
            largest = Some((width, payload));
        }
    }

    best_ge.or(largest).map(|(_, payload)| payload)
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::sync::OnceLock;

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::{
        Foundation::HWND,
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateIconFromResourceEx, GCLP_HICON, GCLP_HICONSM, GetSystemMetrics, HICON, ICON_BIG,
            ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, LoadImageW, SM_CXICON, SM_CXSMICON,
            SM_CYICON, SM_CYSMICON, SendMessageW, SetClassLongPtrW, WM_SETICON,
        },
    };

    use super::{ICON_ICO, select_ico_frame};

    const ICON_RESOURCE_VERSION: u32 = 0x0003_0000;
    const PE_APP_ICON_ID: usize = 1;

    static CACHED_ICONS: OnceLock<(isize, isize)> = OnceLock::new();

    pub fn apply(window: &gpui::Window) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd = win32.hwnd.get() as HWND;
        if hwnd.is_null() {
            return;
        }

        let &(big, small) = CACHED_ICONS.get_or_init(|| unsafe {
            let big_w = GetSystemMetrics(SM_CXICON).max(32);
            let big_h = GetSystemMetrics(SM_CYICON).max(32);
            let small_w = GetSystemMetrics(SM_CXSMICON).max(16);
            let small_h = GetSystemMetrics(SM_CYSMICON).max(16);
            (
                load_icon(big_w, big_h) as isize,
                load_icon(small_w, small_h) as isize,
            )
        });

        unsafe {
            if big != 0 {
                SetClassLongPtrW(hwnd, GCLP_HICON, big);
                SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, big);
            }
            if small != 0 {
                SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small);
            }
        }
    }

    unsafe fn load_icon(width: i32, height: i32) -> HICON {
        // Prefer PE RT_GROUP_ICON #1 when stamped into the release executable.
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        if !module.is_null() {
            let loaded = unsafe {
                LoadImageW(
                    module,
                    PE_APP_ICON_ID as *const u16,
                    IMAGE_ICON,
                    width,
                    height,
                    LR_DEFAULTCOLOR | LR_SHARED,
                )
            };
            if !loaded.is_null() {
                return loaded;
            }
        }

        // Fallback for `cargo run` / un-stamped binaries: create HICON directly from embedded .ico bytes.
        let target_px = width.max(height).max(16) as u32;
        let Some(frame) = select_ico_frame(ICON_ICO, target_px) else {
            return std::ptr::null_mut();
        };
        unsafe {
            CreateIconFromResourceEx(
                frame.as_ptr(),
                frame.len() as u32,
                1,
                ICON_RESOURCE_VERSION,
                width,
                height,
                LR_DEFAULTCOLOR,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_best_matching_frame_from_bundled_ico() {
        let small = select_ico_frame(ICON_ICO, 16).expect("16px frame");
        let regular = select_ico_frame(ICON_ICO, 32).expect("32px frame");
        let hidpi = select_ico_frame(ICON_ICO, 40).expect("48px frame for 125% DPI");
        let jumbo = select_ico_frame(ICON_ICO, 256).expect("256px PNG frame");
        let oversized = select_ico_frame(ICON_ICO, 512).expect("fallback to largest frame");

        assert_eq!(small.len(), 764);
        assert_eq!(regular.len(), 1655);
        assert_eq!(hidpi.len(), 2516);
        assert_eq!(jumbo.len(), 11170);
        assert_eq!(oversized, jumbo);
        assert!(jumbo.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn rejects_malformed_ico_headers() {
        assert!(select_ico_frame(&[], 32).is_none());
        assert!(select_ico_frame(&[0, 0, 2, 0, 1, 0], 32).is_none());
        assert!(select_ico_frame(&[0, 0, 1, 0, 3, 0], 32).is_none());
    }
}
