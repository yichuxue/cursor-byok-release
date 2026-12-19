use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWrite};

use super::*;

mod exact;
mod limits;
mod metrics;

async fn history() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("export.db").display()
    ))
    .await
    .unwrap();
    sqlx::raw_sql(
        "WITH RECURSIVE samples(number) AS (
            VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 251
         )
         INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, model_hash,
            provider_type, provider_url, request_type, request_url, model_id,
            display_name, status, send_state, created_at_ms, message_count, tool_count,
            detailed, input_tokens, output_tokens, finish_reason, error_kind, error_message,
            usage_json
         ) SELECT printf('cursor-editor-%03d', number), 'run-a', 'thread-a', number,
            CASE WHEN number % 2 = 0 THEN 'alpha' ELSE 'beta' END,
            'openai-chat', 'https://supplier.invalid/PRIVATE_PATH?token=PRIVATE_TOKEN',
            'openai-chat', 'https://PRIVATE_USER:PRIVATE_PASSWORD@supplier.invalid:8443/PRIVATE_PATH?token=PRIVATE_TOKEN#PRIVATE_HASH',
            CASE WHEN number % 2 = 0 THEN 'alpha-model' ELSE 'beta-model' END,
            'Synthetic', CASE WHEN number % 2 = 0 THEN 'completed' ELSE 'error' END,
            'response_received', 1000 + number, 1, 0, 1,
            CASE WHEN number % 2 = 0 THEN 0 ELSE NULL END, NULL,
            'PRIVATE_FINISH', 'PRIVATE_KIND', 'PRIVATE_ERROR', '{\"secret\":\"PRIVATE_USAGE\"}'
         FROM samples;
         INSERT INTO llm_call_requests (call_id, headers_json, body_json, byte_count)
         VALUES ('cursor-editor-251', '{\"Authorization\":\"PRIVATE_KEY\"}',
            '{\"messages\":\"PRIVATE_BODY\"}', 22);
         INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
         VALUES ('cursor-editor-251', 0, 0, 'PRIVATE_CHUNK', 13);
         INSERT INTO llm_call_attempts (
            attempt_id, call_id, attempt_index, status, send_state, destination,
            protocol, model_id, created_at_ms, error_kind, finish_reason
         ) VALUES ('attempt-1', 'cursor-editor-251', 1, 'error', 'failed_before_send',
            'supplier.invalid:8443', 'openai-chat', 'beta-model', 1251,
            'PRIVATE_KIND', 'PRIVATE_FINISH'),
            ('attempt-2', 'cursor-editor-251', 2, 'error', 'response_received',
            'supplier.invalid:8443', 'openai-chat', 'beta-model', 1252,
            'provider', 'stop');
         INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms, finished_at_ms, error_message)
         VALUES ('official', 'cursor_official', 'completed', 2000, 2042, 'PRIVATE_OFFICIAL_ERROR');",
    )
    .execute(store.pool())
    .await
    .unwrap();
    (directory, store)
}

async fn export(store: &Store, filter: CallFilter<'_>) -> (CallExportSummary, Value, String) {
    let mut bytes = Vec::new();
    let summary = store
        .write_call_export(filter, &mut bytes, &CancellationToken::new())
        .await
        .unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let value = serde_json::from_str(&text).unwrap();
    (summary, value, text)
}

fn assert_keys(value: &Value, expected: &[&str]) {
    let actual = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(actual, expected.iter().copied().collect());
}

#[tokio::test]
async fn all_pages_use_an_explicit_metadata_allowlist_and_keep_unknown_usage_null() {
    let (_directory, store) = history().await;
    let (summary, value, text) = export(&store, CallFilter::default()).await;
    assert_eq!(summary.total_calls, 252);
    assert_eq!(summary.exported_calls, 252);
    assert_eq!(summary.exported_attempts, 2);
    assert!(!summary.truncated);
    assert_eq!(value["schema_version"], 1);
    let calls = value["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 252);
    assert_eq!(calls[0]["call_id"], "cursor:official");
    assert!(calls[0]["input_tokens"].is_null());
    assert!(calls[0]["metadata"].is_null());
    let first = &calls[1];
    assert_eq!(first["destination"], "supplier.invalid:8443");
    assert_eq!(first["attempts"][0]["destination"], "supplier.invalid:8443");
    assert!(first["input_tokens"].is_null());
    assert!(first["output_tokens"].is_null());
    assert!(first["estimated_cost_usd"].is_null());
    assert!(first["metadata"]["input_per_million"].is_null());
    assert!(first["metadata"]["error_kind"].is_null());
    assert!(first["metadata"]["finish_reason"].is_null());
    assert_eq!(
        first["attempts"][0].get("channel_grant_id"),
        Some(&Value::Null)
    );
    assert_eq!(
        first["attempts"][0].get("deployment_grant_id"),
        Some(&Value::Null)
    );
    for attempt in first["attempts"].as_array().unwrap() {
        assert_eq!(attempt.get("max_output_tokens"), Some(&Value::Null));
    }
    assert!(first["attempts"][0]["input_tokens"].is_null());
    assert!(first["attempts"][0]["error_kind"].is_null());
    assert_eq!(first["attempts"][1]["error_kind"], "provider");
    assert_eq!(first["attempts"][1]["finish_reason"], "stop");
    assert_eq!(calls[2]["input_tokens"], 0);
    assert_keys(
        first,
        &[
            "call_id",
            "model_id",
            "response_model_id",
            "destination",
            "protocol",
            "ttft_ms",
            "http_status",
            "status",
            "send_state",
            "created_at_ms",
            "duration_ms",
            "input_tokens",
            "output_tokens",
            "estimated_cost_usd",
            "route",
            "conversation_id",
            "metadata",
            "attempts",
            "total_attempts",
            "omitted_attempts",
        ],
    );
    assert_keys(
        &first["metadata"],
        &[
            "run_id",
            "provider_call_index",
            "model_hash",
            "provider_type",
            "display_name",
            "selection_reason",
            "reasoning_effort",
            "fast",
            "context_window_tokens",
            "finish_reason",
            "error_kind",
            "request_started_at_ms",
            "response_headers_at_ms",
            "first_event_at_ms",
            "first_text_at_ms",
            "first_valid_response_at_ms",
            "finished_at_ms",
            "queue_ms",
            "ttfb_ms",
            "ttfr_ms",
            "total_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "reasoning_tokens",
            "message_count",
            "tool_count",
            "request_bytes",
            "response_bytes",
            "stream_event_count",
            "input_per_million",
            "output_per_million",
            "cache_read_per_million",
            "cache_write_per_million",
        ],
    );
    assert_keys(
        &first["attempts"][0],
        &[
            "attempt_id",
            "attempt_index",
            "channel_grant_id",
            "deployment_grant_id",
            "status",
            "send_state",
            "destination",
            "protocol",
            "model_id",
            "response_model_id",
            "max_output_tokens",
            "created_at_ms",
            "request_started_at_ms",
            "response_headers_at_ms",
            "first_event_at_ms",
            "first_text_at_ms",
            "finished_at_ms",
            "duration_ms",
            "ttfb_ms",
            "ttft_ms",
            "http_status",
            "finish_reason",
            "error_kind",
            "request_bytes",
            "response_bytes",
            "stream_event_count",
            "input_tokens",
            "output_tokens",
            "total_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "reasoning_tokens",
            "estimated_cost_usd",
            "input_per_million",
            "output_per_million",
            "cache_read_per_million",
            "cache_write_per_million",
        ],
    );
    assert!(!text.contains("PRIVATE_"));
    for forbidden in [
        "request_url",
        "provider_url",
        "headers",
        "body",
        "error_message",
        "usage_json",
        "label",
        "credential_ref",
        "api_key",
    ] {
        assert!(
            !text.contains(&format!("\"{forbidden}\":")),
            "export included {forbidden}"
        );
    }
}

#[tokio::test]
async fn exported_attempts_keep_only_the_public_grant_number_or_null() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "INSERT INTO model_channels(channel_id, name, protocol, base_url, created_at_ms, updated_at_ms)
         VALUES ('channel', 'Fixture', 'openai-chat', 'https://supplier.invalid', 1, 1);
         INSERT INTO channel_grants(grant_id, channel_id, credential_ref, label, status)
         VALUES (9007199254740993, 'channel', '00000000-0000-4000-8000-000000000001', 'PRIVATE_LABEL', 'revoked');
         UPDATE llm_call_attempts SET deployment_grant_id = 9223372036854775807 WHERE attempt_id = 'attempt-1';
         UPDATE llm_call_attempts SET channel_grant_id = 9007199254740993 WHERE attempt_id = 'attempt-2';",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        search: "cursor-editor-251",
        ..Default::default()
    };
    let (_, value, text) = export(&store, filter).await;
    let attempts = &value["calls"][0]["attempts"];
    assert_eq!(attempts[0].get("channel_grant_id"), Some(&Value::Null));
    assert_eq!(attempts[0]["deployment_grant_id"].as_i64(), Some(i64::MAX));
    assert_eq!(attempts[1].get("deployment_grant_id"), Some(&Value::Null));
    assert_eq!(
        attempts[1]["channel_grant_id"].as_i64(),
        Some(9_007_199_254_740_993)
    );
    assert!(!text.contains("PRIVATE_"));
    assert!(!text.contains("00000000-0000-4000-8000-000000000001"));
}

#[tokio::test]
async fn invalid_stored_grant_numbers_are_never_exported_as_ids_or_text() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "PRAGMA ignore_check_constraints = ON;
         UPDATE llm_call_attempts SET channel_grant_id = 0 WHERE attempt_id = 'attempt-1';
         UPDATE llm_call_attempts SET channel_grant_id = 'PRIVATE_REFERENCE' WHERE attempt_id = 'attempt-2';
         PRAGMA ignore_check_constraints = OFF;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        search: "cursor-editor-251",
        ..Default::default()
    };
    let (summary, value, text) = export(&store, filter).await;
    assert_eq!(summary.exported_attempts, 2);
    for attempt in value["calls"][0]["attempts"].as_array().unwrap() {
        assert_eq!(attempt.get("channel_grant_id"), Some(&Value::Null));
        assert_eq!(attempt.get("deployment_grant_id"), Some(&Value::Null));
    }
    assert!(!text.contains("PRIVATE_"));
}

#[tokio::test]
async fn invalid_or_conflicting_deployment_grants_are_unknown_in_history_and_export() {
    let (_directory, store) = history().await;
    for invalid in ["0", "-1", "1.5", "'PRIVATE_REFERENCE'"] {
        sqlx::raw_sql(&format!(
            "PRAGMA ignore_check_constraints = ON;
             UPDATE llm_call_attempts SET deployment_grant_id = {invalid} WHERE attempt_id = 'attempt-1';
             UPDATE llm_call_attempts SET channel_grant_id = 1, deployment_grant_id = 2 WHERE attempt_id = 'attempt-2';
             PRAGMA ignore_check_constraints = OFF;"
        ))
        .execute(store.pool())
        .await
        .unwrap();
        let id = "cursor-editor-251";
        let attempts = store.llm_call_attempts(id).await.unwrap();
        assert_eq!(attempts.len(), 2);
        for attempt in attempts {
            assert_eq!(attempt.channel_grant_id, None);
            assert_eq!(attempt.deployment_grant_id, None);
        }
        let filter = CallFilter {
            search: id,
            ..Default::default()
        };
        let (summary, value, text) = export(&store, filter).await;
        assert_eq!(summary.exported_attempts, 2);
        for attempt in value["calls"][0]["attempts"].as_array().unwrap() {
            assert_eq!(attempt.get("channel_grant_id"), Some(&Value::Null));
            assert_eq!(attempt.get("deployment_grant_id"), Some(&Value::Null));
        }
        assert!(!text.contains("PRIVATE_"));
    }
    store.close().await;
}

#[tokio::test]
async fn capacity_exports_only_as_an_exact_call_or_attempt_error_kind() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET error_kind = 'capacity', finish_reason = 'capacity'
             WHERE call_id = 'cursor-editor-251';
         UPDATE llm_calls SET error_kind = 'capacity: PRIVATE_DETAIL' WHERE call_id = 'cursor-editor-249';
         UPDATE llm_call_attempts SET error_kind = 'capacity: PRIVATE_DETAIL' WHERE attempt_id = 'attempt-1';
         UPDATE llm_call_attempts SET error_kind = 'capacity', finish_reason = 'capacity'
             WHERE attempt_id = 'attempt-2';",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        status: Some("error"),
        range: Some(1249..1252),
        ..Default::default()
    };
    let (summary, value, text) = export(&store, filter).await;
    assert_eq!(summary.exported_calls, 2);
    let call = &value["calls"][0];
    assert_eq!(call["metadata"]["error_kind"], "capacity");
    assert!(call["metadata"]["finish_reason"].is_null());
    assert_eq!(call["attempts"][0].get("error_kind"), Some(&Value::Null));
    assert_eq!(call["attempts"][1]["error_kind"], "capacity");
    assert!(call["attempts"][1]["finish_reason"].is_null());
    assert_eq!(
        value["calls"][1]["metadata"].get("error_kind"),
        Some(&Value::Null)
    );
    assert!(!text.contains("PRIVATE_"));
}

#[test]
fn aggregate_buckets_and_trace_categories_are_not_exportable_call_errors() {
    for category in ["none", "unknown", "queue_capacity", "CAPACITY", "capacity "] {
        let mut error = Some(category.to_owned());
        sanitize_result(&mut None, &mut error);
        assert_eq!(error, None, "{category}");
    }
}

#[tokio::test]
async fn timeout_is_exported_for_calls_and_attempts_without_raw_errors() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET error_kind = 'timeout' WHERE call_id = 'cursor-editor-251';
         UPDATE llm_call_attempts SET error_kind = 'timeout' WHERE attempt_id = 'attempt-2';
         UPDATE llm_call_attempts SET error_kind = 'timeout: PRIVATE_DETAIL' WHERE attempt_id = 'attempt-1';",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        search: "cursor-editor-251",
        ..Default::default()
    };
    let (_, value, text) = export(&store, filter).await;
    let call = &value["calls"][0];
    assert_eq!(call["metadata"]["error_kind"], "timeout");
    assert_eq!(call["attempts"][0].get("error_kind"), Some(&Value::Null));
    assert_eq!(call["attempts"][1]["error_kind"], "timeout");
    assert!(!text.contains("PRIVATE_"));
}

#[tokio::test]
async fn exports_only_real_session_ids_and_keeps_the_field_present() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET call_id = 'model-test-no-session', conversation_id = 'synthetic-session'
             WHERE call_id = 'cursor-editor-001';
         UPDATE llm_calls SET conversation_id = call_id WHERE call_id = 'cursor-editor-002';
         UPDATE llm_calls SET conversation_id = '' WHERE call_id = 'cursor-editor-003';
         UPDATE llm_calls SET conversation_id = 'real-session' WHERE call_id = 'cursor-editor-004';
         INSERT INTO cursor_run_traces (request_id, route, status, received_at_ms, conversation_id)
         VALUES ('official-with-session', 'cursor_official', 'completed', 3000, 'official-session'),
            ('official-empty-session', 'cursor_official', 'completed', 3001, '');",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let (_, value, _) = export(&store, CallFilter::default()).await;
    let calls = value["calls"].as_array().unwrap();
    for call_id in [
        "model-test-no-session",
        "cursor-editor-002",
        "cursor-editor-003",
        "cursor:official",
        "cursor:official-empty-session",
    ] {
        let call = calls
            .iter()
            .find(|call| call["call_id"] == call_id)
            .unwrap();
        assert_eq!(call.get("conversation_id"), Some(&Value::Null), "{call_id}");
    }
    for (call_id, expected_session) in [
        ("cursor-editor-004", "real-session"),
        ("cursor:official-with-session", "official-session"),
    ] {
        let call = calls
            .iter()
            .find(|call| call["call_id"] == call_id)
            .unwrap();
        assert_eq!(call["conversation_id"], expected_session, "{call_id}");
    }
}

#[tokio::test]
async fn selection_reason_matches_history_and_counts_toward_metadata_bytes() {
    let (_directory, store) = history().await;
    let sql = related_text_bytes();
    let related_bytes = || {
        sqlx::query_scalar::<_, i64>(&sql)
            .bind("cursor-editor-251")
            .bind(2_i64)
            .fetch_one(store.pool())
    };
    let before = related_bytes().await.unwrap();
    sqlx::query("UPDATE llm_calls SET selection_reason = ? WHERE call_id = 'cursor-editor-251'")
        .bind(SelectionReason::ClientAlias)
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(
        related_bytes().await.unwrap() - before,
        "client_alias".len() as i64
    );

    let page = store.call_page(1, 3, CallFilter::default()).await.unwrap();
    let (_, value, _) = export(&store, CallFilter::default()).await;
    let calls = &value["calls"];
    assert!(page.calls[0].selection_reason.is_none());
    assert!(calls[0]["metadata"].is_null());
    assert_eq!(
        page.calls[1].selection_reason,
        Some(SelectionReason::ClientAlias)
    );
    assert_eq!(calls[1]["metadata"]["selection_reason"], "client_alias");
    assert!(page.calls[2].selection_reason.is_none());
    assert_eq!(
        calls[2]["metadata"].get("selection_reason"),
        Some(&Value::Null)
    );
}

#[tokio::test]
async fn history_and_export_agree_on_recorded_parameters_and_unknown_values() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET reasoning_effort = 'max', fast = 1 WHERE call_id = 'cursor-editor-251';
         UPDATE llm_calls SET reasoning_effort = 'none' WHERE call_id = 'cursor-editor-250';
         UPDATE llm_calls SET reasoning_effort = 'PRIVATE_OPTION' WHERE call_id = 'cursor-editor-249';
         UPDATE llm_calls SET reasoning_effort = 'high' WHERE call_id = 'cursor-editor-248';",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let page = store.call_page(1, 6, CallFilter::default()).await.unwrap();
    let (_, value, text) = export(&store, CallFilter::default()).await;
    assert!(!text.contains("PRIVATE_OPTION"));
    for (index, (effort, fast)) in [
        (None, None),
        (Some("max"), Some(true)),
        (Some("none"), Some(false)),
        (None, Some(false)),
        (Some("high"), Some(false)),
        (None, Some(false)),
    ]
    .into_iter()
    .enumerate()
    {
        let row = &page.calls[index];
        let exported = &value["calls"][index];
        assert_eq!(exported["call_id"], row.call_id);
        assert_eq!(row.reasoning_effort.as_deref(), effort);
        assert_eq!(row.fast, fast);
        assert_eq!(exported["metadata"]["reasoning_effort"].as_str(), effort);
        assert_eq!(exported["metadata"]["fast"].as_bool(), fast);
    }
}

#[tokio::test]
async fn history_and_export_preserve_reported_totals_for_calls_and_attempts() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET input_tokens = 70, output_tokens = 20,
             total_tokens = CASE provider_call_index
                 WHEN 251 THEN 119 WHEN 250 THEN NULL WHEN 249 THEN -1 WHEN 248 THEN 0 END
         WHERE provider_call_index BETWEEN 248 AND 251;
         UPDATE llm_call_attempts SET input_tokens = 70, output_tokens = 20, total_tokens = 119
         WHERE attempt_id = 'attempt-2';
         INSERT INTO llm_call_attempts (
             attempt_id, call_id, attempt_index, status, send_state, protocol, model_id,
             created_at_ms, input_tokens, output_tokens, total_tokens
         ) SELECT 'attempt-' || call_id, call_id, 1, status, send_state, request_type, model_id,
             created_at_ms, input_tokens, output_tokens, total_tokens
         FROM llm_calls WHERE provider_call_index BETWEEN 248 AND 250;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        range: Some(1248..2001),
        ..Default::default()
    };
    let page = store.call_page(1, 5, filter.clone()).await.unwrap();
    let (_, value, _) = export(&store, filter).await;
    let calls = value["calls"].as_array().unwrap();
    assert_eq!(page.calls.len(), 5);
    assert_eq!(calls.len(), 5);
    for (index, (id, total)) in [
        ("cursor:official", None),
        ("cursor-editor-251", Some(119)),
        ("cursor-editor-250", None),
        ("cursor-editor-249", None),
        ("cursor-editor-248", Some(0)),
    ]
    .into_iter()
    .enumerate()
    {
        let row = &page.calls[index];
        let exported = &calls[index];
        assert_eq!(row.call_id, id);
        assert_eq!(exported["call_id"], id);
        assert_eq!(row.total_tokens, total, "{id}");
        let attempts = exported["attempts"].as_array().unwrap();
        if id == "cursor:official" {
            assert_eq!(exported.get("metadata"), Some(&Value::Null));
            assert!(attempts.is_empty());
            continue;
        }
        let expected = serde_json::json!(row.total_tokens);
        assert_eq!(
            exported["metadata"].get("total_tokens"),
            Some(&expected),
            "{id}"
        );
        assert_eq!(
            attempts.last().unwrap().get("total_tokens"),
            Some(&expected),
            "{id}"
        );
    }
    assert_eq!(
        calls[1]["attempts"][0].get("total_tokens"),
        Some(&Value::Null)
    );
}

#[tokio::test]
async fn exported_filters_match_history_including_model_scope_and_localized_routes() {
    let (_directory, store) = history().await;
    let routes = ["cursor_editor".to_owned()];
    let models = ["alpha".to_owned()];
    for filter in [
        CallFilter {
            status: Some("error"),
            search: "thread-a",
            ..Default::default()
        },
        CallFilter {
            search: "translated source",
            routes: &routes,
            range: Some(1200..1252),
            ..Default::default()
        },
        CallFilter {
            model_ids: &models,
            range: Some(1200..1252),
            ..Default::default()
        },
        CallFilter {
            search: "no matches",
            ..Default::default()
        },
        CallFilter {
            source: Some("cursor_official"),
            ..Default::default()
        },
        CallFilter {
            source: Some("cursor_editor"),
            search: "thread-a",
            range: Some(1200..1252),
            ..Default::default()
        },
        CallFilter {
            source: Some("external_api"),
            ..Default::default()
        },
    ] {
        let page = store.call_page(1, 100, filter.clone()).await.unwrap();
        let (summary, value, _) = export(&store, filter).await;
        assert_eq!(summary.total_calls, page.total);
        let ids = value["calls"]
            .as_array()
            .unwrap()
            .iter()
            .take(100)
            .map(|call| call["call_id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            page.calls
                .iter()
                .map(|call| call.call_id.as_str())
                .collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
async fn agent_review_is_distinct_in_history_source_search_and_export() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET call_id = 'agent-review-' || provider_call_index,
            selection_reason = 'invocation_model', conversation_id = ''
         WHERE provider_call_index IN (248, 249);
         UPDATE llm_calls SET call_id = 'other-agent-review-250',
            selection_reason = 'invocation_model' WHERE provider_call_index = 250;
         UPDATE llm_calls SET call_id = 'commit-message-current',
            selection_reason = 'commit_setting' WHERE provider_call_index = 247;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let routes = ["agent_review".into()];
    let translated = CallFilter {
        search: "代码评审",
        routes: &routes,
        ..Default::default()
    };
    let page = store.call_page(2, 1, translated.clone()).await.unwrap();
    assert_eq!((page.page, page.total), (2, 2));
    assert_eq!(page.calls[0].call_id, "agent-review-248");

    for (source, expected) in [
        ("agent_review", vec!["agent-review-249", "agent-review-248"]),
        ("local_byok", vec!["other-agent-review-250"]),
        ("git_commit", vec!["commit-message-current"]),
    ] {
        let filter = CallFilter {
            source: Some(source),
            ..Default::default()
        };
        let page = store.call_page(1, 10, filter.clone()).await.unwrap();
        let (summary, value, _) = export(&store, filter).await;
        assert_eq!(page.total, expected.len() as i64, "{source}");
        assert_eq!(summary.total_calls, page.total);
        assert_eq!(summary.exported_calls, page.total);
        for (index, id) in expected.into_iter().enumerate() {
            let row = &page.calls[index];
            assert_eq!(row.call_id, id);
            assert_eq!(row.route, source);
            assert_eq!(calls::route(id, row.selection_reason), source);
            let exported = &value["calls"][index];
            assert_eq!(exported["call_id"], id);
            assert_eq!(exported["route"], source);
            if source == "agent_review" {
                assert_eq!(exported["metadata"]["selection_reason"], "invocation_model");
                assert!(exported["conversation_id"].is_null());
            }
        }
    }
    let (summary, _, _) = export(
        &store,
        CallFilter {
            source: Some("local_byok"),
            ..translated
        },
    )
    .await;
    assert_eq!(summary.total_calls, 0);
}

#[tokio::test]
async fn grok_cli_search_and_export_match_across_pages_without_other_sources() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET call_id = 'grok-cli-' || provider_call_index,
            selection_reason = 'invocation_model' WHERE provider_call_index <= 246;
         UPDATE llm_calls SET call_id = 'grok-cli-legacy' WHERE provider_call_index = 248;
         UPDATE llm_calls SET call_id = 'agent-review-current',
            selection_reason = 'invocation_model' WHERE provider_call_index = 250;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let routes = ["grok_cli".into()];
    let models = ["alpha".into()];
    let filter = CallFilter {
        source: Some("grok_cli"),
        metric: None,
        routes: &routes,
        search: "Grok CLI",
        search_mode: crate::store::CallSearchMode::Text,
        model_ids: &models,
        status: Some("completed"),
        range: Some(1010..1251),
    };
    let page = store.call_page(2, 100, filter.clone()).await.unwrap();
    assert_eq!((page.total, page.page, page.calls.len()), (119, 2, 19));
    let (summary, value, text) = export(&store, filter.clone()).await;
    assert_eq!(summary.total_calls, page.total);
    assert_eq!(summary.exported_calls, page.total);
    assert!(!text.contains("PRIVATE_"));
    let rows = value["calls"].as_array().unwrap();
    assert_eq!(rows.len(), 119);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row["call_id"], format!("grok-cli-{}", 246 - index * 2));
        assert_eq!(row["route"], "grok_cli");
        assert_eq!(row["metadata"]["selection_reason"], "invocation_model");
    }
    for (call, exported) in page.calls.iter().zip(&rows[100..]) {
        assert_eq!(call.call_id, exported["call_id"]);
        assert_eq!(call.route, "grok_cli");
        assert_eq!(
            calls::route(&call.call_id, call.selection_reason),
            "grok_cli"
        );
    }
    for source in ["local_byok", "agent_review", "cursor_editor"] {
        let (summary, _, _) = export(
            &store,
            CallFilter {
                source: Some(source),
                ..filter.clone()
            },
        )
        .await;
        assert_eq!(summary.total_calls, 0, "{source}");
    }
}

#[tokio::test]
async fn git_commit_and_local_exports_apply_the_same_intersection_as_history() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET call_id = 'commit-message-' || provider_call_index,
            selection_reason = CASE provider_call_index WHEN 246 THEN NULL
                WHEN 247 THEN 'prepared_run' ELSE 'commit_setting' END,
            model_hash = CASE WHEN provider_call_index = 243 THEN 'other' ELSE 'chosen' END,
            status = CASE WHEN provider_call_index = 244 THEN 'error' ELSE 'completed' END,
            conversation_id = CASE WHEN provider_call_index = 245 THEN 'other' ELSE 'thread-a' END
         WHERE provider_call_index BETWEEN 240 AND 250",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let models = ["chosen".into()];
    for (source, indices) in [
        ("git_commit", vec![249, 248, 242, 241]),
        ("local_byok", vec![247, 246]),
    ] {
        let filter = CallFilter {
            source: Some(source),
            status: Some("completed"),
            search: "THREAD-A",
            range: Some(1241..1250),
            model_ids: &models,
            ..Default::default()
        };
        let page = store.call_page(1, 10, filter.clone()).await.unwrap();
        let (summary, value, _) = export(&store, filter).await;
        assert_eq!(page.total, indices.len() as i64);
        assert_eq!(summary.total_calls, page.total);
        assert_eq!(summary.exported_calls, page.total);
        for (index, number) in indices.into_iter().enumerate() {
            let row = &page.calls[index];
            let exported = &value["calls"][index];
            assert_eq!(row.call_id, format!("commit-message-{number}"));
            assert_eq!(row.route, source);
            assert_eq!(exported["call_id"], row.call_id);
            assert_eq!(exported["route"], source);
            assert_eq!(
                exported["metadata"]["selection_reason"].as_str(),
                row.selection_reason.map(SelectionReason::as_str)
            );
        }
    }
}

#[tokio::test]
async fn official_records_do_not_inherit_provider_metadata_from_a_colliding_identifier() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET call_id = 'cursor:official', context_window_tokens = 4096
         WHERE call_id = 'cursor-editor-250';
         INSERT INTO llm_call_attempts (
             attempt_id, call_id, attempt_index, status, send_state, protocol, model_id, created_at_ms
         ) VALUES ('collision', 'cursor:official', 1, 'completed', 'response_received',
             'openai-chat', 'alpha-model', 1250);",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let (summary, value, _) = export(&store, CallFilter::default()).await;
    assert_eq!(summary.exported_attempts, 3);
    let calls = value["calls"].as_array().unwrap();
    let official = calls
        .iter()
        .find(|call| call["route"] == "cursor_official")
        .unwrap();
    assert!(official["metadata"].is_null());
    assert_eq!(official["total_attempts"], 0);
    assert!(official["attempts"].as_array().unwrap().is_empty());
    let provider = calls
        .iter()
        .find(|call| call["call_id"] == "cursor:official" && call["route"] != "cursor_official")
        .unwrap();
    assert_eq!(provider["metadata"]["display_name"], "Synthetic");
    assert_eq!(provider["metadata"]["context_window_tokens"], 4096);
    assert_eq!(provider["attempts"][0]["attempt_id"], "collision");
}

#[tokio::test]
async fn a_single_snapshot_survives_concurrent_inserts_updates_and_statistics_cleanup() {
    let (_directory, store) = history().await;
    let (mut writer, mut reader) = tokio::io::duplex(64);
    let exporting = store.clone();
    let task = tokio::spawn(async move {
        exporting
            .write_call_export(
                CallFilter::default(),
                &mut writer,
                &CancellationToken::new(),
            )
            .await
    });
    let mut first = [0];
    reader.read_exact(&mut first).await.unwrap();
    sqlx::raw_sql(
        "DELETE FROM llm_calls;
         INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
         VALUES ('newer', 'cursor_official', 'running', 5000);",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let mut bytes = Vec::from(first);
    reader.read_to_end(&mut bytes).await.unwrap();
    let summary = task.await.unwrap().unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(summary.exported_calls, 252);
    assert_eq!(summary.exported_attempts, 2);
    assert_eq!(value["calls"].as_array().unwrap().len(), 252);
    assert_eq!(value["calls"][1]["call_id"], "cursor-editor-251");
    assert_eq!(
        store
            .call_page(1, 100, Default::default())
            .await
            .unwrap()
            .total,
        2
    );
}

#[tokio::test]
async fn call_and_attempt_limits_publish_exact_omitted_counts() {
    let (_directory, store) = history().await;
    let mut bytes = Vec::new();
    let summary = store
        .write_call_export_with_limits(
            CallFilter::default(),
            &mut bytes,
            &CancellationToken::new(),
            CallExportLimits {
                calls: 2,
                attempts_per_call: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(summary.exported_calls, 2);
    assert_eq!(summary.omitted_calls, 250);
    assert_eq!(summary.exported_attempts, 1);
    assert_eq!(summary.omitted_attempts_in_exported_calls, 1);
    assert_eq!(summary.truncation_reasons, ["calls", "attempts_per_call"]);
    assert!(summary.truncated);
    assert_eq!(value["calls"][1]["total_attempts"], 2);
    assert_eq!(value["calls"][1]["omitted_attempts"], 1);
    assert_eq!(value["summary"]["omitted_calls"], 250);
}

#[tokio::test]
async fn byte_and_record_limits_leave_a_complete_json_document_with_a_warning() {
    let (_directory, store) = history().await;
    for limits in [
        CallExportLimits {
            bytes: 3000,
            ..Default::default()
        },
        CallExportLimits {
            record_bytes: 100,
            ..Default::default()
        },
    ] {
        let mut bytes = Vec::new();
        let summary = store
            .write_call_export_with_limits(
                CallFilter::default(),
                &mut bytes,
                &CancellationToken::new(),
                limits,
            )
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(summary.truncated);
        assert_eq!(summary.exported_calls + summary.omitted_calls, 252);
        assert_eq!(
            value["calls"].as_array().unwrap().len(),
            summary.exported_calls as usize
        );
        assert!(bytes.len() <= limits.bytes);
    }
}

#[tokio::test]
async fn oversized_text_fields_are_rejected_before_loading_records_metadata_or_attempts() {
    for (table, column, key, identity) in [
        ("llm_calls", "request_url", "call_id", "cursor-editor-251"),
        ("llm_calls", "display_name", "call_id", "cursor-editor-251"),
        ("llm_call_attempts", "model_id", "attempt_id", "attempt-1"),
    ] {
        let (_directory, store) = history().await;
        let oversized = format!("PRIVATE_OVERSIZED_{}", "x".repeat(256 * 1024));
        sqlx::query(&format!("UPDATE {table} SET {column} = ? WHERE {key} = ?"))
            .bind(&oversized)
            .bind(identity)
            .execute(store.pool())
            .await
            .unwrap();
        let (summary, value, text) = export(&store, CallFilter::default()).await;
        assert_eq!(summary.exported_calls, 1, "{table}.{column}");
        assert_eq!(summary.omitted_calls, 251);
        assert_eq!(summary.truncation_reasons, ["record_bytes"]);
        assert_eq!(value["calls"].as_array().unwrap().len(), 1);
        assert!(text.len() < 8192);
        assert!(!text.contains("PRIVATE_OVERSIZED"));
    }
}

#[tokio::test]
async fn cancellation_releases_a_slow_consumer_without_changing_call_statuses() {
    let (_directory, store) = history().await;
    let (mut writer, _reader) = tokio::io::duplex(1);
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let exporting = store.clone();
    let task = tokio::spawn(async move {
        exporting
            .write_call_export(CallFilter::default(), &mut writer, &token)
            .await
    });
    tokio::task::yield_now().await;
    cancellation.cancel();
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(
        store
            .call_page(1, 100, Default::default())
            .await
            .unwrap()
            .total,
        252
    );
    store.pool().acquire().await.unwrap();
}

struct FailedWriter;

impl AsyncWrite for FailedWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::other("synthetic disk failure")))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn writer_failure_is_reported_and_pre_cancelled_export_writes_nothing() {
    let (_directory, store) = history().await;
    assert!(matches!(
        store
            .write_call_export(
                CallFilter::default(),
                &mut FailedWriter,
                &CancellationToken::new(),
            )
            .await,
        Err(Error::Io(_))
    ));
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let mut bytes = Vec::new();
    assert!(matches!(
        store
            .write_call_export(CallFilter::default(), &mut bytes, &cancellation,)
            .await,
        Err(Error::Cancelled)
    ));
    assert!(bytes.is_empty());
}
