use std::{
    io::{Read, Seek},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{http::header, routing::post, Router};
use serde_json::json;
use sqlx::sqlite::SqlitePoolOptions;
use tokio::time::timeout;

use super::*;
use crate::{model::SendState, network::NetworkClients, provider::ProviderRouter, Config};

async fn reject_cancellations(store: &Store, failures: usize) -> Arc<AtomicUsize> {
    let writes = Arc::new(AtomicUsize::new(0));
    let counter = writes.clone();
    let mut connection = store.pool().acquire().await.unwrap();
    connection
        .lock_handle()
        .await
        .unwrap()
        .create_collation("cancel_fault", move |left, right| {
            if counter.fetch_add(1, Ordering::SeqCst) < failures {
                std::cmp::Ordering::Equal
            } else {
                left.cmp(right)
            }
        })
        .unwrap();
    sqlx::query(
        "CREATE TEMP TRIGGER reject_cancel BEFORE UPDATE OF status ON llm_call_attempts
         WHEN NEW.status = 'cancelled' AND NEW.status COLLATE cancel_fault = 'reject'
         BEGIN SELECT RAISE(ABORT, 'private-cancellation-fault'); END",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    writes
}

async fn database() -> (tempfile::TempDir, Config, Store) {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let mut store = Store::connect(&config.database_url).await.unwrap();
    store.pool.close().await;
    store.replace_pool(
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&config.database_url)
            .await
            .unwrap(),
    );
    (directory, config, store)
}

async fn cancel_after_text(failures: usize, input: Option<i64>, stall_writer: bool) {
    let (_directory, config, store) = database().await;
    let mut frame = json!({"choices":[{"delta":{"content":"private-selection-text"}}]});
    if let Some(tokens) = input {
        frame["usage"] = json!({"prompt_tokens":tokens});
    }
    let stream = format!("data: {frame}\n\n");
    let bytes = stream.len() as i64;
    let sends = Arc::new(AtomicUsize::new(0));
    let counter = sends.clone();
    let route = post(move || async move {
        counter.fetch_add(1, Ordering::SeqCst);
        ([(header::CONTENT_TYPE, "text/event-stream")], stream)
    });
    let supplier = Router::new().route("/v1/chat/completions", route);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, supplier).await.unwrap() });
    let provider: Arc<dyn Provider> = Arc::new(ProviderRouter::new(
        store.clone(),
        NetworkClients::new(store.clone()),
        config.provider_request_timeout,
        config.provider_stream_idle_timeout,
    ));
    let model = serde_json::from_value(json!({
        "display_name":"Cancel", "type":"openai", "model_id":"cancel-test",
        "base_url":format!("http://{address}"), "openai_endpoint":"/v1/chat/completions",
        "api_key":"unused", "tooltip_data":"cancel tests"
    }))
    .unwrap();
    let model = store.create_model(&model).await.unwrap();
    let mut invocation = model_test(ModelRequest {
        model: model.default_request_model().unwrap(),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    });
    let id = format!("{EDITOR_SELECTION}{}", uuid::Uuid::new_v4());
    invocation.call_id = id.clone();
    invocation.run_id = id.clone();
    invocation.selection_reason = Some(SelectionReason::InvocationModel);
    let writes = reject_cancellations(&store, failures).await;
    let mut log = tempfile::tempfile().unwrap();
    let capture = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(log.try_clone().unwrap()))
        .finish();
    let _guard = tracing::subscriber::set_default(capture);
    let stop = CancellationToken::new();
    let mut call = Execution::new(provider.as_ref(), invocation, stop.clone(), None);
    timeout(Duration::from_secs(5), async {
        loop {
            let (event, finish) = call.next(Ok).await.unwrap();
            assert!(finish.is_none());
            if matches!(event, ModelEvent::TextDelta(_)) {
                break;
            }
        }
    })
    .await
    .unwrap();
    let writer = if stall_writer {
        let writer = store.writes.lock().await;
        tokio::time::pause();
        Some(writer)
    } else {
        None
    };
    stop.cancel();
    let result = timeout(Duration::from_secs(3), call.next(Ok))
        .await
        .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    if stall_writer {
        tokio::time::resume();
        assert!(!store.pending_cancellations.is_empty());
    }
    drop(call);
    store.pending_cancellations.close();
    drop(writer);
    timeout(Duration::from_secs(5), store.pending_cancellations.wait())
        .await
        .unwrap();
    server.abort();
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    assert_eq!(writes.load(Ordering::SeqCst), (failures + 1).min(3));
    let call = store.llm_call(&id).await.unwrap().unwrap();
    let attempts = store.llm_call_attempts(&id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    let persisted = failures < 3;
    assert_eq!(call.status, if persisted { "cancelled" } else { "running" });
    assert_eq!(attempt.status, call.status);
    assert_eq!(call.finished_at_ms.is_some(), persisted);
    assert_eq!(attempt.finished_at_ms, call.finished_at_ms);
    assert!(call.error_kind.is_none() && attempt.error_kind.is_none());
    assert!(call.finish_reason.is_none() && attempt.finish_reason.is_none());
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!(attempt.send_state, call.send_state);
    assert!(call.first_text_at_ms.is_some());
    assert_eq!(attempt.first_text_at_ms, call.first_text_at_ms);
    assert_eq!(call.input_tokens, input);
    assert_eq!(attempt.input_tokens, input);
    assert!(call.output_tokens.is_none() && attempt.output_tokens.is_none());
    assert!(call.total_tokens.is_none() && attempt.total_tokens.is_none());
    assert!(call.estimated_cost_usd.is_none() && attempt.estimated_cost_usd.is_none());
    assert_eq!(call.response_bytes, bytes);
    assert_eq!(attempt.response_bytes, call.response_bytes);
    assert!(call.stream_event_count > 0);
    assert_eq!(attempt.stream_event_count, call.stream_event_count);
    log.rewind().unwrap();
    let mut report = String::new();
    log.read_to_string(&mut report).unwrap();
    assert!(!report.contains("private-"));
    assert_eq!(
        report.matches("LLM cancellation write exhausted").count(),
        usize::from(!persisted)
    );
    assert_eq!(
        report.contains("still pending after 2 seconds"),
        stall_writer
    );
    if !persisted {
        assert!(report.contains("writes=3"));
    }
    store.close().await;
}

#[tokio::test]
async fn rollback_retries_only_the_cancel_write_and_preserves_unknown_or_partial_usage() {
    cancel_after_text(1, None, false).await;
    cancel_after_text(2, Some(7), false).await;
}

#[tokio::test]
async fn persistent_rollback_reports_a_redacted_failure_without_manufacturing_an_outcome() {
    cancel_after_text(4, Some(7), false).await;
}

#[tokio::test]
async fn a_timed_out_wait_does_not_abandon_the_tracked_cancel_write_during_shutdown() {
    cancel_after_text(1, Some(0), true).await;
}

#[tokio::test]
async fn concurrent_cancel_waiters_cannot_reset_the_budget_or_change_the_outcome() {
    let (_directory, _config, store) = database().await;
    let (id, scope, recorder, _) = super::completion::native_response(&store).await;
    let writes = reject_cancellations(&store, 4).await;
    let (first, second) = tokio::join!(scope.cancel(), scope.cancel());
    for result in [first, second] {
        assert!(matches!(result, Err(Error::Store(message)) if !message.contains("private-")));
    }
    assert!(!recorder.is_finished());
    assert!(scope.complete(FinishReason::Stop, None).await.is_err());
    assert!(scope.fail("provider", "late").await.is_err());
    drop(scope);
    store.pending_cancellations.close();
    timeout(Duration::from_secs(5), store.pending_cancellations.wait())
        .await
        .unwrap();
    assert_eq!(writes.load(Ordering::SeqCst), 3);
    assert_eq!(
        store.llm_call(&id).await.unwrap().unwrap().status,
        "running"
    );
    assert_eq!(
        store.llm_call_attempts(&id).await.unwrap()[0].status,
        "running"
    );
    store.close().await;
}

#[tokio::test]
async fn late_cancellation_preserves_the_provider_timeout_already_queued_for_commit() {
    assert_prior_failure(AfterText::Timeout, false).await;
}

#[tokio::test]
async fn late_cancellation_preserves_a_redacted_provider_error_even_if_the_writer_stalls() {
    assert_prior_failure(AfterText::ProviderError, true).await;
}

async fn assert_prior_failure(after_text: AfterText, stall_writer: bool) {
    let (_directory, _config, store) = database().await;
    let provider = HoldsWriter(store.clone(), after_text);
    let invocation = model_test(ModelRequest {
        model: ModelSpec::new("test"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    });
    let id = invocation.call_id.clone();
    let stop = CancellationToken::new();
    let mut call = Execution::new(&provider, invocation, stop.clone(), None);
    let (event, _) = call.next(Ok).await.unwrap();
    assert_eq!(event, ModelEvent::TextDelta("first".into()));
    let mut gate = Box::pin(tokio::task::unconstrained(store.writes.lock()));
    assert!(futures_util::poll!(&mut gate).is_pending());
    let mut next = Box::pin(tokio::task::unconstrained(call.next(Ok)));
    assert!(futures_util::poll!(&mut next).is_pending());
    let writer = timeout(Duration::from_secs(2), gate).await.unwrap();
    assert!(!store.pending_cancellations.is_empty());
    stop.cancel();
    let result = if stall_writer {
        tokio::time::pause();
        let result = timeout(Duration::from_secs(3), next).await.unwrap();
        tokio::time::resume();
        drop(writer);
        result
    } else {
        drop(writer);
        timeout(Duration::from_secs(3), next).await.unwrap()
    };
    drop(call);
    store.pending_cancellations.close();
    timeout(Duration::from_secs(5), store.pending_cancellations.wait())
        .await
        .unwrap();
    let recorded = store.llm_call(&id).await.unwrap().unwrap();
    assert_eq!(recorded.status, "error");
    let (kind, receipt) = match after_text {
        AfterText::Timeout => ("timeout", "provider timeout"),
        AfterText::ProviderError => ("provider", "provider stream failed"),
        _ => unreachable!(),
    };
    assert_eq!(recorded.error_kind.as_deref(), Some(kind));
    assert_eq!(recorded.input_tokens, Some(8));
    assert!(matches!(&result, Err(Error::Provider(message)) if message == receipt));
    store.close().await;
}
