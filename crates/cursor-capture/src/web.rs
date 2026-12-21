//! Read-only debug API, SSE updates, and the original embedded web UI.

use std::convert::Infallible;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::StreamExt;
use rust_embed::Embed;
use serde::Deserialize;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;

use crate::config::{DEBUG_BASE_PATH, DEFAULT_SERVICE_ADDR, DEFAULT_UPSTREAM_URL};
use crate::store::ExchangeStore;
use crate::types::StoreEvent;

/// How often a quiet SSE connection is nudged so proxies keep it open.
const SSE_HEARTBEAT: Duration = Duration::from_secs(15);

#[derive(Embed)]
#[folder = "web"]
struct WebAssets;

/// The read-only session view and store exposed to the debug UI.
#[derive(Clone, Debug)]
pub(crate) struct DebugState {
    pub(crate) service_addr: String,
    pub(crate) upstream_url: String,
    pub(crate) store: ExchangeStore,
}

pub(crate) fn router(state: DebugState) -> Router {
    Router::new()
        .route("/", get(static_file))
        .route("/api/status", get(handle_status))
        .route(
            "/api/exchanges",
            get(handle_exchange_list).delete(handle_clear_exchanges),
        )
        .route("/api/exchanges/{id}", get(handle_exchange_detail))
        .route("/api/conversations", get(handle_conversation_list))
        .route("/api/events", get(handle_events))
        .fallback(static_file)
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// The debug UI and API, ready to merge into an existing [`Router`].
///
/// Routes live under [`DEBUG_BASE_PATH`] (`/__debuger__/`), including the
/// slashless redirect. The caller supplies the store; listen address and
/// upstream URL default to the standalone CLI values. Prefer
/// [`debug_router_with`] when the process already knows the real listen
/// address (the desktop backend binds `127.0.0.1:0`).
///
/// [`ExchangeStore`] is already cheap to clone (it holds an `Arc` internally),
/// so this takes the store by value rather than `Arc<ExchangeStore>`.
pub fn debug_router(store: ExchangeStore) -> Router {
    debug_router_with(store, DEFAULT_SERVICE_ADDR, DEFAULT_UPSTREAM_URL)
}

/// [`debug_router`] with the listen address and upstream shown on the status
/// page.
pub fn debug_router_with(
    store: ExchangeStore,
    service_addr: impl Into<String>,
    upstream_url: impl Into<String>,
) -> Router {
    let state = DebugState {
        service_addr: service_addr.into(),
        upstream_url: upstream_url.into().trim_end_matches('/').to_owned(),
        store,
    };
    Router::new()
        .route(
            DEBUG_BASE_PATH,
            get(|| async { axum::response::Redirect::temporary(&format!("{DEBUG_BASE_PATH}/")) }),
        )
        .nest(&format!("{DEBUG_BASE_PATH}/"), router(state))
}

async fn handle_status(State(state): State<DebugState>) -> impl IntoResponse {
    let status = state.store.status();
    axum::Json(serde_json::json!({
        "serviceAddr": state.service_addr,
        "debugPath": format!("{DEBUG_BASE_PATH}/"),
        "upstreamURL": state.upstream_url,
        "running": true,
        "databasePath": status.database_path,
        "databaseError": status.last_error,
        "droppedCount": status.dropped_count,
    }))
}

#[derive(Deserialize)]
struct ExchangeQuery {
    conversation_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

async fn handle_exchange_list(
    State(state): State<DebugState>,
    Query(query): Query<ExchangeQuery>,
) -> Response {
    let conversation_id = query.conversation_id.unwrap_or_default();
    let limit = query.limit.unwrap_or(0);
    let offset = query.offset.unwrap_or(0);
    let store = state.store.clone();
    match tokio::task::spawn_blocking(move || {
        store.summaries_page(conversation_id.trim(), limit, offset)
    })
    .await
    {
        Ok(Ok(page)) => axum::Json(page).into_response(),
        Ok(Err(err)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

async fn handle_exchange_detail(
    State(state): State<DebugState>,
    Path(id): Path<String>,
) -> Response {
    let store = state.store.clone();
    match tokio::task::spawn_blocking(move || store.get(id.trim())).await {
        Ok(Ok(Some(exchange))) => axum::Json(exchange).into_response(),
        Ok(Ok(None)) => json_error(StatusCode::NOT_FOUND, "请求记录不存在"),
        Ok(Err(err)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

async fn handle_clear_exchanges(State(state): State<DebugState>) -> Response {
    let store = state.store.clone();
    match tokio::task::spawn_blocking(move || store.clear()).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(err)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

async fn handle_conversation_list(State(state): State<DebugState>) -> Response {
    let store = state.store.clone();
    match tokio::task::spawn_blocking(move || store.conversations()).await {
        Ok(Ok(conversations)) => axum::Json(conversations).into_response(),
        Ok(Err(err)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
        Err(err) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

async fn handle_events(
    State(state): State<DebugState>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let rx = state.store.subscribe();
    let stream = async_stream::stream! {
        yield Ok(Event::default().event("ready").data("{}"));
        let mut updates = BroadcastStream::new(rx);
        let mut heartbeat = tokio::time::interval(SSE_HEARTBEAT);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = updates.next() => {
                    match event {
                        Some(Ok(event)) => {
                            yield Ok(Event::default().event("update").data(event_payload(&event)));
                        }
                        // The browser is behind: tell it to refetch rather than
                        // replay the changes it missed.
                        Some(Err(BroadcastStreamRecvError::Lagged(_))) => {
                            yield Ok(Event::default()
                                .event("update")
                                .data(r#"{"type":"cleared"}"#));
                        }
                        None => break,
                    }
                }
                _ = heartbeat.tick() => {
                    yield Ok(Event::default().comment("heartbeat"));
                }
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::new().interval(SSE_HEARTBEAT).text("heartbeat"))
}

async fn static_file(request: Request<Body>) -> Response {
    let mut path = request.uri().path().trim_start_matches('/');
    if path.is_empty() {
        path = "index.html";
    }
    match WebAssets::get(path) {
        Some(file) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            Response::builder()
                .status(StatusCode::OK)
                .header(http::header::CONTENT_TYPE, mime.as_ref())
                .body(Body::from(file.data.into_owned()))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn security_headers(request: Request<Body>, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        http::header::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        http::header::HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        http::header::HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self' https://cdn.jsdelivr.net; style-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net; font-src 'self' https://cdn.jsdelivr.net data:; connect-src 'self'; worker-src 'self' blob:",
        ),
    );
    response
}

fn json_error(status: StatusCode, message: &str) -> Response {
    let mut response = axum::Json(serde_json::json!({ "error": message })).into_response();
    *response.status_mut() = status;
    response
}

/// Serializes a store event for the SSE stream.
fn event_payload(event: &StoreEvent) -> String {
    let mut value = serde_json::json!({ "type": event.kind.label() });
    if let Some(id) = &event.id {
        value["id"] = serde_json::Value::String(id.clone());
    }
    value.to_string()
}
