use super::*;

use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

async fn database() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("diagnostics.db").display()
    ))
    .await
    .unwrap();
    (directory, store)
}

async fn single_connection(store: &mut Store, directory: &tempfile::TempDir, read_only: bool) {
    store.pool.close().await;
    store.pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(directory.path().join("diagnostics.db"))
                .foreign_keys(true)
                .read_only(read_only),
        )
        .await
        .unwrap();
}

async fn insert_call(
    connection: &mut SqliteConnection,
    call_id: &str,
    created_at_ms: i64,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
            request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed, error_message, usage_json
         ) VALUES (?, 'PRIVATE_RUN', 'PRIVATE_CONVERSATION', 0, 'gemini',
            'https://PRIVATE_HOST.invalid/PRIVATE_PATH?key=PRIVATE_KEY', 'gemini',
            'https://PRIVATE_HOST.invalid/PRIVATE_PATH', 'PRIVATE_MODEL', 'PRIVATE_NAME',
            ?, ?, 1, 0, 1, 'PRIVATE_ERROR', '{\"secret\":\"PRIVATE_USAGE\"}')",
    )
    .bind(call_id)
    .bind(status)
    .bind(created_at_ms)
    .execute(connection)
    .await
    .unwrap();
}

async fn insert_official(
    connection: &mut SqliteConnection,
    request_id: &str,
    received_at_ms: i64,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO cursor_run_traces (
            request_id, conversation_id, route, model_id, status, received_at_ms, error_message
         ) VALUES (?, 'PRIVATE_CONVERSATION', 'cursor_official', 'PRIVATE_MODEL', ?, ?,
                   'PRIVATE_OFFICIAL_ERROR')",
    )
    .bind(request_id)
    .bind(status)
    .bind(received_at_ms)
    .execute(connection)
    .await
    .unwrap();
}

async fn insert_attempt(
    connection: &mut SqliteConnection,
    attempt_id: &str,
    call_id: &str,
    attempt_index: i64,
    created_at_ms: i64,
    status: &str,
) {
    sqlx::query(
        "INSERT INTO llm_call_attempts (
            attempt_id, call_id, attempt_index, status, send_state, destination, protocol,
            model_id, created_at_ms, error_kind, finish_reason
         ) VALUES (?, ?, ?, ?, 'unknown', 'PRIVATE_HOST.invalid', 'gemini', 'PRIVATE_MODEL',
                   ?, 'PRIVATE_KIND', 'PRIVATE_FINISH')",
    )
    .bind(attempt_id)
    .bind(call_id)
    .bind(attempt_index)
    .bind(status)
    .bind(created_at_ms)
    .execute(connection)
    .await
    .unwrap();
}

fn count(counts: &[DiagnosticCount], category: &str) -> i64 {
    counts
        .iter()
        .find(|count| count.category == category)
        .unwrap()
        .count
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

async fn expensive_scan(store: &Store) {
    let created_at_ms = now_ms() - 1000;
    sqlx::raw_sql(&format!(
        "ALTER TABLE llm_calls RENAME TO original_calls;
         CREATE VIEW llm_calls AS
         WITH RECURSIVE samples(number) AS (
            VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 100000000
         )
         SELECT CAST(number AS TEXT) AS call_id, 'completed' AS status,
                'unknown' AS send_state, 'openai-chat' AS request_type,
                NULL AS error_kind, NULL AS http_status, {created_at_ms} AS created_at_ms,
                NULL AS queue_ms, NULL AS ttfb_ms, NULL AS ttfr_ms,
                NULL AS ttft_ms, NULL AS duration_ms FROM samples;"
    ))
    .execute(store.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn empty_diagnostics_keep_latency_unknown_and_explain_measurement_limits() {
    let (_directory, store) = database().await;
    let data = store.local_diagnostics().await.unwrap();
    assert_eq!(data.window_end_ms - data.window_start_ms, 86_400_000);
    assert_eq!(data.calls.custom.total, 0);
    assert_eq!(data.calls.official.total, 0);
    assert_eq!(data.attempts.total, 0);
    assert_eq!(data.trace_details.total, 0);
    assert!(data
        .trace_details
        .statuses
        .iter()
        .all(|count| count.count == 0));
    assert!(data
        .trace_details
        .errors
        .iter()
        .all(|count| count.count == 0));
    assert_eq!(data.performance.eligible_calls, 0);
    assert_eq!(data.performance.sampled_calls, 0);
    assert_eq!(data.performance.sample_limit, 5000);
    assert!(!data.performance.truncated);
    assert!(data.performance.includes_provider_network);
    assert!(!data.performance.cpu_measured);
    assert!(!data.performance.rss_measured);
    assert!(data.database.foreign_keys);
    assert_eq!(data.database.journal_mode, "wal");
    assert!(data.database.applied_migrations > 0);
    assert!(data.database.latest_migration.is_some());
    for latency in [
        data.performance.queue,
        data.performance.headers,
        data.performance.first_response,
        data.performance.first_text,
        data.performance.duration,
    ] {
        assert_eq!((latency.observed, latency.missing), (0, 0));
        assert_eq!(latency.p50_ms, None);
        assert_eq!(latency.p95_ms, None);
        assert_eq!(latency.max_ms, None);
    }
}

#[tokio::test]
async fn gemini_calls_and_attempts_use_their_declared_protocol_category() {
    let (_directory, store) = database().await;
    let mut connection = store.pool().acquire().await.unwrap();
    let created_at_ms = now_ms() - 1000;
    insert_call(&mut connection, "gemini-call", created_at_ms, "completed").await;
    insert_attempt(
        &mut connection,
        "gemini-attempt",
        "gemini-call",
        1,
        created_at_ms,
        "completed",
    )
    .await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET request_type = 'gemini' WHERE call_id = 'gemini-call';
         UPDATE llm_call_attempts SET protocol = 'gemini' WHERE attempt_id = 'gemini-attempt';",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);
    let data = store.local_diagnostics().await.unwrap();
    assert_eq!(count(&data.calls.custom.protocols, "gemini"), 1);
    assert_eq!(count(&data.calls.custom.protocols, "unknown"), 0);
    assert_eq!(count(&data.attempts.protocols, "gemini"), 1);
    assert_eq!(count(&data.attempts.protocols, "unknown"), 0);
    assert_eq!(data.calls.official.total, 0);
}

#[tokio::test]
async fn capacity_is_counted_only_for_exact_call_and_attempt_error_kinds() {
    let (_directory, store) = database().await;
    let mut connection = store.pool().acquire().await.unwrap();
    let end = 1_000_000_000;
    for kind in [
        "capacity",
        "timeout",
        "capacity: PRIVATE_DETAIL",
        "queue_capacity",
        "none",
    ] {
        insert_call(&mut connection, kind, end - 1, "error").await;
        insert_attempt(&mut connection, kind, kind, 1, end - 1, "error").await;
    }
    sqlx::raw_sql(
        "UPDATE llm_calls SET error_kind = call_id;
         UPDATE llm_call_attempts SET error_kind = attempt_id;",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);
    let report = store.diagnostic_snapshot(end).await.unwrap();
    for aggregate in [&report.calls.custom, &report.attempts] {
        assert_eq!(aggregate.total, 5);
        assert_eq!(count(&aggregate.errors, "capacity"), 1);
        assert_eq!(count(&aggregate.errors, "timeout"), 1);
        assert_eq!(count(&aggregate.errors, "unknown"), 3);
        assert_eq!(count(&aggregate.errors, "none"), 0);
    }
    assert_eq!(count(&report.calls.official.errors, "capacity"), 0);
    assert_eq!(count(&report.trace_details.errors, "queue_capacity"), 0);
    assert!(!serde_json::to_string(&report).unwrap().contains("PRIVATE_"));
}

#[tokio::test]
async fn trace_detail_counts_preserve_outcomes_boundaries_and_unknown_categories() {
    let (_directory, store) = database().await;
    let end = 1_000_000_000;
    let start = end - WINDOW_MS;
    let mut connection = store.pool().acquire().await.unwrap();
    for (request_id, received_at_ms, status) in [
        ("historical", start, "completed"),
        ("recording", end - 1, "running"),
        ("complete", end - 1, "error"),
        ("queue-limited", end - 1, "completed"),
        ("PRIVATE_REQUEST", end - 1, "completed"),
        ("too-old", start - 1, "completed"),
        ("at-end", end, "completed"),
    ] {
        insert_official(&mut connection, request_id, received_at_ms, status).await;
    }
    sqlx::raw_sql(
        "UPDATE cursor_run_traces SET detail_status = 'recording' WHERE request_id = 'recording';
         UPDATE cursor_run_traces SET detail_status = 'complete' WHERE request_id = 'complete';
         UPDATE cursor_run_traces SET detail_status = 'incomplete', detail_error = 'queue_capacity',
            route = 'local_byok' WHERE request_id = 'queue-limited';
         PRAGMA ignore_check_constraints = ON;
         UPDATE cursor_run_traces SET detail_status = 'PRIVATE_STATUS', detail_error = 'PRIVATE_ERROR'
            WHERE request_id = 'PRIVATE_REQUEST';
         PRAGMA ignore_check_constraints = OFF;",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);
    let data = store.diagnostic_snapshot(end).await.unwrap();
    assert_eq!(data.calls.official.total, 4);
    assert_eq!(count(&data.calls.official.statuses, "completed"), 2);
    assert_eq!(count(&data.calls.official.statuses, "running"), 1);
    assert_eq!(count(&data.calls.official.statuses, "error"), 1);
    let details = data.trace_details;
    assert_eq!(details.total, 5);
    assert_eq!(count(&details.statuses, "unknown"), 2);
    for status in ["recording", "complete", "incomplete"] {
        assert_eq!(count(&details.statuses, status), 1);
    }
    assert_eq!(count(&details.errors, "none"), 3);
    assert_eq!(count(&details.errors, "queue_capacity"), 1);
    assert_eq!(count(&details.errors, "unknown"), 1);
    assert_eq!(
        details
            .statuses
            .iter()
            .map(|count| count.count)
            .sum::<i64>(),
        details.total
    );
    assert_eq!(
        details.errors.iter().map(|count| count.count).sum::<i64>(),
        details.total
    );
    assert!(!serde_json::to_string(&details)
        .unwrap()
        .contains("PRIVATE_"));
}

#[tokio::test]
async fn dropping_collection_interrupts_the_scan_and_releases_its_only_connection() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    expensive_scan(&store).await;
    let result = tokio::time::timeout(Duration::from_millis(100), store.local_diagnostics()).await;
    assert!(result.is_err());
    let reused = tokio::time::timeout(
        Duration::from_secs(1),
        sqlx::query_scalar::<_, i64>("SELECT 42").fetch_one(store.pool()),
    )
    .await;
    assert_eq!(reused.unwrap().unwrap(), 42);
    store.close().await;
}

#[tokio::test]
async fn collection_deadline_stops_sqlite_and_releases_the_connection() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    expensive_scan(&store).await;
    let started = Instant::now();
    let result = store.local_diagnostics().await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "store error: local diagnostic collection timed out"
    );
    assert!(started.elapsed() < Duration::from_secs(7));
    let reused = tokio::time::timeout(
        Duration::from_secs(1),
        sqlx::query_scalar::<_, i64>("SELECT 42").fetch_one(store.pool()),
    )
    .await;
    assert_eq!(reused.unwrap().unwrap(), 42);
    store.close().await;
}

#[tokio::test]
async fn success_removes_the_progress_handler_before_reusing_the_same_connection() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    sqlx::query("CREATE TEMP TABLE connection_marker(value INTEGER)")
        .execute(store.pool())
        .await
        .unwrap();
    store.local_diagnostics().await.unwrap();
    let value: i64 = sqlx::query_scalar(
        "WITH RECURSIVE numbers(value) AS (
            VALUES (1) UNION ALL SELECT value + 1 FROM numbers WHERE value < 10000
         ) SELECT SUM(value) FROM numbers WHERE NOT EXISTS (SELECT 1 FROM connection_marker)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(value, 50_005_000);
    store.close().await;
}

#[tokio::test]
async fn window_and_categories_keep_calls_official_requests_and_attempts_independent() {
    let (_directory, store) = database().await;
    let end = 1_000_000_000;
    let start = end - WINDOW_MS;
    let mut connection = store.pool().acquire().await.unwrap();
    for (call_id, created_at_ms, status) in [
        ("completed", start, "completed"),
        ("error", end - 1, "error"),
        ("cancelled", end - 2, "cancelled"),
        ("interrupted", end - 3, "interrupted"),
        ("running", end - 4, "running"),
        ("PRIVATE_CALL", end - 5, "PRIVATE_STATUS"),
        ("too-old", start - 1, "completed"),
        ("at-end", end, "completed"),
    ] {
        insert_call(&mut connection, call_id, created_at_ms, status).await;
    }
    sqlx::raw_sql(
        "UPDATE llm_calls SET request_type = 'openai-chat', send_state = 'response_received',
            http_status = 200 WHERE call_id = 'completed';
         UPDATE llm_calls SET request_type = 'anthropic', send_state = 'failed_before_send',
            error_kind = 'provider', http_status = 429 WHERE call_id = 'error';
         UPDATE llm_calls SET send_state = 'send_started' WHERE call_id = 'cancelled';
         UPDATE llm_calls SET request_type = 'openai-responses', error_kind = 'internal',
            http_status = 500 WHERE call_id = 'interrupted';
         UPDATE llm_calls SET request_type = 'PRIVATE_PROTOCOL', error_kind = 'PRIVATE_KIND'
            WHERE call_id = 'running';
         UPDATE llm_calls SET request_type = 'PRIVATE_PROTOCOL', http_status = 999
            WHERE call_id = 'PRIVATE_CALL';",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    for (request_id, created_at_ms, status) in [
        ("official-completed", start, "completed"),
        ("official-error", end - 1, "error"),
        ("official-at-end", end, "completed"),
        ("local-trace", end - 1, "completed"),
    ] {
        insert_official(&mut connection, request_id, created_at_ms, status).await;
    }
    sqlx::raw_sql(
        "UPDATE cursor_run_traces SET http_status = 200 WHERE request_id = 'official-completed';
         UPDATE cursor_run_traces SET route = 'local_byok' WHERE request_id = 'local-trace';",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    for (attempt_id, call_id, index, created_at_ms, status) in [
        ("attempt-1", "error", 1, start, "error"),
        ("attempt-2", "error", 2, end - 1, "completed"),
        ("attempt-old-parent", "too-old", 1, end - 1, "cancelled"),
        ("attempt-at-end", "completed", 1, end, "completed"),
        ("attempt-before-start", "cancelled", 1, start - 1, "error"),
    ] {
        insert_attempt(
            &mut connection,
            attempt_id,
            call_id,
            index,
            created_at_ms,
            status,
        )
        .await;
    }
    sqlx::raw_sql(
        "UPDATE llm_call_attempts SET error_kind = 'model_revoked',
            send_state = 'failed_before_send' WHERE attempt_id = 'attempt-1';
         UPDATE llm_call_attempts SET error_kind = NULL, protocol = 'openai-chat',
            send_state = 'response_received', http_status = 200 WHERE attempt_id = 'attempt-2';
         UPDATE llm_call_attempts SET error_kind = NULL, send_state = 'send_started'
            WHERE attempt_id = 'attempt-old-parent';",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);
    let data = store.diagnostic_snapshot(end).await.unwrap();
    assert_eq!((data.window_start_ms, data.window_end_ms), (start, end));
    let custom = data.calls.custom;
    assert_eq!(custom.total, 6);
    for status in STATUSES {
        assert_eq!(count(&custom.statuses, status), 1);
    }
    assert_eq!(count(&custom.send_states, "unknown"), 3);
    for send_state in &SEND_STATES[1..] {
        assert_eq!(count(&custom.send_states, send_state), 1);
    }
    assert_eq!(count(&custom.protocols, "unknown"), 2);
    for protocol in ["openai-chat", "openai-responses", "anthropic", "gemini"] {
        assert_eq!(count(&custom.protocols, protocol), 1);
    }
    for (category, expected) in [
        ("none", 3),
        ("provider", 1),
        ("internal", 1),
        ("unknown", 1),
    ] {
        assert_eq!(count(&custom.errors, category), expected);
    }
    for (category, expected) in [
        ("none", 2),
        ("2xx", 1),
        ("4xx", 1),
        ("5xx", 1),
        ("unknown", 1),
    ] {
        assert_eq!(count(&custom.http_statuses, category), expected);
    }
    let official = data.calls.official;
    assert_eq!(official.total, 2);
    assert_eq!(count(&official.statuses, "completed"), 1);
    assert_eq!(count(&official.statuses, "error"), 1);
    assert_eq!(count(&official.send_states, "response_received"), 1);
    assert_eq!(count(&official.send_states, "unknown"), 1);
    assert_eq!(count(&official.protocols, "cursor-run-sse"), 2);
    assert_eq!(count(&official.errors, "none"), 1);
    assert_eq!(count(&official.errors, "unknown"), 1);
    let attempts = data.attempts;
    assert_eq!(attempts.total, 3);
    assert_eq!(count(&attempts.statuses, "error"), 1);
    assert_eq!(count(&attempts.statuses, "completed"), 1);
    assert_eq!(count(&attempts.statuses, "cancelled"), 1);
    assert_eq!(count(&attempts.errors, "model_revoked"), 1);
    assert_eq!(count(&attempts.errors, "none"), 2);
    for aggregate in [custom, official, attempts] {
        for categories in [
            aggregate.statuses,
            aggregate.send_states,
            aggregate.protocols,
            aggregate.errors,
            aggregate.http_statuses,
        ] {
            assert_eq!(
                categories.iter().map(|count| count.count).sum::<i64>(),
                aggregate.total
            );
        }
    }
}

#[tokio::test]
async fn latency_preserves_zero_and_uses_nearest_rank_for_only_known_terminal_calls() {
    let (_directory, store) = database().await;
    let end = 1_000_000_000;
    let mut connection = store.pool().acquire().await.unwrap();
    for (call_id, status) in [
        ("zero", "completed"),
        ("positive", "error"),
        ("negative", "cancelled"),
        ("missing", "interrupted"),
        ("running", "running"),
        ("unknown", "PRIVATE_STATUS"),
    ] {
        insert_call(&mut connection, call_id, end - 1000, status).await;
    }
    sqlx::raw_sql(
        "UPDATE llm_calls SET queue_ms = 0, ttfb_ms = 0, ttfr_ms = 0,
            ttft_ms = 0, duration_ms = 0 WHERE call_id = 'zero';
         UPDATE llm_calls SET queue_ms = 20, ttfb_ms = 40, ttfr_ms = 60,
            ttft_ms = 80, duration_ms = 100 WHERE call_id = 'positive';
         UPDATE llm_calls SET queue_ms = -1, ttfb_ms = -2, ttfr_ms = -3,
            ttft_ms = -4, duration_ms = -5 WHERE call_id = 'negative';
         UPDATE llm_calls SET queue_ms = 999999, ttfb_ms = 999999, ttfr_ms = 999999,
            ttft_ms = 999999, duration_ms = 999999 WHERE call_id IN ('running', 'unknown');",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);
    let data = store.diagnostic_snapshot(end).await.unwrap();
    let performance = data.performance;
    assert_eq!(
        (performance.eligible_calls, performance.sampled_calls),
        (4, 4)
    );
    assert!(!performance.truncated);
    for (latency, maximum) in [
        (performance.queue, 20),
        (performance.headers, 40),
        (performance.first_response, 60),
        (performance.first_text, 80),
        (performance.duration, 100),
    ] {
        assert_eq!((latency.observed, latency.missing), (2, 2));
        assert_eq!(latency.p50_ms, Some(0));
        assert_eq!(latency.p95_ms, Some(maximum));
        assert_eq!(latency.max_ms, Some(maximum));
    }
}

#[tokio::test]
async fn latency_samples_are_bounded_to_the_latest_terminal_calls() {
    let (_directory, store) = database().await;
    let end = 1_000_000_000;
    sqlx::query(
        "WITH RECURSIVE numbers(value) AS (
            VALUES (1) UNION ALL SELECT value + 1 FROM numbers WHERE value < 5002
         ) INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
            request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed, duration_ms
         ) SELECT printf('%05d', value), 'PRIVATE_RUN', 'PRIVATE_CONVERSATION', 0, 'gemini', '',
                  'gemini', '', 'PRIVATE_MODEL', 'PRIVATE_NAME', 'completed', ?, 1, 0, 0,
                  CASE WHEN value <= 2 THEN 999999 ELSE 10 END FROM numbers",
    )
    .bind(end - 1000)
    .execute(store.pool())
    .await
    .unwrap();
    let data = store.diagnostic_snapshot(end).await.unwrap();
    assert_eq!(data.calls.custom.total, 5002);
    let performance = data.performance;
    assert_eq!(performance.eligible_calls, 5002);
    assert_eq!(performance.sampled_calls, 5000);
    assert!(performance.truncated);
    assert_eq!(performance.duration.observed, 5000);
    assert_eq!(performance.duration.max_ms, Some(10));
    assert_eq!(
        (performance.queue.observed, performance.queue.missing),
        (0, 5000)
    );
}

#[tokio::test]
async fn serialized_report_contains_only_allowlisted_aggregate_fields() {
    let (_directory, store) = database().await;
    let mut connection = store.pool().acquire().await.unwrap();
    let created_at_ms = now_ms() - 1000;
    insert_call(
        &mut connection,
        "PRIVATE_CALL_ID",
        created_at_ms,
        "PRIVATE_STATUS",
    )
    .await;
    insert_official(
        &mut connection,
        "PRIVATE_REQUEST_ID",
        created_at_ms,
        "error",
    )
    .await;
    insert_attempt(
        &mut connection,
        "PRIVATE_ATTEMPT_ID",
        "PRIVATE_CALL_ID",
        1,
        created_at_ms,
        "error",
    )
    .await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET request_type = 'PRIVATE_PROTOCOL', error_kind = 'PRIVATE_KIND';
         UPDATE llm_call_attempts SET protocol = 'PRIVATE_PROTOCOL';
         INSERT INTO llm_call_requests (call_id, headers_json, body_json, byte_count)
         VALUES ('PRIVATE_CALL_ID', '{\"Authorization\":\"PRIVATE_CREDENTIAL\"}',
                 '{\"messages\":\"PRIVATE_BODY\"}', 10);
         INSERT INTO llm_call_response_chunks (call_id, seq, received_offset_ms, data, byte_count)
         VALUES ('PRIVATE_CALL_ID', 0, 0, 'PRIVATE_RESPONSE_CHUNK', 10);",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);
    let data = store.local_diagnostics().await.unwrap();
    let value = serde_json::to_value(&data).unwrap();
    let serialized = serde_json::to_string(&data).unwrap();
    assert!(!serialized.contains("PRIVATE_"));
    assert_keys(
        &value,
        &[
            "window_start_ms",
            "window_end_ms",
            "collection_duration_ms",
            "database",
            "calls",
            "attempts",
            "trace_details",
            "performance",
        ],
    );
    assert_keys(
        &value["database"],
        &[
            "sqlite_version",
            "journal_mode",
            "foreign_keys",
            "busy_timeout_ms",
            "page_size",
            "page_count",
            "freelist_count",
            "applied_migrations",
            "latest_migration",
            "pool_size",
            "pool_idle",
        ],
    );
    assert_keys(&value["calls"], &["custom", "official"]);
    assert_keys(&value["trace_details"], &["total", "statuses", "errors"]);
    for category in ["statuses", "errors"] {
        for count in value["trace_details"][category].as_array().unwrap() {
            assert_keys(count, &["category", "count"]);
        }
    }
    for aggregate in [
        &value["calls"]["custom"],
        &value["calls"]["official"],
        &value["attempts"],
    ] {
        assert_keys(
            aggregate,
            &[
                "total",
                "statuses",
                "send_states",
                "protocols",
                "errors",
                "http_statuses",
            ],
        );
        for category in [
            "statuses",
            "send_states",
            "protocols",
            "errors",
            "http_statuses",
        ] {
            for count in aggregate[category].as_array().unwrap() {
                assert_keys(count, &["category", "count"]);
            }
        }
    }
    assert_keys(
        &value["performance"],
        &[
            "eligible_calls",
            "sampled_calls",
            "sample_limit",
            "truncated",
            "includes_provider_network",
            "cpu_measured",
            "rss_measured",
            "queue",
            "headers",
            "first_response",
            "first_text",
            "duration",
        ],
    );
    for name in [
        "queue",
        "headers",
        "first_response",
        "first_text",
        "duration",
    ] {
        assert_keys(
            &value["performance"][name],
            &["observed", "missing", "p50_ms", "p95_ms", "max_ms"],
        );
    }
}

#[tokio::test]
async fn collection_succeeds_on_a_read_only_database_without_changing_configuration() {
    let (directory, mut store) = database().await;
    let mut connection = store.pool().acquire().await.unwrap();
    insert_call(&mut connection, "read-only", now_ms() - 1000, "completed").await;
    drop(connection);
    single_connection(&mut store, &directory, true).await;
    let version_before: i64 = sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let schema_before: i64 = sqlx::query_scalar("PRAGMA schema_version")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let data = store.local_diagnostics().await.unwrap();
    assert_eq!(data.calls.custom.total, 1);
    assert_eq!(data.database.journal_mode, "wal");
    assert!(data.database.foreign_keys);
    let version_after: i64 = sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let schema_after: i64 = sqlx::query_scalar("PRAGMA schema_version")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        (version_before, schema_before),
        (version_after, schema_after)
    );
    assert!(sqlx::query("UPDATE llm_calls SET status = 'error'")
        .execute(store.pool())
        .await
        .is_err());
    store.close().await;
}

#[tokio::test]
async fn all_aggregates_share_one_snapshot_during_concurrent_writes() {
    let (_directory, store) = database().await;
    let end = 1_000_000_000;
    let writer = store.clone();
    let task = tokio::spawn(async move {
        for number in 0..50 {
            let mut transaction = writer.pool().begin().await.unwrap();
            let id = format!("transaction-{number}");
            insert_call(&mut transaction, &id, end - 1000, "completed").await;
            insert_official(&mut transaction, &id, end - 1000, "completed").await;
            insert_attempt(&mut transaction, &id, &id, 1, end - 1000, "completed").await;
            transaction.commit().await.unwrap();
        }
    });
    for _ in 0..15 {
        let data = store.diagnostic_snapshot(end).await.unwrap();
        assert_eq!(data.calls.custom.total, data.calls.official.total);
        assert_eq!(data.calls.custom.total, data.attempts.total);
        assert_eq!(data.performance.eligible_calls, data.calls.custom.total);
        assert_eq!(
            data.performance.sampled_calls as i64,
            data.calls.custom.total
        );
    }
    task.await.unwrap();
    let data = store.diagnostic_snapshot(end).await.unwrap();
    assert_eq!(data.calls.custom.total, 50);
    assert_eq!(data.calls.official.total, 50);
    assert_eq!(data.attempts.total, 50);
}

#[tokio::test]
async fn collection_failure_hides_sqlite_details_and_does_not_poison_the_pool() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    sqlx::query("ALTER TABLE llm_calls RENAME TO PRIVATE_SCHEMA_NAME")
        .execute(store.pool())
        .await
        .unwrap();
    let error = store.local_diagnostics().await.unwrap_err().to_string();
    assert_eq!(error, "store error: local diagnostic collection failed");
    assert!(!error.contains("PRIVATE_"));
    assert!(!error.contains(&directory.path().display().to_string()));
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        sqlx::query_scalar::<_, i64>("SELECT 42").fetch_one(store.pool()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, 42);
    store.close().await;
}
