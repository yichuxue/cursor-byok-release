//! Watches local Magpie storage files and maintains in-memory BYOK models.
//!
//! Primary source is `<cache_dir>/providers-state.json`, which Magpie GUI
//! writes atomically via temp + rename with resolved model metadata and zero
//! secrets. When `providers-state.json` is missing or older than Magpie's
//! config files (`providers.json`, `settings.json`, `plugin-providers.json`,
//! `plugins.json`, `logins.json`), synchronization falls back to querying the
//! local Magpie gateway `GET /v1/models` with the loopback token `"magpie"`.

use std::{
    collections::{HashMap, HashSet},
    env, fs,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use serde_json::Value;
use tokio::runtime::Handle;
use url::Url;

use crate::{Error, Result};

use super::{
    ModelPrice, ProviderImageModelSnapshot, ProviderModelSnapshot,
    adapters::{CallIdPolicy, ProtocolKind},
    client::HttpClients,
    fetch::{
        FetchedModel, RawMagpiePrice, canonical_efforts, fetch_magpie_models, parse_magpie_price,
    },
    snapshots::LocalMagpieStatusSnapshot,
    store::{
        ExternalCachePolicy, LOCAL_MAGPIE_DEFAULT_URL, LOCAL_MAGPIE_PROVIDER_ID, LocalMagpieConfig,
        ResolvedCallTarget, ResolvedProviderEndpoint, ResolvedTestTarget, Toggle,
        normalize_base_url,
    },
};

pub(super) const LOCAL_MAGPIE_TOKEN: &str = "magpie";
const WATCH_DEBOUNCE: Duration = Duration::from_millis(250);
const PARSE_RETRY_DELAY: Duration = Duration::from_millis(50);
const MAX_STATE_FILE_BYTES: u64 = 16 * 1024 * 1024;

const CONFIG_FRESHNESS_FILES: [&str; 5] = [
    "providers.json",
    "settings.json",
    "plugin-providers.json",
    "plugins.json",
    "logins.json",
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedPaths {
    config_dir: PathBuf,
    cache_dir: PathBuf,
}

#[derive(Clone, Debug, Default)]
struct LocalMagpieState {
    config: Option<LocalMagpieConfig>,
    config_dir: String,
    cache_dir: String,
    gateway_url: String,
    models: Vec<ProviderModelSnapshot>,
    image_models: Vec<ProviderImageModelSnapshot>,
    synced_at_ms: Option<i64>,
    error: Option<String>,
}

enum WatchSignal {
    Event,
    Stop,
}

struct WatcherGuard {
    stop_tx: mpsc::Sender<WatchSignal>,
    watcher: Option<RecommendedWatcher>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(WatchSignal::Stop);
        self.watcher.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Live in-memory model catalog and file watcher for `LocalMagpie`.
pub(super) struct LocalMagpie {
    http: Arc<HttpClients>,
    state: Arc<RwLock<LocalMagpieState>>,
    cache_policy: ExternalCachePolicy,
    watcher: Mutex<Option<WatcherGuard>>,
    runtime_handle: Mutex<Option<Handle>>,
}

impl std::fmt::Debug for LocalMagpie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self.state.read();
        f.debug_struct("LocalMagpie")
            .field("gateway_url", &guard.gateway_url)
            .field("model_count", &guard.models.len())
            .field("has_error", &guard.error.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for LocalMagpie {
    fn drop(&mut self) {
        self.watcher.lock().take();
    }
}

impl LocalMagpie {
    pub(super) fn new(http: Arc<HttpClients>, cache_policy: ExternalCachePolicy) -> Self {
        Self {
            http,
            state: Arc::new(RwLock::new(LocalMagpieState {
                gateway_url: LOCAL_MAGPIE_DEFAULT_URL.to_owned(),
                ..LocalMagpieState::default()
            })),
            cache_policy,
            watcher: Mutex::new(None),
            runtime_handle: Mutex::new(None),
        }
    }

    pub(super) fn remember(&self, config: LocalMagpieConfig) {
        match resolve_paths(&config) {
            Ok(paths) => {
                let mut state = self.state.write();
                state.config = Some(config);
                state.config_dir = paths.config_dir.display().to_string();
                state.cache_dir = paths.cache_dir.display().to_string();
                if state.gateway_url.is_empty() {
                    LOCAL_MAGPIE_DEFAULT_URL.clone_into(&mut state.gateway_url);
                }
            }
            Err(error) => {
                let mut state = self.state.write();
                state.config = Some(config);
                state.error = Some(error.to_string());
            }
        }
    }

    pub(super) fn stop_watch(&self) {
        self.watcher.lock().take();
    }

    #[cfg(test)]
    pub(super) fn is_watching(&self) -> bool {
        self.watcher.lock().is_some()
    }

    pub(super) fn configure(&self, config: LocalMagpieConfig) {
        // Stop the old watcher first so no stale events race the new config.
        self.watcher.lock().take();

        let paths = match resolve_paths(&config) {
            Ok(paths) => paths,
            Err(error) => {
                let mut state = self.state.write();
                state.config = Some(config);
                state.models.clear();
                state.image_models.clear();
                state.synced_at_ms = None;
                state.error = Some(error.to_string());
                return;
            }
        };

        {
            let mut state = self.state.write();
            state.config = Some(config);
            state.config_dir = paths.config_dir.display().to_string();
            state.cache_dir = paths.cache_dir.display().to_string();
            if state.gateway_url.is_empty() {
                LOCAL_MAGPIE_DEFAULT_URL.clone_into(&mut state.gateway_url);
            }
        }

        if let Ok(handle) = Handle::try_current() {
            *self.runtime_handle.lock() = Some(handle);
        }

        // Perform an immediate file-only sync so callers see cached models right
        // away without ever calling `block_on` on a Tokio worker thread.
        let handle = self.runtime_handle.lock().clone();
        match load_from_state_file_with_retry(&paths) {
            Ok(success) => apply_sync_outcome(&self.state, &paths, Ok(success), self.cache_policy),
            Err(error) if handle.is_none() => {
                apply_sync_outcome(&self.state, &paths, Err(error), self.cache_policy);
            }
            Err(_) => {}
        }
        if !is_providers_state_fresh(&paths)
            && let Some(ref handle) = handle
        {
            let http = Arc::clone(&self.http);
            let state = Arc::clone(&self.state);
            let bg_paths = paths.clone();
            let cache_policy = self.cache_policy;
            handle.spawn(async move {
                sync_async(&http, &state, &bg_paths, cache_policy).await;
            });
        }

        // Start watching Magpie directories for future changes.
        match start_watcher(
            paths,
            Arc::clone(&self.http),
            Arc::clone(&self.state),
            handle,
            self.cache_policy,
        ) {
            Ok(guard) => {
                *self.watcher.lock() = Some(guard);
            }
            Err(error) => {
                tracing::warn!(%error, "failed to watch Local Magpie directories");
                self.state.write().error = Some(format!("watch failed: {error}"));
            }
        }
    }

    pub(super) async fn reload_now(&self) {
        if let Ok(handle) = Handle::try_current() {
            *self.runtime_handle.lock() = Some(handle);
        }
        let paths = {
            let guard = self.state.read();
            let Some(config) = guard.config.as_ref() else {
                return;
            };
            match resolve_paths(config) {
                Ok(paths) => paths,
                Err(error) => {
                    drop(guard);
                    self.state.write().error = Some(error.to_string());
                    return;
                }
            }
        };
        sync_async(&self.http, &self.state, &paths, self.cache_policy).await;
    }

    pub(super) fn snapshot_overlay(
        &self,
    ) -> (
        String,
        Vec<ProviderModelSnapshot>,
        LocalMagpieStatusSnapshot,
    ) {
        let guard = self.state.read();
        let gateway_url = if guard.gateway_url.is_empty() {
            LOCAL_MAGPIE_DEFAULT_URL.to_owned()
        } else {
            guard.gateway_url.clone()
        };
        let status = LocalMagpieStatusSnapshot {
            config_dir: guard.config_dir.clone(),
            cache_dir: guard.cache_dir.clone(),
            gateway_url: gateway_url.clone(),
            synced_at_ms: guard.synced_at_ms,
            error: guard.error.clone(),
            image_models: guard.image_models.clone(),
        };
        (gateway_url, guard.models.clone(), status)
    }

    pub(super) fn models(&self) -> (String, Vec<ProviderModelSnapshot>) {
        let guard = self.state.read();
        let gateway_url = if guard.gateway_url.is_empty() {
            LOCAL_MAGPIE_DEFAULT_URL.to_owned()
        } else {
            guard.gateway_url.clone()
        };
        (gateway_url, guard.models.clone())
    }

    pub(super) fn model_snapshot(
        &self,
        upstream_model_id: &str,
    ) -> Option<(String, ProviderModelSnapshot)> {
        let guard = self.state.read();
        let model = guard
            .models
            .iter()
            .find(|item| item.id == upstream_model_id)
            .cloned()?;
        let gateway_url = if guard.gateway_url.is_empty() {
            LOCAL_MAGPIE_DEFAULT_URL.to_owned()
        } else {
            guard.gateway_url.clone()
        };
        Some((gateway_url, model))
    }

    pub(super) fn price(&self, upstream_model_id: &str) -> Option<ModelPrice> {
        let guard = self.state.read();
        guard
            .models
            .iter()
            .find(|item| item.id == upstream_model_id)
            .and_then(|item| item.price.clone())
    }

    pub(super) fn resolve_call(
        &self,
        provider_name: &str,
        state: Toggle,
        upstream_model_id: &str,
    ) -> Result<ResolvedCallTarget> {
        if !state.is_enabled() {
            return Err(Error::Config(format!(
                "custom provider '{provider_name}' is disabled"
            )));
        }
        let guard = self.state.read();
        let model = guard
            .models
            .iter()
            .find(|item| item.id == upstream_model_id)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "custom model 'custom:{LOCAL_MAGPIE_PROVIDER_ID}/{upstream_model_id}' not found"
                ))
            })?;
        let base_url = if guard.gateway_url.is_empty() {
            LOCAL_MAGPIE_DEFAULT_URL.to_owned()
        } else {
            guard.gateway_url.clone()
        };
        Ok(ResolvedCallTarget {
            base_url,
            protocol: model.protocol.unwrap_or(ProtocolKind::OpenAiChat),
            upstream_model_id: model.id.clone(),
            call_id_policy: model.call_id_policy,
            max_output_tokens: model.max_output_tokens,
            context_window: model.context_window,
            price: model.price.clone(),
            system_prompt: None,
            headers: Vec::new(),
            extra_params: None,
            secret: LOCAL_MAGPIE_TOKEN.to_owned(),
        })
    }

    pub(super) fn resolve_provider_endpoint(
        &self,
        provider_name: &str,
        state: Toggle,
    ) -> Result<ResolvedProviderEndpoint> {
        if !state.is_enabled() {
            return Err(Error::Config(format!(
                "custom provider '{provider_name}' is disabled"
            )));
        }
        let guard = self.state.read();
        let base_url = if guard.gateway_url.is_empty() {
            LOCAL_MAGPIE_DEFAULT_URL.to_owned()
        } else {
            guard.gateway_url.clone()
        };
        Ok(ResolvedProviderEndpoint {
            provider_id: LOCAL_MAGPIE_PROVIDER_ID.to_owned(),
            provider_name: provider_name.to_owned(),
            base_url,
            secret: LOCAL_MAGPIE_TOKEN.to_owned(),
        })
    }

    pub(super) fn resolve_test(&self, upstream_model_id: &str) -> Result<ResolvedTestTarget> {
        let guard = self.state.read();
        let model = guard
            .models
            .iter()
            .find(|item| item.id == upstream_model_id)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "custom model '{LOCAL_MAGPIE_PROVIDER_ID}/{upstream_model_id}' not found"
                ))
            })?;
        let base_url = if guard.gateway_url.is_empty() {
            LOCAL_MAGPIE_DEFAULT_URL.to_owned()
        } else {
            guard.gateway_url.clone()
        };
        Ok(ResolvedTestTarget {
            base_url,
            protocol: model.protocol.unwrap_or(ProtocolKind::OpenAiChat),
            upstream_model_id: model.id.clone(),
            display_name: model.display_name.clone(),
            price: model.price.clone(),
            secret: LOCAL_MAGPIE_TOKEN.to_owned(),
        })
    }
}

fn start_watcher(
    paths: ResolvedPaths,
    http: Arc<HttpClients>,
    state: Arc<RwLock<LocalMagpieState>>,
    handle: Option<Handle>,
    cache_policy: ExternalCachePolicy,
) -> std::result::Result<WatcherGuard, notify::Error> {
    let (tx, rx) = mpsc::channel();
    let event_tx = tx.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
        let Ok(event) = res else {
            return;
        };
        if event_touches_magpie_files(&event) {
            let _ = event_tx.send(WatchSignal::Event);
        }
    })?;

    for dir in watch_directories(&paths) {
        if let Err(error) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
            tracing::debug!(dir = %dir.display(), %error, "cannot watch Magpie directory");
        }
    }

    let thread = thread::Builder::new()
        .name("local-magpie-watch".into())
        .spawn(move || {
            let mut dirty = false;
            loop {
                let signal = if dirty {
                    rx.recv_timeout(WATCH_DEBOUNCE)
                } else {
                    rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                };
                match signal {
                    Ok(WatchSignal::Event) => {
                        dirty = true;
                    }
                    Ok(WatchSignal::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        dirty = false;
                        sync_blocking(&http, &state, &paths, handle.as_ref(), cache_policy);
                    }
                }
            }
        })
        .map_err(|error| notify::Error::generic(&error.to_string()))?;

    Ok(WatcherGuard {
        stop_tx: tx,
        watcher: Some(watcher),
        thread: Some(thread),
    })
}

fn watch_directories(paths: &ResolvedPaths) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for candidate in [
        paths.config_dir.clone(),
        paths.cache_dir.clone(),
        paths.cache_dir.join("models"),
    ] {
        if candidate.is_dir() && !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }
    dirs
}

fn event_touches_magpie_files(event: &Event) -> bool {
    event.paths.iter().any(|path| is_watched_path(path))
}

fn is_watched_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    if matches!(
        name,
        "providers-state.json"
            | "providers.json"
            | "settings.json"
            | "plugin-providers.json"
            | "plugins.json"
            | "logins.json"
            | "gateway.json"
    ) {
        return true;
    }
    path.parent()
        .and_then(|parent| parent.file_name())
        .and_then(|parent| parent.to_str())
        == Some("models")
        && Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

fn sync_blocking(
    http: &Arc<HttpClients>,
    state: &Arc<RwLock<LocalMagpieState>>,
    paths: &ResolvedPaths,
    handle: Option<&Handle>,
    cache_policy: ExternalCachePolicy,
) {
    let outcome = if is_providers_state_fresh(paths) {
        load_from_state_file_with_retry(paths)
    } else if let Some(handle) = handle {
        handle.block_on(load_stale_or_missing(http, paths))
    } else {
        load_from_state_file_with_retry(paths)
    };
    apply_sync_outcome(state, paths, outcome, cache_policy);
}

async fn sync_async(
    http: &Arc<HttpClients>,
    state: &Arc<RwLock<LocalMagpieState>>,
    paths: &ResolvedPaths,
    cache_policy: ExternalCachePolicy,
) {
    let outcome = if is_providers_state_fresh(paths) {
        load_from_state_file_with_retry(paths)
    } else {
        load_stale_or_missing(http, paths).await
    };
    apply_sync_outcome(state, paths, outcome, cache_policy);
}

struct SyncSuccess {
    gateway_url: String,
    models: Vec<ProviderModelSnapshot>,
    image_models: Vec<ProviderImageModelSnapshot>,
}

fn apply_sync_outcome(
    state: &Arc<RwLock<LocalMagpieState>>,
    paths: &ResolvedPaths,
    outcome: Result<SyncSuccess>,
    cache_policy: ExternalCachePolicy,
) {
    apply_sync_outcome_with(state, paths, outcome, cache_policy, || {
        crate::backend::catalog::invalidate_molten_model_catalog_cache();
    });
}

fn apply_sync_outcome_with(
    state: &Arc<RwLock<LocalMagpieState>>,
    paths: &ResolvedPaths,
    outcome: Result<SyncSuccess>,
    cache_policy: ExternalCachePolicy,
    on_invalidate: impl FnOnce(),
) {
    let changed = {
        let mut guard = state.write();
        guard.config_dir = paths.config_dir.display().to_string();
        guard.cache_dir = paths.cache_dir.display().to_string();
        match outcome {
            Ok(success) => {
                let changed =
                    guard.models != success.models || guard.gateway_url != success.gateway_url;
                guard.gateway_url = success.gateway_url;
                guard.models = success.models;
                guard.image_models = success.image_models;
                guard.synced_at_ms = Some(crate::time::now_ms());
                guard.error = None;
                changed
            }
            Err(error) => {
                // Keep the last valid model catalog on transient read/network errors
                // so active sessions do not drop mid-flight, while still surfacing the issue.
                guard.gateway_url = resolve_gateway_url(&paths.config_dir, None);
                guard.error = Some(error.to_string());
                false
            }
        }
    };
    if changed && cache_policy.should_invalidate() {
        on_invalidate();
    }
}

async fn load_stale_or_missing(http: &HttpClients, paths: &ResolvedPaths) -> Result<SyncSuccess> {
    let state_file = load_from_state_file_with_retry(paths);
    let state_gateway = state_file
        .as_ref()
        .ok()
        .map(|success| success.gateway_url.as_str());
    let gateway_url = resolve_gateway_url(&paths.config_dir, state_gateway);

    match fetch_gateway_models(http, &gateway_url).await {
        Ok((mut models, mut image_models)) => {
            if let Ok(state) = state_file {
                merge_state_decision_models(&mut models, state.models);
                if image_models.is_empty() {
                    image_models = state.image_models;
                }
            }
            Ok(SyncSuccess {
                gateway_url,
                models,
                image_models,
            })
        }
        Err(gateway_error) => match state_file {
            Ok(fallback) => {
                tracing::debug!(
                    %gateway_error,
                    "Magpie gateway unavailable; using providers-state.json fallback"
                );
                Ok(fallback)
            }
            Err(file_error) => Err(Error::Provider(format!(
                "{file_error}; gateway fallback failed: {gateway_error}"
            ))),
        },
    }
}

fn merge_state_decision_models(
    gateway_models: &mut Vec<ProviderModelSnapshot>,
    state_models: Vec<ProviderModelSnapshot>,
) {
    for model in state_models {
        if !model.protocol.is_some_and(ProtocolKind::is_decision) {
            continue;
        }
        if let Some(existing) = gateway_models.iter_mut().find(|item| item.id == model.id) {
            existing.protocol = Some(ProtocolKind::SystemOne);
        } else {
            gateway_models.push(model);
        }
    }
}

async fn fetch_gateway_models(
    http: &HttpClients,
    gateway_url: &str,
) -> Result<(Vec<ProviderModelSnapshot>, Vec<ProviderImageModelSnapshot>)> {
    let url = Url::parse(gateway_url)
        .map_err(|error| Error::Config(format!("invalid Magpie gateway URL: {error}")))?;
    let client = http.client_for(&url)?;
    let catalog = fetch_magpie_models(&client, gateway_url, LOCAL_MAGPIE_TOKEN).await?;
    Ok((
        catalog
            .models
            .into_iter()
            .map(snapshot_from_fetched)
            .collect(),
        catalog.image_models,
    ))
}

fn snapshot_from_fetched(model: FetchedModel) -> ProviderModelSnapshot {
    ProviderModelSnapshot {
        id: model.id,
        display_name: model.display_name,
        protocol: Some(model.protocol.unwrap_or(ProtocolKind::OpenAiChat)),
        images: model.images,
        max_output_tokens: model.max_output_tokens,
        context_window: model.context_window,
        price: model.price,
        efforts: model.efforts,
        default_context: None,
        default_effort: None,
        fast: model.fast,
        default_fast: false,
        call_id_policy: CallIdPolicy::default(),
        system_prompt: None,
        headers: Vec::new(),
        extra_params: None,
        enabled: true,
    }
}

fn is_providers_state_fresh(paths: &ResolvedPaths) -> bool {
    let Some(state_mtime) = file_mtime(&paths.cache_dir.join("providers-state.json")) else {
        return false;
    };
    let latest_config = CONFIG_FRESHNESS_FILES
        .iter()
        .filter_map(|name| file_mtime(&paths.config_dir.join(name)))
        .max();
    latest_config.is_none_or(|config_mtime| state_mtime >= config_mtime)
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn load_from_state_file_with_retry(paths: &ResolvedPaths) -> Result<SyncSuccess> {
    let state_path = paths.cache_dir.join("providers-state.json");
    match load_from_state_file(&paths.config_dir, &state_path) {
        Ok(success) => Ok(success),
        Err(first_error) if state_path.exists() => {
            thread::sleep(PARSE_RETRY_DELAY);
            load_from_state_file(&paths.config_dir, &state_path).or(Err(first_error))
        }
        Err(error) => Err(error),
    }
}

fn load_from_state_file(config_dir: &Path, state_path: &Path) -> Result<SyncSuccess> {
    let raw = read_bounded_text(state_path).map_err(|error| {
        Error::Storage(format!(
            "cannot read Magpie state file {}: {error}",
            state_path.display()
        ))
    })?;
    let parsed = parse_providers_state(&raw)?;
    let gateway_url = resolve_gateway_url(config_dir, parsed.gateway_url.as_deref());
    Ok(SyncSuccess {
        gateway_url,
        models: parsed.models,
        image_models: parsed.image_models,
    })
}

fn read_bounded_text(path: &Path) -> Result<String> {
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(Error::Storage(format!(
            "Magpie file {} exceeds {} bytes",
            path.display(),
            MAX_STATE_FILE_BYTES
        )));
    }
    Ok(fs::read_to_string(path)?)
}

fn resolve_paths(config: &LocalMagpieConfig) -> Result<ResolvedPaths> {
    let config_dir = match config.config_dir.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => expand_tilde(raw)?,
        _ => default_config_dir()?,
    };
    let cache_dir = match config.cache_dir.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => expand_tilde(raw)?,
        _ if config
            .config_dir
            .as_deref()
            .is_some_and(|raw| !raw.trim().is_empty()) =>
        {
            let portable_cache = config_dir.join("cache");
            if portable_cache.is_dir() {
                portable_cache
            } else if config_dir.join("providers-state.json").is_file() {
                config_dir.clone()
            } else {
                default_cache_dir()?
            }
        }
        _ => default_cache_dir()?,
    };
    Ok(ResolvedPaths {
        config_dir,
        cache_dir,
    })
}

fn expand_tilde(raw: &str) -> Result<PathBuf> {
    if raw == "~" {
        return dirs::home_dir()
            .ok_or_else(|| Error::Storage("cannot determine home directory".into()));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        let home = dirs::home_dir()
            .ok_or_else(|| Error::Storage("cannot determine home directory".into()))?;
        return Ok(home.join(rest));
    }
    Ok(PathBuf::from(raw))
}

fn default_config_dir() -> Result<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
        let path = PathBuf::from(&xdg);
        if path.is_absolute() {
            return Ok(path.join("magpie"));
        }
    }
    let home = dirs::home_dir().ok_or_else(|| {
        Error::Storage("cannot determine home directory for Magpie config".into())
    })?;
    Ok(home.join(".config").join("magpie"))
}

fn default_cache_dir() -> Result<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME") {
        let path = PathBuf::from(&xdg);
        if path.is_absolute() {
            return Ok(path.join("magpie"));
        }
    }
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Storage("cannot determine home directory for Magpie cache".into()))?;
    Ok(home.join(".cache").join("magpie"))
}

#[derive(Debug, Deserialize)]
struct GatewayFile {
    #[serde(default)]
    addr: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MagpieSettingsFile {
    #[serde(default)]
    port: Option<u16>,
}

fn resolve_gateway_url(config_dir: &Path, state_gateway_url: Option<&str>) -> String {
    if let Some(url) = read_gateway_json_url(&config_dir.join("gateway.json")) {
        return url;
    }
    if let Some(url) = read_settings_port_url(&config_dir.join("settings.json")) {
        return url;
    }
    if let Some(raw) = state_gateway_url
        && let Ok(url) = normalize_base_url(raw)
    {
        return url;
    }
    LOCAL_MAGPIE_DEFAULT_URL.to_owned()
}

fn read_gateway_json_url(path: &Path) -> Option<String> {
    let raw = read_bounded_text(path).ok()?;
    let parsed: GatewayFile = serde_json::from_str(&raw).ok()?;
    let addr = parsed.addr?.trim().to_owned();
    if addr.is_empty() {
        return None;
    }
    loopback_url_from_addr(&addr)
}

fn loopback_url_from_addr(addr: &str) -> Option<String> {
    if let Ok(socket) = addr.parse::<SocketAddr>() {
        let ip = if socket.ip().is_unspecified() {
            IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        } else {
            socket.ip()
        };
        let normalized = SocketAddr::new(ip, socket.port());
        return Some(format!("http://{normalized}"));
    }
    let (host, port_raw) = addr.rsplit_once(':')?;
    let port: u16 = port_raw.parse().ok()?;
    if port == 0 {
        return None;
    }
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() || host == "0.0.0.0" || host == "::" {
        Some(format!("http://127.0.0.1:{port}"))
    } else if host.contains(':') {
        Some(format!("http://[{host}]:{port}"))
    } else {
        Some(format!("http://{host}:{port}"))
    }
}

fn read_settings_port_url(path: &Path) -> Option<String> {
    let raw = read_bounded_text(path).ok()?;
    let parsed: MagpieSettingsFile = serde_json::from_str(&raw).ok()?;
    let port = parsed.port.filter(|value| *value > 0)?;
    Some(format!("http://127.0.0.1:{port}"))
}

#[derive(Debug, Deserialize)]
struct ProvidersStateRoot {
    #[serde(default)]
    providers: Option<ProvidersStateBody>,
}

#[derive(Debug, Deserialize)]
struct ProvidersStateBody {
    #[serde(default)]
    providers: Vec<MagpieProvider>,
    #[serde(default)]
    gateway: Option<MagpieGateway>,
}

#[derive(Debug, Deserialize)]
struct MagpieGateway {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    groups: Vec<MagpieGroup>,
}

#[derive(Debug, Deserialize)]
struct MagpieGroup {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    efforts: Vec<String>,
    #[serde(default)]
    images: bool,
    #[serde(default)]
    context: Option<u64>,
    #[serde(default)]
    output: Option<u64>,
    #[serde(default)]
    members: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors Magpie's providers-state.json provider flags directly"
)]
struct MagpieProvider {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    chat: String,
    #[serde(default)]
    responses: String,
    #[serde(default)]
    anthropic: String,
    #[serde(default)]
    gemini: String,
    #[serde(default)]
    decide: String,
    /// The model ids this provider answers decision (System One) requests for,
    /// as Magpie's `providers-state.json` lists them.
    #[serde(default)]
    deciders: Vec<String>,
    #[serde(default, rename = "baseAPI")]
    base_api: Option<String>,
    #[serde(default)]
    speaks: Vec<String>,
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    off: bool,
    #[serde(default)]
    unlisted: bool,
    #[serde(default, rename = "noModels")]
    no_models: bool,
    #[serde(default, rename = "priceRate")]
    price_rate: Option<f64>,
    #[serde(default, rename = "keptBy")]
    kept_by: HashMap<String, Vec<String>>,
    #[serde(default, rename = "drawIds")]
    draw_ids: Vec<String>,
    #[serde(default, rename = "drawNames")]
    draw_names: HashMap<String, String>,
    #[serde(default, rename = "hiddenDrawers")]
    hidden_drawers: Vec<String>,
    #[serde(default)]
    account: Option<Value>,
    #[serde(default)]
    models: Vec<MagpieModel>,
}

#[derive(Debug, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors Magpie's providers-state.json model flags directly"
)]
struct MagpieModel {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    default: String,
    #[serde(default)]
    plain: String,
    #[serde(default)]
    efforts: Vec<String>,
    #[serde(default)]
    kept: Vec<String>,
    #[serde(default)]
    reasonless: bool,
    #[serde(default)]
    images: bool,
    #[serde(default)]
    on: bool,
    #[serde(default)]
    context: Option<u64>,
    #[serde(default)]
    output: Option<u64>,
    #[serde(default)]
    listed: Option<u64>,
    #[serde(default, rename = "listedOutput")]
    listed_output: Option<u64>,
    #[serde(default)]
    api: Option<String>,
    #[serde(default)]
    auto: Vec<String>,
    #[serde(default, rename = "noAPI")]
    no_api: bool,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    disabled: String,
    #[serde(default, rename = "canFast")]
    can_fast: bool,
    #[serde(default, rename = "fastOffered")]
    fast_offered: bool,
    #[serde(default)]
    price: Option<RawMagpiePrice>,
    #[serde(default)]
    list: Option<RawMagpiePrice>,
    #[serde(default, rename = "remoteList")]
    remote_list: bool,
}

struct ParsedState {
    gateway_url: Option<String>,
    models: Vec<ProviderModelSnapshot>,
    image_models: Vec<ProviderImageModelSnapshot>,
}

fn parse_providers_state(raw: &str) -> Result<ParsedState> {
    let root: ProvidersStateRoot = serde_json::from_str(raw).map_err(|error| {
        Error::Storage(format!("cannot parse Magpie providers-state.json: {error}"))
    })?;
    let body = root.providers.ok_or_else(|| {
        Error::Storage("Magpie providers-state.json is missing 'providers'".into())
    })?;

    let mut provider_models = Vec::new();
    let mut protocols_by_id: HashMap<String, ProtocolKind> = HashMap::new();
    let mut image_models = Vec::new();
    let mut seen_images = HashSet::new();

    for provider in &body.providers {
        let provider_id = provider.id.trim();
        if provider_id.is_empty() {
            continue;
        }
        let provider_name = if provider.name.trim().is_empty() {
            provider_id
        } else {
            provider.name.trim()
        };

        if provider_is_active(provider) {
            collect_provider_image_models(
                provider,
                provider_id,
                provider_name,
                &mut seen_images,
                &mut image_models,
            );
        }

        if !provider_is_exposed(provider) {
            continue;
        }
        for model in &provider.models {
            if !model_is_exposed(provider, model) {
                continue;
            }
            let model_id = model.id.trim();
            if model_id.is_empty() {
                continue;
            }
            let full_id = format!("{provider_id}/{model_id}");
            let snapshot = convert_magpie_model(provider, provider_name, model, full_id);
            if let Some(protocol) = snapshot.protocol {
                protocols_by_id.insert(snapshot.id.clone(), protocol);
            }
            provider_models.push(snapshot);
        }
    }

    let mut combined = Vec::new();
    let mut seen = HashSet::new();

    if let Some(gateway) = &body.gateway {
        for group in &gateway.groups {
            let id = group.id.trim().to_owned();
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            combined.push(convert_magpie_group(group, id, &protocols_by_id));
        }
    }

    for model in provider_models {
        if seen.insert(model.id.clone()) {
            combined.push(model);
        }
    }

    let gateway_url = body.gateway.and_then(|gateway| gateway.url);
    Ok(ParsedState {
        gateway_url,
        models: combined,
        image_models,
    })
}

fn provider_is_active(provider: &MagpieProvider) -> bool {
    !provider.off && provider.ready
}

#[derive(Clone, Copy)]
enum DisplayNameStyle {
    Plain,
    WithProvider,
}

impl DisplayNameStyle {
    fn from_plain_field(plain: &str) -> Self {
        if plain.trim().is_empty() {
            Self::WithProvider
        } else {
            Self::Plain
        }
    }
}

fn collect_provider_image_models(
    provider: &MagpieProvider,
    provider_id: &str,
    provider_name: &str,
    seen_images: &mut HashSet<String>,
    out: &mut Vec<ProviderImageModelSnapshot>,
) {
    let hidden_drawers: HashSet<&str> = provider
        .hidden_drawers
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .collect();

    for raw_id in &provider.draw_ids {
        let model_id = raw_id.trim();
        if model_id.is_empty() || hidden_drawers.contains(model_id) {
            continue;
        }
        let full_id = format!("{provider_id}/{model_id}");
        if !seen_images.insert(full_id.clone()) {
            continue;
        }
        let base_name = provider
            .draw_names
            .get(model_id)
            .map(String::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(model_id);
        out.push(ProviderImageModelSnapshot {
            id: full_id,
            display_name: format_magpie_display_name(
                base_name,
                provider_name,
                DisplayNameStyle::WithProvider,
            ),
        });
    }

    for model in &provider.models {
        if !model.kind.trim().eq_ignore_ascii_case("image")
            || !model.on
            || !model.disabled.trim().is_empty()
            || model.no_api
        {
            continue;
        }
        let model_id = model.id.trim();
        if model_id.is_empty() || hidden_drawers.contains(model_id) {
            continue;
        }
        let full_id = format!("{provider_id}/{model_id}");
        if !seen_images.insert(full_id.clone()) {
            continue;
        }
        let draw_name = provider
            .draw_names
            .get(model_id)
            .map(String::as_str)
            .map_or("", str::trim);
        let base_name = [model.name.trim(), model.default.trim(), draw_name, model_id]
            .into_iter()
            .find(|candidate| !candidate.is_empty())
            .unwrap_or(model_id);
        out.push(ProviderImageModelSnapshot {
            id: full_id,
            display_name: format_magpie_display_name(
                base_name,
                provider_name,
                DisplayNameStyle::from_plain_field(&model.plain),
            ),
        });
    }
}

fn format_magpie_display_name(
    base_name: &str,
    provider_name: &str,
    style: DisplayNameStyle,
) -> String {
    let suffix = format!(" · {provider_name}");
    if matches!(style, DisplayNameStyle::Plain) || base_name.ends_with(&suffix) {
        base_name.to_owned()
    } else {
        format!("{base_name}{suffix}")
    }
}

fn is_decide_only_provider(provider: &MagpieProvider) -> bool {
    provider.account.is_none()
        && provider.chat.trim().is_empty()
        && provider.responses.trim().is_empty()
        && provider.anthropic.trim().is_empty()
        && provider.gemini.trim().is_empty()
        && !provider.decide.trim().is_empty()
}

fn provider_is_exposed(provider: &MagpieProvider) -> bool {
    !(provider.off || !provider.ready || provider.unlisted || provider.no_models)
}

fn model_is_exposed(provider: &MagpieProvider, model: &MagpieModel) -> bool {
    if !model.on || !model.disabled.trim().is_empty() || model.no_api {
        return false;
    }
    if matches!(
        model.kind.trim().to_ascii_lowercase().as_str(),
        "image" | "video" | "embedding" | "rerank"
    ) {
        return false;
    }
    if provider
        .kept_by
        .get(model.id.trim())
        .is_some_and(|groups| !groups.is_empty())
    {
        return false;
    }
    true
}

fn convert_magpie_model(
    provider: &MagpieProvider,
    provider_name: &str,
    model: &MagpieModel,
    full_id: String,
) -> ProviderModelSnapshot {
    let base_name = [model.name.trim(), model.default.trim(), model.id.trim()]
        .into_iter()
        .find(|candidate| !candidate.is_empty())
        .unwrap_or(&full_id);

    let display_name = format_magpie_display_name(
        base_name,
        provider_name,
        DisplayNameStyle::from_plain_field(&model.plain),
    );

    let protocol = resolve_model_protocol(provider, model);
    let context_window = positive_u64(model.context).or_else(|| positive_u64(model.listed));
    let max_output_tokens =
        positive_u64(model.output).or_else(|| positive_u64(model.listed_output));
    let efforts = if model.reasonless {
        None
    } else {
        let source = if model.kept.is_empty() {
            &model.efforts
        } else {
            &model.kept
        };
        canonical_efforts(source)
    };
    let price = model
        .price
        .as_ref()
        .and_then(|raw| parse_magpie_price(raw, 1.0))
        .or_else(|| {
            let raw = model.list.as_ref()?;
            let rate = if model.remote_list {
                1.0
            } else {
                provider
                    .price_rate
                    .filter(|value| value.is_finite() && *value > 0.0)
                    .unwrap_or(1.0)
            };
            parse_magpie_price(raw, rate)
        });

    ProviderModelSnapshot {
        id: full_id,
        display_name,
        protocol: Some(protocol),
        images: model.images,
        max_output_tokens,
        context_window,
        price,
        efforts,
        default_context: None,
        default_effort: None,
        fast: model.can_fast || model.fast_offered,
        default_fast: false,
        call_id_policy: CallIdPolicy::default(),
        system_prompt: None,
        headers: Vec::new(),
        extra_params: None,
        enabled: true,
    }
}

fn convert_magpie_group(
    group: &MagpieGroup,
    id: String,
    protocols_by_id: &HashMap<String, ProtocolKind>,
) -> ProviderModelSnapshot {
    let display_name = if group.name.trim().is_empty() {
        id.clone()
    } else {
        group.name.trim().to_owned()
    };
    let member_protocols: Vec<ProtocolKind> = group
        .members
        .iter()
        .filter_map(|member| protocols_by_id.get(member.trim()).copied())
        .collect();
    let protocol = if !member_protocols.is_empty()
        && member_protocols
            .iter()
            .all(|kind| *kind == ProtocolKind::OpenAiResponses)
    {
        ProtocolKind::OpenAiResponses
    } else {
        ProtocolKind::OpenAiChat
    };

    ProviderModelSnapshot {
        id,
        display_name,
        protocol: Some(protocol),
        images: group.images,
        max_output_tokens: positive_u64(group.output),
        context_window: positive_u64(group.context),
        price: None,
        efforts: canonical_efforts(&group.efforts),
        default_context: None,
        default_effort: None,
        fast: false,
        default_fast: false,
        call_id_policy: CallIdPolicy::default(),
        system_prompt: None,
        headers: Vec::new(),
        extra_params: None,
        enabled: true,
    }
}

fn positive_u64(value: Option<u64>) -> Option<u64> {
    value.filter(|tokens| *tokens > 0)
}

fn protocol_from_name(raw: &str) -> Option<ProtocolKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "chat" | "openai-chat" => Some(ProtocolKind::OpenAiChat),
        "responses" | "openai-responses" => Some(ProtocolKind::OpenAiResponses),
        "anthropic" | "messages" => Some(ProtocolKind::Anthropic),
        "gemini" | "generate-content" | "generatecontent" => Some(ProtocolKind::Gemini),
        "decide" | "decision" | "system-one" | "systemone" => Some(ProtocolKind::SystemOne),
        _ => None,
    }
}

fn resolve_model_protocol(provider: &MagpieProvider, model: &MagpieModel) -> ProtocolKind {
    // A model Magpie lists among the provider's deciders, marks with
    // `kind: "decision"`, or exposes on a decide-only provider answers the
    // decision (System One) endpoint, so it is not a chat model even when the
    // provider otherwise speaks `chat`.
    let model_id = model.id.trim();
    if (!model_id.is_empty()
        && provider
            .deciders
            .iter()
            .any(|decider| decider.trim() == model_id))
        || model.kind.trim().eq_ignore_ascii_case("decision")
        || is_decide_only_provider(provider)
    {
        return ProtocolKind::SystemOne;
    }
    if let Some(explicit) = model.api.as_deref().and_then(protocol_from_name) {
        return explicit;
    }
    let auto_candidates: Vec<ProtocolKind> = model
        .auto
        .iter()
        .filter_map(|name| protocol_from_name(name))
        .collect();
    if !auto_candidates.is_empty() {
        return choose_protocol(&auto_candidates, &model.id, provider.base_api.as_deref());
    }
    if let Some(base) = provider.base_api.as_deref().and_then(protocol_from_name) {
        return base;
    }
    let speak_candidates: Vec<ProtocolKind> = provider
        .speaks
        .iter()
        .filter_map(|name| protocol_from_name(name))
        .collect();
    if !speak_candidates.is_empty() {
        return choose_protocol(&speak_candidates, &model.id, provider.base_api.as_deref());
    }
    ProtocolKind::OpenAiChat
}

fn choose_protocol(
    candidates: &[ProtocolKind],
    model_id: &str,
    base_api: Option<&str>,
) -> ProtocolKind {
    if candidates.len() == 1 {
        return candidates[0];
    }
    let tail = model_id
        .rsplit('/')
        .next()
        .unwrap_or(model_id)
        .trim()
        .to_ascii_lowercase();
    if tail.starts_with("claude-") && candidates.contains(&ProtocolKind::Anthropic) {
        return ProtocolKind::Anthropic;
    }
    if (tail.starts_with("gemini") || tail.starts_with("gemma"))
        && candidates.contains(&ProtocolKind::Gemini)
    {
        return ProtocolKind::Gemini;
    }
    if is_responses_family(&tail) && candidates.contains(&ProtocolKind::OpenAiResponses) {
        return ProtocolKind::OpenAiResponses;
    }
    if let Some(base) = base_api.and_then(protocol_from_name)
        && candidates.contains(&base)
    {
        return base;
    }
    candidates[0]
}

fn is_responses_family(tail: &str) -> bool {
    if tail.starts_with("gpt-") || tail.starts_with("codex") || tail.starts_with("grok") {
        return true;
    }
    matches!(tail.as_bytes(), [b'o', b'1'..=b'9', ..])
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cache_invalidation_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn sample_model(id: &str) -> ProviderModelSnapshot {
        ProviderModelSnapshot {
            id: id.to_owned(),
            display_name: id.to_owned(),
            protocol: Some(ProtocolKind::OpenAiChat),
            images: false,
            max_output_tokens: None,
            context_window: None,
            price: None,
            efforts: None,
            default_context: None,
            default_effort: None,
            fast: false,
            default_fast: false,
            call_id_policy: CallIdPolicy::default(),
            system_prompt: None,
            headers: Vec::new(),
            extra_params: None,
            enabled: true,
        }
    }

    #[test]
    fn apply_sync_outcome_invalidates_only_on_model_or_gateway_change_when_enabled() {
        let state = Arc::new(RwLock::new(LocalMagpieState {
            gateway_url: LOCAL_MAGPIE_DEFAULT_URL.to_owned(),
            ..LocalMagpieState::default()
        }));
        let paths = ResolvedPaths {
            config_dir: PathBuf::from("/tmp/magpie-cfg"),
            cache_dir: PathBuf::from("/tmp/magpie-cache"),
        };
        let invalidations = AtomicUsize::new(0);

        // Initial model addition under Invalidate policy triggers invalidation after dropping lock.
        apply_sync_outcome_with(
            &state,
            &paths,
            Ok(SyncSuccess {
                gateway_url: LOCAL_MAGPIE_DEFAULT_URL.to_owned(),
                models: vec![sample_model("acme/gpt-6")],
                image_models: Vec::new(),
            }),
            ExternalCachePolicy::Invalidate,
            || {
                assert!(
                    state.try_read().is_some(),
                    "state write lock must be dropped before external cache invalidation"
                );
                invalidations.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(invalidations.load(Ordering::SeqCst), 1);

        // Unchanged models + gateway must not re-invalidate.
        apply_sync_outcome_with(
            &state,
            &paths,
            Ok(SyncSuccess {
                gateway_url: LOCAL_MAGPIE_DEFAULT_URL.to_owned(),
                models: vec![sample_model("acme/gpt-6")],
                image_models: Vec::new(),
            }),
            ExternalCachePolicy::Invalidate,
            || {
                invalidations.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(invalidations.load(Ordering::SeqCst), 1);

        // Gateway URL change triggers invalidation.
        apply_sync_outcome_with(
            &state,
            &paths,
            Ok(SyncSuccess {
                gateway_url: "http://127.0.0.1:4100".to_owned(),
                models: vec![sample_model("acme/gpt-6")],
                image_models: Vec::new(),
            }),
            ExternalCachePolicy::Invalidate,
            || {
                invalidations.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(invalidations.load(Ordering::SeqCst), 2);

        // Preserve policy never invalidates even when models change.
        apply_sync_outcome_with(
            &state,
            &paths,
            Ok(SyncSuccess {
                gateway_url: "http://127.0.0.1:4100".to_owned(),
                models: vec![sample_model("acme/claude-next")],
                image_models: Vec::new(),
            }),
            ExternalCachePolicy::Preserve,
            || {
                invalidations.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(invalidations.load(Ordering::SeqCst), 2);

        // Transient sync error never invalidates.
        apply_sync_outcome_with(
            &state,
            &paths,
            Err(Error::Storage("transient read error".into())),
            ExternalCachePolicy::Invalidate,
            || {
                invalidations.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(invalidations.load(Ordering::SeqCst), 2);
    }
}
