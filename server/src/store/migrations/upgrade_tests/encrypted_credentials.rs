use std::{collections::BTreeMap, fs, path::Path};

use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};

use super::{backups, old_database, sidecar_path, table_snapshot};
use crate::{
    model::{ChannelInput, ProviderType},
    store::{credentials::keyfile::KEY_FILE_NAME, Store},
    Error,
};

async fn insert_channel_and_grant(pool: &SqlitePool) {
    sqlx::raw_sql(
        r#"INSERT INTO model_channels(channel_id, name, protocol, base_url, use_full_url, created_at_ms, updated_at_ms)
           VALUES ('ch-1', 'Primary', 'openai-chat', 'https://provider.invalid/v1', 0, 1, 2);
           INSERT INTO channel_grants(channel_id, label, credential_ref, status)
           VALUES ('ch-1', '', '00000000-0000-4000-8000-000000000001', 'enabled');
           INSERT INTO channel_models(model_hash, channel_id, model_id, selected, sort_order, created_at_ms, selection_generation)
           VALUES ('ch_selected', 'ch-1', 'model-a', 1, 1, 1, 0);"#,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn snapshots(pool: &SqlitePool) -> Vec<String> {
    let mut result = Vec::new();
    for table in ["model_channels", "channel_grants", "channel_models"] {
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
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1026
            AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'credentials')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(snapshots(&pool).await, expected);
    pool.close().await;
}

#[tokio::test]
async fn upgrade_from_1026_creates_credentials_table_preserves_wal_and_creates_keyfile() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("encrypted.db");
    let original = old_database(&path, 1026).await;
    insert_channel_and_grant(&original).await;
    let expected = snapshots(&original).await;
    assert!(sidecar_path(&path, "-wal").metadata().unwrap().len() > 0);
    let url = format!("sqlite://{}", path.display());
    let store = Store::connect(&url).await.unwrap();
    original.close().await;

    let upgraded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1027 AND success)
            AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'credentials')
            AND (SELECT COUNT(*) FROM credentials) = 0",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(upgraded);
    assert_eq!(snapshots(store.pool()).await, expected);

    // Legacy Keychain credential_ref absent from SQLite credentials fails cleanly,
    // and saving a new key encrypts and stores it in SQLite credentials.
    let binding = store.model_binding("ch_selected").await.unwrap().unwrap();
    assert!(matches!(
        store.model_api_key(&binding).await,
        Err(Error::CredentialsUnavailable)
    ));

    let keyfile = directory.path().join(KEY_FILE_NAME);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&keyfile).unwrap().len(), 32);
        assert_eq!(
            fs::metadata(&keyfile).unwrap().permissions().mode() & 0o7777,
            0o600
        );
    }
    #[cfg(windows)]
    {
        let len = fs::metadata(&keyfile).unwrap().len();
        assert!((1..=4096).contains(&len) && len != 32);
    }

    let (channels, _) = store.channel_catalog().await.unwrap();
    assert!(!channels[0].has_enabled_grant);
    let secret = "sk-rotated-after-1027-upgrade-999888777";
    store
        .save_channel_draft(
            ChannelInput {
                id: Some(channels[0].id.clone()),
                name: channels[0].name.clone(),
                protocol: ProviderType::OpenAiChat,
                base_url: channels[0].base_url.clone(),
                use_full_url: channels[0].use_full_url,
                api_key: secret.into(),
            },
            &["model-a".into()],
            &channels[0].revision,
            &BTreeMap::new(),
        )
        .await
        .unwrap();
    let (refreshed_channels, _) = store.channel_catalog().await.unwrap();
    assert!(refreshed_channels[0].has_enabled_grant);
    let refreshed = store.model_binding("ch_selected").await.unwrap().unwrap();
    assert_eq!(store.model_api_key(&refreshed).await.unwrap(), secret);
    assert_eq!(store.credentials.count().await, 1);

    // Plaintext secret never appears in raw DB or WAL file bytes.
    for candidate in [path.clone(), sidecar_path(&path, "-wal")] {
        if let Ok(bytes) = fs::read(&candidate) {
            assert!(
                !bytes
                    .windows(secret.len())
                    .any(|window| window == secret.as_bytes()),
                "plaintext leaked into {}",
                candidate.display()
            );
        }
    }

    store.close().await;
    let reopened = Store::connect(&url).await.unwrap();
    let persisted = reopened
        .model_binding("ch_selected")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reopened.model_api_key(&persisted).await.unwrap(), secret);
    reopened.close().await;

    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&saved[0], &expected, true).await;
}

#[tokio::test]
async fn fabricated_credentials_during_1027_upgrade_roll_back_cleanly() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fabricated-credentials.db");
    let original = old_database(&path, 1026).await;
    insert_channel_and_grant(&original).await;
    let expected = snapshots(&original).await;
    sqlx::query(
        "CREATE TRIGGER invent_credential AFTER INSERT ON _sqlx_migrations
         WHEN NEW.version = 1027 BEGIN
             INSERT INTO credentials(credential_ref, ciphertext, created_at_ms)
             VALUES ('00000000-0000-4000-8000-000000000001', zeroblob(30), 1);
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
        error.contains("rolled back") && error.contains("credentials"),
        "{error}"
    );
    assert!(!directory.path().join(KEY_FILE_NAME).exists());
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&path, &expected, false).await;
    assert_original(&saved[0], &expected, true).await;
}

#[tokio::test]
async fn fresh_1027_migration_enforces_credentials_table_constraints_and_tamper_detection() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let pool = store.pool();
    let latest: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(latest, 1027);

    // Invalid credential_ref length rejected by CHECK constraint.
    for bad_ref in ["", "too-short", "00000000-0000-4000-8000-0000000000001"] {
        let error = sqlx::query(
            "INSERT INTO credentials(credential_ref, ciphertext, created_at_ms)
             VALUES (?1, zeroblob(30), 1)",
        )
        .bind(bad_ref)
        .execute(pool)
        .await
        .unwrap_err();
        assert!(
            matches!(error, sqlx::Error::Database(error) if error.is_check_violation()),
            "expected CHECK violation for credential_ref {bad_ref:?}"
        );
    }

    // Ciphertext shorter than 30 bytes rejected by CHECK constraint.
    let error = sqlx::query(
        "INSERT INTO credentials(credential_ref, ciphertext, created_at_ms)
         VALUES ('00000000-0000-4000-8000-000000000001', zeroblob(29), 1)",
    )
    .execute(pool)
    .await
    .unwrap_err();
    assert!(matches!(error, sqlx::Error::Database(error) if error.is_check_violation()));

    // Same plaintext encrypted twice produces distinct ciphertexts (fresh random 12-byte nonce).
    let ref_a = store
        .credentials
        .save("identical-secret-value")
        .await
        .unwrap();
    let ref_b = store
        .credentials
        .save("identical-secret-value")
        .await
        .unwrap();
    let blob_a: Vec<u8> =
        sqlx::query_scalar("SELECT ciphertext FROM credentials WHERE credential_ref = ?1")
            .bind(&ref_a)
            .fetch_one(pool)
            .await
            .unwrap();
    let blob_b: Vec<u8> =
        sqlx::query_scalar("SELECT ciphertext FROM credentials WHERE credential_ref = ?1")
            .bind(&ref_b)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_ne!(blob_a, blob_b);
    assert_ne!(&blob_a[1..13], &blob_b[1..13]);

    // Swapping ciphertext between two rows fails AAD authentication.
    sqlx::query("UPDATE credentials SET ciphertext = ?1 WHERE credential_ref = ?2")
        .bind(&blob_b)
        .bind(&ref_a)
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        store.credentials.read(&ref_a).await,
        Err(Error::CredentialsUnavailable)
    ));

    // Flipping any byte fails GCM authentication.
    let mut tampered = blob_b.clone();
    tampered[15] ^= 0x80;
    sqlx::query("UPDATE credentials SET ciphertext = ?1 WHERE credential_ref = ?2")
        .bind(&tampered)
        .bind(&ref_b)
        .execute(pool)
        .await
        .unwrap();
    assert!(matches!(
        store.credentials.read(&ref_b).await,
        Err(Error::CredentialsUnavailable)
    ));

    store.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn tampered_keyfile_blocks_store_connect_without_creating_database() {
    use std::{
        fs::Permissions,
        os::unix::fs::{symlink, PermissionsExt},
    };

    // 1. Insecure permissions (0o644) rejected on connect.
    let directory = tempfile::tempdir().unwrap();
    let db_path = directory.path().join("secure.db");
    let key_path = directory.path().join(KEY_FILE_NAME);
    let url = format!("sqlite://{}", db_path.display());
    fs::write(&key_path, [0x42; 32]).unwrap();
    fs::set_permissions(&key_path, Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        Store::connect(&url).await,
        Err(Error::CredentialsUnavailable)
    ));
    assert!(!db_path.exists());
    assert!(!sidecar_path(&db_path, ".lock").exists());

    // 2. Wrong length rejected on connect.
    fs::write(&key_path, [0x42; 16]).unwrap();
    fs::set_permissions(&key_path, Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(
        Store::connect(&url).await,
        Err(Error::CredentialsUnavailable)
    ));
    assert!(!db_path.exists());

    // 3. Symlink keyfile rejected on connect.
    let decoy = directory.path().join("decoy.key");
    fs::write(&decoy, [0x42; 32]).unwrap();
    fs::set_permissions(&decoy, Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(&key_path).unwrap();
    symlink(&decoy, &key_path).unwrap();
    assert!(matches!(
        Store::connect(&url).await,
        Err(Error::CredentialsUnavailable)
    ));
    assert!(!db_path.exists());

    // 4. Fixing keyfile allows connect cleanly.
    fs::remove_file(&key_path).unwrap();
    let store = Store::connect(&url).await.unwrap();
    assert_eq!(
        fs::metadata(&key_path).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    store.close().await;
}

#[tokio::test]
async fn upgraded_v1026_unbacked_legacy_refs_report_missing_and_yield_default_to_working_channel() {
    use crate::store::{ProxyMode, ProxySettingsInput};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy-unbacked.db");
    let original = old_database(&path, 1026).await;
    insert_channel_and_grant(&original).await;
    sqlx::raw_sql(
        r#"INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
           VALUES ('default_model', '"ch_selected"', 1),
                  ('external_api', '{"enabled":true,"port":18080,"credential_ref":"00000000-0000-4000-8000-000000000002"}', 1),
                  ('outbound_proxy', '{"mode":"custom","address":"http://proxy.invalid:8080","auth_enabled":true,"username":"alice","credential_ref":"00000000-0000-4000-8000-000000000003"}', 1);"#,
    )
    .execute(&original)
    .await
    .unwrap();
    original.close().await;

    // Opening an unmigrated v1026 DB with ?mode=ro must fail cleanly without creating .lock or credential.key.
    let readonly_url = format!("sqlite://{}?mode=ro", path.display());
    let ro_err = Store::connect(&readonly_url).await.err().unwrap();
    assert!(
        ro_err.to_string().contains("pending migrations"),
        "{ro_err}"
    );
    assert!(!sidecar_path(&path, ".lock").exists());
    assert!(!directory.path().join(KEY_FILE_NAME).exists());

    let url = format!("sqlite://{}", path.display());
    let store = Store::connect(&url).await.unwrap();

    // Unbacked legacy Keychain refs must report false for has_enabled_grant, has_api_key, has_password, and public granted.
    let (channels, _) = store.channel_catalog().await.unwrap();
    assert_eq!(channels.len(), 1);
    assert!(!channels[0].has_enabled_grant);
    let (public_models, _) = store.public_models(None).await.unwrap();
    assert_eq!(public_models.len(), 1);
    assert!(!public_models[0].granted);
    assert!(!store.external_api_view().await.unwrap().has_api_key);
    assert!(!store.proxy_settings().await.unwrap().has_password);

    // Retaining the unbacked proxy password in Custom+auth mode must fail closed.
    assert!(matches!(
        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://proxy.invalid:8080".into(),
                auth_enabled: true,
                username: "alice".into(),
                password: None,
            })
            .await,
        Err(Error::CredentialsUnavailable)
    ));

    // Creating a new backed channel makes reconcile_default_model prefer it over the unbacked legacy default.
    store
        .save_channel(
            ChannelInput {
                id: None,
                name: "Working".into(),
                protocol: ProviderType::OpenAiChat,
                base_url: "https://working.invalid/v1".into(),
                use_full_url: false,
                api_key: "sk-working-backed-secret".into(),
            },
            &["working-model".into()],
        )
        .await
        .unwrap();
    let working_hash = store
        .model_summaries()
        .await
        .unwrap()
        .into_iter()
        .find(|model| model.model_id == "working-model")
        .unwrap()
        .model_hash;
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(working_hash.as_str())
    );

    // Even if default_model is explicitly pointed back at the unbacked legacy model, reconciliation restores the backed one.
    store
        .set_default_model_id(Some("ch_selected"))
        .await
        .unwrap();
    store.reconcile_default_model().await.unwrap();
    assert_eq!(
        store.default_model_id().await.unwrap().as_deref(),
        Some(working_hash.as_str())
    );
    store.close().await;
}
