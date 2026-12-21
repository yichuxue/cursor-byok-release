//! Quits Cursor so a freshly written proxy setting applies at once.
//!
//! This is an accelerator, never a requirement: a failed probe or kill is
//! reported as `false` and takeover continues, because Cursor reads the
//! setting again the next time it starts.

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Output;

use super::Result;
use tokio::process::Command;

/// `CREATE_NO_WINDOW`, so a probed process does not flash a console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

/// Ends a running Cursor. `Ok(false)` means there was none to end.
pub async fn terminate_cursor() -> Result<bool> {
    terminate_platform_cursor().await
}

/// Reports whether the Cursor desktop process is currently running:
/// `"running"`, `"stopped"`, or `"unknown"`.
pub async fn cursor_app_state() -> String {
    probe_platform_cursor().await.to_owned()
}

#[cfg(target_os = "macos")]
async fn probe_platform_cursor() -> &'static str {
    probe_unix_process("Cursor").await
}

#[cfg(target_os = "linux")]
async fn probe_platform_cursor() -> &'static str {
    match (
        probe_unix_process("cursor").await,
        probe_unix_process("Cursor").await,
    ) {
        ("running", _) | (_, "running") => "running",
        ("stopped", "stopped") => "stopped",
        _ => "unknown",
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn probe_unix_process(name: &str) -> &'static str {
    let Ok(listed) = Command::new("pgrep").args(["-x", name]).output().await else {
        return "unknown";
    };
    if listed.status.success() {
        "running"
    } else if listed.status.code() == Some(NO_MATCH_EXIT) {
        "stopped"
    } else {
        "unknown"
    }
}

#[cfg(windows)]
async fn probe_platform_cursor() -> &'static str {
    let mut list = Command::new("tasklist");
    hide_console(&mut list);
    let Ok(processes) = list
        .args(["/FI", "IMAGENAME eq Cursor.exe", "/NH", "/FO", "CSV"])
        .output()
        .await
    else {
        return "unknown";
    };
    if !processes.status.success() {
        return "unknown";
    }
    if String::from_utf8_lossy(&processes.stdout)
        .to_ascii_lowercase()
        .contains("cursor.exe")
    {
        "running"
    } else {
        "stopped"
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
async fn probe_platform_cursor() -> &'static str {
    "unknown"
}

#[cfg(target_os = "macos")]
async fn terminate_platform_cursor() -> Result<bool> {
    terminate_unix_process("Cursor").await
}

#[cfg(target_os = "linux")]
async fn terminate_platform_cursor() -> Result<bool> {
    let lower = terminate_unix_process("cursor").await?;
    let upper = terminate_unix_process("Cursor").await?;
    Ok(lower || upper)
}

/// `pgrep`/`pkill` exit code for "no process matched".
#[cfg(any(target_os = "macos", target_os = "linux"))]
const NO_MATCH_EXIT: i32 = 1;

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn terminate_unix_process(name: &str) -> Result<bool> {
    let listed: Output = Command::new("pgrep").args(["-x", name]).output().await?;
    if !listed.status.success() {
        return match listed.status.code() {
            Some(NO_MATCH_EXIT) => Ok(false),
            _ => Err(super::Error::Process(format!(
                "could not inspect the {name} process"
            ))),
        };
    }
    let killed = Command::new("pkill").args(["-x", name]).status().await?;
    if killed.success() || killed.code() == Some(NO_MATCH_EXIT) {
        Ok(true)
    } else {
        Err(super::Error::Process(format!(
            "could not terminate the {name} process"
        )))
    }
}

#[cfg(windows)]
async fn terminate_platform_cursor() -> Result<bool> {
    let mut list = Command::new("tasklist");
    hide_console(&mut list);
    let processes = list
        .args(["/FI", "IMAGENAME eq Cursor.exe", "/NH", "/FO", "CSV"])
        .output()
        .await?;
    if !processes.status.success() {
        return Err(super::Error::Process(
            "could not inspect the Cursor.exe process".into(),
        ));
    }
    if !String::from_utf8_lossy(&processes.stdout)
        .to_ascii_lowercase()
        .contains("cursor.exe")
    {
        return Ok(false);
    }
    let mut kill = Command::new("taskkill");
    hide_console(&mut kill);
    let killed = kill
        .args(["/F", "/T", "/IM", "Cursor.exe"])
        .status()
        .await?;
    if killed.success() {
        Ok(true)
    } else {
        Err(super::Error::Process(
            "could not terminate the Cursor.exe process".into(),
        ))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
async fn terminate_platform_cursor() -> Result<bool> {
    Err(super::Error::Process(format!(
        "terminating Cursor is unsupported on {}",
        std::env::consts::OS
    )))
}
