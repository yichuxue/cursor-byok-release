//! Configures Cursor feature gates so agent-host chooses the local loop and
//! propagates local model catalog changes to Cursor's 30s Statsig poll without
//! adding upstream traffic.

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    extract::Extension,
    http::{HeaderMap, HeaderValue, Request, Response, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use prost::Message;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Error, Result,
    backend::{catalog, proxy},
    harness,
    loop_service::{
        connect_frames::{encode_connect_frame, unwrap_unary_payload},
        upstream_wire,
    },
    providers::ProviderStore,
};

pub const BOOTSTRAP_STATSIG_PATH: &str = "/aiserver.v1.AnalyticsService/BootstrapStatsig";

const MAX_STATSIG_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const STATSIG_REQUEST_LIMIT: usize = 64 * 1024;
/// Matches Cursor's native `ExperimentRefreshService.BASE_POLL_INTERVAL_MS`
/// (5 min) so 30s local polls never increase upstream `api2.cursor.sh` traffic.
const UPSTREAM_STATSIG_CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_STATSIG_CACHE_ENTRIES: usize = 32;
const CATALOG_REV_GATE: &str = "cursor_byok_catalog_rev";
/// Allowlisted dynamic config in Molten's `BootstrapStatsig` parser (`cOs`)
/// whose value object is preserved verbatim in `dynamicConfigParams` and
/// hashed by `Gda` to decide whether `evaluationChangeCount` increments.
const MOLTEN_REV_CONFIG: &str = "marketplace_listing_config";
const MOLTEN_REV_CONFIG_DEFAULT_TIMEOUT_MS: u64 = 15_000;
const MOLTEN_REV_FIELD: &str = "_cursor_byok_catalog_rev";
const REQUEST_TAG_PREVIOUS_RESPONSE_HASH: u32 = 14;
const NO_UPDATES_CONFIG_JSON: &str = r#"{"has_updates":false}"#;
const MODULE_HEADERS: [&str; 2] = [
    "x-cursor-agent-host-module-version",
    "x-cursor-agent-host-module-generation",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WireFraming {
    Raw,
    ConnectFrame,
}

impl WireFraming {
    const fn is_connect_frame(self) -> bool {
        matches!(self, Self::ConnectFrame)
    }
}

#[derive(Clone, Debug)]
struct CachedStatsig {
    token: catalog::TokenKey,
    fetched_at: Instant,
    config: Value,
    upstream_checksum: String,
    generated_at_ms: u64,
    framing: WireFraming,
    content_type: Option<HeaderValue>,
    json_envelope: Option<Map<String, Value>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChecksumScope<'a> {
    Upstream(&'a str),
    Local,
}

impl ChecksumScope<'_> {
    fn salted_checksum(self, catalog_rev: &str) -> String {
        match self {
            Self::Upstream(upstream_checksum) => {
                format!("upstream:{upstream_checksum}:byok:{catalog_rev}")
            }
            Self::Local => format!("local:byok:{catalog_rev}"),
        }
    }
}

struct RenderTarget<'a> {
    format: super::ConnectFormat,
    catalog_rev: &'a str,
    previous_response_hash: Option<&'a str>,
    framing: WireFraming,
}

#[derive(Clone, Debug)]
enum CacheLookup {
    Fresh(CachedStatsig),
    Stale(CachedStatsig),
    Miss,
}

/// In-memory 5-minute cache of upstream `BootstrapStatsig` responses so Cursor
/// can poll every 30s for local catalog updates while upstream traffic remains
/// at Cursor's native 5-minute cadence. Expired entries are retained as a stale
/// fallback on transient upstream errors so real Cursor feature gates survive
/// brief outages, and evicted on `401`/`403` auth rejections.
#[derive(Clone)]
pub(crate) struct StatsigCache {
    entries: Arc<Mutex<HashMap<[u8; 32], CachedStatsig>>>,
    ttl: Duration,
}

impl Default for StatsigCache {
    fn default() -> Self {
        Self::with_ttl(UPSTREAM_STATSIG_CACHE_TTL)
    }
}

impl StatsigCache {
    fn with_ttl(ttl: Duration) -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            ttl,
        }
    }

    fn lookup(&self, key: [u8; 32]) -> CacheLookup {
        let entries = self.entries.lock();
        let Some(cached) = entries.get(&key) else {
            return CacheLookup::Miss;
        };
        if cached.fetched_at.elapsed() < self.ttl {
            CacheLookup::Fresh(cached.clone())
        } else {
            CacheLookup::Stale(cached.clone())
        }
    }

    fn insert(&self, key: [u8; 32], entry: CachedStatsig) {
        let mut entries = self.entries.lock();
        if entries.len() >= MAX_STATSIG_CACHE_ENTRIES && !entries.contains_key(&key) {
            entries.retain(|_, existing| existing.fetched_at.elapsed() < self.ttl);
            if entries.len() >= MAX_STATSIG_CACHE_ENTRIES
                && let Some(oldest_key) = entries
                    .iter()
                    .min_by_key(|(_, existing)| existing.fetched_at)
                    .map(|(existing_key, _)| *existing_key)
            {
                entries.remove(&oldest_key);
            }
        }
        entries.insert(key, entry);
    }

    fn remove_token(&self, token: catalog::TokenKey) {
        self.entries.lock().retain(|_, entry| entry.token != token);
    }
}

fn local_baseline_ms() -> u64 {
    static BASELINE: OnceLock<u64> = OnceLock::new();
    *BASELINE
        .get_or_init(|| u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default())
}

fn statsig_cache_key(
    token: catalog::TokenKey,
    headers: &HeaderMap,
    format: super::ConnectFormat,
    body: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(token);
    hasher.update([match format {
        super::ConnectFormat::Proto => 0_u8,
        super::ConnectFormat::Json => 1_u8,
    }]);
    for name in MODULE_HEADERS {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        if let Some(value) = headers.get(name) {
            hasher.update(value.as_bytes());
        }
        hasher.update([0]);
    }
    hasher.update(body);
    hasher.finalize().into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateState {
    Enabled,
    Disabled,
}

impl GateState {
    const fn as_bool(self) -> bool {
        matches!(self, Self::Enabled)
    }

    const fn rule_id(self) -> &'static str {
        match self {
            Self::Enabled => "local_enabled",
            Self::Disabled => "local_disabled",
        }
    }
}

/// The gates Cursor and agent-host read to run turns on the local loop.
/// Each pair names a gate and the state forced for it.
const AGENT_GATES: [(&str, GateState); 5] = [
    ("nal_agent_retries", GateState::Enabled),
    ("agent_host_local_loop", GateState::Enabled),
    ("cursor_agent_host", GateState::Enabled),
    ("subagent_support_interrupt", GateState::Enabled),
    // Prevent Cursor 3.34+ from upgrading AgentService/Run to wss://api2.cursor.sh/agent/v1/run,
    // which would bypass HTTP-level routing when HTTP/2 is disabled.
    ("nal_websocket_client", GateState::Disabled),
];

#[derive(Clone, PartialEq, Message)]
struct BootstrapStatsigResponse {
    #[prost(string, tag = "1")]
    config: String,
    #[prost(uint64, tag = "2")]
    generated_at_ms: u64,
}

#[derive(Clone, Debug)]
struct ParsedStatsigRequest {
    previous_response_hash: Option<String>,
    stripped_body: Bytes,
    cache_body: Bytes,
    framing: WireFraming,
    stripped_compression: bool,
}

fn parse_statsig_request(body: Bytes, format: super::ConnectFormat) -> ParsedStatsigRequest {
    match format {
        super::ConnectFormat::Proto => parse_proto_statsig_request(body),
        super::ConnectFormat::Json => parse_json_statsig_request(body),
    }
}

fn parse_proto_statsig_request(body: Bytes) -> ParsedStatsigRequest {
    if body.is_empty() {
        return ParsedStatsigRequest {
            previous_response_hash: None,
            stripped_body: body.clone(),
            cache_body: body,
            framing: WireFraming::Raw,
            stripped_compression: false,
        };
    }
    let (framing, previous_response_hash, saw_hash_field, cache_body) = {
        let Ok((framed, payload)) = unwrap_unary_payload(&body, STATSIG_REQUEST_LIMIT) else {
            return ParsedStatsigRequest {
                previous_response_hash: None,
                stripped_body: body.clone(),
                cache_body: body,
                framing: WireFraming::Raw,
                stripped_compression: false,
            };
        };
        let framing = if framed {
            WireFraming::ConnectFrame
        } else {
            WireFraming::Raw
        };
        let Ok(fields) = upstream_wire::scan_fields(&payload) else {
            let cache_body = Bytes::copy_from_slice(&payload);
            drop(payload);
            return ParsedStatsigRequest {
                previous_response_hash: None,
                stripped_body: body,
                cache_body,
                framing,
                stripped_compression: false,
            };
        };
        let mut previous_response_hash = None;
        let mut saw_hash_field = false;
        let mut stripped_payload = Vec::with_capacity(payload.len());
        for field in fields {
            if field.number == REQUEST_TAG_PREVIOUS_RESPONSE_HASH
                && field.wire_type == upstream_wire::WIRE_LEN
            {
                saw_hash_field = true;
                previous_response_hash = std::str::from_utf8(field.value)
                    .ok()
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
                continue;
            }
            stripped_payload.extend_from_slice(field.raw);
        }
        (
            framing,
            previous_response_hash,
            saw_hash_field,
            Bytes::from(stripped_payload),
        )
    };
    if !saw_hash_field {
        return ParsedStatsigRequest {
            previous_response_hash: None,
            stripped_body: body,
            cache_body,
            framing,
            stripped_compression: false,
        };
    }
    let stripped_body = if framing.is_connect_frame() {
        match encode_connect_frame(0, &cache_body) {
            Ok(encoded) => encoded,
            Err(_) => {
                return ParsedStatsigRequest {
                    previous_response_hash: None,
                    stripped_body: body,
                    cache_body,
                    framing,
                    stripped_compression: false,
                };
            }
        }
    } else {
        cache_body.clone()
    };
    ParsedStatsigRequest {
        previous_response_hash,
        stripped_body,
        cache_body,
        framing,
        stripped_compression: framing.is_connect_frame(),
    }
}

fn parse_json_statsig_request(body: Bytes) -> ParsedStatsigRequest {
    if body.trim_ascii().is_empty() {
        return ParsedStatsigRequest {
            previous_response_hash: None,
            stripped_body: body,
            cache_body: Bytes::from_static(b"{}"),
            framing: WireFraming::Raw,
            stripped_compression: false,
        };
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return ParsedStatsigRequest {
            previous_response_hash: None,
            stripped_body: body.clone(),
            cache_body: body,
            framing: WireFraming::Raw,
            stripped_compression: false,
        };
    };
    let Some(object) = value.as_object_mut() else {
        return ParsedStatsigRequest {
            previous_response_hash: None,
            stripped_body: body.clone(),
            cache_body: body,
            framing: WireFraming::Raw,
            stripped_compression: false,
        };
    };
    let camel = object.remove("previousResponseHash");
    let snake = object.remove("previous_response_hash");
    let had_hash_key = camel.is_some() || snake.is_some();
    let canonical = serde_json::to_vec(&value).map_or_else(|_| body.clone(), Bytes::from);
    if !had_hash_key {
        return ParsedStatsigRequest {
            previous_response_hash: None,
            stripped_body: body,
            cache_body: canonical,
            framing: WireFraming::Raw,
            stripped_compression: false,
        };
    }
    let previous_response_hash = [camel, snake].into_iter().flatten().find_map(|field| {
        field
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    });
    ParsedStatsigRequest {
        previous_response_hash,
        stripped_body: canonical.clone(),
        cache_body: canonical,
        framing: WireFraming::Raw,
        stripped_compression: false,
    }
}

fn upstream_config_checksum(config: &Value, raw_config: &str) -> String {
    if let Some(checksum) = config
        .get("full_checksum")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        return checksum.to_owned();
    }
    let digest = Sha256::digest(raw_config.as_bytes());
    hex::encode(&digest[..8])
}

fn matches_previous_hash(
    previous_response_hash: Option<&str>,
    scope: ChecksumScope<'_>,
    catalog_rev: &str,
) -> bool {
    previous_response_hash.is_some_and(|hash| hash == scope.salted_checksum(catalog_rev))
}

/// Patches Cursor's Statsig bootstrap so the agent-host gates choose the local loop,
/// caches upstream payloads for 5 minutes, and stamps the live local catalog revision
/// so Cursor (both IDE and Molten) refreshes `AvailableModels` after model edits.
pub async fn bootstrap_statsig(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(providers): Extension<ProviderStore>,
    Extension(catalog_settings): Extension<Arc<catalog::CatalogSettings>>,
    Extension(cache): Extension<StatsigCache>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let format = super::ConnectFormat::from_headers(request.headers());
    let catalog_rev = catalog::catalog_revision(&providers, &catalog_settings);
    let (mut parts, body) = request.into_parts();
    let body_bytes = axum::body::to_bytes(body, STATSIG_REQUEST_LIMIT)
        .await
        .map_err(|_| Error::Protocol("Cannot read BootstrapStatsig request".into()))?;
    let parsed_req = parse_statsig_request(body_bytes, format);
    let target = RenderTarget {
        format,
        catalog_rev: &catalog_rev,
        previous_response_hash: parsed_req.previous_response_hash.as_deref(),
        framing: parsed_req.framing,
    };
    if harness::request_uses_local_cursor_token(&parts.headers) {
        return local_response(&target);
    }

    let token = catalog::OfficialCatalog::token_key(&parts.headers);
    let cache_key = statsig_cache_key(token, &parts.headers, format, &parsed_req.cache_body);
    let stale = match cache.lookup(cache_key) {
        CacheLookup::Fresh(cached) => return render_cached_response(&cached, &target),
        CacheLookup::Stale(cached) => Some(cached),
        CacheLookup::Miss => None,
    };

    if parsed_req.stripped_compression {
        parts.headers.remove("connect-content-encoding");
    }
    let request = Request::from_parts(parts, Body::from(parsed_req.stripped_body));
    let outcome = proxy::forward_buffered(&upstream, request).await;
    finish_upstream_bootstrap(&cache, cache_key, token, outcome, stale.as_ref(), &target)
}

fn finish_upstream_bootstrap(
    cache: &StatsigCache,
    cache_key: [u8; 32],
    token: catalog::TokenKey,
    outcome: Result<proxy::BufferedResponse>,
    stale: Option<&CachedStatsig>,
    target: &RenderTarget<'_>,
) -> Result<Response<Body>> {
    match outcome {
        Ok(response) if response.status.is_success() => {
            let parsed = match target.format {
                super::ConnectFormat::Json => parse_upstream_json(&response, token),
                super::ConnectFormat::Proto => parse_upstream_proto(&response, token),
            };
            match parsed.and_then(|entry| {
                let rendered = render_upstream_response(response, &entry, target)?;
                Ok((entry, rendered))
            }) {
                Ok((entry, rendered)) => {
                    cache.insert(cache_key, entry);
                    Ok(rendered)
                }
                Err(error) => {
                    tracing::warn!(%error, "Cursor Statsig bootstrap was invalid; using fallback");
                    fallback_statsig_response(stale, target)
                }
            }
        }
        Ok(response) => {
            if matches!(
                response.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                cache.remove_token(token);
                tracing::warn!(status = %response.status, "Cursor Statsig bootstrap was rejected; evicted cache and using local bootstrap");
                return local_response(target);
            }
            tracing::warn!(status = %response.status, "Cursor Statsig bootstrap returned error; using fallback");
            fallback_statsig_response(stale, target)
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor Statsig bootstrap was unavailable; using fallback");
            fallback_statsig_response(stale, target)
        }
    }
}

fn fallback_statsig_response(
    stale: Option<&CachedStatsig>,
    target: &RenderTarget<'_>,
) -> Result<Response<Body>> {
    if let Some(cached) = stale {
        return render_cached_response(cached, target);
    }
    local_response(target)
}

fn parse_upstream_proto(
    response: &proxy::BufferedResponse,
    token: catalog::TokenKey,
) -> Result<CachedStatsig> {
    let (framed, payload) = unwrap_unary_payload(&response.body, MAX_STATSIG_DECOMPRESSED_BYTES)?;
    let message = BootstrapStatsigResponse::decode(payload.as_ref())?;
    let config = serde_json::from_str::<Value>(&message.config)?;
    validate_full_upstream_config(&config)?;
    let upstream_checksum = upstream_config_checksum(&config, &message.config);
    Ok(CachedStatsig {
        token,
        fetched_at: Instant::now(),
        config,
        upstream_checksum,
        generated_at_ms: message.generated_at_ms,
        framing: if framed {
            WireFraming::ConnectFrame
        } else {
            WireFraming::Raw
        },
        content_type: response.headers.get(header::CONTENT_TYPE).cloned(),
        json_envelope: None,
    })
}

fn parse_upstream_json(
    response: &proxy::BufferedResponse,
    token: catalog::TokenKey,
) -> Result<CachedStatsig> {
    let envelope: Value = serde_json::from_slice(&response.body)?;
    let object = envelope
        .as_object()
        .ok_or_else(|| Error::Protocol("Statsig JSON bootstrap must be an object".into()))?;
    let raw_config = object
        .get("config")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Protocol("Statsig JSON bootstrap is missing config string".into()))?;
    let config = serde_json::from_str::<Value>(raw_config)?;
    validate_full_upstream_config(&config)?;
    let upstream_checksum = upstream_config_checksum(&config, raw_config);
    let generated_at_ms = object
        .get("generatedAtMs")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or_default();
    Ok(CachedStatsig {
        token,
        fetched_at: Instant::now(),
        config,
        upstream_checksum,
        generated_at_ms,
        framing: WireFraming::Raw,
        content_type: response.headers.get(header::CONTENT_TYPE).cloned(),
        json_envelope: Some(object.clone()),
    })
}

fn validate_full_upstream_config(config: &Value) -> Result<()> {
    let object = config
        .as_object()
        .ok_or_else(|| Error::Protocol("Statsig bootstrap config must be an object".into()))?;
    if object.get("has_updates").and_then(Value::as_bool) == Some(false) {
        return Err(Error::Protocol(
            "Statsig upstream returned has_updates=false without full config".into(),
        ));
    }
    for (field, label) in [
        ("feature_gates", "Statsig feature_gates must be an object"),
        (
            "dynamic_configs",
            "Statsig dynamic_configs must be an object",
        ),
    ] {
        if let Some(value) = object.get(field)
            && !value.is_null()
            && !value.is_object()
        {
            return Err(Error::Protocol(label.into()));
        }
    }
    Ok(())
}

fn encode_statsig_body(
    config_str: String,
    generated_at_ms: u64,
    format: super::ConnectFormat,
    framing: WireFraming,
    json_envelope: Option<&Map<String, Value>>,
) -> Result<Bytes> {
    match format {
        super::ConnectFormat::Json => {
            let mut root = json_envelope.cloned().unwrap_or_default();
            root.insert("config".into(), Value::String(config_str));
            if !root.contains_key("generatedAtMs") {
                root.insert(
                    "generatedAtMs".into(),
                    Value::String(generated_at_ms.to_string()),
                );
            }
            Ok(serde_json::to_vec(&Value::Object(root))?.into())
        }
        super::ConnectFormat::Proto => {
            let encoded = BootstrapStatsigResponse {
                config: config_str,
                generated_at_ms,
            }
            .encode_to_vec();
            if framing.is_connect_frame() {
                encode_connect_frame(0, &encoded)
            } else {
                Ok(encoded.into())
            }
        }
    }
}

fn render_body_for_entry(entry: &CachedStatsig, target: &RenderTarget<'_>) -> Result<Bytes> {
    let scope = ChecksumScope::Upstream(&entry.upstream_checksum);
    if matches_previous_hash(target.previous_response_hash, scope, target.catalog_rev) {
        return encode_statsig_body(
            NO_UPDATES_CONFIG_JSON.to_owned(),
            entry.generated_at_ms,
            target.format,
            entry.framing,
            entry.json_envelope.as_ref(),
        );
    }
    let mut config = entry.config.clone();
    configure_agent_gates(&mut config, scope, target.catalog_rev)?;
    let config_str = serde_json::to_string(&config)?;
    encode_statsig_body(
        config_str,
        entry.generated_at_ms,
        target.format,
        entry.framing,
        entry.json_envelope.as_ref(),
    )
}

fn render_upstream_response(
    mut response: proxy::BufferedResponse,
    entry: &CachedStatsig,
    target: &RenderTarget<'_>,
) -> Result<Response<Body>> {
    let body = render_body_for_entry(entry, target)?;
    response.headers.remove(header::ETAG);
    response.headers.remove(header::CONTENT_ENCODING);
    response.headers.remove("connect-content-encoding");
    response
        .headers
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response.with_body(body))
}

fn render_cached_response(
    entry: &CachedStatsig,
    target: &RenderTarget<'_>,
) -> Result<Response<Body>> {
    let body = render_body_for_entry(entry, target)?;
    let mut response = match target.format {
        super::ConnectFormat::Json => super::json_bytes_response(body),
        super::ConnectFormat::Proto => super::proto_bytes_response(body),
    };
    if let Some(content_type) = entry.content_type.clone() {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    } else if entry.framing.is_connect_frame()
        && matches!(target.format, super::ConnectFormat::Proto)
    {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/connect+proto"),
        );
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[cfg(test)]
fn patch_upstream(response: proxy::BufferedResponse) -> Result<Response<Body>> {
    let entry = parse_upstream_proto(&response, catalog::TokenKey::default())?;
    let target = RenderTarget {
        format: super::ConnectFormat::Proto,
        catalog_rev: "testrev",
        previous_response_hash: None,
        framing: entry.framing,
    };
    render_upstream_response(response, &entry, &target)
}

#[cfg(test)]
fn patch_statsig_json_bytes(body: &[u8]) -> Result<Vec<u8>> {
    let buffered = proxy::BufferedResponse {
        status: StatusCode::OK,
        headers: HeaderMap::new(),
        body: Bytes::copy_from_slice(body),
    };
    let entry = parse_upstream_json(&buffered, catalog::TokenKey::default())?;
    let target = RenderTarget {
        format: super::ConnectFormat::Json,
        catalog_rev: "testrev",
        previous_response_hash: None,
        framing: WireFraming::Raw,
    };
    Ok(render_body_for_entry(&entry, &target)?.to_vec())
}

fn local_response(target: &RenderTarget<'_>) -> Result<Response<Body>> {
    let generated_at_ms = local_baseline_ms();
    let scope = ChecksumScope::Local;
    let config_str =
        if matches_previous_hash(target.previous_response_hash, scope, target.catalog_rev) {
            NO_UPDATES_CONFIG_JSON.to_owned()
        } else {
            let mut config = json!({
                "feature_gates": {},
                "dynamic_configs": {},
                "layer_configs": {},
                "user": {
                    "userID": "local_ultra",
                    "customIDs": { "localUserID": "local_ultra" }
                },
                "has_updates": true,
                // Cursor names this hash "djb2" and computes `hash * 31 + charCode`
                // in decimal. Declaring it keeps hashed lookups working on the local
                // bootstrap path while canonical plaintext names remain published too.
                "hash_used": "djb2",
                "sdkParams": {
                    "stableID": "local_ultra",
                    "disableDiagnosticsLogging": true
                },
                "time": generated_at_ms
            });
            configure_agent_gates(&mut config, scope, target.catalog_rev)?;
            serde_json::to_string(&config)?
        };
    let body = encode_statsig_body(
        config_str,
        generated_at_ms,
        target.format,
        target.framing,
        None,
    )?;
    let mut response = match target.format {
        super::ConnectFormat::Json => super::json_bytes_response(body),
        super::ConnectFormat::Proto => super::proto_bytes_response(body),
    };
    if target.framing.is_connect_frame() && matches!(target.format, super::ConnectFormat::Proto) {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/connect+proto"),
        );
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn ensure_object_field_mut<'a>(
    root: &'a mut Map<String, Value>,
    key: &str,
    error_message: &str,
) -> Result<&'a mut Map<String, Value>> {
    let slot = root
        .entry(key.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if slot.is_null() {
        *slot = Value::Object(Map::new());
    }
    slot.as_object_mut()
        .ok_or_else(|| Error::Protocol(error_message.into()))
}

fn configure_agent_gates(
    config: &mut Value,
    scope: ChecksumScope<'_>,
    catalog_rev: &str,
) -> Result<()> {
    let overrides = AGENT_GATES.map(|(name, enabled)| {
        let hashed = statsig_key(config, name);
        let keys = if hashed == name {
            vec![name.to_owned()]
        } else {
            vec![name.to_owned(), hashed]
        };
        (keys, enabled)
    });
    let molten_key = statsig_key(config, MOLTEN_REV_CONFIG);
    let salted_checksum = scope.salted_checksum(catalog_rev);
    let root = config
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig bootstrap config must be an object".into()))?;
    let gates = ensure_object_field_mut(
        root,
        "feature_gates",
        "Statsig feature_gates must be an object",
    )?;
    for (keys, enabled) in overrides {
        for key in keys {
            gates.insert(key.clone(), feature_gate(&key, enabled));
        }
    }
    let rev_rule = format!("rev_{catalog_rev}");
    gates.insert(
        CATALOG_REV_GATE.to_owned(),
        feature_gate_with_rule(CATALOG_REV_GATE, GateState::Enabled, &rev_rule),
    );
    stamp_molten_catalog_rev(root, &molten_key, catalog_rev, &rev_rule)?;
    root.insert("has_updates".into(), Value::Bool(true));
    root.insert("full_checksum".into(), Value::String(salted_checksum));
    Ok(())
}

fn stamp_molten_catalog_rev(
    root: &mut Map<String, Value>,
    molten_key: &str,
    catalog_rev: &str,
    rev_rule: &str,
) -> Result<()> {
    let dynamic_configs = ensure_object_field_mut(
        root,
        "dynamic_configs",
        "Statsig dynamic_configs must be an object",
    )?;
    if let Some(existing_value) = dynamic_configs
        .get_mut(molten_key)
        .and_then(Value::as_object_mut)
        .and_then(|entry| entry.get_mut("value"))
        .and_then(Value::as_object_mut)
    {
        existing_value
            .entry("rpcTimeoutMs".to_owned())
            .or_insert_with(|| Value::from(MOLTEN_REV_CONFIG_DEFAULT_TIMEOUT_MS));
        existing_value.insert(
            MOLTEN_REV_FIELD.to_owned(),
            Value::String(catalog_rev.to_owned()),
        );
        return Ok(());
    }
    dynamic_configs.insert(
        molten_key.to_owned(),
        json!({
            "name": molten_key,
            "value": {
                "rpcTimeoutMs": MOLTEN_REV_CONFIG_DEFAULT_TIMEOUT_MS,
                MOLTEN_REV_FIELD: catalog_rev,
            },
            "rule_id": rev_rule,
            "group": rev_rule,
            "is_device_based": false,
            "id_type": "userID",
            "secondary_exposures": [],
        }),
    );
    Ok(())
}

fn statsig_key(config: &Value, name: &str) -> String {
    match config.get("hash_used").and_then(Value::as_str) {
        Some("djb2") => djb2(name),
        // Statsig initialize payloads default to sha256 when `hash_used` is omitted.
        Some("sha256") | None => STANDARD.encode(Sha256::digest(name.as_bytes())),
        // `Some("none")` or any unrecognized hash mode falls back to plaintext.
        _ => name.to_owned(),
    }
}

fn djb2(value: &str) -> String {
    value
        .encode_utf16()
        .fold(0_u32, |hash, character| {
            hash.wrapping_mul(31).wrapping_add(u32::from(character))
        })
        .to_string()
}

fn feature_gate(name: &str, state: GateState) -> Value {
    feature_gate_with_rule(name, state, state.rule_id())
}

fn feature_gate_with_rule(name: &str, state: GateState, rule: &str) -> Value {
    json!({
        "name": name,
        "value": state.as_bool(),
        "rule_id": rule,
        "ruleID": rule,
        "group_name": rule,
        "groupName": rule,
        "secondary_exposures": [],
        "secondaryExposures": [],
        "undelegated_secondary_exposures": [],
        "undelegatedSecondaryExposures": [],
        "is_device_based": false,
        "isDeviceBased": false,
        "id_type": "userID",
        "idType": "userID"
    })
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use axum::{
        Router,
        body::to_bytes,
        http::{HeaderMap, HeaderValue, StatusCode},
        routing::post,
    };
    use flate2::{Compression, write::GzEncoder};
    use tower::ServiceExt;

    use super::*;
    use crate::loop_service::connect_frames::COMPRESSION_FLAG;

    #[test]
    fn configure_agent_gates_sets_all_five_gates_across_hash_modes() {
        let mut plain = json!({ "feature_gates": {}, "hash_used": "none" });
        configure_agent_gates(&mut plain, ChecksumScope::Local, "0123456789abcdef").unwrap();
        assert_eq!(plain["feature_gates"]["nal_agent_retries"]["value"], true);
        assert_eq!(
            plain["feature_gates"]["agent_host_local_loop"]["value"],
            true
        );
        assert_eq!(plain["feature_gates"]["cursor_agent_host"]["value"], true);
        assert_eq!(
            plain["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
        assert_eq!(
            plain["feature_gates"]["nal_websocket_client"]["value"],
            false
        );
        assert_eq!(
            plain["feature_gates"]["nal_websocket_client"]["rule_id"],
            "local_disabled"
        );
        assert_eq!(
            plain["feature_gates"][CATALOG_REV_GATE]["rule_id"],
            "rev_0123456789abcdef"
        );

        let mut hashed = json!({ "feature_gates": {}, "hash_used": "djb2" });
        configure_agent_gates(&mut hashed, ChecksumScope::Local, "0123456789abcdef").unwrap();
        for (name, expected) in AGENT_GATES {
            let key = djb2(name);
            assert_eq!(hashed["feature_gates"][name]["value"], expected.as_bool());
            assert_eq!(hashed["feature_gates"][&key]["value"], expected.as_bool());
        }

        // Omitted `hash_used` defaults to sha256 per Statsig spec and still emits plaintext.
        let mut omitted = json!({ "feature_gates": {} });
        configure_agent_gates(&mut omitted, ChecksumScope::Local, "0123456789abcdef").unwrap();
        for (name, expected) in AGENT_GATES {
            let sha_key = STANDARD.encode(Sha256::digest(name.as_bytes()));
            assert_eq!(omitted["feature_gates"][name]["value"], expected.as_bool());
            assert_eq!(
                omitted["feature_gates"][&sha_key]["value"],
                expected.as_bool()
            );
        }
        let sha_molten = STANDARD.encode(Sha256::digest(MOLTEN_REV_CONFIG.as_bytes()));
        assert_eq!(
            omitted["dynamic_configs"][&sha_molten]["value"][MOLTEN_REV_FIELD],
            "0123456789abcdef"
        );
        assert!(
            omitted["dynamic_configs"]
                .get(djb2(MOLTEN_REV_CONFIG))
                .is_none(),
            "sha256 payloads must not emit a mismatched djb2 dynamic_config key"
        );
    }

    #[tokio::test]
    async fn bootstrap_statsig_caches_upstream_and_bumps_catalog_rev_on_model_add() {
        let dir = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let settings = Arc::new(catalog::CatalogSettings::at(
            dir.path().join("catalog.json"),
        ));
        let cache = StatsigCache::default();

        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&upstream_hits);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                BOOTSTRAP_STATSIG_PATH,
                post(move || {
                    let hits = Arc::clone(&hits_clone);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        let msg = BootstrapStatsigResponse {
                            config: serde_json::to_string(&json!({
                                "feature_gates": {},
                                "hash_used": "none"
                            }))
                            .unwrap(),
                            generated_at_ms: 999,
                        };
                        crate::backend::proto_response(&msg)
                    }
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        let app = Router::new()
            .route(BOOTSTRAP_STATSIG_PATH, post(bootstrap_statsig))
            .layer(Extension(proxy::CursorProxy::at(&upstream_url)))
            .layer(Extension(providers.clone()))
            .layer(Extension(settings))
            .layer(Extension(cache));

        let call = |router: Router| async move {
            let response = router
                .oneshot(
                    Request::post(BOOTSTRAP_STATSIG_PATH)
                        .header(header::AUTHORIZATION, "Bearer real-user-token")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            BootstrapStatsigResponse::decode(body.as_ref()).unwrap()
        };

        let first = call(app.clone()).await;
        let second = call(app.clone()).await;
        assert_eq!(
            upstream_hits.load(Ordering::SeqCst),
            1,
            "30s polls within 5 min TTL must hit upstream only once"
        );
        assert_eq!(
            first.config, second.config,
            "idle polls must stay byte-identical so Cursor skips re-hydration"
        );

        let (pid, _) = providers
            .create_provider(
                "小文中转站",
                "https://acme.test/v1",
                crate::providers::ProtocolKind::OpenAiChat,
                Some("main"),
                Some("sk-custom-12345678"),
            )
            .unwrap();
        providers
            .add_models(
                &pid,
                vec![crate::providers::AddModelInput {
                    id: "gpt-6".into(),
                    display_name: "GPT-6".into(),
                    images: true,
                    ..Default::default()
                }],
            )
            .unwrap();

        let third = call(app).await;
        assert_eq!(
            upstream_hits.load(Ordering::SeqCst),
            1,
            "catalog revision bump must still serve from upstream cache"
        );
        assert_ne!(
            third.config, first.config,
            "adding a model must change BootstrapStatsig config digest so Cursor triggers AvailableModels"
        );
        let parsed: Value = serde_json::from_str(&third.config).unwrap();
        assert!(
            parsed["feature_gates"][CATALOG_REV_GATE]["rule_id"]
                .as_str()
                .is_some_and(|rule| rule.starts_with("rev_"))
        );
        server.abort();
    }

    #[tokio::test]
    async fn bootstrap_statsig_uses_stale_cache_on_transient_outage_and_evicts_on_401() {
        let dir = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let settings = Arc::new(catalog::CatalogSettings::at(
            dir.path().join("catalog.json"),
        ));
        // Zero TTL makes cached entries immediately stale on subsequent calls so
        // every request hits upstream while preserving stale fallback behavior.
        let cache = StatsigCache::with_ttl(Duration::ZERO);

        let mode = Arc::new(AtomicUsize::new(0));
        let mode_clone = Arc::clone(&mode);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                BOOTSTRAP_STATSIG_PATH,
                post(move || {
                    let mode = Arc::clone(&mode_clone);
                    async move {
                        match mode.load(Ordering::SeqCst) {
                            0 => {
                                let msg = BootstrapStatsigResponse {
                                    config: serde_json::to_string(&json!({
                                        "feature_gates": { "real_gate": { "name": "real_gate", "value": true } },
                                        "hash_used": "none"
                                    }))
                                    .unwrap(),
                                    generated_at_ms: 4242,
                                };
                                crate::backend::proto_response(&msg)
                            }
                            1 => {
                                let mut res = Response::new(Body::from("outage"));
                                *res.status_mut() = StatusCode::BAD_GATEWAY;
                                res
                            }
                            _ => {
                                let mut res = Response::new(Body::from("unauthorized"));
                                *res.status_mut() = StatusCode::UNAUTHORIZED;
                                res
                            }
                        }
                    }
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        let app = Router::new()
            .route(BOOTSTRAP_STATSIG_PATH, post(bootstrap_statsig))
            .layer(Extension(proxy::CursorProxy::at(&upstream_url)))
            .layer(Extension(providers))
            .layer(Extension(settings))
            .layer(Extension(cache.clone()));

        let call = |router: Router| async move {
            let response = router
                .oneshot(
                    Request::post(BOOTSTRAP_STATSIG_PATH)
                        .header(header::AUTHORIZATION, "Bearer real-user-stale-test")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let decoded = BootstrapStatsigResponse::decode(body.as_ref()).unwrap();
            serde_json::from_str::<Value>(&decoded.config).unwrap()
        };

        let first = call(app.clone()).await;
        assert_eq!(first["feature_gates"]["real_gate"]["value"], true);

        // Transient 502 must fall back to the stale upstream entry (preserving real_gate).
        mode.store(1, Ordering::SeqCst);
        let stale_fallback = call(app.clone()).await;
        assert_eq!(stale_fallback["feature_gates"]["real_gate"]["value"], true);

        // 401 must evict the stale entry and fall back to the local bootstrap.
        mode.store(2, Ordering::SeqCst);
        let auth_rejected = call(app).await;
        assert!(auth_rejected["feature_gates"].get("real_gate").is_none());
        assert_eq!(auth_rejected["user"]["userID"], "local_ultra");

        server.abort();
    }

    #[tokio::test]
    async fn bootstrap_statsig_evicts_all_sibling_entries_for_rejected_token_only() {
        let dir = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let settings = Arc::new(catalog::CatalogSettings::at(
            dir.path().join("catalog.json"),
        ));
        let cache = StatsigCache::with_ttl(Duration::ZERO);
        let reject = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reject_flag = Arc::clone(&reject);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                BOOTSTRAP_STATSIG_PATH,
                post(move || {
                    let reject_flag = Arc::clone(&reject_flag);
                    async move {
                        if reject_flag.load(Ordering::SeqCst) {
                            let mut res = Response::new(Body::from("unauthorized"));
                            *res.status_mut() = StatusCode::UNAUTHORIZED;
                            return res;
                        }
                        let msg = BootstrapStatsigResponse {
                            config: serde_json::to_string(&json!({
                                "feature_gates": { "real_gate": { "name": "real_gate", "value": true } },
                                "hash_used": "none"
                            }))
                            .unwrap(),
                            generated_at_ms: 4242,
                        };
                        crate::backend::proto_response(&msg)
                    }
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        let app = Router::new()
            .route(BOOTSTRAP_STATSIG_PATH, post(bootstrap_statsig))
            .layer(Extension(proxy::CursorProxy::at(&upstream_url)))
            .layer(Extension(providers))
            .layer(Extension(settings))
            .layer(Extension(cache.clone()));

        let send = |router: Router, auth: &'static str, module_ver: &'static str| async move {
            let response = router
                .oneshot(
                    Request::post(BOOTSTRAP_STATSIG_PATH)
                        .header(header::AUTHORIZATION, auth)
                        .header(MODULE_HEADERS[0], module_ver)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "handler returns 200");
        };

        send(app.clone(), "Bearer token-a", "1.0").await;
        send(app.clone(), "Bearer token-a", "2.0").await;
        send(app.clone(), "Bearer token-b", "1.0").await;

        let key_for = |auth: &str, module_ver: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::AUTHORIZATION, HeaderValue::from_str(auth).unwrap());
            headers.insert(
                MODULE_HEADERS[0],
                HeaderValue::from_str(module_ver).unwrap(),
            );
            let token = catalog::OfficialCatalog::token_key(&headers);
            statsig_cache_key(token, &headers, crate::backend::ConnectFormat::Proto, &[])
        };
        let primary_key = key_for("Bearer token-a", "1.0");
        let sibling_key = key_for("Bearer token-a", "2.0");
        let other_token_key = key_for("Bearer token-b", "1.0");
        assert!(
            !matches!(cache.lookup(sibling_key), CacheLookup::Miss),
            "sibling entry must be cached before 401"
        );

        reject.store(true, Ordering::SeqCst);
        send(app, "Bearer token-a", "1.0").await;
        assert!(
            matches!(cache.lookup(primary_key), CacheLookup::Miss),
            "rejected key must be evicted"
        );
        assert!(
            matches!(cache.lookup(sibling_key), CacheLookup::Miss),
            "sibling entry for same token must be evicted on 401"
        );
        assert!(
            !matches!(cache.lookup(other_token_key), CacheLookup::Miss),
            "entries for other tokens must remain cached"
        );
        server.abort();
    }

    #[test]
    fn djb2_matches_cursor_statsig_keys() {
        assert_eq!(djb2("nal_agent_retries"), "101914982");
        assert_eq!(djb2("agent_host_local_loop"), "1967931573");
    }

    #[test]
    fn json_bootstrap_patches_config_and_keeps_envelope_fields() {
        let raw = serde_json::to_vec(&json!({
            "config": serde_json::to_string(&json!({
                "feature_gates": {},
                "hash_used": "none"
            })).unwrap(),
            "generatedAtMs": "123456"
        }))
        .unwrap();
        let patched = patch_statsig_json_bytes(&raw).unwrap();
        let envelope: Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(envelope["generatedAtMs"], "123456");
        let inner: Value = serde_json::from_str(envelope["config"].as_str().unwrap()).unwrap();
        assert_eq!(
            inner["feature_gates"]["agent_host_local_loop"]["value"],
            true
        );
        assert_eq!(
            inner["feature_gates"]["nal_websocket_client"]["value"],
            false
        );
        assert_eq!(
            inner["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
    }

    #[tokio::test]
    async fn patch_upstream_handles_gzip_framed_proto_and_clears_encoding_header() {
        let message = BootstrapStatsigResponse {
            config: serde_json::to_string(&json!({
                "feature_gates": {}
            }))
            .unwrap(),
            generated_at_ms: 42,
        };
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&message.encode_to_vec()).unwrap();
        let compressed = encoder.finish().unwrap();
        let framed = encode_connect_frame(COMPRESSION_FLAG, &compressed).unwrap();

        let mut headers = HeaderMap::new();
        headers.insert("connect-content-encoding", HeaderValue::from_static("gzip"));
        let upstream = proxy::BufferedResponse {
            status: StatusCode::OK,
            headers,
            body: framed,
        };
        let response = patch_upstream(upstream).unwrap();
        assert!(response.headers().get("connect-content-encoding").is_none());
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let (is_framed, payload) = unwrap_unary_payload(&body, 1024 * 1024).unwrap();
        assert!(is_framed);
        let decoded = BootstrapStatsigResponse::decode(payload.as_ref()).unwrap();
        let inner: Value = serde_json::from_str(&decoded.config).unwrap();
        let sha_ws = STANDARD.encode(Sha256::digest(b"nal_websocket_client"));
        assert_eq!(inner["feature_gates"][&sha_ws]["value"], false);
        assert_eq!(
            inner["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
    }

    async fn spawn_molten_statsig_upstream(
        molten_key: String,
    ) -> (
        String,
        Arc<AtomicUsize>,
        Arc<std::sync::atomic::AtomicBool>,
        tokio::task::JoinHandle<()>,
    ) {
        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&upstream_hits);
        let saw_prev_hash = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prev_clone = Arc::clone(&saw_prev_hash);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                BOOTSTRAP_STATSIG_PATH,
                post(move |body: Bytes| {
                    let hits = Arc::clone(&hits_clone);
                    let saw_prev = Arc::clone(&saw_prev_clone);
                    let molten_key = molten_key.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if upstream_wire::scan_fields(&body).is_ok_and(|fields| {
                            fields
                                .iter()
                                .any(|f| f.number == REQUEST_TAG_PREVIOUS_RESPONSE_HASH)
                        }) {
                            saw_prev.store(true, Ordering::SeqCst);
                        }
                        let msg = BootstrapStatsigResponse {
                            config: serde_json::to_string(&json!({
                                "feature_gates": {},
                                "dynamic_configs": {
                                    molten_key.clone(): {
                                        "name": molten_key,
                                        "value": { "rpcTimeoutMs": 25000 },
                                        "rule_id": "upstream_rule"
                                    }
                                },
                                "hash_used": "djb2",
                                "has_updates": true,
                                "full_checksum": "upstream-chk-1"
                            }))
                            .unwrap(),
                            generated_at_ms: 999,
                        };
                        crate::backend::proto_response(&msg)
                    }
                }),
            );
            let _ = axum::serve(listener, app).await;
        });
        (upstream_url, upstream_hits, saw_prev_hash, server)
    }

    async fn call_molten_proto_statsig(router: Router, prev_hash: Option<&str>) -> Value {
        let mut raw = upstream_wire::encode_varint_field(2, 2);
        if let Some(hash) = prev_hash {
            raw.extend(upstream_wire::encode_bytes_field(
                REQUEST_TAG_PREVIOUS_RESPONSE_HASH,
                hash.as_bytes(),
            ));
        }
        let response = router
            .oneshot(
                Request::post(BOOTSTRAP_STATSIG_PATH)
                    .header(header::AUTHORIZATION, "Bearer molten-token")
                    .body(Body::from(raw))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let decoded = BootstrapStatsigResponse::decode(bytes.as_ref()).unwrap();
        serde_json::from_str::<Value>(&decoded.config).unwrap()
    }

    #[tokio::test]
    async fn molten_previous_response_hash_uses_cache_and_busts_on_model_add() {
        let dir = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let settings = Arc::new(catalog::CatalogSettings::at(
            dir.path().join("catalog.json"),
        ));
        let molten_key = djb2(MOLTEN_REV_CONFIG);
        let (upstream_url, upstream_hits, saw_prev_hash_upstream, server) =
            spawn_molten_statsig_upstream(molten_key.clone()).await;

        let app = Router::new()
            .route(BOOTSTRAP_STATSIG_PATH, post(bootstrap_statsig))
            .layer(Extension(proxy::CursorProxy::at(&upstream_url)))
            .layer(Extension(providers.clone()))
            .layer(Extension(settings))
            .layer(Extension(StatsigCache::default()));

        let first = call_molten_proto_statsig(app.clone(), None).await;
        assert_eq!(first["has_updates"], true);
        let first_checksum = first["full_checksum"].as_str().unwrap().to_owned();
        assert!(first_checksum.starts_with("upstream:upstream-chk-1:byok:"));
        assert_eq!(
            first["dynamic_configs"][&molten_key]["value"]["rpcTimeoutMs"],
            25000
        );
        let first_rev = first["dynamic_configs"][&molten_key]["value"][MOLTEN_REV_FIELD]
            .as_str()
            .unwrap()
            .to_owned();

        let idle = call_molten_proto_statsig(app.clone(), Some(&first_checksum)).await;
        assert_eq!(idle["has_updates"], false);
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);

        let (pid, _) = providers
            .create_provider(
                "Relay",
                "https://relay.test/v1",
                crate::providers::ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-test-12345678"),
            )
            .unwrap();
        providers
            .add_models(
                &pid,
                vec![crate::providers::AddModelInput {
                    id: "deepseek-r2".into(),
                    display_name: "DeepSeek R2".into(),
                    ..Default::default()
                }],
            )
            .unwrap();

        let after_add = call_molten_proto_statsig(app.clone(), Some(&first_checksum)).await;
        assert_eq!(
            upstream_hits.load(Ordering::SeqCst),
            1,
            "model add must still reuse the 5-min upstream Statsig cache"
        );
        assert!(!saw_prev_hash_upstream.load(Ordering::SeqCst));
        assert_eq!(after_add["has_updates"], true);
        let second_checksum = after_add["full_checksum"].as_str().unwrap().to_owned();
        assert_ne!(second_checksum, first_checksum);
        assert_eq!(
            after_add["dynamic_configs"][&molten_key]["value"]["rpcTimeoutMs"], 25000,
            "upstream dynamic_config parameters must be preserved"
        );
        let second_rev = after_add["dynamic_configs"][&molten_key]["value"][MOLTEN_REV_FIELD]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(second_rev, first_rev);

        let idle_after = call_molten_proto_statsig(app, Some(&second_checksum)).await;
        assert_eq!(idle_after["has_updates"], false);

        server.abort();
    }

    #[tokio::test]
    async fn json_and_local_token_statsig_handle_previous_response_hash() {
        let dir = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let settings = Arc::new(catalog::CatalogSettings::at(
            dir.path().join("catalog.json"),
        ));
        let app = Router::new()
            .route(BOOTSTRAP_STATSIG_PATH, post(bootstrap_statsig))
            .layer(Extension(proxy::CursorProxy::at("http://127.0.0.1:1")))
            .layer(Extension(providers.clone()))
            .layer(Extension(settings))
            .layer(Extension(StatsigCache::default()));

        let call_json = |router: Router, prev_hash: Option<&str>| {
            let body = match prev_hash {
                Some(hash) => serde_json::to_vec(&json!({ "previousResponseHash": hash })).unwrap(),
                None => b"{}".to_vec(),
            };
            async move {
                let response = router
                    .oneshot(
                        Request::post(BOOTSTRAP_STATSIG_PATH)
                            .header(header::CONTENT_TYPE, "application/json")
                            .header(
                                header::AUTHORIZATION,
                                crate::backend::local_cursor_authorization_for_test(),
                            )
                            .body(Body::from(body))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
                let envelope: Value = serde_json::from_slice(&bytes).unwrap();
                serde_json::from_str::<Value>(envelope["config"].as_str().unwrap()).unwrap()
            }
        };

        let first = call_json(app.clone(), None).await;
        assert_eq!(first["has_updates"], true);
        let checksum = first["full_checksum"].as_str().unwrap().to_owned();
        let idle = call_json(app.clone(), Some(&checksum)).await;
        assert_eq!(idle["has_updates"], false);

        let (pid, _) = providers
            .create_provider(
                "Local",
                "https://local.test/v1",
                crate::providers::ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-local-12345678"),
            )
            .unwrap();
        providers
            .add_models(
                &pid,
                vec![crate::providers::AddModelInput {
                    id: "claude-next".into(),
                    display_name: "Claude Next".into(),
                    ..Default::default()
                }],
            )
            .unwrap();

        let refreshed = call_json(app, Some(&checksum)).await;
        assert_eq!(refreshed["has_updates"], true);
        assert_ne!(refreshed["full_checksum"].as_str().unwrap(), checksum);
    }

    #[tokio::test]
    async fn stripped_previous_response_hash_drops_stale_content_length_for_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let settings = Arc::new(catalog::CatalogSettings::at(
            dir.path().join("catalog.json"),
        ));
        let (upstream_url, upstream_hits, saw_prev_hash_upstream, server) =
            spawn_molten_statsig_upstream(djb2(MOLTEN_REV_CONFIG)).await;

        let app = Router::new()
            .route(BOOTSTRAP_STATSIG_PATH, post(bootstrap_statsig))
            .layer(Extension(proxy::CursorProxy::at(&upstream_url)))
            .layer(Extension(providers))
            .layer(Extension(settings))
            .layer(Extension(StatsigCache::default()));

        let mut raw = upstream_wire::encode_varint_field(2, 2);
        raw.extend(upstream_wire::encode_bytes_field(
            REQUEST_TAG_PREVIOUS_RESPONSE_HASH,
            b"stale-upstream-hash:byok:oldrev",
        ));
        let original_len = raw.len().to_string();

        let response = app
            .oneshot(
                Request::post(BOOTSTRAP_STATSIG_PATH)
                    .header(header::AUTHORIZATION, "Bearer molten-token")
                    .header(header::CONTENT_LENGTH, &original_len)
                    .body(Body::from(raw))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            upstream_hits.load(Ordering::SeqCst),
            1,
            "upstream must succeed when client sent Content-Length alongside previous_response_hash"
        );
        assert!(!saw_prev_hash_upstream.load(Ordering::SeqCst));
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let decoded = BootstrapStatsigResponse::decode(bytes.as_ref()).unwrap();
        let parsed: Value = serde_json::from_str(&decoded.config).unwrap();
        assert_eq!(parsed["has_updates"], true);
        assert!(
            parsed["full_checksum"]
                .as_str()
                .unwrap()
                .starts_with("upstream:upstream-chk-1:byok:")
        );

        server.abort();
    }

    fn build_statsig_test_app(
        upstream_url: &str,
        cache: StatsigCache,
    ) -> (tempfile::TempDir, Router) {
        let dir = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let settings = Arc::new(catalog::CatalogSettings::at(
            dir.path().join("catalog.json"),
        ));
        let app = Router::new()
            .route(BOOTSTRAP_STATSIG_PATH, post(bootstrap_statsig))
            .layer(Extension(proxy::CursorProxy::at(upstream_url)))
            .layer(Extension(providers))
            .layer(Extension(settings))
            .layer(Extension(cache));
        (dir, app)
    }

    #[tokio::test]
    async fn upstream_without_full_checksum_separates_namespaces_and_detects_gate_changes() {
        let mode = Arc::new(AtomicUsize::new(0));
        let mode_srv = Arc::clone(&mode);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                BOOTSTRAP_STATSIG_PATH,
                post(move || {
                    let mode = Arc::clone(&mode_srv);
                    async move {
                        match mode.load(Ordering::SeqCst) {
                            0 => crate::backend::proto_response(&BootstrapStatsigResponse {
                                config: serde_json::to_string(&json!({
                                    "feature_gates": { "real_gate": { "name": "real_gate", "value": false } },
                                    "hash_used": "none"
                                }))
                                .unwrap(),
                                generated_at_ms: 100,
                            }),
                            1 => crate::backend::proto_response(&BootstrapStatsigResponse {
                                config: serde_json::to_string(&json!({
                                    "feature_gates": { "real_gate": { "name": "real_gate", "value": true } },
                                    "hash_used": "none"
                                }))
                                .unwrap(),
                                generated_at_ms: 200,
                            }),
                            _ => {
                                let mut res = Response::new(Body::from("unauthorized"));
                                *res.status_mut() = StatusCode::UNAUTHORIZED;
                                res
                            }
                        }
                    }
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        let (_dir, app) =
            build_statsig_test_app(&upstream_url, StatsigCache::with_ttl(Duration::ZERO));

        let first = call_molten_proto_statsig(app.clone(), None).await;
        assert_eq!(first["has_updates"], true);
        assert_eq!(first["feature_gates"]["real_gate"]["value"], false);
        let c1 = first["full_checksum"].as_str().unwrap().to_owned();
        assert!(c1.starts_with("upstream:"));

        // Upstream gate changes after TTL expiry -> digest changes -> has_updates: true.
        mode.store(1, Ordering::SeqCst);
        let updated = call_molten_proto_statsig(app.clone(), Some(&c1)).await;
        assert_eq!(updated["has_updates"], true);
        assert_eq!(updated["feature_gates"]["real_gate"]["value"], true);
        let c2 = updated["full_checksum"].as_str().unwrap().to_owned();
        assert!(c2.starts_with("upstream:"));
        assert_ne!(c2, c1);

        // 401 eviction -> local fallback uses `local:` namespace -> has_updates: true.
        mode.store(2, Ordering::SeqCst);
        let local = call_molten_proto_statsig(app.clone(), Some(&c2)).await;
        assert_eq!(local["has_updates"], true);
        assert_eq!(local["user"]["userID"], "local_ultra");
        let c_local = local["full_checksum"].as_str().unwrap().to_owned();
        assert!(c_local.starts_with("local:byok:"));

        // Upstream recovers after local fallback -> `upstream:` != `local:` -> has_updates: true.
        mode.store(1, Ordering::SeqCst);
        let recovered = call_molten_proto_statsig(app, Some(&c_local)).await;
        assert_eq!(recovered["has_updates"], true);
        assert_eq!(recovered["feature_gates"]["real_gate"]["value"], true);
        assert!(
            recovered["full_checksum"]
                .as_str()
                .unwrap()
                .starts_with("upstream:")
        );

        server.abort();
    }

    #[tokio::test]
    async fn null_feature_gates_and_dynamic_configs_succeed_cleanly() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                BOOTSTRAP_STATSIG_PATH,
                post(|| async {
                    crate::backend::proto_response(&BootstrapStatsigResponse {
                        config: serde_json::to_string(&json!({
                            "feature_gates": null,
                            "dynamic_configs": null,
                            "hash_used": "none"
                        }))
                        .unwrap(),
                        generated_at_ms: 55,
                    })
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        let (_dir, app) = build_statsig_test_app(&upstream_url, StatsigCache::default());
        let parsed = call_molten_proto_statsig(app, None).await;
        assert_eq!(parsed["has_updates"], true);
        assert_eq!(
            parsed["feature_gates"]["agent_host_local_loop"]["value"],
            true
        );
        assert_eq!(
            parsed["feature_gates"]["nal_websocket_client"]["value"],
            false
        );
        assert!(
            parsed["dynamic_configs"][MOLTEN_REV_CONFIG]["value"][MOLTEN_REV_FIELD]
                .as_str()
                .is_some()
        );
        server.abort();
    }

    #[tokio::test]
    async fn malformed_feature_gates_falls_back_without_poisoning_cache() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                BOOTSTRAP_STATSIG_PATH,
                post(|| async {
                    crate::backend::proto_response(&BootstrapStatsigResponse {
                        config: serde_json::to_string(&json!({
                            "feature_gates": 123,
                            "hash_used": "none"
                        }))
                        .unwrap(),
                        generated_at_ms: 77,
                    })
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        let cache = StatsigCache::default();
        let (_dir, app) = build_statsig_test_app(&upstream_url, cache.clone());
        let parsed = call_molten_proto_statsig(app, None).await;
        assert_eq!(parsed["has_updates"], true);
        assert_eq!(parsed["user"]["userID"], "local_ultra");

        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer molten-token"),
        );
        let token = catalog::OfficialCatalog::token_key(&headers);
        let cache_key = statsig_cache_key(
            token,
            &headers,
            crate::backend::ConnectFormat::Proto,
            &upstream_wire::encode_varint_field(2, 2),
        );
        assert!(
            matches!(cache.lookup(cache_key), CacheLookup::Miss),
            "malformed upstream response must not poison StatsigCache"
        );
        server.abort();
    }

    #[tokio::test]
    async fn gzip_connect_framed_polls_share_canonical_cache_key() {
        let (upstream_url, upstream_hits, saw_prev_hash_upstream, server) =
            spawn_molten_statsig_upstream(djb2(MOLTEN_REV_CONFIG)).await;
        let (_dir, app) = build_statsig_test_app(&upstream_url, StatsigCache::default());

        let send_gzip_framed = |router: Router, prev_hash: Option<&str>| {
            let mut raw = upstream_wire::encode_varint_field(2, 2);
            if let Some(hash) = prev_hash {
                raw.extend(upstream_wire::encode_bytes_field(
                    REQUEST_TAG_PREVIOUS_RESPONSE_HASH,
                    hash.as_bytes(),
                ));
            }
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&raw).unwrap();
            let compressed = encoder.finish().unwrap();
            let framed = encode_connect_frame(COMPRESSION_FLAG, &compressed).unwrap();
            async move {
                let response = router
                    .oneshot(
                        Request::post(BOOTSTRAP_STATSIG_PATH)
                            .header(header::AUTHORIZATION, "Bearer gzip-molten-token")
                            .header(header::CONTENT_TYPE, "application/connect+proto")
                            .header("connect-content-encoding", "gzip")
                            .body(Body::from(framed))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
                let (_, payload) = unwrap_unary_payload(&bytes, 1024 * 1024).unwrap();
                let decoded = BootstrapStatsigResponse::decode(payload.as_ref()).unwrap();
                serde_json::from_str::<Value>(&decoded.config).unwrap()
            }
        };

        let first = send_gzip_framed(app.clone(), None).await;
        assert_eq!(first["has_updates"], true);
        let checksum = first["full_checksum"].as_str().unwrap().to_owned();

        let second = send_gzip_framed(app, Some(&checksum)).await;
        assert_eq!(second["has_updates"], false);
        assert_eq!(
            upstream_hits.load(Ordering::SeqCst),
            1,
            "gzip Connect-framed poll with previous_response_hash must hit cache"
        );
        assert!(!saw_prev_hash_upstream.load(Ordering::SeqCst));
        server.abort();
    }

    #[tokio::test]
    async fn json_polls_canonicalize_cache_key_and_strip_both_hash_keys() {
        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&upstream_hits);
        let last_body = Arc::new(Mutex::new(Vec::<u8>::new()));
        let last_body_srv = Arc::clone(&last_body);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                BOOTSTRAP_STATSIG_PATH,
                post(move |body: Bytes| {
                    let hits = Arc::clone(&hits_srv);
                    let last_body = Arc::clone(&last_body_srv);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        *last_body.lock() = body.to_vec();
                        let payload = serde_json::to_vec(&json!({
                            "config": serde_json::to_string(&json!({
                                "feature_gates": {},
                                "hash_used": "none",
                                "full_checksum": "json-chk-1"
                            }))
                            .unwrap(),
                            "generatedAtMs": "500"
                        }))
                        .unwrap();
                        crate::backend::json_bytes_response(Bytes::from(payload))
                    }
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        let (_dir, app) = build_statsig_test_app(&upstream_url, StatsigCache::default());
        let send_json = |router: Router, auth: &'static str, body: Vec<u8>| async move {
            let response = router
                .oneshot(
                    Request::post(BOOTSTRAP_STATSIG_PATH)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::AUTHORIZATION, auth)
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let envelope: Value = serde_json::from_slice(&bytes).unwrap();
            serde_json::from_str::<Value>(envelope["config"].as_str().unwrap()).unwrap()
        };

        // Poll 1: formatted with whitespace and reversed key order, no hash keys.
        let first = send_json(
            app.clone(),
            "Bearer json-cache-token",
            b"{\n  \"b\": 2,\n  \"a\": 1\n}".to_vec(),
        )
        .await;
        assert_eq!(first["has_updates"], true);
        let checksum = first["full_checksum"].as_str().unwrap().to_owned();

        // Poll 2: compact, sorted keys, carrying BOTH camelCase and snake_case hash keys -> cache hit.
        let second_body = serde_json::to_vec(&json!({
            "a": 1,
            "b": 2,
            "previousResponseHash": checksum,
            "previous_response_hash": "stale-snake"
        }))
        .unwrap();
        let second = send_json(app.clone(), "Bearer json-cache-token", second_body).await;
        assert_eq!(second["has_updates"], false);
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);

        // Fresh token with BOTH keys verifies neither hash key leaks upstream.
        let miss_body = serde_json::to_vec(&json!({
            "a": 1,
            "previousResponseHash": "camel-hash",
            "previous_response_hash": "snake-hash"
        }))
        .unwrap();
        let _ = send_json(app, "Bearer json-miss-token", miss_body).await;
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 2);
        let forwarded: Value = serde_json::from_slice(&last_body.lock()).unwrap();
        assert_eq!(forwarded, json!({ "a": 1 }));
        server.abort();
    }

    #[test]
    fn proto_repeated_previous_response_hash_uses_last_one_wins() {
        let mut raw = upstream_wire::encode_varint_field(2, 2);
        raw.extend(upstream_wire::encode_bytes_field(
            REQUEST_TAG_PREVIOUS_RESPONSE_HASH,
            b"first-hash",
        ));
        raw.extend(upstream_wire::encode_bytes_field(
            REQUEST_TAG_PREVIOUS_RESPONSE_HASH,
            b"",
        ));
        let parsed = parse_proto_statsig_request(Bytes::from(raw));
        assert_eq!(parsed.previous_response_hash, None);
        assert_eq!(
            parsed.cache_body.as_ref(),
            upstream_wire::encode_varint_field(2, 2).as_slice()
        );

        let mut repeated = upstream_wire::encode_varint_field(2, 2);
        repeated.extend(upstream_wire::encode_bytes_field(
            REQUEST_TAG_PREVIOUS_RESPONSE_HASH,
            b"first-hash",
        ));
        repeated.extend(upstream_wire::encode_bytes_field(
            REQUEST_TAG_PREVIOUS_RESPONSE_HASH,
            b"second-hash",
        ));
        let parsed_second = parse_proto_statsig_request(Bytes::from(repeated));
        assert_eq!(
            parsed_second.previous_response_hash.as_deref(),
            Some("second-hash")
        );
    }

    #[test]
    fn rewritten_upstream_strips_stale_headers_and_cached_connect_sets_content_type() {
        let message = BootstrapStatsigResponse {
            config: serde_json::to_string(&json!({
                "feature_gates": {},
                "hash_used": "none"
            }))
            .unwrap(),
            generated_at_ms: 42,
        };
        let framed = encode_connect_frame(0, &message.encode_to_vec()).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::ETAG, HeaderValue::from_static("\"upstream-etag\""));
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        headers.insert("connect-content-encoding", HeaderValue::from_static("gzip"));
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=300"),
        );
        let upstream = proxy::BufferedResponse {
            status: StatusCode::OK,
            headers,
            body: framed,
        };

        let response = patch_upstream(upstream).unwrap();
        assert!(response.headers().get(header::ETAG).is_none());
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
        assert!(response.headers().get("connect-content-encoding").is_none());
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL),
            Some(&HeaderValue::from_static("no-store"))
        );

        let cached_entry = CachedStatsig {
            token: catalog::TokenKey::default(),
            fetched_at: Instant::now(),
            config: json!({ "feature_gates": {}, "hash_used": "none" }),
            upstream_checksum: "chk".to_owned(),
            generated_at_ms: 42,
            framing: WireFraming::ConnectFrame,
            content_type: None,
            json_envelope: None,
        };
        let target = RenderTarget {
            format: crate::backend::ConnectFormat::Proto,
            catalog_rev: "testrev",
            previous_response_hash: None,
            framing: WireFraming::ConnectFrame,
        };
        let cached_response = render_cached_response(&cached_entry, &target).unwrap();
        assert_eq!(
            cached_response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/connect+proto"))
        );
        assert_eq!(
            cached_response.headers().get(header::CACHE_CONTROL),
            Some(&HeaderValue::from_static("no-store"))
        );
    }
}
