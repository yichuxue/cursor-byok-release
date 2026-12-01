//! OS login autostart registration (`--autostart`).
use auto_launch::{AutoLaunch, AutoLaunchBuilder, MacOSLaunchMode};

pub const AUTOSTART_ARG: &str = "--autostart";

fn build_launcher() -> Result<AutoLaunch, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("cannot resolve executable path: {error}"))?;
    let app_path = resolve_launch_path(&exe);
    let mut builder = AutoLaunchBuilder::new();
    builder.set_app_name("Cursor BYOK");
    builder.set_app_path(&app_path);
    builder.set_macos_launch_mode(MacOSLaunchMode::LaunchAgent);
    builder.set_args(&[AUTOSTART_ARG]);
    builder
        .build()
        .map_err(|error| format!("cannot configure autostart: {error}"))
}

fn resolve_launch_path(exe: &std::path::Path) -> String {
    #[cfg(target_os = "macos")]
    if let Some(macos_dir) = exe.parent()
        && macos_dir.file_name().and_then(|s| s.to_str()) == Some("MacOS")
        && let Some(contents) = macos_dir.parent()
        && contents.file_name().and_then(|s| s.to_str()) == Some("Contents")
        && let Some(bundle) = contents.parent()
        && bundle.extension().and_then(|s| s.to_str()) == Some("app")
    {
        return bundle.to_string_lossy().into_owned();
    }
    exe.to_string_lossy().into_owned()
}

pub fn is_enabled() -> bool {
    build_launcher()
        .and_then(|launcher| launcher.is_enabled().map_err(|e| e.to_string()))
        .unwrap_or(false)
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let launcher = build_launcher()?;
    if enabled {
        launcher
            .enable()
            .map_err(|error| format!("failed to enable autostart: {error}"))
    } else if launcher.is_enabled().unwrap_or(false) {
        launcher
            .disable()
            .map_err(|error| format!("failed to disable autostart: {error}"))
    } else {
        Ok(())
    }
}
