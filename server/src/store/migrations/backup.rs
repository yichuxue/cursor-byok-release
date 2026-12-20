mod inventory;

use std::{
    fs::{self, File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;

use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use super::{sidecar_path, verify};
#[cfg(windows)]
use crate::store::windows_file::inspect;
use crate::{store::now_ms, Error, Result};

pub use inventory::UpgradeBackup;

const MAIN_FILE: &str = "SELECT file FROM pragma_database_list WHERE name = 'main'";

fn backup_stem(version: i64, created_at_ms: i64, id: uuid::Uuid) -> String {
    format!("v{version:04}-{created_at_ms}-{id}")
}

#[cfg(windows)]
fn database_file(path: &Path) -> Result<Option<fs::Metadata>> {
    let file = match File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    inspect(&file, false)?;
    Ok(Some(file.metadata()?))
}

#[cfg(not(windows))]
fn database_file(path: &Path) -> Result<Option<fs::Metadata>> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() {
        return Err(Error::Store(
            "database and lock must be regular files, not symbolic links".into(),
        ));
    }
    #[cfg(unix)]
    if metadata.nlink() != 1 {
        return Err(Error::Store(
            "database and lock must not have multiple hard links".into(),
        ));
    }
    Ok(Some(metadata))
}

fn is_memory(path: &Path, url: &str) -> Result<bool> {
    let (base, params) = url.split_once('?').unwrap_or((url, ""));
    if base
        .trim_start_matches("sqlite://")
        .trim_start_matches("sqlite:")
        == ":memory:"
        || url::form_urlencoded::parse(params.as_bytes())
            .any(|(key, value)| key == "mode" && value == "memory")
    {
        return Ok(true);
    }
    if path.as_os_str().is_empty()
        || path == Path::new(":memory:")
        || path.as_os_str().as_encoded_bytes().starts_with(b"file:")
    {
        return Err(Error::Store(
            "expected a database filename, not a temporary database or nested SQLite URI".into(),
        ));
    }

    Ok(false)
}

fn remove_file_if_exists(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "failed to remove temporary database file");
        }
    }
}

fn lock_exclusive(lock: &File) -> Result<()> {
    #[cfg(windows)]
    inspect(lock, false)?;
    lock.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => Error::Store(
            "another Cursor BYOK process is using this database; close it and retry".into(),
        ),
        TryLockError::Error(error) => error.into(),
    })
}

fn inspect_lock_file(lock: &File) -> Result<()> {
    #[cfg(windows)]
    {
        inspect(lock, false)?;
    }
    #[cfg(not(windows))]
    {
        let metadata = lock.metadata()?;
        if !metadata.is_file() {
            return Err(Error::Store(
                "database and lock must be regular files, not symbolic links".into(),
            ));
        }
        #[cfg(unix)]
        if metadata.nlink() != 1 {
            return Err(Error::Store(
                "database and lock must not have multiple hard links".into(),
            ));
        }
    }
    Ok(())
}

fn lock_options(write: bool) -> fs::OpenOptions {
    let mut options = File::options();
    options.read(true).write(write);
    #[cfg(unix)]
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    #[cfg(windows)]
    options
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    options
}

fn open_existing_lock(lock_path: &Path) -> Result<File> {
    lock_options(true).open(lock_path).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
            return Error::Store(
                "database and lock must be regular files, not symbolic links".into(),
            );
        }
        error.into()
    })
}

pub(in crate::store) fn cleanup_failed_fresh_init(
    path: &Path,
    lock: &parking_lot::Mutex<Option<File>>,
) {
    for target in [
        path.to_path_buf(),
        sidecar_path(path, "-wal"),
        sidecar_path(path, "-shm"),
        sidecar_path(path, "-journal"),
    ] {
        remove_file_if_exists(&target);
    }
    let lock_path = sidecar_path(path, ".lock");
    remove_file_if_exists(&lock_path);
    if let Some(file) = lock.lock().take() {
        if let Err(error) = file.unlock() {
            tracing::warn!(%error, "failed to release database instance lock explicitly");
        }
        drop(file);
        #[cfg(windows)]
        remove_file_if_exists(&lock_path);
    }
}

pub(in crate::store) struct PreparedDatabase {
    pub(in crate::store) lock: Option<File>,
    pub(in crate::store) file_backed: bool,
    pub(in crate::store) create: bool,
}

pub(in crate::store) fn prepare(
    path: &Path,
    url: &str,
    writable: bool,
) -> Result<PreparedDatabase> {
    if is_memory(path, url)? {
        return Ok(PreparedDatabase {
            lock: None,
            file_backed: false,
            create: true,
        });
    }
    if !writable {
        let Some(metadata) = database_file(path)? else {
            return Err(Error::Store(
                "existing database is missing; restore it before starting Cursor BYOK".into(),
            ));
        };
        if metadata.len() == 0 {
            return Err(Error::Store(
                "the existing database is empty or inaccessible".into(),
            ));
        }
        #[cfg(windows)]
        for suffix in ["-wal", "-shm", "-journal"] {
            database_file(&sidecar_path(path, suffix))?;
        }
        return Ok(PreparedDatabase {
            lock: None,
            file_backed: true,
            create: false,
        });
    }
    let lock_path = sidecar_path(path, ".lock");
    let (lock, first_open) = match lock_options(true).create_new(true).open(&lock_path) {
        Ok(file) => (file, true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            (open_existing_lock(&lock_path)?, false)
        }
        Err(error) => return Err(error.into()),
    };
    let mut locked = false;
    let outcome = (|| -> Result<bool> {
        inspect_lock_file(&lock)?;
        lock_exclusive(&lock)?;
        locked = true;
        let database = database_file(path)?;
        if let Some(metadata) = database {
            if metadata.len() == 0 {
                return Err(Error::Store(
                    "the existing database is empty or inaccessible".into(),
                ));
            }
            #[cfg(windows)]
            for suffix in ["-wal", "-shm", "-journal"] {
                database_file(&sidecar_path(path, suffix))?;
            }
            return Ok(false);
        }
        let missing = || {
            Error::Store(
                "existing database is missing; restore it before starting Cursor BYOK".into(),
            )
        };
        if !first_open {
            return Err(missing());
        }
        for suffix in ["-wal", "-shm", "-journal", ".backups"] {
            match sidecar_path(path, suffix).symlink_metadata() {
                Ok(_) => return Err(missing()),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(true)
    })();
    match outcome {
        Ok(create) => Ok(PreparedDatabase {
            lock: Some(lock),
            file_backed: true,
            create,
        }),
        Err(error) => {
            if first_open {
                remove_file_if_exists(&lock_path);
            }
            if locked {
                let _ = lock.unlock();
            }
            drop(lock);
            #[cfg(windows)]
            if first_open {
                remove_file_if_exists(&lock_path);
            }
            Err(error)
        }
    }
}

fn directory(database: &Path) -> Result<PathBuf> {
    let path = sidecar_path(database, ".backups");
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    if let Err(error) = builder.create(&path) {
        if error.kind() != ErrorKind::AlreadyExists {
            return Err(error.into());
        }
        let metadata = path.symlink_metadata()?;
        if !metadata.is_dir() {
            return Err(Error::Store(
                "database backup path must be a private directory".into(),
            ));
        }
        #[cfg(unix)]
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(Error::Store(
                "database backup directory must be private to the current user".into(),
            ));
        }
    }
    Ok(path)
}

pub(super) async fn create(writer: &mut SqliteConnection, version: i64) -> Result<Option<PathBuf>> {
    let source: String = sqlx::query_scalar(MAIN_FILE).fetch_one(writer).await?;
    if source.is_empty() {
        return Ok(None);
    }
    let folder = directory(Path::new(&source))?;
    let name = backup_stem(version, now_ms(), uuid::Uuid::new_v4());
    let partial = folder.join(format!("{name}.partial"));
    let complete = folder.join(format!("{name}.db"));
    let result = write_verified_backup(&source, &folder, &partial, &complete, version).await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    result?;
    tracing::info!(path = %complete.display(), version, "verified pre-upgrade database backup");
    Ok(Some(complete))
}

async fn write_verified_backup(
    source: &str,
    #[cfg_attr(not(unix), allow(unused_variables))] folder: &Path,
    partial: &Path,
    complete: &Path,
    version: i64,
) -> Result<()> {
    let options = SqliteConnectOptions::new().filename(source).read_only(true);
    let mut reader = SqliteConnection::connect_with(&options).await?;
    let vacuum = sqlx::query("VACUUM main INTO ?")
        .bind(
            partial
                .to_str()
                .ok_or_else(|| Error::Store("invalid backup path".into()))?,
        )
        .execute(&mut reader)
        .await;
    let close = reader.close().await;
    vacuum?;
    close?;

    let mut snapshot = SqliteConnection::connect_with(&options.filename(partial)).await?;
    let checked = async {
        verify::integrity(&mut snapshot).await?;
        let actual: Option<i64> =
            sqlx::query_scalar("SELECT MAX(version) FROM main._sqlx_migrations")
                .fetch_one(&mut snapshot)
                .await?;
        Ok::<_, Error>(actual)
    }
    .await;
    let close = snapshot.close().await;
    let actual = checked?;
    close?;
    if actual != Some(version) {
        return Err(Error::Store(
            "backup does not match the original database version".into(),
        ));
    }
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(partial)
        .await?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(partial, complete).await?;
    #[cfg(unix)]
    {
        tokio::fs::File::open(folder).await?.sync_all().await?;
        if let Some(parent) = folder.parent() {
            tokio::fs::File::open(parent).await?.sync_all().await?;
        }
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn normal_open_rejects_linked_database_lock_and_sidecars() {
        for suffix in ["", ".lock", "-wal", "-shm", "-journal"] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("fixture.db");
            let url = format!("sqlite://{}", path.display());
            fs::write(&path, b"database").unwrap();
            for file in [".lock", "-wal", "-shm", "-journal"] {
                fs::write(sidecar_path(&path, file), []).unwrap();
            }
            drop(prepare(&path, &url, true).unwrap());
            fs::hard_link(sidecar_path(&path, suffix), directory.path().join("alias")).unwrap();
            assert!(prepare(&path, &url, true).is_err(), "normal open: {suffix}");
        }
    }
}
