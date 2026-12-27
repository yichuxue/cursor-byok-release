//! Caches official Cursor model catalogs and subagent slugs per auth token.

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, Request, header},
};
use parking_lot::Mutex;
use prost::Message;
use sha2::{Digest, Sha256};

use super::display::{self, DisplayCatalog};
use crate::{
    Error, Result,
    backend::proxy::{self, CursorProxy},
    loop_service::connect_frames::unwrap_unary_payload,
    protocol::proto::inference::v1 as pb,
};

pub(crate) type TokenKey = [u8; 32];

pub(super) const CATALOG_TTL: Duration = Duration::from_mins(30);
const FETCH_TIMEOUT: Duration = Duration::from_millis(2_500);
const MAX_FETCH_CATALOG_BYTES: usize = 16 * 1024 * 1024;
static CATALOG_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OfficialSlug {
    pub(crate) slug: String,
    pub(crate) advertised: bool,
    pub(crate) valid: bool,
    pub(crate) blocked: bool,
    pub(crate) legacy_aliases: Vec<String>,
}

#[derive(Clone, Debug)]
struct TimedSlugs {
    models: Vec<OfficialSlug>,
    fetched_at: Instant,
}

impl TimedSlugs {
    fn fresh(&self) -> bool {
        self.fetched_at.elapsed() < CATALOG_TTL
    }
}

#[derive(Clone, Debug)]
struct TimedJsonCatalog {
    token: TokenKey,
    body: Bytes,
    fetched_at: Instant,
}

impl TimedJsonCatalog {
    fn fresh_for(&self, token: TokenKey) -> Option<Bytes> {
        (self.token == token && self.fetched_at.elapsed() < CATALOG_TTL).then(|| self.body.clone())
    }
}

#[derive(Clone, Debug, Default)]
struct Bucket {
    available: Option<TimedSlugs>,
    run_ready: Option<TimedSlugs>,
}

impl Bucket {
    fn has_fresh_available(&self) -> bool {
        self.available
            .as_ref()
            .is_some_and(|entry| entry.fresh() && !entry.models.is_empty())
    }

    fn merged(&self) -> Vec<OfficialSlug> {
        let mut out: Vec<OfficialSlug> = Vec::new();
        let mut positions = HashMap::<String, usize>::new();
        let mut run_ready_names = HashSet::<&str>::new();
        if let Some(run_ready) = self.run_ready.as_ref().filter(|entry| entry.fresh()) {
            for slug in &run_ready.models {
                run_ready_names.insert(slug.slug.as_str());
                for alias in &slug.legacy_aliases {
                    run_ready_names.insert(alias.as_str());
                }
                if let Some(&index) = positions.get(&slug.slug) {
                    let existing = &mut out[index];
                    for alias in &slug.legacy_aliases {
                        if !existing.legacy_aliases.iter().any(|item| item == alias) {
                            existing.legacy_aliases.push(alias.clone());
                        }
                    }
                    continue;
                }
                positions.insert(slug.slug.clone(), out.len());
                out.push(slug.clone());
            }
        }
        if let Some(available) = self.available.as_ref().filter(|entry| entry.fresh()) {
            for slug in &available.models {
                if let Some(&index) = positions.get(&slug.slug) {
                    let existing = &mut out[index];
                    for alias in &slug.legacy_aliases {
                        if !existing.legacy_aliases.iter().any(|item| item == alias) {
                            existing.legacy_aliases.push(alias.clone());
                        }
                    }
                    continue;
                }
                if run_ready_names.contains(slug.slug.as_str()) {
                    continue;
                }
                positions.insert(slug.slug.clone(), out.len());
                out.push(slug.clone());
            }
        }
        out
    }
}

#[derive(Clone)]
pub(crate) struct OfficialCatalog {
    buckets: Arc<Mutex<HashMap<TokenKey, Bucket>>>,
    cached_available_models: Arc<Mutex<Option<DisplayCatalog>>>,
    cached_available_models_json: Arc<Mutex<Option<TimedJsonCatalog>>>,
    cached_usable_models: Arc<Mutex<Option<DisplayCatalog>>>,
    cache_path: Option<PathBuf>,
    usable_cache_path: Option<PathBuf>,
}

impl std::fmt::Debug for OfficialCatalog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OfficialCatalog")
            .field("cache_path", &self.cache_path)
            .field("usable_cache_path", &self.usable_cache_path)
            .finish_non_exhaustive()
    }
}

impl OfficialCatalog {
    pub(crate) fn new() -> Self {
        Self::with_cache_path(None)
    }

    pub(crate) fn with_cache_path(cache_path: Option<PathBuf>) -> Self {
        let usable_cache_path = cache_path
            .as_ref()
            .map(|path| path.with_file_name("cursor-usable-models.pb"));
        Self {
            buckets: Arc::new(Mutex::new(HashMap::new())),
            cached_available_models: Arc::new(Mutex::new(None)),
            cached_available_models_json: Arc::new(Mutex::new(None)),
            cached_usable_models: Arc::new(Mutex::new(None)),
            cache_path,
            usable_cache_path,
        }
    }

    /// Evicts cached official catalogs belonging to a token after an explicit
    /// upstream auth rejection (401/403) so later transient errors cannot replay
    /// subscription models for revoked credentials.
    pub(crate) fn forget_token(&self, token: TokenKey) {
        self.buckets.lock().remove(&token);
        {
            let mut cached_json = self.cached_available_models_json.lock();
            if cached_json
                .as_ref()
                .is_some_and(|entry| entry.token == token)
            {
                *cached_json = None;
            }
        }
        evict_cached_catalog(
            &self.cached_available_models,
            self.cache_path.as_deref(),
            |snapshot| snapshot.matches_available(token),
        );
        evict_cached_catalog(
            &self.cached_usable_models,
            self.usable_cache_path.as_deref(),
            |snapshot| snapshot.matches_usable(token),
        );
    }

    /// Persists the last non-empty official `GetUsableModels` unary payload so
    /// transient upstream failures can still merge live BYOK models onto the
    /// official CLI/Agent catalog.
    pub(crate) fn remember_usable_models_payload(&self, token: TokenKey, payload: &[u8]) {
        let Some(snapshot) = DisplayCatalog::capture_usable(token, payload) else {
            return;
        };
        *self.cached_usable_models.lock() = Some(snapshot.clone());
        let Some(path) = &self.usable_cache_path else {
            return;
        };
        if let Err(error) = write_catalog(path, &snapshot.encode_to_vec()) {
            tracing::warn!(
                %error,
                path = %path.display(),
                "failed to persist the official Cursor GetUsableModels catalog"
            );
        }
    }

    pub(crate) fn cached_usable_models_payload(&self, token: TokenKey) -> Option<Bytes> {
        let mut cached = self.cached_usable_models.lock();
        if let Some(snapshot) = cached.as_ref() {
            return snapshot.usable_payload_for(token);
        }
        let path = self.usable_cache_path.as_ref()?;
        match read_catalog(path) {
            Ok(Some(body)) => {
                let snapshot = DisplayCatalog::decode(body).ok()?;
                let payload = snapshot.usable_payload_for(token)?;
                *cached = Some(snapshot);
                Some(payload)
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "failed to read the persisted official Cursor GetUsableModels catalog"
                );
                None
            }
        }
    }

    /// Persists the last non-empty official `AvailableModels` unary payload so
    /// restarts and transient upstream failures can still merge live BYOK models
    /// onto a complete official catalog instead of pruning hidden official IDs.
    pub(crate) fn remember_available_models_payload(&self, token: TokenKey, payload: &[u8]) {
        let Some(snapshot) = DisplayCatalog::capture(token, payload) else {
            return;
        };
        *self.cached_available_models.lock() = Some(snapshot.clone());
        let Some(path) = &self.cache_path else {
            return;
        };
        if let Err(error) = write_catalog(path, &snapshot.encode_to_vec()) {
            tracing::warn!(
                %error,
                path = %path.display(),
                "failed to persist the official Cursor AvailableModels catalog"
            );
        }
    }

    pub(crate) fn cached_available_models_payload(&self, token: TokenKey) -> Option<Bytes> {
        self.cached_available_models_payload_with_age(token)
            .map(|(payload, _)| payload)
    }

    pub(crate) fn cached_available_models_payload_with_age(
        &self,
        token: TokenKey,
    ) -> Option<(Bytes, Duration)> {
        let mut cached = self.cached_available_models.lock();
        if let Some(snapshot) = cached.as_ref() {
            return snapshot.payload_with_age_for(token);
        }
        let path = self.cache_path.as_ref()?;
        match read_catalog(path) {
            Ok(Some(body)) => {
                let snapshot = DisplayCatalog::decode(body).ok()?;
                let payload = snapshot.payload_with_age_for(token)?;
                *cached = Some(snapshot);
                Some(payload)
            }
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "failed to read the persisted official Cursor AvailableModels catalog"
                );
                None
            }
        }
    }

    /// Remembers a validated Connect JSON `AvailableModels` body in memory for
    /// transient fallback within [`CATALOG_TTL`].
    pub(crate) fn remember_available_models_json(&self, token: TokenKey, body: Bytes) {
        if u64::try_from(body.len()).is_ok_and(|len| len <= display::MAX_FILE_BYTES) {
            *self.cached_available_models_json.lock() = Some(TimedJsonCatalog {
                token,
                body,
                fetched_at: Instant::now(),
            });
        }
    }

    pub(crate) fn cached_available_models_json(&self, token: TokenKey) -> Option<Bytes> {
        self.cached_available_models_json
            .lock()
            .as_ref()
            .and_then(|entry| entry.fresh_for(token))
    }

    pub(crate) fn token_key(headers: &HeaderMap) -> TokenKey {
        let auth_values = headers
            .get_all(header::AUTHORIZATION)
            .iter()
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if !auth_values.is_empty() {
            let mut digest = Sha256::new();
            for value in auth_values {
                digest.update(header::AUTHORIZATION.as_str());
                let len = u64::try_from(value.len()).unwrap_or(u64::MAX);
                digest.update(len.to_be_bytes());
                digest.update(value.as_bytes());
            }
            return digest.finalize().into();
        }

        let mut session_cookies = Vec::new();
        for value in headers.get_all(header::COOKIE) {
            if let Ok(text) = value.to_str() {
                for pair in text.split(';') {
                    let trimmed = pair.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let name = trimmed
                        .split_once('=')
                        .map_or(trimmed, |(name, _)| name.trim());
                    if is_volatile_cdn_cookie(name) {
                        continue;
                    }
                    session_cookies.push(trimmed.as_bytes());
                }
            } else if !value.is_empty() {
                session_cookies.push(value.as_bytes());
            }
        }
        if session_cookies.is_empty() {
            return [0; 32];
        }
        let mut digest = Sha256::new();
        for cookie in session_cookies {
            digest.update(header::COOKIE.as_str());
            let len = u64::try_from(cookie.len()).unwrap_or(u64::MAX);
            digest.update(len.to_be_bytes());
            digest.update(cookie);
        }
        digest.finalize().into()
    }

    pub(crate) fn get(&self, token: TokenKey) -> Vec<OfficialSlug> {
        let guard = self.buckets.lock();
        guard.get(&token).map(Bucket::merged).unwrap_or_default()
    }

    pub(crate) fn has_fresh_available(&self, token: TokenKey) -> bool {
        self.buckets
            .lock()
            .get(&token)
            .is_some_and(Bucket::has_fresh_available)
    }

    pub(crate) fn slug_set(&self, token: TokenKey) -> HashSet<String> {
        self.get(token)
            .into_iter()
            .flat_map(|model| std::iter::once(model.slug).chain(model.legacy_aliases))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn is_official_slug(&self, token: TokenKey, slug: &str) -> bool {
        if slug.is_empty() {
            return false;
        }
        self.get(token).iter().any(|model| {
            model.slug == slug || model.legacy_aliases.iter().any(|alias| alias == slug)
        })
    }

    pub(crate) fn remember_available_models(&self, token: TokenKey, models: Vec<OfficialSlug>) {
        let mut guard = self.buckets.lock();
        guard.entry(token).or_default().available = Some(TimedSlugs {
            models,
            fetched_at: Instant::now(),
        });
    }

    fn remember_available_models_with_age(
        &self,
        token: TokenKey,
        models: Vec<OfficialSlug>,
        age: Duration,
    ) {
        if age >= CATALOG_TTL || models.is_empty() {
            return;
        }
        let fetched_at = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
        let mut guard = self.buckets.lock();
        guard.entry(token).or_default().available = Some(TimedSlugs { models, fetched_at });
    }

    pub(crate) fn remember_run_ready(&self, token: TokenKey, models: Vec<OfficialSlug>) {
        let mut guard = self.buckets.lock();
        guard.entry(token).or_default().run_ready = Some(TimedSlugs {
            models,
            fetched_at: Instant::now(),
        });
    }

    pub(crate) fn harvest_run_ready(&self, token: TokenKey, ready: &pb::RunInferenceRunReady) {
        let Some(models) = ready
            .prompt_model_metadata
            .as_ref()
            .and_then(|metadata| metadata.subagent_model_config.as_ref())
            .map(|config| {
                config
                    .models
                    .iter()
                    .map(|policy| OfficialSlug {
                        slug: policy.slug.clone(),
                        advertised: policy.advertised,
                        valid: policy.valid,
                        blocked: policy.blocked,
                        legacy_aliases: policy.legacy_aliases.clone(),
                    })
                    .collect::<Vec<_>>()
            })
        else {
            return;
        };
        if !models.is_empty() {
            self.remember_run_ready(token, models);
        }
    }

    #[expect(
        dead_code,
        reason = "helper retained for on-demand official catalog refresh callers"
    )]
    pub(crate) async fn fetch_available(
        &self,
        token: TokenKey,
        headers: &HeaderMap,
        proxy: &CursorProxy,
        byok_hashes: &HashSet<String>,
    ) -> Vec<OfficialSlug> {
        match tokio::time::timeout(FETCH_TIMEOUT, fetch_available_models(proxy, headers)).await {
            Ok(Ok(models)) => {
                let slugs = filter_official_slugs(&models, byok_hashes);
                if slugs.is_empty() {
                    tracing::warn!("official AvailableModels returned no usable models");
                    self.seed_from_persisted_catalog(token, byok_hashes);
                } else {
                    self.remember_available_models(token, slugs);
                }
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "official AvailableModels fetch failed");
                self.seed_from_persisted_catalog(token, byok_hashes);
            }
            Err(_) => {
                tracing::warn!("official AvailableModels fetch timed out");
                self.seed_from_persisted_catalog(token, byok_hashes);
            }
        }
        self.get(token)
    }

    pub(crate) fn seed_from_persisted_catalog(
        &self,
        token: TokenKey,
        byok_hashes: &HashSet<String>,
    ) {
        if self.has_fresh_available(token) {
            return;
        }
        let Some((payload, age)) = self.cached_available_models_payload_with_age(token) else {
            return;
        };
        if let Ok(slugs) = slugs_from_available_models_payload(&payload, byok_hashes) {
            self.remember_available_models_with_age(token, slugs, age);
        }
    }
}

impl Default for OfficialCatalog {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModelsView {
    #[prost(string, repeated, tag = "1")]
    model_names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    models: Vec<AvailableModelView>,
    #[prost(map = "string, message", tag = "16")]
    subagent_model_configs: HashMap<String, FeatureModelConfigView>,
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModelView {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bool, tag = "2")]
    default_on: bool,
    #[prost(bool, optional, tag = "4")]
    is_chat_only: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    supports_agent: Option<bool>,
    #[prost(int32, optional, tag = "6")]
    degradation_status: Option<i32>,
    #[prost(message, repeated, tag = "30")]
    variants: Vec<VariantView>,
    #[prost(bool, optional, tag = "35")]
    is_hidden: Option<bool>,
    #[prost(string, repeated, tag = "36")]
    legacy_slugs: Vec<String>,
    #[prost(string, repeated, tag = "37")]
    id_aliases: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
struct VariantView {
    #[prost(string, optional, tag = "11")]
    legacy_slug: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct FeatureModelConfigView {
    #[prost(string, tag = "1")]
    default_model: String,
    #[prost(string, repeated, tag = "2")]
    fallback_models: Vec<String>,
    #[prost(string, repeated, tag = "3")]
    best_of_n_default_models: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
struct UsableModelsView {
    #[prost(message, repeated, tag = "1")]
    models: Vec<UsableModelView>,
}

#[derive(Clone, PartialEq, Message)]
struct UsableModelView {
    #[prost(string, tag = "1")]
    model_id: String,
}

fn decode_available_models(payload: &[u8]) -> Result<AvailableModelsView> {
    AvailableModelsView::decode(payload).map_err(Error::from)
}

pub(crate) fn has_official_models(payload: &[u8]) -> bool {
    decode_available_models(payload).is_ok_and(|view| !view.models.is_empty())
}

pub(crate) fn has_usable_models(payload: &[u8]) -> bool {
    UsableModelsView::decode(payload)
        .is_ok_and(|view| view.models.iter().any(|model| !model.model_id.is_empty()))
}

pub(crate) fn has_official_models_json(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|root| {
            root.get("models")?
                .as_array()
                .map(|items| !items.is_empty())
        })
        .unwrap_or(false)
}

pub(crate) fn slugs_from_available_models_json(
    body: &[u8],
    byok_hashes: &HashSet<String>,
) -> Vec<OfficialSlug> {
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let mut slugs = HashSet::new();
    if let Some(models) = root.get("models").and_then(serde_json::Value::as_array) {
        for model in models {
            if model.get("isChatOnly").and_then(serde_json::Value::as_bool) == Some(true)
                || model.get("isHidden").and_then(serde_json::Value::as_bool) == Some(true)
                || model
                    .get("degradationStatus")
                    .and_then(serde_json::Value::as_i64)
                    == Some(2)
                || model
                    .get("supportsAgent")
                    .and_then(serde_json::Value::as_bool)
                    == Some(false)
            {
                continue;
            }
            if let Some(name) = model.get("name").and_then(serde_json::Value::as_str) {
                slugs.insert(name.to_owned());
            }
            for key in ["legacySlugs", "idAliases"] {
                if let Some(items) = model.get(key).and_then(serde_json::Value::as_array) {
                    for item in items.iter().filter_map(serde_json::Value::as_str) {
                        slugs.insert(item.to_owned());
                    }
                }
            }
            if let Some(variants) = model.get("variants").and_then(serde_json::Value::as_array) {
                for variant in variants {
                    if let Some(legacy) = variant
                        .get("legacySlug")
                        .and_then(serde_json::Value::as_str)
                    {
                        slugs.insert(legacy.to_owned());
                    }
                }
            }
        }
    }
    if let Some(configs) = root
        .get("subagentModelConfigs")
        .and_then(serde_json::Value::as_object)
    {
        for config in configs.values() {
            if let Some(default_model) = config
                .get("defaultModel")
                .and_then(serde_json::Value::as_str)
            {
                slugs.insert(default_model.to_owned());
            }
            for key in ["fallbackModels", "bestOfNDefaultModels"] {
                if let Some(items) = config.get(key).and_then(serde_json::Value::as_array) {
                    for item in items.iter().filter_map(serde_json::Value::as_str) {
                        slugs.insert(item.to_owned());
                    }
                }
            }
        }
    }
    finalize_official_slugs(slugs, byok_hashes)
}

fn evict_cached_catalog(
    slot: &Mutex<Option<DisplayCatalog>>,
    path: Option<&Path>,
    matches: impl Fn(&DisplayCatalog) -> bool,
) {
    let mut cached = slot.lock();
    let memory_matched = cached.as_ref().is_some_and(&matches);
    if memory_matched {
        *cached = None;
    }
    let Some(path) = path else {
        return;
    };
    let disk_matched = memory_matched
        || read_catalog(path)
            .ok()
            .flatten()
            .and_then(|body| DisplayCatalog::decode(body).ok())
            .is_some_and(|snapshot| matches(&snapshot));
    if disk_matched
        && let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            %error,
            path = %path.display(),
            "failed to remove revoked Cursor catalog cache"
        );
    }
}

fn read_catalog(path: &Path) -> std::io::Result<Option<Bytes>> {
    match std::fs::File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(display::MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)?;
            let fits = u64::try_from(bytes.len()).is_ok_and(|len| len <= display::MAX_FILE_BYTES);
            Ok((!bytes.is_empty() && fits).then(|| Bytes::from(bytes)))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_catalog(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Cursor catalog cache path has no parent directory",
        )
    })?;
    std::fs::create_dir_all(parent)?;
    let temporary = temporary_catalog_path(path);
    std::fs::write(&temporary, body)?;
    std::fs::rename(&temporary, path)
}

/// Concurrent catalog refreshes each need their own temporary file; a shared
/// `.tmp` name lets one writer publish another writer's half-written body.
fn temporary_catalog_path(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        CATALOG_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

pub(crate) fn slugs_from_available_models_payload(
    payload: &[u8],
    byok_hashes: &HashSet<String>,
) -> Result<Vec<OfficialSlug>> {
    let view = decode_available_models(payload)?;
    Ok(filter_official_slugs(&view, byok_hashes))
}

fn filter_official_slugs(
    view: &AvailableModelsView,
    byok_hashes: &HashSet<String>,
) -> Vec<OfficialSlug> {
    let mut slugs = HashSet::new();
    for model in &view.models {
        if model.is_chat_only == Some(true)
            || model.is_hidden == Some(true)
            || model.degradation_status == Some(2)
            || model.supports_agent == Some(false)
        {
            continue;
        }
        slugs.insert(model.name.clone());
        slugs.extend(model.legacy_slugs.iter().cloned());
        slugs.extend(model.id_aliases.iter().cloned());
        for variant in &model.variants {
            if let Some(legacy) = &variant.legacy_slug {
                slugs.insert(legacy.clone());
            }
        }
    }
    for config in view.subagent_model_configs.values() {
        slugs.insert(config.default_model.clone());
        slugs.extend(config.fallback_models.iter().cloned());
        slugs.extend(config.best_of_n_default_models.iter().cloned());
    }
    finalize_official_slugs(slugs, byok_hashes)
}

fn finalize_official_slugs(
    mut slugs: HashSet<String>,
    byok_hashes: &HashSet<String>,
) -> Vec<OfficialSlug> {
    slugs.retain(|slug| !slug.is_empty() && slug != "default" && !byok_hashes.contains(slug));
    let mut ordered = slugs.into_iter().collect::<Vec<_>>();
    ordered.sort();
    ordered
        .into_iter()
        .map(|slug| OfficialSlug {
            slug,
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: Vec::new(),
        })
        .collect()
}

async fn fetch_available_models(
    proxy: &CursorProxy,
    headers: &HeaderMap,
) -> Result<AvailableModelsView> {
    static CONNECT_PROTOCOL_VERSION: axum::http::HeaderName =
        axum::http::HeaderName::from_static("connect-protocol-version");
    static CONNECT_ACCEPT_ENCODING: axum::http::HeaderName =
        axum::http::HeaderName::from_static("connect-accept-encoding");
    let mut request_headers = HeaderMap::new();
    for name in [header::AUTHORIZATION, header::COOKIE] {
        for value in headers.get_all(&name) {
            request_headers.append(&name, value.clone());
        }
    }
    if let Some(value) = headers.get(&CONNECT_PROTOCOL_VERSION) {
        request_headers.insert(CONNECT_PROTOCOL_VERSION.clone(), value.clone());
    }
    request_headers.insert(
        CONNECT_ACCEPT_ENCODING.clone(),
        HeaderValue::from_static("identity"),
    );
    request_headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    request_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    let mut request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/aiserver.v1.AiService/AvailableModels")
        .body(Body::empty())
        .map_err(|error| Error::Protocol(error.to_string()))?;
    *request.headers_mut() = request_headers;
    let upstream = proxy::forward_buffered(proxy, request).await?;
    if !upstream.status.is_success() {
        return Err(Error::Protocol(format!(
            "AvailableModels upstream status {}",
            upstream.status
        )));
    }
    let (_, payload) = unwrap_unary_payload(&upstream.body, MAX_FETCH_CATALOG_BYTES)?;
    decode_available_models(&payload)
}

fn is_volatile_cdn_cookie(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "__cf_bm"
            | "cf_clearance"
            | "__cfduid"
            | "__cflb"
            | "__cfruid"
            | "_cfuvid"
            | "cf_ob_info"
            | "cf_use_ob"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_view() -> AvailableModelsView {
        AvailableModelsView {
            model_names: vec!["m1".into()],
            models: vec![
                AvailableModelView {
                    name: "gpt-official".into(),
                    default_on: true,
                    is_chat_only: Some(false),
                    supports_agent: Some(true),
                    degradation_status: None,
                    variants: vec![VariantView {
                        legacy_slug: Some("cursor-gpt-variant".into()),
                    }],
                    is_hidden: Some(false),
                    legacy_slugs: vec!["legacy-gpt".into()],
                    id_aliases: vec![],
                },
                AvailableModelView {
                    name: "hidden".into(),
                    default_on: false,
                    is_chat_only: None,
                    supports_agent: None,
                    degradation_status: None,
                    variants: vec![],
                    is_hidden: Some(true),
                    legacy_slugs: vec![],
                    id_aliases: vec![],
                },
                AvailableModelView {
                    name: "chat-only".into(),
                    default_on: false,
                    is_chat_only: Some(true),
                    supports_agent: None,
                    degradation_status: None,
                    variants: vec![],
                    is_hidden: None,
                    legacy_slugs: vec![],
                    id_aliases: vec![],
                },
                AvailableModelView {
                    name: "disabled".into(),
                    default_on: false,
                    is_chat_only: None,
                    supports_agent: None,
                    degradation_status: Some(2),
                    variants: vec![],
                    is_hidden: None,
                    legacy_slugs: vec![],
                    id_aliases: vec![],
                },
            ],
            subagent_model_configs: HashMap::from([(
                "explore".into(),
                FeatureModelConfigView {
                    default_model: "explore-default".into(),
                    fallback_models: vec!["explore-fallback".into()],
                    best_of_n_default_models: vec![],
                },
            )]),
        }
    }

    #[test]
    fn filters_unusable_models_and_collects_slugs() {
        let byok = HashSet::new();
        let slugs = filter_official_slugs(&sample_view(), &byok);
        let names: Vec<&str> = slugs.iter().map(|slug| slug.slug.as_str()).collect();
        assert!(names.contains(&"gpt-official"));
        assert!(names.contains(&"legacy-gpt"));
        assert!(names.contains(&"cursor-gpt-variant"));
        assert!(names.contains(&"explore-default"));
        assert!(names.contains(&"explore-fallback"));
        assert!(!names.contains(&"hidden"));
        assert!(!names.contains(&"chat-only"));
        assert!(!names.contains(&"disabled"));
    }

    #[test]
    fn persists_reloads_and_evicts_token_scoped_available_and_usable_catalogs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache").join("cursor-available-models.pb");
        let token_a = [1_u8; 32];
        let token_b = [2_u8; 32];
        let available_bytes = sample_view().encode_to_vec();
        let usable_bytes = UsableModelsView {
            models: vec![UsableModelView {
                model_id: "claude-4.5-opus".into(),
            }],
        }
        .encode_to_vec();

        let writer = OfficialCatalog::with_cache_path(Some(path.clone()));
        writer.remember_available_models_payload(token_a, &available_bytes);
        writer.remember_usable_models_payload(token_a, &usable_bytes);

        let reader = OfficialCatalog::with_cache_path(Some(path.clone()));
        assert_eq!(
            reader.cached_available_models_payload(token_a).unwrap(),
            available_bytes
        );
        assert_eq!(
            reader.cached_usable_models_payload(token_a).unwrap(),
            usable_bytes
        );
        assert!(reader.cached_available_models_payload(token_b).is_none());
        assert!(reader.cached_usable_models_payload(token_b).is_none());

        reader.forget_token(token_a);
        assert!(reader.cached_available_models_payload(token_a).is_none());
        assert!(reader.cached_usable_models_payload(token_a).is_none());
        assert!(!path.exists());
    }

    #[test]
    fn token_key_ignores_volatile_cloudflare_cookies() {
        let mut h1 = HeaderMap::new();
        h1.insert(
            header::COOKIE,
            HeaderValue::from_static("WorkosCursorSessionToken=abc; __cf_bm=111"),
        );
        let mut h2 = HeaderMap::new();
        h2.insert(
            header::COOKIE,
            HeaderValue::from_static("WorkosCursorSessionToken=abc; __cf_bm=222"),
        );
        assert_eq!(
            OfficialCatalog::token_key(&h1),
            OfficialCatalog::token_key(&h2)
        );
    }

    #[test]
    fn json_catalog_import_handles_empty_type_anomalies_and_slug_filtering() {
        let byok = HashSet::from([String::from("byok-id")]);
        for body in [
            b"".as_slice(),
            b"{bad",
            b"{}",
            br#"{"models":[]}"#,
            br#"["x"]"#,
            br#"{"models":null,"subagentModelConfigs":[]}"#,
            br#"{"models":"bad"}"#,
        ] {
            assert!(!has_official_models_json(body));
            assert_eq!(slugs_from_available_models_json(body, &byok).len(), 0);
        }
        let catalog = br#"{
            "models": [
                42,
                null,
                {"name":123,
                 "legacySlugs":"bad"},
                {"name":"m-main", "degradationStatus":1, "supportsAgent":true,
                 "legacySlugs":["m-leg", "m-main", "", "default", "byok-id",7,null],
                 "idAliases":["m-id", "m-leg",true],
                 "variants":[{"legacySlug":"m-var"},{"legacySlug":99},null]},
                {"name":"chat", "isChatOnly":true,
                 "legacySlugs":["chat-leak"]},
                {"name":"hid", "isHidden":true,
                 "idAliases":["hid-leak"]},
                {"name":"deg", "degradationStatus":2,
                 "variants":[{"legacySlug":"deg-leak"}]},
                {"name":"no-ag", "supportsAgent":false,
                 "legacySlugs":["no-ag-leak"]}
            ],
            "subagentModelConfigs": {"bad":"x",
                 "exp":{"defaultModel":"m-main","fallbackModels":["sub-fb","",42],"bestOfNDefaultModels":["sub-bon","default","byok-id"]}}
        }"#;
        assert!(has_official_models_json(catalog));
        let slugs = slugs_from_available_models_json(catalog, &byok);
        let names: Vec<&str> = slugs.iter().map(|item| item.slug.as_str()).collect();
        let expected = ["m-id", "m-leg", "m-main", "m-var", "sub-bon", "sub-fb"];
        assert_eq!(names, expected);
        assert!(slugs.iter().all(|item| {
            item.advertised && item.valid && !item.blocked && item.legacy_aliases.is_empty()
        }));
    }

    #[test]
    fn binary_catalog_import_handles_empty_corrupt_and_slug_filtering() {
        let byok = HashSet::from([String::from("byok-id")]);
        let names_only = AvailableModelsView {
            model_names: vec!["only-name".into()],
            ..Default::default()
        }
        .encode_to_vec();
        assert!(!has_official_models(b"\xff\xff\xff"));
        assert!(slugs_from_available_models_payload(b"\xff\xff\xff", &byok).is_err());
        for empty in [b"".as_slice(), &names_only] {
            assert!(!has_official_models(empty));
            let parsed = slugs_from_available_models_payload(empty, &byok).unwrap();
            assert_eq!(parsed.len(), 0);
        }
        let mut usable = UsableModelsView {
            models: vec![UsableModelView::default()],
        };
        assert!(!has_usable_models(b"") && !has_usable_models(b"\xff\xff\xff"));
        assert!(!has_usable_models(&usable.encode_to_vec()));
        usable.models.push(UsableModelView {
            model_id: "m1".into(),
        });
        assert!(has_usable_models(&usable.encode_to_vec()));
        let strs = |xs: &[&str]| xs.iter().copied().map(str::to_owned).collect::<Vec<_>>();
        let mut view = sample_view();
        let main = &mut view.models[0];
        main.degradation_status = Some(1);
        main.id_aliases = strs(&["alias-gpt", "gpt-official", "", "default", "byok-id"]);
        view.models.push(AvailableModelView {
            name: "no-agent".into(),
            supports_agent: Some(false),
            legacy_slugs: strs(&["no-ag-leg"]),
            id_aliases: strs(&["no-ag-id"]),
            variants: vec![VariantView {
                legacy_slug: Some("no-ag-var".into()),
            }],
            ..Default::default()
        });
        let explore = view.subagent_model_configs.get_mut("explore").unwrap();
        explore.best_of_n_default_models = strs(&["best-n", "explore-default", "byok-id"]);
        let payload = view.encode_to_vec();
        assert!(has_official_models(&payload));
        let slugs = slugs_from_available_models_payload(&payload, &byok).unwrap();
        let names: Vec<&str> = slugs.iter().map(|item| item.slug.as_str()).collect();
        assert_eq!(
            names,
            [
                "alias-gpt",
                "best-n",
                "cursor-gpt-variant",
                "explore-default",
                "explore-fallback",
                "gpt-official",
                "legacy-gpt"
            ]
        );
    }
}
