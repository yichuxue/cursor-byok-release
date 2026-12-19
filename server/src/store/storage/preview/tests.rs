use super::*;

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use crate::{
    model::{NewLlmCall, ProviderType},
    store::{BlobEdge, BlobId, BufferedLlmChunk},
};

async fn database() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("preview.db").display()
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
                .filename(directory.path().join("preview.db"))
                .foreign_keys(true)
                .read_only(read_only),
        )
        .await
        .unwrap();
}

async fn expensive_scan(store: &Store) {
    sqlx::raw_sql(
        "ALTER TABLE llm_calls RENAME TO original_calls;
         CREATE VIEW llm_calls AS
         WITH RECURSIVE samples(number) AS (
            VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 100000000
         )
         SELECT CAST(number AS TEXT) AS call_id, 'running' AS status, 10 AS created_at_ms
         FROM samples;",
    )
    .execute(store.pool())
    .await
    .unwrap();
}

async fn fixture() -> (tempfile::TempDir, Store) {
    let (directory, store) = database().await;
    store.set_detailed_logging(true).await.unwrap();
    for (id, timestamp, status, body) in [
        ("old", 10, "running", "\"é\""),
        ("boundary", 20, "completed", "\"edge\""),
        ("new", 30, "running", "\"tail\""),
    ] {
        store
            .start_llm_call(&NewLlmCall {
                call_id: id.into(),
                run_id: id.into(),
                conversation_id: "preserved-conversation".into(),
                provider_call_index: 0,
                selection_reason: None,
                model_hash: "synthetic-model".into(),
                provider_type: ProviderType::OpenAiChat,
                provider_url: "https://preview.invalid".into(),
                request_type: ProviderType::OpenAiChat,
                request_url: "https://preview.invalid/chat/completions".into(),
                model_id: "synthetic-model".into(),
                display_name: "Synthetic model".into(),
                reasoning_effort: None,
                fast: false,
                context_window_tokens: None,
                message_count: 1,
                tool_count: 0,
                detailed: true,
            })
            .await
            .unwrap();
        store
            .record_llm_request(
                id,
                &serde_json::json!({"synthetic_private_header": "must-stay-private"}),
                body,
            )
            .await
            .unwrap();
        let data = match id {
            "old" => b"old".as_slice(),
            "boundary" => b"edge".as_slice(),
            _ => b"tail".as_slice(),
        };
        store
            .record_llm_chunks(id, &[BufferedLlmChunk::new(0, 0, data)])
            .await
            .unwrap();
        sqlx::query("UPDATE llm_calls SET created_at_ms = ?, status = ? WHERE call_id = ?")
            .bind(timestamp)
            .bind(status)
            .bind(id)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO llm_call_attempts(
                attempt_id, call_id, attempt_index, status, send_state, protocol, model_id, created_at_ms
             ) VALUES (?, ?, 1, ?, 'unknown', 'openai-chat', 'synthetic-model', 99)",
        )
        .bind(format!("{id}-attempt"))
        .bind(id)
        .bind(status)
        .execute(store.pool())
        .await
        .unwrap();
        assert!(store
            .start_cursor_trace_if_detailed(id, Some("preserved-conversation"), "local_byok", None)
            .await
            .unwrap());
        sqlx::query(
            "UPDATE cursor_run_traces SET received_at_ms = ?, status = ? WHERE request_id = ?",
        )
        .bind(timestamp)
        .bind(status)
        .bind(id)
        .execute(store.pool())
        .await
        .unwrap();
    }
    store
        .record_llm_chunks("old", &[BufferedLlmChunk::new(1, 0, b"++")])
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO llm_call_attempts(
            attempt_id, call_id, attempt_index, status, send_state, protocol, model_id, created_at_ms
         ) VALUES ('old-finished', 'old', 2, 'completed', 'failed_before_send', 'openai-chat', 'synthetic-model', 99)",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for (trace, data) in [
        ("old", b"only".as_slice()),
        ("old", b"only".as_slice()),
        ("old", b"shared".as_slice()),
        ("old", b"edge".as_slice()),
        ("boundary", b"boundary".as_slice()),
        ("new", b"shared".as_slice()),
    ] {
        assert!(store
            .append_cursor_trace_artifact(
                trace,
                "synthetic-artifact",
                "byok_server",
                data,
                &serde_json::json!({"private_metadata": "must-stay-private"}),
            )
            .await
            .unwrap());
    }
    store
        .finish_cursor_trace_recording("boundary", None, None)
        .await
        .unwrap();
    store
        .put_blob(
            b"parent",
            &[BlobEdge {
                child: BlobId::digest(b"edge"),
                field_name: "child".into(),
            }],
        )
        .await
        .unwrap();
    store.put_blob(b"preserved-blob", &[]).await.unwrap();
    (directory, store)
}

async fn finish_recording(store: &Store, id: &str) {
    store
        .finish_llm_call(id, "completed", Some("stop"), 5, None, None)
        .await
        .unwrap();
    assert!(store
        .finish_cursor_trace_recording(id, None, None)
        .await
        .unwrap());
}

async fn stored_blob(store: &Store, data: &[u8]) -> Option<Vec<u8>> {
    sqlx::query_scalar("SELECT data FROM blobs WHERE blob_id = ?")
        .bind(BlobId::digest(data).as_bytes().as_slice())
        .fetch_optional(store.pool())
        .await
        .unwrap()
}

async fn summaries(store: &Store, id: &str) -> serde_json::Value {
    serde_json::json!([
        store.llm_call(id).await.unwrap(),
        store.llm_call_attempts(id).await.unwrap(),
        store.cursor_trace(id).await.unwrap(),
    ])
}

async fn records(store: &Store, id: &str) -> serde_json::Value {
    let artifacts = store
        .cursor_trace_artifacts(id)
        .await
        .unwrap()
        .into_iter()
        .map(|artifact| (artifact.seq, artifact.data, artifact.metadata))
        .collect::<Vec<_>>();
    serde_json::json!([
        summaries(store, id).await,
        store.llm_call_request(id).await.unwrap(),
        store.llm_call_chunks(id).await.unwrap(),
        artifacts,
    ])
}

#[tokio::test]
async fn timed_cleanup_obeys_the_exclusive_cutoff_and_preserves_shared_data() {
    for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
        let (_directory, store) = fixture().await;
        finish_recording(&store, "old").await;
        let preserved_id = BlobId::digest(b"preserved-blob");
        let pricing = store
            .set_pricing_settings(crate::store::TokenPricingSettings {
                input_per_million: 13.0,
                ..Default::default()
            })
            .await
            .unwrap();
        let old = summaries(&store, "old").await;
        let boundary = records(&store, "boundary").await;
        let new = records(&store, "new").await;
        let (preview, cleanup) = store
            .prepare_statistics_cleanup(scope, Some(20))
            .await
            .unwrap();
        let all = scope == StatisticsStorageScope::All;
        assert_eq!((preview.matched_calls, preview.matched_traces), (1, 1));
        assert_eq!(preview.logical_content_bytes, 13);
        assert_eq!(preview.retained_shared_blobs, 2);
        assert!(store
            .apply_statistics_cleanup(cleanup.unwrap())
            .await
            .unwrap());
        if all {
            assert_eq!(
                summaries(&store, "old").await,
                serde_json::json!([null, [], null])
            );
        } else {
            assert_eq!(summaries(&store, "old").await, old);
        }
        assert!(store.llm_call_request("old").await.unwrap().is_none());
        assert!(store.llm_call_chunks("old").await.unwrap().is_empty());
        assert!(store
            .cursor_trace_artifacts("old")
            .await
            .unwrap()
            .is_empty());
        assert!(records(&store, "boundary").await == boundary);
        assert!(records(&store, "new").await == new);
        assert!(stored_blob(&store, b"only").await.is_none());
        for data in [
            b"shared".as_slice(),
            b"edge",
            b"parent",
            b"boundary",
            b"preserved-blob",
        ] {
            assert_eq!(stored_blob(&store, data).await.unwrap(), data);
        }
        assert_eq!(
            store
                .blob_closure(&[BlobId::digest(b"parent")])
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(store.pricing_settings().await.unwrap(), pricing);
        assert!(store.detailed_logging().await.unwrap());
        assert_eq!(
            store.get_blob(&preserved_id).await.unwrap().unwrap(),
            b"preserved-blob"
        );
        let (remaining, cleanup) = store
            .prepare_statistics_cleanup(scope, Some(20))
            .await
            .unwrap();
        assert_eq!(remaining.affected, StatisticsStorageRows::default());
        assert!(cleanup.is_none());
        store.close().await;
    }
}

#[tokio::test]
async fn timed_cleanup_preserves_a_trace_blob_reused_as_ordinary_content_without_edges() {
    let (_directory, store) = fixture().await;
    finish_recording(&store, "old").await;
    let scope = StatisticsStorageScope::All;
    let (original, pending) = store
        .prepare_statistics_cleanup(scope, Some(20))
        .await
        .unwrap();
    assert_eq!(original.affected.blobs, 1);
    store.put_blob(b"only", &[]).await.unwrap();
    assert!(!store
        .apply_statistics_cleanup(pending.unwrap())
        .await
        .unwrap());
    let (updated, cleanup) = store
        .prepare_statistics_cleanup(scope, Some(20))
        .await
        .unwrap();
    assert_eq!(updated.affected.blobs, 0);
    assert_eq!(updated.affected.artifacts, 4);
    assert_eq!(updated.logical_content_bytes, 9);
    assert!(store
        .apply_statistics_cleanup(cleanup.unwrap())
        .await
        .unwrap());
    assert_eq!(stored_blob(&store, b"only").await.unwrap(), b"only");
    assert!(!store.cursor_trace_exists("old").await.unwrap());
    store.close().await;
}

#[tokio::test]
async fn timed_cleanup_requires_a_nonempty_past_range_and_an_unexpired_confirmation() {
    let (_directory, store) = fixture().await;
    finish_recording(&store, "old").await;
    finish_recording(&store, "new").await;
    let before = records(&store, "old").await;
    for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
        for cutoff in [None, Some(i64::MAX), Some(10)] {
            let (_, cleanup) = store
                .prepare_statistics_cleanup(scope, cutoff)
                .await
                .unwrap();
            assert!(cleanup.is_none());
        }
        let (_, cleanup) = store
            .prepare_statistics_cleanup(scope, Some(20))
            .await
            .unwrap();
        let mut expired = cleanup.unwrap();
        expired.expires_at = tokio::time::Instant::now();
        assert!(!store.apply_statistics_cleanup(expired).await.unwrap());
        assert!(records(&store, "old").await == before);
    }
    store.close().await;
}

#[tokio::test]
async fn cleanup_deadline_includes_writer_wait_and_interrupts_slow_deletes() {
    let (directory, mut store) = fixture().await;
    finish_recording(&store, "old").await;
    single_connection(&mut store, &directory, false).await;
    let original = records(&store, "old").await;
    let scope = StatisticsStorageScope::All;
    let (_, pending) = store
        .prepare_statistics_cleanup(scope, Some(20))
        .await
        .unwrap();
    let writer = store.writes.lock().await;
    let error = store
        .apply_statistics_cleanup_with_timeout(pending.unwrap(), Duration::from_millis(25))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("timed out"));
    drop(writer);
    assert!(records(&store, "old").await == original);
    sqlx::query(
        "CREATE TRIGGER delay_statistics_cleanup AFTER DELETE ON cursor_run_traces BEGIN
           SELECT SUM(number) FROM (
               WITH RECURSIVE samples(number) AS (
                   VALUES(1) UNION ALL SELECT number + 1 FROM samples WHERE number < 100000000
               ) SELECT number FROM samples
           );
         END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let (_, pending) = store
        .prepare_statistics_cleanup(scope, Some(20))
        .await
        .unwrap();
    let error = tokio::time::timeout(
        Duration::from_secs(3),
        store.apply_statistics_cleanup_with_timeout(pending.unwrap(), Duration::from_millis(250)),
    )
    .await
    .expect("SQLite did not stop the delete")
    .unwrap_err();
    assert!(error.to_string().contains("interrupt") || error.to_string().contains("timed out"));
    assert!(records(&store, "old").await == original);
    assert_eq!(stored_blob(&store, b"only").await.unwrap(), b"only");
    sqlx::query("DROP TRIGGER delay_statistics_cleanup")
        .execute(store.pool())
        .await
        .unwrap();
    let (_, pending) = store
        .prepare_statistics_cleanup(scope, Some(20))
        .await
        .unwrap();
    assert!(store
        .apply_statistics_cleanup(pending.unwrap())
        .await
        .unwrap());
    store.close().await;
}

#[tokio::test]
async fn timed_cleanup_rechecks_each_kind_of_active_work_at_apply() {
    for change in [
        "UPDATE llm_calls SET status = 'running' WHERE call_id = 'old'",
        "UPDATE llm_call_attempts SET status = 'running' WHERE attempt_id = 'old-attempt'",
        "UPDATE cursor_run_traces SET status = 'running' WHERE request_id = 'old'",
        "UPDATE cursor_run_traces SET detail_status = 'recording' WHERE request_id = 'old'",
    ] {
        let (_directory, store) = fixture().await;
        finish_recording(&store, "old").await;
        let mut prepared = Vec::new();
        for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
            let (_, cleanup) = store
                .prepare_statistics_cleanup(scope, Some(20))
                .await
                .unwrap();
            prepared.push((scope, cleanup.unwrap()));
        }
        sqlx::query(change).execute(store.pool()).await.unwrap();
        let before = records(&store, "old").await;
        for (scope, pending) in prepared {
            let (_, cleanup) = store
                .prepare_statistics_cleanup(scope, Some(20))
                .await
                .unwrap();
            assert!(cleanup.is_none(), "{change}");
            assert!(
                !store.apply_statistics_cleanup(pending).await.unwrap(),
                "{change}"
            );
            assert!(records(&store, "old").await == before);
        }
        store.close().await;
    }
}

#[tokio::test]
async fn timed_cleanup_rejects_a_changed_set_even_when_counts_and_bytes_are_identical() {
    for (change, same_counts) in [
        (
            "UPDATE llm_calls SET call_id = 'other' WHERE call_id = 'old';
             UPDATE llm_call_attempts SET call_id = 'other' WHERE call_id = 'old';
             UPDATE llm_call_requests SET call_id = 'other' WHERE call_id = 'old';
             UPDATE llm_call_response_chunks SET call_id = 'other' WHERE call_id = 'old';",
            true,
        ),
        (
            "UPDATE cursor_run_traces SET request_id = 'other' WHERE request_id = 'old';
             UPDATE cursor_run_trace_artifacts SET request_id = 'other' WHERE request_id = 'old';",
            true,
        ),
        (
            "UPDATE llm_calls SET created_at_ms = 19 WHERE call_id = 'boundary'",
            false,
        ),
    ] {
        let (_directory, store) = fixture().await;
        finish_recording(&store, "old").await;
        let mut prepared = Vec::new();
        for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
            let (preview, cleanup) = store
                .prepare_statistics_cleanup(scope, Some(20))
                .await
                .unwrap();
            prepared.push((preview, cleanup.unwrap()));
        }
        let mut transaction = store.pool().begin().await.unwrap();
        sqlx::query("PRAGMA defer_foreign_keys = ON")
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::raw_sql(change)
            .execute(&mut *transaction)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        let old = records(&store, "old").await;
        let other = records(&store, "other").await;
        let boundary = records(&store, "boundary").await;
        for (original, pending) in prepared {
            let (current, _) = store
                .prepare_statistics_cleanup(original.scope, original.before_ms)
                .await
                .unwrap();
            assert_eq!(current == original, same_counts);
            assert!(!store.apply_statistics_cleanup(pending).await.unwrap());
            assert!(records(&store, "old").await == old);
            assert!(records(&store, "other").await == other);
            assert!(records(&store, "boundary").await == boundary);
        }
        store.close().await;
    }
}

#[tokio::test]
async fn timed_cleanup_rolls_back_on_blob_deletion_failure_then_accepts_a_fresh_preview() {
    for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
        let (directory, mut store) = fixture().await;
        finish_recording(&store, "old").await;
        single_connection(&mut store, &directory, false).await;
        sqlx::query(
            "CREATE TRIGGER fail_cleanup AFTER DELETE ON blobs
             WHEN OLD.trace_only = 1 BEGIN SELECT RAISE(ABORT, 'injected blob cleanup failure'); END",
        )
        .execute(store.pool())
        .await
        .unwrap();
        let old = records(&store, "old").await;
        let boundary = records(&store, "boundary").await;
        let (original, cleanup) = store
            .prepare_statistics_cleanup(scope, Some(20))
            .await
            .unwrap();
        assert!(store
            .apply_statistics_cleanup(cleanup.unwrap())
            .await
            .is_err());
        assert!(records(&store, "old").await == old);
        assert!(records(&store, "boundary").await == boundary);
        assert_eq!(stored_blob(&store, b"only").await.unwrap(), b"only");
        sqlx::query("DROP TRIGGER fail_cleanup")
            .execute(store.pool())
            .await
            .unwrap();
        let (current, cleanup) = store
            .prepare_statistics_cleanup(scope, Some(20))
            .await
            .unwrap();
        assert_eq!(current, original);
        assert!(store
            .apply_statistics_cleanup(cleanup.unwrap())
            .await
            .unwrap());
        assert!(stored_blob(&store, b"only").await.is_none());
        assert!(records(&store, "boundary").await == boundary);
        assert!(sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(store.pool())
            .await
            .unwrap()
            .is_none());
        store.close().await;
    }
}

#[tokio::test]
async fn empty_preview_is_read_only_for_both_scopes() {
    let (_directory, store) = database().await;
    for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
        let preview = store.statistics_storage_preview(scope, None).await.unwrap();
        assert_eq!(preview.scope, scope);
        assert_eq!(preview.before_ms, None);
        assert!(preview.preview_only);
        assert_eq!(preview.matched_calls, 0);
        assert_eq!(preview.matched_traces, 0);
        assert_eq!(preview.active_calls, 0);
        assert_eq!(preview.active_attempts, 0);
        assert_eq!(preview.active_traces, 0);
        assert_eq!(preview.affected, StatisticsStorageRows::default());
        assert_eq!(preview.logical_content_bytes, 0);
        assert_eq!(preview.retained_shared_blobs, 0);
    }
    store.close().await;
}

#[tokio::test]
async fn cutoff_uses_parent_start_times_and_reports_live_records_without_deleting_them() {
    let (_directory, store) = fixture().await;
    for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
        let preview = store
            .statistics_storage_preview(scope, Some(20))
            .await
            .unwrap();
        let all = scope == StatisticsStorageScope::All;
        assert_eq!(preview.scope, scope);
        assert_eq!(preview.before_ms, Some(20));
        assert!(preview.preview_only);
        assert_eq!(preview.matched_calls, 1);
        assert_eq!(preview.matched_traces, 1);
        assert_eq!(preview.active_calls, 1);
        assert_eq!(preview.active_attempts, 1);
        assert_eq!(preview.active_traces, 1);
        assert_eq!(
            preview.affected,
            StatisticsStorageRows {
                calls: if all { 1 } else { 0 },
                attempts: if all { 2 } else { 0 },
                requests: 1,
                response_chunks: 2,
                traces: if all { 1 } else { 0 },
                artifacts: 4,
                blobs: 1,
            }
        );
        assert_eq!(preview.logical_content_bytes, 13);
        assert_eq!(preview.retained_shared_blobs, 2);
    }
    assert_eq!(store.statistics_storage().await.unwrap().call_count, 3);
    assert_eq!(store.statistics_storage().await.unwrap().trace_count, 3);
    store.close().await;
}

#[tokio::test]
async fn none_matches_full_cleanup_and_counts_shared_content_once() {
    for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
        let (_directory, store) = fixture().await;
        let preview = store.statistics_storage_preview(scope, None).await.unwrap();
        let all = scope == StatisticsStorageScope::All;
        assert!(preview.preview_only);
        assert_eq!(preview.matched_calls, 3);
        assert_eq!(preview.matched_traces, 3);
        assert_eq!(preview.active_calls, 2);
        assert_eq!(preview.active_attempts, 2);
        assert_eq!(preview.active_traces, 2);
        assert_eq!(
            preview.affected,
            StatisticsStorageRows {
                calls: if all { 3 } else { 0 },
                attempts: if all { 4 } else { 0 },
                requests: 3,
                response_chunks: 4,
                traces: if all { 3 } else { 0 },
                artifacts: 6,
                blobs: 3,
            }
        );
        assert_eq!(preview.logical_content_bytes, 47);
        assert_eq!(preview.retained_shared_blobs, 1);
        if all {
            store.clear_all_statistics_storage().await.unwrap();
        } else {
            store.clear_statistics_storage().await.unwrap();
        }
        for (table, before, affected) in [
            ("llm_calls", 3, preview.affected.calls),
            ("llm_call_attempts", 4, preview.affected.attempts),
            ("llm_call_requests", 3, preview.affected.requests),
            (
                "llm_call_response_chunks",
                4,
                preview.affected.response_chunks,
            ),
            ("cursor_run_traces", 3, preview.affected.traces),
            ("cursor_run_trace_artifacts", 6, preview.affected.artifacts),
            ("blobs", 6, preview.affected.blobs),
        ] {
            let remaining: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(store.pool())
                .await
                .unwrap();
            assert_eq!(remaining, before - affected, "{table}");
        }
        assert_eq!(stored_blob(&store, b"edge").await.unwrap(), b"edge");
        assert_eq!(
            stored_blob(&store, b"preserved-blob").await.unwrap(),
            b"preserved-blob"
        );
        store.close().await;
    }
}

#[tokio::test]
async fn cutoff_is_exclusive_and_none_has_no_implicit_time_limit() {
    let (_directory, store) = fixture().await;
    for (cutoff, matches) in [
        (i64::MIN, 0),
        (0, 0),
        (10, 0),
        (11, 1),
        (20, 1),
        (21, 2),
        (30, 2),
        (31, 3),
    ] {
        let preview = store
            .statistics_storage_preview(StatisticsStorageScope::All, Some(cutoff))
            .await
            .unwrap();
        assert_eq!(
            (preview.matched_calls, preview.matched_traces),
            (matches, matches),
            "{cutoff}"
        );
    }
    sqlx::query("UPDATE llm_calls SET created_at_ms = ? WHERE call_id = 'new'")
        .bind(i64::MAX)
        .execute(store.pool())
        .await
        .unwrap();
    let bounded = store
        .statistics_storage_preview(StatisticsStorageScope::All, Some(i64::MAX))
        .await
        .unwrap();
    let unbounded = store
        .statistics_storage_preview(StatisticsStorageScope::All, None)
        .await
        .unwrap();
    assert_eq!(bounded.matched_calls, 2);
    assert_eq!(unbounded.matched_calls, 3);
    store.close().await;
}

#[tokio::test]
async fn preview_succeeds_on_read_only_database_and_preserves_records_and_configuration() {
    let (directory, mut store) = fixture().await;
    let call_before = serde_json::to_value(store.llm_call("old").await.unwrap()).unwrap();
    let attempts_before =
        serde_json::to_value(store.llm_call_attempts("old").await.unwrap()).unwrap();
    let trace_before = serde_json::to_value(store.cursor_trace("old").await.unwrap()).unwrap();
    let preserved_id = BlobId::digest(b"preserved-blob");
    let preserved_before = store.get_blob(&preserved_id).await.unwrap().unwrap();
    single_connection(&mut store, &directory, true).await;
    let version_before: i64 = sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(store.pool())
        .await
        .unwrap();
    let schema_before: i64 = sqlx::query_scalar("PRAGMA schema_version")
        .fetch_one(store.pool())
        .await
        .unwrap();
    for scope in [StatisticsStorageScope::Details, StatisticsStorageScope::All] {
        for cutoff in [None, Some(20)] {
            store
                .statistics_storage_preview(scope, cutoff)
                .await
                .unwrap();
        }
    }
    assert_eq!(
        serde_json::to_value(store.llm_call("old").await.unwrap()).unwrap(),
        call_before
    );
    assert_eq!(
        serde_json::to_value(store.llm_call_attempts("old").await.unwrap()).unwrap(),
        attempts_before
    );
    assert_eq!(
        serde_json::to_value(store.cursor_trace("old").await.unwrap()).unwrap(),
        trace_before
    );
    assert_eq!(
        store.get_blob(&preserved_id).await.unwrap().unwrap(),
        preserved_before
    );
    assert_eq!(store.llm_call_chunks("old").await.unwrap().len(), 2);
    assert!(store.llm_call_request("old").await.unwrap().is_some());
    assert_eq!(store.cursor_trace_artifacts("old").await.unwrap().len(), 4);
    assert_eq!(stored_blob(&store, b"only").await.unwrap(), b"only");
    assert_eq!(stored_blob(&store, b"shared").await.unwrap(), b"shared");
    assert_eq!(
        store
            .blob_closure(&[BlobId::digest(b"parent")])
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(store.get_blob(&preserved_id).await.unwrap().is_some());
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
    assert!(sqlx::query("DELETE FROM llm_calls")
        .execute(store.pool())
        .await
        .is_err());
    store.close().await;
}

#[tokio::test]
async fn serialization_has_only_fixed_metadata_and_content_lengths_use_utf8_bytes() {
    let (_directory, store) = fixture().await;
    sqlx::raw_sql(
        "UPDATE llm_call_requests SET byte_count = 999999;
         UPDATE llm_call_response_chunks SET byte_count = 999999;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let preview = store
        .statistics_storage_preview(StatisticsStorageScope::Details, Some(20))
        .await
        .unwrap();
    assert_eq!(preview.logical_content_bytes, 13);
    let value = serde_json::to_value(preview).unwrap();
    let keys = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        keys,
        [
            "scope",
            "before_ms",
            "preview_only",
            "matched_calls",
            "matched_traces",
            "active_calls",
            "active_attempts",
            "active_traces",
            "affected",
            "logical_content_bytes",
            "retained_shared_blobs",
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(value["scope"], "details");
    assert_eq!(value["preview_only"], true);
    let affected_keys = value["affected"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        affected_keys,
        [
            "calls",
            "attempts",
            "requests",
            "response_chunks",
            "traces",
            "artifacts",
            "blobs"
        ]
        .into_iter()
        .collect()
    );
    let json = serde_json::to_string(&value).unwrap();
    for private in [
        "must-stay-private",
        "preview.invalid",
        "synthetic-model",
        "preserved-conversation",
    ] {
        assert!(!json.contains(private));
    }
    store.close().await;
}

#[tokio::test]
async fn database_errors_are_redacted_and_do_not_poison_the_connection_pool() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    sqlx::query("ALTER TABLE llm_calls RENAME TO PRIVATE_SCHEMA_NAME")
        .execute(store.pool())
        .await
        .unwrap();
    let error = store
        .statistics_storage_preview(StatisticsStorageScope::All, None)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(error, "store error: statistics storage preview failed");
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

#[tokio::test]
async fn dropping_preview_interrupts_scan_and_releases_its_only_connection() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    expensive_scan(&store).await;
    let result = tokio::time::timeout(
        Duration::from_millis(100),
        store.statistics_storage_preview(StatisticsStorageScope::All, None),
    )
    .await;
    assert!(result.is_err());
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

#[tokio::test]
async fn five_second_deadline_interrupts_scan_and_releases_its_only_connection() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    expensive_scan(&store).await;
    let started = Instant::now();
    let error = store
        .statistics_storage_preview(StatisticsStorageScope::All, None)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(error, "store error: statistics storage preview timed out");
    assert!(started.elapsed() < Duration::from_secs(7));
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

#[tokio::test]
async fn five_second_deadline_includes_waiting_for_pool_and_preserves_connection() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    let mut held_connection = store.pool().acquire().await.unwrap();
    sqlx::query("CREATE TEMP TABLE preview_connection_marker(value INTEGER)")
        .execute(&mut *held_connection)
        .await
        .unwrap();
    let started = Instant::now();
    let error = store
        .statistics_storage_preview(StatisticsStorageScope::All, None)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(error, "store error: statistics storage preview timed out");
    assert!(started.elapsed() < Duration::from_secs(7));
    drop(held_connection);
    let count = tokio::time::timeout(
        Duration::from_secs(1),
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM preview_connection_marker")
            .fetch_one(store.pool()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(count, 0);
    let preview = store
        .statistics_storage_preview(StatisticsStorageScope::All, None)
        .await
        .unwrap();
    assert_eq!(preview.matched_calls, 0);
    store.close().await;
}

#[tokio::test]
async fn success_removes_progress_handler_before_reusing_the_same_connection() {
    let (directory, mut store) = database().await;
    single_connection(&mut store, &directory, false).await;
    sqlx::query("CREATE TEMP TABLE connection_marker(value INTEGER)")
        .execute(store.pool())
        .await
        .unwrap();
    store
        .statistics_storage_preview_inner(
            StatisticsStorageScope::All,
            None,
            false,
            Instant::now() + Duration::from_millis(100),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(125)).await;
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
async fn blob_edges_protect_both_ends_when_all_referencing_artifacts_match() {
    let (_directory, store) = database().await;
    store.set_detailed_logging(true).await.unwrap();
    store
        .start_cursor_trace_if_detailed("trace", None, "local_byok", None)
        .await
        .unwrap();
    let child = store.put_blob(b"child", &[]).await.unwrap();
    let parent = store
        .put_blob(
            b"parent",
            &[BlobEdge {
                child: child.clone(),
                field_name: "child".into(),
            }],
        )
        .await
        .unwrap();
    for blob in [&child, &parent] {
        assert!(store
            .link_cursor_trace_artifact(
                "trace",
                "shared",
                "byok_server",
                blob,
                &serde_json::json!({})
            )
            .await
            .unwrap());
    }
    let preview = store
        .statistics_storage_preview(StatisticsStorageScope::All, None)
        .await
        .unwrap();
    assert_eq!(preview.affected.traces, 1);
    assert_eq!(preview.affected.artifacts, 2);
    assert_eq!(preview.affected.blobs, 0);
    assert_eq!(preview.retained_shared_blobs, 2);
    assert_eq!(preview.logical_content_bytes, 0);
    assert_eq!(store.blob_closure(&[parent]).await.unwrap().len(), 2);
    store.close().await;
}

#[tokio::test]
async fn all_counts_share_one_snapshot_during_concurrent_commits() {
    let (_directory, store) = database().await;
    let writer = store.clone();
    let task = tokio::spawn(async move {
        for number in 0..30u8 {
            let id = format!("concurrent-{number}");
            let data = [number];
            let blob = BlobId::digest(&data);
            let mut transaction = writer.pool().begin().await.unwrap();
            sqlx::query(
                "INSERT INTO llm_calls(
                    call_id, run_id, conversation_id, provider_call_index, provider_type,
                    provider_url, request_type, request_url, model_id, display_name,
                    status, created_at_ms, message_count, tool_count, detailed
                 ) VALUES (?, 'synthetic-run', 'synthetic-conversation', 0, 'openai-chat',
                    'https://preview.invalid', 'openai-chat', 'https://preview.invalid',
                    'synthetic-model', 'Synthetic model', 'running', 10, 1, 0, 1)",
            )
            .bind(&id)
            .execute(&mut *transaction)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO llm_call_attempts(
                    attempt_id, call_id, attempt_index, status, send_state, protocol, model_id, created_at_ms
                 ) VALUES (?, ?, 1, 'running', 'unknown', 'openai-chat', 'synthetic-model', 99)",
            )
            .bind(&id).bind(&id).execute(&mut *transaction).await.unwrap();
            sqlx::query(
                "INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
                 VALUES (?, '{}', '{}', 2)",
            )
            .bind(&id)
            .execute(&mut *transaction)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
                 VALUES (?, 0, 0, X'72', 1)",
            )
            .bind(&id).execute(&mut *transaction).await.unwrap();
            sqlx::query(
                "INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
                 VALUES (?, 'local_byok', 'running', 10)",
            )
            .bind(&id)
            .execute(&mut *transaction)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO blobs(blob_id, data, created_at_ms, trace_only) VALUES (?, ?, 99, 1)",
            )
            .bind(blob.as_bytes().as_slice())
            .bind(data.as_slice())
            .execute(&mut *transaction)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO cursor_run_trace_artifacts(
                    request_id, seq, artifact_type, source, blob_id, metadata_json, created_at_ms
                 ) VALUES (?, 0, 'synthetic', 'byok_server', ?, '{}', 99)",
            )
            .bind(&id)
            .bind(blob.as_bytes().as_slice())
            .execute(&mut *transaction)
            .await
            .unwrap();
            transaction.commit().await.unwrap();
        }
    });
    for _ in 0..15 {
        let preview = store
            .statistics_storage_preview(StatisticsStorageScope::All, Some(20))
            .await
            .unwrap();
        let count = preview.matched_calls;
        assert_eq!(preview.matched_traces, count);
        assert_eq!(preview.active_calls, count);
        assert_eq!(preview.active_attempts, count);
        assert_eq!(preview.active_traces, count);
        assert_eq!(
            preview.affected,
            StatisticsStorageRows {
                calls: count,
                attempts: count,
                requests: count,
                response_chunks: count,
                traces: count,
                artifacts: count,
                blobs: count,
            }
        );
        assert_eq!(preview.logical_content_bytes, 4 * count);
        assert_eq!(preview.retained_shared_blobs, 0);
    }
    task.await.unwrap();
    let preview = store
        .statistics_storage_preview(StatisticsStorageScope::All, Some(20))
        .await
        .unwrap();
    assert_eq!(preview.matched_calls, 30);
    assert_eq!(preview.affected.blobs, 30);
    store.close().await;
}
