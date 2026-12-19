//! Verifies the local WriteGitCommitMessage engine end to end on the wire.
#[path = "support/fake_provider.rs"]
mod fake_provider;
#[path = "support/fixtures.rs"]
mod fixtures;

use std::{io::Write, sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use cursor_server::{
    api::cursor,
    cursor::protocol::{connect, proto::aiserver::v1 as ai},
    model::{ContentPart, ModelConfigInput, ModelType, ProjectedContent, OPENAI_CHAT_ENDPOINT},
    network::NetworkClients,
    provider::{FinishReason, ModelEvent},
    store::{CommitPromptLocale, CommitSettings, DEFAULT_COMMIT_PROMPT_ZH_CN},
};
use flate2::{write::GzEncoder, Compression};
use prost::Message;
use tower::ServiceExt;

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

async fn commit_router(
    store: cursor_server::store::Store,
    provider: fake_provider::FakeProvider,
) -> axum::Router {
    let clients = NetworkClients::new(store.clone());
    cursor::router(store, Arc::new(provider), clients).router()
}

fn model_input(model_id: &str) -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 1,
        display_name: "Qwen Flash".into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://example.com/v1".into(),
        use_full_url: false,
        api_key: "test-key".into(),
        tooltip_data: "模型介绍".into(),
        model_id: model_id.into(),
        reasoning_effort: None,
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: serde_json::json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        anthropic_thinking_effort: None,
        thinking_budget_tokens: None,
    }
}

fn commit_frame(body: impl Into<Body>) -> Request<Body> {
    Request::post("/aiserver.v1.AiService/WriteGitCommitMessage")
        .header(header::CONTENT_TYPE, "application/proto")
        .body(body.into())
        .unwrap()
}

fn commit_message_request(request: ai::WriteGitCommitMessageRequest) -> Request<Body> {
    commit_frame(connect::encode_message(&request).unwrap())
}

fn gzip_commit_request(request: ai::WriteGitCommitMessageRequest) -> Request<Body> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&request.encode_to_vec()).unwrap();
    let compressed = encoder.finish().unwrap();
    let mut frame = vec![connect::COMPRESSION_FLAG];
    frame.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
    frame.extend_from_slice(&compressed);
    assert!(frame.len() < MAX_REQUEST_BYTES);
    commit_frame(frame)
}

async fn post_commit_message(
    router: axum::Router,
    request: ai::WriteGitCommitMessageRequest,
) -> axum::response::Response {
    router
        .oneshot(commit_message_request(request))
        .await
        .unwrap()
}

fn diff_request(diff: &str) -> ai::WriteGitCommitMessageRequest {
    ai::WriteGitCommitMessageRequest {
        diffs: vec![diff.into()],
        previous_commit_messages: vec!["feat: 上一次提交".into()],
        explicit_context: None,
    }
}

fn successful_commit() -> Vec<ModelEvent> {
    vec![
        ModelEvent::TextDelta("fix: update x".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]
}

async fn run_local_commit(
    request: Request<Body>,
    events: Vec<ModelEvent>,
    expected_requests: usize,
) -> axum::response::Response {
    let (_directory, store) = fixtures::temp_store().await;
    let model = store
        .create_model(&model_input("qwen/qwen3-flash"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            model_id: model.model_hash,
            ..Default::default()
        })
        .await
        .unwrap();
    let provider = fake_provider::FakeProvider::default();
    provider.push(events);
    let router = commit_router(store, provider.clone()).await;
    let response = tokio::time::timeout(Duration::from_secs(5), router.oneshot(request))
        .await
        .expect("commit request did not finish")
        .unwrap();
    assert_eq!(
        provider.requests().len(),
        expected_requests,
        "HTTP {}",
        response.status()
    );
    response
}

async fn assert_commit_rejected(
    request: Request<Body>,
    events: Vec<ModelEvent>,
    expected_requests: usize,
) {
    let status = run_local_commit(request, events, expected_requests)
        .await
        .status();
    assert!(!status.is_success(), "unexpected HTTP {status}");
}

#[tokio::test]
async fn insufficient_reply_budget_rejects_commit_before_sending() {
    let mut request = commit_message_request(diff_request("diff --git a/x.rs"));
    request
        .headers_mut()
        .insert("connect-timeout-ms", "1".parse().unwrap());
    assert_commit_rejected(request, successful_commit(), 0).await;
}

#[tokio::test]
async fn non_numeric_timeout_rejects_commit_before_sending() {
    let mut request = commit_message_request(diff_request("diff --git a/x.rs"));
    request
        .headers_mut()
        .insert("connect-timeout-ms", "invalid".parse().unwrap());
    assert_commit_rejected(request, successful_commit(), 0).await;
}

#[tokio::test]
async fn oversized_commit_body_is_rejected_before_sending() {
    let request = commit_message_request(diff_request(&"x".repeat(MAX_REQUEST_BYTES + 1)));
    assert_commit_rejected(request, successful_commit(), 0).await;
}

#[tokio::test]
async fn small_connect_gzip_commit_is_generated_locally() {
    let request = gzip_commit_request(diff_request("diff --git a/x.rs b/x.rs"));
    let response = run_local_commit(request, successful_commit(), 1).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let result = ai::WriteGitCommitMessageResponse::decode(body).unwrap();
    assert_eq!(result.commit_message, "fix: update x");
}

#[tokio::test]
async fn oversized_decoded_connect_gzip_commit_is_rejected_before_sending() {
    let decoded_size = MAX_REQUEST_BYTES + 1;
    let mut message = ai::WriteGitCommitMessageRequest {
        diffs: vec!["x".repeat(decoded_size)],
        ..Default::default()
    };
    let overhead = message.encoded_len() - decoded_size;
    message.diffs[0].truncate(decoded_size - overhead);
    assert_eq!(message.encoded_len(), decoded_size);
    assert_commit_rejected(gzip_commit_request(message), successful_commit(), 0).await;
}

#[tokio::test]
async fn oversized_commit_text_is_rejected_across_deltas() {
    assert_commit_rejected(
        commit_message_request(diff_request("diff --git a/x.rs")),
        vec![
            ModelEvent::TextDelta("x".repeat(128 * 1024)),
            ModelEvent::TextDelta("y".repeat(128 * 1024)),
            ModelEvent::TextDelta("!".into()),
            ModelEvent::Done(FinishReason::Stop),
        ],
        1,
    )
    .await;
}

#[tokio::test]
async fn length_limit_rejects_partial_commit_text() {
    assert_commit_rejected(
        commit_message_request(diff_request("diff --git a/x.rs")),
        vec![
            ModelEvent::TextDelta("fix: partial".into()),
            ModelEvent::Done(FinishReason::Length),
        ],
        1,
    )
    .await;
}

#[tokio::test]
async fn stream_without_done_rejects_partial_commit_text() {
    assert_commit_rejected(
        commit_message_request(diff_request("diff --git a/x.rs")),
        vec![ModelEvent::TextDelta("fix: partial".into())],
        1,
    )
    .await;
}

#[tokio::test]
async fn tool_arguments_without_tool_start_reject_commit_text() {
    assert_commit_rejected(
        commit_message_request(diff_request("diff --git a/x.rs")),
        vec![
            ModelEvent::TextDelta("fix: update x".into()),
            ModelEvent::ToolCallArgumentsDelta {
                index: 0,
                delta: "{}".into(),
            },
            ModelEvent::Done(FinishReason::Stop),
        ],
        1,
    )
    .await;
}

#[tokio::test]
async fn commit_message_is_generated_through_configured_model() {
    let (_directory, store) = fixtures::temp_store().await;
    let created = store
        .create_model(&model_input("qwen/qwen3-flash"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            model_id: created.model_hash.clone(),
            prompt: String::new(),
            prompt_locale: CommitPromptLocale::ZhCn,
            ..Default::default()
        })
        .await
        .unwrap();
    let provider = fake_provider::FakeProvider::default();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("```\nCommit message: feat: 新增提交引擎\n```".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let router = commit_router(store, provider.clone()).await;

    let response = post_commit_message(router, diff_request("diff --git a/engine.rs")).await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let decoded: ai::WriteGitCommitMessageResponse = prost::Message::decode(&body[..]).unwrap();
    assert_eq!(decoded.commit_message, "feat: 新增提交引擎");

    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].prompt.instructions,
        DEFAULT_COMMIT_PROMPT_ZH_CN.trim()
    );
    let ProjectedContent::Parts(parts) = &requests[0].history[0].content else {
        panic!("expected user text parts");
    };
    let ContentPart::Text { text } = &parts[0] else {
        panic!("expected text part");
    };
    assert!(text.contains("diff --git a/engine.rs"));
    assert!(text.contains("- feat: 上一次提交"));
}

#[tokio::test]
async fn saved_diff_limit_includes_headings_separators_and_truncation_notice() {
    let (_directory, store) = fixtures::temp_store().await;
    let model = store
        .create_model(&model_input("qwen/qwen3-flash"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            model_id: model.model_hash,
            diff_limit: 1_000,
            ..Default::default()
        })
        .await
        .unwrap();
    let provider = fake_provider::FakeProvider::default();
    provider.push(successful_commit());
    let router = commit_router(store, provider.clone()).await;
    let request = ai::WriteGitCommitMessageRequest {
        diffs: vec![
            "first".into(),
            "second".into(),
            "改".repeat(80_000),
            "outside budget".into(),
        ],
        ..Default::default()
    };
    let response = post_commit_message(router, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    let ProjectedContent::Parts(parts) = &requests[0].history[0].content else {
        panic!("expected user text parts");
    };
    let ContentPart::Text { text } = &parts[0] else {
        panic!("expected text part");
    };
    let (_, diffs) = text.split_once("Diffs:\n").unwrap();
    assert!(
        diffs.starts_with("--- Diff 1 ---\nfirst\n\n--- Diff 2 ---\nsecond\n\n--- Diff 3 ---\n改")
    );
    assert!(diffs.ends_with("...[truncated]"));
    assert!(!diffs.contains("outside budget"));
    assert_eq!(diffs.chars().count(), 1_000);
}

#[tokio::test]
async fn custom_prompt_and_model_from_commit_settings_are_used() {
    let (_directory, store) = fixtures::temp_store().await;
    let created = store
        .create_model(&model_input("qwen/qwen3-coder"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            model_id: created.model_hash,
            prompt: "自定义提交提示词".into(),
            prompt_locale: CommitPromptLocale::ZhCn,
            ..Default::default()
        })
        .await
        .unwrap();
    let provider = fake_provider::FakeProvider::default();
    provider.push(vec![
        ModelEvent::TextDelta("chore: 清理旧代码".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let router = commit_router(store, provider.clone()).await;

    let response = post_commit_message(router, diff_request("diff --git a/old.rs")).await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let decoded: ai::WriteGitCommitMessageResponse = prost::Message::decode(&body[..]).unwrap();
    assert_eq!(decoded.commit_message, "chore: 清理旧代码");
    assert_eq!(
        provider.requests()[0].prompt.instructions,
        "自定义提交提示词"
    );
}

#[tokio::test]
async fn empty_diffs_are_rejected_when_generating() {
    let (_directory, store) = fixtures::temp_store().await;
    let created = store
        .create_model(&model_input("qwen/qwen3-flash"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            model_id: created.model_hash,
            prompt: String::new(),
            prompt_locale: CommitPromptLocale::ZhCn,
            ..Default::default()
        })
        .await
        .unwrap();
    let provider = fake_provider::FakeProvider::default();
    let router = commit_router(store, provider).await;

    let response = post_commit_message(router, ai::WriteGitCommitMessageRequest::default()).await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("diffs are required"));
}

#[tokio::test]
async fn tool_call_events_are_rejected() {
    let (_directory, store) = fixtures::temp_store().await;
    let created = store
        .create_model(&model_input("qwen/qwen3-flash"))
        .await
        .unwrap();
    store
        .set_commit_settings(CommitSettings {
            model_id: created.model_hash,
            prompt: String::new(),
            prompt_locale: CommitPromptLocale::ZhCn,
            ..Default::default()
        })
        .await
        .unwrap();
    let provider = fake_provider::FakeProvider::default();
    provider.push(vec![ModelEvent::ToolCallStart {
        index: 0,
        call_id: "call-1".into(),
        name: "shell".into(),
    }]);
    let router = commit_router(store, provider).await;

    let response = post_commit_message(router, diff_request("diff --git a/x.rs")).await;

    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("must not invoke tools"));
}

#[tokio::test]
async fn unconfigured_model_is_rejected() {
    let (_directory, store) = fixtures::temp_store().await;
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES ('commit_settings', ?, 1)",
    )
    .bind(r#"{"model_id":"missing-hash"}"#)
    .execute(store.pool())
    .await
    .unwrap();
    let provider = fake_provider::FakeProvider::default();
    let router = commit_router(store, provider.clone()).await;

    let response = post_commit_message(router, diff_request("diff --git a/x.rs")).await;

    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(provider.requests().is_empty());
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("missing-hash"));
}
