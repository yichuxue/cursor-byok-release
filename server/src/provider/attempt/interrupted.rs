use std::time::Duration;

use axum::http::{header, Response, StatusCode};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
    time,
};

use super::*;
use crate::{
    calls::external,
    model::{ChannelInput, SendState},
    provider::CallScope,
    store::Store,
};

const PREFIX: &str = concat!(
    "event: error\r\n",
    "data: {\"error\":\"private\",\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":4}}\r\n\r\n",
    "data: {\"usage\":{\"completion_tokens\":0}}\n\n",
    "data: {\"usage\":{\"prompt_tokens\":99,\"completion_tokens\":99}}",
);

#[derive(Clone, Copy)]
enum End {
    Revoke,
    Timeout,
    Disconnect,
    Drop,
    Eof,
}

#[tokio::test]
async fn revoked_grant_keeps_complete_error_frames_but_not_the_partial_tail() {
    check(End::Revoke).await;
}

#[tokio::test]
async fn request_timeout_keeps_complete_error_frames_but_not_the_partial_tail() {
    check(End::Timeout).await;
}

#[tokio::test]
async fn disconnected_error_response_keeps_complete_frames_but_not_the_partial_tail() {
    check(End::Disconnect).await;
}

#[tokio::test]
async fn dropped_error_response_keeps_complete_frames_but_not_the_partial_tail() {
    check(End::Drop).await;
}

#[tokio::test]
async fn normal_eof_preserves_error_bytes_and_never_double_counts() {
    check(End::Eof).await;
}

#[tokio::test]
async fn invalid_or_oversized_events_stop_accounting_without_erasing_earlier_usage() {
    let protocol = ProviderType::OpenAiChat;
    for invalid in [b"data: \xff\n\n".to_vec(), vec![b'x'; 8 * 1024 * 1024 + 1]] {
        let mut observer = ErrorSseUsage::default();
        let mut chunk = b"data: {\"usage\":{\"prompt_tokens\":7}}\n\n".to_vec();
        chunk.extend_from_slice(&invalid);
        let report = observer
            .update(protocol, Some(&chunk))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(report.input_tokens, Some(7));
        assert!(report.output_tokens.is_none() && report.total_tokens.is_none());
        let later = b"\n\ndata: {\"usage\":{\"completion_tokens\":4}}\n\n";
        assert!(observer
            .update(protocol, Some(later))
            .await
            .unwrap()
            .is_none());
        assert!(observer.update(protocol, None).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn gemini_error_frames_reconcile_split_candidates_and_keep_reported_totals() {
    use serde_json::json;

    let mut observer = ErrorSseUsage::default();
    let protocol = ProviderType::Gemini;
    for (fields, output, total) in [
        (
            json!({"promptTokenCount":7,"candidatesTokenCount":3}),
            None,
            None,
        ),
        (json!({"thoughtsTokenCount":2}), Some(5), Some(12)),
        (json!({"candidatesTokenCount":0}), Some(2), Some(9)),
        (json!({"totalTokenCount":14}), Some(2), Some(14)),
        (json!({"thoughtsTokenCount":0}), Some(0), Some(14)),
        (json!({"totalTokenCount":0}), Some(0), Some(0)),
        (json!({"candidatesTokenCount":4}), Some(4), Some(0)),
    ] {
        let frame = json!({"usageMetadata":fields});
        let event = format!("data: {frame}\n\n");
        let report = observer
            .update(protocol, Some(event.as_bytes()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(report.input_tokens, Some(7));
        assert_eq!(report.output_tokens, output);
        assert_eq!(report.total_tokens, total);
    }
}

#[tokio::test]
async fn only_framed_reports_from_the_declared_protocol_update_error_usage() {
    let protocol = ProviderType::OpenAiChat;
    let mut observer = ErrorSseUsage::default();
    let json = b"{\"usage\":{\"prompt_tokens\":7}}\n\n";
    let event = b"data: {\"usage\":{\"prompt_tokens\":7}}\r\r";
    assert!(observer
        .update(protocol, Some(json))
        .await
        .unwrap()
        .is_none());
    assert!(observer
        .update(protocol, Some(event))
        .await
        .unwrap()
        .is_none());
    let report = observer.update(protocol, None).await.unwrap().unwrap();
    assert_eq!(report.input_tokens, Some(7));
    assert!(observer.update(protocol, None).await.unwrap().is_none());
}

fn gated(mut response: reqwest::Response) -> (reqwest::Response, oneshot::Receiver<()>) {
    let status = response.status();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let media = response.headers()[header::CONTENT_TYPE].clone();
    let (observed, ready) = oneshot::channel();
    let chunks = async_stream::stream! {
        let mut prefix = Vec::new();
        while prefix.len() < PREFIX.len() {
            prefix.extend_from_slice(&response.chunk().await.unwrap().unwrap());
        }
        assert_eq!(prefix, PREFIX.as_bytes());
        let mut bytes = Bytes::from(prefix);
        let split = PREFIX.find("\r\n\r\n").unwrap() + 3;
        yield Ok::<_, reqwest::Error>(bytes.split_to(split));
        yield Ok(bytes);
        observed.send(()).unwrap();
        match response.chunk().await {
            Ok(Some(chunk)) => {
                yield Ok(chunk);
                assert!(response.chunk().await.unwrap().is_none());
            }
            Ok(None) => {}
            Err(error) => yield Err(error),
        }
    };
    let response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, media)
        .body(reqwest::Body::wrap_stream(chunks))
        .unwrap();
    (response.into(), ready)
}

async fn check(end: End) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (release, gate) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert!(socket.read(&mut [0; 2048]).await.unwrap() > 0);
        let response = format!(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: Text/Event-Stream; charset=utf-8\r\nContent-Length: {}\r\n\r\n{PREFIX}",
            PREFIX.len() + 1
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        if gate.await.is_ok() && matches!(end, End::Eof) {
            socket.write_all(b"\n").await.unwrap();
        }
    });
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("test.db").display());
    let store = Store::connect(&url).await.unwrap();
    store.set_detailed_logging(true).await.unwrap();
    let channel = ChannelInput {
        id: None,
        name: "local".into(),
        protocol: ProviderType::OpenAiChat,
        base_url: format!("http://{address}/v1"),
        use_full_url: false,
        api_key: uuid::Uuid::new_v4().simple().to_string(),
    };
    store.save_channel(channel, &["test".into()]).await.unwrap();
    let (channels, models) = store.channel_catalog().await.unwrap();
    let saved_channel = &channels[0];
    let binding = store
        .model_binding(&models[0].model_hash)
        .await
        .unwrap()
        .unwrap();
    let url = binding.config.request_url().unwrap();
    let (call, parameters) = external::native(&binding.config, &url, &Value::Null);
    let id = call.call_id.clone();
    let scope = CallScope::default();
    let (recorder, _) = scope
        .start_model(&store, call, &binding, &CancellationToken::new())
        .await
        .unwrap();
    let recorder = recorder.with_parameters(parameters);
    let client = reqwest::Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let response = CallRecorder::send_request(client.get(url), Some(&recorder))
        .await
        .unwrap();
    let (response, ready) = gated(response);
    let mut read = Box::pin(async {
        tokio::select! {
            biased;
            error = recorder.revocation() => Err(error),
            result = bounded_response(response, Some(&recorder)) => result,
        }
    });
    tokio::select! {
        signal = time::timeout(Duration::from_secs(5), ready) => signal.unwrap().unwrap(),
        _ = &mut read => panic!("429 body ended before the gate"),
    }
    let kind = match end {
        End::Revoke => {
            let replaced = ChannelInput {
                id: Some(saved_channel.id.clone()),
                name: saved_channel.name.clone(),
                protocol: saved_channel.protocol,
                base_url: saved_channel.base_url.clone(),
                use_full_url: saved_channel.use_full_url,
                api_key: uuid::Uuid::new_v4().simple().to_string(),
            };
            store
                .save_channel_draft(
                    replaced,
                    &["test".into()],
                    &saved_channel.revision,
                    &std::collections::BTreeMap::new(),
                )
                .await
                .unwrap();
            None
        }
        End::Timeout => {
            time::pause();
            time::advance(Duration::from_secs(31)).await;
            time::resume();
            Some("timeout")
        }
        End::Disconnect | End::Eof => {
            release.send(()).unwrap();
            Some("provider")
        }
        End::Drop => None,
    };
    if matches!(end, End::Drop) {
        drop(read);
        drop(scope);
        store.pending_cancellations.close();
        store.pending_cancellations.wait().await;
    } else {
        let result = time::timeout(Duration::from_secs(5), read).await.unwrap();
        let error = if matches!(end, End::Eof) {
            assert_eq!(result.unwrap(), format!("{PREFIX}\n"));
            Error::Provider("upstream returned 429".into())
        } else {
            result.unwrap_err()
        };
        recorder.failed(&error).await.unwrap();
    }
    server.abort();
    let call = store.llm_call(&id).await.unwrap().unwrap();
    let eof = i64::from(matches!(end, End::Eof));
    assert_eq!(
        call.status,
        if kind.is_some() { "error" } else { "cancelled" }
    );
    assert_eq!(call.error_kind.as_deref(), kind);
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!(call.http_status, Some(429));
    assert_eq!(call.response_bytes, PREFIX.len() as i64 + eof);
    assert_eq!(call.stream_event_count, 2 + eof);
    assert_eq!(call.input_tokens, Some(7));
    assert_eq!(call.output_tokens, Some(0));
    assert_eq!(call.total_tokens, Some(7));
    assert!(call.estimated_cost_usd.is_some());
    assert!(call.first_text_at_ms.is_none() && call.finish_reason.is_none());
    assert!(call.response_model_id.is_none() && call.finished_at_ms.is_some());
    assert!(!call
        .error_message
        .as_deref()
        .unwrap_or_default()
        .contains("private"));
    assert!(store.llm_call_chunks(&id).await.unwrap().is_empty());
    let attempts = store.llm_call_attempts(&id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.error_kind, call.error_kind);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.http_status, call.http_status);
    assert_eq!(attempt.response_bytes, call.response_bytes);
    assert_eq!(attempt.stream_event_count, call.stream_event_count);
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    store.close().await;
}
