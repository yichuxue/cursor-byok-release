use super::*;
use axum::{Extension, Router, body::to_bytes, http::StatusCode, routing::post};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

use crate::{
    backend::proxy::CursorProxy,
    calls::CallStatus,
    providers::{AddModelInput, ProtocolKind},
};

async fn mock_openai_sse_server(
    sse_body: String,
) -> (String, tokio::sync::oneshot::Receiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0_u8; 32_768];
        let read = socket.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..read]).into_owned();
        let _ = tx.send(req);
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse_body.len(),
            sse_body
        );
        socket.write_all(resp.as_bytes()).await.unwrap();
    });
    (format!("http://{addr}"), rx)
}

async fn mock_upstream_proto_server(
    reply_message: &str,
) -> (String, tokio::sync::oneshot::Receiver<String>) {
    let payload = WriteGitCommitMessageResponse {
        commit_message: reply_message.to_owned(),
    }
    .encode_to_vec();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0_u8; 16_384];
        let read = socket.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..read]).into_owned();
        let _ = tx.send(req);
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/proto\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        socket.write_all(header.as_bytes()).await.unwrap();
        socket.write_all(&payload).await.unwrap();
    });
    (format!("http://{addr}"), rx)
}

fn openai_text_sse(text: &str) -> String {
    let delta_chunk = json!({
        "id": "chatcmpl-commit-1",
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": text }
        }]
    });
    let done_chunk = json!({
        "id": "chatcmpl-commit-1",
        "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
    });
    format!("data: {delta_chunk}\n\ndata: {done_chunk}\n\ndata: [DONE]\n\n")
}

fn test_router(
    catalog: Arc<CatalogSettings>,
    providers: ProviderStore,
    calls: CallStore,
    proxy: CursorProxy,
) -> Router {
    Router::new()
        .route(COMMIT_MESSAGE_PATHS[0], post(generate))
        .layer(Extension(catalog))
        .layer(Extension(providers))
        .layer(Extension(calls))
        .layer(Extension(proxy))
}

fn sample_request_bytes() -> Vec<u8> {
    WriteGitCommitMessageRequest {
        diffs: vec![
            "diff --git a/src/main.rs b/src/main.rs\n+fn hello() {}".into(),
            "   ".into(),
        ],
        previous_commit_messages: (1..=10).map(|idx| format!("feat: commit {idx}")).collect(),
        explicit_context: Some(ExplicitContext {
            context: "Use conventional commits.".into(),
            repo_context: Some("Scope names are lowercase.".into()),
            rules: vec![
                CursorRule {
                    name: "commit-style".into(),
                    description: "commit style".into(),
                    body: Some("Keep subject under 72 chars.".into()),
                    always_apply: Some(true),
                    full_path: Some(".cursor/rules/commit.mdc".into()),
                },
                CursorRule {
                    name: "ignored-rule".into(),
                    description: "not always applied".into(),
                    body: Some("Should not be included".into()),
                    always_apply: Some(false),
                    full_path: None,
                },
            ],
            mode_specific_context: None,
        }),
    }
    .encode_to_vec()
}

#[tokio::test]
async fn generate_uses_configured_byok_model_strips_fences_and_records_call() {
    let dir = tempfile::tempdir().unwrap();
    let sse = openai_text_sse("```text\nfeat(backend): add commit message takeover\n```");
    let (origin, req_rx) = mock_openai_sse_server(sse).await;

    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "local-test",
            &origin,
            ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-test-secret"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![AddModelInput {
                id: "fast-writer".into(),
                display_name: "Fast Writer".into(),
                ..AddModelInput::default()
            }],
        )
        .unwrap();
    let model_id = format!("custom:{pid}/fast-writer");

    let catalog = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    catalog.set_commit_message_model(Some(model_id)).unwrap();
    catalog
        .set_commit_message_reasoning_effort(Some("medium".into()))
        .unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));

    let app = test_router(catalog, providers, calls.clone(), CursorProxy::default());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(COMMIT_MESSAGE_PATHS[0])
                .header("content-type", "application/proto")
                .body(Body::from(sample_request_bytes()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let decoded = WriteGitCommitMessageResponse::decode(body).unwrap();
    assert_eq!(
        decoded.commit_message,
        "feat(backend): add commit message takeover"
    );

    let upstream_req = req_rx.await.unwrap();
    assert!(upstream_req.contains("Use conventional commits."));
    assert!(upstream_req.contains("Scope names are lowercase."));
    assert!(upstream_req.contains("Keep subject under 72 chars."));
    assert!(!upstream_req.contains("Should not be included"));
    assert!(upstream_req.contains("feat: commit 8"));
    assert!(!upstream_req.contains("feat: commit 9"));
    assert!(upstream_req.contains("fn hello()"));
    assert!(
        upstream_req.contains(r#""reasoning_effort":"medium""#),
        "configured reasoning effort must be forwarded: {upstream_req}"
    );

    let snapshot = calls.snapshot(10).await;
    assert_eq!(snapshot.calls.len(), 1);
    assert_eq!(snapshot.calls[0].status, CallStatus::Completed);
    assert_eq!(snapshot.calls[0].run_id, "commit-message");
    assert_eq!(
        snapshot.calls[0].reasoning_effort.as_deref(),
        Some("medium")
    );
}

#[tokio::test]
async fn generate_forwards_upstream_when_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let (upstream_origin, req_rx) = mock_upstream_proto_server("chore: upstream message").await;
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let catalog = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    let calls = CallStore::at(dir.path().join("calls.db"));

    let app = test_router(
        catalog,
        providers,
        calls.clone(),
        CursorProxy::at(&upstream_origin),
    );
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(COMMIT_MESSAGE_PATHS[0])
                .header("content-type", "application/proto")
                .body(Body::from(sample_request_bytes()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let decoded = WriteGitCommitMessageResponse::decode(body).unwrap();
    assert_eq!(decoded.commit_message, "chore: upstream message");

    let forwarded = req_rx.await.unwrap();
    assert!(forwarded.contains("POST /aiserver.v1.AiService/WriteGitCommitMessage"));
    assert_eq!(calls.snapshot(10).await.calls.len(), 0);
}

#[tokio::test]
async fn generate_returns_empty_without_calling_model_when_diffs_are_blank() {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let catalog = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    catalog
        .set_commit_message_model(Some("custom:missing/model".to_owned()))
        .unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));

    let req_bytes = WriteGitCommitMessageRequest {
        diffs: vec!["   \n  ".into()],
        previous_commit_messages: Vec::new(),
        explicit_context: None,
    }
    .encode_to_vec();

    let app = test_router(catalog, providers, calls.clone(), CursorProxy::default());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(COMMIT_MESSAGE_PATHS[0])
                .header("content-type", "application/proto")
                .body(Body::from(req_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let decoded = WriteGitCommitMessageResponse::decode(body).unwrap();
    assert_eq!(decoded.commit_message, "");
    assert_eq!(calls.snapshot(10).await.calls.len(), 0);
}

#[tokio::test]
async fn generate_returns_bad_request_when_configured_model_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let catalog = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    catalog
        .set_commit_message_model(Some("custom:missing/model".to_owned()))
        .unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));

    let app = test_router(catalog, providers, calls, CursorProxy::default());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(COMMIT_MESSAGE_PATHS[0])
                .header("content-type", "application/proto")
                .body(Body::from(sample_request_bytes()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn generate_fails_cleanly_when_model_returns_only_whitespace() {
    let dir = tempfile::tempdir().unwrap();
    let sse = openai_text_sse("   \n  ");
    let (origin, _req_rx) = mock_openai_sse_server(sse).await;

    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "local-test",
            &origin,
            ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-test-secret"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![AddModelInput {
                id: "fast-writer".into(),
                display_name: "Fast Writer".into(),
                ..AddModelInput::default()
            }],
        )
        .unwrap();

    let catalog = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
    catalog
        .set_commit_message_model(Some(format!("custom:{pid}/fast-writer")))
        .unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));

    let app = test_router(catalog, providers, calls, CursorProxy::default());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(COMMIT_MESSAGE_PATHS[0])
                .header("content-type", "application/proto")
                .body(Body::from(sample_request_bytes()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
}

#[test]
fn truncate_chars_respects_utf8_boundaries() {
    let text = "abc🎉中文def";
    assert_eq!(truncate_chars(text, 4), "abc🎉");
    assert_eq!(truncate_chars(text, 5), "abc🎉中");
    assert_eq!(truncate_chars(text, 100), text);
}

fn always_rule(name: &str, full_path: Option<&str>, body: &str) -> CursorRule {
    CursorRule {
        name: name.into(),
        full_path: full_path.map(str::to_owned),
        body: Some(body.into()),
        always_apply: Some(true),
        ..CursorRule::default()
    }
}

#[test]
fn format_explicit_context_trims_filters_and_truncates_at_boundaries() {
    let fmt = |input: &ExplicitContext| format_explicit_context(Some(input));
    assert_eq!(format_explicit_context(None), None);
    let mut skipped = always_rule("skip", None, "ignored");
    skipped.always_apply = Some(false);
    let mut ctx = ExplicitContext {
        context: " \n\t ".into(),
        repo_context: Some("  ".into()),
        mode_specific_context: Some("\n".into()),
        rules: vec![always_rule("empty", None, "  "), skipped.clone()],
    };
    assert_eq!(fmt(&ctx), None);

    skipped.always_apply = None;
    ctx.context = "  personal  ".into();
    ctx.mode_specific_context = Some("  mode  ".into());
    ctx.rules = vec![
        always_rule("fallback", Some("  .cursor/a.mdc  "), "  from path  "),
        always_rule("  by-name  ", Some("  "), "  from name  "),
        always_rule("", None, "  bare  "),
        skipped,
    ];
    assert_eq!(
        fmt(&ctx).as_deref(),
        Some("personal\n\nmode\n\n[.cursor/a.mdc]\nfrom path\n\n[by-name]\nfrom name\n\nbare")
    );

    let near_full = "a".repeat(MAX_EXPLICIT_CONTEXT_CHARS - 1);
    ctx.context = near_full.clone();
    ctx.mode_specific_context = None;
    ctx.rules = vec![always_rule("empty", None, "  ")];
    assert_eq!(fmt(&ctx).as_deref(), Some(near_full.as_str()));
    ctx.repo_context = Some("next".into());
    assert_eq!(fmt(&ctx), Some(format!("{near_full}\n")));

    let prefix = "b".repeat(MAX_EXPLICIT_CONTEXT_CHARS - 5);
    ctx.context = prefix.clone();
    ctx.repo_context = None;
    ctx.rules = vec![
        always_rule("", Some("🎉中文.mdc"), "body"),
        always_rule("later", None, "never reached"),
    ];
    let label_out = fmt(&ctx).unwrap();
    assert_eq!(label_out.chars().count(), MAX_EXPLICIT_CONTEXT_CHARS);
    assert_eq!(label_out, format!("{prefix}\n\n[🎉中"));

    ctx.rules = vec![always_rule("", Some("x"), "body")];
    assert_eq!(fmt(&ctx), Some(format!("{prefix}\n\n[x]")));
}

#[test]
fn clean_commit_message_strips_code_fences_and_cr() {
    assert_eq!(
        clean_commit_message("```gitcommit\r\nfix: handle edge case\r\n\r\nDetails here.\r\n```"),
        "fix: handle edge case\n\nDetails here."
    );
    assert_eq!(clean_commit_message("  chore: tidy  \r\n"), "chore: tidy");
}
