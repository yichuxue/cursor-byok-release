use std::{borrow::Cow, path::Path};

use sqlx::{migrate::Migrator, sqlite::SqlitePoolOptions, SqlitePool};

use super::{migrator_with_line_endings, run, CredentialStore, MigrationLineEndings};

async fn migrate_to(pool: &SqlitePool, version: i64) {
    let history = migrator_with_line_endings(MigrationLineEndings::Lf);
    Migrator {
        migrations: Cow::Owned(
            history
                .iter()
                .take_while(|migration| migration.version <= version)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(pool)
    .await
    .unwrap();
}

async fn legacy_channels() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    migrate_to(&pool, 1000).await;
    sqlx::query(
        "WITH models(id, kind, endpoint, full_url, label, created, updated) AS (VALUES
            ('first',  'openai', '/v1/responses',        0, NULL,   10, 25),
            ('second', 'openai', '/v1/responses',        0, NULL,   15, 20),
            ('full',   'openai', '/v1/responses',        1, ' HQ ', 11, 22),
            ('chat',   'openai', '/v1/chat/completions', 0, NULL,   10, 20),
            ('other',  'anthropic', '',                  0, NULL,   10, 20)
         )
         INSERT INTO model_configs (
            model_hash, display_name, model_type, base_url, use_full_url, api_key,
            tooltip_data, model_id, openai_endpoint, group_name, created_at_ms, updated_at_ms
         )
         SELECT id, id, kind, 'https://example.invalid' || CASE WHEN full_url THEN endpoint ELSE '' END,
                full_url, '', id, id, endpoint, label, created, updated FROM models",
    )
    .execute(&pool)
    .await
    .unwrap();
    migrate_to(&pool, 1001).await;
    pool
}

async fn protocol(pool: &SqlitePool, model: &str) -> String {
    sqlx::query_scalar(
        "SELECT protocol FROM channel_models JOIN model_channels USING(channel_id)
         WHERE model_hash = ?",
    )
    .bind(model)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn repairs_only_misclassified_responses_after_1001() {
    let pool = legacy_channels().await;
    assert_eq!(protocol(&pool, "first").await, "openai-chat");
    run(
        &pool,
        Path::new(":memory:"),
        false,
        true,
        &CredentialStore::unavailable(pool.clone()),
    )
    .await
    .unwrap();
    for model in ["first", "second", "full"] {
        assert_eq!(protocol(&pool, model).await, "openai-responses");
    }
    assert_eq!(protocol(&pool, "chat").await, "openai-chat");
    assert_eq!(protocol(&pool, "other").await, "anthropic");
    let timestamps: (i64, i64) = sqlx::query_as(
        "SELECT model_channels.created_at_ms, updated_at_ms
         FROM channel_models JOIN model_channels USING(channel_id) WHERE model_hash = 'first'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(timestamps, (10, 25));
}

#[tokio::test]
async fn preserves_edited_or_ambiguous_channels_after_1001() {
    for (change, expected) in [
        ("UPDATE model_channels SET updated_at_ms = 26", "openai-chat"),
        ("UPDATE model_channels SET protocol = 'anthropic'", "anthropic"),
        ("UPDATE model_channels SET name = 'Edited'", "openai-chat"),
        ("UPDATE model_channels SET api_key = 'rotated'", "openai-chat"),
        ("UPDATE channel_models SET selected = 0 WHERE model_hash = 'second'", "openai-chat"),
        ("UPDATE model_configs SET openai_endpoint = '/v1/chat/completions' WHERE model_hash = 'second'", "openai-chat"),
        ("INSERT INTO channel_models(model_hash, channel_id, model_id, selected, created_at_ms)
          SELECT 'new', channel_id, 'new', 1, 15 FROM channel_models WHERE model_hash = 'second'", "openai-chat"),
    ] {
        let pool = legacy_channels().await;
        sqlx::query(change).execute(&pool).await.unwrap();
        let selected: i64 = sqlx::query_scalar("SELECT SUM(selected) FROM channel_models")
            .fetch_one(&pool)
            .await
            .unwrap();
        run(
            &pool,
            Path::new(":memory:"),
            false,
            true,
            &CredentialStore::ephemeral(pool.clone()),
        )
            .await
            .unwrap();
        assert_eq!(protocol(&pool, "first").await, expected);
        assert_eq!(protocol(&pool, "second").await, expected);
        let after: i64 = sqlx::query_scalar("SELECT SUM(selected) FROM channel_models")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(after, selected);
    }
}

#[tokio::test]
async fn leaves_a_new_channel_unchanged_even_when_its_settings_match_a_legacy_model() {
    let pool = legacy_channels().await;
    sqlx::query(
        "INSERT INTO model_channels (
            channel_id, name, protocol, base_url, use_full_url, api_key, created_at_ms, updated_at_ms
         )
         SELECT 'manual', name, protocol, base_url, use_full_url, api_key, created_at_ms, updated_at_ms
         FROM model_channels WHERE name = 'HQ'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE channel_models SET channel_id = 'manual' WHERE model_hash = 'full'")
        .execute(&pool)
        .await
        .unwrap();
    run(
        &pool,
        Path::new(":memory:"),
        false,
        true,
        &CredentialStore::unavailable(pool.clone()),
    )
    .await
    .unwrap();
    assert_eq!(protocol(&pool, "full").await, "openai-chat");
    assert_eq!(protocol(&pool, "first").await, "openai-responses");
}
