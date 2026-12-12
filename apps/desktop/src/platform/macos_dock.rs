//! Switches macOS `NSApplicationActivationPolicy` between `Regular` (Dock icon visible)
//! and `Accessory` (menu-bar tray background mode).

#[cfg(target_os = "macos")]
const MACOS_ICON_ICNS: &[u8] = include_bytes!("../../icons/icon.icns");

pub fn set_dock_icon_visible(visible: bool, window_currently_open: bool) {
    #[cfg(target_os = "macos")]
    {
        use std::sync::Once;

        use objc2::{AnyThread, MainThreadMarker};
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSImage};
        use objc2_foundation::NSData;

        static INIT_ICON: Once = Once::new();

        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        INIT_ICON.call_once(|| {
            let in_app_bundle = std::env::current_exe()
                .ok()
                .is_some_and(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"));
            if !in_app_bundle {
                let data = NSData::with_bytes(MACOS_ICON_ICNS);
                if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
                    unsafe { app.setApplicationIconImage(Some(&image)) };
                }
            }
        });
        if visible || window_currently_open {
            let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        } else {
            app.hide(None);
            let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (visible, window_currently_open);
    }
}
