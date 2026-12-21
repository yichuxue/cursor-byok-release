//! The HTTP proxy Cursor is pointed at.
//!
//! It decrypts only `*.cursor.sh` (every other host stays an opaque tunnel),
//! intercepts `/agent/v1/run` WebSocket upgrades with `426 Upgrade Required` so
//! Cursor falls back to HTTP, routes allowlisted paths to the local backend, and
//! forwards unmatched `*.cursor.sh` HTTPS requests (and non-Cursor plain HTTP
//! requests) through a dynamically refreshed `reqwest::Client` configured with
//! the user's live upstream proxy.

#[cfg(feature = "cursor-capture")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::HashSet,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use chrono::Utc;
use futures_util::{Stream, StreamExt as _};
use hudsucker::{
    Body, HttpContext, HttpHandler, Proxy, RequestOrResponse,
    certificate_authority::RcgenAuthority,
    hyper::{
        HeaderMap, Method, Request, Response, StatusCode, Uri,
        body::Body as HttpBody,
        header::{self, CONTENT_TYPE, HeaderValue, UPGRADE},
    },
    rustls::crypto::aws_lc_rs,
};
use parking_lot::{Mutex, RwLock};
use tokio::{
    io::AsyncWriteExt as _,
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use super::{
    Error, Result,
    ca::LoadedCa,
    upstream_proxy::{self, TrafficKind, UpstreamNetwork},
};

/// The header the local backend reads to know where the request was going.
pub const UPSTREAM_URL_HEADER: &str = "x-server-upstream-url";
/// Internal request header attached by our patched `agent-host-daemon`
/// (`daemon.cjs`) when per-model `LocalLoopEnrollmentLatch` isolation is
/// active. Always stripped before forwarding to Cursor's upstream host.
pub const PER_MODEL_LATCH_HEADER: &str = "x-cursor-byok-per-model-latch";
/// Internal probe header used by [`super::CursorHarness::diagnose`] so the
/// local proxy round-trip check never fakes real Cursor traffic. Always
/// stripped before routing to the local backend or upstream.
pub const SELF_CHECK_HEADER: &str = "x-cursor-byok-self-check";
/// Internal response header set by `backend::proxy` when a locally routed
/// request was forwarded upstream, stripped by `CursorRelay` before returning.
#[cfg(feature = "cursor-capture")]
pub const ROUTE_HEADER: &str = "x-cursor-byok-route";

/// Synchronized counters for decrypted `*.cursor.sh` requests observed by the
/// currently running local proxy instance.
#[derive(Debug, Default)]
pub struct ProxyTelemetry {
    snapshot: Mutex<ProxyTrafficSnapshot>,
}

/// Point-in-time view of real `*.cursor.sh` traffic handled by the local proxy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxyTrafficSnapshot {
    pub observed_requests: u64,
    pub last_observed_at_ms: Option<i64>,
    pub last_observed_path: Option<String>,
}

impl ProxyTelemetry {
    pub fn record(&self, path: &str) {
        let mut snapshot = self.snapshot.lock();
        snapshot.observed_requests = snapshot.observed_requests.saturating_add(1);
        snapshot.last_observed_at_ms = Some(Utc::now().timestamp_millis());
        snapshot.last_observed_path = Some(path.to_owned());
    }

    #[must_use]
    pub fn snapshot(&self) -> ProxyTrafficSnapshot {
        self.snapshot.lock().clone()
    }
}

/// Capture sink and live toggle injected into the MITM proxy when the
/// `cursor-capture` feature is enabled.
#[cfg(feature = "cursor-capture")]
#[derive(Clone, Debug)]
pub struct ProxyCapture {
    pub recorder: cursor_capture::Recorder,
    pub enabled: Arc<AtomicBool>,
}

#[cfg(feature = "cursor-capture")]
#[derive(Clone)]
struct InFlightCapture {
    tee: cursor_capture::Tee,
    routed_to_backend: bool,
}

/// Leaf certificates hudsucker may keep cached per host. Cursor opens many
/// connections to a handful of `*.cursor.sh` hosts.
const RCGEN_CACHE_SIZE: u64 = 1_000;
/// How long a proxy task may take to finish after being asked to stop before
/// it is aborted.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// How long `ProxyRuntime::stop` waits for cancelled CONNECT tunnel tasks to
/// finish draining.
const TUNNEL_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

const AGENT_RUN_WEBSOCKET_PATH: &str = "/agent/v1/run";

/// Where a freshly started proxy listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedProxy {
    /// The `http://host:port` value Cursor's `http.proxy` setting needs.
    pub url: String,
    /// The port actually bound, which may differ from the requested one.
    pub port: u16,
}

/// Tracks spawned pass-through CONNECT tunnel tasks so `ProxyRuntime::stop` can
/// wait for them to drain cleanly after cancelling the shutdown token.
#[derive(Clone)]
struct TunnelTracker {
    permit: Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>,
}

struct TunnelDrain {
    rx: mpsc::UnboundedReceiver<()>,
}

impl TunnelTracker {
    fn new() -> (Self, TunnelDrain) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                permit: Arc::new(Mutex::new(Some(tx))),
            },
            TunnelDrain { rx },
        )
    }

    fn spawn(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        let Some(guard) = self.permit.lock().clone() else {
            return;
        };
        tokio::spawn(async move {
            let _guard = guard;
            future.await;
        });
    }

    fn close(&self) {
        *self.permit.lock() = None;
    }
}

impl TunnelDrain {
    async fn wait(mut self) {
        while self.rx.recv().await.is_some() {}
    }
}

/// The proxy's lifecycle. The address, shutdown token, tunnel tracker, and task
/// live in one value, so a stopped proxy cannot report a stale address, and
/// stopping cancels and drains all pass-through tunnels cleanly.
#[derive(Default)]
pub struct ProxyRuntime {
    listener: Option<LiveProxy>,
}

struct LiveProxy {
    started: StartedProxy,
    telemetry: Arc<ProxyTelemetry>,
    shutdown: CancellationToken,
    tunnels: TunnelTracker,
    tunnel_drain: TunnelDrain,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl ProxyRuntime {
    /// Whether the proxy task is still running.
    #[must_use]
    pub fn running(&self) -> bool {
        self.listener
            .as_ref()
            .is_some_and(|live| !live.task.is_finished())
    }

    /// The proxy's URL, present only while it is running.
    #[must_use]
    pub fn url(&self) -> Option<String> {
        self.live().map(|live| live.started.url.clone())
    }

    /// The port actually bound, present only while it is running.
    #[must_use]
    pub fn port(&self) -> Option<u16> {
        self.live().map(|live| live.started.port)
    }

    /// Snapshot of decrypted `*.cursor.sh` traffic handled by the current
    /// running proxy instance (zeroed when the proxy is stopped).
    #[must_use]
    pub fn traffic(&self) -> ProxyTrafficSnapshot {
        self.live()
            .map_or_else(ProxyTrafficSnapshot::default, |live| {
                live.telemetry.snapshot()
            })
    }

    fn live(&self) -> Option<&LiveProxy> {
        self.listener
            .as_ref()
            .filter(|live| !live.task.is_finished())
    }

    /// Starts the proxy on `requested_port`, falling back to a free port when
    /// it is taken. Starting an already running proxy returns its current
    /// address untouched.
    ///
    /// # Errors
    ///
    /// Fails when no loopback port can be bound or the proxy cannot be built
    /// with the given CA.
    pub async fn start(
        &mut self,
        routing: Routing,
        ca: LoadedCa,
        requested_port: u16,
        #[cfg(feature = "cursor-capture")] capture: Option<ProxyCapture>,
    ) -> Result<StartedProxy> {
        if let Some(live) = self.live() {
            return Ok(live.started.clone());
        }
        let listener = bind_listener(requested_port).await?;
        let address = listener.local_addr()?;
        let (stop, done) = oneshot::channel();
        let shutdown = CancellationToken::new();
        let (tunnels, tunnel_drain) = TunnelTracker::new();
        let telemetry = Arc::new(ProxyTelemetry::default());
        let authority = RcgenAuthority::new(
            ca.into_issuer(),
            RCGEN_CACHE_SIZE,
            aws_lc_rs::default_provider(),
        );
        let proxy = Proxy::builder()
            .with_listener(listener)
            .with_ca(authority)
            .with_rustls_connector(aws_lc_rs::default_provider())
            .with_http_handler(CursorRelay {
                routing,
                proxy_port: address.port(),
                telemetry: Arc::clone(&telemetry),
                shutdown: shutdown.clone(),
                tunnels: tunnels.clone(),
                #[cfg(feature = "cursor-capture")]
                capture,
                #[cfg(feature = "cursor-capture")]
                in_flight: None,
            })
            .with_graceful_shutdown(async move {
                let _ = done.await;
            })
            .build()
            .map_err(|error| Error::Proxy(format!("build the Cursor proxy: {error}")))?;
        let started = StartedProxy {
            url: format!("http://{address}"),
            port: address.port(),
        };
        let task = tokio::spawn(async move {
            if let Err(error) = proxy.start().await {
                tracing::error!(%error, "the Cursor proxy stopped unexpectedly");
            }
        });
        self.listener = Some(LiveProxy {
            started: started.clone(),
            telemetry,
            shutdown,
            tunnels,
            tunnel_drain,
            stop,
            task,
        });
        Ok(started)
    }

    /// Cancels all in-flight pass-through tunnels and upstream forwards, stops
    /// the proxy listener, and drains tracked tunnel tasks cleanly.
    pub async fn stop(&mut self) {
        let Some(LiveProxy {
            shutdown,
            tunnels,
            tunnel_drain,
            stop,
            mut task,
            started: _,
            telemetry: _,
        }) = self.listener.take()
        else {
            return;
        };
        shutdown.cancel();
        tunnels.close();
        let _ = stop.send(());
        if tokio::time::timeout(SHUTDOWN_GRACE, &mut task)
            .await
            .is_err()
        {
            tracing::warn!("Cursor proxy did not exit within 5s; aborting");
            task.abort();
            let _ = task.await;
        }
        if tokio::time::timeout(TUNNEL_DRAIN_TIMEOUT, tunnel_drain.wait())
            .await
            .is_err()
        {
            tracing::warn!("some pass-through CONNECT tunnels did not drain within 1s");
        }
    }
}

impl Drop for ProxyRuntime {
    fn drop(&mut self) {
        if let Some(live) = self.listener.take() {
            live.shutdown.cancel();
            live.tunnels.close();
            live.task.abort();
        }
    }
}

async fn bind_listener(requested_port: u16) -> Result<TcpListener> {
    let requested = SocketAddr::from(([127, 0, 0, 1], requested_port));
    match TcpListener::bind(requested).await {
        Ok(listener) => Ok(listener),
        Err(error) if requested_port != 0 => {
            tracing::warn!(%requested, %error, "the configured proxy port is unavailable; using a free one");
            Ok(TcpListener::bind("127.0.0.1:0").await?)
        }
        Err(error) => Err(error.into()),
    }
}

/// Request metadata used to decide whether a decrypted Cursor request belongs
/// to the local backend or upstream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestHead<'a> {
    pub host: &'a str,
    pub method: &'a Method,
    pub path: &'a str,
    pub content_type: Option<&'a str>,
}

/// Where the MITM proxy should send a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteDecision {
    /// Rewrite the request to the loopback local backend.
    Local(SocketAddr),
    /// Forward the decrypted Cursor request to Cursor's upstream host.
    Upstream,
    /// Leave non-Cursor hosts untouched (opaque tunnel / pass-through).
    Tunnel,
}

/// Which requests go to the local backend and how outbound requests reach the
/// network. The relay reads this shared value for every request, so a backend
/// or OS proxy change can take effect without restarting the proxy.
#[derive(Clone, Default)]
pub struct Routing {
    backend: Arc<RwLock<Option<BackendTarget>>>,
    upstream: Arc<UpstreamNetwork>,
}

#[derive(Clone, Copy)]
struct BackendTarget {
    addr: SocketAddr,
    provides: fn(&RequestHead<'_>) -> bool,
}

impl std::fmt::Debug for Routing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Routing")
            .field("backend", &self.backend.read().map(|target| target.addr))
            .field("upstream", &self.upstream)
            .finish()
    }
}

impl Routing {
    /// Points the relay at a freshly started local backend. Every request
    /// reads this value, so the backend may arrive after the proxy started.
    pub fn set_backend_addr(&self, addr: SocketAddr, provides: fn(&RequestHead<'_>) -> bool) {
        *self.backend.write() = Some(BackendTarget { addr, provides });
    }

    /// The backend the relay should use, or `None` when none is connected.
    pub(super) fn backend(&self) -> Option<SocketAddr> {
        self.backend
            .read()
            .as_ref()
            .filter(|target| target.addr.ip().is_loopback())
            .map(|target| target.addr)
    }

    /// Whether a local backend is connected.
    #[must_use]
    pub fn has_backend(&self) -> bool {
        self.backend().is_some()
    }

    /// Decides whether a request should be routed locally, forwarded to Cursor
    /// upstream, or left as a pass-through tunnel.
    #[must_use]
    pub fn decide(&self, head: &RequestHead<'_>) -> RouteDecision {
        if !is_cursor_host(head.host) {
            return RouteDecision::Tunnel;
        }
        if head.method == Method::CONNECT {
            return RouteDecision::Upstream;
        }
        self.backend
            .read()
            .as_ref()
            .filter(|target| target.addr.ip().is_loopback() && (target.provides)(head))
            .map_or(RouteDecision::Upstream, |target| {
                RouteDecision::Local(target.addr)
            })
    }

    /// Enables live OS/environment proxy detection and immediately refreshes
    /// the upstream proxy configuration, excluding `self_port` on loopback.
    pub(super) fn refresh_upstream_proxy(&self, self_port: Option<u16>) {
        self.upstream.refresh_live_sync(self_port);
    }

    #[cfg(test)]
    fn set_upstream_proxy(&self, config: upstream_proxy::UpstreamProxyConfig) {
        self.upstream.set_override(config);
    }

    #[cfg(test)]
    fn set_extra_root_cert_der(&self, der: Vec<u8>) {
        self.upstream.set_extra_root_cert_der(der);
    }

    async fn live_upstream_route_for(
        &self,
        host: &str,
        port: u16,
        kind: TrafficKind,
    ) -> upstream_proxy::UpstreamRoute {
        self.upstream.route_for(host, port, kind).await
    }

    async fn upstream_http_client(
        &self,
    ) -> std::result::Result<reqwest::Client, upstream_proxy::UpstreamError> {
        self.upstream.http_client().await
    }
}

enum PreparedRelay {
    Local(Request<Body>),
    Upstream(Request<Body>),
    Immediate(Response<Body>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RelayOrigin {
    Client,
    SelfCheck,
}

#[derive(Clone)]
struct CursorRelay {
    routing: Routing,
    proxy_port: u16,
    telemetry: Arc<ProxyTelemetry>,
    shutdown: CancellationToken,
    tunnels: TunnelTracker,
    #[cfg(feature = "cursor-capture")]
    capture: Option<ProxyCapture>,
    #[cfg(feature = "cursor-capture")]
    in_flight: Option<InFlightCapture>,
}

impl CursorRelay {
    fn prepare_relay(&mut self, mut request: Request<Body>, origin: RelayOrigin) -> PreparedRelay {
        let original = request.uri().clone();
        let host = original.host().unwrap_or_default().to_owned();
        let path = original.path().to_owned();
        let method = request.method().clone();
        let content_type = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let head = RequestHead {
            host: &host,
            method: &method,
            path: &path,
            content_type: content_type.as_deref(),
        };
        let backend = match self.routing.decide(&head) {
            RouteDecision::Local(addr) => Some(addr),
            RouteDecision::Upstream | RouteDecision::Tunnel => None,
        };

        #[cfg(feature = "cursor-capture")]
        {
            self.in_flight = None;
            if origin == RelayOrigin::Client
                && method != Method::CONNECT
                && is_cursor_host(&host)
                && let Some(capture) = &self.capture
                && capture.enabled.load(Ordering::Relaxed)
            {
                let initial_route = if backend.is_some() {
                    cursor_capture::ExchangeRoute::Local
                } else {
                    cursor_capture::ExchangeRoute::Upstream
                };
                let meta = cursor_capture::TrafficMeta {
                    method: method.to_string(),
                    url: original.to_string(),
                    host,
                    path,
                    request_headers: request.headers().clone(),
                    started_at: Utc::now(),
                    route: initial_route,
                };
                let (parts, body) = request.into_parts();
                let (tee, wrapped) = capture.recorder.tee_request(meta, body);
                request = Request::from_parts(parts, into_hudsucker_body(wrapped));
                self.in_flight = Some(InFlightCapture {
                    tee,
                    routed_to_backend: backend.is_some(),
                });
            }
        }
        if origin == RelayOrigin::SelfCheck && backend.is_none() {
            return PreparedRelay::Immediate(rejected_response(StatusCode::SERVICE_UNAVAILABLE));
        }

        if let Some(backend) = backend {
            let Ok(upstream) = original.to_string().parse() else {
                let message = "the original Cursor URL is not a valid header";
                return PreparedRelay::Immediate(
                    self.finish_upstream_error(&message, bad_gateway_response(message)),
                );
            };
            let path = original
                .path_and_query()
                .map_or("/", axum::http::uri::PathAndQuery::as_str);
            let Ok(uri) = format!("http://{backend}{path}").parse::<Uri>() else {
                let message = "could not build the local Cursor backend URL";
                return PreparedRelay::Immediate(
                    self.finish_upstream_error(&message, bad_gateway_response(message)),
                );
            };
            request.headers_mut().insert(UPSTREAM_URL_HEADER, upstream);
            *request.uri_mut() = uri;
            return PreparedRelay::Local(request);
        }
        PreparedRelay::Upstream(request)
    }

    async fn handle_connect_tunnel(
        &self,
        mut request: Request<Body>,
        authority: hudsucker::hyper::http::uri::Authority,
    ) -> Response<Body> {
        let host = authority.host().to_owned();
        let Some(port) = authority.port_u16() else {
            return rejected_response(StatusCode::BAD_REQUEST);
        };
        if upstream_proxy::points_to_self(&host, port, Some(self.proxy_port)) {
            tracing::warn!(
                host,
                port,
                "refusing CONNECT tunnel back into the local proxy"
            );
            return rejected_response(StatusCode::BAD_GATEWAY);
        }
        let route = self
            .routing
            .live_upstream_route_for(&host, port, TrafficKind::HttpsConnect)
            .await;
        let mut tunnel = tokio::select! {
            biased;
            () = self.shutdown.cancelled() => {
                return rejected_response(StatusCode::SERVICE_UNAVAILABLE);
            }
            result = upstream_proxy::dial_upstream_tunnel(&route, &host, port) => match result {
                Ok(tunnel) => tunnel,
                Err(error) => {
                    tracing::debug!(?error, host, port, "pass-through CONNECT tunnel failed");
                    return error.into_response();
                }
            }
        };
        let shutdown = self.shutdown.clone();
        self.tunnels.spawn(async move {
            let upgraded = tokio::select! {
                biased;
                () = shutdown.cancelled() => return,
                result = hudsucker::hyper::upgrade::on(&mut request) => match result {
                    Ok(upgraded) => upgraded,
                    Err(error) => {
                        tracing::debug!(
                            %error,
                            host,
                            port,
                            "CONNECT upgrade failed for pass-through tunnel"
                        );
                        return;
                    }
                },
            };
            let mut client = hudsucker::hyper_util::rt::TokioIo::new(upgraded);
            if !tunnel.initial_read.is_empty() {
                let write_res = tokio::select! {
                    biased;
                    () = shutdown.cancelled() => return,
                    res = client.write_all(&tunnel.initial_read) => res,
                };
                if let Err(error) = write_res {
                    tracing::debug!(
                        %error,
                        host,
                        port,
                        "failed forwarding initial upstream CONNECT bytes"
                    );
                    return;
                }
            }
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {}
                result = tokio::io::copy_bidirectional(&mut client, &mut tunnel.stream) => {
                    if let Err(error) = result {
                        tracing::debug!(
                            %error,
                            host,
                            port,
                            "pass-through CONNECT tunnel closed with error"
                        );
                    }
                }
            }
        });
        Response::new(Body::empty())
    }

    async fn forward_via_upstream(&mut self, request: Request<Body>) -> Response<Body> {
        let client = match self.routing.upstream_http_client().await {
            Ok(client) => client,
            Err(error) => {
                let reason = error.to_string();
                tracing::warn!(error = %reason, "failed to acquire outbound HTTP client for proxy relay");
                let response = error.into_response();
                return self.finish_upstream_error(&reason, response);
            }
        };
        let builder = match build_outbound_request(&client, request).await {
            Ok(builder) => builder,
            Err(error) => {
                tracing::debug!(%error, "failed reading request body before upstream forward");
                return self
                    .finish_upstream_error(&error, rejected_response(StatusCode::BAD_REQUEST));
            }
        };

        let upstream = tokio::select! {
            biased;
            () = self.shutdown.cancelled() => {
                return self.finish_upstream_error(
                    &"proxy shutting down",
                    rejected_response(StatusCode::SERVICE_UNAVAILABLE),
                );
            }
            result = builder.send() => match result {
                Ok(response) => response,
                Err(error) => {
                    let sanitized = error.without_url();
                    tracing::warn!(error = %sanitized, "outbound proxy relay request failed");
                    let status = if sanitized.is_timeout() {
                        StatusCode::GATEWAY_TIMEOUT
                    } else {
                        StatusCode::BAD_GATEWAY
                    };
                    return self.finish_upstream_error(&sanitized, rejected_response(status));
                }
            }
        };

        let response = into_streaming_response(upstream, self.shutdown.clone());
        #[cfg(feature = "cursor-capture")]
        {
            self.relay_response(response)
        }
        #[cfg(not(feature = "cursor-capture"))]
        {
            response
        }
    }

    #[cfg(feature = "cursor-capture")]
    fn finish_upstream_error(
        &mut self,
        error: &dyn std::fmt::Display,
        response: Response<Body>,
    ) -> Response<Body> {
        if let Some(in_flight) = self.in_flight.take() {
            let route = if in_flight.routed_to_backend {
                cursor_capture::ExchangeRoute::Local
            } else {
                cursor_capture::ExchangeRoute::Upstream
            };
            in_flight.tee.fail(route, error);
        }
        response
    }

    #[cfg(not(feature = "cursor-capture"))]
    #[expect(
        clippy::unused_self,
        reason = "the cursor-capture build drains `self.in_flight` on the same hook"
    )]
    fn finish_upstream_error(
        &mut self,
        _error: &dyn std::fmt::Display,
        response: Response<Body>,
    ) -> Response<Body> {
        response
    }

    #[cfg(feature = "cursor-capture")]
    fn relay_response(&mut self, mut response: Response<Body>) -> Response<Body> {
        let forwarded_upstream = response
            .headers_mut()
            .remove(ROUTE_HEADER)
            .and_then(|value| value.to_str().ok().map(|text| text == "upstream"))
            .unwrap_or(false);
        let Some(in_flight) = self.in_flight.take() else {
            return response;
        };
        let route = if !in_flight.routed_to_backend || forwarded_upstream {
            cursor_capture::ExchangeRoute::Upstream
        } else {
            cursor_capture::ExchangeRoute::Local
        };
        let (parts, body) = response.into_parts();
        let wrapped =
            in_flight
                .tee
                .wrap_response(parts.status.as_u16(), &parts.headers, route, body);
        Response::from_parts(parts, into_hudsucker_body(wrapped))
    }

    #[cfg(feature = "cursor-capture")]
    fn relay_error(&mut self, error: &dyn std::fmt::Display) -> Response<Body> {
        if let Some(in_flight) = self.in_flight.take() {
            let route = if in_flight.routed_to_backend {
                cursor_capture::ExchangeRoute::Local
            } else {
                cursor_capture::ExchangeRoute::Upstream
            };
            in_flight.tee.fail(route, error);
        }
        tracing::error!(%error, "failed to forward Cursor request");
        Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .body(Body::empty())
            .expect("a static bad gateway response is valid")
    }
}

impl HttpHandler for CursorRelay {
    async fn handle_request(
        &mut self,
        _ctx: &HttpContext,
        mut request: Request<Body>,
    ) -> RequestOrResponse {
        if self.shutdown.is_cancelled() {
            return rejected_response(StatusCode::SERVICE_UNAVAILABLE).into();
        }
        if request.method() == Method::CONNECT {
            let Some(authority) = request.uri().authority().cloned() else {
                return rejected_response(StatusCode::BAD_REQUEST).into();
            };
            if is_cursor_host(authority.host()) {
                return request.into();
            }
            return self.handle_connect_tunnel(request, authority).await.into();
        }

        let original = request.uri().clone();
        if original.scheme().is_none() || original.authority().is_none() {
            tracing::debug!(uri = %original, "rejected non-proxy relative request on proxy port");
            return rejected_response(StatusCode::BAD_REQUEST).into();
        }
        let host = original.host().unwrap_or_default().to_owned();
        let default_port = if original.scheme_str() == Some("https") {
            443
        } else {
            80
        };
        let port = original.port_u16().unwrap_or(default_port);
        if upstream_proxy::points_to_self(&host, port, Some(self.proxy_port)) {
            tracing::warn!(host, port, "rejected self-loop HTTP request on local proxy");
            return rejected_response(StatusCode::BAD_GATEWAY).into();
        }

        let origin = if request.headers_mut().remove(SELF_CHECK_HEADER).is_some() {
            RelayOrigin::SelfCheck
        } else {
            RelayOrigin::Client
        };
        if is_cursor_host(&host) && origin == RelayOrigin::Client {
            self.telemetry.record(original.path());
        }

        if is_cursor_host(&host) && is_agent_websocket_upgrade(&original, request.headers()) {
            tracing::info!(
                path = AGENT_RUN_WEBSOCKET_PATH,
                "refusing Cursor Agent WebSocket upgrade with 426 so client falls back to HTTP"
            );
            return upgrade_required().into();
        }

        if request.headers().contains_key(UPGRADE) {
            request.headers_mut().remove(UPSTREAM_URL_HEADER);
            request.headers_mut().remove(PER_MODEL_LATCH_HEADER);
            return request.into();
        }

        match self.prepare_relay(request, origin) {
            PreparedRelay::Local(local_request) => local_request.into(),
            PreparedRelay::Upstream(upstream_request) => {
                self.forward_via_upstream(upstream_request).await.into()
            }
            PreparedRelay::Immediate(response) => response.into(),
        }
    }

    #[cfg(feature = "cursor-capture")]
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "hudsucker's HttpHandler trait declares every hook async"
    )]
    async fn handle_response(
        &mut self,
        _ctx: &HttpContext,
        response: Response<Body>,
    ) -> Response<Body> {
        self.relay_response(response)
    }

    #[cfg(feature = "cursor-capture")]
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "hudsucker's HttpHandler trait declares every hook async"
    )]
    async fn handle_error(
        &mut self,
        _ctx: &HttpContext,
        error: hudsucker::hyper_util::client::legacy::Error,
    ) -> Response<Body> {
        self.relay_error(&error)
    }

    /// Only Cursor's own hosts are decrypted; every other connection is
    /// tunneled byte for byte.
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "hudsucker's HttpHandler trait declares every hook async"
    )]
    async fn should_intercept_connect(
        &mut self,
        _ctx: &HttpContext,
        request: &Request<Body>,
    ) -> bool {
        !self.shutdown.is_cancelled()
            && request
                .uri()
                .authority()
                .is_some_and(|authority| is_cursor_host(authority.host()))
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "hudsucker's HttpHandler trait declares every hook async"
    )]
    async fn should_intercept_tls(
        &mut self,
        _ctx: &HttpContext,
        hello: hudsucker::rustls::server::ClientHello<'_>,
    ) -> bool {
        !self.shutdown.is_cancelled() && hello.server_name().is_some_and(is_cursor_host)
    }
}

fn hudsucker_body_stream(
    body: Body,
) -> impl Stream<Item = std::result::Result<Bytes, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold(body, |mut body| async move {
        loop {
            let next = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
            match next {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data()
                        && !data.is_empty()
                    {
                        return Some((Ok(data), body));
                    }
                }
                Some(Err(error)) => {
                    return Some((Err(std::io::Error::other(error.to_string())), body));
                }
                None => return None,
            }
        }
    })
}

async fn build_outbound_request(
    client: &reqwest::Client,
    request: Request<Body>,
) -> std::result::Result<reqwest::RequestBuilder, std::io::Error> {
    let (parts, body) = request.into_parts();
    let url = parts.uri.to_string();
    let mut headers = parts.headers;
    // Check body framing before removing hop-by-hop headers like `Transfer-Encoding`.
    let has_body_framing = headers.contains_key(header::TRANSFER_ENCODING)
        || headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .is_some_and(|len| len > 0);
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(PER_MODEL_LATCH_HEADER);
    headers.remove(SELF_CHECK_HEADER);
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);

    let builder = client.request(parts.method, url).headers(headers);
    if body.is_end_stream() || (!has_body_framing && body.size_hint().exact() == Some(0)) {
        let mut drained = Vec::new();
        let mut stream = std::pin::pin!(hudsucker_body_stream(body));
        while let Some(chunk) = stream.next().await {
            drained.extend_from_slice(&chunk?);
        }
        return Ok(if drained.is_empty() {
            builder
        } else {
            builder.body(drained)
        });
    }
    Ok(builder.body(reqwest::Body::wrap_stream(hudsucker_body_stream(body))))
}

fn into_streaming_response(
    upstream: reqwest::Response,
    shutdown: CancellationToken,
) -> Response<Body> {
    let status = upstream.status();
    let mut response_headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut response_headers);
    let stream = async_stream::stream! {
        let mut body_stream = upstream.bytes_stream();
        loop {
            let next = tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                chunk = body_stream.next() => chunk,
            };
            match next {
                Some(Ok(bytes)) => yield Ok::<Bytes, std::io::Error>(bytes),
                Some(Err(error)) => {
                    yield Err(std::io::Error::other(error.without_url().to_string()));
                    break;
                }
                None => break,
            }
        }
    };
    let mut response = Response::new(Body::from_stream(SyncStream::new(Box::pin(stream))));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;
    response
}

struct SyncStream<S> {
    inner: Mutex<S>,
}

impl<S> SyncStream<S> {
    fn new(inner: S) -> Self {
        Self {
            inner: Mutex::new(inner),
        }
    }
}

impl<S> Stream for SyncStream<S>
where
    S: Stream + Unpin,
{
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut inner = self.inner.lock();
        Pin::new(&mut *inner).poll_next(cx)
    }
}

fn remove_hop_by_hop_headers(headers: &mut HeaderMap) {
    let connection_headers: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    for name in connection_headers {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::PROXY_AUTHENTICATE,
        header::PROXY_AUTHORIZATION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
    headers.remove("proxy-connection");
    headers.remove("keep-alive");
}

fn is_agent_websocket_upgrade(uri: &Uri, headers: &HeaderMap) -> bool {
    uri.path() == AGENT_RUN_WEBSOCKET_PATH && is_websocket_upgrade(headers)
}

fn has_header_token(headers: &HeaderMap, name: &header::HeaderName, expected: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case(expected))
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    has_header_token(headers, &header::UPGRADE, "websocket")
        && has_header_token(headers, &header::CONNECTION, "upgrade")
}

#[cfg(feature = "cursor-capture")]
fn into_hudsucker_body(body: cursor_capture::CaptureBody<Body>) -> Body {
    let mut pinned: Pin<Box<cursor_capture::CaptureBody<Body>>> = Box::pin(body);
    Body::from_stream(futures_util::stream::poll_fn(
        move |cx: &mut Context<'_>| loop {
            match pinned.as_mut().poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        return Poll::Ready(Some(Ok(data)));
                    }
                }
                Poll::Ready(Some(Err(err))) => return Poll::Ready(Some(Err(err))),
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        },
    ))
}

fn rejected_response(status: StatusCode) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONNECTION, HeaderValue::from_static("close"))
        .body(Body::empty())
        .expect("a static proxy rejection response is valid")
}

fn upgrade_required() -> Response<Body> {
    Response::builder()
        .status(StatusCode::UPGRADE_REQUIRED)
        .header(header::CONNECTION, HeaderValue::from_static("close"))
        .header(header::UPGRADE, HeaderValue::from_static("HTTP/1.1"))
        .body(Body::empty())
        .expect("a static 426 response is valid")
}

fn bad_gateway_response(message: &'static str) -> Response<Body> {
    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .body(Body::from(message))
        .expect("a static bad gateway response is valid")
}

/// Loopback hosts that must always bypass the local MITM proxy so Cursor's
/// child processes, terminals, and local dev servers never loop through it.
pub(super) const REQUIRED_LOOPBACK_NO_PROXY: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// Portable POSIX (`sh` / `bash` / `zsh`) snippet without single quotes that
/// merges `$NO_PROXY` and `$no_proxy`, strips wildcard / `*.cursor.sh` entries,
/// deduplicates case-insensitively, appends loopback exclusions, and stores the
/// result in `_cbn_no_proxy`.
pub(super) const POSIX_NO_PROXY_SNIPPET: &str = r#"_cbn_no_proxy=""
_cbn_seen=","
_cbn_rest="$(printf "%s" "${NO_PROXY:-},${no_proxy:-},localhost,127.0.0.1,::1" | tr ";" ",")"
while [ -n "$_cbn_rest" ]; do
  case "$_cbn_rest" in
    *,*) _cbn_item="${_cbn_rest%%,*}"; _cbn_rest="${_cbn_rest#*,}" ;;
    *) _cbn_item="$_cbn_rest"; _cbn_rest="" ;;
  esac
  while :; do
    case "$_cbn_item" in
      " "*|"	"*) _cbn_item="${_cbn_item#?}" ;;
      *" "|*"	") _cbn_item="${_cbn_item%?}" ;;
      *) break ;;
    esac
  done
  [ -z "$_cbn_item" ] && continue
  [ "$_cbn_item" = "*" ] && continue
  _cbn_norm="$(printf "%s" "$_cbn_item" | tr A-Z a-z)"
  _cbn_host="${_cbn_norm#*://}"
  _cbn_host="${_cbn_host%%/*}"
  _cbn_host="${_cbn_host%%\?*}"
  _cbn_host="${_cbn_host%%#*}"
  case "$_cbn_host" in
    "["*"]"*) _cbn_host="${_cbn_host#\[}"; _cbn_host="${_cbn_host%%\]*}" ;;
    *:*:*) ;;
    *:[0-9]*)
      _cbn_port="${_cbn_host##*:}"
      case "$_cbn_port" in
        ""|*[!0-9]*) ;;
        *) _cbn_host="${_cbn_host%:*}" ;;
      esac
      ;;
  esac
  while [ "${_cbn_host#\*}" != "$_cbn_host" ]; do _cbn_host="${_cbn_host#\*}"; done
  while [ "${_cbn_host#.}" != "$_cbn_host" ]; do _cbn_host="${_cbn_host#.}"; done
  while [ "${_cbn_host%.}" != "$_cbn_host" ]; do _cbn_host="${_cbn_host%.}"; done
  case "$_cbn_host" in
    ""|sh|cursor.sh|*.cursor.sh) continue ;;
  esac
  case "$_cbn_seen" in
    *",$_cbn_norm,"*) continue ;;
  esac
  _cbn_seen="${_cbn_seen}${_cbn_norm},"
  _cbn_no_proxy="${_cbn_no_proxy:+$_cbn_no_proxy,}$_cbn_item"
done"#;

/// The hosts Cursor talks to for AI, account and dashboard traffic.
pub fn is_cursor_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(host.as_str(), "api2.cursor.sh" | "api3.cursor.sh") || host.ends_with(".cursor.sh")
}

/// Whether a `NO_PROXY` / `http.noProxy` token would bypass any `*.cursor.sh`
/// host (for example `*`, `cursor.sh`, `.cursor.sh`, `*.cursor.sh`,
/// `api2.cursor.sh`, or `.sh`).
#[must_use]
pub(super) fn no_proxy_entry_bypasses_cursor(entry: &str) -> bool {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == "*" {
        return true;
    }
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host_part = if authority.starts_with('[') {
        authority
            .split_once(']')
            .map_or(authority, |(bracketed, _)| &bracketed[1..])
    } else if authority.matches(':').count() == 1 {
        authority
            .rsplit_once(':')
            .filter(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
            .map_or(authority, |(host, _)| host)
    } else {
        authority
    };
    let normalized = host_part
        .trim_start_matches('*')
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    normalized == "sh" || normalized == "cursor.sh" || is_cursor_host(&normalized)
}

/// Keeps user `NO_PROXY` / `http.noProxy` entries that do not bypass
/// `*.cursor.sh`, deduplicates case-insensitively, and ensures required
/// loopback exclusions (`localhost`, `127.0.0.1`, `::1`) are present.
#[must_use]
pub(super) fn sanitize_no_proxy_entries<'a>(
    existing: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();

    for raw in existing {
        let entry = raw.trim();
        if entry.is_empty() || no_proxy_entry_bypasses_cursor(entry) {
            continue;
        }
        if seen.insert(entry.to_ascii_lowercase()) {
            entries.push(entry.to_owned());
        }
    }

    for loopback in REQUIRED_LOOPBACK_NO_PROXY {
        if seen.insert(loopback.to_owned()) {
            entries.push(loopback.to_owned());
        }
    }

    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{ca::CaManager, upstream_proxy::UpstreamProxyConfig};

    fn test_ca(dir: &std::path::Path) -> LoadedCa {
        let ca = CaManager::at(dir.join("ca"));
        ca.initialize().unwrap();
        ca.load().unwrap()
    }

    fn test_ca_with_der(dir: &std::path::Path) -> (LoadedCa, Vec<u8>) {
        let ca = CaManager::at(dir.join("ca"));
        ca.initialize().unwrap();
        let pem_text = std::fs::read_to_string(ca.cert_path()).unwrap();
        let der = pem::parse(&pem_text).unwrap().into_contents();
        (ca.load().unwrap(), der)
    }

    /// Binds `port` again, retrying while the kernel finishes releasing it.
    async fn bind_again(port: u16) -> TcpListener {
        for _ in 0..50 {
            match TcpListener::bind(("127.0.0.1", port)).await {
                Ok(listener) => return listener,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
        panic!("port {port} was never released");
    }

    #[tokio::test]
    async fn starting_twice_returns_the_same_port_and_stopping_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = ProxyRuntime::default();

        let started = runtime
            .start(
                Routing::default(),
                test_ca(dir.path()),
                0,
                #[cfg(feature = "cursor-capture")]
                None,
            )
            .await
            .unwrap();
        assert!(started.port != 0);
        assert_eq!(runtime.url().as_deref(), Some(started.url.as_str()));
        assert_eq!(runtime.port(), Some(started.port));

        let again = runtime
            .start(
                Routing::default(),
                test_ca(dir.path()),
                0,
                #[cfg(feature = "cursor-capture")]
                None,
            )
            .await
            .unwrap();
        assert_eq!(again, started);

        runtime.stop().await;
        assert_eq!(runtime.url(), None);
        assert_eq!(runtime.port(), None);
        assert!(!runtime.running());
        let listener = bind_again(started.port).await;
        drop(listener);
    }

    #[tokio::test]
    async fn a_taken_port_falls_back_to_a_free_one() {
        let dir = tempfile::tempdir().unwrap();
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let taken = occupied.local_addr().unwrap().port();
        let mut runtime = ProxyRuntime::default();

        let started = runtime
            .start(
                Routing::default(),
                test_ca(dir.path()),
                taken,
                #[cfg(feature = "cursor-capture")]
                None,
            )
            .await
            .unwrap();

        assert_ne!(started.port, taken);
        runtime.stop().await;
    }

    #[tokio::test]
    async fn dropping_releases_the_listening_port() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = ProxyRuntime::default();
        let started = runtime
            .start(
                Routing::default(),
                test_ca(dir.path()),
                0,
                #[cfg(feature = "cursor-capture")]
                None,
            )
            .await
            .unwrap();

        drop(runtime);
        tokio::task::yield_now().await;

        let listener = bind_again(started.port).await;
        drop(listener);
    }

    #[tokio::test]
    async fn non_cursor_connect_chains_through_upstream_http_proxy_drains_on_stop_and_reports_502()
    {
        use tokio::io::AsyncReadExt as _;

        // Mock upstream HTTP proxy that accepts CONNECT to api.x.ai:443, echoes
        // one exchange, then stays open until the tunnel is closed on stop().
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();
        let upstream_task = tokio::spawn(async move {
            let (mut sock, _) = upstream_listener.accept().await.unwrap();
            let mut head = [0u8; 512];
            let n = sock.read(&mut head).await.unwrap();
            let text = String::from_utf8_lossy(&head[..n]);
            assert!(
                text.starts_with("CONNECT api.x.ai:443 HTTP/1.1\r\n"),
                "{text}"
            );
            sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut body = [0u8; 4];
            sock.read_exact(&mut body).await.unwrap();
            assert_eq!(&body, b"ping");
            sock.write_all(b"pong").await.unwrap();
            // Hold open until the proxy cancels the tunnel.
            let mut hold = [0u8; 32];
            let _ = sock.read(&mut hold).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let routing = Routing::default();
        routing.set_upstream_proxy(UpstreamProxyConfig::from_env_map(
            &std::collections::BTreeMap::from([(
                "HTTPS_PROXY".to_owned(),
                format!("http://127.0.0.1:{upstream_port}"),
            )]),
            None,
        ));
        let mut runtime = ProxyRuntime::default();
        let started = runtime
            .start(
                routing.clone(),
                test_ca(dir.path()),
                0,
                #[cfg(feature = "cursor-capture")]
                None,
            )
            .await
            .unwrap();

        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", started.port))
            .await
            .unwrap();
        client
            .write_all(b"CONNECT api.x.ai:443 HTTP/1.1\r\nHost: api.x.ai:443\r\n\r\n")
            .await
            .unwrap();
        let mut resp = [0u8; 128];
        let n = client.read(&mut resp).await.unwrap();
        let resp_text = String::from_utf8_lossy(&resp[..n]);
        assert!(resp_text.starts_with("HTTP/1.1 200"), "{resp_text}");
        client.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong");

        // When upstream proxy refuses / is unreachable, client gets 502 instead of a silent 200.
        let dead_port = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        routing.set_upstream_proxy(UpstreamProxyConfig::from_env_map(
            &std::collections::BTreeMap::from([(
                "HTTPS_PROXY".to_owned(),
                format!("http://127.0.0.1:{dead_port}"),
            )]),
            None,
        ));
        let mut failing_client = tokio::net::TcpStream::connect(("127.0.0.1", started.port))
            .await
            .unwrap();
        failing_client
            .write_all(b"CONNECT api.x.ai:443 HTTP/1.1\r\nHost: api.x.ai:443\r\n\r\n")
            .await
            .unwrap();
        let n = failing_client.read(&mut resp).await.unwrap();
        let err_text = String::from_utf8_lossy(&resp[..n]);
        assert!(err_text.starts_with("HTTP/1.1 502"), "{err_text}");

        // Stopping while the first CONNECT tunnel is still open must cancel and
        // close the tunnel promptly and release the port.
        runtime.stop().await;
        let mut eof = [0u8; 16];
        let read_after_stop = tokio::time::timeout(Duration::from_secs(2), client.read(&mut eof))
            .await
            .expect("tunnel should close promptly on proxy stop")
            .unwrap();
        assert_eq!(read_after_stop, 0);
        upstream_task.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_relative_uri_and_self_loop_requests() {
        use tokio::io::AsyncReadExt as _;

        let dir = tempfile::tempdir().unwrap();
        let mut runtime = ProxyRuntime::default();
        let started = runtime
            .start(
                Routing::default(),
                test_ca(dir.path()),
                0,
                #[cfg(feature = "cursor-capture")]
                None,
            )
            .await
            .unwrap();

        // 1. Direct relative-URI HTTP request -> 400 Bad Request.
        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", started.port))
            .await
            .unwrap();
        client
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut buf = [0u8; 256];
        let n = client.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 400"), "{resp}");

        // 2. Self-loop CONNECT to own port -> 502 Bad Gateway.
        let mut loop_connect = tokio::net::TcpStream::connect(("127.0.0.1", started.port))
            .await
            .unwrap();
        let connect_req = format!(
            "CONNECT 127.0.0.1:{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            started.port, started.port
        );
        loop_connect
            .write_all(connect_req.as_bytes())
            .await
            .unwrap();
        let n = loop_connect.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 502"), "{resp}");

        // 3. Self-loop absolute-URI HTTP request to own port -> 502 Bad Gateway.
        let mut loop_http = tokio::net::TcpStream::connect(("127.0.0.1", started.port))
            .await
            .unwrap();
        let http_req = format!(
            "GET http://localhost:{}/test HTTP/1.1\r\nHost: localhost:{}\r\n\r\n",
            started.port, started.port
        );
        loop_http.write_all(http_req.as_bytes()).await.unwrap();
        let n = loop_http.read(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(resp.starts_with("HTTP/1.1 502"), "{resp}");

        runtime.stop().await;
    }

    fn mock_cursor_tls_config(dir: &std::path::Path) -> Arc<hudsucker::rustls::ServerConfig> {
        let ca_cert_pem = std::fs::read_to_string(dir.join("ca/ca.crt")).unwrap();
        let ca_key_pem = std::fs::read_to_string(dir.join("ca/ca.key")).unwrap();
        let issuer = rcgen::Issuer::from_ca_cert_pem(
            &ca_cert_pem,
            rcgen::KeyPair::from_pem(&ca_key_pem).unwrap(),
        )
        .unwrap();
        let leaf_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let leaf_params = rcgen::CertificateParams::new(vec!["api2.cursor.sh".to_owned()]).unwrap();
        let leaf_cert = leaf_params.signed_by(&leaf_key, &issuer).unwrap();
        Arc::new(
            hudsucker::rustls::ServerConfig::builder_with_provider(Arc::new(
                aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf_cert.der().clone()],
                hudsucker::rustls::pki_types::PrivateKeyDer::try_from(leaf_key.serialize_der())
                    .unwrap(),
            )
            .unwrap(),
        )
    }

    fn serve_one_tls_get(
        socket: std::net::TcpStream,
        tls_config: Arc<hudsucker::rustls::ServerConfig>,
        expected_path: &str,
        body: &str,
    ) {
        use std::io::{Read as _, Write as _};

        let conn = hudsucker::rustls::ServerConnection::new(tls_config).unwrap();
        let mut tls_stream = hudsucker::rustls::StreamOwned::new(conn, socket);
        let mut http_req = [0u8; 1024];
        let n = tls_stream.read(&mut http_req).unwrap();
        let http_text = String::from_utf8_lossy(&http_req[..n]);
        assert!(
            http_text.starts_with(&format!("GET {expected_path} HTTP/1.1\r\n")),
            "{http_text}"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        tls_stream.write_all(response.as_bytes()).unwrap();
        tls_stream.flush().unwrap();
    }

    fn spawn_mock_http_tls_upstream(
        tls_config: Arc<hudsucker::rustls::ServerConfig>,
    ) -> (u16, JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::task::spawn_blocking(move || {
            use std::io::{Read as _, Write as _};

            let (mut socket, _) = listener.accept().unwrap();
            let mut req_head = Vec::new();
            let mut byte = [0u8; 1];
            while !req_head.ends_with(b"\r\n\r\n") {
                assert_ne!(socket.read(&mut byte).unwrap(), 0);
                req_head.push(byte[0]);
            }
            let connect_line = String::from_utf8_lossy(&req_head);
            assert!(
                connect_line.starts_with("CONNECT api2.cursor.sh:443 HTTP/1.1\r\n"),
                "{connect_line}"
            );
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .unwrap();
            serve_one_tls_get(
                socket,
                tls_config,
                "/unmatched/endpoint",
                "via-upstream-tls",
            );
        });
        (port, task)
    }

    fn spawn_mock_socks5_tls_upstream(
        tls_config: Arc<hudsucker::rustls::ServerConfig>,
    ) -> (u16, JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::task::spawn_blocking(move || {
            use std::io::{Read as _, Write as _};

            let (mut socket, _) = listener.accept().unwrap();
            let mut greet = [0u8; 3];
            socket.read_exact(&mut greet).unwrap();
            assert_eq!(greet, [0x05, 0x01, 0x00]);
            socket.write_all(&[0x05, 0x00]).unwrap();

            let mut head = [0u8; 4];
            socket.read_exact(&mut head).unwrap();
            assert_eq!(&head[..3], &[0x05, 0x01, 0x00]);
            assert_eq!(head[3], 0x03);
            let mut len = [0u8; 1];
            socket.read_exact(&mut len).unwrap();
            let mut domain = vec![0u8; usize::from(len[0])];
            socket.read_exact(&mut domain).unwrap();
            let mut target_port = [0u8; 2];
            socket.read_exact(&mut target_port).unwrap();
            assert_eq!(domain, b"api2.cursor.sh");
            assert_eq!(u16::from_be_bytes(target_port), 443);

            socket
                .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .unwrap();
            serve_one_tls_get(socket, tls_config, "/unmatched/socks", "via-socks5");
        });
        (port, task)
    }

    #[tokio::test]
    async fn unmatched_cursor_https_forwards_through_upstream_proxy_and_refuses_agent_ws_with_426()
    {
        let dir = tempfile::tempdir().unwrap();
        let (ca, ca_der) = test_ca_with_der(dir.path());
        let tls_config = mock_cursor_tls_config(dir.path());

        let (http_port, http_task) = spawn_mock_http_tls_upstream(Arc::clone(&tls_config));
        let routing = Routing::default();
        routing.set_upstream_proxy(UpstreamProxyConfig::from_env_map(
            &std::collections::BTreeMap::from([(
                "HTTPS_PROXY".to_owned(),
                format!("http://127.0.0.1:{http_port}"),
            )]),
            None,
        ));
        routing.set_extra_root_cert_der(ca_der.clone());

        let mut runtime = ProxyRuntime::default();
        let started = runtime
            .start(
                routing.clone(),
                ca,
                0,
                #[cfg(feature = "cursor-capture")]
                None,
            )
            .await
            .unwrap();

        let client = reqwest::Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::all(&started.url).unwrap())
            .add_root_certificate(reqwest::Certificate::from_der(&ca_der).unwrap())
            .build()
            .unwrap();

        // 1. Unmatched `*.cursor.sh` HTTPS request goes through the configured upstream HTTP proxy.
        let reply = client
            .get("https://api2.cursor.sh/unmatched/endpoint")
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(reply.text().await.unwrap(), "via-upstream-tls");
        http_task.await.unwrap();

        // 2. Switching the upstream proxy to SOCKS5h dynamically rebuilds the client.
        let (socks_port, socks_task) = spawn_mock_socks5_tls_upstream(tls_config);
        routing.set_upstream_proxy(UpstreamProxyConfig::from_env_map(
            &std::collections::BTreeMap::from([(
                "ALL_PROXY".to_owned(),
                format!("socks5h://127.0.0.1:{socks_port}"),
            )]),
            None,
        ));
        let socks_reply = client
            .get("https://api2.cursor.sh/unmatched/socks")
            .send()
            .await
            .unwrap();
        assert_eq!(socks_reply.status(), StatusCode::OK);
        assert_eq!(socks_reply.text().await.unwrap(), "via-socks5");
        socks_task.await.unwrap();

        // 3. `/agent/v1/run` HTTP/1.1 WebSocket upgrade on `api2.cursor.sh` returns 426 Upgrade Required.
        let h1_client = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .proxy(reqwest::Proxy::all(&started.url).unwrap())
            .add_root_certificate(reqwest::Certificate::from_der(&ca_der).unwrap())
            .build()
            .unwrap();
        let ws_reply = h1_client
            .get("https://api2.cursor.sh/agent/v1/run")
            .header(header::CONNECTION, "keep-alive, Upgrade")
            .header(header::UPGRADE, "h2c, WebSocket")
            .send()
            .await
            .unwrap();
        assert_eq!(ws_reply.status(), StatusCode::UPGRADE_REQUIRED);
        assert_eq!(ws_reply.headers().get(header::UPGRADE).unwrap(), "HTTP/1.1");

        runtime.stop().await;
    }

    #[test]
    fn agent_websocket_upgrade_detection_matches_rfc9110_comma_and_multi_header_tokens() {
        let mut ws_headers = HeaderMap::new();
        ws_headers.insert(header::UPGRADE, HeaderValue::from_static("WebSocket"));
        ws_headers.insert(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, Upgrade"),
        );

        let agent_uri: Uri = "https://api2.cursor.sh/agent/v1/run".parse().unwrap();
        assert!(is_agent_websocket_upgrade(&agent_uri, &ws_headers));

        let mut split_headers = HeaderMap::new();
        split_headers.append(header::CONNECTION, HeaderValue::from_static("keep-alive"));
        split_headers.append(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        split_headers.append(header::UPGRADE, HeaderValue::from_static("h2c, websocket"));
        assert!(is_agent_websocket_upgrade(&agent_uri, &split_headers));

        let other_uri: Uri = "https://api2.cursor.sh/other/ws".parse().unwrap();
        assert!(!is_agent_websocket_upgrade(&other_uri, &ws_headers));

        let mut plain_headers = HeaderMap::new();
        plain_headers.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
        assert!(!is_agent_websocket_upgrade(&agent_uri, &plain_headers));

        let response = upgrade_required();
        assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
        assert_eq!(response.headers().get(header::CONNECTION).unwrap(), "close");
        assert_eq!(response.headers().get(header::UPGRADE).unwrap(), "HTTP/1.1");
    }

    #[test]
    fn only_cursor_hosts_are_cursor_hosts() {
        for host in [
            "api2.cursor.sh",
            "api3.cursor.sh",
            "repo.cursor.sh",
            "API2.CURSOR.SH.",
        ] {
            assert!(is_cursor_host(host), "{host}");
        }
        for host in ["cursor.com", "notcursor.sh", "example.com", ""] {
            assert!(!is_cursor_host(host), "{host}");
        }
    }

    #[test]
    fn sanitizes_no_proxy_entries_preserving_user_rules_and_loopback() {
        for bypass in [
            "*",
            "cursor.sh",
            ".cursor.sh",
            "*.cursor.sh",
            "*.cursor.sh:443",
            "api2.cursor.sh",
            "API3.CURSOR.SH.",
            "https://api2.cursor.sh:443/v1",
            "sh",
            ".sh",
            "*.sh",
        ] {
            assert!(no_proxy_entry_bypasses_cursor(bypass), "{bypass}");
        }
        for safe in [
            "localhost",
            "127.0.0.1",
            "::1",
            "[::1]:8080",
            "localhost:3000",
            "10.0.0.0/8",
            ".corp.internal",
            "*.internal.example.com",
            "notcursor.sh",
            "cursor.com",
        ] {
            assert!(!no_proxy_entry_bypasses_cursor(safe), "{safe}");
        }

        let tokens = "*.corp.internal, *.cursor.sh, *, LOCALHOST, 10.0.0.0/8"
            .split([',', ';'])
            .chain("notcursor.sh; api2.cursor.sh; localhost; [::1]".split([',', ';']));
        assert_eq!(
            sanitize_no_proxy_entries(tokens).join(","),
            "*.corp.internal,LOCALHOST,10.0.0.0/8,notcursor.sh,[::1],127.0.0.1,::1"
        );
        assert_eq!(
            sanitize_no_proxy_entries(std::iter::empty()).join(","),
            "localhost,127.0.0.1,::1"
        );
    }

    #[cfg(unix)]
    #[test]
    fn posix_no_proxy_snippet_matches_rust_sanitizer_in_sh_and_zsh() {
        use std::process::Command;

        let script = format!("{POSIX_NO_PROXY_SNIPPET}\nprintf '%s' \"$_cbn_no_proxy\"\n");
        let mut shells: Vec<(&str, Vec<&str>)> = vec![("/bin/sh", vec!["-c", &script])];
        if std::path::Path::new("/bin/zsh").is_file() {
            shells.push(("/bin/zsh", vec!["-f", "-c", &script]));
        }

        for (shell, args) in shells {
            let output = Command::new(shell)
                .args(&args)
                .env(
                    "NO_PROXY",
                    "*.corp.internal, *.cursor.sh, *, LOCALHOST, 10.0.0.0/8",
                )
                .env(
                    "no_proxy",
                    "notcursor.sh; https://API2.CURSOR.SH:443/v1; localhost; [::1]",
                )
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{shell} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                "*.corp.internal,LOCALHOST,10.0.0.0/8,notcursor.sh,[::1],127.0.0.1,::1",
                "shell={shell}"
            );
        }
    }

    fn test_local_paths(head: &RequestHead<'_>) -> bool {
        matches!(
            head.path,
            "/aiserver.v1.InferenceService/RunInferenceSSE"
                | "/aiserver.v1.BidiService/BidiAppend"
                | "/auth/stripe_profile"
        )
    }

    fn post_head<'a>(host: &'a str, path: &'a str) -> RequestHead<'a> {
        RequestHead {
            host,
            method: &Method::POST,
            path,
            content_type: Some("application/connect+proto"),
        }
    }

    #[test]
    fn a_backendless_takeover_routes_nothing() {
        let routing = Routing::default();
        assert_eq!(
            routing.decide(&post_head(
                "api2.cursor.sh",
                "/aiserver.v1.BidiService/BidiAppend"
            )),
            RouteDecision::Upstream
        );
    }

    #[test]
    fn backend_loop_rpcs_stay_with_cursor_upstream() {
        let routing = Routing::default();
        routing.set_backend_addr(SocketAddr::from(([127, 0, 0, 1], 3000)), test_local_paths);
        for path in [
            "/agent.v1.AgentService/Run",
            "/agent.v1.AgentService/RunSSE",
            "/agent.v1.AgentService/RunPoll",
        ] {
            assert_eq!(
                routing.decide(&post_head("api2.cursor.sh", path)),
                RouteDecision::Upstream,
                "{path}"
            );
        }
    }

    #[test]
    fn the_local_loop_pair_is_routed_locally() {
        let routing = Routing::default();
        let backend = SocketAddr::from(([127, 0, 0, 1], 3000));
        routing.set_backend_addr(backend, test_local_paths);
        for path in [
            "/aiserver.v1.InferenceService/RunInferenceSSE",
            "/aiserver.v1.BidiService/BidiAppend",
        ] {
            assert_eq!(
                routing.decide(&post_head("api2.cursor.sh", path)),
                RouteDecision::Local(backend),
                "{path}"
            );
        }
    }

    #[test]
    fn a_configured_backend_routes_only_allowlisted_cursor_paths() {
        let routing = Routing::default();
        let backend = SocketAddr::from(([127, 0, 0, 1], 3000));
        routing.set_backend_addr(backend, test_local_paths);
        assert_eq!(
            routing.decide(&post_head(
                "api2.cursor.sh",
                "/aiserver.v1.BidiService/BidiAppend"
            )),
            RouteDecision::Local(backend)
        );
        assert_eq!(
            routing.decide(&post_head("api2.cursor.sh", "/auth/stripe_profile")),
            RouteDecision::Local(backend)
        );
        assert_eq!(
            routing.decide(&post_head(
                "api2.cursor.sh",
                "/aiserver.v1.AiService/SomeOtherMethod"
            )),
            RouteDecision::Upstream
        );
        assert_eq!(
            routing.decide(&post_head("example.com", "/auth/stripe_profile")),
            RouteDecision::Tunnel
        );
    }

    #[test]
    fn a_backend_arriving_after_start_updates_the_shared_route() {
        let routing = Routing::default();
        let (tunnels, _drain) = TunnelTracker::new();
        let relay = CursorRelay {
            routing: routing.clone(),
            proxy_port: 0,
            telemetry: Arc::new(ProxyTelemetry::default()),
            shutdown: CancellationToken::new(),
            tunnels,
            #[cfg(feature = "cursor-capture")]
            capture: None,
            #[cfg(feature = "cursor-capture")]
            in_flight: None,
        };
        assert_eq!(
            relay
                .routing
                .decide(&post_head("api2.cursor.sh", "/auth/stripe_profile")),
            RouteDecision::Upstream
        );

        let backend = SocketAddr::from(([127, 0, 0, 1], 3000));
        routing.set_backend_addr(backend, test_local_paths);

        assert_eq!(
            relay
                .routing
                .decide(&post_head("api2.cursor.sh", "/auth/stripe_profile")),
            RouteDecision::Local(backend)
        );
    }

    #[test]
    fn a_non_loopback_backend_is_not_used() {
        let routing = Routing::default();
        routing.set_backend_addr(SocketAddr::from(([192, 0, 2, 1], 3000)), test_local_paths);
        assert_eq!(
            routing.decide(&post_head("api2.cursor.sh", "/auth/stripe_profile")),
            RouteDecision::Upstream
        );
    }

    #[cfg(feature = "cursor-capture")]
    async fn run_capture_turn(
        routing: &Routing,
        capture: &ProxyCapture,
        url: &str,
        response_route: Option<&'static str>,
    ) -> (Uri, Option<hudsucker::hyper::header::HeaderValue>) {
        let (tunnels, _drain) = TunnelTracker::new();
        let mut relay = CursorRelay {
            routing: routing.clone(),
            proxy_port: 0,
            telemetry: Arc::new(ProxyTelemetry::default()),
            shutdown: CancellationToken::new(),
            tunnels,
            capture: Some(capture.clone()),
            in_flight: None,
        };
        let req = Request::post(url).body(Body::from("req")).unwrap();
        let forwarded = match relay.prepare_relay(req, RelayOrigin::Client) {
            PreparedRelay::Local(req) | PreparedRelay::Upstream(req) => req,
            PreparedRelay::Immediate(_) => panic!("expected forwarded request"),
        };
        let forwarded_uri = forwarded.uri().clone();
        let mut body = forwarded.into_body();
        while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await
        {
            let _ = frame.unwrap();
        }
        let mut upstream_resp = Response::new(Body::from("resp"));
        if let Some(value) = response_route {
            upstream_resp.headers_mut().insert(
                ROUTE_HEADER,
                hudsucker::hyper::header::HeaderValue::from_static(value),
            );
        }
        let resp = relay.relay_response(upstream_resp);
        let leaked_header = resp.headers().get(ROUTE_HEADER).cloned();
        let mut resp_body = resp.into_body();
        while let Some(frame) =
            std::future::poll_fn(|cx| Pin::new(&mut resp_body).poll_frame(cx)).await
        {
            let _ = frame.unwrap();
        }
        (forwarded_uri, leaked_header)
    }

    #[cfg(feature = "cursor-capture")]
    #[tokio::test]
    async fn relay_captures_all_cursor_traffic_with_route_attribution() {
        let store = cursor_capture::ExchangeStore::memory(200);
        let recorder = cursor_capture::Recorder::new(store.clone());
        let enabled = Arc::new(AtomicBool::new(false));
        let capture = ProxyCapture {
            recorder: recorder.clone(),
            enabled: Arc::clone(&enabled),
        };
        let routing = Routing::default();
        routing.set_backend_addr(SocketAddr::from(([127, 0, 0, 1], 3000)), test_local_paths);

        let _ = run_capture_turn(
            &routing,
            &capture,
            "https://api2.cursor.sh/aiserver.v1.BidiService/BidiAppend",
            None,
        )
        .await;
        recorder.flush();
        assert_eq!(store.summaries("").unwrap().len(), 0);

        enabled.store(true, Ordering::Relaxed);
        let (local_uri, _) = run_capture_turn(
            &routing,
            &capture,
            "https://api2.cursor.sh/aiserver.v1.BidiService/BidiAppend",
            None,
        )
        .await;
        assert_eq!(local_uri.authority().unwrap().as_str(), "127.0.0.1:3000");

        let (_, leaked) = run_capture_turn(
            &routing,
            &capture,
            "https://api2.cursor.sh/aiserver.v1.BidiService/BidiAppend",
            Some("upstream"),
        )
        .await;
        assert!(leaked.is_none());

        let (direct_uri, _) = run_capture_turn(
            &routing,
            &capture,
            "https://api2.cursor.sh/agent.v1.AgentService/UploadConversationBlobs",
            None,
        )
        .await;
        assert_eq!(
            direct_uri.to_string(),
            "https://api2.cursor.sh/agent.v1.AgentService/UploadConversationBlobs"
        );

        recorder.flush();
        let summaries = store.summaries("").unwrap();
        assert_eq!(summaries.len(), 3, "{summaries:?}");
        assert_eq!(
            summaries[0].path,
            "/agent.v1.AgentService/UploadConversationBlobs"
        );
        assert_eq!(summaries[0].route, cursor_capture::ExchangeRoute::Upstream);
        assert_eq!(summaries[1].route, cursor_capture::ExchangeRoute::Upstream);
        assert_eq!(summaries[2].route, cursor_capture::ExchangeRoute::Local);
        assert_eq!(
            summaries[2].url,
            "https://api2.cursor.sh/aiserver.v1.BidiService/BidiAppend"
        );
    }
}
