//! Reverse-proxy Cursor API traffic while capturing a diagnostic copy.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode, Uri};
use chrono::Utc;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use url::Url;

use crate::config::{Config, DEBUG_BASE_PATH, browser_address};
use crate::record::{Recorder, Tee, TrafficMeta};
use crate::store::ExchangeStore;
use crate::types::{Error, ExchangeRoute, Result};
use crate::web;

type HttpsClient = Client<hyper_rustls::HttpsConnector<HttpConnector>, Body>;

/// How long a TCP connect to Cursor's API may take before the request fails.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// TCP keepalive idle time, so a quiet SSE stream is not reaped by a NAT.
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// How long an idle pooled upstream connection is reused.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Concurrent idle connections kept per upstream host.
const POOL_MAX_IDLE_PER_HOST: usize = 32;

#[derive(Clone, Debug)]
pub struct Server {
    config: Config,
    upstream: Url,
    /// `upstream` without its trailing slash, precomputed for reporting.
    upstream_url: String,
    database_path: String,
    recorder: Recorder,
    client: HttpsClient,
}

impl Server {
    /// Prepares the capture store and the HTTPS client.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the listen address is not loopback or the
    /// upstream URL does not parse, and [`Error::Database`] when the store
    /// cannot open its SQLite file.
    pub fn new(config: Config) -> Result<Self> {
        let config = config.normalized()?;
        let upstream = Url::parse(&config.upstream_url)
            .map_err(|err| Error::Config(format!("解析固定上游地址：{err}")))?;
        let store = ExchangeStore::persistent(&config.database_path, config.max_exchanges)?;
        let recorder = Recorder::with_limits(store, config.max_capture_bytes, config.max_frames);
        let upstream_url = upstream.as_str().trim_end_matches('/').to_owned();
        let database_path = config.database_path.display().to_string();
        Ok(Self {
            config,
            upstream,
            upstream_url,
            database_path,
            recorder,
            client: https_client(),
        })
    }

    /// The debugger's own router; `Arc<Server>` is the axum state.
    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .fallback(proxy)
            .with_state(Arc::clone(&self))
            .merge(web::debug_router_with(
                self.recorder.store().clone(),
                self.config.service_addr.clone(),
                self.upstream_url.clone(),
            ))
    }

    /// The loopback address the proxy listens on.
    pub fn service_addr(&self) -> &str {
        &self.config.service_addr
    }

    /// The URL a human opens to reach the debug UI.
    pub fn ui_url(&self) -> String {
        format!(
            "http://{}{DEBUG_BASE_PATH}/",
            browser_address(&self.config.service_addr)
        )
    }

    /// The SQLite file capturing this session.
    pub fn database_path(&self) -> &str {
        &self.database_path
    }

    /// The upstream every captured request is forwarded to.
    pub fn upstream_url(&self) -> &str {
        &self.upstream_url
    }

    /// The capture store, for the debug API.
    pub fn store(&self) -> &ExchangeStore {
        self.recorder.store()
    }

    /// Drops every captured exchange.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when SQLite cannot delete the rows.
    pub fn clear_exchanges(&self) -> Result<()> {
        self.recorder.clear()
    }

    /// Waits until background capture work finishes. Tests call it to observe
    /// writes that the forwarding path queues rather than performs inline.
    #[cfg(test)]
    pub fn flush_captures(&self) {
        self.recorder.flush();
    }

    fn capture_request(&self, request: Request<Body>) -> (Tee, Request<Body>) {
        let path = request.uri().path().to_owned();
        let mut upstream_url = self.upstream.clone();
        upstream_url.set_path(&path);
        upstream_url.set_query(request.uri().query());
        let meta = TrafficMeta {
            method: request.method().as_str().to_owned(),
            url: upstream_url.to_string(),
            host: self.upstream.host_str().unwrap_or_default().to_owned(),
            path,
            request_headers: request.headers().clone(),
            started_at: Utc::now(),
            route: ExchangeRoute::Upstream,
        };
        let (parts, body) = request.into_parts();
        let (tee, captured) = self.recorder.tee_request(meta, body);
        (tee, Request::from_parts(parts, Body::new(captured)))
    }
}

fn https_client() -> HttpsClient {
    // The workspace links both `ring` and `aws-lc-rs` (rcgen and rustls
    // features), so rustls cannot pick a process-wide provider on its own.
    // The app's MITM proxy runs on `aws-lc-rs`; match it here so a build never
    // has two providers fighting over the default.
    static PROVIDER: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    PROVIDER.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
    let mut http = HttpConnector::new();
    http.enforce_http(false);
    http.set_nodelay(true);
    http.set_connect_timeout(Some(CONNECT_TIMEOUT));
    http.set_keepalive(Some(TCP_KEEPALIVE));
    let https = hyper_rustls::HttpsConnectorBuilder::new()
        .with_webpki_roots()
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(http);
    Client::builder(TokioExecutor::new())
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
        .build(https)
}

async fn proxy(State(server): State<Arc<Server>>, request: Request<Body>) -> Response<Body> {
    let (tee, captured) = server.capture_request(request);
    let outgoing = match rewrite_upstream(&server.upstream, captured) {
        Ok(request) => request,
        Err(err) => {
            tee.fail(ExchangeRoute::Upstream, &err);
            return gateway_error();
        }
    };
    match server.client.request(outgoing).await {
        Ok(upstream) => {
            let status = upstream.status();
            let mut headers = upstream.headers().clone();
            strip_hop_by_hop(&mut headers);
            let captured = tee.wrap_response(
                status.as_u16(),
                &headers,
                ExchangeRoute::Upstream,
                upstream.into_body(),
            );
            let mut response = Response::new(Body::new(captured));
            *response.status_mut() = status;
            *response.headers_mut() = headers;
            response
        }
        Err(err) => {
            tee.fail(ExchangeRoute::Upstream, &err);
            gateway_error()
        }
    }
}

fn rewrite_upstream(upstream: &Url, request: Request<Body>) -> Result<Request<Body>> {
    let (mut parts, body) = request.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str);
    parts.uri = outgoing_uri(upstream, path_and_query)?;
    strip_hop_by_hop(&mut parts.headers);
    parts.headers.remove("x-forwarded-for");
    if let Some(host) = upstream.host_str() {
        let host = match upstream.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        if let Ok(value) = HeaderValue::from_str(&host) {
            parts.headers.insert(http::header::HOST, value);
        }
    }
    Ok(Request::from_parts(parts, body))
}

fn outgoing_uri(upstream: &Url, path_and_query: &str) -> Result<Uri> {
    let mut base = upstream.clone();
    base.set_path("");
    base.set_query(None);
    let suffix = if path_and_query.starts_with('/') {
        path_and_query.to_owned()
    } else {
        format!("/{path_and_query}")
    };
    format!("{}{suffix}", base.as_str().trim_end_matches('/'))
        .parse()
        .map_err(|err| Error::Config(format!("构造上游地址失败：{err}")))
}

fn gateway_error() -> Response<Body> {
    let mut response = Response::new(Body::from("Cursor API upstream unavailable\n"));
    *response.status_mut() = StatusCode::BAD_GATEWAY;
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let extra: Vec<HeaderName> = headers
        .get_all(http::header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|item| item.trim().parse().ok())
        .collect();
    for name in extra {
        headers.remove(name);
    }
    for name in [
        http::header::CONNECTION,
        http::header::PROXY_AUTHENTICATE,
        http::header::PROXY_AUTHORIZATION,
        http::header::TE,
        http::header::TRAILER,
        http::header::TRANSFER_ENCODING,
        http::header::UPGRADE,
        HeaderName::from_static("keep-alive"),
    ] {
        headers.remove(name);
    }
}
