//! Integrates local Cursor account state.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;
use sqlx::{Connection, Row, SqliteConnection};

use crate::{Error, Result};

const EMAIL: &str = "cursor@ai.com";
const SIGN_UP_TYPE: &str = "Google";
const SUBJECT: &str = "cursor-local-user";
const MEMBERSHIP_TYPE: &str = "ultra";
const SUBSCRIPTION_STATUS: &str = "active";
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn inject_if_missing() -> Result<()> {
    #[cfg(test)]
    {
        Ok(())
    }
    #[cfg(not(test))]
    {
        inject_if_missing_at(&state_db_path()?).await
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

async fn inject_if_missing_at(path: &Path) -> Result<()> {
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

    let token = local_token()?;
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
    if rows.into_iter().any(|row| {
        let Ok(key) = row.try_get::<String, _>("key") else {
            return false;
        };
        let Ok(bytes) = row.try_get::<Vec<u8>, _>("value") else {
            return false;
        };
        let trimmed = bytes.trim_ascii();
        if trimmed.is_empty() {
            return false;
        }
        if key == "cursorAuth/cachedEmail" {
            !trimmed.eq_ignore_ascii_case(EMAIL.as_bytes())
        } else {
            trimmed != token.as_bytes()
        }
    }) {
        transaction.rollback().await?;
        return Ok(());
    }

    let values = [
        ("cursorAuth/accessToken", token.as_str()),
        ("cursorAuth/refreshToken", token.as_str()),
        ("cursorAuth/cachedEmail", EMAIL),
        ("cursorAuth/cachedSignUpType", SIGN_UP_TYPE),
        ("cursorAuth/stripeMembershipAuthId", SUBJECT),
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
        subject = SUBJECT,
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

    let token = local_token()?;
    let existing = sqlx::query("SELECT value FROM ItemTable WHERE key = 'cursorAuth/accessToken'")
        .fetch_optional(&mut *transaction)
        .await?;
    let is_our_local_token = existing.is_some_and(|row| {
        row.try_get::<Vec<u8>, _>("value")
            .is_ok_and(|bytes| bytes.trim_ascii() == token.as_bytes())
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

pub(crate) fn is_local_cursor_authorization(authorization: &str) -> bool {
    authorization
        .strip_prefix("Bearer ")
        .is_some_and(is_local_cursor_token)
}

fn is_local_cursor_token(token: &str) -> bool {
    local_token().is_ok_and(|local| local == token)
}

pub(super) fn local_token() -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "sub": SUBJECT,
        "email": EMAIL,
        "type": "session",
        "iss": "cursor-client",
        "scope": "openid profile email",
        "exp": 4070908800_u64
    }))?);
    Ok(format!("{header}.{payload}.{SUBJECT}"))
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
    async fn reinjection_repairs_local_membership_cache() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        inject_if_missing_at(&path).await.unwrap();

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

        inject_if_missing_at(&path).await.unwrap();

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
        assert_eq!(membership_auth_id, SUBJECT);
    }

    #[test]
    fn recognizes_only_the_injected_cursor_token() {
        let token = local_token().unwrap();
        assert!(is_local_cursor_token(&token));
        assert!(is_local_cursor_authorization(&format!("Bearer {token}")));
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

        inject_if_missing_at(&path).await.unwrap();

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

            inject_if_missing_at(&path).await.unwrap();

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
        inject_if_missing_at(&path).await.unwrap();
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
}
