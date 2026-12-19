use super::*;
use crate::model::{SendState, OPENAI_CHAT_ENDPOINT};
use axum::{routing::post, Router};
use serde_json::json;
use tokio::time;

const FIRST: &[u8] = b"data: {\"model\":\"served\",\"choices\":[{\"delta\":{\"content\":\"partial\"}}],\"usage\":{\"prompt_tokens\":7}}\n\n";

async fn chat_binding(store: &Store, destination: &str) -> ModelBinding {
    let input = serde_json::from_value(json!({
        "type":"openai", "display_name":"Test", "model_id":"test", "tooltip_data":"Test",
        "openai_endpoint":OPENAI_CHAT_ENDPOINT, "base_url":format!("http://{destination}"),
        "api_key":uuid::Uuid::new_v4().simple().to_string()
    }))
    .unwrap();
    let model = store.create_model(&input).await.unwrap();
    store
        .model_binding(&model.model_hash)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn native_stream_keeps_the_original_terminal_write_error() {
    check_stream_error(b"data: [DONE]\n\n", true).await;
    check_stream_error(b"event: error\ndata: {}\n\n", true).await;
}

#[tokio::test]
async fn native_stream_still_records_invalid_framing_as_provider_failure() {
    check_stream_error(b"data: \xff\n\n", false).await;
}

async fn check_stream_error(frame: &'static [u8], reject_completion: bool) {
    let (sender, mut sends) = tokio::sync::mpsc::unbounded_channel();
    let upstream = Router::new().route(
        OPENAI_CHAT_ENDPOINT,
        post(move || {
            sender.send(()).unwrap();
            async move { ([(header::CONTENT_TYPE, "text/event-stream")], frame) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("test.db").display());
    let store = Store::connect(&url).await.unwrap();
    let binding = chat_binding(&store, &destination).await;
    if reject_completion {
        sqlx::query(
            "CREATE TRIGGER reject_completion BEFORE UPDATE OF status ON llm_call_attempts
             WHEN NEW.status IN ('completed', 'error')
             BEGIN SELECT RAISE(ABORT, 'injected terminal write failure'); END",
        )
        .execute(store.pool())
        .await
        .unwrap();
    }
    let timeout = Duration::from_secs(5);
    let forwarder = NativeForwarder::new(
        store.clone(),
        NetworkClients::new(store.clone()),
        timeout,
        timeout,
    );
    let response = forwarder
        .forward(
            Protocol::Chat,
            &HeaderMap::new(),
            json!({"model":"test","messages":[],"stream":true}),
            &binding,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut chunks = response.into_body().into_data_stream();
    let error = chunks.next().await.unwrap().unwrap_err();
    drop(chunks);
    server.abort();
    assert!(sends.try_recv().is_ok() && sends.is_empty());
    let expected = if reject_completion {
        "injected terminal write failure"
    } else {
        "invalid native SSE framing"
    };
    assert!(error.to_string().contains(expected), "{error}");
    store.pending_cancellations.close();
    store.pending_cancellations.wait().await;
    let calls = store.llm_calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.send_state, SendState::ResponseReceived);
    let status = if reject_completion {
        "running"
    } else {
        "error"
    };
    assert_eq!(call.status, status);
    assert_eq!(
        call.error_kind.as_deref(),
        (!reject_completion).then_some("provider")
    );
    let attempts = store.llm_call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, call.status);
    assert_eq!(attempts[0].error_kind, call.error_kind);
    store.close().await;
    if reject_completion {
        let reopened = Store::connect(&url).await.unwrap();
        let recovered = reopened.llm_call(&call.call_id).await.unwrap().unwrap();
        assert_eq!(recovered.status, "interrupted");
        let attempts = reopened.llm_call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts[0].status, recovered.status);
        reopened.close().await;
    }
}

#[tokio::test]
async fn native_stream_idle_timeout_keeps_partial_usage_without_retry() {
    check_timeout(60, 10, "stream idle timeout").await;
}

#[tokio::test]
async fn native_request_timeout_after_headers_keeps_partial_usage_without_retry() {
    check_timeout(10, 60, "request timeout").await;
}

async fn check_timeout(request_secs: u64, idle_secs: u64, boundary: &str) {
    let (sender, mut sends) = tokio::sync::mpsc::unbounded_channel();
    let upstream = Router::new().route(
        OPENAI_CHAT_ENDPOINT,
        post(move || {
            sender.send(()).unwrap();
            async {
                let first = futures_util::stream::once(async {
                    Ok::<_, std::convert::Infallible>(Bytes::from_static(FIRST))
                });
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(first.chain(futures_util::stream::pending())),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("test.db").display());
    let store = Store::connect(&url).await.unwrap();
    let binding = chat_binding(&store, &destination).await;
    let forwarder = NativeForwarder::new(
        store.clone(),
        NetworkClients::new(store.clone()),
        Duration::from_secs(request_secs),
        Duration::from_secs(idle_secs),
    );
    let response = forwarder
        .forward(
            Protocol::Chat,
            &HeaderMap::new(),
            json!({"model":"test","messages":[],"stream":true}),
            &binding,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut chunks = response.into_body().into_data_stream();
    assert_eq!(chunks.next().await.unwrap().unwrap(), FIRST);
    let running = store
        .llm_calls(3)
        .await
        .unwrap()
        .into_iter()
        .find(|call| call.status == "running")
        .unwrap();
    assert_eq!(
        crate::calls::route(&running.call_id, running.selection_reason),
        "external_api"
    );

    time::pause();
    let mut next = std::pin::pin!(chunks.next());
    assert!(futures_util::poll!(next.as_mut()).is_pending());
    time::advance(Duration::from_secs(11)).await;
    time::resume();
    let error = time::timeout(Duration::from_secs(3), next)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains(boundary));
    assert!(sends.try_recv().is_ok() && sends.is_empty());
    let call = store.llm_call(&running.call_id).await.unwrap().unwrap();
    assert_eq!(call.status, "error");
    assert_eq!(call.error_kind.as_deref(), Some("timeout"));
    let message = call.error_message.as_deref().unwrap();
    assert!(message.contains(boundary) && message.contains("10000 ms"));
    assert!(!message.contains("partial"));
    assert!(call.finish_reason.is_none() && call.finished_at_ms.is_some());
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert!(call.request_started_at_ms.is_some() && call.response_headers_at_ms.is_some());
    assert!(call.first_text_at_ms.is_some() && call.ttft_ms.is_some());
    assert_eq!(call.http_status, Some(200));
    assert_eq!(call.response_model_id.as_deref(), Some("served"));
    assert_eq!(call.response_bytes, FIRST.len() as i64);
    assert_eq!(call.input_tokens, Some(7));
    assert!(call.output_tokens.is_none() && call.total_tokens.is_none());
    assert!(call.estimated_cost_usd.is_none());
    let attempts = store.llm_call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.attempt_index, 1);
    assert_eq!(attempt.destination.as_ref(), Some(&destination));
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.error_kind, call.error_kind);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.http_status, call.http_status);
    assert_eq!(attempt.first_text_at_ms, call.first_text_at_ms);
    assert_eq!(attempt.finished_at_ms, call.finished_at_ms);
    assert_eq!(attempt.response_bytes, call.response_bytes);
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    assert_eq!(store.llm_calls(3).await.unwrap().len(), 1);
    server.abort();
    store.close().await;
}
