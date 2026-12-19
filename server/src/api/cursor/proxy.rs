//! Selects local handling or the configured official Cursor upstream.
#[cfg(test)]
mod tests;

use std::time::Instant;

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::Extension,
    http::{header, Request, Response},
};
use futures_util::TryStreamExt;

use crate::Result;

const CURSOR_UPSTREAM: &str = "https://api2.cursor.sh";
pub const UPSTREAM_URL_HEADER: &str = "x-server-upstream-url";

#[derive(Clone)]
pub struct CursorProxy {
    clients: crate::network::NetworkClients,
    upstream: String,
}

pub struct BufferedResponse {
    pub status: axum::http::StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Bytes,
}

impl BufferedResponse {
    pub fn into_response(self) -> Response<Body> {
        let body = self.body.clone();
        self.with_body(body)
    }

    pub fn with_body(mut self, body: Bytes) -> Response<Body> {
        self.headers.insert(
            header::CONTENT_LENGTH,
            body.len()
                .to_string()
                .parse()
                .expect("body length is always a valid header value"),
        );
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers;
        response
    }
}

impl CursorProxy {
    pub fn cursor(clients: crate::network::NetworkClients) -> Self {
        Self {
            clients,
            upstream: CURSOR_UPSTREAM.into(),
        }
    }

    pub fn with_upstream(
        clients: crate::network::NetworkClients,
        upstream: impl Into<String>,
    ) -> Self {
        Self {
            clients,
            upstream: upstream.into(),
        }
    }

    async fn client(&self) -> Result<reqwest::Client> {
        self.clients
            .cursor_client()
            .await
            .map_err(|error| match error {
                crate::Error::Http(http) => crate::Error::Http(http.without_url()),
                other => other,
            })
    }
}

pub async fn forward(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let path = request.uri().path();
    if matches!(path, "/__byok-api__" | "/byok")
        || path.starts_with("/__byok-api__/")
        || path.starts_with("/byok/")
    {
        return Ok(Response::builder()
            .status(axum::http::StatusCode::NOT_FOUND)
            .body(Body::empty())
            .expect("static response"));
    }
    forward_request(&proxy, request, None).await
}

/// Upper bound for buffered control-plane calls. A stalled upstream must not
/// leave Cursor waiting indefinitely for model metadata or account state.
const BUFFERED_UPSTREAM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Upper bound for buffered unary request bodies forwarded to Cursor upstream.
const MAX_BUFFERED_REQUEST_BYTES: usize = 8 * 1024 * 1024;

pub(crate) async fn forward_to_service(
    proxy: &CursorProxy,
    request: Request<Body>,
    service_url: &str,
) -> Result<Response<Body>> {
    forward_request(proxy, request, Some(service_url)).await
}

fn targets_cursor_host(service_url: &str) -> bool {
    reqwest::Url::parse(service_url)
        .ok()
        .filter(|url| url.scheme() == "https")
        .and_then(|url| {
            url.host_str().map(|host| {
                let host = host.trim_end_matches('.').to_ascii_lowercase();
                host == "cursor.sh" || host.ends_with(".cursor.sh")
            })
        })
        .unwrap_or(false)
}

async fn forward_request(
    proxy: &CursorProxy,
    request: Request<Body>,
    service_url: Option<&str>,
) -> Result<Response<Body>> {
    let started = Instant::now();
    let (parts, body) = request.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let url = match service_url {
        Some(service_url) => format!("{}{}", service_url.trim_end_matches('/'), path_and_query),
        None => upstream_url(&parts.headers, &proxy.upstream, path_and_query)?,
    };

    let mut headers = parts.headers;
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(header::HOST);
    if let Some(service_url) = service_url {
        if !targets_cursor_host(service_url) {
            headers.remove(header::AUTHORIZATION);
            headers.remove(header::COOKIE);
        }
    }
    remove_hop_by_hop_headers(&mut headers);

    let client = proxy.client().await?;
    let upstream = client
        .request(parts.method.clone(), url)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await;

    let upstream = match upstream {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(
                method = %parts.method,
                elapsed_ms = started.elapsed().as_millis(),
                kind = upstream_error_kind(&error),
                "Cursor upstream request failed"
            );
            return Err(error.without_url().into());
        }
    };

    let status = upstream.status();
    let mut response_headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut response_headers);
    let stream = upstream.bytes_stream().map_err(reqwest::Error::without_url);
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;

    tracing::info!(
        method = %parts.method,
        %status,
        elapsed_ms = started.elapsed().as_millis(),
        "forwarded Cursor backend request"
    );
    Ok(response)
}

pub async fn forward_buffered(
    proxy: &CursorProxy,
    request: Request<Body>,
) -> Result<BufferedResponse> {
    let (parts, body) = request.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let url = upstream_url(&parts.headers, &proxy.upstream, path_and_query)?;
    let mut headers = parts.headers;
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);
    headers.insert(
        "connect-accept-encoding",
        axum::http::HeaderValue::from_static("identity"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        axum::http::HeaderValue::from_static("identity"),
    );
    let body = to_bytes(body, MAX_BUFFERED_REQUEST_BYTES)
        .await
        .map_err(|_| crate::Error::Protocol("cannot read request body".into()))?;
    let started = Instant::now();
    let client = proxy.client().await?;
    let method = parts.method;
    let mut attempt = 0;
    let upstream = loop {
        attempt += 1;
        match client
            .request(method.clone(), url.clone())
            .headers(headers.clone())
            .timeout(BUFFERED_UPSTREAM_TIMEOUT)
            .body(body.clone())
            .send()
            .await
        {
            Ok(response) => break response,
            // A connect failure means the request never reached upstream, so
            // retrying a buffered control call cannot duplicate side effects.
            Err(error) if attempt == 1 && error.is_connect() => {
                tracing::warn!(
                    %method,
                    elapsed_ms = started.elapsed().as_millis(),
                    kind = upstream_error_kind(&error),
                    "retrying buffered Cursor upstream request after connect failure"
                );
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(error) => {
                tracing::error!(
                    %method,
                    elapsed_ms = started.elapsed().as_millis(),
                    kind = upstream_error_kind(&error),
                    "buffered Cursor upstream request failed"
                );
                return Err(error.without_url().into());
            }
        }
    };
    let status = upstream.status();
    let mut headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut headers);
    let body = upstream
        .bytes()
        .await
        .map_err(reqwest::Error::without_url)?;
    Ok(BufferedResponse {
        status,
        headers,
        body,
    })
}

fn upstream_error_kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_redirect() {
        "redirect"
    } else if error.is_body() || error.is_decode() {
        "body"
    } else if error.is_builder() {
        "configuration"
    } else {
        "request"
    }
}

fn upstream_url(headers: &axum::http::HeaderMap, fallback: &str, path: &str) -> Result<String> {
    let Some(value) = headers.get(UPSTREAM_URL_HEADER) else {
        return Ok(format!("{fallback}{path}"));
    };
    let value = value
        .to_str()
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL header: {error}")))?;
    let url = reqwest::Url::parse(value)
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL: {error}")))?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "https" || !crate::local_app::proxy_host_allowed(host) {
        return Err(crate::Error::Protocol(
            "upstream URL must target a Cursor HTTPS host".into(),
        ));
    }
    Ok(url.into())
}

fn remove_hop_by_hop_headers(headers: &mut axum::http::HeaderMap) {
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
    headers.remove("keep-alive");
}
