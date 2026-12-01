//! Switches macOS `NSApplicationActivationPolicy` between `Regular` (Dock icon visible)
//! and `Accessory` (menu-bar tray background mode).

pub fn set_dock_icon_visible(visible: bool, window_currently_open: bool) {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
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
