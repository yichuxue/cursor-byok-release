//! Exposes the local desktop application integration.
mod account;
mod ca;
mod proxy;
mod remote_ssh;
mod settings;

pub use remote_ssh::{RemoteSshHost, RemoteSshRemoveResult, RemoteSshStatus};

#[cfg(feature = "editor-test")]
pub use settings::IsolatedEditorProfile;

use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{
    network::NetworkClients,
    store::{Store, TabMode, TabSettings},
    Error, Result,
};

use self::{
    ca::{CaManager, LoadedCa},
    proxy::ProxyRuntime,
};

pub(crate) fn proxy_host_allowed(host: &str) -> bool {
    proxy::is_cursor_host(host)
}

pub(crate) fn request_local_cursor_subject(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(account::local_cursor_subject)
}

pub(crate) fn request_uses_local_cursor_token(headers: &axum::http::HeaderMap) -> bool {
    request_local_cursor_subject(headers).is_some()
}

#[cfg(test)]
pub(crate) fn local_cursor_authorization() -> String {
    format!("Bearer {}", account::local_token().unwrap())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaState {
    Missing,
    Untrusted,
    Ready,
    Invalid,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationState {
    Disabled,
    Enabled,
    Degraded,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorHarnessStatus {
    pub platform: &'static str,
    pub ca: CaState,
    pub configured_models: usize,
    pub enabled_models: usize,
    pub integration: IntegrationState,
    pub settings_applied: bool,
    pub restoring: bool,
    pub proxy_url: Option<String>,
    pub ca_install_command: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct SetEnabled {
    pub enabled: bool,
}

#[derive(Clone)]
pub struct CursorHarness {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    clients: NetworkClients,
    ca: CaManager,
    settings: settings::ProxySettings,
    ca_initialization: Mutex<()>,
    backend_addr: RwLock<Option<SocketAddr>>,
    tab_mode: Arc<RwLock<TabMode>>,
    active_proxy: RwLock<Option<(String, u16)>>,
    proxy_active: Arc<AtomicBool>,
    restoring: AtomicBool,
    proxy: Mutex<ProxyRuntime>,
}

struct RestoreGuard(Arc<Inner>);

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        self.0.restoring.store(false, Ordering::Release);
    }
}

impl CursorHarness {
    pub fn new(store: Store) -> Result<Self> {
        Ok(Self::in_directory(
            store,
            &crate::config::managed_data_dir()?,
        ))
    }

    pub(crate) fn in_directory(store: Store, data_dir: &std::path::Path) -> Self {
        let clients = NetworkClients::new(store.clone());
        Self::in_directory_with_clients(store, clients, data_dir)
    }

    pub(crate) fn in_directory_with_clients(
        store: Store,
        clients: NetworkClients,
        data_dir: &std::path::Path,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                clients,
                ca: CaManager::in_directory(data_dir.join("ca")),
                settings: settings::ProxySettings::new(data_dir),
                ca_initialization: Mutex::new(()),
                backend_addr: RwLock::new(None),
                tab_mode: Arc::new(RwLock::new(TabMode::default())),
                active_proxy: RwLock::new(None),
                proxy_active: Arc::new(AtomicBool::new(false)),
                restoring: AtomicBool::new(false),
                proxy: Mutex::new(ProxyRuntime::default()),
            }),
        }
    }

    pub fn set_backend_addr(&self, addr: SocketAddr) {
        *self.inner.backend_addr.write() = Some(addr);
    }

    pub async fn proxy_port(&self) -> Option<u16> {
        self.inner
            .active_proxy
            .read()
            .as_ref()
            .map(|(_, port)| *port)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.inner.active_proxy.read().is_some()
    }

    pub(crate) fn active_flag(&self) -> Arc<AtomicBool> {
        self.inner.proxy_active.clone()
    }

    async fn ca_state(&self) -> Result<CaState> {
        let manager = self.inner.ca.clone();
        tokio::task::spawn_blocking(move || manager.state())
            .await
            .map_err(|error| Error::Store(format!("CA state check failed: {error}")))?
    }

    async fn load_ca(&self) -> Result<LoadedCa> {
        let manager = self.inner.ca.clone();
        tokio::task::spawn_blocking(move || manager.load())
            .await
            .map_err(|error| Error::Store(format!("CA load failed: {error}")))?
    }

    pub async fn restore_if_enabled(&self) -> Result<()> {
        if self
            .inner
            .restoring
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        let _guard = RestoreGuard(self.inner.clone());
        let mut proxy = self.inner.proxy.lock().await;
        if self.inner.backend_addr.read().is_none() {
            return Ok(());
        }
        if !self.inner.store.cursor_takeover_enabled().await?
            || !matches!(self.ca_state().await?, CaState::Ready)
        {
            return self.disable_locked(&mut proxy).await;
        }
        self.enable_with_verified_ca(&mut proxy).await
    }

    pub async fn status(&self) -> Result<CursorHarnessStatus> {
        let (models, ca, takeover_enabled) = tokio::try_join!(
            self.inner.store.models(),
            self.ca_state(),
            self.inner.store.cursor_takeover_enabled(),
        )?;
        let configured_models = models.len();
        let enabled_models = configured_models;
        let proxy_url = self
            .inner
            .active_proxy
            .read()
            .as_ref()
            .map(|(url, _)| url.clone());
        let restoring = self.inner.restoring.load(Ordering::Acquire);
        let settings_applied = match proxy_url.as_deref() {
            Some(url) => match self.inner.settings.matches(url) {
                Ok(matched) => matched,
                Err(error) => {
                    tracing::warn!(%error, "failed to verify Cursor settings; reporting degraded state");
                    false
                }
            },
            None => false,
        };
        let integration = match (takeover_enabled, proxy_url.is_some(), settings_applied) {
            (false, false, false) => IntegrationState::Disabled,
            (true, true, true) => IntegrationState::Enabled,
            _ => IntegrationState::Degraded,
        };
        Ok(CursorHarnessStatus {
            platform: std::env::consts::OS,
            ca,
            configured_models,
            enabled_models,
            integration,
            settings_applied,
            restoring,
            proxy_url,
            ca_install_command: self.inner.ca.install_command(),
        })
    }

    pub async fn initialize_ca(&self) -> Result<CursorHarnessStatus> {
        let _initialization = self.inner.ca_initialization.lock().await;
        let manager = self.inner.ca.clone();
        tokio::task::spawn_blocking(move || manager.initialize_local())
            .await
            .map_err(|error| Error::Store(format!("CA initialization task failed: {error}")))??;
        let _ = self.restore_if_enabled().await;
        self.status().await
    }

    pub async fn set_enabled(&self, enabled: bool) -> Result<CursorHarnessStatus> {
        let mut proxy = self.inner.proxy.lock().await;
        if enabled && !matches!(self.ca_state().await?, CaState::Ready) {
            return Err(Error::Config(
                "initialize and trust the CA before enabling Cursor".into(),
            ));
        }
        let previous = self.inner.store.cursor_takeover_enabled().await?;
        if enabled != previous {
            self.inner
                .store
                .set_cursor_takeover_enabled(enabled)
                .await?;
        }
        let result = if enabled {
            self.enable_with_verified_ca(&mut proxy).await
        } else {
            self.disable_locked(&mut proxy).await
        };
        if let Err(error) = result {
            if enabled != previous {
                self.inner
                    .store
                    .set_cursor_takeover_enabled(previous)
                    .await?;
            }
            return Err(error);
        }
        drop(proxy);
        self.status().await
    }

    pub async fn set_tab_settings(&self, settings: TabSettings) -> Result<TabSettings> {
        let saved = self.inner.store.set_tab_settings(settings).await?;
        *self.inner.tab_mode.write() = saved.mode;
        Ok(saved)
    }

    async fn effective_proxy_port(&self) -> Result<Option<u16>> {
        if let Some(port) = self.proxy_port().await.filter(|&port| port != 0) {
            return Ok(Some(port));
        }
        let persisted = self.inner.store.port_settings().await?.proxy_port;
        Ok((persisted != 0).then_some(persisted))
    }

    async fn client_identity(&self) -> Option<remote_ssh::ClientIdentity> {
        let ca = self.inner.ca.clone();
        let pem = match tokio::task::spawn_blocking(move || ca.read_cert_pem()).await {
            Ok(Ok(pem)) => pem,
            Ok(Err(error)) => {
                tracing::debug!(%error, "local CA unavailable while resolving client identity");
                return None;
            }
            Err(error) => {
                tracing::warn!(%error, "CA read task failed while resolving client identity");
                return None;
            }
        };
        match remote_ssh::ClientIdentity::from_ca_pem(&pem) {
            Ok(identity) => Some(identity),
            Err(error) => {
                tracing::warn!(%error, "failed to derive client identity from local CA PEM");
                None
            }
        }
    }

    pub async fn remote_ssh_hosts(&self) -> Result<Vec<RemoteSshHost>> {
        let expected_port = self.effective_proxy_port().await?;
        let client = self.client_identity().await;
        tokio::task::spawn_blocking(move || remote_ssh::list_hosts(expected_port, client.as_ref()))
            .await
            .map_err(|error| Error::Store(format!("remote SSH host scan failed: {error}")))?
    }

    pub async fn configure_remote_ssh(&self, alias: &str) -> Result<RemoteSshHost> {
        let Some(proxy_port) = self.proxy_port().await.filter(|&port| port != 0) else {
            return Err(Error::Config("remote ssh proxy unavailable".into()));
        };
        if !matches!(self.ca_state().await?, CaState::Ready) {
            return Err(Error::Config("remote ssh proxy unavailable".into()));
        }
        let ca = self.inner.ca.clone();
        let ca_pem = tokio::task::spawn_blocking(move || ca.read_cert_pem())
            .await
            .map_err(|error| Error::Store(format!("CA read failed: {error}")))?
            .map_err(|error| {
                tracing::warn!(%error, "local CA certificate unreadable during remote SSH setup");
                Error::Config("remote ssh proxy unavailable".into())
            })?;
        let account_hash = account::active_molten_account_hash().await;
        remote_ssh::configure_host(alias, proxy_port, &ca_pem, account_hash.as_deref()).await
    }

    pub async fn remove_remote_ssh(&self, alias: &str) -> Result<RemoteSshRemoveResult> {
        let expected_port = self.effective_proxy_port().await?;
        let client = self.client_identity().await;
        let account_hash = account::active_molten_account_hash().await;
        remote_ssh::remove_host(
            alias,
            expected_port,
            client.as_ref(),
            account_hash.as_deref(),
        )
        .await
    }

    async fn enable_with_verified_ca(&self, proxy: &mut ProxyRuntime) -> Result<()> {
        let backend_addr = self
            .inner
            .backend_addr
            .read()
            .ok_or_else(|| Error::Config("desktop management server is not ready".into()))?;
        if proxy.running() {
            if let Some(url) = proxy.url() {
                if let Some(port) = proxy.port() {
                    *self.inner.active_proxy.write() = Some((url.clone(), port));
                    self.inner.proxy_active.store(true, Ordering::Release);
                }
                self.apply_cursor_configuration(&url).await?;
            }
            return Ok(());
        }
        let ca = self.load_ca().await?;
        let requested_port = self.inner.store.port_settings().await?.proxy_port;
        *self.inner.tab_mode.write() = self.inner.store.tab_settings().await?.mode;
        let (url, actual_port) = proxy
            .start(
                backend_addr,
                ca,
                requested_port,
                self.inner.tab_mode.clone(),
                self.inner.store.clone(),
                self.inner.clients.clone(),
            )
            .await?;
        if let Err(error) = self.inner.store.set_proxy_port(actual_port).await {
            self.inner.proxy_active.store(false, Ordering::Release);
            proxy.stop().await;
            *self.inner.active_proxy.write() = None;
            return Err(error);
        }
        self.inner.proxy_active.store(true, Ordering::Release);
        if let Err(error) = self.apply_cursor_configuration(&url).await {
            self.inner.proxy_active.store(false, Ordering::Release);
            proxy.stop().await;
            *self.inner.active_proxy.write() = None;
            if let Err(cleanup_error) = account::cleanup_local_if_injected().await {
                tracing::warn!(%cleanup_error, "failed to clean up injected local Cursor account during rollback");
            }
            if requested_port != actual_port {
                self.inner.store.set_proxy_port(requested_port).await?;
            }
            return Err(error);
        }
        *self.inner.active_proxy.write() = Some((url, actual_port));
        Ok(())
    }

    pub async fn stop_for_shutdown(&self) -> Result<()> {
        self.disable().await
    }

    pub async fn disable(&self) -> Result<()> {
        let mut proxy = self.inner.proxy.lock().await;
        self.disable_locked(&mut proxy).await
    }

    async fn disable_locked(&self, proxy: &mut ProxyRuntime) -> Result<()> {
        self.inner.proxy_active.store(false, Ordering::Release);
        proxy.stop().await;
        *self.inner.active_proxy.write() = None;
        let settings_result = self.inner.settings.clear();
        let account_result = account::cleanup_local_if_injected().await;
        settings_result?;
        if let Err(error) = account_result {
            tracing::warn!(%error, "failed to clean up injected local Cursor account");
        }
        Ok(())
    }

    async fn apply_cursor_configuration(&self, proxy_url: &str) -> Result<()> {
        self.inner.settings.apply(proxy_url)?;
        let client_id = self.client_identity().await.map(|c| c.client_id);
        if let Err(error) = account::inject_if_missing(client_id.as_deref()).await {
            if let Err(clear_error) = self.inner.settings.clear() {
                tracing::warn!(%clear_error, "failed to roll back Cursor settings after account injection error");
            }
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disable_still_stops_proxy_when_settings_clear_fails() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            root.path().join("harness.db").display()
        ))
        .await
        .unwrap();
        let harness = CursorHarness::in_directory(store.clone(), root.path());
        harness.inner.ca.initialize_local().unwrap();
        let ca = harness.inner.ca.load().unwrap();

        let mut proxy = harness.inner.proxy.lock().await;
        let (url, port) = proxy
            .start(
                SocketAddr::from(([127, 0, 0, 1], 1)),
                ca,
                0,
                harness.inner.tab_mode.clone(),
                store.clone(),
                harness.inner.clients.clone(),
            )
            .await
            .unwrap();
        *harness.inner.active_proxy.write() = Some((url, port));
        harness.inner.proxy_active.store(true, Ordering::Release);

        // Corrupt the settings receipt so settings.clear() returns an error.
        std::fs::write(root.path().join("cursor-settings-owner.json"), "{invalid").unwrap();

        let result = harness.disable_locked(&mut proxy).await;
        assert!(result.is_err());
        assert!(!proxy.running());
        assert!(!harness.is_active());
        assert!(!harness.active_flag().load(Ordering::Acquire));
        drop(proxy);
        store.close().await;
    }

    #[tokio::test]
    async fn status_degrades_when_settings_verification_errors() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            root.path().join("status.db").display()
        ))
        .await
        .unwrap();
        store.set_cursor_takeover_enabled(true).await.unwrap();
        let harness = CursorHarness::in_directory(store.clone(), root.path());
        *harness.inner.active_proxy.write() = Some(("http://127.0.0.1:62354".into(), 62354));
        std::fs::write(root.path().join("cursor-settings-owner.json"), "{invalid").unwrap();

        let status = harness.status().await.unwrap();
        assert!(matches!(status.integration, IntegrationState::Degraded));
        assert!(!status.settings_applied);
        store.close().await;
    }
}
