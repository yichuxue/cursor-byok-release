//! Makes Cursor believe it is signed in as a local Ultra account.
//!
//! The token this writes is not a credential: no server verifies its
//! signature. Its only job is to mark a request as "went through this app", so
//! the local server can answer account and entitlement calls itself instead of
//! forwarding them. An already signed-in user (including encrypted
//! `safeStorage` blobs and `secret://%cursorAuth%` rows) is left untouched, and
//! injected rows are cleaned up on disable/shutdown.

use std::{path::PathBuf, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};

use super::{Error, Result};

const EMAIL: &str = "cursor@ai.com";
const SIGN_UP_TYPE: &str = "Google";
const SUBJECT: &str = "cursor-local-user";
const MEMBERSHIP_TYPE: &str = "ultra";
const SUBSCRIPTION_STATUS: &str = "active";
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Cursor's `state.vscdb`, where its auth and membership cache live.
#[derive(Debug)]
pub struct AccountStore {
    state_db: PathBuf,
}

impl AccountStore {
    /// Cursor's real `state.vscdb` for this platform.
    pub fn managed() -> Result<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| Error::Config("cannot resolve the user home directory".into()))?;
        let path = match std::env::consts::OS {
            "macos" => {
                home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb")
            }
            "windows" => std::env::var_os("APPDATA")
                .filter(|value| !value.is_empty())
                .map_or_else(|| home.join("AppData/Roaming"), PathBuf::from)
                .join("Cursor/User/globalStorage/state.vscdb"),
            "linux" => std::env::var_os("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map_or_else(|| home.join(".config"), PathBuf::from)
                .join("Cursor/User/globalStorage/state.vscdb"),
            platform => {
                return Err(Error::Config(format!(
                    "Cursor account injection is unsupported on {platform}"
                )));
            }
        };
        Ok(Self { state_db: path })
    }

    /// A store over an explicit database file, for tests.
    pub fn at(state_db: PathBuf) -> Self {
        Self { state_db }
    }

    /// Writes the local account unless a real one is already there, and repairs
    /// the cached membership when the stored token is this app's own.
    ///
    /// Inspects raw `BLOB` values for `accessToken`, `refreshToken`,
    /// `cachedEmail`, and `secret://%cursorAuth%` keys inside a `BEGIN IMMEDIATE`
    /// transaction so an encrypted `safeStorage` login is never overwritten.
    pub async fn inject_if_missing(&self) -> Result<()> {
        if let Some(parent) = self.state_db.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let options = SqliteConnectOptions::new()
            .filename(&self.state_db)
            .create_if_missing(true)
            // Cursor keeps this file open while it runs.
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

        for row in rows {
            let Ok(key) = row.try_get::<String, _>("key") else {
                continue;
            };
            let bytes = match row.try_get::<Option<Vec<u8>>, _>("value") {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(_) => {
                    transaction.rollback().await?;
                    return Ok(());
                }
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
            if !std::str::from_utf8(trimmed).is_ok_and(is_local_cursor_token) {
                transaction.rollback().await?;
                return Ok(());
            }
        }

        let token = local_token()?;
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
            "injected the local Cursor account"
        );
        Ok(())
    }

    /// Removes the injected local account rows when `state.vscdb` currently
    /// holds this app's local token and no real encrypted or official login.
    /// Never creates `state.vscdb` if missing.
    pub async fn cleanup_local_if_injected(&self) -> Result<()> {
        if !tokio::fs::try_exists(&self.state_db).await? {
            return Ok(());
        }
        let options = SqliteConnectOptions::new()
            .filename(&self.state_db)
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

        let mut has_our_access_token = false;
        for row in rows {
            let Ok(key) = row.try_get::<String, _>("key") else {
                continue;
            };
            let bytes = match row.try_get::<Option<Vec<u8>>, _>("value") {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(_) => {
                    transaction.rollback().await?;
                    return Ok(());
                }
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
            if std::str::from_utf8(trimmed).is_ok_and(is_local_cursor_token) {
                if key == "cursorAuth/accessToken" {
                    has_our_access_token = true;
                }
            } else {
                transaction.rollback().await?;
                return Ok(());
            }
        }

        if !has_our_access_token {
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
}

/// Whether an `Authorization` header carries this app's local token.
fn is_local_cursor_authorization(authorization: &str) -> bool {
    authorization
        .strip_prefix("Bearer ")
        .is_some_and(is_local_cursor_token)
}

/// Whether `headers` carry this app's local Cursor token.
pub fn request_uses_local_cursor_token(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_local_cursor_authorization)
}

fn is_local_cursor_token(token: &str) -> bool {
    let mut segments = token.split('.');
    let Some(header) = segments.next() else {
        return false;
    };
    let Some(payload) = segments.next() else {
        return false;
    };
    let Some(signature) = segments.next() else {
        return false;
    };
    if segments.next().is_some() || signature != SUBJECT {
        return false;
    }
    URL_SAFE_NO_PAD
        .decode(header)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .as_ref()
        .and_then(|value| value.get("alg"))
        .and_then(serde_json::Value::as_str)
        == Some("HS256")
        && URL_SAFE_NO_PAD
            .decode(payload)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .is_some_and(|value| {
                value.get("sub").and_then(serde_json::Value::as_str) == Some(SUBJECT)
            })
}

/// The local token's expiry: 2099-12-31T00:00:00Z, far past any session Cursor
/// is expected to validate.
const TOKEN_EXPIRY_UNIX: u64 = 4_070_908_800;

/// The unsigned JWT Cursor stores for the local account. Recognition validates
/// its header, subject and marker segment, not JSON serialization order.
pub(super) fn local_token() -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
        "sub": SUBJECT,
        "email": EMAIL,
        "type": "session",
        "iss": "cursor-client",
        "scope": "openid profile email",
        "exp": TOKEN_EXPIRY_UNIX
    }))?);
    Ok(format!("{header}.{payload}.{SUBJECT}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    async fn connect(state_db: &Path) -> SqliteConnection {
        let options = SqliteConnectOptions::new()
            .filename(state_db)
            .create_if_missing(true);
        SqliteConnection::connect_with(&options).await.unwrap()
    }

    async fn value(state_db: &Path, key: &str) -> Option<String> {
        let mut connection = connect(state_db).await;
        sqlx::query("SELECT CAST(value AS TEXT) AS value FROM ItemTable WHERE key = ?")
            .bind(key)
            .fetch_optional(&mut connection)
            .await
            .unwrap()
            .map(|row| row.try_get::<String, _>("value").unwrap())
    }

    #[tokio::test]
    async fn injects_the_local_account_and_repairs_its_membership() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        let store = AccountStore::at(path.clone());
        store.inject_if_missing().await.unwrap();

        assert_eq!(
            value(&path, "cursorAuth/stripeMembershipType")
                .await
                .as_deref(),
            Some(MEMBERSHIP_TYPE)
        );

        let mut connection = connect(&path).await;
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

        store.inject_if_missing().await.unwrap();
        assert_eq!(
            value(&path, "cursorAuth/stripeMembershipType")
                .await
                .as_deref(),
            Some(MEMBERSHIP_TYPE)
        );
        assert_eq!(
            value(&path, "cursorAuth/stripeMembershipAuthId")
                .await
                .as_deref(),
            Some(SUBJECT)
        );
    }

    #[tokio::test]
    async fn leaves_a_real_signed_in_account_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        let mut connection = connect(&path).await;
        sqlx::query("CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("INSERT INTO ItemTable(key, value) VALUES(?, ?)")
            .bind("cursorAuth/accessToken")
            .bind("official-cursor-token")
            .execute(&mut connection)
            .await
            .unwrap();
        drop(connection);

        AccountStore::at(path.clone())
            .inject_if_missing()
            .await
            .unwrap();

        assert_eq!(
            value(&path, "cursorAuth/accessToken").await.as_deref(),
            Some("official-cursor-token")
        );
        assert_eq!(value(&path, "cursorAuth/cachedEmail").await, None);
    }

    #[tokio::test]
    async fn never_overwrites_binary_safe_storage_or_secret_or_refresh_or_email_rows() {
        let encrypted_blob: &[u8] = b"cursor-safe-storage:v1:\xff\xfe\x00\x89ciphertext";
        for (key, raw_value) in [
            ("cursorAuth/accessToken", encrypted_blob),
            (
                "cursorAuth/refreshToken",
                b"official-refresh-token".as_slice(),
            ),
            (
                "cursorAuth/cachedEmail",
                b"real-user@example.com".as_slice(),
            ),
            (
                "secret://cursorAuth/accessToken",
                b"\x01\x02encrypted".as_slice(),
            ),
            (
                r#"secret://{"extensionId":"anysphere","key":"cursorAuth/accessToken"}"#,
                b"\x01\x02encrypted-secret".as_slice(),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("state.vscdb");
            let mut connection = connect(&path).await;
            sqlx::query("CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)")
                .execute(&mut connection)
                .await
                .unwrap();
            sqlx::query("INSERT INTO ItemTable(key, value) VALUES(?, ?)")
                .bind(key)
                .bind(raw_value)
                .execute(&mut connection)
                .await
                .unwrap();
            drop(connection);

            AccountStore::at(path.clone())
                .inject_if_missing()
                .await
                .unwrap();

            let mut connection = connect(&path).await;
            let saved: Vec<u8> = sqlx::query_scalar("SELECT value FROM ItemTable WHERE key = ?")
                .bind(key)
                .fetch_one(&mut connection)
                .await
                .unwrap();
            assert_eq!(saved, raw_value, "must preserve {key}");
            if key != "cursorAuth/accessToken" {
                let injected: Option<Vec<u8>> = sqlx::query_scalar(
                    "SELECT value FROM ItemTable WHERE key = 'cursorAuth/accessToken'",
                )
                .fetch_optional(&mut connection)
                .await
                .unwrap();
                assert!(injected.is_none(), "must not inject when {key} exists");
            }
        }
    }

    #[tokio::test]
    async fn cleanup_removes_only_injected_local_rows_and_never_creates_or_touches_official() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.vscdb");
        AccountStore::at(missing.clone())
            .cleanup_local_if_injected()
            .await
            .unwrap();
        assert!(!missing.exists());

        let path = dir.path().join("state.vscdb");
        let store = AccountStore::at(path.clone());
        store.inject_if_missing().await.unwrap();

        let mut connection = connect(&path).await;
        sqlx::query("INSERT INTO ItemTable(key, value) VALUES('unrelated/key', 'keep')")
            .execute(&mut connection)
            .await
            .unwrap();
        drop(connection);

        store.cleanup_local_if_injected().await.unwrap();

        let mut connection = connect(&path).await;
        let auth_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ItemTable WHERE key LIKE 'cursorAuth/%'")
                .fetch_one(&mut connection)
                .await
                .unwrap();
        assert_eq!(auth_count, 0);
        assert_eq!(value(&path, "unrelated/key").await.as_deref(), Some("keep"));

        // Official token must never be deleted by cleanup.
        sqlx::query(
            "INSERT INTO ItemTable(key, value) VALUES
             ('cursorAuth/accessToken', 'real-official-token'),
             ('cursorAuth/cachedEmail', 'real@example.com')",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        drop(connection);

        store.cleanup_local_if_injected().await.unwrap();
        assert_eq!(
            value(&path, "cursorAuth/accessToken").await.as_deref(),
            Some("real-official-token")
        );
        assert_eq!(
            value(&path, "cursorAuth/cachedEmail").await.as_deref(),
            Some("real@example.com")
        );
    }

    #[test]
    fn recognises_only_the_injected_cursor_token() {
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

    #[test]
    fn recognises_a_local_token_with_changed_payload() {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"cursor-local-user","exp":1}"#);
        let token = format!("{header}.{payload}.{SUBJECT}");
        assert_ne!(token, local_token().unwrap());
        assert!(is_local_cursor_token(&token));
    }

    #[test]
    fn a_fake_signature_does_not_make_a_token_local() {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256"}"#);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"sub":"cursor-local-user"}"#);
        assert!(!is_local_cursor_token(&format!(
            "{header}.{payload}.official"
        )));
    }
}
