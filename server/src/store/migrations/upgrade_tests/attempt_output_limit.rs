use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};

use super::{backups, insert_history, old_database, sidecar_path, table_snapshot};
use crate::store::Store;

async fn insert_attempts(pool: &SqlitePool) {
    insert_history(pool).await;
    sqlx::raw_sql(
        r#"UPDATE llm_call_requests SET body_json = '{"max_output_tokens":512}' WHERE call_id = 'before';
           INSERT INTO llm_call_attempts(attempt_id, call_id, attempt_index, status, send_state,
               protocol, model_id, created_at_ms, output_tokens)
           VALUES ('unknown', 'before', 1, 'interrupted', 'unknown', 'openai-responses', 'test-model', 1, NULL),
                  ('failed', 'before', 2, 'error', 'failed_before_send', 'openai-responses', 'test-model', 2, NULL),
                  ('sent', 'before', 3, 'cancelled', 'send_started', 'openai-responses', 'test-model', 3, NULL),
                  ('received', 'before', 4, 'completed', 'response_received', 'openai-responses', 'test-model', 4, 7);"#,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn assert_original(path: &Path, history: &str, backup: bool) {
    let pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .immutable(backup),
    )
    .await
    .unwrap();
    let unchanged: bool = sqlx::query_scalar(
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1023
            AND NOT EXISTS(SELECT 1 FROM pragma_table_info('llm_call_attempts')
                           WHERE name = 'max_output_tokens')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(table_snapshot(&pool, "llm_call_attempts").await, history);
    pool.close().await;
}

#[tokio::test]
async fn upgrade_keeps_every_historical_output_limit_unknown_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("limits.db");
    let original = old_database(&path, 1023).await;
    insert_attempts(&original).await;
    let history = table_snapshot(&original, "llm_call_attempts").await;
    assert!(sidecar_path(&path, "-wal").metadata().unwrap().len() > 0);
    let url = format!("sqlite://{}", path.display());
    let store = Store::connect(&url).await.unwrap();
    original.close().await;
    let unchanged: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1024 AND success)
            AND (SELECT COUNT(*) FROM llm_call_attempts WHERE max_output_tokens IS NULL) = 4",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(
        table_snapshot(store.pool(), "llm_call_attempts").await,
        history
    );
    store.close().await;
    let reopened = Store::connect(&url).await.unwrap();
    assert_eq!(
        table_snapshot(reopened.pool(), "llm_call_attempts").await,
        history
    );
    reopened.close().await;
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&saved[0], &history, true).await;
}

#[tokio::test]
async fn fabricated_output_limit_rolls_back_schema_and_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollback.db");
    let original = old_database(&path, 1023).await;
    insert_attempts(&original).await;
    let history = table_snapshot(&original, "llm_call_attempts").await;
    sqlx::query(
        "CREATE TRIGGER invent_limit AFTER INSERT ON _sqlx_migrations
         WHEN NEW.version = 1024 BEGIN
             UPDATE llm_call_attempts SET max_output_tokens = 512 WHERE attempt_id = 'received';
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
        error.contains("rolled back") && error.contains("llm_call_attempts"),
        "{error}"
    );
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&path, &history, false).await;
    assert_original(&saved[0], &history, true).await;
}

#[tokio::test]
async fn output_limits_require_a_sent_attempt_and_a_positive_int32() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let pool = store.pool();
    insert_attempts(pool).await;
    for invalid in ["-1", "0", "2147483648", "1.5", "'invalid'", "x'01'"] {
        let error = sqlx::query(&format!(
            "UPDATE llm_call_attempts SET max_output_tokens = {invalid} WHERE attempt_id = 'sent'"
        ))
        .execute(pool)
        .await
        .unwrap_err();
        assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));
    }
    for id in ["unknown", "failed"] {
        let error =
            sqlx::query("UPDATE llm_call_attempts SET max_output_tokens = 1 WHERE attempt_id = ?")
                .bind(id)
                .execute(pool)
                .await
                .unwrap_err();
        assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));
    }
    sqlx::query(
        "UPDATE llm_call_attempts SET max_output_tokens = CASE attempt_id
             WHEN 'sent' THEN 1 WHEN 'received' THEN 2147483647 END",
    )
    .execute(pool)
    .await
    .unwrap();
    let error = sqlx::query(
        "UPDATE llm_call_attempts SET send_state = 'failed_before_send' WHERE attempt_id = 'sent'",
    )
    .execute(pool)
    .await
    .unwrap_err();
    assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));
    let limits: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT max_output_tokens FROM llm_call_attempts ORDER BY attempt_index",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(limits, [None, None, Some(1), Some(i64::from(i32::MAX))]);
    store.close().await;
}
