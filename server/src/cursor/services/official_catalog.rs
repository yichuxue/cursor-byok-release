//! Caches official Cursor subagent model slugs per auth token.

mod display;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, HeaderValue, Request},
};
use parking_lot::Mutex;
use prost::Message;
use sha2::{Digest, Sha256};

use self::display::DisplayCatalog;
use crate::{
    api::cursor::proxy::{self, CursorProxy},
    cursor::protocol::proto::inference as pb,
    Error, Result,
};

pub type TokenKey = [u8; 32];

const CATALOG_TTL: Duration = Duration::from_secs(30 * 60);
const FETCH_TIMEOUT: Duration = Duration::from_millis(2_500);
static CATALOG_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfficialSlug {
    pub slug: String,
    pub advertised: bool,
    pub valid: bool,
    pub blocked: bool,
    pub legacy_aliases: Vec<String>,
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
pub struct OfficialCatalog {
    buckets: Arc<Mutex<HashMap<TokenKey, Bucket>>>,
    cached_available_models: Arc<Mutex<Option<DisplayCatalog>>>,
    cached_usable_models: Arc<Mutex<Option<DisplayCatalog>>>,
    cache_path: Option<PathBuf>,
    usable_cache_path: Option<PathBuf>,
}

impl OfficialCatalog {
    pub fn new() -> Self {
        Self::with_cache_path(None)
    }

    pub fn with_cache_path(cache_path: Option<PathBuf>) -> Self {
        let usable_cache_path = cache_path
            .as_ref()
            .map(|path| path.with_file_name("cursor-usable-models.pb"));
        Self {
            buckets: Arc::new(Mutex::new(HashMap::new())),
            cached_available_models: Arc::new(Mutex::new(None)),
            cached_usable_models: Arc::new(Mutex::new(None)),
            cache_path,
            usable_cache_path,
        }
    }

    /// Evicts cached official catalogs belonging to a token after an explicit
    /// upstream auth rejection (401/403) so later transient errors cannot replay
    /// subscription models for revoked credentials.
    pub fn forget_token(&self, token: TokenKey) {
        self.buckets.lock().remove(&token);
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
    pub fn remember_usable_models_payload(&self, token: TokenKey, payload: &[u8]) {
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

    pub fn cached_usable_models_payload(&self, token: TokenKey) -> Option<Bytes> {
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
    pub fn remember_available_models_payload(&self, token: TokenKey, payload: &[u8]) {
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

    pub fn cached_available_models_payload(&self, token: TokenKey) -> Option<Bytes> {
        self.cached_available_models_payload_with_age(token)
            .map(|(payload, _)| payload)
    }

    pub fn cached_available_models_payload_with_age(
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

    pub fn token_key(headers: &HeaderMap) -> TokenKey {
        let auth_values = headers
            .get_all(header::AUTHORIZATION)
            .iter()
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if !auth_values.is_empty() {
            let mut digest = Sha256::new();
            for value in auth_values {
                digest.update(header::AUTHORIZATION.as_str());
                digest.update((value.len() as u64).to_be_bytes());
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
            digest.update((cookie.len() as u64).to_be_bytes());
            digest.update(cookie);
        }
        digest.finalize().into()
    }

    pub fn get(&self, token: TokenKey) -> Vec<OfficialSlug> {
        let guard = self.buckets.lock();
        guard.get(&token).map(Bucket::merged).unwrap_or_default()
    }

    pub fn has_fresh_available(&self, token: TokenKey) -> bool {
        self.buckets
            .lock()
            .get(&token)
            .is_some_and(Bucket::has_fresh_available)
    }

    pub fn slug_set(&self, token: TokenKey) -> HashSet<String> {
        self.get(token)
            .into_iter()
            .flat_map(|model| std::iter::once(model.slug).chain(model.legacy_aliases.clone()))
            .collect()
    }

    pub fn is_official_slug(&self, token: TokenKey, slug: &str) -> bool {
        if slug.is_empty() {
            return false;
        }
        self.get(token).iter().any(|model| {
            model.slug == slug || model.legacy_aliases.iter().any(|alias| alias == slug)
        })
    }

    pub fn remember_available_models(&self, token: TokenKey, models: Vec<OfficialSlug>) {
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

    pub fn remember_run_ready(&self, token: TokenKey, models: Vec<OfficialSlug>) {
        let mut guard = self.buckets.lock();
        guard.entry(token).or_default().run_ready = Some(TimedSlugs {
            models,
            fetched_at: Instant::now(),
        });
    }

    pub fn harvest_run_ready(&self, token: TokenKey, ready: &pb::RunInferenceRunReady) {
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

    pub async fn get_or_fetch(
        &self,
        token: TokenKey,
        headers: &HeaderMap,
        proxy: &CursorProxy,
        byok_hashes: &HashSet<String>,
    ) -> Vec<OfficialSlug> {
        let cached = self.get(token);
        if !cached.is_empty() {
            return cached;
        }
        self.fetch_available(token, headers, proxy, byok_hashes)
            .await
    }

    pub async fn fetch_available(
        &self,
        token: TokenKey,
        headers: &HeaderMap,
        proxy: &CursorProxy,
        byok_hashes: &HashSet<String>,
    ) -> Vec<OfficialSlug> {
        match tokio::time::timeout(FETCH_TIMEOUT, fetch_available_models(proxy, headers)).await {
            Ok(Ok(models)) => {
                let slugs = filter_official_slugs(&models, byok_hashes);
                if !slugs.is_empty() {
                    self.remember_available_models(token, slugs);
                } else {
                    tracing::warn!("official AvailableModels returned no usable models");
                    self.seed_from_persisted_catalog(token, byok_hashes);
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

pub fn has_official_models(payload: &[u8]) -> bool {
    decode_available_models(payload).is_ok_and(|view| !view.models.is_empty())
}

pub fn has_usable_models(payload: &[u8]) -> bool {
    UsableModelsView::decode(payload)
        .is_ok_and(|view| view.models.iter().any(|model| !model.model_id.is_empty()))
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
    if disk_matched {
        if let Err(error) = std::fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "failed to remove revoked Cursor catalog cache"
                );
            }
        }
    }
}

fn read_catalog(path: &Path) -> std::io::Result<Option<Bytes>> {
    use std::io::Read;
    match std::fs::File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(display::MAX_FILE_BYTES + 1)
                .read_to_end(&mut bytes)?;
            Ok(
                (!bytes.is_empty() && bytes.len() as u64 <= display::MAX_FILE_BYTES)
                    .then(|| Bytes::from(bytes)),
            )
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

pub fn slugs_from_available_models_payload(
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
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri("/aiserver.v1.AiService/AvailableModels")
        .body(Body::empty())
        .map_err(|error| Error::Protocol(error.to_string()))?;
    let mut request = request;
    *request.headers_mut() = request_headers;
    let upstream = proxy::forward_buffered(proxy, request).await?;
    if !upstream.status.is_success() {
        return Err(Error::Protocol(format!(
            "AvailableModels upstream status {}",
            upstream.status
        )));
    }
    let payload = unary_payload(&upstream.body)?;
    decode_available_models(payload)
}

fn unary_payload(body: &Bytes) -> Result<&[u8]> {
    if body.len() >= 5 {
        let flags = body[0];
        let length = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        if flags == 0 && length == body.len() - 5 {
            return Ok(&body[5..]);
        }
    }
    Ok(body)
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
        let names = slugs
            .iter()
            .map(|slug| slug.slug.as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"gpt-official"));
        assert!(names.contains(&"legacy-gpt"));
        assert!(names.contains(&"cursor-gpt-variant"));
        assert!(names.contains(&"explore-default"));
        assert!(!names.contains(&"hidden"));
        assert!(!names.contains(&"chat-only"));
        assert!(!names.contains(&"disabled"));
    }

    #[test]
    fn run_ready_harvest_merges_with_available_models_without_erasing_base_slugs() {
        let catalog = OfficialCatalog::new();
        let token = [7u8; 32];
        catalog.remember_available_models(
            token,
            vec![
                OfficialSlug {
                    slug: "grok-4.7".into(),
                    advertised: true,
                    valid: true,
                    blocked: false,
                    legacy_aliases: vec![],
                },
                OfficialSlug {
                    slug: "grok-4.7-high".into(),
                    advertised: true,
                    valid: true,
                    blocked: false,
                    legacy_aliases: vec!["grok-high-alias".into()],
                },
            ],
        );
        // Cursor RunReady only ships expanded variant slugs and omits top-level base model IDs.
        catalog.remember_run_ready(
            token,
            vec![OfficialSlug {
                slug: "grok-4.7-high".into(),
                advertised: false,
                valid: true,
                blocked: false,
                legacy_aliases: vec!["runtime-alias".into()],
            }],
        );
        let merged = catalog.get(token);
        assert!(catalog.is_official_slug(token, "grok-4.7"));
        assert!(catalog.is_official_slug(token, "grok-4.7-high"));
        assert!(catalog.is_official_slug(token, "runtime-alias"));
        assert!(catalog.is_official_slug(token, "grok-high-alias"));
        let variant = merged
            .iter()
            .find(|slug| slug.slug == "grok-4.7-high")
            .unwrap();
        assert!(
            !variant.advertised,
            "RunReady policy metadata takes precedence on overlapping slugs"
        );

        // Refreshing AvailableModels updates base slugs without erasing fresh RunReady policies.
        catalog.remember_available_models(
            token,
            vec![OfficialSlug {
                slug: "grok-4.8".into(),
                advertised: true,
                valid: true,
                blocked: false,
                legacy_aliases: vec![],
            }],
        );
        assert!(catalog.is_official_slug(token, "grok-4.8"));
        assert!(catalog.is_official_slug(token, "grok-4.7-high"));
        assert!(!catalog.is_official_slug(token, "grok-4.7"));

        // Expiring both layers empties the bucket and lets a fresh AvailableModels snapshot take over.
        {
            let mut buckets = catalog.buckets.lock();
            let bucket = buckets.get_mut(&token).unwrap();
            bucket.available.as_mut().unwrap().fetched_at -= CATALOG_TTL;
            bucket.run_ready.as_mut().unwrap().fetched_at -= CATALOG_TTL;
        }
        assert!(catalog.get(token).is_empty());
        assert!(!catalog.has_fresh_available(token));
        let fresh = filter_official_slugs(&sample_view(), &HashSet::new());
        catalog.remember_available_models(token, fresh.clone());
        assert_eq!(catalog.get(token), fresh);
    }

    #[test]
    fn cookie_only_directories_are_distinct_from_each_other_and_anonymous_requests() {
        let mut first = HeaderMap::new();
        first.insert(header::COOKIE, HeaderValue::from_static("fixture=one"));
        let mut second = first.clone();
        second.append(header::COOKIE, HeaderValue::from_static("other=two"));
        let first_key = OfficialCatalog::token_key(&first);
        assert_ne!(first_key, OfficialCatalog::token_key(&HeaderMap::new()));
        assert_ne!(first_key, OfficialCatalog::token_key(&second));
        let mut auth = HeaderMap::new();
        auth.insert(header::AUTHORIZATION, first[header::COOKIE].clone());
        assert_ne!(first_key, OfficialCatalog::token_key(&auth));
    }

    #[test]
    fn authorization_ignores_cookies_and_cookie_only_skips_volatile_cdn_cookies() {
        let mut auth_a = HeaderMap::new();
        auth_a.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer jwt-1"),
        );
        auth_a.insert(
            header::COOKIE,
            HeaderValue::from_static("__cf_bm=aaa; session=x"),
        );
        let mut auth_b = HeaderMap::new();
        auth_b.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer jwt-1"),
        );
        auth_b.insert(
            header::COOKIE,
            HeaderValue::from_static("__cf_bm=bbb; cf_clearance=ccc; other=y"),
        );
        let mut auth_only = HeaderMap::new();
        auth_only.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer jwt-1"),
        );
        assert_eq!(
            OfficialCatalog::token_key(&auth_a),
            OfficialCatalog::token_key(&auth_b)
        );
        assert_eq!(
            OfficialCatalog::token_key(&auth_a),
            OfficialCatalog::token_key(&auth_only)
        );

        let mut cookie_a = HeaderMap::new();
        cookie_a.insert(
            header::COOKIE,
            HeaderValue::from_static("WorkosCursorSessionToken=tok; __cf_bm=v1; cf_clearance=c1"),
        );
        let mut cookie_b = HeaderMap::new();
        cookie_b.insert(
            header::COOKIE,
            HeaderValue::from_static("WorkosCursorSessionToken=tok; __cf_bm=v2"),
        );
        assert_eq!(
            OfficialCatalog::token_key(&cookie_a),
            OfficialCatalog::token_key(&cookie_b)
        );

        let mut cdn_only = HeaderMap::new();
        cdn_only.insert(
            header::COOKIE,
            HeaderValue::from_static("__cf_bm=v1; cf_clearance=c1"),
        );
        assert_eq!(OfficialCatalog::token_key(&cdn_only), [0; 32]);
    }

    #[test]
    fn different_tokens_do_not_share_buckets() {
        let catalog = OfficialCatalog::new();
        catalog.remember_available_models(
            [1u8; 32],
            vec![OfficialSlug {
                slug: "one".into(),
                advertised: true,
                valid: true,
                blocked: false,
                legacy_aliases: vec![],
            }],
        );
        assert!(catalog.get([2u8; 32]).is_empty());
    }

    #[test]
    fn persisted_official_catalog_round_trips_across_restarts() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join("cache")
            .join("cursor-available-models.pb");
        let payload = sample_view().encode_to_vec();

        let writer = OfficialCatalog::with_cache_path(Some(path.clone()));
        let token = [1; 32];
        writer.remember_available_models_payload(token, &payload);

        let reader = OfficialCatalog::with_cache_path(Some(path.clone()));
        assert!(reader.cached_available_models_payload([2; 32]).is_none());
        assert_eq!(
            reader.cached_available_models_payload(token).as_deref(),
            Some(payload.as_slice())
        );
        let mut corrupted = std::fs::read(&path).unwrap();
        *corrupted.last_mut().unwrap() ^= 1;
        for data in [corrupted, payload] {
            std::fs::write(&path, data).unwrap();
            let restarted = OfficialCatalog::with_cache_path(Some(path.clone()));
            assert!(restarted.cached_available_models_payload(token).is_none());
        }
    }

    #[test]
    fn catalog_temporary_paths_are_unique() {
        let path = Path::new("/tmp/catalog.pb");
        let first = temporary_catalog_path(path);
        let second = temporary_catalog_path(path);
        assert_ne!(first, second);
        assert!(first
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(&std::process::id().to_string())));
    }

    #[test]
    fn missing_or_empty_persisted_catalog_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            read_catalog(&directory.path().join("missing.pb")).unwrap(),
            None
        );
        let empty = directory.path().join("empty.pb");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(read_catalog(&empty).unwrap(), None);
    }

    #[tokio::test]
    async fn empty_200_available_models_falls_back_to_persisted_catalog_without_poisoning_freshness(
    ) {
        use axum::{http::StatusCode, routing::post, Router};

        let directory = tempfile::tempdir().unwrap();
        let store = crate::store::Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("official-empty.db").display()
        ))
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                "/aiserver.v1.AiService/AvailableModels",
                post(|| async { (StatusCode::OK, Vec::<u8>::new()) }),
            );
            axum::serve(listener, app).await.unwrap();
        });
        let proxy = CursorProxy::with_upstream(
            crate::network::NetworkClients::new(store.clone()),
            upstream_url,
        );
        let token = [11u8; 32];

        // Without a persisted catalog, an empty HTTP 200 response must not poison freshness.
        let uncached = OfficialCatalog::new();
        let empty_slugs = uncached
            .fetch_available(token, &HeaderMap::new(), &proxy, &HashSet::new())
            .await;
        assert!(empty_slugs.is_empty());
        assert!(!uncached.has_fresh_available(token));
        uncached.remember_available_models(token, Vec::new());
        assert!(!uncached.has_fresh_available(token));

        // With a valid persisted catalog, an empty HTTP 200 falls back to the persisted snapshot.
        let cache_path = directory
            .path()
            .join("cache")
            .join("cursor-available-models.pb");
        let writer = OfficialCatalog::with_cache_path(Some(cache_path.clone()));
        writer.remember_available_models_payload(token, &sample_view().encode_to_vec());

        let reader = OfficialCatalog::with_cache_path(Some(cache_path));
        let seeded = reader
            .fetch_available(token, &HeaderMap::new(), &proxy, &HashSet::new())
            .await;
        assert!(seeded.iter().any(|slug| slug.slug == "gpt-official"));
        assert!(reader.has_fresh_available(token));
        assert!(reader.is_official_slug(token, "gpt-official"));

        server.abort();
        store.close().await;
    }

    #[test]
    fn single_layer_expiry_keeps_the_other_fresh_layer() {
        let catalog = OfficialCatalog::new();
        let token = [9u8; 32];
        let slug = |name: &str| OfficialSlug {
            slug: name.into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec![],
        };
        catalog.remember_available_models(token, vec![slug("available-only")]);
        catalog.remember_run_ready(token, vec![slug("run-ready-only")]);

        // Expire only `available`: `run_ready` remains active while `has_fresh_available` flips false.
        {
            let mut buckets = catalog.buckets.lock();
            buckets
                .get_mut(&token)
                .unwrap()
                .available
                .as_mut()
                .unwrap()
                .fetched_at -= CATALOG_TTL;
        }
        assert!(!catalog.has_fresh_available(token));
        assert!(!catalog.is_official_slug(token, "available-only"));
        assert!(catalog.is_official_slug(token, "run-ready-only"));

        // Refresh `available`, then expire only `run_ready`: `available` stays fresh and active.
        catalog.remember_available_models(token, vec![slug("available-only")]);
        {
            let mut buckets = catalog.buckets.lock();
            buckets
                .get_mut(&token)
                .unwrap()
                .run_ready
                .as_mut()
                .unwrap()
                .fetched_at -= CATALOG_TTL;
        }
        assert!(catalog.has_fresh_available(token));
        assert!(catalog.is_official_slug(token, "available-only"));
        assert!(!catalog.is_official_slug(token, "run-ready-only"));
    }

    #[test]
    fn seed_from_persisted_catalog_preserves_remaining_ttl() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join("cache")
            .join("cursor-available-models.pb");
        let token = [12u8; 32];
        let payload = sample_view().encode_to_vec();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let age_secs = 600;
        let aged = DisplayCatalog::capture_at(token, &payload, now_secs - age_secs).unwrap();
        write_catalog(&path, &aged.encode_to_vec()).unwrap();

        let catalog = OfficialCatalog::with_cache_path(Some(path.clone()));
        catalog.seed_from_persisted_catalog(token, &HashSet::new());
        assert!(catalog.has_fresh_available(token));
        assert!(catalog.is_official_slug(token, "gpt-official"));
        let elapsed = catalog
            .buckets
            .lock()
            .get(&token)
            .and_then(|bucket| bucket.available.as_ref())
            .unwrap()
            .fetched_at
            .elapsed();
        assert!(
            elapsed >= Duration::from_secs(age_secs - 5) && elapsed < CATALOG_TTL,
            "expected seeded fetched_at to preserve persisted age (~{age_secs}s), got {elapsed:?}"
        );

        // An expired persisted catalog must not seed `buckets.available`.
        let expired =
            DisplayCatalog::capture_at(token, &payload, now_secs - CATALOG_TTL.as_secs() - 10)
                .unwrap();
        write_catalog(&path, &expired.encode_to_vec()).unwrap();
        let restarted = OfficialCatalog::with_cache_path(Some(path));
        restarted.seed_from_persisted_catalog(token, &HashSet::new());
        assert!(!restarted.has_fresh_available(token));
        assert!(restarted.get(token).is_empty());
    }

    #[test]
    fn merged_deduplicates_run_ready_legacy_aliases_against_available_models() {
        let catalog = OfficialCatalog::new();
        let token = [8u8; 32];
        catalog.remember_run_ready(
            token,
            vec![
                OfficialSlug {
                    slug: "blocked-model".into(),
                    advertised: false,
                    valid: true,
                    blocked: true,
                    legacy_aliases: vec!["blocked-alias-1".into()],
                },
                // Duplicate primary slug in `run_ready` merges its aliases into the first policy.
                OfficialSlug {
                    slug: "blocked-model".into(),
                    advertised: true,
                    valid: true,
                    blocked: false,
                    legacy_aliases: vec!["blocked-alias-2".into()],
                },
            ],
        );
        catalog.remember_available_models(
            token,
            vec![
                OfficialSlug {
                    slug: "blocked-alias-1".into(),
                    advertised: true,
                    valid: true,
                    blocked: false,
                    legacy_aliases: vec![],
                },
                OfficialSlug {
                    slug: "blocked-alias-2".into(),
                    advertised: true,
                    valid: true,
                    blocked: false,
                    legacy_aliases: vec![],
                },
                OfficialSlug {
                    slug: "other-official".into(),
                    advertised: true,
                    valid: true,
                    blocked: false,
                    legacy_aliases: vec![],
                },
            ],
        );

        let merged = catalog.get(token);
        assert_eq!(merged.len(), 2);
        assert!(merged
            .iter()
            .all(|slug| slug.slug != "blocked-alias-1" && slug.slug != "blocked-alias-2"));
        let blocked = merged
            .iter()
            .find(|slug| slug.slug == "blocked-model")
            .unwrap();
        assert!(blocked.blocked);
        assert!(!blocked.advertised);
        assert!(blocked
            .legacy_aliases
            .iter()
            .any(|a| a == "blocked-alias-1"));
        assert!(blocked
            .legacy_aliases
            .iter()
            .any(|a| a == "blocked-alias-2"));
        assert!(catalog.is_official_slug(token, "blocked-alias-1"));
        assert!(catalog.is_official_slug(token, "blocked-alias-2"));
        assert!(catalog.is_official_slug(token, "other-official"));
    }
}
