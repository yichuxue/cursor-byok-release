//! Local Web Fetch execution (`builtin` HTML→Markdown, `andi`, `jina`,
//! `firecrawl`) with SSRF validation, bounded streaming, and a 5-minute TTL cache.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr},
    time::{Duration, Instant},
};

use parking_lot::RwLock;
use reqwest::header;
use serde_json::Value;
use url::{Host, Url};

use super::{
    config::{FetchProviderKind, WebFetchConfig},
    html::{html_to_markdown, truncate_chars},
    json_post, read_json_response,
};

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_MARKDOWN_CHARS: usize = 100_000;
const MAX_REDIRECTS: usize = 5;
const CACHE_TTL: Duration = Duration::from_mins(5);
const CACHE_CAPACITY: usize = 128;
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug)]
pub(crate) struct FetchFailure {
    pub message: String,
    pub is_timeout: bool,
}

impl FetchFailure {
    fn other(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_timeout: false,
        }
    }

    fn timeout(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_timeout: true,
        }
    }
}

struct CachedFetch {
    content: String,
    expires_at: Instant,
}

#[derive(Default)]
pub(crate) struct FetchCache {
    entries: RwLock<HashMap<(FetchProviderKind, String), CachedFetch>>,
}

impl FetchCache {
    fn get(&self, provider: FetchProviderKind, url: &str) -> Option<String> {
        let now = Instant::now();
        let guard = self.entries.read();
        let entry = guard.get(&(provider, url.to_owned()))?;
        (entry.expires_at > now).then(|| entry.content.clone())
    }

    fn insert(&self, provider: FetchProviderKind, url: &str, content: String) {
        let now = Instant::now();
        let key = (provider, url.to_owned());
        let mut guard = self.entries.write();
        guard.retain(|_, entry| entry.expires_at > now);
        if guard.len() >= CACHE_CAPACITY
            && !guard.contains_key(&key)
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone())
        {
            guard.remove(&oldest_key);
        }
        guard.insert(
            key,
            CachedFetch {
                content,
                expires_at: now + CACHE_TTL,
            },
        );
    }
}

mod cache_tests {
    #[cfg(test)]
    use super::{
        CACHE_CAPACITY, CACHE_TTL, CachedFetch, Duration, FetchCache,
        FetchProviderKind::{Builtin, Jina},
        Instant,
    };

    #[cfg(test)]
    const EARLIEST: &str = "https://example.com/0";
    #[cfg(test)]
    const TARGET: &str = "https://example.com/1";

    #[cfg(test)]
    fn full_cache() -> FetchCache {
        let mut cache = FetchCache::default();
        let mut expires_at = Instant::now() + Duration::from_mins(2);
        for index in 0..CACHE_CAPACITY {
            cache.entries.get_mut().insert(
                (Builtin, format!("https://example.com/{index}")),
                CachedFetch {
                    content: format!("page {index}"),
                    expires_at,
                },
            );
            expires_at += Duration::from_secs(1);
        }
        cache
    }

    #[test]
    fn refreshing_at_capacity_keeps_other_entries() {
        let cache = full_cache();
        let before_refresh = Instant::now();
        cache.insert(Builtin, TARGET, "refreshed".into());

        assert_eq!(cache.get(Builtin, EARLIEST).as_deref(), Some("page 0"));
        assert_eq!(cache.get(Builtin, TARGET).as_deref(), Some("refreshed"));
        let entries = cache.entries.read();
        assert_eq!(entries.len(), CACHE_CAPACITY);
        assert!(
            entries[&(Builtin, TARGET.to_owned())].expires_at >= before_refresh + CACHE_TTL,
            "refreshing an existing key must renew its TTL"
        );
    }

    #[test]
    fn new_provider_at_capacity_evicts_the_earliest_expiry() {
        let cache = full_cache();
        cache.insert(Jina, TARGET, "jina".into());

        assert_eq!(cache.entries.read().len(), CACHE_CAPACITY);
        assert_eq!(cache.get(Builtin, EARLIEST), None);
        assert_eq!(cache.get(Builtin, TARGET).as_deref(), Some("page 1"));
        assert_eq!(cache.get(Jina, TARGET).as_deref(), Some("jina"));
    }

    #[test]
    fn refreshing_also_removes_expired_entries() {
        let cache = full_cache();
        let expired = (Builtin, TARGET.to_owned());
        cache.entries.write().get_mut(&expired).unwrap().expires_at = Instant::now();
        cache.insert(Builtin, EARLIEST, "refreshed".into());

        assert_eq!(cache.get(Builtin, EARLIEST).as_deref(), Some("refreshed"));
        let entries = cache.entries.read();
        assert_eq!(entries.len(), CACHE_CAPACITY - 1);
        assert!(
            !entries.contains_key(&expired),
            "expired entry must be removed"
        );
    }
}

pub(crate) async fn execute_fetch(
    client: &reqwest::Client,
    cache: &FetchCache,
    config: &WebFetchConfig,
    raw_url: &str,
) -> std::result::Result<String, FetchFailure> {
    let url = validate_public_url(raw_url)?;
    if let Some(cached) = cache.get(config.provider, url.as_str()) {
        return Ok(cached);
    }

    let content = match config.provider {
        FetchProviderKind::Builtin => fetch_builtin(client, url.as_str()).await?,
        FetchProviderKind::Andi => {
            fetch_andi(
                client,
                url.as_str(),
                &config.andi_api_key,
                config.andi_base_url.as_deref(),
            )
            .await?
        }
        FetchProviderKind::Jina => {
            fetch_jina(client, url.as_str(), &config.jina_api_key, None).await?
        }
        FetchProviderKind::Firecrawl => {
            fetch_firecrawl(
                client,
                url.as_str(),
                &config.firecrawl_api_key,
                config.firecrawl_base_url.as_deref(),
            )
            .await?
        }
    };

    cache.insert(config.provider, url.as_str(), content.clone());
    Ok(content)
}

/// Validates that `raw_url` is an HTTP(S) URL pointing to a public host
/// (rejecting `localhost`, loopback, RFC1918, link-local, and ULA addresses).
pub(crate) fn validate_public_url(raw_url: &str) -> std::result::Result<Url, FetchFailure> {
    let mut parsed = Url::parse(raw_url.trim())
        .map_err(|error| FetchFailure::other(format!("invalid URL: {error}")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(FetchFailure::other(format!(
            "invalid URL protocol: {} (must be http or https)",
            parsed.scheme()
        )));
    }
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    let Some(host) = parsed.host() else {
        return Err(FetchFailure::other("invalid URL: missing host"));
    };
    if is_blocked_host(&host) {
        return Err(FetchFailure::other(format!(
            "blocked private or local URL host: {host}"
        )));
    }
    Ok(parsed)
}

fn is_blocked_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => {
            let lower = domain.trim_end_matches('.').to_ascii_lowercase();
            lower == "localhost" || lower.ends_with(".localhost") || lower == "0.0.0.0"
        }
        Host::Ipv4(ip) => is_blocked_ipv4(*ip),
        Host::Ipv6(ip) => is_blocked_ipv6(*ip),
    }
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    let seg0 = ip.segments()[0];
    let is_ula = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_ula || is_link_local
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostPolicy {
    PublicOnly,
    #[cfg(test)]
    AllowAny,
}

pub(crate) async fn fetch_builtin(
    client: &reqwest::Client,
    initial_url: &str,
) -> std::result::Result<String, FetchFailure> {
    fetch_builtin_inner(client, initial_url, HostPolicy::PublicOnly).await
}

pub(crate) async fn fetch_builtin_inner(
    client: &reqwest::Client,
    initial_url: &str,
    host_policy: HostPolicy,
) -> std::result::Result<String, FetchFailure> {
    let mut current_url = Url::parse(initial_url)
        .map_err(|error| FetchFailure::other(format!("invalid URL: {error}")))?;

    for _hop in 0..=MAX_REDIRECTS {
        let mut response = client
            .get(current_url.clone())
            .timeout(FETCH_TIMEOUT)
            .header(header::USER_AGENT, BROWSER_USER_AGENT)
            .header(
                header::ACCEPT,
                "text/html,application/xhtml+xml,text/plain,application/json;q=0.9,*/*;q=0.8",
            )
            .send()
            .await
            .map_err(|error| map_reqwest_error(&error))?;

        if response.status().is_redirection() {
            let Some(location) = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
            else {
                return Err(FetchFailure::other(format!(
                    "redirect {} missing Location header",
                    response.status()
                )));
            };
            let next_url = current_url
                .join(location)
                .map_err(|error| FetchFailure::other(format!("invalid redirect URL: {error}")))?;
            if host_policy == HostPolicy::PublicOnly {
                current_url = validate_public_url(next_url.as_str())?;
            } else {
                current_url = next_url;
            }
            continue;
        }

        if !response.status().is_success() {
            return Err(FetchFailure::other(format!(
                "HTTP {} {}",
                response.status().as_u16(),
                response.status().canonical_reason().unwrap_or("")
            )));
        }

        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if is_binary_content_type(&content_type) {
            return Err(FetchFailure::other(format!(
                "binary content type not supported: {content_type}"
            )));
        }
        if let Some(length) = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.parse::<usize>().ok())
            && length > MAX_RESPONSE_BYTES
        {
            return Err(FetchFailure::other(format!(
                "response too large: {length} bytes"
            )));
        }

        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| map_reqwest_error(&error))?
        {
            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(FetchFailure::other(format!(
                    "response body too large (exceeds {MAX_RESPONSE_BYTES} bytes)"
                )));
            }
            body.extend_from_slice(&chunk);
        }

        let text = String::from_utf8_lossy(&body);
        let final_url = response.url().as_str();
        let markdown = format_fetched_body(&text, &content_type, final_url);
        return Ok(truncate_chars(&markdown, MAX_MARKDOWN_CHARS).to_owned());
    }

    Err(FetchFailure::other("too many redirects"))
}

pub(crate) async fn fetch_andi(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    base_url: Option<&str>,
) -> std::result::Result<String, FetchFailure> {
    if api_key.trim().is_empty() {
        return Err(FetchFailure::other(
            "Andi fetch requires an API key in Web Tools settings",
        ));
    }
    let base = base_url.map_or("https://api.andiai.com", |s| s.trim_end_matches('/'));
    let mut endpoint = Url::parse(&format!("{base}/api/v1/fetch"))
        .map_err(|error| FetchFailure::other(format!("invalid Andi URL: {error}")))?;
    endpoint
        .query_pairs_mut()
        .append_pair("url", url)
        .append_pair("format", "context");
    let response = client
        .get(endpoint)
        .timeout(FETCH_TIMEOUT)
        .header("x-api-key", api_key.trim())
        .header(
            header::ACCEPT,
            "text/markdown, text/plain, application/json;q=0.9",
        )
        .send()
        .await
        .map_err(|error| map_reqwest_error(&error))?;
    if !response.status().is_success() {
        return Err(FetchFailure::other(format!(
            "Andi fetch failed: {}",
            response.status()
        )));
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("application/json") {
        let payload = read_json_response(response, "Andi")
            .await
            .map_err(FetchFailure::other)?;
        let data = payload.get("data").unwrap_or(&payload);
        let content = data
            .get("markdown")
            .and_then(Value::as_str)
            .or_else(|| data.get("content").and_then(Value::as_str))
            .or_else(|| data.get("text").and_then(Value::as_str))
            .unwrap_or("");
        return Ok(truncate_chars(content.trim(), MAX_MARKDOWN_CHARS).to_owned());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| map_reqwest_error(&error))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(truncate_chars(text.trim(), MAX_MARKDOWN_CHARS).to_owned())
}

pub(crate) async fn fetch_jina(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    base_url: Option<&str>,
) -> std::result::Result<String, FetchFailure> {
    let base = base_url.map_or("https://r.jina.ai", |s| s.trim_end_matches('/'));
    let mut request = client
        .get(format!("{base}/{url}"))
        .timeout(FETCH_TIMEOUT)
        .header(header::ACCEPT, "application/json");
    if !api_key.trim().is_empty() {
        request = request.header(header::AUTHORIZATION, format!("Bearer {}", api_key.trim()));
    }
    let response = request
        .send()
        .await
        .map_err(|error| map_reqwest_error(&error))?;
    if !response.status().is_success() {
        return Err(FetchFailure::other(format!(
            "Jina reader failed: {}",
            response.status()
        )));
    }
    let payload = read_json_response(response, "Jina")
        .await
        .map_err(FetchFailure::other)?;
    let data = payload.get("data").unwrap_or(&payload);
    let content = data
        .get("content")
        .and_then(Value::as_str)
        .or_else(|| data.get("text").and_then(Value::as_str))
        .unwrap_or("");
    Ok(truncate_chars(content, MAX_MARKDOWN_CHARS).to_owned())
}

pub(crate) async fn fetch_firecrawl(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    base_url: Option<&str>,
) -> std::result::Result<String, FetchFailure> {
    if api_key.trim().is_empty() {
        return Err(FetchFailure::other(
            "Firecrawl fetch requires an API key in Web Tools settings",
        ));
    }
    let base = base_url.map_or("https://api.firecrawl.dev", |s| s.trim_end_matches('/'));
    let response = json_post(
        client,
        &format!("{base}/v1/scrape"),
        FETCH_TIMEOUT,
        &serde_json::json!({
            "url": url,
            "formats": ["markdown"],
        }),
    )
    .header(header::AUTHORIZATION, format!("Bearer {}", api_key.trim()))
    .send()
    .await
    .map_err(|error| map_reqwest_error(&error))?;
    if !response.status().is_success() {
        return Err(FetchFailure::other(format!(
            "Firecrawl scrape failed: {}",
            response.status()
        )));
    }
    let payload = read_json_response(response, "Firecrawl")
        .await
        .map_err(FetchFailure::other)?;
    let data = payload.get("data").unwrap_or(&payload);
    let content = data
        .get("markdown")
        .and_then(Value::as_str)
        .or_else(|| data.get("content").and_then(Value::as_str))
        .unwrap_or("");
    Ok(truncate_chars(content, MAX_MARKDOWN_CHARS).to_owned())
}

fn format_fetched_body(text: &str, content_type: &str, final_url: &str) -> String {
    let trimmed_start = text.trim_start();
    let looks_html = content_type.contains("text/html")
        || content_type.contains("application/xhtml+xml")
        || trimmed_start.len() >= 15
            && trimmed_start[..trimmed_start.len().min(64)]
                .to_ascii_lowercase()
                .contains("<!doctype html")
        || trimmed_start
            .get(..64)
            .is_some_and(|head| head.to_ascii_lowercase().contains("<html"));
    if looks_html {
        return html_to_markdown(text, final_url);
    }
    if content_type.contains("application/json") {
        if let Ok(parsed) = serde_json::from_str::<Value>(text)
            && let Ok(pretty) = serde_json::to_string_pretty(&parsed)
        {
            return format!("# {final_url}\n\n```json\n{pretty}\n```");
        }
        return format!("# {final_url}\n\n```\n{text}\n```");
    }
    format!("# {final_url}\n\n{text}")
}

fn is_binary_content_type(content_type: &str) -> bool {
    let mime = content_type.split(';').next().unwrap_or("").trim();
    mime.starts_with("image/")
        || mime.starts_with("video/")
        || mime.starts_with("audio/")
        || matches!(
            mime,
            "application/pdf" | "application/octet-stream" | "application/zip"
        )
}

fn map_reqwest_error(error: &reqwest::Error) -> FetchFailure {
    if error.is_timeout() {
        FetchFailure::timeout(format!("fetch timed out: {error}"))
    } else {
        FetchFailure::other(format!("fetch failed: {error}"))
    }
}
