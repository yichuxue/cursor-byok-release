//! Routes model requests to configured built-in model providers.
use std::{sync::Arc, time::Duration};

use async_stream::try_stream;
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::{
    config::{ProviderConfig, ProviderKind},
    model::{ModelConfig, ModelInvocation, NewLlmCall, ProviderType},
    store::{ModelBinding, Store},
    Error, Result,
};

use super::{
    AnthropicProvider, CallRecorder, CallScope, GeminiProvider, OpenAiChatProvider,
    OpenAiResponsesProvider, Provider, ProviderStream,
};

#[derive(Clone)]
pub struct ProviderRouter {
    binding: Option<Arc<ModelBinding>>,
    store: Store,
    clients: crate::network::NetworkClients,
    request_timeout: Duration,
    stream_idle_timeout: Duration,
}

impl ProviderRouter {
    pub fn new(
        store: Store,
        clients: crate::network::NetworkClients,
        request_timeout: Duration,
        stream_idle_timeout: Duration,
    ) -> Self {
        Self {
            binding: None,
            store,
            clients,
            request_timeout,
            stream_idle_timeout,
        }
    }
}

impl Provider for ProviderRouter {
    fn bind_model(&self, model: ModelBinding) -> Option<Arc<dyn Provider>> {
        Some(Arc::new(Self {
            binding: Some(Arc::new(model)),
            ..self.clone()
        }))
    }

    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream {
        self.stream_in_scope(invocation, cancellation, CallScope::default())
    }

    fn stream_in_scope(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
        scope: CallScope,
    ) -> ProviderStream {
        let store = self.store.clone();
        let clients = self.clients.clone();
        let request_timeout = self.request_timeout;
        let stream_idle_timeout = self.stream_idle_timeout;
        let binding = self.binding.clone();
        Box::pin(try_stream! {
            let selected = invocation.request.model.model_id.clone();
            if binding.as_ref().is_some_and(|model| model.config.model_hash != selected) {
                Err(Error::Protocol("Model differs from the bound destination".into()))?;
            }
            let mut routed = invocation;
            let binding = match binding {
                Some(binding) => binding,
                None => Arc::new(store.model_binding(&selected).await?.ok_or(Error::ModelRevoked)?),
            };
            let model = &binding.config;
            let provider_type = model.provider_type();
            let request_url = model.request_url()?;
            apply_request_options(model, &mut routed)?;
            model.configure(&mut routed.request.model);
            routed.request.model.model_id = model.model_id.clone();
            let call = new_call(&routed, &model.model_hash, &model.display_name, provider_type, &request_url, &model.model_id);
            let (recorder, api_key) = scope.start_model(&store, call, &binding, &cancellation).await?;
            let prepared = tokio::select! {
                biased;
                _ = cancellation.cancelled() => Err(Error::Cancelled),
                error = recorder.revocation() => Err(error),
                result = prepare_provider(
                    model, api_key, request_url, &routed.conversation_id,
                    routed.client_user_agent.as_deref(), &clients,
                    request_timeout, &recorder,
                ) => result,
            };
            let provider = match prepared {
                Ok(provider) => provider,
                Err(error) => {
                    let error = if recorder.redacts_provider_errors() { redacted_provider_error(error, request_timeout) } else { error };
                    recorder.failed(&error).await?;
                    Err(error)?
                }
            };
            let mut stream = provider.stream(routed, cancellation.clone());

            let stream_started = std::time::Instant::now();
            tracing::debug!(
                model = %selected,
                request_timeout_ms = request_timeout.as_millis() as u64,
                stream_idle_timeout_ms = stream_idle_timeout.as_millis() as u64,
                "provider stream created"
            );
            let mut last_event_time = std::time::Instant::now();
            let mut event_count: u64 = 0;
            loop {
                let next = tokio::select! {
                    biased;
                    error = recorder.revocation() => Ok(Some(Err(error))),
                    result = next_provider_event(&mut stream, stream_idle_timeout) => result,
                };
                let event = match next {
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(_) => {
                        drop(stream);
                        let elapsed_ms = stream_started.elapsed().as_millis() as u64;
                        let error = stream_idle_timeout_error(stream_idle_timeout);
                        tracing::warn!(
                            error = %error,
                            elapsed_ms,
                            event_count,
                            idle_timeout_ms = stream_idle_timeout.as_millis() as u64,
                            "provider stream idle timeout"
                        );
                        scope.fail("timeout", &error.to_string()).await?;
                        Err(error)?;
                        return;
                    }
                };
                let now = std::time::Instant::now();
                let gap_ms = now.duration_since(last_event_time).as_millis() as u64;
                let elapsed_ms = now.duration_since(stream_started).as_millis() as u64;
                event_count += 1;
                match event {
                    Ok(event) => {
                        if gap_ms > 5000 {
                            tracing::debug!(
                                gap_ms,
                                elapsed_ms,
                                event = event_name(&event),
                                event_count,
                                "slow gap detected between provider events"
                            );
                        }
                        recorder.event(&event).await?;
                        last_event_time = now;
                        yield event;
                    }
                    Err(error) => {
                        let timed_out = matches!(&error, Error::Http(source) if source.is_timeout());
                        let error = if recorder.redacts_provider_errors() {
                            redacted_provider_error(error, request_timeout)
                        } else {
                            normalize_provider_stream_error(error, request_timeout)
                        };
                        tracing::debug!(
                            error = %error,
                            elapsed_ms,
                            gap_ms,
                            event_count,
                            "provider stream error"
                        );
                        if timed_out {
                            scope.fail("timeout", &error.to_string()).await?;
                        } else {
                            recorder.failed(&error).await?;
                        }
                        Err(error)?;
                    }
                }
            }
            finish_stream(&recorder, &cancellation).await?;
        })
    }
}

fn apply_request_options(model: &ModelConfig, invocation: &mut ModelInvocation) -> Result<()> {
    let configured_limit = model.configured_output_limit()?;
    let mut defaults = super::request_template::render_json_strings(
        model.extra_params(),
        &invocation.conversation_id,
    );
    let spec = &mut invocation.request.model;
    if spec.max_output_tokens.is_none() {
        spec.max_output_tokens = configured_limit;
    }
    let options = defaults
        .as_object_mut()
        .ok_or_else(|| Error::Config("model extra params must be an object".into()))?;
    let client = spec
        .extra_params
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("request options must be an object".into()))?;
    options.append(client);
    spec.extra_params = defaults;
    model.filter_overrides(spec);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn prepare_provider(
    model: &ModelConfig,
    api_key: String,
    request_url: String,
    conversation_id: &str,
    client_user_agent: Option<&str>,
    clients: &crate::network::NetworkClients,
    request_timeout: Duration,
    recorder: &CallRecorder,
) -> Result<Arc<dyn Provider>> {
    let mut headers = if model.custom_headers_enabled {
        custom_headers(&model.custom_headers, conversation_id)?
    } else {
        reqwest::header::HeaderMap::new()
    };
    if headers
        .get(reqwest::header::USER_AGENT)
        .is_some_and(|value| value.to_str().is_ok_and(|value| value.trim().is_empty()))
    {
        headers.remove(reqwest::header::USER_AGENT);
    }
    if !headers.contains_key(reqwest::header::USER_AGENT) {
        if let Some(value) = client_user_agent
            .map(str::trim)
            .filter(|value| {
                !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
            })
            .and_then(|value| reqwest::header::HeaderValue::from_str(value).ok())
        {
            headers.insert(reqwest::header::USER_AGENT, value);
        }
    }
    let config = ProviderConfig {
        kind: provider_kind(model.provider_type()),
        request_url,
        api_key,
        custom_headers: headers,
        max_output_tokens: model.max_output_tokens(),
        request_timeout,
        allowed_body_fields: None,
    };
    let client = clients.provider_client(request_timeout).await?;
    Ok(build_observed(config, recorder.clone(), client))
}

fn event_name(event: &super::ModelEvent) -> &'static str {
    match event {
        super::ModelEvent::Start { .. } => "Start",
        super::ModelEvent::TextStart => "TextStart",
        super::ModelEvent::TextDelta(_) => "TextDelta",
        super::ModelEvent::TextEnd => "TextEnd",
        super::ModelEvent::ThinkingStart => "ThinkingStart",
        super::ModelEvent::ThinkingDelta(_) => "ThinkingDelta",
        super::ModelEvent::ThinkingEnd => "ThinkingEnd",
        super::ModelEvent::ThinkingSignature(_) => "ThinkingSignature",
        super::ModelEvent::RedactedThinking(_) => "RedactedThinking",
        super::ModelEvent::ToolCallStart { .. } => "ToolCallStart",
        super::ModelEvent::ToolCallArgumentsDelta { .. } => "ToolCallArgsDelta",
        super::ModelEvent::ToolCallEnd { .. } => "ToolCallEnd",
        super::ModelEvent::ProviderReplayState(_) => "ReplayState",
        super::ModelEvent::Usage(_) => "Usage",
        super::ModelEvent::Done(_) => "Done",
    }
}

fn new_call(
    invocation: &ModelInvocation,
    model_hash: &str,
    display_name: &str,
    provider_type: ProviderType,
    request_url: &str,
    model_id: &str,
) -> NewLlmCall {
    NewLlmCall {
        call_id: invocation.call_id.clone(),
        run_id: invocation.run_id.clone(),
        conversation_id: invocation.conversation_id.clone(),
        provider_call_index: invocation.provider_call_index.min(i64::MAX as u64) as i64,
        selection_reason: invocation.selection_reason,
        model_hash: model_hash.into(),
        provider_type,
        provider_url: request_url.into(),
        request_type: provider_type,
        request_url: request_url.into(),
        model_id: model_id.into(),
        display_name: display_name.into(),
        reasoning_effort: None,
        fast: false,
        context_window_tokens: invocation.request.model.context_window_tokens,
        message_count: invocation.request.history.len(),
        tool_count: invocation.request.prompt.tools.len(),
        detailed: false,
    }
}

async fn finish_stream(recorder: &CallRecorder, cancellation: &CancellationToken) -> Result<()> {
    if recorder.is_finished() {
        return Ok(());
    }
    if cancellation.is_cancelled() {
        recorder.cancelled().await
    } else {
        let error = Error::Provider("provider stream ended without Done".into());
        recorder.failed(&error).await?;
        Err(error)
    }
}

fn provider_kind(provider_type: ProviderType) -> ProviderKind {
    match provider_type {
        ProviderType::OpenAiChat => ProviderKind::OpenAiChat,
        ProviderType::OpenAiResponses => ProviderKind::OpenAiResponses,
        ProviderType::Anthropic => ProviderKind::Anthropic,
        ProviderType::Gemini => ProviderKind::Gemini,
    }
}

async fn next_provider_event(
    stream: &mut ProviderStream,
    idle_timeout: Duration,
) -> std::result::Result<Option<Result<super::ModelEvent>>, tokio::time::error::Elapsed> {
    tokio::time::timeout(idle_timeout, stream.next()).await
}

fn stream_idle_timeout_error(idle_timeout: Duration) -> Error {
    Error::Provider(format!(
        "provider stream idle timeout: no events received for {} seconds ({} minutes)",
        idle_timeout.as_secs(),
        idle_timeout.as_secs() / 60
    ))
}

fn request_timeout_error(request_timeout: Duration) -> Error {
    Error::Provider(format!(
        "provider request timed out after {} seconds ({} minutes)",
        request_timeout.as_secs(),
        request_timeout.as_secs() / 60
    ))
}

fn redacted_provider_error(error: Error, request_timeout: Duration) -> Error {
    match error {
        Error::Cancelled | Error::ModelRevoked | Error::CredentialsUnavailable => error,
        Error::Http(source) if source.is_timeout() => request_timeout_error(request_timeout),
        Error::Http(source) => Error::Provider(match source.status() {
            Some(status) => format!("model request failed (HTTP {status})"),
            None => "provider transport failed".into(),
        }),
        Error::Config(_) => Error::Config("invalid model request configuration".into()),
        Error::Database(_) | Error::Store(_) => Error::Store("model request storage failed".into()),
        _ => Error::Provider("provider returned an invalid response".into()),
    }
}

fn normalize_provider_stream_error(error: Error, request_timeout: Duration) -> Error {
    match error {
        Error::Http(source) if source.is_timeout() => request_timeout_error(request_timeout),
        Error::Http(source) if source.is_body() => Error::Provider(format!(
            "provider stream transport failed while reading the response body: {}",
            root_error_message(&source)
        )),
        error => error,
    }
}

fn root_error_message(error: &(dyn std::error::Error + 'static)) -> String {
    let mut current = error;
    while let Some(source) = current.source() {
        current = source;
    }
    current.to_string()
}

pub(crate) fn custom_headers(
    value: &serde_json::Value,
    conversation_id: &str,
) -> Result<reqwest::header::HeaderMap> {
    let rendered = super::request_template::render_json_strings(value, conversation_id);
    let object = rendered
        .as_object()
        .ok_or_else(|| Error::Config("custom headers must be an object".into()))?;
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in object {
        if crate::model::is_sensitive_header(name) {
            continue;
        }
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| Error::Config("invalid custom header name".into()))?;
        let value = value
            .as_str()
            .ok_or_else(|| Error::Config("custom header values must be strings".into()))?;
        let value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|_| Error::Config("invalid custom header value".into()))?;
        headers.insert(name, value);
    }
    Ok(headers)
}

fn build_observed(
    config: ProviderConfig,
    recorder: CallRecorder,
    client: reqwest::Client,
) -> Arc<dyn Provider> {
    let recorder = Some(recorder);
    match config.kind {
        ProviderKind::OpenAiChat => {
            Arc::new(OpenAiChatProvider::new(client, config).with_recorder(recorder))
        }
        ProviderKind::OpenAiResponses => {
            Arc::new(OpenAiResponsesProvider::new(client, config).with_recorder(recorder))
        }
        ProviderKind::Anthropic => {
            Arc::new(AnthropicProvider::new(client, config).with_recorder(recorder))
        }
        ProviderKind::Gemini => {
            Arc::new(GeminiProvider::new(client, config).with_recorder(recorder))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_header_templates_cannot_override_the_selected_grant() {
        let template = serde_json::json!({
            "Authorization": "unused", "PROXY-AUTHORIZATION": "unused",
            "X-API-Key": "unused", "X-Goog-Api-Key": "unused", "api-key": "unused",
            "Cookie": "unused", "set-cookie": "unused", "x-project": "project"
        });
        let headers = custom_headers(&template, "fixture").unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers["x-project"], "project");
    }

    #[test]
    fn renders_cursor_conversation_id_in_custom_header_values() {
        let template = serde_json::json!({
            "x-opencode-session-id": "{{SessionId}}",
            "x-label": "cursor/{{SessionId}}"
        });

        let headers = custom_headers(&template, "cursor-conversation-id").unwrap();

        assert_eq!(
            headers.get("x-opencode-session-id").unwrap(),
            "cursor-conversation-id"
        );
        assert_eq!(
            headers.get("x-label").unwrap(),
            "cursor/cursor-conversation-id"
        );
        assert_eq!(template["x-opencode-session-id"], "{{SessionId}}");
    }

    #[tokio::test]
    async fn pending_provider_event_hits_the_idle_timeout() {
        let mut stream: ProviderStream = Box::pin(futures_util::stream::pending());

        let result = next_provider_event(&mut stream, Duration::from_millis(1)).await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn idle_timeout_releases_the_attempt_lock_before_finishing_the_call() {
        use crate::{
            model::{ModelRequest, ModelSpec, PromptSpec, SendState},
            network::NetworkClients,
        };

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let store = Store::connect(&format!("sqlite://{}", root.join("test.db").display()))
            .await
            .unwrap();
        store.set_detailed_logging(true).await.unwrap();
        let input = serde_json::from_value(serde_json::json!({
            "type": "openai", "model_id": "test", "display_name": "Test", "tooltip_data": "Test",
            "base_url": "http://127.0.0.1:0", "api_key": "fixture", "openai_endpoint": "/v1/chat/completions"
        }))
        .unwrap();
        let model = store.create_model(&input).await.unwrap();
        let clients = NetworkClients::new(store.clone());
        let request_timeout = Duration::from_secs(10);
        clients.provider_client(request_timeout).await.unwrap();
        let router = ProviderRouter::new(
            store.clone(),
            clients,
            request_timeout,
            Duration::from_millis(50),
        );
        let invocation = crate::calls::model_test(ModelRequest {
            model: ModelSpec::new(model.model_hash),
            prompt: PromptSpec {
                instructions: "test".into(),
                tools: Vec::new(),
            },
            history: Vec::new(),
        });
        let call_id = invocation.call_id.clone();
        let mut changes = store.call_changes.subscribe();
        let mut stream = router.stream(invocation, CancellationToken::new());
        let block_request_write = async {
            changes.changed().await.unwrap();
            let _write = store.writes.lock().await;
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        let (_, event) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(biased; block_request_write, stream.next())
        })
        .await
        .expect("idle timeout waited on the supplier's own attempt lock");
        let error = event.unwrap().unwrap_err();
        assert!(matches!(error, Error::Provider(message) if message.contains("idle timeout")));
        let call = store.llm_call(&call_id).await.unwrap().unwrap();
        assert_eq!(call.status, "error");
        assert_eq!(call.error_kind.as_deref(), Some("timeout"));
        assert_eq!(call.send_state, SendState::FailedBeforeSend);
        assert!(call.request_started_at_ms.is_none());
        assert!(store.llm_call_request(&call_id).await.unwrap().is_none());
    }

    #[test]
    fn timeout_errors_state_the_boundary_and_duration() {
        let Error::Provider(idle) = stream_idle_timeout_error(Duration::from_secs(30 * 60)) else {
            panic!("idle timeout must be a provider error");
        };
        assert_eq!(
            idle,
            "provider stream idle timeout: no events received for 1800 seconds (30 minutes)"
        );

        let Error::Provider(request) = request_timeout_error(Duration::from_secs(60 * 60)) else {
            panic!("request timeout must be a provider error");
        };
        assert_eq!(
            request,
            "provider request timed out after 3600 seconds (60 minutes)"
        );
    }

    #[tokio::test]
    async fn provider_router_user_agent_precedence_custom_over_client_over_default() {
        use axum::{http::HeaderMap, routing::post, Router};
        use tokio::sync::Mutex;

        use crate::{
            model::{ModelRequest, ModelSpec, PromptSpec},
            network::NetworkClients,
        };

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let captured = captured.clone();
                async move {
                    captured.lock().await.push(
                        headers
                            .get(reqwest::header::USER_AGENT)
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or("")
                            .to_owned(),
                    );
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("ua.db").display()
        ))
        .await
        .unwrap();
        let base_url = format!("http://{address}/v1");
        let plain = store
            .create_model(
                &serde_json::from_value(serde_json::json!({
                    "type": "openai", "model_id": "m1", "display_name": "M1", "tooltip_data": "M1",
                    "base_url": base_url, "api_key": "fixture", "openai_endpoint": "/v1/chat/completions"
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let custom = store
            .create_model(
                &serde_json::from_value(serde_json::json!({
                    "type": "openai", "model_id": "m2", "display_name": "M2", "tooltip_data": "M2",
                    "base_url": base_url, "api_key": "fixture", "openai_endpoint": "/v1/chat/completions",
                    "custom_headers_enabled": true, "custom_headers": {"User-Agent": "custom/9.9"}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let clients = NetworkClients::new(store.clone());
        let router = ProviderRouter::new(
            store,
            clients,
            Duration::from_secs(10),
            Duration::from_secs(10),
        );

        let run = |model_hash: String, client_ua: Option<&str>| {
            let router = router.clone();
            let client_ua = client_ua.map(str::to_owned);
            async move {
                let mut invocation = crate::calls::model_test(ModelRequest {
                    model: ModelSpec::new(model_hash),
                    prompt: PromptSpec {
                        instructions: "test".into(),
                        tools: Vec::new(),
                    },
                    history: Vec::new(),
                });
                invocation.client_user_agent = client_ua;
                let mut stream = router.stream(invocation, CancellationToken::new());
                while let Some(event) = stream.next().await {
                    event.unwrap();
                }
            }
        };

        run(plain.model_hash.clone(), None).await;
        run(plain.model_hash.clone(), Some("Cursor/1.2.3")).await;
        run(custom.model_hash.clone(), Some("Cursor/1.2.3")).await;

        server.abort();
        let seen = seen.lock().await;
        assert_eq!(
            *seen,
            vec![
                concat!("cursor-byok/", env!("CARGO_PKG_VERSION")).to_owned(),
                "Cursor/1.2.3".to_owned(),
                "custom/9.9".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn empty_or_whitespace_custom_user_agent_falls_back_to_client_or_default() {
        use axum::{http::HeaderMap, routing::post, Router};
        use tokio::sync::Mutex;

        use crate::{
            model::{ModelRequest, ModelSpec, PromptSpec},
            network::NetworkClients,
        };

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let captured = captured.clone();
                async move {
                    captured.lock().await.push(
                        headers
                            .get(reqwest::header::USER_AGENT)
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or("")
                            .to_owned(),
                    );
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("blank-ua.db").display()
        ))
        .await
        .unwrap();
        let base_url = format!("http://{address}/v1");
        let empty = store
            .create_model(
                &serde_json::from_value(serde_json::json!({
                    "type": "openai", "model_id": "m-empty", "display_name": "Empty", "tooltip_data": "Empty",
                    "base_url": base_url, "api_key": "fixture", "openai_endpoint": "/v1/chat/completions",
                    "custom_headers_enabled": true, "custom_headers": {"User-Agent": ""}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let whitespace = store
            .create_model(
                &serde_json::from_value(serde_json::json!({
                    "type": "openai", "model_id": "m-ws", "display_name": "Whitespace", "tooltip_data": "Whitespace",
                    "base_url": base_url, "api_key": "fixture", "openai_endpoint": "/v1/chat/completions",
                    "custom_headers_enabled": true, "custom_headers": {"user-agent": "   "}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let clients = NetworkClients::new(store.clone());
        let router = ProviderRouter::new(
            store,
            clients,
            Duration::from_secs(10),
            Duration::from_secs(10),
        );

        let run = |model_hash: String, client_ua: Option<&str>| {
            let router = router.clone();
            let client_ua = client_ua.map(str::to_owned);
            async move {
                let mut invocation = crate::calls::model_test(ModelRequest {
                    model: ModelSpec::new(model_hash),
                    prompt: PromptSpec {
                        instructions: "test".into(),
                        tools: Vec::new(),
                    },
                    history: Vec::new(),
                });
                invocation.client_user_agent = client_ua;
                let mut stream = router.stream(invocation, CancellationToken::new());
                while let Some(event) = stream.next().await {
                    event.unwrap();
                }
            }
        };

        run(empty.model_hash.clone(), None).await;
        run(empty.model_hash.clone(), Some("Cursor/1.2.3")).await;
        run(whitespace.model_hash.clone(), None).await;
        run(whitespace.model_hash.clone(), Some("Cursor/1.2.3")).await;

        server.abort();
        let seen = seen.lock().await;
        let default_ua = concat!("cursor-byok/", env!("CARGO_PKG_VERSION")).to_owned();
        assert_eq!(
            *seen,
            vec![
                default_ua.clone(),
                "Cursor/1.2.3".to_owned(),
                default_ua,
                "Cursor/1.2.3".to_owned(),
            ]
        );
    }
}
