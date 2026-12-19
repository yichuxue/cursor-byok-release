use super::*;
use crate::{calls::external::NativeOutcome, Error};

const CALL: &str = "usage-retry";
const PROTOCOL: ProviderType = ProviderType::OpenAiChat;

async fn reject_usage(store: &Store) {
    sqlx::query(
        "CREATE TRIGGER reject_usage BEFORE UPDATE OF input_tokens ON llm_call_attempts
         WHEN NEW.input_tokens IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'private-usage-fault'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
}

async fn recover(store: &Store) {
    sqlx::query("DROP TRIGGER reject_usage")
        .execute(store.pool())
        .await
        .unwrap();
}

fn input() -> Usage {
    Usage {
        input_tokens: Some(7),
        ..Default::default()
    }
}

async fn pending_usage() -> (tempfile::TempDir, Store, CallRecorder, NativeOutcome) {
    let (directory, store, recorder) = started_call(CALL).await;
    let (url, server) = upstream(store.clone(), CALL).await;
    CallRecorder::send_request(client().get(url), Some(&recorder))
        .await
        .unwrap();
    server.await.unwrap();
    reject_usage(&store).await;
    recorder.response_chunk(b"partial").await.unwrap();
    let mut outcome = NativeOutcome::default();
    outcome.usage(&recorder, PROTOCOL, input()).await.unwrap();
    let call = summary(&store, CALL).await;
    assert_eq!(call.status, "running");
    assert_eq!(call.input_tokens, None);
    assert_eq!((call.response_bytes, call.stream_event_count), (0, 0));
    (directory, store, recorder, outcome)
}

async fn check_usage(store: &Store, status: &str, output: Option<i64>) {
    let call = summary(store, CALL).await;
    assert_eq!(call.status, status);
    assert_eq!(call.input_tokens, Some(7));
    assert_eq!(call.output_tokens, output);
    assert_eq!(call.total_tokens, output.map(|_| 7));
    assert_eq!(call.estimated_cost_usd.is_some(), output.is_some());
    assert_eq!((call.response_bytes, call.stream_event_count), (7, 1));
    let attempts = store.llm_call_attempts(CALL).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.status, status);
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    assert_eq!(attempt.first_text_at_ms, call.first_text_at_ms);
    assert_eq!((attempt.response_bytes, attempt.stream_event_count), (7, 1));
}

#[tokio::test]
async fn failed_usage_retries_on_duplicate_report_first_text_or_completion() {
    for retry in ["report", "text", "complete"] {
        let (_directory, store, recorder, mut outcome) = pending_usage().await;
        recover(&store).await;
        match retry {
            "report" => outcome.usage(&recorder, PROTOCOL, input()).await.unwrap(),
            "text" => outcome.text(&recorder, Some("answer")).await.unwrap(),
            _ => outcome.complete(&recorder).await.unwrap(),
        }
        if retry != "complete" {
            check_usage(&store, "running", None).await;
        }
        let changes = store.call_changes.subscribe();
        outcome.usage(&recorder, PROTOCOL, input()).await.unwrap();
        assert!(!changes.has_changed().unwrap());
        outcome.complete(&recorder).await.unwrap();
        check_usage(&store, "completed", None).await;
        store.close().await;
    }
}

#[tokio::test]
async fn persistent_failure_preserves_text_but_completion_and_late_usage_must_commit() {
    let (_directory, store, recorder, mut outcome) = pending_usage().await;
    let guard = recorder.cancel_on_drop();
    outcome.text(&recorder, Some("answer")).await.unwrap();
    assert!(matches!(
        outcome.complete(&recorder).await,
        Err(Error::Database(_))
    ));
    assert!(!recorder.is_finished());
    drop(guard);
    assert!(matches!(
        outcome.usage(&recorder, PROTOCOL, input()).await,
        Err(Error::Database(_))
    ));
    recover(&store).await;
    outcome.complete(&recorder).await.unwrap();
    check_usage(&store, "completed", None).await;
    let completed = summary(&store, CALL).await;
    assert!(completed.first_text_at_ms.is_some());
    let correction = Usage {
        output_tokens: Some(0),
        ..Default::default()
    };
    reject_usage(&store).await;
    assert!(matches!(
        recorder.usage(correction).await,
        Err(Error::Database(_))
    ));
    check_usage(&store, "completed", None).await;
    recover(&store).await;
    recorder.usage(correction).await.unwrap();
    check_usage(&store, "completed", Some(0)).await;
    let updated = summary(&store, CALL).await;
    assert_eq!(updated.finished_at_ms, completed.finished_at_ms);
    assert_eq!(updated.first_text_at_ms, completed.first_text_at_ms);
    store.close().await;
}
