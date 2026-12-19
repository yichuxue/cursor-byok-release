use std::sync::Arc;

use axum::{body::to_bytes, http::header, routing::post, Router};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{complete, streamed, Output};
use crate::{
    api::byok::protocol::{self, Protocol},
    calls::{external::projected, usage::StreamUsage},
    model::{ProviderType, SendState},
    network::NetworkClients,
    provider::{native_usage, ModelEvent, Provider, ProviderRouter},
    store::Store,
    Config, Error,
};

mod blocks;
mod usage;

#[test]
fn overflowing_cached_context_keeps_only_the_reported_anthropic_input() {
    let mut stream = StreamUsage::default();
    let source = ProviderType::Anthropic;
    let raw = json!({"input_tokens":7,"output_tokens":2,"cache_creation_input_tokens":u64::MAX});
    stream.merge(source, native_usage(source, &raw));
    let report = stream.snapshot().unwrap();
    assert_eq!(report.context_input_tokens, None);
    assert_eq!(report.total_tokens, None);
    let mut output = Output::default();
    output
        .update(Protocol::Chat, ModelEvent::Usage(report))
        .unwrap();
    assert_eq!(
        output.usage_json(Protocol::Chat),
        json!({"prompt_tokens":null,"completion_tokens":2,"total_tokens":null})
    );
    assert_eq!(
        output.usage_json(Protocol::Responses),
        json!({"input_tokens":null,"output_tokens":2,"total_tokens":null})
    );
    assert_eq!(output.usage_json(Protocol::Messages), raw);
}

async fn check_messages_tool(first: &'static str, last: &'static str, expected: Option<Value>) {
    let (sent, mut requests) = mpsc::channel(2);
    let route = post(move || async move {
        sent.try_send(()).unwrap();
        let start = json!({"choices":[{"delta":{"tool_calls":[{
            "index":0,"id":"call-1","type":"function","function":{"name":"lookup","arguments":first}
        }]}}]});
        let end = json!({"choices":[{"delta":{"tool_calls":[{
            "index":0,"function":{"arguments":last}
        }]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":7,"completion_tokens":3}});
        (
            [(header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {start}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
        )
    });
    let router = Router::new().route("/v1/chat/completions", route);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let provider: Arc<dyn Provider> = Arc::new(ProviderRouter::new(
        store.clone(),
        NetworkClients::new(store.clone()),
        config.provider_request_timeout,
        config.provider_stream_idle_timeout,
    ));
    let input = serde_json::from_value(json!({
        "display_name":"Chat", "type":"openai", "model_id":"tools",
        "base_url":format!("http://{address}"), "openai_endpoint":"/v1/chat/completions",
        "api_key":"unused", "tooltip_data":"tools test"
    }))
    .unwrap();
    let model = store.create_model(&input).await.unwrap();
    for stream in [false, true] {
        let mut parsed = protocol::parse(
            Protocol::Messages,
            &json!({
                "model":"work/tools", "max_tokens":100, "stream":stream,
                "messages":[{"role":"user","content":"look up"}],
                "tools":[{"name":"lookup","input_schema":{"type":"object"}}]
            }),
        )
        .unwrap();
        parsed.request.model.model_id = model.model_hash.clone();
        let (id, call) = projected(provider.as_ref(), parsed.request, CancellationToken::new());
        if stream {
            let response = streamed(
                Protocol::Messages,
                call,
                id.clone(),
                parsed.public_model_id,
                Output::default(),
                false,
            );
            let bytes = to_bytes(response.into_body(), 65_536).await.unwrap();
            let body = std::str::from_utf8(&bytes).unwrap();
            if let Some(input) = &expected {
                assert!(!body.contains("event: error"));
                assert_eq!(body.matches("event: message_stop").count(), 1);
                let mut arguments = String::new();
                for data in body.lines().filter_map(|line| line.strip_prefix("data: ")) {
                    let event: Value = serde_json::from_str(data).unwrap();
                    if let Some(delta) = event["delta"]["partial_json"].as_str() {
                        arguments.push_str(delta);
                    }
                }
                assert_eq!(&serde_json::from_str::<Value>(&arguments).unwrap(), input);
            } else {
                assert_eq!(body.matches("event: error").count(), 1);
                assert!(!body.contains("event: message_stop"));
                assert!(!body.contains("event: message_delta"));
            }
        } else {
            let result = complete(
                Protocol::Messages,
                call,
                &id,
                &parsed.public_model_id,
                Output::default(),
            )
            .await;
            if let Some(input) = &expected {
                assert_eq!(&result.unwrap().0["content"][0]["input"], input);
            } else {
                assert!(matches!(result, Err(Error::Provider(_))));
            }
        }
        assert!(requests.try_recv().is_ok() && requests.is_empty());
        let call = store.llm_call(&id).await.unwrap().unwrap();
        let attempts = store.llm_call_attempts(&id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let status = if expected.is_some() {
            "completed"
        } else {
            "error"
        };
        assert_eq!(call.status, status);
        assert_eq!(
            call.finish_reason.as_deref(),
            expected.is_some().then_some("tool_use")
        );
        assert_eq!(
            call.error_kind.as_deref(),
            expected.is_none().then_some("provider")
        );
        assert!(!call
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("private"));
        assert_eq!(call.send_state, SendState::ResponseReceived);
        assert_eq!(call.total_tokens, Some(10));
        assert_eq!(attempts[0].status, call.status);
        assert_eq!(attempts[0].finish_reason, call.finish_reason);
        assert_eq!(attempts[0].error_kind, call.error_kind);
        assert_eq!(attempts[0].send_state, call.send_state);
        assert_eq!(attempts[0].total_tokens, call.total_tokens);
    }
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn messages_reject_invalid_or_non_object_tool_arguments_without_losing_usage() {
    check_messages_tool(r#"{"arg":"#, r#""private""#, None).await;
    check_messages_tool("[", r#""private"]"#, None).await;
}

#[tokio::test]
async fn messages_preserve_fragmented_tool_input_in_json_and_sse() {
    check_messages_tool(
        r#"{"arg":"#,
        r#"{"id":42}}"#,
        Some(json!({"arg":{"id":42}})),
    )
    .await;
}
