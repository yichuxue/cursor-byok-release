use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection, SqlitePool};

use super::upgrade_tests::{backups, migrate_to, old_database};
use crate::store::{Credentials, Store};

async fn protected_channels(path: &Path) -> SqlitePool {
    let pool = old_database(path, 1016).await;
    sqlx::raw_sql(
        r#"INSERT INTO model_channels(channel_id, name, protocol, base_url, created_at_ms, updated_at_ms, credential_ref)
           VALUES ('two', 'Second', 'openai-chat', 'https://same.invalid', 1, 2, '00000000-0000-4000-8000-000000000001'),
                  ('one', 'First', 'openai-chat', 'https://same.invalid', 3, 4, '00000000-0000-4000-8000-000000000001'),
                  ('empty', 'Empty', 'gemini', 'https://empty.invalid', 5, 6, ''),
                  ('three', 'Third', 'anthropic', 'https://third.invalid', 7, 8, '00000000-0000-4000-8000-000000000002');
           INSERT INTO channel_models(model_hash, channel_id, model_id, selected, selection_generation, created_at_ms)
           VALUES ('primary', 'one', 'shared', 1, 9, 10), ('inactive', 'two', 'shared', 0, 11, 12);
           INSERT INTO model_configs(model_hash, display_name, model_type, base_url, credential_ref, tooltip_data,
               model_id, openai_endpoint, created_at_ms, updated_at_ms)
           VALUES ('primary', 'First', 'openai', 'https://old.invalid', '00000000-0000-4000-8000-000000000003',
               '', 'shared', '/v1/chat/completions', 1, 2);
           INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES ('default_model', '"primary"', 13);
           INSERT INTO llm_calls(call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
               provider_url, request_type, request_url, model_id, display_name, status, created_at_ms,
               message_count, tool_count, detailed)
           VALUES ('before', 'run', 'chat', 0, 'primary', 'openai-chat', 'https://same.invalid', 'openai-chat',
               'https://same.invalid/v1/chat/completions', 'shared', 'First', 'completed', 14, 1, 0, 0);
           INSERT INTO llm_call_attempts(attempt_id, call_id, attempt_index, status, send_state, protocol, model_id, created_at_ms)
           VALUES ('attempt', 'before', 1, 'completed', 'response_received', 'openai-chat', 'shared', 14);"#,
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

#[tokio::test]
async fn protected_channels_upgrade_once_without_accessing_the_credential_backend() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("protected.db");
    let url = format!("sqlite://{}", path.display());
    protected_channels(&path).await.close().await;
    for _restart in 0..2 {
        let store = Store::connect_with_credentials(&url, Credentials::unavailable())
            .await
            .unwrap();
        let preserved: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM pragma_table_info('model_channels') WHERE name IN ('api_key', 'credential_ref'))
                AND (SELECT COUNT(*) FROM model_channels) = 4
                AND (SELECT COUNT(*) FROM channel_grants) = 3
                AND (SELECT COUNT(*) FROM channel_grants WHERE channel_id IN ('one', 'two')
                    AND credential_ref = '00000000-0000-4000-8000-000000000001') = 2
                AND EXISTS(SELECT 1 FROM channel_grants WHERE channel_id = 'three'
                    AND credential_ref = '00000000-0000-4000-8000-000000000002')
                AND NOT EXISTS(SELECT 1 FROM channel_grants WHERE label <> '' OR status <> 'enabled' OR generation <> 0)
                AND EXISTS(SELECT 1 FROM model_configs WHERE model_hash = 'primary'
                    AND credential_ref = '00000000-0000-4000-8000-000000000003')
                AND EXISTS(SELECT 1 FROM llm_call_attempts WHERE attempt_id = 'attempt'
                    AND channel_grant_id IS NULL AND deployment_grant_id IS NULL)
                AND EXISTS(SELECT 1 FROM channel_models WHERE model_hash = 'primary' AND selected AND selection_generation = 9)
                AND EXISTS(SELECT 1 FROM channel_models WHERE model_hash = 'inactive' AND NOT selected AND selection_generation = 11)",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert!(preserved);
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some("primary")
        );
        assert_eq!(backups(&path).len(), 1);
        store.close().await;
    }
}

#[tokio::test]
async fn damaged_backfill_rolls_back_schema_history_and_original_references() {
    for damage in [
        "DELETE FROM channel_grants WHERE channel_id = 'one'",
        "UPDATE channel_grants SET credential_ref = (SELECT credential_ref FROM channel_grants WHERE channel_id = 'three') WHERE channel_id = 'one'",
        "UPDATE channel_grants SET channel_id = 'empty' WHERE channel_id = 'three'",
        "INSERT INTO channel_grants(channel_id, credential_ref) SELECT 'one', credential_ref FROM channel_grants WHERE channel_id = 'three'",
        "UPDATE channel_grants SET status = 'disabled'",
        "UPDATE channel_grants SET generation = 1",
        "UPDATE channel_grants SET label = 'changed'",
        "UPDATE llm_call_attempts SET channel_grant_id = 1",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("damaged.db");
        let original = protected_channels(&path).await;
        sqlx::query(&format!(
            "CREATE TRIGGER corrupt_grants AFTER INSERT ON _sqlx_migrations
             WHEN NEW.version = 1017 BEGIN {damage}; END"
        ))
        .execute(&original)
        .await
        .unwrap();
        original.close().await;
        let url = format!("sqlite://{}", path.display());
        let error = Store::connect_with_credentials(&url, Credentials::unavailable())
            .await
            .err()
            .unwrap();
        let message = error.to_string();
        assert!(message.contains("rolled back") && message.contains("channel grant"), "{message}");
        assert!(!message.contains("00000000-"));
        assert_rollback(
            &path,
            "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1016
                AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'channel_grants')
                AND NOT EXISTS(SELECT 1 FROM pragma_table_info('llm_call_attempts')
                    WHERE name IN ('channel_grant_id', 'deployment_grant_id'))
                AND (SELECT COUNT(*) FROM model_channels WHERE channel_id IN ('one', 'two')
                    AND credential_ref = '00000000-0000-4000-8000-000000000001') = 2
                AND EXISTS(SELECT 1 FROM model_channels WHERE channel_id = 'three'
                    AND credential_ref = '00000000-0000-4000-8000-000000000002')
                AND EXISTS(SELECT 1 FROM model_channels WHERE channel_id = 'empty' AND credential_ref = '')",
        )
        .await;
    }
}

async fn assert_rollback(path: &Path, check: &str) {
    let snapshots = backups(path);
    assert_eq!(snapshots.len(), 1);
    for file in [path, snapshots[0].as_path()] {
        let mut connection = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(file)
                .read_only(true)
                .immutable(file != path),
        )
        .await
        .unwrap();
        let restored: bool = sqlx::query_scalar(check)
            .fetch_one(&mut connection)
            .await
            .unwrap();
        assert!(restored);
        super::verify::integrity(&mut connection).await.unwrap();
        connection.close().await.unwrap();
    }
}

async fn historical_grants(path: &Path) -> SqlitePool {
    let pool = protected_channels(path).await;
    migrate_to(&pool, 1017).await;
    sqlx::raw_sql(
        "UPDATE channel_grants SET label = 'prior', status = 'disabled', generation = 4 WHERE channel_id = 'two';
         UPDATE llm_call_attempts SET channel_grant_id = 73 WHERE attempt_id = 'attempt';
         INSERT INTO llm_call_attempts(attempt_id, call_id, attempt_index, status, send_state, protocol, model_id, created_at_ms)
         VALUES ('unknown', 'before', 2, 'completed', 'response_received', 'openai-chat', 'shared', 15);",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

#[tokio::test]
async fn deployment_grants_preserve_local_and_unknown_attempts_and_cannot_overlap() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("deployment.db");
    historical_grants(&path).await.close().await;
    let url = format!("sqlite://{}", path.display());
    let store = Store::connect_with_credentials(&url, Credentials::unavailable())
        .await
        .unwrap();
    let pool = store.pool();
    let grants: Vec<(Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT channel_grant_id, deployment_grant_id FROM llm_call_attempts ORDER BY attempt_index",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(grants, [(Some(73), None), (None, None)]);
    for invalid in ["0", "-1", "1.5", "'descriptor'", "x'01'"] {
        let error = sqlx::query(&format!(
            "UPDATE llm_call_attempts SET deployment_grant_id = {invalid} WHERE attempt_id = 'unknown'"
        ))
        .execute(pool)
        .await
        .unwrap_err();
        assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));
    }
    sqlx::query(
        "UPDATE llm_call_attempts SET deployment_grant_id = 73 WHERE attempt_id = 'unknown'",
    )
    .execute(pool)
    .await
    .unwrap();
    for overlap in [
        "UPDATE llm_call_attempts SET deployment_grant_id = 1 WHERE attempt_id = 'attempt'",
        "UPDATE llm_call_attempts SET channel_grant_id = 1 WHERE attempt_id = 'unknown'",
    ] {
        let error = sqlx::query(overlap).execute(pool).await.unwrap_err();
        assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));
    }
    store.close().await;
    let store = Store::connect_with_credentials(&url, Credentials::unavailable())
        .await
        .unwrap();
    let retained: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM llm_call_attempts WHERE attempt_id = 'attempt'
            AND channel_grant_id = 73 AND deployment_grant_id IS NULL)
         AND EXISTS(SELECT 1 FROM llm_call_attempts WHERE attempt_id = 'unknown'
            AND channel_grant_id IS NULL AND deployment_grant_id = 73)
         AND EXISTS(SELECT 1 FROM channel_grants WHERE channel_id = 'two'
            AND label = 'prior' AND status = 'disabled' AND generation = 4)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(retained);
    assert_eq!(backups(&path).len(), 1);
    store.close().await;
}

#[tokio::test]
async fn deployment_grant_backfill_or_local_grant_damage_rolls_back_to_1017() {
    for (damage, table) in [
        (
            "UPDATE llm_call_attempts SET deployment_grant_id = 9 WHERE attempt_id = 'unknown'",
            "llm_call_attempts",
        ),
        (
            "UPDATE llm_call_attempts SET channel_grant_id = 9 WHERE attempt_id = 'attempt'",
            "llm_call_attempts",
        ),
        (
            "UPDATE channel_grants SET generation = 5 WHERE channel_id = 'two'",
            "channel_grants",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("damaged-deployment.db");
        let original = historical_grants(&path).await;
        sqlx::query(&format!(
            "CREATE TRIGGER corrupt_deployment AFTER INSERT ON _sqlx_migrations
             WHEN NEW.version = 1018 BEGIN {damage}; END"
        ))
        .execute(&original)
        .await
        .unwrap();
        original.close().await;
        let url = format!("sqlite://{}", path.display());
        let error = Store::connect_with_credentials(&url, Credentials::unavailable())
            .await
            .err()
            .unwrap();
        let message = error.to_string();
        assert!(
            message.contains("rolled back") && message.contains(table),
            "{message}"
        );
        assert_rollback(
            &path,
            "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1017
                AND NOT EXISTS(SELECT 1 FROM pragma_table_info('llm_call_attempts') WHERE name = 'deployment_grant_id')
                AND EXISTS(SELECT 1 FROM llm_call_attempts WHERE attempt_id = 'attempt' AND channel_grant_id = 73)
                AND EXISTS(SELECT 1 FROM llm_call_attempts WHERE attempt_id = 'unknown' AND channel_grant_id IS NULL)
                AND EXISTS(SELECT 1 FROM channel_grants WHERE channel_id = 'two'
                    AND label = 'prior' AND status = 'disabled' AND generation = 4)",
        )
        .await;
    }
}

#[tokio::test]
async fn attempts_keep_only_a_positive_grant_number_after_the_channel_is_removed() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("attempts.db");
    protected_channels(&path).await.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let pool = store.pool();
    for invalid in [
        "0",
        "-1",
        "1.5",
        "'name'",
        "'00000000-0000-4000-8000-000000000001'",
    ] {
        let error = sqlx::query(&format!(
            "UPDATE llm_call_attempts SET channel_grant_id = {invalid}"
        ))
        .execute(pool)
        .await
        .unwrap_err();
        assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));
    }
    let id: i64 =
        sqlx::query_scalar("SELECT grant_id FROM channel_grants WHERE channel_id = 'three'")
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query("UPDATE llm_call_attempts SET channel_grant_id = ? WHERE attempt_id = 'attempt'")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM model_channels WHERE channel_id = 'three'")
        .execute(pool)
        .await
        .unwrap();
    let retained: bool = sqlx::query_scalar(
        "SELECT channel_grant_id = ?1 AND NOT EXISTS(SELECT 1 FROM channel_grants WHERE grant_id = ?1)
         FROM llm_call_attempts WHERE attempt_id = 'attempt'",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(retained);
    store.close().await;
}

#[tokio::test]
async fn fresh_grants_enforce_scoped_references_active_labels_and_channel_ownership() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fresh.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let pool = store.pool();
    sqlx::raw_sql(
        "INSERT INTO model_channels(channel_id, name, protocol, base_url, created_at_ms, updated_at_ms)
           VALUES ('one', 'One', 'gemini', 'https://one.invalid', 1, 2),
                  ('two', 'Two', 'gemini', 'https://two.invalid', 1, 2);
         INSERT INTO channel_grants(channel_id, credential_ref, label, status)
           VALUES ('one', '00000000-0000-4000-8000-000000000001', '', 'enabled'),
                  ('one', '00000000-0000-4000-8000-000000000002', '', 'disabled'),
                  ('one', '00000000-0000-4000-8000-000000000003', 'shared', 'disabled'),
                  ('one', '00000000-0000-4000-8000-000000000004', 'shared', 'retired'),
                  ('one', '00000000-0000-4000-8000-000000000005', 'shared', 'revoked'),
                  ('two', '00000000-0000-4000-8000-000000000001', 'shared', 'enabled');",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE channel_grants SET label = ? WHERE grant_id = 1")
        .bind("名".repeat(64))
        .execute(pool)
        .await
        .unwrap();
    for invalid in [
        "credential_ref = ''",
        "credential_ref = substr(credential_ref, 1, 35) || 'F'",
        "credential_ref = '00000000000040008000000000000001'",
        "credential_ref = '00000000-0000-4000-8000-000000000005'",
        "credential_ref = credential_ref || char(0)",
        "channel_id = 'missing'",
        "label = NULL",
        "label = label || '名'",
        "label = 'shared'",
        "generation = -1",
        "generation = 0.5",
        "status = 'unknown'",
    ] {
        let error = sqlx::query(&format!(
            "UPDATE channel_grants SET {invalid} WHERE grant_id = 1"
        ))
        .execute(pool)
        .await
        .unwrap_err();
        assert!(error
            .as_database_error()
            .unwrap()
            .message()
            .contains("constraint failed"));
    }
    sqlx::raw_sql(
        "DELETE FROM model_channels WHERE channel_id = 'two';
         INSERT INTO channel_grants(channel_id, credential_ref) VALUES ('one', '00000000-0000-4000-8000-000000000006');",
    )
    .execute(pool)
    .await
    .unwrap();
    let final_state: (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), MAX(grant_id), SUM(channel_id = 'two') FROM channel_grants",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(final_state, (6, 7, 0));
    store.close().await;
}
