use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};

use super::{backups, insert_history, old_database, sidecar_path, table_snapshot};
use crate::store::Store;

async fn insert_calls(pool: &SqlitePool) {
    insert_history(pool).await;
    sqlx::raw_sql(
        r#"INSERT INTO model_configs(model_hash, display_name, model_type, base_url, tooltip_data,
               model_id, openai_endpoint, context_window_tokens, created_at_ms, updated_at_ms)
           VALUES('testhash', 'First', 'openai', 'https://example.invalid/v1', 'old',
               'test-model', '/v1/responses', 131072, 1, 9);
           UPDATE llm_calls SET send_state = 'response_received' WHERE call_id = 'before';
           UPDATE llm_call_requests SET body_json = '{"context_window_tokens":8192}' WHERE call_id = 'before';
           INSERT INTO llm_call_attempts(attempt_id, call_id, attempt_index, status, send_state,
               protocol, model_id, created_at_ms, max_output_tokens)
           VALUES('attempt', 'before', 1, 'completed', 'response_received', 'openai-responses',
               'test-model', 3, 512);
           WITH samples(id, status, state) AS (VALUES
               ('unknown', 'interrupted', 'unknown'),
               ('failed', 'error', 'failed_before_send'),
               ('sent', 'cancelled', 'send_started')
           ) INSERT INTO llm_calls(call_id, run_id, conversation_id, provider_call_index,
               provider_type, provider_url, request_type, request_url, model_id, display_name,
               status, send_state, created_at_ms, message_count, tool_count, detailed)
           SELECT id, id, id, 0, 'openai-chat', '', 'openai-chat', '', 'test-model', 'First',
               status, state, 4, 1, 0, 0 FROM samples;"#,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn history(pool: &SqlitePool) -> Vec<String> {
    let mut snapshots = Vec::new();
    for table in [
        "llm_calls",
        "llm_call_attempts",
        "llm_call_requests",
        "llm_call_response_chunks",
        "model_configs",
    ] {
        snapshots.push(table_snapshot(pool, table).await);
    }
    snapshots
}

async fn assert_original(path: &Path, expected: &[String], backup: bool) {
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .immutable(backup),
    )
    .await
    .unwrap();
    let unchanged: bool = sqlx::query_scalar(
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1024
            AND NOT EXISTS(SELECT 1 FROM pragma_table_info('llm_calls')
                           WHERE name = 'context_window_tokens')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(history(&pool).await, expected);
    pool.close().await;
}

#[tokio::test]
async fn upgrade_preserves_wal_history_without_inferring_context_windows_on_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("windows.db");
    let original = old_database(&path, 1024).await;
    insert_calls(&original).await;
    let expected = history(&original).await;
    assert!(sidecar_path(&path, "-wal").metadata().unwrap().len() > 0);
    let url = format!("sqlite://{}", path.display());
    let store = Store::connect(&url).await.unwrap();
    original.close().await;
    let upgraded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1025 AND success)
            AND (SELECT COUNT(*) FROM llm_calls WHERE context_window_tokens IS NULL) = 4",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(upgraded);
    assert_eq!(history(store.pool()).await, expected);
    store.close().await;
    let reopened = Store::connect(&url).await.unwrap();
    assert_eq!(history(reopened.pool()).await, expected);
    reopened.close().await;
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&saved[0], &expected, true).await;
}

#[tokio::test]
async fn fabricated_context_window_rolls_back_schema_and_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollback.db");
    let original = old_database(&path, 1024).await;
    insert_calls(&original).await;
    let expected = history(&original).await;
    sqlx::query(
        "CREATE TRIGGER invent_window AFTER INSERT ON _sqlx_migrations
         WHEN NEW.version = 1025 BEGIN
             UPDATE llm_calls SET context_window_tokens = 131072 WHERE call_id = 'before';
         END",
    )
    .execute(&original)
    .await
    .unwrap();
    original.close().await;
    let error = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("rolled back") && error.contains("llm_calls"),
        "{error}"
    );
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&path, &expected, false).await;
    assert_original(&saved[0], &expected, true).await;
}

#[tokio::test]
async fn call_context_windows_are_nullable_positive_int32s_independent_of_send_state() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let pool = store.pool();
    insert_calls(pool).await;
    for invalid in ["-1", "0", "2147483648", "1.5", "'invalid'", "x'01'"] {
        let error = sqlx::query(&format!(
            "UPDATE llm_calls SET context_window_tokens = {invalid} WHERE call_id = 'before'"
        ))
        .execute(pool)
        .await
        .unwrap_err();
        assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));
    }
    sqlx::query(
        "UPDATE llm_calls SET context_window_tokens = CASE call_id
             WHEN 'before' THEN 2147483647 WHEN 'failed' THEN 1 WHEN 'sent' THEN 4096 END",
    )
    .execute(pool)
    .await
    .unwrap();
    let windows: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT context_window_tokens FROM llm_calls ORDER BY call_id")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        windows,
        [Some(i64::from(i32::MAX)), Some(1), Some(4096), None]
    );
    store.close().await;
}
