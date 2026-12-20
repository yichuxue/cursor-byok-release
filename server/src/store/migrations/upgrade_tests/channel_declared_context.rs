use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};

use super::{backups, old_database, sidecar_path, table_snapshot};
use crate::store::Store;

async fn insert_channel_models(pool: &SqlitePool) {
    sqlx::raw_sql(
        r#"INSERT INTO model_channels(channel_id, name, protocol, base_url, use_full_url, created_at_ms, updated_at_ms)
           VALUES ('ch-1', 'Primary', 'openai-chat', 'https://provider.invalid/v1', 0, 1, 2);
           INSERT INTO channel_grants(channel_id, label, credential_ref, status)
           VALUES ('ch-1', '', '00000000-0000-4000-8000-000000000001', 'enabled');
           INSERT INTO channel_models(model_hash, channel_id, model_id, selected, sort_order, created_at_ms, selection_generation)
           VALUES ('ch_selected', 'ch-1', 'model-a', 1, 1, 1, 0),
                  ('ch_disabled', 'ch-1', 'model-b', 0, 2, 1, 2);
           INSERT INTO model_configs(model_hash, display_name, model_type, base_url, tooltip_data,
               model_id, openai_endpoint, context_window_tokens, created_at_ms, updated_at_ms)
           VALUES ('ch_selected', 'Model A', 'openai', 'https://provider.invalid/v1', 'Model A',
               'model-a', '/v1/chat/completions', 65536, 1, 2);"#,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn snapshots(pool: &SqlitePool) -> Vec<String> {
    let mut result = Vec::new();
    for table in ["model_channels", "channel_models", "model_configs"] {
        result.push(table_snapshot(pool, table).await);
    }
    result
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
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1025
            AND NOT EXISTS(SELECT 1 FROM pragma_table_info('channel_models')
                           WHERE name = 'declared_context_window_tokens')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(snapshots(&pool).await, expected);
    pool.close().await;
}

#[tokio::test]
async fn upgrade_from_1025_preserves_wal_channel_models_with_null_declared_context() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("declared-context.db");
    let original = old_database(&path, 1025).await;
    insert_channel_models(&original).await;
    let expected = snapshots(&original).await;
    assert!(sidecar_path(&path, "-wal").metadata().unwrap().len() > 0);
    let url = format!("sqlite://{}", path.display());
    let store = Store::connect(&url).await.unwrap();
    original.close().await;
    let upgraded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1026 AND success)
            AND (SELECT COUNT(*) FROM channel_models WHERE declared_context_window_tokens IS NULL) = 2",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(upgraded);
    assert_eq!(snapshots(store.pool()).await, expected);
    let model = store.model("ch_selected").await.unwrap().unwrap();
    assert_eq!(model.context_window_tokens, Some(65_536));
    store.close().await;
    let reopened = Store::connect(&url).await.unwrap();
    assert_eq!(snapshots(reopened.pool()).await, expected);
    reopened.close().await;
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&saved[0], &expected, true).await;
}

#[tokio::test]
async fn fabricated_declared_context_rolls_back_schema_and_channel_models() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("declared-rollback.db");
    let original = old_database(&path, 1025).await;
    insert_channel_models(&original).await;
    let expected = snapshots(&original).await;
    sqlx::query(
        "CREATE TRIGGER invent_declared_context AFTER INSERT ON _sqlx_migrations
         WHEN NEW.version = 1026 BEGIN
             UPDATE channel_models SET declared_context_window_tokens = 128000 WHERE model_hash = 'ch_selected';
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
        error.contains("rolled back") && error.contains("channel_models"),
        "{error}"
    );
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&path, &expected, false).await;
    assert_original(&saved[0], &expected, true).await;
}

#[tokio::test]
async fn fresh_migration_enforces_nullable_positive_int32_declared_context() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let pool = store.pool();
    let latest: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(latest >= 1026);
    insert_channel_models(pool).await;
    for invalid in ["-1", "0", "2147483648", "1.5", "'invalid'", "x'01'"] {
        let error = sqlx::query(&format!(
            "UPDATE channel_models SET declared_context_window_tokens = {invalid} WHERE model_hash = 'ch_selected'"
        ))
        .execute(pool)
        .await
        .unwrap_err();
        assert!(
            matches!(error, sqlx::Error::Database(error) if error.is_check_violation()),
            "expected CHECK violation for {invalid}"
        );
    }
    for valid in [Some(1_i64), Some(128_000), Some(i64::from(i32::MAX)), None] {
        sqlx::query(
            "UPDATE channel_models SET declared_context_window_tokens = ? WHERE model_hash = 'ch_selected'",
        )
        .bind(valid)
        .execute(pool)
        .await
        .unwrap();
        let stored: Option<i64> = sqlx::query_scalar(
            "SELECT declared_context_window_tokens FROM channel_models WHERE model_hash = 'ch_selected'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(stored, valid);
    }
    store.close().await;
}
