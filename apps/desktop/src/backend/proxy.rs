//! Forwards unmatched Cursor RPCs to the original HTTPS host.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, Request, Response, header},
};
use parking_lot::RwLock;

use crate::{Result, harness};

const CURSOR_UPSTREAM: &str = "https://api2.cursor.sh";
/// Bound for establishing a TCP/TLS connection to Cursor's upstream or a local proxy.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Per-request upper bound for buffered control-plane calls (`AvailableModels`,
/// `BootstrapStatsig`, `GetServerConfig`, Stripe profile, etc.). Streaming calls
/// (`forward_request`, `forward_bytes`) intentionally have NO total request timeout
/// so long-running `RunInferenceSSE` turns are never cut short.
const BUFFERED_UPSTREAM_TIMEOUT: Duration = Duration::from_secs(30);
/// Delay before the single connect-failure retry on `forward_buffered`.
const BUFFERED_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(200);
/// Detect half-open proxy connections after sleep/wake before the next RPC.
const UPSTREAM_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// How long the shared client keeps an idle connection to Cursor's API.
/// Kept under Envoy/ALB's typical 60s idle timeout so pooled sockets are
/// retired locally before the remote closes them.
const UPSTREAM_POOL_IDLE: Duration = Duration::from_secs(30);
/// How often the system-proxy client re-checks OS and environment proxy settings.
///
/// `reqwest` resolves OS system proxy settings once when a `Client` is built and
/// freezes them into its connector, so toggling Clash/VPN would otherwise break
/// outbound forwarding until the app restarted.
const PROXY_FINGERPRINT_CHECK_INTERVAL: Duration = Duration::from_secs(2);

type FingerprintFn = Arc<dyn Fn() -> u64 + Send + Sync>;

struct CachedClient {
    client: reqwest::Client,
    fingerprint: u64,
    checked_at: Instant,
}

#[derive(Clone)]
pub struct CursorProxy {
    mode: ProxyMode,
    cached: Arc<RwLock<CachedClient>>,
    fingerprint_fn: FingerprintFn,
    check_interval: Duration,
    upstream: String,
}

impl std::fmt::Debug for CursorProxy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CursorProxy")
            .field("mode", &self.mode)
            .field("upstream", &self.upstream)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProxyMode {
    System,
    #[cfg(test)]
    Direct,
}

/// Builds a streaming-safe client with connect/keepalive/idle timeouts and NO
/// global request timeout (buffered calls apply [`BUFFERED_UPSTREAM_TIMEOUT`]
/// per request).
fn build_upstream_client(mode: ProxyMode) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .tcp_keepalive(UPSTREAM_TCP_KEEPALIVE)
        .pool_idle_timeout(UPSTREAM_POOL_IDLE)
        .redirect(reqwest::redirect::Policy::none());
    let builder = match mode {
        ProxyMode::System => builder,
        #[cfg(test)]
        ProxyMode::Direct => builder.no_proxy(),
    };
    match builder.build() {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(%error, "cannot build the Cursor upstream client; using defaults");
            reqwest::Client::new()
        }
    }
}

fn system_proxy_fingerprint() -> u64 {
    let mut hasher = DefaultHasher::new();
    for key in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        key.hash(&mut hasher);
        std::env::var_os(key).hash(&mut hasher);
    }
    #[cfg(target_os = "macos")]
    macos::hash_system_proxy(&mut hasher);
    #[cfg(target_os = "windows")]
    windows::hash_system_proxy(&mut hasher);
    hasher.finish()
}

#[cfg(target_os = "macos")]
mod macos {
    use std::hash::Hasher;

    use system_configuration::core_foundation::base::CFType;
    use system_configuration::core_foundation::dictionary::CFDictionary;
    use system_configuration::core_foundation::number::CFNumber;
    use system_configuration::core_foundation::string::{CFString, CFStringRef};
    use system_configuration::dynamic_store::SCDynamicStoreBuilder;
    use system_configuration::sys::schema_definitions::{
        kSCPropNetProxiesHTTPEnable, kSCPropNetProxiesHTTPPort, kSCPropNetProxiesHTTPProxy,
        kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesHTTPSPort, kSCPropNetProxiesHTTPSProxy,
        kSCPropNetProxiesProxyAutoConfigEnable, kSCPropNetProxiesProxyAutoConfigURLString,
        kSCPropNetProxiesSOCKSEnable, kSCPropNetProxiesSOCKSPort, kSCPropNetProxiesSOCKSProxy,
    };

    pub(super) fn hash_system_proxy(hasher: &mut impl Hasher) {
        let Some(store) = SCDynamicStoreBuilder::new("cursor-byok").build() else {
            return;
        };
        let Some(proxies) = store.get_proxies() else {
            return;
        };
        {
            // SAFETY: immutable CoreFoundation string constants from SystemConfiguration.
            let enable = unsafe { kSCPropNetProxiesHTTPEnable };
            // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
            let proxy = unsafe { kSCPropNetProxiesHTTPProxy };
            // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
            let port = unsafe { kSCPropNetProxiesHTTPPort };
            hash_endpoint(&proxies, enable, proxy, port, hasher);
        }
        {
            // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
            let enable = unsafe { kSCPropNetProxiesHTTPSEnable };
            // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
            let proxy = unsafe { kSCPropNetProxiesHTTPSProxy };
            // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
            let port = unsafe { kSCPropNetProxiesHTTPSPort };
            hash_endpoint(&proxies, enable, proxy, port, hasher);
        }

        // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
        let socks_enable = unsafe { kSCPropNetProxiesSOCKSEnable };
        // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
        let socks_proxy = unsafe { kSCPropNetProxiesSOCKSProxy };
        // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
        let socks_port = unsafe { kSCPropNetProxiesSOCKSPort };
        hash_endpoint(&proxies, socks_enable, socks_proxy, socks_port, hasher);

        // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
        let pac_enable = unsafe { kSCPropNetProxiesProxyAutoConfigEnable };
        // SAFETY: immutable CoreFoundation string constant from SystemConfiguration.
        let pac_url = unsafe { kSCPropNetProxiesProxyAutoConfigURLString };
        hash_pac(&proxies, pac_enable, pac_url, hasher);
    }

    fn hash_endpoint(
        proxies: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        host_key: CFStringRef,
        port_key: CFStringRef,
        hasher: &mut impl Hasher,
    ) {
        let enabled = proxies
            .find(enable_key)
            .and_then(|flag| flag.downcast::<CFNumber>())
            .and_then(|flag| flag.to_i32())
            .unwrap_or(0);
        hasher.write_i32(enabled);
        if enabled == 1 {
            if let Some(host) = proxies
                .find(host_key)
                .and_then(|host| host.downcast::<CFString>())
            {
                let text = host.to_string();
                hasher.write_usize(text.len());
                hasher.write(text.as_bytes());
            }
            if let Some(port) = proxies
                .find(port_key)
                .and_then(|port| port.downcast::<CFNumber>())
                .and_then(|port| port.to_i32())
            {
                hasher.write_i32(port);
            }
        }
    }

    fn hash_pac(
        proxies: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        url_key: CFStringRef,
        hasher: &mut impl Hasher,
    ) {
        let enabled = proxies
            .find(enable_key)
            .and_then(|flag| flag.downcast::<CFNumber>())
            .and_then(|flag| flag.to_i32())
            .unwrap_or(0);
        hasher.write_i32(enabled);
        if enabled == 1
            && let Some(url) = proxies
                .find(url_key)
                .and_then(|value| value.downcast::<CFString>())
        {
            let text = url.to_string();
            hasher.write_usize(text.len());
            hasher.write(text.as_bytes());
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::{
        hash::{Hash, Hasher},
        ptr,
    };

    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_NOEXPAND, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ,
        RRF_RT_REG_SZ, RegCloseKey, RegGetValueW, RegOpenKeyExW,
    };

    const INTERNET_SETTINGS_SUBKEY: *const u16 =
        windows_sys::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");

    struct ReadOnlyKey(HKEY);

    impl Drop for ReadOnlyKey {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was opened by `RegOpenKeyExW` and is closed once.
                unsafe { RegCloseKey(self.0) };
            }
        }
    }

    pub(super) fn hash_system_proxy(hasher: &mut impl Hasher) {
        let mut handle: HKEY = ptr::null_mut();
        // SAFETY: `HKEY_CURRENT_USER` and `INTERNET_SETTINGS_SUBKEY` are valid static
        // inputs and `handle` receives the opened read-only registry key.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                INTERNET_SETTINGS_SUBKEY,
                0,
                KEY_READ,
                &raw mut handle,
            )
        };
        if status != ERROR_SUCCESS || handle.is_null() {
            return;
        }
        let key = ReadOnlyKey(handle);
        let enabled = read_u32(&key, "ProxyEnable").unwrap_or(0);
        enabled.hash(hasher);
        if enabled != 0 {
            read_string(&key, "ProxyServer").hash(hasher);
            read_string(&key, "ProxyOverride").hash(hasher);
        }
        read_string(&key, "AutoConfigURL").hash(hasher);
    }

    fn encode_wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_u32(key: &ReadOnlyKey, name: &str) -> Option<u32> {
        let wide = encode_wide(name);
        let mut value: u32 = 0;
        let mut byte_len =
            u32::try_from(std::mem::size_of::<u32>()).expect("u32 byte size fits in u32");
        // SAFETY: `key.0` is an open registry key, `wide` is null-terminated UTF-16,
        // and `value` has space for `byte_len` bytes of `REG_DWORD`.
        let status = unsafe {
            RegGetValueW(
                key.0,
                ptr::null(),
                wide.as_ptr(),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                (&raw mut value).cast(),
                &raw mut byte_len,
            )
        };
        (status == ERROR_SUCCESS).then_some(value)
    }

    fn read_string(key: &ReadOnlyKey, name: &str) -> Option<String> {
        let wide = encode_wide(name);
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let mut byte_len: u32 = 0;
        // SAFETY: `key.0` is an open registry key; passing null `pvData` queries size.
        let status = unsafe {
            RegGetValueW(
                key.0,
                ptr::null(),
                wide.as_ptr(),
                flags,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut byte_len,
            )
        };
        if (status != ERROR_SUCCESS && status != ERROR_MORE_DATA) || byte_len == 0 {
            return None;
        }
        let word_len = usize::try_from(byte_len).ok()?.div_ceil(2);
        let mut words = vec![0_u16; word_len];
        let mut actual_bytes = u32::try_from(std::mem::size_of_val(words.as_slice())).ok()?;
        // SAFETY: `words` is a writable buffer of `actual_bytes` bytes for `RegGetValueW`.
        let read_status = unsafe {
            RegGetValueW(
                key.0,
                ptr::null(),
                wide.as_ptr(),
                flags,
                ptr::null_mut(),
                words.as_mut_ptr().cast(),
                &raw mut actual_bytes,
            )
        };
        if read_status != ERROR_SUCCESS {
            return None;
        }
        let read_words = usize::try_from(actual_bytes)
            .map_or(words.len(), |bytes| bytes.div_ceil(2).min(words.len()));
        let slice = &words[..read_words];
        let end = slice
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(slice.len());
        Some(String::from_utf16_lossy(&slice[..end]))
    }
}

impl CursorProxy {
    fn new(
        mode: ProxyMode,
        upstream: impl Into<String>,
        fingerprint_fn: FingerprintFn,
        check_interval: Duration,
    ) -> Self {
        let fingerprint = match mode {
            ProxyMode::System => fingerprint_fn(),
            #[cfg(test)]
            ProxyMode::Direct => 0,
        };
        let client = build_upstream_client(mode);
        Self {
            mode,
            cached: Arc::new(RwLock::new(CachedClient {
                client,
                fingerprint,
                checked_at: Instant::now(),
            })),
            fingerprint_fn,
            check_interval,
            upstream: upstream.into().trim_end_matches('/').to_owned(),
        }
    }

    #[cfg(test)]
    pub(crate) fn at(upstream: &str) -> Self {
        Self::new(
            ProxyMode::Direct,
            upstream,
            Arc::new(|| 0),
            PROXY_FINGERPRINT_CHECK_INTERVAL,
        )
    }

    /// Returns the cached `reqwest::Client`, rebuilding it whenever the OS/env
    /// proxy configuration fingerprint changes after [`PROXY_FINGERPRINT_CHECK_INTERVAL`].
    fn client(&self) -> reqwest::Client {
        {
            let guard = self.cached.read();
            if self.mode != ProxyMode::System || guard.checked_at.elapsed() < self.check_interval {
                return guard.client.clone();
            }
        }
        let mut guard = self.cached.write();
        if guard.checked_at.elapsed() < self.check_interval {
            return guard.client.clone();
        }
        let next_fingerprint = (self.fingerprint_fn)();
        if next_fingerprint != guard.fingerprint {
            tracing::info!("system proxy configuration changed; rebuilding Cursor upstream client");
            guard.client = build_upstream_client(self.mode);
            guard.fingerprint = next_fingerprint;
        }
        guard.checked_at = Instant::now();
        guard.client.clone()
    }
}

impl Default for CursorProxy {
    fn default() -> Self {
        Self::new(
            ProxyMode::System,
            CURSOR_UPSTREAM,
            Arc::new(system_proxy_fingerprint),
            PROXY_FINGERPRINT_CHECK_INTERVAL,
        )
    }
}

#[derive(Debug)]
pub struct BufferedResponse {
    pub status: axum::http::StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Bytes,
}

impl BufferedResponse {
    /// Turns the buffered reply into the streamed response axum sends.
    pub fn into_response(self) -> Response<Body> {
        let Self {
            status,
            headers,
            body,
        } = self;
        with_body(status, headers, body)
    }

    /// Replaces the buffered body while keeping the upstream status and headers.
    pub fn with_body(self, body: Bytes) -> Response<Body> {
        let Self {
            status, headers, ..
        } = self;
        with_body(status, headers, body)
    }
}

fn with_body(
    status: axum::http::StatusCode,
    mut headers: axum::http::HeaderMap,
    body: Bytes,
) -> Response<Body> {
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    #[cfg(feature = "cursor-capture")]
    mark_upstream_route(&mut headers);
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

#[cfg(feature = "cursor-capture")]
fn mark_upstream_route(headers: &mut axum::http::HeaderMap) {
    headers.insert(harness::ROUTE_HEADER, HeaderValue::from_static("upstream"));
}

/// The client request's parts that reach the upstream as-is: method, resolved
/// URL, and headers with the harness field and every hop-by-hop field removed.
struct PreparedUpstream {
    method: axum::http::Method,
    url: String,
    headers: axum::http::HeaderMap,
    path: String,
}

impl PreparedUpstream {
    fn from_parts(proxy: &CursorProxy, parts: axum::http::request::Parts) -> Result<Self> {
        let path = parts
            .uri
            .path_and_query()
            .map_or("/", |value| value.as_str())
            .to_owned();
        let url = upstream_url(&parts.headers, &proxy.upstream, &path)?;
        let mut headers = parts.headers;
        headers.remove(harness::UPSTREAM_URL_HEADER);
        headers.remove(harness::PER_MODEL_LATCH_HEADER);
        headers.remove(harness::SELF_CHECK_HEADER);
        headers.remove(header::HOST);
        remove_hop_by_hop_headers(&mut headers);
        Ok(Self {
            method: parts.method,
            url,
            headers,
            path,
        })
    }

    fn new(proxy: &CursorProxy, request: Request<Body>) -> Result<(Self, Body)> {
        let (parts, body) = request.into_parts();
        Ok((Self::from_parts(proxy, parts)?, body))
    }
}

/// Streams `request` to the upstream Cursor host with no total request timeout
/// (only connect/keepalive/idle timeouts) and drops hop-by-hop headers on both legs.
pub async fn forward_request(
    proxy: &CursorProxy,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (prepared, body) = PreparedUpstream::new(proxy, request)?;
    send_prepared(
        proxy,
        prepared,
        reqwest::Body::wrap_stream(body.into_data_stream()),
    )
    .await
}

/// Forwards an already-buffered request to the upstream Cursor host, streaming
/// the response with no total request timeout.
/// Passing `Bytes` instead of a stream keeps the body replayable so `hyper` can
/// transparently retry if a pooled keep-alive connection was closed by upstream.
pub async fn forward_bytes(
    proxy: &CursorProxy,
    parts: axum::http::request::Parts,
    body: Bytes,
) -> Result<Response<Body>> {
    let prepared = PreparedUpstream::from_parts(proxy, parts)?;
    send_prepared(proxy, prepared, reqwest::Body::from(body)).await
}

async fn send_prepared(
    proxy: &CursorProxy,
    prepared: PreparedUpstream,
    body: reqwest::Body,
) -> Result<Response<Body>> {
    let started = Instant::now();
    let method = prepared.method.clone();
    let path = prepared.path.clone();
    let client = proxy.client();
    let mut upstream = match client
        .request(prepared.method, prepared.url)
        .headers(prepared.headers)
        .body(body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            let wrapped = crate::Error::from(error);
            tracing::error!(
                method = %method,
                path = path,
                elapsed_ms = started.elapsed().as_millis(),
                error = %wrapped,
                "Cursor upstream request failed"
            );
            return Err(wrapped);
        }
    };
    let status = upstream.status();
    let mut response_headers = std::mem::take(upstream.headers_mut());
    remove_hop_by_hop_headers(&mut response_headers);
    #[cfg(feature = "cursor-capture")]
    mark_upstream_route(&mut response_headers);
    let response_body = Body::from_stream(upstream.bytes_stream());
    let mut response = Response::new(response_body);
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;
    tracing::info!(
        method = %method,
        path = path,
        %status,
        elapsed_ms = started.elapsed().as_millis(),
        "forwarded Cursor backend request"
    );
    Ok(response)
}

/// Forwards `request` and buffers the whole reply, for handlers that have to patch the body.
///
/// Applies a per-request 30s timeout and retries once on a connect failure
/// (when the request never reached upstream, so retrying cannot duplicate side effects).
pub async fn forward_buffered(
    proxy: &CursorProxy,
    request: Request<Body>,
) -> Result<BufferedResponse> {
    forward_buffered_with_timeout(proxy, request, BUFFERED_UPSTREAM_TIMEOUT).await
}

/// Forwards `request` and buffers the whole reply within an explicit total
/// deadline across connect retry, response headers, and body download.
pub async fn forward_buffered_with_timeout(
    proxy: &CursorProxy,
    request: Request<Body>,
    timeout: Duration,
) -> Result<BufferedResponse> {
    let (prepared, body) = PreparedUpstream::new(proxy, request)?;
    let PreparedUpstream {
        method,
        url,
        mut headers,
        path,
    } = prepared;
    // A body this side rewrites must be read uncompressed, and its byte length
    // may differ from the client's original Content-Length header.
    headers.remove(header::CONTENT_LENGTH);
    headers.insert(
        "connect-accept-encoding",
        HeaderValue::from_static("identity"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );

    let request_body = super::read_body(body).await?;
    let started = Instant::now();
    let client = proxy.client();
    let method_for_log = method.clone();
    let path_for_log = path.clone();

    let result = tokio::time::timeout(timeout, async move {
        let mut attempt = 0_u8;
        let mut upstream = loop {
            attempt += 1;
            match client
                .request(method.clone(), url.clone())
                .headers(headers.clone())
                .body(request_body.clone())
                .send()
                .await
            {
                Ok(response) => break response,
                Err(error) if attempt == 1 && error.is_connect() => {
                    tracing::warn!(
                        %method,
                        path = path,
                        elapsed_ms = started.elapsed().as_millis(),
                        error = %error,
                        "retrying buffered Cursor upstream request after connect failure"
                    );
                    tokio::time::sleep(BUFFERED_CONNECT_RETRY_DELAY).await;
                }
                Err(error) => {
                    let wrapped = crate::Error::from(error);
                    tracing::error!(
                        %method,
                        path = path,
                        elapsed_ms = started.elapsed().as_millis(),
                        error = %wrapped,
                        "buffered Cursor upstream request failed"
                    );
                    return Err(wrapped);
                }
            }
        };
        let status = upstream.status();
        let mut response_headers = std::mem::take(upstream.headers_mut());
        remove_hop_by_hop_headers(&mut response_headers);
        let body = upstream.bytes().await?;

        Ok(BufferedResponse {
            status,
            headers: response_headers,
            body,
        })
    })
    .await;

    if let Ok(outcome) = result {
        outcome
    } else {
        let message = format!(
            "buffered Cursor upstream request timed out after {}ms",
            timeout.as_millis()
        );
        tracing::warn!(
            method = %method_for_log,
            path = path_for_log,
            elapsed_ms = started.elapsed().as_millis(),
            timeout_ms = timeout.as_millis(),
            "{message}"
        );
        Err(crate::Error::Provider(message))
    }
}

fn upstream_url(headers: &axum::http::HeaderMap, fallback: &str, path: &str) -> Result<String> {
    let Some(value) = headers.get(harness::UPSTREAM_URL_HEADER) else {
        return Ok(format!("{fallback}{path}"));
    };
    let value = value
        .to_str()
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL header: {error}")))?;
    let url = reqwest::Url::parse(value)
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL: {error}")))?;
    if url.scheme() != "https" || !url.host_str().is_some_and(harness::is_cursor_host) {
        return Err(crate::Error::Protocol(
            "upstream URL must target a Cursor HTTPS host".into(),
        ));
    }
    Ok(url.into())
}

fn remove_hop_by_hop_headers(headers: &mut axum::http::HeaderMap) {
    // A `Connection` header names the fields that are hop-by-hop for this leg
    // only; they are as removable as the fixed set below.
    let connection_headers: Vec<String> = headers
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok())
        .into_iter()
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
    headers.remove("keep-alive");
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        time::Duration,
    };

    use axum::{
        body::{Body, Bytes},
        http::Request,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::{CursorProxy, ProxyMode, forward_buffered, forward_bytes};

    #[tokio::test]
    async fn forward_bytes_retries_when_upstream_closes_idle_keep_alive_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            // First connection: answer with keep-alive, then immediately drop
            // the socket so the client's pool holds a half-closed connection.
            let (mut socket, _) = listener.accept().await.expect("accept 1");
            let mut buf = [0_u8; 1024];
            let _ = socket.read(&mut buf).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok",
                )
                .await
                .expect("write 1");
            socket.shutdown().await.expect("shutdown 1");
            drop(socket);

            // Second connection: hyper must transparently retry the replayable
            // `Bytes` body on a fresh socket.
            let (mut socket, _) = listener.accept().await.expect("accept 2");
            let _ = socket.read(&mut buf).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .expect("write 2");
        });

        let proxy = CursorProxy::at(&format!("http://{addr}"));
        let (parts_1, ()) = Request::post("/aiserver.v1.BidiService/BidiAppend")
            .body(())
            .expect("req 1")
            .into_parts();
        let res_1 = forward_bytes(&proxy, parts_1, Bytes::from_static(b"first"))
            .await
            .expect("first forward");
        assert_eq!(res_1.status(), axum::http::StatusCode::OK);
        let _ = axum::body::to_bytes(res_1.into_body(), 1024).await;

        // Give the kernel a brief moment to deliver the FIN from the first socket.
        tokio::time::sleep(Duration::from_millis(20)).await;

        let (parts_2, ()) = Request::post("/aiserver.v1.BidiService/BidiAppend")
            .body(())
            .expect("req 2")
            .into_parts();
        let res_2 = forward_bytes(&proxy, parts_2, Bytes::from_static(b"second"))
            .await
            .expect("second forward must recover from stale pooled socket");
        assert_eq!(res_2.status(), axum::http::StatusCode::OK);

        server.await.expect("server task");
    }

    #[test]
    fn system_proxy_client_rebuilds_only_when_fingerprint_changes_after_interval() {
        let fingerprint = Arc::new(AtomicU64::new(1));
        let calls = Arc::new(AtomicU64::new(0));
        let probe = Arc::clone(&fingerprint);
        let counter = Arc::clone(&calls);
        let proxy = CursorProxy::new(
            ProxyMode::System,
            "https://api2.cursor.sh",
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                probe.load(Ordering::SeqCst)
            }),
            Duration::from_millis(20),
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "initial fingerprint read");

        // Within the check interval, cached client is reused without probing.
        let _ = proxy.client();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "within check interval");

        // After the interval with unchanged fingerprint, fingerprint stays 1.
        std::thread::sleep(Duration::from_millis(25));
        let _ = proxy.client();
        assert_eq!(calls.load(Ordering::SeqCst), 2, "re-checked after interval");
        assert_eq!(proxy.cached.read().fingerprint, 1);

        // Changing fingerprint rebuilds the cached client after the interval.
        fingerprint.store(2, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(25));
        let _ = proxy.client();
        assert_eq!(
            proxy.cached.read().fingerprint,
            2,
            "client must rebuild when proxy fingerprint changes"
        );
    }

    #[tokio::test]
    async fn forward_buffered_retries_once_on_connect_failure() {
        // Reserve an ephemeral port, then immediately release it so the first
        // attempt hits connection refused while a delayed task binds the port.
        let probe = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = probe.local_addr().expect("addr");
        drop(probe);

        let rebind = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let listener = TcpListener::bind(addr).await.expect("rebind");
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = [0_u8; 1024];
            let _ = socket.read(&mut buf).await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nretried",
                )
                .await
                .expect("write");
        });

        let proxy = CursorProxy::at(&format!("http://{addr}"));
        let request = Request::post("/aiserver.v1.AiService/AvailableModels")
            .body(Body::from("hello"))
            .expect("request");
        let response = forward_buffered(&proxy, request)
            .await
            .expect("buffered forward must retry after connect failure");
        assert_eq!(response.status, axum::http::StatusCode::OK);
        assert_eq!(response.body, Bytes::from_static(b"retried"));

        rebind.await.expect("rebind task");
    }

    #[test]
    fn prepared_upstream_strips_internal_harness_headers() {
        let proxy = CursorProxy::at("https://api2.cursor.sh");
        let (parts, ()) = Request::post("/aiserver.v1.NetworkService/IsConnected")
            .header(
                crate::harness::UPSTREAM_URL_HEADER,
                "https://api2.cursor.sh/aiserver.v1.NetworkService/IsConnected",
            )
            .header(crate::harness::PER_MODEL_LATCH_HEADER, "1")
            .header(crate::harness::SELF_CHECK_HEADER, "1")
            .header("x-keep", "yes")
            .body(())
            .expect("request")
            .into_parts();
        let prepared = super::PreparedUpstream::from_parts(&proxy, parts).expect("prepared");
        assert!(
            !prepared
                .headers
                .contains_key(crate::harness::UPSTREAM_URL_HEADER),
            "UPSTREAM_URL_HEADER must be stripped"
        );
        assert!(
            !prepared
                .headers
                .contains_key(crate::harness::PER_MODEL_LATCH_HEADER),
            "PER_MODEL_LATCH_HEADER must be stripped"
        );
        assert!(
            !prepared
                .headers
                .contains_key(crate::harness::SELF_CHECK_HEADER),
            "SELF_CHECK_HEADER must be stripped"
        );
        assert_eq!(
            prepared
                .headers
                .get("x-keep")
                .and_then(|value| value.to_str().ok()),
            Some("yes"),
            "non-internal headers must pass through"
        );
    }
}
