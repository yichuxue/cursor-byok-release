//! Standalone custom model providers: configuration, multi-key rotation, `/models` discovery, and inference.

pub(crate) mod adapters;
mod bridge;
mod client;
mod detect;
mod fetch;
mod local_magpie;
mod proxy;
mod snapshots;
mod store;

use std::sync::{Arc, OnceLock};

use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    Error, Result,
    calls::{CallRecorder, CallStore, NewLlmCall, provider_request_url},
    model::{CatalogModel, ModelInvocation},
    provider::ProviderStream,
};

pub(crate) use adapters::system_one::{
    DecisionAnswer, DecisionQuestion, DecisionRequest, DecisionResponse,
};
pub use adapters::{CallIdPolicy, ProtocolKind};
pub use bridge::{
    CustomProviderView, DetectModelsView, DetectionView, FetchedModelView, KeyModelsView,
    LocalMagpieStatusView, ModelDetectionView, ProviderCreateResult, ProviderImageModelView,
    ProviderKeyView, ProviderModelView, Providers, ProvidersSnapshot, RevealedKeyView,
};
pub(crate) use fetch::FetchedModel;
#[cfg(test)]
pub(crate) use snapshots::AddModelInput;
pub use snapshots::ProviderKind;
use snapshots::{AddModelDraft, FetchKeyTarget, KeyModelsResult, SyncKeyDraft};
pub(crate) use snapshots::{
    CustomProviderSnapshot, LocalMagpieStatusSnapshot, ModelHeader, ModelPrice, ModelPriceTier,
    ModelUpdate, ProviderImageModelSnapshot, ProviderKeySnapshot, ProviderModelSnapshot,
    ProvidersSnapshotData, RevealedKeySnapshot,
};
pub(crate) use store::{
    CustomProviderRecord, ProviderImportMode, ProviderImportStats, ProvidersRollbackSnapshot,
    ResolvedProviderEndpoint, SecretPolicy, Toggle, summarize_backup_providers,
};

use client::HttpClients;
use local_magpie::LocalMagpie;
use store::Store;

static SHARED_STORE: OnceLock<ProviderStore> = OnceLock::new();

pub(crate) fn shared_store() -> Result<ProviderStore> {
    if let Some(store) = SHARED_STORE.get() {
        return Ok(store.clone());
    }
    let store = ProviderStore::managed()?;
    Ok(SHARED_STORE.get_or_init(|| store).clone())
}

/// Thread-safe handle to custom provider storage and HTTP streaming.
#[derive(Clone)]
pub struct ProviderStore {
    store: Arc<Store>,
    http: Arc<HttpClients>,
    local_magpie: Arc<LocalMagpie>,
}

impl std::fmt::Debug for ProviderStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderStore").finish_non_exhaustive()
    }
}

impl ProviderStore {
    fn build(store: Store) -> Self {
        let http = Arc::new(HttpClients::default());
        let local_magpie = Arc::new(LocalMagpie::new(
            Arc::clone(&http),
            store.external_cache_policy(),
        ));
        if let Some(config) = store.local_magpie_config() {
            if store
                .local_magpie_meta()
                .is_some_and(|(_, enabled)| enabled)
            {
                local_magpie.configure(config);
            } else {
                local_magpie.remember(config);
            }
        }
        Self {
            store: Arc::new(store),
            http,
            local_magpie,
        }
    }

    /// Opens the managed custom providers store under `~/.cursor-byok-next/providers.json`.
    pub fn managed() -> Result<Self> {
        Ok(Self::build(Store::managed()?))
    }

    /// Opens a custom providers store at an explicit path (for tests).
    #[cfg(test)]
    pub(crate) fn at(path: std::path::PathBuf) -> Result<Self> {
        Ok(Self::build(Store::open(path)?))
    }

    /// Opens the built-in Local Magpie provider with isolated test directories.
    #[cfg(test)]
    pub(crate) fn at_with_local_magpie(
        path: std::path::PathBuf,
        config_dir: &str,
        cache_dir: &str,
    ) -> Result<Self> {
        let store = Store::open(path)?.with_local_magpie();
        store.update_local_magpie(
            store::LOCAL_MAGPIE_PROVIDER_ID,
            store::LOCAL_MAGPIE_DEFAULT_NAME,
            Some(config_dir),
            Some(cache_dir),
        )?;
        Ok(Self::build(store))
    }

    #[cfg(test)]
    pub(crate) fn local_magpie_watching(&self) -> bool {
        self.local_magpie.is_watching()
    }

    pub(crate) fn snapshot(&self) -> ProvidersSnapshotData {
        let mut snapshot = self.store.snapshot();
        for provider in &mut snapshot.providers {
            if provider.kind == ProviderKind::LocalMagpie {
                let (gateway_url, models, status) = self.local_magpie.snapshot_overlay();
                provider.base_url.clone_from(&gateway_url);
                provider.host = store::host_label(&gateway_url);
                provider.models = models;
                provider.local_magpie = Some(status);
            }
        }
        snapshot
    }

    pub(crate) fn configured_models(&self) -> Vec<CatalogModel> {
        let mut models = self.store.configured_models();
        if let Some((name, true)) = self.store.local_magpie_meta() {
            let (gateway_url, magpie_models) = self.local_magpie.models();
            models.extend(
                magpie_models
                    .iter()
                    .filter(|model| !model.protocol.is_some_and(ProtocolKind::is_decision))
                    .map(|model| {
                        store::catalog_model_from_snapshot(
                            store::LOCAL_MAGPIE_PROVIDER_ID,
                            &name,
                            &gateway_url,
                            model,
                        )
                    }),
            );
        }
        models
    }

    pub(crate) fn model(&self, id: &str) -> Option<CatalogModel> {
        if let Some(found) = self.store.model(id) {
            return Some(found);
        }
        let (catalog, protocol) = self.local_magpie_auto_review_model(id)?;
        (!protocol.is_decision()).then_some(catalog)
    }

    pub(crate) fn auto_review_model(&self, id: &str) -> Option<(CatalogModel, ProtocolKind)> {
        if let Some(found) = self.store.auto_review_model(id) {
            return Some(found);
        }
        self.local_magpie_auto_review_model(id)
    }

    fn local_magpie_auto_review_model(&self, id: &str) -> Option<(CatalogModel, ProtocolKind)> {
        let (provider_id, upstream_id) = store::parse_custom_model_id_parts(id)?;
        if provider_id != store::LOCAL_MAGPIE_PROVIDER_ID {
            return None;
        }
        let (name, true) = self.store.local_magpie_meta()? else {
            return None;
        };
        let (gateway_url, model) = self.local_magpie.model_snapshot(upstream_id)?;
        let protocol = model.protocol.unwrap_or(ProtocolKind::OpenAiChat);
        Some((
            store::catalog_model_from_snapshot(
                store::LOCAL_MAGPIE_PROVIDER_ID,
                &name,
                &gateway_url,
                &model,
            ),
            protocol,
        ))
    }

    /// What a recorded call's model charges, when the model has a price.
    pub(crate) fn price(&self, model_hash: &str) -> Option<ModelPrice> {
        if let Some(price) = self.store.price(model_hash) {
            return Some(price);
        }
        let (provider_id, upstream_id) = store::parse_custom_model_id_parts(model_hash)?;
        if provider_id != store::LOCAL_MAGPIE_PROVIDER_ID {
            return None;
        }
        self.local_magpie.price(upstream_id)
    }

    fn resolve_call(&self, custom_id: &str) -> Result<store::ResolvedCallTarget> {
        if let Some((provider_id, upstream_id)) = store::parse_custom_model_id_parts(custom_id)
            && provider_id == store::LOCAL_MAGPIE_PROVIDER_ID
        {
            let Some((name, enabled)) = self.store.local_magpie_meta() else {
                return Err(Error::NotFound(format!(
                    "custom provider '{}' not found",
                    store::LOCAL_MAGPIE_PROVIDER_ID
                )));
            };
            return self
                .local_magpie
                .resolve_call(&name, Toggle::from(enabled), upstream_id);
        }
        self.store.resolve_call(custom_id)
    }

    pub(crate) fn resolve_provider_endpoint(
        &self,
        provider_id: &str,
    ) -> Result<ResolvedProviderEndpoint> {
        if provider_id == store::LOCAL_MAGPIE_PROVIDER_ID {
            let Some((name, enabled)) = self.store.local_magpie_meta() else {
                return Err(Error::NotFound(format!(
                    "custom provider '{}' not found",
                    store::LOCAL_MAGPIE_PROVIDER_ID
                )));
            };
            return self
                .local_magpie
                .resolve_provider_endpoint(&name, Toggle::from(enabled));
        }
        self.store.resolve_provider_endpoint(provider_id)
    }

    pub fn reveal_keys(&self, provider_id: &str) -> Result<Vec<RevealedKeySnapshot>> {
        self.store.reveal_keys(provider_id)
    }

    pub(crate) fn http_client_for(&self, url: &Url) -> Result<reqwest::Client> {
        self.http.client_for(url)
    }

    pub(crate) fn stream_model(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
        recorder: Option<CallRecorder>,
    ) -> ProviderStream {
        let target = self.resolve_call(&invocation.request.model.model_id);
        client::stream_target(
            Arc::clone(&self.http),
            target,
            invocation,
            cancellation,
            recorder,
        )
    }

    pub(crate) async fn decide_model(
        &self,
        model_id: &str,
        request: DecisionRequest,
        cancellation: CancellationToken,
        recorder: Option<CallRecorder>,
    ) -> Result<DecisionResponse> {
        let target = self.resolve_call(model_id);
        client::decide_target(
            Arc::clone(&self.http),
            target,
            request,
            cancellation,
            recorder,
        )
        .await
    }

    pub(crate) fn create_provider(
        &self,
        name: &str,
        base_url: &str,
        protocol: ProtocolKind,
        initial_key_label: Option<&str>,
        initial_key_secret: Option<&str>,
    ) -> Result<(String, ProvidersSnapshotData)> {
        let (id, _) = self.store.create_provider(
            name,
            base_url,
            protocol,
            initial_key_label,
            initial_key_secret,
        )?;
        Ok((id, self.snapshot()))
    }

    pub(crate) fn update_provider(
        &self,
        provider_id: &str,
        name: &str,
        base_url: &str,
        protocol: ProtocolKind,
    ) -> Result<ProvidersSnapshotData> {
        self.store
            .update_provider(provider_id, name, base_url, protocol)?;
        Ok(self.snapshot())
    }

    pub(crate) async fn update_local_magpie(
        &self,
        provider_id: &str,
        name: &str,
        config_dir: Option<&str>,
        cache_dir: Option<&str>,
    ) -> Result<ProvidersSnapshotData> {
        self.store
            .update_local_magpie(provider_id, name, config_dir, cache_dir)?;
        self.apply_local_magpie_runtime().await;
        Ok(self.snapshot())
    }

    pub(crate) async fn sync_local_magpie(&self) -> Result<ProvidersSnapshotData> {
        if let Some(config) = self.store.local_magpie_config() {
            if !self.local_magpie_enabled() {
                self.local_magpie.remember(config);
            }
            self.local_magpie.reload_now().await;
        }
        Ok(self.snapshot())
    }

    pub(crate) async fn set_provider_enabled(
        &self,
        provider_id: &str,
        state: Toggle,
    ) -> Result<ProvidersSnapshotData> {
        self.store.set_provider_enabled(provider_id, state)?;
        if provider_id == store::LOCAL_MAGPIE_PROVIDER_ID {
            self.apply_local_magpie_runtime().await;
        }
        Ok(self.snapshot())
    }

    pub(crate) fn export_backup(&self, secrets: SecretPolicy) -> Vec<CustomProviderRecord> {
        self.store.export_records(secrets)
    }

    pub(crate) fn validate_backup(
        records: &[CustomProviderRecord],
        secrets: SecretPolicy,
    ) -> Result<()> {
        Store::validate_import(records, secrets)
    }

    pub(crate) fn import_backup_sync(
        &self,
        incoming: &[CustomProviderRecord],
        mode: ProviderImportMode,
        secrets: SecretPolicy,
    ) -> Result<(ProviderImportStats, ProvidersRollbackSnapshot)> {
        self.store.import_records(incoming, mode, secrets)
    }

    pub(crate) fn restore_backup_rollback_sync(
        &self,
        snapshot: ProvidersRollbackSnapshot,
    ) -> Result<()> {
        self.store.restore_rollback(snapshot)
    }

    pub(crate) async fn refresh_local_magpie_runtime(&self) {
        self.apply_local_magpie_runtime().await;
    }

    fn local_magpie_enabled(&self) -> bool {
        self.store
            .local_magpie_meta()
            .is_some_and(|(_, enabled)| enabled)
    }

    async fn apply_local_magpie_runtime(&self) {
        let Some(config) = self.store.local_magpie_config() else {
            return;
        };
        if self.local_magpie_enabled() {
            self.local_magpie.configure(config);
            self.local_magpie.reload_now().await;
        } else {
            self.local_magpie.remember(config);
            self.local_magpie.stop_watch();
        }
    }

    pub(crate) fn delete_provider(&self, provider_id: &str) -> Result<ProvidersSnapshotData> {
        self.store.delete_provider(provider_id)?;
        Ok(self.snapshot())
    }

    pub(crate) fn add_key(
        &self,
        provider_id: &str,
        label: &str,
        secret: &str,
    ) -> Result<ProvidersSnapshotData> {
        self.store.add_key(provider_id, label, secret)?;
        Ok(self.snapshot())
    }

    pub(crate) fn update_key(
        &self,
        provider_id: &str,
        key_id: &str,
        label: &str,
        secret: Option<&str>,
    ) -> Result<ProvidersSnapshotData> {
        self.store.update_key(provider_id, key_id, label, secret)?;
        Ok(self.snapshot())
    }

    pub(crate) fn set_key_enabled(
        &self,
        provider_id: &str,
        key_id: &str,
        state: Toggle,
    ) -> Result<ProvidersSnapshotData> {
        self.store.set_key_enabled(provider_id, key_id, state)?;
        Ok(self.snapshot())
    }

    pub(crate) fn remove_key(
        &self,
        provider_id: &str,
        key_id: &str,
    ) -> Result<ProvidersSnapshotData> {
        self.store.remove_key(provider_id, key_id)?;
        Ok(self.snapshot())
    }

    fn sync_keys(
        &self,
        provider_id: &str,
        keys: Vec<SyncKeyDraft>,
    ) -> Result<ProvidersSnapshotData> {
        self.store.sync_keys(provider_id, keys)?;
        Ok(self.snapshot())
    }

    #[cfg(test)]
    pub(crate) fn add_models(
        &self,
        provider_id: &str,
        models: Vec<AddModelInput>,
    ) -> Result<ProvidersSnapshotData> {
        self.store.add_models(provider_id, models)?;
        Ok(self.snapshot())
    }

    fn add_model_drafts(
        &self,
        provider_id: &str,
        models: Vec<AddModelDraft>,
    ) -> Result<ProvidersSnapshotData> {
        self.store.add_model_drafts(provider_id, models)?;
        Ok(self.snapshot())
    }

    pub(crate) fn update_models(
        &self,
        provider_id: &str,
        updates: Vec<ModelUpdate>,
    ) -> Result<ProvidersSnapshotData> {
        self.store.update_models(provider_id, updates)?;
        Ok(self.snapshot())
    }

    pub(crate) fn set_model_enabled(
        &self,
        provider_id: &str,
        model_id: &str,
        state: Toggle,
    ) -> Result<ProvidersSnapshotData> {
        self.store.set_model_enabled(provider_id, model_id, state)?;
        Ok(self.snapshot())
    }

    /// Switches a group of models on or off in one atomic write.
    pub(crate) fn set_models_enabled(
        &self,
        provider_id: &str,
        model_ids: &[String],
        state: Toggle,
    ) -> Result<ProvidersSnapshotData> {
        self.store
            .set_models_enabled(provider_id, model_ids, state)?;
        Ok(self.snapshot())
    }

    pub(crate) fn remove_model(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Result<ProvidersSnapshotData> {
        self.store.remove_model(provider_id, model_id)?;
        Ok(self.snapshot())
    }

    #[cfg(test)]
    pub(crate) async fn fetch_models(
        &self,
        provider_id: &str,
        base_url_override: Option<&str>,
        protocol_override: Option<ProtocolKind>,
    ) -> Result<Vec<FetchedModel>> {
        let target = self.store.resolve_fetch(provider_id)?;
        let (base_url, url) = if let Some(raw) = base_url_override {
            let normalized = store::normalize_base_url(raw)?;
            let url = ensure_same_origin(&target.base_url, &normalized)?;
            (normalized, url)
        } else {
            let url = Url::parse(&target.base_url)
                .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
            (target.base_url, url)
        };
        let protocol = protocol_override.unwrap_or(target.protocol);
        let client = self.http.client_for(&url)?;
        fetch::fetch_models(&client, &base_url, protocol, &target.secret).await
    }

    /// Concurrently fetches `/models` for every enabled API key target,
    /// preserving input order and returning per-key results when at least one
    /// key succeeds.
    pub(crate) async fn fetch_models_for_keys(
        &self,
        provider_id: Option<&str>,
        base_url: &str,
        protocol: ProtocolKind,
        targets: Vec<FetchKeyTarget>,
    ) -> Result<Vec<KeyModelsResult>> {
        let base_url = store::normalize_base_url(base_url)?;
        if targets.is_empty() {
            return Err(Error::Config("API key is required".into()));
        }
        let url = Url::parse(&base_url)
            .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
        let mut resolved = Vec::with_capacity(targets.len());
        for target in targets {
            let secret = if let Some(secret) = target
                .secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                secret.to_owned()
            } else {
                let Some(pid) = provider_id.map(str::trim).filter(|id| !id.is_empty()) else {
                    return Err(Error::Config("API key is required".into()));
                };
                let fetch_target = match target
                    .key_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                {
                    Some(kid) => self.store.resolve_fetch_for_key(pid, kid)?,
                    None => self.store.resolve_fetch(pid)?,
                };
                let _ = ensure_same_origin(&fetch_target.base_url, &base_url)?;
                fetch_target.secret
            };
            resolved.push((target, secret));
        }
        let client = self.http.client_for(&url)?;

        let futures = resolved.into_iter().map(|(target, secret)| {
            let client = client.clone();
            let base_url = base_url.clone();
            async move {
                let outcome = fetch::fetch_models(&client, &base_url, protocol, &secret).await;
                (target, outcome)
            }
        });
        let fetched = futures_util::future::join_all(futures).await;

        let mut results = Vec::with_capacity(fetched.len());
        let mut any_ok = false;
        let mut first_error: Option<Error> = None;
        for (target, outcome) in fetched {
            match outcome {
                Ok(models) => {
                    any_ok = true;
                    results.push(KeyModelsResult {
                        slot_id: target.slot_id,
                        key_id: target.key_id,
                        label: target.label,
                        models,
                        error: None,
                    });
                }
                Err(error) => {
                    let message = error.to_string();
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    results.push(KeyModelsResult {
                        slot_id: target.slot_id,
                        key_id: target.key_id,
                        label: target.label,
                        models: Vec::new(),
                        error: Some(message),
                    });
                }
            }
        }
        if !any_ok {
            return Err(first_error.unwrap_or_else(|| {
                Error::Provider("failed to fetch models from provider".into())
            }));
        }
        Ok(results)
    }

    /// Asks one model on its own protocol, the way the model row's test does,
    /// optionally persisting the attempt to `calls` and observing `cancellation`.
    pub(crate) async fn test_model(
        &self,
        provider_id: &str,
        model_id: &str,
        calls: Option<&CallStore>,
        cancellation: Option<&CancellationToken>,
    ) -> Result<detect::Detection> {
        let target = if provider_id == store::LOCAL_MAGPIE_PROVIDER_ID {
            if self.store.local_magpie_meta().is_none() {
                return Err(Error::NotFound(format!(
                    "custom provider '{provider_id}' not found"
                )));
            }
            self.local_magpie.resolve_test(model_id)?
        } else {
            self.store.resolve_test(provider_id, model_id)?
        };
        let url = Url::parse(&target.base_url)
            .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
        let client = self.http.probe_client_for(&url)?;
        if cancellation.is_some_and(CancellationToken::is_cancelled) {
            return Err(Error::Cancelled);
        }
        let call_entry = match calls {
            Some(calls) => Some(start_test_recorder(calls, provider_id, &target).await),
            None => None,
        };
        let _cancel_guard = call_entry
            .as_ref()
            .map(|(_, recorder)| recorder.cancel_on_drop());
        let recorder = call_entry.as_ref().map(|(_, recorder)| recorder);
        let probe_fut = detect::test_model_recorded(
            &client,
            &target.base_url,
            &target.secret,
            target.protocol,
            &target.upstream_model_id,
            recorder,
        );
        let mut detection = match cancellation {
            Some(token) => tokio::select! {
                biased;
                () = token.cancelled() => {
                    if let Some(recorder) = recorder {
                        recorder.cancelled().await;
                    }
                    return Err(Error::Cancelled);
                }
                detection = probe_fut => detection,
            },
            None => probe_fut.await,
        };
        detection.call_id = call_entry.map(|(call_id, _)| call_id);
        Ok(detection)
    }

    /// Tests all (or the specified subset of) models on a provider in parallel
    /// (up to 6 concurrent probes), preserving input order and never holding a
    /// store lock across HTTP I/O.
    pub(crate) async fn test_all_models(
        &self,
        provider_id: &str,
        model_ids: Option<&[String]>,
        calls: Option<&CallStore>,
    ) -> Result<Vec<detect::Detection>> {
        const MAX_CONCURRENCY: usize = 6;

        let ids: Vec<String> = match model_ids {
            Some(explicit) => explicit.to_vec(),
            None if provider_id == store::LOCAL_MAGPIE_PROVIDER_ID => {
                if self.store.local_magpie_meta().is_none() {
                    return Err(Error::NotFound(format!(
                        "custom provider '{provider_id}' not found"
                    )));
                }
                self.local_magpie
                    .models()
                    .1
                    .into_iter()
                    .map(|model| model.id)
                    .collect()
            }
            None => self.store.provider_model_ids(provider_id)?,
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut targets = Vec::with_capacity(ids.len());
        for model_id in &ids {
            let target = if provider_id == store::LOCAL_MAGPIE_PROVIDER_ID {
                self.local_magpie.resolve_test(model_id)?
            } else {
                self.store.resolve_test(provider_id, model_id)?
            };
            let url = Url::parse(&target.base_url)
                .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
            let client = self.http.probe_client_for(&url)?;
            targets.push((client, target));
        }

        let semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENCY));
        let mut handles = Vec::with_capacity(targets.len());
        for (client, target) in targets {
            let semaphore = Arc::clone(&semaphore);
            let calls = calls.cloned();
            let provider_id = provider_id.to_owned();
            handles.push(tokio::spawn(async move {
                let _permit = semaphore.acquire_owned().await;
                let recorded = match calls.as_ref() {
                    Some(calls) => Some(start_test_recorder(calls, &provider_id, &target).await),
                    None => None,
                };
                let _cancel_guard = recorded
                    .as_ref()
                    .map(|(_, recorder)| recorder.cancel_on_drop());
                let mut detection = detect::test_model_recorded(
                    &client,
                    &target.base_url,
                    &target.secret,
                    target.protocol,
                    &target.upstream_model_id,
                    recorded.as_ref().map(|(_, recorder)| recorder),
                )
                .await;
                detection.call_id = recorded.map(|(call_id, _)| call_id);
                detection
            }));
        }

        let mut results = Vec::with_capacity(handles.len());
        for handle in handles {
            let detection = handle
                .await
                .map_err(|error| Error::Runtime(format!("model test task failed: {error}")))?;
            results.push(detection);
        }
        Ok(results)
    }

    /// Asks one model that the add form has not saved yet, on the protocol
    /// the form picked.
    pub(crate) async fn test_preview_model(
        &self,
        base_url: &str,
        secret: &str,
        protocol: ProtocolKind,
        model: &str,
    ) -> Result<detect::Detection> {
        let base_url = store::normalize_base_url(base_url)?;
        let url = Url::parse(&base_url)
            .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
        let client = self.http.probe_client_for(&url)?;
        Ok(detect::test_model(&client, &base_url, secret, protocol, model).await)
    }

    pub(crate) async fn detect_protocols(
        &self,
        base_url: &str,
        secret: &str,
        model: &str,
        picked: &[String],
    ) -> Result<Vec<detect::Detection>> {
        let base_url = store::normalize_base_url(base_url)?;
        let url = Url::parse(&base_url)
            .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
        let client = self.http.probe_client_for(&url)?;
        let mut candidates: Vec<String> = Vec::new();
        for candidate in std::iter::once(model).chain(picked.iter().map(String::as_str)) {
            let id = candidate.trim();
            if !id.is_empty() && !candidates.iter().any(|existing| existing == id) {
                candidates.push(id.to_owned());
            }
        }
        // Nothing typed and nothing picked: the vendor's list is asked, under
        // a bound of its own so it can't hold the probes up.
        if candidates.is_empty()
            && let Ok(listed) =
                fetch::probe_models(&client, &base_url, ProtocolKind::OpenAiChat, secret).await
        {
            candidates.extend(listed.into_iter().map(|item| item.id));
        }
        Ok(detect::detect_protocols(&client, &base_url, secret, &candidates).await)
    }

    pub(crate) async fn detect_models(
        &self,
        base_url: &str,
        secret: &str,
        models: &[String],
    ) -> Result<(Vec<detect::ModelDetection>, Vec<detect::Detection>)> {
        let base_url = store::normalize_base_url(base_url)?;
        let url = Url::parse(&base_url)
            .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
        let client = self.http.probe_client_for(&url)?;
        Ok(detect::detect_models(&client, &base_url, secret, models).await)
    }
}

fn sanitize_request_url(raw: &str) -> String {
    if let Ok(mut parsed) = Url::parse(raw) {
        parsed.set_query(None);
        parsed.set_fragment(None);
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        return parsed.into();
    }
    raw.split(['?', '#']).next().unwrap_or(raw).to_owned()
}

async fn start_test_recorder(
    calls: &CallStore,
    provider_id: &str,
    target: &store::ResolvedTestTarget,
) -> (String, CallRecorder) {
    let call_id = format!("model-test-{}", uuid::Uuid::new_v4());
    let model_hash = store::custom_model_id(provider_id, &target.upstream_model_id);
    let coord = provider_request_url(&model_hash);
    let raw_request_url = detect::detect_base(&target.base_url, target.protocol)
        .and_then(|stored| {
            client::resolve_endpoint(&stored, target.protocol, &target.upstream_model_id)
        })
        .unwrap_or_else(|_| target.base_url.clone());
    let request_url = sanitize_request_url(&raw_request_url);
    let display_name = if target.display_name.trim().is_empty() {
        target.upstream_model_id.clone()
    } else {
        target.display_name.clone()
    };
    let recorder = CallRecorder::start(
        calls.clone(),
        NewLlmCall {
            call_id: call_id.clone(),
            run_id: "model-test".into(),
            conversation_id: String::new(),
            provider_call_index: 0,
            model_hash,
            provider_type: coord.provider,
            provider_url: coord.url,
            request_type: target.protocol.as_str().into(),
            request_url,
            model_id: target.upstream_model_id.clone(),
            display_name,
            reasoning_effort: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        },
    )
    .await;
    recorder.set_price(target.price.clone());
    (call_id, recorder)
}

fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host() == right.host()
        && left.port_or_known_default() == right.port_or_known_default()
}

fn ensure_same_origin(saved_base_url: &str, override_base_url: &str) -> Result<Url> {
    let saved_url = Url::parse(saved_base_url)
        .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
    let override_url = Url::parse(override_base_url)
        .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
    if !same_origin(&saved_url, &override_url) {
        return Err(Error::Config(
            "base URL override must match the saved provider's scheme, host, and port".into(),
        ));
    }
    Ok(override_url)
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn fetch_models_allows_same_host_path_override_and_rejects_cross_host_override() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let read = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..read]).into_owned();
            let body = r#"{"data":[{"id":"claude-override","display_name":"Claude Override"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
            req
        });

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let (provider_id, _) = store
            .create_provider(
                "Saved Provider",
                &format!("http://{addr}/v1"),
                ProtocolKind::OpenAiChat,
                Some("default"),
                Some("sk-saved-secret"),
            )
            .unwrap();

        // Cross-host, different-port, and different-scheme overrides must be rejected
        // before sending any saved credential.
        for bad_override in [
            format!("http://evil.example:{}/custom", addr.port()),
            "http://127.0.0.1:1/custom".to_owned(),
            format!("https://{addr}/custom"),
        ] {
            let err = store
                .fetch_models(&provider_id, Some(&bad_override), None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, Error::Config(_)),
                "expected Error::Config for cross-origin override {bad_override}, got {err:?}"
            );
            let key_err = store
                .fetch_models_for_keys(
                    Some(&provider_id),
                    &bad_override,
                    ProtocolKind::OpenAiChat,
                    vec![FetchKeyTarget {
                        slot_id: "k-1".into(),
                        key_id: None,
                        label: "Saved".into(),
                        secret: None,
                    }],
                )
                .await
                .unwrap_err();
            assert!(
                matches!(key_err, Error::Config(_)),
                "expected Error::Config for saved-key cross-origin override {bad_override}, got {key_err:?}"
            );
        }

        // Same scheme + host + effective port with a different path must succeed.
        let override_url = format!("http://{addr}/custom");
        let models = store
            .fetch_models(
                &provider_id,
                Some(&override_url),
                Some(ProtocolKind::Anthropic),
            )
            .await
            .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-override");

        let req = server.await.unwrap();
        let lower = req.to_ascii_lowercase();
        assert!(req.starts_with("GET /custom/models "), "req={req}");
        assert!(lower.contains("x-api-key: sk-saved-secret"), "req={req}");

        // Empty override must fail validation instead of silently falling back to the saved URL.
        let empty_err = store
            .fetch_models(&provider_id, Some("   "), None)
            .await
            .unwrap_err();
        assert!(matches!(empty_err, Error::Config(_)));
    }

    #[tokio::test]
    async fn test_all_models_runs_probes_concurrently_and_preserves_order() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let active_srv = Arc::clone(&active);
        let peak_srv = Arc::clone(&peak);

        let server = tokio::spawn(async move {
            let mut tasks = Vec::new();
            for _ in 0..4 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let active = Arc::clone(&active_srv);
                let peak = Arc::clone(&peak_srv);
                tasks.push(tokio::spawn(async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    let mut buf = [0_u8; 4096];
                    let _ = socket.read(&mut buf).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                }));
            }
            for task in tasks {
                let _ = task.await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let (provider_id, _) = store
            .create_provider(
                "batch",
                &format!("http://{addr}/v1"),
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-batch-secret"),
            )
            .unwrap();
        store
            .add_models(
                &provider_id,
                vec![
                    AddModelInput {
                        id: "m-1".into(),
                        ..AddModelInput::default()
                    },
                    AddModelInput {
                        id: "m-2".into(),
                        ..AddModelInput::default()
                    },
                    AddModelInput {
                        id: "m-3".into(),
                        ..AddModelInput::default()
                    },
                    AddModelInput {
                        id: "m-4".into(),
                        ..AddModelInput::default()
                    },
                ],
            )
            .unwrap();

        let results = store
            .test_all_models(&provider_id, None, None)
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(
            results.iter().map(|r| r.model.as_str()).collect::<Vec<_>>(),
            vec!["m-1", "m-2", "m-3", "m-4"],
            "test_all_models must preserve configured model order"
        );
        assert!(
            results.iter().all(|r| r.ok),
            "all mock probes must succeed: {results:?}"
        );
        assert!(
            peak.load(Ordering::SeqCst) >= 2,
            "expected concurrent in-flight probes, peak was {}",
            peak.load(Ordering::SeqCst)
        );
    }

    async fn spawn_mock_models_server(
        expected: usize,
        peak: Arc<std::sync::atomic::AtomicUsize>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let server = tokio::spawn(async move {
            let mut tasks = Vec::with_capacity(expected);
            for _ in 0..expected {
                let (mut socket, _) = listener.accept().await.unwrap();
                let active = Arc::clone(&active);
                let peak = Arc::clone(&peak);
                tasks.push(tokio::spawn(async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    let mut buf = [0_u8; 4096];
                    let read = socket.read(&mut buf).await.unwrap();
                    let req = String::from_utf8_lossy(&buf[..read]).to_ascii_lowercase();
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let (status, body) = if req.contains("authorization: bearer sk-gpt") {
                        (
                            "200 OK",
                            r#"{"data":[{"id":"gpt-6.3-astra"},{"id":"gpt-6.2"}]}"#,
                        )
                    } else if req.contains("authorization: bearer sk-claude") {
                        ("200 OK", r#"{"data":[{"id":"claude-opus-5-5"}]}"#)
                    } else {
                        (
                            "401 Unauthorized",
                            r#"{"error":{"message":"invalid grok key"}}"#,
                        )
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                }));
            }
            for task in tasks {
                let _ = task.await;
            }
        });
        (addr, server)
    }

    #[tokio::test]
    async fn fetch_models_for_keys_queries_all_enabled_keys_concurrently_and_handles_partial_failure()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let peak = Arc::new(AtomicUsize::new(0));
        let (addr, server) = spawn_mock_models_server(3, Arc::clone(&peak)).await;

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let (provider_id, _) = store
            .create_provider(
                "multi-group",
                &format!("http://{addr}/v1"),
                ProtocolKind::OpenAiChat,
                Some("GPT"),
                Some("sk-gpt"),
            )
            .unwrap();
        let saved_key_id = store.reveal_keys(&provider_id).unwrap()[0].id.clone();

        let results = store
            .fetch_models_for_keys(
                Some(&provider_id),
                &format!("http://{addr}/v1"),
                ProtocolKind::OpenAiChat,
                vec![
                    FetchKeyTarget {
                        slot_id: "k-1".into(),
                        key_id: Some(saved_key_id),
                        label: "GPT".into(),
                        secret: None,
                    },
                    FetchKeyTarget {
                        slot_id: "k-2".into(),
                        key_id: None,
                        label: "Grok".into(),
                        secret: Some("sk-bad".into()),
                    },
                    FetchKeyTarget {
                        slot_id: "k-3".into(),
                        key_id: None,
                        label: "Claude".into(),
                        secret: Some("sk-claude".into()),
                    },
                ],
            )
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(results.len(), 3);
        assert_eq!(
            results[0]
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["gpt-6.2", "gpt-6.3-astra"]
        );
        assert_eq!(results[1].models, Vec::new());
        assert!(
            results[1]
                .error
                .as_deref()
                .is_some_and(|err| err.contains("401") || err.contains("invalid grok key")),
            "expected error on failing key, got: {:?}",
            results[1].error
        );
        assert_eq!(
            results[2]
                .models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["claude-opus-5-5"]
        );
        assert!(peak.load(Ordering::SeqCst) >= 2);
    }
}
