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
    loop_service::connect_frames::{encode_connect_frame, unwrap_unary_payload},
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
const MODULE_HEADERS: [&str; 2] = [
    "x-cursor-agent-host-module-version",
    "x-cursor-agent-host-module-generation",
];

#[derive(Clone, Debug)]
struct CachedStatsig {
    token: catalog::TokenKey,
    fetched_at: Instant,
    config: Value,
    generated_at_ms: u64,
    framed: bool,
    content_type: Option<HeaderValue>,
    json_envelope: Option<Map<String, Value>>,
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

/// Patches Cursor's Statsig bootstrap so the agent-host gates choose the local loop,
/// caches upstream payloads for 5 minutes, and stamps the live local catalog revision
/// so Cursor refreshes `AvailableModels` on its next 30s poll after model edits.
pub async fn bootstrap_statsig(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(providers): Extension<ProviderStore>,
    Extension(catalog_settings): Extension<Arc<catalog::CatalogSettings>>,
    Extension(cache): Extension<StatsigCache>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let format = super::ConnectFormat::from_headers(request.headers());
    let catalog_rev = catalog::catalog_revision(&providers, &catalog_settings);
    if harness::request_uses_local_cursor_token(request.headers()) {
        super::read_body(request.into_body()).await?;
        return local_response(format, &catalog_rev);
    }

    let (parts, body) = request.into_parts();
    let body_bytes = axum::body::to_bytes(body, STATSIG_REQUEST_LIMIT)
        .await
        .map_err(|_| Error::Protocol("Cannot read BootstrapStatsig request".into()))?;
    let token = catalog::OfficialCatalog::token_key(&parts.headers);
    let cache_key = statsig_cache_key(token, &parts.headers, format, &body_bytes);
    let stale = match cache.lookup(cache_key) {
        CacheLookup::Fresh(cached) => {
            return render_cached_response(&cached, format, &catalog_rev);
        }
        CacheLookup::Stale(cached) => Some(cached),
        CacheLookup::Miss => None,
    };

    let request = Request::from_parts(parts, Body::from(body_bytes));
    match proxy::forward_buffered(&upstream, request).await {
        Ok(response) if response.status.is_success() => {
            let parsed = match format {
                super::ConnectFormat::Json => parse_upstream_json(&response, token),
                super::ConnectFormat::Proto => parse_upstream_proto(&response, token),
            };
            match parsed {
                Ok(entry) => {
                    cache.insert(cache_key, entry.clone());
                    render_upstream_response(response, &entry, format, &catalog_rev)
                }
                Err(error) => {
                    tracing::warn!(%error, "Cursor Statsig bootstrap was invalid; using fallback");
                    fallback_statsig_response(stale.as_ref(), format, &catalog_rev)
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
                return local_response(format, &catalog_rev);
            }
            tracing::warn!(status = %response.status, "Cursor Statsig bootstrap returned error; using fallback");
            fallback_statsig_response(stale.as_ref(), format, &catalog_rev)
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor Statsig bootstrap was unavailable; using fallback");
            fallback_statsig_response(stale.as_ref(), format, &catalog_rev)
        }
    }
}

fn fallback_statsig_response(
    stale: Option<&CachedStatsig>,
    format: super::ConnectFormat,
    catalog_rev: &str,
) -> Result<Response<Body>> {
    if let Some(cached) = stale {
        return render_cached_response(cached, format, catalog_rev);
    }
    local_response(format, catalog_rev)
}

fn parse_upstream_proto(
    response: &proxy::BufferedResponse,
    token: catalog::TokenKey,
) -> Result<CachedStatsig> {
    let (framed, payload) = unwrap_unary_payload(&response.body, MAX_STATSIG_DECOMPRESSED_BYTES)?;
    let message = BootstrapStatsigResponse::decode(payload.as_ref())?;
    let config = serde_json::from_str::<Value>(&message.config)?;
    Ok(CachedStatsig {
        token,
        fetched_at: Instant::now(),
        config,
        generated_at_ms: message.generated_at_ms,
        framed,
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
        generated_at_ms,
        framed: false,
        content_type: response.headers.get(header::CONTENT_TYPE).cloned(),
        json_envelope: Some(object.clone()),
    })
}

fn render_body_for_entry(
    entry: &CachedStatsig,
    format: super::ConnectFormat,
    catalog_rev: &str,
) -> Result<Bytes> {
    let mut config = entry.config.clone();
    configure_agent_gates(&mut config, catalog_rev)?;
    let config_str = serde_json::to_string(&config)?;
    match format {
        super::ConnectFormat::Json => {
            let mut root = entry.json_envelope.clone().unwrap_or_default();
            root.insert("config".into(), Value::String(config_str));
            if !root.contains_key("generatedAtMs") {
                root.insert(
                    "generatedAtMs".into(),
                    Value::String(entry.generated_at_ms.to_string()),
                );
            }
            Ok(serde_json::to_vec(&Value::Object(root))?.into())
        }
        super::ConnectFormat::Proto => {
            let encoded = BootstrapStatsigResponse {
                config: config_str,
                generated_at_ms: entry.generated_at_ms,
            }
            .encode_to_vec();
            if entry.framed {
                encode_connect_frame(0, &encoded)
            } else {
                Ok(encoded.into())
            }
        }
    }
}

fn render_upstream_response(
    mut response: proxy::BufferedResponse,
    entry: &CachedStatsig,
    format: super::ConnectFormat,
    catalog_rev: &str,
) -> Result<Response<Body>> {
    if entry.framed {
        response.headers.remove("connect-content-encoding");
    }
    let body = render_body_for_entry(entry, format, catalog_rev)?;
    Ok(response.with_body(body))
}

fn render_cached_response(
    entry: &CachedStatsig,
    format: super::ConnectFormat,
    catalog_rev: &str,
) -> Result<Response<Body>> {
    let body = render_body_for_entry(entry, format, catalog_rev)?;
    let mut response = match format {
        super::ConnectFormat::Json => super::json_bytes_response(body),
        super::ConnectFormat::Proto => super::proto_bytes_response(body),
    };
    if let Some(content_type) = entry.content_type.clone() {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[cfg(test)]
fn patch_upstream(response: proxy::BufferedResponse) -> Result<Response<Body>> {
    let entry = parse_upstream_proto(&response, catalog::TokenKey::default())?;
    render_upstream_response(response, &entry, super::ConnectFormat::Proto, "testrev")
}

#[cfg(test)]
fn patch_statsig_json_bytes(body: &[u8]) -> Result<Vec<u8>> {
    let buffered = proxy::BufferedResponse {
        status: StatusCode::OK,
        headers: HeaderMap::new(),
        body: Bytes::copy_from_slice(body),
    };
    let entry = parse_upstream_json(&buffered, catalog::TokenKey::default())?;
    Ok(render_body_for_entry(&entry, super::ConnectFormat::Json, "testrev")?.to_vec())
}

fn local_response(format: super::ConnectFormat, catalog_rev: &str) -> Result<Response<Body>> {
    let generated_at_ms = local_baseline_ms();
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
    configure_agent_gates(&mut config, catalog_rev)?;
    let config_str = serde_json::to_string(&config)?;
    let mut response = match format {
        super::ConnectFormat::Json => super::json_response(&json!({
            "config": config_str,
            "generatedAtMs": generated_at_ms.to_string(),
        }))?,
        super::ConnectFormat::Proto => {
            let message = BootstrapStatsigResponse {
                config: config_str,
                generated_at_ms,
            };
            super::proto_response(&message)
        }
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn configure_agent_gates(config: &mut Value, catalog_rev: &str) -> Result<()> {
    let overrides = AGENT_GATES.map(|(name, enabled)| {
        let hashed = statsig_key(config, name);
        let keys = if hashed == name {
            vec![name.to_owned()]
        } else {
            vec![name.to_owned(), hashed]
        };
        (keys, enabled)
    });
    let root = config
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig bootstrap config must be an object".into()))?;
    let gates = root
        .entry("feature_gates")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig feature_gates must be an object".into()))?;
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
        configure_agent_gates(&mut plain, "0123456789abcdef").unwrap();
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
        configure_agent_gates(&mut hashed, "0123456789abcdef").unwrap();
        for (name, expected) in AGENT_GATES {
            let key = djb2(name);
            assert_eq!(hashed["feature_gates"][name]["value"], expected.as_bool());
            assert_eq!(hashed["feature_gates"][&key]["value"], expected.as_bool());
        }

        // Omitted `hash_used` defaults to sha256 per Statsig spec and still emits plaintext.
        let mut omitted = json!({ "feature_gates": {} });
        configure_agent_gates(&mut omitted, "0123456789abcdef").unwrap();
        for (name, expected) in AGENT_GATES {
            let sha_key = STANDARD.encode(Sha256::digest(name.as_bytes()));
            assert_eq!(omitted["feature_gates"][name]["value"], expected.as_bool());
            assert_eq!(
                omitted["feature_gates"][&sha_key]["value"],
                expected.as_bool()
            );
        }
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
}
