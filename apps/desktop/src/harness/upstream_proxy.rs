//! Upstream proxy discovery, dynamic refresh, and outbound forwarding.
//!
//! Used for BOTH:
//! - Non-Cursor pass-through `CONNECT` tunnels (raw TCP / HTTP CONNECT / SOCKS5).
//! - Unmatched `*.cursor.sh` HTTPS requests and non-Cursor plain HTTP requests
//!   forwarded via a cached `reqwest::Client` that dynamically refreshes when
//!   macOS (`system-configuration`) or Windows (`WinINET`) system proxy settings
//!   change at runtime.

use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, Ipv4Addr},
    time::{Duration, Instant},
};

use base64::Engine as _;
use hudsucker::{
    Body,
    hyper::{Response, StatusCode},
};
use parking_lot::RwLock;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
};

/// Upper bound for establishing an upstream TCP connection and completing any
/// HTTP `CONNECT` or SOCKS5 handshake.
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Cap on upstream HTTP `CONNECT` response headers to avoid unbounded reads.
const MAX_CONNECT_RESPONSE_BYTES: usize = 16 * 1024;
/// Detect half-open proxy connections after sleep/wake before the next RPC.
const OUTBOUND_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// Drop stale pooled connections before typical upstream/proxy idle timeouts.
const OUTBOUND_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// How often live sessions re-check OS system proxy settings so toggling a
/// system proxy (Clash, Surge, VPN) takes effect without restarting the app.
const UPSTREAM_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Whether an outbound request is an HTTPS `CONNECT` tunnel / HTTPS request or
/// plain HTTP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrafficKind {
    HttpsConnect,
    PlainHttp,
}

/// Supported upstream proxy wire protocols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UpstreamScheme {
    Http,
    Socks5,
}

/// Optional username/password credentials on an upstream proxy URL.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ProxyCredentials {
    pub(super) username: String,
    pub(super) password: String,
}

impl std::fmt::Debug for ProxyCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProxyCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// One parsed upstream proxy endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UpstreamProxy {
    pub(super) scheme: UpstreamScheme,
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) auth: Option<ProxyCredentials>,
}

impl UpstreamProxy {
    fn basic_auth_header(&self) -> Option<String> {
        let auth = self.auth.as_ref()?;
        let raw = format!("{}:{}", auth.username, auth.password);
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
        Some(format!("Basic {encoded}"))
    }

    fn to_reqwest_url(&self) -> Option<url::Url> {
        let scheme = match self.scheme {
            UpstreamScheme::Http => "http",
            UpstreamScheme::Socks5 => "socks5h",
        };
        let host = format_authority_host(&self.host);
        let mut url = url::Url::parse(&format!("{scheme}://{host}:{}", self.port)).ok()?;
        if let Some(auth) = &self.auth {
            url.set_username(&auth.username).ok()?;
            url.set_password(Some(&auth.password)).ok()?;
        }
        Some(url)
    }
}

/// Resolved upstream proxy settings for outbound traffic.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct UpstreamProxyConfig {
    pub(super) http: Option<UpstreamProxy>,
    pub(super) https: Option<UpstreamProxy>,
    pub(super) all: Option<UpstreamProxy>,
    pub(super) no_proxy: Vec<String>,
    pub(super) exclude_simple_hostnames: bool,
}

/// Selected upstream path for one target host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum UpstreamRoute {
    Direct,
    Proxy(UpstreamProxy),
}

/// Established TCP stream to the target (direct or through an upstream proxy),
/// plus any bytes already read past an HTTP `CONNECT` response header block.
pub(super) struct DialedTunnel {
    pub(super) stream: TcpStream,
    pub(super) initial_read: Vec<u8>,
}

/// Failure dialing or handshaking with the upstream target or upstream proxy.
#[derive(Debug)]
pub(super) enum UpstreamError {
    Timeout,
    Failed(String),
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => formatter.write_str("upstream proxy or target connection timed out"),
            Self::Failed(reason) => formatter.write_str(reason),
        }
    }
}

impl UpstreamError {
    pub(super) fn into_response(self) -> Response<Body> {
        let (status, message) = match self {
            Self::Timeout => (
                StatusCode::GATEWAY_TIMEOUT,
                "upstream proxy or target connection timed out".to_owned(),
            ),
            Self::Failed(reason) => (StatusCode::BAD_GATEWAY, reason),
        };
        Response::builder()
            .status(status)
            .body(Body::from(message))
            .expect("static upstream error response is valid")
    }
}

/// Owns the live upstream proxy snapshot and its matching `reqwest::Client`,
/// refreshing from OS settings automatically when stale.
pub(super) struct UpstreamNetwork {
    inner: RwLock<UpstreamNetworkState>,
    refresh_lock: tokio::sync::Mutex<()>,
    #[cfg(test)]
    extra_root_cert_der: RwLock<Option<Vec<u8>>>,
}

#[derive(Default)]
struct UpstreamNetworkState {
    config: UpstreamProxyConfig,
    client: Option<reqwest::Client>,
    live_self_port: Option<u16>,
    live_detect: bool,
    checked_at: Option<Instant>,
}

impl Default for UpstreamNetwork {
    fn default() -> Self {
        Self {
            inner: RwLock::new(UpstreamNetworkState::default()),
            refresh_lock: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            extra_root_cert_der: RwLock::new(None),
        }
    }
}

impl std::fmt::Debug for UpstreamNetwork {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.inner.read();
        formatter
            .debug_struct("UpstreamNetwork")
            .field("config", &state.config)
            .field("live_detect", &state.live_detect)
            .field("live_self_port", &state.live_self_port)
            .finish_non_exhaustive()
    }
}

impl UpstreamNetwork {
    /// Enables dynamic OS/environment proxy detection for `self_port` and
    /// immediately refreshes the snapshot.
    pub(super) fn refresh_live_sync(&self, self_port: Option<u16>) {
        let detected = UpstreamProxyConfig::detect(self_port);
        let mut state = self.inner.write();
        state.live_detect = true;
        state.live_self_port = self_port;
        state.checked_at = Some(Instant::now());
        if state.config != detected {
            tracing::info!("upstream proxy configuration updated; rebuilding outbound HTTP client");
            state.config = detected;
            state.client = None;
        }
    }

    /// Replaces the upstream proxy configuration with an explicit static value
    /// (used in tests so host OS proxy settings cannot interfere).
    #[cfg(test)]
    pub(super) fn set_override(&self, config: UpstreamProxyConfig) {
        let mut state = self.inner.write();
        state.live_detect = false;
        state.live_self_port = None;
        state.checked_at = None;
        state.config = config;
        state.client = None;
    }

    #[cfg(test)]
    pub(super) fn set_extra_root_cert_der(&self, der: Vec<u8>) {
        *self.extra_root_cert_der.write() = Some(der);
        self.inner.write().client = None;
    }

    /// Refreshes live OS proxy settings if stale, then resolves the route for
    /// `host:port`.
    pub(super) async fn route_for(
        &self,
        host: &str,
        port: u16,
        kind: TrafficKind,
    ) -> UpstreamRoute {
        self.refresh_if_stale().await;
        self.inner.read().config.route_for(host, port, kind)
    }

    /// Refreshes live OS proxy settings if stale, then returns a `reqwest::Client`
    /// configured with the active upstream proxy (rebuilt automatically whenever
    /// OS proxy configuration changes).
    pub(super) async fn http_client(&self) -> Result<reqwest::Client, UpstreamError> {
        self.refresh_if_stale().await;
        if let Some(client) = self.inner.read().client.clone() {
            return Ok(client);
        }
        let config = self.inner.read().config.clone();
        #[cfg(test)]
        let extra_cert = self.extra_root_cert_der.read().clone();
        let built = build_http_client(
            &config,
            #[cfg(test)]
            extra_cert.as_deref(),
        )?;
        let mut state = self.inner.write();
        if state.config == config {
            state.client = Some(built.clone());
        }
        Ok(built)
    }

    async fn refresh_if_stale(&self) {
        {
            let state = self.inner.read();
            if !state.live_detect
                || state
                    .checked_at
                    .is_some_and(|checked| checked.elapsed() < UPSTREAM_REFRESH_INTERVAL)
            {
                return;
            }
        }
        let _refresh = self.refresh_lock.lock().await;
        let self_port = {
            let state = self.inner.read();
            if !state.live_detect
                || state
                    .checked_at
                    .is_some_and(|checked| checked.elapsed() < UPSTREAM_REFRESH_INTERVAL)
            {
                return;
            }
            state.live_self_port
        };
        let detected =
            match tokio::task::spawn_blocking(move || UpstreamProxyConfig::detect(self_port)).await
            {
                Ok(config) => config,
                Err(error) => {
                    tracing::warn!(%error, "upstream proxy refresh task failed");
                    return;
                }
            };
        let mut state = self.inner.write();
        if !state.live_detect {
            return;
        }
        state.checked_at = Some(Instant::now());
        if state.config != detected {
            tracing::info!("upstream proxy configuration changed; rebuilding outbound HTTP client");
            state.config = detected;
            state.client = None;
        }
    }
}

fn build_http_client(
    config: &UpstreamProxyConfig,
    #[cfg(test)] extra_root_cert_der: Option<&[u8]>,
) -> Result<reqwest::Client, UpstreamError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
        .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT);
    if config.has_any_proxy() {
        let routing_config = config.clone();
        builder = builder.proxy(reqwest::Proxy::custom(move |url| {
            let host = url.host_str()?;
            let kind = if url.scheme().eq_ignore_ascii_case("https") {
                TrafficKind::HttpsConnect
            } else {
                TrafficKind::PlainHttp
            };
            let default_port = match kind {
                TrafficKind::HttpsConnect => 443,
                TrafficKind::PlainHttp => 80,
            };
            let port = url.port().unwrap_or(default_port);
            match routing_config.route_for(host, port, kind) {
                UpstreamRoute::Direct => None,
                UpstreamRoute::Proxy(proxy) => proxy.to_reqwest_url(),
            }
        }));
    }
    #[cfg(test)]
    if let Some(der) = extra_root_cert_der {
        let cert = reqwest::Certificate::from_der(der).map_err(|error| {
            UpstreamError::Failed(format!("invalid test root certificate: {error}"))
        })?;
        builder = builder.add_root_certificate(cert);
    }
    builder
        .build()
        .map_err(|error| UpstreamError::Failed(format!("build upstream HTTP client: {error}")))
}

impl UpstreamProxyConfig {
    /// Detects the user's real upstream proxy from the current process
    /// environment, falling back to OS system proxy settings while excluding
    /// `self_port` on loopback so the proxy can never loop back to itself.
    #[must_use]
    pub(super) fn detect(self_port: Option<u16>) -> Self {
        let current: BTreeMap<String, String> = std::env::vars().collect();
        let env_cfg = Self::from_env_map(&current, self_port);
        let os_cfg = detect_os_system_proxy(self_port);
        env_cfg.merge_fallback(os_cfg)
    }

    /// Parses upstream proxy settings from an environment map, ignoring any
    /// endpoint pointing at our own loopback `self_port`.
    #[must_use]
    pub(super) fn from_env_map(env: &BTreeMap<String, String>, self_port: Option<u16>) -> Self {
        let read_proxy = |upper: &str, lower: &str| {
            env.get(upper)
                .or_else(|| env.get(lower))
                .and_then(|raw| parse_upstream_proxy(raw, UpstreamScheme::Http, self_port))
        };
        let mut no_proxy = Vec::new();
        for key in ["NO_PROXY", "no_proxy"] {
            if let Some(raw) = env.get(key) {
                extend_no_proxy_entries(&mut no_proxy, raw.split([',', ';']));
            }
        }
        Self {
            http: read_proxy("HTTP_PROXY", "http_proxy"),
            https: read_proxy("HTTPS_PROXY", "https_proxy"),
            all: read_proxy("ALL_PROXY", "all_proxy"),
            no_proxy,
            exclude_simple_hostnames: false,
        }
    }

    /// Fills any missing proxy slots from `fallback` and merges bypass entries.
    #[must_use]
    pub(super) fn merge_fallback(mut self, fallback: Self) -> Self {
        if self.http.is_none() {
            self.http = fallback.http;
        }
        if self.https.is_none() {
            self.https = fallback.https;
        }
        if self.all.is_none() {
            self.all = fallback.all;
        }
        self.exclude_simple_hostnames |= fallback.exclude_simple_hostnames;
        extend_no_proxy_entries(
            &mut self.no_proxy,
            fallback.no_proxy.iter().map(String::as_str),
        );
        self
    }

    #[must_use]
    pub(super) fn has_any_proxy(&self) -> bool {
        self.http.is_some() || self.https.is_some() || self.all.is_some()
    }

    /// Chooses whether `host:port` should go direct or through an upstream proxy.
    #[must_use]
    pub(super) fn route_for(&self, host: &str, port: u16, kind: TrafficKind) -> UpstreamRoute {
        if is_loopback_host(host)
            || (self.exclude_simple_hostnames && !host.contains('.') && !host.contains(':'))
            || host_matches_no_proxy(host, port, &self.no_proxy)
        {
            return UpstreamRoute::Direct;
        }
        let selected = match kind {
            TrafficKind::HttpsConnect => self.https.as_ref().or(self.all.as_ref()),
            TrafficKind::PlainHttp => self.http.as_ref().or(self.all.as_ref()),
        };
        selected
            .cloned()
            .map_or(UpstreamRoute::Direct, UpstreamRoute::Proxy)
    }
}

/// Dials a target TCP stream either directly or through an upstream HTTP/SOCKS5
/// proxy, bounded by [`UPSTREAM_CONNECT_TIMEOUT`].
pub(super) async fn dial_upstream_tunnel(
    route: &UpstreamRoute,
    target_host: &str,
    target_port: u16,
) -> Result<DialedTunnel, UpstreamError> {
    tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, async {
        match route {
            UpstreamRoute::Direct => {
                let bare_host = target_host.trim_start_matches('[').trim_end_matches(']');
                let stream =
                    TcpStream::connect((bare_host, target_port))
                        .await
                        .map_err(|error| {
                            UpstreamError::Failed(format!(
                                "could not connect to {target_host}:{target_port}: {error}"
                            ))
                        })?;
                let _ = stream.set_nodelay(true);
                Ok(DialedTunnel {
                    stream,
                    initial_read: Vec::new(),
                })
            }
            UpstreamRoute::Proxy(proxy) => match proxy.scheme {
                UpstreamScheme::Http => {
                    dial_http_connect_proxy(proxy, target_host, target_port).await
                }
                UpstreamScheme::Socks5 => {
                    let stream = dial_socks5_proxy(proxy, target_host, target_port).await?;
                    Ok(DialedTunnel {
                        stream,
                        initial_read: Vec::new(),
                    })
                }
            },
        }
    })
    .await
    .map_err(|_| UpstreamError::Timeout)?
}

async fn dial_http_connect_proxy(
    proxy: &UpstreamProxy,
    target_host: &str,
    target_port: u16,
) -> Result<DialedTunnel, UpstreamError> {
    let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|error| {
            UpstreamError::Failed(format!(
                "could not connect to upstream HTTP proxy {}:{}: {error}",
                proxy.host, proxy.port
            ))
        })?;
    let _ = stream.set_nodelay(true);

    let authority = format!("{}:{target_port}", format_authority_host(target_host));
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = proxy.basic_auth_header() {
        req.push_str("Proxy-Authorization: ");
        req.push_str(&auth);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");

    stream.write_all(req.as_bytes()).await.map_err(|error| {
        UpstreamError::Failed(format!("failed writing CONNECT to upstream proxy: {error}"))
    })?;

    let mut response = Vec::with_capacity(256);
    let mut chunk = [0u8; 512];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.map_err(|error| {
            UpstreamError::Failed(format!(
                "failed reading CONNECT response from upstream proxy: {error}"
            ))
        })?;
        if read == 0 {
            return Err(UpstreamError::Failed(
                "upstream proxy closed connection during CONNECT handshake".into(),
            ));
        }
        response.extend_from_slice(&chunk[..read]);
        if let Some(pos) = find_header_end(&response) {
            break pos;
        }
        if response.len() > MAX_CONNECT_RESPONSE_BYTES {
            return Err(UpstreamError::Failed(
                "upstream proxy CONNECT response headers exceeded limit".into(),
            ));
        }
    };

    let head = String::from_utf8_lossy(&response[..header_end]);
    let status_line = head.lines().next().unwrap_or_default();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(UpstreamError::Failed(format!(
            "upstream proxy refused CONNECT to {authority}: {status_line}"
        )));
    }

    let initial_read = response.split_off(header_end);
    Ok(DialedTunnel {
        stream,
        initial_read,
    })
}

async fn dial_socks5_proxy(
    proxy: &UpstreamProxy,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, UpstreamError> {
    let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|error| {
            UpstreamError::Failed(format!(
                "could not connect to upstream SOCKS5 proxy {}:{}: {error}",
                proxy.host, proxy.port
            ))
        })?;
    let _ = stream.set_nodelay(true);
    negotiate_socks5_auth(&mut stream, proxy.auth.as_ref()).await?;

    // CONNECT request (RFC 1928).
    let mut connect_req = Vec::with_capacity(target_host.len() + 10);
    connect_req.extend_from_slice(&[0x05, 0x01, 0x00]);
    let bare_host = target_host.trim_start_matches('[').trim_end_matches(']');
    match bare_host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            connect_req.push(0x01);
            connect_req.extend_from_slice(&v4.octets());
        }
        Ok(IpAddr::V6(v6)) => {
            connect_req.push(0x04);
            connect_req.extend_from_slice(&v6.octets());
        }
        Err(_) => {
            let bytes = bare_host.as_bytes();
            let len = u8::try_from(bytes.len()).map_err(|_| {
                UpstreamError::Failed("target hostname exceeds SOCKS5 length limit".into())
            })?;
            connect_req.push(0x03);
            connect_req.push(len);
            connect_req.extend_from_slice(bytes);
        }
    }
    connect_req.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&connect_req)
        .await
        .map_err(|error| UpstreamError::Failed(format!("SOCKS5 CONNECT write failed: {error}")))?;

    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|error| UpstreamError::Failed(format!("SOCKS5 CONNECT reply failed: {error}")))?;
    if head[0] != 0x05 || head[1] != 0x00 {
        return Err(UpstreamError::Failed(format!(
            "upstream SOCKS5 proxy refused CONNECT (reply=0x{:02x})",
            head[1]
        )));
    }
    let addr_len: usize = match head[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await.map_err(|error| {
                UpstreamError::Failed(format!("SOCKS5 reply domain length failed: {error}"))
            })?;
            usize::from(len[0])
        }
        atyp => {
            return Err(UpstreamError::Failed(format!(
                "upstream SOCKS5 proxy returned unknown address type 0x{atyp:02x}"
            )));
        }
    };
    let mut discard = vec![0u8; addr_len + 2];
    stream.read_exact(&mut discard).await.map_err(|error| {
        UpstreamError::Failed(format!("SOCKS5 reply bind address read failed: {error}"))
    })?;

    Ok(stream)
}

async fn negotiate_socks5_auth(
    stream: &mut TcpStream,
    auth: Option<&ProxyCredentials>,
) -> Result<(), UpstreamError> {
    let greeting: &[u8] = if auth.is_some() {
        &[0x05, 0x02, 0x00, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    stream
        .write_all(greeting)
        .await
        .map_err(|error| UpstreamError::Failed(format!("SOCKS5 greeting write failed: {error}")))?;

    let mut method_reply = [0u8; 2];
    stream
        .read_exact(&mut method_reply)
        .await
        .map_err(|error| UpstreamError::Failed(format!("SOCKS5 greeting reply failed: {error}")))?;
    if method_reply[0] != 0x05 {
        return Err(UpstreamError::Failed(
            "upstream SOCKS5 proxy returned an unsupported protocol version".into(),
        ));
    }
    match method_reply[1] {
        0x00 => Ok(()),
        0x02 => {
            let creds = auth.ok_or_else(|| {
                UpstreamError::Failed("upstream SOCKS5 proxy required authentication".into())
            })?;
            write_socks5_userpass_auth(stream, creds).await
        }
        method => Err(UpstreamError::Failed(format!(
            "upstream SOCKS5 proxy rejected auth methods (0x{method:02x})"
        ))),
    }
}

async fn write_socks5_userpass_auth(
    stream: &mut TcpStream,
    auth: &ProxyCredentials,
) -> Result<(), UpstreamError> {
    let user = auth.username.as_bytes();
    let pass = auth.password.as_bytes();
    let user_len = u8::try_from(user.len())
        .map_err(|_| UpstreamError::Failed("SOCKS5 proxy username exceeds 255 bytes".into()))?;
    let pass_len = u8::try_from(pass.len())
        .map_err(|_| UpstreamError::Failed("SOCKS5 proxy password exceeds 255 bytes".into()))?;
    let mut packet = Vec::with_capacity(3 + user.len() + pass.len());
    packet.push(0x01);
    packet.push(user_len);
    packet.extend_from_slice(user);
    packet.push(pass_len);
    packet.extend_from_slice(pass);
    stream
        .write_all(&packet)
        .await
        .map_err(|error| UpstreamError::Failed(format!("SOCKS5 auth write failed: {error}")))?;

    let mut reply = [0u8; 2];
    stream
        .read_exact(&mut reply)
        .await
        .map_err(|error| UpstreamError::Failed(format!("SOCKS5 auth reply failed: {error}")))?;
    if reply[1] != 0x00 {
        return Err(UpstreamError::Failed(
            "upstream SOCKS5 proxy rejected username/password".into(),
        ));
    }
    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|idx| idx + 4)
}

fn format_authority_host(host: &str) -> String {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.contains(':') {
        format!("[{bare}]")
    } else {
        bare.to_owned()
    }
}

/// Whether `host:port` points back to this local proxy's own loopback port.
#[must_use]
pub(super) fn points_to_self(host: &str, port: u16, self_port: Option<u16>) -> bool {
    self_port.is_some_and(|own| own != 0 && own == port && is_loopback_host(host))
}

/// Parses one proxy URL (or bare `host:port`) and rejects loopback URLs pointing
/// to `self_port` so the local proxy can never forward to itself.
pub(super) fn parse_upstream_proxy(
    raw: &str,
    default_scheme: UpstreamScheme,
    self_port: Option<u16>,
) -> Option<UpstreamProxy> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        let prefix = match default_scheme {
            UpstreamScheme::Http => "http",
            UpstreamScheme::Socks5 => "socks5",
        };
        format!("{prefix}://{trimmed}")
    };
    let parsed = url::Url::parse(&candidate).ok()?;
    let scheme = match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" => UpstreamScheme::Http,
        "socks5" | "socks5h" | "socks" => UpstreamScheme::Socks5,
        other => {
            tracing::debug!(scheme = other, "ignoring unsupported upstream proxy scheme");
            return None;
        }
    };
    let host = parsed
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let default_port = match scheme {
        UpstreamScheme::Http => 80,
        UpstreamScheme::Socks5 => 1080,
    };
    let port = parsed.port().unwrap_or(default_port);
    if points_to_self(&host, port, self_port) {
        return None;
    }
    let auth = if !parsed.username().is_empty() || parsed.password().is_some() {
        Some(ProxyCredentials {
            username: percent_decode(parsed.username()),
            password: percent_decode(parsed.password().unwrap_or_default()),
        })
    } else {
        None
    };
    Some(UpstreamProxy {
        scheme,
        host,
        port,
        auth,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn extend_no_proxy_entries<'a>(target: &mut Vec<String>, items: impl IntoIterator<Item = &'a str>) {
    let mut seen: HashSet<String> = target
        .iter()
        .map(|item| item.to_ascii_lowercase())
        .collect();
    for raw in items {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if seen.insert(entry.to_ascii_lowercase()) {
            target.push(entry.to_owned());
        }
    }
}

/// Whether `host` refers to the local machine (always bypassed to direct).
pub(super) fn is_loopback_host(host: &str) -> bool {
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0" | "::"
    ) || normalized.ends_with(".localhost")
    {
        return true;
    }
    match normalized.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_unspecified(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
        Err(_) => false,
    }
}

/// Evaluates standard `NO_PROXY` rules against `host:port`.
pub(super) fn host_matches_no_proxy(host: &str, port: u16, rules: &[String]) -> bool {
    let host_norm = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host_norm.is_empty() {
        return false;
    }
    let host_ip = host_norm.parse::<IpAddr>().ok();

    for rule in rules {
        let trimmed = rule.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "*" {
            return true;
        }
        if let Some(ip) = host_ip
            && cidr_matches(trimmed, ip)
        {
            return true;
        }
        let (rule_host, rule_port) = split_rule_host_port(trimmed);
        if let Some(expected_port) = rule_port
            && expected_port != port
        {
            continue;
        }
        let normalized_rule = rule_host
            .trim_start_matches('*')
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if normalized_rule.is_empty() {
            continue;
        }
        if host_norm == normalized_rule
            || host_norm
                .strip_suffix(&normalized_rule)
                .is_some_and(|prefix| prefix.ends_with('.'))
        {
            return true;
        }
    }
    false
}

fn split_rule_host_port(rule: &str) -> (&str, Option<u16>) {
    if rule.starts_with('[')
        && let Some((bracketed, rest)) = rule.split_once(']')
    {
        let port = rest.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        return (&bracketed[1..], port);
    }
    if rule.matches(':').count() == 1
        && let Some((host, port_str)) = rule.rsplit_once(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        return (host, Some(port));
    }
    (rule, None)
}

fn cidr_matches(rule: &str, ip: IpAddr) -> bool {
    let Some((net_str, prefix_str)) = rule.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix_str.parse::<u32>() else {
        return false;
    };
    // Support standard IPv4/IPv6 CIDR and shorthand macOS forms like `169.254/16`.
    let parsed_net = net_str.parse::<IpAddr>().ok().or_else(|| {
        let parts: Vec<&str> = net_str.split('.').collect();
        if (1..=3).contains(&parts.len()) {
            let mut octets = [0u8; 4];
            for (idx, part) in parts.iter().enumerate() {
                octets[idx] = part.parse::<u8>().ok()?;
            }
            Some(IpAddr::V4(Ipv4Addr::from(octets)))
        } else {
            None
        }
    });
    match (parsed_net, ip) {
        (Some(IpAddr::V4(net)), IpAddr::V4(target)) if prefix <= 32 => {
            ipv4_cidr_matches(net, target, prefix)
        }
        (Some(IpAddr::V6(net)), IpAddr::V6(target)) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0u128
            } else {
                !0u128 << (128 - prefix)
            };
            (u128::from(net) & mask) == (u128::from(target) & mask)
        }
        _ => false,
    }
}

const fn ipv4_cidr_matches(net: Ipv4Addr, target: Ipv4Addr, prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0u32
    } else {
        !0u32 << (32 - prefix)
    };
    (u32::from_be_bytes(net.octets()) & mask) == (u32::from_be_bytes(target.octets()) & mask)
}

fn detect_os_system_proxy(self_port: Option<u16>) -> UpstreamProxyConfig {
    #[cfg(target_os = "macos")]
    {
        macos::read_system_proxy(self_port).unwrap_or_default()
    }
    #[cfg(target_os = "windows")]
    {
        super::windows::read_windows_system_proxy()
            .map(|raw| {
                parse_windows_internet_proxy(
                    raw.server.as_deref(),
                    raw.override_list.as_deref(),
                    self_port,
                )
            })
            .unwrap_or_default()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = self_port;
        UpstreamProxyConfig::default()
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use system_configuration::{
        core_foundation::{
            array::CFArray,
            base::{CFType, TCFType},
            dictionary::CFDictionary,
            number::CFNumber,
            string::{CFString, CFStringRef},
        },
        dynamic_store::SCDynamicStoreBuilder,
        sys::schema_definitions::{
            kSCPropNetProxiesExceptionsList, kSCPropNetProxiesExcludeSimpleHostnames,
            kSCPropNetProxiesHTTPEnable, kSCPropNetProxiesHTTPPort, kSCPropNetProxiesHTTPProxy,
            kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesHTTPSPort, kSCPropNetProxiesHTTPSProxy,
            kSCPropNetProxiesSOCKSEnable, kSCPropNetProxiesSOCKSPort, kSCPropNetProxiesSOCKSProxy,
        },
    };

    use super::{
        UpstreamProxy, UpstreamProxyConfig, UpstreamScheme, extend_no_proxy_entries,
        format_authority_host, normalize_macos_exception, parse_upstream_proxy,
    };

    pub(super) fn read_system_proxy(self_port: Option<u16>) -> Option<UpstreamProxyConfig> {
        let store = SCDynamicStoreBuilder::new("cursor-byok-proxy").build()?;
        let proxies = store.get_proxies()?;

        // SAFETY: `kSCPropNetProxies*` are immutable SystemConfiguration framework
        // string constants exported by macOS.
        let exclude_key = unsafe { kSCPropNetProxiesExcludeSimpleHostnames };
        let exclude_simple_hostnames = proxies
            .find(exclude_key)
            .and_then(|value| value.downcast::<CFNumber>())
            .and_then(|num| num.to_i32())
            == Some(1);

        // SAFETY: immutable SystemConfiguration framework string constant.
        let exceptions_key = unsafe { kSCPropNetProxiesExceptionsList };
        let mut exceptions = Vec::new();
        if let Some(list) = proxies
            .find(exceptions_key)
            .and_then(|value| value.downcast::<CFArray>())
        {
            for item in list.iter() {
                // SAFETY: Each pointer in `ExceptionsList` is a valid CoreFoundation
                // reference borrowed from `list` for the duration of this iteration.
                let cf = unsafe { CFType::wrap_under_get_rule(*item) };
                if let Some(text) = cf.downcast::<CFString>() {
                    let normalized = normalize_macos_exception(&text.to_string());
                    if !normalized.is_empty() {
                        exceptions.push(normalized);
                    }
                }
            }
        }

        let http = read_endpoint(
            &proxies,
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesHTTPEnable },
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesHTTPProxy },
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesHTTPPort },
            UpstreamScheme::Http,
            self_port,
        );

        let https = read_endpoint(
            &proxies,
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesHTTPSEnable },
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesHTTPSProxy },
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesHTTPSPort },
            UpstreamScheme::Http,
            self_port,
        );

        let all = read_endpoint(
            &proxies,
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesSOCKSEnable },
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesSOCKSProxy },
            // SAFETY: immutable SystemConfiguration framework string constant.
            unsafe { kSCPropNetProxiesSOCKSPort },
            UpstreamScheme::Socks5,
            self_port,
        );

        let mut no_proxy = Vec::new();
        extend_no_proxy_entries(&mut no_proxy, exceptions.iter().map(String::as_str));

        Some(UpstreamProxyConfig {
            http,
            https,
            all,
            no_proxy,
            exclude_simple_hostnames,
        })
    }

    fn read_endpoint(
        proxies: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        host_key: CFStringRef,
        port_key: CFStringRef,
        scheme: UpstreamScheme,
        self_port: Option<u16>,
    ) -> Option<UpstreamProxy> {
        let enabled = proxies
            .find(enable_key)
            .and_then(|flag| flag.downcast::<CFNumber>())
            .and_then(|flag| flag.to_i32())
            .unwrap_or(0);
        if enabled != 1 {
            return None;
        }
        let host = proxies
            .find(host_key)
            .and_then(|host| host.downcast::<CFString>())
            .map(|host| host.to_string())
            .filter(|host| !host.is_empty())?;
        let port = proxies
            .find(port_key)
            .and_then(|port| port.downcast::<CFNumber>())
            .and_then(|port| port.to_i32())
            .and_then(|port| u16::try_from(port).ok())
            .filter(|&port| port != 0)?;
        let scheme_str = match scheme {
            UpstreamScheme::Http => "http",
            UpstreamScheme::Socks5 => "socks5",
        };
        parse_upstream_proxy(
            &format!("{scheme_str}://{}:{port}", format_authority_host(&host)),
            scheme,
            self_port,
        )
    }
}

#[cfg(any(test, target_os = "macos"))]
fn normalize_macos_exception(value: &str) -> String {
    if let Some(rest) = value.strip_prefix("*.") {
        format!(".{rest}")
    } else if let Some(rest) = value.strip_prefix('*')
        && !rest.is_empty()
        && !rest.starts_with('.')
    {
        format!(".{rest}")
    } else {
        value.to_owned()
    }
}

#[cfg(any(test, target_os = "windows"))]
fn parse_windows_internet_proxy(
    server: Option<&str>,
    override_list: Option<&str>,
    self_port: Option<u16>,
) -> UpstreamProxyConfig {
    let mut config = UpstreamProxyConfig::default();
    if let Some(raw_server) = server.map(str::trim).filter(|s| !s.is_empty()) {
        if raw_server.contains('=') {
            for part in raw_server.split(';') {
                let Some((proto, addr)) = part.trim().split_once('=') else {
                    continue;
                };
                match proto.trim().to_ascii_lowercase().as_str() {
                    "http" => {
                        config.http = parse_upstream_proxy(addr, UpstreamScheme::Http, self_port);
                    }
                    "https" => {
                        config.https = parse_upstream_proxy(addr, UpstreamScheme::Http, self_port);
                    }
                    "socks" => {
                        config.all = parse_upstream_proxy(addr, UpstreamScheme::Socks5, self_port);
                    }
                    _ => {}
                }
            }
        } else if let Some(proxy) =
            parse_upstream_proxy(raw_server, UpstreamScheme::Http, self_port)
        {
            config.http = Some(proxy.clone());
            config.https = Some(proxy);
        }
    }
    if let Some(overrides) = override_list {
        let mut entries = Vec::new();
        for item in overrides.split([';', ',']) {
            let trimmed = item.trim();
            if trimmed.eq_ignore_ascii_case("<local>") {
                entries.extend(["localhost", "127.0.0.1", "::1"]);
            } else if !trimmed.is_empty() {
                entries.push(trimmed);
            }
        }
        extend_no_proxy_entries(&mut config.no_proxy, entries);
    }
    config
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn parses_upstream_proxy_urls_and_rejects_self_loop() {
        let http = parse_upstream_proxy(
            "http://user:p%40ss@127.0.0.1:7890",
            UpstreamScheme::Http,
            Some(41000),
        )
        .unwrap();
        assert_eq!(http.scheme, UpstreamScheme::Http);
        assert_eq!(http.host, "127.0.0.1");
        assert_eq!(http.port, 7890);
        assert_eq!(
            http.auth,
            Some(ProxyCredentials {
                username: "user".to_owned(),
                password: "p@ss".to_owned(),
            })
        );
        assert_eq!(
            http.to_reqwest_url().unwrap().as_str(),
            "http://user:p%40ss@127.0.0.1:7890/"
        );

        let socks = parse_upstream_proxy(
            "socks5h://alice:s%23cret@127.0.0.1:7891",
            UpstreamScheme::Http,
            Some(41000),
        )
        .unwrap();
        assert_eq!(socks.scheme, UpstreamScheme::Socks5);
        assert_eq!(socks.port, 7891);
        assert_eq!(
            socks.to_reqwest_url().unwrap().as_str(),
            "socks5h://alice:s%23cret@127.0.0.1:7891"
        );

        for self_url in [
            "http://127.0.0.1:41000",
            "http://localhost:41000",
            "http://[::1]:41000",
            "http://[::ffff:127.0.0.1]:41000",
        ] {
            assert_eq!(
                parse_upstream_proxy(self_url, UpstreamScheme::Http, Some(41000)),
                None,
                "{self_url}"
            );
        }
    }

    #[test]
    fn routes_according_to_no_proxy_cidr_shorthand_simple_hostnames_and_loopback() {
        let mut cfg = UpstreamProxyConfig::from_env_map(
            &BTreeMap::from([
                ("HTTPS_PROXY".to_owned(), "http://127.0.0.1:7890".to_owned()),
                ("ALL_PROXY".to_owned(), "socks5://127.0.0.1:7891".to_owned()),
                (
                    "NO_PROXY".to_owned(),
                    "*.corp.internal, 10.0.0.0/8, 169.254/16, exact.local:8443".to_owned(),
                ),
            ]),
            Some(41000),
        );
        cfg.exclude_simple_hostnames = true;

        assert_eq!(
            cfg.route_for("127.0.0.1", 3000, TrafficKind::PlainHttp),
            UpstreamRoute::Direct
        );
        assert_eq!(
            cfg.route_for("::ffff:127.0.0.1", 3000, TrafficKind::PlainHttp),
            UpstreamRoute::Direct
        );
        assert_eq!(
            cfg.route_for("intranet", 443, TrafficKind::HttpsConnect),
            UpstreamRoute::Direct
        );
        assert_eq!(
            cfg.route_for("api.corp.internal", 443, TrafficKind::HttpsConnect),
            UpstreamRoute::Direct
        );
        assert_eq!(
            cfg.route_for("10.12.34.56", 443, TrafficKind::HttpsConnect),
            UpstreamRoute::Direct
        );
        assert_eq!(
            cfg.route_for("169.254.10.20", 443, TrafficKind::HttpsConnect),
            UpstreamRoute::Direct
        );
        assert_eq!(
            cfg.route_for("exact.local", 8443, TrafficKind::HttpsConnect),
            UpstreamRoute::Direct
        );
        assert!(matches!(
            cfg.route_for("exact.local", 443, TrafficKind::HttpsConnect),
            UpstreamRoute::Proxy(UpstreamProxy {
                scheme: UpstreamScheme::Http,
                port: 7890,
                ..
            })
        ));
        assert!(matches!(
            cfg.route_for("api.x.ai", 443, TrafficKind::HttpsConnect),
            UpstreamRoute::Proxy(UpstreamProxy {
                scheme: UpstreamScheme::Http,
                port: 7890,
                ..
            })
        ));
        assert!(matches!(
            cfg.route_for("registry.npmjs.org", 80, TrafficKind::PlainHttp),
            UpstreamRoute::Proxy(UpstreamProxy {
                scheme: UpstreamScheme::Socks5,
                port: 7891,
                ..
            })
        ));
    }

    #[test]
    fn normalizes_macos_exceptions_and_parses_windows_internet_settings() {
        assert_eq!(normalize_macos_exception("*zhihu.com"), ".zhihu.com");
        assert_eq!(normalize_macos_exception("*.local"), ".local");
        assert_eq!(
            normalize_macos_exception("192.168.0.0/16"),
            "192.168.0.0/16"
        );

        let win = parse_windows_internet_proxy(
            Some("http=127.0.0.1:7890;https=127.0.0.1:7890;socks=127.0.0.1:7891"),
            Some("*.corp.local;<local>"),
            Some(41000),
        );
        assert_eq!(win.http.as_ref().map(|p| p.port), Some(7890));
        assert_eq!(win.https.as_ref().map(|p| p.port), Some(7890));
        assert_eq!(
            win.all.as_ref().map(|p| (p.scheme, p.port)),
            Some((UpstreamScheme::Socks5, 7891))
        );
        assert!(win.no_proxy.contains(&"*.corp.local".to_owned()));
        assert!(win.no_proxy.contains(&"localhost".to_owned()));
    }

    #[tokio::test]
    async fn dials_http_connect_proxy_with_auth_and_preserves_trailing_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(
                req.starts_with("CONNECT api.x.ai:443 HTTP/1.1\r\n"),
                "{req}"
            );
            assert!(
                req.contains("Proxy-Authorization: Basic dXNlcjpzZWNyZXQ=\r\n"),
                "{req}"
            );
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nhello-tail")
                .await
                .unwrap();
        });

        let route = UpstreamRoute::Proxy(UpstreamProxy {
            scheme: UpstreamScheme::Http,
            host: "127.0.0.1".to_owned(),
            port,
            auth: Some(ProxyCredentials {
                username: "user".to_owned(),
                password: "secret".to_owned(),
            }),
        });
        let tunnel = dial_upstream_tunnel(&route, "api.x.ai", 443).await.unwrap();
        assert_eq!(tunnel.initial_read, b"hello-tail");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn dials_socks5_proxy_with_userpass_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greet = [0u8; 4];
            socket.read_exact(&mut greet).await.unwrap();
            assert_eq!(greet, [0x05, 0x02, 0x00, 0x02]);
            socket.write_all(&[0x05, 0x02]).await.unwrap();

            let mut auth_head = [0u8; 2];
            socket.read_exact(&mut auth_head).await.unwrap();
            assert_eq!(auth_head, [0x01, 0x04]);
            let mut rest = [0u8; 11];
            socket.read_exact(&mut rest).await.unwrap();
            assert_eq!(&rest[..4], b"user");
            assert_eq!(rest[4], 6);
            assert_eq!(&rest[5..], b"secret");
            socket.write_all(&[0x01, 0x00]).await.unwrap();

            let mut cmd = [0u8; 5];
            socket.read_exact(&mut cmd).await.unwrap();
            assert_eq!(&cmd[..4], &[0x05, 0x01, 0x00, 0x03]);
            let domain_len = usize::from(cmd[4]);
            let mut target = vec![0u8; domain_len + 2];
            socket.read_exact(&mut target).await.unwrap();
            assert_eq!(&target[..domain_len], b"api.x.ai");
            assert_eq!(
                u16::from_be_bytes([target[domain_len], target[domain_len + 1]]),
                443
            );
            socket
                .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0x10, 0x00])
                .await
                .unwrap();
            socket.write_all(b"pong").await.unwrap();
        });

        let route = UpstreamRoute::Proxy(UpstreamProxy {
            scheme: UpstreamScheme::Socks5,
            host: "127.0.0.1".to_owned(),
            port,
            auth: Some(ProxyCredentials {
                username: "user".to_owned(),
                password: "secret".to_owned(),
            }),
        });
        let mut tunnel = dial_upstream_tunnel(&route, "api.x.ai", 443).await.unwrap();
        let mut buf = [0u8; 4];
        tunnel.stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"pong");
        server.await.unwrap();
    }
}
