use std::{
    fmt::Write,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{extract::Request, http::header::CONTENT_TYPE, routing::post, Json, Router};
use serde_json::{json, Value};
use tokio::{net::TcpListener, time::timeout};
use tokio_util::sync::CancellationToken;

use crate::{
    app::DesktopGateway,
    control::{ModelTestKind, ModelTestReceipt},
    model::{
        ChannelInput, LlmCallSummary, ProviderType, SelectionReason, SendState,
        OPENAI_CHAT_ENDPOINT, OPENAI_RESPONSES_ENDPOINT,
    },
    store::Credentials,
};

mod images;

fn check_declaration(protocol: ProviderType, body: &Value) {
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    let tool = &tools[0];
    let (declaration, schema) = match protocol {
        ProviderType::OpenAiChat => {
            assert_eq!(tool["type"], "function");
            (&tool["function"], "parameters")
        }
        ProviderType::OpenAiResponses => {
            assert_eq!(tool["type"], "function");
            (tool, "parameters")
        }
        ProviderType::Anthropic => (tool, "input_schema"),
        ProviderType::Gemini => {
            let functions = tool["functionDeclarations"].as_array().unwrap();
            assert_eq!(functions.len(), 1);
            (&functions[0], "parametersJsonSchema")
        }
    };
    assert_eq!(declaration["name"], "byok_probe");
    let parameters = &declaration[schema];
    assert_eq!(parameters["type"], "object");
    assert_eq!(parameters["properties"]["value"]["type"], "integer");
    assert_eq!(parameters["required"], json!(["value"]));
}

async fn check_probe(protocol: ProviderType, endpoint: &str, events: &[Value]) {
    let events = events.to_vec();
    let (receipt, call) = run_probe(protocol, endpoint, ModelTestKind::Tool, move |body| {
        check_declaration(protocol, body);
        events
    })
    .await;
    let result = receipt.result.unwrap();
    assert!(receipt.call_id.starts_with("model-test-tool-"));
    assert!(!result.tokens_estimated);
    assert_eq!(result.output_tokens, 5);
    assert!(result.first_valid_response_ms.is_some());
    assert_eq!(call.tool_count, 1);
    assert_eq!(call.status, "completed");
    assert_eq!(call.finish_reason.as_deref(), Some("tool_use"));
    assert!(call.first_valid_response_at_ms.is_some());
    assert!(call.first_text_at_ms.is_none());
}

async fn run_probe(
    protocol: ProviderType,
    endpoint: &str,
    kind: ModelTestKind,
    respond: impl FnOnce(&Value) -> Vec<Value> + Clone + Send + Sync + 'static,
) -> (ModelTestReceipt, LlmCallSummary) {
    let sends = Arc::new(AtomicUsize::new(0));
    let counter = sends.clone();
    let supplier = Router::new()
        .route(
            endpoint,
            post(move |Json(body): Json<Value>| async move {
                let mut stream = String::new();
                for event in respond(&body) {
                    write!(stream, "data: {event}\n\n").unwrap();
                }
                if protocol == ProviderType::OpenAiChat {
                    stream.push_str("data: [DONE]\n\n");
                }
                ([(CONTENT_TYPE, "text/event-stream")], stream)
            }),
        )
        .layer(axum::middleware::map_request(move |request: Request| {
            counter.fetch_add(1, Ordering::SeqCst);
            std::future::ready(request)
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, supplier).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        Credentials::fixture(),
    )
    .await
    .unwrap();
    let control = gateway.control();
    if kind == ModelTestKind::Image {
        control.store.set_detailed_logging(true).await.unwrap();
    }
    control
        .save_channel(
            ChannelInput {
                id: None,
                name: "Local".into(),
                protocol,
                base_url,
                use_full_url: false,
                api_key: "unused".into(),
            },
            &["probe-model".into()],
        )
        .await
        .unwrap();
    let model = control.channel_catalog().await.unwrap().1.remove(0);
    assert_eq!(sends.load(Ordering::SeqCst), 0);
    assert!(control.calls(1).await.unwrap().is_empty());
    let receipt = timeout(
        Duration::from_secs(10),
        control.test_confirmed_model(
            &model.model_hash,
            &model.test_version,
            model.origin.as_deref().unwrap(),
            false,
            kind,
            CancellationToken::new(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let mut records = control.calls(2).await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].route, "model_test");
    let call = records.remove(0).call;
    assert_eq!(call.call_id, receipt.call_id);
    assert_eq!(call.model_hash.as_ref(), Some(&model.model_hash));
    assert_eq!(call.selection_reason, Some(SelectionReason::TestTarget));
    assert_eq!(call.model_id, "probe-model");
    assert_eq!(call.message_count, 1);
    assert_eq!(call.http_status, Some(200));
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert!(call.finished_at_ms.is_some());
    if kind == ModelTestKind::Image {
        assert!(control.store.detailed_logging().await.unwrap());
        assert!(!call.detailed);
        let detail = control.call(&receipt.call_id).await.unwrap();
        assert!(detail.request.is_none());
        assert!(detail.response_chunks.is_empty());
        assert!(detail.cursor_trace.is_none());
    }
    let usage = (call.input_tokens, call.output_tokens, call.total_tokens);
    assert_eq!(usage, (Some(17), Some(5), Some(22)));
    let attempts = control.call_attempts(&receipt.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.protocol, protocol.as_str());
    assert_eq!(attempt.attempt_index, 1);
    assert_eq!(attempt.model_id, call.model_id);
    assert_eq!(attempt.http_status, call.http_status);
    assert_eq!(attempt.error_kind, call.error_kind);
    assert!(attempt.finished_at_ms.is_some());
    assert_eq!(attempt.send_state, SendState::ResponseReceived);
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.finish_reason, call.finish_reason);
    assert_eq!(
        (
            attempt.input_tokens,
            attempt.output_tokens,
            attempt.total_tokens
        ),
        usage
    );
    let rounds: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tool_rounds")
        .fetch_one(control.store.pool())
        .await
        .unwrap();
    assert_eq!(rounds, 0);
    assert!(!gateway.cursor_status().editor_inference_observed);
    gateway.close().await;
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    server.abort();
    (receipt, call)
}

#[tokio::test]
async fn chat_probe_assembles_argument_fragments() {
    check_probe(
        ProviderType::OpenAiChat,
        OPENAI_CHAT_ENDPOINT,
        &[
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","type":"function",
                "function":{"name":"byok_probe","arguments":"{\"value\":"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"42}"}}]},
                "finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":17,"completion_tokens":5,"total_tokens":22}}),
        ],
    )
    .await;
}

#[tokio::test]
async fn responses_probe_reconciles_the_final_snapshot() {
    check_probe(
        ProviderType::OpenAiResponses,
        OPENAI_RESPONSES_ENDPOINT,
        &[
            json!({"type":"response.output_item.added","output_index":0,"item":{
                "type":"function_call","id":"fc_1","call_id":"call-1","name":"byok_probe"}}),
            json!({"type":"response.function_call_arguments.delta","output_index":0,
                "item_id":"fc_1","delta":"{\"value\":"}),
            json!({"type":"response.completed","response":{"status":"completed","output":[{
                "type":"function_call","id":"fc_1","call_id":"call-1","name":"byok_probe",
                "arguments":"{\"value\":42}"}],"usage":{"input_tokens":17,"output_tokens":5,"total_tokens":22}}}),
        ],
    )
    .await;
}

#[tokio::test]
async fn anthropic_probe_merges_usage_across_tool_blocks() {
    check_probe(
        ProviderType::Anthropic,
        "/v1/messages",
        &[
            json!({"type":"message_start","message":{"usage":{"input_tokens":17,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{
                "type":"tool_use","id":"tool-1","name":"byok_probe","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{
                "type":"input_json_delta","partial_json":"{\"value\":42}"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}),
            json!({"type":"message_stop"}),
        ],
    )
    .await;
}

#[tokio::test]
async fn gemini_probe_accepts_a_signed_function_call_without_followup() {
    check_probe(
        ProviderType::Gemini,
        "/v1beta/models/probe-model:streamGenerateContent",
        &[
            json!({"candidates":[{"content":{"role":"model","parts":[{
                "functionCall":{"name":"byok_probe","args":{"value":42}},"thoughtSignature":"c2ln"}]},
                "finishReason":"STOP"}]}),
            json!({"usageMetadata":{"promptTokenCount":17,"candidatesTokenCount":5,
                "thoughtsTokenCount":0,"totalTokenCount":22}}),
        ],
    )
    .await;
}
