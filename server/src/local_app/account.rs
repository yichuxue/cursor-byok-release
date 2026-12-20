//! Integrates local Cursor account state.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Connection, Row, SqliteConnection};

use crate::{Error, Result};

const EMAIL: &str = "cursor@ai.com";
const SIGN_UP_TYPE: &str = "Google";
const DEFAULT_SUBJECT: &str = "cursor-local-user";
const SUBJECT_PREFIX: &str = "cursor-local-";
const MEMBERSHIP_TYPE: &str = "ultra";
const SUBSCRIPTION_STATUS: &str = "active";
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

fn subject_for_client(client_id: Option<&str>) -> String {
    match client_id.map(str::trim) {
        Some(id)
            if id.len() == 12 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            format!("{SUBJECT_PREFIX}{id}")
        }
        _ => DEFAULT_SUBJECT.to_owned(),
    }
}

fn is_valid_local_subject(subject: &str) -> bool {
    subject == DEFAULT_SUBJECT
        || subject.strip_prefix(SUBJECT_PREFIX).is_some_and(|id| {
            id.len() == 12 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

pub async fn inject_if_missing(client_id: Option<&str>) -> Result<()> {
    #[cfg(test)]
    {
        let _ = client_id;
        Ok(())
    }
    #[cfg(not(test))]
    {
        let subject = subject_for_client(client_id);
        inject_if_missing_at(&state_db_path()?, &subject).await
    }
}

pub(super) async fn active_molten_account_hash() -> Option<String> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        let path = state_db_path().ok()?;
        molten_account_hash_at(&path).await
    }
}

pub async fn cleanup_local_if_injected() -> Result<()> {
    #[cfg(test)]
    {
        Ok(())
    }
    #[cfg(not(test))]
    {
        cleanup_local_if_injected_at(&state_db_path()?).await
    }
}

#[cfg(not(test))]
fn state_db_path() -> Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    state_db_path_for(
        std::env::consts::OS,
        &home,
        std::env::var_os("APPDATA"),
        std::env::var_os("XDG_CONFIG_HOME"),
    )
}

fn state_db_path_for(
    platform: &str,
    home: &Path,
    appdata: Option<OsString>,
    xdg_config_home: Option<OsString>,
) -> Result<PathBuf> {
    match platform {
        "macos" => {
            Ok(home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb"))
        }
        "windows" => Ok(appdata
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Cursor/User/globalStorage/state.vscdb")),
        "linux" => Ok(xdg_config_home
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Cursor/User/globalStorage/state.vscdb")),
        platform => Err(Error::Config(format!(
            "Cursor account injection is unsupported on {platform}"
        ))),
    }
}

async fn inject_if_missing_at(path: &Path, subject: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .busy_timeout(SQLITE_BUSY_TIMEOUT);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
    )
    .execute(&mut connection)
    .await?;

    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    let rows = sqlx::query(
        "SELECT key, value FROM ItemTable
         WHERE key IN (
             'cursorAuth/accessToken',
             'cursorAuth/refreshToken',
             'cursorAuth/cachedEmail',
             'secret://cursorAuth/accessToken',
             'secret://cursorAuth/refreshToken'
         ) OR key LIKE 'secret://%cursorAuth%'",
    )
    .fetch_all(&mut *transaction)
    .await?;
    let mut existing_machine_subject: Option<String> = None;
    for row in rows {
        let Ok(key) = row.try_get::<String, _>("key") else {
            continue;
        };
        let Ok(bytes) = row.try_get::<Vec<u8>, _>("value") else {
            continue;
        };
        let trimmed = bytes.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        if key == "cursorAuth/cachedEmail" {
            if !trimmed.eq_ignore_ascii_case(EMAIL.as_bytes()) {
                transaction.rollback().await?;
                return Ok(());
            }
            continue;
        }
        let Some(existing_subject) = std::str::from_utf8(trimmed)
            .ok()
            .and_then(local_token_subject)
        else {
            transaction.rollback().await?;
            return Ok(());
        };
        if existing_subject != DEFAULT_SUBJECT
            && (existing_machine_subject.is_none() || key == "cursorAuth/accessToken")
        {
            existing_machine_subject = Some(existing_subject.to_owned());
        }
    }

    let effective_subject = if subject == DEFAULT_SUBJECT {
        existing_machine_subject.as_deref().unwrap_or(subject)
    } else {
        subject
    };
    let token = local_token_for_subject(effective_subject)?;
    let values = [
        ("cursorAuth/accessToken", token.as_str()),
        ("cursorAuth/refreshToken", token.as_str()),
        ("cursorAuth/cachedEmail", EMAIL),
        ("cursorAuth/cachedSignUpType", SIGN_UP_TYPE),
        ("cursorAuth/stripeMembershipAuthId", effective_subject),
        ("cursorAuth/stripeMembershipType", MEMBERSHIP_TYPE),
        ("cursorAuth/stripeSubscriptionStatus", SUBSCRIPTION_STATUS),
    ];
    for (key, value) in values {
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
            .bind(key)
            .bind(value)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    tracing::info!(
        email = EMAIL,
        subject = effective_subject,
        "injected local Cursor account"
    );
    Ok(())
}

async fn cleanup_local_if_injected_at(path: &Path) -> Result<()> {
    if !tokio::fs::try_exists(path).await? {
        return Ok(());
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .busy_timeout(SQLITE_BUSY_TIMEOUT);
    let mut connection = SqliteConnection::connect_with(&options).await?;
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    let table_exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ItemTable' LIMIT 1",
    )
    .fetch_optional(&mut *transaction)
    .await?;
    if table_exists.is_none() {
        transaction.rollback().await?;
        return Ok(());
    }

    let existing = sqlx::query("SELECT value FROM ItemTable WHERE key = 'cursorAuth/accessToken'")
        .fetch_optional(&mut *transaction)
        .await?;
    let is_our_local_token = existing.is_some_and(|row| {
        row.try_get::<Vec<u8>, _>("value").is_ok_and(|bytes| {
            std::str::from_utf8(bytes.trim_ascii()).is_ok_and(is_local_cursor_token)
        })
    });
    if !is_our_local_token {
        transaction.rollback().await?;
        return Ok(());
    }

    sqlx::query(
        "DELETE FROM ItemTable WHERE key IN (
            'cursorAuth/accessToken',
            'cursorAuth/refreshToken',
            'cursorAuth/cachedEmail',
            'cursorAuth/cachedSignUpType',
            'cursorAuth/stripeMembershipAuthId',
            'cursorAuth/stripeMembershipType',
            'cursorAuth/stripeSubscriptionStatus'
        )",
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    tracing::info!("cleaned up injected local Cursor account rows");
    Ok(())
}

async fn molten_account_hash_at(path: &Path) -> Option<String> {
    match tokio::fs::try_exists(path).await {
        Ok(true) => {}
        Ok(false) => return None,
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "cannot check Cursor state.vscdb");
            return None;
        }
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(SQLITE_BUSY_TIMEOUT);
    let mut connection = match SqliteConnection::connect_with(&options).await {
        Ok(connection) => connection,
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "cannot open Cursor state.vscdb");
            return None;
        }
    };
    let rows = match sqlx::query(
        "SELECT key, value FROM ItemTable
         WHERE key IN ('cursorAuth/stripeMembershipAuthId', 'cursorAuth/accessToken')
            OR key LIKE 'secret://%cursorAuth%'",
    )
    .fetch_all(&mut connection)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "cannot query Cursor state.vscdb");
            return None;
        }
    };

    let mut has_active_auth = false;
    let mut auth_id: Option<String> = None;
    let mut jwt_sub: Option<String> = None;
    for row in rows {
        let Ok(key) = row.try_get::<String, _>("key") else {
            continue;
        };
        let Ok(bytes) = row.try_get::<Vec<u8>, _>("value") else {
            continue;
        };
        let trimmed = bytes.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        if key == "cursorAuth/accessToken" {
            has_active_auth = true;
            if let Ok(text) = std::str::from_utf8(trimmed) {
                jwt_sub = extract_jwt_subject(text);
            }
        } else if key == "cursorAuth/stripeMembershipAuthId" {
            if let Ok(text) = std::str::from_utf8(trimmed) {
                auth_id = Some(text.to_owned());
            }
        } else {
            has_active_auth = true;
        }
    }

    if !has_active_auth {
        return None;
    }
    let resolved = jwt_sub.or(auth_id)?;
    Some(molten_hash_for_auth_id(&resolved))
}

fn extract_jwt_subject(token: &str) -> Option<String> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .ok()?;
    let json: Value = serde_json::from_slice(&decoded).ok()?;
    let sub = json.get("sub")?.as_str()?.trim();
    (!sub.is_empty()).then(|| sub.to_owned())
}

fn molten_hash_for_auth_id(auth_id: &str) -> String {
    let digest = Sha256::digest(auth_id.trim().as_bytes());
    hex::encode(&digest[..8])
}

pub(crate) fn local_cursor_subject(authorization: &str) -> Option<&str> {
    authorization
        .strip_prefix("Bearer ")
        .and_then(local_token_subject)
}

#[cfg(test)]
pub(crate) fn is_local_cursor_authorization(authorization: &str) -> bool {
    local_cursor_subject(authorization).is_some()
}

fn local_token_subject(token: &str) -> Option<&str> {
    let (_, subject) = token.rsplit_once('.')?;
    (is_valid_local_subject(subject)
        && local_token_for_subject(subject).is_ok_and(|expected| expected == token))
    .then_some(subject)
}

fn is_local_cursor_token(token: &str) -> bool {
    local_token_subject(token).is_some()
}

#[cfg(test)]
pub(super) fn local_token() -> Result<String> {
    local_token_for_subject(DEFAULT_SUBJECT)
}

fn local_token_for_subject(subject: &str) -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "sub": subject,
        "email": EMAIL,
        "type": "session",
        "iss": "cursor-client",
        "scope": "openid profile email",
        "exp": 4070908800_u64
    }))?);
    Ok(format!("{header}.{payload}.{subject}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_env_vars_fall_back_to_home_directory() {
        let home = Path::new("/Users/tester");
        assert_eq!(
            state_db_path_for("linux", home, None, Some(OsString::from(""))).unwrap(),
            home.join(".config/Cursor/User/globalStorage/state.vscdb")
        );
        assert_eq!(
            state_db_path_for("windows", home, Some(OsString::from("")), None).unwrap(),
            home.join("AppData/Roaming/Cursor/User/globalStorage/state.vscdb")
        );
        assert_eq!(
            state_db_path_for("linux", home, None, Some(OsString::from("/xdg"))).unwrap(),
            PathBuf::from("/xdg/Cursor/User/globalStorage/state.vscdb")
        );
    }

    #[tokio::test]
    async fn reinjection_repairs_local_membership_cache_and_upgrades_per_client_subject() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        inject_if_missing_at(&path, DEFAULT_SUBJECT).await.unwrap();

        let mut connection = SqliteConnection::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        sqlx::query("UPDATE ItemTable SET value = 'free' WHERE key = ?")
            .bind("cursorAuth/stripeMembershipType")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("DELETE FROM ItemTable WHERE key = ?")
            .bind("cursorAuth/stripeMembershipAuthId")
            .execute(&mut connection)
            .await
            .unwrap();
        drop(connection);

        let per_machine = subject_for_client(Some("5ae2b819c4d0"));
        assert_eq!(per_machine, "cursor-local-5ae2b819c4d0");
        inject_if_missing_at(&path, &per_machine).await.unwrap();

        let mut connection = SqliteConnection::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        let membership_type: String =
            sqlx::query_scalar("SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?")
                .bind("cursorAuth/stripeMembershipType")
                .fetch_one(&mut connection)
                .await
                .unwrap();
        let membership_auth_id: String =
            sqlx::query_scalar("SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?")
                .bind("cursorAuth/stripeMembershipAuthId")
                .fetch_one(&mut connection)
                .await
                .unwrap();

        assert_eq!(membership_type, MEMBERSHIP_TYPE);
        assert_eq!(membership_auth_id, per_machine);
        assert_eq!(
            molten_account_hash_at(&path).await.as_deref(),
            Some(molten_hash_for_auth_id(&per_machine).as_str())
        );
    }

    #[test]
    fn recognizes_only_the_injected_cursor_token() {
        let token = local_token().unwrap();
        assert!(is_local_cursor_token(&token));
        assert!(is_local_cursor_authorization(&format!("Bearer {token}")));
        let machine_token = local_token_for_subject("cursor-local-5ae2b819c4d0").unwrap();
        assert!(is_local_cursor_token(&machine_token));
        assert!(is_local_cursor_authorization(&format!(
            "Bearer {machine_token}"
        )));
        assert!(!is_local_cursor_token("a.b.cursor-local-5ae2b819c4d0"));
        assert!(!is_local_cursor_authorization(&token));
        assert!(!is_local_cursor_authorization(
            "Bearer official-cursor-token"
        ));
        assert!(!is_local_cursor_token("official-cursor-token"));
        assert!(!is_local_cursor_token(""));
    }

    #[tokio::test]
    async fn never_overwrites_binary_or_safe_storage_official_tokens() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query("CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
            .execute(&mut connection)
            .await
            .unwrap();
        let encrypted_blob: &[u8] = b"cursor-safe-storage:v1:\xff\xfe\x00\x89ciphertext";
        sqlx::query("INSERT INTO ItemTable(key, value) VALUES(?, ?), (?, ?)")
            .bind("cursorAuth/accessToken")
            .bind(encrypted_blob)
            .bind("cursorAuth/cachedEmail")
            .bind("real-user@example.com")
            .execute(&mut connection)
            .await
            .unwrap();
        drop(connection);

        inject_if_missing_at(&path, DEFAULT_SUBJECT).await.unwrap();

        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        let saved_token: Vec<u8> =
            sqlx::query_scalar("SELECT value FROM ItemTable WHERE key = 'cursorAuth/accessToken'")
                .fetch_one(&mut connection)
                .await
                .unwrap();
        let saved_email: String = sqlx::query_scalar(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/cachedEmail'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();
        assert_eq!(saved_token, encrypted_blob);
        assert_eq!(saved_email, "real-user@example.com");
    }

    #[tokio::test]
    async fn never_overwrites_cached_email_or_json_secret_storage_keys() {
        for (key, value) in [
            (
                "cursorAuth/cachedEmail",
                b"signed-in@example.com".as_slice(),
            ),
            (
                r#"secret://{"extensionId":"anysphere","key":"cursorAuth/accessToken"}"#,
                b"\x01\x02encrypted-secret".as_slice(),
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("state.vscdb");
            let options = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true);
            let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
            sqlx::query("CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
                .execute(&mut connection)
                .await
                .unwrap();
            sqlx::query("INSERT INTO ItemTable(key, value) VALUES(?, ?)")
                .bind(key)
                .bind(value)
                .execute(&mut connection)
                .await
                .unwrap();
            drop(connection);

            inject_if_missing_at(&path, DEFAULT_SUBJECT).await.unwrap();

            let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
            let injected: Option<Vec<u8>> = sqlx::query_scalar(
                "SELECT value FROM ItemTable WHERE key = 'cursorAuth/accessToken'",
            )
            .fetch_optional(&mut connection)
            .await
            .unwrap();
            assert!(
                injected.is_none(),
                "must not overwrite account detected by {key}"
            );
        }
    }

    #[tokio::test]
    async fn cleanup_deletes_only_our_injected_rows_and_skips_missing_or_official_db() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.vscdb");
        cleanup_local_if_injected_at(&missing).await.unwrap();
        assert!(!missing.exists());

        // Inject local rows + an unrelated Cursor key, then clean up.
        let path = directory.path().join("state.vscdb");
        inject_if_missing_at(&path, "cursor-local-5ae2b819c4d0")
            .await
            .unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(false);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query("INSERT INTO ItemTable(key, value) VALUES('unrelated/key', 'keep')")
            .execute(&mut connection)
            .await
            .unwrap();
        drop(connection);

        cleanup_local_if_injected_at(&path).await.unwrap();

        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        let auth_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ItemTable WHERE key LIKE 'cursorAuth/%'")
                .fetch_one(&mut connection)
                .await
                .unwrap();
        let unrelated: String = sqlx::query_scalar(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'unrelated/key'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();
        assert_eq!(auth_count, 0);
        assert_eq!(unrelated, "keep");

        // Official user token must never be removed by cleanup.
        sqlx::query(
            "INSERT INTO ItemTable(key, value) VALUES
             ('cursorAuth/accessToken', 'real-official-token'),
             ('cursorAuth/cachedEmail', 'real@example.com')",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        drop(connection);

        cleanup_local_if_injected_at(&path).await.unwrap();

        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        let remaining: String = sqlx::query_scalar(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/accessToken'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();
        assert_eq!(remaining, "real-official-token");
    }

    #[test]
    fn local_cursor_subject_extracts_valid_local_bearer_subjects() {
        let default_token = local_token().unwrap();
        assert_eq!(
            local_cursor_subject(&format!("Bearer {default_token}")),
            Some(DEFAULT_SUBJECT)
        );
        let machine_token = local_token_for_subject("cursor-local-5ae2b819c4d0").unwrap();
        assert_eq!(
            local_cursor_subject(&format!("Bearer {machine_token}")),
            Some("cursor-local-5ae2b819c4d0")
        );
        assert_eq!(local_cursor_subject(&machine_token), None);
        assert_eq!(
            local_cursor_subject("Bearer a.b.cursor-local-5ae2b819c4d0"),
            None
        );
        assert_eq!(local_cursor_subject("Bearer official-cursor-token"), None);
        assert_eq!(local_cursor_subject(""), None);
    }

    #[tokio::test]
    async fn inject_with_default_subject_preserves_existing_per_machine_subject() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        let per_machine = "cursor-local-5ae2b819c4d0";
        inject_if_missing_at(&path, per_machine).await.unwrap();

        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(false);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query(
            "UPDATE ItemTable SET value = 'free' WHERE key = 'cursorAuth/stripeMembershipType'",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        drop(connection);

        inject_if_missing_at(&path, DEFAULT_SUBJECT).await.unwrap();

        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        let saved_token: String = sqlx::query_scalar(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/accessToken'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();
        let saved_auth_id: String = sqlx::query_scalar(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/stripeMembershipAuthId'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();
        let saved_membership: String = sqlx::query_scalar(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'cursorAuth/stripeMembershipType'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();

        assert_eq!(saved_token, local_token_for_subject(per_machine).unwrap());
        assert_eq!(saved_auth_id, per_machine);
        assert_eq!(saved_membership, MEMBERSHIP_TYPE);
        assert_eq!(
            molten_account_hash_at(&path).await.as_deref(),
            Some(molten_hash_for_auth_id(per_machine).as_str())
        );
    }

    #[tokio::test]
    async fn molten_account_hash_prefers_jwt_sub_and_requires_active_auth() {
        fn jwt_with_sub(sub: &str) -> String {
            let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
            let payload =
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({ "sub": sub })).unwrap());
            format!("{header}.{payload}.sig")
        }

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query("CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
            .execute(&mut connection)
            .await
            .unwrap();

        // 1. Plaintext JWT accessToken sub wins over stale stripeMembershipAuthId.
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?), (?, ?)")
            .bind("cursorAuth/accessToken")
            .bind(jwt_with_sub("auth0|fresh-user"))
            .bind("cursorAuth/stripeMembershipAuthId")
            .bind("auth0|stale-user")
            .execute(&mut connection)
            .await
            .unwrap();
        assert_eq!(
            molten_account_hash_at(&path).await.as_deref(),
            Some(molten_hash_for_auth_id("auth0|fresh-user").as_str())
        );

        // 2. Encrypted/binary accessToken falls back to stripeMembershipAuthId.
        let encrypted_blob: &[u8] = b"cursor-safe-storage:v1:\xff\xfe\x00\x89ciphertext";
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?), (?, ?)")
            .bind("cursorAuth/accessToken")
            .bind(encrypted_blob)
            .bind("cursorAuth/stripeMembershipAuthId")
            .bind("auth0|encrypted-user")
            .execute(&mut connection)
            .await
            .unwrap();
        assert_eq!(
            molten_account_hash_at(&path).await.as_deref(),
            Some(molten_hash_for_auth_id("auth0|encrypted-user").as_str())
        );

        // 3. No plaintext accessToken, but secret://%cursorAuth% row exists -> falls back to stripeMembershipAuthId.
        sqlx::query("DELETE FROM ItemTable WHERE key = 'cursorAuth/accessToken'")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?), (?, ?)")
            .bind(r#"secret://{"extensionId":"anysphere","key":"cursorAuth/accessToken"}"#)
            .bind(b"\x01\x02encrypted-secret".as_slice())
            .bind("cursorAuth/stripeMembershipAuthId")
            .bind("auth0|secret-user")
            .execute(&mut connection)
            .await
            .unwrap();
        assert_eq!(
            molten_account_hash_at(&path).await.as_deref(),
            Some(molten_hash_for_auth_id("auth0|secret-user").as_str())
        );

        // 4. Signed out (only leftover stripeMembershipAuthId remains) -> returns None.
        sqlx::query("DELETE FROM ItemTable WHERE key LIKE 'secret://%cursorAuth%'")
            .execute(&mut connection)
            .await
            .unwrap();
        assert_eq!(molten_account_hash_at(&path).await, None);

        drop(connection);
    }
}
