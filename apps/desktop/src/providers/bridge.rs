//! Native `Providers` class and `JsObject` views exposed to TSX via `cursor-byok/native`.

use std::{collections::HashMap, sync::Arc};

use nsh_core::prelude::*;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{Error, Result, calls::CallStore};

use super::{
    CustomProviderSnapshot, FetchedModel, LocalMagpieStatusSnapshot, ModelUpdate,
    ProviderImageModelSnapshot, ProviderKeySnapshot, ProviderKind, ProviderModelSnapshot,
    ProviderStore, ProvidersSnapshotData, RevealedKeySnapshot, Toggle,
    adapters::{CallIdPolicy, ProtocolKind},
    snapshots::{AddModelDraft, FetchKeyTarget, KeyModelsResult, SyncKeyDraft},
};

/// Redacted API key summary mirrored to TSX.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct ProviderKeyView {
    pub id: String,
    pub label: String,
    pub masked_secret: String,
    pub enabled: bool,
    pub models: Option<Vec<String>>,
}

impl From<ProviderKeySnapshot> for ProviderKeyView {
    fn from(value: ProviderKeySnapshot) -> Self {
        Self {
            id: value.id,
            label: value.label,
            masked_secret: value.masked_secret,
            enabled: value.enabled,
            models: value.models,
        }
    }
}

/// Decrypted API key returned to the channel edit form on demand.
#[derive(Clone, PartialEq, Eq, JsObject)]
pub struct RevealedKeyView {
    pub id: String,
    pub label: String,
    pub secret: String,
    pub enabled: bool,
    pub models: Option<Vec<String>>,
}

impl std::fmt::Debug for RevealedKeyView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevealedKeyView")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("secret", &"[REDACTED]")
            .field("enabled", &self.enabled)
            .field("model_count", &self.models.as_ref().map(Vec::len))
            .finish()
    }
}

impl From<RevealedKeySnapshot> for RevealedKeyView {
    fn from(value: RevealedKeySnapshot) -> Self {
        Self {
            id: value.id,
            label: value.label,
            secret: value.secret,
            enabled: value.enabled,
            models: value.models,
        }
    }
}

/// What one million tokens of a model cost, in US dollars.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct ModelPriceView {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub cache_write_1h: Option<f64>,
    pub tiers: Vec<ModelPriceTierView>,
}

/// The prices that start above a number of input tokens.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct ModelPriceTierView {
    pub above: u64,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// One request header configured for a model.
#[derive(Clone, PartialEq, Eq, JsObject)]
pub struct ModelHeaderView {
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for ModelHeaderView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelHeaderView")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

impl From<super::ModelPrice> for ModelPriceView {
    fn from(value: super::ModelPrice) -> Self {
        Self {
            input: value.input,
            output: value.output,
            cache_read: value.cache_read,
            cache_write: value.cache_write,
            cache_write_1h: value.cache_write_1h,
            tiers: value.tiers.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<super::ModelPriceTier> for ModelPriceTierView {
    fn from(value: super::ModelPriceTier) -> Self {
        Self {
            above: value.above,
            input: value.input,
            output: value.output,
            cache_read: value.cache_read,
            cache_write: value.cache_write,
        }
    }
}

impl From<super::ModelHeader> for ModelHeaderView {
    fn from(value: super::ModelHeader) -> Self {
        Self {
            name: value.name,
            value: value.value,
        }
    }
}

/// Custom model entry mirrored to TSX.
#[derive(Debug, Clone, PartialEq, JsObject)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the stored model capability and preset flags directly"
)]
pub struct ProviderModelView {
    pub id: String,
    pub display_name: String,
    pub protocol: Option<ProtocolKind>,
    pub images: bool,
    pub max_output_tokens: Option<u32>,
    pub context_window: Option<u32>,
    pub price: Option<ModelPriceView>,
    pub efforts: Option<Vec<String>>,
    pub default_context: Option<String>,
    pub default_effort: Option<String>,
    pub fast: bool,
    pub default_fast: bool,
    pub call_id_policy: CallIdPolicy,
    pub system_prompt: Option<String>,
    pub headers: Vec<ModelHeaderView>,
    pub extra_params: Option<String>,
    pub enabled: bool,
}

impl From<ProviderModelSnapshot> for ProviderModelView {
    fn from(value: ProviderModelSnapshot) -> Self {
        Self {
            id: value.id,
            display_name: value.display_name,
            protocol: value.protocol,
            images: value.images,
            max_output_tokens: value
                .max_output_tokens
                .and_then(|tokens| u32::try_from(tokens).ok()),
            context_window: value
                .context_window
                .and_then(|tokens| u32::try_from(tokens).ok()),
            price: value.price.map(Into::into),
            efforts: value.efforts,
            default_context: value.default_context,
            default_effort: value.default_effort,
            fast: value.fast,
            default_fast: value.default_fast,
            call_id_policy: value.call_id_policy,
            system_prompt: value.system_prompt,
            headers: value.headers.into_iter().map(Into::into).collect(),
            extra_params: value
                .extra_params
                .and_then(|params| serde_json::to_string(&params).ok()),
            enabled: value.enabled,
        }
    }
}

/// Image-generation model entry mirrored to TSX for `LocalMagpie`.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct ProviderImageModelView {
    pub id: String,
    pub display_name: String,
}

impl From<ProviderImageModelSnapshot> for ProviderImageModelView {
    fn from(value: ProviderImageModelSnapshot) -> Self {
        Self {
            id: value.id,
            display_name: value.display_name,
        }
    }
}

/// Live sync state for the special `LocalMagpie` provider.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct LocalMagpieStatusView {
    pub config_dir: String,
    pub cache_dir: String,
    pub gateway_url: String,
    pub synced_at_ms: Option<i64>,
    pub error: Option<String>,
    pub image_models: Vec<ProviderImageModelView>,
}

impl From<LocalMagpieStatusSnapshot> for LocalMagpieStatusView {
    fn from(value: LocalMagpieStatusSnapshot) -> Self {
        Self {
            config_dir: value.config_dir,
            cache_dir: value.cache_dir,
            gateway_url: value.gateway_url,
            synced_at_ms: value.synced_at_ms,
            error: value.error,
            image_models: value.image_models.into_iter().map(Into::into).collect(),
        }
    }
}

/// Custom provider summary mirrored to TSX.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct CustomProviderView {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub host: String,
    pub protocol: ProtocolKind,
    pub enabled: bool,
    pub keys: Vec<ProviderKeyView>,
    pub models: Vec<ProviderModelView>,
    pub local_magpie: Option<LocalMagpieStatusView>,
}

impl From<CustomProviderSnapshot> for CustomProviderView {
    fn from(value: CustomProviderSnapshot) -> Self {
        Self {
            id: value.id,
            name: value.name,
            kind: value.kind,
            base_url: value.base_url,
            host: value.host,
            protocol: value.protocol,
            enabled: value.enabled,
            keys: value.keys.into_iter().map(Into::into).collect(),
            models: value.models.into_iter().map(Into::into).collect(),
            local_magpie: value.local_magpie.map(Into::into),
        }
    }
}

/// Full redacted list of custom providers.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct ProvidersSnapshot {
    pub providers: Vec<CustomProviderView>,
}

impl From<ProvidersSnapshotData> for ProvidersSnapshot {
    fn from(value: ProvidersSnapshotData) -> Self {
        Self {
            providers: value.providers.into_iter().map(Into::into).collect(),
        }
    }
}

/// Result returned when creating a custom provider.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct ProviderCreateResult {
    pub provider_id: String,
    pub snapshot: ProvidersSnapshot,
}

/// One model discovered from `/models`, with the capabilities the response
/// advertised so the add form can pre-fill the model rather than default it.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct FetchedModelView {
    pub id: String,
    pub display_name: String,
    pub context_window: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub images: bool,
    pub efforts: Option<Vec<String>>,
    pub fast: bool,
    pub price: Option<ModelPriceView>,
    pub protocol: Option<ProtocolKind>,
}

impl From<FetchedModel> for FetchedModelView {
    fn from(value: FetchedModel) -> Self {
        Self {
            id: value.id,
            display_name: value.display_name,
            context_window: value
                .context_window
                .and_then(|tokens| u32::try_from(tokens).ok()),
            max_output_tokens: value
                .max_output_tokens
                .and_then(|tokens| u32::try_from(tokens).ok()),
            images: value.images,
            efforts: value.efforts,
            fast: value.fast,
            price: value.price.map(Into::into),
            protocol: value.protocol,
        }
    }
}

/// Per-key `/models` discovery result mirrored to TSX.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct KeyModelsView {
    pub slot_id: String,
    pub key_id: Option<String>,
    pub label: String,
    pub models: Vec<FetchedModelView>,
    pub error: Option<String>,
}

impl From<KeyModelsResult> for KeyModelsView {
    fn from(value: KeyModelsResult) -> Self {
        Self {
            slot_id: value.slot_id,
            key_id: value.key_id,
            label: value.label,
            models: value.models.into_iter().map(Into::into).collect(),
            error: value.error,
        }
    }
}

/// One protocol probe from Detect APIs.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct DetectionView {
    pub protocol: ProtocolKind,
    pub ok: bool,
    pub status: Option<u32>,
    pub error: String,
    pub ms: u32,
    pub base: String,
    pub model: String,
    pub call_id: Option<String>,
}

impl From<super::detect::Detection> for DetectionView {
    fn from(value: super::detect::Detection) -> Self {
        Self {
            protocol: value.protocol,
            ok: value.ok,
            status: value.status,
            error: value.error,
            ms: value.ms,
            base: value.base,
            model: value.model,
            call_id: value.call_id,
        }
    }
}

/// Per-model protocol probes from "each picked model".
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct ModelDetectionView {
    pub model: String,
    pub results: Vec<DetectionView>,
}

impl From<super::detect::ModelDetection> for ModelDetectionView {
    fn from(value: super::detect::ModelDetection) -> Self {
        Self {
            model: value.model,
            results: value.results.into_iter().map(Into::into).collect(),
        }
    }
}

/// Combined per-model grid and the summary Detect APIs would show.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct DetectModelsView {
    pub models: Vec<ModelDetectionView>,
    pub results: Vec<DetectionView>,
}

type ActiveTests = Arc<Mutex<HashMap<String, Vec<Arc<CancellationToken>>>>>;

struct ActiveTestGuard {
    active_tests: ActiveTests,
    key: String,
    token: Arc<CancellationToken>,
}

impl Drop for ActiveTestGuard {
    fn drop(&mut self) {
        let mut guard = self.active_tests.lock();
        if let Some(tokens) = guard.get_mut(&self.key) {
            tokens.retain(|existing| !Arc::ptr_eq(existing, &self.token));
            if tokens.is_empty() {
                guard.remove(&self.key);
            }
        }
    }
}

fn register_active_test(
    active_tests: &ActiveTests,
    key: String,
) -> (Arc<CancellationToken>, ActiveTestGuard) {
    let token = Arc::new(CancellationToken::new());
    active_tests
        .lock()
        .entry(key.clone())
        .or_default()
        .push(Arc::clone(&token));
    let guard = ActiveTestGuard {
        active_tests: Arc::clone(active_tests),
        key,
        token: Arc::clone(&token),
    };
    (token, guard)
}

fn cancel_active_tests(active_tests: &ActiveTests, model_id: Option<&str>) {
    let target = model_id.map(str::trim).filter(|id| !id.is_empty());
    let tokens: Vec<Arc<CancellationToken>> = {
        let mut guard = active_tests.lock();
        match target {
            Some(key) => guard.remove(key).unwrap_or_default(),
            None => guard.drain().flat_map(|(_, tokens)| tokens).collect(),
        }
    };
    for token in tokens {
        token.cancel();
    }
}

async fn run_cancellable_test(
    store: &ProviderStore,
    calls: Option<&CallStore>,
    active_tests: &ActiveTests,
    provider_id: &str,
    model_id: &str,
) -> Result<DetectionView> {
    let key = super::store::custom_model_id(provider_id, model_id);
    let (token, _guard) = register_active_test(active_tests, key);
    let detection = store
        .test_model(provider_id, model_id, calls, Some(&token))
        .await?;
    Ok(detection.into())
}

/// Standalone custom model providers store and `/models` fetcher.
#[class]
pub struct Providers {
    store: ProviderStore,
    calls: CallStore,
    active_tests: ActiveTests,
}

impl std::fmt::Debug for Providers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Providers")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

async fn run_store<T, F>(store: ProviderStore, op: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&ProviderStore) -> Result<T> + Send + 'static,
{
    blocking(move || op(&store))
        .await
        .map_err(|error| Error::Runtime(format!("custom provider task failed: {error}")))?
}

#[class]
impl Providers {
    /// Opens the shared process-wide custom providers store.
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            store: super::shared_store()?,
            calls: crate::shared_call_store(),
            active_tests: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Reads the current redacted list of custom providers.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "the #[class] binding is async-only; a sync member would change the generated TSX type"
    )]
    pub async fn snapshot(this: Instance<Self>) -> ProvidersSnapshot {
        this.with(|providers| providers.store.snapshot().into())
    }

    /// Creates a new custom provider and an optional initial API key.
    pub async fn create_provider(
        this: Instance<Self>,
        name: String,
        base_url: String,
        protocol: ProtocolKind,
        initial_key_label: Option<String>,
        initial_key_secret: Option<String>,
    ) -> Result<ProviderCreateResult, Error> {
        let store = this.with(|providers| providers.store.clone());
        let (provider_id, snapshot) = run_store(store, move |store| {
            store.create_provider(
                &name,
                &base_url,
                protocol,
                initial_key_label.as_deref(),
                initial_key_secret.as_deref(),
            )
        })
        .await?;
        Ok(ProviderCreateResult {
            provider_id,
            snapshot: snapshot.into(),
        })
    }

    /// Updates Local Magpie's display name or optional Magpie directory overrides.
    pub async fn update_local_magpie(
        this: Instance<Self>,
        provider_id: String,
        name: String,
        config_dir: Option<String>,
        cache_dir: Option<String>,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        store
            .update_local_magpie(
                &provider_id,
                &name,
                config_dir.as_deref(),
                cache_dir.as_deref(),
            )
            .await
            .map(Into::into)
    }

    /// Triggers an immediate rescan of Local Magpie's files (with gateway fallback).
    pub async fn sync_local_magpie(this: Instance<Self>) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        store.sync_local_magpie().await.map(Into::into)
    }

    /// Updates a custom provider's name, base URL, and default protocol.
    pub async fn update_provider(
        this: Instance<Self>,
        provider_id: String,
        name: String,
        base_url: String,
        protocol: ProtocolKind,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.update_provider(&provider_id, &name, &base_url, protocol)
        })
        .await
        .map(Into::into)
    }

    /// Enables or disables a custom provider.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the native boundary takes the switch's boolean directly"
    )]
    pub async fn set_provider_enabled(
        this: Instance<Self>,
        provider_id: String,
        enabled: bool,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        store
            .set_provider_enabled(&provider_id, Toggle::from(enabled))
            .await
            .map(Into::into)
    }

    /// Permanently removes a custom provider and all of its keys and models.
    pub async fn delete_provider(
        this: Instance<Self>,
        provider_id: String,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| store.delete_provider(&provider_id))
            .await
            .map(Into::into)
    }

    /// Adds a new API key to a custom provider.
    pub async fn add_key(
        this: Instance<Self>,
        provider_id: String,
        label: String,
        secret: String,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.add_key(&provider_id, &label, &secret)
        })
        .await
        .map(Into::into)
    }

    /// Updates an API key's label and optionally rotates its secret.
    pub async fn update_key(
        this: Instance<Self>,
        provider_id: String,
        key_id: String,
        label: String,
        secret: Option<String>,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.update_key(&provider_id, &key_id, &label, secret.as_deref())
        })
        .await
        .map(Into::into)
    }

    /// Enables or disables a single API key in round-robin rotation.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the native boundary takes the switch's boolean directly"
    )]
    pub async fn set_key_enabled(
        this: Instance<Self>,
        provider_id: String,
        key_id: String,
        enabled: bool,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.set_key_enabled(&provider_id, &key_id, Toggle::from(enabled))
        })
        .await
        .map(Into::into)
    }

    /// Removes an API key from a custom provider.
    pub async fn remove_key(
        this: Instance<Self>,
        provider_id: String,
        key_id: String,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| store.remove_key(&provider_id, &key_id))
            .await
            .map(Into::into)
    }

    /// Atomically syncs a custom provider's API key list (create, update, toggle,
    /// and remove) in a single write.
    pub async fn sync_keys(
        this: Instance<Self>,
        provider_id: String,
        keys_json: String,
    ) -> Result<ProvidersSnapshot, Error> {
        let keys: Vec<SyncKeyDraft> = serde_json::from_str(&keys_json)?;
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| store.sync_keys(&provider_id, keys))
            .await
            .map(Into::into)
    }

    /// Returns all decrypted API keys for a provider's edit form.
    pub async fn reveal_keys(
        this: Instance<Self>,
        provider_id: String,
    ) -> Result<Vec<RevealedKeyView>, Error> {
        let store = this.with(|providers| providers.store.clone());
        let keys = run_store(store, move |store| store.reveal_keys(&provider_id)).await?;
        Ok(keys.into_iter().map(Into::into).collect())
    }

    /// Adds one or more models (JSON array of model drafts, optionally with `extraParams`)
    /// to a custom provider.
    pub async fn add_models(
        this: Instance<Self>,
        provider_id: String,
        models_json: String,
    ) -> Result<ProvidersSnapshot, Error> {
        let models: Vec<AddModelDraft> = serde_json::from_str(&models_json)?;
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.add_model_drafts(&provider_id, models)
        })
        .await
        .map(Into::into)
    }

    /// Applies the editor's model drafts in one atomic write.
    pub async fn update_models(
        this: Instance<Self>,
        provider_id: String,
        updates_json: String,
    ) -> Result<ProvidersSnapshot, Error> {
        let updates: Vec<ModelUpdate> = serde_json::from_str(&updates_json)?;
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.update_models(&provider_id, updates)
        })
        .await
        .map(Into::into)
    }

    /// Asks one configured model on its own protocol, as its menu's test does.
    pub async fn test_model(
        this: Instance<Self>,
        provider_id: String,
        model_id: String,
    ) -> Result<DetectionView, Error> {
        let (store, calls, active_tests) = this.with(|providers| {
            (
                providers.store.clone(),
                providers.calls.clone(),
                Arc::clone(&providers.active_tests),
            )
        });
        run_cancellable_test(&store, Some(&calls), &active_tests, &provider_id, &model_id).await
    }

    /// Cancels an in-flight model test for `model_id` (`custom:<provider>/<model>`),
    /// or all active model tests when `model_id` is omitted or blank.
    #[expect(
        clippy::unused_async,
        reason = "the #[class] binding is async-only; a sync member would change the generated TSX type"
    )]
    pub async fn cancel_test(this: Instance<Self>, model_id: Option<String>) {
        let active_tests = this.with(|providers| Arc::clone(&providers.active_tests));
        cancel_active_tests(&active_tests, model_id.as_deref());
    }

    /// Tests all (or the JSON-listed subset of) models on a provider concurrently
    /// (up to 6 probes in flight at once), preserving order.
    pub async fn test_all_models(
        this: Instance<Self>,
        provider_id: String,
        model_ids_json: Option<String>,
    ) -> Result<Vec<DetectionView>, Error> {
        let model_ids: Option<Vec<String>> = match model_ids_json {
            Some(raw) if !raw.trim().is_empty() => Some(serde_json::from_str(&raw)?),
            _ => None,
        };
        let (store, calls) =
            this.with(|providers| (providers.store.clone(), providers.calls.clone()));
        let detections = store
            .test_all_models(&provider_id, model_ids.as_deref(), Some(&calls))
            .await?;
        Ok(detections.into_iter().map(Into::into).collect())
    }

    /// Enables or disables a model in a custom provider.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the native boundary takes the switch's boolean directly"
    )]
    pub async fn set_model_enabled(
        this: Instance<Self>,
        provider_id: String,
        model_id: String,
        enabled: bool,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.set_model_enabled(&provider_id, &model_id, Toggle::from(enabled))
        })
        .await
        .map(Into::into)
    }

    /// Switches every listed model on or off in one atomic write, as a
    /// group heading's toggle does.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the native boundary takes the switch's boolean directly"
    )]
    pub async fn set_models_enabled(
        this: Instance<Self>,
        provider_id: String,
        model_ids_json: String,
        enabled: bool,
    ) -> Result<ProvidersSnapshot, Error> {
        let model_ids: Vec<String> = serde_json::from_str(&model_ids_json)?;
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.set_models_enabled(&provider_id, &model_ids, Toggle::from(enabled))
        })
        .await
        .map(Into::into)
    }

    /// Removes a model from a custom provider.
    pub async fn remove_model(
        this: Instance<Self>,
        provider_id: String,
        model_id: String,
    ) -> Result<ProvidersSnapshot, Error> {
        let store = this.with(|providers| providers.store.clone());
        run_store(store, move |store| {
            store.remove_model(&provider_id, &model_id)
        })
        .await
        .map(Into::into)
    }

    /// Fetches `/models` concurrently for every enabled API key in the JSON
    /// target list, preserving order and returning per-key results.
    pub async fn fetch_models_for_keys(
        this: Instance<Self>,
        provider_id: Option<String>,
        base_url: String,
        protocol: ProtocolKind,
        targets_json: String,
    ) -> Result<Vec<KeyModelsView>, Error> {
        let targets: Vec<FetchKeyTarget> = serde_json::from_str(&targets_json)?;
        let store = this.with(|providers| providers.store.clone());
        let fetched = store
            .fetch_models_for_keys(provider_id.as_deref(), &base_url, protocol, targets)
            .await?;
        Ok(fetched.into_iter().map(Into::into).collect())
    }

    /// Asks one model that the add form has not saved yet.
    pub async fn test_preview_model(
        this: Instance<Self>,
        base_url: String,
        api_key: String,
        protocol: ProtocolKind,
        model: String,
    ) -> Result<DetectionView, Error> {
        let store = this.with(|providers| providers.store.clone());
        Ok(store
            .test_preview_model(&base_url, &api_key, protocol, &model)
            .await?
            .into())
    }

    /// Sends the smallest request to each protocol at the typed Base URL.
    pub async fn detect_protocols(
        this: Instance<Self>,
        base_url: String,
        api_key: String,
        model: String,
        picked_json: String,
    ) -> Result<Vec<DetectionView>, Error> {
        let picked: Vec<String> = if picked_json.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(&picked_json)?
        };
        let store = this.with(|providers| providers.store.clone());
        let detections = store
            .detect_protocols(&base_url, &api_key, &model, &picked)
            .await?;
        Ok(detections.into_iter().map(Into::into).collect())
    }

    /// Asks each typed model on every protocol, a few at a time.
    pub async fn detect_models(
        this: Instance<Self>,
        base_url: String,
        api_key: String,
        models_json: String,
    ) -> Result<DetectModelsView, Error> {
        let models: Vec<String> = if models_json.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(&models_json)?
        };
        let store = this.with(|providers| providers.store.clone());
        let (per_model, results) = store.detect_models(&base_url, &api_key, &models).await?;
        Ok(DetectModelsView {
            models: per_model.into_iter().map(Into::into).collect(),
            results: results.into_iter().map(Into::into).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use nsh_core::element::{Class, MemberKind};
    use tokio::{io::AsyncReadExt, net::TcpListener, sync::oneshot};

    use super::*;
    use crate::providers::AddModelInput;

    #[test]
    fn model_header_view_debug_redacts_value() {
        let secret = "Bearer super-secret-header-token";
        let view = ModelHeaderView {
            name: "authorization".into(),
            value: secret.into(),
        };
        let rendered = format!("{view:?}");
        assert!(
            rendered.contains("authorization"),
            "debug output={rendered}"
        );
        assert!(rendered.contains("[REDACTED]"), "debug output={rendered}");
        assert!(
            !rendered.contains(secret),
            "debug output must redact header value: {rendered}"
        );
    }

    #[test]
    fn providers_class_exposes_cancel_test_instance_method() {
        let member = <Providers as Class>::DEF
            .members
            .iter()
            .find(|member| member.name == "cancelTest")
            .expect("cancelTest must be exposed on Providers");
        assert_eq!(
            member.kind,
            MemberKind::Method,
            "cancelTest must be an instance method"
        );
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end cancellation test verifies targeted cancel, cancel-all, and cleanup"
    )]
    async fn test_model_cancels_by_model_id_and_cancels_all_and_cleans_up() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (connected_tx, connected_rx) = oneshot::channel();
        let (closed_tx, closed_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            let _ = connected_tx.send(());
            // Hold the connection open until the cancelled client drops it.
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let _ = closed_tx.send(n);
        });

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let (provider_id, _) = store
            .create_provider(
                "slow",
                &format!("http://{addr}/v1"),
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-slow-secret"),
            )
            .unwrap();
        store
            .add_models(
                &provider_id,
                vec![
                    AddModelInput {
                        id: "m-one".into(),
                        ..AddModelInput::default()
                    },
                    AddModelInput {
                        id: "m-two".into(),
                        ..AddModelInput::default()
                    },
                ],
            )
            .unwrap();

        let calls = CallStore::at(dir.path().join("calls.db"));
        let active_tests: ActiveTests = Arc::new(Mutex::new(HashMap::new()));
        let full_id = super::super::store::custom_model_id(&provider_id, "m-one");

        let store_task = store.clone();
        let calls_task = calls.clone();
        let active_task = Arc::clone(&active_tests);
        let pid_task = provider_id.clone();
        let test_handle = tokio::spawn(async move {
            run_cancellable_test(
                &store_task,
                Some(&calls_task),
                &active_task,
                &pid_task,
                "m-one",
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(2), connected_rx)
            .await
            .expect("probe must reach mock server")
            .unwrap();
        cancel_active_tests(&active_tests, Some(&format!("  {full_id}  ")));

        let err = tokio::time::timeout(Duration::from_secs(2), test_handle)
            .await
            .expect("cancelled probe must finish promptly")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(err, Error::Cancelled),
            "expected Error::Cancelled, got {err:?}"
        );
        assert!(
            err.to_string().to_ascii_lowercase().contains("cancelled"),
            "cancelled error message must mention cancelled: {err}"
        );
        assert!(
            active_tests.lock().is_empty(),
            "active_tests map must be empty after cancellation"
        );
        let cancelled_calls = calls.llm_calls(10).await.unwrap();
        assert_eq!(cancelled_calls.len(), 1);
        assert!(cancelled_calls[0].call_id.starts_with("model-test-"));
        assert_eq!(cancelled_calls[0].run_id, "model-test");
        assert_eq!(
            cancelled_calls[0].status,
            crate::calls::CallStatus::Cancelled
        );
        let eof = tokio::time::timeout(Duration::from_secs(2), closed_rx)
            .await
            .expect("dropping probe must close upstream TCP connection")
            .unwrap();
        assert_eq!(eof, 0, "server should observe EOF on cancelled probe");
        server.await.unwrap();

        // Cancelling with None cancels every active test across models.
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        store
            .update_provider(
                &provider_id,
                "slow",
                &format!("http://{addr2}/v1"),
                ProtocolKind::OpenAiChat,
            )
            .unwrap();
        let (tx1, rx1) = oneshot::channel();
        let (tx2, rx2) = oneshot::channel();
        let server2 = tokio::spawn(async move {
            let (mut s1, _) = listener2.accept().await.unwrap();
            let (mut s2, _) = listener2.accept().await.unwrap();
            let mut b1 = [0_u8; 4096];
            let mut b2 = [0_u8; 4096];
            let _ = s1.read(&mut b1).await;
            let _ = tx1.send(());
            let _ = s2.read(&mut b2).await;
            let _ = tx2.send(());
            let _ = s1.read(&mut b1).await;
            let _ = s2.read(&mut b2).await;
        });

        let h1 = tokio::spawn({
            let store = store.clone();
            let active = Arc::clone(&active_tests);
            let pid = provider_id.clone();
            async move { run_cancellable_test(&store, None, &active, &pid, "m-one").await }
        });
        let h2 = tokio::spawn({
            let store = store.clone();
            let active = Arc::clone(&active_tests);
            let pid = provider_id.clone();
            async move { run_cancellable_test(&store, None, &active, &pid, "m-two").await }
        });
        tokio::time::timeout(Duration::from_secs(2), rx1)
            .await
            .expect("first probe must connect")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), rx2)
            .await
            .expect("second probe must connect")
            .unwrap();

        cancel_active_tests(&active_tests, None);
        assert!(matches!(h1.await.unwrap(), Err(Error::Cancelled)));
        assert!(matches!(h2.await.unwrap(), Err(Error::Cancelled)));
        assert!(
            active_tests.lock().is_empty(),
            "active_tests map must be empty after cancel-all"
        );
        server2.await.unwrap();
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "verifies both completed and HTTP-error test call persistence end to end"
    )]
    async fn test_model_records_completed_and_failed_calls_in_call_store() {
        use tokio::io::AsyncWriteExt;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for idx in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0_u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                if idx == 0 {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                              data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
                        )
                        .await
                        .unwrap();
                } else {
                    let body = r#"{"error":{"message":"invalid key"}}"#;
                    let reply = format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let calls = CallStore::at(dir.path().join("calls.db"));
        calls
            .set_detailed_logging(crate::calls::PayloadStorage::Detailed)
            .await
            .unwrap();
        let (provider_id, _) = store
            .create_provider(
                "relay",
                &format!("http://{addr}/v1"),
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-secret-must-be-redacted"),
            )
            .unwrap();
        store
            .add_models(
                &provider_id,
                vec![AddModelInput {
                    id: "gpt-test".into(),
                    display_name: "GPT Test".into(),
                    ..AddModelInput::default()
                }],
            )
            .unwrap();
        let active_tests: ActiveTests = Arc::new(Mutex::new(HashMap::new()));

        let ok = run_cancellable_test(
            &store,
            Some(&calls),
            &active_tests,
            &provider_id,
            "gpt-test",
        )
        .await
        .unwrap();
        assert!(ok.ok, "{ok:?}");
        let ok_call_id = ok
            .call_id
            .clone()
            .expect("completed test must return call_id");
        assert!(ok_call_id.starts_with("model-test-"));

        let ok_call = calls
            .llm_call(&ok_call_id)
            .await
            .unwrap()
            .expect("completed test call must exist in CallStore");
        assert_eq!(ok_call.run_id, "model-test");
        assert_eq!(ok_call.status, crate::calls::CallStatus::Completed);
        assert_eq!(ok_call.http_status, Some(200));
        assert_eq!(ok_call.model_id, "gpt-test");
        assert_eq!(ok_call.display_name, "GPT Test");
        assert!(ok_call.ttft_ms.is_some());
        assert!(ok_call.duration_ms.is_some());
        let req = calls
            .llm_call_request(&ok_call_id)
            .await
            .unwrap()
            .expect("detailed mode saves request");
        let headers_text = req.headers.to_string();
        assert!(
            !headers_text.contains("sk-secret-must-be-redacted"),
            "authorization header must be redacted: {headers_text}"
        );
        assert_eq!(req.body["model"], "gpt-test");
        assert_ne!(calls.llm_call_chunks(&ok_call_id).await.unwrap().len(), 0);

        let failed = run_cancellable_test(
            &store,
            Some(&calls),
            &active_tests,
            &provider_id,
            "gpt-test",
        )
        .await
        .unwrap();
        assert!(!failed.ok, "{failed:?}");
        assert_eq!(failed.status, Some(401));
        let failed_call_id = failed
            .call_id
            .clone()
            .expect("failed test must return call_id");
        assert!(failed_call_id.starts_with("model-test-"));

        let failed_call = calls
            .llm_call(&failed_call_id)
            .await
            .unwrap()
            .expect("failed test call must exist in CallStore");
        assert_eq!(failed_call.status, crate::calls::CallStatus::Error);
        assert_eq!(failed_call.http_status, Some(401));
        assert_eq!(failed_call.error_kind.as_deref(), Some("provider"));
        assert!(
            failed_call
                .error_message
                .as_deref()
                .is_some_and(|msg| msg.contains("invalid key")),
            "error_message={:?}",
            failed_call.error_message
        );
        assert_ne!(
            calls.llm_call_chunks(&failed_call_id).await.unwrap().len(),
            0
        );

        server.await.unwrap();
    }

    #[tokio::test]
    async fn test_model_stream_refused_fallback_does_not_degrade_call_store_and_sanitizes_url() {
        use tokio::io::AsyncWriteExt;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0_u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                let (status, body) = if attempt == 0 {
                    (
                        "400 Bad Request",
                        r#"{"error":{"message":"streaming is not supported"}}"#,
                    )
                } else {
                    ("200 OK", r#"{"choices":[{"message":{"content":"ok"}}]}"#)
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let calls = CallStore::at(dir.path().join("calls.db"));
        calls
            .set_detailed_logging(crate::calls::PayloadStorage::Detailed)
            .await
            .unwrap();
        let (provider_id, _) = store
            .create_provider(
                "whole-only",
                &format!("http://{addr}/v1?key=leaked-query-secret"),
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-header-secret"),
            )
            .unwrap();
        store
            .add_models(
                &provider_id,
                vec![AddModelInput {
                    id: "whole-model".into(),
                    display_name: "Whole Model".into(),
                    ..AddModelInput::default()
                }],
            )
            .unwrap();
        let active_tests: ActiveTests = Arc::new(Mutex::new(HashMap::new()));

        let det = run_cancellable_test(
            &store,
            Some(&calls),
            &active_tests,
            &provider_id,
            "whole-model",
        )
        .await
        .unwrap();
        assert!(det.ok, "{det:?}");
        assert_eq!(det.status, Some(200));
        let call_id = det.call_id.expect("fallback test must return call_id");

        let snap = calls.snapshot(10).await;
        assert!(
            !snap.degraded,
            "stream_refused retry must not degrade CallStore"
        );
        let summary = calls.llm_call(&call_id).await.unwrap().unwrap();
        assert_eq!(summary.status, crate::calls::CallStatus::Completed);
        assert_eq!(summary.http_status, Some(200));
        assert!(
            !summary.request_url.contains("leaked-query-secret"),
            "query string must be stripped from persisted request_url: {}",
            summary.request_url
        );

        let req = calls.llm_call_request(&call_id).await.unwrap().unwrap();
        assert_eq!(
            req.body.get("stream"),
            None,
            "stored request must reflect the succeeding non-streamed retry"
        );
        let chunks = calls.llm_call_chunks(&call_id).await.unwrap();
        assert_ne!(chunks.len(), 0);
        let combined: String = chunks.iter().map(|c| c.data.as_str()).collect();
        assert!(
            !combined.contains("streaming is not supported"),
            "discarded 400 error body must not pollute stored chunks: {combined}"
        );
        assert!(combined.contains(r#""content":"ok""#), "{combined}");

        server.await.unwrap();
    }
}
