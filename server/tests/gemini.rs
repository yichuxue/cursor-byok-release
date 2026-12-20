#[path = "gemini/choice.rs"]
mod choice;
#[path = "gemini/failure_usage.rs"]
mod failure_usage;
#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "gemini/formats.rs"]
mod formats;
#[path = "gemini/images.rs"]
mod images;
#[path = "gemini/tools.rs"]
mod tools;
#[path = "gemini/usage.rs"]
mod usage;

use std::{collections::VecDeque, sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{header, HeaderMap, Request, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use cursor_server::{
    api::byok,
    config::ProviderConfig,
    model::{
        ModelConfigInput, ModelInvocation, ModelRequest, ModelSpec, ProjectedContent,
        ProjectedMessage, PromptSpec, Role, SendState,
    },
    network::NetworkClients,
    provider::{FinishReason, GeminiProvider, ModelEvent, Provider, ProviderRouter},
    store::{ExternalApiSettings, Store, TokenPricingSettings},
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

type Received = Arc<Mutex<Vec<(String, HeaderMap, Value)>>>;

const EXTERNAL_KEY: &str = "synthetic-external-key-0123456789";

async fn generate(
    State(received): State<Received>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    received.lock().await.push((uri.to_string(), headers, body));
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        concat!(
            "data: {\"modelVersion\":\"gemini-test-002\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" Gemini\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":3,\"thoughtsTokenCount\":2,\"totalTokenCount\":12,\"cachedContentTokenCount\":0}}\n\n"
        ),
    )
        .into_response()
}

fn input(base_url: &str) -> ModelConfigInput {
    serde_json::from_value(json!({
        "type":"gemini", "display_name":"Gemini", "group_name":"google",
        "base_url":base_url, "api_key":"synthetic-gemini-key", "tooltip_data":"text only",
        "model_id":"gemini-test"
    }))
    .unwrap()
}

async fn send(router: Router, path: &str, body: Value) -> (StatusCode, String) {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {EXTERNAL_KEY}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn gateway(base_url: &str) -> (Router, Store, tempfile::TempDir) {
    let (directory, store) = fixtures::temp_store().await;
    store.create_model(&input(base_url)).await.unwrap();
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: EXTERNAL_KEY.into(),
        })
        .await
        .unwrap();
    let provider = routed_provider(&store);
    let router = byok::router(store.clone(), provider, None, Default::default());
    (router, store, directory)
}

async fn configured_gateway(base: &str, stream: bool) -> (Router, Store, tempfile::TempDir) {
    let fixture = gateway(base).await;
    if !stream {
        let store = &fixture.1;
        let mut config = input(&format!("{base}/v1beta/models/gemini-test:generateContent"));
        config.use_full_url = true;
        let hash = store.models().await.unwrap()[0].model_hash.clone();
        store.update_model(&hash, &config, None).await.unwrap();
    }
    fixture
}

fn events(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

fn routed_provider(store: &Store) -> Arc<ProviderRouter> {
    Arc::new(ProviderRouter::new(
        store.clone(),
        NetworkClients::new(store.clone()),
        Duration::from_secs(5),
        Duration::from_secs(5),
    ))
}

fn text_requests() -> [(&'static str, Value); 3] {
    [
        (
            "chat/completions",
            json!({"messages":[{"role":"system","content":"Be concise"},{"role":"user","content":"hello"}]}),
        ),
        (
            "responses",
            json!({"instructions":"Be concise","input":"hello"}),
        ),
        (
            "messages",
            json!({"system":"Be concise","messages":[{"role":"user","content":"hello"}],"max_tokens":100}),
        ),
    ]
}

#[tokio::test]
async fn six_external_text_entries_share_gemini_calls_and_usage() {
    let received = Received::default();
    let upstream = Router::new()
        .route(
            "/v1beta/models/gemini-test:streamGenerateContent",
            post(generate),
        )
        .with_state(received.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let (router, store, _directory) = gateway(&base_url).await;
    store.set_detailed_logging(true).await.unwrap();
    for (path, request) in text_requests() {
        for stream in [false, true] {
            let mut body = request.clone();
            body["model"] = json!("google/gemini-test");
            body["stream"] = json!(stream);
            let (status, body) = send(router.clone(), &format!("/byok/v1/{path}"), body).await;
            assert_eq!(status, StatusCode::OK, "{path} stream={stream}: {body}");
            assert!(body.contains("Hello"), "{body}");
            assert!(body.contains("Gemini"), "{body}");
        }
    }
    let requests = received.lock().await;
    assert_eq!(requests.len(), 6);
    for (uri, headers, body) in requests.iter() {
        assert_eq!(
            uri,
            "/v1beta/models/gemini-test:streamGenerateContent?alt=sse"
        );
        assert_eq!(headers["x-goog-api-key"], "synthetic-gemini-key");
        assert!(!headers.contains_key(header::AUTHORIZATION));
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "Be concise");
        assert_eq!(body["contents"][0]["parts"][0]["text"], "hello");
    }
    drop(requests);
    let calls = store.llm_calls(100).await.unwrap();
    assert_eq!(calls.len(), 6);
    for call in calls {
        assert_eq!(call.provider_type.to_string(), "gemini");
        assert_eq!(call.status, "completed");
        assert_eq!(call.model_id, "gemini-test");
        assert_eq!(call.response_model_id.as_deref(), Some("gemini-test-002"));
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.output_tokens, Some(5));
        assert_eq!(call.reasoning_tokens, Some(2));
        assert_eq!(call.total_tokens, Some(12));
        assert_eq!(call.cache_read_tokens, Some(0));
        assert_eq!(call.cache_write_tokens, None);
        let attempts = store.llm_call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, "completed");
        let request = store
            .llm_call_request(&call.call_id)
            .await
            .unwrap()
            .unwrap();
        assert!(request.headers.get("x-goog-api-key").is_none());
        assert!(request.headers.get("authorization").is_none());
    }
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn unsupported_external_capabilities_never_reach_gemini() {
    let received = Received::default();
    let upstream = Router::new()
        .fallback(post(generate))
        .with_state(received.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (router, store, _directory) =
        gateway(&format!("http://{}", listener.local_addr().unwrap())).await;
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    for (path, original) in [
        (
            "chat/completions",
            json!({"messages":[{"role":"user","content":"hello"}]}),
        ),
        ("responses", json!({"input":"hello"})),
        (
            "messages",
            json!({"max_tokens":100,"messages":[{"role":"user","content":"hello"}]}),
        ),
    ] {
        for (field, value) in [
            ("tools", json!([{"type":"function","name":"lookup"}])),
            ("temperature", json!(0.3)),
            ("top_p", json!(0.8)),
            ("tool_choice", json!("none")),
            ("reasoning", json!({"effort":"high"})),
            ("thinking", json!({"type":"enabled"})),
            ("signature", json!("opaque-state")),
            ("stop", json!(["STOP"])),
            ("response_format", json!({"type":"json_schema"})),
        ] {
            for stream in [false, true] {
                let mut body = original.clone();
                body["model"] = json!("google/gemini-test");
                body["stream"] = json!(stream);
                body[field] = value.clone();
                let (status, detail) =
                    send(router.clone(), &format!("/byok/v1/{path}"), body).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {field}: {detail}");
            }
        }
        let mut image = original.clone();
        image["model"] = json!("google/gemini-test");
        let parts = json!([{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}]);
        if path == "responses" {
            image["input"] = json!([{"role":"user","content":parts}]);
        } else {
            image["messages"][0]["content"] = parts;
        }
        let (status, detail) = send(router.clone(), &format!("/byok/v1/{path}"), image).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {detail}");
    }
    for (path, history) in [
        (
            "chat/completions",
            json!({"messages":[{"role":"assistant","content":"","tool_calls":[{"id":"t","type":"function","function":{"name":"lookup","arguments":"{}"}}]},{"role":"tool","tool_call_id":"t","content":"result"}]}),
        ),
        (
            "responses",
            json!({"input":[{"type":"function_call","call_id":"t","name":"lookup","arguments":"{}"},{"type":"function_call_output","call_id":"t","output":"result"}]}),
        ),
        (
            "messages",
            json!({"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"hidden","signature":"opaque"}]}],"max_tokens":100}),
        ),
    ] {
        let mut body = history;
        body["model"] = json!("google/gemini-test");
        let (status, detail) = send(router.clone(), &format!("/byok/v1/{path}"), body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {detail}");
    }
    assert!(received.lock().await.is_empty());
    assert!(store.llm_calls(100).await.unwrap().is_empty());
    server.abort();
    store.close().await;
}

#[derive(Clone)]
struct Reply {
    status: StatusCode,
    content_type: &'static str,
    body: String,
    hold: bool,
}

impl Reply {
    fn stream(body: impl Into<String>) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "text/event-stream",
            body: body.into(),
            hold: false,
        }
    }

    fn json(body: Value) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "application/json",
            body: body.to_string(),
            hold: false,
        }
    }
}

#[derive(Clone)]
struct Script {
    received: Received,
    replies: Arc<Mutex<VecDeque<Reply>>>,
}

async fn scripted(
    State(script): State<Script>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    script
        .received
        .lock()
        .await
        .push((uri.to_string(), headers, body));
    let reply = script
        .replies
        .lock()
        .await
        .pop_front()
        .expect("scripted reply");
    let stream = async_stream::stream! {
        yield Ok::<_, std::convert::Infallible>(reply.body);
        if reply.hold { std::future::pending::<()>().await; }
    };
    (
        reply.status,
        [(header::CONTENT_TYPE, reply.content_type)],
        Body::from_stream(stream),
    )
        .into_response()
}

async fn script(replies: Vec<Reply>) -> (String, Received, tokio::task::JoinHandle<()>) {
    let received = Received::default();
    let router = Router::new().fallback(post(scripted)).with_state(Script {
        received: received.clone(),
        replies: Arc::new(Mutex::new(replies.into())),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, received, task)
}

fn invocation(model: &str, call: &str) -> ModelInvocation {
    ModelInvocation {
        call_id: call.into(),
        run_id: call.into(),
        conversation_id: "gemini-contract".into(),
        provider_call_index: 0,
        selection_reason: None,
        client_user_agent: None,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: "Be concise".into(),
                tools: vec![],
            },
            model: ModelSpec::new(model),
            history: vec![ProjectedMessage {
                message_id: "user".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![cursor_server::model::ContentPart::Text {
                    text: "hello".into(),
                }]),
            }],
        },
    }
}

fn frame(value: Value) -> String {
    format!("data: {value}\n\n")
}

#[tokio::test]
async fn json_generation_and_usage_use_the_call_price_snapshot() {
    let known = json!({"modelVersion":"gemini-test-002","candidates":[{"content":{"parts":[{"text":"answer"}]},"finishReason":"MAX_TOKENS"}],
        "usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3,"thoughtsTokenCount":2,"cachedContentTokenCount":2}});
    let unknown = json!({"candidates":[{"content":{"parts":[{"text":"answer"}]},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3}});
    let (base, received, task) = script(vec![Reply::json(known), Reply::json(unknown)]).await;
    let (_router, store, _directory) = gateway(&base).await;
    let mut config = input(&format!("{base}/v1beta/models/gemini-test:generateContent"));
    config.use_full_url = true;
    config.custom_headers_enabled = true;
    config.custom_headers = json!({"X-Goog-Api-Key":"wrong-key","x-contract":"kept"});
    let hash = store.models().await.unwrap()[0].model_hash.clone();
    store.update_model(&hash, &config, None).await.unwrap();
    store
        .set_pricing_settings(TokenPricingSettings {
            input_per_million: 2.0,
            output_per_million: 4.0,
            cache_read_per_million: 1.0,
            cache_write_per_million: 3.0,
        })
        .await
        .unwrap();
    let provider = routed_provider(&store);
    let mut first = provider.stream(
        invocation(&hash, "gemini-json-known"),
        CancellationToken::new(),
    );
    loop {
        if matches!(
            first.next().await.unwrap().unwrap(),
            ModelEvent::TextDelta(_)
        ) {
            break;
        }
    }
    store
        .set_pricing_settings(TokenPricingSettings {
            input_per_million: 20.0,
            output_per_million: 40.0,
            cache_read_per_million: 10.0,
            cache_write_per_million: 30.0,
        })
        .await
        .unwrap();
    let remaining = first
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<cursor_server::Result<Vec<_>>>()
        .unwrap();
    assert!(remaining.contains(&ModelEvent::Done(FinishReason::Length)));
    provider
        .stream(
            invocation(&hash, "gemini-json-unknown"),
            CancellationToken::new(),
        )
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<cursor_server::Result<Vec<_>>>()
        .unwrap();
    let known = store.llm_call("gemini-json-known").await.unwrap().unwrap();
    assert_eq!(known.status, "completed");
    assert_eq!(known.output_tokens, Some(5));
    assert_eq!(known.total_tokens, Some(12));
    assert!((known.estimated_cost_usd.unwrap() - 0.000032).abs() < 1e-12);
    let unknown = store
        .llm_call("gemini-json-unknown")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unknown.status, "completed");
    assert_eq!(unknown.input_tokens, Some(7));
    assert_eq!(unknown.output_tokens, None);
    assert_eq!(unknown.reasoning_tokens, None);
    assert_eq!(unknown.estimated_cost_usd, None);
    for call in [known, unknown] {
        let attempts = store.llm_call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].estimated_cost_usd, call.estimated_cost_usd);
    }
    let requests = received.lock().await;
    assert_eq!(requests.len(), 2);
    for (uri, headers, _) in requests.iter() {
        assert_eq!(uri, "/v1beta/models/gemini-test:generateContent");
        assert_eq!(headers.get_all("x-goog-api-key").iter().count(), 1);
        assert_eq!(headers["x-goog-api-key"], config.api_key);
        assert_eq!(headers["x-contract"], "kept");
    }
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn malformed_blocked_and_failed_streams_never_retry_or_complete() {
    let responses = [
        Reply::stream(frame(
            json!({"candidates":[{"content":{"parts":[{"text":"partial"}]}}]}),
        )),
        Reply::stream(frame(json!({"candidates":[{"finishReason":"SAFETY"}]}))),
        Reply::stream(frame(json!({"promptFeedback":{"blockReason":"SAFETY"}}))),
        Reply::stream(frame(json!({"error":{"message":"upstream error"}}))),
        Reply::stream("event: error\ndata: {}\n\n"),
        Reply::stream("data: invalid json\n\n"),
        Reply::stream(frame(
            json!({"candidates":[{"content":{"parts":[{"text":"","thoughtSignature":"opaque"}]},"finishReason":"STOP"}]}),
        )),
        Reply::stream(frame(json!({"candidates":[{"index":0},{"index":1}]}))),
        Reply::stream(format!(
            "{}{}",
            frame(json!({"candidates":[{"finishReason":"STOP"}]})),
            frame(json!({"candidates":[{"content":{"parts":[{"text":"late"}]}}]}))
        )),
        Reply {
            status: StatusCode::TOO_MANY_REQUESTS,
            content_type: "application/json",
            body: "{}".into(),
            hold: false,
        },
    ];
    let count = responses.len();
    let (base, received, task) = script(responses.into()).await;
    let (_router, store, _directory) = gateway(&base).await;
    let hash = store.models().await.unwrap()[0].model_hash.clone();
    let provider = routed_provider(&store);
    for index in 0..count {
        let call_id = format!("gemini-failure-{index}");
        let events = provider
            .stream(invocation(&hash, &call_id), CancellationToken::new())
            .collect::<Vec<_>>()
            .await;
        assert!(
            events.iter().any(Result::is_err),
            "case {index} unexpectedly succeeded"
        );
        assert!(!events
            .iter()
            .any(|event| matches!(event, Ok(ModelEvent::Done(_)))));
        let call = store.llm_call(&call_id).await.unwrap().unwrap();
        assert_eq!(call.status, "error");
        assert_eq!(call.send_state, SendState::ResponseReceived);
        let attempts = store.llm_call_attempts(&call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, "error");
    }
    assert_eq!(received.lock().await.len(), count);
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn cancelling_one_stream_preserves_its_parallel_call_and_unknown_usage() {
    let mut partial = Reply::stream(frame(
        json!({"candidates":[{"content":{"parts":[{"text":"partial"}]}}]}),
    ));
    partial.hold = true;
    let completed = Reply::stream(frame(
        json!({"candidates":[{"content":{"parts":[{"text":"complete"}]},"finishReason":"STOP"}]}),
    ));
    let (base, received, task) = script(vec![partial, completed]).await;
    let (_router, store, _directory) = gateway(&base).await;
    let hash = store.models().await.unwrap()[0].model_hash.clone();
    let provider = routed_provider(&store);
    let token = CancellationToken::new();
    let mut cancelled = provider.stream(invocation(&hash, "gemini-cancelled"), token.clone());
    tokio::time::timeout(Duration::from_secs(2), async {
        while !matches!(
            cancelled.next().await.unwrap().unwrap(),
            ModelEvent::TextDelta(_)
        ) {}
    })
    .await
    .unwrap();
    let mut parallel = provider.stream(
        invocation(&hash, "gemini-parallel"),
        CancellationToken::new(),
    );
    while !matches!(
        parallel.next().await.unwrap().unwrap(),
        ModelEvent::TextDelta(_)
    ) {}
    token.cancel();
    let cancelled_events =
        tokio::time::timeout(Duration::from_secs(1), cancelled.collect::<Vec<_>>())
            .await
            .unwrap();
    assert!(cancelled_events.is_empty());
    let parallel_events = parallel
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<cursor_server::Result<Vec<_>>>()
        .unwrap();
    assert!(parallel_events.contains(&ModelEvent::Done(FinishReason::Stop)));
    let cancelled = store.llm_call("gemini-cancelled").await.unwrap().unwrap();
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(cancelled.send_state, SendState::ResponseReceived);
    assert_eq!(cancelled.input_tokens, None);
    assert_eq!(cancelled.output_tokens, None);
    assert_eq!(cancelled.estimated_cost_usd, None);
    assert_eq!(
        store.llm_call_attempts(&cancelled.call_id).await.unwrap()[0].status,
        "cancelled"
    );
    assert_eq!(
        store
            .llm_call("gemini-parallel")
            .await
            .unwrap()
            .unwrap()
            .status,
        "completed"
    );
    assert_eq!(received.lock().await.len(), 2);
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn canonical_unsupported_content_and_presend_cancellation_make_zero_requests() {
    let (base, received, task) = script(vec![]).await;
    let mut config = ProviderConfig {
        kind: cursor_server::config::ProviderKind::Gemini,
        request_url: format!("{base}/v1beta/models/gemini-test:streamGenerateContent?alt=sse"),
        api_key: "contract-key".into(),
        custom_headers: Default::default(),
        max_output_tokens: None,
        request_timeout: Duration::from_secs(1),
        allowed_body_fields: None,
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let provider = GeminiProvider::new(client.clone(), config.clone());
    let mut unsupported = invocation("gemini-test", "gemini-unsupported");
    unsupported.request.model.reasoning.enabled = true;
    assert!(provider
        .stream(unsupported, CancellationToken::new())
        .next()
        .await
        .unwrap()
        .is_err());
    let token = CancellationToken::new();
    token.cancel();
    assert!(provider
        .stream(invocation("gemini-test", "gemini-presend"), token)
        .collect::<Vec<_>>()
        .await
        .is_empty());
    config.allowed_body_fields = Some(Default::default());
    let provider = GeminiProvider::new(client, config);
    assert!(provider
        .stream(
            invocation("gemini-test", "gemini-allowlist"),
            CancellationToken::new()
        )
        .next()
        .await
        .unwrap()
        .is_err());
    assert!(received.lock().await.is_empty());
    task.abort();
}
