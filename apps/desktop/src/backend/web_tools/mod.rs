//! Local handlers for `/aiserver.v1.AiService/RunWebSearch` and
//! `/aiserver.v1.AiService/RunWebFetch`.

pub mod config;
mod fetch;
mod grok;
mod html;
mod model_search;
mod search;

#[cfg(test)]
mod tests;

use std::{collections::HashSet, sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::Extension,
    http::{Request, Response},
};
use prost::Message;

use crate::{
    Result,
    backend::proxy::{self, CursorProxy},
    calls::CallStore,
    protocol,
    providers::ProviderStore,
};

pub use config::{
    FetchProviderKind, GrokSearchProtocol, SearchProviderKind, SearchProviderPatch,
    SearchProviderView, WebToolMode, WebToolsPatch, WebToolsSettings, WebToolsState,
    shared_settings,
};

use self::{
    fetch::{FetchCache, execute_fetch},
    search::{SearchContext, execute_search},
};

/// RPC paths owned by the Web Tools module.
pub(crate) const WEB_TOOLS_PATHS: [&str; 2] = [
    "/aiserver.v1.AiService/RunWebSearch",
    "/aiserver.v1.AiService/RunWebFetch",
];

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunWebSearchRequest {
    #[prost(string, tag = "1")]
    pub search_term: String,
    #[prost(string, optional, tag = "2")]
    pub explanation: Option<String>,
    #[prost(string, tag = "3")]
    pub model_id: String,
    #[prost(string, optional, tag = "4")]
    pub snapshot_as_of: Option<String>,
    #[prost(string, optional, tag = "5")]
    pub call_signature: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub turn_token: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct WebSearchDocument {
    #[prost(string, tag = "1")]
    pub url: String,
    #[prost(string, tag = "2")]
    pub title: String,
    #[prost(string, tag = "3")]
    pub text: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunWebSearchResponse {
    #[prost(string, optional, tag = "1")]
    pub answer: Option<String>,
    #[prost(message, repeated, tag = "2")]
    pub documents: Vec<WebSearchDocument>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunWebFetchRequest {
    #[prost(string, tag = "1")]
    pub url: String,
    #[prost(string, optional, tag = "2")]
    pub snapshot_as_of: Option<String>,
    #[prost(string, optional, tag = "3")]
    pub call_signature: Option<String>,
    #[prost(string, optional, tag = "4")]
    pub turn_token: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunWebFetchSuccess {
    #[prost(string, tag = "1")]
    pub content: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunWebFetchError {
    #[prost(string, tag = "1")]
    pub error: String,
    #[prost(bool, tag = "2")]
    pub is_timeout: bool,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunWebFetchResponse {
    #[prost(oneof = "run_web_fetch_response::Result", tags = "1, 2")]
    pub result: Option<run_web_fetch_response::Result>,
}

pub(crate) mod run_web_fetch_response {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Result {
        #[prost(message, tag = "1")]
        Success(super::RunWebFetchSuccess),
        #[prost(message, tag = "2")]
        Error(super::RunWebFetchError),
    }
}

pub(crate) struct SearchOutput {
    pub answer: Option<String>,
    pub documents: Vec<WebSearchDocument>,
}

pub(crate) fn json_post(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
    body: &serde_json::Value,
) -> reqwest::RequestBuilder {
    client
        .post(url)
        .timeout(timeout)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
}

pub(crate) async fn read_json_response(
    response: reqwest::Response,
    label: &str,
) -> std::result::Result<serde_json::Value, String> {
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("{label} read failed: {error}"))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| format!("{label} response parse failed: {error}"))
}

fn find_markdown_url_close(after_mid: &str) -> Option<usize> {
    let mut depth: usize = 0;
    let mut started = false;
    let mut trailing_ws = false;

    for (idx, ch) in after_mid.char_indices() {
        if matches!(ch, '\n' | '\r') || (ch == ']' && after_mid[idx..].starts_with("](")) {
            return None;
        }
        if ch.is_whitespace() {
            if started {
                if depth > 0 {
                    return None;
                }
                trailing_ws = true;
            }
            continue;
        }
        if trailing_ws {
            return (ch == ')').then_some(idx);
        }
        started = true;
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return Some(idx);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn extract_markdown_links(markdown: &str) -> Vec<WebSearchDocument> {
    let mut docs = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = markdown;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(mid) = after_open.find("](") else {
            rest = after_open;
            continue;
        };
        let title = after_open[..mid].trim();
        let after_mid = &after_open[mid + 2..];
        let Some(close) = find_markdown_url_close(after_mid) else {
            rest = after_mid;
            continue;
        };
        let url = after_mid[..close].trim();
        if (url.starts_with("https://") || url.starts_with("http://"))
            && !url.contains(char::is_whitespace)
        {
            if seen.insert(url) {
                docs.push(WebSearchDocument {
                    url: url.to_owned(),
                    title: if title.is_empty() {
                        url.to_owned()
                    } else {
                        title.to_owned()
                    },
                    text: String::new(),
                });
            }
            rest = &after_mid[close + 1..];
        } else {
            rest = after_mid;
        }
    }
    docs
}

/// Shared runtime state (HTTP client with redirect control + 5-minute fetch cache)
/// injected into the axum router alongside [`WebToolsSettings`].
#[derive(Clone)]
pub(crate) struct WebToolsRuntime {
    client: reqwest::Client,
    fetch_cache: Arc<FetchCache>,
}

impl std::fmt::Debug for WebToolsRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebToolsRuntime").finish_non_exhaustive()
    }
}

impl WebToolsRuntime {
    pub(crate) fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .pool_idle_timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                crate::Error::context("failed to build web tools HTTP client".into(), error)
            })?;
        Ok(Self {
            client,
            fetch_cache: Arc::new(FetchCache::default()),
        })
    }
}

/// Handles `/aiserver.v1.AiService/RunWebSearch`.
pub(super) async fn run_web_search(
    Extension(settings): Extension<Arc<WebToolsSettings>>,
    Extension(runtime): Extension<WebToolsRuntime>,
    Extension(providers): Extension<ProviderStore>,
    Extension(calls): Extension<CallStore>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let config = settings.config().search;
    if config.mode == WebToolMode::Upstream {
        return proxy::forward_request(&proxy, request).await;
    }

    let (_parts, body) = super::buffered(request).await?;
    let decoded: RunWebSearchRequest = protocol::decode_unary(&body)?;
    let search_term = decoded.search_term.trim();
    if search_term.is_empty() {
        return Err(crate::Error::Protocol(
            "Web search query must not be empty.".into(),
        ));
    }

    let ctx = SearchContext {
        client: &runtime.client,
        providers: &providers,
        calls: &calls,
        turn_model_id: &decoded.model_id,
        explanation: decoded.explanation.as_deref(),
    };
    let output = execute_search(&ctx, &config, search_term)
        .await
        .map_err(crate::Error::Provider)?;

    Ok(super::proto_response(&RunWebSearchResponse {
        answer: output.answer,
        documents: output.documents,
    }))
}

/// Handles `/aiserver.v1.AiService/RunWebFetch`.
pub(super) async fn run_web_fetch(
    Extension(settings): Extension<Arc<WebToolsSettings>>,
    Extension(runtime): Extension<WebToolsRuntime>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let config = settings.config().fetch;
    if config.mode == WebToolMode::Upstream {
        return proxy::forward_request(&proxy, request).await;
    }

    let (_parts, body) = super::buffered(request).await?;
    let decoded: RunWebFetchRequest = protocol::decode_unary(&body)?;
    let outcome =
        match execute_fetch(&runtime.client, &runtime.fetch_cache, &config, &decoded.url).await {
            Ok(content) => run_web_fetch_response::Result::Success(RunWebFetchSuccess { content }),
            Err(failure) => run_web_fetch_response::Result::Error(RunWebFetchError {
                error: failure.message,
                is_timeout: failure.is_timeout,
            }),
        };

    Ok(super::proto_response(&RunWebFetchResponse {
        result: Some(outcome),
    }))
}
