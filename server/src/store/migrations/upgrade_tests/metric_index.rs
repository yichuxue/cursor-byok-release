use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};

use super::{backups, old_database, table_snapshot};
use crate::store::{CallFilter, CallMetric, Store};

async fn historical_calls(path: &Path) -> SqlitePool {
    let pool = old_database(path, 1019).await;
    sqlx::query(
        "WITH samples(id, at_ms, input, output, reads, reported, price) AS (VALUES
            ('zero', 1, 0, 0, 0, NULL, 0),
            ('reported', 2, NULL, NULL, NULL, 17, NULL),
            ('late', 3, NULL, NULL, NULL, NULL, 1000000)
         ) INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
            request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed, input_tokens, output_tokens, cache_read_tokens,
            total_tokens, input_per_million, output_per_million, cache_read_per_million,
            cache_write_per_million
         ) SELECT id, id, id, 0, 'openai-chat', '', 'openai-chat', '', 'shared', 'shared',
                  'completed', at_ms, 1, 0, 0, input, output, reads, reported, price, price, price, price
           FROM samples",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

async fn assert_original(path: &Path, history: &str) {
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
        .await
        .unwrap();
    let unchanged: bool = sqlx::query_scalar(
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1019
            AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'llm_calls_metric_created')
            AND NOT EXISTS(SELECT 1 FROM pragma_table_xinfo('llm_calls')
                WHERE name IN ('has_measured_tokens', 'has_cache_hit_data', 'has_estimated_cost'))",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(table_snapshot(&pool, "llm_calls").await, history);
    pool.close().await;
}

async fn assert_page(store: &Store, metric: CallMetric, expected: &[&str]) {
    let filter = CallFilter {
        metric: Some(metric),
        ..Default::default()
    };
    let page = store.call_page(1, 10, filter).await.unwrap();
    assert_eq!(page.total, expected.len() as i64, "{metric:?}");
    let ids: Vec<_> = page
        .calls
        .iter()
        .map(|call| call.call_id.as_str())
        .collect();
    assert_eq!(ids, expected, "{metric:?}");
}

#[tokio::test]
async fn upgrade_indexes_historical_usage_and_tracks_subsequent_corrections() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("metrics.db");
    let original = historical_calls(&path).await;
    let history = table_snapshot(&original, "llm_calls").await;
    original.close().await;
    let database = format!("sqlite://{}", path.display());
    let store = Store::connect(&database).await.unwrap();
    let indexed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1020 AND success)
            AND EXISTS(SELECT 1 FROM pragma_index_list('llm_calls') WHERE name = 'llm_calls_metric_created')",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(indexed);
    assert_eq!(table_snapshot(store.pool(), "llm_calls").await, history);
    assert_page(&store, CallMetric::Tokens, &["reported", "zero"]).await;
    assert_page(&store, CallMetric::TokensMissing, &["late"]).await;
    assert_page(&store, CallMetric::CacheHit, &["zero"]).await;
    assert_page(&store, CallMetric::Cost, &["zero"]).await;
    let zero = store.llm_call("zero").await.unwrap().unwrap();
    assert_eq!(zero.estimated_cost_usd, Some(0.0));

    sqlx::raw_sql(
        "UPDATE llm_calls SET input_tokens = 5, output_tokens = 2, cache_read_tokens = 2
             WHERE call_id = 'late';
         UPDATE llm_calls SET input_tokens = NULL, output_tokens = NULL, cache_read_tokens = NULL
             WHERE call_id = 'zero';",
    )
    .execute(store.pool())
    .await
    .unwrap();
    store.close().await;

    let reopened = Store::connect(&database).await.unwrap();
    assert_page(&reopened, CallMetric::Tokens, &["late", "reported"]).await;
    assert_page(&reopened, CallMetric::TokensMissing, &["zero"]).await;
    assert_page(&reopened, CallMetric::CacheHit, &["late"]).await;
    assert_page(&reopened, CallMetric::Cost, &["late"]).await;
    for metric in [CallMetric::CacheHitMissing, CallMetric::CostMissing] {
        assert_page(&reopened, metric, &["reported", "zero"]).await;
    }
    let priced = reopened.llm_call("late").await.unwrap().unwrap();
    assert_eq!(priced.estimated_cost_usd, Some(7.0));
    reopened.close().await;
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&saved[0], &history).await;
}

#[tokio::test]
async fn converting_unknown_totals_to_zero_rolls_back_the_metric_index() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollback.db");
    let original = historical_calls(&path).await;
    let history = table_snapshot(&original, "llm_calls").await;
    sqlx::query(
        "CREATE TRIGGER fabricate_usage AFTER INSERT ON _sqlx_migrations
         WHEN NEW.version = 1020 BEGIN
             UPDATE llm_calls SET total_tokens = 0 WHERE call_id = 'late';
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
