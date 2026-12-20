use serde_json::{json, Value};

use super::{
    ExternalApiSettings, ExternalApiView, ProxyMode, ProxySettingsInput, Store,
    EXTERNAL_API_SETTINGS_KEY, PROXY_SETTINGS_KEY,
};
use crate::Error;

async fn database() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("settings.db").display()
    );
    let store = Store::connect(&url).await.unwrap();
    (directory, store)
}

async fn row(store: &Store, key: &str) -> Value {
    let data: String =
        sqlx::query_scalar("SELECT value_json FROM service_settings WHERE setting_key = ?")
            .bind(key)
            .fetch_one(store.pool())
            .await
            .unwrap();
    serde_json::from_str(&data).unwrap()
}

async fn inject(store: &Store, key: &str, data: Value) {
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, 0)
         ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json",
    )
    .bind(key)
    .bind(data.to_string())
    .execute(store.pool())
    .await
    .unwrap();
}

fn proxy() -> ProxySettingsInput {
    ProxySettingsInput {
        mode: ProxyMode::Custom,
        address: "socks5h://proxy.invalid:1080".into(),
        auth_enabled: true,
        username: "first".into(),
        password: Some(uuid::Uuid::new_v4().to_string()),
    }
}

#[tokio::test]
async fn settings_persist_only_references_and_do_not_create_credentials_for_empty_values() {
    let (_directory, store) = database().await;
    store
        .set_external_api_settings(ExternalApiSettings::default())
        .await
        .unwrap();
    assert_eq!(
        row(&store, EXTERNAL_API_SETTINGS_KEY).await["credential_ref"],
        ""
    );
    let external = ExternalApiSettings {
        enabled: true,
        port: 18080,
        api_key: uuid::Uuid::new_v4().to_string(),
    };
    let proxy = proxy();
    store
        .set_external_api_settings(external.clone())
        .await
        .unwrap();
    store.set_proxy_settings(proxy.clone()).await.unwrap();
    for key in [EXTERNAL_API_SETTINGS_KEY, PROXY_SETTINGS_KEY] {
        let stored = row(&store, key).await;
        assert!(stored.get("api_key").is_none());
        assert!(stored.get("password").is_none());
        let reference = stored["credential_ref"].as_str().unwrap();
        assert!(uuid::Uuid::parse_str(reference).is_ok());
        assert!(!stored.to_string().contains(&external.api_key));
        assert!(!stored
            .to_string()
            .contains(proxy.password.as_deref().unwrap()));
    }
    let external_ref = row(&store, EXTERNAL_API_SETTINGS_KEY).await["credential_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(store.external_api_settings().await.unwrap(), external);
    assert!(Some(store.proxy_settings_secret().await.unwrap().password) == proxy.password);
    let disabled = store
        .set_external_api_settings(ExternalApiSettings {
            enabled: false,
            port: 19090,
            api_key: String::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        disabled,
        ExternalApiView {
            enabled: false,
            port: 19090,
            has_api_key: true,
        }
    );
    let view = store
        .set_proxy_settings(ProxySettingsInput {
            auth_enabled: false,
            ..proxy
        })
        .await
        .unwrap();
    assert!(!view.has_password);
    assert!(store
        .proxy_settings_secret()
        .await
        .unwrap()
        .password
        .is_empty());
    assert_eq!(
        store.external_api_settings().await.unwrap(),
        ExternalApiSettings {
            enabled: false,
            port: 19090,
            api_key: String::new(),
        }
    );
    assert_eq!(
        row(&store, EXTERNAL_API_SETTINGS_KEY).await["credential_ref"],
        external_ref
    );
    assert_eq!(row(&store, PROXY_SETTINGS_KEY).await["credential_ref"], "");
    assert_eq!(store.credentials.count().await, 1);
    store.close().await;
}

#[tokio::test]
async fn external_api_views_and_disabling_do_not_require_readable_credentials() {
    let (_directory, store) = database().await;
    let missing = uuid::Uuid::new_v4().to_string();
    let mut data = json!({"enabled": true, "credential_ref": missing, "extra": 7});
    inject(&store, EXTERNAL_API_SETTINGS_KEY, data.clone()).await;
    let view = store.external_api_view().await.unwrap();
    assert_eq!(
        serde_json::to_value(&view).unwrap(),
        json!({"enabled": true, "port": 0, "has_api_key": false})
    );
    assert!(!format!("{view:?}").contains(&missing));
    assert!(matches!(
        store.active_external_api_key().await,
        Err(Error::CredentialsUnavailable)
    ));
    assert!(matches!(
        store.set_external_api_enabled(true).await,
        Err(Error::CredentialsUnavailable)
    ));
    let disabled = store.set_external_api_enabled(false).await.unwrap();
    assert!(!disabled.enabled);
    assert!(!disabled.has_api_key);
    assert!(store.active_external_api_key().await.unwrap().is_none());
    data["enabled"] = json!(false);
    assert_eq!(row(&store, EXTERNAL_API_SETTINGS_KEY).await, data);
    assert!(matches!(
        store.set_external_api_enabled(true).await,
        Err(Error::CredentialsUnavailable)
    ));
    assert_eq!(store.external_api_view().await.unwrap(), disabled);
    assert_eq!(row(&store, EXTERNAL_API_SETTINGS_KEY).await, data);
    store.close().await;
}

#[tokio::test]
async fn external_api_switch_requires_a_key_and_reuses_the_existing_reference() {
    let (_directory, store) = database().await;
    assert_eq!(
        store.external_api_view().await.unwrap(),
        ExternalApiView::default()
    );
    assert_eq!(
        store.set_external_api_enabled(false).await.unwrap(),
        ExternalApiView::default()
    );
    assert!(store.set_external_api_enabled(true).await.is_err());
    let settings = ExternalApiSettings {
        enabled: false,
        port: 0,
        api_key: uuid::Uuid::new_v4().to_string(),
    };
    store
        .set_external_api_settings(settings.clone())
        .await
        .unwrap();
    let mut saved = row(&store, EXTERNAL_API_SETTINGS_KEY).await;
    for enabled in [true, false, true] {
        let view = store.set_external_api_enabled(enabled).await.unwrap();
        assert_eq!(view.enabled, enabled);
        assert!(view.has_api_key);
        saved["enabled"] = json!(enabled);
        assert_eq!(row(&store, EXTERNAL_API_SETTINGS_KEY).await, saved);
        let active = store.active_external_api_key().await.unwrap();
        assert!(active.as_ref() == enabled.then_some(&settings.api_key));
    }
    store.close().await;
}

#[tokio::test]
async fn disabling_queued_after_rotation_preserves_the_replacement_credential() {
    let (_directory, store) = database().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: uuid::Uuid::new_v4().to_string(),
        })
        .await
        .unwrap();
    let replacement = ExternalApiSettings {
        enabled: true,
        port: 0,
        api_key: uuid::Uuid::new_v4().to_string(),
    };
    let write = store.writes.lock().await;
    let rotate = store.set_external_api_settings(replacement.clone());
    tokio::pin!(rotate);
    assert!(futures_util::poll!(&mut rotate).is_pending());
    let disable = store.set_external_api_enabled(false);
    tokio::pin!(disable);
    assert!(futures_util::poll!(&mut disable).is_pending());
    drop(write);
    rotate.await.unwrap();
    assert!(!disable.await.unwrap().enabled);
    assert!(store.active_external_api_key().await.unwrap().is_none());
    assert!(store.set_external_api_enabled(true).await.unwrap().enabled);
    assert!(store.active_external_api_key().await.unwrap() == Some(replacement.api_key));
    assert_eq!(store.credentials.count().await, 1);
    store.close().await;
}

#[tokio::test]
async fn retaining_a_proxy_password_requires_the_same_address_and_username() {
    let (_directory, store) = database().await;
    let mut input = proxy();
    store.set_proxy_settings(input.clone()).await.unwrap();
    let before = row(&store, PROXY_SETTINGS_KEY).await;
    for omitted in [None, Some(String::new())] {
        input.password = omitted;
        let view = store.set_proxy_settings(input.clone()).await.unwrap();
        assert!(view.has_password);
        for changed in [
            ProxySettingsInput {
                address: "socks5h://other.invalid:1080".into(),
                ..input.clone()
            },
            ProxySettingsInput {
                username: "other".into(),
                ..input.clone()
            },
        ] {
            assert!(store.set_proxy_settings(changed).await.is_err());
        }
        assert_eq!(row(&store, PROXY_SETTINGS_KEY).await, before);
    }
    input.address = "https://replacement.invalid".into();
    input.username = "second".into();
    input.password = Some(uuid::Uuid::new_v4().to_string());
    store.set_proxy_settings(input.clone()).await.unwrap();
    assert_ne!(
        row(&store, PROXY_SETTINGS_KEY).await["credential_ref"],
        before["credential_ref"]
    );
    assert!(Some(store.proxy_settings_secret().await.unwrap().password) == input.password);
    assert_eq!(store.credentials.count().await, 1);
    store.close().await;
}

#[tokio::test]
async fn default_proxy_ignores_but_preserves_the_custom_proxy_password() {
    let (_directory, store) = database().await;
    let mut input = proxy();
    store.set_proxy_settings(input.clone()).await.unwrap();
    let saved = row(&store, PROXY_SETTINGS_KEY).await;
    let password = input.password.take();
    input.mode = ProxyMode::Default;
    let view = store.set_proxy_settings(input.clone()).await.unwrap();
    assert!(view.has_password);
    let runtime = store.proxy_settings_secret().await.unwrap();
    assert_eq!(runtime.mode, ProxyMode::Default);
    assert!(runtime.password.is_empty());
    input.mode = ProxyMode::Custom;
    store.set_proxy_settings(input).await.unwrap();
    assert_eq!(row(&store, PROXY_SETTINGS_KEY).await, saved);
    assert!(Some(store.proxy_settings_secret().await.unwrap().password) == password);
    store.close().await;
}

#[tokio::test]
async fn proxy_view_never_resolves_a_missing_reference_but_runtime_access_fails_closed() {
    let (_directory, store) = database().await;
    let missing = uuid::Uuid::new_v4().to_string();
    let mut data = json!({
        "mode": "custom", "auth_enabled": true, "address": "http://proxy.invalid:80",
        "username": "first", "credential_ref": missing, "extra": true
    });
    inject(&store, PROXY_SETTINGS_KEY, data.clone()).await;
    let view = store.proxy_settings().await.unwrap();
    assert!(!view.has_password);
    assert_eq!(view.mode, ProxyMode::Custom);
    assert!(matches!(
        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://proxy.invalid:80".into(),
                auth_enabled: true,
                username: "first".into(),
                password: None,
            })
            .await,
        Err(Error::CredentialsUnavailable)
    ));
    assert!(matches!(
        store.proxy_settings_secret().await,
        Err(Error::CredentialsUnavailable)
    ));
    data["mode"] = json!("default");
    inject(&store, PROXY_SETTINGS_KEY, data.clone()).await;
    let runtime = store.proxy_settings_secret().await.unwrap();
    assert_eq!(runtime.mode, ProxyMode::Default);
    assert!(runtime.password.is_empty());
    assert_eq!(row(&store, PROXY_SETTINGS_KEY).await, data);
    data["mode"] = json!("unknown");
    inject(&store, PROXY_SETTINGS_KEY, data).await;
    assert!(matches!(
        store.proxy_settings_secret().await,
        Err(Error::CredentialsUnavailable)
    ));
    store.set_proxy_settings(proxy()).await.unwrap();
    assert!(store.proxy_settings_secret().await.is_ok());

    for data in [
        json!({ "enabled": true, "credential_ref": missing }),
        json!({ "enabled": true, "credential_ref": "" }),
        json!({ "enabled": false, "api_key": "" }),
        json!([false, ""]),
    ] {
        inject(&store, EXTERNAL_API_SETTINGS_KEY, data).await;
        assert!(matches!(
            store.active_external_api_key().await,
            Err(Error::CredentialsUnavailable)
        ));
    }
    store.close().await;
}

#[tokio::test]
async fn embedded_proxy_authentication_and_plaintext_rows_are_rejected_without_echo() {
    let (_directory, store) = database().await;
    for mode in [ProxyMode::Custom, ProxyMode::Default] {
        for address in [
            "https://sample@proxy.invalid:8080",
            "http://@proxy.invalid:80",
            "socks5://:sample@proxy.invalid:1080",
            "http://proxy.invalid/?sample",
            "socks5h://proxy.invalid/#sample",
        ] {
            let error = store
                .set_proxy_settings(ProxySettingsInput {
                    mode,
                    address: address.into(),
                    ..Default::default()
                })
                .await
                .unwrap_err();
            assert!(!error.to_string().contains("sample"));
        }
    }
    let data = json!({
        "mode": "custom", "address": "http://proxy.invalid", "auth_enabled": true,
        "username": "user", "password": "sample"
    });
    inject(&store, PROXY_SETTINGS_KEY, data).await;
    assert!(matches!(
        store.proxy_settings_secret().await,
        Err(Error::CredentialsUnavailable)
    ));
    store.close().await;
}

#[tokio::test]
async fn enabling_external_api_reuses_stored_key_only_when_readable_and_valid() {
    let (_directory, store) = database().await;
    let short_ref = store
        .credentials
        .save("too-short-legacy-key")
        .await
        .unwrap();
    inject(
        &store,
        EXTERNAL_API_SETTINGS_KEY,
        json!({"enabled": false, "port": 18080, "credential_ref": short_ref}),
    )
    .await;
    assert!(matches!(
        store.set_external_api_enabled(true).await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        store
            .set_external_api_settings(ExternalApiSettings {
                enabled: true,
                port: 18080,
                api_key: String::new(),
            })
            .await,
        Err(Error::Config(_))
    ));

    let missing_ref = uuid::Uuid::new_v4().to_string();
    inject(
        &store,
        EXTERNAL_API_SETTINGS_KEY,
        json!({"enabled": false, "port": 18080, "credential_ref": missing_ref}),
    )
    .await;
    assert!(matches!(
        store
            .set_external_api_settings(ExternalApiSettings {
                enabled: true,
                port: 18080,
                api_key: String::new(),
            })
            .await,
        Err(Error::CredentialsUnavailable)
    ));
    store.close().await;
}

#[tokio::test]
async fn failed_setting_writes_delete_newly_created_credentials() {
    let (directory, store) = database().await;
    let before = store.credentials.count().await;

    sqlx::query(
        "CREATE TRIGGER reject_setting_insert BEFORE INSERT ON service_settings BEGIN
            SELECT RAISE(ABORT, 'simulated setting write failure');
         END;",
    )
    .execute(store.pool())
    .await
    .unwrap();

    assert!(store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 18080,
            api_key: uuid::Uuid::new_v4().to_string(),
        })
        .await
        .is_err());
    assert!(store.set_proxy_settings(proxy()).await.is_err());
    assert_eq!(store.credentials.count().await, before);

    // Closed pool also fails cleanly with zero newly persisted credentials.
    store.close().await;
    assert!(store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 18080,
            api_key: uuid::Uuid::new_v4().to_string(),
        })
        .await
        .is_err());
    let reopened = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("settings.db").display()
    ))
    .await
    .unwrap();
    assert_eq!(reopened.credentials.count().await, before);
    reopened.close().await;
}
