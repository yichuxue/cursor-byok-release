//! Runs embedded SQLite migrations with enough progress data to diagnose startup failures.
mod backup;
mod credentials;
mod verify;

#[cfg(test)]
mod credential_tests;
#[cfg(test)]
mod grant_tests;
#[cfg(test)]
mod protocol_tests;
#[cfg(test)]
mod trace_blob_tests;
#[cfg(test)]
mod upgrade_tests;

use std::{
    borrow::Cow,
    future::Future,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use sqlx::{
    migrate::{MigrateError, Migration, Migrator},
    Connection, Row, SqliteConnection, SqlitePool,
};

use crate::{store::credentials::CredentialStore, Error, Result};

pub use backup::UpgradeBackup;
pub(super) use backup::{cleanup_failed_fresh_init, prepare};

const MIGRATION_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const MIGRATION_STAGE_TIMEOUT: Duration = Duration::from_secs(30);
const CREDENTIAL_STAGE_TIMEOUT: Duration = Duration::from_secs(120);

static ALL_MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MigrationLineEndings {
    Lf,
    Crlf,
}

impl MigrationLineEndings {
    fn label(self) -> &'static str {
        match self {
            Self::Lf => "lf",
            Self::Crlf => "crlf",
        }
    }
}

#[derive(Debug)]
struct AppliedMigration {
    version: i64,
    success: bool,
    checksum: Vec<u8>,
    execution_time_ns: i64,
}

fn migrator_with_line_endings(line_endings: MigrationLineEndings) -> Migrator {
    let migrations = ALL_MIGRATIONS
        .iter()
        .map(|migration| {
            let lf_sql = migration.sql.replace("\r\n", "\n");
            let sql = match line_endings {
                MigrationLineEndings::Lf => lf_sql,
                MigrationLineEndings::Crlf => lf_sql.replace('\n', "\r\n"),
            };
            Migration::new(
                migration.version,
                migration.description.clone(),
                migration.migration_type,
                Cow::Owned(sql),
                migration.no_tx,
            )
        })
        .collect::<Vec<_>>();
    Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    }
}

fn history_matches(migrator: &Migrator, applied: &[AppliedMigration]) -> bool {
    applied.iter().all(|applied| {
        applied.success
            && migrator.iter().any(|known| {
                known.version == applied.version && known.checksum.as_ref() == applied.checksum
            })
    })
}

fn select_migrator(applied: &[AppliedMigration]) -> (Migrator, MigrationLineEndings) {
    let lf = migrator_with_line_endings(MigrationLineEndings::Lf);
    if history_matches(&lf, applied) {
        return (lf, MigrationLineEndings::Lf);
    }

    let crlf = migrator_with_line_endings(MigrationLineEndings::Crlf);
    if history_matches(&crlf, applied) {
        return (crlf, MigrationLineEndings::Crlf);
    }

    // Preserve SQLx's exact validation error for dirty, unknown, or genuinely modified history.
    (lf, MigrationLineEndings::Lf)
}

async fn validated_history(
    connection: &mut SqliteConnection,
    fresh: bool,
) -> Result<(Migrator, Vec<AppliedMigration>)> {
    let applied = load_applied_migrations(connection).await?;
    if applied.is_empty() && !fresh {
        return Err(Error::Store(
            "existing database has no migration history; refusing to initialize it".into(),
        ));
    }
    let (migrator, line_endings) = select_migrator(&applied);
    tracing::info!(
        line_endings = line_endings.label(),
        "selected database migration line endings"
    );
    for (index, migration) in applied.iter().enumerate() {
        if !migration.success {
            return Err(MigrateError::Dirty(migration.version).into());
        }
        let known = migrator
            .iter()
            .nth(index)
            .filter(|known| known.version == migration.version)
            .ok_or(MigrateError::VersionMissing(migration.version))?;
        if known.checksum.as_ref() != migration.checksum {
            return Err(MigrateError::VersionMismatch(migration.version).into());
        }
        tracing::info!(
            version = migration.version,
            description = %known.description,
            execution_time_ns = migration.execution_time_ns,
            "applied database migration"
        );
    }
    Ok((migrator, applied))
}

pub(super) async fn run(
    pool: &SqlitePool,
    database_path: &Path,
    fresh: bool,
    writable: bool,
    credentials: &CredentialStore,
) -> Result<()> {
    tracing::info!("running database migrations with diagnostics");
    log_database_files(database_path);
    log_sqlite_state(pool).await?;

    let mut connection = pool.acquire().await?;
    if !writable {
        let mut transaction = connection.begin().await?;
        let (migrator, applied) = validated_history(&mut transaction, false).await?;
        transaction.commit().await?;
        if applied.len() != migrator.iter().count() {
            return Err(Error::Store(
                "read-only database requires pending migrations".into(),
            ));
        }
        return Ok(());
    }
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    let (migrator, applied) = validated_history(&mut transaction, fresh).await?;
    if applied.len() == migrator.iter().count() {
        transaction.commit().await?;
        return Ok(());
    }

    if let Some(previous) = applied.last() {
        if previous.version < 4 {
            credentials::require_linked_endpoints(&mut transaction).await?;
        }
    }

    let backup = if let Some(previous) = applied.last() {
        backup::create(&mut transaction, previous.version)
            .await
            .map_err(|error| {
                Error::Store(format!("database backup failed before upgrade: {error}"))
            })?
            .map(|path| (path, previous.version))
    } else {
        None
    };
    let mut assignments = credentials::Assignments::default();
    let result = async {
        apply_pending(
            &mut transaction,
            &migrator,
            applied.len(),
            &mut assignments,
            credentials,
        )
        .await?;
        if let Some((path, version)) = &backup {
            verify::attach(&mut transaction, path).await?;
            if *version < 4 {
                sqlx::query(
                    "UPDATE main.channel_models SET selected = 0 WHERE model_hash IN (
                        SELECT model_hash FROM original.provider_models WHERE enabled = 0)",
                )
                .execute(&mut *transaction)
                .await?;
            }
            verify::upgrade(&mut transaction, *version).await?;
            if *version < credentials::VERSION {
                run_stage_with_limits(
                    "verify protected credentials",
                    MIGRATION_HEARTBEAT_INTERVAL,
                    CREDENTIAL_STAGE_TIMEOUT,
                    credentials::verify(&mut transaction, *version, &assignments, credentials),
                )
                .await?;
            }
        }
        verify::integrity(&mut transaction).await
    }
    .await;
    let commit = match result {
        Ok(()) => transaction.commit().await.map_err(Error::from),
        Err(error) => {
            if let Err(rollback_error) = transaction.rollback().await {
                tracing::warn!(%rollback_error, "database rollback failed after migration error");
            }
            Err(error)
        }
    };
    if let Err(error) = commit {
        if backup.is_some() {
            connection.close_on_drop();
        }
        if matches!(
            error,
            Error::CredentialsUnavailable | Error::MigrationTimeout { .. }
        ) {
            return Err(error);
        }
        return Err(Error::Store(format!(
            "database upgrade rolled back: {error}"
        )));
    }
    if backup.is_some() {
        connection.close_on_drop();
    }
    tracing::info!("database migrations completed");
    Ok(())
}

async fn apply_pending(
    connection: &mut SqliteConnection,
    migrator: &Migrator,
    completed: usize,
    assignments: &mut credentials::Assignments,
    credentials: &CredentialStore,
) -> Result<()> {
    let result = async {
        for (index, migration) in migrator.iter().enumerate().skip(completed) {
            if migration.version == credentials::VERSION && completed != 0 {
                run_stage_with_limits(
                    "prepare protected credentials",
                    MIGRATION_HEARTBEAT_INTERVAL,
                    CREDENTIAL_STAGE_TIMEOUT,
                    credentials::stage(connection, assignments, credentials),
                )
                .await?;
            }
            let stage = format!("{:04} {}", migration.version, migration.description);
            let prefix = Migrator {
                migrations: Cow::Owned(migrator.iter().take(index + 1).cloned().collect()),
                ignore_missing: true,
                ..Migrator::DEFAULT
            };
            run_stage(&stage, prefix.run_direct(connection)).await?;
        }
        run_stage(
            "final migration history validation",
            migrator.run_direct(connection),
        )
        .await
    }
    .await;
    let reset = sqlx::query("PRAGMA legacy_alter_table = OFF")
        .execute(&mut *connection)
        .await;
    match (result, reset) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(error.into()),
        (Ok(()), Ok(_)) => Ok(()),
    }
}

async fn run_stage<F>(stage: &str, future: F) -> Result<()>
where
    F: Future<Output = std::result::Result<(), sqlx::migrate::MigrateError>>,
{
    run_stage_with_limits(
        stage,
        MIGRATION_HEARTBEAT_INTERVAL,
        MIGRATION_STAGE_TIMEOUT,
        future,
    )
    .await
}

async fn run_stage_with_limits<F, Failure>(
    stage: &str,
    heartbeat_interval: Duration,
    stage_timeout: Duration,
    future: F,
) -> Result<()>
where
    F: Future<Output = std::result::Result<(), Failure>>,
    Failure: Into<Error>,
{
    let started = Instant::now();
    let mut heartbeat = tokio::time::interval(heartbeat_interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await;
    let deadline = tokio::time::sleep(stage_timeout);
    tokio::pin!(deadline);
    tokio::pin!(future);

    tracing::info!(
        stage,
        timeout_seconds = stage_timeout.as_secs_f64(),
        "database migration stage started"
    );
    loop {
        tokio::select! {
            result = &mut future => {
                let elapsed_ms = started.elapsed().as_millis();
                return match result {
                    Ok(()) => {
                        tracing::info!(stage, elapsed_ms, "database migration stage completed");
                        Ok(())
                    }
                    Err(error) => {
                        tracing::error!(stage, elapsed_ms, "database migration stage failed");
                        Err(error.into())
                    }
                };
            }
            _ = heartbeat.tick() => {
                tracing::warn!(
                    stage,
                    elapsed_ms = started.elapsed().as_millis(),
                    "database migration stage is still running; the database may be locked by another process"
                );
            }
            _ = &mut deadline => {
                let elapsed_seconds = started.elapsed().as_secs();
                tracing::error!(stage, elapsed_seconds, "database migration stage timed out");
                return Err(Error::MigrationTimeout {
                    stage: stage.to_owned(),
                    timeout_seconds: stage_timeout.as_secs(),
                });
            }
        }
    }
}

async fn load_applied_migrations(
    connection: &mut SqliteConnection,
) -> Result<Vec<AppliedMigration>> {
    tracing::info!("reading database migration history");
    let table_exists: i64 = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM sqlite_master
            WHERE type = 'table' AND name = '_sqlx_migrations'
         )",
    )
    .fetch_one(&mut *connection)
    .await?;
    if table_exists == 0 {
        tracing::info!("database migration history table does not exist");
        return Ok(Vec::new());
    }

    let rows = sqlx::query(
        "SELECT version, success, checksum, execution_time
         FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(connection)
    .await?;
    tracing::info!(row_count = rows.len(), "database migration history loaded");
    rows.into_iter()
        .map(|row| {
            Ok(AppliedMigration {
                version: row.try_get("version")?,
                success: row.try_get("success")?,
                checksum: row.try_get("checksum")?,
                execution_time_ns: row.try_get("execution_time")?,
            })
        })
        .collect::<std::result::Result<Vec<_>, sqlx::Error>>()
        .map_err(Into::into)
}

async fn log_sqlite_state(pool: &SqlitePool) -> Result<()> {
    tracing::info!(
        pool_size = pool.size(),
        pool_idle = pool.num_idle(),
        "reading SQLite runtime state"
    );
    let sqlite_version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(pool)
        .await?;
    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(pool)
        .await?;
    let locking_mode: String = sqlx::query_scalar("PRAGMA locking_mode")
        .fetch_one(pool)
        .await?;
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(pool)
        .await?;
    let busy_timeout_ms: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(pool)
        .await?;
    let schema_version: i64 = sqlx::query_scalar("PRAGMA schema_version")
        .fetch_one(pool)
        .await?;
    let user_version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(pool)
        .await?;
    let page_size: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(pool)
        .await?;
    let page_count: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(pool)
        .await?;
    let freelist_count: i64 = sqlx::query_scalar("PRAGMA freelist_count")
        .fetch_one(pool)
        .await?;

    tracing::info!(
        %sqlite_version,
        %journal_mode,
        %locking_mode,
        foreign_keys,
        busy_timeout_ms,
        schema_version,
        user_version,
        page_size,
        page_count,
        freelist_count,
        "SQLite runtime state"
    );
    Ok(())
}

fn log_database_files(database_path: &Path) {
    tracing::info!(
        database_path = %database_path.display(),
        process_id = std::process::id(),
        "SQLite database files"
    );
    log_file("database", database_path);
    log_file("wal", &sidecar_path(database_path, "-wal"));
    log_file("shm", &sidecar_path(database_path, "-shm"));
    log_file("journal", &sidecar_path(database_path, "-journal"));
}

fn log_file(kind: &str, path: &Path) {
    match std::fs::metadata(path) {
        Ok(metadata) => tracing::info!(
            kind,
            path = %path.display(),
            exists = true,
            size_bytes = metadata.len(),
            readonly = metadata.permissions().readonly(),
            "SQLite file state"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => tracing::info!(
            kind,
            path = %path.display(),
            exists = false,
            "SQLite file state"
        ),
        Err(error) => {
            tracing::warn!(kind, path = %path.display(), %error, "failed to read SQLite file state")
        }
    }
}

fn sidecar_path(database_path: &Path, suffix: &str) -> PathBuf {
    let mut path = database_path.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    use super::*;

    #[test]
    fn normalized_checksums_match_the_published_lf_and_windows_crlf_migrations() {
        let lf = migrator_with_line_endings(MigrationLineEndings::Lf);
        let crlf = migrator_with_line_endings(MigrationLineEndings::Crlf);
        let lf_initial = lf.iter().find(|migration| migration.version == 1).unwrap();
        let crlf_initial = crlf
            .iter()
            .find(|migration| migration.version == 1)
            .unwrap();

        assert_eq!(
            hex::encode(lf_initial.checksum.as_ref()),
            "ddf1bc573e460bfd93ea50b60d003e8fc6bb9a1b32de71139cb0fc0d898e88c401c08c8a8b57abbe68f55927e7f004d9"
        );
        assert_eq!(
            hex::encode(crlf_initial.checksum.as_ref()),
            "7c5995693dbd5f9d50880fc874784cb67c499762abcee4a562b54c9afd8239bae125074696b78f90aca0fc136b802a2b"
        );
    }

    #[tokio::test]
    async fn lf_and_crlf_migration_histories_upgrade_without_rewriting_checksums() {
        for line_endings in [MigrationLineEndings::Lf, MigrationLineEndings::Crlf] {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap();
            let historical = migrator_with_line_endings(line_endings);
            let first_four = Migrator {
                migrations: Cow::Owned(historical.iter().take(4).cloned().collect()),
                ..Migrator::DEFAULT
            };
            first_four.run(&pool).await.unwrap();
            let checksum_before: Vec<u8> =
                sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            run(
                &pool,
                Path::new("line-ending-compatibility.db"),
                false,
                true,
                &CredentialStore::unavailable(pool.clone()),
            )
            .await
            .unwrap();

            let checksum_after: Vec<u8> =
                sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = 1")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let versions: Vec<i64> =
                sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            let checkpoint_table_exists: i64 = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM sqlite_master
                    WHERE type = 'table' AND name = 'conversation_checkpoints'
                 )",
            )
            .fetch_one(&pool)
            .await
            .unwrap();

            let argument_error_column_exists: i64 = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM pragma_table_info('tool_round_calls')
                    WHERE name = 'argument_error'
                 )",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            let config_hash_column_exists: i64 = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM pragma_table_info('model_configs')
                    WHERE name = 'config_hash'
                 )",
            )
            .fetch_one(&pool)
            .await
            .unwrap();

            assert_eq!(checksum_after, checksum_before);
            assert_eq!(
                versions,
                vec![
                    1, 2, 3, 4, 5, 6, 7, 8, 9, 1000, 1001, 1002, 1003, 1004, 1005, 1006, 1007,
                    1008, 1009, 1010, 1011, 1012, 1013, 1014, 1015, 1016, 1017, 1018, 1019, 1020,
                    1021, 1022, 1023, 1024, 1025, 1026, 1027
                ]
            );
            assert_eq!(checkpoint_table_exists, 1);
            assert_eq!(argument_error_column_exists, 1);
            assert_eq!(config_hash_column_exists, 1);
        }
    }

    #[tokio::test]
    async fn stable_identity_migration_backfills_and_uniques_config_hash() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let historical = migrator_with_line_endings(MigrationLineEndings::Lf);
        let before_identity_split = Migrator {
            migrations: Cow::Owned(historical.iter().take(9).cloned().collect()),
            ..Migrator::DEFAULT
        };
        before_identity_split.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO model_configs(
                model_hash, display_name, model_type, base_url, api_key, tooltip_data,
                model_id, created_at_ms, updated_at_ms
             ) VALUES ('legacy-id', 'Legacy', 'openai', 'https://example.com/v1/chat/completions',
                       'key', 'Legacy', 'model', 0, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();

        run(
            &pool,
            Path::new("stable-identity.db"),
            false,
            true,
            &CredentialStore::ephemeral(pool.clone()),
        )
        .await
        .unwrap();

        let config_hash: String = sqlx::query_scalar(
            "SELECT config_hash FROM model_configs WHERE model_hash = 'legacy-id'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(config_hash, "legacy-id");

        let duplicate = sqlx::query(
            "INSERT INTO model_configs(
                model_hash, display_name, model_type, base_url, credential_ref, tooltip_data,
                model_id, config_hash, created_at_ms, updated_at_ms
             ) VALUES ('other-id', 'Other', 'openai', 'https://example.com/v1/chat/completions',
                       '', 'Other', 'model', 'legacy-id', 0, 0)",
        )
        .execute(&pool)
        .await;
        assert!(duplicate
            .unwrap_err()
            .as_database_error()
            .unwrap()
            .is_unique_violation());
    }

    #[tokio::test]
    async fn channel_migration_preserves_legacy_models_and_separates_api_keys() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let historical = migrator_with_line_endings(MigrationLineEndings::Lf);
        let before_channels = Migrator {
            migrations: Cow::Owned(historical.iter().take(10).cloned().collect()),
            ..Migrator::DEFAULT
        };
        before_channels.run(&pool).await.unwrap();

        for (hash, display_name, model_id, api_key) in [
            ("legacy-openai-a", "Legacy A", "model-a", "key-a"),
            ("legacy-openai-b", "Legacy B", "model-b", "key-b"),
            ("legacy-openai-c", "Legacy C", "model-shared", "key-a"),
            ("legacy-openai-d", "Legacy D", "model-shared", "key-a"),
            ("legacy-openai-e", "Legacy E", "model-extra", "key-a"),
        ] {
            sqlx::query(
                "INSERT INTO model_configs(
                    model_hash, sort_order, display_name, model_type, base_url, use_full_url,
                    api_key, tooltip_data, model_id, openai_endpoint, created_at_ms, updated_at_ms
                 ) VALUES (?, 0, ?, 'openai', 'https://provider.example/v1', 0,
                           ?, ?, ?, '/v1/chat/completions', 1, 1)",
            )
            .bind(hash)
            .bind(display_name)
            .bind(api_key)
            .bind(display_name)
            .bind(model_id)
            .execute(&pool)
            .await
            .unwrap();
        }

        Migrator {
            migrations: Cow::Owned(
                historical
                    .iter()
                    .take_while(|step| step.version <= 1002)
                    .cloned()
                    .collect(),
            ),
            ..Migrator::DEFAULT
        }
        .run(&pool)
        .await
        .unwrap();

        let preserved = sqlx::query(
            "SELECT model_hash, display_name, model_id, api_key
             FROM model_configs ORDER BY model_hash",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.try_get::<String, _>("model_hash").unwrap(),
                row.try_get::<String, _>("display_name").unwrap(),
                row.try_get::<String, _>("model_id").unwrap(),
                row.try_get::<String, _>("api_key").unwrap(),
            )
        })
        .collect::<Vec<_>>();
        assert_eq!(
            preserved,
            vec![
                (
                    "legacy-openai-a".to_owned(),
                    "Legacy A".to_owned(),
                    "model-a".to_owned(),
                    "key-a".to_owned(),
                ),
                (
                    "legacy-openai-b".to_owned(),
                    "Legacy B".to_owned(),
                    "model-b".to_owned(),
                    "key-b".to_owned(),
                ),
                (
                    "legacy-openai-c".to_owned(),
                    "Legacy C".to_owned(),
                    "model-shared".to_owned(),
                    "key-a".to_owned(),
                ),
                (
                    "legacy-openai-d".to_owned(),
                    "Legacy D".to_owned(),
                    "model-shared".to_owned(),
                    "key-a".to_owned(),
                ),
                (
                    "legacy-openai-e".to_owned(),
                    "Legacy E".to_owned(),
                    "model-extra".to_owned(),
                    "key-a".to_owned(),
                ),
            ]
        );

        let migrated = sqlx::query(
            "SELECT channel_id, model_hash, model_id, selected, api_key
             FROM channel_models JOIN model_channels USING(channel_id)
             ORDER BY model_hash",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.try_get::<String, _>("channel_id").unwrap(),
                row.try_get::<String, _>("model_hash").unwrap(),
                row.try_get::<String, _>("model_id").unwrap(),
                row.try_get::<bool, _>("selected").unwrap(),
                row.try_get::<String, _>("api_key").unwrap(),
            )
        })
        .collect::<Vec<_>>();
        assert_eq!(migrated.len(), 5);
        assert_eq!(
            migrated
                .iter()
                .map(|(_, hash, model_id, selected, api_key)| {
                    (
                        hash.as_str(),
                        model_id.as_str(),
                        *selected,
                        api_key.as_str(),
                    )
                })
                .collect::<Vec<_>>(),
            vec![
                ("legacy-openai-a", "model-a", true, "key-a"),
                ("legacy-openai-b", "model-b", true, "key-b"),
                ("legacy-openai-c", "model-shared", true, "key-a"),
                ("legacy-openai-d", "model-shared", true, "key-a"),
                ("legacy-openai-e", "model-extra", true, "key-a"),
            ]
        );
        let channel_for = |hash: &str| {
            migrated
                .iter()
                .find(|(_, model_hash, ..)| model_hash == hash)
                .unwrap()
                .0
                .clone()
        };
        assert_eq!(
            channel_for("legacy-openai-a"),
            channel_for("legacy-openai-e")
        );
        assert_ne!(
            channel_for("legacy-openai-a"),
            channel_for("legacy-openai-b")
        );
        assert_ne!(
            channel_for("legacy-openai-c"),
            channel_for("legacy-openai-d")
        );
    }

    #[tokio::test]
    async fn upgraded_legacy_models_remain_editable_and_deletable_in_gpui() {
        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("upgrade.db");
        let database_url = format!("sqlite://{}", database_path.display());
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&database_path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        let historical = migrator_with_line_endings(MigrationLineEndings::Lf);
        let before_channels = Migrator {
            migrations: Cow::Owned(historical.iter().take(10).cloned().collect()),
            ..Migrator::DEFAULT
        };
        before_channels.run(&pool).await.unwrap();
        for (hash, display_name, model_id) in [
            ("legacy-a", "Legacy A", "model-a"),
            ("legacy-b", "Legacy B", "model-b"),
        ] {
            sqlx::query(
                "INSERT INTO model_configs(
                    model_hash, sort_order, display_name, model_type, base_url, use_full_url,
                    api_key, tooltip_data, model_id, openai_endpoint, created_at_ms, updated_at_ms
                 ) VALUES (?, 0, ?, 'openai', 'https://provider.example/v1', 0,
                           'shared-key', ?, ?, '/v1/chat/completions', 1, 1)",
            )
            .bind(hash)
            .bind(display_name)
            .bind(display_name)
            .bind(model_id)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;

        let store = crate::store::Store::connect(&database_url).await.unwrap();
        let original_a = store.model("legacy-a").await.unwrap().unwrap();
        let original_b = store.model("legacy-b").await.unwrap().unwrap();
        assert_eq!(original_a.model_id, "model-a");
        assert_eq!(original_b.model_id, "model-b");
        let channel_id = original_a.channel_id.as_deref().unwrap();
        let channel = store
            .channel_catalog()
            .await
            .unwrap()
            .0
            .into_iter()
            .find(|channel| channel.id == channel_id)
            .unwrap();

        store.set_default_model_id(Some("legacy-a")).await.unwrap();
        store
            .start_llm_call(&crate::model::NewLlmCall {
                call_id: "call-before-edit".into(),
                run_id: "run-before-edit".into(),
                conversation_id: "conversation-before-edit".into(),
                provider_call_index: 0,
                model_hash: "legacy-a".into(),
                provider_type: crate::model::ProviderType::OpenAiChat,
                provider_url: original_a.base_url.clone(),
                request_type: crate::model::ProviderType::OpenAiChat,
                request_url: original_a.request_url().unwrap(),
                model_id: original_a.model_id.clone(),
                display_name: original_a.display_name.clone(),
                selection_reason: None,
                reasoning_effort: None,
                fast: false,
                context_window_tokens: None,
                message_count: 0,
                tool_count: 0,
                detailed: false,
            })
            .await
            .unwrap();

        let edited = crate::model::ModelConfigInput {
            sort_order: original_a.sort_order,
            display_name: "Renamed A".into(),
            group_name: original_a.group_name.clone(),
            model_type: original_a.model_type,
            base_url: original_a.base_url.clone(),
            use_full_url: original_a.use_full_url,
            api_key: String::new(),
            tooltip_data: "Updated notes".into(),
            model_id: "renamed-model-a".into(),
            reasoning_effort: original_a.reasoning_effort.clone(),
            openai_endpoint: original_a.openai_endpoint.clone(),
            openai_extra_params_enabled: original_a.openai_extra_params_enabled,
            openai_extra_params: original_a.openai_extra_params.clone(),
            custom_headers_enabled: original_a.custom_headers_enabled,
            custom_headers: original_a.custom_headers.clone(),
            anthropic_extra_params_enabled: original_a.anthropic_extra_params_enabled,
            anthropic_extra_params: original_a.anthropic_extra_params.clone(),
            context_window_tokens: original_a.context_window_tokens,
            max_completion_tokens: original_a.max_completion_tokens,
            anthropic_max_tokens: original_a.anthropic_max_tokens,
            anthropic_thinking_effort: original_a.anthropic_thinking_effort.clone(),
            thinking_budget_tokens: original_a.thinking_budget_tokens,
        };
        let updated = store
            .update_model("legacy-a", &edited, Some(&channel.revision))
            .await
            .unwrap();
        assert_eq!(updated.model_hash, "legacy-a");
        assert_eq!(updated.model_id, "renamed-model-a");
        assert_eq!(
            store.model("legacy-b").await.unwrap().unwrap().model_id,
            "model-b"
        );
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some("legacy-a")
        );

        let history_hash: String = sqlx::query_scalar(
            "SELECT model_hash FROM llm_calls WHERE call_id = 'call-before-edit'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(history_hash, "legacy-a");

        assert!(store
            .delete_model("legacy-a", Some(&channel.revision))
            .await
            .is_err());
        let refreshed = store
            .channel_catalog()
            .await
            .unwrap()
            .0
            .into_iter()
            .find(|channel| channel.id == channel_id)
            .unwrap();
        assert_ne!(refreshed.revision, channel.revision);
        store
            .delete_model("legacy-a", Some(&refreshed.revision))
            .await
            .unwrap();
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some("legacy-b")
        );
        assert!(store.model("legacy-a").await.unwrap().is_none());
        assert_eq!(
            store.model("legacy-b").await.unwrap().unwrap().model_id,
            "model-b"
        );
        let retained_history: String = sqlx::query_scalar(
            "SELECT model_hash FROM llm_calls WHERE call_id = 'call-before-edit'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(retained_history, "legacy-a");
    }

    #[test]
    fn sqlite_sidecar_paths_preserve_the_database_path() {
        let database = Path::new(r"C:\Users\Test User\cursor-byok.db");
        assert_eq!(
            sidecar_path(database, "-wal"),
            PathBuf::from(r"C:\Users\Test User\cursor-byok.db-wal")
        );
    }

    #[tokio::test]
    async fn stalled_migration_stage_returns_a_timeout_error() {
        let result = run_stage_with_limits(
            "0006 rename revisions to checkpoints",
            Duration::from_millis(2),
            Duration::from_millis(10),
            std::future::pending::<Result<()>>(),
        )
        .await;

        assert!(matches!(
            result,
            Err(Error::MigrationTimeout { stage, .. })
                if stage == "0006 rename revisions to checkpoints"
        ));
    }
}
