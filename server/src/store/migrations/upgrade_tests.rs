use std::{borrow::Cow, path::Path};

use sqlx::{
    migrate::{Migration, Migrator},
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    Connection, SqlitePool,
};

use super::{migrator_with_line_endings, sidecar_path, MigrationLineEndings};
use crate::{
    model::{ProviderType, SelectionReason},
    store::{credentials::CredentialStore, Store},
};

mod attempt_output_limit;
mod calendar_index;
mod calendar_model;
mod call_context_window;
mod channel_declared_context;
mod encrypted_credentials;
mod metric_index;
mod session_index;

pub(super) async fn old_database(path: &Path, version: i64) -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .pragma("wal_autocheckpoint", "0"),
        )
        .await
        .unwrap();
    migrate_to(&pool, version).await;
    pool
}

pub(super) async fn migrate_to(pool: &SqlitePool, version: i64) {
    migrations_through(version).run(pool).await.unwrap();
}

fn migrations_through(version: i64) -> Migrator {
    let history = migrator_with_line_endings(MigrationLineEndings::Lf);
    Migrator {
        migrations: Cow::Owned(
            history
                .iter()
                .take_while(|entry| entry.version <= version)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
}

async fn insert_model(pool: &SqlitePool) {
    sqlx::query(
        "INSERT INTO model_configs(model_hash, display_name, model_type, base_url, api_key, tooltip_data,
         model_id, openai_endpoint, context_window_tokens, created_at_ms, updated_at_ms)
         VALUES('testhash', 'First', 'openai', 'https://example.invalid/v1', '', 'old',
         'test-model', '/v1/responses', 16384, 1, 2)",
    ).execute(pool).await.unwrap();
}

async fn insert_history(pool: &SqlitePool) {
    sqlx::raw_sql(
        r#"INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES('default_model', '"testhash"', 3);
         INSERT INTO llm_calls(call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
            provider_url, request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed, input_tokens, output_tokens)
          VALUES ('before', 'old-run', 'old-conversation', 0, 'testhash', 'openai-responses',
            'https://example.invalid/v1', 'openai-responses', 'https://example.invalid/v1/responses',
            'test-model', 'First', 'completed', 3, 1, 0, 1, 24, 7);
         INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count) VALUES ('before', '{}', '{}', 2);
         INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
            VALUES('before', 0, 10, x'010203', 3);"#,
    ).execute(pool).await.unwrap();
}

pub(super) fn backups(path: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(sidecar_path(path, ".backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

async fn table_snapshot(pool: &SqlitePool, table: &str) -> String {
    snapshot_without(pool, table, &[]).await
}

async fn snapshot_without(pool: &SqlitePool, table: &str, excluded: &[&str]) -> String {
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?) ORDER BY cid")
            .bind(table)
            .fetch_all(pool)
            .await
            .unwrap();
    let mut fields = columns
        .iter()
        .filter(|name| !excluded.contains(&name.as_str()))
        .map(|name| format!("quote(\"{}\")", name.replace('"', "\"\"")))
        .collect::<Vec<_>>();
    let nullable: &[&str] = match table {
        "channel_models" => &["declared_context_window_tokens"],
        "llm_calls" => &["selection_reason", "context_window_tokens"],
        "llm_call_attempts" => &[
            "channel_grant_id",
            "deployment_grant_id",
            "max_output_tokens",
        ],
        _ => &[],
    };
    for &column in nullable {
        if !excluded.contains(&column) && !columns.iter().any(|name| name == column) {
            fields.push("quote(NULL)".into());
        }
    }
    let columns = fields.join(", ");
    sqlx::query_scalar(&format!("SELECT json_group_array(json_array({columns})) FROM (SELECT * FROM {table} ORDER BY rowid)"))
        .fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn unlinked_provider_credential_is_never_silently_discarded() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("unused.db");
    let original = old_database(&path, 3).await;
    sqlx::query(
        "INSERT INTO provider_endpoints(name, provider_type, base_url, api_key, created_at_ms, updated_at_ms)
         VALUES ('Unlinked', 'openai', 'https://unused.invalid', 'legacy-fixture', 1, 2)",
    )
    .execute(&original)
    .await
    .unwrap();
    original.close().await;
    let database = format!("sqlite://{}", path.display());
    let error = Store::connect(&database).await.err().unwrap();
    assert!(error.to_string().contains("no associated model"));
    assert!(!sidecar_path(&path, ".backups").exists());
    let original = SqlitePool::connect(&database).await.unwrap();
    let preserved: bool = sqlx::query_scalar(
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 3 AND
            (SELECT COUNT(*) FROM provider_endpoints WHERE api_key = 'legacy-fixture') = 1",
    )
    .fetch_one(&original)
    .await
    .unwrap();
    assert!(preserved);
    original.close().await;
}

#[tokio::test]
async fn gemini_upgrade_preserves_all_existing_configuration_selection_and_attempt_fields() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gemini-upgrade.db");
    let original = old_database(&path, 1008).await;
    insert_model(&original).await;
    insert_history(&original).await;
    sqlx::raw_sql(
        "UPDATE model_configs SET sort_order = 17, group_name = 'Preserved group',
            base_url = 'https://example.invalid/v1/responses', use_full_url = 1,
            api_key = 'contract-saved-key', reasoning_effort = 'high',
            openai_extra_params_enabled = 1, openai_extra_params_json = '{\"temperature\":0.3}',
            custom_headers_enabled = 1, custom_headers_json = '{\"x-contract\":\"value\"}',
            anthropic_extra_params_enabled = 1, anthropic_extra_params_json = '{\"top_p\":0.9}',
            max_completion_tokens = 321, anthropic_max_tokens = 654,
            anthropic_thinking_effort = 'low', thinking_budget_tokens = 987,
            config_hash = 'preserved-configuration-hash';
         INSERT INTO model_channels(channel_id, name, protocol, base_url, use_full_url, api_key, created_at_ms, updated_at_ms)
            VALUES('first-channel', 'Saved', 'openai-responses', 'https://example.invalid/v1', 0, 'contract-channel-key', 5, 6);
         INSERT INTO channel_models(model_hash, channel_id, model_id, selected, sort_order, created_at_ms, selection_generation)
            VALUES('channel-model', 'first-channel', 'channel-upstream', 1, 8, 9, 4),
                  ('disabled-model', 'first-channel', 'unused', 0, 10, 11, 7);
         INSERT INTO llm_call_attempts(attempt_id, call_id, attempt_index, status, send_state, destination,
            protocol, model_id, response_model_id, created_at_ms, request_started_at_ms, response_headers_at_ms,
            finished_at_ms, duration_ms, http_status, input_tokens, output_tokens)
            VALUES('before-attempt', 'before', 1, 'completed', 'response_received', 'example.invalid',
                'openai-responses', 'test-model', 'test-model-002', 3, 4, 5, 6, 3, 200, 24, 7);
         CREATE TRIGGER external_configuration_reference AFTER INSERT ON _sqlx_migrations
            WHEN NEW.version = 1009 BEGIN
                SELECT model_id FROM model_configs;
                SELECT name FROM model_channels;
                SELECT selected FROM channel_models;
                SELECT CASE WHEN (SELECT foreign_keys FROM pragma_foreign_keys) != 1
                    THEN RAISE(ABORT, 'foreign keys disabled during rebuild') END;
                SELECT CASE WHEN (SELECT legacy_alter_table FROM pragma_legacy_alter_table) != 0
                    THEN RAISE(ABORT, 'legacy ALTER setting leaked from rebuild') END;
            END;"
    ).execute(&original).await.unwrap();
    let trigger_before: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE name = 'external_configuration_reference'",
    )
    .fetch_one(&original)
    .await
    .unwrap();
    let tables = [
        "model_configs",
        "model_channels",
        "channel_models",
        "llm_calls",
        "llm_call_attempts",
        "llm_call_requests",
        "llm_call_response_chunks",
        "service_settings",
    ];
    let mut snapshots = Vec::new();
    for table in tables {
        snapshots.push(snapshot_without(&original, table, &["api_key"]).await);
    }
    let original_keys: Vec<String> = sqlx::query_scalar(
        "SELECT api_key FROM model_configs UNION ALL SELECT api_key FROM model_channels",
    )
    .fetch_all(&original)
    .await
    .unwrap();
    original.close().await;
    let url = format!("sqlite://{}", path.display());
    let store = Store::connect(&url).await.unwrap();
    let references: Vec<String> = sqlx::query_scalar(
        "SELECT credential_ref FROM model_configs UNION ALL SELECT credential_ref FROM channel_grants",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(original_keys.len(), references.len());
    for (original, reference) in original_keys.iter().zip(references) {
        assert!(store.credentials.read(&reference).await.unwrap().as_str() == *original);
    }
    for (table, expected) in tables.into_iter().zip(snapshots) {
        assert_eq!(
            snapshot_without(store.pool(), table, &["credential_ref"]).await,
            expected,
            "upgrade changed {table}"
        );
    }
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some("testhash")
    );
    assert_eq!(
        store
            .model_binding("channel-model")
            .await
            .unwrap()
            .unwrap()
            .generation,
        4
    );
    assert!(store
        .model_binding("disabled-model")
        .await
        .unwrap()
        .is_none());
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_optional(store.pool())
        .await
        .unwrap()
        .is_none());
    let pragmas: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT foreign_keys FROM pragma_foreign_keys),
            (SELECT legacy_alter_table FROM pragma_legacy_alter_table)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(pragmas, (1, 0));
    let trigger_after: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE name = 'external_configuration_reference'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(trigger_after, trigger_before);
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
    assert_eq!(backups(&path).len(), 1);
    store.close().await;
}

#[tokio::test]
async fn gemini_failed_rebuild_restores_connection_settings_schema_and_all_original_data() {
    for checkpoint in [
        "DROP TABLE model_configs;",
        "DROP TABLE model_channels;",
        "ALTER TABLE model_channels_new RENAME TO model_channels;",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("interrupted-gemini-rebuild.db");
        let pool = old_database(&path, 1000).await;
        insert_model(&pool).await;
        insert_history(&pool).await;
        migrate_to(&pool, 1008).await;
        sqlx::raw_sql(
            "CREATE TRIGGER retained_configuration_reference AFTER INSERT ON _sqlx_migrations
                WHEN NEW.version < 0 BEGIN
                    SELECT model_id FROM model_configs;
                    SELECT name FROM model_channels;
                    SELECT selected FROM channel_models;
                END;",
        )
        .execute(&pool)
        .await
        .unwrap();
        let schema_query = "SELECT json_group_array(json_array(type, name, tbl_name, sql))
            FROM (SELECT * FROM sqlite_schema ORDER BY type, name)";
        let schema_before: String = sqlx::query_scalar(schema_query)
            .fetch_one(&pool)
            .await
            .unwrap();
        let tables = [
            "_sqlx_migrations",
            "model_configs",
            "model_channels",
            "channel_models",
            "llm_calls",
            "llm_call_attempts",
            "llm_call_requests",
            "llm_call_response_chunks",
            "service_settings",
        ];
        let mut snapshots = Vec::new();
        for table in tables {
            snapshots.push(table_snapshot(&pool, table).await);
        }
        let history = migrator_with_line_endings(MigrationLineEndings::Lf);
        let completed = history
            .iter()
            .take_while(|entry| entry.version <= 1008)
            .count();
        let broken = Migrator {
            migrations: Cow::Owned(
                history
                    .iter()
                    .map(|entry| {
                        if entry.version == 1009 {
                            Migration::new(
                                entry.version,
                                entry.description.clone(),
                                entry.migration_type,
                                Cow::Owned(entry.sql.replace(
                                    checkpoint,
                                    &format!(
                                        "{checkpoint}\nSELECT * FROM injected_rebuild_failure;"
                                    ),
                                )),
                                entry.no_tx,
                            )
                        } else {
                            entry.clone()
                        }
                    })
                    .collect(),
            ),
            ..Migrator::DEFAULT
        };
        let mut connection = pool.acquire().await.unwrap();
        let mut transaction = connection.begin().await.unwrap();
        let failed = super::apply_pending(
            &mut transaction,
            &broken,
            completed,
            &mut Default::default(),
            &CredentialStore::unavailable(pool.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            failed.to_string().contains("injected_rebuild_failure"),
            "{failed}"
        );
        let pragmas: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT foreign_keys FROM pragma_foreign_keys),
                (SELECT legacy_alter_table FROM pragma_legacy_alter_table)",
        )
        .fetch_one(&mut *transaction)
        .await
        .unwrap();
        assert_eq!(pragmas, (1, 0), "{checkpoint}");
        transaction.rollback().await.unwrap();
        let pragmas_after: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT foreign_keys FROM pragma_foreign_keys),
                (SELECT legacy_alter_table FROM pragma_legacy_alter_table)",
        )
        .fetch_one(&mut *connection)
        .await
        .unwrap();
        assert_eq!(pragmas_after, (1, 0), "{checkpoint}");
        drop(connection);
        let schema_after: String = sqlx::query_scalar(schema_query)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(schema_after, schema_before, "{checkpoint}");
        for (table, expected) in tables.into_iter().zip(snapshots) {
            assert_eq!(
                table_snapshot(&pool, table).await,
                expected,
                "{checkpoint}, {table}"
            );
        }
        assert!(sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(&pool)
            .await
            .unwrap()
            .is_none());
        sqlx::query("INSERT INTO _sqlx_migrations(version, description, installed_on, success, checksum, execution_time)
            VALUES(-1, 'trigger probe', CURRENT_TIMESTAMP, 1, x'01', 1)")
            .execute(&pool).await.unwrap();
        pool.close().await;
    }
}

#[tokio::test]
async fn gemini_configuration_and_channels_keep_constraints_and_stable_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gemini-models.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let mut input: crate::model::ModelConfigInput = serde_json::from_value(serde_json::json!({
        "type":"gemini", "display_name":"Gemini", "base_url":"https://provider.invalid",
        "api_key":"contract-key", "tooltip_data":"Text only", "model_id":"gemini-test"
    }))
    .unwrap();
    let created = store.create_model(&input).await.unwrap();
    assert_eq!(created.provider_type(), ProviderType::Gemini);
    assert!(created
        .request_url()
        .unwrap()
        .ends_with("/v1beta/models/gemini-test:streamGenerateContent?alt=sse"));
    input.display_name = "Renamed".into();
    input.max_completion_tokens = Some(128);
    let updated = store
        .update_model(&created.model_hash, &input, None)
        .await
        .unwrap();
    assert_eq!(created.model_hash, updated.model_hash);
    assert_eq!(updated.max_completion_tokens, Some(128));
    store
        .save_channel(
            crate::model::ChannelInput {
                id: None,
                name: "Google".into(),
                protocol: ProviderType::Gemini,
                base_url: "https://provider.invalid/v1beta".into(),
                use_full_url: false,
                api_key: "contract-channel-key".into(),
            },
            &["gemini-channel".into()],
        )
        .await
        .unwrap();
    let (channels, summaries) = store.channel_catalog().await.unwrap();
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].protocol, ProviderType::Gemini);
    assert_eq!(summaries.len(), 2);
    assert!(summaries
        .iter()
        .all(|model| model.provider_type == ProviderType::Gemini));
    let channel_model = store
        .model(&channels[0].models[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(channel_model.provider_type(), ProviderType::Gemini);
    assert!(channel_model
        .request_url()
        .unwrap()
        .contains("/v1beta/models/gemini-channel:"));
    for statement in [
        "UPDATE model_configs SET model_type = 'unsupported'",
        "UPDATE model_channels SET protocol = 'unsupported'",
        "UPDATE channel_models SET channel_id = 'missing'",
        "UPDATE channel_models SET selection_generation = -1",
        "INSERT INTO channel_models(model_hash, channel_id, model_id, selected, created_at_ms) SELECT 'duplicate', channel_id, model_id, 1, 1 FROM channel_models",
    ] {
        assert!(sqlx::query(statement).execute(store.pool()).await.is_err(), "constraint accepted {statement}");
    }
    store.close().await;
}

#[tokio::test]
async fn wal_backup_and_upgrade_preserve_history_default_and_responses() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("含 空格 #1.db");
    let url = format!("sqlite://{}", path.display());
    let original = old_database(&path, 1000).await;
    insert_model(&original).await;
    insert_history(&original).await;
    assert!(sidecar_path(&path, "-wal").metadata().unwrap().len() > 0);
    let store = Store::connect(&url).await.unwrap();
    let model = store.model("testhash").await.unwrap().unwrap();
    assert_eq!(model.provider_type(), ProviderType::OpenAiResponses);
    assert_eq!(model.context_window_tokens, Some(16384));
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some("testhash")
    );
    let catalog = store.model_summaries().await.unwrap();
    assert_eq!(catalog.len(), 1);
    assert!(catalog[0].is_default);
    assert_eq!(catalog[0].provider_type, ProviderType::OpenAiResponses);
    let files = backups(&path);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].extension().unwrap(), "db");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for private in [files[0].as_path(), files[0].parent().unwrap()] {
            assert_eq!(private.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }
    let saved = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&files[0])
            .read_only(true),
    )
    .await
    .unwrap();
    let latest = super::ALL_MIGRATIONS
        .iter()
        .map(|migration| migration.version)
        .max()
        .unwrap();
    for (pool, expected) in [(&saved, 1000), (store.pool(), latest)] {
        let version: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(version, expected);
        let linked: (String, i64, i64, Vec<u8>) = sqlx::query_as(
            "SELECT model_hash, input_tokens, output_tokens, data FROM llm_calls
               JOIN llm_call_requests USING(call_id) JOIN llm_call_response_chunks USING(call_id)
             WHERE call_id = 'before'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(linked, ("testhash".into(), 24, 7, vec![1, 2, 3]));
    }
    saved.close().await;
    original.close().await;
    store.close().await;
    let reopened = Store::connect(&url).await.unwrap();
    assert_eq!(backups(&path), files);
    reopened.close().await;
}

#[tokio::test]
async fn upgrade_preserves_unknown_response_models_and_validates_new_ids() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("response-model.db");
    let original = old_database(&path, 1006).await;
    insert_model(&original).await;
    insert_history(&original).await;
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let before = store.llm_call("before").await.unwrap().unwrap();
    assert_eq!(before.model_id, "test-model");
    assert!(before.response_model_id.is_none());
    for invalid in [
        "",
        "not a model",
        "value\nvalue",
        "?query",
        &"a".repeat(257),
    ] {
        assert!(
            sqlx::query("UPDATE llm_calls SET response_model_id = ? WHERE call_id = 'before'")
                .bind(invalid)
                .execute(store.pool())
                .await
                .is_err()
        );
    }
    store.close().await;
}

#[tokio::test]
async fn selection_upgrade_preserves_disabled_models_and_invalidates_only_committed_revocations() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("selection.db");
    let original = old_database(&path, 1000).await;
    insert_model(&original).await;
    insert_history(&original).await;
    migrate_to(&original, 1005).await;
    sqlx::query(
        "INSERT INTO channel_models(model_hash, channel_id, model_id, selected, created_at_ms)
         SELECT 'inactive', channel_id, 'other', 0, 4 FROM channel_models WHERE model_hash = 'testhash'",
    )
    .execute(&original)
    .await
    .unwrap();
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let (channels, selected) = store.channel_catalog().await.unwrap();
    assert_eq!(selected.len(), 1);
    assert!(selected[0].is_default);
    assert!(store.model_binding("inactive").await.unwrap().is_none());
    let original = store.model_binding("testhash").await.unwrap().unwrap();
    assert_eq!(original.generation, 0);
    let edit = || crate::model::ChannelInput {
        id: Some(channels[0].id.clone()),
        name: "Edited".into(),
        protocol: channels[0].protocol,
        base_url: channels[0].base_url.clone(),
        use_full_url: false,
        api_key: String::new(),
    };
    let both = ["test-model".to_owned(), "other".to_owned()];
    store.save_channel(edit(), &both).await.unwrap();
    let sibling = store.model_binding("inactive").await.unwrap().unwrap();
    store.save_channel(edit(), &both[1..]).await.unwrap();
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some("inactive")
    );
    assert!(store.model_binding("testhash").await.unwrap().is_none());
    assert!(matches!(
        store.authorize_send("testhash", original.generation).await,
        Err(crate::Error::ModelRevoked)
    ));
    store.save_channel(edit(), &both).await.unwrap();
    let fresh = store.model_binding("testhash").await.unwrap().unwrap();
    assert_eq!(fresh.generation, 1);
    assert!(matches!(
        store.authorize_send("testhash", original.generation).await,
        Err(crate::Error::ModelRevoked)
    ));
    assert!(store
        .authorize_send("testhash", fresh.generation)
        .await
        .is_ok());
    assert!(store
        .authorize_send("inactive", sibling.generation)
        .await
        .is_ok());
    assert_eq!(
        store
            .llm_call("before")
            .await
            .unwrap()
            .unwrap()
            .model_hash
            .as_deref(),
        Some("testhash")
    );
    store.close().await;
}

#[tokio::test]
async fn model_pricing_upgrade_inherits_global_rates_and_preserves_call_and_attempt_snapshots() {
    use crate::store::{ModelPricing, TokenPricingSettings};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("model-pricing.db");
    let original = old_database(&path, 1000).await;
    insert_model(&original).await;
    insert_history(&original).await;
    migrate_to(&original, 1010).await;
    let global = TokenPricingSettings {
        input_per_million: 12.0,
        ..Default::default()
    };
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
         VALUES ('token_pricing', ?, 10)",
    )
    .bind(serde_json::to_string(&global).unwrap())
    .execute(&original)
    .await
    .unwrap();
    sqlx::raw_sql(
        "UPDATE llm_calls SET input_per_million = 1, output_per_million = 3,
            cache_read_per_million = 0, cache_write_per_million = 0;
         INSERT INTO llm_call_attempts(attempt_id, call_id, attempt_index, status, send_state,
            protocol, model_id, created_at_ms, input_tokens, output_tokens, input_per_million,
            output_per_million, cache_read_per_million, cache_write_per_million)
         SELECT 'attempt', call_id, 1, status, 'response_received', request_type, model_id,
            created_at_ms, input_tokens, output_tokens, input_per_million, output_per_million,
            cache_read_per_million, cache_write_per_million FROM llm_calls;",
    )
    .execute(&original)
    .await
    .unwrap();
    let calls = table_snapshot(&original, "llm_calls").await;
    let attempts = table_snapshot(&original, "llm_call_attempts").await;
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    assert_eq!(
        store.model_pricing("testhash").await.unwrap(),
        ModelPricing::Inherit
    );
    assert_eq!(store.call_pricing("testhash").await.unwrap(), Some(global));
    store
        .set_model_pricing("testhash", ModelPricing::Unknown)
        .await
        .unwrap();
    assert_eq!(store.call_pricing("testhash").await.unwrap(), None);
    assert_eq!(table_snapshot(store.pool(), "llm_calls").await, calls);
    assert_eq!(
        table_snapshot(store.pool(), "llm_call_attempts").await,
        attempts
    );
    let call = store.llm_call("before").await.unwrap().unwrap();
    let attempts = store.llm_call_attempts("before").await.unwrap();
    assert_eq!(call.estimated_cost_usd, Some(0.000045));
    assert_eq!(attempts[0].estimated_cost_usd, call.estimated_cost_usd);
    assert_eq!(backups(&path).len(), 1);
    store.close().await;
}

#[tokio::test]
async fn upgrading_does_not_reprice_old_usage_at_todays_rates() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rates.db");
    let original = old_database(&path, 1004).await;
    insert_history(&original).await;
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let call = store.llm_call("before").await.unwrap().unwrap();
    assert_eq!((call.input_tokens, call.output_tokens), (Some(24), Some(7)));
    assert_eq!(call.estimated_cost_usd, None);
    let metrics = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(
        (metrics.unknown_usage_calls, metrics.unknown_cost_calls),
        (0, 1)
    );
    assert_eq!(metrics.estimated_cost_usd, 0.0);
    let page = store.call_page(1, 20, Default::default()).await.unwrap();
    assert_eq!(page.calls[0].estimated_cost_usd, None);
    assert!(sqlx::query("UPDATE llm_calls SET input_per_million = 1.0")
        .execute(store.pool())
        .await
        .is_err());
    store.close().await;
}

#[tokio::test]
async fn call_rates_require_a_complete_finite_snapshot_and_allow_free_calls() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    insert_history(store.pool()).await;
    sqlx::query(
        "UPDATE llm_calls SET input_per_million = 0, output_per_million = 0,
         cache_read_per_million = 0, cache_write_per_million = 0",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for column in [
        "input_per_million",
        "output_per_million",
        "cache_read_per_million",
        "cache_write_per_million",
    ] {
        for invalid in ["NULL", "-0.1", "'unknown'", "x'01'", "1e999", "1e300"] {
            let sql = format!("UPDATE llm_calls SET {column} = {invalid}");
            let result = sqlx::query(&sql).execute(store.pool()).await;
            assert!(
                matches!(result, Err(sqlx::Error::Database(ref error)) if error.is_check_violation()),
                "{sql} produced {result:?}"
            );
        }
    }
    let call = store.llm_call("before").await.unwrap().unwrap();
    assert_eq!(call.estimated_cost_usd, Some(0.0));
    let page = store.call_page(1, 20, Default::default()).await.unwrap();
    assert_eq!(page.calls[0].estimated_cost_usd, Some(0.0));
    let metrics = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(metrics.unknown_cost_calls, 0);
    assert_eq!(metrics.estimated_cost_usd, 0.0);
    store.close().await;
}

#[tokio::test]
async fn source_index_preserves_1011_history_and_tracks_call_identities() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sources.db");
    let original = old_database(&path, 1011).await;
    insert_history(&original).await;
    let history = table_snapshot(&original, "llm_calls").await;
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    assert_eq!(backups(&path).len(), 1);
    assert_eq!(table_snapshot(store.pool(), "llm_calls").await, history);
    let original_source: String = sqlx::query_scalar(
        "SELECT history_source FROM llm_calls INDEXED BY llm_calls_source_created WHERE history_source = 'local_byok'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(original_source, crate::calls::LOCAL_ROUTE);
    for (prefix, route) in crate::calls::ROUTE_PREFIXES {
        let expected = match *route {
            "cursor_agents_window" => "cursor_inference",
            route => route,
        };
        let id = format!("{prefix}next");
        sqlx::query(
            "INSERT INTO llm_calls (call_id, run_id, conversation_id, provider_call_index,
                provider_type, provider_url, request_type, request_url, model_id, display_name,
                status, created_at_ms, message_count, tool_count, detailed)
             VALUES (?, 'run', 'session', 0, 'plugin', '', 'plugin', '', 'model', 'test',
                'completed', 10, 1, 0, 0)",
        )
        .bind(&id)
        .execute(store.pool())
        .await
        .unwrap();
        let source: String = sqlx::query_scalar(
            "SELECT history_source FROM llm_calls INDEXED BY llm_calls_source_created WHERE call_id = ?",
        )
        .bind(id)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(source, expected);
    }
    store.close().await;
}

#[tokio::test]
async fn auxiliary_sources_upgrade_1013_without_reclassifying_ambiguous_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auxiliary-sources.db");
    let original = old_database(&path, 1013).await;
    insert_history(&original).await;
    sqlx::raw_sql(
        "WITH samples(id, reason) AS (VALUES
            ('agent-review-legacy', NULL),
            ('agent-review-client:00aabbcc:1', 'prepared_run'),
            ('agent-review-current', 'invocation_model'),
            ('commit-message-legacy', NULL),
            ('commit-message-current', 'commit_setting'),
            ('cursor-editor-current', 'invocation_model')
         ) INSERT INTO llm_calls (call_id, run_id, conversation_id, provider_call_index,
            provider_type, provider_url, request_type, request_url, model_id, display_name,
            status, created_at_ms, message_count, tool_count, detailed, selection_reason)
         SELECT id, id, '', 0, 'plugin', '', 'plugin', '', 'model', 'test',
            'completed', 10, 1, 0, 0, reason FROM samples;",
    )
    .execute(&original)
    .await
    .unwrap();
    let history = table_snapshot(&original, "llm_calls").await;
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    assert_eq!(backups(&path).len(), 1);
    assert_eq!(table_snapshot(store.pool(), "llm_calls").await, history);
    for (source, total) in [
        ("local_byok", 4),
        ("git_commit", 1),
        ("agent_review", 1),
        ("cursor_editor", 1),
    ] {
        let page = store
            .call_page(
                1,
                10,
                crate::store::CallFilter {
                    source: Some(source),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total, total, "{source}");
        for row in page.calls {
            assert_eq!(row.route, source);
            assert_eq!(
                crate::calls::route(&row.call_id, row.selection_reason),
                source
            );
        }
    }
    store.close().await;
}

#[tokio::test]
async fn grok_cli_source_upgrade_preserves_1014_history_and_backup() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("grok-sources.db");
    let original = old_database(&path, 1014).await;
    insert_history(&original).await;
    sqlx::raw_sql(
        "WITH samples(id, reason) AS (VALUES
            ('grok-cli-legacy', NULL),
            ('grok-cli-client:00aabbcc:1', 'prepared_run'),
            ('other-grok-cli-current', 'invocation_model'),
            ('grok-cli-current', 'invocation_model'),
            ('agent-review-current', 'invocation_model'),
            ('external-api:current', 'public_name')
         ) INSERT INTO llm_calls (call_id, run_id, conversation_id, provider_call_index,
            provider_type, provider_url, request_type, request_url, model_id, display_name,
            status, created_at_ms, message_count, tool_count, detailed, selection_reason)
         SELECT id, id, '', 0, 'plugin', '', 'plugin', '', 'model', 'test',
            'completed', 10, 1, 0, 0, reason FROM samples;",
    )
    .execute(&original)
    .await
    .unwrap();
    let history = table_snapshot(&original, "llm_calls").await;
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let files = backups(&path);
    assert_eq!(files.len(), 1);
    let saved = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&files[0])
            .read_only(true),
    )
    .await
    .unwrap();
    let previous: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&saved)
        .await
        .unwrap();
    assert_eq!(previous, 1014);
    for (pool, expected) in [(&saved, "local_byok"), (store.pool(), "grok_cli")] {
        assert_eq!(table_snapshot(pool, "llm_calls").await, history);
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT call_id, history_source FROM llm_calls INDEXED BY llm_calls_source_created",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        for (id, source) in rows {
            let route = match id.as_str() {
                "grok-cli-current" => expected,
                "agent-review-current" => "agent_review",
                "external-api:current" => "external_api",
                _ => "local_byok",
            };
            assert_eq!(source, route, "{id}");
        }
    }
    saved.close().await;
    store.close().await;
}

#[tokio::test]
async fn selection_reason_preserves_1012_history_and_accepts_only_known_reasons() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("selection-reason.db");
    let original = old_database(&path, 1012).await;
    insert_history(&original).await;
    sqlx::query(
        "INSERT INTO llm_calls (call_id, run_id, conversation_id, provider_call_index,
            provider_type, provider_url, request_type, request_url, model_id, display_name,
            status, created_at_ms, message_count, tool_count, detailed)
         VALUES ('model-test-before', 'test', 'test', 0, 'plugin', '', 'plugin', '', 'model',
            'test', 'error', 4, 1, 0, 0)",
    )
    .execute(&original)
    .await
    .unwrap();
    let history = table_snapshot(&original, "llm_calls").await;
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    assert_eq!(backups(&path).len(), 1);
    assert_eq!(table_snapshot(store.pool(), "llm_calls").await, history);
    let calls = store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call.selection_reason.is_none()));

    let update = "UPDATE llm_calls SET selection_reason = ? WHERE call_id = 'before'";
    for (name, reason) in [
        ("run_binding", SelectionReason::RunBinding),
        ("invocation_model", SelectionReason::InvocationModel),
        ("client_alias", SelectionReason::ClientAlias),
        ("public_name", SelectionReason::PublicName),
        ("test_target", SelectionReason::TestTarget),
        ("commit_setting", SelectionReason::CommitSetting),
        ("prepared_run", SelectionReason::PreparedRun),
    ] {
        assert_eq!(reason.as_str(), name);
        sqlx::query(update)
            .bind(name)
            .execute(store.pool())
            .await
            .unwrap();
        let call = store.llm_call("before").await.unwrap().unwrap();
        assert_eq!(call.selection_reason, Some(reason));
    }
    for invalid in ["", "RunBinding", "run_binding ", "unknown"] {
        let result = sqlx::query(update)
            .bind(invalid)
            .execute(store.pool())
            .await;
        assert!(
            matches!(result, Err(sqlx::Error::Database(ref error)) if error.is_check_violation()),
            "{invalid:?} produced {result:?}"
        );
    }
    store.close().await;
}

#[tokio::test]
async fn call_page_upgrade_indexes_historical_and_updated_records() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("calls.db");
    let original = old_database(&path, 1003).await;
    insert_history(&original).await;
    sqlx::query(
        "INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
                 VALUES('trace', 'cursor_official', 'completed', 4)",
    )
    .execute(&original)
    .await
    .unwrap();
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let indices: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'index'
        AND name IN ('llm_calls_status_search', 'cursor_official_status_search')",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(indices, 2);
    for search in ["BEFORE", "test-MODEL", "old-conversation", "Cursor:trace"] {
        let page = store
            .call_page(
                1,
                20,
                crate::store::CallFilter {
                    status: Some("completed"),
                    search,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total, 1);
    }
    sqlx::query("UPDATE cursor_run_traces SET model_id = 'new-model' WHERE request_id = 'trace'")
        .execute(store.pool())
        .await
        .unwrap();
    let page = store
        .call_page(
            1,
            20,
            crate::store::CallFilter {
                search: "new-model",
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.calls[0].call_id, "cursor:trace");
    store.close().await;
}

#[tokio::test]
async fn send_state_upgrade_uses_only_positive_response_evidence() {
    use crate::model::SendState;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("send.db");
    let original = old_database(&path, 1002).await;
    insert_history(&original).await;
    sqlx::raw_sql(
        "INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
            request_type, request_url, model_id, display_name, status, created_at_ms,
            request_started_at_ms, request_bytes, http_status, message_count, tool_count, detailed
         ) VALUES
            ('prepared', 'run', 'conv', 0, 'plugin', '', 'plugin', '', 'model', 'model', 'error',
             11, 11, 42, NULL, 1, 0, 0),
            ('response', 'run', 'conv', 1, 'plugin', '', 'plugin', '', 'model', 'model', 'error',
             12, 12, 42, 503, 1, 0, 0);",
    )
    .execute(&original)
    .await
    .unwrap();
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let prepared = store.llm_call("prepared").await.unwrap().unwrap();
    assert_eq!(prepared.request_started_at_ms, Some(11));
    assert_eq!(prepared.send_state, SendState::Unknown);
    for id in ["before", "response"] {
        let call = store.llm_call(id).await.unwrap().unwrap();
        assert_eq!(call.send_state, SendState::ResponseReceived);
    }
    assert!(sqlx::query("UPDATE llm_calls SET send_state = 'assumed'")
        .execute(store.pool())
        .await
        .is_err());
}

#[tokio::test]
async fn first_schema_keeps_disabled_models_requests_and_response_chunks() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("original.db");
    let original = old_database(&path, 1).await;
    sqlx::raw_sql(
        "INSERT INTO provider_endpoints(provider_id, name, provider_type, base_url, api_key, created_at_ms, updated_at_ms)
           VALUES(1, 'Local', 'openai', 'https://example.invalid/v1', '', 1, 2);
         INSERT INTO provider_models(model_hash, provider_id, model_id, display_name, endpoint_type, enabled, created_at_ms, updated_at_ms)
           VALUES ('testhash', 1, 'test-model', 'First', 'openai-responses', 1, 1, 2),
                  ('disabled', 1, 'disabled', 'Second', 'openai-chat', 0, 1, 2);",
    )
    .execute(&original)
    .await
    .unwrap();
    insert_history(&original).await;
    original.close().await;

    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    assert!(store.model("disabled").await.unwrap().is_none());
    let (channels, models) = store.channel_catalog().await.unwrap();
    assert_eq!(channels.len(), 2);
    assert_eq!(models.len(), 1);
    assert!(models[0].is_default);
    assert_eq!(models[0].provider_type, ProviderType::OpenAiResponses);
    let body: Vec<u8> =
        sqlx::query_scalar("SELECT data FROM llm_call_response_chunks WHERE call_id = 'before'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(body, [1, 2, 3]);
    store.close().await;
}

#[tokio::test]
async fn repairs_an_already_upgraded_database_without_overwriting_later_settings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("already.db");
    let original = old_database(&path, 1000).await;
    insert_model(&original).await;
    insert_history(&original).await;
    migrate_to(&original, 1001).await;
    sqlx::raw_sql(
        "INSERT INTO model_channels(channel_id, name, protocol, base_url, api_key, created_at_ms, updated_at_ms)
            VALUES ('manual', 'manual', 'openai-chat', 'https://example.invalid', '', 1, 2);
         INSERT INTO channel_models(model_hash, channel_id, model_id, selected, created_at_ms)
            VALUES ('second', 'manual', 'test-model', 0, 1);",
    ).execute(&original).await.unwrap();
    original.close().await;
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let (channels, models) = store.channel_catalog().await.unwrap();
    assert_eq!(channels.len(), 2);
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].provider_type, ProviderType::OpenAiResponses);
    assert!(models[0].is_default);
    let manual = channels
        .iter()
        .find(|channel| channel.id == "manual")
        .unwrap();
    assert_eq!(manual.protocol, ProviderType::OpenAiChat);
    assert!(!manual.models[0].selected);
    assert_eq!(backups(&path).len(), 1);
    store.close().await;
}

#[tokio::test]
async fn refuses_a_missed_repair_and_an_overwritten_customer_protocol() {
    for edited in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy.db");
        let original = old_database(&path, 1000).await;
        insert_model(&original).await;
        migrate_to(&original, 1001).await;
        let unexpected = if edited {
            sqlx::query("UPDATE model_channels SET updated_at_ms = 12")
                .execute(&original)
                .await
                .unwrap();
            "openai-responses"
        } else {
            "openai-chat"
        };
        sqlx::query(&format!(
            "CREATE TRIGGER unexpected_protocol AFTER INSERT ON _sqlx_migrations
             WHEN NEW.version = 1002 BEGIN UPDATE model_channels SET protocol = '{unexpected}'; END",
        )).execute(&original).await.unwrap();
        let failed = Store::connect(&format!("sqlite://{}", path.display()))
            .await
            .err()
            .unwrap();
        assert!(
            failed.to_string().contains("unexpected channel protocol"),
            "{failed}"
        );
        let state: (i64, String) = sqlx::query_as(
            "SELECT (SELECT MAX(version) FROM _sqlx_migrations), protocol FROM model_channels",
        )
        .fetch_one(&original)
        .await
        .unwrap();
        assert_eq!(state, (1001, "openai-chat".into()));
        original.close().await;
    }
}

#[tokio::test]
async fn migration_error_rolls_back_all_pending_versions_and_leaves_a_restorable_backup() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollback.db");
    let url = format!("sqlite://{}", path.display());
    let original = old_database(&path, 9).await;
    insert_model(&original).await;
    insert_history(&original).await;
    sqlx::query("UPDATE model_configs SET base_url = ''")
        .execute(&original)
        .await
        .unwrap();
    let failed = Store::connect(&url).await.err().unwrap();
    assert!(failed.to_string().contains("rolled back"), "{failed}");
    let files = backups(&path);
    assert_eq!(files.len(), 1);
    let saved = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&files[0])
            .read_only(true),
    )
    .await
    .unwrap();
    for pool in [&original, &saved] {
        let state: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT MAX(version), (SELECT COUNT(*) FROM pragma_table_info('model_configs') WHERE name = 'config_hash'),
             (SELECT COUNT(*) FROM sqlite_master WHERE name = 'model_channels'),
             (SELECT COUNT(*) FROM llm_calls WHERE model_hash = 'testhash') FROM _sqlx_migrations",
        ).fetch_one(pool).await.unwrap();
        assert_eq!(state, (9, 0, 0, 1));
    }
    saved.close().await;
    sqlx::query("UPDATE model_configs SET base_url = 'https://example.invalid'")
        .execute(&original)
        .await
        .unwrap();
    original.close().await;
    let retry = Store::connect(&url).await.unwrap();
    assert_eq!(
        retry.default_model_id().await.unwrap().as_deref(),
        Some("testhash")
    );
    assert_eq!(backups(&path).len(), 2);
    assert!(files[0].is_file());
    retry.close().await;
}

#[tokio::test]
async fn verified_upgrade_backup_restores_to_a_new_database_and_migrates() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source.db");
    let source_url = format!("sqlite://{}", source_path.display());
    let original = old_database(&source_path, 9).await;
    insert_model(&original).await;
    insert_history(&original).await;
    sqlx::query("UPDATE model_configs SET base_url = ''")
        .execute(&original)
        .await
        .unwrap();

    let failed = Store::connect(&source_url).await.err().unwrap();
    assert!(failed.to_string().contains("rolled back"), "{failed}");
    let backup_files = backups(&source_path);
    assert_eq!(backup_files.len(), 1);

    let restored_path = directory.path().join("restored.db");
    std::fs::copy(&backup_files[0], &restored_path).unwrap();
    let restored_pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&restored_path)
            .foreign_keys(true),
    )
    .await
    .unwrap();
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&restored_pool)
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
    let legacy_state: (i64, i64, i64) = sqlx::query_as(
        "SELECT MAX(version), (SELECT COUNT(*) FROM model_configs WHERE model_hash = 'testhash'),
         (SELECT COUNT(*) FROM llm_calls WHERE call_id = 'before') FROM _sqlx_migrations",
    )
    .fetch_one(&restored_pool)
    .await
    .unwrap();
    assert_eq!(legacy_state, (9, 1, 1));
    sqlx::query("UPDATE model_configs SET base_url = 'https://example.invalid/v1' WHERE model_hash = 'testhash'")
        .execute(&restored_pool)
        .await
        .unwrap();
    restored_pool.close().await;

    let restored = Store::connect(&format!("sqlite://{}", restored_path.display()))
        .await
        .unwrap();
    let latest_version = super::ALL_MIGRATIONS.iter().last().unwrap().version;
    let actual_version: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(restored.pool())
        .await
        .unwrap();
    assert_eq!(actual_version, latest_version);
    assert_eq!(
        restored.default_model_id().await.unwrap().as_deref(),
        Some("testhash")
    );
    let model = restored.model("testhash").await.unwrap().unwrap();
    assert_eq!(model.base_url, "https://example.invalid/v1");
    let history: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM llm_calls WHERE call_id = 'before'),
         (SELECT COUNT(*) FROM llm_call_requests WHERE call_id = 'before'),
         (SELECT COUNT(*) FROM llm_call_response_chunks WHERE call_id = 'before')",
    )
    .fetch_one(restored.pool())
    .await
    .unwrap();
    assert_eq!(history, (1, 1, 1));
    let foreign_key_violations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pragma_foreign_key_check")
            .fetch_one(restored.pool())
            .await
            .unwrap();
    assert_eq!(foreign_key_violations, 0);
    restored.close().await;
    original.close().await;
}

#[tokio::test]
async fn detects_same_count_changes_before_commit_and_preserves_the_old_version() {
    for (update, table) in [
        ("UPDATE llm_calls SET model_hash = 'other'", "llm_calls"),
        (
            "UPDATE llm_call_response_chunks SET data = x'000000'",
            "llm_call_response_chunks",
        ),
        (
            "UPDATE service_settings SET value_json = 'null' WHERE setting_key = 'default_model'",
            "service_settings",
        ),
        (
            "UPDATE model_channels SET protocol = 'openai-chat'",
            "protocol",
        ),
        (
            "UPDATE model_configs SET display_name = 'Changed'",
            "model_configs",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("damaged.db");
        let original = old_database(&path, 1000).await;
        insert_model(&original).await;
        insert_history(&original).await;
        sqlx::query(&format!(
            "CREATE TRIGGER simulate_upgrade_damage AFTER INSERT ON _sqlx_migrations
            WHEN NEW.version = 1002 BEGIN {update}; END",
        ))
        .execute(&original)
        .await
        .unwrap();
        let failed = Store::connect(&format!("sqlite://{}", path.display()))
            .await
            .err()
            .unwrap();
        assert!(failed.to_string().contains(table), "{failed}");
        assert!(failed.to_string().contains("rolled back"), "{failed}");
        let state: (i64, String, String, Vec<u8>) = sqlx::query_as(
            "SELECT (SELECT MAX(version) FROM _sqlx_migrations), model_hash,
             (SELECT value_json FROM service_settings WHERE setting_key='default_model'), data
             FROM llm_calls JOIN llm_call_response_chunks USING(call_id)",
        )
        .fetch_one(&original)
        .await
        .unwrap();
        assert_eq!(
            state,
            (
                1000,
                "testhash".into(),
                "\"testhash\"".into(),
                vec![1, 2, 3]
            )
        );
        assert_eq!(backups(&path).len(), 1);
        original.close().await;
    }
}

#[tokio::test]
async fn backup_failure_never_starts_the_upgrade() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("no-backup.db");
    let original = old_database(&path, 1000).await;
    insert_model(&original).await;
    let blocked = sidecar_path(&path, ".backups");
    std::fs::write(&blocked, b"occupied").unwrap();
    let error = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("backup"), "{error}");
    assert_eq!(std::fs::read(&blocked).unwrap(), b"occupied");
    let version: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&original)
        .await
        .unwrap();
    assert_eq!(version, 1000);
    original.close().await;
}

#[tokio::test]
async fn fresh_install_lock_and_missing_database_are_distinct() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fresh.db");
    let url = format!("sqlite://{}", path.display());
    let store = Store::connect(&url).await.unwrap();
    assert!(!sidecar_path(&path, ".backups").exists());
    let client = store.clone();
    drop(store);
    assert!(Store::connect(&url).await.is_err());
    client.close().await;
    let store = Store::connect(&url).await.unwrap();
    store.close().await;
    std::fs::rename(&path, directory.path().join("moved.db")).unwrap();
    assert!(Store::connect(&url).await.is_err());
    assert!(!path.exists());
    for suffix in ["-wal", "-shm", "-journal", ".backups"] {
        let missing = directory.path().join(format!("orphan{suffix}.db"));
        std::fs::write(sidecar_path(&missing, suffix), b"existing").unwrap();
        assert!(Store::connect(&format!("sqlite://{}", missing.display()))
            .await
            .is_err());
        assert!(!missing.exists());
        assert_eq!(
            std::fs::read(sidecar_path(&missing, suffix)).unwrap(),
            b"existing"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn database_alias_cannot_interrupt_the_running_instance() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("active.db");
    let alias = directory.path().join("alias.db");
    let url = format!("sqlite://{}", path.display());
    let store = Store::connect(&url).await.unwrap();
    sqlx::query(
        "INSERT INTO cursor_run_traces (
             request_id, route, status, detail_status, received_at_ms,
             request_bytes, response_bytes, response_event_count
         ) VALUES ('active', 'cursor_official', 'running', 'recording', 100, 0, 0, 0)",
    )
    .execute(store.pool())
    .await
    .unwrap();

    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let duplicate = Store::connect(&format!("sqlite://{}", alias.display())).await;
    let active = store.cursor_trace("active").await.unwrap().unwrap();
    assert_eq!(active.status, "running");
    assert_eq!(active.detail_status, "recording");
    assert!(duplicate.is_err());
    assert!(!sidecar_path(&alias, ".lock").exists());
    store.close().await;

    let reopened = Store::connect(&url).await.unwrap();
    let previous = reopened.cursor_trace("active").await.unwrap().unwrap();
    assert_eq!(previous.status, "interrupted");
    assert_eq!(previous.detail_status, "incomplete");
    reopened.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_linked_database_and_lock_files_before_opening_sqlite() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("original.db");
    let original = old_database(&path, 1000).await;
    original.close().await;
    let alias = directory.path().join("duplicate.db");
    std::fs::hard_link(&path, &alias).unwrap();
    for database in [&path, &alias] {
        let error = Store::connect(&format!("sqlite://{}", database.display()))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("hard links"), "{error}");
        assert!(!sidecar_path(database, ".lock").exists());
        assert!(!sidecar_path(database, ".backups").exists());
    }

    let new_path = directory.path().join("fresh.db");
    std::os::unix::fs::symlink(&path, sidecar_path(&new_path, ".lock")).unwrap();
    let error = Store::connect(&format!("sqlite://{}", new_path.display()))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("symbolic links"), "{error}");
    assert!(!new_path.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn dangling_sidecar_link_prevents_silent_reinitialization() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.db");
    let target = directory.path().join("missing-wal");
    let wal = sidecar_path(&missing, "-wal");
    std::os::unix::fs::symlink(&target, &wal).unwrap();
    let error = Store::connect(&format!("sqlite://{}", missing.display()))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("database is missing"), "{error}");
    assert!(!missing.exists());
    assert!(!target.exists());
    assert_eq!(std::fs::read_link(wal).unwrap(), target);
}

#[test]
fn only_explicit_memory_databases_skip_the_instance_lock() {
    use std::str::FromStr;

    let prepare = |url: &str| {
        let options = SqliteConnectOptions::from_str(url).unwrap();
        super::prepare(options.get_filename(), url, true)
    };
    for url in [
        "sqlite::memory:",
        "sqlite://:memory:",
        "sqlite://?mode=memory",
    ] {
        let prepared = prepare(url).unwrap();
        assert!(prepared.lock.is_none() && !prepared.file_backed && prepared.create);
    }
    for url in [
        "sqlite://",
        "sqlite://file:active.db",
        "sqlite://%3Amemory%3A",
    ] {
        assert!(prepare(url).is_err());
    }
}

#[tokio::test]
async fn desktop_will_not_migrate_a_running_previous_installation() {
    use crate::app::DesktopGateway;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("example %20 # home");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("cursor-byok.db");
    let original = old_database(&path, 1000).await;
    insert_model(&original).await;
    insert_history(&original).await;
    original.close().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(root.join("desktop-instance.port"), port.to_string()).unwrap();
    let open = || DesktopGateway::open(&root, "test".into(), Default::default());
    assert!(open().await.is_err());
    assert!(!sidecar_path(&path, ".backups").exists());
    drop(listener);
    let gateway = open().await.unwrap();
    assert_eq!(
        gateway
            .control()
            .statistics_storage()
            .await
            .unwrap()
            .call_count,
        1
    );
    let (_, models) = gateway.control().channel_catalog().await.unwrap();
    assert_eq!(models.len(), 1);
    assert!(models[0].is_default);
    assert_eq!(models[0].provider_type, ProviderType::OpenAiResponses);
    assert!(open().await.is_err());
    gateway.close().await;
    let second = open().await.unwrap();
    assert_eq!(backups(&path).len(), 1);
    second.close().await;
}

#[tokio::test]
async fn rejects_history_gaps_unknown_databases_and_invalid_checksums_before_backup() {
    for problem in [
        "DELETE FROM _sqlx_migrations WHERE version = 8",
        "UPDATE _sqlx_migrations SET checksum = x'0102' WHERE version = 1000",
        "UPDATE _sqlx_migrations SET success = 0 WHERE version = 1000",
        "UPDATE _sqlx_migrations SET version = 9999 WHERE version = 1000",
        "DROP TABLE _sqlx_migrations",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("invalid.db");
        let original = old_database(&path, 1000).await;
        insert_model(&original).await;
        sqlx::query(problem).execute(&original).await.unwrap();
        assert!(Store::connect(&format!("sqlite://{}", path.display()))
            .await
            .is_err());
        assert!(!sidecar_path(&path, ".backups").exists());
        let names: Vec<String> = sqlx::query_scalar("SELECT model_hash FROM model_configs")
            .fetch_all(&original)
            .await
            .unwrap();
        assert_eq!(names, ["testhash"]);
        original.close().await;
    }
}
