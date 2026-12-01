//! Exposes the local desktop application integration.
mod account;
mod ca;
mod proxy;
mod settings;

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

pub(crate) fn request_uses_local_cursor_token(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(account::is_local_cursor_authorization)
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
    ca: CaManager,
    ca_initialization: Mutex<()>,
    backend_addr: RwLock<Option<SocketAddr>>,
    tab_mode: Arc<RwLock<TabMode>>,
    active_proxy: RwLock<Option<(String, u16)>>,
    preserve_settings_on_shutdown: AtomicBool,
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
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                ca: CaManager::managed()?,
                ca_initialization: Mutex::new(()),
                backend_addr: RwLock::new(None),
                tab_mode: Arc::new(RwLock::new(TabMode::default())),
                active_proxy: RwLock::new(None),
                preserve_settings_on_shutdown: AtomicBool::new(false),
                restoring: AtomicBool::new(false),
                proxy: Mutex::new(ProxyRuntime::default()),
            }),
        })
    }

    pub fn set_backend_addr(&self, addr: SocketAddr) {
        *self.inner.backend_addr.write() = Some(addr);
    }

    /// Controls whether the upcoming shutdown preserves Cursor's proxy settings
    /// (used for in-place app relaunch during self-update so running Cursor
    /// windows reconnect seamlessly once the new instance binds the persisted port).
    pub fn set_preserve_settings_on_shutdown(&self, preserve: bool) {
        self.inner
            .preserve_settings_on_shutdown
            .store(preserve, Ordering::Release);
    }

    pub async fn proxy_port(&self) -> Option<u16> {
        self.inner
            .active_proxy
            .read()
            .as_ref()
            .map(|(_, port)| *port)
    }

    async fn clear_stale_settings(&self) -> Result<()> {
        if self.inner.store.cursor_takeover_enabled().await? {
            return Ok(());
        }
        settings::clear_stale_managed_settings()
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
        self.restore_if_enabled_inner().await
    }

    async fn restore_if_enabled_inner(&self) -> Result<()> {
        if self.inner.backend_addr.read().is_none() {
            return Ok(());
        }
        if !self.inner.store.cursor_takeover_enabled().await? {
            return self.clear_stale_settings().await;
        }
        if !matches!(self.ca_state().await?, CaState::Ready) {
            // Takeover cannot start without a trusted CA; clear any stale proxy
            // settings left by a previous crash so Cursor does not lose connectivity.
            settings::clear_stale_managed_settings()?;
            return Ok(());
        }
        self.enable_with_verified_ca(true).await
    }

    fn spawn_restore_if_needed(&self) -> bool {
        if self
            .inner
            .restoring
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return true;
        }
        let harness = self.clone();
        tokio::spawn(async move {
            let _guard = RestoreGuard(harness.inner.clone());
            if let Err(error) = harness.restore_if_enabled_inner().await {
                tracing::warn!(%error, "failed to restore Cursor takeover");
            }
        });
        true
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
        let running = proxy_url.is_some();
        let restoring = if !running
            && takeover_enabled
            && matches!(ca, CaState::Ready)
            && self.inner.backend_addr.read().is_some()
        {
            self.spawn_restore_if_needed()
        } else {
            self.inner.restoring.load(Ordering::Acquire)
        };
        let settings_applied = refresh_settings_match(
            takeover_enabled,
            running,
            proxy_url.as_deref(),
            proxy_url
                .as_deref()
                .map(settings::settings_match)
                .transpose()?
                .unwrap_or(false),
        )?;
        let integration = match (running, settings_applied) {
            (false, false) => IntegrationState::Disabled,
            (true, true) => IntegrationState::Enabled,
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
        if enabled {
            self.inner.store.set_cursor_takeover_enabled(true).await?;
            self.enable().await?;
        } else {
            self.inner.store.set_cursor_takeover_enabled(false).await?;
            self.disable().await?;
        }
        self.status().await
    }

    pub async fn set_tab_settings(&self, settings: TabSettings) -> Result<TabSettings> {
        let saved = self.inner.store.set_tab_settings(settings).await?;
        *self.inner.tab_mode.write() = saved.mode;
        Ok(saved)
    }

    async fn enable(&self) -> Result<()> {
        if !matches!(self.ca_state().await?, CaState::Ready) {
            return Err(Error::Config(
                "initialize and trust the CA before enabling Cursor".into(),
            ));
        }
        self.enable_with_verified_ca(false).await
    }

    async fn enable_with_verified_ca(&self, check_persisted_flag: bool) -> Result<()> {
        let backend_addr = self
            .inner
            .backend_addr
            .read()
            .ok_or_else(|| Error::Config("desktop management server is not ready".into()))?;
        let mut proxy = self.inner.proxy.lock().await;
        if check_persisted_flag && !self.inner.store.cursor_takeover_enabled().await? {
            return Ok(());
        }
        if proxy.running() {
            if let Some(url) = proxy.url() {
                if let Some(port) = proxy.port() {
                    *self.inner.active_proxy.write() = Some((url.clone(), port));
                }
                apply_cursor_configuration(&url).await?;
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
            )
            .await?;
        if let Err(error) = self.inner.store.set_proxy_port(actual_port).await {
            proxy.stop().await;
            *self.inner.active_proxy.write() = None;
            return Err(error);
        }
        if let Err(error) = apply_cursor_configuration(&url).await {
            proxy.stop().await;
            *self.inner.active_proxy.write() = None;
            return Err(error);
        }
        *self.inner.active_proxy.write() = Some((url, actual_port));
        Ok(())
    }

    pub async fn stop_for_shutdown(&self) -> Result<()> {
        if self
            .inner
            .preserve_settings_on_shutdown
            .load(Ordering::Acquire)
        {
            self.inner.proxy.lock().await.stop().await;
            *self.inner.active_proxy.write() = None;
            return Ok(());
        }
        self.disable().await
    }

    pub async fn disable(&self) -> Result<()> {
        let mut proxy = self.inner.proxy.lock().await;
        settings::clear_proxy_settings()?;
        proxy.stop().await;
        *self.inner.active_proxy.write() = None;
        Ok(())
    }
}

async fn apply_cursor_configuration(proxy_url: &str) -> Result<()> {
    account::inject_if_missing().await?;
    if !settings::settings_match(proxy_url)? {
        settings::write_proxy_settings(proxy_url)?;
    }
    Ok(())
}

fn refresh_settings_match(
    takeover_enabled: bool,
    proxy_running: bool,
    proxy_url: Option<&str>,
    settings_applied: bool,
) -> Result<bool> {
    if !takeover_enabled || !proxy_running || settings_applied {
        return Ok(settings_applied);
    }
    let Some(url) = proxy_url else {
        return Ok(false);
    };
    match settings::write_proxy_settings(url) {
        Ok(()) => settings::settings_match(url),
        Err(error) => {
            tracing::warn!(%error, "failed to rewrite Cursor proxy settings during status check");
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_settings_match_skips_without_takeover_or_running_proxy() {
        assert!(!refresh_settings_match(false, true, Some("http://127.0.0.1:1"), false).unwrap());
        assert!(!refresh_settings_match(true, false, Some("http://127.0.0.1:1"), false).unwrap());
        assert!(refresh_settings_match(true, true, Some("http://127.0.0.1:1"), true).unwrap());
    }
}
