use std::borrow::Cow;

use sqlx::{
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

use crate::{
    model::{NewLlmCall, ProviderType, RecordedParameters, SendState, Usage},
    store::{now_ms, BufferedLlmChunk, LlmCallMetrics, Store, TokenPricingSettings},
};

static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

fn parameters(max_output_tokens: i64) -> RecordedParameters {
    RecordedParameters {
        max_output_tokens: Some(max_output_tokens),
        ..Default::default()
    }
}

fn call(id: &str) -> NewLlmCall {
    NewLlmCall {
        call_id: id.into(),
        run_id: id.into(),
        conversation_id: id.into(),
        provider_call_index: 0,
        selection_reason: Some(crate::model::SelectionReason::RunBinding),
        model_hash: id.into(),
        provider_type: ProviderType::OpenAiChat,
        provider_url: "https://supplier.invalid/v1".into(),
        request_type: ProviderType::OpenAiChat,
        request_url: "https://supplier.invalid/v1/chat/completions".into(),
        model_id: "requested-model".into(),
        display_name: "Synthetic model".into(),
        reasoning_effort: None,
        fast: false,
        context_window_tokens: None,
        message_count: 1,
        tool_count: 0,
        detailed: true,
    }
}

async fn database() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("attempts.db").display()
    ))
    .await
    .unwrap();
    (directory, store)
}

async fn start(store: &Store, id: &str) -> i64 {
    store.start_llm_call(&call(id)).await.unwrap();
    let started = now_ms();
    store
        .start_llm_attempt(
            id,
            Some("supplier.invalid:8443"),
            &LlmCallMetrics {
                send_state: SendState::SendStarted,
                request_started_at_ms: Some(started),
                request_bytes: Some(144),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    started
}

#[tokio::test]
async fn metadata_usage_and_prices_follow_the_call_snapshot() {
    let (_directory, store) = database().await;
    store
        .set_pricing_settings(TokenPricingSettings {
            input_per_million: 2.0,
            output_per_million: 4.0,
            cache_read_per_million: 1.0,
            cache_write_per_million: 3.0,
        })
        .await
        .unwrap();
    store.start_llm_call(&call("metadata")).await.unwrap();
    store
        .set_pricing_settings(TokenPricingSettings::default())
        .await
        .unwrap();
    let started = now_ms();
    store
        .start_llm_attempt(
            "metadata",
            Some("supplier.invalid:8443"),
            &LlmCallMetrics {
                channel_grant_id: Some(i64::MAX),
                send_state: SendState::SendStarted,
                request_started_at_ms: Some(started),
                request_bytes: Some(144),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let initial = store.llm_call_attempts("metadata").await.unwrap();
    assert_eq!(initial.len(), 1);
    assert!(!initial[0].attempt_id.is_empty());
    assert_eq!(initial[0].attempt_index, 1);
    assert_eq!(initial[0].channel_grant_id, Some(i64::MAX));
    assert_eq!(initial[0].deployment_grant_id, None);
    assert_eq!(initial[0].status, "running");
    assert_eq!(initial[0].send_state, SendState::SendStarted);
    assert_eq!(
        initial[0].destination.as_deref(),
        Some("supplier.invalid:8443")
    );
    assert_eq!(initial[0].protocol, ProviderType::OpenAiChat.as_str());
    assert_eq!(initial[0].model_id, "requested-model");
    assert_eq!(initial[0].request_started_at_ms, Some(started));
    assert_eq!(initial[0].request_bytes, Some(144));
    assert_eq!(initial[0].response_model_id, None);
    assert_eq!(initial[0].input_tokens, None);
    assert_eq!(initial[0].fresh_input_tokens, None);
    assert_eq!(initial[0].estimated_cost_usd, None);
    assert_eq!(initial[0].finished_at_ms, None);
    store
        .record_llm_call_metrics(
            "metadata",
            &LlmCallMetrics {
                channel_grant_id: Some(1),
                send_state: SendState::ResponseReceived,
                response_model_id: Some("reported-model-v2".into()),
                response_headers_at_ms: Some(started),
                first_event_at_ms: Some(started),
                first_text_at_ms: Some(started),
                http_status: Some(200),
                response_bytes_delta: 30,
                stream_event_count_delta: 2,
                usage: Some(Usage {
                    input_tokens: Some(100),
                    output_tokens: Some(20),
                    total_tokens: Some(120),
                    cache_read_tokens: Some(30),
                    cache_write_tokens: Some(10),
                    reasoning_tokens: Some(0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .finish_llm_call("metadata", "completed", Some("stop"), 50, None, None)
        .await
        .unwrap();
    let final_attempts = store.llm_call_attempts("metadata").await.unwrap();
    let attempt = &final_attempts[0];
    let summary = store.llm_call("metadata").await.unwrap().unwrap();
    assert_eq!(
        summary.selection_reason,
        Some(crate::model::SelectionReason::RunBinding)
    );
    assert_eq!(attempt.attempt_id, initial[0].attempt_id);
    assert_eq!(attempt.channel_grant_id, initial[0].channel_grant_id);
    assert_eq!(attempt.deployment_grant_id, None);
    assert_eq!(attempt.status, "completed");
    assert_eq!(attempt.send_state, SendState::ResponseReceived);
    assert_eq!(
        attempt.response_model_id.as_deref(),
        Some("reported-model-v2")
    );
    assert_eq!(attempt.response_headers_at_ms, Some(started));
    assert_eq!(attempt.first_event_at_ms, Some(started));
    assert_eq!(attempt.first_text_at_ms, Some(started));
    assert_eq!(attempt.ttfb_ms, Some(0));
    assert_eq!(attempt.ttft_ms, Some(0));
    assert_eq!(attempt.http_status, Some(200));
    assert_eq!(attempt.response_bytes, 30);
    assert_eq!(attempt.stream_event_count, 2);
    assert_eq!(attempt.input_tokens, Some(100));
    assert_eq!(attempt.fresh_input_tokens, Some(60));
    assert_eq!(attempt.output_tokens, Some(20));
    assert_eq!(attempt.total_tokens, Some(120));
    assert_eq!(attempt.cache_read_tokens, Some(30));
    assert_eq!(attempt.cache_write_tokens, Some(10));
    assert_eq!(attempt.reasoning_tokens, Some(0));
    assert_eq!(attempt.finish_reason.as_deref(), Some("stop"));
    assert_eq!(attempt.finished_at_ms, summary.finished_at_ms);
    assert_eq!(
        attempt.duration_ms,
        attempt
            .finished_at_ms
            .map(|finished| (finished - attempt.created_at_ms).max(0))
    );
    assert!((attempt.estimated_cost_usd.unwrap() - 0.00026).abs() < 1e-12);
    assert_eq!(attempt.estimated_cost_usd, summary.estimated_cost_usd);
    store.close().await;
}

#[tokio::test]
async fn a_failed_before_send_attempt_stays_distinct_from_a_later_send() {
    let (_directory, store) = database().await;
    store.start_llm_call(&call("retry")).await.unwrap();
    store
        .start_llm_attempt(
            "retry",
            Some("unavailable.invalid"),
            &LlmCallMetrics {
                channel_grant_id: Some(31),
                send_state: SendState::FailedBeforeSend,
                request_parameters: Some(parameters(16)),
                ..Default::default()
            },
            Some("configuration"),
        )
        .await
        .unwrap();
    let started = now_ms();
    store
        .start_llm_attempt(
            "retry",
            Some("supplier.invalid:8443"),
            &LlmCallMetrics {
                channel_grant_id: Some(32),
                send_state: SendState::SendStarted,
                request_parameters: Some(parameters(128)),
                request_started_at_ms: Some(started),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    store
        .record_llm_call_metrics(
            "retry",
            &LlmCallMetrics {
                send_state: SendState::ResponseReceived,
                response_bytes_delta: 6,
                request_parameters: Some(parameters(512)),
                usage: Some(Usage {
                    input_tokens: Some(0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .finish_llm_call("retry", "completed", Some("stop"), 10, None, None)
        .await
        .unwrap();
    let attempts = store.llm_call_attempts("retry").await.unwrap();
    assert_eq!(attempts.len(), 2);
    assert_ne!(attempts[0].attempt_id, attempts[1].attempt_id);
    assert_eq!(attempts[0].attempt_index, 1);
    assert_eq!(attempts[0].channel_grant_id, Some(31));
    assert_eq!(attempts[0].max_output_tokens, None);
    assert_eq!(attempts[0].status, "error");
    assert_eq!(attempts[0].send_state, SendState::FailedBeforeSend);
    assert_eq!(
        attempts[0].destination.as_deref(),
        Some("unavailable.invalid")
    );
    assert_eq!(attempts[0].error_kind.as_deref(), Some("configuration"));
    assert_eq!(attempts[0].duration_ms, Some(0));
    assert!(attempts[0].finished_at_ms.is_some());
    assert_eq!(attempts[0].request_started_at_ms, None);
    assert_eq!(attempts[0].input_tokens, None);
    assert_eq!(attempts[0].response_bytes, 0);
    assert_eq!(attempts[1].attempt_index, 2);
    assert_eq!(attempts[1].channel_grant_id, Some(32));
    assert_eq!(attempts[1].max_output_tokens, Some(128));
    assert_eq!(attempts[1].status, "completed");
    assert_eq!(attempts[1].send_state, SendState::ResponseReceived);
    assert_eq!(attempts[1].request_started_at_ms, Some(started));
    assert_eq!(attempts[1].response_bytes, 6);
    assert_eq!(attempts[1].input_tokens, Some(0));
    assert_eq!(attempts[1].output_tokens, None);
    assert_eq!(attempts[1].estimated_cost_usd, None);
    store.close().await;
}

#[tokio::test]
async fn only_sent_attempts_with_positive_32_bit_output_limits_keep_the_evidence() {
    let (_directory, store) = database().await;
    let maximum = i64::from(i32::MAX);
    for (id, send_state, supplied, expected) in [
        ("unknown", SendState::Unknown, Some(100), None),
        ("missing", SendState::SendStarted, None, None),
        ("negative", SendState::SendStarted, Some(-1), None),
        ("zero", SendState::SendStarted, Some(0), None),
        ("overflow", SendState::SendStarted, Some(maximum + 1), None),
        ("minimum", SendState::SendStarted, Some(1), Some(1)),
        (
            "maximum",
            SendState::ResponseReceived,
            Some(maximum),
            Some(maximum),
        ),
    ] {
        store.start_llm_call(&call(id)).await.unwrap();
        store
            .start_llm_attempt(
                id,
                None,
                &LlmCallMetrics {
                    send_state,
                    request_parameters: supplied.map(parameters),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let attempts = store.llm_call_attempts(id).await.unwrap();
        assert_eq!(attempts[0].max_output_tokens, expected, "{id}");
    }
    store.close().await;
}

#[tokio::test]
async fn failed_first_poll_and_cancellation_before_poll_clear_registered_output_limits() {
    let (_directory, store) = database().await;
    for (id, send_state, cancelled_before_poll) in [
        ("builder", SendState::FailedBeforeSend, false),
        ("cancelled", SendState::Unknown, true),
    ] {
        store.start_llm_call(&call(id)).await.unwrap();
        store
            .start_llm_attempt(
                id,
                None,
                &LlmCallMetrics {
                    send_state: SendState::SendStarted,
                    request_parameters: Some(parameters(256)),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let initial = store.llm_call_attempts(id).await.unwrap();
        assert_eq!(initial[0].max_output_tokens, Some(256));
        store
            .record_llm_call_metrics(
                id,
                &LlmCallMetrics {
                    send_state,
                    cancelled_before_poll,
                    request_parameters: Some(parameters(256)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let saved: (SendState, Option<i64>) = sqlx::query_as(
            "SELECT send_state, max_output_tokens FROM llm_call_attempts WHERE call_id = ?",
        )
        .bind(id)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(saved, (SendState::FailedBeforeSend, None));
    }
    store.close().await;
}

#[tokio::test]
async fn invalid_historical_output_limits_are_projected_as_unknown() {
    let (_directory, store) = database().await;
    let id = "invalid-limit";
    start(&store, id).await;
    for (state, limit) in [
        ("send_started", "0"),
        ("response_received", "2147483648"),
        ("response_received", "1.5"),
        ("send_started", "'invalid'"),
        ("failed_before_send", "512"),
        ("unknown", "512"),
    ] {
        sqlx::raw_sql(&format!(
            "PRAGMA ignore_check_constraints = ON;
             UPDATE llm_call_attempts SET send_state = '{state}', max_output_tokens = {limit};
             PRAGMA ignore_check_constraints = OFF;"
        ))
        .execute(store.pool())
        .await
        .unwrap();
        let attempts = store.llm_call_attempts(id).await.unwrap();
        assert_eq!(attempts[0].max_output_tokens, None, "{state}, {limit}");
    }
    store.close().await;
}

#[tokio::test]
async fn retry_and_late_cancelled_usage_reconcile_once_per_call() {
    let (_directory, store) = database().await;
    store
        .set_pricing_settings(TokenPricingSettings {
            input_per_million: 2.0,
            output_per_million: 4.0,
            cache_read_per_million: 1.0,
            cache_write_per_million: 3.0,
        })
        .await
        .unwrap();
    store.start_llm_call(&call("retry")).await.unwrap();
    store
        .start_llm_attempt(
            "retry",
            None,
            &LlmCallMetrics {
                send_state: SendState::FailedBeforeSend,
                ..Default::default()
            },
            Some("configuration"),
        )
        .await
        .unwrap();
    store
        .start_llm_attempt(
            "retry",
            Some("supplier.invalid"),
            &LlmCallMetrics {
                send_state: SendState::SendStarted,
                request_started_at_ms: Some(now_ms()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    start(&store, "cancelled").await;
    start(&store, "missing").await;
    for id in ["cancelled", "missing"] {
        store
            .finish_llm_call(id, "cancelled", None, 5, None, None)
            .await
            .unwrap();
    }
    let mut cancelled = Usage {
        input_tokens: Some(500_000),
        cache_read_tokens: Some(250_000),
        ..Default::default()
    };
    let retry = Usage {
        input_tokens: Some(1_000_000),
        output_tokens: Some(250_000),
        cache_read_tokens: Some(250_000),
        cache_write_tokens: Some(250_000),
        ..Default::default()
    };
    for (id, usage) in [("retry", retry), ("cancelled", cancelled)] {
        store
            .record_llm_call_metrics(
                id,
                &LlmCallMetrics {
                    send_state: SendState::ResponseReceived,
                    usage: Some(usage),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    store
        .finish_llm_call("retry", "completed", Some("stop"), 10, None, None)
        .await
        .unwrap();
    let before = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(before.estimated_cost_usd, 3.0);
    assert_eq!(
        (before.unknown_usage_calls, before.unknown_cost_calls),
        (2, 2)
    );
    crate::calls::usage::merge_report(
        &mut cancelled,
        Usage {
            output_tokens: Some(0),
            ..Default::default()
        },
    );
    store
        .record_llm_call_metrics(
            "cancelled",
            &LlmCallMetrics {
                usage: Some(cancelled),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let totals = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    let page = store.call_page(1, 20, Default::default()).await.unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(totals.llm_calls, page.total);
    assert_eq!(totals.successful_calls, 1);
    assert_eq!(totals.cancelled_calls, 2);
    assert_eq!(totals.failed_calls, 0);
    assert_eq!(
        (totals.unknown_usage_calls, totals.unknown_cost_calls),
        (1, 1)
    );
    assert_eq!(totals.estimated_cost_usd, 3.75);
    assert_eq!(totals.input_tokens, 750_000);
    assert_eq!(totals.cache_read_tokens, 500_000);
    assert_eq!(totals.cache_write_tokens, 250_000);
    assert_eq!(totals.output_tokens, 250_000);
    assert_eq!(totals.token_usage, 1_750_000);
    for row in page.calls {
        let attempts = store.llm_call_attempts(&row.call_id).await.unwrap();
        let expected = match row.call_id.as_str() {
            "retry" => {
                assert_eq!(attempts.len(), 2);
                assert_eq!(attempts[0].estimated_cost_usd, None);
                (Some(250_000), Some(3.0))
            }
            "cancelled" => (Some(0), Some(0.75)),
            "missing" => (None, None),
            _ => unreachable!(),
        };
        let last = attempts.last().unwrap();
        assert_eq!(last.status, row.status);
        assert_eq!((last.output_tokens, last.estimated_cost_usd), expected);
        assert_eq!((row.output_tokens, row.estimated_cost_usd), expected);
    }
    store.close().await;
}

#[tokio::test]
async fn late_usage_snapshots_replace_stale_totals_without_changing_cancellation() {
    let (_directory, store) = database().await;
    let id = "late-correction";
    start(&store, id).await;
    let initial = Usage {
        output_tokens: Some(2),
        total_tokens: Some(9),
        cache_read_tokens: Some(3),
        reasoning_tokens: Some(1),
        ..Default::default()
    };
    store
        .record_llm_call_metrics(
            id,
            &LlmCallMetrics {
                send_state: SendState::ResponseReceived,
                usage: Some(initial),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .finish_llm_call(id, "cancelled", None, 10, None, None)
        .await
        .unwrap();
    let original = store.llm_call(id).await.unwrap().unwrap();
    assert_eq!(original.total_tokens, Some(9));
    let unknown = Usage {
        total_tokens: None,
        ..initial
    };
    let corrected = Usage {
        input_tokens: Some(7),
        context_input_tokens: Some(7),
        output_tokens: Some(5),
        total_tokens: Some(12),
        ..initial
    };
    let count = |tokens: Option<u64>| tokens.map(|value| i64::try_from(value).unwrap());
    for (snapshot, expected) in [
        (None, initial),
        (Some(unknown), unknown),
        (None, unknown),
        (Some(corrected), corrected),
        (None, corrected),
    ] {
        store
            .record_llm_call_metrics(
                id,
                &LlmCallMetrics {
                    usage: snapshot,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let call = store.llm_call(id).await.unwrap().unwrap();
        let attempts = store.llm_call_attempts(id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        let saved: Usage = serde_json::from_value(call.usage.unwrap()).unwrap();
        assert_eq!(saved, expected);
        assert_eq!(call.status, "cancelled");
        assert_eq!(call.finished_at_ms, original.finished_at_ms);
        assert_eq!(call.total_tokens, count(expected.total_tokens));
        assert_eq!(call.input_tokens, count(expected.input_tokens));
        assert_eq!(call.output_tokens, count(expected.output_tokens));
        assert_eq!(call.cache_read_tokens, Some(3));
        assert_eq!(call.reasoning_tokens, Some(1));
        assert_eq!(
            call.estimated_cost_usd.is_some(),
            expected.input_tokens.is_some()
        );
        assert_eq!(attempt.status, call.status);
        assert_eq!(attempt.finished_at_ms, call.finished_at_ms);
        assert_eq!(attempt.send_state, SendState::ResponseReceived);
        assert_eq!(attempt.total_tokens, call.total_tokens);
        assert_eq!(attempt.input_tokens, call.input_tokens);
        assert_eq!(attempt.output_tokens, call.output_tokens);
        assert_eq!(attempt.cache_read_tokens, call.cache_read_tokens);
        assert_eq!(attempt.reasoning_tokens, call.reasoning_tokens);
        assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    }
    store.close().await;
}

#[tokio::test]
async fn deployment_grant_is_pinned_to_each_attempt_through_cancellation_and_late_usage() {
    let (_directory, store) = database().await;
    let id = "deployment-grants";
    store.start_llm_call(&call(id)).await.unwrap();
    for (grant, send_state, error) in [
        (1, SendState::FailedBeforeSend, Some("configuration")),
        (i64::MAX, SendState::SendStarted, None),
    ] {
        store
            .start_llm_attempt(
                id,
                Some("supplier.invalid"),
                &LlmCallMetrics {
                    deployment_grant_id: Some(grant),
                    send_state,
                    request_parameters: Some(parameters(1_024)),
                    request_started_at_ms: error.is_none().then(now_ms),
                    ..Default::default()
                },
                error,
            )
            .await
            .unwrap();
    }
    store
        .finish_llm_call(id, "cancelled", None, 20, None, None)
        .await
        .unwrap();
    store
        .record_llm_call_metrics(
            id,
            &LlmCallMetrics {
                deployment_grant_id: Some(2),
                send_state: SendState::ResponseReceived,
                request_parameters: Some(parameters(4_096)),
                usage: Some(Usage {
                    input_tokens: Some(8),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let attempts = store.llm_call_attempts(id).await.unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(attempts
        .iter()
        .all(|attempt| attempt.channel_grant_id.is_none()));
    assert_eq!(attempts[0].deployment_grant_id, Some(1));
    assert_eq!(attempts[0].status, "error");
    assert_eq!(attempts[0].send_state, SendState::FailedBeforeSend);
    assert_eq!(attempts[0].input_tokens, None);
    assert_eq!(attempts[1].deployment_grant_id, Some(i64::MAX));
    assert_eq!(attempts[1].max_output_tokens, Some(1_024));
    assert_eq!(attempts[1].status, "cancelled");
    assert_eq!(attempts[1].send_state, SendState::ResponseReceived);
    assert_eq!(attempts[1].input_tokens, Some(8));
    store.close().await;
}

#[tokio::test]
async fn invalid_grant_id_rolls_back_the_send_registration() {
    let (_directory, store) = database().await;
    let id = "invalid-grant";
    store.start_llm_call(&call(id)).await.unwrap();
    for (channel_grant_id, deployment_grant_id) in [
        (Some(0), None),
        (Some(-1), None),
        (None, Some(0)),
        (None, Some(-1)),
        (Some(1), Some(2)),
    ] {
        let metrics = LlmCallMetrics {
            channel_grant_id,
            deployment_grant_id,
            send_state: SendState::SendStarted,
            request_started_at_ms: Some(now_ms()),
            ..Default::default()
        };
        assert!(store
            .start_llm_attempt(id, Some("supplier.invalid"), &metrics, None)
            .await
            .is_err());
        let summary = store.llm_call(id).await.unwrap().unwrap();
        assert_eq!(summary.send_state, SendState::Unknown);
        assert_eq!(summary.request_started_at_ms, None);
        assert!(store.llm_call_attempts(id).await.unwrap().is_empty());
    }
    store.close().await;
}

#[tokio::test]
async fn a_start_failure_rolls_back_the_attempt_and_call_send_evidence() {
    let (_directory, store) = database().await;
    store.start_llm_call(&call("start-fault")).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER attempt_start_fault BEFORE UPDATE OF send_state ON llm_calls
         BEGIN SELECT RAISE(ABORT, 'synthetic-start-fault'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let metrics = LlmCallMetrics {
        send_state: SendState::SendStarted,
        request_started_at_ms: Some(now_ms()),
        request_bytes: Some(144),
        ..Default::default()
    };
    assert!(store
        .start_llm_attempt("start-fault", Some("supplier.invalid"), &metrics, None)
        .await
        .is_err());
    let summary = store.llm_call("start-fault").await.unwrap().unwrap();
    assert_eq!(summary.status, "running");
    assert_eq!(summary.send_state, SendState::Unknown);
    assert_eq!(summary.request_started_at_ms, None);
    assert_eq!(summary.request_bytes, None);
    assert!(store
        .llm_call_attempts("start-fault")
        .await
        .unwrap()
        .is_empty());
    sqlx::query("DROP TRIGGER attempt_start_fault")
        .execute(store.pool())
        .await
        .unwrap();
    store
        .start_llm_attempt("start-fault", Some("supplier.invalid"), &metrics, None)
        .await
        .unwrap();
    let attempts = store.llm_call_attempts("start-fault").await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].attempt_index, 1);
    store.close().await;
}

#[tokio::test]
async fn metric_and_chunk_failures_roll_back_the_call_and_attempt_together() {
    let (_directory, store) = database().await;
    start(&store, "meter-fault").await;
    sqlx::query(
        "CREATE TRIGGER attempt_meter_fault BEFORE UPDATE ON llm_call_attempts
         BEGIN SELECT RAISE(ABORT, 'synthetic-meter-fault'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let metrics = LlmCallMetrics {
        send_state: SendState::ResponseReceived,
        response_bytes_delta: 4,
        stream_event_count_delta: 1,
        response_model_id: Some("reported-model".into()),
        usage: Some(Usage {
            input_tokens: Some(10),
            output_tokens: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(store
        .record_llm_call_metrics("meter-fault", &metrics)
        .await
        .is_err());
    let chunks = [BufferedLlmChunk::new(0, 10, b"abc")];
    assert!(store
        .record_llm_chunks("meter-fault", &chunks)
        .await
        .is_err());
    let summary = store.llm_call("meter-fault").await.unwrap().unwrap();
    let attempts = store.llm_call_attempts("meter-fault").await.unwrap();
    assert_eq!(summary.send_state, SendState::SendStarted);
    assert_eq!(summary.response_bytes, 0);
    assert_eq!(summary.stream_event_count, 0);
    assert_eq!(summary.response_model_id, None);
    assert_eq!(summary.input_tokens, None);
    assert_eq!(attempts[0].response_bytes, 0);
    assert_eq!(attempts[0].input_tokens, None);
    assert!(store
        .llm_call_chunks("meter-fault")
        .await
        .unwrap()
        .is_empty());
    sqlx::query("DROP TRIGGER attempt_meter_fault")
        .execute(store.pool())
        .await
        .unwrap();
    store
        .record_llm_call_metrics("meter-fault", &metrics)
        .await
        .unwrap();
    store
        .record_llm_chunks("meter-fault", &chunks)
        .await
        .unwrap();
    let summary = store.llm_call("meter-fault").await.unwrap().unwrap();
    let attempts = store.llm_call_attempts("meter-fault").await.unwrap();
    assert_eq!(summary.response_bytes, 7);
    assert_eq!(summary.stream_event_count, 2);
    assert_eq!(attempts[0].send_state, SendState::ResponseReceived);
    assert_eq!(attempts[0].response_bytes, summary.response_bytes);
    assert_eq!(attempts[0].stream_event_count, summary.stream_event_count);
    assert_eq!(attempts[0].input_tokens, Some(10));
    assert_eq!(attempts[0].output_tokens, Some(0));
    assert_eq!(
        attempts[0].response_model_id.as_deref(),
        Some("reported-model")
    );
    assert_eq!(store.llm_call_chunks("meter-fault").await.unwrap().len(), 1);
    store.close().await;
}

#[tokio::test]
async fn finish_is_atomic_and_late_metrics_preserve_the_first_terminal_state() {
    let (_directory, store) = database().await;
    start(&store, "finish-fault").await;
    sqlx::query(
        "CREATE TRIGGER attempt_finish_fault BEFORE UPDATE OF status ON llm_call_attempts
         BEGIN SELECT RAISE(ABORT, 'synthetic-finish-fault'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    assert!(store
        .finish_llm_call("finish-fault", "cancelled", None, 20, None, None)
        .await
        .is_err());
    let summary = store.llm_call("finish-fault").await.unwrap().unwrap();
    let attempts = store.llm_call_attempts("finish-fault").await.unwrap();
    assert_eq!(summary.status, "running");
    assert_eq!(summary.finished_at_ms, None);
    assert_eq!(attempts[0].status, "running");
    assert_eq!(attempts[0].finished_at_ms, None);
    sqlx::query("DROP TRIGGER attempt_finish_fault")
        .execute(store.pool())
        .await
        .unwrap();
    store
        .finish_llm_call("finish-fault", "cancelled", None, 20, None, None)
        .await
        .unwrap();
    let finished = store.llm_call_attempts("finish-fault").await.unwrap()[0].clone();
    assert_eq!(finished.channel_grant_id, None);
    assert_eq!(finished.deployment_grant_id, None);
    store
        .record_llm_call_metrics(
            "finish-fault",
            &LlmCallMetrics {
                channel_grant_id: Some(12),
                send_state: SendState::ResponseReceived,
                response_bytes_delta: 2,
                usage: Some(Usage {
                    input_tokens: Some(12),
                    output_tokens: Some(0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .finish_llm_call("finish-fault", "completed", Some("stop"), 30, None, None)
        .await
        .unwrap();
    let summary = store.llm_call("finish-fault").await.unwrap().unwrap();
    let attempts = store.llm_call_attempts("finish-fault").await.unwrap();
    assert_eq!(summary.status, "cancelled");
    assert_eq!(summary.finish_reason, None);
    assert_eq!(attempts[0].status, "cancelled");
    assert_eq!(attempts[0].channel_grant_id, None);
    assert_eq!(attempts[0].deployment_grant_id, None);
    assert_eq!(attempts[0].finished_at_ms, finished.finished_at_ms);
    assert_eq!(attempts[0].duration_ms, finished.duration_ms);
    assert_eq!(attempts[0].finish_reason, None);
    assert_eq!(attempts[0].send_state, SendState::ResponseReceived);
    assert_eq!(attempts[0].input_tokens, Some(12));
    assert_eq!(attempts[0].output_tokens, Some(0));
    assert_eq!(attempts[0].response_bytes, 2);
    store.close().await;
}

#[tokio::test]
async fn running_call_replaces_the_request_on_a_pre_send_retry() {
    let (_directory, store) = database().await;
    let id = "retry";
    store.start_llm_call(&call(id)).await.unwrap();
    store
        .record_llm_request(id, &serde_json::json!({"attempt": "first"}), "{}")
        .await
        .unwrap();
    store
        .start_llm_attempt(
            id,
            None,
            &LlmCallMetrics {
                send_state: SendState::FailedBeforeSend,
                ..Default::default()
            },
            Some("configuration"),
        )
        .await
        .unwrap();
    let headers = serde_json::json!({"attempt": "second"});
    let body = r#"{"input":"retry"}"#;
    store.record_llm_request(id, &headers, body).await.unwrap();
    let saved = store.llm_call_request(id).await.unwrap().unwrap();
    assert_eq!(saved.headers, headers);
    assert_eq!(saved.body, serde_json::json!({"input": "retry"}));
    assert_eq!(saved.byte_count, body.len() as i64);
    store.close().await;
}

#[tokio::test]
async fn terminal_calls_ignore_request_rewrites_and_recreation_after_detail_cleanup() {
    let (_directory, store) = database().await;
    let statuses = ["completed", "cancelled", "error", "interrupted"];
    let headers = serde_json::json!({"attempt": "first"});
    let late_headers = serde_json::json!({"attempt": "later"});
    for status in statuses {
        store.start_llm_call(&call(status)).await.unwrap();
        store
            .record_llm_request(status, &headers, r#"{"input":1}"#)
            .await
            .unwrap();
        store
            .finish_llm_call(status, status, None, 5, None, None)
            .await
            .unwrap();
        store
            .record_llm_request(status, &late_headers, r#"{"input":2}"#)
            .await
            .unwrap();
        let saved = store.llm_call_request(status).await.unwrap().unwrap();
        assert_eq!(saved.headers, headers);
        assert_eq!(saved.body, serde_json::json!({"input": 1}));
    }
    let remaining = store.clear_statistics_storage().await.unwrap();
    assert_eq!(remaining.call_count, statuses.len() as i64);
    for status in statuses {
        store
            .record_llm_request(status, &late_headers, r#"{"input":2}"#)
            .await
            .unwrap();
        assert!(store.llm_call_request(status).await.unwrap().is_none());
    }
    store.close().await;
}

#[tokio::test]
async fn detail_cleanup_preserves_attempts_and_all_cleanup_cascades_without_recreation() {
    let (_directory, store) = database().await;
    start(&store, "cleanup").await;
    store
        .record_llm_request("cleanup", &serde_json::json!({}), "{\"input\":\"sample\"}")
        .await
        .unwrap();
    store
        .record_llm_chunks("cleanup", &[BufferedLlmChunk::new(0, 10, b"sample")])
        .await
        .unwrap();
    let original = store.llm_call_attempts("cleanup").await.unwrap()[0].clone();
    let remaining = store.clear_statistics_storage().await.unwrap();
    assert_eq!(remaining.call_count, 1);
    assert!(store.llm_call_request("cleanup").await.unwrap().is_none());
    assert!(store.llm_call_chunks("cleanup").await.unwrap().is_empty());
    let preserved = store.llm_call_attempts("cleanup").await.unwrap();
    assert_eq!(preserved.len(), 1);
    assert_eq!(preserved[0].attempt_id, original.attempt_id);
    assert_eq!(preserved[0].response_bytes, 6);
    store
        .start_llm_call(&call("cleared-before-send"))
        .await
        .unwrap();
    let remaining = store.clear_all_statistics_storage().await.unwrap();
    assert_eq!(remaining.call_count, 0);
    assert!(store.llm_call("cleanup").await.unwrap().is_none());
    assert!(store.llm_call_attempts("cleanup").await.unwrap().is_empty());
    store
        .start_llm_attempt(
            "cleared-before-send",
            Some("supplier.invalid"),
            &LlmCallMetrics {
                send_state: SendState::SendStarted,
                request_started_at_ms: Some(now_ms()),
                request_bytes: Some(144),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(store
        .llm_call("cleared-before-send")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .llm_call_attempts("cleared-before-send")
        .await
        .unwrap()
        .is_empty());
    store
        .record_llm_call_metrics(
            "cleanup",
            &LlmCallMetrics {
                response_bytes_delta: 10,
                stream_event_count_delta: 1,
                usage: Some(Usage {
                    input_tokens: Some(10),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .record_llm_chunks("cleanup", &[BufferedLlmChunk::new(1, 20, b"late")])
        .await
        .unwrap();
    store
        .record_llm_request("cleanup", &serde_json::json!({}), "{}")
        .await
        .unwrap();
    store
        .finish_llm_call("cleanup", "completed", Some("stop"), 30, None, None)
        .await
        .unwrap();
    assert_eq!(store.statistics_storage().await.unwrap().call_count, 0);
    assert!(store.llm_call_attempts("cleanup").await.unwrap().is_empty());
    assert!(store.llm_call_chunks("cleanup").await.unwrap().is_empty());
    assert!(store.llm_call_request("cleanup").await.unwrap().is_none());
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .is_empty());
    store.close().await;
}

#[tokio::test]
async fn restart_marks_running_calls_and_attempts_interrupted_without_inventing_times() {
    let (directory, store) = database().await;
    start(&store, "interrupted").await;
    store
        .record_llm_call_metrics(
            "interrupted",
            &LlmCallMetrics {
                response_bytes_delta: 4,
                usage: Some(Usage {
                    input_tokens: Some(10),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    start(&store, "already-cancelled").await;
    store
        .finish_llm_call("already-cancelled", "cancelled", None, 10, None, None)
        .await
        .unwrap();
    let cancelled = store.llm_call_attempts("already-cancelled").await.unwrap()[0].clone();
    store.close().await;
    let reopened = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("attempts.db").display()
    ))
    .await
    .unwrap();
    let summary = reopened.llm_call("interrupted").await.unwrap().unwrap();
    assert_eq!(
        summary.selection_reason,
        Some(crate::model::SelectionReason::RunBinding)
    );
    let attempts = reopened.llm_call_attempts("interrupted").await.unwrap();
    assert_eq!(summary.status, "interrupted");
    assert_eq!(summary.finished_at_ms, None);
    assert_eq!(summary.duration_ms, None);
    assert_eq!(attempts[0].status, "interrupted");
    assert_eq!(attempts[0].send_state, SendState::SendStarted);
    assert_eq!(attempts[0].finished_at_ms, None);
    assert_eq!(attempts[0].duration_ms, None);
    assert_eq!(attempts[0].response_bytes, 4);
    assert_eq!(attempts[0].input_tokens, Some(10));
    assert_eq!(attempts[0].output_tokens, None);
    let preserved = reopened
        .llm_call_attempts("already-cancelled")
        .await
        .unwrap();
    assert_eq!(preserved[0].attempt_id, cancelled.attempt_id);
    assert_eq!(preserved[0].status, "cancelled");
    assert_eq!(preserved[0].finished_at_ms, cancelled.finished_at_ms);
    assert_eq!(preserved[0].duration_ms, cancelled.duration_ms);
    reopened.close().await;
}

#[tokio::test]
async fn upgrading_from_1007_preserves_history_without_inventing_attempts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("before-attempts.db");
    let previous = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
    Migrator {
        migrations: Cow::Owned(
            MIGRATIONS
                .iter()
                .take_while(|entry| entry.version <= 1007)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&previous)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
            provider_url, request_type, request_url, model_id, response_model_id, display_name,
            status, send_state, created_at_ms, message_count, tool_count, detailed,
            input_tokens, output_tokens, response_bytes, stream_event_count
         ) VALUES (
            'historical', 'old-run', 'old-conversation', 0, 'old-model', 'openai-chat',
            'https://supplier.invalid/v1', 'openai-chat', 'https://supplier.invalid/v1/chat/completions',
            'requested-model', 'reported-model', 'Historical model', 'completed',
            'response_received', 1, 1, 0, 0, 12, NULL, 25, 3
         )",
    )
    .execute(&previous)
    .await
    .unwrap();
    previous.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let summary = store.llm_call("historical").await.unwrap().unwrap();
    assert_eq!(summary.selection_reason, None);
    assert_eq!(summary.model_id, "requested-model");
    assert_eq!(summary.response_model_id.as_deref(), Some("reported-model"));
    assert_eq!(summary.status, "completed");
    assert_eq!(summary.send_state, SendState::ResponseReceived);
    assert_eq!(summary.input_tokens, Some(12));
    assert_eq!(summary.output_tokens, None);
    assert_eq!(summary.response_bytes, 25);
    assert_eq!(summary.stream_event_count, 3);
    assert!(store
        .llm_call_attempts("historical")
        .await
        .unwrap()
        .is_empty());
    let applied: Vec<(i64, bool, Vec<u8>)> =
        sqlx::query_as("SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(store.pool())
            .await
            .unwrap();
    let expected = MIGRATIONS
        .iter()
        .map(|entry| (entry.version, true, entry.checksum.to_vec()))
        .collect::<Vec<_>>();
    assert_eq!(applied, expected);
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .is_empty());
    store.close().await;
}
