//! Self-hosted Aliyun OSS updater with minisign verification (compatible with `latest.json`
//! and `portable-latest.json`).
mod replacement;

#[cfg(any(target_os = "windows", test))]
use std::io::Read;
use std::{
    collections::BTreeMap,
    io::Cursor,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use cursor_server::network::NetworkClients;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

pub const MACOS_UPDATE_ENDPOINT: &str =
    "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/latest.json";
pub const PORTABLE_UPDATE_ENDPOINT: &str =
    "https://cursor-byok.oss-cn-guangzhou.aliyuncs.com/portable-latest.json";
pub const UPDATER_PUBLIC_KEY_BASE64: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDI3MDc3MjlERDc3QzJGMTcKUldRWEwzelhuWElISjVEOVoxdTk3T25QNWJQeHg0QnNpcnltYTRnZ0pJM20rb0FGbzBXNXVGTHIK";

#[cfg(any(target_os = "windows", test))]
const WINDOWS_PAYLOAD_NAME: &str = "cursor-byok-desktop.exe";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableUpdate {
    pub version: String,
    pub notes: Option<String>,
    pub download_url: String,
    pub signature: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateProgress {
    pub downloaded: u64,
    pub total: Option<u64>,
}

#[derive(Deserialize)]
struct UpdateManifest {
    version: String,
    notes: Option<String>,
    platforms: BTreeMap<String, PlatformEntry>,
}

#[derive(Deserialize)]
struct PlatformEntry {
    url: String,
    signature: String,
}

pub fn run_replacement_if_requested() -> Option<ExitCode> {
    #[cfg(windows)]
    {
        match replacement::request_from_args() {
            Ok(Some(request)) => return Some(replacement::run(request)),
            Ok(None) => {}
            Err(error) => {
                eprintln!("invalid portable update replacement request: {error}");
                return Some(ExitCode::FAILURE);
            }
        }
    }
    None
}

pub fn signal_ready_if_requested() -> std::io::Result<()> {
    #[cfg(windows)]
    if let Some(path) = replacement::ready_marker_from_args() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, b"ready")?;
    }
    Ok(())
}

pub fn current_platform_key() -> Option<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some((MACOS_UPDATE_ENDPOINT, "darwin-aarch64")),
        ("macos", "x86_64") => Some((MACOS_UPDATE_ENDPOINT, "darwin-x86_64")),
        ("windows", "x86_64") => Some((PORTABLE_UPDATE_ENDPOINT, "windows-x86_64")),
        _ => None,
    }
}

fn semver_tuple(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (semver_tuple(current), semver_tuple(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

pub async fn check_for_update(clients: &NetworkClients) -> Result<Option<AvailableUpdate>, String> {
    let Some((endpoint, platform_key)) = current_platform_key() else {
        return Ok(None);
    };
    let client = clients
        .default_client()
        .await
        .map_err(|error| format!("failed to build HTTP client: {error}"))?;
    let response = client
        .get(endpoint)
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .send()
        .await
        .map_err(|error| format!("failed to fetch update manifest: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("update server returned HTTP {}", response.status()));
    }
    let manifest: UpdateManifest = response
        .json()
        .await
        .map_err(|error| format!("invalid update manifest JSON: {error}"))?;
    if !is_newer_version(env!("CARGO_PKG_VERSION"), &manifest.version) {
        return Ok(None);
    }
    let Some(entry) = manifest.platforms.get(platform_key) else {
        return Ok(None);
    };
    Ok(Some(AvailableUpdate {
        version: manifest.version,
        notes: manifest.notes,
        download_url: entry.url.clone(),
        signature: entry.signature.clone(),
    }))
}

pub fn verify_minisign_payload(bytes: &[u8], signature_b64: &str) -> Result<(), String> {
    let pubkey_raw = STANDARD
        .decode(UPDATER_PUBLIC_KEY_BASE64.trim())
        .map_err(|error| format!("invalid embedded updater public key base64: {error}"))?;
    let pubkey_str = std::str::from_utf8(&pubkey_raw)
        .map_err(|error| format!("invalid updater public key UTF-8: {error}"))?;
    let pubkey = minisign_verify::PublicKey::decode(pubkey_str)
        .map_err(|error| format!("invalid minisign public key: {error}"))?;

    let sig_decoded = STANDARD
        .decode(signature_b64.trim())
        .ok()
        .and_then(|raw| String::from_utf8(raw).ok())
        .unwrap_or_else(|| signature_b64.trim().to_owned());
    let signature = minisign_verify::Signature::decode(&sig_decoded)
        .map_err(|error| format!("invalid minisign signature encoding: {error}"))?;

    pubkey
        .verify(bytes, &signature, false)
        .map_err(|error| format!("update signature verification failed: {error}"))
}

pub async fn download_and_verify(
    clients: &NetworkClients,
    update: &AvailableUpdate,
    mut on_progress: impl FnMut(UpdateProgress) + Send,
) -> Result<Vec<u8>, String> {
    let client = clients
        .default_client()
        .await
        .map_err(|error| format!("failed to build HTTP client: {error}"))?;
    let response = client
        .get(&update.download_url)
        .send()
        .await
        .map_err(|error| format!("failed to download update archive: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("update download HTTP {}", response.status()));
    }
    let total = response.content_length();
    let mut downloaded = 0_u64;
    let mut payload = Vec::with_capacity(total.unwrap_or(16 * 1024 * 1024) as usize);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| format!("download interrupted: {error}"))?;
        downloaded += chunk.len() as u64;
        payload.extend_from_slice(&chunk);
        on_progress(UpdateProgress { downloaded, total });
    }
    verify_minisign_payload(&payload, &update.signature)?;
    Ok(payload)
}

/// Applies the verified archive and prepares the relaunch command.
/// On macOS: replaces the running `.app` bundle and spawns `open -n <app>`.
/// On Windows: stages the `.exe` and launches the handshake replacement helper.
pub async fn stage_and_spawn_relaunch(verified_archive: &[u8]) -> Result<Option<PathBuf>, String> {
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe()
            .map_err(|error| format!("cannot locate running executable: {error}"))?;
        let app_bundle = macos_app_bundle_from_exe(&exe).ok_or_else(|| {
            "running outside a macOS .app bundle; cannot replace in-place".to_owned()
        })?;
        let parent = app_bundle
            .parent()
            .ok_or_else(|| "macOS .app bundle has no parent directory".to_owned())?;
        let temp_dir = tempfile::Builder::new()
            .prefix(".cursor-byok-update-")
            .tempdir_in(parent)
            .map_err(|error| format!("application directory is not writable: {error}"))?;

        let gz = flate2::read::GzDecoder::new(Cursor::new(verified_archive));
        let mut archive = tar::Archive::new(gz);
        archive
            .unpack(temp_dir.path())
            .map_err(|error| format!("failed to unpack macOS update archive: {error}"))?;

        let staged_app = std::fs::read_dir(temp_dir.path())
            .map_err(|error| format!("failed to read extracted update dir: {error}"))?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("app"))
            .ok_or_else(|| "macOS update archive contains no .app bundle".to_owned())?;

        let backup = parent.join(".Cursor BYOK.app.old");
        let _ = std::fs::remove_dir_all(&backup);
        std::fs::rename(&app_bundle, &backup)
            .map_err(|error| format!("failed to move current .app aside: {error}"))?;
        if let Err(error) = std::fs::rename(&staged_app, &app_bundle) {
            let _ = std::fs::rename(&backup, &app_bundle);
            return Err(format!("failed to activate updated .app bundle: {error}"));
        }
        let _ = std::fs::remove_dir_all(&backup);
        Ok(Some(app_bundle))
    }

    #[cfg(target_os = "windows")]
    {
        let target = std::env::current_exe()
            .map_err(|error| format!("failed to locate the running executable: {error}"))?;
        ensure_target_writable(&target)
            .map_err(|error| format!("the application directory is not writable: {error}"))?;
        let payload = extract_windows_payload(verified_archive)?;
        let staged = stage_windows_payload(&target, &payload)
            .map_err(|error| format!("failed to stage the update: {error}"))?;
        let handshake = staged.with_extension("started");
        let _ = std::fs::remove_file(&handshake);
        let mut child = Command::new(&staged)
            .arg("--apply-portable-update")
            .arg("--update-target")
            .arg(&target)
            .arg("--update-wait-pid")
            .arg(std::process::id().to_string())
            .arg("--update-handshake")
            .arg(&handshake)
            .spawn()
            .map_err(|error| format!("failed to start the update replacement process: {error}"))?;
        wait_for_replacement_start(&mut child, &handshake).await?;
        Ok(None)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = verified_archive;
        Err("in-app updates are only supported on macOS and Windows".into())
    }
}

pub fn relaunch_macos_bundle(app_bundle: &Path) {
    let _ = Command::new("open").arg("-n").arg(app_bundle).spawn();
}

#[cfg(target_os = "macos")]
fn macos_app_bundle_from_exe(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let bundle = contents_dir.parent()?;
    if bundle.extension()?.to_str()? != "app" {
        return None;
    }
    Some(bundle.to_path_buf())
}

#[cfg(any(target_os = "windows", test))]
fn extract_windows_payload(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("failed to open ZIP: {error}"))?;
    if archive.len() != 3 {
        return Err("archive must contain the executable and both license notices".into());
    }
    for name in ["LICENSE", "THIRD-PARTY-LICENSES.md"] {
        let notice = archive
            .by_name(name)
            .map_err(|error| format!("missing license notice {name}: {error}"))?;
        if notice.is_dir() {
            return Err(format!("license notice {name} must be a file"));
        }
    }
    let mut entry = archive
        .by_name(WINDOWS_PAYLOAD_NAME)
        .map_err(|error| format!("failed to read executable: {error}"))?;
    if entry.is_dir() {
        return Err("executable must be a file".into());
    }
    let mut payload = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut payload)
        .map_err(|error| format!("failed to extract executable: {error}"))?;
    if payload.len() < 2 || &payload[..2] != b"MZ" {
        return Err("payload is not a Windows executable".into());
    }
    Ok(payload)
}

#[cfg(target_os = "windows")]
fn ensure_target_writable(target: &Path) -> std::io::Result<()> {
    use std::{fs::OpenOptions, io::Write};
    let parent = target
        .parent()
        .ok_or_else(|| std::io::Error::other("application executable has no parent directory"))?;
    let probe = parent.join(format!(
        ".cursor-byok-update-write-test-{}",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    file.write_all(b"test")?;
    drop(file);
    std::fs::remove_file(probe)
}

#[cfg(target_os = "windows")]
fn stage_windows_payload(target: &Path, payload: &[u8]) -> std::io::Result<PathBuf> {
    let directory = tempfile::Builder::new()
        .prefix("cursor-byok-portable-update-")
        .tempdir()?;
    let name = target
        .file_name()
        .ok_or_else(|| std::io::Error::other("application executable has no file name"))?;
    let path = directory.path().join(name);
    std::fs::write(&path, payload)?;
    let _ = directory.keep();
    Ok(path)
}

#[cfg(target_os = "windows")]
async fn wait_for_replacement_start(
    child: &mut std::process::Child,
    handshake: &Path,
) -> Result<(), String> {
    let wait = async {
        loop {
            if handshake.is_file() {
                return Ok(());
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("failed to inspect replacement process: {error}"))?
            {
                return Err(format!(
                    "update replacement process exited before it was ready: {status}"
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    let result = match tokio::time::timeout(std::time::Duration::from_secs(5), wait).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("update replacement process did not become ready".into());
        }
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn update_zip(name: &str, payload: &[u8], include_notices: bool) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        {
            let mut archive = zip::ZipWriter::new(&mut bytes);
            archive
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(payload).unwrap();
            if include_notices {
                for notice in ["LICENSE", "THIRD-PARTY-LICENSES.md"] {
                    archive
                        .start_file(notice, zip::write::SimpleFileOptions::default())
                        .unwrap();
                    archive.write_all(b"MIT License").unwrap();
                }
            }
            archive.finish().unwrap();
        }
        bytes.into_inner()
    }

    #[test]
    fn embedded_minisign_public_key_decodes() {
        let raw = STANDARD.decode(UPDATER_PUBLIC_KEY_BASE64.trim()).unwrap();
        let text = std::str::from_utf8(&raw).unwrap();
        minisign_verify::PublicKey::decode(text).unwrap();
    }

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("1.5.1", "1.5.2"));
        assert!(is_newer_version("1.5.2", "2.0.0"));
        assert!(!is_newer_version("1.5.2", "1.5.2"));
        assert!(!is_newer_version("1.5.2", "1.4.9"));
    }

    #[test]
    fn extracts_the_single_expected_windows_executable() {
        let bytes = update_zip(WINDOWS_PAYLOAD_NAME, b"MZpayload", true);
        assert_eq!(extract_windows_payload(&bytes).unwrap(), b"MZpayload");
    }

    #[test]
    fn rejects_unexpected_or_non_executable_payloads() {
        let wrong_name = update_zip("other.exe", b"MZpayload", true);
        assert!(extract_windows_payload(&wrong_name).is_err());
        let wrong_content = update_zip(WINDOWS_PAYLOAD_NAME, b"not an executable", true);
        assert!(extract_windows_payload(&wrong_content).is_err());
    }
}
