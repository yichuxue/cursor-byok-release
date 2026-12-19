use std::{future::Future, time::Duration};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use super::{tests::*, *};

#[path = "usage_retry.rs"]
mod usage_retry;

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn upstream(store: Store, call_id: &str) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let call_id = call_id.to_owned();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        let attempts = store.llm_call_attempts(&call_id).await.unwrap();
        let attempt = attempts.last().unwrap();
        assert_eq!(attempt.status, "running");
        assert_eq!(attempt.send_state, SendState::SendStarted);
        assert!(attempt.request_started_at_ms.is_some());
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    (format!("http://{address}"), server)
}

async fn drop_before_commit_ack(store: &Store, operation: impl Future, visible: &str) {
    let mut readers = Vec::new();
    for _ in 1..store.pool().options().get_max_connections() {
        readers.push(store.pool().acquire().await.unwrap());
    }
    let mut writer = store.pool().acquire().await.unwrap();
    let (entered, committing) = tokio::sync::oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let mut gate = Some(entered);
    let timeout = Duration::from_secs(5);
    writer
        .lock_handle()
        .await
        .unwrap()
        .set_commit_hook(move || {
            let Some(entered) = gate.take() else {
                return true;
            };
            entered.send(()).is_ok() && resume.recv_timeout(timeout).is_ok()
        });
    drop(writer);
    tokio::pin!(operation);
    tokio::time::timeout(timeout, async {
        tokio::select! {
            ready = committing => ready.unwrap(),
            _ = &mut operation => panic!("operation finished before its commit"),
        }
        release.send(()).unwrap();
        let mut reader = readers.pop().unwrap();
        while !sqlx::query_scalar::<_, bool>(visible)
            .fetch_one(&mut *reader)
            .await
            .unwrap()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_attempt_is_durable_before_http_and_uncertain_delivery_cannot_be_repeated() {
    let (_directory, store, recorder) = started_call("durable").await;
    store.set_detailed_logging(true).await.unwrap();
    let (url, server) = upstream(store.clone(), "durable").await;
    CallRecorder::send_request(client().get(&url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    let error = CallRecorder::send_request(client().get(&url), Some(&recorder))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("refusing to resend"));
    recorder.completed(FinishReason::Stop).await.unwrap();
    let attempts = store.llm_call_attempts("durable").await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].attempt_index, 1);
    assert_eq!(attempts[0].status, "completed");
    assert_eq!(attempts[0].send_state, SendState::ResponseReceived);
    assert_eq!(attempts[0].http_status, Some(200));
    assert_eq!(attempts[0].destination, crate::calls::destination(&url));
    assert!(attempts[0].estimated_cost_usd.is_none());
    assert_eq!(
        store
            .call_page(1, 20, Default::default())
            .await
            .unwrap()
            .total,
        1
    );
}

#[tokio::test]
async fn transport_failure_keeps_destination_but_not_the_private_request_url() {
    let (_directory, store, recorder) = started_call("failed-transport").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        assert!(socket.read(&mut request).await.unwrap() > 0);
    });
    let request = client().get(format!("http://{address}/private-path?private-option=yes"));
    let error = CallRecorder::send_request(request, Some(&recorder))
        .await
        .unwrap_err();
    server.await.unwrap();
    recorder.failed(&error).await.unwrap();
    let call = summary(&store, "failed-transport").await;
    assert_eq!(call.status, "error");
    assert!(!call.error_message.unwrap().contains("private-"));
    assert!(!format!("{error:?} {error}").contains("private-"));
    let attempts = store.llm_call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].destination, Some(address.to_string()));
    assert_eq!(attempts[0].send_state, SendState::SendStarted);
    store.close().await;
}

#[tokio::test]
async fn only_a_confirmed_pre_send_failure_allows_another_attempt() {
    let (_directory, store, recorder) = started_call("pre-send-retry").await;
    let client = client();
    let error = CallRecorder::send_request(
        client.get("http://127.0.0.1/").header("bad", "bad\nvalue"),
        Some(&recorder),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, crate::Error::Http(_)));
    let (url, server) = upstream(store.clone(), "pre-send-retry").await;
    CallRecorder::send_request(client.get(&url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    recorder
        .usage(Usage {
            input_tokens: Some(10),
            output_tokens: Some(2),
            ..Default::default()
        })
        .await
        .unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();
    let attempts = store.llm_call_attempts("pre-send-retry").await.unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].status, "error");
    assert_eq!(attempts[0].send_state, SendState::FailedBeforeSend);
    assert!(attempts[0].request_started_at_ms.is_none());
    assert!(attempts[0].input_tokens.is_none());
    assert_eq!(attempts[1].attempt_index, 2);
    assert_eq!(attempts[1].status, "completed");
    assert_eq!(attempts[1].send_state, SendState::ResponseReceived);
    assert_eq!(attempts[1].input_tokens, Some(10));
    let call = summary(&store, "pre-send-retry").await;
    assert_eq!(call.status, "completed");
    assert_eq!(call.input_tokens, Some(10));
    assert_eq!(attempts[1].estimated_cost_usd, call.estimated_cost_usd);
    assert_eq!(
        store
            .call_page(1, 20, Default::default())
            .await
            .unwrap()
            .total,
        1
    );
}

#[tokio::test]
async fn cancelled_attempt_registration_never_claims_an_http_send() {
    let (_directory, store, recorder) = started_call("blocked-registration").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let request = client().get(format!("http://{}", listener.local_addr().unwrap()));
    let write = store.writes.lock().await;
    let mut send = Box::pin(CallRecorder::send_request(request, Some(&recorder)));
    assert!(futures_util::poll!(&mut send).is_pending());
    drop(send);
    drop(write);
    recorder.cancelled().await.unwrap();

    let call = summary(&store, "blocked-registration").await;
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.send_state, SendState::Unknown);
    assert!(call.request_started_at_ms.is_none());
    assert!(call.queue_ms.is_none());
    assert!(store
        .llm_call_attempts(&call.call_id)
        .await
        .unwrap()
        .is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cancellation_during_blocked_registration_prevents_first_http_poll_and_resend() {
    let id = "cancel-during-registration";
    let (_directory, store, recorder) = started_call(id).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = client();
    let request = || {
        client
            .post(format!("http://{address}"))
            .json(&serde_json::json!({"max_tokens": 64}))
    };
    let writer = store.writes.lock().await;
    let mut send = Box::pin(tokio::task::unconstrained(CallRecorder::send_request(
        request(),
        Some(&recorder),
    )));
    assert!(futures_util::poll!(&mut send).is_pending());
    let mut cancel = Box::pin(recorder.cancelled());
    assert!(futures_util::poll!(&mut cancel).is_pending());
    drop(writer);

    tokio::select! {
        _ = listener.accept() => panic!("HTTP started after cancellation"),
        _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("cancellation stalled"),
        () = async {
            let (result, cancelled) = tokio::join!(send, cancel);
            assert!(matches!(result, Err(crate::Error::Cancelled)));
            cancelled.unwrap();
            let retry = CallRecorder::send_request(request(), Some(&recorder)).await;
            assert!(matches!(retry, Err(crate::Error::Cancelled)));
        } => {}
    }

    let call = summary(&store, id).await;
    let attempts = store.llm_call_attempts(id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.send_state, SendState::FailedBeforeSend);
    assert!(call.request_started_at_ms.is_none() && call.queue_ms.is_none());
    assert!(call.error_kind.is_none() && call.http_status.is_none());
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.finished_at_ms, call.finished_at_ms);
    assert_eq!(attempt.destination, Some(address.to_string()));
    assert!(attempt.request_started_at_ms.is_none() && attempt.max_output_tokens.is_none());
    assert!(attempt.error_kind.is_none() && attempt.http_status.is_none());
    store.close().await;
}

#[tokio::test]
async fn dropped_after_registration_commit_before_http_poll_corrects_both_records() {
    let id = "registered-but-not-polled";
    let (_directory, store, recorder) = started_call(id).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let payload = r#"{"max_tokens":123}"#;
    let request = client().post(format!("http://{address}")).body(payload);
    let guard = recorder.cancel_on_drop();
    drop_before_commit_ack(
        &store,
        CallRecorder::send_request(request, Some(&recorder)),
        "SELECT EXISTS(SELECT 1 FROM llm_call_attempts
                       WHERE send_state = 'send_started' AND max_output_tokens = 123)",
    )
    .await;
    drop(guard);
    store.pending_cancellations.close();
    store.pending_cancellations.wait().await;

    let call = summary(&store, id).await;
    let attempts = store.llm_call_attempts(id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.send_state, SendState::FailedBeforeSend);
    assert!(call.request_started_at_ms.is_none() && call.queue_ms.is_none());
    assert!(call.error_kind.is_none() && call.http_status.is_none());
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.request_started_at_ms, None);
    assert_eq!(attempt.request_bytes, Some(payload.len() as i64));
    assert_eq!(attempt.max_output_tokens, None);
    assert_eq!(attempt.destination, Some(address.to_string()));
    assert_eq!(attempt.finished_at_ms, call.finished_at_ms);
    assert!(attempt.error_kind.is_none() && attempt.http_status.is_none());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    store.close().await;
}

#[tokio::test]
async fn cancellation_after_http_poll_preserves_delivery_uncertainty() {
    let id = "polled-no-headers";
    let (_directory, store, recorder) = started_call(id).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let request = client()
        .post(format!("http://{}", listener.local_addr().unwrap()))
        .json(&serde_json::json!({"max_completion_tokens": 512}));
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            _ = CallRecorder::send_request(request, Some(&recorder)) => panic!("unexpected response"),
            _ = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                socket.read_exact(&mut [0; 1]).await.unwrap();
            } => {}
        }
    })
    .await
    .unwrap();
    recorder.cancelled().await.unwrap();
    let call = summary(&store, id).await;
    let attempts = store.llm_call_attempts(id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.send_state, SendState::SendStarted);
    assert!(call.request_started_at_ms.is_some() && call.queue_ms.is_some());
    assert_eq!(attempts[0].status, call.status);
    assert_eq!(attempts[0].send_state, call.send_state);
    assert_eq!(attempts[0].max_output_tokens, Some(512));
    assert_eq!(
        attempts[0].request_started_at_ms,
        call.request_started_at_ms
    );
    assert!(attempts[0].http_status.is_none() && call.http_status.is_none());
    store.close().await;
}

#[tokio::test]
async fn dropping_a_committed_first_text_write_counts_its_increment_once() {
    let id = "committed-first-text";
    let (_directory, store, recorder) = started_call(id).await;
    let (url, server) = upstream(store.clone(), id).await;
    CallRecorder::send_request(client().get(&url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    assert!(!recorder.detailed());
    recorder
        .usage(Usage {
            input_tokens: Some(9),
            output_tokens: Some(0),
            ..Default::default()
        })
        .await
        .unwrap();
    recorder.response_chunk(b"partial").await.unwrap();
    drop_before_commit_ack(
        &store,
        recorder.event(&ModelEvent::TextDelta("partial".into())),
        "SELECT first_text_at_ms IS NOT NULL FROM llm_calls",
    )
    .await;
    recorder.cancelled().await.unwrap();
    let call = summary(&store, id).await;
    let attempts = store.llm_call_attempts(id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!((call.response_bytes, call.stream_event_count), (7, 1));
    assert_eq!((call.input_tokens, call.output_tokens), (Some(9), Some(0)));
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.first_text_at_ms, call.first_text_at_ms);
    assert_eq!(attempt.response_bytes, call.response_bytes);
    assert_eq!(attempt.stream_event_count, call.stream_event_count);
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    store.close().await;
}

#[tokio::test]
async fn capacity_is_distinct_from_an_internal_error_on_both_records() {
    let id = "capacity";
    let (_directory, store, recorder) = started_call(id).await;
    recorder.preparing_request().await;
    recorder
        .failed(&crate::Error::Capacity("model limit reached"))
        .await
        .unwrap();
    let call = summary(&store, id).await;
    let attempts = store.llm_call_attempts(id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(call.status, "error");
    assert_eq!(call.send_state, SendState::FailedBeforeSend);
    assert_eq!(call.error_kind.as_deref(), Some("capacity"));
    assert_eq!(attempts[0].status, call.status);
    assert_eq!(attempts[0].send_state, call.send_state);
    assert_eq!(attempts[0].error_kind, call.error_kind);
    store.close().await;
}

#[tokio::test]
async fn cancelled_chunk_flush_preserves_the_buffer_and_usage_exactly_once() {
    let (_directory, store, initial) = started_call("original").await;
    initial.completed(FinishReason::Stop).await.unwrap();
    store.set_detailed_logging(true).await.unwrap();
    let mut call = initial.inner.base_call.clone();
    call.call_id = "blocked-flush".into();
    let scope = CallScope::default();
    let recorder = scope.start(store.clone(), call).await.unwrap();
    let (url, server) = upstream(store.clone(), "blocked-flush").await;
    CallRecorder::send_request(client().get(&url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    recorder
        .usage(Usage {
            input_tokens: Some(11),
            output_tokens: Some(3),
            ..Default::default()
        })
        .await
        .unwrap();
    let chunk = vec![b'x'; MAX_BUFFERED_BYTES];
    let write = store.writes.lock().await;
    let mut flush = Box::pin(recorder.response_chunk(&chunk));
    assert!(futures_util::poll!(&mut flush).is_pending());
    drop(flush);
    drop(write);
    scope.fail("timeout", "timed out").await.unwrap();
    drop(scope);

    let call = summary(&store, "blocked-flush").await;
    assert_eq!(call.status, "error");
    assert_eq!(call.error_kind.as_deref(), Some("timeout"));
    assert_eq!(call.response_bytes, chunk.len() as i64);
    assert_eq!(call.stream_event_count, 1);
    assert_eq!(call.input_tokens, Some(11));
    assert_eq!(call.output_tokens, Some(3));
    let attempts = store.llm_call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, "error");
    assert_eq!(attempts[0].error_kind.as_deref(), Some("timeout"));
    assert_eq!(attempts[0].response_bytes, call.response_bytes);
    assert_eq!(attempts[0].stream_event_count, 1);
    assert_eq!(attempts[0].output_tokens, Some(3));
    let chunks = store.llm_call_chunks(&call.call_id).await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].data.as_bytes(), chunk);
}

#[tokio::test]
async fn failed_durable_registration_never_starts_http() {
    let (_directory, store, recorder) = started_call("database-error").await;
    sqlx::query(
        "CREATE TRIGGER fail_attempt BEFORE INSERT ON llm_call_attempts
         BEGIN SELECT RAISE(ABORT, 'injected attempt write failure'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let request = client().get(format!("http://{}", listener.local_addr().unwrap()));
    let error = CallRecorder::send_request(request, Some(&recorder))
        .await
        .unwrap_err();
    assert!(matches!(error, crate::Error::Database(_)));
    recorder.failed(&error).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    let call = summary(&store, "database-error").await;
    assert_eq!(call.status, "error");
    assert_eq!(call.send_state, SendState::FailedBeforeSend);
    assert!(call.request_started_at_ms.is_none());
    assert!(store
        .llm_call_attempts("database-error")
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn parallel_sends_share_one_attempt_and_one_request_body() {
    let (_directory, store, original) = started_call("parallel").await;
    let mut call = original.inner.base_call.clone();
    store.clear_all_statistics_storage().await.unwrap();
    store.set_detailed_logging(true).await.unwrap();
    call.call_id = "parallel".into();
    let recorder = CallRecorder::start(store.clone(), call).await.unwrap();
    let (url, server) = upstream(store.clone(), "parallel").await;
    let client = client();
    let (first, second) = tokio::join!(
        CallRecorder::send_request(
            client.post(&url).json(&serde_json::json!({"winner": 1})),
            Some(&recorder)
        ),
        CallRecorder::send_request(
            client.post(&url).json(&serde_json::json!({"winner": 2})),
            Some(&recorder)
        ),
    );
    assert_ne!(first.is_ok(), second.is_ok());
    server.await.unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();
    let saved = store.llm_call_request("parallel").await.unwrap().unwrap();
    assert_eq!(saved.body["winner"], if first.is_ok() { 1 } else { 2 });
    assert_eq!(store.llm_call_attempts("parallel").await.unwrap().len(), 1);
}

#[tokio::test]
async fn snapshots_clear_stale_totals_even_after_a_batched_correction_returns_to_its_start() {
    let id = "usage-snapshot";
    let (_directory, store, recorder) = started_call(id).await;
    let (url, server) = upstream(store.clone(), id).await;
    CallRecorder::send_request(client().get(url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    let mut usage = StreamUsage::default();
    usage.merge(
        ProviderType::OpenAiChat,
        Usage {
            output_tokens: Some(2),
            total_tokens: Some(9),
            ..Default::default()
        },
    );
    recorder.usage_snapshot(usage).await.unwrap();
    recorder.cancelled().await.unwrap();
    assert_eq!(summary(&store, id).await.total_tokens, Some(9));
    for output in [5, 2] {
        usage.merge(
            ProviderType::OpenAiChat,
            Usage {
                output_tokens: Some(output),
                ..Default::default()
            },
        );
    }
    recorder.usage_snapshot(usage).await.unwrap();
    let corrected = summary(&store, id).await;
    assert_eq!(corrected.output_tokens, Some(2));
    assert_eq!(corrected.total_tokens, None);
    let attempt = store.llm_call_attempts(id).await.unwrap().remove(0);
    assert_eq!(attempt.total_tokens, None);
    assert_eq!(attempt.status, "cancelled");
    recorder
        .usage(Usage {
            input_tokens: Some(0),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(summary(&store, id).await.total_tokens, Some(2));
}

#[tokio::test]
async fn partial_usage_events_reconcile_before_and_after_cancellation() {
    let id = "partial-usage";
    let (_directory, store, recorder) = started_call(id).await;
    let (url, server) = upstream(store.clone(), id).await;
    CallRecorder::send_request(client().get(url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();

    for usage in [
        Usage {
            input_tokens: Some(1_000_000),
            context_input_tokens: Some(1_000_000),
            ..Default::default()
        },
        Usage {
            cache_read_tokens: Some(500_000),
            ..Default::default()
        },
        Usage::default(),
    ] {
        recorder.event(&ModelEvent::Usage(usage)).await.unwrap();
    }
    recorder.cancelled().await.unwrap();
    let before = summary(&store, id).await;
    assert_eq!(before.input_tokens, Some(1_000_000));
    assert_eq!(before.cache_read_tokens, Some(500_000));
    assert_eq!(before.output_tokens, None);
    assert_eq!(before.estimated_cost_usd, None);

    for output_tokens in [2, 2, 0] {
        recorder
            .event(&ModelEvent::Usage(Usage {
                output_tokens: Some(output_tokens),
                ..Default::default()
            }))
            .await
            .unwrap();
    }
    let call = summary(&store, id).await;
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.finished_at_ms, before.finished_at_ms);
    assert_eq!(call.output_tokens, Some(0));
    assert_eq!(call.estimated_cost_usd, Some(2.75));
    let usage: Usage = serde_json::from_value(call.usage.unwrap()).unwrap();
    assert_eq!(usage.input_tokens, Some(1_000_000));
    assert_eq!(usage.context_input_tokens, Some(1_000_000));
    assert_eq!(usage.cache_read_tokens, Some(500_000));
    assert_eq!(usage.output_tokens, Some(0));
    assert_eq!(usage.reasoning_tokens, None);
    let attempts = store.llm_call_attempts(id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, "cancelled");
    assert_eq!(attempts[0].fresh_input_tokens, Some(500_000));
    assert_eq!(attempts[0].output_tokens, call.output_tokens);
    assert_eq!(attempts[0].estimated_cost_usd, call.estimated_cost_usd);
    let totals = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(totals.cancelled_calls, 1);
    assert_eq!(totals.unknown_usage_calls, 0);
    assert_eq!(totals.unknown_cost_calls, 0);
    assert_eq!(totals.estimated_cost_usd, 2.75);
}

#[tokio::test]
async fn usage_event_survives_a_dropped_consumer_while_the_recorder_is_busy() {
    let id = "dropped-usage-event";
    let (_directory, store, recorder) = started_call(id).await;
    let locked = recorder.inner.attempt.lock().await;
    let event = ModelEvent::Usage(Usage {
        input_tokens: Some(23),
        ..Default::default()
    });
    let mut recording = Box::pin(recorder.event(&event));
    assert!(futures_util::poll!(&mut recording).is_pending());
    drop(recording);
    drop(locked);
    recorder.cancelled().await.unwrap();
    store.pending_cancellations.close();
    store.pending_cancellations.wait().await;
    let call = summary(&store, id).await;
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.input_tokens, Some(23));
    assert_eq!(call.output_tokens, None);
    assert_eq!(call.estimated_cost_usd, None);
}

#[tokio::test]
async fn cancellation_and_late_usage_preserve_attempt_evidence_and_terminal_status() {
    let (_directory, store, recorder) = started_call("cancelled-attempt").await;
    let (url, server) = upstream(store.clone(), "cancelled-attempt").await;
    CallRecorder::send_request(client().get(&url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    recorder.response_chunk(b"partial").await.unwrap();
    recorder.cancelled().await.unwrap();
    recorder
        .usage(Usage {
            input_tokens: Some(0),
            output_tokens: Some(3),
            ..Default::default()
        })
        .await
        .unwrap();
    recorder.completed(FinishReason::Stop).await.unwrap();
    let attempts = store.llm_call_attempts("cancelled-attempt").await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, "cancelled");
    assert_eq!(attempts[0].send_state, SendState::ResponseReceived);
    assert_eq!(attempts[0].input_tokens, Some(0));
    assert_eq!(attempts[0].output_tokens, Some(3));
    assert_eq!(attempts[0].response_bytes, 7);
    assert_eq!(attempts[0].stream_event_count, 1);
    assert!(attempts[0].finish_reason.is_none());
}

#[tokio::test]
async fn restart_preserves_usage_snapshots_without_counting_duplicate_reports() {
    let id = "restart-usage";
    let (directory, store, recorder) = started_call(id).await;
    let (url, server) = upstream(store.clone(), id).await;
    CallRecorder::send_request(client().get(url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    recorder.response_chunk(b"partial").await.unwrap();
    let input = Usage {
        input_tokens: Some(1_000_000),
        context_input_tokens: Some(1_000_000),
        cache_read_tokens: Some(500_000),
        ..Default::default()
    };
    recorder.usage(input).await.unwrap();
    let partial = summary(&store, id).await;
    let mut usage = StreamUsage::default();
    usage.merge(ProviderType::OpenAiChat, input);
    usage.merge(
        ProviderType::OpenAiChat,
        Usage {
            output_tokens: Some(0),
            ..Default::default()
        },
    );
    recorder.usage_snapshot(usage).await.unwrap();
    let changes = store.call_changes.subscribe();
    recorder.usage_snapshot(usage).await.unwrap();
    recorder.usage(usage.snapshot().unwrap()).await.unwrap();
    assert!(!changes.has_changed().unwrap());
    store.close().await;
    let reopened = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("test.db").display()
    ))
    .await
    .unwrap();
    let call = summary(&reopened, id).await;
    assert_eq!(call.status, "interrupted");
    assert_eq!(call.input_tokens, Some(1_000_000));
    assert_eq!(call.output_tokens, Some(0));
    assert_eq!(call.total_tokens, Some(1_000_000));
    assert_eq!(call.estimated_cost_usd, Some(2.75));
    assert_eq!((call.response_bytes, call.stream_event_count), (7, 1));
    assert_eq!(partial.status, "running");
    assert_eq!(partial.input_tokens, call.input_tokens);
    assert_eq!(partial.output_tokens, None);
    assert_eq!(partial.total_tokens, None);
    assert_eq!(partial.estimated_cost_usd, None);
    let attempts = reopened.llm_call_attempts(id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    assert_eq!(attempt.response_bytes, call.response_bytes);
    assert_eq!(attempt.stream_event_count, call.stream_event_count);
    reopened.close().await;
}

#[tokio::test]
async fn restarts_interrupt_the_call_and_its_same_durable_attempt() {
    let (directory, store, recorder) = started_call("restart-attempt").await;
    let (url, server) = upstream(store.clone(), "restart-attempt").await;
    CallRecorder::send_request(client().get(&url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    let before = store.llm_call_attempts("restart-attempt").await.unwrap();
    store.close().await;
    let reopened = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("test.db").display()
    ))
    .await
    .unwrap();
    let after = reopened.llm_call_attempts("restart-attempt").await.unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].attempt_id, before[0].attempt_id);
    assert_eq!(after[0].status, "interrupted");
    assert_eq!(after[0].send_state, SendState::ResponseReceived);
    assert!(after[0].finished_at_ms.is_none());
    assert!(after[0].duration_ms.is_none());
    assert_eq!(
        summary(&reopened, "restart-attempt").await.status,
        "interrupted"
    );
}
