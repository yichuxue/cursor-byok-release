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
    daemon_patch::{CursorDaemonPatcher, InspectMode, PatchOutcome, PendingCommandOutcome},
    grok_cli::GrokCliStore,
    proxy::{ProxyRuntime, Routing},
    settings::{ManagedSettings, NoProxyBackup, SettingsStore},
    state::{HarnessState, HarnessStateStore},
};

pub(crate) use self::state::PortChoice;

pub use self::account::request_uses_local_cursor_token;
pub use self::ca::CaTrustInstallOutcome;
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

    /// Generates the CA when missing or invalid. Test-only helper; production
    /// callers go through [`Self::install_ca_trust`].
    #[cfg(test)]
    pub fn initialize_ca(&self) -> Result<()> {
        let _guard = self.ca_initialization.lock();
        self.paths.ca.initialize()
    }

    /// Generates the CA if missing or invalid, triggers the platform trust
    /// authorization prompt for `<data_dir>/ca/ca.crt`, and re-checks trust.
    ///
    /// Must only be invoked from an explicit user action; never called
    /// automatically on startup or takeover toggles. Blocking work: run from a task.
    pub fn install_ca_trust(&self) -> Result<CaTrustInstallOutcome> {
        let _guard = self.ca_initialization.lock();
        self.paths.ca.install_trust()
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
    /// Contended read-only instances never mutate shared state and reject writes.
    pub async fn set_agents_window(&self, intent: TakeoverIntent) -> Result<HarnessStatus> {
        let _operation = self.operation.lock().await;
        if !self.paths.allow_auto_restore {
            return Err(Error::Config(
                "another Cursor BYOK instance owns this data directory; Agents Window settings are read-only in this instance"
                    .into(),
            ));
        }
        if intent.is_enabled() {
            if self.ca_state().await != CaState::Ready {
                return Err(Error::Config(
                    "trust the local CA before enabling Agents Window takeover".into(),
                ));
            }
            let paths = Arc::clone(&self.paths);
            let outcome = blocking("the Agents Window integration task failed", move || {
                paths.daemon_patch.set_enabled(TakeoverIntent::Enabled)
            })
            .await?;
            if outcome == PatchOutcome::Completed {
                self.update_intent(|state| state.agents_window_enabled = true)
                    .await?;
            }
        } else {
            let paths = Arc::clone(&self.paths);
            let outcome = blocking("the Agents Window integration task failed", move || {
                paths.daemon_patch.restore_all_defer_cleanup()
            })
            .await?;
            if outcome == PatchOutcome::Completed {
                if self.intent.read().agents_window_enabled {
                    self.update_intent(|state| state.agents_window_enabled = false)
                        .await?;
                }
                let paths = Arc::clone(&self.paths);
                blocking("the Agents Window cleanup task failed", move || {
                    paths.daemon_patch.finalize_disable();
                    Ok(())
                })
                .await?;
            }
        }
        Ok(self.report().await)
    }

    /// Launches the staged Agents Window helper script via the platform terminal
    /// or elevation dialog and returns the refreshed harness status.
    /// Contended read-only instances reject helper launches to uphold the
    /// single-writer contract over `<data_dir>/daemon-patch/` and `harness.json`.
    pub async fn run_agents_window_command(&self) -> Result<HarnessStatus> {
        let _operation = self.operation.lock().await;
        if !self.paths.allow_auto_restore {
            return Err(Error::Config(
                "another Cursor BYOK instance owns this data directory; Agents Window helper commands cannot run from a read-only instance"
                    .into(),
            ));
        }
        let ca_state = self.ca_state().await;
        let paths = Arc::clone(&self.paths);
        let outcome = blocking("the Agents Window helper launch task failed", move || {
            paths.daemon_patch.run_pending_command(ca_state)
        })
        .await?;
        let completed_action = match outcome {
            PendingCommandOutcome::AlreadyCompleted(action) => Some(action),
            PendingCommandOutcome::Launched => {
                let paths = Arc::clone(&self.paths);
                blocking("the Agents Window inspection task failed", move || {
                    Ok(paths
                        .daemon_patch
                        .inspect_with_mode(InspectMode::ReadOnly)
                        .completed_pending)
                })
                .await?
            }
        };
        if let Some(action) = completed_action {
            let desired = matches!(action, AgentsWindowAction::Apply);
            if self.intent.read().agents_window_enabled != desired {
                self.update_intent(|intent| intent.agents_window_enabled = desired)
                    .await?;
            }
        }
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
        let status = {
            let _operation = self.operation.lock().await;
            self.report().await
        };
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
            ca_install_command: matches!(ca, CaState::Untrusted)
                .then(|| self.paths.ca.install_command())
                .flatten(),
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
        let allow_reconcile = self.paths.allow_auto_restore;
        if !allow_reconcile {
            // Read-only contended instance: sample daemon.cjs + pending/direct-restore
            // BEFORE reading harness.json so every interleaving with the primary's
            // writer order (W1 persist harness.json -> W2 delete pending/direct-restore)
            // never misclassifies an active Restore as Overwritten.
            let paths = Arc::clone(&self.paths);
            let (inspection, disk_intent_enabled) =
                match blocking("the Agents Window inspection task failed", move || {
                    let inspection = paths.daemon_patch.inspect_with_mode(InspectMode::ReadOnly);
                    let disk_intent = paths.state.load().agents_window_enabled;
                    Ok((inspection, disk_intent))
                })
                .await
                {
                    Ok(result) => result,
                    Err(error) => {
                        tracing::warn!(%error, "could not inspect Agents Window daemon hook");
                        return AgentsWindowStatus {
                            state: AgentsWindowState::Unreadable,
                            target_paths: Vec::new(),
                            pending_action: None,
                            manual_command: None,
                            can_run_in_terminal: false,
                            can_open_app_management: cfg!(target_os = "macos"),
                        };
                    }
                };
            let mut status = inspection.status;
            if status.state == AgentsWindowState::Disabled
                && inspection.completed_pending != Some(AgentsWindowAction::Restore)
                && disk_intent_enabled
            {
                status.state = AgentsWindowState::Overwritten;
            }
            return status;
        }

        // Primary instance:
        // 1) Observe without consuming pending.json / direct-restore.json.
        let paths = Arc::clone(&self.paths);
        let probe = match blocking("the Agents Window inspection task failed", move || {
            Ok(paths.daemon_patch.inspect_with_mode(InspectMode::ReadOnly))
        })
        .await
        {
            Ok(inspection) => inspection,
            Err(error) => {
                tracing::warn!(%error, "could not inspect Agents Window daemon hook");
                return AgentsWindowStatus {
                    state: AgentsWindowState::Unreadable,
                    target_paths: Vec::new(),
                    pending_action: None,
                    manual_command: None,
                    can_run_in_terminal: false,
                    can_open_app_management: cfg!(target_os = "macos"),
                };
            }
        };

        // 2) Persist intent to harness.json BEFORE deleting completion evidence.
        if probe.completed_pending == Some(AgentsWindowAction::Restore) {
            if self.intent.read().agents_window_enabled
                && let Err(error) = self
                    .update_intent(|intent| intent.agents_window_enabled = false)
                    .await
            {
                tracing::warn!(%error, "could not clear Agents Window intent after staged restore");
            }
        } else if (probe.completed_pending == Some(AgentsWindowAction::Apply)
            || matches!(
                probe.status.state,
                AgentsWindowState::Enabled | AgentsWindowState::Outdated
            ))
            && probe.status.pending_action != Some(AgentsWindowAction::Restore)
            && !self.intent.read().agents_window_enabled
            && let Err(error) = self
                .update_intent(|intent| intent.agents_window_enabled = true)
                .await
        {
            tracing::warn!(%error, "could not persist observed Agents Window intent");
        }

        // 3) Reconcile disk artifacts, consuming completed pending/direct-restore
        //    ONLY when the durably persisted intent matches the completed action.
        let persisted_intent_enabled = self.intent.read().agents_window_enabled;
        let paths = Arc::clone(&self.paths);
        let inspection = match blocking("the Agents Window reconcile task failed", move || {
            Ok(paths
                .daemon_patch
                .inspect_with_mode(InspectMode::Reconcile {
                    persisted_intent_enabled,
                }))
        })
        .await
        {
            Ok(inspection) => inspection,
            Err(error) => {
                tracing::warn!(%error, "could not reconcile Agents Window daemon hook");
                probe
            }
        };

        let mut status = inspection.status;
        if status.state == AgentsWindowState::Disabled
            && inspection.completed_pending != Some(AgentsWindowAction::Restore)
            && persisted_intent_enabled
        {
            status.state = AgentsWindowState::Overwritten;
        }
        status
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
            agents_window_enabled: false,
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
                agents_window_enabled: false,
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
            agents_window_enabled: false,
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
            agents_window_enabled: false,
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
                agents_window_enabled: false,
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
                agents_window_enabled: false,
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
            agents_window_enabled: false,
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

    #[tokio::test]
    async fn agents_window_intent_detects_cursor_update_overwrite_and_never_auto_patches() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let make_harness = || {
            harness_with_options(
                &dir,
                dir.path().join("takeover.lock"),
                AutoRestore::Allowed,
                vec![daemon.clone()],
                CaTrust::TrustedForTest,
            )
        };

        let harness = make_harness();
        harness.initialize_ca().unwrap();

        // Initially never enabled -> Disabled.
        assert_eq!(
            harness.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert_eq!(
            harness.diagnose().await.agents_window_state,
            AgentsWindowState::Disabled
        );
        assert!(!harness.paths.state.load().agents_window_enabled);

        // 1) Enabling Agents Window persists intent; toggling main takeover,
        //    shutting down, and reloading do not erase it.
        let enabled = harness
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(enabled.agents_window.state, AgentsWindowState::Enabled);
        assert!(harness.paths.state.load().agents_window_enabled);

        harness.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        harness
            .set_takeover(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert!(harness.paths.state.load().agents_window_enabled);
        harness.shutdown().await;
        assert!(harness.paths.state.load().agents_window_enabled);

        let reloaded = make_harness();
        assert!(reloaded.paths.state.load().agents_window_enabled);
        assert_eq!(
            reloaded.status().await.agents_window.state,
            AgentsWindowState::Enabled
        );

        // 2) Simulate Cursor update overwriting daemon.cjs with a newer clean file.
        let updated_cursor_daemon = format!("// Cursor 4.0.0\n{SAMPLE_DAEMON_SCRIPT}");
        fs::write(&daemon, &updated_cursor_daemon).unwrap();

        // status(), diagnose(), and enabling main takeover must report Overwritten
        // and NEVER implicitly modify daemon.cjs.
        let status_after_update = reloaded.status().await;
        assert_eq!(
            status_after_update.agents_window.state,
            AgentsWindowState::Overwritten
        );
        let diag_after_update = reloaded.diagnose().await;
        assert_eq!(
            diag_after_update.agents_window_state,
            AgentsWindowState::Overwritten
        );
        assert_eq!(fs::read_to_string(&daemon).unwrap(), updated_cursor_daemon);

        let main_on = reloaded
            .set_takeover(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(main_on.integration, IntegrationState::Enabled);
        assert_eq!(main_on.agents_window.state, AgentsWindowState::Overwritten);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), updated_cursor_daemon);

        let diag_while_running = reloaded.diagnose().await;
        assert_eq!(
            diag_while_running.agents_window_state,
            AgentsWindowState::Overwritten
        );
        assert_eq!(fs::read_to_string(&daemon).unwrap(), updated_cursor_daemon);

        // 3) Re-enabling explicitly patches the updated daemon.cjs and restores Enabled.
        let reenabled = reloaded
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(reenabled.agents_window.state, AgentsWindowState::Enabled);
        assert_eq!(
            reloaded.diagnose().await.agents_window_state,
            AgentsWindowState::Enabled
        );
        assert_ne!(fs::read_to_string(&daemon).unwrap(), updated_cursor_daemon);

        // 4) Explicitly disabling clears the persisted intent so clean daemon.cjs
        //    is reported as normal Disabled thereafter.
        let disabled = reloaded
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(disabled.agents_window.state, AgentsWindowState::Disabled);
        assert!(!reloaded.paths.state.load().agents_window_enabled);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), updated_cursor_daemon);
        assert_eq!(
            reloaded.diagnose().await.agents_window_state,
            AgentsWindowState::Disabled
        );

        reloaded.shutdown().await;
    }

    #[tokio::test]
    async fn agents_window_preexisting_patch_syncs_intent_and_dismissing_overwritten_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        // Simulate a user who patched daemon.cjs before `agentsWindowEnabled` existed.
        let patcher = CursorDaemonPatcher::at(dir.path().to_path_buf(), vec![daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        fs::write(
            dir.path().join("harness.json"),
            r#"{"enabled": false, "proxyPort": 41000}"#,
        )
        .unwrap();

        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );
        assert!(!harness.paths.state.load().agents_window_enabled);

        let status = harness.status().await;
        assert_eq!(status.agents_window.state, AgentsWindowState::Enabled);
        assert!(harness.paths.state.load().agents_window_enabled);

        // Cursor update replaces daemon.cjs -> detected as Overwritten.
        let clean_update = format!("// Cursor 4.1.0\n{SAMPLE_DAEMON_SCRIPT}");
        fs::write(&daemon, &clean_update).unwrap();
        assert_eq!(
            harness.diagnose().await.agents_window_state,
            AgentsWindowState::Overwritten
        );

        // Explicitly disabling while Overwritten clears intent without modifying daemon.cjs.
        let dismissed = harness
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(dismissed.agents_window.state, AgentsWindowState::Disabled);
        assert!(!harness.paths.state.load().agents_window_enabled);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), clean_update);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agents_window_staged_permission_actions_keep_intent_consistent() {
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

        // First-time enable blocked by permissions: stays Disabled (not Overwritten).
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged_apply = harness
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(
            staged_apply.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert_eq!(
            staged_apply.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );
        assert!(!harness.paths.state.load().agents_window_enabled);

        // Running the staged apply script externally then polling status records intent.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let apply_script = dir.path().join("daemon-patch").join("apply.sh");
        let applied = std::process::Command::new("sh")
            .arg(&apply_script)
            .output()
            .unwrap();
        assert!(applied.status.success());

        let after_apply = harness.status().await;
        assert_eq!(after_apply.agents_window.state, AgentsWindowState::Enabled);
        assert!(harness.paths.state.load().agents_window_enabled);

        // Staged disable blocked by permissions keeps intent until restore actually completes.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged_restore = harness
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(
            staged_restore.agents_window.state,
            AgentsWindowState::Enabled
        );
        assert_eq!(
            staged_restore.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        assert!(harness.paths.state.load().agents_window_enabled);

        // Running the staged restore script clears intent so status reports Disabled (not Overwritten).
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let restore_script = dir.path().join("daemon-patch").join("restore.sh");
        let restored = std::process::Command::new("sh")
            .arg(&restore_script)
            .output()
            .unwrap();
        assert!(restored.status.success());

        let after_restore = harness.status().await;
        assert_eq!(
            after_restore.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert!(!harness.paths.state.load().agents_window_enabled);
    }

    #[tokio::test]
    async fn auto_restore_after_crash_preserves_agents_window_intent_without_modifying_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let make_harness = || {
            harness_with_options(
                &dir,
                dir.path().join("takeover.lock"),
                AutoRestore::Allowed,
                vec![daemon.clone()],
                CaTrust::TrustedForTest,
            )
        };

        let first = make_harness();
        first.initialize_ca().unwrap();
        first.set_preferred_port(Some(0)).await.unwrap();
        first
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        let running = first.set_takeover(TakeoverIntent::Enabled).await.unwrap();
        assert_eq!(running.integration, IntegrationState::Enabled);
        assert!(first.paths.state.load().enabled);
        assert!(first.paths.state.load().agents_window_enabled);

        // Simulate crash/restart without shutdown: stop proxy & release lock while
        // keeping `enabled = true` and `agents_window_enabled = true` in harness.json.
        first.proxy.lock().await.stop().await;
        first.release_takeover_lease().await;
        drop(first);

        // Cursor updates while app was down, overwriting daemon.cjs with a clean file.
        let clean_update = format!("// Cursor 4.2.0\n{SAMPLE_DAEMON_SCRIPT}");
        fs::write(&daemon, &clean_update).unwrap();

        // Next launch executes `restore()` inside `status()`.
        let restarted = make_harness();
        let restored = restarted.status().await;
        assert_eq!(restored.integration, IntegrationState::Enabled);
        assert!(restored.settings_applied);
        assert!(restored.proxy_port.is_some());
        assert_eq!(restored.agents_window.state, AgentsWindowState::Overwritten);
        assert_eq!(
            restarted.diagnose().await.agents_window_state,
            AgentsWindowState::Overwritten
        );
        assert_eq!(fs::read_to_string(&daemon).unwrap(), clean_update);
        let persisted = restarted.paths.state.load();
        assert!(persisted.enabled);
        assert!(persisted.agents_window_enabled);
        assert_eq!(persisted.preferred_port, PortChoice::OsAssigned);

        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn preexisting_outdated_patch_syncs_intent_while_preserving_other_harness_fields() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        let outdated_daemon = format!(
            "/* >>> cursor-byok daemon-proxy >>> */\n// legacy hook\n/* <<< cursor-byok daemon-proxy <<< */\n{SAMPLE_DAEMON_SCRIPT}"
        );
        fs::write(&daemon, &outdated_daemon).unwrap();
        fs::write(
            dir.path().join("harness.json"),
            r#"{"enabled": false, "proxyPort": 41000, "preferredPort": 42000}"#,
        )
        .unwrap();

        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );

        let status = harness.status().await;
        assert_eq!(status.agents_window.state, AgentsWindowState::Outdated);
        let persisted = harness.paths.state.load();
        assert!(persisted.agents_window_enabled);
        assert!(!persisted.enabled);
        assert_eq!(persisted.proxy_port, Some(41000));
        assert_eq!(
            persisted.preferred_port,
            PortChoice::Fixed(std::num::NonZeroU16::new(42000).unwrap())
        );

        // Subsequent Cursor update replacing daemon.cjs with a clean file reports Overwritten.
        let clean_update = format!("// Cursor 4.3.0\n{SAMPLE_DAEMON_SCRIPT}");
        fs::write(&daemon, &clean_update).unwrap();
        assert_eq!(
            harness.diagnose().await.agents_window_state,
            AgentsWindowState::Overwritten
        );
    }

    #[tokio::test]
    async fn contended_readonly_instance_never_writes_harness_json_during_status_or_diagnose() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        // Pre-existing patched daemon.cjs while harness.json lacks `agentsWindowEnabled`.
        let patcher = CursorDaemonPatcher::at(dir.path().to_path_buf(), vec![daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        let original_json =
            "{\n  \"enabled\": true,\n  \"proxyPort\": 41000,\n  \"preferredPort\": 42000\n}\n";
        let state_path = dir.path().join("harness.json");
        fs::write(&state_path, original_json).unwrap();

        let contended = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Blocked,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );

        assert_eq!(
            contended.status().await.agents_window.state,
            AgentsWindowState::Enabled
        );
        assert_eq!(
            contended.diagnose().await.agents_window_state,
            AgentsWindowState::Enabled
        );
        assert_eq!(fs::read_to_string(&state_path).unwrap(), original_json);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn overwritten_staged_apply_and_run_pending_command_after_manual_completion() {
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

        // 1) Enable, then simulate Cursor update overwriting daemon.cjs -> Overwritten.
        harness
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        let clean_update = format!("// Cursor 4.4.0\n{SAMPLE_DAEMON_SCRIPT}");
        fs::write(&daemon, &clean_update).unwrap();
        assert_eq!(
            harness.status().await.agents_window.state,
            AgentsWindowState::Overwritten
        );

        // 2) Re-enabling under Overwritten when directory is non-writable stages Apply
        //    while keeping state Overwritten and preserving intent.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged_reenable = harness
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(
            staged_reenable.agents_window.state,
            AgentsWindowState::Overwritten
        );
        assert_eq!(
            staged_reenable.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );
        assert!(staged_reenable.agents_window.manual_command.is_some());
        assert!(harness.paths.state.load().agents_window_enabled);

        // Run apply.sh manually, then trigger run_agents_window_command(): must succeed
        // cleanly and report Enabled.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let apply_script = dir.path().join("daemon-patch").join("apply.sh");
        assert!(
            std::process::Command::new("sh")
                .arg(&apply_script)
                .output()
                .unwrap()
                .status
                .success()
        );
        let after_run_apply = harness.run_agents_window_command().await.unwrap();
        assert_eq!(
            after_run_apply.agents_window.state,
            AgentsWindowState::Enabled
        );
        assert_eq!(after_run_apply.agents_window.pending_action, None);
        assert!(harness.paths.state.load().agents_window_enabled);

        // 3) Stage Restore when directory is non-writable, run restore.sh manually, then
        //    call run_agents_window_command() directly (before any status() poll):
        //    must clear agents_window_enabled and report Disabled (never Overwritten).
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged_restore = harness
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(
            staged_restore.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        assert!(harness.paths.state.load().agents_window_enabled);

        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let restore_script = dir.path().join("daemon-patch").join("restore.sh");
        assert!(
            std::process::Command::new("sh")
                .arg(&restore_script)
                .output()
                .unwrap()
                .status
                .success()
        );

        let after_run_restore = harness.run_agents_window_command().await.unwrap();
        assert_eq!(
            after_run_restore.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert_eq!(after_run_restore.agents_window.pending_action, None);
        assert!(!harness.paths.state.load().agents_window_enabled);
        assert_eq!(
            harness.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert_eq!(
            harness.diagnose().await.agents_window_state,
            AgentsWindowState::Disabled
        );
    }

    #[tokio::test]
    async fn ca_install_command_is_only_reported_when_ca_is_untrusted() {
        let dir = tempfile::tempdir().unwrap();
        let untrusted = harness(&dir);
        assert_eq!(untrusted.status().await.ca, CaState::Missing);
        assert_eq!(
            untrusted.status().await.ca_install_command,
            None,
            "missing CA has no cert file on disk yet"
        );

        untrusted.initialize_ca().unwrap();
        let after_init = untrusted.status().await;
        assert_eq!(after_init.ca, CaState::Untrusted);
        assert!(
            after_init.ca_install_command.is_some(),
            "untrusted valid CA must surface the manual fallback command"
        );

        std::fs::write(untrusted.paths.ca.cert_path(), "corrupted").unwrap();
        let invalid = untrusted.status().await;
        assert_eq!(invalid.ca, CaState::Invalid);
        assert_eq!(
            invalid.ca_install_command, None,
            "invalid CA must not suggest trusting a corrupted cert"
        );

        let trusted_dir = tempfile::tempdir().unwrap();
        let ready = harness_with_options(
            &trusted_dir,
            trusted_dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            Vec::new(),
            CaTrust::TrustedForTest,
        );
        ready.initialize_ca().unwrap();
        let ready_status = ready.status().await;
        assert_eq!(ready_status.ca, CaState::Ready);
        assert_eq!(
            ready_status.ca_install_command, None,
            "trusted CA must not surface an install command"
        );
    }

    #[tokio::test]
    async fn ca_trust_boundary_and_agents_window_overwritten_intent_coexist_safely() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        let clean_update = format!("// Cursor 4.5.0\n{SAMPLE_DAEMON_SCRIPT}");
        fs::write(&daemon, &clean_update).unwrap();
        // Simulate persisted user intent (`agentsWindowEnabled: true`) while CA is untrusted
        // and Cursor update has already overwritten `daemon.cjs`.
        fs::write(
            dir.path().join("harness.json"),
            r#"{"enabled": false, "agentsWindowEnabled": true}"#,
        )
        .unwrap();

        let harness = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
            CaTrust::System,
        );
        harness.initialize_ca().unwrap();

        let status = harness.status().await;
        assert_eq!(status.ca, CaState::Untrusted);
        assert!(
            status.ca_install_command.is_some(),
            "untrusted CA must surface manual fallback command"
        );
        assert_eq!(status.agents_window.state, AgentsWindowState::Overwritten);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), clean_update);

        let diag = harness.diagnose().await;
        assert_eq!(diag.ca_state, CaState::Untrusted);
        assert_eq!(diag.agents_window_state, AgentsWindowState::Overwritten);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), clean_update);

        // Attempting to re-enable while CA is untrusted must be rejected without
        // touching daemon.cjs or erasing the user's overwritten intent.
        let err = harness
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .to_lowercase()
                .contains("trust the local ca"),
            "unexpected error: {err}"
        );
        assert!(harness.paths.state.load().agents_window_enabled);
        assert_eq!(
            harness.status().await.agents_window.state,
            AgentsWindowState::Overwritten
        );
        assert_eq!(fs::read_to_string(&daemon).unwrap(), clean_update);

        // Explicitly dismissing ("Turn off") is allowed even before CA trust and
        // clears the persisted intent without touching daemon.cjs.
        let dismissed = harness
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(dismissed.agents_window.state, AgentsWindowState::Disabled);
        assert!(!harness.paths.state.load().agents_window_enabled);
        assert_eq!(fs::read_to_string(&daemon).unwrap(), clean_update);
        assert_eq!(
            harness.diagnose().await.agents_window_state,
            AgentsWindowState::Disabled
        );
    }

    fn snapshot_directory_tree(
        root: &std::path::Path,
    ) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut entries = std::collections::BTreeMap::new();
        if !root.exists() {
            return entries;
        }
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let rel = path.strip_prefix(root).unwrap().to_path_buf();
                    entries.insert(rel, fs::read(&path).unwrap());
                }
            }
        }
        entries
    }

    #[cfg(unix)]
    fn harness_with_launcher<F>(
        dir: &tempfile::TempDir,
        auto_restore: AutoRestore,
        daemon_targets: Vec<PathBuf>,
        ca_trust: CaTrust,
        launcher: F,
    ) -> CursorHarness
    where
        F: Fn(AgentsWindowAction, &std::path::Path) -> Result<()> + Send + Sync + 'static,
    {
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
            daemon_patch: CursorDaemonPatcher::at(dir.path().to_path_buf(), daemon_targets)
                .with_test_launcher(launcher),
            data_dir: dir.path().to_path_buf(),
            takeover_lock: dir.path().join("takeover.lock"),
            allow_auto_restore: matches!(auto_restore, AutoRestore::Allowed),
            live_cursor_session: false,
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn contended_readonly_instance_never_mutates_daemon_patch_dir_or_consumes_pending_restore()
     {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("cursor-app");
        fs::create_dir_all(&app_dir).unwrap();
        let daemon = app_dir.join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let primary = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();

        // Stage permission-blocked Restore, then execute restore.sh externally while
        // pending.json still records Restore and harness.json still has agentsWindowEnabled=true.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged = primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let restore_script = dir.path().join("daemon-patch").join("restore.sh");
        assert!(
            std::process::Command::new("sh")
                .arg(&restore_script)
                .output()
                .unwrap()
                .status
                .success()
        );

        let patch_dir = dir.path().join("daemon-patch");
        let harness_json = dir.path().join("harness.json");
        let before_patch_tree = snapshot_directory_tree(&patch_dir);
        let before_harness_json = fs::read(&harness_json).unwrap();
        assert!(before_patch_tree.contains_key(std::path::Path::new("pending.json")));

        // Contended read-only instance queries status() and diagnose() repeatedly:
        // must report Disabled (never Overwritten) and never modify daemon-patch/ or harness.json.
        let contended = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Blocked,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );
        for _ in 0..3 {
            assert_eq!(
                contended.status().await.agents_window.state,
                AgentsWindowState::Disabled
            );
            assert_eq!(
                contended.diagnose().await.agents_window_state,
                AgentsWindowState::Disabled
            );
            assert_eq!(snapshot_directory_tree(&patch_dir), before_patch_tree);
            assert_eq!(fs::read(&harness_json).unwrap(), before_harness_json);
        }

        // Primary instance later inspects: pending.json is still intact so primary clears
        // agentsWindowEnabled=false and reports Disabled (never Overwritten).
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert!(!primary.paths.state.load().agents_window_enabled);
        assert!(!patch_dir.join("pending.json").exists());
        assert_eq!(
            primary.diagnose().await.agents_window_state,
            AgentsWindowState::Disabled
        );
    }

    #[tokio::test]
    async fn contended_readonly_instance_never_writes_metadata_cache_for_applied_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let patcher = CursorDaemonPatcher::at(dir.path().to_path_buf(), vec![daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        let patch_dir = dir.path().join("daemon-patch");
        // Remove cached metadata so inspect_target takes the full-file read Applied path.
        for entry in fs::read_dir(&patch_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                fs::remove_file(path).unwrap();
            }
        }
        let harness_json = dir.path().join("harness.json");
        let original_json = b"{\"enabled\": false}\n".to_vec();
        fs::write(&harness_json, &original_json).unwrap();
        let before_patch_tree = snapshot_directory_tree(&patch_dir);

        let contended = harness_with_options(
            &dir,
            dir.path().join("takeover.lock"),
            AutoRestore::Blocked,
            vec![daemon.clone()],
            CaTrust::TrustedForTest,
        );
        for _ in 0..2 {
            assert_eq!(
                contended.status().await.agents_window.state,
                AgentsWindowState::Enabled
            );
            assert_eq!(
                contended.diagnose().await.agents_window_state,
                AgentsWindowState::Enabled
            );
            assert_eq!(snapshot_directory_tree(&patch_dir), before_patch_tree);
            assert_eq!(fs::read(&harness_json).unwrap(), original_json);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_agents_window_command_rechecks_ca_for_apply_without_blocking_restore_or_completed()
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("cursor-app");
        fs::create_dir_all(&app_dir).unwrap();
        let daemon = app_dir.join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let launched: Arc<parking_lot::Mutex<Vec<AgentsWindowAction>>> =
            Arc::new(parking_lot::Mutex::new(Vec::new()));
        let make = |ca_trust: CaTrust| {
            let log = Arc::clone(&launched);
            harness_with_launcher(
                &dir,
                AutoRestore::Allowed,
                vec![daemon.clone()],
                ca_trust,
                move |action, _script| {
                    log.lock().push(action);
                    Ok(())
                },
            )
        };

        let trusted = make(CaTrust::TrustedForTest);
        trusted.initialize_ca().unwrap();
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged = trusted
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );

        // 1) CA becomes untrusted before launching pending Apply: must reject and NEVER launch.
        let untrusted = make(CaTrust::System);
        let err = untrusted.run_agents_window_command().await.unwrap_err();
        assert!(
            err.to_string()
                .to_lowercase()
                .contains("trust the local ca")
        );
        assert!(launched.lock().is_empty());
        assert_eq!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON_SCRIPT);
        assert!(
            dir.path()
                .join("daemon-patch")
                .join("pending.json")
                .exists()
        );

        // 2) Trusted CA allows launching pending Apply once through the mock launcher.
        trusted.run_agents_window_command().await.unwrap();
        assert_eq!(*launched.lock(), vec![AgentsWindowAction::Apply]);
        launched.lock().clear();

        // 3) Manually complete apply.sh on disk -> even with untrusted CA, run_agents_window_command
        //    must NOT block and must NOT launch, syncing intent and returning Enabled.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let apply_script = dir.path().join("daemon-patch").join("apply.sh");
        assert!(
            std::process::Command::new("sh")
                .arg(&apply_script)
                .output()
                .unwrap()
                .status
                .success()
        );
        let already_done = untrusted.run_agents_window_command().await.unwrap();
        assert_eq!(already_done.agents_window.state, AgentsWindowState::Enabled);
        assert!(untrusted.paths.state.load().agents_window_enabled);
        assert!(launched.lock().is_empty());

        // 4) Pending Restore while CA is untrusted must NOT be blocked by CA check.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged_restore = untrusted
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(
            staged_restore.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        untrusted.run_agents_window_command().await.unwrap();
        assert_eq!(*launched.lock(), vec![AgentsWindowAction::Restore]);
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[derive(Clone, Copy)]
    enum MockLauncherMode {
        Fail,
        Cancel,
        NoopNotCompleted,
        ExecuteScript,
    }

    #[cfg(unix)]
    fn harness_with_mock_launcher(
        dir: &tempfile::TempDir,
        auto_restore: AutoRestore,
        daemon: &std::path::Path,
        app_dir: &std::path::Path,
        ca_trust: CaTrust,
        mode: Arc<parking_lot::Mutex<MockLauncherMode>>,
        calls: Arc<parking_lot::Mutex<Vec<AgentsWindowAction>>>,
    ) -> CursorHarness {
        use std::os::unix::fs::PermissionsExt;

        let target_dir = app_dir.to_path_buf();
        harness_with_launcher(
            dir,
            auto_restore,
            vec![daemon.to_path_buf()],
            ca_trust,
            move |action, script| {
                calls.lock().push(action);
                match *mode.lock() {
                    MockLauncherMode::Fail => Err(Error::Process("mock elevation failed".into())),
                    MockLauncherMode::Cancel => {
                        Err(Error::Process("mock elevation cancelled by user".into()))
                    }
                    MockLauncherMode::NoopNotCompleted => Ok(()),
                    MockLauncherMode::ExecuteScript => {
                        fs::set_permissions(&target_dir, fs::Permissions::from_mode(0o755))?;
                        let out = std::process::Command::new("sh").arg(script).output()?;
                        if !out.status.success() {
                            return Err(Error::Process(
                                String::from_utf8_lossy(&out.stderr).into_owned(),
                            ));
                        }
                        Ok(())
                    }
                }
            },
        )
    }

    #[cfg(unix)]
    fn run_staged_script(app_dir: &std::path::Path, script: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let out = std::process::Command::new("sh")
            .arg(script)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "staged script failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn contended_readonly_instance_rejects_apply_writes_and_already_completed_with_zero_mutation()
     {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("cursor-app");
        fs::create_dir_all(&app_dir).unwrap();
        let daemon = app_dir.join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let mode = Arc::new(parking_lot::Mutex::new(MockLauncherMode::NoopNotCompleted));
        let primary_calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let contended_calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let primary = harness_with_mock_launcher(
            &dir,
            AutoRestore::Allowed,
            &daemon,
            &app_dir,
            CaTrust::TrustedForTest,
            Arc::clone(&mode),
            Arc::clone(&primary_calls),
        );
        primary.initialize_ca().unwrap();
        let contended = harness_with_mock_launcher(
            &dir,
            AutoRestore::Blocked,
            &daemon,
            &app_dir,
            CaTrust::TrustedForTest,
            Arc::clone(&mode),
            Arc::clone(&contended_calls),
        );

        let patch_dir = dir.path().join("daemon-patch");
        let harness_json = dir.path().join("harness.json");

        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged = primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );

        let before_patch = snapshot_directory_tree(&patch_dir);
        let before_harness = fs::read(&harness_json).ok();
        let before_daemon = fs::read(&daemon).unwrap();
        assert!(
            contended
                .set_agents_window(TakeoverIntent::Enabled)
                .await
                .is_err()
        );
        assert!(
            contended
                .set_agents_window(TakeoverIntent::Disabled)
                .await
                .is_err()
        );
        assert!(contended.run_agents_window_command().await.is_err());
        assert!(contended_calls.lock().is_empty());
        assert_eq!(snapshot_directory_tree(&patch_dir), before_patch);
        assert_eq!(fs::read(&harness_json).ok(), before_harness);
        assert_eq!(fs::read(&daemon).unwrap(), before_daemon);

        // External apply.sh completes before primary converges: contended still rejects
        // run_agents_window_command without consuming pending.json, while status/diagnose
        // observe Enabled with no stale pending_action and zero writes.
        run_staged_script(&app_dir, &patch_dir.join("apply.sh"));
        let before_done_patch = snapshot_directory_tree(&patch_dir);
        let before_done_harness = fs::read(&harness_json).ok();
        assert!(before_done_patch.contains_key(std::path::Path::new("pending.json")));
        assert!(contended.run_agents_window_command().await.is_err());
        assert!(contended_calls.lock().is_empty());
        for _ in 0..2 {
            let st = contended.status().await;
            assert_eq!(st.agents_window.state, AgentsWindowState::Enabled);
            assert_eq!(st.agents_window.pending_action, None);
            assert_eq!(st.agents_window.manual_command, None);
            assert_eq!(
                contended.diagnose().await.agents_window_state,
                AgentsWindowState::Enabled
            );
            assert_eq!(snapshot_directory_tree(&patch_dir), before_done_patch);
            assert_eq!(fs::read(&harness_json).ok(), before_done_harness);
        }

        let converged = primary.run_agents_window_command().await.unwrap();
        assert_eq!(converged.agents_window.state, AgentsWindowState::Enabled);
        assert_eq!(converged.agents_window.pending_action, None);
        assert!(primary_calls.lock().is_empty());
        assert!(!patch_dir.join("pending.json").exists());
        assert!(primary.paths.state.load().agents_window_enabled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn contended_readonly_instance_rejects_restore_and_tracks_external_completion_before_and_after_convergence()
     {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("cursor-app");
        fs::create_dir_all(&app_dir).unwrap();
        let daemon = app_dir.join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let mode = Arc::new(parking_lot::Mutex::new(MockLauncherMode::NoopNotCompleted));
        let primary_calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let contended_calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let primary = harness_with_mock_launcher(
            &dir,
            AutoRestore::Allowed,
            &daemon,
            &app_dir,
            CaTrust::TrustedForTest,
            Arc::clone(&mode),
            Arc::clone(&primary_calls),
        );
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();

        // Contended instance starts while agentsWindowEnabled=true in harness.json.
        let contended = harness_with_mock_launcher(
            &dir,
            AutoRestore::Blocked,
            &daemon,
            &app_dir,
            CaTrust::TrustedForTest,
            Arc::clone(&mode),
            Arc::clone(&contended_calls),
        );
        let patch_dir = dir.path().join("daemon-patch");
        let harness_json = dir.path().join("harness.json");

        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged = primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        run_staged_script(&app_dir, &patch_dir.join("restore.sh"));

        let before_patch = snapshot_directory_tree(&patch_dir);
        let before_harness = fs::read(&harness_json).unwrap();
        assert!(before_patch.contains_key(std::path::Path::new("pending.json")));
        assert!(contended.run_agents_window_command().await.is_err());
        assert!(contended_calls.lock().is_empty());
        for _ in 0..2 {
            let st = contended.status().await;
            assert_eq!(st.agents_window.state, AgentsWindowState::Disabled);
            assert_eq!(st.agents_window.pending_action, None);
            assert_eq!(st.agents_window.manual_command, None);
            assert_eq!(
                contended.diagnose().await.agents_window_state,
                AgentsWindowState::Disabled
            );
            assert_eq!(snapshot_directory_tree(&patch_dir), before_patch);
            assert_eq!(fs::read(&harness_json).unwrap(), before_harness);
        }

        let converged = primary.run_agents_window_command().await.unwrap();
        assert_eq!(converged.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(converged.agents_window.pending_action, None);
        assert!(primary_calls.lock().is_empty());
        assert!(!patch_dir.join("pending.json").exists());
        assert!(!primary.paths.state.load().agents_window_enabled);

        // After primary removes pending.json and writes agentsWindowEnabled=false,
        // contended must still report Disabled (never false Overwritten) with zero writes.
        let after_patch = snapshot_directory_tree(&patch_dir);
        let after_harness = fs::read(&harness_json).unwrap();
        for _ in 0..2 {
            let st = contended.status().await;
            assert_eq!(st.agents_window.state, AgentsWindowState::Disabled);
            assert_eq!(st.agents_window.pending_action, None);
            assert_eq!(
                contended.diagnose().await.agents_window_state,
                AgentsWindowState::Disabled
            );
            assert_eq!(snapshot_directory_tree(&patch_dir), after_patch);
            assert_eq!(fs::read(&harness_json).unwrap(), after_harness);
        }
    }

    #[cfg(unix)]
    struct SharedAgentsFixture {
        dir: tempfile::TempDir,
        app_dir: PathBuf,
        daemon: PathBuf,
        patch_dir: PathBuf,
        harness_json: PathBuf,
        mode: Arc<parking_lot::Mutex<MockLauncherMode>>,
        primary_calls: Arc<parking_lot::Mutex<Vec<AgentsWindowAction>>>,
        contended_calls: Arc<parking_lot::Mutex<Vec<AgentsWindowAction>>>,
    }

    #[cfg(unix)]
    impl SharedAgentsFixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let app_dir = dir.path().join("cursor-app");
            fs::create_dir_all(&app_dir).unwrap();
            let daemon = app_dir.join("daemon.cjs");
            fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();
            let patch_dir = dir.path().join("daemon-patch");
            let harness_json = dir.path().join("harness.json");
            Self {
                dir,
                app_dir,
                daemon,
                patch_dir,
                harness_json,
                mode: Arc::new(parking_lot::Mutex::new(MockLauncherMode::NoopNotCompleted)),
                primary_calls: Arc::new(parking_lot::Mutex::new(Vec::new())),
                contended_calls: Arc::new(parking_lot::Mutex::new(Vec::new())),
            }
        }

        fn primary(&self, ca_trust: CaTrust) -> CursorHarness {
            harness_with_mock_launcher(
                &self.dir,
                AutoRestore::Allowed,
                &self.daemon,
                &self.app_dir,
                ca_trust,
                Arc::clone(&self.mode),
                Arc::clone(&self.primary_calls),
            )
        }

        fn contended(&self) -> CursorHarness {
            harness_with_mock_launcher(
                &self.dir,
                AutoRestore::Blocked,
                &self.daemon,
                &self.app_dir,
                CaTrust::TrustedForTest,
                Arc::clone(&self.mode),
                Arc::clone(&self.contended_calls),
            )
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn primary_and_contended_apply_lifecycle_covers_failure_cancel_ca_incomplete_sync_and_overwrite()
     {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        let contended = fx.contended();

        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged = primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(staged.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );

        for failing_mode in [MockLauncherMode::Fail, MockLauncherMode::Cancel] {
            *fx.mode.lock() = failing_mode;
            assert!(primary.run_agents_window_command().await.is_err());
            assert!(fx.patch_dir.join("pending.json").exists());
            assert!(!primary.paths.state.load().agents_window_enabled);
            assert_eq!(
                contended.status().await.agents_window.pending_action,
                Some(AgentsWindowAction::Apply)
            );
        }

        fx.primary_calls.lock().clear();
        let untrusted = fx.primary(CaTrust::System);
        let before_ca_reject = snapshot_directory_tree(&fx.patch_dir);
        let ca_err = untrusted.run_agents_window_command().await.unwrap_err();
        assert!(
            ca_err
                .to_string()
                .to_lowercase()
                .contains("trust the local ca")
        );
        assert!(fx.primary_calls.lock().is_empty());
        assert_eq!(snapshot_directory_tree(&fx.patch_dir), before_ca_reject);

        *fx.mode.lock() = MockLauncherMode::NoopNotCompleted;
        let still_pending = primary.run_agents_window_command().await.unwrap();
        assert_eq!(
            still_pending.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );
        assert!(!primary.paths.state.load().agents_window_enabled);

        *fx.mode.lock() = MockLauncherMode::ExecuteScript;
        let applied = primary.run_agents_window_command().await.unwrap();
        assert_eq!(applied.agents_window.state, AgentsWindowState::Enabled);
        assert_eq!(applied.agents_window.pending_action, None);
        assert!(!fx.patch_dir.join("pending.json").exists());
        assert!(primary.paths.state.load().agents_window_enabled);

        // Real Cursor update overwrites daemon.cjs: contended (created before enable) must detect Overwritten.
        fs::write(
            &fx.daemon,
            format!("// Cursor 5.0.0\n{SAMPLE_DAEMON_SCRIPT}"),
        )
        .unwrap();
        let snap_before = snapshot_directory_tree(&fx.patch_dir);
        let harness_before = fs::read(&fx.harness_json).unwrap();
        for _ in 0..2 {
            assert_eq!(
                contended.status().await.agents_window.state,
                AgentsWindowState::Overwritten
            );
            assert_eq!(
                contended.diagnose().await.agents_window_state,
                AgentsWindowState::Overwritten
            );
            assert_eq!(snapshot_directory_tree(&fx.patch_dir), snap_before);
            assert_eq!(fs::read(&fx.harness_json).unwrap(), harness_before);
        }
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Overwritten
        );
        assert!(fx.contended_calls.lock().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn primary_and_contended_restore_lifecycle_covers_failure_cancel_untrusted_ca_and_post_convergence_reads()
     {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("cursor-app");
        fs::create_dir_all(&app_dir).unwrap();
        let daemon = app_dir.join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON_SCRIPT).unwrap();

        let mode = Arc::new(parking_lot::Mutex::new(MockLauncherMode::NoopNotCompleted));
        let primary_calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let contended_calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let primary = harness_with_mock_launcher(
            &dir,
            AutoRestore::Allowed,
            &daemon,
            &app_dir,
            CaTrust::TrustedForTest,
            Arc::clone(&mode),
            Arc::clone(&primary_calls),
        );
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();

        let contended = harness_with_mock_launcher(
            &dir,
            AutoRestore::Blocked,
            &daemon,
            &app_dir,
            CaTrust::TrustedForTest,
            Arc::clone(&mode),
            Arc::clone(&contended_calls),
        );
        let patch_dir = dir.path().join("daemon-patch");
        let harness_json = dir.path().join("harness.json");

        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged = primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        assert!(primary.paths.state.load().agents_window_enabled);

        for failing_mode in [MockLauncherMode::Fail, MockLauncherMode::Cancel] {
            *mode.lock() = failing_mode;
            assert!(primary.run_agents_window_command().await.is_err());
            assert!(patch_dir.join("pending.json").exists());
            assert!(primary.paths.state.load().agents_window_enabled);
        }

        *mode.lock() = MockLauncherMode::NoopNotCompleted;
        let still_pending = primary.run_agents_window_command().await.unwrap();
        assert_eq!(
            still_pending.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        assert!(primary.paths.state.load().agents_window_enabled);

        // Restore succeeds synchronously even while CA is untrusted.
        *mode.lock() = MockLauncherMode::ExecuteScript;
        let untrusted = harness_with_mock_launcher(
            &dir,
            AutoRestore::Allowed,
            &daemon,
            &app_dir,
            CaTrust::System,
            Arc::clone(&mode),
            Arc::clone(&primary_calls),
        );
        let restored = untrusted.run_agents_window_command().await.unwrap();
        assert_eq!(restored.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(restored.agents_window.pending_action, None);
        assert!(!patch_dir.join("pending.json").exists());
        assert!(!untrusted.paths.state.load().agents_window_enabled);

        let snap_after = snapshot_directory_tree(&patch_dir);
        let harness_after = fs::read(&harness_json).unwrap();
        for _ in 0..3 {
            let st = contended.status().await;
            assert_eq!(st.agents_window.state, AgentsWindowState::Disabled);
            assert_eq!(st.agents_window.pending_action, None);
            assert_eq!(
                contended.diagnose().await.agents_window_state,
                AgentsWindowState::Disabled
            );
            assert_eq!(snapshot_directory_tree(&patch_dir), snap_after);
            assert_eq!(fs::read(&harness_json).unwrap(), harness_after);
        }
        assert!(contended_calls.lock().is_empty());
    }

    #[cfg(unix)]
    fn fail_on_intent_write(target: TakeoverIntent) -> impl Fn(&HarnessState) -> Result<()> {
        move |state: &HarnessState| {
            if state.agents_window_enabled == target.is_enabled() {
                return Err(Error::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected harness.json write failure",
                )));
            }
            Ok(())
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restore_status_and_diagnose_write_failure_preserves_evidence_and_recovers() {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        let contended = fx.contended();

        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        run_staged_script(&fx.app_dir, &fx.patch_dir.join("restore.sh"));

        primary
            .paths
            .state
            .set_save_hook(Some(fail_on_intent_write(TakeoverIntent::Disabled)));
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert_eq!(
            primary.diagnose().await.agents_window_state,
            AgentsWindowState::Disabled
        );
        assert!(primary.intent.read().agents_window_enabled);
        assert!(primary.paths.state.load().agents_window_enabled);
        assert!(fx.patch_dir.join("pending.json").exists());

        let before_patch = snapshot_directory_tree(&fx.patch_dir);
        let before_harness = fs::read(&fx.harness_json).unwrap();
        let fresh_contended = fx.contended();
        for reader in [&contended, &fresh_contended] {
            assert_eq!(
                reader.status().await.agents_window.state,
                AgentsWindowState::Disabled
            );
            assert_eq!(
                reader.diagnose().await.agents_window_state,
                AgentsWindowState::Disabled
            );
            assert_eq!(snapshot_directory_tree(&fx.patch_dir), before_patch);
            assert_eq!(fs::read(&fx.harness_json).unwrap(), before_harness);
        }

        primary
            .paths
            .state
            .set_save_hook(None::<fn(&HarnessState) -> Result<()>>);
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert!(!primary.intent.read().agents_window_enabled);
        assert!(!primary.paths.state.load().agents_window_enabled);
        assert!(!fx.patch_dir.join("pending.json").exists());
        assert_eq!(
            contended.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restore_status_midpoint_interleaving_never_exposes_false_overwritten_to_readonly() {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        let contended = fx.contended();

        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        run_staged_script(&fx.app_dir, &fx.patch_dir.join("restore.sh"));

        let mid_daemon = fx.daemon.clone();
        let mid_dir = fx.dir.path().to_path_buf();
        let mid_state = fx.harness_json.clone();
        let checked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&checked);
        primary
            .paths
            .state
            .set_save_hook(Some(move |state: &HarnessState| {
                if !state.agents_window_enabled {
                    assert!(mid_dir.join("daemon-patch").join("pending.json").exists());
                    let ro = CursorDaemonPatcher::at(mid_dir.clone(), vec![mid_daemon.clone()]);
                    let obs = ro.inspect_with_mode(InspectMode::ReadOnly);
                    let disk_intent = HarnessStateStore::at(mid_state.clone())
                        .load()
                        .agents_window_enabled;
                    assert!(disk_intent);
                    assert_eq!(obs.status.state, AgentsWindowState::Disabled);
                    assert_eq!(obs.completed_pending, Some(AgentsWindowAction::Restore));
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                Ok(())
            }));

        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );
        assert!(checked.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!fx.patch_dir.join("pending.json").exists());

        let final_patch = snapshot_directory_tree(&fx.patch_dir);
        let final_harness = fs::read(&fx.harness_json).unwrap();
        for _ in 0..2 {
            assert_eq!(
                contended.status().await.agents_window.state,
                AgentsWindowState::Disabled
            );
            assert_eq!(
                contended.diagnose().await.agents_window_state,
                AgentsWindowState::Disabled
            );
            assert_eq!(snapshot_directory_tree(&fx.patch_dir), final_patch);
            assert_eq!(fs::read(&fx.harness_json).unwrap(), final_harness);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_agents_window_command_restore_write_failure_does_not_swallow_or_reelevate() {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        let contended = fx.contended();

        // A: AlreadyCompleted(Restore) write failure -> Err, pending kept, retry without launch.
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        run_staged_script(&fx.app_dir, &fx.patch_dir.join("restore.sh"));

        primary
            .paths
            .state
            .set_save_hook(Some(fail_on_intent_write(TakeoverIntent::Disabled)));
        fx.primary_calls.lock().clear();
        assert!(primary.run_agents_window_command().await.is_err());
        assert!(fx.primary_calls.lock().is_empty());
        assert!(fx.patch_dir.join("pending.json").exists());
        assert!(primary.intent.read().agents_window_enabled);
        assert_eq!(
            contended.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );

        primary
            .paths
            .state
            .set_save_hook(None::<fn(&HarnessState) -> Result<()>>);
        let recovered = primary.run_agents_window_command().await.unwrap();
        assert_eq!(recovered.agents_window.state, AgentsWindowState::Disabled);
        assert!(fx.primary_calls.lock().is_empty());
        assert!(!fx.patch_dir.join("pending.json").exists());
        assert!(!primary.paths.state.load().agents_window_enabled);

        // B: Synchronous Launched(Restore) write failure -> Err, pending kept, retry without re-elevation.
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        *fx.mode.lock() = MockLauncherMode::ExecuteScript;
        primary
            .paths
            .state
            .set_save_hook(Some(fail_on_intent_write(TakeoverIntent::Disabled)));

        fx.primary_calls.lock().clear();
        assert!(primary.run_agents_window_command().await.is_err());
        assert_eq!(*fx.primary_calls.lock(), vec![AgentsWindowAction::Restore]);
        assert!(fx.patch_dir.join("pending.json").exists());
        assert!(primary.intent.read().agents_window_enabled);
        assert_eq!(
            fx.contended().status().await.agents_window.state,
            AgentsWindowState::Disabled
        );

        primary
            .paths
            .state
            .set_save_hook(None::<fn(&HarnessState) -> Result<()>>);
        let retried = primary.run_agents_window_command().await.unwrap();
        assert_eq!(retried.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(*fx.primary_calls.lock(), vec![AgentsWindowAction::Restore]);
        assert!(!fx.patch_dir.join("pending.json").exists());
        assert!(!primary.paths.state.load().agents_window_enabled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_agents_window_command_apply_write_failure_retries_without_reelevation() {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        *fx.mode.lock() = MockLauncherMode::ExecuteScript;

        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        primary
            .paths
            .state
            .set_save_hook(Some(fail_on_intent_write(TakeoverIntent::Enabled)));
        fx.primary_calls.lock().clear();
        assert!(primary.run_agents_window_command().await.is_err());
        assert_eq!(*fx.primary_calls.lock(), vec![AgentsWindowAction::Apply]);
        assert!(fx.patch_dir.join("pending.json").exists());
        assert!(!primary.intent.read().agents_window_enabled);

        primary
            .paths
            .state
            .set_save_hook(None::<fn(&HarnessState) -> Result<()>>);
        let retried = primary.run_agents_window_command().await.unwrap();
        assert_eq!(retried.agents_window.state, AgentsWindowState::Enabled);
        assert_eq!(*fx.primary_calls.lock(), vec![AgentsWindowAction::Apply]);
        assert!(!fx.patch_dir.join("pending.json").exists());
        assert!(primary.paths.state.load().agents_window_enabled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_restore_midpoint_and_write_failure_preserve_disabled_state_and_recover() {
        let fx = SharedAgentsFixture::new();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        let contended = fx.contended();

        primary
            .paths
            .state
            .set_save_hook(Some(fail_on_intent_write(TakeoverIntent::Disabled)));
        assert!(
            primary
                .set_agents_window(TakeoverIntent::Disabled)
                .await
                .is_err()
        );
        assert!(primary.intent.read().agents_window_enabled);
        assert!(primary.paths.state.load().agents_window_enabled);
        assert!(fx.patch_dir.join("direct-restore.json").exists());

        let before_patch = snapshot_directory_tree(&fx.patch_dir);
        let before_harness = fs::read(&fx.harness_json).unwrap();
        let fresh_contended = fx.contended();
        for reader in [&contended, &fresh_contended] {
            let st = reader.status().await;
            assert_eq!(st.agents_window.state, AgentsWindowState::Disabled);
            assert_eq!(st.agents_window.pending_action, None);
            assert_eq!(st.agents_window.manual_command, None);
            assert_eq!(snapshot_directory_tree(&fx.patch_dir), before_patch);
            assert_eq!(fs::read(&fx.harness_json).unwrap(), before_harness);
        }

        let mid_dir = fx.dir.path().to_path_buf();
        let checked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&checked);
        primary
            .paths
            .state
            .set_save_hook(Some(move |state: &HarnessState| {
                if !state.agents_window_enabled {
                    assert!(
                        mid_dir
                            .join("daemon-patch")
                            .join("direct-restore.json")
                            .exists()
                    );
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                Ok(())
            }));

        let retried = primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert!(checked.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(retried.agents_window.state, AgentsWindowState::Disabled);
        assert!(!primary.paths.state.load().agents_window_enabled);
        assert!(!fx.patch_dir.join("direct-restore.json").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interrupted_direct_restore_followed_by_cursor_update_and_overwritten_dismiss_failure()
    {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        let contended = fx.contended();

        // 1) Killer counterexample: direct-restore.json written before stripping daemon.cjs,
        //    interrupted before strip, then Cursor updates daemon.cjs to a new clean file ->
        //    SHA-256 mismatch MUST still report Overwritten (never swallowed as Disabled).
        let stale_direct = serde_json::json!({
            "targets": [{
                "targetPath": fx.daemon.to_string_lossy(),
                "restoredSha256": "0000000000000000000000000000000000000000000000000000000000000000"
            }]
        });
        fs::create_dir_all(&fx.patch_dir).unwrap();
        fs::write(
            fx.patch_dir.join("direct-restore.json"),
            serde_json::to_vec_pretty(&stale_direct).unwrap(),
        )
        .unwrap();
        fs::write(
            &fx.daemon,
            format!("// Cursor 6.0.0\n{SAMPLE_DAEMON_SCRIPT}"),
        )
        .unwrap();

        let snap_overwrite = snapshot_directory_tree(&fx.patch_dir);
        assert_eq!(
            contended.status().await.agents_window.state,
            AgentsWindowState::Overwritten
        );
        assert_eq!(snapshot_directory_tree(&fx.patch_dir), snap_overwrite);
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Overwritten
        );
        assert!(!fx.patch_dir.join("direct-restore.json").exists());
        assert!(primary.paths.state.load().agents_window_enabled);

        // 2) Dismissing Overwritten with existing staged Apply in pending.json when harness.json write fails:
        //    must keep pending.json & Overwritten intact (no error swallowed); retry clears both.
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged_apply = primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(
            staged_apply.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        primary
            .paths
            .state
            .set_save_hook(Some(fail_on_intent_write(TakeoverIntent::Disabled)));
        assert!(
            primary
                .set_agents_window(TakeoverIntent::Disabled)
                .await
                .is_err()
        );
        assert!(fx.patch_dir.join("pending.json").exists());
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Overwritten
        );

        primary
            .paths
            .state
            .set_save_hook(None::<fn(&HarnessState) -> Result<()>>);
        let dismissed = primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(dismissed.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(dismissed.agents_window.pending_action, None);
        assert!(!fx.patch_dir.join("pending.json").exists());
        assert!(!primary.paths.state.load().agents_window_enabled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_restore_prior_false_and_multitarget_partial_completion_behave_safely() {
        use std::os::unix::fs::PermissionsExt;

        // 1) prior_intent = false: staging or failure on Disabled must NEVER write true to harness.json.
        let fx = SharedAgentsFixture::new();
        let patcher = CursorDaemonPatcher::at(fx.dir.path().to_path_buf(), vec![fx.daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        let primary = fx.primary(CaTrust::TrustedForTest);
        assert!(!primary.paths.state.load().agents_window_enabled);

        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged = primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        assert!(!primary.paths.state.load().agents_window_enabled);
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o755)).unwrap();

        // 2) Multi-target partial completion: target A writable, target B permission-blocked ->
        //    A stripped, B staged into pending.json (no stray direct-restore.json), harness.json stays true
        //    until B's restore.sh runs and converges to Disabled.
        let dir2 = tempfile::tempdir().unwrap();
        let app_a = dir2.path().join("cursor-a");
        let app_b = dir2.path().join("cursor-b");
        fs::create_dir_all(&app_a).unwrap();
        fs::create_dir_all(&app_b).unwrap();
        let daemon_a = app_a.join("daemon.cjs");
        let daemon_b = app_b.join("daemon.cjs");
        fs::write(&daemon_a, SAMPLE_DAEMON_SCRIPT).unwrap();
        fs::write(&daemon_b, SAMPLE_DAEMON_SCRIPT).unwrap();

        let multi = harness_with_options(
            &dir2,
            dir2.path().join("takeover.lock"),
            AutoRestore::Allowed,
            vec![daemon_a.clone(), daemon_b.clone()],
            CaTrust::TrustedForTest,
        );
        multi.initialize_ca().unwrap();
        multi
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();

        fs::set_permissions(&app_b, fs::Permissions::from_mode(0o555)).unwrap();
        let partial = multi
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(partial.agents_window.state, AgentsWindowState::Outdated);
        assert_eq!(
            partial.agents_window.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        assert!(
            !dir2
                .path()
                .join("daemon-patch")
                .join("direct-restore.json")
                .exists()
        );
        assert!(multi.paths.state.load().agents_window_enabled);

        run_staged_script(&app_b, &dir2.path().join("daemon-patch").join("restore.sh"));
        let done = multi.status().await;
        assert_eq!(done.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(done.agents_window.pending_action, None);
        assert!(!multi.paths.state.load().agents_window_enabled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn outdated_pending_apply_then_direct_disable_write_failure_never_replays_apply_or_reports_overwritten()
     {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let outdated_daemon = format!(
            "/* >>> cursor-byok daemon-proxy >>> */\n// legacy hook\n/* <<< cursor-byok daemon-proxy <<< */\n{SAMPLE_DAEMON_SCRIPT}"
        );
        fs::write(&fx.daemon, &outdated_daemon).unwrap();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Outdated
        );
        assert!(primary.paths.state.load().agents_window_enabled);
        let contended = fx.contended();

        // Update blocked by permissions -> leaves pending.json (Apply) on disk.
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let staged = primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(
            staged.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );

        // Permissions restored; user directly disables, but harness.json write fails.
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        primary
            .paths
            .state
            .set_save_hook(Some(fail_on_intent_write(TakeoverIntent::Disabled)));
        assert!(
            primary
                .set_agents_window(TakeoverIntent::Disabled)
                .await
                .is_err()
        );
        assert!(fx.patch_dir.join("direct-restore.json").exists());
        assert!(fx.patch_dir.join("pending.json").exists());

        // Owner requirement: call run_agents_window_command() directly under Ready CA with
        // stale pending.json (Apply) still on disk and NO prior status() poll ->
        // must NOT launch old apply.sh (0 launcher calls) and must keep direct-restore.json.
        *fx.mode.lock() = MockLauncherMode::ExecuteScript;
        fx.primary_calls.lock().clear();
        assert!(primary.run_agents_window_command().await.is_err());
        assert!(
            fx.primary_calls.lock().is_empty(),
            "stale pending Apply must never replay elevation after verified direct restore"
        );
        assert!(fx.patch_dir.join("direct-restore.json").exists());

        // Primary and old/fresh read-only readers all see Disabled with no stale Apply and zero writes.
        let snap_fail = snapshot_directory_tree(&fx.patch_dir);
        let harness_fail = fs::read(&fx.harness_json).unwrap();
        for reader in [&contended, &fx.contended()] {
            let st = reader.status().await;
            assert_eq!(st.agents_window.state, AgentsWindowState::Disabled);
            assert_eq!(st.agents_window.pending_action, None);
            assert_eq!(st.agents_window.manual_command, None);
            assert_eq!(
                reader.diagnose().await.agents_window_state,
                AgentsWindowState::Disabled
            );
            assert_eq!(snapshot_directory_tree(&fx.patch_dir), snap_fail);
            assert_eq!(fs::read(&fx.harness_json).unwrap(), harness_fail);
        }
        let primary_st = primary.status().await;
        assert_eq!(primary_st.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(primary_st.agents_window.pending_action, None);

        // Clear write failure -> retry run_agents_window_command() recovers with 0 launcher calls
        // and cleans both direct-restore.json and obsolete pending.json.
        primary
            .paths
            .state
            .set_save_hook(None::<fn(&HarnessState) -> Result<()>>);
        let recovered = primary.run_agents_window_command().await.unwrap();
        assert_eq!(recovered.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(recovered.agents_window.pending_action, None);
        assert!(fx.primary_calls.lock().is_empty());
        assert!(!fx.patch_dir.join("direct-restore.json").exists());
        assert!(!fx.patch_dir.join("pending.json").exists());
        assert!(!primary.paths.state.load().agents_window_enabled);
        assert_eq!(
            contended.status().await.agents_window.state,
            AgentsWindowState::Disabled
        );

        // Subsequent brand-new valid Apply still stages and executes normally, and real overwrite still detects Overwritten.
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let fresh_apply = primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        assert_eq!(
            fresh_apply.agents_window.pending_action,
            Some(AgentsWindowAction::Apply)
        );
        let applied = primary.run_agents_window_command().await.unwrap();
        assert_eq!(applied.agents_window.state, AgentsWindowState::Enabled);
        assert_eq!(*fx.primary_calls.lock(), vec![AgentsWindowAction::Apply]);
        fs::write(
            &fx.daemon,
            format!("// Cursor 7.0.0\n{SAMPLE_DAEMON_SCRIPT}"),
        )
        .unwrap();
        assert_eq!(
            contended.status().await.agents_window.state,
            AgentsWindowState::Overwritten
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn outdated_pending_apply_direct_disable_midpoint_interleaving_reports_disabled_without_apply()
     {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let outdated_daemon = format!(
            "/* >>> cursor-byok daemon-proxy >>> */\n// legacy hook\n/* <<< cursor-byok daemon-proxy <<< */\n{SAMPLE_DAEMON_SCRIPT}"
        );
        fs::write(&fx.daemon, &outdated_daemon).unwrap();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Outdated
        );

        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o755)).unwrap();

        let mid_dir = fx.dir.path().to_path_buf();
        let mid_daemon = fx.daemon.clone();
        let checked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&checked);
        primary
            .paths
            .state
            .set_save_hook(Some(move |state: &HarnessState| {
                if !state.agents_window_enabled {
                    let ro = CursorDaemonPatcher::at(mid_dir.clone(), vec![mid_daemon.clone()]);
                    let obs = ro.inspect_with_mode(InspectMode::ReadOnly);
                    assert_eq!(obs.status.state, AgentsWindowState::Disabled);
                    assert_eq!(obs.status.pending_action, None);
                    assert_eq!(obs.status.manual_command, None);
                    assert_eq!(obs.completed_pending, Some(AgentsWindowAction::Restore));
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                Ok(())
            }));

        let disabled = primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert!(checked.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(disabled.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(disabled.agents_window.pending_action, None);
        assert!(!fx.patch_dir.join("direct-restore.json").exists());
        assert!(!fx.patch_dir.join("pending.json").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_restore_write_failure_without_pending_json_preserves_evidence_on_run_command() {
        let fx = SharedAgentsFixture::new();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        let contended = fx.contended();

        primary
            .paths
            .state
            .set_save_hook(Some(fail_on_intent_write(TakeoverIntent::Disabled)));
        assert!(
            primary
                .set_agents_window(TakeoverIntent::Disabled)
                .await
                .is_err()
        );
        assert!(fx.patch_dir.join("direct-restore.json").exists());
        assert!(!fx.patch_dir.join("pending.json").exists());

        // Calling run_agents_window_command() when pending.json is absent and harness.json write
        // still fails must NOT consume direct-restore.json or invoke launcher.
        fx.primary_calls.lock().clear();
        assert!(primary.run_agents_window_command().await.is_err());
        assert!(fx.primary_calls.lock().is_empty());
        assert!(
            fx.patch_dir.join("direct-restore.json").exists(),
            "direct-restore.json must not be consumed before harness.json persists false"
        );
        assert!(primary.intent.read().agents_window_enabled);

        let before_patch = snapshot_directory_tree(&fx.patch_dir);
        let before_harness = fs::read(&fx.harness_json).unwrap();
        for reader in [&contended, &fx.contended()] {
            assert_eq!(
                reader.status().await.agents_window.state,
                AgentsWindowState::Disabled
            );
            assert_eq!(
                reader.diagnose().await.agents_window_state,
                AgentsWindowState::Disabled
            );
            assert_eq!(snapshot_directory_tree(&fx.patch_dir), before_patch);
            assert_eq!(fs::read(&fx.harness_json).unwrap(), before_harness);
        }

        // Once write failure clears, retry succeeds cleanly without launching elevation.
        primary
            .paths
            .state
            .set_save_hook(None::<fn(&HarnessState) -> Result<()>>);
        let recovered = primary.run_agents_window_command().await.unwrap();
        assert_eq!(recovered.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(recovered.agents_window.pending_action, None);
        assert!(fx.primary_calls.lock().is_empty());
        assert!(!fx.patch_dir.join("direct-restore.json").exists());
        assert!(!primary.paths.state.load().agents_window_enabled);

        // Truly no pending plan and no direct-restore journal still errors cleanly with 0 launches.
        assert!(primary.run_agents_window_command().await.is_err());
        assert!(fx.primary_calls.lock().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_obsolete_pending_cleanup_keeps_direct_restore_and_never_replays_apply() {
        use std::os::unix::fs::PermissionsExt;

        let fx = SharedAgentsFixture::new();
        let outdated_daemon = format!(
            "/* >>> cursor-byok daemon-proxy >>> */\n// legacy hook\n/* <<< cursor-byok daemon-proxy <<< */\n{SAMPLE_DAEMON_SCRIPT}"
        );
        fs::write(&fx.daemon, &outdated_daemon).unwrap();
        let primary = fx.primary(CaTrust::TrustedForTest);
        primary.initialize_ca().unwrap();
        assert_eq!(
            primary.status().await.agents_window.state,
            AgentsWindowState::Outdated
        );

        // Stage Apply for outdated hook, then directly disable so harness.json persists false,
        // while locking daemon-patch/ right before cleanup to simulate failed/interrupted pending removal.
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        primary
            .set_agents_window(TakeoverIntent::Enabled)
            .await
            .unwrap();
        fs::set_permissions(&fx.app_dir, fs::Permissions::from_mode(0o755)).unwrap();

        let patch_dir = fx.patch_dir.clone();
        primary
            .paths
            .state
            .set_save_hook(Some(move |state: &HarnessState| {
                if !state.agents_window_enabled {
                    fs::set_permissions(&patch_dir, fs::Permissions::from_mode(0o555))?;
                }
                Ok(())
            }));
        let disabled = primary
            .set_agents_window(TakeoverIntent::Disabled)
            .await
            .unwrap();
        assert_eq!(disabled.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(disabled.agents_window.pending_action, None);
        assert!(!primary.paths.state.load().agents_window_enabled);
        // Because removing pending.json failed while daemon-patch/ was 0o555, direct-restore.json
        // MUST be kept on disk so stale Apply cannot resurface or replay.
        assert!(fx.patch_dir.join("pending.json").exists());
        assert!(fx.patch_dir.join("direct-restore.json").exists());

        *fx.mode.lock() = MockLauncherMode::ExecuteScript;
        fx.primary_calls.lock().clear();
        let rerun = primary.run_agents_window_command().await.unwrap();
        assert_eq!(rerun.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(rerun.agents_window.pending_action, None);
        assert!(fx.primary_calls.lock().is_empty());
        assert!(fx.patch_dir.join("direct-restore.json").exists());

        // Restore write permission on daemon-patch/ -> next status cleans pending.json first, then direct-restore.json.
        fs::set_permissions(&fx.patch_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let cleaned = primary.status().await;
        assert_eq!(cleaned.agents_window.state, AgentsWindowState::Disabled);
        assert_eq!(cleaned.agents_window.pending_action, None);
        assert!(!fx.patch_dir.join("pending.json").exists());
        assert!(!fx.patch_dir.join("direct-restore.json").exists());
    }
}
