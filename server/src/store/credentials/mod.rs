mod cipher;
pub(super) mod keyfile;

use std::{path::Path, sync::Arc};

use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;
use zeroize::Zeroizing;

use self::cipher::Cipher;
use crate::{store::now_ms, Error, Result};

#[derive(Clone, Default)]
pub struct Credentials(Mode);

#[derive(Clone, Default)]
enum Mode {
    #[default]
    Sqlite,
    Unavailable,
}

pub(super) struct ResolvedCredentials {
    cipher: Option<Arc<Cipher>>,
    created_keyfile: bool,
}

impl ResolvedCredentials {
    pub(super) fn attach(&self, pool: SqlitePool) -> CredentialStore {
        CredentialStore {
            pool,
            cipher: self.cipher.clone(),
        }
    }

    pub(super) fn cleanup_created(&self, database_path: &Path) {
        if self.created_keyfile {
            keyfile::remove_created(database_path);
        }
    }
}

impl Credentials {
    pub fn sqlite() -> Self {
        Self(Mode::Sqlite)
    }

    pub fn unavailable() -> Self {
        Self(Mode::Unavailable)
    }

    pub(super) fn resolve(
        &self,
        database_path: &Path,
        file_backed: bool,
        writable: bool,
    ) -> Result<ResolvedCredentials> {
        let (cipher, created_keyfile) = match self.0 {
            Mode::Unavailable => (None, false),
            Mode::Sqlite if !file_backed => (Some(Arc::new(Cipher::ephemeral()?)), false),
            Mode::Sqlite => match keyfile::load_or_create(database_path, writable)? {
                keyfile::LoadOutcome::Loaded(raw) => (Some(Arc::new(Cipher::new(raw)?)), false),
                keyfile::LoadOutcome::Created(raw) => (Some(Arc::new(Cipher::new(raw)?)), true),
                keyfile::LoadOutcome::MissingReadOnly => (None, false),
            },
        };
        Ok(ResolvedCredentials {
            cipher,
            created_keyfile,
        })
    }
}

#[derive(Clone)]
pub(super) struct CredentialStore {
    pool: SqlitePool,
    cipher: Option<Arc<Cipher>>,
}

impl CredentialStore {
    #[cfg(test)]
    pub(super) fn ephemeral(pool: SqlitePool) -> Self {
        Self {
            pool,
            cipher: Some(Arc::new(
                Cipher::ephemeral().expect("ephemeral credential cipher"),
            )),
        }
    }

    #[cfg(test)]
    pub(super) fn unavailable(pool: SqlitePool) -> Self {
        Self { pool, cipher: None }
    }

    #[cfg(test)]
    pub(super) fn as_unavailable(&self) -> Self {
        Self {
            pool: self.pool.clone(),
            cipher: None,
        }
    }

    #[cfg(test)]
    pub(super) fn set_pool(&mut self, pool: SqlitePool) {
        self.pool = pool;
    }

    pub(super) fn validate_for_storage(&self, value: &str) -> Result<()> {
        validate(value)
    }

    pub(super) async fn save_on(
        &self,
        connection: &mut SqliteConnection,
        value: &str,
    ) -> Result<String> {
        let cipher = self
            .cipher
            .as_deref()
            .ok_or(Error::CredentialsUnavailable)?;
        validate(value)?;
        let id = Uuid::new_v4().to_string();
        let ciphertext = cipher.encrypt(&id, value)?;
        sqlx::query(
            "INSERT INTO credentials(credential_ref, ciphertext, created_at_ms)
             VALUES (?1, ?2, ?3)",
        )
        .bind(&id)
        .bind(&ciphertext)
        .bind(now_ms())
        .execute(&mut *connection)
        .await
        .map_err(|_| Error::CredentialsUnavailable)?;
        let stored = self.read_on(connection, &id).await?;
        if stored.as_str() != value {
            return Err(Error::CredentialsUnavailable);
        }
        Ok(id)
    }

    pub(super) async fn read_on(
        &self,
        connection: &mut SqliteConnection,
        id: &str,
    ) -> Result<Zeroizing<String>> {
        let cipher = self
            .cipher
            .as_deref()
            .ok_or(Error::CredentialsUnavailable)?;
        cipher::validate_id(id)?;
        let ciphertext: Vec<u8> =
            sqlx::query_scalar("SELECT ciphertext FROM credentials WHERE credential_ref = ?1")
                .bind(id)
                .fetch_optional(connection)
                .await
                .map_err(|_| Error::CredentialsUnavailable)?
                .ok_or(Error::CredentialsUnavailable)?;
        cipher.decrypt(id, &ciphertext)
    }

    pub(super) async fn exists_on(connection: &mut SqliteConnection, id: &str) -> Result<bool> {
        if id.is_empty() {
            return Ok(false);
        }
        Ok(
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM credentials WHERE credential_ref = ?1)",
            )
            .bind(id)
            .fetch_one(connection)
            .await?,
        )
    }

    pub(super) async fn delete_on(
        &self,
        connection: &mut SqliteConnection,
        id: &str,
    ) -> Result<()> {
        if self.cipher.is_none() {
            return Err(Error::CredentialsUnavailable);
        }
        cipher::validate_id(id)?;
        sqlx::query("DELETE FROM credentials WHERE credential_ref = ?1")
            .bind(id)
            .execute(connection)
            .await
            .map_err(|_| Error::CredentialsUnavailable)?;
        Ok(())
    }

    pub(super) async fn delete_if_unreferenced_on(
        &self,
        connection: &mut SqliteConnection,
        id: &str,
    ) -> Result<()> {
        if !Self::exists_on(&mut *connection, id).await? {
            return Ok(());
        }
        let referenced: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM channel_grants
                 WHERE credential_ref = ?1 AND status IN ('enabled', 'disabled')
             ) OR EXISTS(
                 SELECT 1 FROM model_configs
                 WHERE credential_ref = ?1
                   AND NOT EXISTS(
                       SELECT 1 FROM channel_models
                       WHERE channel_models.model_hash = model_configs.model_hash
                   )
             ) OR EXISTS(
                 SELECT 1 FROM service_settings
                 WHERE setting_key IN ('external_api', 'outbound_proxy')
                   AND json_valid(value_json)
                   AND json_extract(value_json, '$.credential_ref') = ?1
             )",
        )
        .bind(id)
        .fetch_one(&mut *connection)
        .await?;
        if !referenced {
            self.delete_on(connection, id).await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn save(&self, value: &str) -> Result<String> {
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|_| Error::CredentialsUnavailable)?;
        self.save_on(&mut connection, value).await
    }

    pub(super) async fn read(&self, id: &str) -> Result<Zeroizing<String>> {
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|_| Error::CredentialsUnavailable)?;
        self.read_on(&mut connection, id).await
    }

    #[cfg(test)]
    pub(super) async fn delete(&self, id: &str) -> Result<()> {
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(|_| Error::CredentialsUnavailable)?;
        self.delete_on(&mut connection, id).await
    }

    #[cfg(test)]
    pub(super) async fn count(&self) -> usize {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM credentials")
            .fetch_one(&self.pool)
            .await
            .unwrap();
        count as usize
    }
}

pub(super) fn validate(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 64 * 1024
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(Error::CredentialsUnavailable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[tokio::test]
    async fn encrypted_sqlite_store_round_trips_deletes_and_detects_tampering_or_row_swap() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("creds.db");
        let url = format!("sqlite://{}", db_path.display());
        let store = Store::connect(&url).await.unwrap();

        let first_secret = "sk-first-secret-value-alpha-987654321";
        let second_secret = "sk-second-secret-value-beta-123456789";
        let first_ref = store.credentials.save(first_secret).await.unwrap();
        let second_ref = store.credentials.save(second_secret).await.unwrap();
        assert_ne!(first_ref, second_ref);
        assert_eq!(store.credentials.count().await, 2);
        assert_eq!(
            store.credentials.read(&first_ref).await.unwrap().as_str(),
            first_secret
        );
        assert_eq!(
            store.credentials.read(&second_ref).await.unwrap().as_str(),
            second_secret
        );

        // Plaintext secret must never appear anywhere in the raw DB or WAL files.
        for candidate in [
            db_path.clone(),
            directory.path().join("creds.db-wal"),
            directory.path().join("creds.db-shm"),
        ] {
            if let Ok(bytes) = std::fs::read(&candidate) {
                assert!(
                    !bytes
                        .windows(first_secret.len())
                        .any(|window| window == first_secret.as_bytes()),
                    "plaintext leaked into {}",
                    candidate.display()
                );
                assert!(
                    !bytes
                        .windows(second_secret.len())
                        .any(|window| window == second_secret.as_bytes()),
                    "plaintext leaked into {}",
                    candidate.display()
                );
            }
        }

        // Swapping ciphertext between two valid credential_ref rows fails AAD authentication.
        let first_blob: Vec<u8> =
            sqlx::query_scalar("SELECT ciphertext FROM credentials WHERE credential_ref = ?1")
                .bind(&first_ref)
                .fetch_one(store.pool())
                .await
                .unwrap();
        let second_blob: Vec<u8> =
            sqlx::query_scalar("SELECT ciphertext FROM credentials WHERE credential_ref = ?1")
                .bind(&second_ref)
                .fetch_one(store.pool())
                .await
                .unwrap();
        sqlx::query("UPDATE credentials SET ciphertext = ?1 WHERE credential_ref = ?2")
            .bind(&second_blob)
            .bind(&first_ref)
            .execute(store.pool())
            .await
            .unwrap();
        assert!(matches!(
            store.credentials.read(&first_ref).await,
            Err(Error::CredentialsUnavailable)
        ));

        // Restoring original blob works, flipping 1 bit fails authentication.
        let mut flipped = first_blob.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0x01;
        sqlx::query("UPDATE credentials SET ciphertext = ?1 WHERE credential_ref = ?2")
            .bind(&flipped)
            .bind(&first_ref)
            .execute(store.pool())
            .await
            .unwrap();
        assert!(matches!(
            store.credentials.read(&first_ref).await,
            Err(Error::CredentialsUnavailable)
        ));

        sqlx::query("UPDATE credentials SET ciphertext = ?1 WHERE credential_ref = ?2")
            .bind(&first_blob)
            .bind(&first_ref)
            .execute(store.pool())
            .await
            .unwrap();
        assert_eq!(
            store.credentials.read(&first_ref).await.unwrap().as_str(),
            first_secret
        );

        // Delete removes the row cleanly.
        store.credentials.delete(&second_ref).await.unwrap();
        assert_eq!(store.credentials.count().await, 1);
        assert!(matches!(
            store.credentials.read(&second_ref).await,
            Err(Error::CredentialsUnavailable)
        ));

        // Reopening reloads credential.key and still decrypts first_ref.
        store.close().await;
        let reopened = Store::connect(&url).await.unwrap();
        assert_eq!(
            reopened
                .credentials
                .read(&first_ref)
                .await
                .unwrap()
                .as_str(),
            first_secret
        );
        reopened.close().await;
    }

    #[tokio::test]
    async fn unavailable_credentials_reject_save_read_and_delete() {
        let store = Store::connect_with_credentials("sqlite::memory:", Credentials::unavailable())
            .await
            .unwrap();
        assert!(matches!(
            store.credentials.save("secret-value").await,
            Err(Error::CredentialsUnavailable)
        ));
        let fake_id = Uuid::new_v4().to_string();
        assert!(matches!(
            store.credentials.read(&fake_id).await,
            Err(Error::CredentialsUnavailable)
        ));
        assert!(matches!(
            store.credentials.delete(&fake_id).await,
            Err(Error::CredentialsUnavailable)
        ));
        store.close().await;
    }
}
