use std::collections::HashMap;

use serde_json::Value;
use sqlx::SqliteConnection;
use zeroize::Zeroize;

use crate::{store::credentials::CredentialStore, Error, Result};

pub(super) const VERSION: i64 = 1016;

#[derive(Default)]
pub(super) struct Assignments {
    models: HashMap<String, String>,
    channels: HashMap<String, String>,
    settings: HashMap<String, String>,
    created: Vec<String>,
}

pub(super) async fn require_linked_endpoints(connection: &mut SqliteConnection) -> Result<()> {
    let unused: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM provider_endpoints AS endpoint WHERE endpoint.api_key <> ''
            AND NOT EXISTS(SELECT 1 FROM provider_models AS model WHERE model.provider_id = endpoint.provider_id))",
    )
    .fetch_one(connection)
    .await?;
    if unused {
        return Err(Error::Store("legacy provider credentials have no associated model; resolve the original configuration before upgrading".into()));
    }
    Ok(())
}

async fn protect(
    connection: &mut SqliteConnection,
    credentials: &CredentialStore,
    value: &str,
    assignments: &mut Assignments,
) -> Result<String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let reference = credentials.save_on(connection, value).await?;
    assignments.created.push(reference.clone());
    Ok(reference)
}

async fn stage_row(
    connection: &mut SqliteConnection,
    source: &str,
    identity: &str,
    replacement: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO temp.credential_stage(source, identity, replacement) VALUES (?, ?, ?)",
    )
    .bind(source)
    .bind(identity)
    .bind(replacement)
    .execute(connection)
    .await?;
    Ok(())
}

fn setting_field(name: &str) -> &'static str {
    if name == "external_api" {
        "api_key"
    } else {
        "password"
    }
}

fn setting(raw: &str) -> Result<serde_json::Map<String, Value>> {
    serde_json::from_str(raw).map_err(|_| Error::CredentialsUnavailable)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                output.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(output).unwrap_or_else(|_| input.to_owned())
}

fn clean_legacy_proxy_address(address: &str) -> Option<(String, String, String)> {
    let mut parsed = url::Url::parse(address).ok()?;
    if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") || !parsed.has_host() {
        return None;
    }
    let embedded_user = percent_decode(parsed.username()).trim().to_owned();
    let embedded_pass = parsed
        .password()
        .map(|value| percent_decode(value).trim().to_owned())
        .unwrap_or_default();
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_path("");
    parsed.set_query(None);
    parsed.set_fragment(None);
    let cleaned = parsed.as_str().trim_end_matches('/').to_owned();
    crate::store::settings::validate_proxy_address(crate::store::ProxyMode::Custom, &cleaned)
        .ok()?;
    Some((cleaned, embedded_user, embedded_pass))
}

fn normalize_legacy_setting(
    name: &str,
    fields: &mut serde_json::Map<String, Value>,
) -> Result<String> {
    let value = fields
        .remove(setting_field(name))
        .ok_or(Error::CredentialsUnavailable)?;
    if ["credential_ref", "api_key", "password"]
        .iter()
        .any(|key| fields.contains_key(*key))
    {
        return Err(Error::CredentialsUnavailable);
    }
    let Value::String(raw_secret) = value else {
        return Err(Error::CredentialsUnavailable);
    };
    if name != "outbound_proxy" {
        return Ok(raw_secret);
    }
    let raw_mode = fields
        .get("mode")
        .and_then(Value::as_str)
        .ok_or(Error::CredentialsUnavailable)?;
    let mut auth_enabled = fields
        .get("auth_enabled")
        .and_then(Value::as_bool)
        .ok_or(Error::CredentialsUnavailable)?;
    let raw_address = fields
        .get("address")
        .and_then(Value::as_str)
        .ok_or(Error::CredentialsUnavailable)?;
    let raw_username = fields
        .get("username")
        .and_then(Value::as_str)
        .ok_or(Error::CredentialsUnavailable)?;

    let mut mode_is_custom = match raw_mode {
        "custom" => true,
        "default" | "system" => false,
        _ => {
            if !auth_enabled && raw_secret.trim().is_empty() && !raw_address.contains('@') {
                false
            } else {
                return Err(Error::CredentialsUnavailable);
            }
        }
    };
    let mut username = raw_username.trim().to_owned();
    let mut password = raw_secret.trim().to_owned();
    let trimmed_address = raw_address.trim();
    let normalized_address = if trimmed_address.is_empty() {
        if mode_is_custom {
            mode_is_custom = false;
        }
        String::new()
    } else if crate::store::settings::validate_proxy_address(
        crate::store::ProxyMode::Custom,
        trimmed_address,
    )
    .is_ok()
    {
        trimmed_address.to_owned()
    } else if let Some((cleaned, embedded_user, embedded_pass)) =
        clean_legacy_proxy_address(trimmed_address)
    {
        if mode_is_custom && password.is_empty() && !embedded_pass.is_empty() {
            password = embedded_pass;
            auth_enabled = true;
            if username.is_empty() && !embedded_user.is_empty() {
                username = embedded_user;
            }
        }
        cleaned
    } else {
        if mode_is_custom {
            mode_is_custom = false;
        }
        String::new()
    };
    if !auth_enabled {
        password.zeroize();
    }
    fields.insert(
        "mode".into(),
        Value::String(if mode_is_custom { "custom" } else { "default" }.into()),
    );
    fields.insert("address".into(), Value::String(normalized_address));
    fields.insert("auth_enabled".into(), Value::Bool(auth_enabled));
    fields.insert("username".into(), Value::String(username));
    Ok(password)
}

pub(super) async fn stage(
    connection: &mut SqliteConnection,
    assignments: &mut Assignments,
    credentials: &CredentialStore,
) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS credentials (
            credential_ref TEXT PRIMARY KEY CHECK (length(credential_ref) = 36),
            ciphertext BLOB NOT NULL CHECK (length(ciphertext) >= 30),
            created_at_ms INTEGER NOT NULL
        )",
    )
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "CREATE TEMP TABLE credential_stage(source TEXT NOT NULL, identity TEXT NOT NULL,
            replacement TEXT NOT NULL, PRIMARY KEY (source, identity))",
    )
    .execute(&mut *connection)
    .await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT channel_id, api_key FROM model_channels WHERE api_key <> '' ORDER BY channel_id",
    )
    .fetch_all(&mut *connection)
    .await?;
    let models: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT model.model_hash, model.api_key, channel.channel_id
         FROM model_configs AS model LEFT JOIN channel_models AS member USING(model_hash)
         LEFT JOIN model_channels AS channel ON member.channel_id = channel.channel_id
            AND model.api_key = channel.api_key AND model.base_url = channel.base_url
         WHERE model.api_key <> '' ORDER BY model.model_hash",
    )
    .fetch_all(&mut *connection)
    .await?;
    for (_, value) in &rows {
        credentials.validate_for_storage(value)?;
    }
    for (_, value, _) in &models {
        credentials.validate_for_storage(value)?;
    }
    let settings: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT setting_key, value_json, CASE WHEN json_valid(value_json) THEN
             (SELECT COUNT(*) = COUNT(DISTINCT key) FROM json_each(value_json)) ELSE 0 END
         FROM service_settings WHERE setting_key IN ('external_api','outbound_proxy')",
    )
    .fetch_all(&mut *connection)
    .await?;
    let mut prepared = Vec::new();
    for (name, raw, unique) in settings {
        if !unique {
            return Err(Error::CredentialsUnavailable);
        }
        let mut fields = setting(&raw)?;
        let value = normalize_legacy_setting(&name, &mut fields)?;
        let preview = if value.is_empty() {
            String::new()
        } else {
            credentials.validate_for_storage(&value)?;
            uuid::Uuid::nil().to_string()
        };
        fields.insert("credential_ref".into(), Value::String(preview));
        crate::store::settings::validate_migrated_setting(&name, &serde_json::to_string(&fields)?)?;
        prepared.push((name, value, fields));
    }
    for (id, value) in rows {
        let reference = protect(&mut *connection, credentials, &value, assignments).await?;
        stage_row(&mut *connection, "channel", &id, &reference).await?;
        assignments.channels.insert(id, reference);
    }
    for (id, value, channel) in models {
        let reference = match channel.and_then(|id| assignments.channels.get(&id)) {
            Some(reference) => reference.clone(),
            None => protect(&mut *connection, credentials, &value, assignments).await?,
        };
        stage_row(&mut *connection, "model", &id, &reference).await?;
        assignments.models.insert(id, reference);
    }
    for (name, value, mut fields) in prepared {
        let reference = protect(&mut *connection, credentials, &value, assignments).await?;
        fields.insert("credential_ref".into(), Value::String(reference.clone()));
        let replacement = serde_json::to_string(&fields)?;
        stage_row(&mut *connection, "setting", &name, &replacement).await?;
        assignments.settings.insert(name, reference);
    }
    Ok(())
}

async fn check_value(
    connection: &mut SqliteConnection,
    credentials: &CredentialStore,
    old: &str,
    reference: &str,
) -> Result<()> {
    if old.is_empty() && reference.is_empty() {
        return Ok(());
    }
    if credentials.read_on(connection, reference).await?.as_str() != old {
        return Err(Error::CredentialsUnavailable);
    }
    Ok(())
}

pub(super) async fn verify(
    connection: &mut SqliteConnection,
    version: i64,
    assignments: &Assignments,
    credentials: &CredentialStore,
) -> Result<()> {
    let models = if version < 4 {
        "SELECT current.model_hash, endpoint.api_key, current.credential_ref
         FROM original.provider_models AS model JOIN original.provider_endpoints AS endpoint USING(provider_id)
         JOIN main.model_configs AS current USING(model_hash)"
    } else {
        "SELECT current.model_hash, prior.api_key, current.credential_ref
         FROM original.model_configs AS prior JOIN main.model_configs AS current USING(model_hash)"
    };
    let rows: Vec<(String, String, String)> =
        sqlx::query_as(models).fetch_all(&mut *connection).await?;
    for (id, old, reference) in rows {
        if assignments.models.get(&id).map_or("", String::as_str) != reference {
            return Err(Error::CredentialsUnavailable);
        }
        check_value(&mut *connection, credentials, &old, &reference).await?;
    }
    let grants: Vec<(String, String)> =
        sqlx::query_as("SELECT channel_id, credential_ref FROM main.channel_grants")
            .fetch_all(&mut *connection)
            .await?;
    if grants.len() != assignments.channels.len()
        || grants
            .iter()
            .any(|(id, reference)| assignments.channels.get(id) != Some(reference))
    {
        return Err(Error::CredentialsUnavailable);
    }
    if version >= 1001 {
        let channels: Vec<(String, String)> =
            sqlx::query_as("SELECT channel_id, api_key FROM original.model_channels")
                .fetch_all(&mut *connection)
                .await?;
        for (id, old) in channels {
            let reference = assignments.channels.get(&id).map_or("", String::as_str);
            check_value(&mut *connection, credentials, &old, reference).await?;
        }
    }
    let rows: Vec<(String, String, String, bool)> = sqlx::query_as(
        "SELECT setting_key, prior.value_json, current.value_json,
            CASE WHEN json_valid(current.value_json) THEN
                (SELECT COUNT(*) = COUNT(DISTINCT key) FROM json_each(current.value_json)) ELSE 0 END
         FROM original.service_settings AS prior JOIN main.service_settings AS current USING(setting_key)
         WHERE setting_key IN ('external_api','outbound_proxy')",
    )
    .fetch_all(&mut *connection)
    .await?;
    for (name, prior, current, unique) in rows {
        if !unique {
            return Err(Error::CredentialsUnavailable);
        }
        crate::store::settings::validate_migrated_setting(&name, &current)?;
        let mut before = setting(&prior)?;
        let mut after = setting(&current)?;
        let expected_secret = normalize_legacy_setting(&name, &mut before)?;
        let reference = after
            .remove("credential_ref")
            .ok_or(Error::CredentialsUnavailable)?;
        if before != after {
            return Err(Error::Store("upgrade changed a protected setting".into()));
        }
        let reference = reference.as_str().ok_or(Error::CredentialsUnavailable)?;
        if assignments.settings.get(&name).map(String::as_str) != Some(reference) {
            return Err(Error::CredentialsUnavailable);
        }
        check_value(&mut *connection, credentials, &expected_secret, reference).await?;
    }
    let stored_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM main.credentials")
        .fetch_one(connection)
        .await?;
    if stored_count != assignments.created.len() as i64 {
        return Err(Error::CredentialsUnavailable);
    }
    Ok(())
}
