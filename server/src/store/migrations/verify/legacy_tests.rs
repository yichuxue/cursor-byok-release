use std::{borrow::Cow, path::Path};

use sqlx::{migrate::Migrator, sqlite::SqliteConnectOptions, Connection, SqliteConnection};

use super::super::ALL_MIGRATIONS;
use crate::store::{Credentials, Store};

async fn original(path: &Path) -> SqliteConnection {
    let mut connection = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true),
    )
    .await
    .unwrap();
    Migrator {
        migrations: Cow::Owned(
            ALL_MIGRATIONS
                .iter()
                .take_while(|migration| migration.version < 4)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run_direct(&mut connection)
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO provider_endpoints(provider_id, name, provider_type, base_url, api_key,
             created_at_ms, updated_at_ms)
         VALUES (1, 'Local', 'openai', 'https://provider.invalid/v1///', '', 1, 2);
         INSERT INTO provider_models(model_hash, provider_id, model_id, display_name, endpoint_type,
             request_url, created_at_ms, updated_at_ms)
         VALUES ('standard', 1, 'base', 'Base', 'openai-chat', '', 1, 2),
                ('relative', 1, 'path', 'Path', 'openai-chat', '//v1/chat/completions', 1, 2),
                ('fullhttp', 1, 'http', 'HTTP', 'openai-chat', 'http://other.invalid/v2/chat', 1, 2),
                ('fulltls1', 1, 'https', 'HTTPS', 'openai-responses', 'https://other.invalid/custom', 1, 2);",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    connection
}

#[tokio::test]
async fn preserves_original_base_relative_and_absolute_destinations() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy.db");
    original(&path).await.close().await.unwrap();
    let store = Store::connect_with_credentials(
        &format!("sqlite://{}", path.display()),
        Credentials::fixture(),
    )
    .await
    .unwrap();
    for (id, expected, full) in [
        ("standard", "https://provider.invalid/v1///", false),
        (
            "relative",
            "https://provider.invalid/v1/chat/completions",
            true,
        ),
        ("fullhttp", "http://other.invalid/v2/chat", true),
        ("fulltls1", "https://other.invalid/custom", true),
    ] {
        let model = store.model(id).await.unwrap().unwrap();
        assert_eq!(model.base_url, expected);
        assert_eq!(model.use_full_url, full);
    }
    store.close().await;
}

#[tokio::test]
async fn rolls_back_a_changed_destination_even_when_channel_and_model_agree() {
    for assignment in [
        "base_url = 'https://changed.invalid/v1'",
        "use_full_url = 0",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("damaged.db");
        let mut connection = original(&path).await;
        sqlx::query(&format!(
            "CREATE TRIGGER change_flattened_destination AFTER INSERT ON _sqlx_migrations
             WHEN NEW.version = 4 BEGIN
                UPDATE model_configs SET {assignment} WHERE model_hash = 'relative';
             END"
        ))
        .execute(&mut connection)
        .await
        .unwrap();
        connection.close().await.unwrap();
        let url = format!("sqlite://{}", path.display());
        let error = Store::connect_with_credentials(&url, Credentials::fixture())
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("provider conversion"), "{error}");
        let mut original = SqliteConnection::connect(&url).await.unwrap();
        let restored: bool = sqlx::query_scalar(
            "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 3
                AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name IN ('model_configs', 'model_channels'))
                AND base_url = 'https://provider.invalid/v1///' AND request_url = '//v1/chat/completions'
             FROM provider_endpoints JOIN provider_models USING(provider_id) WHERE model_hash = 'relative'",
        )
        .fetch_one(&mut original)
        .await
        .unwrap();
        assert!(restored);
        original.close().await.unwrap();
    }
}
