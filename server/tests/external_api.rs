#[path = "external_api/credential.rs"]
mod credential;
#[path = "support/fake_provider.rs"]
mod fake_provider;
#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "external_api/invalid_stream.rs"]
mod invalid_stream;
#[path = "external_api/native_finish.rs"]
mod native_finish;
#[path = "external_api/projection.rs"]
mod projection;
#[path = "external_api/rejection.rs"]
mod rejection;
#[path = "external_api/responses_snapshot.rs"]
mod responses_snapshot;
#[path = "external_api/success_error.rs"]
mod success_error;
#[path = "external_api/usage.rs"]
mod usage;

use std::{collections::HashSet, sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Request, StatusCode, Uri},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use cursor_server::{
    api::byok,
    app::DesktopGateway,
    control,
    model::{
        ChannelInput, ModelConfigInput, ModelType, ProjectedContent, ProviderType, SelectionReason,
        SendState, Usage, OPENAI_CHAT_ENDPOINT, OPENAI_RESPONSES_ENDPOINT,
    },
    network::NetworkClients,
    provider::{FinishReason, ModelEvent, ProviderRouter},
    store::{ExternalApiSettings, Store},
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tower::ServiceExt;

pub(crate) const TEST_API_KEY: &str = "synthetic-external-api-key-0123456789";
pub(crate) const TEST_BEARER: &str = "Bearer synthetic-external-api-key-0123456789";

fn model_input() -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 0,
        display_name: "Example".into(),
        group_name: Some("work".into()),
        model_type: ModelType::OpenAi,
        base_url: "https://example.com/v1".into(),
        use_full_url: false,
        api_key: "upstream".into(),
        tooltip_data: "test".into(),
        model_id: "qwen/model".into(),
        reasoning_effort: None,
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: json!({}),
        custom_headers_enabled: false,
        custom_headers: json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        anthropic_thinking_effort: None,
        thinking_budget_tokens: None,
    }
}

async fn setup() -> (
    axum::Router,
    fake_provider::FakeProvider,
    cursor_server::store::Store,
    tempfile::TempDir,
) {
    let (directory, store) = fixtures::temp_store().await;
    store.create_model(&model_input()).await.unwrap();
    let provider = fake_provider::FakeProvider::default();
    let shared_provider = Arc::new(provider.clone());
    let router = byok::router(store.clone(), shared_provider, None, Default::default());
    (router, provider, store, directory)
}

#[tokio::test]
async fn management_settings_enable_the_external_route_without_restart() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open(directory.path(), "test".into(), Default::default())
        .await
        .unwrap();
    gateway
        .control()
        .create_models(&[model_input()])
        .await
        .unwrap();

    let initial = gateway.external_api().await.unwrap();
    assert!(
        !initial.enabled
            && !initial.running
            && initial.configured_port == 0
            && !initial.has_api_key
    );

    let active = gateway
        .configure_external_api(true, 0, TEST_API_KEY.into())
        .await
        .unwrap();
    assert!(active.enabled && active.running && active.has_api_key);
    let port = active.listening_port.unwrap();

    let fetched = gateway.external_api().await.unwrap();
    assert!(fetched.enabled && fetched.running && fetched.has_api_key);
    assert_eq!(fetched.listening_port, Some(port));

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client
        .get(format!("http://127.0.0.1:{port}/byok/v1/models"))
        .header(header::AUTHORIZATION, format!("bearer {TEST_API_KEY}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    gateway.close().await;
}

#[tokio::test]
async fn default_model_endpoint_persists_and_rejects_unknown_ids() {
    let (_router, provider, store, directory) = setup().await;
    let control = control::ControlService::in_directory(
        store.clone(),
        Arc::new(provider),
        NetworkClients::new(store.clone()),
        directory.path(),
    );
    let model = store.models().await.unwrap().remove(0);

    assert_eq!(control.default_model_id().await.unwrap(), None);
    assert_eq!(store.default_model_id().await.unwrap(), None);

    assert_eq!(
        control
            .set_default_model_id(Some(&model.model_hash))
            .await
            .unwrap()
            .as_deref(),
        Some(model.model_hash.as_str())
    );
    assert_eq!(
        control.default_model_id().await.unwrap().as_deref(),
        Some(model.model_hash.as_str())
    );
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(model.model_hash.as_str())
    );

    assert!(control
        .set_default_model_id(Some("missing-model"))
        .await
        .is_err());
    assert!(control.set_default_model_id(Some("   ")).await.is_err());
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(model.model_hash.as_str())
    );
    assert_eq!(control.set_default_model_id(None).await.unwrap(), None);
    assert_eq!(store.default_model_id().await.unwrap(), None);
}

#[tokio::test]
async fn model_management_responses_never_disclose_configured_credentials() {
    const API_KEY: &str = "synthetic-api-key-response-sentinel";
    const HEADER_VALUE: &str = "synthetic-authorization-header-sentinel";

    let (_router, provider, store, directory) = setup().await;
    let control = control::ControlService::in_directory(
        store.clone(),
        Arc::new(provider),
        NetworkClients::new(store.clone()),
        directory.path(),
    );
    let existing = store.models().await.unwrap().remove(0);
    let mut update = model_input();
    update.api_key = API_KEY.into();
    update.custom_headers_enabled = true;
    update.custom_headers = json!({"Authorization": HEADER_VALUE, "x-private": HEADER_VALUE});

    let updated = control
        .update_model(&existing.model_hash, &update, None)
        .await
        .unwrap();
    let updated_json = serde_json::to_string(&updated).unwrap();
    assert!(!updated_json.contains(API_KEY));
    assert!(!updated_json.contains(&updated.credential_ref));

    let listed = control.models().await.unwrap();
    assert_eq!(listed.len(), 1);
    let listed_json = serde_json::to_string(&listed).unwrap();
    assert!(!listed_json.contains(API_KEY));
    assert!(!listed_json.contains(&listed[0].credential_ref));

    let mut create = model_input();
    create.display_name = "Second model".into();
    create.model_id = "qwen/new-model".into();
    create.api_key = API_KEY.into();
    create.custom_headers_enabled = true;
    create.custom_headers = update.custom_headers.clone();
    let created = control.create_models(&[create]).await.unwrap();
    assert_eq!(created.len(), 1);
    let created_json = serde_json::to_string(&created).unwrap();
    assert!(!created_json.contains(API_KEY));
    assert!(!created_json.contains(&created[0].credential_ref));

    let hashes = vec![created[0].model_hash.clone(), existing.model_hash.clone()];
    let reordered = control.reorder_models(&hashes).await.unwrap();
    assert_eq!(reordered.len(), 2);
    assert_eq!(reordered[0].model_hash, hashes[0]);
    assert_eq!(reordered[1].model_hash, hashes[1]);

    let models = store.models().await.unwrap();
    assert_eq!(models.len(), 2);
    for model in models {
        assert!(uuid::Uuid::parse_str(&model.credential_ref).is_ok());
        assert!(model.credential_ref != API_KEY);
        let encoded = serde_json::to_string(&model).unwrap();
        assert!(!encoded.contains(API_KEY) && !encoded.contains(&model.credential_ref));
        assert!(!encoded.contains("\"credential_ref\"") && !encoded.contains("\"api_key\""));
        assert!(model.custom_headers == update.custom_headers);
    }
}

async fn send(
    router: axum::Router,
    method: &str,
    path: &str,
    key: Option<&str>,
    body: Value,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = key {
        request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    let response = router
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn disabled_and_unauthorized_requests_cannot_list_models() {
    let (router, _provider, store, _directory) = setup().await;
    assert_eq!(
        send(
            router.clone(),
            "GET",
            "/byok/v1/models",
            Some(TEST_API_KEY),
            json!({})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    assert_eq!(
        send(router.clone(), "GET", "/byok/v1/models", None, json!({}))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(
            router.clone(),
            "GET",
            "/byok/v1/models",
            Some("wrong"),
            json!({})
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, body) = send(
        router,
        "GET",
        "/byok/v1/models",
        Some(TEST_API_KEY),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["data"][0]["id"],
        "work/qwen/model"
    );
}

#[tokio::test]
async fn ambiguous_models_are_not_listed_or_sent_but_other_models_still_work() {
    let (router, provider, store, _directory) = setup().await;
    let mut duplicate = model_input();
    duplicate.sort_order = 1;
    duplicate.display_name = "Backup".into();
    duplicate.base_url = "https://backup.example.com/v1".into();
    store.create_model(&duplicate).await.unwrap();
    let mut distinct = model_input();
    distinct.sort_order = 2;
    distinct.model_id = "qwen/other".into();
    let unique = store.create_model(&distinct).await.unwrap();
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();

    let (status, body) = send(
        router.clone(),
        "GET",
        "/byok/v1/models",
        Some(TEST_API_KEY),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let models = serde_json::from_str::<Value>(&body).unwrap();
    let ids = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["work/qwen/other"]);
    for path in ["chat/completions", "responses", "messages"] {
        let (status, body) = send(
            router.clone(),
            "POST",
            &format!("/byok/v1/{path}"),
            Some(TEST_API_KEY),
            json!({"model":"work/qwen/model","messages":[{"role":"user","content":"hello"}]}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("ambiguous public model"));
    }
    assert!(provider.requests().is_empty());

    provider.push(vec![
        ModelEvent::TextDelta("ok".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/chat/completions",
        Some(TEST_API_KEY),
        json!({"model":"work/qwen/other","messages":[{"role":"user","content":"hello"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(provider.requests()[0].model.model_id, unique.model_hash);
}

#[tokio::test]
async fn all_three_protocols_use_the_public_model_id() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    for (path, body) in [
        (
            "/byok/v1/chat/completions",
            json!({"model":"work/qwen/model","messages":[{"role":"user","content":"hello"}]}),
        ),
        (
            "/byok/v1/responses",
            json!({"model":"work/qwen/model","input":"hello"}),
        ),
        (
            "/byok/v1/messages",
            json!({"model":"work/qwen/model","max_tokens":100,"messages":[{"role":"user","content":"hello"}]}),
        ),
    ] {
        provider.push(vec![
            ModelEvent::TextStart,
            ModelEvent::TextDelta("world".into()),
            ModelEvent::TextEnd,
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let (status, response) = send(router.clone(), "POST", path, Some(TEST_API_KEY), body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {response}");
        assert!(response.contains("world"), "{path}: {response}");
        let value = serde_json::from_str::<Value>(&response).unwrap();
        assert_eq!(value.get("usage"), Some(&Value::Null), "{path}");
    }
    assert_eq!(provider.requests().len(), 3);
    assert!(provider
        .requests()
        .iter()
        .all(|request| request.model.model_id != "work/qwen/model"));
}

#[tokio::test]
async fn partial_usage_keeps_known_zero_and_unknown_tokens_distinct() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    for (path, input, output) in [
        ("chat/completions", "prompt_tokens", "completion_tokens"),
        ("responses", "input_tokens", "output_tokens"),
        ("messages", "input_tokens", "output_tokens"),
    ] {
        provider.push(vec![
            ModelEvent::Usage(Usage {
                output_tokens: Some(0),
                ..Usage::default()
            }),
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let mut request = json!({"model":"work/qwen/model","stream":true});
        if path == "responses" {
            request["input"] = json!("hello");
        } else {
            request["messages"] = json!([{"role":"user","content":"hello"}]);
            if path == "messages" {
                request["max_tokens"] = json!(100);
            }
        }
        let (status, body) = send(
            router.clone(),
            "POST",
            &format!("/byok/v1/{path}"),
            Some(TEST_API_KEY),
            request,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let events: Vec<Value> = body
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str(data).ok())
            .collect();
        if path == "messages" {
            assert!(events[0]["message"]["usage"].is_null(), "{body}");
        }
        let usage = events
            .iter()
            .find_map(|event| {
                event
                    .get("usage")
                    .or_else(|| event.pointer("/response/usage"))
            })
            .unwrap();
        assert!(
            usage[input].is_null() && usage["total_tokens"].is_null(),
            "{body}"
        );
        assert_eq!(usage[output], 0, "{body}");
    }
}

#[tokio::test]
async fn missing_provider_done_fails_streaming_and_buffered_calls_without_retry() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    for stream in [false, true] {
        provider.push(vec![ModelEvent::TextDelta("partial".into())]);
        let (status, body) = send(
            router.clone(),
            "POST",
            "/byok/v1/chat/completions",
            Some(TEST_API_KEY),
            json!({"model":"work/qwen/model","stream":stream,
                "messages":[{"role":"user","content":"hello"}]}),
        )
        .await;
        if stream {
            assert_eq!(status, StatusCode::OK);
            assert!(
                body.contains("event: error") && !body.contains("[DONE]"),
                "{body}"
            );
        } else {
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        }
    }
    assert_eq!(provider.requests().len(), 2);
}

#[tokio::test]
async fn streaming_chat_returns_incremental_sse_and_tool_calls() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("hello".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_1".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"q\":1}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let (status, body) = send(router, "POST", "/byok/v1/chat/completions", Some(TEST_API_KEY),
        json!({"model":"work/qwen/model","stream":true,"messages":[{"role":"user","content":"hello"}]})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("chat.completion.chunk"));
    assert!(body.contains("lookup"));
    assert!(body.contains("tool_calls"));
    assert!(body.contains("[DONE]"));
}

#[tokio::test]
async fn chat_tool_result_keeps_the_assistant_function_name() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextDelta("done".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let body = json!({"model":"work/qwen/model","messages":[
        {"role":"user","content":"find it"},
        {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"q\":1}"}}]},
        {"role":"tool","tool_call_id":"call_1","content":"found"}
    ]});
    assert_eq!(
        send(
            router,
            "POST",
            "/byok/v1/chat/completions",
            Some(TEST_API_KEY),
            body
        )
        .await
        .0,
        StatusCode::OK
    );
    let requests = provider.requests();
    let ProjectedContent::ToolResult(result) = &requests[0].history[2].content else {
        panic!("expected tool result");
    };
    assert_eq!(result.name, "lookup");
}

#[tokio::test]
async fn responses_and_messages_stream_with_protocol_end_events() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    for (path, request, terminal) in [
        (
            "/byok/v1/responses",
            json!({"model":"work/qwen/model","input":"hello","stream":true}),
            "response.completed",
        ),
        (
            "/byok/v1/messages",
            json!({"model":"work/qwen/model","max_tokens":100,"messages":[{"role":"user","content":"hello"}],"stream":true}),
            "message_stop",
        ),
    ] {
        provider.push(vec![
            ModelEvent::TextDelta("world".into()),
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let (status, body) = send(router.clone(), "POST", path, Some(TEST_API_KEY), request).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(terminal), "{path}: {body}");
    }
}

#[tokio::test]
async fn responses_stream_emits_complete_text_and_tool_item_lifecycles() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("hello".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_1".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"q\":1}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/responses",
        Some(TEST_API_KEY),
        json!({"model":"work/qwen/model","input":"hello","stream":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = body
        .lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            "response.output_item.added",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.done",
            "response.output_item.done",
            "response.completed",
        ]
    );
    assert!(body.contains("\"output_index\":1"), "{body}");
}

#[tokio::test]
async fn messages_stream_closes_each_content_block_before_stopping() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("hello".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_1".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"q\":1}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let (status, body) = send(router, "POST", "/byok/v1/messages", Some(TEST_API_KEY),
        json!({"model":"work/qwen/model","max_tokens":100,"messages":[{"role":"user","content":"hello"}],"stream":true})).await;
    assert_eq!(status, StatusCode::OK);
    let events = body
        .lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );
    assert!(body.contains("\"index\":1"), "{body}");
}

#[tokio::test]
async fn all_protocols_preserve_cached_usage_in_streaming_and_complete_responses() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    let usage = Usage {
        input_tokens: Some(1_000),
        context_input_tokens: Some(1_000),
        output_tokens: Some(50),
        total_tokens: Some(1_050),
        cache_read_tokens: Some(800),
        cache_write_tokens: Some(20),
        reasoning_tokens: Some(10),
    };
    for (path, request, usage_pointer, cached_pointer, expected_input) in [
        (
            "/byok/v1/chat/completions",
            json!({"model":"work/qwen/model","messages":[{"role":"user","content":"hello"}]}),
            "/usage",
            "/prompt_tokens_details/cached_tokens",
            1_000,
        ),
        (
            "/byok/v1/responses",
            json!({"model":"work/qwen/model","input":"hello"}),
            "/response/usage",
            "/input_tokens_details/cached_tokens",
            1_000,
        ),
        (
            "/byok/v1/messages",
            json!({"model":"work/qwen/model","max_tokens":100,"messages":[{"role":"user","content":"hello"}]}),
            "/usage",
            "/cache_read_input_tokens",
            180,
        ),
    ] {
        for stream in [false, true] {
            provider.push(vec![
                ModelEvent::TextDelta("world".into()),
                ModelEvent::Usage(usage),
                ModelEvent::Done(FinishReason::Stop),
            ]);
            let mut request = request.clone();
            request["stream"] = json!(stream);
            let (status, body) =
                send(router.clone(), "POST", path, Some(TEST_API_KEY), request).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            let response = if stream {
                body.lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .find(|event| match path {
                        "/byok/v1/chat/completions" => event.get("usage").is_some(),
                        "/byok/v1/responses" => event["type"] == "response.completed",
                        _ => event["type"] == "message_delta",
                    })
                    .unwrap_or_else(|| panic!("missing usage event in {path}: {body}"))
            } else {
                serde_json::from_str::<Value>(&body).unwrap()
            };
            let usage = response
                .pointer(if stream { usage_pointer } else { "/usage" })
                .unwrap();
            assert_eq!(
                usage.pointer(cached_pointer),
                Some(&json!(800)),
                "{path} stream={stream}: {body}"
            );
            let input_field = if path == "/byok/v1/chat/completions" {
                "prompt_tokens"
            } else {
                "input_tokens"
            };
            assert_eq!(
                usage[input_field], expected_input,
                "{path} stream={stream}: {body}"
            );
            if path == "/byok/v1/messages" {
                assert_eq!(usage["cache_creation_input_tokens"], 20, "{body}");
            }
            if stream && path == "/byok/v1/chat/completions" {
                let finished = body.find("\"finish_reason\":\"stop\"").unwrap();
                let usage_position = body.find("\"cached_tokens\":800").unwrap();
                let done = body.find("[DONE]").unwrap();
                assert!(finished < usage_position && usage_position < done, "{body}");
            }
        }
    }
}

#[tokio::test]
async fn all_entry_and_upstream_protocol_pairs_preserve_cache_usage() {
    let (directory, store) = fixtures::temp_store().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    let fake = fake_provider::FakeProvider::default();
    let inner = byok::router(
        store.clone(),
        Arc::new(fake.clone()),
        None,
        Default::default(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, inner).await.unwrap() });
    let _directory = directory;

    for (order, group, model_type, endpoint) in [
        (1, "bridge-chat", ModelType::OpenAi, OPENAI_CHAT_ENDPOINT),
        (
            2,
            "bridge-responses",
            ModelType::OpenAi,
            OPENAI_RESPONSES_ENDPOINT,
        ),
        (3, "bridge-messages", ModelType::Anthropic, ""),
    ] {
        let mut model = model_input();
        model.sort_order = order;
        model.group_name = Some(format!("inner-{group}"));
        model.model_type = model_type;
        model.openai_endpoint = endpoint.into();
        store.create_model(&model).await.unwrap();
        model.sort_order = order + 3;
        model.display_name = format!("Bridge {group}");
        model.group_name = Some(group.into());
        model.max_completion_tokens = (model_type == ModelType::OpenAi).then_some(222);
        model.base_url = format!("http://127.0.0.1:{port}/byok/v1");
        model.model_id = format!("inner-{group}/qwen/model");
        model.api_key = TEST_API_KEY.into();
        store.create_model(&model).await.unwrap();
    }
    let provider = ProviderRouter::new(
        store.clone(),
        NetworkClients::new(store.clone()),
        Duration::from_secs(10),
        Duration::from_secs(10),
    );
    let outer = byok::router(
        store.clone(),
        Arc::new(provider),
        Some(byok::NativeForwarder::new(
            store.clone(),
            NetworkClients::new(store.clone()),
            Duration::from_secs(10),
            Duration::from_secs(10),
        )),
        Default::default(),
    );
    for (path, request) in [
        (
            "/byok/v1/chat/completions",
            json!({"messages":[{"role":"user","content":"hello"}],
                "tools":[{"type":"function","function":{"name":"lookup","description":"Look up a value","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}}]}),
        ),
        (
            "/byok/v1/responses",
            json!({"input":"hello","max_output_tokens":121,
            "tools":[{"type":"function","name":"lookup","description":"Look up a value","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}]}),
        ),
        (
            "/byok/v1/messages",
            json!({"max_tokens":100,"messages":[{"role":"user","content":"hello"}],
                "tools":[{"name":"lookup","description":"Look up a value","input_schema":{"type":"object","properties":{"q":{"type":"string"}}}}]}),
        ),
    ] {
        for group in ["bridge-chat", "bridge-responses", "bridge-messages"] {
            for stream in [false, true] {
                let prior_calls: HashSet<_> = store
                    .llm_calls(100)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|call| call.call_id)
                    .collect();
                fake.push(vec![
                    ModelEvent::TextStart,
                    ModelEvent::TextDelta("world".into()),
                    ModelEvent::TextEnd,
                    ModelEvent::ToolCallStart {
                        index: 0,
                        call_id: "call_1".into(),
                        name: "lookup".into(),
                    },
                    ModelEvent::ToolCallArgumentsDelta {
                        index: 0,
                        delta: "{\"q\":\"x\"}".into(),
                    },
                    ModelEvent::ToolCallEnd { index: 0 },
                    ModelEvent::Usage(Usage {
                        input_tokens: Some(1_000),
                        context_input_tokens: Some(1_000),
                        output_tokens: Some(50),
                        total_tokens: Some(1_050),
                        cache_read_tokens: Some(800),
                        ..Usage::default()
                    }),
                    ModelEvent::Done(FinishReason::ToolUse),
                ]);
                let mut request = request.clone();
                request["model"] = json!(format!("{group}/inner-{group}/qwen/model"));
                request["stream"] = json!(stream);
                let (status, body) =
                    send(outer.clone(), "POST", path, Some(TEST_API_KEY), request).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{path} -> {group} stream={stream}: {body}"
                );
                assert!(
                    body.contains("world"),
                    "{path} -> {group} stream={stream}: {body}"
                );
                assert!(
                    body.contains("lookup") && body.contains("call_1"),
                    "{path} -> {group} stream={stream}: {body}"
                );
                let requests = fake.requests();
                let forwarded = requests.last().unwrap();
                let expected_limit = match (path, group) {
                    ("/byok/v1/messages", _) => Some(100),
                    ("/byok/v1/responses", _) => Some(121),
                    ("/byok/v1/chat/completions", "bridge-responses") => Some(222),
                    ("/byok/v1/chat/completions", "bridge-messages") => Some(65_000),
                    ("/byok/v1/chat/completions", "bridge-chat") => None,
                    _ => unreachable!(),
                };
                assert_eq!(
                    forwarded.model.max_output_tokens, expected_limit,
                    "{path} -> {group} stream={stream}"
                );
                assert_eq!(
                    forwarded.prompt.tools.len(),
                    1,
                    "{path} -> {group} stream={stream}"
                );
                assert_eq!(
                    forwarded.prompt.tools[0].name, "lookup",
                    "{path} -> {group} stream={stream}"
                );
                let calls = store.llm_calls(100).await.unwrap();
                let call = calls
                    .iter()
                    .find(|call| {
                        call.display_name == format!("Bridge {group}")
                            && !prior_calls.contains(&call.call_id)
                    })
                    .unwrap();
                assert_eq!(
                    call.selection_reason,
                    Some(SelectionReason::PublicName),
                    "{path} -> {group} stream={stream}"
                );
                assert_eq!(
                    call.cache_read_tokens,
                    Some(800),
                    "{path} -> {group} stream={stream}"
                );
                assert_eq!(
                    call.status, "completed",
                    "{path} -> {group} stream={stream}"
                );
                assert_eq!(call.finish_reason.as_deref(), Some("tool_use"));
                assert!(call.ttft_ms.is_some(), "{path} -> {group} stream={stream}");
                let attempts = store.llm_call_attempts(&call.call_id).await.unwrap();
                assert_eq!(attempts.len(), 1);
                assert_eq!(
                    attempts[0].max_output_tokens,
                    expected_limit.map(|limit| i64::try_from(limit).unwrap()),
                    "{path} -> {group} stream={stream}"
                );
            }
        }
    }
    assert_eq!(fake.requests().len(), 18);
    server.abort();
}

struct NativeFixture {
    router: Router,
    store: Store,
    control: control::ControlService,
    port: u16,
    requests: tokio::sync::mpsc::UnboundedReceiver<(HeaderMap, Value, Uri)>,
    resume: Arc<tokio::sync::Notify>,
    server: tokio::task::JoinHandle<()>,
    _directory: tempfile::TempDir,
}

impl Drop for NativeFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn native_fixture() -> NativeFixture {
    native_fixture_with_error(None).await
}

async fn native_fixture_with_error(
    error: Option<(StatusCode, &'static str, &'static str)>,
) -> NativeFixture {
    let (directory, store) = fixtures::temp_store().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    let (sender, requests) = tokio::sync::mpsc::unbounded_channel();
    let resume = Arc::new(tokio::sync::Notify::new());
    let gate = resume.clone();
    let upstream = Router::new().route(
        "/{*path}",
        post(move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| {
            let sender = sender.clone();
            let gate = gate.clone();
            async move {
                sender.send((headers, body.clone(), uri)).unwrap();
                if let Some((status, media_type, raw)) = error {
                    return (status, [(header::CONTENT_TYPE, media_type)], raw).into_response();
                }
                if body["hold_headers"] == true {
                    return std::future::pending().await;
                }
                if body["native_error"] == true {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({"error":"native-rate-limit"})),
                    )
                        .into_response();
                }
                if body["model"] == "bound" {
                    return (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    ).into_response();
                }
                let content_type = if body["stream"] == true {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                let raw = body["raw"].as_str().unwrap();
                let response = if let Some(split) = body["split"].as_u64() {
                    let mut bytes = bytes::Bytes::from(raw.to_owned());
                    let first = bytes.split_to(split as usize);
                    let chunks = async_stream::stream! {
                        yield Ok::<_, std::convert::Infallible>(first);
                        gate.notified().await;
                        yield Ok(bytes);
                        std::future::pending::<()>().await;
                    };
                    Body::from_stream(chunks)
                } else {
                    Body::from(raw.to_owned())
                };
                ([(header::CONTENT_TYPE, content_type)], response).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    for (order, group, model_type, endpoint) in [
        (1, "chat", ModelType::OpenAi, OPENAI_CHAT_ENDPOINT),
        (2, "responses", ModelType::OpenAi, OPENAI_RESPONSES_ENDPOINT),
        (3, "messages", ModelType::Anthropic, ""),
    ] {
        let mut model = model_input();
        model.sort_order = order;
        model.group_name = Some(group.into());
        model.model_type = model_type;
        model.openai_endpoint = endpoint.into();
        model.base_url = format!("http://127.0.0.1:{port}/byok/v1");
        model.model_id = "native-model".into();
        store.create_model(&model).await.unwrap();
    }
    let clients = NetworkClients::new(store.clone());
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        clients.clone(),
        Duration::from_secs(10),
        Duration::from_secs(10),
    ));
    let control = control::ControlService::in_directory(
        store.clone(),
        provider.clone(),
        clients.clone(),
        directory.path(),
    );
    let router = byok::router(
        store.clone(),
        provider,
        Some(byok::NativeForwarder::new(
            store.clone(),
            clients,
            Duration::from_secs(10),
            Duration::from_secs(10),
        )),
        Default::default(),
    );
    NativeFixture {
        router,
        store,
        control,
        port,
        requests,
        resume,
        server,
        _directory: directory,
    }
}

#[tokio::test]
async fn external_streams_pin_destinations_but_recheck_revocation_before_sending() {
    let mut fixture = native_fixture().await;
    let channel = |id: Option<String>, name: &str, path: &str, api_key: &str| ChannelInput {
        id,
        name: name.into(),
        protocol: ProviderType::OpenAiChat,
        base_url: format!("http://127.0.0.1:{}/{path}/v1", fixture.port),
        use_full_url: false,
        api_key: api_key.into(),
    };
    let selected = ["bound".into()];
    fixture
        .control
        .save_channel_draft(
            channel(None, "source", "first", "upstream"),
            &selected,
            "",
            &std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    let source = fixture
        .control
        .channel_catalog()
        .await
        .unwrap()
        .0
        .into_iter()
        .find(|channel| channel.name == "source")
        .unwrap();
    let request = |public_model: &str| {
        let body = json!({"model": public_model, "stream": true, "input": "hi"});
        let request = Request::post("/byok/v1/responses")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, TEST_BEARER)
            .body(Body::from(body.to_string()))
            .unwrap();
        fixture.router.clone().oneshot(request)
    };
    let read = |response: axum::response::Response| async move {
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    };
    let channel_revision = |control: &cursor_server::control::ControlService, id: String| {
        let control = control.clone();
        async move {
            control
                .channel_catalog()
                .await
                .unwrap()
                .0
                .into_iter()
                .find(|channel| channel.id == id)
                .unwrap()
                .revision
        }
    };

    // Non-revoking metadata update keeps a pending stream pinned to its grant and destination.
    let pending = request("source/bound").await.unwrap();
    fixture
        .control
        .save_channel_draft(
            channel(Some(source.id.clone()), "renamed", "first", ""),
            &selected,
            &source.revision,
            &std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    assert!(fixture.requests.is_empty());
    assert!(read(pending).await.contains("response.completed"));

    // Changing destination and rotating the grant revokes a pending stream before sending.
    let retired = request("renamed/bound").await.unwrap();
    let renamed_revision = channel_revision(&fixture.control, source.id.clone()).await;
    let updated = || channel(Some(source.id.clone()), "source", "second", "upstream");
    fixture
        .control
        .save_channel_draft(
            updated(),
            &selected,
            &renamed_revision,
            &std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    let retired_error = read(retired).await;
    assert!(
        retired_error.contains("event: error") && !retired_error.contains("response.completed"),
        "{retired_error}"
    );
    assert!(read(request("source/bound").await.unwrap())
        .await
        .contains("response.completed"));

    // Unselecting and re-selecting the model bumps selection_generation and revokes pending streams.
    let revoked = request("source/bound").await.unwrap();
    let active_revision = channel_revision(&fixture.control, source.id.clone()).await;
    fixture
        .control
        .save_channel_draft(
            updated(),
            &[],
            &active_revision,
            &std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        request("source/bound").await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let disabled_revision = channel_revision(&fixture.control, source.id.clone()).await;
    fixture
        .control
        .save_channel_draft(
            updated(),
            &selected,
            &disabled_revision,
            &std::collections::BTreeMap::new(),
        )
        .await
        .unwrap();
    let error = read(revoked).await;
    assert!(
        error.contains("event: error") && !error.contains("response.completed"),
        "{error}"
    );
    let calls = fixture.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 4);
    let origin = format!("http://127.0.0.1:{}", fixture.port);
    assert!(calls
        .iter()
        .all(|call| call.request_url == origin && call.provider_url == origin));
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.status == "completed")
            .count(),
        2
    );
    for path in ["first", "second"] {
        let (_, body, uri) = fixture.requests.try_recv().unwrap();
        assert_eq!(uri.path(), format!("/{path}/v1/chat/completions"));
        assert_eq!(body["model"], "bound");
    }
    assert!(fixture.requests.is_empty());
    let failed: Vec<_> = calls.iter().filter(|call| call.status == "error").collect();
    assert_eq!(failed.len(), 2);
    assert!(failed
        .iter()
        .all(|call| call.send_state == SendState::FailedBeforeSend
            && call.request_started_at_ms.is_none()));
}

#[tokio::test]
async fn matching_http_protocols_forward_native_requests_and_responses() {
    let mut fixture = native_fixture().await;
    for (group, path, request) in [
        (
            "chat",
            "/byok/v1/chat/completions",
            json!({"messages":[{"role":"user","content":"hi"}],"native_extension":{"keep":1}}),
        ),
        (
            "responses",
            "/byok/v1/responses",
            json!({"input":[{"type":"native_unsupported","value":1}],"native_extension":{"keep":2}}),
        ),
        (
            "messages",
            "/byok/v1/messages",
            json!({"max_tokens":100,"messages":[{"role":"user","content":[{"type":"document","source":{"type":"url","url":"https://example.com"}}]}],"native_extension":{"keep":3}}),
        ),
    ] {
        for stream in [false, true] {
            let mut request = request.clone();
            request["model"] = json!(format!("{group}/native-model"));
            request["stream"] = json!(stream);
            let raw = match (group, stream) {
                ("chat", true) => "data: {\"native_marker\":1,\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                ("chat", false) => r#"{"native_marker":1,"choices":[{"finish_reason":"stop"}]}"#,
                ("responses", true) => "data: {\"native_marker\":2,\"type\":\"response.completed\"}\n\n",
                ("responses", false) => r#"{"native_marker":2,"status":"completed"}"#,
                ("messages", true) => "data: {\"native_marker\":3,\"type\":\"message_stop\"}\n\n",
                ("messages", false) => r#"{"native_marker":3,"stop_reason":"end_turn"}"#,
                _ => unreachable!(),
            };
            request["raw"] = json!(raw);
            let (status, body) = send(
                fixture.router.clone(),
                "POST",
                path,
                Some(TEST_API_KEY),
                request.clone(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{path} stream={stream}: {body}");
            assert_eq!(body, raw);
            let (upstream_headers, forwarded, _) = fixture.requests.recv().await.unwrap();
            request["model"] = json!("native-model");
            assert_eq!(forwarded, request);
            if group == "messages" {
                assert_eq!(upstream_headers["x-api-key"], "upstream");
                assert_eq!(upstream_headers["anthropic-version"], "2023-06-01");
                assert!(!upstream_headers.contains_key(header::AUTHORIZATION));
            } else {
                assert_eq!(upstream_headers[header::AUTHORIZATION], "Bearer upstream");
                assert!(!upstream_headers.contains_key("x-api-key"));
            }
        }
    }
    let calls = fixture.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 6);
    assert!(calls.iter().all(|call| call.status == "completed"));
    let mut error_request = json!({"model":"chat/native-model","messages":[],"native_error":true});
    let (status, body) = send(
        fixture.router.clone(),
        "POST",
        "/byok/v1/chat/completions",
        Some(TEST_API_KEY),
        error_request.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"],
        "native-rate-limit"
    );
    error_request["model"] = json!("native-model");
    assert_eq!(fixture.requests.recv().await.unwrap().1, error_request);
}

#[tokio::test]
async fn native_split_utf8_and_usage_finish_before_the_client_reads_eof() {
    let mut fixture = native_fixture().await;
    let raw = concat!(
        "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":2}}}\r\n\r\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"你好\"}}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":4}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let split = raw.find('你').unwrap() + 1;
    let body = json!({"model":"messages/native-model", "stream":true,
        "raw":raw,"split":split,"output_config":{"effort":"high"}});
    let response = fixture
        .router
        .clone()
        .oneshot(
            Request::post("/byok/v1/messages")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, TEST_BEARER)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let mut stream = response.into_body().into_data_stream();
    let mut actual = stream.next().await.unwrap().unwrap().to_vec();
    assert_eq!(actual, &raw.as_bytes()[..split]);
    let running = fixture.store.llm_calls(1).await.unwrap().remove(0);
    assert_eq!(running.status, "running");
    assert!(running.ttft_ms.is_none());
    fixture.resume.notify_one();
    actual.extend_from_slice(&stream.next().await.unwrap().unwrap());
    assert_eq!(actual, raw.as_bytes());
    let call = fixture
        .store
        .llm_call(&running.call_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.status, "completed");
    assert_eq!(call.finish_reason.as_deref(), Some("length"));
    assert_eq!(call.reasoning_effort.as_deref(), Some("high"));
    assert!(call.ttft_ms.is_some());
    assert_eq!(call.input_tokens, Some(7));
    assert_eq!(call.cache_read_tokens, Some(2));
    assert_eq!(call.output_tokens, Some(4));
    assert_eq!(call.total_tokens, Some(13));
    assert!(call.estimated_cost_usd.is_some());
    assert!(fixture.requests.try_recv().is_ok() && fixture.requests.is_empty());
    assert!(tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("native message_stop should not wait for HTTP EOF")
        .is_none());
}

#[tokio::test]
async fn dropping_native_calls_before_headers_or_during_the_body_cancels_once() {
    for stage in ["headers", "unpolled", "partial"] {
        let mut fixture = native_fixture().await;
        let hold_headers = stage == "headers";
        let partial = stage == "partial";
        let first = "data: {\"usage\":{\"prompt_tokens\":4}}\n\n";
        let body = json!({"model":"chat/native-model", "stream":true,
            "hold_headers":hold_headers,"split":first.len(),"raw":format!("{first}data: [DONE]\n\n")});
        let request = Request::post("/byok/v1/chat/completions")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, TEST_BEARER)
            .body(Body::from(body.to_string()))
            .unwrap();
        let task = tokio::spawn(fixture.router.clone().oneshot(request));
        let timeout = Duration::from_secs(3);
        tokio::time::timeout(timeout, fixture.requests.recv())
            .await
            .unwrap()
            .unwrap();
        if hold_headers {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            let response = task.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let mut stream = response.into_body().into_data_stream();
            if partial {
                assert_eq!(stream.next().await.unwrap().unwrap(), first);
            }
            drop(stream);
        }
        let call = tokio::time::timeout(timeout, async {
            loop {
                let mut calls = fixture.store.llm_calls(10).await.unwrap();
                assert_eq!(calls.len(), 1);
                if calls[0].status != "running" {
                    break calls.pop().unwrap();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("abandoned native request must not stay running");
        assert_eq!(call.status, "cancelled");
        assert!(call.error_message.is_none() && call.estimated_cost_usd.is_none());
        assert_eq!(call.input_tokens, partial.then_some(4));
        assert_eq!(call.output_tokens, None);
        assert_eq!(
            call.send_state,
            if hold_headers {
                SendState::SendStarted
            } else {
                SendState::ResponseReceived
            }
        );
        assert!(fixture.requests.is_empty());
    }
}

#[tokio::test]
async fn records_only_the_suppliers_first_valid_response_model_without_rewriting_the_request() {
    let mut fixture = native_fixture().await;
    for (group, path, raw) in [
        ("chat", "chat/completions", concat!(
            "data: {\"model\":\"org/chat-v2:latest\",\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            "data: {\"model\":\"later\",\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        )),
        ("responses", "responses", "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"responses-v3.1\"}}\n\n"),
        ("messages", "messages", "data: {\"type\":\"message_start\",\"message\":{\"model\":\"messages-2026\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n"),
        ("chat", "chat/completions", "data: {\"model\":\"private text\",\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"),
    ] {
        let (status, body) = send(
            fixture.router.clone(),
            "POST",
            &format!("/byok/v1/{path}"),
            Some(TEST_API_KEY),
            json!({"model":format!("{group}/native-model"), "stream":true,"raw":raw}),
        ).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, raw);
        assert_eq!(fixture.requests.recv().await.unwrap().1["model"], "native-model");
    }
    let calls = fixture.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls
        .iter()
        .all(|call| call.model_id == "native-model" && call.status == "completed"));
    let mut reported = calls
        .iter()
        .map(|call| call.response_model_id.as_deref())
        .collect::<Vec<_>>();
    reported.sort_unstable();
    assert_eq!(
        reported,
        [
            None,
            Some("messages-2026"),
            Some("org/chat-v2:latest"),
            Some("responses-v3.1")
        ]
    );
}

#[tokio::test]
async fn native_invalid_or_unfinished_replies_are_never_counted_as_success() {
    let mut fixture = native_fixture().await;
    let cases = [
        (
            "chat",
            "chat/completions",
            true,
            "event: error\ndata: [DONE]\n\n",
        ),
        ("chat", "chat/completions", false, "invalid json"),
        (
            "chat",
            "chat/completions",
            true,
            "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n",
        ),
        (
            "chat",
            "chat/completions",
            true,
            "data: bad json\n\ndata: [DONE]\n\n",
        ),
        (
            "responses",
            "responses",
            false,
            r#"{"status":"failed","error":{"message":"private-text"}}"#,
        ),
        (
            "responses",
            "responses",
            true,
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
        ),
        (
            "responses",
            "responses",
            true,
            "event: error\ndata: {\"message\":\"private-text\"}\n\n",
        ),
        (
            "messages",
            "messages",
            true,
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        ),
        (
            "messages",
            "messages",
            true,
            "data: {\"type\":\"message_stop\"}",
        ),
    ];
    for (group, path, stream, raw) in cases {
        let (status, body) = send(
            fixture.router.clone(),
            "POST",
            &format!("/byok/v1/{path}"),
            Some(TEST_API_KEY),
            json!({"model":format!("{group}/native-model"), "stream":stream,"raw":raw}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, raw);
        assert_eq!(fixture.requests.recv().await.unwrap().1["raw"], raw);
    }
    let calls = fixture.store.llm_calls(100).await.unwrap();
    assert_eq!(calls.len(), cases.len());
    assert!(fixture.requests.is_empty());
    for call in calls {
        assert_eq!(call.status, "error", "{call:?}");
        assert_eq!(call.send_state, SendState::ResponseReceived);
        assert_eq!(call.error_kind.as_deref(), Some("provider"));
        assert!(!call.error_message.unwrap().contains("private-text"));
        assert!(call.finish_reason.is_none() && call.estimated_cost_usd.is_none());
    }
}
