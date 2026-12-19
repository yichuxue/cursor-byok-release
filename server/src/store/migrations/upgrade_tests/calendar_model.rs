use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};

use super::{backups, old_database, table_snapshot};
use crate::{
    model::Usage,
    store::{LlmCallMetrics, Store},
};

async fn historical_models(path: &Path) -> SqlitePool {
    let pool = old_database(path, 1022).await;
    sqlx::query(
        "WITH samples(id, model, total) AS (VALUES
            ('late', 'channel-a', NULL), ('other', 'channel-b', 12), ('legacy', NULL, 13)
         ) INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
            provider_url, request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed, total_tokens
         ) SELECT id, id, id, 0, model, 'openai-chat', '', 'openai-chat', '', 'shared', 'shared',
                  'completed', 1, 1, 0, 0, total FROM samples",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

async fn assert_original(path: &Path, expected: &str) {
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
        .await
        .unwrap();
    let unchanged: bool = sqlx::query_scalar(
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1022
            AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'llm_calls_calendar_model')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(table_snapshot(&pool, "llm_calls").await, expected);
    pool.close().await;
}

async fn assert_selections(store: &Store, corrected: bool) {
    let (tokens, measured, unknown) = if corrected { (9, 1, 0) } else { (0, 0, 1) };
    for (filter, calls, expected) in [
        (
            Some(r#"["channel-a","channel-a"]"#),
            1,
            (tokens, measured, unknown),
        ),
        (Some(r#"["channel-b"]"#), 1, (12, 1, 0)),
        (
            Some(r#"["channel-a","channel-b"]"#),
            2,
            (tokens + 12, measured + 1, unknown),
        ),
        (Some(r#"["shared"]"#), 0, (0, 0, 0)),
        (None, 3, (tokens + 25, measured + 2, unknown)),
    ] {
        let (overview, days) = store
            .overview_with_calendar(0, 86_400_000, filter, 86_400_000)
            .await
            .unwrap();
        let metrics = overview.metrics;
        assert_eq!(metrics.llm_calls, calls, "{filter:?}");
        assert_eq!(
            (
                metrics.token_usage,
                metrics.measured_calls,
                metrics.unknown_total_calls
            ),
            expected,
            "{filter:?}"
        );
        let day = days.last().unwrap();
        assert_eq!(
            (
                day.total_tokens,
                day.measured_calls,
                day.unknown_total_calls
            ),
            expected,
            "{filter:?}"
        );
    }
}

#[tokio::test]
async fn upgrade_indexes_only_identified_models_and_preserves_late_usage_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("calendar-model.db");
    let original = historical_models(&path).await;
    let history = table_snapshot(&original, "llm_calls").await;
    original.close().await;
    let database = format!("sqlite://{}", path.display());
    let store = Store::connect(&database).await.unwrap();
    assert_eq!(table_snapshot(store.pool(), "llm_calls").await, history);
    let indexed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1023 AND success)
            AND EXISTS(SELECT 1 FROM pragma_index_list('llm_calls')
                       WHERE name = 'llm_calls_calendar_model' AND partial = 1)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(indexed);
    let identified: Vec<String> = sqlx::query_scalar(
        "SELECT model_hash FROM llm_calls INDEXED BY llm_calls_calendar_model
         WHERE model_hash IS NOT NULL ORDER BY model_hash",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(identified, ["channel-a", "channel-b"]);
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_index_info('llm_calls_calendar_model') ORDER BY seqno",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(
        columns,
        [
            "model_hash",
            "created_at_ms",
            "accounted_tokens",
            "has_measured_tokens",
            "incomplete_total"
        ]
    );
    assert_selections(&store, false).await;
    store
        .record_llm_call_metrics(
            "late",
            &LlmCallMetrics {
                usage: Some(Usage {
                    total_tokens: Some(9),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_selections(&store, true).await;
    store.close().await;
    let reopened = Store::connect(&database).await.unwrap();
    assert_selections(&reopened, true).await;
    reopened.close().await;
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&saved[0], &history).await;
}

#[tokio::test]
async fn assigning_an_unidentified_call_to_a_model_rolls_back_the_calendar_index() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollback.db");
    let original = historical_models(&path).await;
    let history = table_snapshot(&original, "llm_calls").await;
    sqlx::query(
        "CREATE TRIGGER assign_model AFTER INSERT ON _sqlx_migrations
         WHEN NEW.version = 1023 BEGIN
             UPDATE llm_calls SET model_hash = 'channel-a' WHERE call_id = 'legacy';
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
    assert_original(&path, &history).await;
    assert_original(&saved[0], &history).await;
}
