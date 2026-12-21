//! Local HTTP backend Cursor talks to after takeover.

mod account;
mod analytics;
mod auto_review;
pub mod backup;
pub(crate) mod catalog;
mod commit_message;
mod compatibility;
mod context;
pub(crate) mod image_gen;
mod knowledge;
mod labeling;
mod proxy;
mod server_config;
pub(crate) mod web_tools;

pub use context::{ContextChoice, ContextPreset};

use std::{net::SocketAddr, sync::Arc};

/// Most a buffered Cursor RPC may carry. Cursor's own `BidiAppend` and
/// knowledge-base bodies are tens of kilobytes; anything near this is either a
/// bug or an attempt to exhaust memory before the local loop sees the frames.
pub(crate) const MAX_BUFFERED_BYTES: usize = 64 * 1024 * 1024;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::Extension,
    http::{HeaderValue, Request, Response, StatusCode, header},
    routing::{get, post},
};
use futures_util::StreamExt as _;
use prost::Message as _;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tower_http::decompression::RequestDecompressionLayer;

use crate::{
    Error, Result,
    calls::CallStore,
    harness,
    loop_service::{
        InferenceRoute, InferenceService, KnowledgeService,
        connect_frames::{self, ConnectCode},
        decode_append, subagent_models,
        upstream_sse::{
            EnrollmentDenialPolicy, UpstreamRewrite, prepare_upstream_headers,
            rewrite_upstream_sse_response_recorded, sanitize_enrollment_http_response_detailed,
            wrap_legacy_upstream_sse_recorded,
        },
        upstream_wire,
    },
    protocol::{
        self,
        proto::{agent::v1 as agent, aiserver::v1 as ai, inference::v1 as inference},
    },
    providers::ProviderStore,
};

pub struct Backend {
    addr: SocketAddr,
    /// Fires the graceful shutdown the axum server waits on.
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    /// The serving task. `None` once [`Backend::shutdown`] has awaited it.
    task: Option<JoinHandle<()>>,
}

/// How long [`Backend::shutdown`] waits for in-flight requests to finish.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

impl std::fmt::Debug for Backend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Backend")
            .field("addr", &self.addr)
            .field("serving", &self.task.is_some())
            .finish_non_exhaustive()
    }
}

impl Backend {
    pub async fn start(
        providers: ProviderStore,
        calls: CallStore,
        #[cfg(feature = "cursor-capture")] exchange_store: Option<cursor_capture::ExchangeStore>,
    ) -> Result<Self> {
        Self::start_with(
            providers,
            calls,
            crate::storage::data_subdir("rules")?,
            catalog::shared_settings()?,
            #[cfg(feature = "cursor-capture")]
            exchange_store,
        )
        .await
    }

    async fn start_with(
        providers: ProviderStore,
        calls: CallStore,
        rules_dir: std::path::PathBuf,
        catalog: Arc<catalog::CatalogSettings>,
        #[cfg(feature = "cursor-capture")] exchange_store: Option<cursor_capture::ExchangeStore>,
    ) -> Result<Self> {
        let knowledge = KnowledgeService::with_root(rules_dir)?;
        let web_tools_settings = web_tools::shared_settings()?;
        let web_tools_runtime = web_tools::WebToolsRuntime::new()?;
        let image_gen_settings = image_gen::shared_settings()?;
        let cache_path = crate::storage::data_dir()
            .ok()
            .map(|dir| dir.join("cache").join("cursor-available-models.pb"));
        let official_catalog = catalog::OfficialCatalog::with_cache_path(cache_path);
        let inference = InferenceService::with_settings(
            providers.clone(),
            knowledge.clone(),
            calls.clone(),
            catalog.subscribe_default_model(),
            catalog.subscribe_hide_official_models(),
            catalog.subscribe_auto_review(),
            catalog.subscribe_ask_question(),
            catalog.subscribe_subagent_mode(),
            harness::subscribe_grok_side_call_models(),
        )
        .with_official_catalog(official_catalog.clone());
        let proxy = proxy::CursorProxy::default();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let app = router(
            RouterServices {
                providers,
                calls,
                inference,
                proxy,
                knowledge,
                catalog,
                official_catalog,
                web_tools_settings,
                web_tools_runtime,
                image_gen_settings,
            },
            addr,
            #[cfg(feature = "cursor-capture")]
            exchange_store,
        );
        Ok(Self::serve(listener, addr, app))
    }

    fn serve(listener: TcpListener, addr: SocketAddr, app: Router) -> Self {
        let (shutdown, stopped) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let serving = axum::serve(listener, app).with_graceful_shutdown(async move {
                let _ = stopped.await;
            });
            if let Err(error) = serving.await {
                tracing::error!(%error, "local loop backend stopped unexpectedly");
            }
        });
        Self {
            addr,
            shutdown: Some(shutdown),
            task: Some(task),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stops the server and waits until it released the port.
    ///
    /// Requests already running get [`SHUTDOWN_GRACE`] to finish; anything
    /// longer is cut off, because a stopped backend must not keep the port.
    pub async fn shutdown(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let Some(task) = self.task.take() else {
            return;
        };
        match tokio::time::timeout(SHUTDOWN_GRACE, task).await {
            Ok(Ok(())) => tracing::debug!(addr = %self.addr, "the local loop backend stopped"),
            Ok(Err(error)) => tracing::warn!(%error, "the local loop backend task failed"),
            Err(_) => tracing::warn!(
                addr = %self.addr,
                "the local loop backend did not stop within the grace period"
            ),
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // `Drop` cannot await, so it only signals and aborts. A backend dropped
        // without `shutdown` stops serving instead of lingering detached.
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
            tracing::debug!(addr = %self.addr, "aborted the local loop backend");
        }
    }
}

/// Paths served by [`inference_routes`], in route order.
pub(crate) const INFERENCE_PATHS: [&str; 3] = [
    "/aiserver.v1.InferenceService/RunInferenceSSE",
    "/aiserver.v1.BidiService/BidiAppend",
    "/agent.v1.AgentService/RunSSE",
];

/// Paths served by [`account_routes`], in route order.
pub(crate) const ACCOUNT_PATHS: [&str; 9] = [
    "/aiserver.v1.AuthService/GetEmail",
    "/aiserver.v1.AuthService/GetUserMeta",
    "/aiserver.v1.DashboardService/GetMe",
    "/aiserver.v1.DashboardService/GetTeams",
    "/aiserver.v1.DashboardService/GetUserProfile",
    "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
    "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
    "/auth/full_stripe_profile",
    "/auth/stripe_profile",
];

/// Paths served by [`catalog_routes`], in route order.
pub(crate) const CATALOG_PATHS: [&str; 7] = [
    "/aiserver.v1.AiService/AvailableModels",
    "/agent.v1.AgentService/GetUsableModels",
    "/aiserver.v1.AiService/GetUsableModels",
    "/agent.v1.AgentService/GetDefaultModelForCli",
    "/aiserver.v1.AiService/GetDefaultModelForCli",
    "/aiserver.v1.AiService/GetDefaultModel",
    "/aiserver.v1.AiService/GetDefaultModelNudgeData",
];

/// Paths served by [`knowledge_routes`], in route order.
pub(crate) const KNOWLEDGE_PATHS: [&str; 4] = [
    "/aiserver.v1.AiService/KnowledgeBaseAdd",
    "/aiserver.v1.AiService/KnowledgeBaseList",
    "/aiserver.v1.AiService/KnowledgeBaseUpdate",
    "/aiserver.v1.AiService/KnowledgeBaseRemove",
];

/// Paths served by [`misc_routes`], in route order.
pub(crate) const MISC_PATHS: [&str; 8] = [
    "/aiserver.v1.AiService/AvailableDocs",
    "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
    "/aiserver.v1.DashboardService/GetUserPrivacyMode",
    "/agent.v1.AgentService/UpdateConversationMetadata",
    "/aiserver.v1.AiService/GetServerConfig",
    "/aiserver.v1.ServerConfigService/GetServerConfig",
    "/aiserver.v1.NetworkService/IsConnected",
    analytics::BOOTSTRAP_STATSIG_PATH,
];

/// Every Cursor RPC this backend answers. The MITM layer rewrites exactly these
/// paths to the local port; a route added below without an entry here would
/// still reach Cursor's own host.
///
/// Each path lives in the group constant next to the handler that serves it, so
/// the route table and this list cannot drift apart.
pub(crate) fn provided_paths() -> impl Iterator<Item = &'static str> {
    const GROUPS: [&[&str]; 10] = [
        &INFERENCE_PATHS,
        &labeling::LABELING_PATHS,
        &ACCOUNT_PATHS,
        &CATALOG_PATHS,
        &KNOWLEDGE_PATHS,
        &auto_review::AUTO_REVIEW_PATHS,
        &commit_message::COMMIT_MESSAGE_PATHS,
        &web_tools::WEB_TOOLS_PATHS,
        &image_gen::IMAGE_GEN_PATHS,
        &MISC_PATHS,
    ];
    GROUPS.into_iter().flatten().copied()
}

/// Whether this backend owns the request, which is what the MITM layer checks
/// before rewriting a Cursor request to the local port.
pub(crate) fn provides(head: &crate::harness::RequestHead<'_>) -> bool {
    provided_paths().any(|owned| owned == head.path)
}

struct RouterServices {
    providers: ProviderStore,
    calls: CallStore,
    inference: InferenceService,
    proxy: proxy::CursorProxy,
    knowledge: KnowledgeService,
    catalog: Arc<catalog::CatalogSettings>,
    official_catalog: catalog::OfficialCatalog,
    web_tools_settings: Arc<web_tools::WebToolsSettings>,
    web_tools_runtime: web_tools::WebToolsRuntime,
    image_gen_settings: Arc<image_gen::ImageGenSettings>,
}

fn router(
    services: RouterServices,
    listen_addr: SocketAddr,
    #[cfg(feature = "cursor-capture")] exchange_store: Option<cursor_capture::ExchangeStore>,
) -> Router {
    let RouterServices {
        providers,
        calls,
        inference,
        proxy,
        knowledge,
        catalog,
        official_catalog,
        web_tools_settings,
        web_tools_runtime,
        image_gen_settings,
    } = services;
    let router = inference_routes(Router::new())
        .merge(labeling_routes())
        .merge(account_routes())
        .merge(catalog_routes())
        .merge(knowledge_routes())
        .merge(auto_review_routes())
        .merge(commit_message_routes())
        .merge(web_tools_routes())
        .merge(image_gen_routes())
        .merge(misc_routes())
        // A browser reaches the account endpoints with a CORS preflight first.
        // That `OPTIONS` has no local handler; answering it locally would drop
        // every `access-control-*` header, so Chromium would fail the whole
        // request before Cursor ever reads a membership profile.
        .method_not_allowed_fallback(forward_method_not_allowed);
    #[cfg(feature = "cursor-capture")]
    let router = {
        let store = exchange_store.unwrap_or_else(|| cursor_capture::ExchangeStore::memory(200));
        router.merge(cursor_capture::debug_router_with(
            store,
            listen_addr.to_string(),
            cursor_capture::DEFAULT_UPSTREAM_URL,
        ))
    };
    #[cfg(not(feature = "cursor-capture"))]
    let _ = listen_addr;
    router
        .layer(axum::extract::DefaultBodyLimit::disable())
        .layer(RequestDecompressionLayer::new().pass_through_unaccepted(true))
        .layer(Extension(proxy))
        .layer(Extension(account::FreeAccountCache::default()))
        .layer(Extension(analytics::StatsigCache::default()))
        .layer(Extension(knowledge))
        .layer(Extension(inference))
        .layer(Extension(providers))
        .layer(Extension(calls))
        .layer(Extension(catalog))
        .layer(Extension(official_catalog))
        .layer(Extension(web_tools_settings))
        .layer(Extension(web_tools_runtime))
        .layer(Extension(image_gen_settings))
}

/// A request whose path is local but whose method has no handler goes upstream
/// unchanged. The one that matters is the browser's CORS preflight: answering
/// `OPTIONS` locally without `access-control-*` headers makes Chromium fail the
/// whole request, so Cursor never reads an account or membership response.
async fn forward_method_not_allowed(
    Extension(proxy): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    proxy::forward_request(&proxy, request).await
}

fn inference_routes(router: Router) -> Router {
    router
        .route(INFERENCE_PATHS[0], post(run_inference_sse))
        .route(INFERENCE_PATHS[1], post(bidi_append))
        .route(INFERENCE_PATHS[2], post(run_sse))
}

fn labeling_routes() -> Router {
    Router::new()
        .route(
            labeling::LABELING_PATHS[0],
            post(labeling::record_followup_classification),
        )
        .route(
            labeling::LABELING_PATHS[1],
            post(labeling::record_post_turn_labeling),
        )
}

fn account_routes() -> Router {
    Router::new()
        .route(ACCOUNT_PATHS[0], post(account::get_email))
        .route(ACCOUNT_PATHS[1], post(account::get_user_meta))
        .route(ACCOUNT_PATHS[2], post(account::get_me))
        .route(ACCOUNT_PATHS[3], post(account::get_teams))
        .route(ACCOUNT_PATHS[4], post(account::get_user_profile))
        .route(ACCOUNT_PATHS[5], post(account::current_period_usage))
        .route(ACCOUNT_PATHS[6], post(account::usage_limit_status))
        .route(ACCOUNT_PATHS[7], get(account::stripe_profile))
        .route(ACCOUNT_PATHS[8], get(account::stripe_profile))
}

fn catalog_routes() -> Router {
    Router::new()
        .route(CATALOG_PATHS[0], post(catalog::available_models))
        .route(CATALOG_PATHS[1], post(catalog::usable_models))
        .route(CATALOG_PATHS[2], post(catalog::usable_models))
        .route(CATALOG_PATHS[3], post(catalog::default_model_for_cli))
        .route(CATALOG_PATHS[4], post(catalog::default_model_for_cli))
        .route(CATALOG_PATHS[5], post(catalog::default_model))
        .route(CATALOG_PATHS[6], post(catalog::default_model_nudge))
}

fn knowledge_routes() -> Router {
    Router::new()
        .route(KNOWLEDGE_PATHS[0], post(knowledge::add))
        .route(KNOWLEDGE_PATHS[1], post(knowledge::list))
        .route(KNOWLEDGE_PATHS[2], post(knowledge::update))
        .route(KNOWLEDGE_PATHS[3], post(knowledge::remove))
}

fn auto_review_routes() -> Router {
    Router::new().route(
        auto_review::AUTO_REVIEW_PATHS[0],
        post(auto_review::classify),
    )
}

fn commit_message_routes() -> Router {
    Router::new().route(
        commit_message::COMMIT_MESSAGE_PATHS[0],
        post(commit_message::generate),
    )
}

fn web_tools_routes() -> Router {
    Router::new()
        .route(
            web_tools::WEB_TOOLS_PATHS[0],
            post(web_tools::run_web_search),
        )
        .route(
            web_tools::WEB_TOOLS_PATHS[1],
            post(web_tools::run_web_fetch),
        )
}

fn image_gen_routes() -> Router {
    Router::new().route(
        image_gen::IMAGE_GEN_PATHS[0],
        post(image_gen::run_generate_image),
    )
}

fn misc_routes() -> Router {
    Router::new()
        .route(MISC_PATHS[0], post(compatibility::empty_metadata))
        .route(MISC_PATHS[1], post(compatibility::empty_metadata))
        .route(MISC_PATHS[2], post(compatibility::empty_metadata))
        .route(
            MISC_PATHS[3],
            post(compatibility::update_conversation_metadata),
        )
        .route(MISC_PATHS[4], post(server_config::get))
        .route(MISC_PATHS[5], post(server_config::get))
        .route(MISC_PATHS[6], post(is_connected))
        .route(MISC_PATHS[7], post(analytics::bootstrap_statsig))
}

async fn is_connected() -> Result<Response<Body>> {
    Ok(proto_bytes_response(protocol::encode_message(
        &ai::IsConnectedResponse {},
    )?))
}

const SSE_REQUEST_LIMIT: usize = 64 * 1024;

fn connect_stream_response(body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
        .headers_mut()
        .insert("connect-protocol-version", HeaderValue::from_static("1"));
    response
}

fn is_compressed_connect_frame(body: &[u8]) -> bool {
    body.len() >= 5
        && body[0] == connect_frames::COMPRESSION_FLAG
        && usize::try_from(u32::from_be_bytes([body[1], body[2], body[3], body[4]]))
            .is_ok_and(|len| len == body.len() - 5)
}

fn extract_sse_request_id(body: &[u8]) -> Result<String> {
    let id =
        match connect_frames::decode_unary_limited::<agent::BidiRequestId>(body, SSE_REQUEST_LIMIT)
        {
            Ok(request) if !request.request_id.is_empty() => request.request_id,
            Ok(_) => upstream_wire::sniff_bidi_request_id(body)
                .ok_or_else(|| Error::Protocol("RunInference request_id is required".into()))?,
            Err(error) if !is_compressed_connect_frame(body) && body.len() <= SSE_REQUEST_LIMIT => {
                upstream_wire::sniff_bidi_request_id(body).ok_or(error)?
            }
            Err(error) => return Err(error),
        };
    if id.is_empty() {
        return Err(Error::Protocol(
            "RunInference request_id is required".into(),
        ));
    }
    Ok(id)
}

struct ParsedBidiEnvelope {
    request_id: String,
    append_seqno: i64,
    payload: Vec<u8>,
}

fn parse_bidi_envelope(body: &[u8]) -> Result<ParsedBidiEnvelope> {
    match connect_frames::decode_unary_limited::<ai::BidiAppendRequest>(body, MAX_BUFFERED_BYTES) {
        Ok(mut request) => {
            let request_id = request
                .request_id
                .take()
                .map(|id| id.request_id)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| Error::Protocol("BidiAppend request_id is required".into()))?;
            let payload = if request.data_binary.is_empty() {
                hex::decode(&request.data)
                    .map_err(|error| Error::Protocol(format!("invalid BidiAppend hex: {error}")))?
            } else {
                std::mem::take(&mut request.data_binary)
            };
            Ok(ParsedBidiEnvelope {
                request_id,
                append_seqno: request.append_seqno,
                payload,
            })
        }
        Err(error) if !is_compressed_connect_frame(body) && body.len() <= MAX_BUFFERED_BYTES => {
            let sniffed = upstream_wire::sniff_bidi_append_envelope(body).ok_or(error)?;
            if sniffed.request_id.is_empty() {
                return Err(Error::Protocol("BidiAppend request_id is required".into()));
            }
            Ok(ParsedBidiEnvelope {
                request_id: sniffed.request_id,
                append_seqno: sniffed.append_seqno,
                payload: sniffed.payload,
            })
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

fn legacy_agent_run_start(message: &agent::AgentClientMessage) -> Option<(&str, &str)> {
    let Some(agent::agent_client_message::Message::RunRequest(run)) = message.message.as_ref()
    else {
        return None;
    };
    let model_id = legacy_agent_model_id(message)?;
    Some((run.conversation_id.as_deref().unwrap_or(""), model_id))
}

async fn run_sse(
    Extension(proxy): Extension<proxy::CursorProxy>,
    Extension(inference_service): Extension<InferenceService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    if harness::request_uses_local_cursor_token(request.headers()) {
        let _ = read_body(request.into_body()).await;
        let frame = connect_frames::static_error_end_stream(
            ConnectCode::Unimplemented,
            "Local models require a client mode that uses RunInferenceSSE",
        );
        return Ok(connect_stream_response(Body::from(frame)));
    }
    let (mut parts, body) = buffered(request).await?;
    let legacy_stream = extract_sse_request_id(&body)
        .ok()
        .and_then(|request_id| inference_service.claim_legacy_stream(&request_id));
    prepare_upstream_headers(&mut parts.headers);
    let upstream = match proxy::forward_bytes(&proxy, parts, body).await {
        Ok(response) => response,
        Err(error) => {
            if let Some(stream) = legacy_stream {
                stream.failed(&error).await;
            }
            return Err(error);
        }
    };
    if let Some(stream) = legacy_stream {
        return Ok(wrap_legacy_upstream_sse_recorded(upstream, stream).await);
    }
    Ok(upstream)
}

fn attach_body_drop_guard<G: Send + 'static>(response: Response<Body>, guard: G) -> Response<Body> {
    let (parts, body) = response.into_parts();
    let stream = async_stream::stream! {
        let _guard = guard;
        let mut inner = body.into_data_stream();
        while let Some(chunk) = inner.next().await {
            yield chunk;
        }
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

async fn run_inference_sse(
    Extension(providers): Extension<ProviderStore>,
    Extension(official_catalog): Extension<catalog::OfficialCatalog>,
    Extension(inference_service): Extension<InferenceService>,
    Extension(proxy): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (mut parts, body) = buffered(request).await?;
    let request_id = extract_sse_request_id(&body)?;
    match inference_service.wait_route(&request_id).await? {
        InferenceRoute::Upstream => {
            let mut subscription = inference_service.subscribe_upstream(request_id);
            let (recorder, cancel) = subscription.take_recorder();
            let enrollment_policy = EnrollmentDenialPolicy::from_headers(&parts.headers);
            let token = catalog::OfficialCatalog::token_key(&parts.headers);
            let local_models = providers.configured_models();
            let reserved = official_catalog.slug_set(token);
            let byok = subagent_models::summary_policies(&local_models, &reserved);
            prepare_upstream_headers(&mut parts.headers);
            let upstream = match proxy::forward_bytes(&proxy, parts, body).await {
                Ok(response) => response,
                Err(error) => {
                    if let Some(recorder) = recorder {
                        recorder.failed(&error).await;
                    }
                    drop(cancel);
                    drop(subscription);
                    return Err(error);
                }
            };
            let rewrite = UpstreamRewrite::new(byok, official_catalog, token, enrollment_policy);
            let response =
                rewrite_upstream_sse_response_recorded(upstream, rewrite, recorder, cancel).await;
            if !response.status().is_success() {
                drop(subscription);
                return Ok(response);
            }
            Ok(attach_body_drop_guard(response, subscription))
        }
        InferenceRoute::Local(run) => {
            let (mut receiver, subscription) = inference_service.subscribe(request_id, run);
            let stream = async_stream::stream! {
                let _subscription = subscription;
                while let Some(frame) = receiver.recv().await {
                    let complete = protocol::chunk_ends_stream(&frame);
                    yield Ok::<Bytes, std::convert::Infallible>(frame);
                    if complete {
                        return;
                    }
                }
            };
            Ok(connect_stream_response(Body::from_stream(stream)))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BidiFailureScope {
    InitialFrame,
    FollowupFrame,
}

async fn forward_recorded_bidi_append(
    proxy: &proxy::CursorProxy,
    mut parts: axum::http::request::Parts,
    body: Bytes,
    recorder: Option<crate::calls::CallRecorder>,
    scope: BidiFailureScope,
) -> Result<Response<Body>> {
    let enrollment_policy = EnrollmentDenialPolicy::from_headers(&parts.headers);
    prepare_upstream_headers(&mut parts.headers);
    let response = match proxy::forward_bytes(proxy, parts, body).await {
        Ok(response) => response,
        Err(error) => {
            if scope == BidiFailureScope::InitialFrame
                && let Some(recorder) = recorder
            {
                recorder.failed(&error).await;
            }
            return Err(error);
        }
    };
    let sanitized = sanitize_enrollment_http_response_detailed(response, enrollment_policy).await;
    let should_fail = !sanitized.response.status().is_success()
        && (scope == BidiFailureScope::InitialFrame || sanitized.is_non_retryable_auth_denial());
    if should_fail && let Some(recorder) = recorder {
        recorder.response_headers(sanitized.status).await;
        let detail = sanitized
            .error_detail
            .unwrap_or_else(|| format!("Cursor upstream returned HTTP {}", sanitized.status));
        recorder.failed(&Error::Provider(detail)).await;
    }
    Ok(sanitized.response)
}

async fn legacy_bidi_recorder_and_scope(
    inference_service: &InferenceService,
    request_id: &str,
    payload: &[u8],
    headers: &axum::http::HeaderMap,
) -> (Option<crate::calls::CallRecorder>, BidiFailureScope) {
    let run_start = agent::AgentClientMessage::decode(payload)
        .ok()
        .and_then(|legacy| {
            legacy_agent_run_start(&legacy).map(|(conversation_id, model_id)| {
                (conversation_id.to_owned(), model_id.to_owned())
            })
        });
    if let Some((conversation_id, model_id)) = run_start {
        return (
            Some(
                inference_service
                    .start_legacy_upstream_call(request_id, &conversation_id, &model_id, headers)
                    .await,
            ),
            BidiFailureScope::InitialFrame,
        );
    }
    (
        inference_service.upstream_recorder(request_id),
        BidiFailureScope::FollowupFrame,
    )
}

async fn bidi_append(
    Extension(proxy): Extension<proxy::CursorProxy>,
    Extension(inference_service): Extension<InferenceService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let ParsedBidiEnvelope {
        request_id,
        append_seqno,
        payload,
    } = parse_bidi_envelope(&body)?;
    let candidate = decode_append(&payload);
    let start = candidate.as_ref().ok().filter(|message| {
        matches!(
            message.message.as_ref(),
            Some(inference::run_inference_client_message::Message::RunRequest(run))
                if !run.conversation_id.is_empty()
                    && run.requested_model.as_ref().is_some_and(|model| !model.model_id.is_empty())
        )
    });
    let route = match start {
        Some(start) => Some(
            inference_service
                .begin_with_headers(&request_id, start, &parts.headers)
                .await?,
        ),
        None => inference_service.followup_route(&request_id).await?,
    };
    if let Some(route) = route {
        match route {
            InferenceRoute::Local(run) => {
                let message = candidate
                    .map_err(|_| Error::Protocol("invalid RunInference client message".into()))?;
                run.append_raw(append_seqno, &payload, message).await?;
                let mut response = Response::new(Body::empty());
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/proto"),
                );
                return Ok(response);
            }
            InferenceRoute::Upstream => {
                let recorder = inference_service.upstream_recorder(&request_id);
                let scope = if start.is_some() {
                    BidiFailureScope::InitialFrame
                } else {
                    BidiFailureScope::FollowupFrame
                };
                let finished = candidate.as_ref().is_ok_and(|message| {
                    matches!(
                        message.message,
                        Some(inference::run_inference_client_message::Message::FinishRun(
                            _
                        ))
                    )
                });
                let response =
                    forward_recorded_bidi_append(&proxy, parts, body, recorder, scope).await?;
                if finished {
                    inference_service.finish(&request_id);
                }
                return Ok(response);
            }
        }
    }

    // Fallback protection: never leak local `custom:` or BYOK models onto
    // `api2.cursor.sh` when a client uses legacy `AgentClientMessage` (`RunSSE`)
    // or a modified `RunRequest` whose protobuf decode failed.
    if let Err(error) = reject_local_model_fallback(
        &inference_service,
        &parts.headers,
        &payload,
        append_seqno,
        &request_id,
    ) {
        if append_seqno == 0 {
            inference_service.fail_handshake(&request_id, &error);
        }
        return Err(error);
    }

    let (legacy_recorder, scope) =
        legacy_bidi_recorder_and_scope(&inference_service, &request_id, &payload, &parts.headers)
            .await;
    forward_recorded_bidi_append(&proxy, parts, body, legacy_recorder, scope).await
}

fn reject_local_model_fallback(
    inference_service: &InferenceService,
    headers: &axum::http::HeaderMap,
    payload: &[u8],
    append_seqno: i64,
    request_id: &str,
) -> Result<()> {
    let local_only = harness::request_uses_local_cursor_token(headers);
    if let Ok(legacy) = agent::AgentClientMessage::decode(payload)
        && let Some(model_id) = legacy_agent_model_id(&legacy)
    {
        if inference_service.is_local_model(model_id, headers)? {
            tracing::warn!(
                request_id,
                model_id,
                "rejected local model on legacy AgentClientMessage BidiAppend"
            );
            return Err(Error::Protocol(
                "Local models require a client mode that uses RunInferenceSSE".into(),
            ));
        }
        if local_only {
            return Err(Error::Protocol(
                "Local Cursor requests require a configured local model on RunInferenceSSE".into(),
            ));
        }
    }
    if let Some(sniffed) = upstream_wire::sniff_client_run_start(payload) {
        if inference_service.is_local_model(&sniffed.model_id, headers)? {
            tracing::warn!(
                request_id,
                model_id = %sniffed.model_id,
                "rejected undecodable RunRequest for local model instead of leaking upstream"
            );
            return Err(Error::Protocol(format!(
                "RunRequest for local model '{}' failed protobuf decode and cannot be forwarded upstream",
                sniffed.model_id
            )));
        }
        if local_only && append_seqno == 0 {
            return Err(Error::Protocol(
                "Local Cursor requests require a decodable RunRequest".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) async fn buffered(
    request: Request<Body>,
) -> Result<(axum::http::request::Parts, Bytes)> {
    let (parts, body) = request.into_parts();
    Ok((parts, read_body(body).await?))
}

/// Reads a whole request body, refusing anything past [`MAX_BUFFERED_BYTES`].
pub(crate) async fn read_body(body: Body) -> Result<Bytes> {
    to_bytes(body, MAX_BUFFERED_BYTES)
        .await
        .map_err(|error| crate::Error::Protocol(format!("cannot read request body: {error}")))
}

/// Wire encoding a Connect unary request expects in its response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectFormat {
    Proto,
    Json,
}

impl ConnectFormat {
    pub(crate) fn from_headers(headers: &axum::http::HeaderMap) -> Self {
        let is_json = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|content_type| {
                content_type.split(';').next().is_some_and(|media_type| {
                    media_type.trim().eq_ignore_ascii_case("application/json")
                })
            });
        if is_json { Self::Json } else { Self::Proto }
    }
}

/// Encodes `message` as an `application/proto` response.
pub(crate) fn proto_response(message: &impl prost::Message) -> Response<Body> {
    proto_bytes_response(message.encode_to_vec())
}

/// Wraps an already-encoded protobuf body as an `application/proto` response.
pub(crate) fn proto_bytes_response(body: impl Into<Bytes>) -> Response<Body> {
    typed_bytes_response(body, "application/proto")
}

/// Encodes `value` as an `application/json` response.
pub(crate) fn json_response(value: &impl serde::Serialize) -> Result<Response<Body>> {
    Ok(json_bytes_response(serde_json::to_vec(value)?))
}

/// Wraps an already-encoded JSON body as an `application/json` response.
pub(crate) fn json_bytes_response(body: impl Into<Bytes>) -> Response<Body> {
    typed_bytes_response(body, "application/json")
}

fn typed_bytes_response(body: impl Into<Bytes>, content_type: &'static str) -> Response<Body> {
    let body = body.into();
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    response
}

/// Resolves a local-vs-forward decision for an account RPC. `local` runs only
/// when the request carries this app's own Cursor token; the body is drained so
/// the client sees a complete request/response pair either way.
pub(crate) async fn local_or_forward(
    proxy: &proxy::CursorProxy,
    request: Request<Body>,
    local: impl FnOnce() -> Response<Body>,
) -> Result<Response<Body>> {
    respond_or_forward(proxy, request, |headers| {
        harness::request_uses_local_cursor_token(headers).then(local)
    })
    .await
}

/// Resolves a local-vs-forward decision using `local(headers)`. When a local
/// response is returned, the request body is drained and any `Origin` header is
/// mirrored for browser `fetch` callers.
pub(crate) async fn respond_or_forward(
    proxy: &proxy::CursorProxy,
    request: Request<Body>,
    local: impl FnOnce(&axum::http::HeaderMap) -> Option<Response<Body>>,
) -> Result<Response<Body>> {
    if let Some(response) = local(request.headers()) {
        let origin = request.headers().get(header::ORIGIN).cloned();
        read_body(request.into_body()).await?;
        return Ok(account::with_cors_headers(response, origin));
    }
    proxy::forward_request(proxy, request).await
}

#[cfg(test)]
pub(crate) fn local_cursor_authorization_for_test() -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"cursor-local-user"}"#);
    format!("Bearer {header}.{payload}.cursor-local-user")
}

#[cfg(test)]
pub(crate) fn router_for_test(knowledge: KnowledgeService, proxy: proxy::CursorProxy) -> Router {
    router_with_inference_for_test(knowledge, proxy).0
}

#[cfg(test)]
fn router_with_inference_for_test(
    knowledge: KnowledgeService,
    proxy: proxy::CursorProxy,
) -> (Router, InferenceService) {
    let (app, inference, _) = router_with_calls_for_test(knowledge, proxy);
    (app, inference)
}

#[cfg(test)]
fn router_with_calls_for_test(
    knowledge: KnowledgeService,
    proxy: proxy::CursorProxy,
) -> (Router, InferenceService, CallStore) {
    // The store owns the file for the test's lifetime, so the directory has to
    // outlive this function.
    let directory = tempfile::tempdir().expect("temporary call store").keep();
    let providers =
        ProviderStore::at(directory.join("providers.json")).expect("temporary provider store");
    let calls = CallStore::at(directory.join("calls.db"));
    let catalog = catalog::CatalogSettings::at(directory.join("catalog.json"));
    let official_catalog = catalog::OfficialCatalog::new();
    let web_tools_settings = web_tools::WebToolsSettings::at(directory.join("web-tools.json"));
    let web_tools_runtime = web_tools::WebToolsRuntime::new().expect("temporary web tools runtime");
    let image_gen_settings = image_gen::ImageGenSettings::at(directory.join("image-gen.json"));
    let (_, grok_side_call_models) =
        tokio::sync::watch::channel(harness::GrokSideCallModels::default());
    let inference = InferenceService::with_settings(
        providers.clone(),
        knowledge.clone(),
        calls.clone(),
        catalog.subscribe_default_model(),
        catalog.subscribe_hide_official_models(),
        catalog.subscribe_auto_review(),
        catalog.subscribe_ask_question(),
        catalog.subscribe_subagent_mode(),
        grok_side_call_models,
    )
    .with_official_catalog(official_catalog.clone());
    let app = router(
        RouterServices {
            providers,
            calls: calls.clone(),
            inference: inference.clone(),
            proxy,
            knowledge,
            catalog: Arc::new(catalog),
            official_catalog,
            web_tools_settings: Arc::new(web_tools_settings),
            web_tools_runtime,
            image_gen_settings: Arc::new(image_gen_settings),
        },
        "127.0.0.1:0".parse().expect("loopback test address"),
        #[cfg(feature = "cursor-capture")]
        None,
    );
    (app, inference, calls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::proto::{agent::v1 as agent, aiserver::v1 as ai, inference::v1 as pb};
    use axum::{
        body::Body,
        http::{HeaderValue, Request, StatusCode, header},
        response::Response,
    };
    use prost::Message;
    use tower::ServiceExt;

    fn custom_model_id() -> String {
        "custom:missing/model".into()
    }

    #[test]
    fn every_provided_path_has_a_route_and_no_path_is_listed_twice() {
        let owned: Vec<&str> = provided_paths().collect();
        assert_eq!(
            owned.len(),
            3 + 2 + 9 + 7 + 4 + 1 + 1 + 2 + 1 + 8,
            "route count changed"
        );
        for (index, path) in owned.iter().enumerate() {
            assert!(
                path.starts_with('/') && !path.contains("//"),
                "{path} is not a request path"
            );
            assert!(
                !owned[..index].contains(path),
                "{path} is listed twice; `route` would panic on a duplicate"
            );
        }
    }

    /// A stand-in for Cursor's upstream host. Every forwarded request gets a
    /// CORS reply, so tests that exercise the method fallback stay offline.
    async fn upstream_stub() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().fallback(|| async {
            let mut response = Response::new(Body::empty());
            response.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("vscode-file://vscode-app"),
            );
            response.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                HeaderValue::from_static("true"),
            );
            response
        });
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), task)
    }

    #[tokio::test]
    async fn every_provided_path_is_actually_served_locally() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let (upstream, server) = upstream_stub().await;
        let router = router_for_test(knowledge, proxy::CursorProxy::at(&upstream));
        for path in provided_paths() {
            // `DELETE` has no local handler: a registered path forwards it to the
            // stub, an unregistered one is still a 404.
            let response = router
                .clone()
                .oneshot(Request::delete(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "{path} is advertised to the MITM layer but has no local route"
            );
        }
        let response = router
            .oneshot(
                Request::delete("/not-a-local-path")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        server.abort();
    }

    /// Chromium sends `OPTIONS` before a `fetch` that carries `Authorization`.
    /// A local 405 without CORS headers makes it drop the whole request; the
    /// preflight has to reach the upstream exactly like Cursor's own traffic.
    #[tokio::test]
    async fn a_cors_preflight_is_forwarded_to_the_upstream() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let (upstream, server) = upstream_stub().await;
        let router = router_for_test(knowledge, proxy::CursorProxy::at(&upstream));
        let response = router
            .oneshot(
                Request::builder()
                    .method(axum::http::Method::OPTIONS)
                    .uri("/auth/full_stripe_profile")
                    .header(header::ORIGIN, "vscode-file://vscode-app")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "authorization")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|value| value.to_str().ok()),
            Some("vscode-file://vscode-app")
        );
        server.abort();
    }

    async fn append(
        router: &Router,
        request_id: &str,
        seqno: i64,
        message: pb::RunInferenceClientMessage,
    ) {
        let payload = message.encode_to_vec();
        let body = protocol::encode_message(&ai::BidiAppendRequest {
            data: String::new(),
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: seqno,
            data_binary: payload,
        })
        .unwrap();
        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn custom_model_starts_a_local_inference_run() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        std::fs::write(
            root.path().join("rules").join("local-always.md"),
            "使用中文输出结果",
        )
        .unwrap();
        let router = router_for_test(knowledge, proxy::CursorProxy::default());
        append(
            &router,
            "inference-test",
            0,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::RunRequest(
                    pb::RunInferenceRunRequest {
                        conversation_id: "conversation-test".into(),
                        requested_model: Some(pb::InferenceRequestedModel {
                            model_id: custom_model_id(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            },
        )
        .await;
        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        protocol::encode_message(&agent::BidiRequestId {
                            request_id: "inference-test".into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        let frame = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
            .await
            .expect("run ready must arrive")
            .expect("stream started")
            .unwrap();
        let ready: pb::RunInferenceServerMessage = protocol::decode_unary(&frame).unwrap();
        let Some(pb::run_inference_server_message::Message::RunReady(ready)) = ready.message else {
            panic!("expected RunReady");
        };
        assert_eq!(ready.non_file_rules.len(), 1);
        assert_eq!(ready.non_file_rules[0].full_path, "local-always");
        assert_eq!(ready.non_file_rules[0].content, "使用中文输出结果");
        assert_eq!(
            ready.non_file_rules[0].source,
            i32::from(agent::CursorRuleSource::User)
        );
    }

    #[tokio::test]
    async fn out_of_order_bidi_append_completes_local_inference_run() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let router = router_for_test(knowledge, proxy::CursorProxy::default());
        append(
            &router,
            "ooo-run",
            0,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::RunRequest(
                    pb::RunInferenceRunRequest {
                        conversation_id: "conversation-ooo".into(),
                        requested_model: Some(pb::InferenceRequestedModel {
                            model_id: custom_model_id(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            },
        )
        .await;
        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        protocol::encode_message(&agent::BidiRequestId {
                            request_id: "ooo-run".into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        let first = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
            .await
            .expect("run ready must arrive")
            .expect("stream started")
            .unwrap();
        let ready: pb::RunInferenceServerMessage = protocol::decode_unary(&first).unwrap();
        assert!(
            matches!(
                ready.message,
                Some(pb::run_inference_server_message::Message::RunReady(_))
            ),
            "expected RunReady first"
        );

        // Send seqno 2 (`FinishRun`) before seqno 1 (`ClientHeartbeat`), as happens
        // under Cursor's concurrent `AppendWindow(32)`.
        append(
            &router,
            "ooo-run",
            2,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::FinishRun(
                    pb::RunInferenceFinishRun {
                        aborted: false,
                        ..Default::default()
                    },
                )),
            },
        )
        .await;
        // Stream must still stay open while waiting for seqno 1.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), stream.next())
                .await
                .is_err(),
            "FinishRun at seqno 2 must wait for missing seqno 1"
        );

        append(
            &router,
            "ooo-run",
            1,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::ClientHeartbeat(
                    pb::RunInferenceClientHeartbeat::default(),
                )),
            },
        )
        .await;
        let end_frame = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
            .await
            .expect("end-of-stream must arrive once seqno 1 fills the gap")
            .expect("end-of-stream frame")
            .unwrap();
        assert!(
            protocol::chunk_ends_stream(&end_frame),
            "expected Connect end-of-stream frame"
        );
    }

    #[tokio::test]
    async fn shutdown_releases_the_port_and_drop_stops_serving() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let app = router_for_test(knowledge.clone(), proxy::CursorProxy::default());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let backend = Backend::serve(listener, addr, app);
        assert_eq!(backend.addr(), addr);

        backend.shutdown().await;

        // The port must be bindable again: a stopped backend cannot keep it.
        let rebound = TcpListener::bind(addr)
            .await
            .expect("the port was released");
        drop(rebound);

        let app = router_for_test(knowledge, proxy::CursorProxy::default());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let backend = Backend::serve(listener, addr, app);
        drop(backend);

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let rebound = TcpListener::bind(addr)
            .await
            .expect("Drop stopped the server");
        drop(rebound);
    }

    #[cfg(feature = "cursor-capture")]
    #[tokio::test]
    async fn start_without_a_store_uses_memory_and_serves_the_debug_ui() {
        let root = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
        let calls = CallStore::at(root.path().join("calls.db"));
        let catalog = Arc::new(catalog::CatalogSettings::at(
            root.path().join("catalog.json"),
        ));
        let backend =
            Backend::start_with(providers, calls, root.path().join("rules"), catalog, None)
                .await
                .unwrap();
        let url = format!("http://{}/__debuger__/", backend.addr());
        let response = reqwest::Client::new().get(&url).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let html = response.text().await.unwrap();
        assert!(html.contains("Cursor 协议调试器"), "{html}");
        backend.shutdown().await;
    }

    #[cfg(feature = "cursor-capture")]
    #[tokio::test]
    async fn router_for_test_serves_the_debug_api_on_the_backend_port() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let app = router_for_test(knowledge, proxy::CursorProxy::default());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/__debuger__/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let payload: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), MAX_BUFFERED_BYTES)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(payload["running"], true);
        assert_eq!(payload["debugPath"], "/__debuger__/");
    }

    #[cfg(not(feature = "cursor-capture"))]
    #[tokio::test]
    async fn debug_ui_is_absent_when_the_feature_is_off() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let app = router_for_test(knowledge, proxy::CursorProxy::default());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/__debuger__/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "the debug UI must not ship in default builds"
        );
    }

    #[tokio::test]
    async fn run_sse_returns_connect_unimplemented_on_local_token_and_forwards_real_token() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                "/agent.v1.AgentService/RunSSE",
                post(|| async { (StatusCode::OK, "upstream-run-sse") }),
            );
            let _ = axum::serve(listener, app).await;
        });
        let app = router_for_test(knowledge, proxy::CursorProxy::at(&format!("http://{addr}")));

        // Local-only Cursor token gets Connect Unimplemented end-stream frame.
        let local_resp = app
            .clone()
            .oneshot(
                Request::post("/agent.v1.AgentService/RunSSE")
                    .header(header::AUTHORIZATION, local_cursor_authorization_for_test())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(local_resp.status(), StatusCode::OK);
        let bytes = to_bytes(local_resp.into_body(), 4096).await.unwrap();
        assert!(bytes.len() >= 5);
        assert_ne!(bytes[0] & connect_frames::END_STREAM_FLAG, 0);
        let parsed = connect_frames::decode_end_stream(&bytes[5..]).unwrap();
        assert!(
            matches!(parsed, connect_frames::EndStream::Error { ref code, ref message }
                if code == "unimplemented" && message.contains("RunInferenceSSE")),
            "unexpected RunSSE error: {parsed:?}"
        );

        // Real Cursor token stream-forwards upstream.
        let real_resp = app
            .oneshot(
                Request::post("/agent.v1.AgentService/RunSSE")
                    .header(header::AUTHORIZATION, "Bearer real-cursor-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(real_resp.status(), StatusCode::OK);
        let real_body = to_bytes(real_resp.into_body(), 4096).await.unwrap();
        assert_eq!(real_body.as_ref(), b"upstream-run-sse");
        server.abort();
    }

    #[tokio::test]
    async fn run_inference_sse_rejects_empty_request_id_immediately() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let app = router_for_test(knowledge, proxy::CursorProxy::default());
        let response = app
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        protocol::encode_message(&agent::BidiRequestId {
                            request_id: String::new(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn bidi_append_rejects_custom_model_on_legacy_agent_message_instead_of_leaking_upstream()
    {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hit_clone = Arc::clone(&hit);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new().fallback(move || {
                let hit_clone = Arc::clone(&hit_clone);
                async move {
                    hit_clone.store(true, std::sync::atomic::Ordering::SeqCst);
                    StatusCode::OK
                }
            });
            let _ = axum::serve(listener, app).await;
        });

        let app = router_for_test(knowledge, proxy::CursorProxy::at(&format!("http://{addr}")));
        let legacy_payload = agent::AgentClientMessage {
            message: Some(agent::agent_client_message::Message::RunRequest(
                agent::AgentRunRequest {
                    model_details: Some(agent::ModelDetails {
                        model_id: "custom:acme/gpt-5".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
        .encode_to_vec();
        let body = protocol::encode_message(&ai::BidiAppendRequest {
            data: String::new(),
            request_id: Some(ai::BidiRequestId {
                request_id: "legacy-custom".into(),
            }),
            append_seqno: 0,
            data_binary: legacy_payload,
        })
        .unwrap();

        let response = app
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .header(header::AUTHORIZATION, "Bearer real-token")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(
            !hit.load(std::sync::atomic::Ordering::SeqCst),
            "custom: model must never be forwarded to upstream"
        );
        server.abort();
    }

    #[tokio::test]
    async fn bidi_append_sanitizes_upstream_403_enrollment_denial() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new().fallback(|| async {
                (
                    StatusCode::FORBIDDEN,
                    r#"{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}"#,
                )
            });
            let _ = axum::serve(listener, app).await;
        });

        let app = router_for_test(knowledge, proxy::CursorProxy::at(&format!("http://{addr}")));
        let start = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-official".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: "claude-4.5-sonnet".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
        .encode_to_vec();
        let body = protocol::encode_message(&ai::BidiAppendRequest {
            data: String::new(),
            request_id: Some(ai::BidiRequestId {
                request_id: "official-403".into(),
            }),
            append_seqno: 0,
            data_binary: start,
        })
        .unwrap();

        let response = app
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .header(header::AUTHORIZATION, "Bearer real-token")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let resp_body = to_bytes(response.into_body(), 4096).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&resp_body).unwrap();
        assert_eq!(parsed["code"], "unavailable");
        assert!(
            !crate::loop_service::upstream_sse::is_enrollment_denial_message(
                parsed["message"].as_str().unwrap()
            )
        );
        server.abort();
    }

    #[tokio::test]
    async fn bidi_append_passes_through_403_and_strips_per_model_latch_header() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let leaked_header = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let leaked_probe = Arc::clone(&leaked_header);
        let server = tokio::spawn(async move {
            let app = Router::new().fallback(move |request: Request<Body>| {
                let leaked_probe = Arc::clone(&leaked_probe);
                async move {
                    if request
                        .headers()
                        .contains_key(crate::harness::PER_MODEL_LATCH_HEADER)
                    {
                        leaked_probe.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    (
                        StatusCode::FORBIDDEN,
                        r#"{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}"#,
                    )
                }
            });
            let _ = axum::serve(listener, app).await;
        });

        let app = router_for_test(knowledge, proxy::CursorProxy::at(&format!("http://{addr}")));
        let start = run_request_payload("conv-official", "claude-4.5-sonnet");
        let body = bidi_append_body("official-403-passthrough", 0, start);

        let response = app
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .header(header::AUTHORIZATION, "Bearer real-token")
                    .header(crate::harness::PER_MODEL_LATCH_HEADER, "1")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let resp_body = to_bytes(response.into_body(), 4096).await.unwrap();
        let text = String::from_utf8_lossy(&resp_body);
        assert!(
            crate::loop_service::upstream_sse::is_enrollment_denial_message(&text),
            "per-model latch clients must receive the verbatim enrollment denial: {text}"
        );
        assert!(
            !leaked_header.load(std::sync::atomic::Ordering::SeqCst),
            "internal per-model latch header must be stripped before hitting upstream"
        );
        server.abort();
    }

    #[tokio::test]
    async fn run_inference_sse_passes_through_permission_denied_and_strips_per_model_latch_header()
    {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let leaked_header = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let leaked_probe = Arc::clone(&leaked_header);
        let server = tokio::spawn(async move {
            let app = Router::new()
                .route(
                    "/aiserver.v1.BidiService/BidiAppend",
                    post(|| async {
                        let mut response = Response::new(Body::empty());
                        response.headers_mut().insert(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("application/proto"),
                        );
                        response
                    }),
                )
                .route(
                    "/aiserver.v1.InferenceService/RunInferenceSSE",
                    post(move |request: Request<Body>| {
                        let leaked_probe = Arc::clone(&leaked_probe);
                        async move {
                            if request
                                .headers()
                                .contains_key(crate::harness::PER_MODEL_LATCH_HEADER)
                            {
                                leaked_probe.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            let frame = connect_frames::encode_connect_frame(
                                connect_frames::END_STREAM_FLAG,
                                br#"{"error":{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}}"#,
                            )
                            .unwrap();
                            connect_stream_response(Body::from(frame))
                        }
                    }),
                );
            let _ = axum::serve(listener, app).await;
        });

        let app = router_for_test(knowledge, proxy::CursorProxy::at(&format!("http://{addr}")));
        let start = run_request_payload("conv-official-sse", "claude-4.5-sonnet");
        let bidi_body = bidi_append_body("official-sse-passthrough", 0, start);
        let bidi_res = app
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .header(header::AUTHORIZATION, "Bearer real-token")
                    .header(crate::harness::PER_MODEL_LATCH_HEADER, "1")
                    .body(Body::from(bidi_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bidi_res.status(), StatusCode::OK);

        let sse_body = protocol::encode_message(&agent::BidiRequestId {
            request_id: "official-sse-passthrough".into(),
        })
        .unwrap();
        let sse_response = app
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/connect+proto")
                    .header(header::AUTHORIZATION, "Bearer real-token")
                    .header(crate::harness::PER_MODEL_LATCH_HEADER, "1")
                    .body(Body::from(sse_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sse_response.status(), StatusCode::OK);
        let bytes = to_bytes(sse_response.into_body(), 4096).await.unwrap();
        let mut decoder = connect_frames::FrameDecoder::new();
        let frames = decoder.push(bytes).unwrap();
        assert_eq!(frames.len(), 1);
        match connect_frames::decode_end_stream(&frames[0].1).unwrap() {
            connect_frames::EndStream::Error { code, message } => {
                assert_eq!(code, "permission_denied");
                assert!(
                    crate::loop_service::upstream_sse::is_enrollment_denial_message(&message),
                    "expected verbatim enrollment denial: {message}"
                );
            }
            connect_frames::EndStream::Success => panic!("expected permission_denied end stream"),
        }
        assert!(
            !leaked_header.load(std::sync::atomic::Ordering::SeqCst),
            "internal per-model latch header must be stripped before hitting upstream"
        );
        server.abort();
    }

    #[tokio::test]
    async fn unknown_content_encoding_passes_through_without_415() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let app = router_for_test(knowledge, proxy::CursorProxy::default());
        let response = app
            .oneshot(
                Request::post("/aiserver.v1.NetworkService/IsConnected")
                    .header(header::CONTENT_ENCODING, "zstd")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    fn bidi_append_body(request_id: &str, seqno: i64, payload: Vec<u8>) -> Bytes {
        protocol::encode_message(&ai::BidiAppendRequest {
            data: String::new(),
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: seqno,
            data_binary: payload,
        })
        .unwrap()
    }

    fn run_request_payload(conversation_id: &str, model_id: &str) -> Vec<u8> {
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: conversation_id.into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model_id.into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
        .encode_to_vec()
    }

    async fn post_bidi_append(
        app: &Router,
        request_id: &str,
        seqno: i64,
        payload: Vec<u8>,
    ) -> Response<Body> {
        app.clone()
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .header(header::AUTHORIZATION, "Bearer real-token")
                    .body(Body::from(bidi_append_body(request_id, seqno, payload)))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn post_run_inference_sse(app: &Router, request_id: &str) -> Response<Body> {
        app.clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .header(header::AUTHORIZATION, "Bearer real-token")
                    .body(Body::from(
                        protocol::encode_message(&agent::BidiRequestId {
                            request_id: request_id.into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn spawn_upstream_sse_stub(
        hold_rx: tokio::sync::watch::Receiver<bool>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new()
                .route(
                    "/aiserver.v1.BidiService/BidiAppend",
                    post(|| async { StatusCode::OK }),
                )
                .route(
                    "/aiserver.v1.InferenceService/RunInferenceSSE",
                    post(move |request: Request<Body>| {
                        let mut hold_rx = hold_rx.clone();
                        async move {
                            let bytes = to_bytes(request.into_body(), 4096).await.unwrap();
                            match extract_sse_request_id(&bytes).unwrap().as_str() {
                                "upstream-drop" => {
                                    let frame =
                                        connect_frames::encode_connect_frame(0, b"").unwrap();
                                    let stream = async_stream::stream! {
                                        yield Ok::<Bytes, std::convert::Infallible>(frame);
                                        let _ = hold_rx.changed().await;
                                    };
                                    Response::new(Body::from_stream(stream))
                                }
                                "upstream-finish" => {
                                    let end = connect_frames::encode_connect_frame(
                                        connect_frames::END_STREAM_FLAG,
                                        b"{}",
                                    )
                                    .unwrap();
                                    Response::new(Body::from(end))
                                }
                                _ => {
                                    let mut resp = Response::new(Body::from("boom"));
                                    *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                                    resp
                                }
                            }
                        }
                    }),
                );
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), server)
    }

    #[tokio::test]
    async fn bidi_append_forwards_undecodable_payload_on_upstream_route() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new().fallback(move || {
                let hits_clone = Arc::clone(&hits_clone);
                async move {
                    hits_clone.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }
            });
            let _ = axum::serve(listener, app).await;
        });

        let (app, inference) = router_with_inference_for_test(
            knowledge,
            proxy::CursorProxy::at(&format!("http://{addr}")),
        );

        let start_resp = post_bidi_append(
            &app,
            "upstream-undecodable",
            0,
            run_request_payload("conv-up", "claude-4.5-sonnet"),
        )
        .await;
        assert_eq!(
            start_resp.status(),
            StatusCode::OK,
            "initial upstream RunRequest must forward with HTTP 200"
        );
        assert!(
            matches!(
                inference.route("upstream-undecodable"),
                Some(InferenceRoute::Upstream)
            ),
            "official model must register an Upstream route"
        );

        let undecodable_payload = vec![0xFF; 12];
        assert!(
            decode_append(&undecodable_payload).is_err(),
            "test payload must fail local prost decode"
        );
        let followup_resp =
            post_bidi_append(&app, "upstream-undecodable", 1, undecodable_payload.clone()).await;
        assert_eq!(
            followup_resp.status(),
            StatusCode::OK,
            "undecodable BidiAppend on Upstream route must forward upstream with HTTP 200"
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "both initial and undecodable follow-up frames must reach upstream"
        );

        let local_start = post_bidi_append(
            &app,
            "local-undecodable",
            0,
            run_request_payload("conv-local", &custom_model_id()),
        )
        .await;
        assert_eq!(local_start.status(), StatusCode::OK, "local run starts");
        let local_bad = post_bidi_append(&app, "local-undecodable", 1, undecodable_payload).await;
        assert_eq!(
            local_bad.status(),
            StatusCode::BAD_REQUEST,
            "undecodable BidiAppend on Local route must still return HTTP 400"
        );
        server.abort();
    }

    #[tokio::test]
    async fn upstream_run_inference_sse_cleans_up_route_on_drop_finish_and_error() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let (hold_tx, hold_rx) = tokio::sync::watch::channel(false);
        let (upstream_url, server) = spawn_upstream_sse_stub(hold_rx).await;
        let (app, inference) =
            router_with_inference_for_test(knowledge, proxy::CursorProxy::at(&upstream_url));

        // 1. Aborted / dropped stream removes the Upstream route without FinishRun.
        let r1 = post_bidi_append(
            &app,
            "upstream-drop",
            0,
            run_request_payload("conv-sse", "claude-4.5-sonnet"),
        )
        .await;
        assert_eq!(r1.status(), StatusCode::OK, "upstream begin for drop case");
        let drop_resp = post_run_inference_sse(&app, "upstream-drop").await;
        assert_eq!(
            drop_resp.status(),
            StatusCode::OK,
            "streaming response starts"
        );
        let mut drop_stream = drop_resp.into_body().into_data_stream();
        let _first = drop_stream
            .next()
            .await
            .expect("first frame arrives")
            .unwrap();
        assert!(
            matches!(
                inference.route("upstream-drop"),
                Some(InferenceRoute::Upstream)
            ),
            "route must stay alive while SSE stream is active"
        );
        drop(drop_stream);
        assert!(
            inference.route("upstream-drop").is_none(),
            "dropping upstream SSE stream must remove InferenceRoute::Upstream"
        );

        // 2. Normally completed stream removes the Upstream route without FinishRun.
        let r2 = post_bidi_append(
            &app,
            "upstream-finish",
            0,
            run_request_payload("conv-sse", "claude-4.5-sonnet"),
        )
        .await;
        assert_eq!(
            r2.status(),
            StatusCode::OK,
            "upstream begin for finish case"
        );
        let finish_resp = post_run_inference_sse(&app, "upstream-finish").await;
        assert_eq!(
            finish_resp.status(),
            StatusCode::OK,
            "finishing stream starts"
        );
        let _all = to_bytes(finish_resp.into_body(), 4096).await.unwrap();
        assert!(
            inference.route("upstream-finish").is_none(),
            "completing upstream SSE stream must remove InferenceRoute::Upstream"
        );

        // 3. Upstream HTTP 500 removes the Upstream route immediately.
        let r3 = post_bidi_append(
            &app,
            "upstream-error",
            0,
            run_request_payload("conv-sse", "claude-4.5-sonnet"),
        )
        .await;
        assert_eq!(r3.status(), StatusCode::OK, "upstream begin for error case");
        let err_resp = post_run_inference_sse(&app, "upstream-error").await;
        assert_eq!(
            err_resp.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "upstream 500 must propagate"
        );
        assert!(
            inference.route("upstream-error").is_none(),
            "upstream SSE HTTP 500 must remove InferenceRoute::Upstream immediately"
        );

        let _ = hold_tx.send(true);
        server.abort();
    }

    async fn spawn_official_recording_stub() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new()
                .route(
                    "/aiserver.v1.BidiService/BidiAppend",
                    post(|| async { StatusCode::OK }),
                )
                .route(
                    "/aiserver.v1.InferenceService/RunInferenceSSE",
                    post(|request: Request<Body>| async move {
                        let bytes = to_bytes(request.into_body(), 4096).await.unwrap();
                        match extract_sse_request_id(&bytes).unwrap().as_str() {
                            "official-ok" => {
                                let end = connect_frames::encode_connect_frame(
                                    connect_frames::END_STREAM_FLAG,
                                    b"{}",
                                )
                                .unwrap();
                                Response::new(Body::from(end))
                            }
                            "official-sanitized" | "official-passthrough" => {
                                let mut resp = Response::new(Body::from(
                                    r#"{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}"#,
                                ));
                                *resp.status_mut() = StatusCode::FORBIDDEN;
                                resp
                            }
                            _ => {
                                let mut resp = Response::new(Body::from("unexpected"));
                                *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                                resp
                            }
                        }
                    }),
                );
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), server)
    }

    async fn post_official_turn(
        app: &Router,
        request_id: &str,
        conv_id: &str,
        model_id: &str,
        latch_header: Option<&str>,
    ) -> Response<Body> {
        let mut bidi = Request::post("/aiserver.v1.BidiService/BidiAppend")
            .header(header::CONTENT_TYPE, "application/proto")
            .header(header::AUTHORIZATION, "Bearer real-token");
        if let Some(value) = latch_header {
            bidi = bidi.header(crate::harness::PER_MODEL_LATCH_HEADER, value);
        }
        let bidi_resp = app
            .clone()
            .oneshot(
                bidi.body(Body::from(bidi_append_body(
                    request_id,
                    0,
                    run_request_payload(conv_id, model_id),
                )))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bidi_resp.status(), StatusCode::OK);

        let mut sse = Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
            .header(header::CONTENT_TYPE, "application/proto")
            .header(header::AUTHORIZATION, "Bearer real-token");
        if let Some(value) = latch_header {
            sse = sse.header(crate::harness::PER_MODEL_LATCH_HEADER, value);
        }
        let body = protocol::encode_message(&agent::BidiRequestId {
            request_id: request_id.into(),
        })
        .unwrap();
        app.clone()
            .oneshot(sse.body(Body::from(body)).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn upstream_official_calls_are_recorded_across_success_sanitized_403_and_passthrough_403()
    {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let (upstream_url, server) = spawn_official_recording_stub().await;
        let (app, _inference, calls) =
            router_with_calls_for_test(knowledge, proxy::CursorProxy::at(&upstream_url));

        let sse1 = post_official_turn(&app, "official-ok", "conv-1", "grok-4.7", None).await;
        assert_eq!(sse1.status(), StatusCode::OK);
        let _ = to_bytes(sse1.into_body(), 4096).await.unwrap();

        let sse2 = post_official_turn(&app, "official-sanitized", "conv-2", "grok-4.7", None).await;
        assert_eq!(sse2.status(), StatusCode::SERVICE_UNAVAILABLE);

        let sse3 = post_official_turn(
            &app,
            "official-passthrough",
            "conv-3",
            "claude-4.5-sonnet",
            Some("1"),
        )
        .await;
        assert_eq!(sse3.status(), StatusCode::FORBIDDEN);

        let recorded = calls.llm_calls(20).await.unwrap();
        let find = |prefix: &str| {
            recorded
                .iter()
                .find(|row| row.call_id.starts_with(prefix))
                .unwrap()
        };

        let ok_row = find("cursor:official-ok:");
        assert_eq!(ok_row.run_id, "cursor-official");
        assert_eq!(ok_row.provider_type, "cursor");
        assert_eq!(ok_row.model_id, "grok-4.7");
        assert_eq!(ok_row.http_status, Some(200));
        assert_eq!(ok_row.status, crate::calls::CallStatus::Completed);

        let sanitized_row = find("cursor:official-sanitized:");
        assert_eq!(sanitized_row.http_status, Some(503));
        assert_eq!(sanitized_row.status, crate::calls::CallStatus::Error);
        assert!(
            sanitized_row
                .error_message
                .as_deref()
                .is_some_and(|m| m.contains("unpatched daemon"))
        );

        let passthrough_row = find("cursor:official-passthrough:");
        assert_eq!(passthrough_row.http_status, Some(403));
        assert_eq!(passthrough_row.status, crate::calls::CallStatus::Error);
        assert!(
            passthrough_row
                .error_message
                .as_deref()
                .is_some_and(|m| m.contains("not enabled for this account"))
        );

        server.abort();
    }

    fn legacy_run_request_payload(conversation_id: &str, model_id: &str) -> Vec<u8> {
        agent::AgentClientMessage {
            message: Some(agent::agent_client_message::Message::RunRequest(
                agent::AgentRunRequest {
                    conversation_id: Some(conversation_id.into()),
                    model_details: Some(agent::ModelDetails {
                        model_id: model_id.into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
        .encode_to_vec()
    }

    async fn post_legacy_run_sse(app: &Router, request_id: &str) -> Response<Body> {
        app.clone()
            .oneshot(
                Request::post("/agent.v1.AgentService/RunSSE")
                    .header(header::CONTENT_TYPE, "application/connect+proto")
                    .header(header::AUTHORIZATION, "Bearer real-token")
                    .body(Body::from(
                        protocol::encode_message(&agent::BidiRequestId {
                            request_id: request_id.into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn spawn_legacy_sse_stub() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new()
                .route(
                    "/aiserver.v1.BidiService/BidiAppend",
                    post(|req: Request<Body>| async move {
                        assert_eq!(
                            req.headers()
                                .get(header::ACCEPT_ENCODING)
                                .and_then(|v| v.to_str().ok()),
                            Some("identity"),
                            "BidiAppend must request identity encoding"
                        );
                        StatusCode::OK
                    }),
                )
                .route(
                    "/agent.v1.AgentService/RunSSE",
                    post(|req: Request<Body>| async move {
                        assert_eq!(
                            req.headers()
                                .get(header::ACCEPT_ENCODING)
                                .and_then(|v| v.to_str().ok()),
                            Some("identity"),
                            "RunSSE must request identity encoding"
                        );
                        let bytes = to_bytes(req.into_body(), 4096).await.unwrap();
                        match extract_sse_request_id(&bytes).unwrap().as_str() {
                            "legacy-early-ok" => {
                                let end = connect_frames::encode_connect_frame(
                                    connect_frames::END_STREAM_FLAG,
                                    b"{}",
                                )
                                .unwrap();
                                Response::new(Body::from(end))
                            }
                            _ => Response::new(Body::from(vec![0_u8, 0, 0, 0, 16, 1, 2])),
                        }
                    }),
                );
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), server)
    }

    #[tokio::test]
    async fn legacy_run_sse_before_bidi_append_records_completed_and_truncated_error() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let (upstream_url, server) = spawn_legacy_sse_stub().await;
        let (app, _inference, calls) =
            router_with_calls_for_test(knowledge, proxy::CursorProxy::at(&upstream_url));

        // 1. RunSSE arrives and finishes BEFORE BidiAppend(0) starts the recorder.
        let sse_ok = post_legacy_run_sse(&app, "legacy-early-ok").await;
        assert_eq!(sse_ok.status(), StatusCode::OK, "legacy ok stream status");
        let _ = to_bytes(sse_ok.into_body(), 4096).await.unwrap();
        let bidi_ok = post_bidi_append(
            &app,
            "legacy-early-ok",
            0,
            legacy_run_request_payload("conv-leg-1", "claude-4.5-sonnet"),
        )
        .await;
        assert_eq!(bidi_ok.status(), StatusCode::OK, "legacy ok bidi status");

        // 2. RunSSE with truncated Connect frame at EOF must record Error, not Completed.
        let bidi_trunc = post_bidi_append(
            &app,
            "legacy-trunc",
            0,
            legacy_run_request_payload("conv-leg-2", "claude-4.5-sonnet"),
        )
        .await;
        assert_eq!(
            bidi_trunc.status(),
            StatusCode::OK,
            "legacy trunc bidi status"
        );
        let sse_trunc = post_legacy_run_sse(&app, "legacy-trunc").await;
        assert_eq!(
            sse_trunc.status(),
            StatusCode::OK,
            "legacy trunc stream status"
        );
        let _ = to_bytes(sse_trunc.into_body(), 4096).await.unwrap();

        let recorded = calls.llm_calls(20).await.unwrap();
        let ok_row = recorded
            .iter()
            .find(|row| row.call_id.starts_with("cursor:legacy-early-ok:"))
            .expect("legacy early ok row recorded");
        assert_eq!(ok_row.http_status, Some(200), "replayed status must be 200");
        assert_eq!(
            ok_row.status,
            crate::calls::CallStatus::Completed,
            "replayed outcome must be completed"
        );

        let trunc_row = recorded
            .iter()
            .find(|row| row.call_id.starts_with("cursor:legacy-trunc:"))
            .expect("legacy truncated row recorded");
        assert_eq!(
            trunc_row.status,
            crate::calls::CallStatus::Error,
            "truncated Connect frame at EOF must fail the call"
        );
        server.abort();
    }

    async fn spawn_followup_sse_stub(
        hold_rx: tokio::sync::watch::Receiver<bool>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new()
                .route(
                    "/aiserver.v1.BidiService/BidiAppend",
                    post(|req: Request<Body>| async move {
                        let bytes = to_bytes(req.into_body(), 64 * 1024).await.unwrap();
                        let parsed = parse_bidi_envelope(&bytes).unwrap();
                        if parsed.request_id == "followup-transient" && parsed.append_seqno == 1 {
                            return (StatusCode::INTERNAL_SERVER_ERROR, "transient 500");
                        }
                        (StatusCode::OK, "")
                    }),
                )
                .route(
                    "/aiserver.v1.InferenceService/RunInferenceSSE",
                    post(move |req: Request<Body>| {
                        let mut hold_rx = hold_rx.clone();
                        async move {
                            let bytes = to_bytes(req.into_body(), 4096).await.unwrap();
                            let id = extract_sse_request_id(&bytes).unwrap();
                            let end = connect_frames::encode_connect_frame(
                                connect_frames::END_STREAM_FLAG,
                                b"{}",
                            )
                            .unwrap();
                            let stream = async_stream::stream! {
                                if id == "followup-transient" {
                                    let _ = hold_rx.changed().await;
                                }
                                yield Ok::<Bytes, std::convert::Infallible>(end);
                            };
                            Response::new(Body::from_stream(stream))
                        }
                    }),
                );
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), server)
    }

    #[tokio::test]
    async fn unpolled_sse_drop_cancels_and_transient_followup_bidi_does_not_fail_call() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = KnowledgeService::with_root(root.path().join("rules")).unwrap();
        let (hold_tx, hold_rx) = tokio::sync::watch::channel(false);
        let (upstream_url, server) = spawn_followup_sse_stub(hold_rx).await;
        let (app, _inference, calls) =
            router_with_calls_for_test(knowledge, proxy::CursorProxy::at(&upstream_url));

        // 1. Dropping RunInferenceSSE Response<Body> before first poll cancels the call.
        let unpolled_bidi = post_bidi_append(
            &app,
            "unpolled-drop",
            0,
            run_request_payload("conv-unpolled", "claude-4.5-sonnet"),
        )
        .await;
        assert_eq!(
            unpolled_bidi.status(),
            StatusCode::OK,
            "unpolled bidi start"
        );
        let unpolled = post_run_inference_sse(&app, "unpolled-drop").await;
        assert_eq!(unpolled.status(), StatusCode::OK, "unpolled sse status");
        drop(unpolled);

        // 2. Transient HTTP 500 on follow-up BidiAppend must NOT fail an active SSE call.
        let followup_bidi = post_bidi_append(
            &app,
            "followup-transient",
            0,
            run_request_payload("conv-followup", "claude-4.5-sonnet"),
        )
        .await;
        assert_eq!(
            followup_bidi.status(),
            StatusCode::OK,
            "followup bidi start"
        );
        let active_sse = post_run_inference_sse(&app, "followup-transient").await;
        assert_eq!(active_sse.status(), StatusCode::OK, "active sse status");
        let transient = post_bidi_append(
            &app,
            "followup-transient",
            1,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::ClientHeartbeat(
                    pb::RunInferenceClientHeartbeat::default(),
                )),
            }
            .encode_to_vec(),
        )
        .await;
        assert_eq!(
            transient.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "transient 500 passes through"
        );
        let _ = hold_tx.send(true);
        let _ = to_bytes(active_sse.into_body(), 4096).await.unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut unpolled_status = crate::calls::CallStatus::Running;
        while tokio::time::Instant::now() < deadline {
            let rows = calls.llm_calls(20).await.unwrap();
            if let Some(row) = rows
                .iter()
                .find(|row| row.call_id.starts_with("cursor:unpolled-drop:"))
            {
                unpolled_status = row.status;
                if unpolled_status == crate::calls::CallStatus::Cancelled {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            unpolled_status,
            crate::calls::CallStatus::Cancelled,
            "dropping unpolled SSE response must cancel call instead of leaving it running"
        );

        let rows = calls.llm_calls(20).await.unwrap();
        let followup_row = rows
            .iter()
            .find(|row| row.call_id.starts_with("cursor:followup-transient:"))
            .expect("followup call recorded");
        assert_eq!(
            followup_row.status,
            crate::calls::CallStatus::Completed,
            "transient follow-up BidiAppend 500 must not mark active SSE call as error"
        );
        server.abort();
    }
}
