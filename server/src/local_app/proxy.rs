//! Configures the local application proxy.
mod outbound;

use std::{
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use axum::http::uri::Authority;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use hudsucker::{
    certificate_authority::RcgenAuthority,
    hyper::{
        body::Body as HttpBody,
        header::{self, HeaderValue},
        HeaderMap, Method, Request, Response, StatusCode, Uri,
    },
    hyper_util::rt::TokioIo,
    rustls::crypto::aws_lc_rs,
    Body, HttpContext, HttpHandler, Proxy, RequestOrResponse,
};
use parking_lot::{Mutex, RwLock};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    api::cursor::proxy::UPSTREAM_URL_HEADER,
    cursor::services::tab::is_tab_path,
    network::NetworkClients,
    store::{Store, TabMode},
    Error, Result,
};

use super::ca::LoadedCa;

const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const TUNNEL_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct ProxyRuntime {
    url: Option<String>,
    port: Option<u16>,
    shutdown: Option<CancellationToken>,
    tunnels: Option<TaskTracker>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl ProxyRuntime {
    pub fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }
    pub fn url(&self) -> Option<String> {
        self.running().then(|| self.url.clone()).flatten()
    }
    pub fn port(&self) -> Option<u16> {
        if self.running() {
            self.port
        } else {
            None
        }
    }

    pub async fn start(
        &mut self,
        backend: SocketAddr,
        ca: LoadedCa,
        requested_port: u16,
        tab_mode: Arc<RwLock<TabMode>>,
        store: Store,
        clients: NetworkClients,
    ) -> Result<(String, u16)> {
        if let Some(url) = self.url() {
            return Ok((url, self.port.unwrap_or_default()));
        }
        let listener = bind_proxy_listener(requested_port).await?;
        let address = listener.local_addr()?;
        let (stop, done) = oneshot::channel();
        let shutdown = CancellationToken::new();
        let tunnels = TaskTracker::new();
        let authority = RcgenAuthority::new(ca.issuer, 1_000, aws_lc_rs::default_provider());
        let proxy = Proxy::builder()
            .with_listener(listener)
            .with_ca(authority)
            .with_rustls_connector(aws_lc_rs::default_provider())
            .with_http_handler(CursorRelay {
                backend,
                proxy_port: address.port(),
                tab_mode,
                store,
                clients,
                shutdown: shutdown.clone(),
                tunnels: tunnels.clone(),
            })
            .with_graceful_shutdown(async move {
                let _ = done.await;
            })
            .build()
            .map_err(|error| Error::Store(format!("build Cursor proxy: {error}")))?;
        self.shutdown = Some(shutdown);
        self.tunnels = Some(tunnels);
        self.stop = Some(stop);
        self.url = Some(format!("http://{address}"));
        self.port = Some(address.port());
        self.task = Some(tokio::spawn(async move {
            if let Err(error) = proxy.start().await {
                tracing::error!(%error, "Cursor proxy stopped unexpectedly");
            }
        }));
        Ok((self.url.clone().unwrap(), address.port()))
    }

    pub async fn stop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            shutdown.cancel();
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(mut task) = self.task.take() {
            if tokio::time::timeout(STOP_TIMEOUT, &mut task).await.is_err() {
                tracing::warn!("Cursor proxy did not exit within 5s; aborting");
                task.abort();
                let _ = task.await;
            }
        }
        if let Some(tunnels) = self.tunnels.take() {
            tunnels.close();
            let _ = tokio::time::timeout(TUNNEL_DRAIN_TIMEOUT, tunnels.wait()).await;
        }
        self.url = None;
        self.port = None;
    }
}

async fn bind_proxy_listener(requested_port: u16) -> Result<TcpListener> {
    let requested = SocketAddr::from(([127, 0, 0, 1], requested_port));
    match TcpListener::bind(requested).await {
        Ok(listener) => Ok(listener),
        Err(error) if requested_port != 0 => {
            tracing::warn!(%requested, %error, "configured proxy port unavailable; selecting a random port");
            Ok(TcpListener::bind("127.0.0.1:0").await?)
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone)]
struct CursorRelay {
    backend: SocketAddr,
    proxy_port: u16,
    tab_mode: Arc<RwLock<TabMode>>,
    store: Store,
    clients: NetworkClients,
    shutdown: CancellationToken,
    tunnels: TaskTracker,
}

impl CursorRelay {
    fn rejected(status: StatusCode) -> Response<Body> {
        Response::builder()
            .status(status)
            .header(header::CONNECTION, HeaderValue::from_static("close"))
            .body(Body::empty())
            .expect("static proxy response")
    }

    fn upgrade_required() -> Response<Body> {
        Response::builder()
            .status(StatusCode::UPGRADE_REQUIRED)
            .header(header::CONNECTION, HeaderValue::from_static("close"))
            .header(header::UPGRADE, HeaderValue::from_static("HTTP/1.1"))
            .body(Body::empty())
            .expect("static 426 response")
    }

    async fn handle_connect_tunnel(
        &self,
        mut request: Request<Body>,
        authority: Authority,
    ) -> Response<Body> {
        let Some(target_port) = authority.port_u16() else {
            return Self::rejected(StatusCode::BAD_REQUEST);
        };
        let target_host = authority.host().to_owned();
        let route = match outbound::resolve_outbound_route(
            &self.store,
            &target_host,
            target_port,
            self.proxy_port,
        )
        .await
        {
            Ok(route) => route,
            Err(error) => {
                tracing::warn!(%error, "failed to resolve outbound route for CONNECT tunnel");
                return Self::rejected(StatusCode::BAD_GATEWAY);
            }
        };
        let mut upstream = match outbound::connect_tunnel(route, &target_host, target_port).await {
            Ok(stream) => stream,
            Err(error) => {
                tracing::warn!(%error, "failed to establish outbound CONNECT tunnel");
                return Self::rejected(StatusCode::BAD_GATEWAY);
            }
        };
        let shutdown = self.shutdown.clone();
        self.tunnels.spawn(async move {
            let upgraded = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                result = hudsucker::hyper::upgrade::on(&mut request) => match result {
                    Ok(upgraded) => upgraded,
                    Err(error) => {
                        tracing::debug!(%error, "CONNECT tunnel upgrade failed");
                        return;
                    }
                },
            };
            let mut client = TokioIo::new(upgraded);
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {}
                result = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {
                    if let Err(error) = result {
                        tracing::debug!(%error, "CONNECT tunnel closed");
                    }
                }
            }
        });
        Response::new(Body::empty())
    }

    async fn forward_via_network_clients(&self, request: Request<Body>) -> Response<Body> {
        let (parts, body) = request.into_parts();
        let url = parts.uri.to_string();
        let mut headers = parts.headers;
        headers.remove(UPSTREAM_URL_HEADER);
        headers.remove(header::HOST);
        remove_hop_by_hop_headers(&mut headers);

        let client = match self.clients.cursor_client().await {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(%error, "failed to acquire outbound HTTP client for proxy relay");
                return Self::rejected(StatusCode::BAD_GATEWAY);
            }
        };
        let upstream_body = reqwest::Body::wrap_stream(hudsucker_body_stream(body));
        let send = client
            .request(parts.method, url)
            .headers(headers)
            .body(upstream_body)
            .send();
        let upstream = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Self::rejected(StatusCode::SERVICE_UNAVAILABLE),
            result = send => match result {
                Ok(response) => response,
                Err(error) => {
                    let error = error.without_url();
                    tracing::warn!(%error, "outbound proxy relay request failed");
                    return Self::rejected(StatusCode::BAD_GATEWAY);
                }
            }
        };

        let status = upstream.status();
        let mut response_headers = upstream.headers().clone();
        remove_hop_by_hop_headers(&mut response_headers);
        let shutdown = self.shutdown.clone();
        let stream = async_stream::stream! {
            let mut body_stream = upstream.bytes_stream();
            loop {
                let next = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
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
}

impl HttpHandler for CursorRelay {
    async fn handle_request(
        &mut self,
        _ctx: &HttpContext,
        mut request: Request<Body>,
    ) -> RequestOrResponse {
        if self.shutdown.is_cancelled() {
            return Self::rejected(StatusCode::SERVICE_UNAVAILABLE).into();
        }
        if request.method() == Method::CONNECT {
            let Some(authority) = request.uri().authority().cloned() else {
                return Self::rejected(StatusCode::BAD_REQUEST).into();
            };
            if is_cursor_host(authority.host()) {
                return request.into();
            }
            return self.handle_connect_tunnel(request, authority).await.into();
        }

        let original = request.uri().clone();
        if original.scheme().is_none() || original.authority().is_none() {
            tracing::debug!(uri = %original, "rejected non-proxy relative request on proxy port");
            return Self::rejected(StatusCode::BAD_REQUEST).into();
        }
        let host = original.host().unwrap_or_default();
        let default_port = if original.scheme_str() == Some("https") {
            443
        } else {
            80
        };
        let port = original.port_u16().unwrap_or(default_port);
        if outbound::is_loopback_host(host) && port == self.proxy_port {
            return Self::rejected(StatusCode::BAD_GATEWAY).into();
        }

        if is_cursor_host(host) && is_agent_websocket_upgrade(&original, request.headers()) {
            tracing::info!(
                path = AGENT_RUN_WEBSOCKET_PATH,
                "refusing Cursor Agent WebSocket upgrade with 426 so client falls back to HTTP"
            );
            return Self::upgrade_required().into();
        }

        if request.headers().contains_key(header::UPGRADE) {
            return request.into();
        }

        let locally_routed = should_route_locally(original.path(), *self.tab_mode.read());
        if is_cursor_host(host) && locally_routed {
            if let Ok(value) = original.to_string().parse() {
                request.headers_mut().insert(UPSTREAM_URL_HEADER, value);
            }
            let path = original
                .path_and_query()
                .map(|value| value.as_str())
                .unwrap_or("/");
            if let Ok(uri) = format!("http://{}{}", self.backend, path).parse::<Uri>() {
                *request.uri_mut() = uri;
            }
            return request.into();
        }

        self.forward_via_network_clients(request).await.into()
    }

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
                    if let Ok(data) = frame.into_data() {
                        if !data.is_empty() {
                            return Some((Ok(data), body));
                        }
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
    let connection_headers = headers
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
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

const AGENT_RUN_WEBSOCKET_PATH: &str = "/agent/v1/run";

fn is_agent_websocket_upgrade(uri: &Uri, headers: &HeaderMap) -> bool {
    uri.path() == AGENT_RUN_WEBSOCKET_PATH && is_websocket_upgrade(headers)
}

fn has_header_token(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case(expected))
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    has_header_token(headers, header::UPGRADE, "websocket")
        && has_header_token(headers, header::CONNECTION, "upgrade")
}

pub fn is_cursor_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(host.as_str(), "api2.cursor.sh" | "api3.cursor.sh") || host.ends_with(".cursor.sh")
}

fn is_local_path(path: &str) -> bool {
    matches!(
        path,
        "/agent.v1.AgentService/RunSSE"
            | "/aiserver.v1.InferenceService/RunInferenceSSE"
            | "/aiserver.v1.BidiService/BidiAppend"
            | "/aiserver.v1.AiService/AvailableDocs"
            | "/aiserver.v1.DashboardService/GetEffectiveUserPlugins"
            | "/aiserver.v1.DashboardService/GetUserPrivacyMode"
            | "/agent.v1.AgentService/UpdateConversationMetadata"
            | "/aiserver.v1.AiService/GetServerConfig"
            | "/aiserver.v1.ServerConfigService/GetServerConfig"
            | "/aiserver.v1.AiService/AvailableModels"
            | "/agent.v1.AgentService/GetUsableModels"
            | "/aiserver.v1.AiService/GetUsableModels"
            | "/agent.v1.AgentService/GetDefaultModelForCli"
            | "/aiserver.v1.AiService/GetDefaultModelForCli"
            | "/aiserver.v1.AiService/GetDefaultModel"
            | "/aiserver.v1.AiService/GetDefaultModelNudgeData"
            | "/aiserver.v1.AuthService/GetEmail"
            | "/aiserver.v1.AuthService/GetUserMeta"
            | "/aiserver.v1.DashboardService/GetMe"
            | "/aiserver.v1.DashboardService/GetTeams"
            | "/aiserver.v1.DashboardService/GetUserProfile"
            | "/aiserver.v1.DashboardService/GetCurrentPeriodUsage"
            | "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants"
            | "/aiserver.v1.AiService/WriteGitCommitMessage"
            | "/aiserver.v1.NetworkService/IsConnected"
            | "/aiserver.v1.AnalyticsService/BootstrapStatsig"
            | "/auth/full_stripe_profile"
            | "/auth/stripe_profile"
    )
}

fn should_route_locally(path: &str, tab_mode: TabMode) -> bool {
    is_local_path(path) || (is_tab_path(path) && tab_mode != TabMode::Direct)
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::{
        local_app::ca::CaManager,
        store::{ProxyMode, ProxySettingsInput},
    };

    async fn test_store(dir: &tempfile::TempDir) -> Store {
        Store::connect(&format!(
            "sqlite://{}",
            dir.path().join("proxy-test.db").display()
        ))
        .await
        .unwrap()
    }

    fn test_ca(dir: &tempfile::TempDir) -> LoadedCa {
        let manager = CaManager::in_directory(dir.path().join("ca"));
        manager.initialize_local().unwrap();
        manager.load().unwrap()
    }

    #[test]
    fn cursor_cli_transport_and_model_metadata_routes_stay_local() {
        for path in [
            "/aiserver.v1.AiService/GetServerConfig",
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            "/agent.v1.AgentService/GetDefaultModelForCli",
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            "/aiserver.v1.AiService/GetDefaultModel",
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            "/aiserver.v1.AiService/AvailableDocs",
            "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            "/agent.v1.AgentService/UpdateConversationMetadata",
            "/auth/full_stripe_profile",
            "/auth/stripe_profile",
        ] {
            assert!(is_local_path(path), "{path} must not reach Cursor upstream");
        }
        for dead in [
            "/aiserver.v1.AiService/KnowledgeBaseAdd",
            "/aiserver.v1.AiService/KnowledgeBaseList",
            "/aiserver.v1.AiService/KnowledgeBaseUpdate",
            "/aiserver.v1.AiService/KnowledgeBaseRemove",
        ] {
            assert!(
                !is_local_path(dead),
                "dead route {dead} must not be trapped locally"
            );
        }
    }

    #[test]
    fn agent_websocket_upgrade_detection_matches_only_agent_run_ws() {
        let mut ws_headers = HeaderMap::new();
        ws_headers.insert(header::UPGRADE, HeaderValue::from_static("WebSocket"));
        ws_headers.insert(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, Upgrade"),
        );

        let agent_uri: Uri = "https://api2.cursor.sh/agent/v1/run".parse().unwrap();
        assert!(is_agent_websocket_upgrade(&agent_uri, &ws_headers));

        // Multi-line Connection headers and comma-separated Upgrade tokens (RFC 9110 §5.3).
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

        let response = CursorRelay::upgrade_required();
        assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
        assert_eq!(response.headers().get(header::UPGRADE).unwrap(), "HTTP/1.1");
    }

    #[tokio::test]
    async fn non_cursor_connect_honors_configured_http_proxy_and_closes_on_stop() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir).await;

        // Mock upstream HTTP CONNECT proxy that replies with a greeting on the tunneled stream.
        let upstream_proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_proxy.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut socket, _) = upstream_proxy.accept().await.unwrap();
            let mut req = Vec::new();
            let mut byte = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                if socket.read(&mut byte).await.unwrap() == 0 {
                    return String::new();
                }
                req.push(byte[0]);
            }
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            socket.write_all(b"via-upstream-http").await.unwrap();
            let mut hold = [0u8; 64];
            let _ = socket.read(&mut hold).await;
            String::from_utf8_lossy(&req).into_owned()
        });

        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: format!("http://{upstream_addr}"),
                auth_enabled: true,
                username: "u".into(),
                password: Some("p".into()),
            })
            .await
            .unwrap();

        let clients = NetworkClients::new(store.clone());
        let mut runtime = ProxyRuntime::default();
        let (_url, port) = runtime
            .start(
                SocketAddr::from(([127, 0, 0, 1], 1)),
                test_ca(&dir),
                0,
                Arc::new(RwLock::new(TabMode::Direct)),
                store.clone(),
                clients.clone(),
            )
            .await
            .unwrap();

        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        client
            .write_all(b"CONNECT example.invalid:443 HTTP/1.1\r\nHost: example.invalid:443\r\n\r\n")
            .await
            .unwrap();
        let mut header = Vec::new();
        let mut byte = [0u8; 1];
        while !header.ends_with(b"\r\n\r\n") {
            assert_ne!(client.read(&mut byte).await.unwrap(), 0);
            header.push(byte[0]);
        }
        assert!(String::from_utf8_lossy(&header).starts_with("HTTP/1.1 200"));
        let mut greeting = [0u8; 17];
        client.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"via-upstream-http");

        // Stop while the CONNECT tunnel is still open: tunnel must close and port must be free.
        runtime.stop().await;
        let mut eof = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(2), client.read(&mut eof))
            .await
            .expect("tunnel should close promptly on proxy stop")
            .unwrap();
        assert_eq!(n, 0);

        let received = upstream_task.await.unwrap();
        assert!(received.starts_with("CONNECT example.invalid:443 HTTP/1.1\r\n"));
        assert!(received.contains("Proxy-Authorization: Basic "));

        // Re-binding the exact same port immediately must succeed without AddrInUse.
        let (_url2, port2) = runtime
            .start(
                SocketAddr::from(([127, 0, 0, 1], 1)),
                test_ca(&dir),
                port,
                Arc::new(RwLock::new(TabMode::Direct)),
                store.clone(),
                clients,
            )
            .await
            .unwrap();
        assert_eq!(port2, port);
        runtime.stop().await;
        store.close().await;
    }

    #[tokio::test]
    async fn non_cursor_connect_honors_configured_socks5h_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir).await;

        let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks_addr = socks.local_addr().unwrap();
        let socks_task = tokio::spawn(async move {
            let (mut socket, _) = socks.accept().await.unwrap();
            let mut greeting = [0u8; 3];
            socket.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [0x05, 0x01, 0x00]);
            socket.write_all(&[0x05, 0x00]).await.unwrap();

            let mut head = [0u8; 4];
            socket.read_exact(&mut head).await.unwrap();
            assert_eq!(&head[..3], &[0x05, 0x01, 0x00]);
            assert_eq!(head[3], 0x03);
            let mut len = [0u8; 1];
            socket.read_exact(&mut len).await.unwrap();
            let mut domain = vec![0u8; usize::from(len[0])];
            socket.read_exact(&mut domain).await.unwrap();
            let mut port = [0u8; 2];
            socket.read_exact(&mut port).await.unwrap();
            assert_eq!(domain, b"example.invalid");
            assert_eq!(u16::from_be_bytes(port), 443);

            socket
                .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            socket.write_all(b"via-socks5").await.unwrap();
        });

        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: format!("socks5h://{socks_addr}"),
                ..Default::default()
            })
            .await
            .unwrap();

        let clients = NetworkClients::new(store.clone());
        let mut runtime = ProxyRuntime::default();
        let (_url, port) = runtime
            .start(
                SocketAddr::from(([127, 0, 0, 1], 1)),
                test_ca(&dir),
                0,
                Arc::new(RwLock::new(TabMode::Direct)),
                store.clone(),
                clients,
            )
            .await
            .unwrap();

        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        client
            .write_all(b"CONNECT example.invalid:443 HTTP/1.1\r\nHost: example.invalid:443\r\n\r\n")
            .await
            .unwrap();
        let mut header = Vec::new();
        let mut byte = [0u8; 1];
        while !header.ends_with(b"\r\n\r\n") {
            assert_ne!(client.read(&mut byte).await.unwrap(), 0);
            header.push(byte[0]);
        }
        assert!(String::from_utf8_lossy(&header).starts_with("HTTP/1.1 200"));
        let mut greeting = [0u8; 10];
        client.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"via-socks5");

        socks_task.await.unwrap();
        runtime.stop().await;
        store.close().await;
    }

    #[tokio::test]
    async fn loopback_connect_bypasses_custom_proxy_and_connects_directly() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir).await;
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        let target_task = tokio::spawn(async move {
            let (mut socket, _) = target.accept().await.unwrap();
            socket.write_all(b"direct-ok").await.unwrap();
        });

        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:1".into(),
                ..Default::default()
            })
            .await
            .unwrap();

        let clients = NetworkClients::new(store.clone());
        let mut runtime = ProxyRuntime::default();
        let (_url, port) = runtime
            .start(
                SocketAddr::from(([127, 0, 0, 1], 1)),
                test_ca(&dir),
                0,
                Arc::new(RwLock::new(TabMode::Direct)),
                store.clone(),
                clients,
            )
            .await
            .unwrap();

        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let req = format!(
            "CONNECT 127.0.0.1:{target_port} HTTP/1.1\r\nHost: 127.0.0.1:{target_port}\r\n\r\n"
        );
        client.write_all(req.as_bytes()).await.unwrap();
        let mut header = Vec::new();
        let mut byte = [0u8; 1];
        while !header.ends_with(b"\r\n\r\n") {
            assert_ne!(client.read(&mut byte).await.unwrap(), 0);
            header.push(byte[0]);
        }
        assert!(String::from_utf8_lossy(&header).starts_with("HTTP/1.1 200"));
        let mut data = [0u8; 9];
        client.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"direct-ok");

        target_task.await.unwrap();
        runtime.stop().await;
        store.close().await;
    }

    #[tokio::test]
    async fn direct_relative_http_request_returns_bad_request() {
        let dir = tempfile::tempdir().unwrap();
        let store = test_store(&dir).await;
        let clients = NetworkClients::new(store.clone());
        let mut runtime = ProxyRuntime::default();
        let (_url, port) = runtime
            .start(
                SocketAddr::from(([127, 0, 0, 1], 1)),
                test_ca(&dir),
                0,
                Arc::new(RwLock::new(TabMode::Direct)),
                store.clone(),
                clients,
            )
            .await
            .unwrap();

        let mut client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let req = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        client.write_all(req.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response);
        assert!(
            text.starts_with("HTTP/1.1 400"),
            "expected 400 Bad Request, got {text:?}"
        );

        runtime.stop().await;
        store.close().await;
    }
}
