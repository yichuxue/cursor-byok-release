//! Multi-user Remote-SSH proxy automation for Cursor Remote-SSH and remote Agents daemons.
//!
//! Manages per-host `RemoteForward` + `SetEnv LC_CURSOR_BYOK=<client_id>:<tunnel_port>`
//! entries in `~/.ssh/config`, uploads the local MITM CA certificate into
//! `$HOME/.cursor-byok/clients/<client_id>.crt` on the remote Linux host, and installs
//! a hardened, non-interactive login profile block that exports proxy, CA, and
//! `NO_PROXY` environment variables only when this client's reverse tunnel is active.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use nsh_core::prelude::*;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::{Connection as _, Row as _, SqliteConnection, sqlite::SqliteConnectOptions};
use tokio::io::AsyncWriteExt as _;

use crate::error::{Error, Result};

use super::proxy::POSIX_NO_PROXY_SNIPPET;

const MANAGED_SSH_COMMENT: &str = "# cursor-byok-remote-proxy";
const LEGACY_SSH_COMMENT: &str = "# Cursor BYOK 远程代理";
const MANAGED_HOST_BLOCK_COMMENT: &str = "# cursor-byok-managed-host";
const MANAGED_ENV_KEY: &str = "LC_CURSOR_BYOK";
const PROBE_ENV_ARG: &str = "SetEnv=LC_CURSOR_BYOK_PROBE=1";
const PROFILE_START_MARKER: &str = "# >>> cursor-byok remote proxy >>>";
const PROFILE_END_MARKER: &str = "# <<< cursor-byok remote proxy <<<";
const TUNNEL_PORT_BASE: u32 = 20_000;
const TUNNEL_PORT_SPAN: u32 = 12_000;
const SSH_CONFIGURE_TIMEOUT: Duration = Duration::from_secs(20);
const SSH_REMOVE_TIMEOUT: Duration = Duration::from_secs(10);
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

static SSH_CONFIG_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Deterministic per-machine identity derived from the local CA certificate PEM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientIdentity {
    /// 12-character lowercase hex identifier for this local CA.
    pub client_id: String,
    /// Deterministic non-ephemeral loopback port on the remote host (`20000..32000`).
    pub tunnel_port: u16,
}

impl ClientIdentity {
    /// Derives a stable client identifier and remote tunnel port from `ca_pem`.
    pub fn from_ca_pem(ca_pem: &str) -> Result<Self> {
        let normalized = validate_and_normalize_ca_pem(ca_pem)?;
        let digest = Sha256::digest(normalized.as_bytes());
        let client_id = hex::encode(&digest[..6]);
        let raw = u32::from_be_bytes([digest[6], digest[7], digest[8], digest[9]]);
        let port_u32 = TUNNEL_PORT_BASE + (raw % TUNNEL_PORT_SPAN);
        let tunnel_port = u16::try_from(port_u32)
            .map_err(|_| Error::Config("remote ssh proxy unavailable".into()))?;
        Ok(Self {
            client_id,
            tunnel_port,
        })
    }
}

/// Configuration status of one SSH host alias from `~/.ssh/config`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, PropEnum)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSshStatusView {
    /// No Cursor BYOK `RemoteForward` or `LC_CURSOR_BYOK` entry is configured.
    Unconfigured,
    /// Forward port, tunnel port, and client CA identity all match the current proxy.
    Configured,
    /// Managed directives exist but reference a stale port, stale CA, or legacy layout.
    Outdated,
}

/// One configurable SSH host discovered in `~/.ssh/config`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsObject)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSshHostView {
    /// Concrete SSH `Host` alias from `~/.ssh/config`.
    pub alias: String,
    /// Optional `HostName` value declared for the host.
    pub hostname: Option<String>,
    /// Local target proxy port currently forwarded by managed directives, if any.
    pub forwarded_port: Option<u16>,
    /// Sync status against the active local proxy port and CA identity.
    pub status: RemoteSshStatusView,
    /// Whether this alias appears in Cursor's own Remote-SSH host history.
    pub cursor_used: bool,
}

/// Result of removing Cursor BYOK Remote-SSH configuration from a host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsObject)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSshRemoveResultView {
    /// SSH `Host` alias that was cleaned locally.
    pub alias: String,
    /// Whether remote certificate and profile cleanup also completed over SSH.
    pub remote_cleaned: bool,
}

/// Native Remote-SSH controller exposed to TSX via `cursor-byok/native`.
///
/// Decoupled from `CursorHarness`: reads the CA certificate and persisted
/// proxy port from the app's data directory (`~/.cursor-byok`), while also
/// accepting an explicit `proxy_port` passed from callers.
#[class]
pub struct RemoteSsh {
    ca_cert_path: PathBuf,
    harness_state_path: PathBuf,
}

impl std::fmt::Debug for RemoteSsh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteSsh")
            .field("ca_cert_path", &self.ca_cert_path)
            .field("harness_state_path", &self.harness_state_path)
            .finish()
    }
}

impl RemoteSsh {
    /// Constructs a `RemoteSsh` controller backed by explicit CA and harness-state paths.
    pub fn with_paths(ca_cert_path: PathBuf, harness_state_path: PathBuf) -> Self {
        Self {
            ca_cert_path,
            harness_state_path,
        }
    }
}

#[class]
impl RemoteSsh {
    /// Connects to the app's managed data directory (`ca/ca.crt` and `harness.json`).
    pub fn new() -> Result<Self, Error> {
        let data_dir = crate::storage::data_dir()?;
        Ok(Self::with_paths(
            data_dir.join("ca").join("ca.crt"),
            data_dir.join("harness.json"),
        ))
    }

    /// Lists configurable hosts in `~/.ssh/config`, sorted by status and Cursor usage.
    pub async fn list_hosts(
        this: Instance<Self>,
        expected_port: Option<u16>,
    ) -> Result<Vec<RemoteSshHostView>, Error> {
        let (ca_cert_path, harness_state_path) = this.with(|remote| {
            (
                remote.ca_cert_path.clone(),
                remote.harness_state_path.clone(),
            )
        });
        blocking(move || {
            let port = resolve_proxy_port(
                expected_port,
                &harness_state_path,
                PortRequirement::AnyRecorded,
            );
            list_hosts_for(Some(&ca_cert_path), port)
        })
        .await
        .map_err(|error| Error::Runtime(format!("remote SSH host scan failed: {error}")))?
    }

    /// Configures remote CA/profile routing over SSH and updates `~/.ssh/config`.
    pub async fn setup_host(
        this: Instance<Self>,
        alias: String,
        proxy_port: Option<u16>,
    ) -> Result<RemoteSshHostView, Error> {
        let (ca_cert_path, harness_state_path) = this.with(|remote| {
            (
                remote.ca_cert_path.clone(),
                remote.harness_state_path.clone(),
            )
        });
        let resolved_port =
            resolve_proxy_port(proxy_port, &harness_state_path, PortRequirement::ActiveOnly)
                .ok_or_else(|| Error::Config("remote ssh proxy unavailable".into()))?;
        let account_hash = active_cursor_account_hash().await;
        setup_host_for(
            &alias,
            resolved_port,
            &ca_cert_path,
            account_hash.as_deref(),
        )
        .await
    }

    /// Removes managed directives from `~/.ssh/config` and attempts remote cleanup.
    pub async fn remove_host(
        this: Instance<Self>,
        alias: String,
        expected_port: Option<u16>,
    ) -> Result<RemoteSshRemoveResultView, Error> {
        let (ca_cert_path, harness_state_path) = this.with(|remote| {
            (
                remote.ca_cert_path.clone(),
                remote.harness_state_path.clone(),
            )
        });
        let resolved_port = resolve_proxy_port(
            expected_port,
            &harness_state_path,
            PortRequirement::AnyRecorded,
        );
        let account_hash = active_cursor_account_hash().await;
        remove_host_for(
            &alias,
            Some(&ca_cert_path),
            resolved_port,
            account_hash.as_deref(),
        )
        .await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortRequirement {
    AnyRecorded,
    ActiveOnly,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedHarnessState {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    proxy_port: Option<u16>,
}

fn resolve_proxy_port(
    explicit_port: Option<u16>,
    harness_state_path: &Path,
    requirement: PortRequirement,
) -> Option<u16> {
    if let Some(port) = explicit_port.filter(|&port| port != 0) {
        return Some(port);
    }
    let text = fs::read_to_string(harness_state_path).ok()?;
    let state: PersistedHarnessState = serde_json::from_str(&text).ok()?;
    if requirement == PortRequirement::ActiveOnly && !state.enabled {
        return None;
    }
    state.proxy_port.filter(|&port| port != 0)
}

fn read_client_identity(ca_cert_path: Option<&Path>) -> Option<ClientIdentity> {
    let path = ca_cert_path?;
    let pem = fs::read_to_string(path).ok()?;
    match ClientIdentity::from_ca_pem(&pem) {
        Ok(identity) => Some(identity),
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "failed to derive Remote-SSH client identity from local CA");
            None
        }
    }
}

/// Lists configurable SSH hosts from `~/.ssh/config` against an optional CA certificate and proxy port.
pub fn list_hosts_for(
    ca_cert_path: Option<&Path>,
    expected_port: Option<u16>,
) -> Result<Vec<RemoteSshHostView>> {
    let client = read_client_identity(ca_cert_path);
    list_hosts(expected_port, client.as_ref())
}

/// Configures a remote Linux host using the CA certificate at `ca_cert_path` and local `proxy_port`.
pub async fn setup_host_for(
    alias: &str,
    proxy_port: u16,
    ca_cert_path: &Path,
    account_hash: Option<&str>,
) -> Result<RemoteSshHostView> {
    let ca_path = ca_cert_path.to_path_buf();
    let ca_pem = tokio::task::spawn_blocking(move || fs::read_to_string(&ca_path))
        .await
        .map_err(|error| Error::Runtime(format!("CA read failed: {error}")))?
        .map_err(|error| {
            tracing::warn!(%error, "local CA certificate unreadable during remote SSH setup");
            Error::Config("remote ssh proxy unavailable".into())
        })?;
    configure_host(alias, proxy_port, &ca_pem, account_hash).await
}

/// Removes local SSH config entries and cleans up per-client remote files on `alias`.
pub async fn remove_host_for(
    alias: &str,
    ca_cert_path: Option<&Path>,
    expected_port: Option<u16>,
    account_hash: Option<&str>,
) -> Result<RemoteSshRemoveResultView> {
    let client = match ca_cert_path {
        Some(path) => {
            let ca_path = path.to_path_buf();
            tokio::task::spawn_blocking(move || read_client_identity(Some(&ca_path)))
                .await
                .unwrap_or(None)
        }
        None => None,
    };
    remove_host(alias, expected_port, client.as_ref(), account_hash).await
}

fn is_lower_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_and_normalize_ca_pem(ca_pem: &str) -> Result<String> {
    let trimmed = ca_pem.trim();
    if !trimmed.starts_with("-----BEGIN CERTIFICATE-----")
        || !trimmed.ends_with("-----END CERTIFICATE-----")
        || trimmed.contains("__CURSOR_BYOK_CA_EOF__")
        || trimmed.bytes().any(|byte| !byte.is_ascii() || byte == 0)
    {
        return Err(Error::Config("remote ssh proxy unavailable".into()));
    }
    Ok(trimmed.replace("\r\n", "\n"))
}

fn ssh_config_path() -> Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    Ok(home.join(".ssh").join("config"))
}

fn cursor_user_root(home: &Path) -> Option<PathBuf> {
    match std::env::consts::OS {
        "macos" => Some(home.join("Library/Application Support/Cursor")),
        "windows" => Some(
            std::env::var_os("APPDATA")
                .filter(|value| !value.is_empty())
                .map_or_else(|| home.join("AppData/Roaming"), PathBuf::from)
                .join("Cursor"),
        ),
        "linux" => Some(
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map_or_else(|| home.join(".config"), PathBuf::from)
                .join("Cursor"),
        ),
        _ => None,
    }
}

fn insert_cursor_host(hosts: &mut HashSet<String>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    hosts.insert(trimmed.to_owned());

    let no_scheme = trimmed
        .strip_prefix("ssh://")
        .or_else(|| trimmed.strip_prefix("SSH://"))
        .unwrap_or(trimmed);
    let authority = no_scheme.split('/').next().unwrap_or(no_scheme);
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
        .trim();
    if !host_port.is_empty() {
        hosts.insert(host_port.to_owned());
    }
    let stripped = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']').map_or(rest, |(inner, _)| inner)
    } else if let Some((host, port)) = host_port.rsplit_once(':')
        && !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
    {
        host
    } else {
        host_port
    };
    let stripped = stripped.trim();
    if !stripped.is_empty() {
        hosts.insert(stripped.to_owned());
    }
}

fn cursor_ssh_hosts_in(cursor_root: &Path) -> HashSet<String> {
    let mut hosts = HashSet::new();

    if let Ok(text) = fs::read_to_string(cursor_root.join("molten/ssh-hosts.json")) {
        let cleaned = text.trim_start_matches('\u{FEFF}');
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(cleaned) {
            for item in items {
                if let Some(host) = item.get("host").and_then(Value::as_str) {
                    insert_cursor_host(&mut hosts, host);
                }
            }
        }
    }

    if let Ok(text) = fs::read_to_string(cursor_root.join("User/settings.json"))
        && let Ok(Value::Object(map)) = json5::from_str::<Value>(&text)
        && let Some(Value::Object(platforms)) = map.get("remote.SSH.remotePlatform")
    {
        for alias in platforms.keys() {
            insert_cursor_host(&mut hosts, alias);
        }
    }

    hosts
}

fn cursor_ssh_hosts() -> HashSet<String> {
    let Some(home) = dirs::home_dir() else {
        return HashSet::new();
    };
    let Some(root) = cursor_user_root(&home) else {
        return HashSet::new();
    };
    cursor_ssh_hosts_in(&root)
}

#[cfg_attr(
    test,
    expect(
        clippy::unused_async,
        reason = "production reads state.vscdb asynchronously while tests short-circuit without touching host files"
    )
)]
async fn active_cursor_account_hash() -> Option<String> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        let home = dirs::home_dir()?;
        let root = cursor_user_root(&home)?;
        let state_db = root.join("User/globalStorage/state.vscdb");
        molten_account_hash_at(&state_db).await
    }
}

async fn molten_account_hash_at(path: &Path) -> Option<String> {
    if !matches!(tokio::fs::try_exists(path).await, Ok(true)) {
        return None;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(SQLITE_BUSY_TIMEOUT);
    let mut connection = SqliteConnection::connect_with(&options).await.ok()?;
    let rows = sqlx::query(
        "SELECT key, value FROM ItemTable
         WHERE key IN ('cursorAuth/stripeMembershipAuthId', 'cursorAuth/accessToken')
            OR key LIKE 'secret://%cursorAuth%'",
    )
    .fetch_all(&mut connection)
    .await
    .ok()?;

    let mut has_active_auth = false;
    let mut auth_id: Option<String> = None;
    let mut jwt_sub: Option<String> = None;
    for row in rows {
        let Ok(key) = row.try_get::<String, _>("key") else {
            continue;
        };
        let Ok(bytes) = row.try_get::<Vec<u8>, _>("value") else {
            continue;
        };
        let trimmed = bytes.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        if key == "cursorAuth/accessToken" {
            has_active_auth = true;
            if let Ok(text) = std::str::from_utf8(trimmed) {
                jwt_sub = extract_jwt_subject(text);
            }
        } else if key == "cursorAuth/stripeMembershipAuthId" {
            if let Ok(text) = std::str::from_utf8(trimmed) {
                auth_id = Some(text.to_owned());
            }
        } else {
            has_active_auth = true;
        }
    }

    if !has_active_auth {
        return None;
    }
    let resolved = jwt_sub.or(auth_id)?;
    let digest = Sha256::digest(resolved.trim().as_bytes());
    Some(hex::encode(&digest[..8]))
}

fn extract_jwt_subject(token: &str) -> Option<String> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .ok()?;
    let json: Value = serde_json::from_slice(&decoded).ok()?;
    let sub = json.get("sub")?.as_str()?.trim();
    (!sub.is_empty()).then(|| sub.to_owned())
}

fn status_rank(status: RemoteSshStatusView) -> u8 {
    match status {
        RemoteSshStatusView::Outdated => 0,
        RemoteSshStatusView::Configured => 1,
        RemoteSshStatusView::Unconfigured => 2,
    }
}

fn sort_hosts(hosts: &mut [RemoteSshHostView]) {
    hosts.sort_by_key(|host| (status_rank(host.status), !host.cursor_used));
}

fn list_hosts(
    expected_port: Option<u16>,
    expected_client: Option<&ClientIdentity>,
) -> Result<Vec<RemoteSshHostView>> {
    let path = ssh_config_path()?;
    let cursor_hosts = cursor_ssh_hosts();
    let _guard = SSH_CONFIG_LOCK.lock();
    list_hosts_with_cursor_set(&path, expected_port, expected_client, &cursor_hosts)
}

fn list_hosts_with_cursor_set(
    path: &Path,
    expected_port: Option<u16>,
    expected_client: Option<&ClientIdentity>,
    cursor_hosts: &HashSet<String>,
) -> Result<Vec<RemoteSshHostView>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut hosts = parse_hosts(&text, expected_port, expected_client, cursor_hosts);
    sort_hosts(&mut hosts);
    Ok(hosts)
}

async fn configure_host(
    alias: &str,
    proxy_port: u16,
    ca_pem: &str,
    account_hash: Option<&str>,
) -> Result<RemoteSshHostView> {
    let alias = validate_alias(alias)?.to_owned();
    if proxy_port == 0 {
        return Err(Error::Config("remote ssh proxy unavailable".into()));
    }
    let client = ClientIdentity::from_ca_pem(ca_pem)?;
    let path = ssh_config_path()?;

    // Validate host exists and collect any previous client IDs for this alias under the config lock.
    let prev_ids = {
        let path = path.clone();
        let alias = alias.clone();
        let client = client.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            let _guard = SSH_CONFIG_LOCK.lock();
            let before = fs::read_to_string(&path).map_err(|error| {
                if error.kind() == ErrorKind::NotFound {
                    Error::Config("remote ssh host not found".into())
                } else {
                    Error::from(error)
                }
            })?;
            let empty_cursor_hosts = HashSet::new();
            if !parse_hosts(
                &before,
                Some(proxy_port),
                Some(&client),
                &empty_cursor_hosts,
            )
            .iter()
            .any(|host| host.alias == alias)
            {
                return Err(Error::Config("remote ssh host not found".into()));
            }
            Ok(collect_alias_client_ids(&before, &alias))
        })
        .await
        .map_err(|error| Error::Runtime(format!("SSH config read failed: {error}")))??
    };

    // Verify sshd accepts LC_* env vars and install per-client CA + universal profile router
    // BEFORE modifying ~/.ssh/config so unreachable/incompatible hosts leave local config intact.
    let script = build_remote_install_script(&client, ca_pem, account_hash, &prev_ids)?;
    run_remote_ssh_script(&alias, &script, EnvProbe::Required, SSH_CONFIGURE_TIMEOUT).await?;

    // Re-read and atomically update ~/.ssh/config under the config lock on a blocking thread.
    let alias_for_write = alias.clone();
    tokio::task::spawn_blocking(move || -> Result<RemoteSshHostView> {
        let _guard = SSH_CONFIG_LOCK.lock();
        let latest = fs::read_to_string(&path)?;
        let updated =
            upsert_remote_forward_in_text(&latest, &alias_for_write, proxy_port, &client)?;
        write_ssh_config_atomic(&path, &updated)?;
        let cursor_hosts = cursor_ssh_hosts();
        let hosts = parse_hosts(&updated, Some(proxy_port), Some(&client), &cursor_hosts);
        hosts
            .into_iter()
            .find(|host| host.alias == alias_for_write)
            .ok_or_else(|| Error::Config("remote ssh host not found".into()))
    })
    .await
    .map_err(|error| Error::Runtime(format!("SSH config write failed: {error}")))?
}

async fn remove_host(
    alias: &str,
    expected_port: Option<u16>,
    client: Option<&ClientIdentity>,
    account_hash: Option<&str>,
) -> Result<RemoteSshRemoveResultView> {
    let alias = validate_alias(alias)?.to_owned();
    let path = ssh_config_path()?;

    let prev_ids = {
        let path = path.clone();
        let alias = alias.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            let _guard = SSH_CONFIG_LOCK.lock();
            let latest = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Err(Error::Config("remote ssh host not found".into()));
                }
                Err(error) => return Err(error.into()),
            };
            let prev_ids = collect_alias_client_ids(&latest, &alias);
            let (updated, changed) = remove_remote_forward_in_text(&latest, &alias, expected_port)?;
            if changed {
                write_ssh_config_atomic(&path, &updated)?;
            }
            Ok(prev_ids)
        })
        .await
        .map_err(|error| Error::Runtime(format!("SSH config update failed: {error}")))??
    };

    let script = build_remote_remove_script(client, account_hash, &prev_ids);
    let remote_cleaned = match run_remote_ssh_script(
        &alias,
        &script,
        EnvProbe::Skip,
        SSH_REMOVE_TIMEOUT,
    )
    .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(alias = %alias, %error, "local SSH config cleaned, but remote cleanup did not complete");
            false
        }
    };
    Ok(RemoteSshRemoveResultView {
        alias,
        remote_cleaned,
    })
}

fn validate_alias(alias: &str) -> Result<&str> {
    let trimmed = alias.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.len() > 255
        || trimmed.bytes().any(|byte| {
            byte.is_ascii_control()
                || byte.is_ascii_whitespace()
                || matches!(byte, b'*' | b'?' | b'!' | b'#' | b'"' | b'\'')
        })
    {
        return Err(Error::Config("remote ssh host not found".into()));
    }
    Ok(trimmed)
}

#[derive(Clone, Debug, Default)]
struct ManagedBlockConfig {
    /// Managed `(remote_bind_port, local_target_port)` directives in this block.
    forwards: Vec<(u16, u16)>,
    /// First `SetEnv` directive in this block: `(line_index, tokens)`.
    first_setenv: Option<(usize, Vec<String>)>,
    /// Whether any `SetEnv` directive in this block mentions `LC_CURSOR_BYOK=`.
    saw_byok_env: bool,
    /// All valid 12-hex client IDs seen in `LC_CURSOR_BYOK=<id>:*` directives in this block.
    env_client_ids: Vec<String>,
}

#[derive(Debug)]
struct BlockSpan {
    start_line: usize,
    end_line: usize,
    patterns: Vec<String>,
    hostname: Option<String>,
    indent: String,
    synthesized: bool,
    managed: ManagedBlockConfig,
}

fn split_lines_preserving_endings(text: &str) -> (Vec<&str>, &'static str) {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    (lines, newline)
}

/// Tokenizes SSH config directive arguments respecting double quotes and stopping
/// at an unquoted `#` at the start of a token (inline comment).
fn tokenize_ssh_args(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut at_token_start = true;
    let mut saw_token = false;

    for ch in rest.chars() {
        if in_quotes {
            if ch == '"' {
                in_quotes = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if at_token_start && ch == '#' {
            break;
        }
        if ch.is_ascii_whitespace() {
            if saw_token {
                tokens.push(std::mem::take(&mut current));
                saw_token = false;
            }
            at_token_start = true;
        } else if ch == '"' {
            in_quotes = true;
            saw_token = true;
            at_token_start = false;
        } else {
            current.push(ch);
            saw_token = true;
            at_token_start = false;
        }
    }
    if saw_token {
        tokens.push(current);
    }
    tokens
}

fn format_ssh_token(token: &str) -> String {
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_ascii_whitespace() || ch == '#')
    {
        format!("\"{token}\"")
    } else {
        token.to_owned()
    }
}

fn parse_directive(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let split = trimmed
        .find(|ch: char| ch.is_ascii_whitespace() || ch == '=')
        .unwrap_or(trimmed.len());
    let key = &trimmed[..split];
    let rest =
        trimmed[split..].trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '=');
    if key.is_empty() {
        return None;
    }
    Some((key, rest.trim()))
}

fn is_concrete_alias(pattern: &str) -> bool {
    validate_alias(pattern).is_ok()
}

fn is_managed_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed == MANAGED_SSH_COMMENT || trimmed == LEGACY_SSH_COMMENT
}

fn is_synthesized_host_comment(line: &str) -> bool {
    line.trim() == MANAGED_HOST_BLOCK_COMMENT
}

/// Glob matcher matching OpenSSH `Host` patterns (`*` and `?`).
fn ssh_glob_matches(pattern: &str, text: &str) -> bool {
    let pattern_chars: Vec<char> = pattern.chars().collect();
    let input_chars: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0_usize, 0_usize);
    let mut star: Option<usize> = None;
    let mut match_ti = 0_usize;

    while ti < input_chars.len() {
        if pi < pattern_chars.len()
            && (pattern_chars[pi] == '?' || pattern_chars[pi] == input_chars[ti])
        {
            pi += 1;
            ti += 1;
        } else if pi < pattern_chars.len() && pattern_chars[pi] == '*' {
            star = Some(pi);
            pi += 1;
            match_ti = ti;
        } else if let Some(star_idx) = star {
            pi = star_idx + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pi < pattern_chars.len() && pattern_chars[pi] == '*' {
        pi += 1;
    }
    pi == pattern_chars.len()
}

fn ssh_host_block_matches(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for pat in patterns {
        if let Some(neg) = pat.strip_prefix('!') {
            if ssh_glob_matches(neg, alias) {
                return false;
            }
        } else if ssh_glob_matches(pat, alias) {
            matched = true;
        }
    }
    matched
}

fn is_exact_single_alias_block(block: &BlockSpan, alias: &str) -> bool {
    block.patterns.len() == 1 && block.patterns[0] == alias
}

/// Parses `RemoteForward <bind> <host:port>` tokens and returns `Some((remote_port, local_port))`
/// when forwarding a remote loopback port to local `127.0.0.1:<local_port>`.
fn parse_loopback_remote_forward_pair(rest: &str) -> Option<(u16, u16)> {
    let tokens = tokenize_ssh_args(rest);
    if tokens.len() != 2 {
        return None;
    }
    let bind_port = parse_bind_port(&tokens[0])?;
    let (target_host, target_port) = split_host_port(&tokens[1])?;
    let host_ok = target_host.eq_ignore_ascii_case("127.0.0.1")
        || target_host.eq_ignore_ascii_case("localhost")
        || target_host == "[::1]";
    if host_ok && bind_port != 0 && target_port != 0 {
        Some((bind_port, target_port))
    } else {
        None
    }
}

fn parse_byok_env_token(token: &str) -> Option<(String, u16)> {
    let value = token.strip_prefix("LC_CURSOR_BYOK=")?;
    let (id, port_str) = value.split_once(':')?;
    if !is_lower_hex(id, 12) {
        return None;
    }
    let port = port_str.parse::<u16>().ok().filter(|&port| port != 0)?;
    Some((id.to_owned(), port))
}

fn find_byok_env_in_tokens(tokens: &[String]) -> Option<(String, u16)> {
    let mut result = None;
    for token in tokens {
        if let Some(parsed) = parse_byok_env_token(token) {
            result = Some(parsed);
        }
    }
    result
}

fn tokens_mention_byok_env(tokens: &[String]) -> bool {
    tokens
        .iter()
        .any(|token| token.starts_with("LC_CURSOR_BYOK="))
}

fn non_byok_setenv_tokens(tokens: &[String]) -> Vec<String> {
    tokens
        .iter()
        .filter(|token| !token.starts_with("LC_CURSOR_BYOK="))
        .cloned()
        .collect()
}

fn parse_bind_port(bind: &str) -> Option<u16> {
    if let Ok(port) = bind.parse::<u16>() {
        return Some(port);
    }
    let (host, port) = split_host_port(bind)?;
    if host.is_empty()
        || host == "*"
        || host.eq_ignore_ascii_case("127.0.0.1")
        || host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
    {
        Some(port)
    } else {
        None
    }
}

fn split_host_port(spec: &str) -> Option<(&str, u16)> {
    let colon = spec.rfind(':')?;
    let host = &spec[..colon];
    let port = spec[colon + 1..].parse::<u16>().ok()?;
    Some((host, port))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManagedCommentState {
    Absent,
    Preceding,
}

fn record_block_directive(
    block: &mut BlockSpan,
    idx: usize,
    line: &str,
    key: &str,
    rest: &str,
    managed_comment: ManagedCommentState,
    expected_port: Option<u16>,
) {
    let leading: String = line
        .chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .collect();
    if !leading.is_empty() && block.indent == "    " {
        block.indent = leading;
    }
    if key.eq_ignore_ascii_case("HostName") && block.hostname.is_none() {
        if let Some(first) = tokenize_ssh_args(rest).into_iter().next() {
            block.hostname = Some(first);
        }
    } else if key.eq_ignore_ascii_case("RemoteForward") {
        if let Some((remote_port, local_port)) = parse_loopback_remote_forward_pair(rest) {
            let matches_legacy_same_port = remote_port == local_port
                && expected_port.is_some_and(|expected| expected != 0 && expected == local_port);
            if managed_comment == ManagedCommentState::Preceding || matches_legacy_same_port {
                block.managed.forwards.push((remote_port, local_port));
            }
        }
    } else if key.eq_ignore_ascii_case("SetEnv") {
        let tokens = tokenize_ssh_args(rest);
        if tokens_mention_byok_env(&tokens) {
            block.managed.saw_byok_env = true;
            if let Some((id, _)) = find_byok_env_in_tokens(&tokens)
                && !block.managed.env_client_ids.contains(&id)
            {
                block.managed.env_client_ids.push(id);
            }
        }
        if block.managed.first_setenv.is_none() && !tokens.is_empty() {
            block.managed.first_setenv = Some((idx, tokens));
        }
    }
}

fn parse_blocks(lines: &[&str], expected_port: Option<u16>) -> Vec<BlockSpan> {
    let mut blocks = Vec::new();
    let mut current: Option<BlockSpan> = None;
    let mut managed_comment = ManagedCommentState::Absent;
    let mut prev_was_synthesized_marker = false;

    for (idx, line) in lines.iter().enumerate() {
        if is_synthesized_host_comment(line) {
            prev_was_synthesized_marker = true;
            managed_comment = ManagedCommentState::Absent;
            continue;
        }
        if let Some((key, rest)) = parse_directive(line) {
            if key.eq_ignore_ascii_case("Host") {
                if let Some(mut block) = current.take() {
                    block.end_line = idx;
                    blocks.push(block);
                }
                current = Some(BlockSpan {
                    start_line: idx,
                    end_line: lines.len(),
                    patterns: tokenize_ssh_args(rest),
                    hostname: None,
                    indent: "    ".into(),
                    synthesized: prev_was_synthesized_marker,
                    managed: ManagedBlockConfig::default(),
                });
                managed_comment = ManagedCommentState::Absent;
                prev_was_synthesized_marker = false;
                continue;
            }
            prev_was_synthesized_marker = false;
            if key.eq_ignore_ascii_case("Match") {
                if let Some(mut block) = current.take() {
                    block.end_line = idx;
                    blocks.push(block);
                }
                managed_comment = ManagedCommentState::Absent;
                continue;
            }
            if let Some(block) = current.as_mut() {
                record_block_directive(block, idx, line, key, rest, managed_comment, expected_port);
            }
            managed_comment = ManagedCommentState::Absent;
        } else if is_managed_comment(line) {
            managed_comment = ManagedCommentState::Preceding;
            prev_was_synthesized_marker = false;
        } else {
            // Strict adjacency: blank lines or other comments break the managed comment association.
            managed_comment = ManagedCommentState::Absent;
            prev_was_synthesized_marker = false;
        }
    }
    if let Some(mut block) = current.take() {
        block.end_line = lines.len();
        blocks.push(block);
    }
    blocks
}

fn collect_alias_client_ids(text: &str, alias: &str) -> Vec<String> {
    let (lines, _) = split_lines_preserving_endings(text);
    let blocks = parse_blocks(&lines, None);
    let mut ids = Vec::new();
    for block in &blocks {
        if is_exact_single_alias_block(block, alias) {
            for id in &block.managed.env_client_ids {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
    }
    ids
}

fn evaluate_alias_status(
    blocks: &[BlockSpan],
    alias: &str,
    expected_local_port: Option<u16>,
    expected_client: Option<&ClientIdentity>,
) -> (Option<u16>, RemoteSshStatusView) {
    let mut managed_forwards: Vec<(u16, u16)> = Vec::new();
    let mut first_effective_setenv: Option<&[String]> = None;
    let mut saw_any_byok_env = false;

    for block in blocks {
        if !ssh_host_block_matches(&block.patterns, alias) {
            continue;
        }
        managed_forwards.extend_from_slice(&block.managed.forwards);
        if block.managed.saw_byok_env {
            saw_any_byok_env = true;
        }
        if first_effective_setenv.is_none()
            && let Some((_, ref tokens)) = block.managed.first_setenv
        {
            first_effective_setenv = Some(tokens.as_slice());
        }
    }

    if managed_forwards.is_empty() && !saw_any_byok_env {
        return (None, RemoteSshStatusView::Unconfigured);
    }
    if managed_forwards.is_empty() {
        return (None, RemoteSshStatusView::Outdated);
    }

    // OpenSSH SetEnv is first-match-wins: only the first matching SetEnv takes effect at runtime.
    let effective_byok = first_effective_setenv.and_then(find_byok_env_in_tokens);
    let expected_local = expected_local_port.filter(|&port| port != 0);

    // If there are duplicate managed RemoteForwards for this alias, mark Outdated so one click cleans them.
    let single_forward = managed_forwards.len() == 1;
    let (remote_port, local_port) = managed_forwards[0];

    let Some((env_id, env_port)) = effective_byok else {
        return (Some(local_port), RemoteSshStatusView::Outdated);
    };
    if !single_forward || env_port != remote_port {
        return (Some(local_port), RemoteSshStatusView::Outdated);
    }
    if let Some(client) = expected_client
        && (env_id != client.client_id || remote_port != client.tunnel_port)
    {
        return (Some(local_port), RemoteSshStatusView::Outdated);
    }
    match expected_local {
        Some(expected) if local_port == expected => {
            (Some(local_port), RemoteSshStatusView::Configured)
        }
        Some(_) => (Some(local_port), RemoteSshStatusView::Outdated),
        None => (Some(local_port), RemoteSshStatusView::Configured),
    }
}

fn parse_hosts(
    text: &str,
    expected_port: Option<u16>,
    expected_client: Option<&ClientIdentity>,
    cursor_hosts: &HashSet<String>,
) -> Vec<RemoteSshHostView> {
    let (lines, _) = split_lines_preserving_endings(text);
    let blocks = parse_blocks(&lines, expected_port);

    let mut seen = HashSet::new();
    let mut order = Vec::new();
    let mut hostnames: HashMap<String, Option<String>> = HashMap::new();

    for block in &blocks {
        for pattern in &block.patterns {
            if !is_concrete_alias(pattern) {
                continue;
            }
            if seen.insert(pattern.clone()) {
                order.push(pattern.clone());
            }
            let entry_host = hostnames.entry(pattern.clone()).or_insert(None);
            if entry_host.is_none() && block.hostname.is_some() {
                entry_host.clone_from(&block.hostname);
            }
        }
    }

    order
        .into_iter()
        .map(|alias| {
            let hostname = hostnames.remove(&alias).flatten();
            let (forwarded_port, status) =
                evaluate_alias_status(&blocks, &alias, expected_port, expected_client);
            let cursor_used = cursor_hosts.contains(&alias);
            RemoteSshHostView {
                alias,
                hostname,
                forwarded_port,
                status,
                cursor_used,
            }
        })
        .collect()
}

/// Strips managed comment, managed `RemoteForward`, and `LC_CURSOR_BYOK=...` tokens from `SetEnv`
/// lines inside `lines[start..end]`, preserving any other user directives/tokens.
fn strip_managed_lines_in_range(
    lines: &[&str],
    start: usize,
    end: usize,
    indent: &str,
    match_port: Option<u16>,
) -> (Vec<String>, bool) {
    let mut kept = Vec::with_capacity(end.saturating_sub(start));
    let mut removed = false;
    let mut idx = start;
    while idx < end {
        let line = lines[idx];
        if is_managed_comment(line)
            && let Some(next_line) = lines.get(idx + 1).filter(|_| idx + 1 < end)
            && let Some((key, rest)) = parse_directive(next_line)
        {
            if key.eq_ignore_ascii_case("RemoteForward")
                && parse_loopback_remote_forward_pair(rest).is_some()
            {
                removed = true;
                idx += 2;
                continue;
            }
            if key.eq_ignore_ascii_case("SetEnv")
                && tokens_mention_byok_env(&tokenize_ssh_args(rest))
            {
                removed = true;
                idx += 1;
                continue;
            }
        }
        if let Some((key, rest)) = parse_directive(line) {
            if key.eq_ignore_ascii_case("SetEnv") {
                let tokens = tokenize_ssh_args(rest);
                if tokens_mention_byok_env(&tokens) {
                    removed = true;
                    let remaining = non_byok_setenv_tokens(&tokens);
                    if !remaining.is_empty() {
                        let line_indent: String = line
                            .chars()
                            .take_while(|ch| *ch == ' ' || *ch == '\t')
                            .collect();
                        let use_indent = if line_indent.is_empty() {
                            indent
                        } else {
                            &line_indent
                        };
                        let joined = remaining
                            .iter()
                            .map(|token| format_ssh_token(token))
                            .collect::<Vec<_>>()
                            .join(" ");
                        kept.push(format!("{use_indent}SetEnv {joined}"));
                    }
                    idx += 1;
                    continue;
                }
            } else if key.eq_ignore_ascii_case("RemoteForward")
                && let Some((remote_port, local_port)) = parse_loopback_remote_forward_pair(rest)
                && remote_port == local_port
                && match_port.is_some_and(|port| port != 0 && port == local_port)
            {
                removed = true;
                idx += 1;
                continue;
            }
        }
        kept.push(line.to_owned());
        idx += 1;
    }
    (kept, removed)
}

fn format_setenv_line(indent: &str, extra_tokens: &[String], client: &ClientIdentity) -> String {
    let mut tokens: Vec<String> = extra_tokens
        .iter()
        .filter(|token| !token.starts_with("LC_CURSOR_BYOK="))
        .map(|token| format_ssh_token(token))
        .collect();
    tokens.push(format!(
        "{MANAGED_ENV_KEY}={}:{}",
        client.client_id, client.tunnel_port
    ));
    format!("{indent}SetEnv {}", tokens.join(" "))
}

struct UpsertRequest<'a> {
    alias: &'a str,
    proxy_port: u16,
    client: &'a ClientIdentity,
    inherited_non_byok_tokens: &'a [String],
}

fn upsert_into_exact_block(
    lines: &[&str],
    blocks: &[BlockSpan],
    target_idx: usize,
    request: &UpsertRequest<'_>,
) -> Vec<String> {
    let tunnel_port = request.client.tunnel_port;
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 6);
    let mut cursor = 0_usize;

    for (idx, block) in blocks.iter().enumerate() {
        if !is_exact_single_alias_block(block, request.alias) {
            continue;
        }
        for line in &lines[cursor..block.start_line] {
            out.push((*line).to_owned());
        }
        let (mut body, _) = strip_managed_lines_in_range(
            lines,
            block.start_line,
            block.end_line,
            &block.indent,
            Some(request.proxy_port),
        );
        if idx == target_idx {
            let mut merged_existing_setenv = false;
            for line in body.iter_mut().skip(1) {
                if let Some((key, rest)) = parse_directive(line)
                    && key.eq_ignore_ascii_case("SetEnv")
                {
                    let existing_tokens = tokenize_ssh_args(rest);
                    let line_indent: String = line
                        .chars()
                        .take_while(|ch| *ch == ' ' || *ch == '\t')
                        .collect();
                    let use_indent = if line_indent.is_empty() {
                        block.indent.as_str()
                    } else {
                        line_indent.as_str()
                    };
                    *line = format_setenv_line(use_indent, &existing_tokens, request.client);
                    merged_existing_setenv = true;
                    break;
                }
            }
            let mut trailing_blanks = Vec::new();
            while body.len() > 1 && body.last().is_some_and(|line| line.trim().is_empty()) {
                if let Some(blank) = body.pop() {
                    trailing_blanks.push(blank);
                }
            }
            body.push(format!("{}{MANAGED_SSH_COMMENT}", block.indent));
            body.push(format!(
                "{}RemoteForward {tunnel_port} 127.0.0.1:{}",
                block.indent, request.proxy_port
            ));
            if !merged_existing_setenv {
                body.push(format_setenv_line(
                    &block.indent,
                    request.inherited_non_byok_tokens,
                    request.client,
                ));
            }
            for blank in trailing_blanks.into_iter().rev() {
                body.push(blank);
            }
        }
        out.extend(body);
        cursor = block.end_line;
    }
    for line in &lines[cursor..] {
        out.push((*line).to_owned());
    }
    out
}

fn insert_synthesized_block(
    lines: &[&str],
    blocks: &[BlockSpan],
    insert_before_line: usize,
    request: &UpsertRequest<'_>,
) -> Vec<String> {
    let tunnel_port = request.client.tunnel_port;
    let mut cleaned_lines: Vec<String> = Vec::with_capacity(lines.len() + 6);
    let mut cursor = 0_usize;
    let mut inserted = false;

    let push_synthesized = |dst: &mut Vec<String>| {
        if dst.last().is_some_and(|line| !line.trim().is_empty()) {
            dst.push(String::new());
        }
        dst.push(MANAGED_HOST_BLOCK_COMMENT.to_owned());
        dst.push(format!("Host {}", request.alias));
        dst.push(format!("    {MANAGED_SSH_COMMENT}"));
        dst.push(format!(
            "    RemoteForward {tunnel_port} 127.0.0.1:{}",
            request.proxy_port
        ));
        dst.push(format_setenv_line(
            "    ",
            request.inherited_non_byok_tokens,
            request.client,
        ));
        dst.push(String::new());
    };

    for block in blocks {
        if !inserted && block.start_line >= insert_before_line {
            for line in &lines[cursor..insert_before_line] {
                cleaned_lines.push((*line).to_owned());
            }
            cursor = insert_before_line;
            push_synthesized(&mut cleaned_lines);
            inserted = true;
        }
        if is_exact_single_alias_block(block, request.alias) {
            for line in &lines[cursor..block.start_line] {
                cleaned_lines.push((*line).to_owned());
            }
            let (body, _) = strip_managed_lines_in_range(
                lines,
                block.start_line,
                block.end_line,
                &block.indent,
                Some(request.proxy_port),
            );
            cleaned_lines.extend(body);
            cursor = block.end_line;
        }
    }
    for line in &lines[cursor..] {
        cleaned_lines.push((*line).to_owned());
    }
    if !inserted {
        push_synthesized(&mut cleaned_lines);
    }
    cleaned_lines
}

fn upsert_remote_forward_in_text(
    text: &str,
    alias: &str,
    proxy_port: u16,
    client: &ClientIdentity,
) -> Result<String> {
    let alias = validate_alias(alias)?;
    if proxy_port == 0 || client.tunnel_port == 0 || !is_lower_hex(&client.client_id, 12) {
        return Err(Error::Config("remote ssh proxy unavailable".into()));
    }
    let (raw_lines, newline) = split_lines_preserving_endings(text);
    let had_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<&str> = raw_lines;
    if had_trailing_newline && lines.last() == Some(&"") {
        lines.pop();
    }
    let blocks = parse_blocks(&lines, Some(proxy_port));

    if !blocks
        .iter()
        .any(|block| block.patterns.iter().any(|pattern| pattern == alias))
    {
        return Err(Error::Config("remote ssh host not found".into()));
    }

    let first_exact_idx = blocks
        .iter()
        .position(|block| is_exact_single_alias_block(block, alias));

    // Find the first non-exact matching block with a SetEnv (e.g. `Host *` or `Host alpha beta`).
    let first_non_exact_setenv_block = blocks.iter().enumerate().find(|(_, block)| {
        !is_exact_single_alias_block(block, alias)
            && ssh_host_block_matches(&block.patterns, alias)
            && block.managed.first_setenv.is_some()
    });
    let inherited_non_byok_tokens: Vec<String> = first_non_exact_setenv_block
        .and_then(|(_, block)| block.managed.first_setenv.as_ref())
        .map(|(_, tokens)| non_byok_setenv_tokens(tokens))
        .unwrap_or_default();

    // If an earlier non-exact block has SetEnv above our exact block (or no exact block exists),
    // insert a dedicated `Host <alias>` block BEFORE that earlier block so OpenSSH's
    // first-match-wins SetEnv sees LC_CURSOR_BYOK (while carrying any inherited SetEnv tokens).
    let blocked_by_earlier_setenv = match (first_exact_idx, first_non_exact_setenv_block) {
        (Some(exact_idx), Some((non_exact_idx, _))) => non_exact_idx < exact_idx,
        _ => false,
    };

    let request = UpsertRequest {
        alias,
        proxy_port,
        client,
        inherited_non_byok_tokens: &inherited_non_byok_tokens,
    };
    let out = if let (Some(target_idx), false) = (first_exact_idx, blocked_by_earlier_setenv) {
        upsert_into_exact_block(&lines, &blocks, target_idx, &request)
    } else {
        let insert_before_line = if let Some((_, non_exact_block)) = first_non_exact_setenv_block {
            non_exact_block.start_line
        } else {
            blocks
                .iter()
                .find(|block| block.patterns.iter().any(|pattern| pattern == alias))
                .map_or(0, |block| block.start_line)
        };
        insert_synthesized_block(&lines, &blocks, insert_before_line, &request)
    };

    let mut rendered = out.join(newline);
    rendered.push_str(newline);
    Ok(rendered)
}

fn remove_remote_forward_in_text(
    text: &str,
    alias: &str,
    expected_port: Option<u16>,
) -> Result<(String, bool)> {
    let alias = validate_alias(alias)?;
    let (raw_lines, newline) = split_lines_preserving_endings(text);
    let had_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<&str> = raw_lines;
    if had_trailing_newline && lines.last() == Some(&"") {
        lines.pop();
    }
    let blocks = parse_blocks(&lines, expected_port);
    if !blocks
        .iter()
        .any(|block| block.patterns.iter().any(|pattern| pattern == alias))
    {
        return Err(Error::Config("remote ssh host not found".into()));
    }

    let total_blocks_with_alias = blocks
        .iter()
        .filter(|block| block.patterns.iter().any(|pattern| pattern == alias))
        .count();

    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut changed = false;
    let mut cursor = 0_usize;

    for block in &blocks {
        if is_exact_single_alias_block(block, alias) {
            let marker_line = block.start_line.checked_sub(1).filter(|&prev| {
                block.synthesized && prev >= cursor && is_synthesized_host_comment(lines[prev])
            });
            let copy_end = marker_line.unwrap_or(block.start_line);
            for line in &lines[cursor..copy_end] {
                out.push((*line).to_owned());
            }
            if block.synthesized {
                // Synthesized block exists solely for Cursor BYOK (its SetEnv may carry inherited tokens).
                changed = true;
                if out.last().is_some_and(|line| line.trim().is_empty())
                    && lines
                        .get(block.end_line)
                        .is_none_or(|next| next.trim().is_empty())
                {
                    out.pop();
                }
                cursor = block.end_line;
                continue;
            }
            let (body, removed) = strip_managed_lines_in_range(
                &lines,
                block.start_line,
                block.end_line,
                &block.indent,
                expected_port,
            );
            if removed {
                changed = true;
                let has_other_content = body.iter().skip(1).any(|line| !line.trim().is_empty());
                if has_other_content || total_blocks_with_alias <= 1 {
                    out.extend(body);
                } else if out.last().is_some_and(|line| line.trim().is_empty()) {
                    out.pop();
                }
            } else {
                out.extend(body);
            }
            cursor = block.end_line;
        }
    }
    for line in &lines[cursor..] {
        out.push((*line).to_owned());
    }
    if !changed {
        return Ok((text.to_owned(), false));
    }
    while out.first().is_some_and(|line| line.trim().is_empty())
        && !lines.first().is_some_and(|line| line.trim().is_empty())
    {
        out.remove(0);
    }
    let mut rendered = out.join(newline);
    if !rendered.is_empty() {
        rendered.push_str(newline);
    }
    Ok((rendered, true))
}

fn write_ssh_config_atomic(path: &Path, content: &str) -> Result<()> {
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let parent = target
        .parent()
        .ok_or_else(|| Error::Config("invalid ssh config path".into()))?;
    fs::create_dir_all(parent)?;

    #[cfg(unix)]
    let existing_mode = {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(&target)
            .ok()
            .map(|meta| meta.permissions().mode() & 0o755)
    };

    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config");
    let temp = parent.join(format!(
        ".{file_name}.cursor-byok.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));

    let write_result = (|| -> Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(existing_mode.unwrap_or(0o600));
        }
        let mut file = options.open(&temp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if let Some(mode) = existing_mode {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&temp, fs::Permissions::from_mode(mode))?;
        }
        fs::rename(&temp, &target)?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

const REMOTE_LOCK_AND_HELPERS_SH: &str = r#"copy_mode() {
  _m="$(stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1" 2>/dev/null || true)"
  [ -n "$_m" ] && chmod "$_m" "$2" 2>/dev/null || true
}

resolve_target() {
  if [ -L "$1" ] && command -v readlink >/dev/null 2>&1; then
    readlink -f "$1" 2>/dev/null || printf '%s' "$1"
  else
    printf '%s' "$1"
  fi
}

_cb_lock="$HOME/.cursor-byok/.lock"
_cb_lock_held=0
_cb_tmps=""
_cb_nl='
'
register_tmp() {
  _cb_tmps="${_cb_tmps}${_cb_tmps:+$_cb_nl}$1"
}
cleanup_cb() {
  if [ -n "$_cb_tmps" ]; then
    printf '%s\n' "$_cb_tmps" | while IFS= read -r _t; do
      [ -n "$_t" ] && rm -f "$_t" 2>/dev/null || true
    done
  fi
  [ "$_cb_lock_held" = 1 ] && rmdir "$_cb_lock" 2>/dev/null || true
  _cb_lock_held=0
}
trap cleanup_cb EXIT HUP INT TERM

acquire_lock() {
  mkdir -p "$HOME/.cursor-byok"
  chmod 700 "$HOME/.cursor-byok"
  _tries=0
  while ! mkdir "$_cb_lock" 2>/dev/null; do
    _tries=$((_tries + 1))
    if [ "$_tries" -ge 50 ]; then
      # Recover from stale lock left by a hard-killed process (>60s old).
      if [ -n "$(find "$HOME/.cursor-byok" -maxdepth 1 -name .lock -mmin +1 2>/dev/null)" ]; then
        rmdir "$_cb_lock" 2>/dev/null || true
        continue
      fi
      echo "CURSOR_BYOK_LOCK_TIMEOUT" >&2
      exit 1
    fi
    sleep 0.2
  done
  _cb_lock_held=1
}"#;

const STOP_OWN_DAEMON_SH: &str = r#"stop_own_daemon() {
  _uid="$(id -u)"
  _cids="$1"
  _acct="$2"
  _home="${HOME%/}"
  _home_real="$(cd "$_home" 2>/dev/null && pwd -P || printf '%s' "$_home")"
  _top_grok=""
  _top_grok_real=""
  if [ -n "$_acct" ] && [ -f "$_home/.grok/agent-host-daemon/account" ] && [ "$(head -n 1 "$_home/.grok/agent-host-daemon/account" 2>/dev/null)" = "$_acct" ]; then
    _top_grok="$_home/.grok/agent-host-daemon"
    _top_grok_real="$_home_real/.grok/agent-host-daemon"
  fi
  _top_molten=""
  _top_molten_real=""
  if [ -n "$_acct" ] && [ -f "$_home/.molten-glass/account" ] && [ "$(head -n 1 "$_home/.molten-glass/account" 2>/dev/null)" = "$_acct" ]; then
    _top_molten="$_home/.molten-glass"
    _top_molten_real="$_home_real/.molten-glass"
  fi
  for _p in /proc/[0-9]*; do
    [ -r "$_p/cmdline" ] || continue
    _pid="${_p#/proc/}"
    [ "$_pid" != "$$" ] || continue
    [ "$(ls -ldn "$_p" 2>/dev/null | awk '{print $3}')" = "$_uid" ] || continue
    _argv="$(tr '\0' '\n' 2>/dev/null < "$_p/cmdline" || true)"
    case "$_argv" in
      *"/bin/daemon.cjs"*) ;;
      *) continue ;;
    esac
    _match=0
    if [ -n "$_cids" ] && [ -r "$_p/environ" ]; then
      _env_lines="$(tr '\0' '\n' 2>/dev/null < "$_p/environ" || true)"
      for _cid in $_cids; do
        if printf '%s\n' "$_env_lines" | grep -Fq "LC_CURSOR_BYOK=$_cid:"; then
          _match=1
          break
        fi
      done
    fi
    if [ "$_match" = 0 ] && [ -n "$_acct" ]; then
      _agents_dir="$(printf '%s\n' "$_argv" | awk '
        $0 == "--agents-dir" { next_val = 1; next }
        next_val { print; exit }
        index($0, "--agents-dir=") == 1 { print substr($0, 14); exit }
      ')"
      case "$_agents_dir" in
        */accounts/"$_acct") _match=1 ;;
      esac
      if [ "$_match" = 0 ] && [ -n "$_top_grok" ]; then
        case "$_agents_dir" in
          "$_top_grok"|"$_top_grok_real") _match=1 ;;
        esac
      fi
      if [ "$_match" = 0 ] && [ -n "$_top_molten" ]; then
        case "$_agents_dir" in
          "$_top_molten"|"$_top_molten_real") _match=1 ;;
        esac
      fi
    fi
    if [ "$_match" = 1 ]; then
      kill "$_pid" 2>/dev/null || true
    fi
  done
}"#;

fn sanitize_account_hash(account_hash: Option<&str>) -> &str {
    match account_hash {
        Some(hash) if is_lower_hex(hash, 16) => hash,
        _ => "",
    }
}

fn sanitize_client_ids(primary: Option<&str>, extras: &[String]) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(id) = primary.filter(|id| is_lower_hex(id, 12)) {
        ids.push(id.to_owned());
    }
    for id in extras {
        if is_lower_hex(id, 12) && !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

const REMOTE_LATCH_MARKER_START: &str = "/* >>> cursor-byok remote-latch >>> */";
const REMOTE_LATCH_MARKER_END: &str = "/* <<< cursor-byok remote-latch <<< */";
const REMOTE_LATCH_PATCHER_TEMPLATE: &str = include_str!("remote_daemon_latch_patcher.cjs");
const REMOTE_LATCH_BLOCK_PLACEHOLDER: &str = "__CBN_REMOTE_LATCH_BLOCK_JSON__";

fn render_remote_latch_block() -> String {
    let hook = super::daemon_patch::LATCH_HOOK_TEMPLATE;
    format!(
        r#"{REMOTE_LATCH_MARKER_START}
;(function () {{
  try {{
    const env = process.env;
    if (!env.LC_CURSOR_BYOK || (!env.HTTPS_PROXY && !env.https_proxy)) {{
      return;
    }}
    const argv = process.argv;
    if (!argv.includes("--help") && !argv.includes("-h")) {{
      for (let i = argv.length - 1; i >= 2; i -= 1) {{
        if (argv[i] === "--http-compatibility") {{
          const hasValue =
            i + 1 < argv.length &&
            typeof argv[i + 1] === "string" &&
            !argv[i + 1].startsWith("--");
          argv.splice(i, hasValue ? 2 : 1);
        }} else if (
          typeof argv[i] === "string" &&
          argv[i].startsWith("--http-compatibility=")
        ) {{
          argv.splice(i, 1);
        }}
      }}
      argv.push("--http-compatibility", "http1.1");
    }}
{hook}
    installPerModelEnrollmentLatch();
  }} catch (error) {{
    try {{
      const detail = error && error.message ? error.message : String(error);
      process.stderr.write(`[cursor-byok] remote latch hook: ${{detail}}\n`);
    }} catch (_) {{}}
  }}
}})();
{REMOTE_LATCH_MARKER_END}"#
    )
}

fn render_remote_latch_patcher() -> String {
    let block = render_remote_latch_block();
    let json = serde_json::to_string(&block)
        .expect("serializing remote latch block never fails")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    REMOTE_LATCH_PATCHER_TEMPLATE.replace(REMOTE_LATCH_BLOCK_PLACEHOLDER, &json)
}

const RUN_REMOTE_LATCH_PATCHER_SH: &str = r#"run_remote_latch_patcher() {
  _cb_patcher="$HOME/.cursor-byok/patch-daemon-latch.cjs"
  [ -f "$_cb_patcher" ] || return 0
  _cb_node="$(sh -c 'for _c in "$HOME"/.cursor-server/bin/*/node "$HOME"/.cursor-server/bin/*/*/node "$HOME"/.cursor-server/cli/servers/*/server/node "$HOME"/.grok/agent-host-daemon/accounts/*/runtime/*/node "$HOME"/.grok/agent-host-daemon/runtime/*/node "$HOME"/.cursor/agent-host-daemon/accounts/*/runtime/*/node "$HOME"/.cursor/agent-host-daemon/runtime/*/node; do [ -f "$_c" ] && [ -x "$_c" ] && printf "%s\n" "$_c" && exit 0; done; exit 0')" || true
  if [ -z "$_cb_node" ] && command -v node >/dev/null 2>&1; then
    _cb_node="$(command -v node)" || true
  fi
  if [ -n "$_cb_node" ]; then
    "$_cb_node" "$_cb_patcher" "$@" 2>/dev/null || true
  fi
  unset _cb_patcher _cb_node
}"#;

fn render_profile_router_block() -> String {
    let no_proxy_snippet = POSIX_NO_PROXY_SNIPPET
        .lines()
        .map(|line| format!("            {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        r#"{PROFILE_START_MARKER}
case "$-" in
  *i*) ;;
  *)
    case ",${{AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV:-}}," in
      *,LC_CURSOR_BYOK,*) ;;
      *)
        if [ -n "${{LC_CURSOR_BYOK:-}}" ]; then
          _cb_id="${{LC_CURSOR_BYOK%%:*}}"
          _cb_port="${{LC_CURSOR_BYOK#*:}}"
          case "$_cb_id" in
            ""|*[!0-9a-f]*) _cb_id="" ;;
          esac
          case "$_cb_port" in
            ""|*[!0-9]*) _cb_port="" ;;
          esac
          _cb_listening=0
          if [ -n "$_cb_id" ] && [ -n "$_cb_port" ] && [ -f "$HOME/.cursor-byok/clients/$_cb_id.crt" ]; then
            if ss -H -ltn "( sport = :$_cb_port )" 2>/dev/null | grep -q . || netstat -ltn 2>/dev/null | grep -qE "[:.]$_cb_port[[:space:]]"; then
              _cb_listening=1
            elif [ -n "${{BASH_VERSION:-}}" ] && (exec 3<>/dev/tcp/127.0.0.1/$_cb_port) 2>/dev/null; then
              _cb_listening=1
            elif [ -r /proc/net/tcp ]; then
              _cb_hex="$(printf '%04X' "$_cb_port" 2>/dev/null || true)"
              if [ -n "$_cb_hex" ] && awk -v p=":$_cb_hex" 'NR>1 && $4=="0A" && substr($2, length($2)-4)==p {{ found=1; exit }} END {{ exit !found }}' /proc/net/tcp /proc/net/tcp6 2>/dev/null; then
                _cb_listening=1
              fi
              unset _cb_hex
            fi
          fi
          if [ "$_cb_listening" = 1 ]; then
            _cb_proxy="http://127.0.0.1:$_cb_port"
{no_proxy_snippet}
            unset ALL_PROXY all_proxy
            export HTTPS_PROXY="$_cb_proxy"
            export https_proxy="$_cb_proxy"
            export HTTP_PROXY="$_cb_proxy"
            export http_proxy="$_cb_proxy"
            export NO_PROXY="$_cbn_no_proxy"
            export no_proxy="$_cbn_no_proxy"
            export NODE_USE_ENV_PROXY=1
            export NODE_USE_SYSTEM_CA=1
            export NODE_EXTRA_CA_CERTS="$HOME/.cursor-byok/clients/$_cb_id.crt"
            export GROK_HTTP_COMPATIBILITY=http1.1
            export AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV="${{AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV:+$AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV,}}HTTPS_PROXY,https_proxy,HTTP_PROXY,http_proxy,NO_PROXY,no_proxy,NODE_USE_ENV_PROXY,NODE_USE_SYSTEM_CA,NODE_EXTRA_CA_CERTS,GROK_HTTP_COMPATIBILITY,LC_CURSOR_BYOK"
            if [ -f "$HOME/.cursor-byok/patch-daemon-latch.cjs" ] && [ ! -d "$HOME/.cursor-byok/.lock" ]; then
              _cb_node="$(sh -c 'for _c in "$HOME"/.cursor-server/bin/*/node "$HOME"/.cursor-server/bin/*/*/node "$HOME"/.cursor-server/cli/servers/*/server/node "$HOME"/.grok/agent-host-daemon/accounts/*/runtime/*/node "$HOME"/.grok/agent-host-daemon/runtime/*/node "$HOME"/.cursor/agent-host-daemon/accounts/*/runtime/*/node "$HOME"/.cursor/agent-host-daemon/runtime/*/node; do [ -f "$_c" ] && [ -x "$_c" ] && printf "%s\n" "$_c" && exit 0; done; exit 0')" || true
              if [ -z "$_cb_node" ] && command -v node >/dev/null 2>&1; then
                _cb_node="$(command -v node)" || true
              fi
              [ -n "$_cb_node" ] && "$_cb_node" "$HOME/.cursor-byok/patch-daemon-latch.cjs" 2>/dev/null || true
              unset _cb_node
            fi
            unset _cb_proxy _cbn_no_proxy _cbn_seen _cbn_rest _cbn_item _cbn_norm _cbn_host _cbn_port
          fi
          unset _cb_id _cb_port _cb_listening
        fi
        ;;
    esac
    ;;
esac
{PROFILE_END_MARKER}"#
    )
}

fn build_remote_install_script(
    client: &ClientIdentity,
    ca_pem: &str,
    account_hash: Option<&str>,
    prev_ids: &[String],
) -> Result<String> {
    let trimmed = validate_and_normalize_ca_pem(ca_pem)?;
    if !is_lower_hex(&client.client_id, 12) || client.tunnel_port == 0 {
        return Err(Error::Config("remote ssh proxy unavailable".into()));
    }
    let client_id = &client.client_id;
    let acct = sanitize_account_hash(account_hash);
    let superseded: Vec<String> = prev_ids
        .iter()
        .filter(|id| is_lower_hex(id, 12) && id.as_str() != client_id)
        .cloned()
        .collect();
    let superseded_list = superseded.join(" ");
    let all_ids = sanitize_client_ids(Some(client_id), &superseded).join(" ");
    let profile_block = render_profile_router_block();
    let latch_patcher = render_remote_latch_patcher();

    Ok(format!(
        r#"set -eu
if [ "$(uname -s 2>/dev/null || true)" != "Linux" ]; then
  echo "CURSOR_BYOK_UNSUPPORTED_OS" >&2
  exit 43
fi
if [ "${{LC_CURSOR_BYOK_PROBE:-}}" != "1" ]; then
  echo "CURSOR_BYOK_ENV_REJECTED" >&2
  exit 42
fi

{REMOTE_LOCK_AND_HELPERS_SH}
acquire_lock

mkdir -p "$HOME/.cursor-byok/clients"
chmod 700 "$HOME/.cursor-byok/clients"
ca_tmp="$HOME/.cursor-byok/.ca.{client_id}.tmp.$$"
register_tmp "$ca_tmp"
cat <<'__CURSOR_BYOK_CA_EOF__' > "$ca_tmp"
{trimmed}
__CURSOR_BYOK_CA_EOF__
chmod 644 "$ca_tmp"
mv -f "$ca_tmp" "$HOME/.cursor-byok/clients/{client_id}.crt"

patcher_tmp="$HOME/.cursor-byok/.patch-daemon-latch.tmp.$$"
register_tmp "$patcher_tmp"
cat <<'__CURSOR_BYOK_LATCH_PATCHER_EOF__' > "$patcher_tmp"
{latch_patcher}
__CURSOR_BYOK_LATCH_PATCHER_EOF__
chmod 644 "$patcher_tmp"
mv -f "$patcher_tmp" "$HOME/.cursor-byok/patch-daemon-latch.cjs"

for _old_id in {superseded_list}; do
  rm -f "$HOME/.cursor-byok/clients/$_old_id.crt"
done

upsert_profile_block() {{
  _target="$(resolve_target "$1")"
  [ -f "$_target" ] || touch "$_target"
  _tmp="$_target.cursor-byok.tmp.$$"
  register_tmp "$_tmp"
  if grep -Fqx "{PROFILE_START_MARKER}" "$_target" 2>/dev/null && grep -Fqx "{PROFILE_END_MARKER}" "$_target" 2>/dev/null; then
    awk '
      BEGIN {{ skip = 0 }}
      $0 == "{PROFILE_START_MARKER}" {{ skip = 1; next }}
      $0 == "{PROFILE_END_MARKER}" {{ skip = 0; next }}
      !skip {{ print }}
    ' "$_target" > "$_tmp"
  else
    cat "$_target" > "$_tmp"
  fi
  if [ -s "$_tmp" ] && [ -n "$(tail -c 1 "$_tmp" 2>/dev/null)" ]; then
    printf '\n' >> "$_tmp"
  fi
  cat <<'__CURSOR_BYOK_PROFILE_EOF__' >> "$_tmp"
{profile_block}
__CURSOR_BYOK_PROFILE_EOF__
  copy_mode "$_target" "$_tmp"
  mv -f "$_tmp" "$_target"
}}

upsert_profile_block "$HOME/.profile"
[ -f "$HOME/.bash_profile" ] && upsert_profile_block "$HOME/.bash_profile"
[ ! -f "$HOME/.bash_profile" ] && [ -f "$HOME/.bash_login" ] && upsert_profile_block "$HOME/.bash_login"
if [ -f "$HOME/.zprofile" ] || case "${{SHELL:-}}" in */zsh) true ;; *) false ;; esac; then
  upsert_profile_block "$HOME/.zprofile"
fi

{RUN_REMOTE_LATCH_PATCHER_SH}
run_remote_latch_patcher

{STOP_OWN_DAEMON_SH}
stop_own_daemon "{all_ids}" "{acct}"
"#
    ))
}

fn build_remote_remove_script(
    client: Option<&ClientIdentity>,
    account_hash: Option<&str>,
    prev_ids: &[String],
) -> String {
    let primary = client.map(|identity| identity.client_id.as_str());
    let all_ids = sanitize_client_ids(primary, prev_ids);
    let ids_list = all_ids.join(" ");
    let acct = sanitize_account_hash(account_hash);
    format!(
        r#"set -eu
{REMOTE_LOCK_AND_HELPERS_SH}
acquire_lock

strip_block() {{
  [ -e "$1" ] || return 0
  _target="$(resolve_target "$1")"
  [ -f "$_target" ] || return 0
  if ! grep -Fqx "{PROFILE_START_MARKER}" "$_target" 2>/dev/null || ! grep -Fqx "{PROFILE_END_MARKER}" "$_target" 2>/dev/null; then
    return 0
  fi
  _tmp="$_target.cursor-byok.tmp.$$"
  register_tmp "$_tmp"
  awk '
    BEGIN {{ skip = 0 }}
    $0 == "{PROFILE_START_MARKER}" {{ skip = 1; next }}
    $0 == "{PROFILE_END_MARKER}" {{ skip = 0; next }}
    !skip {{ print }}
  ' "$_target" > "$_tmp"
  copy_mode "$_target" "$_tmp"
  mv -f "$_tmp" "$_target"
}}

{RUN_REMOTE_LATCH_PATCHER_SH}

for _id in {ids_list}; do
  rm -f "$HOME/.cursor-byok/clients/$_id.crt"
done
rmdir "$HOME/.cursor-byok/clients" 2>/dev/null || true

if [ ! -d "$HOME/.cursor-byok/clients" ]; then
  strip_block "$HOME/.bash_profile"
  strip_block "$HOME/.bash_login"
  strip_block "$HOME/.profile"
  strip_block "$HOME/.zprofile"
  run_remote_latch_patcher --strip
  rm -f "$HOME/.cursor-byok/patch-daemon-latch.cjs"
  rm -f "$HOME/.cursor-byok/ca.crt"
fi

{STOP_OWN_DAEMON_SH}
stop_own_daemon "{ids_list}" "{acct}"

_cb_lock_held=0
rmdir "$_cb_lock" 2>/dev/null || true
if [ ! -d "$HOME/.cursor-byok/clients" ]; then
  rmdir "$HOME/.cursor-byok" 2>/dev/null || true
fi
"#
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvProbe {
    Required,
    Skip,
}

fn classify_remote_ssh_failure(code: Option<i32>, stderr: &str) -> Error {
    if code == Some(43) || stderr.contains("CURSOR_BYOK_UNSUPPORTED_OS") {
        return Error::Config(
            "remote ssh unsupported os: only remote Linux hosts are supported".into(),
        );
    }
    if code == Some(42) || stderr.contains("CURSOR_BYOK_ENV_REJECTED") {
        return Error::Config("remote ssh env rejected".into());
    }
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("host key verification failed")
        || lower.contains("passphrase")
        || lower.contains("too many authentication failures")
    {
        return Error::Config("remote ssh auth failed".into());
    }
    if lower.contains("operation timed out") || lower.contains("connection timed out") {
        return Error::Config("remote ssh timeout".into());
    }
    Error::Config("remote ssh failed".into())
}

async fn run_remote_ssh_script(
    alias: &str,
    script: &str,
    probe_env: EnvProbe,
    timeout: Duration,
) -> Result<()> {
    let mut command = tokio::process::Command::new("ssh");
    command.env("LC_ALL", "C").args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
    ]);
    if probe_env == EnvProbe::Required {
        command.args(["-o", PROBE_ENV_ARG]);
    }
    command
        .args(["--", alias, "sh", "-s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command.spawn().map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            Error::Config("remote ssh not installed".into())
        } else {
            Error::Config(format!("remote ssh failed: {error}"))
        }
    })?;

    let stdin = child.stdin.take();
    let payload = script.as_bytes().to_vec();
    let (write_result, wait_result) = tokio::time::timeout(timeout, async {
        let write_fut = async move {
            if let Some(mut stdin) = stdin {
                let res = stdin.write_all(&payload).await;
                let _ = stdin.shutdown().await;
                res
            } else {
                Ok(())
            }
        };
        tokio::join!(write_fut, child.wait_with_output())
    })
    .await
    .map_err(|_| Error::Config("remote ssh timeout".into()))?;

    let output = wait_result.map_err(|error| {
        tracing::warn!(alias, %error, "remote SSH command wait failed");
        Error::Config("remote ssh failed".into())
    })?;

    if output.status.success() {
        if let Err(error) = write_result
            && error.kind() != ErrorKind::BrokenPipe
        {
            tracing::warn!(alias, %error, "failed to write remote SSH setup script");
            return Err(Error::Config("remote ssh failed".into()));
        }
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    tracing::warn!(
        alias,
        code = ?output.status.code(),
        stderr = %stderr.trim(),
        "remote SSH setup command failed"
    );
    Err(classify_remote_ssh_failure(output.status.code(), &stderr))
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, fs};

    use super::{
        ClientIdentity, MANAGED_HOST_BLOCK_COMMENT, PortRequirement, RemoteSshStatusView,
        build_remote_install_script, build_remote_remove_script, classify_remote_ssh_failure,
        cursor_ssh_hosts_in, is_lower_hex, list_hosts_with_cursor_set, molten_account_hash_at,
        parse_hosts, remove_remote_forward_in_text, resolve_proxy_port,
        upsert_remote_forward_in_text, validate_alias,
    };
    #[cfg(unix)]
    use super::{
        REMOTE_LOCK_AND_HELPERS_SH, RUN_REMOTE_LATCH_PATCHER_SH, render_profile_router_block,
    };

    const SAMPLE_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
    const OTHER_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIC\n-----END CERTIFICATE-----\n";

    const SAMPLE_SSH_CONFIG: &str = r"Host *
    ServerAliveInterval 60

Host new_server
    HostName 192.168.1.104
    User root
    Port 1061
    # Existing proxy
    RemoteForward 7890 127.0.0.1:7897

Host xingzhou
    HostName 120.26.169.212
    # Cursor BYOK 远程代理
    RemoteForward 50000 127.0.0.1:50000

Host alpha beta
    HostName 10.0.0.2
";

    #[test]
    fn client_identity_is_deterministic_and_stays_in_non_ephemeral_range() {
        let a1 = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let a2 = ClientIdentity::from_ca_pem(
            "-----BEGIN CERTIFICATE-----\r\nMIIB\r\n-----END CERTIFICATE-----\r\n",
        )
        .unwrap();
        let b = ClientIdentity::from_ca_pem(OTHER_CA_PEM).unwrap();
        assert_eq!(a1, a2, "CRLF normalization should keep identity stable");
        assert!(
            is_lower_hex(&a1.client_id, 12),
            "client id must be 12 lowercase hex chars"
        );
        assert!(
            (20_000..32_000).contains(&a1.tunnel_port),
            "tunnel port must stay in 20000..32000"
        );
        assert!(
            (20_000..32_000).contains(&b.tunnel_port),
            "other tunnel port must stay in 20000..32000"
        );
        assert_ne!(
            a1.client_id, b.client_id,
            "distinct CAs must yield distinct client ids"
        );
    }

    #[test]
    fn inline_comments_and_quotes_never_create_fake_hosts() {
        let cfg = r#"Host prod # main gpu server
    HostName "10.0.0.9" # internal ip
    User root

Host "my box" dev-1
    HostName 10.0.0.10
"#;
        let empty = HashSet::new();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let hosts = parse_hosts(cfg, Some(62354), Some(&client), &empty);
        let aliases: Vec<&str> = hosts.iter().map(|host| host.alias.as_str()).collect();
        assert_eq!(aliases, vec!["prod", "dev-1"], "only concrete aliases kept");
        assert_eq!(hosts[0].hostname.as_deref(), Some("10.0.0.9"));

        let updated = upsert_remote_forward_in_text(cfg, "prod", 62354, &client).unwrap();
        assert_eq!(updated.matches("Host prod").count(), 1);
        let parsed = parse_hosts(&updated, Some(62354), Some(&client), &empty);
        assert_eq!(parsed[0].status, RemoteSshStatusView::Configured);
    }

    #[test]
    fn setenv_first_match_wins_merges_with_existing_and_host_star_setenv() {
        let empty = HashSet::new();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();

        let top_star = r"Host *
    SetEnv TERM=xterm-256color

Host gpu
    HostName 10.0.0.5
";
        let updated = upsert_remote_forward_in_text(top_star, "gpu", 62354, &client).unwrap();
        let gpu_pos = updated.find("Host gpu").unwrap();
        let star_pos = updated.find("Host *").unwrap();
        assert!(gpu_pos < star_pos, "synthesized block must precede Host *");
        assert!(
            updated.contains(&format!(
                "SetEnv TERM=xterm-256color LC_CURSOR_BYOK={}:{}",
                client.client_id, client.tunnel_port
            )),
            "inherited SetEnv tokens must be preserved"
        );
        let parsed = parse_hosts(&updated, Some(62354), Some(&client), &empty);
        assert_eq!(parsed[0].status, RemoteSshStatusView::Configured);

        let (removed, changed) =
            remove_remote_forward_in_text(&updated, "gpu", Some(62354)).unwrap();
        assert!(changed, "removing synthesized block should report changed");
        assert!(!removed.contains("LC_CURSOR_BYOK"));
        assert!(!removed.contains(MANAGED_HOST_BLOCK_COMMENT));
        assert!(removed.contains("SetEnv TERM=xterm-256color"));
        assert!(removed.contains("HostName 10.0.0.5"));

        let inline_setenv = r"Host gpu
    HostName 10.0.0.5
    SetEnv TERM=xterm-256color FOO=bar
";
        let merged = upsert_remote_forward_in_text(inline_setenv, "gpu", 62354, &client).unwrap();
        assert_eq!(merged.matches("SetEnv ").count(), 1);
        assert!(merged.contains(&format!(
            "SetEnv TERM=xterm-256color FOO=bar LC_CURSOR_BYOK={}:{}",
            client.client_id, client.tunnel_port
        )));
        assert_eq!(
            parse_hosts(&merged, Some(62354), Some(&client), &empty)[0].status,
            RemoteSshStatusView::Configured
        );

        let (unmerged, changed) =
            remove_remote_forward_in_text(&merged, "gpu", Some(62354)).unwrap();
        assert!(changed, "unmerging SetEnv should report changed");
        assert!(unmerged.contains("SetEnv TERM=xterm-256color FOO=bar"));
        assert!(!unmerged.contains("LC_CURSOR_BYOK"));

        let bottom_star = r"Host gpu
    HostName 10.0.0.5

Host *
    SetEnv TERM=xterm-256color
";
        let carried = upsert_remote_forward_in_text(bottom_star, "gpu", 62354, &client).unwrap();
        assert!(carried.contains(&format!(
            "SetEnv TERM=xterm-256color LC_CURSOR_BYOK={}:{}",
            client.client_id, client.tunnel_port
        )));
        assert_eq!(
            parse_hosts(&carried, Some(62354), Some(&client), &empty)[0].status,
            RemoteSshStatusView::Configured
        );
    }

    #[test]
    fn parses_hosts_and_detects_legacy_without_setenv_as_outdated() {
        let empty = HashSet::new();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let hosts = parse_hosts(SAMPLE_SSH_CONFIG, Some(62354), Some(&client), &empty);
        assert_eq!(hosts.len(), 4);
        assert_eq!(hosts[0].alias, "new_server");
        assert_eq!(hosts[0].hostname.as_deref(), Some("192.168.1.104"));
        assert_eq!(hosts[0].forwarded_port, None);
        assert_eq!(hosts[0].status, RemoteSshStatusView::Unconfigured);
        assert!(!hosts[0].cursor_used, "unvisited host is not cursor_used");

        assert_eq!(hosts[1].alias, "xingzhou");
        assert_eq!(hosts[1].forwarded_port, Some(50000));
        assert_eq!(hosts[1].status, RemoteSshStatusView::Outdated);
        let hosts_same_legacy_port =
            parse_hosts(SAMPLE_SSH_CONFIG, Some(50000), Some(&client), &empty);
        assert_eq!(
            hosts_same_legacy_port[1].status,
            RemoteSshStatusView::Outdated
        );
    }

    #[test]
    fn upsert_and_remove_preserve_existing_forwards_bare_host_and_detect_client_change() {
        let empty = HashSet::new();
        let client_a = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let client_b = ClientIdentity::from_ca_pem(OTHER_CA_PEM).unwrap();

        let updated =
            upsert_remote_forward_in_text(SAMPLE_SSH_CONFIG, "new_server", 62354, &client_a)
                .unwrap();
        assert!(updated.contains("RemoteForward 7890 127.0.0.1:7897"));
        assert!(updated.contains(&format!(
            "# cursor-byok-remote-proxy\n    RemoteForward {} 127.0.0.1:62354\n    SetEnv LC_CURSOR_BYOK={}:{}",
            client_a.tunnel_port, client_a.client_id, client_a.tunnel_port
        )));

        let hosts = parse_hosts(&updated, Some(62354), Some(&client_a), &empty);
        assert_eq!(hosts[0].status, RemoteSshStatusView::Configured);
        assert_eq!(hosts[0].forwarded_port, Some(62354));

        let hosts_other_ca = parse_hosts(&updated, Some(62354), Some(&client_b), &empty);
        assert_eq!(hosts_other_ca[0].status, RemoteSshStatusView::Outdated);

        let rotated =
            upsert_remote_forward_in_text(&updated, "new_server", 63000, &client_a).unwrap();
        assert!(!rotated.contains("127.0.0.1:62354"));
        assert!(rotated.contains(&format!(
            "RemoteForward {} 127.0.0.1:63000",
            client_a.tunnel_port
        )));
        assert_eq!(rotated.matches("LC_CURSOR_BYOK=").count(), 1);
        assert!(rotated.contains("RemoteForward 7890 127.0.0.1:7897"));

        let (removed, changed) =
            remove_remote_forward_in_text(&rotated, "new_server", Some(63000)).unwrap();
        assert!(changed, "removal should report changed");
        assert!(!removed.contains("63000"));
        assert!(!removed.contains("LC_CURSOR_BYOK"));
        assert!(!removed.contains("cursor-byok-remote-proxy"));
        assert!(removed.contains("RemoteForward 7890 127.0.0.1:7897"));

        let bare = "Host mybox\n";
        let bare_configured =
            upsert_remote_forward_in_text(bare, "mybox", 62354, &client_a).unwrap();
        let (bare_removed, changed) =
            remove_remote_forward_in_text(&bare_configured, "mybox", Some(62354)).unwrap();
        assert!(changed, "bare host cleanup should report changed");
        assert_eq!(bare_removed, "Host mybox\n");

        assert!(
            remove_remote_forward_in_text(bare, "nonexistent", Some(62354)).is_err(),
            "unknown host must fail"
        );
    }

    #[test]
    fn multi_alias_host_prepends_and_cleans_dedicated_block() {
        let empty = HashSet::new();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let updated =
            upsert_remote_forward_in_text(SAMPLE_SSH_CONFIG, "alpha", 62354, &client).unwrap();
        let hosts = parse_hosts(&updated, Some(62354), Some(&client), &empty);
        let alpha = hosts.iter().find(|host| host.alias == "alpha").unwrap();
        let beta = hosts.iter().find(|host| host.alias == "beta").unwrap();
        assert_eq!(alpha.status, RemoteSshStatusView::Configured);
        assert_eq!(beta.status, RemoteSshStatusView::Unconfigured);

        let (removed, changed) =
            remove_remote_forward_in_text(&updated, "alpha", Some(62354)).unwrap();
        assert!(
            changed,
            "removing multi-alias override should report changed"
        );
        assert!(!removed.contains(MANAGED_HOST_BLOCK_COMMENT));
        assert!(!removed.contains("LC_CURSOR_BYOK"));
        let hosts_after = parse_hosts(&removed, Some(62354), Some(&client), &empty);
        assert_eq!(
            hosts_after
                .iter()
                .find(|host| host.alias == "alpha")
                .unwrap()
                .status,
            RemoteSshStatusView::Unconfigured
        );
    }

    #[test]
    fn rejects_unsafe_host_aliases() {
        for bad in [
            "",
            "-oProxyCommand=id",
            "*",
            "foo*",
            "a b",
            "foo\nbar",
            "a'b",
        ] {
            assert!(validate_alias(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn remote_install_script_hardens_proxy_and_no_proxy_env_vars() {
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let old = ClientIdentity::from_ca_pem(OTHER_CA_PEM).unwrap();
        let prev_ids = vec![old.client_id.clone()];
        let script = build_remote_install_script(
            &client,
            SAMPLE_CA_PEM,
            Some("d75487ccd82a5b04"),
            &prev_ids,
        )
        .unwrap();

        assert!(script.contains("CURSOR_BYOK_UNSUPPORTED_OS"));
        assert!(script.contains("CURSOR_BYOK_ENV_REJECTED"));
        assert!(script.contains("acquire_lock"));
        assert!(script.contains("trap cleanup_cb"));
        assert!(script.contains(&format!(".ca.{}.tmp.$$", client.client_id)));
        assert!(script.contains(&format!("clients/{}.crt", client.client_id)));
        assert!(script.contains(&old.client_id));
        assert!(script.contains("/proc/net/tcp"));
        assert!(script.contains("*,LC_CURSOR_BYOK,*)"));
        assert!(!script.contains("chmod --reference"));
        assert!(!script.contains("pkill"));

        // Hardened proxy + NO_PROXY + Node/Grok environment variables.
        assert!(script.contains("unset ALL_PROXY all_proxy"));
        assert!(script.contains(r#"export HTTPS_PROXY="$_cb_proxy""#));
        assert!(script.contains(r#"export https_proxy="$_cb_proxy""#));
        assert!(script.contains(r#"export HTTP_PROXY="$_cb_proxy""#));
        assert!(script.contains(r#"export http_proxy="$_cb_proxy""#));
        assert!(script.contains(r#"export NO_PROXY="$_cbn_no_proxy""#));
        assert!(script.contains(r#"export no_proxy="$_cbn_no_proxy""#));
        assert!(script.contains("export NODE_USE_ENV_PROXY=1"));
        assert!(script.contains("export NODE_USE_SYSTEM_CA=1"));
        assert!(script.contains("export GROK_HTTP_COMPATIBILITY=http1.1"));
        assert!(
            script
                .contains(r#"export NODE_EXTRA_CA_CERTS="$HOME/.cursor-byok/clients/$_cb_id.crt""#)
        );
        assert!(script.contains(
            "HTTPS_PROXY,https_proxy,HTTP_PROXY,http_proxy,NO_PROXY,no_proxy,NODE_USE_ENV_PROXY,NODE_USE_SYSTEM_CA,NODE_EXTRA_CA_CERTS,GROK_HTTP_COMPATIBILITY,LC_CURSOR_BYOK"
        ));

        assert!(script.contains(&format!(
            r#"stop_own_daemon "{} {}" "d75487ccd82a5b04""#,
            client.client_id, old.client_id
        )));

        let sanitized =
            build_remote_install_script(&client, SAMPLE_CA_PEM, Some("bad; rm -rf /"), &[])
                .unwrap();
        assert!(sanitized.contains(&format!(r#"stop_own_daemon "{}" """#, client.client_id)));

        let remove_script =
            build_remote_remove_script(Some(&client), Some("d75487ccd82a5b04"), &prev_ids);
        assert!(remove_script.contains("acquire_lock"));
        assert!(remove_script.contains(&old.client_id));
        assert!(!remove_script.contains("chmod --reference"));
        assert!(!remove_script.contains("pkill"));
        assert!(remove_script.contains(r#"if [ ! -d "$HOME/.cursor-byok/clients" ]; then"#));
        assert!(
            build_remote_install_script(&client, "not-a-cert", None, &[]).is_err(),
            "non-PEM input must be rejected"
        );
    }

    #[test]
    fn exit_code_43_and_unsupported_os_marker_map_to_clear_error() {
        let by_code = classify_remote_ssh_failure(Some(43), "");
        assert!(
            by_code.to_string().contains("unsupported os") && by_code.to_string().contains("Linux"),
            "exit code 43 must return a clear unsupported OS message: {by_code}"
        );
        let by_marker = classify_remote_ssh_failure(Some(1), "CURSOR_BYOK_UNSUPPORTED_OS\n");
        assert!(
            by_marker.to_string().contains("unsupported os"),
            "CURSOR_BYOK_UNSUPPORTED_OS marker must map to unsupported OS error: {by_marker}"
        );
        assert_eq!(
            classify_remote_ssh_failure(Some(42), "").to_string(),
            "remote ssh env rejected"
        );
        assert_eq!(
            classify_remote_ssh_failure(Some(255), "Permission denied (publickey).").to_string(),
            "remote ssh auth failed"
        );
        assert_eq!(
            classify_remote_ssh_failure(Some(255), "Connection timed out").to_string(),
            "remote ssh timeout"
        );
        assert_eq!(
            classify_remote_ssh_failure(Some(1), "unexpected error").to_string(),
            "remote ssh failed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hardened_profile_block_executes_cleanly_in_posix_sh() {
        use std::net::TcpListener;
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let clients_dir = dir.path().join(".cursor-byok/clients");
        fs::create_dir_all(&clients_dir).unwrap();
        let cert_path = clients_dir.join(format!("{}.crt", client.client_id));
        fs::write(&cert_path, SAMPLE_CA_PEM).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let profile_path = dir.path().join("profile.sh");
        // Use the exact rendered profile block; verify sh syntax and env hardening
        // when a loopback listener is present (stubbing ss so macOS/Linux both run deterministically).
        let harness = format!(
            "ss() {{ echo 'LISTEN 0 128 127.0.0.1:{port}'; }}\n{}\nprintf 'HTTPS=%s|https=%s|HTTP=%s|http=%s|ALL=%s|all=%s|NO=%s|no=%s|ENV_PROXY=%s|SYS_CA=%s|CA=%s|GROK=%s\\n' \"$HTTPS_PROXY\" \"$https_proxy\" \"$HTTP_PROXY\" \"$http_proxy\" \"${{ALL_PROXY:-}}\" \"${{all_proxy:-}}\" \"$NO_PROXY\" \"$no_proxy\" \"$NODE_USE_ENV_PROXY\" \"$NODE_USE_SYSTEM_CA\" \"$NODE_EXTRA_CA_CERTS\" \"$GROK_HTTP_COMPATIBILITY\"\n",
            render_profile_router_block()
        );
        fs::write(&profile_path, harness).unwrap();

        let output = Command::new("/bin/sh")
            .arg(&profile_path)
            .env("HOME", dir.path())
            .env("LC_CURSOR_BYOK", format!("{}:{port}", client.client_id))
            .env("ALL_PROXY", "socks5://127.0.0.1:1080")
            .env("all_proxy", "socks5://127.0.0.1:1080")
            .env("NO_PROXY", "*, *.cursor.sh, api2.cursor.sh, .corp.internal")
            .env("no_proxy", ".corp.internal, localhost")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "profile block failed under /bin/sh: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let expected_proxy = format!("http://127.0.0.1:{port}");
        assert!(
            stdout.contains(&format!("HTTPS={expected_proxy}|https={expected_proxy}|HTTP={expected_proxy}|http={expected_proxy}")),
            "uppercase and lowercase proxy vars must match: {stdout}"
        );
        assert!(
            stdout.contains("|ALL=|all=|"),
            "ALL_PROXY and all_proxy must be unset: {stdout}"
        );
        assert!(
            stdout.contains("|NO=.corp.internal,localhost,127.0.0.1,::1|no=.corp.internal,localhost,127.0.0.1,::1|"),
            "NO_PROXY/no_proxy must strip wildcard/cursor.sh and keep corp + loopback: {stdout}"
        );
        assert!(
            stdout.contains(&format!(
                "|ENV_PROXY=1|SYS_CA=1|CA={}|GROK=http1.1",
                cert_path.display()
            )),
            "Node/Grok env vars and CA path must be exported: {stdout}"
        );
        drop(listener);
    }

    #[test]
    fn resolve_proxy_port_prefers_explicit_and_respects_requirement() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("harness.json");
        fs::write(&state_path, r#"{"enabled": false, "proxyPort": 41234}"#).unwrap();

        assert_eq!(
            resolve_proxy_port(Some(49999), &state_path, PortRequirement::ActiveOnly),
            Some(49999)
        );
        assert_eq!(
            resolve_proxy_port(None, &state_path, PortRequirement::AnyRecorded),
            Some(41234)
        );
        assert_eq!(
            resolve_proxy_port(None, &state_path, PortRequirement::ActiveOnly),
            None
        );

        fs::write(&state_path, r#"{"enabled": true, "proxyPort": 41234}"#).unwrap();
        assert_eq!(
            resolve_proxy_port(None, &state_path, PortRequirement::ActiveOnly),
            Some(41234)
        );
    }

    #[test]
    fn detects_cursor_used_hosts_with_bom_ssh_url_ports_and_prioritizes_them() {
        let dir = tempfile::tempdir().unwrap();
        let molten_dir = dir.path().join("molten");
        let user_dir = dir.path().join("User");
        fs::create_dir_all(&molten_dir).unwrap();
        fs::create_dir_all(&user_dir).unwrap();

        fs::write(
            molten_dir.join("ssh-hosts.json"),
            "\u{FEFF}[{\"host\": \"ssh://root@beta:2222\", \"folders\": [\"/opt\"]}, {\"host\": \"root@alpha:22\"}]",
        )
        .unwrap();
        fs::write(
            user_dir.join("settings.json"),
            r#"{
              // JSONC comment
              "remote.SSH.remotePlatform": {
                "new_server": "linux",
              }
            }"#,
        )
        .unwrap();

        let cursor_hosts = cursor_ssh_hosts_in(dir.path());
        assert!(cursor_hosts.contains("beta"));
        assert!(cursor_hosts.contains("alpha"));
        assert!(cursor_hosts.contains("new_server"));
        assert!(!cursor_hosts.contains("gitee"));

        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let ssh_config = dir.path().join("ssh_config");
        fs::write(
            &ssh_config,
            format!(
                r"Host gitee
    HostName gitee.com

Host new_server
    HostName 192.168.1.104

Host xingzhou
    HostName 120.26.169.212
    # cursor-byok-remote-proxy
    RemoteForward 50000 127.0.0.1:50000

Host alpha
    HostName 10.0.0.2
    # cursor-byok-remote-proxy
    RemoteForward {tp} 127.0.0.1:62354
    SetEnv LC_CURSOR_BYOK={cid}:{tp}
",
                tp = client.tunnel_port,
                cid = client.client_id
            ),
        )
        .unwrap();

        let listed =
            list_hosts_with_cursor_set(&ssh_config, Some(62354), Some(&client), &cursor_hosts)
                .unwrap();
        let aliases: Vec<&str> = listed.iter().map(|host| host.alias.as_str()).collect();
        assert_eq!(aliases, vec!["xingzhou", "alpha", "new_server", "gitee"]);
        assert!(!listed[0].cursor_used);
        assert!(listed[1].cursor_used);
        assert!(listed[2].cursor_used);
        assert!(!listed[3].cursor_used);
    }

    #[tokio::test]
    async fn molten_account_hash_reads_jwt_sub_and_handles_missing_db() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest as _, Sha256};
        use sqlx::{Connection as _, SqliteConnection, sqlite::SqliteConnectOptions};

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.vscdb");
        assert_eq!(molten_account_hash_at(&db_path).await, None);

        let options = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true);
        let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query("CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
            .execute(&mut conn)
            .await
            .unwrap();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"auth0|remote-user"}"#);
        let jwt = format!("{header}.{payload}.sig");
        sqlx::query("INSERT INTO ItemTable(key, value) VALUES('cursorAuth/accessToken', ?)")
            .bind(jwt)
            .execute(&mut conn)
            .await
            .unwrap();
        drop(conn);

        let expected = hex::encode(&Sha256::digest(b"auth0|remote-user")[..8]);
        assert_eq!(molten_account_hash_at(&db_path).await, Some(expected));
    }

    #[test]
    fn remote_scripts_guard_lock_ownership_and_cleanup_temps_safely() {
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let install = build_remote_install_script(&client, SAMPLE_CA_PEM, None, &[]).unwrap();
        let remove = build_remote_remove_script(Some(&client), None, &[]);

        for (label, script) in [("install", &install), ("remove", &remove)] {
            assert!(
                script.contains("_cb_lock_held=0"),
                "{label} script must initialize _cb_lock_held=0"
            );
            assert!(
                script.contains("_cb_lock_held=1"),
                "{label} script must set _cb_lock_held=1 only after acquiring lock"
            );
            assert!(
                script.contains(
                    r#"[ "$_cb_lock_held" = 1 ] && rmdir "$_cb_lock" 2>/dev/null || true"#
                ),
                "{label} script must guard rmdir in cleanup_cb with _cb_lock_held"
            );
            assert!(
                script.contains("while IFS= read -r _t; do"),
                "{label} script must iterate _cb_tmps with newline-safe read"
            );
            assert!(
                !script.contains("for _t in $_cb_tmps"),
                "{label} script must not word-split _cb_tmps"
            );
        }

        assert!(
            remove.contains("_cb_lock_held=0\nrmdir \"$_cb_lock\" 2>/dev/null || true"),
            "remove script must clear _cb_lock_held before explicit rmdir"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remote_lock_and_temp_cleanup_execute_safely_in_posix_sh() {
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let install = build_remote_install_script(&client, SAMPLE_CA_PEM, None, &[]).unwrap();
        let remove = build_remote_remove_script(Some(&client), None, &[]);

        for (name, script) in [("install.sh", &install), ("remove.sh", &remove)] {
            let path = dir.path().join(name);
            fs::write(&path, script).unwrap();
            let check = Command::new("/bin/sh")
                .args(["-n"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(
                check.status.success(),
                "{name} failed /bin/sh -n syntax check: {}",
                String::from_utf8_lossy(&check.stderr)
            );
        }

        // Verify cleanup_cb never removes another process's lock when _cb_lock_held=0.
        let home_with_spaces = dir.path().join("home with spaces");
        let lock_dir = home_with_spaces.join(".cursor-byok/.lock");
        fs::create_dir_all(&lock_dir).unwrap();
        let no_lock_script = dir.path().join("no_lock.sh");
        fs::write(
            &no_lock_script,
            format!("set -eu\n{REMOTE_LOCK_AND_HELPERS_SH}\nexit 0\n"),
        )
        .unwrap();
        let output = Command::new("/bin/sh")
            .arg(&no_lock_script)
            .env("HOME", &home_with_spaces)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "no-lock exit script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            lock_dir.exists(),
            "cleanup_cb must not delete an unowned lock directory"
        );
        fs::remove_dir(&lock_dir).unwrap();

        // Verify acquire_lock + register_tmp + cleanup_cb removes paths with spaces
        // cleanly without word-splitting into unrelated files.
        let tmp_a = home_with_spaces.join("first temp file.tmp");
        let tmp_b = home_with_spaces.join("second temp file.tmp");
        let decoy_word = dir.path().join("first");
        fs::write(&tmp_a, "a").unwrap();
        fs::write(&tmp_b, "b").unwrap();
        fs::write(&decoy_word, "keep").unwrap();

        let with_lock_script = dir.path().join("with_lock.sh");
        fs::write(
            &with_lock_script,
            format!(
                "set -eu\n{REMOTE_LOCK_AND_HELPERS_SH}\nacquire_lock\nregister_tmp \"$HOME/first temp file.tmp\"\nregister_tmp \"$HOME/second temp file.tmp\"\n"
            ),
        )
        .unwrap();
        let output = Command::new("/bin/sh")
            .arg(&with_lock_script)
            .current_dir(dir.path())
            .env("HOME", &home_with_spaces)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "with-lock cleanup script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!tmp_a.exists(), "first spaced temp file must be removed");
        assert!(!tmp_b.exists(), "second spaced temp file must be removed");
        assert!(!lock_dir.exists(), "owned lock directory must be removed");
        assert!(
            decoy_word.exists(),
            "unrelated file matching word-split prefix must stay intact"
        );
    }

    #[cfg(unix)]
    const SAMPLE_REMOTE_LATCH_DAEMON: &str = r#"#!/usr/bin/env node
var RUN_INFERENCE_NOT_ENROLLED_MESSAGE, LocalLoopEnrollmentLatch, init_local_loop_enrollment_denial = () => {
  RUN_INFERENCE_NOT_ENROLLED_MESSAGE = "InferenceService.RunInference is not enabled for this account";
  LocalLoopEnrollmentLatch = class {
    constructor() { this.latched = false; this.denials = 0; this.gateReadOff = false; }
    get holding() { return this.latched; }
    recordDenial() { if (!this.latched) { this.latched = true; this.denials += 1; this.gateReadOff = false; } }
    observeGate() { return this.latched; }
  };
};
function createSharedLoopTurnRouter(options) {
  return async () => {
    if (options.enrollmentLatch?.observeGate(true) === true) return { runtime: "connect", reason: "enrollment-denied" };
    return { runtime: "managed-local", reason: "eligible" };
  };
}
var RoutingHostAgentAdapter, init_routing_host_agent_adapter = () => {
  RoutingHostAgentAdapter = class {
    constructor(route, managedLocal, latch) { this.route = route; this.managedLocal = managedLocal; this.latch = latch; }
    async run(options) {
      const d = await this.route(options);
      if (d.runtime === "connect") return { runtime: "connect", retried: false };
      return this.runOnLocalLoop(options, this.managedLocal, this.latch);
    }
    async runOnLocalLoop(options, managedLocal, latch) {
      try { return await managedLocal.run(options); }
      catch (err) { latch.recordDenial(); return { runtime: "connect", retried: true }; }
    }
  };
};
async function runDaemonProcess(cliArgs) {
  init_local_loop_enrollment_denial();
  init_routing_host_agent_adapter();
  const rootLatch = new LocalLoopEnrollmentLatch();
  const route = createSharedLoopTurnRouter({ enrollmentLatch: rootLatch });
  const managedLocal = {
    async run(options) {
      if (options.runOptions.requestedModel.modelId === "claude-4.5-sonnet") throw new Error(RUN_INFERENCE_NOT_ENROLLED_MESSAGE);
      return { runtime: "managed-local", retried: false };
    }
  };
  const adapter = new RoutingHostAgentAdapter(route, managedLocal, rootLatch);
  const turn = (modelId) => ({ runOptions: { requestedModel: { modelId } } });
  const officialFirst = await adapter.run(turn("claude-4.5-sonnet"));
  const byokAfter = await adapter.run(turn("custom:p/m"));
  const http = require("node:http");
  let headerSeen = null;
  const server = http.createServer((req, res) => {
    headerSeen = req.headers["x-cursor-byok-per-model-latch"] ?? null;
    res.writeHead(200);
    res.end("ok");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  await new Promise((resolve, reject) => {
    const req = http.request("http://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE", {
      method: "POST",
      createConnection: () => require("node:net").connect(port, "127.0.0.1"),
    }, (res) => { res.resume(); res.on("end", resolve); });
    req.on("error", reject);
    req.end();
  });
  server.close();
  process.stdout.write(JSON.stringify({ officialFirst, byokAfter, headerSeen, cliArgs }));
  return 0;
}
runDaemonProcess(process.argv.slice(2)).then(exitCode=>{if(exitCode!==0){process.exit(exitCode)}});
"#;

    #[cfg(unix)]
    fn create_sample_remote_daemons(home: &std::path::Path) -> [std::path::PathBuf; 4] {
        let daemon_rel = std::path::Path::new("extensions")
            .join("cursor-agent-host")
            .join("dist")
            .join("agent-host-daemon")
            .join("dist")
            .join("bin")
            .join("daemon.cjs");
        let paths = [
            home.join(".cursor-server")
                .join("bin")
                .join("commit1")
                .join(&daemon_rel),
            home.join(".cursor-server")
                .join("bin")
                .join("linux-x64")
                .join("commit2")
                .join(&daemon_rel),
            home.join(".grok")
                .join("agent-host-daemon")
                .join("daemon")
                .join("ver-1")
                .join("bin")
                .join("daemon.cjs"),
            home.join(".grok")
                .join("agent-host-daemon")
                .join("accounts")
                .join("acct-1")
                .join("daemon")
                .join("ver-2")
                .join("bin")
                .join("daemon.cjs"),
        ];
        for path in &paths {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, SAMPLE_REMOTE_LATCH_DAEMON).unwrap();
        }
        paths
    }

    #[cfg(unix)]
    fn find_test_node() -> Option<std::path::PathBuf> {
        let cursor_node = std::path::PathBuf::from(
            "/Applications/Cursor.app/Contents/Resources/app/resources/helpers/node",
        );
        let node = if cursor_node.is_file() {
            cursor_node
        } else {
            std::path::PathBuf::from("node")
        };
        std::process::Command::new(&node)
            .arg("-v")
            .output()
            .is_ok_and(|out| out.status.success())
            .then_some(node)
    }

    #[cfg(unix)]
    #[test]
    fn remote_latch_patcher_applies_isolates_and_strips_bit_for_bit() {
        use std::process::Command;

        let Some(node) = find_test_node() else {
            return;
        };

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let all_daemons = create_sample_remote_daemons(home);
        let daemon = &all_daemons[0];
        let grok_account_daemon = &all_daemons[3];

        let script_path = home.join("patch-daemon-latch.cjs");
        fs::write(&script_path, super::render_remote_latch_patcher()).unwrap();

        // Apply twice (second must be idempotent no-op).
        for _ in 0..2 {
            let apply = Command::new(&node)
                .arg(&script_path)
                .env("HOME", home)
                .output()
                .unwrap();
            assert!(
                apply.status.success(),
                "remote latch patcher failed: {}",
                String::from_utf8_lossy(&apply.stderr)
            );
        }
        for path in &all_daemons {
            let rewritten = fs::read_to_string(path).unwrap();
            assert_eq!(
                rewritten.matches(super::REMOTE_LATCH_MARKER_START).count(),
                1,
                "expected remote latch marker in {}",
                path.display()
            );
        }

        // Active Remote-SSH BYOK session: isolates latch per model, forces HTTP/1.1, and attaches capability header.
        let active_out = Command::new(&node)
            .arg(grok_account_daemon)
            .args(["--http-compatibility", "http2", "--flag"])
            .env("LC_CURSOR_BYOK", "abcdef012345:25000")
            .env("HTTPS_PROXY", "http://127.0.0.1:25000")
            .output()
            .unwrap();
        assert!(
            active_out.status.success(),
            "patched remote daemon failed: {}",
            String::from_utf8_lossy(&active_out.stderr)
        );
        let active: serde_json::Value = serde_json::from_slice(&active_out.stdout).unwrap();
        assert_eq!(active["officialFirst"]["runtime"], "connect");
        assert_eq!(active["byokAfter"]["runtime"], "managed-local");
        assert_eq!(active["headerSeen"], "1");
        assert_eq!(
            active["cliArgs"],
            serde_json::json!(["--flag", "--http-compatibility", "http1.1"]),
            "active remote session must force --http-compatibility http1.1"
        );

        // Unrelated SSH session (no LC_CURSOR_BYOK): complete no-op and argv untouched.
        let inactive_out = Command::new(&node)
            .arg(daemon)
            .args(["--http-compatibility", "http2", "--flag"])
            .env_remove("LC_CURSOR_BYOK")
            .env_remove("HTTPS_PROXY")
            .env_remove("https_proxy")
            .output()
            .unwrap();
        assert!(inactive_out.status.success());
        let inactive: serde_json::Value = serde_json::from_slice(&inactive_out.stdout).unwrap();
        assert_eq!(inactive["byokAfter"]["runtime"], "connect");
        assert_eq!(inactive["headerSeen"], serde_json::Value::Null);
        assert_eq!(
            inactive["cliArgs"],
            serde_json::json!(["--http-compatibility", "http2", "--flag"]),
            "inactive remote session must leave process.argv untouched"
        );

        // Strip restores original bytes bit-for-bit across all discovered daemons.
        let strip = Command::new(&node)
            .args([script_path.to_str().unwrap(), "--strip"])
            .env("HOME", home)
            .output()
            .unwrap();
        assert!(strip.status.success());
        for path in &all_daemons {
            assert_eq!(
                fs::read_to_string(path).unwrap(),
                SAMPLE_REMOTE_LATCH_DAEMON,
                "strip did not restore {}",
                path.display()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_remote_latch_patcher_and_profile_block_succeed_under_set_eu_without_bundled_node() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let cb_dir = home.join(".cursor-byok");
        fs::create_dir_all(cb_dir.join("clients")).unwrap();
        fs::write(cb_dir.join("clients").join("abcdef012345.crt"), "CERT").unwrap();
        fs::write(cb_dir.join("patch-daemon-latch.cjs"), "process.exit(0);\n").unwrap();

        let patcher_script = format!("{RUN_REMOTE_LATCH_PATCHER_SH}\nrun_remote_latch_patcher\n");
        let patcher_out = Command::new("/bin/sh")
            .args(["-eu", "-c", &patcher_script])
            .env("HOME", home)
            .env("PATH", "/bin:/usr/bin")
            .output()
            .unwrap();
        assert!(
            patcher_out.status.success(),
            "run_remote_latch_patcher aborted under sh -eu with empty HOME: {}",
            String::from_utf8_lossy(&patcher_out.stderr)
        );

        let profile_script = format!(
            "ss() {{ echo 'LISTEN 0 128 127.0.0.1:25002'; }}\n{}\n",
            render_profile_router_block()
        );
        let profile_out = Command::new("/bin/sh")
            .args(["-eu", "-c", &profile_script])
            .env("HOME", home)
            .env("PATH", "/bin:/usr/bin")
            .env("LC_CURSOR_BYOK", "abcdef012345:25002")
            .output()
            .unwrap();
        assert!(
            profile_out.status.success(),
            "profile router block aborted under sh -eu with empty HOME: {}",
            String::from_utf8_lossy(&profile_out.stderr)
        );

        // Directory named `node` must be skipped, and active `.lock` must skip patching.
        fs::create_dir_all(home.join(".cursor-server/bin/00-dir/node")).unwrap();
        let marker = home.join("patcher-ran");
        let fake_node_bin = home.join(".cursor-server/bin/01-bin/node");
        fs::create_dir_all(fake_node_bin.parent().unwrap()).unwrap();
        fs::write(&fake_node_bin, "#!/bin/sh\n: > \"$HOME/patcher-ran\"\n").unwrap();
        fs::set_permissions(&fake_node_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let lock_dir = cb_dir.join(".lock");
        fs::create_dir_all(&lock_dir).unwrap();
        let while_locked = Command::new("/bin/sh")
            .args(["-eu", "-c", &profile_script])
            .env("HOME", home)
            .env("PATH", "/bin:/usr/bin")
            .env("LC_CURSOR_BYOK", "abcdef012345:25002")
            .output()
            .unwrap();
        assert!(
            while_locked.status.success(),
            "profile router block failed while .lock present: {}",
            String::from_utf8_lossy(&while_locked.stderr)
        );
        assert!(
            !marker.exists(),
            "profile router block must skip patch-daemon-latch.cjs while .lock exists"
        );

        fs::remove_dir(&lock_dir).unwrap();
        let after_unlock = Command::new("/bin/sh")
            .args(["-eu", "-c", &profile_script])
            .env("HOME", home)
            .env("PATH", "/bin:/usr/bin")
            .env("LC_CURSOR_BYOK", "abcdef012345:25002")
            .output()
            .unwrap();
        assert!(
            after_unlock.status.success(),
            "profile router block failed after .lock removed: {}",
            String::from_utf8_lossy(&after_unlock.stderr)
        );
        assert!(
            marker.exists(),
            "profile router block should invoke real executable node and skip directory named node"
        );
    }

    #[cfg(unix)]
    #[test]
    fn profile_router_block_runs_cleanly_under_zsh_without_matching_globs() {
        use std::process::Command;

        if !Command::new("zsh")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        fs::create_dir_all(home.join(".cursor-byok").join("clients")).unwrap();
        fs::write(
            home.join(".cursor-byok")
                .join("clients")
                .join("abcdef012345.crt"),
            "CERT",
        )
        .unwrap();
        fs::write(
            home.join(".cursor-byok").join("patch-daemon-latch.cjs"),
            "process.exit(0);\n",
        )
        .unwrap();

        let block = super::render_profile_router_block();
        let script = format!(
            "setopt NOMATCH\nss() {{ echo 'LISTEN 0 128 127.0.0.1:25001'; }}\n{block}\nprintf 'OK:%s\\n' \"$HTTPS_PROXY\"\n"
        );
        let out = Command::new("zsh")
            .args(["-l", "-c", &script])
            .env("HOME", home)
            .env("LC_CURSOR_BYOK", "abcdef012345:25001")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "profile router block failed under zsh NOMATCH: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("OK:http://127.0.0.1:25001"),
            "stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
