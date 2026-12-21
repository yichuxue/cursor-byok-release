//! Makes Cursor route its own traffic to this app.
//!
//! Takeover needs three things at once, and each failure has a different
//! symptom:
//!
//! | What | Who writes it | Without it |
//! |---|---|---|
//! | Cursor points at the local proxy | [`SettingsStore`] | Cursor talks to `api2.cursor.sh` directly |
//! | Cursor trusts the certificates the proxy signs | [`CaManager`] | every `*.cursor.sh` request fails TLS |
//! | Cursor believes it is signed in | [`AccountStore`] | sign-in and quota UI breaks |
//!
//! `process` quits Cursor so freshly written settings take effect immediately.
//! This module is the state machine over the whole lifecycle, and every entry
//! point is safe to call twice.

mod account;
mod ca;
mod daemon_patch;
mod grok_cli;
mod jsonc;
mod process;
mod proxy;
pub mod remote_ssh;
mod settings;
mod state;
mod upstream_proxy;

#[cfg(any(test, target_os = "windows"))]
mod windows;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use parking_lot::{Mutex as SyncMutex, RwLock};
use serde::Serialize;
use tokio::sync::Mutex;

use crate::storage::{FileLock, LockHolder, LockOutcome, describe_holder};

use self::{
    account::AccountStore,
    ca::{CaManager, LoadedCa},
    daemon_patch::CursorDaemonPatcher,
    grok_cli::GrokCliStore,
    proxy::{ProxyRuntime, Routing},
    settings::{ManagedSettings, NoProxyBackup, SettingsStore},
    state::{HarnessState, HarnessStateStore},
};

pub(crate) use self::state::PortChoice;

pub use self::account::request_uses_local_cursor_token;
pub use self::daemon_patch::{AgentsWindowAction, AgentsWindowState, AgentsWindowStatus};
pub use self::grok_cli::{
    GrokCliSettings, GrokCliStatus, GrokSideCallModels, subscribe_grok_side_call_models,
};
pub use self::process::{cursor_app_state, terminate_cursor as quit_cursor};
pub use self::proxy::{
    PER_MODEL_LATCH_HEADER, RequestHead, Routing as ProxyRouting, SELF_CHECK_HEADER,
    UPSTREAM_URL_HEADER, is_cursor_host,
};
#[cfg(feature = "cursor-capture")]
pub use self::proxy::{ProxyCapture, ROUTE_HEADER};
pub use self::remote_ssh::{
    RemoteSsh, RemoteSshHostView, RemoteSshRemoveResultView, RemoteSshStatusView,
};

/// Errors from copying Cursor's files and from running the proxy.
///
/// `Config` and `Process` carry their own description because they report
/// violated invariants of this app ("the CA is not trusted", "Cursor is not
/// running") rather than a wrapped foreign error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Process(String),
    #[error("{0}")]
    Proxy(String),
    #[error("cannot read Cursor's account database: {source}")]
    Database {
        #[source]
        source: sqlx::Error,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl From<sqlx::Error> for Error {
    fn from(source: sqlx::Error) -> Self {
        Self::Database { source }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Whether the system trusts the CA this app generated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaState {
    /// No CA yet.
    Missing,
    /// Generated, but not installed into the system's trust store.
    Untrusted,
    /// Trusted: takeover may start.
    Ready,
    /// The pair is incomplete, mismatched or expired.
    Invalid,
}

/// What the user asked takeover to do.
///
/// A switch at the TSX boundary is a boolean; this is the same two states with
/// a name the state machine can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeoverIntent {
    Enabled,
    Disabled,
}

impl TakeoverIntent {
    #[must_use]
    fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

impl From<bool> for TakeoverIntent {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

/// How much of takeover is actually working right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationState {
    Disabled,
    Enabled,
    /// Settings, proxy, CA or local integrations are not all healthy.
    Degraded,
}

/// What a settings dialog shows. `proxyUrl` is present only while the proxy
/// runs, so the UI can tell "off" from "starting" from "failed".
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessStatus {
    pub platform: String,
    pub ca: CaState,
    pub integration: IntegrationState,
    pub settings_applied: bool,
    pub proxy_url: Option<String>,
    pub proxy_port: Option<u16>,
    /// The port the user chose in system settings. `0` asks the OS to pick;
    /// absent means no choice was saved, so the last bound port is reused.
    pub preferred_proxy_port: Option<u16>,
    /// Where this app keeps `harness.json`, the CA, providers and settings.
    pub data_dir: String,
    pub ca_install_command: Option<String>,
    /// Independent Agents Window (`daemon.cjs`) hook state and staged fallback command.
    pub agents_window: AgentsWindowStatus,
    /// Native `grok` / `cursor-agent` CLI shell wrapper state.
    pub grok_cli: GrokCliStatus,
    /// Number of real `*.cursor.sh` requests observed by the current proxy session.
    pub observed_requests: u64,
    /// Unix timestamp (ms) of the latest observed `*.cursor.sh` request, if any.
    pub last_observed_at_ms: Option<i64>,
    /// Path of the latest observed `*.cursor.sh` request, if any.
    pub last_observed_path: Option<String>,
}

/// Live end-to-end health report produced by [`CursorHarness::diagnose`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "diagnostic report surfaces independent check outcomes cleanly to the UI"
)]
pub struct TakeoverDiagnostic {
    pub proxy_running: bool,
    pub proxy_url: Option<String>,
    pub settings_applied: bool,
    pub ca_state: CaState,
    pub backend_attached: bool,
    pub proxy_roundtrip_ok: bool,
    pub proxy_roundtrip_ms: Option<u64>,
    pub proxy_roundtrip_error: Option<String>,
    pub observed_requests: u64,
    pub last_observed_at_ms: Option<i64>,
    pub last_observed_path: Option<String>,
    pub agents_window_state: AgentsWindowState,
}

/// Where takeover writes. Tests build one of these pointing at temporary files.
#[derive(Debug)]
pub struct HarnessPaths {
    pub settings: SettingsStore,
    pub account: AccountStore,
    pub ca: CaManager,
    pub state: HarnessStateStore,
    pub grok_cli: GrokCliStore,
    daemon_patch: CursorDaemonPatcher,
    /// The app's own directory, shown in system settings.
    pub data_dir: PathBuf,
    takeover_lock: PathBuf,
    allow_auto_restore: bool,
    /// When false, enable never quits real Cursor processes or probes host proxy state.
    /// Tests leave this off so they cannot touch a live Cursor session.
    live_cursor_session: bool,
}

impl HarnessPaths {
    /// Cursor's real files, and this app's own data directory.
    ///
    /// # Errors
    ///
    /// Fails when the home directory cannot be resolved or `~/.cursor-byok`
    /// cannot be created.
    pub fn managed() -> Result<Self> {
        let data_dir = crate::storage::data_dir()?;
        Ok(Self {
            settings: SettingsStore::managed_in(&data_dir)?,
            account: AccountStore::managed()?,
            ca: CaManager::at(data_dir.join("ca")),
            state: HarnessStateStore::at(data_dir.join("harness.json")),
            grok_cli: GrokCliStore::managed(data_dir.clone())?,
            daemon_patch: CursorDaemonPatcher::managed(data_dir.clone()),
            data_dir,
            takeover_lock: crate::storage::takeover_lock_path(),
            allow_auto_restore: !crate::storage::data_dir_contended(),
            live_cursor_session: true,
        })
    }
}

/// The takeover lifecycle. One per app, driven by the settings UI.
pub struct CursorHarness {
    paths: Arc<HarnessPaths>,
    ca_initialization: SyncMutex<()>,
    /// Serializes enable, disable and restoration across the proxy lock's
    /// intentional await gaps. Cursor's files are one shared state machine.
    operation: Mutex<()>,
    takeover_lease: Mutex<Option<FileLock>>,
    routing: Routing,
    proxy: Mutex<ProxyRuntime>,
    /// Whether the user wants takeover, and the port last bound. Mirrors
    /// `harness.json` so the proxy can be restarted on the same port.
    intent: RwLock<HarnessState>,
    #[cfg(feature = "cursor-capture")]
    capture: Option<ProxyCapture>,
}

impl std::fmt::Debug for CursorHarness {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CursorHarness")
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

const SELF_CHECK_TARGET_URL: &str = "https://api2.cursor.sh/aiserver.v1.NetworkService/IsConnected";
const SELF_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

async fn probe_proxy_roundtrip(
    proxy_url: &str,
    ca_cert_path: &std::path::Path,
) -> (bool, Option<u64>, Option<String>) {
    let pem = match tokio::fs::read(ca_cert_path).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return (
                false,
                None,
                Some(format!("Could not read local CA certificate: {error}")),
            );
        }
    };
    let cert = match reqwest::Certificate::from_pem(&pem) {
        Ok(cert) => cert,
        Err(error) => {
            return (
                false,
                None,
                Some(format!("Invalid local CA certificate: {error}")),
            );
        }
    };
    let proxy = match reqwest::Proxy::all(proxy_url) {
        Ok(proxy) => proxy,
        Err(error) => {
            return (
                false,
                None,
                Some(format!("Invalid local proxy URL: {error}")),
            );
        }
    };
    let client = match reqwest::Client::builder()
        .proxy(proxy)
        .tls_built_in_root_certs(false)
        .add_root_certificate(cert)
        .timeout(SELF_CHECK_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            return (
                false,
                None,
                Some(format!(
                    "Could not initialize diagnostic HTTP client: {error}"
                )),
            );
        }
    };
    let started = std::time::Instant::now();
    match client
        .post(SELF_CHECK_TARGET_URL)
        .header("content-type", "application/proto")
        .header(proxy::SELF_CHECK_HEADER, "1")
        .body(Vec::new())
        .send()
        .await
    {
        Ok(response) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            if response.status().is_success() {
                (true, Some(elapsed_ms), None)
            } else {
                (
                    false,
                    Some(elapsed_ms),
                    Some(format!(
                        "Proxy self-check returned HTTP {}",
                        response.status().as_u16()
                    )),
                )
            }
        }
        Err(error) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            (
                false,
                Some(elapsed_ms),
                Some(format!("Proxy round-trip failed: {}", error.without_url())),
            )
        }
    }
}

/// The port takeover falls back to on platforms where it has never bound one.
/// `0` lets the OS pick; the bound port is remembered from then on.
#[cfg(target_os = "windows")]
const DEFAULT_PROXY_PORT: u16 = 39831;
#[cfg(not(target_os = "windows"))]
const DEFAULT_PROXY_PORT: u16 = 0;

impl CursorHarness {
    /// Restores the previous run's intent and port, if any.
    pub fn new(paths: HarnessPaths) -> Self {
        let intent = paths.state.load();
        Self {
            paths: Arc::new(paths),
            ca_initialization: SyncMutex::new(()),
            operation: Mutex::new(()),
            takeover_lease: Mutex::new(None),
            routing: Routing::default(),
            proxy: Mutex::new(ProxyRuntime::default()),
            intent: RwLock::new(intent),
            #[cfg(feature = "cursor-capture")]
            capture: None,
        }
    }

    /// Restores the previous run's intent and attaches MITM traffic capture.
    #[cfg(feature = "cursor-capture")]
    #[must_use]
    pub fn with_capture(paths: HarnessPaths, capture: ProxyCapture) -> Self {
        let mut harness = Self::new(paths);
        capture.enabled.store(
            harness.intent.read().capture_enabled,
            std::sync::atomic::Ordering::Relaxed,
        );
        harness.capture = Some(capture);
        harness
    }

    /// Connects a loopback local service. If takeover is already running, this
    /// also applies its account and settings before local routing begins.
    pub async fn set_backend_addr(
        &self,
        addr: SocketAddr,
        provides: fn(&RequestHead<'_>) -> bool,
    ) -> Result<()> {
        if !addr.ip().is_loopback() {
            return Err(Error::Config(
                "the Cursor backend must be on loopback".into(),
            ));
        }
        let _operation = self.operation.lock().await;
        let (url, port) = {
            let proxy = self.proxy.lock().await;
            (proxy.url(), proxy.port())
        };
        // Publish the new route only after all fallible work succeeds. A failed
        // attach keeps the previous route and the same address can be retried.
        if self.routing.backend() != Some(addr)
            && let Some(url) = url
        {
            if !self.intent.read().enabled || self.ca_state().await != CaState::Ready {
                return Ok(());
            }
            self.refresh_upstream_proxy(port).await;
            let backup = self.apply_for_backend(&url).await?;
            self.record_backup(backup).await?;
        }
        self.routing.set_backend_addr(addr, provides);
        Ok(())
    }

    pub async fn proxy_port(&self) -> Option<u16> {
        self.proxy.lock().await.port()
    }

    /// Drops the proxy a previous, crashed run left in `settings.json`.
    /// Returns `true` when it removed something. A running harness is never stale.
    pub async fn cleanup_stale_settings(&self) -> Result<bool> {
        let _operation = self.operation.lock().await;
        if self.proxy.lock().await.running() {
            return Ok(false);
        }
        let Some(_cleanup_lease) = self.try_acquire_cleanup_lease().await else {
            return Ok(false);
        };
        if self.live_foreign_managed_proxy().await.is_some() {
            return Ok(false);
        }
        let Some(url) = self.saved_proxy_url() else {
            return Ok(false);
        };
        if is_loopback_proxy_listening(&url).await {
            return Ok(false);
        }
        let no_proxy_backup = self.intent.read().saved_no_proxy.clone();
        let cleared = self
            .clear_proxy_settings(&url, no_proxy_backup.as_ref())
            .await?;
        if cleared && no_proxy_backup.is_some() {
            self.update_intent(|intent| {
                intent.saved_no_proxy = None;
            })
            .await?;
        }
        Ok(cleared)
    }

    /// Generates the CA when missing or invalid. Blocking work: run it from a task.
    pub fn initialize_ca(&self) -> Result<()> {
        let _guard = self.ca_initialization.lock();
        self.paths.ca.initialize()
    }

    /// Gracefully shuts down an active takeover when the desktop app is exiting:
    /// 1. Restores Cursor's `settings.json` (original pre-takeover values) and
    ///    removes injected local account rows from `state.vscdb` BEFORE stopping
    ///    the proxy so Cursor never talks to a closed port.
    /// 2. Stops the proxy and cancels/drains all pass-through CONNECT tunnels.
    /// 3. Releases the takeover lease WITHOUT mutating the persisted `enabled`
    ///    preference in `harness.json`, so the next launch restores takeover.
    pub async fn shutdown(&self) {
        let _operation = self.operation.lock().await;
        let running_url = self.proxy.lock().await.url();
        let no_proxy_backup = self.intent.read().saved_no_proxy.clone();
        if let Some(url) = running_url {
            match self
                .clear_proxy_settings(&url, no_proxy_backup.as_ref())
                .await
            {
                Ok(cleared) => {
                    if cleared
                        && no_proxy_backup.is_some()
                        && let Err(error) = self
                            .update_intent(|intent| {
                                intent.saved_no_proxy = None;
                            })
                            .await
                    {
                        tracing::warn!(%error, "could not clear saved noProxy backup during shutdown");
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "could not restore Cursor settings during shutdown");
                }
            }
            if let Err(error) = self.paths.account.cleanup_local_if_injected().await {
                tracing::warn!(%error, "could not clean up injected local Cursor account during shutdown");
            }
            self.proxy.lock().await.stop().await;
        }
        self.release_takeover_lease().await;
    }

    /// The current state, restoring a wanted takeover whose proxy is gone.
    ///
    /// A failed restore is logged, not returned: the screen still needs to show
    /// `degraded` and the reason the proxy is missing, rather than an error
    /// page.
    pub async fn status(&self) -> HarnessStatus {
        let _operation = self.operation.lock().await;
        self.restore().await;
        self.report().await
    }

    /// Turns takeover on or off. Enabling fails before touching Cursor when the
    /// CA is not trusted. The persisted intent is committed before files change.
    ///
    /// # Errors
    ///
    /// Fails when the intent cannot be saved, the CA is missing or untrusted,
    /// or Cursor's settings cannot be written. A failed enable leaves the
    /// persisted intent at `Enabled`, so the next status call retries it.
    pub async fn set_takeover(&self, intent: TakeoverIntent) -> Result<HarnessStatus> {
        let _operation = self.operation.lock().await;
        if intent.is_enabled() && !self.proxy.lock().await.running() {
            if let Some(holder) = self.foreign_takeover_holder().await {
                return Err(conflict_error(holder.as_ref(), None));
            }
            if let Some(live_url) = self.live_foreign_managed_proxy().await {
                return Err(conflict_error(None, Some(&live_url)));
            }
        }
        self.update_intent(|state| state.enabled = intent.is_enabled())
            .await?;

        match intent {
            TakeoverIntent::Enabled => self.enable().await?,
            TakeoverIntent::Disabled => self.disable().await?,
        }
        Ok(self.report().await)
    }

    /// Remembers the port the user asked for; `Some(0)` lets the OS pick and
    /// `None` clears the choice. Takes effect the next time the proxy starts.
    ///
    /// # Errors
    ///
    /// Fails when `harness.json` cannot be written; the in-memory intent then
    /// keeps its previous value.
    pub async fn set_preferred_port(&self, port: Option<u16>) -> Result<HarnessStatus> {
        let _operation = self.operation.lock().await;
        self.update_intent(|intent| intent.preferred_port = PortChoice::from_boundary(port))
            .await?;
        Ok(self.report().await)
    }

    /// Whether outbound Cursor API traffic should be recorded.
    #[cfg(feature = "cursor-capture")]
    #[must_use]
    pub fn capture_enabled(&self) -> bool {
        self.intent.read().capture_enabled
    }

    /// Remembers the capture switch and returns the new value. The caller is
    /// responsible for updating the running proxy's atomic flag.
    ///
    /// # Errors
    ///
    /// Fails when `harness.json` cannot be written; the in-memory intent then
    /// keeps its previous value.
    #[cfg(feature = "cursor-capture")]
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the switch maps 1:1 to a stored boolean; an enum would only move the translation"
    )]
    pub async fn set_capture_enabled(&self, enabled: bool) -> Result<bool> {
        let _operation = self.operation.lock().await;
        self.update_intent(|intent| intent.capture_enabled = enabled)
            .await?;
        let current = self.intent.read().capture_enabled;
        if let Some(capture) = &self.capture {
            capture
                .enabled
                .store(current, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(current)
    }

    /// Enables or disables the independent Agents Window (`daemon.cjs`) hook.
    ///
    /// Enabling requires a trusted CA before touching Cursor files. When direct
    /// writes hit OS permission restrictions, a verified helper script is staged
    /// under `<data_dir>/daemon-patch/` and surfaced in `status.agents_window`.
    pub async fn set_agents_window(&self, intent: TakeoverIntent) -> Result<HarnessStatus> {
        let _operation = self.operation.lock().await;
        if intent.is_enabled() && self.ca_state().await != CaState::Ready {
            return Err(Error::Config(
                "trust the local CA before enabling Agents Window takeover".into(),
            ));
        }
        let paths = Arc::clone(&self.paths);
        blocking("the Agents Window integration task failed", move || {
            paths.daemon_patch.set_enabled(intent)
        })
        .await?;
        Ok(self.report().await)
    }

    /// Launches the staged Agents Window helper script via the platform terminal
    /// or elevation dialog and returns the refreshed harness status.
    pub async fn run_agents_window_command(&self) -> Result<HarnessStatus> {
        let _operation = self.operation.lock().await;
        let paths = Arc::clone(&self.paths);
        blocking("the Agents Window helper launch task failed", move || {
            paths.daemon_patch.run_pending_command()
        })
        .await?;
        Ok(self.report().await)
    }

    /// Opens macOS System Settings -> Privacy & Security -> App Management.
    pub async fn open_app_management_settings(&self) -> Result<()> {
        let _operation = self.operation.lock().await;
        blocking("the macOS App Management settings task failed", || {
            CursorDaemonPatcher::open_app_management_settings()
        })
        .await
    }

    /// Installs or removes the managed shell wrapper for the native `grok` CLI.
    pub async fn set_grok_cli(&self, intent: TakeoverIntent) -> Result<HarnessStatus> {
        let _operation = self.operation.lock().await;
        let paths = Arc::clone(&self.paths);
        blocking("the grok CLI integration task failed", move || {
            paths.grok_cli.set_installed(intent)
        })
        .await?;
        Ok(self.report().await)
    }

    /// Saves the auxiliary call settings for the managed `grokk` CLI launcher
    /// and refreshes the installed launcher script when present.
    pub async fn set_grok_cli_settings(&self, settings: GrokCliSettings) -> Result<HarnessStatus> {
        let _operation = self.operation.lock().await;
        let paths = Arc::clone(&self.paths);
        blocking("the grok CLI settings task failed", move || {
            paths.grok_cli.set_settings(settings)
        })
        .await?;
        Ok(self.report().await)
    }

    /// The one read-modify-write of the intent. Callers hold `operation`.
    async fn update_intent(&self, change: impl FnOnce(&mut HarnessState)) -> Result<()> {
        let mut intent = self.intent.read().clone();
        change(&mut intent);
        self.save_intent(intent.clone()).await?;
        *self.intent.write() = intent;
        Ok(())
    }

    /// Restores a wanted takeover without propagating recovery errors to the
    /// status screen. `report` exposes the resulting degraded state instead.
    async fn restore(&self) {
        if !self.paths.allow_auto_restore {
            tracing::warn!(
                "skipping Cursor takeover auto-restore because another instance owns this data directory"
            );
            return;
        }
        if !self.intent.read().enabled || self.ca_state().await != CaState::Ready {
            return;
        }
        let proxy_url = {
            let proxy = self.proxy.lock().await;
            proxy.running().then(|| proxy.url()).flatten()
        };
        if proxy_url.is_none() {
            if let Some(holder) = self.foreign_takeover_holder().await {
                tracing::info!(
                    holder = %describe_holder(holder.as_ref()),
                    "skipping Cursor takeover auto-restore while another instance holds takeover"
                );
                return;
            }
            if let Some(live_url) = self.live_foreign_managed_proxy().await {
                tracing::info!(
                    proxy_url = %live_url,
                    "skipping Cursor takeover auto-restore while another live proxy is active"
                );
                return;
            }
        }
        let healthy = match proxy_url.as_deref() {
            Some(url) => self
                .managed_settings(Some(url))
                .await
                .is_ok_and(ManagedSettings::is_applied),
            None => false,
        };
        if !healthy && let Err(error) = self.enable().await {
            tracing::warn!(%error, "could not restore Cursor takeover");
        }
    }

    /// Runs an active end-to-end takeover self-check without mutating Cursor
    /// settings or restarting Cursor: checks CA state, local proxy listener,
    /// local backend attachment, a live HTTPS MITM round-trip through the proxy
    /// to `https://api2.cursor.sh/aiserver.v1.NetworkService/IsConnected`,
    /// real observed Cursor traffic, and the local Agents Window hook.
    pub async fn diagnose(&self) -> TakeoverDiagnostic {
        let status = self.report().await;
        let proxy_running = status.proxy_url.is_some();
        let backend_attached = self.routing.has_backend();
        let (proxy_roundtrip_ok, proxy_roundtrip_ms, proxy_roundtrip_error) =
            match (status.proxy_url.as_deref(), backend_attached) {
                (None, _) => (false, None, Some("Local proxy is not running".to_owned())),
                (Some(_), false) => (
                    false,
                    None,
                    Some("Local backend is not attached".to_owned()),
                ),
                (Some(proxy_url), true) => {
                    probe_proxy_roundtrip(proxy_url, &self.paths.ca.cert_path()).await
                }
            };
        TakeoverDiagnostic {
            proxy_running,
            proxy_url: status.proxy_url,
            settings_applied: status.settings_applied,
            ca_state: status.ca,
            backend_attached,
            proxy_roundtrip_ok,
            proxy_roundtrip_ms,
            proxy_roundtrip_error,
            observed_requests: status.observed_requests,
            last_observed_at_ms: status.last_observed_at_ms,
            last_observed_path: status.last_observed_path,
            agents_window_state: status.agents_window.state,
        }
    }

    /// Probes independently, so one unreadable file cannot hide the rest of
    /// the integration state. An inconsistent or unreadable state is degraded.
    async fn report(&self) -> HarnessStatus {
        let ca = self.ca_state().await;
        // Snapshot the proxy under its lock, then drop it before touching the
        // filesystem: `managed_state` reads and parses `settings.json`.
        let (proxy_url, proxy_port, proxy_running, traffic) = {
            let proxy = self.proxy.lock().await;
            (proxy.url(), proxy.port(), proxy.running(), proxy.traffic())
        };
        let foreign_owner = !proxy_running && self.foreign_takeover_holder().await.is_some();
        let (settings_applied, integration) = if foreign_owner {
            (false, IntegrationState::Disabled)
        } else {
            let settings_url = proxy_url.clone().or_else(|| self.saved_proxy_url());
            let settings = self
                .managed_settings(settings_url.as_deref())
                .await
                .inspect_err(|error| tracing::warn!(%error, "could not read Cursor settings"));
            let settings_applied = settings.as_ref().is_ok_and(|state| state.is_applied());
            let integration = match (proxy_running, settings_applied, settings) {
                (false, false, Ok(ManagedSettings::NotConfigured | ManagedSettings::Missing)) => {
                    IntegrationState::Disabled
                }
                (true, true, _) if ca == CaState::Ready && self.intent.read().enabled => {
                    IntegrationState::Enabled
                }
                _ => IntegrationState::Degraded,
            };
            (settings_applied, integration)
        };
        let agents_window = self.agents_window_status().await;
        let grok_cli = self.grok_cli_status(proxy_url.as_deref()).await;
        HarnessStatus {
            platform: std::env::consts::OS.to_owned(),
            ca,
            integration,
            settings_applied,
            proxy_port,
            proxy_url,
            preferred_proxy_port: self.intent.read().preferred_port.as_boundary(),
            data_dir: self.paths.data_dir.display().to_string(),
            ca_install_command: self.paths.ca.install_command(),
            agents_window,
            grok_cli,
            observed_requests: traffic.observed_requests,
            last_observed_at_ms: traffic.last_observed_at_ms,
            last_observed_path: traffic.last_observed_path,
        }
    }

    async fn grok_cli_status(&self, proxy_url: Option<&str>) -> GrokCliStatus {
        let paths = Arc::clone(&self.paths);
        let url = proxy_url.map(str::to_owned);
        match blocking("the grok CLI inspection task failed", move || {
            Ok(paths.grok_cli.status(url.as_deref()))
        })
        .await
        {
            Ok(status) => status,
            Err(error) => {
                tracing::warn!(%error, "could not inspect grok CLI integration");
                self.paths.grok_cli.status(proxy_url)
            }
        }
    }

    /// Reads the CA state. It touches the filesystem and, on macOS, runs
    /// `security`, so it must not block the async runtime.
    async fn ca_state(&self) -> CaState {
        let paths = Arc::clone(&self.paths);
        match blocking("the CA inspection task failed", move || paths.ca.state()).await {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!(%error, "could not inspect the local CA");
                CaState::Invalid
            }
        }
    }

    /// Loads the CA off the async runtime: reading and parsing the key pair is
    /// CPU and file work, and on a network filesystem it can stall.
    async fn ca_load(&self) -> Result<LoadedCa> {
        let paths = Arc::clone(&self.paths);
        blocking("the CA load task failed", move || paths.ca.load()).await
    }

    /// Reads the managed state of Cursor's `settings.json` off the async
    /// thread; the file is a synchronous read and JSONC parse.
    async fn managed_settings(&self, proxy_url: Option<&str>) -> Result<ManagedSettings> {
        let paths = Arc::clone(&self.paths);
        let proxy_url = proxy_url.map(str::to_owned);
        blocking("the settings inspection task failed", move || {
            paths.settings.managed_state(proxy_url.as_deref())
        })
        .await
    }

    /// Writes Cursor's proxy setting off the async thread; Cursor may be
    /// running, so this is a read-modify-write of a JSONC file plus a rename.
    async fn write_proxy_settings(&self, proxy_url: &str) -> Result<NoProxyBackup> {
        let paths = Arc::clone(&self.paths);
        let proxy_url = proxy_url.to_owned();
        blocking("the settings write task failed", move || {
            paths.settings.write_proxy_settings(&proxy_url)
        })
        .await
    }

    /// Clears this app's proxy setting off the async thread. Only a managed,
    /// loopback entry is touched; anything else is left alone, and `false`
    /// reports that nothing matched.
    async fn clear_proxy_settings(
        &self,
        proxy_url: &str,
        no_proxy_backup: Option<&NoProxyBackup>,
    ) -> Result<bool> {
        let paths = Arc::clone(&self.paths);
        let proxy_url = proxy_url.to_owned();
        let no_proxy_backup = no_proxy_backup.cloned();
        blocking("the settings cleanup task failed", move || {
            paths
                .settings
                .clear_proxy_settings(&proxy_url, no_proxy_backup.as_ref())
        })
        .await
    }

    /// Writes `harness.json` off the async thread so a slow disk cannot stall
    /// the operation that holds Cursor's state machine.
    async fn save_intent(&self, intent: HarnessState) -> Result<()> {
        let paths = Arc::clone(&self.paths);
        blocking("the takeover intent save task failed", move || {
            paths.state.save(&intent)
        })
        .await
    }

    fn saved_proxy_url(&self) -> Option<String> {
        self.intent
            .read()
            .proxy_port
            .map(|port| format!("http://127.0.0.1:{port}"))
    }

    async fn enable(&self) -> Result<()> {
        if self.ca_state().await != CaState::Ready {
            return Err(Error::Config(
                "trust the local CA before enabling Cursor takeover".into(),
            ));
        }
        if let LeaseCheck::Contended(holder) = self.acquire_takeover_lease().await? {
            return Err(conflict_error(holder.as_ref(), None));
        }
        let result = self.enable_with_lease().await;
        if result.is_err() && !self.proxy.lock().await.running() {
            self.release_takeover_lease().await;
        }
        result
    }

    async fn enable_with_lease(&self) -> Result<()> {
        // Read the running URL and release the proxy lock before any `.await`:
        // recycling Cursor takes a full process scan and would otherwise
        // block `status()` and `proxy_port()` behind it.
        let (running_url, running_port) = {
            let proxy = self.proxy.lock().await;
            (proxy.url(), proxy.port())
        };
        if running_url.is_none()
            && let Some(live_url) = self.live_foreign_managed_proxy().await
        {
            return Err(conflict_error(None, Some(&live_url)));
        }
        if let Some(url) = running_url {
            self.apply_existing_proxy(&url, running_port).await?;
            return Ok(());
        }
        // Load the CA before taking the proxy lock: reading and parsing the key
        // pair is blocking work, and the proxy lock is held across the start.
        let ca = self.ca_load().await?;
        let mut proxy = self.proxy.lock().await;
        let Some((url, port)) = proxy.url().zip(proxy.port()) else {
            // Reuse the port the user chose, else the one Cursor's settings were
            // already pointed at, so a restart never invalidates them. A saved `0`
            // is the user asking for a fresh OS pick, so it is not a fallback.
            let (preferred_port, proxy_port) = {
                let intent = self.intent.read();
                (intent.preferred_port, intent.proxy_port)
            };
            let preferred = preferred_port.request(proxy_port, DEFAULT_PROXY_PORT);
            let started = proxy
                .start(
                    self.routing.clone(),
                    ca,
                    preferred,
                    #[cfg(feature = "cursor-capture")]
                    self.capture.clone(),
                )
                .await?;
            if preferred != 0 && started.port != preferred {
                tracing::warn!(
                    requested = preferred,
                    actual_port = started.port,
                    "the preferred proxy port was taken"
                );
            }
            let url = started.url.clone();
            let port = started.port;
            // The proxy is running now; release the lock before writing files.
            drop(proxy);

            self.refresh_upstream_proxy(Some(port)).await;

            // Cursor's files and the remembered port must both name the port that
            // is actually open, or the next start leaves Cursor on a dead port. A
            // failure in either write undoes the proxy that is already listening.
            if let Err(error) = self.commit_started_proxy(&url, port).await {
                self.proxy.lock().await.stop().await;
                return Err(error);
            }
            self.quit_cursor_if_running().await;
            return Ok(());
        };
        // Another task started the proxy while this one waited for the lock.
        drop(proxy);
        self.apply_existing_proxy(&url, Some(port)).await?;
        Ok(())
    }

    async fn apply_existing_proxy(&self, url: &str, port: Option<u16>) -> Result<()> {
        let was_applied = self
            .managed_settings(Some(url))
            .await
            .is_ok_and(ManagedSettings::is_applied);
        self.refresh_upstream_proxy(port).await;
        let backup = self.apply(url).await?;
        self.record_backup(backup).await?;
        if !was_applied {
            self.quit_cursor_if_running().await;
        }
        Ok(())
    }

    async fn commit_started_proxy(&self, url: &str, port: u16) -> Result<()> {
        let mut rollback_no_proxy = self.intent.read().saved_no_proxy.clone();
        let applied = match self.apply(url).await {
            Ok(backup) => {
                let no_proxy_for_intent = backup.clone();
                if rollback_no_proxy.is_none() {
                    rollback_no_proxy = Some(backup);
                }
                self.update_intent(|intent| {
                    intent.proxy_port = Some(port);
                    if intent.saved_no_proxy.is_none() {
                        intent.saved_no_proxy = Some(no_proxy_for_intent);
                    }
                })
                .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = applied {
            // A rollback that also fails is worth a log line: Cursor's settings
            // may still name the port that is about to close.
            if let Err(cleanup) = self
                .clear_proxy_settings(url, rollback_no_proxy.as_ref())
                .await
            {
                tracing::warn!(%cleanup, "could not roll back Cursor proxy settings");
            }
            if let Err(cleanup) = self.paths.account.cleanup_local_if_injected().await {
                tracing::warn!(%cleanup, "could not roll back injected local Cursor account");
            }
            return Err(error);
        }
        Ok(())
    }

    /// Clears matching settings and injected local auth rows BEFORE stopping
    /// the proxy: stopping the proxy while Cursor still points at it would
    /// leave Cursor talking to a closed port.
    async fn disable(&self) -> Result<()> {
        let running_url = self.proxy.lock().await.url();
        let no_proxy_backup = self.intent.read().saved_no_proxy.clone();
        if let Some(url) = running_url {
            let cleared = self
                .clear_proxy_settings(&url, no_proxy_backup.as_ref())
                .await?;
            if let Err(error) = self.paths.account.cleanup_local_if_injected().await {
                tracing::warn!(%error, "could not clean up injected local Cursor account");
            }
            if cleared && no_proxy_backup.is_some() {
                self.update_intent(|intent| {
                    intent.saved_no_proxy = None;
                })
                .await?;
            }
            self.proxy.lock().await.stop().await;
            self.release_takeover_lease().await;
            return Ok(());
        }
        if let Some(_cleanup_lease) = self.try_acquire_cleanup_lease().await
            && self.live_foreign_managed_proxy().await.is_none()
            && let Some(url) = self.saved_proxy_url()
            && !is_loopback_proxy_listening(&url).await
        {
            let cleared = self
                .clear_proxy_settings(&url, no_proxy_backup.as_ref())
                .await?;
            if let Err(error) = self.paths.account.cleanup_local_if_injected().await {
                tracing::warn!(%error, "could not clean up injected local Cursor account");
            }
            if cleared && no_proxy_backup.is_some() {
                self.update_intent(|intent| {
                    intent.saved_no_proxy = None;
                })
                .await?;
            }
        }
        self.release_takeover_lease().await;
        Ok(())
    }

    async fn acquire_takeover_lease(&self) -> Result<LeaseCheck> {
        let mut lease = self.takeover_lease.lock().await;
        if lease.is_some() {
            return Ok(LeaseCheck::Acquired);
        }
        let lock_path = self.paths.takeover_lock.clone();
        let data_dir = self.paths.data_dir.clone();
        let outcome = blocking("the takeover lease lock task failed", move || {
            Ok(FileLock::try_acquire(&lock_path, Some(&data_dir))?)
        })
        .await?;
        match outcome {
            LockOutcome::Acquired(lock) => {
                *lease = Some(lock);
                Ok(LeaseCheck::Acquired)
            }
            LockOutcome::HeldByOther(holder) => Ok(LeaseCheck::Contended(holder)),
        }
    }

    async fn release_takeover_lease(&self) {
        *self.takeover_lease.lock().await = None;
    }

    async fn foreign_takeover_holder(&self) -> Option<Option<LockHolder>> {
        if self.takeover_lease.lock().await.is_some() {
            return None;
        }
        let lock_path = self.paths.takeover_lock.clone();
        let data_dir = self.paths.data_dir.clone();
        match blocking("the takeover lock probe task failed", move || {
            Ok(FileLock::try_acquire(&lock_path, Some(&data_dir))?)
        })
        .await
        {
            Ok(LockOutcome::Acquired(lock)) => {
                drop(lock);
                None
            }
            Ok(LockOutcome::HeldByOther(holder)) => Some(holder),
            Err(error) => {
                tracing::warn!(%error, "could not probe takeover lock; assuming contention");
                Some(None)
            }
        }
    }

    /// Acquires and holds the takeover lock for the entire duration of shared
    /// file cleanup (`settings.json` + `daemon.cjs`), preventing TOCTOU races
    /// with another instance enabling takeover concurrently.
    async fn try_acquire_cleanup_lease(&self) -> Option<CleanupLease> {
        if self.takeover_lease.lock().await.is_some() {
            return Some(CleanupLease::AlreadyOwned);
        }
        let lock_path = self.paths.takeover_lock.clone();
        let data_dir = self.paths.data_dir.clone();
        match blocking("the takeover cleanup lock task failed", move || {
            Ok(FileLock::try_acquire(&lock_path, Some(&data_dir))?)
        })
        .await
        {
            Ok(LockOutcome::Acquired(lock)) => Some(CleanupLease::Temporary(lock)),
            Ok(LockOutcome::HeldByOther(_)) => None,
            Err(error) => {
                tracing::warn!(%error, "could not acquire takeover lock for cleanup; skipping");
                None
            }
        }
    }

    async fn live_foreign_managed_proxy(&self) -> Option<String> {
        let paths = Arc::clone(&self.paths);
        let url = blocking("the managed proxy probe task failed", move || {
            paths.settings.active_managed_proxy_url()
        })
        .await
        .ok()
        .flatten()?;
        if is_loopback_proxy_listening(&url).await {
            Some(url)
        } else {
            None
        }
    }

    /// Refreshes the proxy's upstream pass-through configuration from process
    /// env and OS system proxy settings on live sessions.
    async fn refresh_upstream_proxy(&self, self_port: Option<u16>) {
        if !self.paths.live_cursor_session {
            return;
        }
        let routing = self.routing.clone();
        if let Err(error) = blocking("the upstream proxy probe task failed", move || {
            routing.refresh_upstream_proxy(self_port);
            Ok(())
        })
        .await
        {
            tracing::warn!(%error, "could not probe upstream proxy settings");
        }
    }

    /// Points Cursor at a running proxy: the local account when this app serves
    /// the backend, and Cursor's `settings.json`.
    async fn apply(&self, proxy_url: &str) -> Result<NoProxyBackup> {
        if self.routing.has_backend() {
            self.apply_for_backend(proxy_url).await
        } else {
            self.write_proxy_settings(proxy_url).await
        }
    }

    async fn apply_for_backend(&self, proxy_url: &str) -> Result<NoProxyBackup> {
        self.paths.account.inject_if_missing().await?;
        self.write_proxy_settings(proxy_url).await
    }

    /// Keep the initial `http.noProxy` value across re-application.
    async fn record_backup(&self, backup: NoProxyBackup) -> Result<()> {
        if self.intent.read().saved_no_proxy.is_none() {
            self.update_intent(|intent| {
                if intent.saved_no_proxy.is_none() {
                    intent.saved_no_proxy = Some(backup);
                }
            })
            .await?;
        }
        Ok(())
    }

    async fn agents_window_status(&self) -> AgentsWindowStatus {
        let paths = Arc::clone(&self.paths);
        match blocking("the Agents Window inspection task failed", move || {
            Ok(paths.daemon_patch.status())
        })
        .await
        {
            Ok(status) => status,
            Err(error) => {
                tracing::warn!(%error, "could not inspect Agents Window daemon hook");
                AgentsWindowStatus {
                    state: AgentsWindowState::Unreadable,
                    target_paths: Vec::new(),
                    pending_action: None,
                    manual_command: None,
                    can_run_in_terminal: false,
                    can_open_app_management: cfg!(target_os = "macos"),
                }
            }
        }
    }

    /// Quits a running Cursor so freshly written proxy settings take effect on
    /// next launch. Failures are logged: this is an accelerator, never a
    /// requirement.
    async fn quit_cursor_if_running(&self) {
        if !self.paths.live_cursor_session {
            return;
        }
        match process::terminate_cursor().await {
            Ok(true) => tracing::info!("quit Cursor so the proxy settings apply"),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, "could not quit Cursor after applying proxy settings");
            }
        }
    }
}

enum LeaseCheck {
    Acquired,
    Contended(Option<LockHolder>),
}

enum CleanupLease {
    AlreadyOwned,
    Temporary(
        #[expect(
            dead_code,
            reason = "held for the duration of shared-file cleanup so another instance cannot race"
        )]
        FileLock,
    ),
}

fn conflict_error(holder: Option<&LockHolder>, live_url: Option<&str>) -> Error {
    match live_url {
        Some(url) => Error::Config(format!(
            "Cursor takeover is already active on {url} from another instance; stop takeover there first"
        )),
        None => Error::Config(format!(
            "Cursor takeover is already held by {}; stop takeover there first",
            describe_holder(holder)
        )),
    }
}

async fn is_loopback_proxy_listening(proxy_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(proxy_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let Some(port) = parsed.port() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    if !matches!(lower.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        return false;
    }
    let connect_host = host.trim_start_matches('[').trim_end_matches(']');
    tokio::time::timeout(
        std::time::Duration::from_millis(150),
        tokio::net::TcpStream::connect((connect_host, port)),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}

/// Runs one blocking file or process operation on the blocking pool.
///
/// `context` names the operation in the error the caller sees, so a failed
/// blocking task is distinguishable from a failed file operation.
async fn blocking<T: Send + 'static>(
    context: &'static str,
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    if let Ok(current) = tokio::runtime::Handle::try_current() {
        current.spawn_blocking(operation).await.map_err(|error| {
            Error::Process(format!(
                "{context}: the blocking task did not finish: {error}"
            ))
        })?
    } else {
        operation()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[derive(Clone, Copy)]
    enum AutoRestore {
        Allowed,
        Blocked,
    }

    fn harness(dir: &tempfile::TempDir) -> CursorHarness {
        harness_with(dir, dir.path().join("takeover.lock"), AutoRestore::Allowed)
    }

    #[derive(Clone, Copy)]
    enum CaTrust {
        System,
        TrustedForTest,
    }

    fn harness_with_options(
        dir: &tempfile::TempDir,
        takeover_lock: PathBuf,
        auto_restore: AutoRestore,
        daemon_targets: Vec<PathBuf>,
        ca_trust: CaTrust,
    ) -> CursorHarness {
        let ca = match ca_trust {
            CaTrust::System => CaManager::at(dir.path().join("ca")),
            CaTrust::TrustedForTest => CaManager::at_trusted_for_test(dir.path().join("ca")),
        };
        CursorHarness::new(HarnessPaths {
            settings: SettingsStore::at(dir.path().join("settings.json")),
            account: AccountStore::at(dir.path().join("state.vscdb")),
            ca,
            state: HarnessStateStore::at(dir.path().join("harness.json")),
            grok_cli: GrokCliStore::at(
                dir.path().to_path_buf(),
                Some(dir.path().join(".zshrc")),
                dir.path().join("grok-config.toml"),
            ),
            daemon_patch: CursorDaemonPatcher::at(dir.path().to_path_buf(), daemon_targets),
            data_dir: dir.path().to_path_buf(),
            takeover_lock,
            allow_auto_restore: matches!(auto_restore, AutoRestore::Allowed),
            live_cursor_session: false,
        })
    }

    fn harness_with_daemon(
        dir: &tempfile::TempDir,
        takeover_lock: PathBuf,
        auto_restore: AutoRestore,
        daemon_targets: Vec<PathBuf>,
    ) -> CursorHarness {
        harness_with_options(
            dir,
            takeover_lock,
            auto_restore,
            daemon_targets,
            CaTrust::System,
        )
    }

    fn harness_with(
        dir: &tempfile::TempDir,
        takeover_lock: PathBuf,
        auto_restore: AutoRestore,
    ) -> CursorHarness {
        harness_with_daemon(dir, takeover_lock, auto_restore, Vec::new())
    }

    #[tokio::test]
    async fn status_reports_disabled_before_anything_is_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let status = harness(&dir).status().await;

        assert_eq!(status.ca, CaState::Missing);
        assert_eq!(status.integration, IntegrationState::Disabled);
        assert!(!status.settings_applied);
        assert_eq!(status.proxy_url, None);
    }

    #[tokio::test]
    async fn enabling_without_a_trusted_ca_fails_before_touching_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(&dir);
        harness.initialize_ca().unwrap();

        assert!(harness.set_takeover(TakeoverIntent::Enabled).await.is_err());
        assert!(!dir.path().join("settings.json").exists());
        assert!(harness.paths.state.load().enabled);
    }

    #[test]
    fn a_boundary_switch_maps_to_an_intent() {
        assert_eq!(TakeoverIntent::from(true), TakeoverIntent::Enabled);
        assert_eq!(TakeoverIntent::from(false), TakeoverIntent::Disabled);
        assert!(TakeoverIntent::Enabled.is_enabled());
        assert!(!TakeoverIntent::Disabled.is_enabled());
    }

    #[tokio::test]
    async fn disable_clears_settings_and_persists_the_intent() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(&dir);
        fs::write(
            dir.path().join("settings.json"),
            r#"{ "http.noProxy": ["*.corp.local", "*.cursor.sh"] }"#,
        )
        .unwrap();
        let backup = harness
            .paths
            .settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();
        *harness.intent.write() = HarnessState {
            enabled: false,
            proxy_port: Some(41000),
            preferred_port: PortChoice::Unset,
            saved_no_proxy: Some(backup),
            #[cfg(feature = "cursor-capture")]
            capture_enabled: false,
        };

        harness.disable().await.unwrap();

        assert!(
            !harness
                .paths
                .settings
                .managed_state(Some("http://127.0.0.1:41000"))
                .unwrap()
                .is_applied()
        );
        let restored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            restored.get("http.noProxy"),
            Some(&serde_json::json!(["*.corp.local", "*.cursor.sh"]))
        );
        assert!(!harness.paths.state.load().enabled);
        assert_eq!(harness.paths.state.load().saved_no_proxy, None);
    }

    #[tokio::test]
    async fn stale_cleanup_reports_whether_it_removed_anything() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(&dir);

        assert!(!harness.cleanup_stale_settings().await.unwrap());
        fs::write(
            dir.path().join("settings.json"),
            r#"{ "http.noProxy": "*.corp.local" }"#,
        )
        .unwrap();
        let backup = harness
            .paths
            .settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();
        harness
            .paths
            .state
            .save(&HarnessState {
                enabled: false,
                proxy_port: Some(41000),
                preferred_port: PortChoice::Unset,
                saved_no_proxy: Some(backup),
                #[cfg(feature = "cursor-capture")]
                capture_enabled: false,
            })
            .unwrap();
        *harness.intent.write() = harness.paths.state.load();
        assert!(harness.cleanup_stale_settings().await.unwrap());
        let restored: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            restored.get("http.noProxy"),
            Some(&serde_json::json!("*.corp.local"))
        );
        assert_eq!(harness.paths.state.load().saved_no_proxy, None);
    }

    #[tokio::test]
    async fn a_stale_proxy_settings_file_is_degraded() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(&dir);
        harness
            .paths
            .settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();
        *harness.intent.write() = HarnessState {
            enabled: false,
            proxy_port: Some(41000),
            preferred_port: PortChoice::Unset,
            saved_no_proxy: None,
            #[cfg(feature = "cursor-capture")]
            capture_enabled: false,
        };

        let status = harness.status().await;
        assert_eq!(status.integration, IntegrationState::Degraded);
        assert!(status.settings_applied);
    }

    #[tokio::test]
    async fn a_chosen_port_is_remembered_for_the_next_run() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(&dir);

        let status = harness.set_preferred_port(Some(41000)).await.unwrap();

        assert_eq!(status.preferred_proxy_port, Some(41000));
        assert_eq!(
            harness.paths.state.load().preferred_port,
            PortChoice::Fixed(std::num::NonZeroU16::new(41000).unwrap())
        );
        assert_eq!(harness.paths.state.load().proxy_port, None);
    }

    #[tokio::test]
    async fn a_saved_zero_asks_for_a_fresh_os_pick_even_after_a_bind() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(&dir);
        *harness.intent.write() = HarnessState {
            enabled: false,
            proxy_port: Some(41000),
            preferred_port: PortChoice::Unset,
            saved_no_proxy: None,
            #[cfg(feature = "cursor-capture")]
            capture_enabled: false,
        };

        let status = harness.set_preferred_port(Some(0)).await.unwrap();

        assert_eq!(status.preferred_proxy_port, Some(0));
        let intent = harness.intent.read().clone();
        assert_eq!(
            intent
                .preferred_port
                .request(intent.proxy_port, DEFAULT_PROXY_PORT),
            0
        );
    }

    #[test]
    fn the_port_to_bind_prefers_the_choice_over_the_last_bind() {
        let chosen = PortChoice::Fixed(std::num::NonZeroU16::new(42000).unwrap())
            .request(Some(41000), DEFAULT_PROXY_PORT);
        assert_eq!(chosen, 42000);

        let never_chosen = PortChoice::Unset.request(Some(41000), DEFAULT_PROXY_PORT);
        assert_eq!(never_chosen, 41000);

        let first_run = PortChoice::Unset.request(None, DEFAULT_PROXY_PORT);
        assert_eq!(first_run, DEFAULT_PROXY_PORT);

        let os_pick = PortChoice::OsAssigned.request(Some(41000), DEFAULT_PROXY_PORT);
        assert_eq!(os_pick, 0);
    }

    #[tokio::test]
    async fn unreadable_settings_still_return_a_degraded_status() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(&dir);
        fs::write(dir.path().join("settings.json"), "{ not JSONC").unwrap();

        let status = harness.status().await;
        assert_eq!(status.integration, IntegrationState::Degraded);
        assert!(!status.settings_applied);
    }

    #[tokio::test]
    async fn enabling_fails_without_touching_cursor_when_another_instance_holds_takeover_lock() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("shared-takeover.lock");
        let LockOutcome::Acquired(_foreign_lock) =
            FileLock::try_acquire(&lock_path, Some(dir.path())).unwrap()
        else {
            panic!("test lock acquisition must succeed");
        };
        let harness = harness_with(&dir, lock_path, AutoRestore::Allowed);
        harness.initialize_ca().unwrap();

        let err = harness
            .set_takeover(TakeoverIntent::Enabled)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already held"), "{err}");
        assert!(!dir.path().join("settings.json").exists());
        assert!(!harness.paths.state.load().enabled);
    }

    #[tokio::test]
    async fn restore_skips_when_another_instance_holds_takeover_lock_or_auto_restore_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("shared-takeover.lock");
        let LockOutcome::Acquired(foreign_lock) =
            FileLock::try_acquire(&lock_path, Some(dir.path())).unwrap()
        else {
            panic!("test lock acquisition must succeed");
        };
        let harness = harness_with(&dir, lock_path.clone(), AutoRestore::Allowed);
        harness.initialize_ca().unwrap();
        harness
            .paths
            .state
            .save(&HarnessState {
                enabled: true,
                proxy_port: Some(41000),
                preferred_port: PortChoice::Unset,
                saved_no_proxy: None,
                #[cfg(feature = "cursor-capture")]
                capture_enabled: false,
            })
            .unwrap();
        *harness.intent.write() = harness.paths.state.load();

        let status = harness.status().await;
        assert_eq!(status.integration, IntegrationState::Disabled);
        assert!(!status.settings_applied);
        assert!(!dir.path().join("settings.json").exists());
        drop(foreign_lock);

        let contended_dir = tempfile::tempdir().unwrap();
        let contended = harness_with(&contended_dir, lock_path, AutoRestore::Blocked);
        contended.initialize_ca().unwrap();
        contended
            .paths
            .state
            .save(&HarnessState {
                enabled: true,
                proxy_port: Some(41001),
                preferred_port: PortChoice::Unset,
                saved_no_proxy: None,
                #[cfg(feature = "cursor-capture")]
                capture_enabled: false,
            })
            .unwrap();
        *contended.intent.write() = contended.paths.state.load();

        let status = contended.status().await;
        assert_eq!(status.integration, IntegrationState::Disabled);
        assert!(!contended_dir.path().join("settings.json").exists());
    }

    #[tokio::test]
    async fn enabling_fails_when_settings_point_to_a_live_foreign_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let live_url = format!("http://127.0.0.1:{port}");
        let harness = harness(&dir);
        harness.initialize_ca().unwrap();
        harness
            .paths
            .settings
            .write_proxy_settings(&live_url)
            .unwrap();

        let err = harness
            .set_takeover(TakeoverIntent::Enabled)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&live_url), "{err}");
        assert!(
            harness
                .paths
                .settings
                .managed_state(Some(&live_url))
                .unwrap()
                .is_applied()
        );
        assert!(!harness.paths.state.load().enabled);
    }

    #[tokio::test]
    async fn cleanup_and_disable_do_not_clear_settings_owned_by_another_live_instance() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("shared-takeover.lock");
        let LockOutcome::Acquired(foreign_lock) =
            FileLock::try_acquire(&lock_path, Some(dir.path())).unwrap()
        else {
            panic!("test lock acquisition must succeed");
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let live_url = format!("http://127.0.0.1:{port}");
        let harness = harness_with(&dir, lock_path, AutoRestore::Allowed);
        harness
            .paths
            .settings
            .write_proxy_settings(&live_url)
            .unwrap();
        *harness.intent.write() = HarnessState {
            enabled: true,
            proxy_port: Some(port),
            preferred_port: PortChoice::Unset,
            saved_no_proxy: None,
            #[cfg(feature = "cursor-capture")]
            capture_enabled: false,
        };

        assert!(!harness.cleanup_stale_settings().await.unwrap());
        harness
            .set_takeover(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert!(
            harness
                .paths
                .settings
                .managed_state(Some(&live_url))
                .unwrap()
                .is_applied()
        );

        drop(foreign_lock);
        assert!(!harness.cleanup_stale_settings().await.unwrap());
        assert!(
            harness
                .paths
                .settings
                .managed_state(Some(&live_url))
                .unwrap()
                .is_applied()
        );
    }

    const SAMPLE_DAEMON_SCRIPT: &str =
        "\"use strict\";\nvoid runDaemonProcess(process.argv.slice(2)).then(()=>{});\n";

    #[tokio::test]
    async fn main_takeover_never_touches_daemon_cjs_or_degrades_on_it() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, "console.log('unrecognized entrypoint');\n").unwrap();

        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );
        harness.initialize_ca().unwrap();

        let enabled = harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        assert_eq!(enabled.ca, CaState::Ready);
        assert_eq!(enabled.integration, IntegrationState::Enabled);
        assert!(enabled.settings_applied);
        assert_eq!(enabled.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(
            fs::read_to_string(&daemon).unwrap(),
            "console.log('unrecognized entrypoint');\n"
        );

        let polled = harness.status().await;
        assert_eq!(polled.integration, IntegrationState::Enabled);

        let disabled = harness
            .set_takeover(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(disabled.integration, IntegrationState::Disabled);
        assert!(!disabled.settings_applied);
        assert_eq!(disabled.proxy_port, None);
        assert_eq!(harness.proxy_port().await, None);
    }

    #[tokio::test]
    async fn independent_agents_window_switch_respects_ca_and_decouples_from_main_takeover() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let untrusted = harness_with_daemon(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
        );
        // Invariant 1: untrusted CA must never touch daemon.cjs.
        untrusted.initialize_ca().unwrap();
        assert!(
            untrusted
                .set_agents_window(TakeoverIntent::Enabled)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON_SCRIPT);

        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );
        harness.initialize_ca().unwrap();

        // Agents Window can be enabled independently even while main takeover is off.
        let patched_status = harness
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(patched_status.integration, IntegrationState::Disabled);
        assert_eq!(
            patched_status.agents_window.state,
            AgentsWindowState::Enabled
        );
        assert_ne!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON_SCRIPT);

        // Enabling and disabling main takeover leaves the independent daemon hook intact.
        let main_on = harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        assert_eq!(main_on.integration, IntegrationState::Enabled);
        assert_eq!(main_on.agents_window.state, AgentsWindowState::Enabled);

        let main_off = harness
            .set_takeover(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(main_off.integration, IntegrationState::Disabled);
        assert_eq!(main_off.agents_window.state, AgentsWindowState::Enabled);
        assert!(!harness.cleanup_stale_settings().await.unwrap());
        assert_ne!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON_SCRIPT);

        // Even if the CA becomes invalid later, restoring daemon.cjs still works.
        fs::remove_file(harness.paths.ca.cert_path()).unwrap();
        let restored = harness
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(restored.ca, CaState::Invalid);
        assert_eq!(restored.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON_SCRIPT);
    }

    #[tokio::test]
    async fn failed_attach_does_not_publish_the_address_or_skip_the_next_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            Vec::new(),
            CaTrust::TrustedForTest,
        );
        harness.initialize_ca().unwrap();
        harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        let settings = dir.path().join("settings.json");
        let saved = fs::read(&settings).unwrap();
        fs::write(&settings, "{").unwrap();
        let addr = "127.0.0.1:43125".parse().unwrap();
        assert!(harness.set_backend_addr(addr, |_| false).await.is_err());
        assert_eq!(harness.routing.backend(), None);
        assert!(harness.set_backend_addr(addr, |_| false).await.is_err());
        fs::write(&settings, saved).unwrap();
        harness.set_backend_addr(addr, |_| false).await.unwrap();
        assert_eq!(harness.routing.backend(), Some(addr));
        harness
            .set_takeover(TakeoverIntent::Disabled)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn status_and_backend_attach_do_not_write_files_after_ca_becomes_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );
        harness.initialize_ca().unwrap();
        harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();

        // Losing trust alone must degrade the running proxy.
        fs::remove_file(harness.paths.ca.cert_path()).unwrap();
        let invalid = harness.status().await;
        assert_eq!(invalid.integration, IntegrationState::Degraded);
        assert!(invalid.proxy_url.is_some());

        // Neither attaching a new backend nor polling status may write daemon.cjs when CA is invalid.
        let backend: SocketAddr = "127.0.0.1:43124".parse().unwrap();
        harness.set_backend_addr(backend, |_| false).await.unwrap();
        let status = harness.status().await;
        assert_eq!(status.ca, CaState::Invalid);
        assert_eq!(status.integration, IntegrationState::Degraded);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON_SCRIPT);

        let _ = harness.set_takeover(TakeoverIntent::Disabled).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agents_window_permission_denied_stages_command_without_degrading_main_takeover() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("cursor-app");
        fs::create_dir_all(&app_dir).unwrap();
        let daemon = app_dir.join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );
        harness.initialize_ca().unwrap();

        let main_on = harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        assert_eq!(main_on.integration, IntegrationState::Enabled);

        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();

        let staged = harness
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(staged.integration, IntegrationState::Enabled);
        assert_eq!(staged.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );
        assert!(staged.agents_window.manual_command.is_some());

        // Restore write permission and clean up tempdir cleanly.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        harness
            .set_takeover(TakeoverIntent::Disabled)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn commit_rollback_clears_settings_and_stops_proxy_when_intent_save_fails() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let blocked_parent = dir.path().join("blocked-state-parent");
        fs::write(&blocked_parent, b"not a directory").unwrap();

        let harness = CursorHarness::new(HarnessPaths {
            settings: SettingsStore::at(dir.path().join("settings.json")),
            account: AccountStore::at(dir.path().join("state.vscdb")),
            ca: CaManager::at_trusted_for_test(dir.path().join("ca")),
            state: HarnessStateStore::at(blocked_parent.join("harness.json")),
            grok_cli: GrokCliStore::at(
                dir.path().to_path_buf(),
                Some(dir.path().join(".zshrc")),
                dir.path().join("grok-config.toml"),
            ),
            daemon_patch: CursorDaemonPatcher::at(dir.path().to_path_buf(), vec![daemon.clone()]),
            data_dir: dir.path().to_path_buf(),
            takeover_lock: dir.path().join("takeover.lock"),
            allow_auto_restore: true,
            live_cursor_session: false,
        });
        harness.initialize_ca().unwrap();

        assert!(harness.enable().await.is_err());
        assert_eq!(harness.proxy_port().await, None);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON_SCRIPT);
        assert!(
            !harness
                .paths
                .settings
                .managed_state(None)
                .unwrap()
                .is_applied()
        );
    }

    #[tokio::test]
    async fn shutdown_restores_settings_and_cleans_account_without_disabling_saved_intent() {
        use sqlx::Connection as _;

        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.json");
        let state_db_path = dir.path().join("state.vscdb");
        let original = "{\n  // user comment\n  \"http.proxy\": \"http://user:p@ss@corp:8080/p?x=1#frag\",\n  \"http.noProxy\": [\"*.corp.local\", \"*.cursor.sh\"]\n}\n";
        fs::write(&settings_path, original).unwrap();

        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            Vec::new(),
            CaTrust::TrustedForTest,
        );
        harness.initialize_ca().unwrap();
        let backend: SocketAddr = "127.0.0.1:43129".parse().unwrap();
        harness.set_backend_addr(backend, |_| false).await.unwrap();

        let enabled = harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        assert_eq!(enabled.integration, IntegrationState::Enabled);
        assert!(enabled.settings_applied);
        assert!(state_db_path.exists());
        assert!(harness.paths.state.load().enabled);

        harness.shutdown().await;

        assert_eq!(harness.proxy_port().await, None);
        // Saved `enabled` intent must remain true so next launch auto-restores.
        assert!(harness.paths.state.load().enabled);
        let after_shutdown = fs::read_to_string(&settings_path).unwrap();
        assert!(
            after_shutdown.contains("// user comment"),
            "{after_shutdown}"
        );
        let parsed: serde_json::Value = json5::from_str(&after_shutdown).unwrap();
        assert_eq!(
            parsed.get("http.proxy"),
            Some(&serde_json::json!("http://user:p@ss@corp:8080/p?x=1#frag"))
        );
        assert_eq!(
            parsed.get("http.noProxy"),
            Some(&serde_json::json!(["*.corp.local", "*.cursor.sh"]))
        );
        assert!(parsed.get("cursorAgentHost.remoteInferenceRoute").is_none());

        // Injected local account rows must be cleaned up on shutdown.
        let mut conn = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&state_db_path)
                .create_if_missing(false),
        )
        .await
        .unwrap();
        let remaining_auth: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ItemTable WHERE key LIKE 'cursorAuth/%'")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(remaining_auth, 0);
        drop(conn);

        // Next launch (`status()`) restores takeover because `enabled` stayed true.
        let next_launch = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            Vec::new(),
            CaTrust::TrustedForTest,
        );
        let restored = next_launch.status().await;
        assert_eq!(restored.integration, IntegrationState::Enabled);
        assert!(restored.settings_applied);
        assert!(restored.proxy_port.is_some());
        next_launch.shutdown().await;
    }

    #[tokio::test]
    async fn diagnose_verifies_proxy_roundtrip_without_faking_observed_cursor_traffic() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            Vec::new(),
            CaTrust::TrustedForTest,
        );
        harness.initialize_ca().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = listener.local_addr().unwrap();
        let backend_task = tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/aiserver.v1.NetworkService/IsConnected",
                axum::routing::post(|| async {
                    let mut resp = axum::response::Response::new(axum::body::Body::empty());
                    resp.headers_mut().insert(
                        axum::http::header::CONTENT_TYPE,
                        axum::http::HeaderValue::from_static("application/proto"),
                    );
                    resp
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        harness
            .set_backend_addr(backend_addr, |head| {
                head.path == "/aiserver.v1.NetworkService/IsConnected"
            })
            .await
            .unwrap();
        let enabled = harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        assert_eq!(enabled.observed_requests, 0);

        // Self-check must prove HTTPS MITM -> local backend works WITHOUT
        // incrementing real Cursor traffic telemetry.
        let diag = harness.diagnose().await;
        assert!(diag.proxy_running);
        assert!(diag.backend_attached);
        assert!(
            diag.proxy_roundtrip_ok,
            "expected self-check roundtrip ok, error={:?}",
            diag.proxy_roundtrip_error
        );
        assert_eq!(diag.observed_requests, 0);
        assert!(diag.last_observed_at_ms.is_none());

        // A real request (without SELF_CHECK_HEADER) must increment telemetry.
        let pem = fs::read(harness.paths.ca.cert_path()).unwrap();
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(diag.proxy_url.as_deref().unwrap()).unwrap())
            .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
            .build()
            .unwrap();
        let resp = client
            .post(SELF_CHECK_TARGET_URL)
            .header("content-type", "application/proto")
            .body(Vec::new())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);

        let after = harness.diagnose().await;
        assert_eq!(after.observed_requests, 1);
        assert!(after.last_observed_at_ms.is_some());
        assert_eq!(
            after.last_observed_path.as_deref(),
            Some("/aiserver.v1.NetworkService/IsConnected")
        );

        harness.shutdown().await;
        backend_task.abort();
    }

    #[tokio::test]
    async fn diagnose_without_backend_never_probes_upstream_or_reports_roundtrip_ok() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            Vec::new(),
            CaTrust::TrustedForTest,
        );
        harness.initialize_ca().unwrap();

        let enabled = harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        assert_eq!(
            enabled.observed_requests, 0,
            "fresh proxy starts with 0 observed requests"
        );

        let diag = harness.diagnose().await;
        assert!(diag.proxy_running, "proxy should be running");
        assert!(!diag.backend_attached, "no backend was attached");
        assert!(
            !diag.proxy_roundtrip_ok,
            "diagnose must not report roundtrip ok without a backend"
        );
        assert_eq!(
            diag.proxy_roundtrip_error.as_deref(),
            Some("Local backend is not attached"),
            "diagnose should report missing local backend"
        );
        assert_eq!(
            diag.observed_requests, 0,
            "diagnose without backend must not increment observed_requests"
        );

        let (ok, _, error) = probe_proxy_roundtrip(
            diag.proxy_url.as_deref().unwrap(),
            &harness.paths.ca.cert_path(),
        )
        .await;
        assert!(!ok, "backendless self-check probe must fail closed locally");
        assert_eq!(
            error.as_deref(),
            Some("Proxy self-check returned HTTP 503"),
            "proxy must return 503 for self-check without backend instead of forwarding upstream"
        );
        assert_eq!(
            harness.status().await.observed_requests,
            0,
            "self-check probe must not increment observed_requests"
        );

        harness.shutdown().await;
    }
}
