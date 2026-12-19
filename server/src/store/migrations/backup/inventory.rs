use std::{
    cmp::Reverse,
    path::Path,
    time::{Duration, Instant},
};

use serde::Serialize;
use tokio::sync::Semaphore;
use uuid::{Uuid, Variant, Version};

use super::{backup_stem, sidecar_path, MAIN_FILE};
use crate::{store::Store, Error, Result};

#[cfg(test)]
mod tests;

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ENTRIES: usize = 4096;
const MAX_BACKUPS: usize = 1000;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
static SCANS: Semaphore = Semaphore::const_new(4);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct UpgradeBackup {
    pub version: i64,
    pub created_at_ms: i64,
    pub bytes: i64,
}

fn unavailable() -> Error {
    Error::Store("upgrade backup inventory unavailable".into())
}

impl Store {
    pub async fn upgrade_backups(&self) -> Result<Vec<UpgradeBackup>> {
        let deadline = Instant::now() + TIMEOUT;
        tokio::time::timeout(TIMEOUT, async {
            let source: String = sqlx::query_scalar(MAIN_FILE)
                .fetch_one(&self.pool)
                .await
                .map_err(|_| unavailable())?;
            if source.is_empty() {
                return Ok(Vec::new());
            }
            let permit = SCANS.acquire().await.map_err(|_| unavailable())?;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let mut inventory = Inventory {
                    deadline,
                    scanned: 0,
                    backups: Vec::new(),
                };
                inventory.scan(&sidecar_path(Path::new(&source), ".backups"))?;
                inventory.backups.sort_unstable_by_key(|entry| {
                    Reverse((entry.created_at_ms, entry.version, entry.bytes))
                });
                Ok(inventory.backups)
            })
            .await
            .map_err(|_| unavailable())?
        })
        .await
        .map_err(|_| unavailable())?
    }
}

fn parse_name(name: &str) -> Option<(i64, i64)> {
    let stem = name.strip_suffix(".db")?;
    let (version, rest) = stem.strip_prefix('v')?.split_once('-')?;
    let (created, id) = rest.split_once('-')?;
    let version = version.parse::<i64>().ok()?;
    let created = created.parse::<i64>().ok()?;
    let id = Uuid::parse_str(id).ok()?;
    if id.get_variant() != Variant::RFC4122
        || id.get_version() != Some(Version::Random)
        || !(1..=8_640_000_000_000_000).contains(&created)
        || !(1..=MAX_SAFE_INTEGER).contains(&version)
        || !super::super::ALL_MIGRATIONS
            .iter()
            .any(|migration| migration.version == version)
        || stem != backup_stem(version, created, id)
    {
        return None;
    }
    Some((version, created))
}

struct Inventory {
    deadline: Instant,
    scanned: usize,
    backups: Vec<UpgradeBackup>,
}

impl Inventory {
    fn visit(
        &mut self,
        name: Option<&str>,
        size: impl FnOnce() -> Result<Option<i64>>,
    ) -> Result<()> {
        if Instant::now() >= self.deadline {
            return Err(unavailable());
        }
        if self.scanned >= MAX_ENTRIES {
            return Err(Error::Capacity(
                "upgrade backup directory exceeds 4096 entries",
            ));
        }
        self.scanned += 1;
        let Some((version, created_at_ms)) = name.and_then(parse_name) else {
            return Ok(());
        };
        let Some(bytes) = size()?.filter(|bytes| (1..=MAX_SAFE_INTEGER).contains(bytes)) else {
            return Ok(());
        };
        if self.backups.len() >= MAX_BACKUPS {
            return Err(Error::Capacity(
                "upgrade backup inventory exceeds 1000 files",
            ));
        }
        self.backups.push(UpgradeBackup {
            version,
            created_at_ms,
            bytes,
        });
        Ok(())
    }

    #[cfg(unix)]
    fn scan(&mut self, path: &Path) -> Result<()> {
        use rustix::{
            fs::{fstat, open, statat, AtFlags, Dir, FileType, Mode, OFlags},
            io::Errno,
            process::geteuid,
        };

        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let directory = match open(path, flags, Mode::empty()) {
            Ok(directory) => directory,
            Err(Errno::NOENT) => return Ok(()),
            Err(_) => return Err(unavailable()),
        };
        let owner = geteuid().as_raw();
        let metadata = fstat(&directory).map_err(|_| unavailable())?;
        if metadata.st_uid != owner || metadata.st_mode & 0o077 != 0 {
            return Err(unavailable());
        }
        for entry in Dir::read_from(&directory).map_err(|_| unavailable())? {
            let entry = entry.map_err(|_| unavailable())?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            self.visit(name.to_str().ok(), || {
                let file = statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW)
                    .map_err(|_| unavailable())?;
                Ok((FileType::from_raw_mode(file.st_mode).is_file()
                    && file.st_uid == owner
                    && file.st_mode & 0o077 == 0
                    && file.st_nlink == 1)
                    .then_some(file.st_size))
            })?;
        }
        Ok(())
    }

    #[cfg(windows)]
    fn scan(&mut self, path: &Path) -> Result<()> {
        use std::{fs, io::ErrorKind, os::windows::fs::OpenOptionsExt};

        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ,
        };

        use crate::store::windows_file::inspect;

        let mut options = fs::File::options();
        options
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        let directory = match options.open(path) {
            Ok(directory) => directory,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(unavailable()),
        };
        inspect(&directory, true).map_err(|_| unavailable())?;
        for entry in fs::read_dir(path).map_err(|_| unavailable())? {
            let entry = entry.map_err(|_| unavailable())?;
            self.visit(entry.file_name().to_str(), || {
                let file = options.open(entry.path()).map_err(|_| unavailable())?;
                let info = match inspect(&file, false) {
                    Ok(info) => info,
                    Err(error) if error.kind() == ErrorKind::InvalidData => return Ok(None),
                    Err(_) => return Err(unavailable()),
                };
                let bytes = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
                Ok(i64::try_from(bytes).ok())
            })?;
        }
        Ok(())
    }
}
