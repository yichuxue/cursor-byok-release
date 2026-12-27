//! HTTP client, endpoint resolution, and streaming execution for custom providers.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::RwLock;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    Error, Result,
    calls::{CallRecorder, is_sensitive_header},
    model::ModelInvocation,
    provider::{ModelEvent, ProviderStream},
};

use super::{
    adapters::{
        self, ProtocolKind,
        system_one::{DecisionRequest, DecisionResponse},
    },
    proxy::{ProxySnapshot, is_local_bypass_host},
    store::ResolvedCallTarget,
};

const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
const HTTP_READ_TIMEOUT: Duration = Duration::from_mins(30);
const HTTP_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const PROXY_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const DECISION_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DECISION_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_DECISION_ERROR_BYTES: usize = 64 * 1024;
/// A probe that has no connection by then says so, as Magpie's
/// `connectWait` does: a dead host costs one wait, not one per probe.
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether a client talks through the environment/OS proxy or straight at the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Proxied,
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientKind {
    Standard,
    Probe,
}

#[derive(Default)]
struct ClientCache {
    snapshot: ProxySnapshot,
    checked_at: Option<Instant>,
    proxied: Option<reqwest::Client>,
    probe_proxied: Option<reqwest::Client>,
    direct: Option<reqwest::Client>,
    probe_direct: Option<reqwest::Client>,
    #[cfg(test)]
    proxied_builds: usize,
}

pub(super) struct HttpClients {
    cache: RwLock<ClientCache>,
    detector: Box<dyn Fn() -> ProxySnapshot + Send + Sync>,
    refresh_interval: Duration,
}

impl Default for HttpClients {
    fn default() -> Self {
        Self {
            cache: RwLock::new(ClientCache::default()),
            detector: Box::new(ProxySnapshot::detect),
            refresh_interval: PROXY_REFRESH_INTERVAL,
        }
    }
}

impl HttpClients {
    #[cfg(test)]
    fn with_detector(
        detector: impl Fn() -> ProxySnapshot + Send + Sync + 'static,
        refresh_interval: Duration,
    ) -> Self {
        Self {
            cache: RwLock::new(ClientCache::default()),
            detector: Box::new(detector),
            refresh_interval,
        }
    }

    pub(super) fn client_for(&self, url: &Url) -> Result<reqwest::Client> {
        let route = if is_local_bypass_host(url) {
            Route::Direct
        } else {
            Route::Proxied
        };
        self.get_or_build(route, ClientKind::Standard)
    }

    /// The client protocol detection probes with: the same proxy policy as
    /// `client_for`, but a probe's own, shorter connection bound.
    pub(super) fn probe_client_for(&self, url: &Url) -> Result<reqwest::Client> {
        let route = if is_local_bypass_host(url) {
            Route::Direct
        } else {
            Route::Proxied
        };
        self.get_or_build(route, ClientKind::Probe)
    }

    fn get_or_build(&self, route: Route, kind: ClientKind) -> Result<reqwest::Client> {
        {
            let guard = self.cache.read();
            match route {
                Route::Direct => {
                    let cached = match kind {
                        ClientKind::Standard => guard.direct.as_ref(),
                        ClientKind::Probe => guard.probe_direct.as_ref(),
                    };
                    if let Some(client) = cached {
                        return Ok(client.clone());
                    }
                }
                Route::Proxied => {
                    let fresh = guard
                        .checked_at
                        .is_some_and(|checked| checked.elapsed() < self.refresh_interval);
                    if fresh {
                        let cached = match kind {
                            ClientKind::Standard => guard.proxied.as_ref(),
                            ClientKind::Probe => guard.probe_proxied.as_ref(),
                        };
                        if let Some(client) = cached {
                            return Ok(client.clone());
                        }
                    }
                }
            }
        }

        let mut guard = self.cache.write();
        match route {
            Route::Direct => {
                let slot = match kind {
                    ClientKind::Standard => &mut guard.direct,
                    ClientKind::Probe => &mut guard.probe_direct,
                };
                if let Some(client) = slot.as_ref() {
                    return Ok(client.clone());
                }
                let built = build_http_client(route, kind, None)?;
                *slot = Some(built.clone());
                Ok(built)
            }
            Route::Proxied => {
                let needs_refresh = guard
                    .checked_at
                    .is_none_or(|checked| checked.elapsed() >= self.refresh_interval);
                if needs_refresh {
                    let next = (self.detector)();
                    if guard.checked_at.is_some() && next != guard.snapshot {
                        tracing::info!(
                            http = ?next.http,
                            https = ?next.https,
                            all = ?next.all,
                            "detected outbound proxy change; rebuilding provider HTTP clients"
                        );
                        guard.proxied = None;
                        guard.probe_proxied = None;
                    }
                    guard.snapshot = next;
                    guard.checked_at = Some(Instant::now());
                }
                let cached = match kind {
                    ClientKind::Standard => guard.proxied.as_ref(),
                    ClientKind::Probe => guard.probe_proxied.as_ref(),
                };
                if let Some(client) = cached {
                    return Ok(client.clone());
                }
                let built = build_http_client(route, kind, Some(&guard.snapshot))?;
                #[cfg(test)]
                {
                    guard.proxied_builds += 1;
                }
                match kind {
                    ClientKind::Standard => guard.proxied = Some(built.clone()),
                    ClientKind::Probe => guard.probe_proxied = Some(built.clone()),
                }
                Ok(built)
            }
        }
    }
}

fn build_http_client(
    route: Route,
    kind: ClientKind,
    proxy: Option<&ProxySnapshot>,
) -> Result<reqwest::Client> {
    let connect = match kind {
        ClientKind::Standard => HTTP_CONNECT_TIMEOUT,
        ClientKind::Probe => PROBE_CONNECT_TIMEOUT,
    };
    let builder = reqwest::Client::builder()
        .connect_timeout(connect)
        .tcp_keepalive(Some(HTTP_TCP_KEEPALIVE))
        .read_timeout(HTTP_READ_TIMEOUT)
        .pool_idle_timeout(HTTP_POOL_IDLE_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    let builder = match (route, proxy) {
        (Route::Proxied, Some(snapshot)) => snapshot.apply_to_builder(builder),
        _ => builder,
    };
    builder
        .build()
        .map_err(|error| Error::context("failed to build HTTP client".into(), error))
}

pub(crate) fn auth_headers(
    protocol: ProtocolKind,
    secret: &str,
    url: &Url,
) -> HashMap<String, String> {
    match protocol {
        ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses | ProtocolKind::SystemOne => {
            HashMap::from([("authorization".into(), format!("Bearer {secret}"))])
        }
        ProtocolKind::Anthropic => HashMap::from([("x-api-key".into(), secret.to_owned())]),
        ProtocolKind::Gemini => {
            let mut headers = HashMap::from([("x-goog-api-key".into(), secret.to_owned())]);
            let official = url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case("generativelanguage.googleapis.com"));
            if !official {
                headers.insert("authorization".into(), format!("Bearer {secret}"));
            }
            headers
        }
    }
}

pub(crate) fn resolve_endpoint(
    base_url: &str,
    protocol: ProtocolKind,
    model: &str,
) -> Result<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed)
        .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
    if protocol == ProtocolKind::Gemini {
        return resolve_gemini_endpoint(&parsed, model);
    }
    if protocol == ProtocolKind::SystemOne
        && (trimmed.ends_with("/systemone") || trimmed.ends_with("/decisions"))
    {
        return Ok(trimmed.to_owned());
    }
    let suffix = match protocol {
        ProtocolKind::OpenAiChat => "/chat/completions",
        ProtocolKind::OpenAiResponses => "/responses",
        ProtocolKind::Anthropic => "/messages",
        ProtocolKind::SystemOne => "/systemone",
        ProtocolKind::Gemini => unreachable!("Gemini returned above"),
    };
    if trimmed.ends_with(suffix) {
        return Ok(trimmed.to_owned());
    }
    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() {
        Ok(format!("{trimmed}/v1{suffix}"))
    } else {
        Ok(format!("{trimmed}{suffix}"))
    }
}

fn resolve_gemini_endpoint(parsed: &Url, model: &str) -> Result<String> {
    let model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    if model.is_empty() {
        return Err(Error::Config("Gemini model ID must not be empty".into()));
    }
    let mut url = parsed.clone();
    let path = parsed.path().trim_end_matches('/').to_owned();
    if path.ends_with(":generateContent") {
        url.set_path(&format!(
            "{}:streamGenerateContent",
            path.strip_suffix(":generateContent").unwrap_or(&path)
        ));
    } else if path.ends_with(":streamGenerateContent") {
        // A complete endpoint already names its model and operation.
        url.set_path(&path);
    } else if path.contains("/models/") && !path.ends_with("/models") {
        url.set_path(&format!("{path}:streamGenerateContent"));
    } else {
        let versioned =
            path.ends_with("/v1beta") || path.ends_with("/v1") || path.ends_with("/v1alpha");
        let models = path.ends_with("/models");
        let resource = format!("{model}:streamGenerateContent");
        url.set_path(&path);
        let mut segments = url.path_segments_mut().map_err(|()| {
            Error::Config("Gemini provider base URL cannot contain path segments".into())
        })?;
        segments.pop_if_empty();
        if !versioned && !models {
            segments.push("v1beta").push("models");
        } else if versioned {
            segments.push("models");
        }
        segments.push(&resource);
    }
    let query = normalize_gemini_stream_query(url.query());
    url.set_query(Some(&query));
    Ok(url.into())
}

fn normalize_gemini_stream_query(query: Option<&str>) -> String {
    let mut kept = Vec::new();
    let mut has_alt = false;
    for entry in query.unwrap_or_default().split('&') {
        if entry.is_empty() {
            continue;
        }
        if url::form_urlencoded::parse(entry.as_bytes())
            .next()
            .is_some_and(|(name, _)| name == "alt")
        {
            if !has_alt {
                kept.push("alt=sse");
                has_alt = true;
            }
        } else {
            kept.push(entry);
        }
    }
    if !has_alt {
        kept.push("alt=sse");
    }
    kept.join("&")
}

fn resolve_gemini_models_url(parsed: &Url) -> String {
    let path = parsed.path().trim_end_matches('/');
    let root = match path.split_once("/models/") {
        Some((prefix, _)) => prefix,
        None => path.strip_suffix("/models").unwrap_or(path),
    };
    let root = root
        .strip_suffix(":streamGenerateContent")
        .or_else(|| root.strip_suffix(":generateContent"))
        .unwrap_or(root);
    let versioned =
        root.ends_with("/v1beta") || root.ends_with("/v1") || root.ends_with("/v1alpha");
    let models_path = if versioned {
        format!("{root}/models")
    } else {
        format!("{root}/v1beta/models")
    };
    let mut url = parsed.clone();
    url.set_path(&models_path);
    url.set_query(None);
    url.into()
}

pub(crate) fn resolve_models_url(base_url: &str, protocol: ProtocolKind) -> Result<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed)
        .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
    if protocol == ProtocolKind::Gemini {
        return Ok(resolve_gemini_models_url(&parsed));
    }
    if trimmed.ends_with("/models") {
        return Ok(trimmed.to_owned());
    }
    for suffix in [
        "/chat/completions",
        "/responses",
        "/messages",
        "/systemone",
        "/decisions",
    ] {
        if let Some(prefix) = trimmed.strip_suffix(suffix) {
            return Ok(format!("{prefix}/models"));
        }
    }
    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() {
        Ok(format!("{trimmed}/v1/models"))
    } else {
        Ok(format!("{trimmed}/models"))
    }
}

const SESSION_ID_PLACEHOLDER: &str = "{{SessionId}}";

fn render_template_str(value: &str, session_id: &str) -> String {
    value.replace(SESSION_ID_PLACEHOLDER, session_id)
}

fn render_template_json(value: &Value, session_id: &str) -> Value {
    match value {
        Value::String(text) => Value::String(render_template_str(text, session_id)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| render_template_json(item, session_id))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(name, item)| (name.clone(), render_template_json(item, session_id)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn merge_model_extra_params(
    model_extra: Option<&Value>,
    invocation_extra: &Value,
    session_id: &str,
) -> Result<Value> {
    let mut merged = serde_json::Map::new();
    if let Some(extra) = model_extra
        && !extra.is_null()
    {
        let rendered = render_template_json(extra, session_id);
        let Some(object) = rendered.as_object() else {
            return Err(Error::Protocol(
                "model extra params must be an object".into(),
            ));
        };
        for (key, value) in object {
            merged.insert(key.clone(), value.clone());
        }
    }
    if !invocation_extra.is_null() {
        let rendered = render_template_json(invocation_extra, session_id);
        let Some(object) = rendered.as_object() else {
            return Err(Error::Protocol(
                "model extra params must be an object".into(),
            ));
        };
        for (key, value) in object {
            merged.insert(key.clone(), value.clone());
        }
    }
    Ok(Value::Object(merged))
}

pub(super) fn stream_target(
    http: Arc<HttpClients>,
    target: Result<ResolvedCallTarget>,
    mut invocation: ModelInvocation,
    cancellation: CancellationToken,
    recorder: Option<CallRecorder>,
) -> ProviderStream {
    Box::pin(async_stream::try_stream! {
        let target = target?;
        if let Some(recorder) = &recorder {
            recorder.set_price(target.price.clone());
        }
        let endpoint = resolve_endpoint(&target.base_url, target.protocol, &target.upstream_model_id)?;
        let url = Url::parse(&endpoint)
            .map_err(|error| Error::Config(format!("invalid provider endpoint URL: {error}")))?;
        let client = http.client_for(&url)?;
        if invocation.request.model.max_output_tokens.is_none() {
            invocation.request.model.max_output_tokens = target.max_output_tokens;
        }
        if invocation.request.model.context_window_tokens.is_none() {
            invocation.request.model.context_window_tokens = target.context_window;
        }
        invocation.request.model.extra_params = merge_model_extra_params(
            target.extra_params.as_ref(),
            &invocation.request.model.extra_params,
            &invocation.conversation_id,
        )?;
        if let Some(prompt) = target.system_prompt.as_deref() {
            let prompt = prompt.trim();
            let instructions = invocation.request.prompt.instructions.trim();
            invocation.request.prompt.instructions = if instructions.is_empty() {
                prompt.to_owned()
            } else if prompt.is_empty() {
                instructions.to_owned()
            } else {
                format!("{prompt}\n\n{instructions}")
            };
        }
        let mut headers = auth_headers(target.protocol, &target.secret, &url);
        for header in &target.headers {
            headers.insert(
                header.name.clone(),
                render_template_str(&header.value, &invocation.conversation_id),
            );
        }
        let prepared = adapters::prepare_stream_request(
            target.protocol,
            &target.upstream_model_id,
            &invocation,
            headers,
            target.call_id_policy,
        )?;
        let mut request = client.post(url);
        let mut redacted_headers = serde_json::Map::new();
        for (name, value) in &prepared.headers {
            request = request.header(name, value);
            if !is_sensitive_header(name) {
                redacted_headers.insert(name.clone(), Value::String(value.clone()));
            }
        }
        if let Some(recorder) = &recorder {
            let body_json: Value = serde_json::from_str(&prepared.body_text)
                .unwrap_or_else(|_| Value::String(prepared.body_text.clone()));
            recorder.request(Value::Object(redacted_headers), &body_json).await;
        }
        let builder = request.body(prepared.body_text);
        yield ModelEvent::Start {
            model_call_id: invocation.call_id.clone(),
        };
        let (sender, mut receiver) = mpsc::unbounded_channel::<Result<ModelEvent>>();
        let task_recorder = recorder.clone();
        let task_cancel = cancellation.clone();
        let handle = tokio::spawn(async move {
            let result = adapters::execute_stream(
                target.protocol,
                prepared.tool_names,
                builder,
                &task_cancel,
                task_recorder.as_ref(),
                |event| {
                    let _ = sender.send(Ok(event));
                },
            )
            .await;
            if let Err(error) = result {
                let _ = sender.send(Err(error));
            }
        });
        while let Some(item) = receiver.recv().await {
            yield item?;
        }
        let _ = handle.await;
    })
}

pub(super) async fn decide_target(
    http: Arc<HttpClients>,
    target: Result<ResolvedCallTarget>,
    mut request: DecisionRequest,
    cancellation: CancellationToken,
    recorder: Option<CallRecorder>,
) -> Result<DecisionResponse> {
    let target = target?;
    if let Some(recorder) = &recorder {
        recorder.set_price(target.price.clone());
    }
    if target.protocol != ProtocolKind::SystemOne {
        return Err(Error::Config(format!(
            "model '{}' is not configured for System One protocol",
            target.upstream_model_id
        )));
    }
    let endpoint = resolve_endpoint(&target.base_url, target.protocol, &target.upstream_model_id)?;
    let url = Url::parse(&endpoint)
        .map_err(|error| Error::Config(format!("invalid provider endpoint URL: {error}")))?;
    let client = http.client_for(&url)?;
    if let Some(prompt) = target.system_prompt.as_deref() {
        adapters::system_one::prepend_instructions(&mut request, prompt);
    }
    let mut body = adapters::system_one::build_body(&target.upstream_model_id, &request);
    if let Some(extra) = target.extra_params.as_ref().and_then(Value::as_object)
        && let Some(object) = body.as_object_mut()
    {
        for (name, value) in extra {
            if !matches!(name.as_str(), "model" | "state" | "questions") {
                object.insert(name.clone(), value.clone());
            }
        }
    }
    let body_text = serde_json::to_string(&body)?;

    let mut headers = HashMap::from([
        ("accept".into(), "application/json".into()),
        ("content-type".into(), "application/json".into()),
    ]);
    for (name, value) in auth_headers(target.protocol, &target.secret, &url) {
        headers.insert(name, value);
    }
    for header in &target.headers {
        headers.insert(header.name.clone(), header.value.clone());
    }

    let mut builder = client.post(url);
    let mut redacted_headers = serde_json::Map::new();
    for (name, value) in &headers {
        builder = builder.header(name, value);
        if !is_sensitive_header(name) {
            redacted_headers.insert(name.clone(), Value::String(value.clone()));
        }
    }
    if let Some(recorder) = &recorder {
        recorder
            .request(Value::Object(redacted_headers), &body)
            .await;
    }

    let mut response = tokio::select! {
        () = cancellation.cancelled() => return Err(Error::Cancelled),
        () = tokio::time::sleep(DECISION_REQUEST_TIMEOUT) => {
            return Err(Error::Provider(format!(
                "System One request timed out after {} seconds",
                DECISION_REQUEST_TIMEOUT.as_secs()
            )));
        }
        response = builder.body(body_text).send() => {
            response.map_err(|error| Error::Provider(format!("System One network request failed: {error}")))?
        }
    };
    let status = response.status().as_u16();
    if let Some(recorder) = &recorder {
        recorder.response_headers(status).await;
    }
    let bytes = read_decision_bytes(&mut response, &cancellation, recorder.as_ref()).await?;
    if !(200..300).contains(&status) {
        let end = bytes.len().min(MAX_DECISION_ERROR_BYTES);
        return Err(Error::HttpStatus {
            status,
            body: String::from_utf8_lossy(&bytes[..end]).into_owned(),
        });
    }
    let parsed = adapters::system_one::parse_response(&bytes)?;
    if let Some(usage) = parsed.usage
        && let Some(recorder) = &recorder
    {
        recorder.usage(usage).await;
    }
    Ok(parsed)
}

async fn read_decision_bytes(
    response: &mut reqwest::Response,
    cancellation: &CancellationToken,
    recorder: Option<&CallRecorder>,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let chunk = tokio::select! {
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            () = tokio::time::sleep(DECISION_REQUEST_TIMEOUT) => {
                return Err(Error::Provider("System One response timed out".into()));
            }
            chunk = response.chunk() => {
                chunk.map_err(|error| Error::Provider(format!("cannot read System One response: {error}")))?
            }
        };
        let Some(chunk) = chunk else { break };
        if body.len().saturating_add(chunk.len()) > MAX_DECISION_BODY_BYTES {
            return Err(Error::Provider(
                "System One response body exceeds 2 MiB limit".into(),
            ));
        }
        if let Some(recorder) = recorder {
            recorder.response_chunk(&chunk).await;
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{
            ContentPart, ModelInvocation, ModelRequest, ModelSpec, NativeWebSearch,
            ProjectedContent, ProjectedMessage, PromptSpec, Role,
        },
        providers::{
            AddModelInput, ModelHeader, ProviderStore, adapters::ProtocolKind,
            store::custom_model_id,
        },
    };
    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn resolves_protocol_endpoints_and_models_urls() {
        assert_eq!(
            resolve_endpoint("https://api.openai.com", ProtocolKind::OpenAiChat, "gpt-5").unwrap(),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint(
                "https://api.openai.com/v1",
                ProtocolKind::OpenAiResponses,
                "gpt-5"
            )
            .unwrap(),
            "https://api.openai.com/v1/responses"
        );
        assert_eq!(
            resolve_endpoint(
                "https://gateway.example/proxy",
                ProtocolKind::Anthropic,
                "claude"
            )
            .unwrap(),
            "https://gateway.example/proxy/messages"
        );
        assert_eq!(
            resolve_endpoint(
                "https://gateway.example/custom/chat/completions",
                ProtocolKind::OpenAiChat,
                "gpt-5",
            )
            .unwrap(),
            "https://gateway.example/custom/chat/completions"
        );
        assert_eq!(
            resolve_models_url("https://api.openai.com", ProtocolKind::OpenAiChat).unwrap(),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            resolve_models_url("https://api.openai.com/v1", ProtocolKind::OpenAiChat).unwrap(),
            "https://api.openai.com/v1/models"
        );
        assert_eq!(
            resolve_models_url(
                "https://api.anthropic.com/v1/messages",
                ProtocolKind::Anthropic
            )
            .unwrap(),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            resolve_endpoint(
                "https://openrouter.ai/api/v1",
                ProtocolKind::SystemOne,
                "model"
            )
            .unwrap(),
            "https://openrouter.ai/api/v1/systemone"
        );
        assert_eq!(
            resolve_endpoint(
                "https://openrouter.ai/api/alpha/decisions",
                ProtocolKind::SystemOne,
                "model",
            )
            .unwrap(),
            "https://openrouter.ai/api/alpha/decisions"
        );
        assert_eq!(
            resolve_endpoint("https://api.typesafe.ai", ProtocolKind::SystemOne, "model").unwrap(),
            "https://api.typesafe.ai/v1/systemone"
        );
        assert_eq!(
            resolve_models_url(
                "https://openrouter.ai/api/v1/systemone",
                ProtocolKind::SystemOne
            )
            .unwrap(),
            "https://openrouter.ai/api/v1/models"
        );
        assert_eq!(
            resolve_models_url(
                "https://openrouter.ai/api/alpha/decisions",
                ProtocolKind::SystemOne
            )
            .unwrap(),
            "https://openrouter.ai/api/alpha/models"
        );
    }

    #[test]
    fn resolves_gemini_endpoints_and_authentication() {
        let official = Url::parse("https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro:streamGenerateContent?alt=sse").unwrap();
        assert_eq!(
            resolve_endpoint(
                "https://generativelanguage.googleapis.com",
                ProtocolKind::Gemini,
                "models/gemini-3-pro",
            )
            .unwrap(),
            official.as_str()
        );
        assert_eq!(
            resolve_endpoint(
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent",
                ProtocolKind::Gemini,
                "gemini-3-pro",
            )
            .unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            resolve_endpoint(
                "https://relay.example/v1beta/models",
                ProtocolKind::Gemini,
                "gemini-3-flash"
            )
            .unwrap(),
            "https://relay.example/v1beta/models/gemini-3-flash:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            resolve_models_url(
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro:streamGenerateContent?alt=sse",
                ProtocolKind::Gemini,
            )
            .unwrap(),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
        let official_headers = auth_headers(ProtocolKind::Gemini, "secret", &official);
        assert_eq!(
            official_headers.get("x-goog-api-key").map(String::as_str),
            Some("secret")
        );
        assert!(!official_headers.contains_key("authorization"));
        let relay = Url::parse("https://relay.example/v1beta/models").unwrap();
        let relay_headers = auth_headers(ProtocolKind::Gemini, "secret", &relay);
        assert_eq!(
            relay_headers.get("authorization").map(String::as_str),
            Some("Bearer secret")
        );
    }

    #[test]
    fn normalizes_gemini_stream_endpoint_paths_and_queries() {
        let cases = [
            (
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent//?tag=a&alt=json&q=hello%20world&tag=b&fields=candidates(content/parts)#section-1",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?tag=a&alt=sse&q=hello%20world&tag=b&fields=candidates(content/parts)#section-1",
            ),
            (
                "https://relay.example/v1beta/models/gemini-2.5-pro:streamGenerateContent/?alt=json&alt=sse&%61lt=proto&k=a%2Fb&pretty#frag",
                "https://relay.example/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse&k=a%2Fb&pretty#frag",
            ),
            (
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse&key=k%2B1#top",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse&key=k%2B1#top",
            ),
            (
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent/?alt=sse&key=k1&alt=sse",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse&key=k1",
            ),
            (
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent/#frag",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse#frag",
            ),
            (
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent/?alt=json&x=1#frag",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse&x=1#frag",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(
                resolve_endpoint(input, ProtocolKind::Gemini, "gemini-3-pro").unwrap(),
                expected,
                "failed for input {input}"
            );
        }
    }

    async fn mock_sse_server(
        expected_path: &'static str,
        response_body: &'static str,
    ) -> (String, tokio::sync::oneshot::Receiver<(String, String)>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0_u8; 8192];
            let read = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..read]).into_owned();
            let first_line = req.lines().next().unwrap_or_default().to_owned();
            assert!(
                first_line.contains(expected_path),
                "unexpected path in {first_line}"
            );
            let _ = tx.send((first_line, req));
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
        });
        (format!("http://{addr}"), rx)
    }

    fn sample_invocation(full_model_id: &str) -> ModelInvocation {
        ModelInvocation {
            call_id: "call-1".into(),
            run_id: "run-1".into(),
            conversation_id: "conv-1".into(),
            provider_call_index: 0,
            request: ModelRequest {
                prompt: PromptSpec {
                    instructions: "Be concise".into(),
                    tools: Vec::new(),
                    web_search: NativeWebSearch::Disabled,
                },
                model: ModelSpec::new(full_model_id),
                history: vec![ProjectedMessage {
                    message_id: "m1".into(),
                    role: Role::User,
                    content: ProjectedContent::Parts(vec![ContentPart::Text { text: "hi".into() }]),
                }],
            },
        }
    }

    #[tokio::test]
    async fn streams_custom_provider_with_per_model_protocol_override() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\n\
                   event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                   event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n\
                   event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                   event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n\
                   event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let (origin, req_rx) = mock_sse_server("/v1/messages", sse).await;
        let (pid, _) = store
            .create_provider(
                "mixed",
                &origin,
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-custom-secret-1234"),
            )
            .unwrap();
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: "claude-sonnet-4-5".into(),
                    display_name: "Sonnet".into(),
                    protocol: Some(ProtocolKind::Anthropic),
                    images: true,
                    max_output_tokens: Some(4096),
                    ..AddModelInput::default()
                }],
            )
            .unwrap();

        let full_id = custom_model_id(&pid, "claude-sonnet-4-5");
        let events: Vec<_> = store
            .stream_model(sample_invocation(&full_id), CancellationToken::new(), None)
            .collect()
            .await;
        let texts: Vec<_> = events.into_iter().map(Result::unwrap).collect();
        assert!(matches!(texts[0], ModelEvent::Start { .. }));
        assert!(
            texts
                .iter()
                .any(|e| matches!(e, ModelEvent::TextDelta(t) if t == "hello"))
        );
        let (_line, raw_req) = req_rx.await.unwrap();
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("x-api-key: sk-custom-secret-1234")
        );
    }

    #[tokio::test]
    async fn streams_native_gemini_with_model_in_the_url() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let sse = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]}}]}\n\n\
                   data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"lookup\",\"args\":{\"q\":\"rust\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":2,\"totalTokenCount\":6}}\n\n";
        let (origin, req_rx) = mock_sse_server(
            "/v1beta/models/gemini-3-pro:streamGenerateContent?alt=sse",
            sse,
        )
        .await;
        let (pid, _) = store
            .create_provider(
                "gemini",
                &origin,
                ProtocolKind::Gemini,
                Some("k1"),
                Some("sk-gemini-secret"),
            )
            .unwrap();
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: "models/gemini-3-pro".into(),
                    ..AddModelInput::default()
                }],
            )
            .unwrap();
        let full_id = custom_model_id(&pid, "models/gemini-3-pro");
        let mut invocation = sample_invocation(&full_id);
        invocation.request.prompt.tools = vec![crate::model::ToolDefinition {
            name: "lookup".into(),
            description: String::new(),
            parameters: serde_json::json!({"type": "object"}),
        }];
        let events: Vec<ModelEvent> = store
            .stream_model(invocation, CancellationToken::new(), None)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ModelEvent::TextDelta(text) if text == "hello"))
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ModelEvent::ToolCallEnd { index: 0 }))
        );
        assert!(events.iter().any(|event| matches!(
            event,
            ModelEvent::Done(crate::provider::FinishReason::ToolUse)
        )));
        let (_line, raw_req) = req_rx.await.unwrap();
        let lower = raw_req.to_ascii_lowercase();
        assert!(
            lower.contains("x-goog-api-key: sk-gemini-secret"),
            "{raw_req}"
        );
        assert!(
            lower.contains("authorization: bearer sk-gemini-secret"),
            "{raw_req}"
        );
        let body = raw_req.split_once("\r\n\r\n").unwrap().1;
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert!(body.get("model").is_none());
        assert!(body.get("stream").is_none());
        assert_eq!(body["contents"][0]["parts"][0]["text"], "hi");
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["name"],
            "lookup"
        );
    }

    #[tokio::test]
    async fn model_settings_reach_the_upstream_request() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n\
                   data: [DONE]\n\n";
        let (origin, req_rx) = mock_sse_server("/v1/chat/completions", sse).await;
        let (pid, _) = store
            .create_provider(
                "headers",
                &origin,
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-custom-secret-1234"),
            )
            .unwrap();
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: "gpt-5".into(),
                    display_name: "GPT-5".into(),
                    system_prompt: Some("Extra rules".into()),
                    headers: vec![ModelHeader {
                        name: "x-model-header".into(),
                        value: "on".into(),
                    }],
                    ..AddModelInput::default()
                }],
            )
            .unwrap();

        let full_id = custom_model_id(&pid, "gpt-5");
        let events: Vec<_> = store
            .stream_model(sample_invocation(&full_id), CancellationToken::new(), None)
            .collect()
            .await;
        let texts: Vec<_> = events.into_iter().map(Result::unwrap).collect();
        assert!(
            texts
                .iter()
                .any(|e| matches!(e, ModelEvent::TextDelta(t) if t == "hello"))
        );
        let (_line, raw_req) = req_rx.await.unwrap();
        assert!(
            raw_req.to_ascii_lowercase().contains("x-model-header: on"),
            "{raw_req}"
        );
        assert!(raw_req.contains("Extra rules"), "{raw_req}");
        assert!(
            raw_req.find("Extra rules").unwrap() < raw_req.find("Be concise").unwrap(),
            "{raw_req}"
        );
    }

    #[tokio::test]
    async fn decides_system_one_request_with_headers_and_system_prompt() {
        use std::collections::BTreeMap;

        use crate::providers::adapters::system_one::{DecisionAnswer, DecisionQuestion};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0_u8; 16_384];
            let read = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..read]).into_owned();
            let _ = tx.send(req);
            let body = r#"{
                "model":"typesafe/jev-1.14",
                "answers":{
                    "verdict":{
                        "type":"choice",
                        "choice":"allow",
                        "probabilities":{"allow":0.97,"block":0.03},
                        "confidence":0.95
                    }
                },
                "usage":{"prompt_tokens":64,"completion_tokens":0}
            }"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let (pid, _) = store
            .create_provider(
                "openrouter",
                &format!("http://{addr}"),
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-or-secret"),
            )
            .unwrap();
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: "typesafe/jev-1.14".into(),
                    display_name: "Jev 1.14".into(),
                    protocol: Some(ProtocolKind::SystemOne),
                    system_prompt: Some("Follow policy".into()),
                    headers: vec![ModelHeader {
                        name: "x-title".into(),
                        value: "Cursor-BYOK-Next".into(),
                    }],
                    ..AddModelInput::default()
                }],
            )
            .unwrap();

        let full_id = custom_model_id(&pid, "typesafe/jev-1.14");
        let request = DecisionRequest {
            state: serde_json::json!({"command":"git status"}),
            questions: BTreeMap::from([(
                "verdict".to_owned(),
                DecisionQuestion::Choice {
                    instructions: "Allow or block?".to_owned(),
                    criteria: BTreeMap::from([
                        ("allow".to_owned(), "Safe".to_owned()),
                        ("block".to_owned(), "Unsafe".to_owned()),
                    ]),
                },
            )]),
        };
        let response = store
            .decide_model(&full_id, request, CancellationToken::new(), None)
            .await
            .unwrap();
        assert!(matches!(
            response.answers.get("verdict"),
            Some(DecisionAnswer::Choice { selected, .. }) if selected == "allow"
        ));
        assert_eq!(response.usage.and_then(|u| u.input_tokens), Some(64));
        let raw_req = rx.await.unwrap();
        assert!(raw_req.starts_with("POST /v1/systemone "), "{raw_req}");
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-or-secret"),
            "{raw_req}"
        );
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("x-title: cursor-byok-next"),
            "{raw_req}"
        );
        assert!(
            raw_req.contains("Follow policy\\n\\nAllow or block?"),
            "{raw_req}"
        );
    }

    async fn assert_call_id_roundtrip(
        store: &ProviderStore,
        provider_name: &str,
        model_id: &str,
        policy: crate::providers::CallIdPolicy,
        long_id: &str,
        expected_id: &str,
    ) {
        use crate::model::{ToolCallContent, ToolDefinition, ToolResultContent};

        let sse: &'static str = Box::leak(
            format!(
                "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"{long_id}\",\"function\":{{\"name\":\"lookup\",\"arguments\":\"{{}}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                 data: [DONE]\n\n"
            )
            .into_boxed_str(),
        );
        let (origin, rx) = mock_sse_server("/v1/chat/completions", sse).await;
        let (pid, _) = store
            .create_provider(
                provider_name,
                &origin,
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-test"),
            )
            .unwrap();
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: model_id.into(),
                    call_id_policy: policy,
                    ..AddModelInput::default()
                }],
            )
            .unwrap();

        let full_id = custom_model_id(&pid, model_id);
        let mut inv = sample_invocation(&full_id);
        inv.request.prompt.tools = vec![ToolDefinition {
            name: "lookup".into(),
            description: String::new(),
            parameters: serde_json::json!({ "type": "object" }),
        }];
        inv.request.history = vec![
            ProjectedMessage {
                message_id: "m1".into(),
                role: Role::Assistant,
                content: ProjectedContent::Assistant {
                    text: String::new(),
                    thinking: String::new(),
                    replay_state: None,
                    calls: vec![ToolCallContent {
                        index: 0,
                        call_id: long_id.to_owned(),
                        name: "lookup".into(),
                        arguments: serde_json::json!({}),
                        raw_arguments: None,
                    }],
                },
            },
            ProjectedMessage {
                message_id: "m2".into(),
                role: Role::Tool,
                content: ProjectedContent::ToolResult(ToolResultContent {
                    call_id: long_id.to_owned(),
                    name: "lookup".into(),
                    content: "ok".into(),
                    is_error: false,
                    provider_parts: Vec::new(),
                }),
            },
        ];

        let events = store
            .stream_model(inv, CancellationToken::new(), None)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            ModelEvent::ToolCallStart { call_id, .. } if call_id == long_id
        )));
        let (_line, raw_req) = rx.await.unwrap();
        assert!(raw_req.contains(expected_id), "{raw_req}");
        if expected_id != long_id {
            assert!(!raw_req.contains(long_id), "{raw_req}");
        }
    }

    #[tokio::test]
    async fn stream_model_respects_per_model_call_id_policy() {
        let long_id = format!("call_{}_thought_sig_{}", "a".repeat(48), "b".repeat(48));
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();

        assert_call_id_roundtrip(
            &store,
            "gemini-gw",
            "gemini-2.5-pro",
            crate::providers::CallIdPolicy::Preserve,
            &long_id,
            &long_id,
        )
        .await;
        assert_call_id_roundtrip(
            &store,
            "strict-gw",
            "gpt-4.1",
            crate::providers::CallIdPolicy::Truncate64,
            &long_id,
            &long_id[..64],
        )
        .await;
    }

    #[test]
    fn http_clients_detect_proxy_changes_after_refresh_interval() {
        let state = Arc::new(parking_lot::Mutex::new(ProxySnapshot::default()));
        let state_reader = Arc::clone(&state);
        let clients = HttpClients::with_detector(
            move || state_reader.lock().clone(),
            Duration::from_millis(20),
        );
        let remote = Url::parse("https://api.openai.com/v1/chat/completions").unwrap();
        let local = Url::parse("http://192.168.1.25:11434/v1/chat/completions").unwrap();

        let _ = clients.client_for(&local).unwrap();
        assert_eq!(
            clients.cache.read().proxied_builds,
            0,
            "RFC1918 local host must use direct client without building proxied client"
        );

        let _ = clients.client_for(&remote).unwrap();
        let _ = clients.client_for(&remote).unwrap();
        assert_eq!(
            clients.cache.read().proxied_builds,
            1,
            "proxied client must be reused within refresh interval"
        );

        // Toggle proxy mid-session (e.g. turning Clash on) and wait past refresh interval.
        state.lock().https = Some("http://127.0.0.1:7890".into());
        std::thread::sleep(Duration::from_millis(30));
        let _ = clients.client_for(&remote).unwrap();
        assert_eq!(
            clients.cache.read().proxied_builds,
            2,
            "changing OS/env proxy must trigger rebuilding the proxied client"
        );

        // Unchanged proxy after refresh interval must NOT rebuild.
        std::thread::sleep(Duration::from_millis(30));
        let _ = clients.client_for(&remote).unwrap();
        assert_eq!(
            clients.cache.read().proxied_builds,
            2,
            "unchanged proxy after refresh interval must reuse existing client"
        );
    }

    #[tokio::test]
    async fn streams_per_model_extra_params_and_renders_session_id_templates() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n\
                   data: [DONE]\n\n";
        let (origin, req_rx) = mock_sse_server("/v1/chat/completions", sse).await;
        let (pid, _) = store
            .create_provider(
                "templated",
                &origin,
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-template-secret"),
            )
            .unwrap();
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: "legacy-chat".into(),
                    display_name: "Legacy Chat".into(),
                    max_output_tokens: Some(4096),
                    ..AddModelInput::default()
                }],
            )
            .unwrap();
        let update: crate::providers::ModelUpdate = serde_json::from_value(serde_json::json!({
            "id": "legacy-chat",
            "displayName": "Legacy Chat",
            "maxOutputTokens": 4096,
            "headers": [
                { "name": "x-session-id", "value": "sess-{{SessionId}}" }
            ],
            "extraParams": {
                "max_tokens": 1024,
                "metadata": {
                    "session": "{{SessionId}}",
                    "tags": ["a-{{SessionId}}", 7]
                }
            }
        }))
        .unwrap();
        store.update_models(&pid, vec![update]).unwrap();

        let full_id = custom_model_id(&pid, "legacy-chat");
        let mut inv = sample_invocation(&full_id);
        inv.conversation_id = "conv-xyz-999".into();
        let events: Vec<_> = store
            .stream_model(inv, CancellationToken::new(), None)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ModelEvent::TextDelta(t) if t == "ok")),
            "expected streamed text delta"
        );
        let (_line, raw_req) = req_rx.await.unwrap();
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("x-session-id: sess-conv-xyz-999"),
            "expected rendered header in {raw_req}"
        );
        let body: serde_json::Value =
            serde_json::from_str(raw_req.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["max_tokens"], 1024);
        assert!(
            body.get("max_completion_tokens").is_none(),
            "legacy max_tokens in extra_params must suppress max_completion_tokens"
        );
        assert_eq!(body["metadata"]["session"], "conv-xyz-999");
        assert_eq!(body["metadata"]["tags"][0], "a-conv-xyz-999");
        assert_eq!(body["metadata"]["tags"][1], 7);
    }

    #[tokio::test]
    async fn anthropic_stream_snapshots_1h_cache_write_cost_into_call_store() {
        use crate::calls::{CallRecorder, CallStore, NewLlmCall};
        use crate::providers::ModelPrice;

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let calls = CallStore::at(dir.path().join("calls.db"));
        let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10000,\"cache_read_input_tokens\":20000,\"cache_creation_input_tokens\":30000,\"cache_creation\":{\"ephemeral_5m_input_tokens\":10000,\"ephemeral_1h_input_tokens\":20000}}}}\n\n\
                   event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                   event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n\
                   event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                   event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2000}}\n\n\
                   event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let (origin, _req_rx) = mock_sse_server("/v1/messages", sse).await;
        let (pid, _) = store
            .create_provider(
                "ant-billed",
                &origin,
                ProtocolKind::Anthropic,
                Some("k1"),
                Some("sk-ant-billed"),
            )
            .unwrap();
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: "claude-sonnet-4-5".into(),
                    price: Some(ModelPrice {
                        input: 3.0,
                        output: 15.0,
                        cache_read: 0.3,
                        cache_write: 3.75,
                        cache_write_1h: Some(6.0),
                        tiers: Vec::new(),
                    }),
                    ..AddModelInput::default()
                }],
            )
            .unwrap();

        let full_id = custom_model_id(&pid, "claude-sonnet-4-5");
        let recorder = CallRecorder::start(
            calls.clone(),
            NewLlmCall {
                call_id: "call-ant-1h".into(),
                run_id: "run-1".into(),
                conversation_id: "conv-1".into(),
                provider_call_index: 0,
                model_hash: full_id.clone(),
                provider_type: "custom".into(),
                provider_url: format!("custom://{pid}"),
                request_type: "custom".into(),
                request_url: format!("custom://{pid}"),
                model_id: "claude-sonnet-4-5".into(),
                display_name: "claude-sonnet-4-5".into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            },
        )
        .await;

        let mut stream = store.stream_model(
            sample_invocation(&full_id),
            CancellationToken::new(),
            Some(recorder.clone()),
        );
        while let Some(event) = stream.next().await {
            let event = event.unwrap();
            recorder.event(&event).await;
        }

        // 10k @ $3 ($0.03) + 2k @ $15 ($0.03) + 20k @ $0.3 ($0.006)
        // + 10k @ $3.75 ($0.0375) + 20k @ $6 ($0.12) = $0.2235.
        let saved = calls.llm_call("call-ant-1h").await.unwrap().unwrap();
        let cost = saved.estimated_cost_usd.expect("cost snapshot persisted");
        assert!((cost - 0.2235).abs() < 1e-9, "unexpected cost {cost}");
        let overview = calls.overview(None, None, &[], None).await;
        let overview_cost = overview
            .metrics
            .estimated_cost_usd
            .expect("overview cost aggregated");
        assert!(
            (overview_cost - 0.2235).abs() < 1e-9,
            "overview cost mismatch: {overview_cost}"
        );
    }

    #[tokio::test]
    async fn stream_target_delivers_all_events_past_4096_without_dropping_under_slow_consumer() {
        use std::fmt::Write as _;

        const DELTA_COUNT: usize = 5_000;
        let mut sse = String::with_capacity(DELTA_COUNT * 96 + 512);
        sse.push_str(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"\"}}]}}]}\n\n",
        );
        for _ in 0..DELTA_COUNT {
            let _ = writeln!(
                sse,
                "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"function\":{{\"arguments\":\"x\"}}}}]}}}}]}}\n"
            );
        }
        sse.push_str(
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5000,\"total_tokens\":5010}}\n\n\
             data: [DONE]\n\n",
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0_u8; 8192];
            let _ = socket.read(&mut buf).await.unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let store = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let (pid, _) = store
            .create_provider(
                "burst",
                &format!("http://{addr}"),
                ProtocolKind::OpenAiChat,
                Some("k1"),
                Some("sk-burst"),
            )
            .unwrap();
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: "gpt-5".into(),
                    ..AddModelInput::default()
                }],
            )
            .unwrap();

        let full_id = custom_model_id(&pid, "gpt-5");
        let mut stream =
            store.stream_model(sample_invocation(&full_id), CancellationToken::new(), None);
        // Pull Start to spawn the SSE reader task, then pause so the producer
        // pushes all 5,000+ events before the consumer drains the channel.
        let first = stream.next().await.unwrap().unwrap();
        assert!(
            matches!(first, ModelEvent::Start { .. }),
            "expected Start event first, got {first:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;

        let mut arg_deltas = 0_usize;
        let mut saw_usage = false;
        let mut saw_done = false;
        while let Some(event) = stream.next().await {
            match event.unwrap() {
                ModelEvent::ToolCallArgumentsDelta { delta, .. } => {
                    arg_deltas += delta.len();
                }
                ModelEvent::Usage(usage) => {
                    assert_eq!(usage.output_tokens, Some(5_000));
                    saw_usage = true;
                }
                ModelEvent::Done(crate::provider::FinishReason::ToolUse) => {
                    saw_done = true;
                }
                _ => {}
            }
        }
        assert_eq!(
            arg_deltas, DELTA_COUNT,
            "slow consumer must receive every ToolCallArgumentsDelta without drops"
        );
        assert!(saw_usage, "Usage event must never be silently dropped");
        assert!(saw_done, "Done event must never be silently dropped");
    }
}
