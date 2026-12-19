use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};

use super::{backups, old_database, table_snapshot};
use crate::{
    model::Usage,
    store::{LlmCallMetrics, Store},
};

const DAY_MS: i64 = 86_400_000;

async fn historical_usage(path: &Path) -> SqlitePool {
    let pool = old_database(path, 1021).await;
    sqlx::raw_sql(
        "WITH samples(id, stamp, protocol, input, output, reads, writes, total) AS (VALUES
            ('zero', 1, 'openai-chat', 8, 2, 3, NULL, 0),
            ('negative', 2, 'openai-chat', 7, 1, 2, 1, -1),
            ('cache-only', 3, 'openai-chat', NULL, -3, 5, -1, NULL),
            ('invalid', 4, 'openai-chat', 3, -1, 4, NULL, -1),
            ('anthropic', 5, 'anthropic', 5, 2, 7, 1, NULL),
            ('late', 6, 'openai-chat', NULL, NULL, NULL, NULL, NULL)
         ) INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
            provider_url, request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed, input_tokens, output_tokens,
            cache_read_tokens, cache_write_tokens, total_tokens
         ) SELECT id, id, id, 0, 'selected', protocol, '', protocol, '', 'shared', 'shared',
                  CASE WHEN id = 'late' THEN 'cancelled' ELSE 'completed' END,
                  stamp, 1, 0, 0, input, output, reads, writes, total FROM samples;
         INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
         VALUES ('official', 'cursor_official', 'completed', 86400000),
                ('local', 'local_byok', 'completed', 7);",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

async fn history(pool: &SqlitePool) -> [String; 2] {
    [
        table_snapshot(pool, "llm_calls").await,
        table_snapshot(pool, "cursor_run_traces").await,
    ]
}

async fn assert_original(path: &Path, expected: &[String; 2]) {
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
        .await
        .unwrap();
    let unchanged: bool = sqlx::query_scalar(
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1021
            AND NOT EXISTS(SELECT 1 FROM sqlite_schema
                WHERE name IN ('llm_calls_calendar_created', 'cursor_official_calendar_received'))
            AND NOT EXISTS(SELECT 1 FROM pragma_table_xinfo('llm_calls')
                WHERE name IN ('accounted_tokens', 'incomplete_total'))",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(&history(&pool).await, expected);
    pool.close().await;
}

async fn assert_calendar(store: &Store, corrected: bool) {
    let indexed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1022 AND success)
            AND (SELECT COUNT(*) FROM pragma_table_xinfo('llm_calls')
                 WHERE name IN ('accounted_tokens', 'incomplete_total') AND hidden = 2) = 2
            AND EXISTS(SELECT 1 FROM pragma_index_list('cursor_run_traces')
                       WHERE name = 'cursor_official_calendar_received' AND partial = 1)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(indexed);
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT accounted_tokens, has_measured_tokens, incomplete_total
         FROM llm_calls INDEXED BY llm_calls_calendar_created ORDER BY created_at_ms",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (0, 1, 0),
            (8, 1, 0),
            (5, 1, 1),
            (0, 0, 1),
            (15, 1, 0),
            if corrected { (6, 1, 0) } else { (0, 0, 1) },
        ]
    );
    let (tokens, measured, incomplete) = if corrected { (34, 5, 2) } else { (28, 4, 3) };
    let end = 2 * DAY_MS;
    for (filter, official) in [(None, 1), (Some(r#"["selected"]"#), 0)] {
        let (overview, days) = store
            .overview_with_calendar(0, end, filter, end)
            .await
            .unwrap();
        let metrics = overview.metrics;
        assert_eq!(metrics.llm_calls, 6 + official);
        assert_eq!(metrics.cancelled_calls, 1);
        assert_eq!(metrics.token_usage, tokens);
        assert_eq!(metrics.measured_calls, measured);
        assert_eq!(metrics.unknown_total_calls, incomplete + official);
        assert_eq!(days.len(), 365);
        let first = &days[363];
        assert_eq!(first.start_ms, 0);
        assert_eq!(first.total_tokens, tokens);
        assert_eq!(first.measured_calls, measured);
        assert_eq!(first.unknown_total_calls, incomplete);
        let second = &days[364];
        assert_eq!(second.start_ms, DAY_MS);
        assert_eq!(second.total_tokens, 0);
        assert_eq!(second.measured_calls, 0);
        assert_eq!(second.unknown_total_calls, official);
    }
}

#[tokio::test]
async fn upgrade_preserves_usage_and_indexes_late_corrections_across_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("calendar.db");
    let original = historical_usage(&path).await;
    let before = history(&original).await;
    original.close().await;
    let database = format!("sqlite://{}", path.display());
    let store = Store::connect(&database).await.unwrap();
    assert_eq!(history(store.pool()).await, before);
    assert_calendar(&store, false).await;
    store
        .record_llm_call_metrics(
            "late",
            &LlmCallMetrics {
                usage: Some(Usage {
                    input_tokens: Some(6),
                    output_tokens: Some(0),
                    cache_read_tokens: Some(2),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_calendar(&store, true).await;
    let corrected = history(store.pool()).await;
    store.close().await;
    let reopened = Store::connect(&database).await.unwrap();
    assert_eq!(history(reopened.pool()).await, corrected);
    assert_calendar(&reopened, true).await;
    reopened.close().await;
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&saved[0], &before).await;
}

#[tokio::test]
async fn changing_usage_or_trace_ownership_rolls_back_calendar_columns_and_indexes() {
    for (table, update) in [
        (
            "llm_calls",
            "UPDATE llm_calls SET total_tokens = 0 WHERE call_id = 'late'",
        ),
        (
            "cursor_run_traces",
            "UPDATE cursor_run_traces SET route = 'cursor_official' WHERE request_id = 'local'",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rollback.db");
        let original = historical_usage(&path).await;
        let before = history(&original).await;
        sqlx::query(&format!(
            "CREATE TRIGGER change_history AFTER INSERT ON _sqlx_migrations
             WHEN NEW.version = 1022 BEGIN {update}; END"
        ))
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
            error.contains("rolled back") && error.contains(table),
            "{error}"
        );
        let saved = backups(&path);
        assert_eq!(saved.len(), 1);
        assert_original(&path, &before).await;
        assert_original(&saved[0], &before).await;
    }
}
