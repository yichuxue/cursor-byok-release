//! Initializes and configures SQLite storage.
use std::{fs::File, str::FromStr, sync::Arc, time::Duration};

use sqlx::{
    sqlite::{
        SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePoolOptions,
        SqliteSynchronous,
    },
    Connection, SqlitePool,
};

use crate::{Config, Error, Result};

use super::{credentials::CredentialStore, migrations, writer::WriteCoordinator, Credentials};

#[derive(Clone)]
pub struct Store {
    pub(crate) pool: SqlitePool,
    pub(super) credentials: CredentialStore,
    database_lock: Arc<parking_lot::Mutex<Option<File>>>,
    pub(crate) writes: WriteCoordinator,
    pub(super) model_access: Arc<tokio::sync::RwLock<()>>,
    pub(super) grant_runtime: Arc<super::channels::GrantRuntime>,
    pub(crate) call_changes: tokio::sync::watch::Sender<()>,
    pub(crate) pending_cancellations: tokio_util::task::TaskTracker,
}

impl Store {
    pub(crate) async fn for_config(config: &Config) -> Result<Self> {
        Self::connect_with_credentials(&config.database_url, config.credentials.clone()).await
    }

    pub async fn connect(database_url: &str) -> Result<Self> {
        Self::connect_with_credentials(database_url, Credentials::default()).await
    }

    pub async fn connect_with_credentials(
        database_url: &str,
        credentials: Credentials,
    ) -> Result<Self> {
        let writable = !is_read_only_url(database_url);
        let mut options = SqliteConnectOptions::from_str(database_url)?
            .foreign_keys(true)
            .with_regexp()
            .busy_timeout(Duration::from_secs(5));
        if writable {
            options = options
                .journal_mode(SqliteJournalMode::Wal)
                // In WAL mode NORMAL keeps every committed transaction across an app
                // crash. Only an OS crash or a power loss can roll back the last commits.
                .synchronous(SqliteSynchronous::Normal);
        }
        let database_path = options.get_filename().to_owned();
        let prepared = migrations::prepare(&database_path, database_url, writable).map_err(
            |error| match error {
                Error::Io(error) => Error::Store(format!("cannot prepare database: {error}")),
                other => other,
            },
        )?;
        let file_backed = prepared.file_backed;
        let create = prepared.create;
        let database_lock = Arc::new(parking_lot::Mutex::new(prepared.lock));
        let resolved_credentials = match credentials.resolve(&database_path, file_backed, writable)
        {
            Ok(resolved) => resolved,
            Err(error) => {
                if file_backed && create {
                    migrations::cleanup_failed_fresh_init(&database_path, &database_lock);
                } else {
                    release_lock(&database_lock);
                }
                return Err(error);
            }
        };
        let pool_lock = database_lock.clone();
        let pool = match SqlitePoolOptions::new()
            .max_connections(8)
            .after_release(move |connection, _metadata| {
                let _lease = &pool_lock;
                Box::pin(async move { Ok(connection_can_be_reused(connection).await) })
            })
            .connect_with(options.clone().create_if_missing(create))
            .await
        {
            Ok(pool) => pool,
            Err(error) => {
                resolved_credentials.cleanup_created(&database_path);
                if file_backed && create {
                    migrations::cleanup_failed_fresh_init(&database_path, &database_lock);
                } else {
                    release_lock(&database_lock);
                }
                return Err(error.into());
            }
        };
        if file_backed {
            pool.set_connect_options(options.create_if_missing(false));
        }
        let credentials = resolved_credentials.attach(pool.clone());
        if let Err(error) =
            migrations::run(&pool, &database_path, create, writable, &credentials).await
        {
            close_pool(&pool).await;
            resolved_credentials.cleanup_created(&database_path);
            if file_backed && create {
                migrations::cleanup_failed_fresh_init(&database_path, &database_lock);
            } else {
                release_lock(&database_lock);
            }
            return Err(error);
        }
        if file_backed && !create && writable {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query("UPDATE llm_calls SET status = 'interrupted' WHERE status = 'running'")
                .execute(&mut *transaction)
                .await?;
            sqlx::query(
                "UPDATE llm_call_attempts SET status = 'interrupted' WHERE status = 'running'",
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "UPDATE cursor_run_traces SET status = 'interrupted'
                 WHERE route = 'cursor_official' AND status = 'running'",
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "UPDATE cursor_run_traces SET detail_status = 'incomplete',
                    detail_error = COALESCE(detail_error, 'worker_shutdown')
                 WHERE detail_status = 'recording'",
            )
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
        }
        Ok(Self {
            pool,
            credentials,
            database_lock,
            writes: WriteCoordinator::default(),
            model_access: Default::default(),
            grant_runtime: Default::default(),
            call_changes: Default::default(),
            pending_cancellations: Default::default(),
        })
    }

    pub async fn close(&self) {
        self.pending_cancellations.close();
        self.pending_cancellations.wait().await;
        close_pool(&self.pool).await;
        release_lock(&self.database_lock);
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    #[cfg(test)]
    pub(crate) fn replace_pool(&mut self, pool: SqlitePool) {
        self.credentials.set_pool(pool.clone());
        self.pool = pool;
    }
}

fn is_read_only_url(database_url: &str) -> bool {
    let (_, params) = database_url.split_once('?').unwrap_or((database_url, ""));
    url::form_urlencoded::parse(params.as_bytes())
        .any(|(key, value)| key == "mode" && value == "ro")
}

fn release_lock(database_lock: &parking_lot::Mutex<Option<File>>) {
    if let Some(lock) = database_lock.lock().take() {
        if let Err(error) = lock.unlock() {
            tracing::warn!(%error, "failed to release database instance lock explicitly");
        }
    }
}

/// SQLx's `Pool::close()` can return before popping a connection returned to
/// `idle_conns` during its last permit wait. Loop until `pool.size() == 0` so
/// every SQLite worker thread has dropped its file handle (required on Windows
/// before renaming or deleting the database file).
async fn close_pool(pool: &SqlitePool) {
    loop {
        pool.close().await;
        if pool.size() == 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// SQLx queues rollback on transaction drop, but runs `after_release` before
/// the pool's own ping. Wait for the SQLite worker to drain pending rollbacks
/// before discarding a connection that still has an open transaction.
async fn connection_can_be_reused(connection: &mut SqliteConnection) -> bool {
    if !connection.is_in_transaction() {
        return true;
    }
    connection.ping().await.is_ok() && !connection.is_in_transaction()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn close_releases_database_lock_even_if_a_file_handle_was_cloned() {
        let directory = tempfile::tempdir().unwrap();
        let database_url = format!("sqlite://{}", directory.path().join("lock.db").display());
        let store = Store::connect(&database_url).await.unwrap();
        let cloned_handle = store
            .database_lock
            .lock()
            .as_ref()
            .unwrap()
            .try_clone()
            .unwrap();
        assert!(Store::connect(&database_url).await.is_err());

        store.close().await;

        let reopened = Store::connect(&database_url).await.unwrap();
        reopened.close().await;
        drop(cloned_handle);
    }

    #[tokio::test]
    async fn failed_fresh_init_cleans_lock_and_sidecars_so_retry_succeeds() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("fresh.db");
        let readonly_url = format!("sqlite://{}?mode=ro", db_path.display());
        let normal_url = format!("sqlite://{}", db_path.display());

        // 1. Failing during connect_with() on fresh init must clean up `.lock` so retry succeeds.
        assert!(Store::connect(&readonly_url).await.is_err());
        assert!(!db_path.exists());
        assert!(!directory.path().join("fresh.db.lock").exists());

        // 2. Failing after DB + WAL/SHM creation (e.g. during migrations::run) must also clean up.
        let prepared = migrations::prepare(&db_path, &normal_url, true).unwrap();
        assert!(prepared.file_backed && prepared.create);
        let database_lock = Arc::new(parking_lot::Mutex::new(prepared.lock));
        let options = SqliteConnectOptions::from_str(&normal_url)
            .unwrap()
            .journal_mode(SqliteJournalMode::Wal)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        // Force migrations::run to fail by claiming it is not a fresh DB (empty history).
        assert!(migrations::run(
            &pool,
            &db_path,
            false,
            true,
            &CredentialStore::ephemeral(pool.clone())
        )
        .await
        .is_err());
        close_pool(&pool).await;
        migrations::cleanup_failed_fresh_init(&db_path, &database_lock);
        for name in [
            "fresh.db",
            "fresh.db-wal",
            "fresh.db-shm",
            "fresh.db-journal",
            "fresh.db.lock",
        ] {
            assert!(
                !directory.path().join(name).exists(),
                "{name} was left behind after failed fresh init"
            );
        }

        // Subsequent launch on the same directory must succeed cleanly.
        let recovered = Store::connect(&normal_url).await.unwrap();
        recovered.close().await;
    }

    #[tokio::test]
    async fn readonly_connect_opens_up_to_date_database_without_creating_lock_or_keyfile() {
        use crate::model::{ChannelInput, ProviderType};
        use crate::store::credentials::keyfile::KEY_FILE_NAME;

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("readonly.db");
        let lock_path = directory.path().join("readonly.db.lock");
        let key_path = directory.path().join(KEY_FILE_NAME);
        let normal_url = format!("sqlite://{}", db_path.display());
        let readonly_url = format!("sqlite://{}?mode=ro", db_path.display());

        let store = Store::connect(&normal_url).await.unwrap();
        store
            .save_channel(
                ChannelInput {
                    id: None,
                    name: "ReadOnly".into(),
                    protocol: ProviderType::OpenAiChat,
                    base_url: "https://readonly.invalid/v1".into(),
                    use_full_url: false,
                    api_key: "readonly-fixture-key".into(),
                },
                &["model-ro".into()],
            )
            .await
            .unwrap();
        let model_hash = store.model_summaries().await.unwrap()[0].model_hash.clone();
        store.close().await;
        let _ = std::fs::remove_file(&lock_path);

        // Up-to-date DB opens cleanly with ?mode=ro, does not create .lock, and decrypts via credential.key.
        let readonly = Store::connect(&readonly_url).await.unwrap();
        assert!(!lock_path.exists());
        let summaries = readonly.model_summaries().await.unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].model_hash, model_hash);
        let binding = readonly.model_binding(&model_hash).await.unwrap().unwrap();
        assert_eq!(
            readonly.model_api_key(&binding).await.unwrap(),
            "readonly-fixture-key"
        );
        readonly.close().await;

        // Without credential.key, ?mode=ro still opens for metadata without creating keyfile or .lock.
        std::fs::remove_file(&key_path).unwrap();
        let readonly_no_key = Store::connect(&readonly_url).await.unwrap();
        assert!(!lock_path.exists());
        assert!(!key_path.exists());
        assert_eq!(readonly_no_key.model_summaries().await.unwrap().len(), 1);
        let binding = readonly_no_key
            .model_binding(&model_hash)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            readonly_no_key.model_api_key(&binding).await,
            Err(Error::CredentialsUnavailable)
        ));
        readonly_no_key.close().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lock_symlink_is_rejected_without_following_target() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("linked.db");
        let target = directory.path().join("decoy");
        std::fs::write(&target, b"untouched").unwrap();
        std::os::unix::fs::symlink(&target, directory.path().join("linked.db.lock")).unwrap();
        let url = format!("sqlite://{}", db_path.display());
        let error = Store::connect(&url).await.err().unwrap();
        assert!(
            error.to_string().contains("regular files"),
            "unexpected error: {error}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
    }

    #[tokio::test]
    async fn a_clean_connection_is_reused() {
        let mut connection = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        assert!(connection_can_be_reused(&mut connection).await);
    }

    #[tokio::test]
    async fn a_dropped_transaction_finishes_its_queued_rollback_before_reuse() -> Result<()> {
        let mut connection = SqliteConnection::connect("sqlite::memory:").await?;
        sqlx::query("CREATE TABLE sample (value INTEGER)")
            .execute(&mut connection)
            .await?;
        let (release, wait) = std::sync::mpsc::channel();
        connection.lock_handle().await?.set_rollback_hook(move || {
            let _ = wait.recv_timeout(Duration::from_secs(5));
        });
        let mut transaction = connection.begin().await?;
        sqlx::query("INSERT INTO sample VALUES (1)")
            .execute(&mut *transaction)
            .await?;
        drop(transaction);

        let mut check = Box::pin(connection_can_be_reused(&mut connection));
        assert!(futures_util::poll!(&mut check).is_pending());
        release.send(()).unwrap();
        assert!(
            check.await,
            "a queued rollback must not close a clean connection"
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sample")
            .fetch_one(&mut connection)
            .await?;
        assert_eq!(count, 0);
        Ok(())
    }

    #[tokio::test]
    async fn a_leaked_transaction_is_not_reused() {
        let mut connection = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        let mut transaction = connection.begin().await.unwrap();
        assert!(!connection_can_be_reused(&mut transaction).await);
        let _ = transaction.rollback().await;
    }

    #[tokio::test]
    async fn reopening_marks_unfinished_trace_details_without_changing_terminal_results() {
        let directory = tempfile::tempdir().unwrap();
        let database_url = format!("sqlite://{}", directory.path().join("traces.db").display());
        let store = Store::connect(&database_url).await.unwrap();
        for route in ["cursor_official", "local_byok"] {
            for status in ["running", "completed", "error", "cancelled"] {
                for detail_status in ["unknown", "recording", "complete", "incomplete"] {
                    let request_id = format!("{route}-{status}-{detail_status}");
                    sqlx::query(
                        "INSERT INTO cursor_run_traces (
                            request_id, route, status, detail_status, detail_error,
                            received_at_ms, finished_at_ms, http_status, error_message,
                            request_bytes, response_bytes, response_event_count
                         ) VALUES (?, ?, ?, ?, ?, 100, ?, 202, ?, 11, 22, 3)",
                    )
                    .bind(request_id)
                    .bind(route)
                    .bind(status)
                    .bind(detail_status)
                    .bind((detail_status == "incomplete").then_some("sequence_gap"))
                    .bind((status != "running").then_some(200_i64))
                    .bind((status == "error").then_some("provider result"))
                    .execute(store.pool())
                    .await
                    .unwrap();
                }
            }
        }
        store.close().await;

        for _restart in 0..2 {
            let reopened = Store::connect(&database_url).await.unwrap();
            for route in ["cursor_official", "local_byok"] {
                for status in ["running", "completed", "error", "cancelled"] {
                    for detail_status in ["unknown", "recording", "complete", "incomplete"] {
                        let request_id = format!("{route}-{status}-{detail_status}");
                        let trace = reopened.cursor_trace(&request_id).await.unwrap().unwrap();
                        let expected_status = if route == "cursor_official" && status == "running" {
                            "interrupted"
                        } else {
                            status
                        };
                        assert_eq!(trace.status, expected_status, "{request_id}");
                        assert_eq!(
                            trace.detail_status,
                            if detail_status == "recording" {
                                "incomplete"
                            } else {
                                detail_status
                            },
                            "{request_id}"
                        );
                        assert_eq!(
                            trace.detail_error.as_deref(),
                            match detail_status {
                                "recording" => Some("worker_shutdown"),
                                "incomplete" => Some("sequence_gap"),
                                _ => None,
                            },
                            "{request_id}"
                        );
                        assert_eq!(trace.received_at_ms, 100);
                        assert_eq!(trace.finished_at_ms, (status != "running").then_some(200));
                        assert_eq!(trace.http_status, Some(202));
                        assert_eq!(
                            trace.error_message.as_deref(),
                            (status == "error").then_some("provider result")
                        );
                        assert_eq!(trace.request_bytes, 11);
                        assert_eq!(trace.response_bytes, 22);
                        assert_eq!(trace.response_event_count, 3);
                    }
                }
            }
            reopened.close().await;
        }
    }
}
