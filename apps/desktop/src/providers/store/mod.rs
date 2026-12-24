//! Persistence, validation, masking, and round-robin key selection for custom providers.

use std::{
    collections::HashMap,
    fmt, fs,
    path::{Path, PathBuf},
};

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    Error, Result,
    model::{CUSTOM_MODEL_ID_PREFIX, CatalogModel},
};

use super::adapters::{CallIdPolicy, ProtocolKind};

pub(crate) fn custom_model_id(provider_id: &str, upstream_model: &str) -> String {
    format!("{CUSTOM_MODEL_ID_PREFIX}{provider_id}/{upstream_model}")
}

struct CustomModelId<'a> {
    provider: &'a str,
    model: &'a str,
}

pub(super) fn parse_custom_model_id_parts(value: &str) -> Option<(&str, &str)> {
    let rest = value.strip_prefix(CUSTOM_MODEL_ID_PREFIX)?;
    let (provider, model) = rest.split_once('/')?;
    (!provider.is_empty() && !model.is_empty()).then_some((provider, model))
}

fn parse_custom_model_id(value: &str) -> Option<CustomModelId<'_>> {
    let (provider, model) = parse_custom_model_id_parts(value)?;
    Some(CustomModelId { provider, model })
}

pub(super) const LOCAL_MAGPIE_PROVIDER_ID: &str = "local-magpie";
pub(super) const LOCAL_MAGPIE_DEFAULT_NAME: &str = "Local Magpie";
pub(super) const LOCAL_MAGPIE_DEFAULT_URL: &str = "http://127.0.0.1:3425";

/// How a provider obtains its configuration and model catalog.
#[cfg(test)]
use super::snapshots::AddModelInput;
use super::snapshots::{
    AddModelDraft, CustomProviderSnapshot, KeyModelsPatch, ModelHeader, ModelPrice, ModelPriceTier,
    ModelUpdate, ProviderKeySnapshot, ProviderKind, ProviderModelSnapshot, ProvidersSnapshotData,
    RevealedKeySnapshot, SyncKeyDraft,
};

/// Optional directory overrides persisted for `LocalMagpie`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalMagpieConfig {
    pub config_dir: Option<String>,
    pub cache_dir: Option<String>,
}

const STORE_VERSION: u32 = 1;
const STORE_FILENAME: &str = "providers.json";
const MAX_STORED_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Disabled,
    Enabled,
}

impl From<bool> for Toggle {
    fn from(value: bool) -> Self {
        if value { Self::Enabled } else { Self::Disabled }
    }
}

impl Toggle {
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProvidersFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    providers: Vec<CustomProviderRecord>,
}

const fn default_version() -> u32 {
    STORE_VERSION
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProviderImportMode {
    Merge,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SecretPolicy {
    Include,
    Redact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExternalCachePolicy {
    Preserve,
    Invalidate,
}

impl ExternalCachePolicy {
    pub(crate) const fn should_invalidate(self) -> bool {
        matches!(self, Self::Invalidate)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProviderBackupSummary {
    pub custom_provider_count: usize,
    pub has_local_magpie: bool,
    pub model_count: usize,
    pub key_count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProviderImportStats {
    pub total_custom_providers: usize,
    pub added_providers: usize,
    pub updated_providers: usize,
    pub preserved_providers: usize,
    pub total_models: usize,
}

/// Raw pre-import providers state (in-memory records and on-disk bytes/existence)
/// used to restore the exact prior state if a later backup import step fails.
pub(crate) struct ProvidersRollbackSnapshot {
    file: ProvidersFile,
    disk_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CustomProviderRecord {
    id: String,
    name: String,
    #[serde(default)]
    kind: ProviderKind,
    base_url: String,
    #[serde(default)]
    protocol: ProtocolKind,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    magpie_config_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    magpie_cache_dir: Option<String>,
    #[serde(default)]
    keys: Vec<ProviderKeyRecord>,
    #[serde(default)]
    models: Vec<CustomModelRecord>,
    #[serde(default)]
    created_at_ms: i64,
    #[serde(default)]
    updated_at_ms: i64,
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderKeyRecord {
    id: String,
    #[serde(default)]
    label: String,
    secret: String,
    #[serde(default = "default_true")]
    enabled: bool,
    /// Upstream model IDs reported by this key's `/models` catalog.
    /// `None` means unrestricted / unknown so the key can serve any model on the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    models: Option<Vec<String>>,
}

impl fmt::Debug for ProviderKeyRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderKeyRecord")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("secret", &"[REDACTED]")
            .field("enabled", &self.enabled)
            .field("model_count", &self.models.as_ref().map(Vec::len))
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the stored model capability and preset flags directly"
)]
pub(crate) struct CustomModelRecord {
    id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    protocol: Option<ProtocolKind>,
    #[serde(default)]
    images: bool,
    #[serde(default)]
    max_output_tokens: Option<u64>,
    #[serde(default)]
    context_window: Option<u64>,
    #[serde(default)]
    price: Option<ModelPrice>,
    #[serde(default)]
    efforts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_effort: Option<String>,
    #[serde(default = "default_true")]
    fast: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    default_fast: bool,
    #[serde(default)]
    call_id_policy: CallIdPolicy,
    #[serde(default)]
    system_prompt: Option<String>,
    #[serde(default)]
    headers: Vec<ModelHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extra_params: Option<serde_json::Value>,
    #[serde(default = "default_true")]
    enabled: bool,
}

/// A validated model configuration, ready to be stored.
struct ModelFields {
    display_name: String,
    protocol: Option<ProtocolKind>,
    images: bool,
    max_output_tokens: Option<u64>,
    context_window: Option<u64>,
    price: Option<ModelPrice>,
    efforts: Option<Vec<String>>,
    default_context: Option<String>,
    default_effort: Option<String>,
    fast: bool,
    default_fast: bool,
    call_id_policy: CallIdPolicy,
    system_prompt: Option<String>,
    headers: Vec<ModelHeader>,
    extra_params: Option<serde_json::Value>,
}

impl ModelFields {
    fn apply(self, model: &mut CustomModelRecord) {
        model.display_name = self.display_name;
        model.protocol = self.protocol;
        model.images = self.images;
        model.max_output_tokens = self.max_output_tokens;
        model.context_window = self.context_window;
        model.price = self.price;
        model.efforts = self.efforts;
        model.default_context = self.default_context;
        model.default_effort = self.default_effort;
        model.fast = self.fast;
        model.default_fast = self.default_fast;
        model.call_id_policy = self.call_id_policy;
        model.system_prompt = self.system_prompt;
        model.headers = self.headers;
        model.extra_params = self.extra_params;
    }
}

fn clean_display_name(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[expect(
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    reason = "the model form's fields are exactly the stored record's: one parameter per column reads clearer than a parallel input struct only this function uses"
)]
fn validated_model_fields(
    model_id: &str,
    display_name: &str,
    protocol: Option<ProtocolKind>,
    images: bool,
    max_output_tokens: Option<u64>,
    context_window: Option<u64>,
    price: Option<ModelPrice>,
    efforts: Option<Vec<String>>,
    default_context: Option<String>,
    default_effort: Option<String>,
    fast: bool,
    default_fast: bool,
    call_id_policy: CallIdPolicy,
    system_prompt: Option<String>,
    headers: Vec<ModelHeader>,
    extra_params: Option<serde_json::Value>,
) -> Result<ModelFields> {
    Ok(ModelFields {
        display_name: clean_display_name(display_name),
        protocol,
        images,
        max_output_tokens: positive_tokens(max_output_tokens),
        context_window: positive_tokens(context_window),
        price: clean_price(price)?,
        efforts: clean_efforts(efforts)?,
        default_context: clean_default_context(default_context)?,
        default_effort: clean_default_effort(default_effort)?,
        fast,
        default_fast: clean_default_fast(model_id, Toggle::from(fast), Toggle::from(default_fast)),
        call_id_policy,
        system_prompt: clean_prompt(system_prompt),
        headers: clean_headers(headers)?,
        extra_params: clean_extra_params(extra_params)?,
    })
}

fn clean_default_fast(model_id: &str, fast: Toggle, default_fast: Toggle) -> bool {
    if !fast.is_enabled() && default_fast.is_enabled() {
        tracing::warn!(
            model_id,
            "model defaultFast preset is enabled while fast capability is disabled; falling back to false"
        );
        return false;
    }
    fast.is_enabled() && default_fast.is_enabled()
}

fn positive_tokens(value: Option<u64>) -> Option<u64> {
    value.filter(|tokens| *tokens > 0)
}

const CANONICAL_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

fn clean_efforts(efforts: Option<Vec<String>>) -> Result<Option<Vec<String>>> {
    let Some(efforts) = efforts else {
        return Ok(None);
    };
    let mut chosen = Vec::new();
    for effort in efforts {
        let effort = effort.trim().to_ascii_lowercase();
        if effort.is_empty() {
            continue;
        }
        if !CANONICAL_EFFORTS.contains(&effort.as_str()) {
            return Err(Error::Config(format!(
                "unknown reasoning effort '{effort}': expected one of {}",
                CANONICAL_EFFORTS.join(", ")
            )));
        }
        if !chosen.contains(&effort) {
            chosen.push(effort);
        }
    }
    if chosen.is_empty() {
        return Err(Error::Config(
            "a model's reasoning levels must not be empty".into(),
        ));
    }
    // The picker's order is canonical, not the order the editor sent.
    let ordered: Vec<String> = CANONICAL_EFFORTS
        .iter()
        .filter(|effort| chosen.iter().any(|item| item == **effort))
        .map(|effort| (*effort).to_owned())
        .collect();
    if ordered.len() == CANONICAL_EFFORTS.len() {
        Ok(None)
    } else {
        Ok(Some(ordered))
    }
}

fn clean_default_context(raw: Option<String>) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let max_tokens = u64::try_from(i32::MAX).expect("i32::MAX fits in u64");
    let Some(tokens) =
        crate::model::parse_token_count(trimmed).filter(|tokens| (1..=max_tokens).contains(tokens))
    else {
        return Err(Error::Config(format!(
            "invalid default context preset '{trimmed}': expected a preset like 200k or a positive token count"
        )));
    };
    if let Some(preset) = crate::backend::ContextPreset::ALL
        .into_iter()
        .find(|preset| preset.tokens() == tokens)
    {
        Ok(Some(preset.value().to_owned()))
    } else {
        Ok(Some(tokens.to_string()))
    }
}

fn clean_default_effort(raw: Option<String>) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let effort = raw.trim().to_ascii_lowercase();
    if effort.is_empty() || effort == "default" {
        return Ok(None);
    }
    if effort == "none" || effort == "off" {
        return Ok(Some("none".to_owned()));
    }
    if CANONICAL_EFFORTS.contains(&effort.as_str()) {
        return Ok(Some(effort));
    }
    Err(Error::Config(format!(
        "unknown default reasoning effort '{effort}': expected default, none, or one of {}",
        CANONICAL_EFFORTS.join(", ")
    )))
}

fn clean_prompt(prompt: Option<String>) -> Option<String> {
    prompt
        .map(|prompt| prompt.trim().to_owned())
        .filter(|prompt| !prompt.is_empty())
}

fn clean_headers(headers: Vec<ModelHeader>) -> Result<Vec<ModelHeader>> {
    let mut cleaned = Vec::new();
    for header in headers {
        let name = header.name.trim();
        if name.is_empty() {
            continue;
        }
        let value = header.value.trim();
        if value.is_empty() {
            return Err(Error::Config(format!("model header '{name}' has no value")));
        }
        let name = axum::http::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| Error::Config(format!("invalid model header name: {error}")))?
            .to_string();
        axum::http::header::HeaderValue::from_bytes(value.as_bytes()).map_err(|error| {
            Error::Config(format!("invalid value for model header '{name}': {error}"))
        })?;
        if cleaned
            .iter()
            .any(|existing: &ModelHeader| existing.name.eq_ignore_ascii_case(&name))
        {
            return Err(Error::Config(format!(
                "model header '{name}' is configured twice"
            )));
        }
        cleaned.push(ModelHeader {
            name,
            value: value.to_owned(),
        });
    }
    Ok(cleaned)
}

fn clean_price(price: Option<ModelPrice>) -> Result<Option<ModelPrice>> {
    let Some(price) = price else {
        return Ok(None);
    };
    for (label, value) in [
        ("input", price.input),
        ("output", price.output),
        ("cache read", price.cache_read),
        ("cache write", price.cache_write),
    ] {
        if !value.is_finite() || value < 0.0 {
            return Err(Error::Config(format!(
                "a model's {label} price must be a number at or above 0"
            )));
        }
    }
    if let Some(value) = price.cache_write_1h
        && (!value.is_finite() || value < 0.0)
    {
        return Err(Error::Config(
            "a model's 1-hour cache write price must be a number at or above 0".into(),
        ));
    }
    let mut tiers = Vec::new();
    for tier in price.tiers {
        if tier.above == 0 {
            return Err(Error::Config(
                "a long-context price tier must start above 0 tokens".into(),
            ));
        }
        for (label, value) in [
            ("input", tier.input),
            ("output", tier.output),
            ("cache read", tier.cache_read),
            ("cache write", tier.cache_write),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(Error::Config(format!(
                    "a long-context {label} price must be a number at or above 0"
                )));
            }
        }
        if tiers
            .iter()
            .any(|existing: &ModelPriceTier| existing.above == tier.above)
        {
            return Err(Error::Config(format!(
                "a long-context price tier starting above {} tokens is configured twice",
                tier.above
            )));
        }
        tiers.push(tier);
    }
    tiers.sort_by_key(|tier| tier.above);
    Ok(Some(ModelPrice {
        input: price.input,
        output: price.output,
        cache_read: price.cache_read,
        cache_write: price.cache_write,
        cache_write_1h: price.cache_write_1h,
        tiers,
    }))
}

fn clean_extra_params(extra: Option<serde_json::Value>) -> Result<Option<serde_json::Value>> {
    let Some(extra) = extra else {
        return Ok(None);
    };
    if extra.is_null() {
        return Ok(None);
    }
    let Some(map) = extra.as_object() else {
        return Err(Error::Config(
            "model extra params must be a JSON object".into(),
        ));
    };
    if map.is_empty() {
        return Ok(None);
    }
    for name in map.keys() {
        if matches!(
            name.as_str(),
            "model"
                | "stream"
                | "messages"
                | "input"
                | "tools"
                | "system"
                | "instructions"
                | "prompt_cache_key"
                | "stop"
                | "stop_sequences"
        ) {
            return Err(Error::Config(format!(
                "model extra params cannot replace '{name}'"
            )));
        }
    }
    Ok(Some(extra))
}

/// Resolved target for an upstream inference call.
pub(super) struct ResolvedCallTarget {
    pub base_url: String,
    pub protocol: ProtocolKind,
    pub upstream_model_id: String,
    pub call_id_policy: CallIdPolicy,
    pub max_output_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub price: Option<ModelPrice>,
    pub system_prompt: Option<String>,
    pub headers: Vec<ModelHeader>,
    pub extra_params: Option<serde_json::Value>,
    pub secret: String,
}

impl fmt::Debug for ResolvedCallTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedCallTarget")
            .field("base_url", &self.base_url)
            .field("protocol", &self.protocol)
            .field("upstream_model_id", &self.upstream_model_id)
            .field("call_id_policy", &self.call_id_policy)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("context_window", &self.context_window)
            .field("has_price", &self.price.is_some())
            .field(
                "system_prompt",
                &self.system_prompt.as_ref().map(|_| "[set]"),
            )
            .field("header_count", &self.headers.len())
            .field("has_extra_params", &self.extra_params.is_some())
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// Resolved credentials for one model test.
pub(super) struct ResolvedTestTarget {
    pub base_url: String,
    pub protocol: ProtocolKind,
    pub upstream_model_id: String,
    pub display_name: String,
    pub price: Option<ModelPrice>,
    pub secret: String,
}

impl fmt::Debug for ResolvedTestTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedTestTarget")
            .field("base_url", &self.base_url)
            .field("protocol", &self.protocol)
            .field("upstream_model_id", &self.upstream_model_id)
            .field("display_name", &self.display_name)
            .field("price", &self.price)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// Resolved credentials for fetching `/models`.
pub(super) struct ResolvedFetchTarget {
    pub base_url: String,
    pub protocol: ProtocolKind,
    pub secret: String,
}

impl fmt::Debug for ResolvedFetchTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedFetchTarget")
            .field("base_url", &self.base_url)
            .field("protocol", &self.protocol)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

/// Resolved provider endpoint and rotated API key for auxiliary calls (e.g. image generation).
pub(crate) struct ResolvedProviderEndpoint {
    pub provider_id: String,
    pub provider_name: String,
    pub base_url: String,
    pub secret: String,
}

impl fmt::Debug for ResolvedProviderEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedProviderEndpoint")
            .field("provider_id", &self.provider_id)
            .field("provider_name", &self.provider_name)
            .field("base_url", &self.base_url)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

pub(super) struct Store {
    path: PathBuf,
    external_cache_policy: ExternalCachePolicy,
    file: RwLock<ProvidersFile>,
    persist_lock: Mutex<()>,
    round_robin: Mutex<HashMap<String, usize>>,
}

impl Store {
    pub(super) fn managed() -> Result<Self> {
        let dir = crate::storage::data_dir()?;
        let mut store = Self::open(dir.join(STORE_FILENAME))?.with_local_magpie();
        store.external_cache_policy = ExternalCachePolicy::Invalidate;
        Ok(store)
    }

    pub(super) fn open(path: PathBuf) -> Result<Self> {
        let file = load_file(&path)?;
        Ok(Self {
            path,
            external_cache_policy: ExternalCachePolicy::Preserve,
            file: RwLock::new(file),
            persist_lock: Mutex::new(()),
            round_robin: Mutex::new(HashMap::new()),
        })
    }

    pub(super) const fn external_cache_policy(&self) -> ExternalCachePolicy {
        self.external_cache_policy
    }

    pub(super) fn snapshot(&self) -> ProvidersSnapshotData {
        let guard = self.file.read();
        ProvidersSnapshotData {
            providers: guard.providers.iter().map(snapshot_provider).collect(),
        }
    }

    pub(super) fn configured_models(&self) -> Vec<CatalogModel> {
        let guard = self.file.read();
        let mut models = Vec::new();
        for provider in &guard.providers {
            if provider.kind != ProviderKind::Custom
                || !provider.enabled
                || !provider.keys.iter().any(|key| key.enabled)
            {
                continue;
            }
            for model in &provider.models {
                if !model.enabled || model.protocol.unwrap_or(provider.protocol).is_decision() {
                    continue;
                }
                models.push(catalog_model(provider, model));
            }
        }
        models
    }

    pub(super) fn model(&self, id: &str) -> Option<CatalogModel> {
        self.find_enabled_model(id)
            .and_then(|(model, protocol)| (!protocol.is_decision()).then_some(model))
    }

    pub(super) fn auto_review_model(&self, id: &str) -> Option<(CatalogModel, ProtocolKind)> {
        self.find_enabled_model(id)
    }

    fn find_enabled_model(&self, id: &str) -> Option<(CatalogModel, ProtocolKind)> {
        let parsed = parse_custom_model_id(id)?;
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == parsed.provider && item.kind == ProviderKind::Custom)?;
        if !provider.enabled || !provider.keys.iter().any(|key| key.enabled) {
            return None;
        }
        let model = provider
            .models
            .iter()
            .find(|item| item.enabled && item.id == parsed.model)?;
        Some((
            catalog_model(provider, model),
            model.protocol.unwrap_or(provider.protocol),
        ))
    }

    pub(super) fn resolve_call(&self, custom_id: &str) -> Result<ResolvedCallTarget> {
        let parsed = parse_custom_model_id(custom_id)
            .ok_or_else(|| Error::Provider(format!("invalid custom model ID: {custom_id}")))?;
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == parsed.provider)
            .ok_or_else(|| {
                Error::NotFound(format!("custom provider '{}' not found", parsed.provider))
            })?;
        if provider.kind != ProviderKind::Custom {
            return Err(Error::NotFound(format!(
                "custom provider '{}' not found",
                parsed.provider
            )));
        }
        if !provider.enabled {
            return Err(Error::Config(format!(
                "custom provider '{}' is disabled",
                provider.name
            )));
        }
        let model = provider
            .models
            .iter()
            .find(|item| item.id == parsed.model)
            .ok_or_else(|| Error::NotFound(format!("custom model '{custom_id}' not found")))?;
        if !model.enabled {
            return Err(Error::Config(format!(
                "custom model '{}' is disabled",
                model.id
            )));
        }
        let key = self.pick_enabled_key_for_model(provider, &model.id)?;
        Ok(ResolvedCallTarget {
            base_url: provider.base_url.clone(),
            protocol: model.protocol.unwrap_or(provider.protocol),
            upstream_model_id: model.id.clone(),
            call_id_policy: model.call_id_policy,
            max_output_tokens: model.max_output_tokens,
            context_window: model.context_window,
            price: model.price.clone(),
            system_prompt: model.system_prompt.clone(),
            headers: model.headers.clone(),
            extra_params: model.extra_params.clone(),
            secret: key.secret.clone(),
        })
    }

    pub(super) fn provider_model_ids(&self, provider_id: &str) -> Result<Vec<String>> {
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == provider_id)
            .ok_or_else(|| Error::NotFound(format!("custom provider '{provider_id}' not found")))?;
        if provider.kind != ProviderKind::Custom {
            return Err(Error::NotFound(format!(
                "custom provider '{provider_id}' not found"
            )));
        }
        Ok(provider
            .models
            .iter()
            .map(|model| model.id.clone())
            .collect())
    }

    /// Returns all decrypted API keys for a custom provider so the channel edit
    /// form can inspect, toggle, and rotate them without keeping plaintext on disk.
    pub fn reveal_keys(&self, provider_id: &str) -> Result<Vec<RevealedKeySnapshot>> {
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == provider_id)
            .ok_or_else(|| Error::NotFound(format!("custom provider '{provider_id}' not found")))?;
        if provider.kind != ProviderKind::Custom {
            return Ok(Vec::new());
        }
        Ok(provider
            .keys
            .iter()
            .map(|key| RevealedKeySnapshot {
                id: key.id.clone(),
                label: key.label.clone(),
                secret: key.secret.clone(),
                enabled: key.enabled,
                models: key.models.clone(),
            })
            .collect())
    }

    /// Returns the provider endpoint and decrypted secret for one saved API key
    /// without mutating round-robin state.
    pub(super) fn resolve_fetch_for_key(
        &self,
        provider_id: &str,
        key_id: &str,
    ) -> Result<ResolvedFetchTarget> {
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == provider_id)
            .ok_or_else(|| Error::NotFound(format!("custom provider '{provider_id}' not found")))?;
        reject_read_only_provider(provider)?;
        let key = provider
            .keys
            .iter()
            .find(|key| key.id == key_id)
            .ok_or_else(|| Error::NotFound(format!("API key '{key_id}' not found")))?;
        Ok(ResolvedFetchTarget {
            base_url: provider.base_url.clone(),
            protocol: provider.protocol,
            secret: key.secret.clone(),
        })
    }

    /// The target a single-model test asks, whether or not the model or its
    /// provider is switched on: testing a disabled model is how it is checked
    /// before it is enabled. A provider with no enabled key still cannot ask.
    pub(super) fn resolve_test(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Result<ResolvedTestTarget> {
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == provider_id)
            .ok_or_else(|| Error::NotFound(format!("custom provider '{provider_id}' not found")))?;
        if provider.kind != ProviderKind::Custom {
            return Err(Error::NotFound(format!(
                "custom provider '{provider_id}' not found"
            )));
        }
        let model = provider
            .models
            .iter()
            .find(|item| item.id == model_id)
            .ok_or_else(|| {
                Error::NotFound(format!("custom model '{provider_id}/{model_id}' not found"))
            })?;
        let key = self.pick_enabled_key_for_model(provider, &model.id)?;
        Ok(ResolvedTestTarget {
            base_url: provider.base_url.clone(),
            protocol: model.protocol.unwrap_or(provider.protocol),
            upstream_model_id: model.id.clone(),
            display_name: model.display_name.clone(),
            price: model.price.clone(),
            secret: key.secret.clone(),
        })
    }

    /// What one model charges, when it has a price configured.
    pub(super) fn price(&self, model_hash: &str) -> Option<ModelPrice> {
        let parsed = parse_custom_model_id(model_hash)?;
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == parsed.provider && item.kind == ProviderKind::Custom)?;
        provider
            .models
            .iter()
            .find(|item| item.id == parsed.model)
            .and_then(|model| model.price.clone())
    }

    pub(super) fn resolve_fetch(&self, provider_id: &str) -> Result<ResolvedFetchTarget> {
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == provider_id)
            .ok_or_else(|| Error::NotFound(format!("custom provider '{provider_id}' not found")))?;
        reject_read_only_provider(provider)?;
        let key = self.pick_enabled_key(provider)?;
        Ok(ResolvedFetchTarget {
            base_url: provider.base_url.clone(),
            protocol: provider.protocol,
            secret: key.secret.clone(),
        })
    }

    pub(super) fn resolve_provider_endpoint(
        &self,
        provider_id: &str,
    ) -> Result<ResolvedProviderEndpoint> {
        let guard = self.file.read();
        let provider = guard
            .providers
            .iter()
            .find(|item| item.id == provider_id && item.kind == ProviderKind::Custom)
            .ok_or_else(|| Error::NotFound(format!("custom provider '{provider_id}' not found")))?;
        if !provider.enabled {
            return Err(Error::Config(format!(
                "custom provider '{}' is disabled",
                provider.name
            )));
        }
        let key = self.pick_enabled_key(provider)?;
        Ok(ResolvedProviderEndpoint {
            provider_id: provider.id.clone(),
            provider_name: provider.name.clone(),
            base_url: provider.base_url.clone(),
            secret: key.secret.clone(),
        })
    }

    fn clear_round_robin(&self, provider_id: &str) {
        let prefix = format!("{provider_id}\0");
        self.round_robin
            .lock()
            .retain(|key, _| key != provider_id && !key.starts_with(&prefix));
    }

    fn pick_enabled_key<'a>(
        &self,
        provider: &'a CustomProviderRecord,
    ) -> Result<&'a ProviderKeyRecord> {
        let enabled: Vec<&ProviderKeyRecord> =
            provider.keys.iter().filter(|key| key.enabled).collect();
        if enabled.is_empty() {
            return Err(Error::Config(format!(
                "custom provider '{}' has no enabled API key",
                provider.name
            )));
        }
        let mut counters = self.round_robin.lock();
        let cursor = counters.entry(provider.id.clone()).or_insert(0);
        let index = *cursor % enabled.len();
        *cursor = cursor.wrapping_add(1);
        Ok(enabled[index])
    }

    fn pick_enabled_key_for_model<'a>(
        &self,
        provider: &'a CustomProviderRecord,
        model_id: &str,
    ) -> Result<&'a ProviderKeyRecord> {
        let enabled: Vec<&ProviderKeyRecord> =
            provider.keys.iter().filter(|key| key.enabled).collect();
        if enabled.is_empty() {
            return Err(Error::Config(format!(
                "custom provider '{}' has no enabled API key",
                provider.name
            )));
        }
        let matching: Vec<&ProviderKeyRecord> = enabled
            .iter()
            .copied()
            .filter(|key| {
                key.models
                    .as_ref()
                    .is_some_and(|models| models.iter().any(|item| item == model_id))
            })
            .collect();
        let candidates = if matching.is_empty() {
            let unscoped: Vec<&ProviderKeyRecord> = enabled
                .iter()
                .copied()
                .filter(|key| key.models.is_none())
                .collect();
            if !unscoped.is_empty() {
                unscoped
            } else if provider.keys.iter().any(|key| {
                !key.enabled
                    && key
                        .models
                        .as_ref()
                        .is_some_and(|models| models.iter().any(|item| item == model_id))
            }) {
                return Err(Error::Config(format!(
                    "custom provider '{}' has no enabled API key supporting model '{model_id}'",
                    provider.name
                )));
            } else {
                enabled
            }
        } else {
            matching
        };
        let rr_key = format!("{}\0{model_id}", provider.id);
        let mut counters = self.round_robin.lock();
        let cursor = counters.entry(rr_key).or_insert(0);
        let index = *cursor % candidates.len();
        *cursor = cursor.wrapping_add(1);
        Ok(candidates[index])
    }

    pub(super) fn create_provider(
        &self,
        name: &str,
        base_url: &str,
        protocol: ProtocolKind,
        initial_key_label: Option<&str>,
        initial_key_secret: Option<&str>,
    ) -> Result<(String, ProvidersSnapshotData)> {
        let name = required_name(name, "provider name")?;
        let base_url = normalize_base_url(base_url)?;
        let mut keys = Vec::new();
        if let Some(secret) = initial_key_secret.map(str::trim).filter(|s| !s.is_empty()) {
            keys.push(ProviderKeyRecord {
                id: uuid::Uuid::new_v4().to_string(),
                label: initial_key_label
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned(),
                secret: secret.to_owned(),
                enabled: true,
                models: None,
            });
        }
        let now = crate::time::now_ms();
        let id = uuid::Uuid::new_v4().to_string();
        let record = CustomProviderRecord {
            id: id.clone(),
            name,
            kind: ProviderKind::Custom,
            base_url,
            protocol,
            enabled: true,
            magpie_config_dir: None,
            magpie_cache_dir: None,
            keys,
            models: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        let snapshot = self.mutate(|file| {
            file.providers.push(record);
            Ok(())
        })?;
        Ok((id, snapshot))
    }

    pub(super) fn local_magpie_config(&self) -> Option<LocalMagpieConfig> {
        let guard = self.file.read();
        guard
            .providers
            .iter()
            .find(|item| item.kind == ProviderKind::LocalMagpie)
            .map(|item| LocalMagpieConfig {
                config_dir: item.magpie_config_dir.clone(),
                cache_dir: item.magpie_cache_dir.clone(),
            })
    }

    pub(super) fn local_magpie_meta(&self) -> Option<(String, bool)> {
        let guard = self.file.read();
        guard
            .providers
            .iter()
            .find(|item| item.kind == ProviderKind::LocalMagpie)
            .map(|item| (item.name.clone(), item.enabled))
    }

    pub(super) fn with_local_magpie(mut self) -> Self {
        let providers = &mut self.file.get_mut().providers;
        if !providers
            .iter()
            .any(|item| item.kind == ProviderKind::LocalMagpie)
        {
            let now = crate::time::now_ms();
            providers.push(CustomProviderRecord {
                id: LOCAL_MAGPIE_PROVIDER_ID.to_owned(),
                name: LOCAL_MAGPIE_DEFAULT_NAME.to_owned(),
                kind: ProviderKind::LocalMagpie,
                base_url: LOCAL_MAGPIE_DEFAULT_URL.to_owned(),
                protocol: ProtocolKind::OpenAiChat,
                enabled: false,
                magpie_config_dir: None,
                magpie_cache_dir: None,
                keys: Vec::new(),
                models: Vec::new(),
                created_at_ms: now,
                updated_at_ms: now,
            });
        }
        self
    }

    pub(super) fn update_local_magpie(
        &self,
        provider_id: &str,
        name: &str,
        config_dir: Option<&str>,
        cache_dir: Option<&str>,
    ) -> Result<ProvidersSnapshotData> {
        let name = required_name(name, "provider name")?;
        let config_dir = clean_optional_dir(config_dir);
        let cache_dir = clean_optional_dir(cache_dir);
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            if provider.kind != ProviderKind::LocalMagpie {
                return Err(Error::Config(format!(
                    "provider '{provider_id}' is not Local Magpie"
                )));
            }
            provider.name = name;
            provider.magpie_config_dir = config_dir;
            provider.magpie_cache_dir = cache_dir;
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    pub(super) fn update_provider(
        &self,
        provider_id: &str,
        name: &str,
        base_url: &str,
        protocol: ProtocolKind,
    ) -> Result<ProvidersSnapshotData> {
        let name = required_name(name, "provider name")?;
        let base_url = normalize_base_url(base_url)?;
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            let scope_changed = provider.base_url != base_url || provider.protocol != protocol;
            provider.name = name;
            provider.base_url = base_url;
            provider.protocol = protocol;
            if scope_changed {
                for key in &mut provider.keys {
                    key.models = None;
                }
            }
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    pub(super) fn set_provider_enabled(
        &self,
        provider_id: &str,
        state: Toggle,
    ) -> Result<ProvidersSnapshotData> {
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            provider.enabled = state.is_enabled();
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    pub(super) fn delete_provider(&self, provider_id: &str) -> Result<ProvidersSnapshotData> {
        let snapshot = self.mutate(|file| {
            reject_read_only_provider(find_provider_mut(file, provider_id)?)?;
            file.providers.retain(|item| item.id != provider_id);
            Ok(())
        })?;
        self.clear_round_robin(provider_id);
        Ok(snapshot)
    }

    pub(super) fn add_key(
        &self,
        provider_id: &str,
        label: &str,
        secret: &str,
    ) -> Result<ProvidersSnapshotData> {
        let secret = required_name(secret, "API key")?;
        let label = label.trim().to_owned();
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            provider.keys.push(ProviderKeyRecord {
                id: uuid::Uuid::new_v4().to_string(),
                label,
                secret,
                enabled: true,
                models: None,
            });
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    pub(super) fn update_key(
        &self,
        provider_id: &str,
        key_id: &str,
        label: &str,
        secret: Option<&str>,
    ) -> Result<ProvidersSnapshotData> {
        let label = label.trim().to_owned();
        let next_secret = secret
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            let key = find_key_mut(provider, key_id)?;
            key.label = label;
            if let Some(secret) = next_secret {
                key.secret = secret;
                key.models = None;
            }
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    pub(super) fn set_key_enabled(
        &self,
        provider_id: &str,
        key_id: &str,
        state: Toggle,
    ) -> Result<ProvidersSnapshotData> {
        let snapshot = self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            let key = find_key_mut(provider, key_id)?;
            key.enabled = state.is_enabled();
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })?;
        self.clear_round_robin(provider_id);
        Ok(snapshot)
    }

    pub(super) fn remove_key(
        &self,
        provider_id: &str,
        key_id: &str,
    ) -> Result<ProvidersSnapshotData> {
        let snapshot = self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            let before = provider.keys.len();
            provider.keys.retain(|key| key.id != key_id);
            if provider.keys.len() == before {
                return Err(Error::NotFound(format!("API key '{key_id}' not found")));
            }
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })?;
        self.clear_round_robin(provider_id);
        Ok(snapshot)
    }

    /// Replaces a custom provider's API key list in one atomic write, preserving
    /// existing key secrets when a draft references an existing `id` without a new
    /// secret, and preserving or updating per-key discovered model scopes.
    pub(super) fn sync_keys(
        &self,
        provider_id: &str,
        drafts: Vec<SyncKeyDraft>,
    ) -> Result<ProvidersSnapshotData> {
        let snapshot = self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            let mut existing_by_id: HashMap<String, ProviderKeyRecord> = provider
                .keys
                .iter()
                .cloned()
                .map(|key| (key.id.clone(), key))
                .collect();
            let mut next_keys = Vec::with_capacity(drafts.len());
            for draft in drafts {
                let label = draft.label.trim().to_owned();
                let next_secret = draft
                    .secret
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let existing_id = draft
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty());
                if let Some(id) = existing_id
                    && let Some(mut existing) = existing_by_id.remove(id)
                {
                    existing.label = label;
                    let secret_rotated = if let Some(secret) = next_secret {
                        existing.secret = secret;
                        true
                    } else {
                        false
                    };
                    match draft.models {
                        KeyModelsPatch::Set(models) => {
                            existing.models = clean_key_models(Some(models));
                        }
                        KeyModelsPatch::Clear => existing.models = None,
                        KeyModelsPatch::Unchanged if secret_rotated => existing.models = None,
                        KeyModelsPatch::Unchanged => {}
                    }
                    existing.enabled = draft.enabled;
                    next_keys.push(existing);
                } else {
                    let secret = required_name(next_secret.as_deref().unwrap_or(""), "API key")?;
                    let models = match draft.models {
                        KeyModelsPatch::Set(models) => clean_key_models(Some(models)),
                        KeyModelsPatch::Unchanged | KeyModelsPatch::Clear => None,
                    };
                    next_keys.push(ProviderKeyRecord {
                        id: uuid::Uuid::new_v4().to_string(),
                        label,
                        secret,
                        enabled: draft.enabled,
                        models,
                    });
                }
            }
            provider.keys = next_keys;
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })?;
        self.clear_round_robin(provider_id);
        Ok(snapshot)
    }

    #[cfg(test)]
    pub(super) fn add_models(
        &self,
        provider_id: &str,
        models: Vec<AddModelInput>,
    ) -> Result<ProvidersSnapshotData> {
        self.add_model_drafts(provider_id, models.into_iter().map(Into::into).collect())
    }

    pub(super) fn add_model_drafts(
        &self,
        provider_id: &str,
        models: Vec<AddModelDraft>,
    ) -> Result<ProvidersSnapshotData> {
        let mut normalized = Vec::with_capacity(models.len());
        for item in models {
            let id = required_name(&item.id, "model ID")?;
            let fields = validated_model_fields(
                &id,
                &item.display_name,
                item.protocol,
                item.images,
                item.max_output_tokens,
                item.context_window,
                item.price,
                item.efforts,
                item.default_context,
                item.default_effort,
                item.fast,
                item.default_fast,
                item.call_id_policy,
                item.system_prompt,
                item.headers,
                item.extra_params,
            )?;
            let mut record = CustomModelRecord {
                id,
                display_name: String::new(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                context_window: None,
                price: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: true,
                default_fast: false,
                call_id_policy: CallIdPolicy::default(),
                system_prompt: None,
                headers: Vec::new(),
                extra_params: None,
                enabled: true,
            };
            fields.apply(&mut record);
            normalized.push(record);
        }
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            for item in normalized {
                if !provider
                    .models
                    .iter()
                    .any(|existing| existing.id == item.id)
                {
                    provider.models.push(item);
                }
            }
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    /// Applies the editor's model drafts in one atomic write: a single
    /// invalid model leaves every draft on disk as it was.
    pub(super) fn update_models(
        &self,
        provider_id: &str,
        updates: Vec<ModelUpdate>,
    ) -> Result<ProvidersSnapshotData> {
        let mut normalized = Vec::with_capacity(updates.len());
        for update in updates {
            if normalized
                .iter()
                .any(|(model_id, _): &(String, ModelFields)| *model_id == update.model_id)
            {
                return Err(Error::Config(format!(
                    "model '{}' is updated twice",
                    update.model_id
                )));
            }
            let fields = validated_model_fields(
                &update.model_id,
                &update.display_name,
                update.protocol,
                update.images,
                update.max_output_tokens,
                update.context_window,
                update.price,
                update.efforts,
                update.default_context,
                update.default_effort,
                update.fast,
                update.default_fast,
                update.call_id_policy,
                update.system_prompt,
                update.headers,
                update.extra_params,
            )?;
            normalized.push((update.model_id, fields));
        }
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            for (model_id, fields) in normalized {
                let model = find_model_mut(provider, &model_id)?;
                fields.apply(model);
            }
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    pub(super) fn set_model_enabled(
        &self,
        provider_id: &str,
        model_id: &str,
        state: Toggle,
    ) -> Result<ProvidersSnapshotData> {
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            let model = find_model_mut(provider, model_id)?;
            model.enabled = state.is_enabled();
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    /// Switches every listed model on or off in one atomic write: a single
    /// unknown id leaves the whole group as it was.
    pub(super) fn set_models_enabled(
        &self,
        provider_id: &str,
        model_ids: &[String],
        state: Toggle,
    ) -> Result<ProvidersSnapshotData> {
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            let enabled = state.is_enabled();
            for model_id in model_ids {
                let model = find_model_mut(provider, model_id)?;
                model.enabled = enabled;
            }
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    pub(super) fn remove_model(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Result<ProvidersSnapshotData> {
        self.mutate(|file| {
            let provider = find_provider_mut(file, provider_id)?;
            reject_read_only_provider(provider)?;
            let before = provider.models.len();
            provider.models.retain(|model| model.id != model_id);
            if provider.models.len() == before {
                return Err(Error::NotFound(format!("model '{model_id}' not found")));
            }
            provider.updated_at_ms = crate::time::now_ms();
            Ok(())
        })
    }

    fn mutate<F>(&self, update: F) -> Result<ProvidersSnapshotData>
    where
        F: FnOnce(&mut ProvidersFile) -> Result<()>,
    {
        let snapshot = {
            let _persist = self.persist_lock.lock();
            let mut next = self.file.read().clone();
            next.version = STORE_VERSION;
            update(&mut next)?;
            let snapshot = ProvidersSnapshotData {
                providers: next.providers.iter().map(snapshot_provider).collect(),
            };
            self.write_locked(next)?;
            snapshot
        };
        if self.external_cache_policy.should_invalidate() {
            crate::backend::catalog::invalidate_molten_model_catalog_cache();
        }
        Ok(snapshot)
    }

    fn write_locked(&self, mut next: ProvidersFile) -> Result<()> {
        sanitize_local_magpie_records(&mut next);
        let persisted = encrypt_file_for_disk(&next, &self.path)?;
        let mut bytes = serde_json::to_vec_pretty(&persisted)?;
        bytes.push(b'\n');
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_STORED_FILE_BYTES {
            return Err(Error::Storage(format!(
                "providers file {} exceeds {} bytes",
                self.path.display(),
                MAX_STORED_FILE_BYTES
            )));
        }
        crate::storage::write_with_mode(&self.path, &bytes, 0o600)?;
        *self.file.write() = next;
        Ok(())
    }

    pub(super) fn restore_rollback(&self, snapshot: ProvidersRollbackSnapshot) -> Result<()> {
        {
            let _persist = self.persist_lock.lock();
            restore_optional_disk_bytes(&self.path, snapshot.disk_bytes.as_deref())?;
            *self.file.write() = snapshot.file;
            self.round_robin.lock().clear();
        }
        if self.external_cache_policy.should_invalidate() {
            crate::backend::catalog::invalidate_molten_model_catalog_cache();
        }
        Ok(())
    }

    pub(super) fn export_records(&self, secrets: SecretPolicy) -> Vec<CustomProviderRecord> {
        let mut records = self.file.read().providers.clone();
        if secrets == SecretPolicy::Redact {
            for provider in &mut records {
                provider.keys.clear();
                for model in &mut provider.models {
                    model.headers.clear();
                }
            }
        }
        records
    }

    pub(super) fn validate_import(
        records: &[CustomProviderRecord],
        secrets: SecretPolicy,
    ) -> Result<()> {
        let _ = normalize_imported_providers(records, secrets)?;
        Ok(())
    }

    pub(super) fn import_records(
        &self,
        incoming: &[CustomProviderRecord],
        mode: ProviderImportMode,
        secrets: SecretPolicy,
    ) -> Result<(ProviderImportStats, ProvidersRollbackSnapshot)> {
        let normalized = normalize_imported_providers(incoming, secrets)?;
        let (stats, rollback) = {
            let _persist = self.persist_lock.lock();
            let prev_file = self.file.read().clone();
            let disk_bytes = read_optional_disk_bytes(&self.path)?;
            let existing = prev_file.providers.clone();
            let (providers, stats) = merge_or_replace_providers(
                existing,
                normalized,
                mode,
                secrets,
                crate::time::now_ms(),
            );
            self.write_locked(ProvidersFile {
                version: STORE_VERSION,
                providers,
            })?;
            self.round_robin.lock().clear();
            (
                stats,
                ProvidersRollbackSnapshot {
                    file: prev_file,
                    disk_bytes,
                },
            )
        };
        if self.external_cache_policy.should_invalidate() {
            crate::backend::catalog::invalidate_molten_model_catalog_cache();
        }
        Ok((stats, rollback))
    }
}

fn read_optional_disk_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn restore_optional_disk_bytes(path: &Path, bytes: Option<&[u8]>) -> Result<()> {
    match bytes {
        Some(data) => {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            crate::storage::write_with_mode(path, data, 0o600)?;
        }
        None => match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        },
    }
    Ok(())
}

pub(crate) fn summarize_backup_providers(
    records: &[CustomProviderRecord],
) -> ProviderBackupSummary {
    let mut summary = ProviderBackupSummary::default();
    for provider in records {
        if provider.kind == ProviderKind::LocalMagpie {
            summary.has_local_magpie = true;
            continue;
        }
        summary.custom_provider_count += 1;
        summary.model_count += provider.models.len();
        summary.key_count += provider.keys.len();
    }
    summary
}

fn normalize_imported_providers(
    records: &[CustomProviderRecord],
    secrets: SecretPolicy,
) -> Result<Vec<CustomProviderRecord>> {
    let mut seen_ids = std::collections::HashSet::with_capacity(records.len());
    let mut seen_local_magpie = false;
    let mut normalized = Vec::with_capacity(records.len());
    for record in records {
        if record.kind == ProviderKind::LocalMagpie {
            if seen_local_magpie {
                return Err(Error::Config(
                    "backup contains more than one Local Magpie provider".into(),
                ));
            }
            seen_local_magpie = true;
            normalized.push(normalize_imported_local_magpie(record, &mut seen_ids)?);
        } else {
            normalized.push(normalize_imported_custom_provider(
                record,
                secrets,
                &mut seen_ids,
            )?);
        }
    }
    Ok(normalized)
}

fn normalize_imported_local_magpie(
    record: &CustomProviderRecord,
    seen_ids: &mut std::collections::HashSet<String>,
) -> Result<CustomProviderRecord> {
    let id = record.id.trim();
    if !id.is_empty() && id != LOCAL_MAGPIE_PROVIDER_ID {
        return Err(Error::Config(format!(
            "Local Magpie provider must use id '{LOCAL_MAGPIE_PROVIDER_ID}'"
        )));
    }
    if !seen_ids.insert(LOCAL_MAGPIE_PROVIDER_ID.to_owned()) {
        return Err(Error::Config(format!(
            "duplicate provider id '{LOCAL_MAGPIE_PROVIDER_ID}'"
        )));
    }
    Ok(CustomProviderRecord {
        id: LOCAL_MAGPIE_PROVIDER_ID.to_owned(),
        name: required_name(&record.name, "provider name")?,
        kind: ProviderKind::LocalMagpie,
        base_url: LOCAL_MAGPIE_DEFAULT_URL.to_owned(),
        protocol: ProtocolKind::OpenAiChat,
        enabled: record.enabled,
        magpie_config_dir: clean_optional_dir(record.magpie_config_dir.as_deref()),
        magpie_cache_dir: clean_optional_dir(record.magpie_cache_dir.as_deref()),
        keys: Vec::new(),
        models: Vec::new(),
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    })
}

fn normalize_imported_custom_provider(
    record: &CustomProviderRecord,
    secrets: SecretPolicy,
    seen_ids: &mut std::collections::HashSet<String>,
) -> Result<CustomProviderRecord> {
    let id = required_name(&record.id, "provider id")?;
    if id == LOCAL_MAGPIE_PROVIDER_ID || id.contains('/') {
        return Err(Error::Config(format!("invalid custom provider id '{id}'")));
    }
    if !seen_ids.insert(id.clone()) {
        return Err(Error::Config(format!("duplicate provider id '{id}'")));
    }
    Ok(CustomProviderRecord {
        name: required_name(&record.name, "provider name")?,
        base_url: normalize_base_url(&record.base_url)?,
        keys: normalize_imported_keys(&id, &record.keys, secrets)?,
        models: normalize_imported_models(&id, &record.models, secrets)?,
        id,
        kind: ProviderKind::Custom,
        protocol: record.protocol,
        enabled: record.enabled,
        magpie_config_dir: None,
        magpie_cache_dir: None,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    })
}

fn clean_key_models(raw: Option<Vec<String>>) -> Option<Vec<String>> {
    let list = raw?;
    let mut seen = std::collections::HashSet::with_capacity(list.len());
    let mut cleaned = Vec::with_capacity(list.len());
    for model in list {
        let trimmed = model.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            cleaned.push(trimmed.to_owned());
        }
    }
    (!cleaned.is_empty()).then_some(cleaned)
}

fn normalize_imported_keys(
    provider_id: &str,
    records: &[ProviderKeyRecord],
    secrets: SecretPolicy,
) -> Result<Vec<ProviderKeyRecord>> {
    if secrets != SecretPolicy::Include {
        return Ok(Vec::new());
    }
    let mut seen_keys = std::collections::HashSet::with_capacity(records.len());
    let mut keys = Vec::with_capacity(records.len());
    for key in records {
        let key_id = required_name(&key.id, "API key id")?;
        if !seen_keys.insert(key_id.clone()) {
            return Err(Error::Config(format!(
                "provider '{provider_id}' has duplicate API key id '{key_id}'"
            )));
        }
        keys.push(ProviderKeyRecord {
            id: key_id,
            label: key.label.trim().to_owned(),
            secret: required_name(&key.secret, "API key secret")?,
            enabled: key.enabled,
            models: clean_key_models(key.models.clone()),
        });
    }
    Ok(keys)
}

fn normalize_imported_models(
    provider_id: &str,
    records: &[CustomModelRecord],
    secrets: SecretPolicy,
) -> Result<Vec<CustomModelRecord>> {
    let mut seen_models = std::collections::HashSet::with_capacity(records.len());
    let mut models = Vec::with_capacity(records.len());
    for model in records {
        let model_id = required_name(&model.id, "model id")?;
        if !seen_models.insert(model_id.clone()) {
            return Err(Error::Config(format!(
                "provider '{provider_id}' has duplicate model id '{model_id}'"
            )));
        }
        let headers = if secrets == SecretPolicy::Include {
            model.headers.clone()
        } else {
            Vec::new()
        };
        let fields = validated_model_fields(
            &model_id,
            &model.display_name,
            model.protocol,
            model.images,
            model.max_output_tokens,
            model.context_window,
            model.price.clone(),
            model.efforts.clone(),
            model.default_context.clone(),
            model.default_effort.clone(),
            model.fast,
            model.default_fast,
            model.call_id_policy,
            model.system_prompt.clone(),
            headers,
            model.extra_params.clone(),
        )?;
        models.push(CustomModelRecord {
            id: model_id,
            display_name: fields.display_name,
            protocol: fields.protocol,
            images: fields.images,
            max_output_tokens: fields.max_output_tokens,
            context_window: fields.context_window,
            price: fields.price,
            efforts: fields.efforts,
            default_context: fields.default_context,
            default_effort: fields.default_effort,
            fast: fields.fast,
            default_fast: fields.default_fast,
            call_id_policy: fields.call_id_policy,
            system_prompt: fields.system_prompt,
            headers: fields.headers,
            extra_params: fields.extra_params,
            enabled: model.enabled,
        });
    }
    Ok(models)
}

fn preserve_redacted_custom_secrets(
    existing: &CustomProviderRecord,
    incoming: &mut CustomProviderRecord,
) {
    incoming.keys.clone_from(&existing.keys);
    for model in &mut incoming.models {
        if model.headers.is_empty()
            && let Some(prev) = existing.models.iter().find(|item| item.id == model.id)
        {
            model.headers.clone_from(&prev.headers);
        }
    }
}

fn merge_or_replace_providers(
    existing: Vec<CustomProviderRecord>,
    incoming: Vec<CustomProviderRecord>,
    mode: ProviderImportMode,
    secrets: SecretPolicy,
    now: i64,
) -> (Vec<CustomProviderRecord>, ProviderImportStats) {
    let existing_custom_ids: std::collections::HashSet<String> = existing
        .iter()
        .filter(|provider| provider.kind == ProviderKind::Custom)
        .map(|provider| provider.id.clone())
        .collect();
    let mut stats = ProviderImportStats::default();
    let result = match mode {
        ProviderImportMode::Merge => {
            let mut merged = existing;
            let mut touched = std::collections::HashSet::new();
            for mut record in incoming {
                if record.created_at_ms == 0 {
                    record.created_at_ms = now;
                }
                record.updated_at_ms = now;
                if let Some(slot) = merged
                    .iter_mut()
                    .find(|item| item.id == record.id && item.kind == record.kind)
                {
                    if record.kind == ProviderKind::Custom {
                        if secrets == SecretPolicy::Redact {
                            preserve_redacted_custom_secrets(slot, &mut record);
                        }
                        if slot.created_at_ms > 0 {
                            record.created_at_ms = slot.created_at_ms;
                        }
                        stats.updated_providers += 1;
                        touched.insert(record.id.clone());
                    }
                    *slot = record;
                } else {
                    if record.kind == ProviderKind::Custom {
                        stats.added_providers += 1;
                        touched.insert(record.id.clone());
                    }
                    merged.push(record);
                }
            }
            stats.preserved_providers = existing_custom_ids
                .iter()
                .filter(|id| !touched.contains(*id))
                .count();
            merged
        }
        ProviderImportMode::Replace => {
            let existing_local_magpie = existing
                .into_iter()
                .find(|provider| provider.kind == ProviderKind::LocalMagpie);
            let mut has_incoming_local_magpie = false;
            let mut replaced = Vec::with_capacity(incoming.len() + 1);
            for mut record in incoming {
                if record.created_at_ms == 0 {
                    record.created_at_ms = now;
                }
                record.updated_at_ms = now;
                if record.kind == ProviderKind::LocalMagpie {
                    has_incoming_local_magpie = true;
                } else if existing_custom_ids.contains(&record.id) {
                    stats.updated_providers += 1;
                } else {
                    stats.added_providers += 1;
                }
                replaced.push(record);
            }
            if !has_incoming_local_magpie && let Some(local_magpie) = existing_local_magpie {
                replaced.push(local_magpie);
            }
            replaced
        }
    };
    for provider in &result {
        if provider.kind == ProviderKind::Custom {
            stats.total_custom_providers += 1;
            stats.total_models += provider.models.len();
        }
    }
    (result, stats)
}

fn load_file(path: &Path) -> Result<ProvidersFile> {
    match fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_STORED_FILE_BYTES => {
            return Err(Error::Storage(format!(
                "providers file {} exceeds {} bytes",
                path.display(),
                MAX_STORED_FILE_BYTES
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProvidersFile {
                version: STORE_VERSION,
                providers: Vec::new(),
            });
        }
        Err(error) => return Err(error.into()),
    }
    let raw = fs::read_to_string(path)?;
    let mut file: ProvidersFile = serde_json::from_str(&raw).map_err(|error| {
        Error::Storage(format!(
            "cannot parse custom providers file {}: {error}",
            path.display()
        ))
    })?;
    sanitize_local_magpie_records(&mut file);
    sanitize_invalid_default_fast(&mut file);
    decrypt_file_from_disk(&mut file, path)?;
    Ok(file)
}

fn key_dir_for_store(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn has_any_secrets(file: &ProvidersFile) -> bool {
    file.providers.iter().any(|provider| {
        !provider.keys.is_empty()
            || provider
                .models
                .iter()
                .any(|model| !model.headers.is_empty())
    })
}

fn encrypt_file_for_disk(file: &ProvidersFile, store_path: &Path) -> Result<ProvidersFile> {
    let mut persisted = file.clone();
    if !has_any_secrets(&persisted) {
        return Ok(persisted);
    }
    let cipher = crate::storage::credentials::CredentialCipher::load_or_create(key_dir_for_store(
        store_path,
    ))?;
    for provider in &mut persisted.providers {
        for key in &mut provider.keys {
            key.secret = cipher.encrypt(&key.secret)?;
        }
        for model in &mut provider.models {
            for header in &mut model.headers {
                header.value = cipher.encrypt(&header.value)?;
            }
        }
    }
    Ok(persisted)
}

fn decrypt_file_from_disk(file: &mut ProvidersFile, store_path: &Path) -> Result<()> {
    if !has_any_secrets(file) {
        return Ok(());
    }
    let cipher = crate::storage::credentials::CredentialCipher::load_existing(key_dir_for_store(
        store_path,
    ))?;
    for provider in &mut file.providers {
        for key in &mut provider.keys {
            key.secret = cipher.decrypt(&key.secret)?;
        }
        for model in &mut provider.models {
            for header in &mut model.headers {
                header.value = cipher.decrypt(&header.value)?;
            }
        }
    }
    Ok(())
}

fn sanitize_local_magpie_records(file: &mut ProvidersFile) {
    for provider in &mut file.providers {
        if provider.kind == ProviderKind::LocalMagpie {
            provider.keys.clear();
            provider.models.clear();
        }
    }
}

fn sanitize_invalid_default_fast(file: &mut ProvidersFile) {
    for provider in &mut file.providers {
        for model in &mut provider.models {
            if !model.fast && model.default_fast {
                tracing::warn!(
                    provider_id = %provider.id,
                    model_id = %model.id,
                    "model defaultFast preset is enabled while fast capability is disabled; falling back to false"
                );
                model.default_fast = false;
            }
        }
    }
}

fn reject_read_only_provider(provider: &CustomProviderRecord) -> Result<()> {
    if provider.kind == ProviderKind::LocalMagpie {
        return Err(Error::Config(
            "Local Magpie models are read-only and synced from Magpie".into(),
        ));
    }
    Ok(())
}

fn clean_optional_dir(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn find_provider_mut<'a>(
    file: &'a mut ProvidersFile,
    provider_id: &str,
) -> Result<&'a mut CustomProviderRecord> {
    file.providers
        .iter_mut()
        .find(|item| item.id == provider_id)
        .ok_or_else(|| Error::NotFound(format!("custom provider '{provider_id}' not found")))
}

fn find_key_mut<'a>(
    provider: &'a mut CustomProviderRecord,
    key_id: &str,
) -> Result<&'a mut ProviderKeyRecord> {
    provider
        .keys
        .iter_mut()
        .find(|key| key.id == key_id)
        .ok_or_else(|| Error::NotFound(format!("API key '{key_id}' not found")))
}

fn find_model_mut<'a>(
    provider: &'a mut CustomProviderRecord,
    model_id: &str,
) -> Result<&'a mut CustomModelRecord> {
    provider
        .models
        .iter_mut()
        .find(|model| model.id == model_id)
        .ok_or_else(|| Error::NotFound(format!("model '{model_id}' not found")))
}

fn required_name(raw: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::Config(format!("{label} must not be empty")));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn normalize_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(Error::Config("provider base URL must not be empty".into()));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::Config(
            "provider base URL must use http or https".into(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Error::Config(
            "provider base URL must not contain credentials".into(),
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(Error::Config("provider base URL must have a host".into()));
    }
    Ok(trimmed.to_owned())
}

#[must_use]
pub(crate) fn host_label(base_url: &str) -> String {
    let Ok(parsed) = Url::parse(base_url) else {
        return base_url.to_owned();
    };
    let Some(host) = parsed.host_str() else {
        return base_url.to_owned();
    };
    match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

#[must_use]
pub(crate) fn mask_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    let count = trimmed.chars().count();
    if count <= 8 {
        return "••••".to_owned();
    }
    let prefix: String = trimmed.chars().take(4).collect();
    let suffix: String = trimmed
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{prefix}…{suffix}")
}

fn snapshot_provider(provider: &CustomProviderRecord) -> CustomProviderSnapshot {
    CustomProviderSnapshot {
        id: provider.id.clone(),
        name: provider.name.clone(),
        kind: provider.kind,
        base_url: provider.base_url.clone(),
        host: host_label(&provider.base_url),
        protocol: provider.protocol,
        enabled: provider.enabled,
        keys: provider
            .keys
            .iter()
            .map(|key| ProviderKeySnapshot {
                id: key.id.clone(),
                label: key.label.clone(),
                masked_secret: mask_secret(&key.secret),
                enabled: key.enabled,
                models: key.models.clone(),
            })
            .collect(),
        models: provider
            .models
            .iter()
            .map(|model| ProviderModelSnapshot {
                id: model.id.clone(),
                display_name: model.display_name.clone(),
                protocol: model.protocol,
                images: model.images,
                max_output_tokens: model.max_output_tokens,
                context_window: model.context_window,
                price: model.price.clone(),
                efforts: model.efforts.clone(),
                default_context: model.default_context.clone(),
                default_effort: model.default_effort.clone(),
                fast: model.fast,
                default_fast: model.default_fast,
                call_id_policy: model.call_id_policy,
                system_prompt: model.system_prompt.clone(),
                headers: model.headers.clone(),
                extra_params: model.extra_params.clone(),
                enabled: model.enabled,
            })
            .collect(),
        local_magpie: None,
    }
}

struct CatalogModelSpec<'a> {
    provider_id: &'a str,
    provider_name: &'a str,
    base_url: &'a str,
    model_id: &'a str,
    display_name: &'a str,
    max_output_tokens: Option<u64>,
    images: bool,
    context_window: Option<u64>,
    efforts: Option<&'a [String]>,
    default_context: Option<&'a str>,
    default_effort: Option<&'a str>,
    fast: bool,
    default_fast: bool,
}

pub(super) fn catalog_model_from_snapshot(
    provider_id: &str,
    provider_name: &str,
    base_url: &str,
    model: &ProviderModelSnapshot,
) -> CatalogModel {
    build_catalog_model(&CatalogModelSpec {
        provider_id,
        provider_name,
        base_url,
        model_id: &model.id,
        display_name: &model.display_name,
        max_output_tokens: model.max_output_tokens,
        images: model.images,
        context_window: model.context_window,
        efforts: model.efforts.as_deref(),
        default_context: model.default_context.as_deref(),
        default_effort: model.default_effort.as_deref(),
        fast: model.fast,
        default_fast: model.default_fast,
    })
}

fn catalog_model(provider: &CustomProviderRecord, model: &CustomModelRecord) -> CatalogModel {
    build_catalog_model(&CatalogModelSpec {
        provider_id: &provider.id,
        provider_name: &provider.name,
        base_url: &provider.base_url,
        model_id: &model.id,
        display_name: &model.display_name,
        max_output_tokens: model.max_output_tokens,
        images: model.images,
        context_window: model.context_window,
        efforts: model.efforts.as_deref(),
        default_context: model.default_context.as_deref(),
        default_effort: model.default_effort.as_deref(),
        fast: model.fast,
        default_fast: model.default_fast,
    })
}

fn build_catalog_model(spec: &CatalogModelSpec<'_>) -> CatalogModel {
    let trimmed = spec.display_name.trim();
    let label = if trimmed.is_empty() {
        spec.model_id
    } else {
        trimmed
    };
    CatalogModel {
        id: custom_model_id(spec.provider_id, spec.model_id),
        model_id: spec.model_id.to_owned(),
        // The picker already groups by vendor, so the model label stays the
        // model's own display name: no provider suffix ("… · magpie").
        display_name: label.to_owned(),
        description: Some(format!(
            "{} ({})",
            spec.provider_name,
            host_label(spec.base_url)
        )),
        provider_type: spec.provider_name.to_owned(),
        max_output_tokens: spec.max_output_tokens,
        images: spec.images,
        context_window: spec.context_window,
        efforts: spec.efforts.map(<[String]>::to_vec),
        default_context: spec.default_context.map(str::to_owned),
        default_effort: spec.default_effort.map(str::to_owned),
        fast: spec.fast,
        default_fast: spec.default_fast,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod header_encryption_tests {
    use super::*;

    #[test]
    fn encrypts_model_header_values_at_rest_and_reloads_transparently() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("providers.json");
        let store = Store::open(store_path.clone()).unwrap();
        let header_secret = "Bearer custom-header-token-987654";

        let (id, _) = store
            .create_provider(
                "headers-only",
                "https://example.com/v1",
                ProtocolKind::OpenAiChat,
                None,
                None,
            )
            .unwrap();
        store
            .add_models(
                &id,
                vec![AddModelInput {
                    id: "gpt-5".into(),
                    headers: vec![ModelHeader {
                        name: "X-Custom-Token".into(),
                        value: header_secret.into(),
                    }],
                    ..AddModelInput::default()
                }],
            )
            .unwrap();

        let disk_json = fs::read_to_string(&store_path).unwrap();
        assert!(
            !disk_json.contains(header_secret),
            "providers.json must never contain plaintext model header values"
        );
        assert!(
            disk_json.contains(crate::storage::credentials::ENCRYPTED_PREFIX),
            "providers.json must encrypt model header values with enc:v1: prefix"
        );
        assert!(
            dir.path().join("credential.key").is_file(),
            "credential.key must be created when encrypting model headers"
        );

        let reopened = Store::open(store_path).unwrap();
        let snapshot_header = &reopened.snapshot().providers[0].models[0].headers[0];
        assert_eq!(snapshot_header.name, "x-custom-token");
        assert_eq!(snapshot_header.value, header_secret);

        // Export preserves plaintext headers; import into another directory re-encrypts them.
        let exported = reopened.export_records(SecretPolicy::Include);
        assert_eq!(exported[0].models[0].headers[0].value, header_secret);
        let dst_dir = tempfile::tempdir().unwrap();
        let dst_path = dst_dir.path().join("providers.json");
        let dst_store = Store::open(dst_path.clone()).unwrap();
        dst_store
            .import_records(
                &exported,
                ProviderImportMode::Replace,
                SecretPolicy::Include,
            )
            .unwrap();
        let dst_disk = fs::read_to_string(&dst_path).unwrap();
        assert!(
            !dst_disk.contains(header_secret),
            "imported providers.json must never contain plaintext model header values"
        );
        let dst_reopened = Store::open(dst_path).unwrap();
        assert_eq!(
            dst_reopened.snapshot().providers[0].models[0].headers[0].value,
            header_secret
        );

        // Plaintext header value on disk must be rejected on load.
        let parsed: serde_json::Value = serde_json::from_str(&disk_json).unwrap();
        let encrypted_header = parsed["providers"][0]["models"][0]["headers"][0]["value"]
            .as_str()
            .unwrap();
        let tampered_dir = tempfile::tempdir().unwrap();
        fs::write(
            tampered_dir.path().join("providers.json"),
            disk_json.replace(encrypted_header, header_secret),
        )
        .unwrap();
        fs::copy(
            dir.path().join("credential.key"),
            tampered_dir.path().join("credential.key"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(
                tampered_dir.path().join("credential.key"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        assert!(
            Store::open(tampered_dir.path().join("providers.json")).is_err(),
            "plaintext model header values on disk must be rejected"
        );
    }
}
