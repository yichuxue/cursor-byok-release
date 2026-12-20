use std::{borrow::Cow, fs, path::Path};

use sqlx::{
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    Connection, SqliteConnection,
};

use super::{sidecar_path, ALL_MIGRATIONS};
use crate::{
    store::{
        credentials::{keyfile::KEY_FILE_NAME, CredentialStore},
        Credentials, Store,
    },
    Error,
};

async fn legacy(directory: &Path) -> SqliteConnection {
    let mut connection = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(directory.join("legacy.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal),
    )
    .await
    .unwrap();
    Migrator {
        migrations: Cow::Owned(
            ALL_MIGRATIONS
                .iter()
                .take_while(|entry| entry.version <= 1015)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run_direct(&mut connection)
    .await
    .unwrap();
    connection
}

fn url(root: &Path) -> String {
    format!("sqlite://{}", root.join("legacy.db").display())
}

async fn insert_setting(connection: &mut SqliteConnection, name: &str, raw: &str) {
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, 7)",
    )
    .bind(name)
    .bind(raw)
    .execute(connection)
    .await
    .unwrap();
}

async fn assert_rollback(root: &Path, expected: &[(&str, &str)]) {
    let database = root.join("legacy.db");
    let backups: Vec<_> = fs::read_dir(sidecar_path(&database, ".backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].extension().unwrap(), "db");
    for path in [&database, &backups[0]] {
        let mut connection = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(path)
                .read_only(true)
                .immutable(path != &database),
        )
        .await
        .unwrap();
        let state: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT MAX(version),
                (SELECT COUNT(*) FROM pragma_table_info('model_configs') WHERE name = 'api_key'),
                (SELECT COUNT(*) FROM pragma_table_info('model_channels') WHERE name = 'credential_ref'),
                (SELECT COUNT(*) FROM sqlite_schema WHERE name = 'channel_grants')
             FROM _sqlx_migrations",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();
        assert_eq!(state, (1015, 1, 0, 0));
        for (name, raw) in expected {
            let preserved: bool = sqlx::query_scalar(
                "SELECT value_json = ? AND updated_at_ms = 7 FROM service_settings WHERE setting_key = ?",
            )
            .bind(*raw)
            .bind(*name)
            .fetch_one(&mut connection)
            .await
            .unwrap();
            assert!(preserved);
        }
        super::verify::integrity(&mut connection).await.unwrap();
        connection.close().await.unwrap();
    }
}

#[tokio::test]
async fn encrypted_sqlite_shares_only_matching_members_and_reopen_does_not_reprovision() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut connection = legacy(root).await;
    sqlx::raw_sql(
        "INSERT INTO model_channels(channel_id, name, protocol, base_url, api_key, created_at_ms, updated_at_ms)
         VALUES ('one', 'One', 'openai-chat', 'https://same.invalid', 'same-sample', 1, 2),
                ('two', 'Two', 'openai-chat', 'https://same.invalid', 'same-sample', 1, 2);
         INSERT INTO channel_models(model_hash, channel_id, model_id, selected, created_at_ms)
         VALUES ('first', 'one', 'first', 1, 1), ('second', 'one', 'second', 0, 1),
                ('third', 'two', 'third', 1, 1), ('relocated', 'one', 'relocated', 1, 1),
                ('changed', 'one', 'changed', 1, 1);
         INSERT INTO model_configs(model_hash, display_name, model_id, model_type, openai_endpoint,
             base_url, api_key, tooltip_data, created_at_ms, updated_at_ms)
         SELECT model_hash, model_id, model_id, 'openai', '/v1/chat/completions',
             CASE WHEN model_hash = 'relocated' THEN 'https://old.invalid' ELSE 'https://same.invalid' END,
             CASE WHEN model_hash = 'changed' THEN 'other-sample' ELSE 'same-sample' END, '', 1, 2
         FROM channel_models;",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    insert_setting(&mut connection, "default_model", r#""third""#).await;
    connection.close().await.unwrap();
    let database = url(root);
    let initial = Store::connect(&database).await.unwrap();
    initial.close().await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(root.join(KEY_FILE_NAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(mode, 0o600);
    }
    let mut first_read = None;
    for _restart in 0..2 {
        let store = Store::connect(&database).await.unwrap();
        let references: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT model_hash, model.credential_ref, source.credential_ref
             FROM model_configs AS model JOIN channel_models USING(model_hash)
             JOIN channel_grants AS source USING(channel_id) ORDER BY model_hash",
        )
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert_eq!(references.len(), 5);
        let mut distinct = std::collections::HashSet::new();
        for (id, model_ref, channel_ref) in &references {
            assert_eq!(
                model_ref == channel_ref,
                !matches!(id.as_str(), "relocated" | "changed")
            );
            distinct.insert(model_ref);
            distinct.insert(channel_ref);
            let expected = if id == "changed" {
                "other-sample"
            } else {
                "same-sample"
            };
            assert!(store.credentials.read(model_ref).await.unwrap().as_str() == expected);
            assert!(store.credentials.read(channel_ref).await.unwrap().as_str() == "same-sample");
        }
        assert_eq!(distinct.len(), 4);
        assert_eq!(store.credentials.count().await, 4);
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some("third")
        );
        assert!(store.model("second").await.unwrap().is_none());
        if let Some(expected) = &first_read {
            assert!(&references == expected);
        } else {
            first_read = Some(references);
        }
        store.close().await;
    }
}

#[tokio::test]
async fn empty_credentials_upgrade_without_authorization_or_available_backend() {
    let directory = tempfile::tempdir().unwrap();
    let mut connection = legacy(directory.path()).await;
    sqlx::raw_sql(
        "INSERT INTO model_channels(channel_id, name, protocol, base_url, api_key, created_at_ms, updated_at_ms)
         VALUES ('empty', 'Local', 'openai-chat', 'http://127.0.0.1:4000', '', 1, 2);
         INSERT INTO model_configs(model_hash, display_name, model_id, model_type, openai_endpoint,
             base_url, api_key, tooltip_data, created_at_ms, updated_at_ms)
         VALUES ('local', 'Local', 'local', 'openai', '/v1/chat/completions',
             'http://127.0.0.1:4000', '', '', 1, 2);",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    insert_setting(
        &mut connection,
        "external_api",
        r#"{"enabled":false,"api_key":"","extra":7}"#,
    )
    .await;
    insert_setting(
        &mut connection,
        "outbound_proxy",
        r#"{"mode":"default","address":"","auth_enabled":false,"username":"","password":""}"#,
    )
    .await;
    connection.close().await.unwrap();
    let store = Store::connect_with_credentials(&url(directory.path()), Credentials::unavailable())
        .await
        .unwrap();
    let empty: bool = sqlx::query_scalar(
        "SELECT (SELECT credential_ref = '' FROM model_configs)
            AND EXISTS(SELECT 1 FROM model_channels WHERE channel_id = 'empty')
            AND NOT EXISTS(SELECT 1 FROM channel_grants)
            AND (SELECT COUNT(*) = 2 FROM service_settings
                 WHERE setting_key IN ('external_api', 'outbound_proxy')
                   AND json_extract(value_json, '$.credential_ref') = '')
            AND (SELECT json_extract(value_json, '$.extra') = 7 FROM service_settings WHERE setting_key = 'external_api')",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(empty);
    assert!(store
        .external_api_settings()
        .await
        .unwrap()
        .api_key
        .is_empty());
    assert!(store
        .proxy_settings_secret()
        .await
        .unwrap()
        .password
        .is_empty());
    store.close().await;
}

#[tokio::test]
async fn duplicate_or_conflicting_setting_fields_preserve_the_exact_original_json() {
    for (name, raw) in [
        (
            "external_api",
            r#"{"enabled":false,"api_key":"sample","api_key":""}"#,
        ),
        (
            "external_api",
            r#"{"enabled":false,"enabled":true,"api_key":"sample"}"#,
        ),
        (
            "external_api",
            r#"{"enabled":true,"api_key":"sample","credential_ref":""}"#,
        ),
        (
            "outbound_proxy",
            r#"{"mode":"default","address":"","auth_enabled":true,"username":"","password":"sample","password":""}"#,
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut connection = legacy(directory.path()).await;
        insert_setting(&mut connection, name, raw).await;
        connection.close().await.unwrap();
        let database = url(directory.path());
        let error = Store::connect(&database).await.err().unwrap();
        assert!(matches!(error, Error::CredentialsUnavailable), "{error}");
        assert_rollback(directory.path(), &[(name, raw)]).await;
    }
}

#[tokio::test]
async fn unavailable_protection_rolls_back_then_retry_upgrades_and_marks_interrupted() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut connection = legacy(root).await;
    let external = r#"{"enabled":true,"api_key":"temporary-sample"}"#;
    insert_setting(&mut connection, "external_api", external).await;
    sqlx::query(
        "INSERT INTO cursor_run_traces(request_id, route, status, detail_status, received_at_ms,
             request_bytes, response_bytes, response_event_count)
         VALUES ('live', 'cursor_official', 'running', 'recording', 1, 0, 0, 0)",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    connection.close().await.unwrap();
    let database = url(root);
    assert!(matches!(
        Store::connect_with_credentials(&database, Credentials::unavailable()).await,
        Err(Error::CredentialsUnavailable)
    ));
    assert_rollback(root, &[("external_api", external)]).await;
    let mut connection = SqliteConnection::connect(&database).await.unwrap();
    let untouched: bool = sqlx::query_scalar(
        "SELECT status = 'running' AND detail_status = 'recording' FROM cursor_run_traces WHERE request_id = 'live'",
    )
    .fetch_one(&mut connection)
    .await
    .unwrap();
    assert!(untouched);
    connection.close().await.unwrap();
    let upgraded = Store::connect(&database).await.unwrap();
    assert!(upgraded.external_api_settings().await.unwrap().api_key == "temporary-sample");
    assert_eq!(
        upgraded.cursor_trace("live").await.unwrap().unwrap().status,
        "interrupted"
    );
    upgraded.close().await;
    let unavailable = Store::connect_with_credentials(&database, Credentials::unavailable())
        .await
        .unwrap();
    assert!(matches!(
        unavailable.external_api_settings().await,
        Err(Error::CredentialsUnavailable)
    ));
    unavailable.close().await;
    let recovered = Store::connect(&database).await.unwrap();
    assert!(recovered.external_api_settings().await.unwrap().api_key == "temporary-sample");
    recovered.close().await;
}

#[tokio::test]
async fn staged_grants_reject_missing_extra_or_unintentionally_shared_references() {
    let directory = tempfile::tempdir().unwrap();
    let mut connection = legacy(directory.path()).await;
    sqlx::raw_sql(
        "INSERT INTO model_channels(channel_id, name, protocol, base_url, api_key, created_at_ms, updated_at_ms)
         VALUES ('one', 'One', 'openai-chat', 'https://one.invalid', 'same-fixture', 1, 2),
                ('two', 'Two', 'openai-chat', 'https://two.invalid', 'same-fixture', 1, 2);",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let credentials = CredentialStore::ephemeral(pool.clone());
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let backup = super::backup::create(&mut transaction, 1015)
        .await
        .unwrap()
        .unwrap();
    let (history, applied) = super::validated_history(&mut transaction, false)
        .await
        .unwrap();
    let mut assignments = super::credentials::Assignments::default();
    super::apply_pending(
        &mut transaction,
        &history,
        applied.len(),
        &mut assignments,
        &credentials,
    )
    .await
    .unwrap();
    super::verify::attach(&mut transaction, &backup)
        .await
        .unwrap();
    for damage in [
        "UPDATE channel_grants SET credential_ref = (SELECT credential_ref FROM channel_grants WHERE channel_id = 'one') WHERE channel_id = 'two'",
        "DELETE FROM channel_grants WHERE channel_id = 'two'",
        "INSERT INTO channel_grants(channel_id, credential_ref) SELECT 'two', credential_ref FROM channel_grants WHERE channel_id = 'one'",
    ] {
        let mut changed = transaction.begin().await.unwrap();
        sqlx::query(damage).execute(&mut *changed).await.unwrap();
        super::verify::upgrade(&mut changed, 1015).await.unwrap();
        assert!(matches!(
            super::credentials::verify(&mut changed, 1015, &assignments, &credentials).await,
            Err(Error::CredentialsUnavailable)
        ));
        changed.rollback().await.unwrap();
    }
    transaction.rollback().await.unwrap();
    connection.close().await.unwrap();
    assert_rollback(directory.path(), &[]).await;
}

#[tokio::test]
async fn post_migration_reference_or_metadata_damage_rolls_back_every_original_setting() {
    for (damage, wrong_metadata) in [
        ("json_set(value_json, '$.credential_ref', '00000000-0000-4000-8000-000000000000')", false),
        ("json_set(value_json, '$.credential_ref', (SELECT json_extract(value_json, '$.credential_ref') FROM service_settings WHERE setting_key = 'outbound_proxy'))", false),
        ("json_set(value_json, '$.scope', 'changed')", true),
        (r#"'{"scope":"changed",' || substr(value_json, 2)"#, false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut connection = legacy(directory.path()).await;
        let settings = [
            ("external_api", r#"{"enabled":true,"api_key":"first-sample","scope":"local"}"#),
            ("outbound_proxy", r#"{"mode":"custom","address":"https://proxy.invalid","auth_enabled":true,"username":"local","password":"second-sample"}"#),
        ];
        for (name, raw) in settings {
            insert_setting(&mut connection, name, raw).await;
        }
        sqlx::query(&format!(
            "CREATE TRIGGER alter_staged_settings AFTER INSERT ON _sqlx_migrations
             WHEN NEW.version = 1016 BEGIN
             UPDATE service_settings SET value_json = {damage} WHERE setting_key = 'external_api'; END"
        ))
        .execute(&mut connection)
        .await
        .unwrap();
        connection.close().await.unwrap();
        let error = Store::connect(&url(directory.path())).await.err().unwrap();
        if wrong_metadata {
            assert!(error.to_string().contains("changed a protected setting"));
        } else {
            assert!(matches!(error, Error::CredentialsUnavailable));
        }
        assert!(!error.to_string().contains("sample"));
        assert_rollback(directory.path(), &settings).await;
    }
}

async fn legacy_v1000(directory: &Path) -> SqliteConnection {
    let mut connection = SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(directory.join("legacy.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal),
    )
    .await
    .unwrap();
    Migrator {
        migrations: Cow::Owned(
            ALL_MIGRATIONS
                .iter()
                .take_while(|entry| entry.version <= 1000)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run_direct(&mut connection)
    .await
    .unwrap();
    connection
}

#[tokio::test]
async fn v1000_real_v203_outbound_proxy_shapes_upgrade_cleanly_to_latest() {
    use crate::store::ProxyMode;

    let cases = [
        (
            "default_with_leftover_draft_address",
            r#"{"mode":"default","address":"127.0.0.1:7890","auth_enabled":false,"username":"","password":""}"#,
            ProxyMode::Default,
            "",
            false,
            "",
            "",
            false,
        ),
        (
            "system_with_auth_and_untrimmed_password",
            r#"{"mode":"system","address":"http://127.0.0.1:7890","auth_enabled":true,"username":" alice ","password":"  system-secret  "}"#,
            ProxyMode::Default,
            "http://127.0.0.1:7890",
            true,
            "alice",
            "",
            true,
        ),
        (
            "system_with_disabled_auth_and_stale_password",
            r#"{"mode":"system","address":"http://user:leak@127.0.0.1:7890/p?q=1#f","auth_enabled":false,"username":"","password":"  stale-pass  "}"#,
            ProxyMode::Default,
            "http://127.0.0.1:7890",
            false,
            "",
            "",
            false,
        ),
        (
            "custom_with_embedded_userinfo_and_path_query_fragment",
            r#"{"mode":"custom","address":"http://alice:embed%40pass@proxy.invalid:8080/path?q=1#frag","auth_enabled":false,"username":"","password":""}"#,
            ProxyMode::Custom,
            "http://proxy.invalid:8080",
            true,
            "alice",
            "embed@pass",
            true,
        ),
        (
            "custom_with_path_and_untrimmed_password",
            r#"{"mode":"custom","address":"socks5h://proxy.invalid:1080/sub?x=1#y","auth_enabled":true,"username":"bob","password":"  trimmed-pass\n"}"#,
            ProxyMode::Custom,
            "socks5h://proxy.invalid:1080",
            true,
            "bob",
            "trimmed-pass",
            true,
        ),
    ];

    for (
        label,
        raw,
        expected_mode,
        expected_address,
        expected_auth,
        expected_user,
        expected_runtime_password,
        expected_has_password,
    ) in cases
    {
        let directory = tempfile::tempdir().unwrap();
        let mut connection = legacy_v1000(directory.path()).await;
        sqlx::query(
            "INSERT INTO model_configs(
                model_hash, display_name, model_type, base_url, api_key, tooltip_data,
                model_id, openai_endpoint, created_at_ms, updated_at_ms
             ) VALUES ('m1', 'Model', 'openai', 'https://provider.invalid/v1', 'model-key', '',
                       'gpt-test', '/v1/chat/completions', 1, 2)",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        insert_setting(&mut connection, "outbound_proxy", raw).await;
        connection.close().await.unwrap();

        let store = Store::connect(&url(directory.path()))
            .await
            .unwrap_or_else(|err| panic!("case {label} failed upgrade: {err}"));

        let view = store.proxy_settings().await.unwrap();
        assert_eq!(view.mode, expected_mode, "{label}");
        assert_eq!(view.address, expected_address, "{label}");
        assert_eq!(view.auth_enabled, expected_auth, "{label}");
        assert_eq!(view.username, expected_user, "{label}");
        assert_eq!(view.has_password, expected_has_password, "{label}");

        let secret = store.proxy_settings_secret().await.unwrap();
        assert_eq!(secret.password, expected_runtime_password, "{label}");

        let stored_json: String = sqlx::query_scalar(
            "SELECT value_json FROM service_settings WHERE setting_key = 'outbound_proxy'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert!(!stored_json.contains("password"), "{label}: {stored_json}");
        assert!(!stored_json.contains('@'), "{label}: {stored_json}");
        assert!(!stored_json.contains("leak"), "{label}: {stored_json}");
        assert!(!stored_json.contains("embed"), "{label}: {stored_json}");
        store.close().await;
    }
}

#[tokio::test]
async fn rolled_back_credential_migration_deletes_all_newly_created_credentials() {
    let directory = tempfile::tempdir().unwrap();
    let mut connection = legacy(directory.path()).await;
    sqlx::raw_sql(
        "INSERT INTO model_channels(channel_id, name, protocol, base_url, api_key, created_at_ms, updated_at_ms)
         VALUES ('ch1', 'One', 'openai-chat', 'https://one.invalid', 'channel-secret', 1, 2);
         INSERT INTO model_configs(model_hash, display_name, model_id, model_type, openai_endpoint,
             base_url, api_key, tooltip_data, created_at_ms, updated_at_ms)
         VALUES ('m1', 'M1', 'm1', 'openai', '/v1/chat/completions',
             'https://two.invalid', 'model-secret', '', 1, 2);
         CREATE TRIGGER fail_after_staging AFTER INSERT ON _sqlx_migrations
         WHEN NEW.version = 1016 BEGIN
             SELECT RAISE(ABORT, 'simulated failure after staging credentials');
         END;",
    )
    .execute(&mut connection)
    .await
    .unwrap();
    insert_setting(
        &mut connection,
        "external_api",
        r#"{"enabled":true,"api_key":"external-secret-value"}"#,
    )
    .await;
    connection.close().await.unwrap();

    let error = Store::connect(&url(directory.path())).await.err().unwrap();
    assert!(error.to_string().contains("rolled back"), "{error}");
    assert!(
        !directory.path().join(KEY_FILE_NAME).exists(),
        "rollback must remove newly created keyfile"
    );
    let mut reopened = SqliteConnection::connect(&url(directory.path()))
        .await
        .unwrap();
    let credentials_table_exists: i64 = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'credentials')",
    )
    .fetch_one(&mut reopened)
    .await
    .unwrap();
    assert_eq!(
        credentials_table_exists, 0,
        "rollback must revert staged encrypted credentials atomically"
    );
    reopened.close().await.unwrap();
}
