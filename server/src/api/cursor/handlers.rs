//! Implements Cursor HTTP and Connect endpoints.
#[cfg(test)]
mod commit_tests;
#[cfg(test)]
#[path = "handlers/run_inference_tests.rs"]
mod run_inference_tests;

use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{DefaultBodyLimit, Extension, State},
    http::{header, HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri, Version},
    middleware::{from_fn_with_state, Next},
    response::IntoResponse,
    routing::{get, post},
    Router,
};
use futures_util::StreamExt;
use prost::Message;
use tokio::sync::OwnedSemaphorePermit;
use tower_http::decompression::RequestDecompressionLayer;

use crate::{
    api::cursor::proxy::{self, CursorProxy},
    cursor::{
        inference::{
            decode_append, subagent_models,
            upstream_sse::{prepare_upstream_headers, UpstreamRewrite},
            upstream_wire, InferenceRoute, InferenceService,
        },
        protocol::{
            connect,
            proto::{agent::v1 as agent, aiserver::v1 as ai, inference},
        },
        services::{
            account, analytics, commit_message, compatibility, entitlement::FreeEntitlementCache,
            model_catalog, official_catalog::OfficialCatalog, server_config, tab,
        },
        transport::{validate_request_id, ClientRequest, InferenceBudget, HANDSHAKE},
    },
    network::NetworkClients,
    provider::Provider,
    store::Store,
    Result,
};

const SSE_BODY_LIMIT: usize = 64 * 1024;
const UNARY_BODY_LIMIT: usize = 8 * 1024 * 1024;
const BIDI_BODY_LIMIT: usize = 32 * 1024 * 1024;
const APPEND_ROUTE_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(crate) struct TakeoverGate {
    accepting: Arc<AtomicBool>,
    proxy_active: Arc<AtomicBool>,
}

impl TakeoverGate {
    pub(crate) fn open() -> Self {
        Self {
            accepting: Arc::new(AtomicBool::new(true)),
            proxy_active: Arc::new(AtomicBool::new(true)),
        }
    }

    pub(crate) fn shared(accepting: Arc<AtomicBool>, proxy_active: Arc<AtomicBool>) -> Self {
        Self {
            accepting,
            proxy_active,
        }
    }

    fn accepts(&self, headers: &HeaderMap) -> bool {
        self.accepting.load(Ordering::Acquire)
            && (!headers.contains_key(proxy::UPSTREAM_URL_HEADER)
                || self.proxy_active.load(Ordering::Acquire))
    }
}

pub struct CursorApi {
    router: Router,
    inference: InferenceService,
}

impl CursorApi {
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    pub(crate) fn inference(&self) -> &InferenceService {
        &self.inference
    }

    pub async fn shutdown(&self) {
        self.inference.shutdown().await;
    }
}

pub fn router(store: Store, provider: Arc<dyn Provider>, clients: NetworkClients) -> CursorApi {
    let proxy = CursorProxy::cursor(clients);
    let cache_path = crate::config::managed_data_dir()
        .ok()
        .map(|dir| dir.join("cache").join("cursor-available-models.pb"));
    let official_catalog = OfficialCatalog::with_cache_path(cache_path);
    router_with_catalog(
        store,
        provider,
        proxy,
        official_catalog,
        InferenceBudget::default(),
    )
}

pub(crate) fn router_in_directory(
    store: Store,
    provider: Arc<dyn Provider>,
    clients: NetworkClients,
    budget: InferenceBudget,
    data_dir: &Path,
    gate: TakeoverGate,
) -> CursorApi {
    let proxy = CursorProxy::cursor(clients);
    let cache_path = data_dir.join("cache").join("cursor-available-models.pb");
    let official_catalog = OfficialCatalog::with_cache_path(Some(cache_path));
    router_with_catalog_and_gate(store, provider, proxy, official_catalog, budget, gate)
}

pub fn router_with_proxy(
    store: Store,
    provider: Arc<dyn Provider>,
    proxy: CursorProxy,
) -> CursorApi {
    router_with_catalog(
        store,
        provider,
        proxy,
        OfficialCatalog::new(),
        InferenceBudget::default(),
    )
}

fn router_with_catalog(
    store: Store,
    provider: Arc<dyn Provider>,
    proxy: CursorProxy,
    official_catalog: OfficialCatalog,
    budget: InferenceBudget,
) -> CursorApi {
    router_with_catalog_and_gate(
        store,
        provider,
        proxy,
        official_catalog,
        budget,
        TakeoverGate::open(),
    )
}

fn router_with_catalog_and_gate(
    store: Store,
    provider: Arc<dyn Provider>,
    proxy: CursorProxy,
    official_catalog: OfficialCatalog,
    budget: InferenceBudget,
    gate: TakeoverGate,
) -> CursorApi {
    let free_entitlements = FreeEntitlementCache::default();
    let inference_service = InferenceService::new(
        store.clone(),
        provider.clone(),
        official_catalog.clone(),
        proxy.clone(),
        budget,
    );
    let active_routes = Router::new()
        .route("/__byok-api__/healthz", get(health))
        .route("/agent.v1.AgentService/RunSSE", post(run_sse_handler))
        .route(
            "/aiserver.v1.InferenceService/RunInferenceSSE",
            post(run_inference_sse_handler).layer(DefaultBodyLimit::max(SSE_BODY_LIMIT)),
        )
        .route(
            "/aiserver.v1.BidiService/BidiAppend",
            post(bidi_handler).layer(DefaultBodyLimit::max(BIDI_BODY_LIMIT)),
        )
        .route(
            commit_message::PATH,
            post(commit_message::write_git_commit_message).with_state(
                commit_message::CommitService::new(store.clone(), provider, proxy.clone()),
            ),
        )
        .route_layer(from_fn_with_state(inference_service.clone(), while_enabled));

    let router = Router::new()
        .route(
            "/aiserver.v1.AiService/AvailableDocs",
            post(compatibility::available_docs),
        )
        .route(
            "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
            post(compatibility::effective_user_plugins),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            post(compatibility::user_privacy_mode),
        )
        .route(
            "/agent.v1.AgentService/UpdateConversationMetadata",
            post(compatibility::update_conversation_metadata),
        )
        .route(
            "/aiserver.v1.AiService/GetServerConfig",
            post(server_config::get),
        )
        .route(
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            post(server_config::get),
        )
        .route(
            "/aiserver.v1.AiService/AvailableModels",
            post(model_catalog::available_models),
        )
        .route(
            "/agent.v1.AgentService/GetUsableModels",
            post(model_catalog::usable_models),
        )
        .route(
            "/aiserver.v1.AiService/GetUsableModels",
            post(model_catalog::usable_models),
        )
        .route(
            "/aiserver.v1.NetworkService/IsConnected",
            post(is_connected),
        )
        .route(
            "/agent.v1.AgentService/GetDefaultModelForCli",
            post(model_catalog::default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            post(model_catalog::default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModel",
            post(model_catalog::default_model),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            post(model_catalog::default_model_nudge),
        )
        .route(
            "/aiserver.v1.AuthService/GetEmail",
            post(account::get_email),
        )
        .route(
            "/aiserver.v1.AuthService/GetUserMeta",
            post(account::get_user_meta),
        )
        .route("/aiserver.v1.DashboardService/GetMe", post(account::get_me))
        .route(
            "/aiserver.v1.DashboardService/GetTeams",
            post(account::get_teams),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUserProfile",
            post(account::get_user_profile),
        )
        .route(
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            post(account::current_period_usage),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
            post(account::usage_limit_status),
        )
        .route(
            analytics::BOOTSTRAP_STATSIG_PATH,
            post(analytics::bootstrap_statsig),
        )
        .route("/auth/full_stripe_profile", get(account::stripe_profile))
        .route("/auth/stripe_profile", get(account::stripe_profile))
        .merge(tab::router())
        .route_layer(DefaultBodyLimit::disable())
        .merge(active_routes)
        .route_layer(RequestDecompressionLayer::new().pass_through_unaccepted(true))
        .fallback(fallback_forward)
        .method_not_allowed_fallback(fallback_forward)
        .layer(from_fn_with_state(
            (inference_service.clone(), gate),
            enforce_takeover_gate,
        ))
        .layer(Extension(proxy))
        .layer(Extension(free_entitlements))
        .layer(Extension(inference_service.clone()))
        .layer(Extension(official_catalog))
        .with_state(store);

    CursorApi {
        router,
        inference: inference_service,
    }
}

async fn fallback_forward(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let path = request.uri().path();
    if path == "/__byok-api__"
        || path.starts_with("/__byok-api__/")
        || path == "/byok"
        || path.starts_with("/byok/")
    {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    proxy::forward(Extension(proxy), request).await
}

async fn enforce_takeover_gate(
    State((service, gate)): State<(InferenceService, TakeoverGate)>,
    request: Request<Body>,
    next: Next,
) -> Response<Body> {
    if service.is_stopped() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if request.uri().path() != "/__byok-api__/healthz" && !gate.accepts(request.headers()) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    next.run(request).await
}

async fn while_enabled(
    State(service): State<InferenceService>,
    request: Request<Body>,
    next: Next,
) -> Response<Body> {
    let generation = service.generation_token();
    tokio::select! {
        biased;
        _ = service.stopped() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        _ = generation.cancelled() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        response = next.run(request) => response,
    }
}

async fn health() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// `NetworkService/IsConnected` probe. Cursor's always-local extension checks
/// connectivity roughly 10s after any slow request starts; a 404/error here is
/// treated as "network disconnected" and aborts in-flight work (e.g. commit
/// message generation) even while the model is still streaming. Always answer
/// connected with a bare empty `IsConnectedResponse` unary protobuf so local
/// BYOK generation is never cancelled by this probe.
async fn is_connected(request: Request<Body>) -> Result<Response<Body>> {
    to_bytes(request.into_body(), UNARY_BODY_LIMIT)
        .await
        .map_err(|error| crate::Error::Protocol(format!("cannot read request body: {error}")))?;
    let payload = ai::IsConnectedResponse {}.encode_to_vec();
    let length = payload.len();
    let mut response = Response::new(Body::from(payload));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        length
            .to_string()
            .parse()
            .expect("body length is always a valid header value"),
    );
    Ok(response)
}

fn unsupported_content_encoding(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| {
            value
                .to_str()
                .map(|text| {
                    text.split(',')
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                        .any(|part| !part.eq_ignore_ascii_case("identity"))
                })
                .unwrap_or(true)
        })
}

fn is_compressed_connect_frame(body: &[u8]) -> bool {
    body.len() >= 5
        && body[0] == connect::COMPRESSION_FLAG
        && u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize == body.len() - 5
}

fn extract_sse_request_id(body: &[u8]) -> Result<String> {
    match connect::decode_unary_limited::<agent::BidiRequestId>(body, SSE_BODY_LIMIT) {
        Ok(request) if !request.request_id.is_empty() => Ok(request.request_id),
        Ok(_) => upstream_wire::sniff_bidi_request_id(body)
            .ok_or_else(|| crate::Error::Protocol("SSE request_id is required".into())),
        Err(error) if !is_compressed_connect_frame(body) && body.len() <= SSE_BODY_LIMIT => {
            upstream_wire::sniff_bidi_request_id(body).ok_or(error)
        }
        Err(error) => Err(error),
    }
}

fn rebuild_request(
    method: Method,
    uri: Uri,
    version: Version,
    headers: HeaderMap,
    body: Bytes,
) -> Request<Body> {
    let mut request = Request::new(Body::from(body));
    *request.method_mut() = method;
    *request.uri_mut() = uri;
    *request.version_mut() = version;
    *request.headers_mut() = headers;
    request
}

fn accepted() -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response
}

fn connect_stream_response(body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert("connect-protocol-version", HeaderValue::from_static("1"));
    response
}

pub(crate) fn local_stream(client: &ClientRequest, permit: OwnedSemaphorePermit) -> Response<Body> {
    let mut reader = client.subscribe_with_permit(permit);
    let stream = async_stream::stream! {
        while let Some(frame) = reader.recv().await {
            let terminal = frame
                .first()
                .is_some_and(|flags| flags & connect::END_STREAM_FLAG != 0);
            if terminal {
                drop(reader);
                yield Ok::<_, std::convert::Infallible>(frame);
                return;
            }
            yield Ok(frame);
        }
    };
    connect_stream_response(Body::from_stream(stream))
}

fn upstream_passthrough(response: Response<Body>, permit: OwnedSemaphorePermit) -> Response<Body> {
    response.map(|body| {
        Body::from_stream(async_stream::stream! {
            let _permit = permit;
            let mut stream = body.into_data_stream();
            while let Some(chunk) = stream.next().await {
                yield chunk;
            }
        })
    })
}

async fn run_sse_handler(
    Extension(inference_service): Extension<InferenceService>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    if crate::local_app::request_uses_local_cursor_token(request.headers()) {
        let _ = to_bytes(request.into_body(), SSE_BODY_LIMIT).await;
        inference_service.set_unsupported_mode(true);
        let frame = connect::encode_error_end_stream(&connect::ConnectStreamError {
            code: connect::ConnectCode::Unimplemented,
            message: "Local models require a client mode that uses RunInferenceSSE".into(),
            details: Vec::new(),
        })?;
        return Ok(connect_stream_response(Body::from(frame)));
    }
    let permit = inference_service.subscriber_permit()?;
    let response = proxy::forward(Extension(proxy), request).await?;
    Ok(upstream_passthrough(response, permit))
}

async fn run_inference_sse_handler(
    State(store): State<Store>,
    Extension(inference_service): Extension<InferenceService>,
    Extension(proxy): Extension<CursorProxy>,
    parts: axum::http::request::Parts,
    body: Bytes,
) -> Result<Response<Body>> {
    if unsupported_content_encoding(&parts.headers) {
        return Ok(StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response());
    }
    let request_id = extract_sse_request_id(&body)?;
    validate_request_id(&request_id)?;
    let permit = inference_service.subscriber_permit()?;
    let token = OfficialCatalog::token_key(&parts.headers);
    let Ok(route) =
        tokio::time::timeout(HANDSHAKE, inference_service.wait_route(&request_id, token)).await
    else {
        let mut response =
            Response::new(Body::from("RunInference timed out waiting for BidiAppend"));
        *response.status_mut() = StatusCode::REQUEST_TIMEOUT;
        return Ok(response);
    };
    match route? {
        InferenceRoute::Upstream(generation) => {
            let models = store.model_summaries().await.unwrap_or_default();
            let reserved = inference_service.catalog().slug_set(token);
            let byok = subagent_models::summary_policies(&models, &reserved);
            let mut request = Request::from_parts(parts, Body::from(body));
            prepare_upstream_headers(request.headers_mut());
            let upstream = proxy::forward(Extension(proxy), request).await?;
            let rewrite = UpstreamRewrite::new(byok, inference_service.catalog().clone(), token);
            let guard = inference_service.upstream_guard(request_id, generation);
            Ok(upstream_inference_response(
                upstream,
                rewrite,
                permit,
                Some(guard),
            ))
        }
        InferenceRoute::Local(run) => Ok(local_stream(&run.client, permit)),
    }
}

fn upstream_inference_response(
    upstream: Response<Body>,
    mut rewrite: UpstreamRewrite,
    permit: OwnedSemaphorePermit,
    guard: Option<crate::cursor::inference::UpstreamRouteGuard>,
) -> Response<Body> {
    if !upstream.status().is_success() {
        return upstream_passthrough(upstream, permit);
    }
    let (mut parts, body) = upstream.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    let stream = async_stream::stream! {
        let mut upstream = body.into_data_stream();
        let terminal = 'read: loop {
            match upstream.next().await {
                Some(Ok(bytes)) => match rewrite.ingest(bytes) {
                    Ok(frames) => for frame in frames {
                        if frame[0] & connect::END_STREAM_FLAG != 0 {
                            break 'read Ok(frame);
                        }
                        yield Ok(frame);
                    },
                    Err(error) => break Err(error),
                },
                Some(Err(_)) => break Err(crate::Error::Protocol("upstream stream interrupted".into())),
                None => match rewrite.finish() {
                    Ok(()) => return,
                    Err(error) => break Err(error),
                },
            }
        };
        drop(upstream);
        drop(rewrite);
        drop(permit);
        let frame = match terminal {
            Ok(frame) => {
                if let Some(guard) = guard {
                    guard.finish();
                }
                frame
            }
            Err(error) => {
                tracing::warn!(%error, "upstream RunInference stream rejected");
                connect::encode_error_end_stream(&connect::ConnectStreamError {
                    code: connect::ConnectCode::Unavailable,
                    message: error.to_string(),
                    details: Vec::new(),
                }).expect("Connect stream errors are serializable")
            }
        };
        yield Ok::<_, std::convert::Infallible>(frame);
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

struct ParsedBidiEnvelope {
    request_id: String,
    append_seqno: i64,
    payload: Vec<u8>,
}

impl TryFrom<ai::BidiAppendRequest> for ParsedBidiEnvelope {
    type Error = crate::Error;

    fn try_from(request: ai::BidiAppendRequest) -> Result<Self> {
        let request_id = request
            .request_id
            .map(|id| id.request_id)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| crate::Error::Protocol("BidiAppend request_id is required".into()))?;
        let payload = match (request.data.is_empty(), request.data_binary.is_empty()) {
            (true, false) => request.data_binary,
            (false, true) => hex::decode(&request.data).map_err(|error| {
                crate::Error::Protocol(format!("invalid BidiAppend hex: {error}"))
            })?,
            (true, true) => {
                return Err(crate::Error::Protocol(
                    "BidiAppend contains no AgentClientMessage".into(),
                ));
            }
            (false, false) => {
                return Err(crate::Error::Protocol(
                    "BidiAppend contains both data and data_binary".into(),
                ));
            }
        };
        Ok(Self {
            request_id,
            append_seqno: request.append_seqno,
            payload,
        })
    }
}

fn parse_bidi_envelope(body: &[u8]) -> Result<ParsedBidiEnvelope> {
    match connect::decode_unary_limited::<ai::BidiAppendRequest>(body, BIDI_BODY_LIMIT) {
        Ok(request) => request.try_into(),
        Err(error) if !is_compressed_connect_frame(body) && body.len() <= BIDI_BODY_LIMIT => {
            if let Some(sniffed) = upstream_wire::sniff_bidi_append_envelope(body) {
                return Ok(ParsedBidiEnvelope {
                    request_id: sniffed.request_id,
                    append_seqno: sniffed.append_seqno,
                    payload: sniffed.payload,
                });
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

fn legacy_agent_model_id(message: &agent::AgentClientMessage) -> Option<&str> {
    let Some(agent::agent_client_message::Message::RunRequest(run)) = message.message.as_ref()
    else {
        return None;
    };
    run.requested_model
        .as_ref()
        .map(|model| model.model_id.as_str())
        .filter(|id| !id.is_empty())
        .or_else(|| {
            run.model_details
                .as_ref()
                .map(|details| details.model_id.as_str())
                .filter(|id| !id.is_empty())
        })
}

async fn bidi_handler(
    Extension(proxy): Extension<CursorProxy>,
    Extension(inference_service): Extension<InferenceService>,
    method: Method,
    uri: Uri,
    version: Version,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response<Body>> {
    if unsupported_content_encoding(&headers) {
        return Ok(StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response());
    }
    let token = OfficialCatalog::token_key(&headers);
    let ParsedBidiEnvelope {
        request_id,
        append_seqno,
        payload,
    } = parse_bidi_envelope(&body)?;
    validate_request_id(&request_id)?;

    // Fast-path: already routed on InferenceService.
    match inference_service.route_for_append(&request_id, token)? {
        Some(InferenceRoute::Local(run)) => {
            let message = decode_append(&payload)?;
            run.client.append(append_seqno, &payload, message)?;
            return Ok(accepted());
        }
        Some(InferenceRoute::Upstream(_)) => {
            return proxy::forward(
                Extension(proxy),
                rebuild_request(method, uri, version, headers, body),
            )
            .await;
        }
        None => {}
    }

    if append_seqno > 0 {
        match inference_service
            .wait_route_for_append(&request_id, token, APPEND_ROUTE_WAIT)
            .await?
        {
            Some(InferenceRoute::Local(run)) => {
                let message = decode_append(&payload)?;
                run.client.append(append_seqno, &payload, message)?;
                return Ok(accepted());
            }
            Some(InferenceRoute::Upstream(_)) => {
                return proxy::forward(
                    Extension(proxy),
                    rebuild_request(method, uri, version, headers, body),
                )
                .await;
            }
            None => {}
        }
    }

    // Route discovery for a new RunInference request_id.
    let result = discover_bidi_route(
        proxy,
        &inference_service,
        token,
        &request_id,
        append_seqno,
        &payload,
        method,
        uri,
        version,
        headers,
        body,
    )
    .await;
    if append_seqno == 0 {
        if let Err(error) = &result {
            inference_service.fail_handshake(&request_id, token, error);
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn discover_bidi_route(
    proxy: CursorProxy,
    inference_service: &InferenceService,
    token: crate::cursor::services::official_catalog::TokenKey,
    request_id: &str,
    append_seqno: i64,
    payload: &[u8],
    method: Method,
    uri: Uri,
    version: Version,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response<Body>> {
    let inference_decode = decode_append(payload);
    if let Ok(message) = &inference_decode {
        let starts_inference = matches!(
            message.message.as_ref(),
            Some(inference::run_inference_client_message::Message::RunRequest(run))
                if !run.conversation_id.is_empty()
                    && run.requested_model.as_ref().is_some_and(|model| !model.model_id.is_empty())
        );
        if starts_inference {
            let route = inference_service
                .begin(request_id, append_seqno, payload, message, &headers)
                .await?;
            match route {
                InferenceRoute::Local(_) => return Ok(accepted()),
                InferenceRoute::Upstream(_) => {
                    return proxy::forward(
                        Extension(proxy),
                        rebuild_request(method, uri, version, headers, body),
                    )
                    .await;
                }
            }
        }
    }

    let local_only = crate::local_app::request_uses_local_cursor_token(&headers);
    let confirmed_official = |model: &str| {
        !local_only
            && (model == "auto" || inference_service.catalog().is_official_slug(token, model))
    };

    // Legacy AgentClientMessage (RunSSE mode): reject local BYOK models and mark unsupported_mode,
    // or forward confirmed official models upstream.
    if let Ok(legacy) = agent::AgentClientMessage::decode(payload) {
        if let Some(model_id) = legacy_agent_model_id(&legacy) {
            let is_local = inference_service.is_local_model(model_id, &headers).await?;
            if is_local {
                inference_service.set_unsupported_mode(true);
                return Err(crate::Error::Protocol(
                    "Local models require a client mode that uses RunInferenceSSE".into(),
                ));
            }
            if local_only {
                return Err(crate::Error::Protocol(
                    "Local Cursor requests require a configured local model on RunInferenceSSE"
                        .into(),
                ));
            }
            if !confirmed_official(model_id) {
                return Err(crate::Error::Protocol(
                    "Cursor Run model is not available locally or confirmed by the current official catalog; refresh the model list and select a model".into(),
                ));
            }
            inference_service.mark_upstream(request_id, token)?;
            return proxy::forward(
                Extension(proxy),
                rebuild_request(method, uri, version, headers, body),
            )
            .await;
        }
    }

    // Tier 2: prost failed to decode a modified RunRequest, inspect model_id via raw TLV scan.
    if let Some(sniffed) = upstream_wire::sniff_client_run_start(payload) {
        if local_only {
            return Err(crate::Error::Protocol(
                "Local Cursor requests require a decodable RunRequest".into(),
            ));
        }
        let is_local = inference_service
            .is_local_model(&sniffed.model_id, &headers)
            .await?;
        if is_local {
            let reason = inference_decode
                .err()
                .map(|err| err.to_string())
                .unwrap_or_else(|| "incomplete RunRequest".into());
            return Err(crate::Error::Protocol(format!(
                "RunRequest for local BYOK model '{}' failed protobuf decode: {reason}",
                sniffed.model_id
            )));
        }
        if confirmed_official(&sniffed.model_id) {
            tracing::warn!(
                request_id,
                model_id = %sniffed.model_id,
                "client RunRequest prost decode failed; TLV sniffer failing open to Cursor upstream"
            );
            inference_service.mark_upstream(request_id, token)?;
            return proxy::forward(
                Extension(proxy),
                rebuild_request(method, uri, version, headers, body),
            )
            .await;
        }
    }

    Err(crate::Error::Protocol(
        "first BidiAppend message must select a model".into(),
    ))
}
