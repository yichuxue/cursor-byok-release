//! Cross-process advisory/mandatory file locks for data directory and takeover leases.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// Metadata written into a lock file by the owning process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LockHolder {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
}

/// An active exclusive file lock explicitly unlocked and closed when dropped.
pub(crate) struct FileLock {
    file: File,
    path: PathBuf,
}

impl std::fmt::Debug for FileLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileLock")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Explicitly release the OS lock before closing the handle: if another
        // descriptor duplicated or briefly inherited the same open file
        // description, closing our handle alone would leave the lock held
        // until that descriptor also closed.
        if let Err(error) = self.file.unlock() {
            tracing::warn!(
                %error,
                path = %self.path.display(),
                "could not explicitly unlock file lock on drop"
            );
        }
    }
}

/// Outcome of attempting a non-blocking exclusive lock acquisition.
#[derive(Debug)]
pub(crate) enum LockOutcome {
    Acquired(FileLock),
    HeldByOther(Option<LockHolder>),
}

const MAX_HOLDER_BYTES: u64 = 4096;

impl FileLock {
    /// Tries to acquire an exclusive lock at `path` without blocking.
    ///
    /// On success, records the current process ID (and optional `data_dir`)
    /// inside the lock file. When another process already holds the lock,
    /// performs a best-effort read of the holder metadata without truncating
    /// the file.
    pub(crate) fn try_acquire(path: &Path, data_dir: Option<&Path>) -> io::Result<LockOutcome> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // Never truncate before `try_lock()`: a losing process would otherwise
        // wipe the active holder's PID.
        let mut file = options.open(path)?;
        match file.try_lock() {
            Ok(()) => {
                let mut lock = Self {
                    file,
                    path: path.to_path_buf(),
                };
                let holder = LockHolder {
                    pid: std::process::id(),
                    data_dir: data_dir.map(|dir| dir.display().to_string()),
                };
                let mut payload = serde_json::to_vec(&holder).map_err(io::Error::other)?;
                payload.push(b'\n');
                lock.file.set_len(0)?;
                lock.file.seek(SeekFrom::Start(0))?;
                lock.file.write_all(&payload)?;
                lock.file.flush()?;
                Ok(LockOutcome::Acquired(lock))
            }
            Err(TryLockError::WouldBlock) => {
                let holder = read_holder(&mut file);
                Ok(LockOutcome::HeldByOther(holder))
            }
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

fn read_holder(file: &mut File) -> Option<LockHolder> {
    // Windows mandatory locking rejects reads from non-holders; tolerate any
    // read/parse error and fall back to `None`.
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut buffer = Vec::new();
    file.take(MAX_HOLDER_BYTES).read_to_end(&mut buffer).ok()?;
    serde_json::from_slice(&buffer).ok()
}

/// Human-readable description of the process holding a lock.
pub(crate) fn describe_holder(holder: Option<&LockHolder>) -> String {
    match holder {
        Some(holder) => format!("another Cursor BYOK instance (PID {})", holder.pid),
        None => "another Cursor BYOK instance".to_owned(),
    }
}

#[cfg(test)]
impl FileLock {
    fn read_contents(&mut self) -> io::Result<String> {
        self.file.seek(SeekFrom::Start(0))?;
        let mut contents = String::new();
        self.file.read_to_string(&mut contents)?;
        Ok(contents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquiring_records_pid_and_blocks_second_acquirer_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("locks").join("test.lock");
        let data_dir = dir.path().join("data");

        let mut first = match FileLock::try_acquire(&lock_path, Some(&data_dir)).unwrap() {
            LockOutcome::Acquired(lock) => lock,
            LockOutcome::HeldByOther(_) => panic!("first acquisition must succeed"),
        };

        // Read through the owning handle because Windows mandatory byte-range
        // locking rejects reads from a second handle while the lock is held.
        let raw = first.read_contents().unwrap();
        let recorded: LockHolder = serde_json::from_str(&raw).unwrap();
        assert_eq!(recorded.pid, std::process::id());
        assert_eq!(
            recorded.data_dir.as_deref(),
            Some(data_dir.to_string_lossy().as_ref())
        );

        match FileLock::try_acquire(&lock_path, Some(&data_dir)).unwrap() {
            LockOutcome::Acquired(_) => panic!("second acquisition must not succeed while held"),
            LockOutcome::HeldByOther(holder) => {
                #[cfg(unix)]
                {
                    let holder = holder.expect("holder metadata should be readable on Unix");
                    assert_eq!(holder.pid, std::process::id());
                }
                #[cfg(not(unix))]
                let _ = holder;
            }
        }

        // The failed attempt must not truncate the holder's metadata.
        let raw_after = first.read_contents().unwrap();
        assert_eq!(raw_after, raw);

        drop(first);

        // Once the lock is released, a fresh handle can read the file on every OS.
        let raw_after_drop = fs::read_to_string(&lock_path).unwrap();
        assert_eq!(raw_after_drop, raw);

        let reacquired = FileLock::try_acquire(&lock_path, Some(&data_dir)).unwrap();
        assert!(
            matches!(reacquired, LockOutcome::Acquired(_)),
            "lock must be acquirable again after dropping the first holder"
        );
    }

    #[cfg(unix)]
    #[test]
    fn dropping_owner_unlocks_even_while_duplicated_descriptor_remains_open() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("locks").join("takeover.lock");
        let data_dir = dir.path().join("data");

        let LockOutcome::Acquired(owner) =
            FileLock::try_acquire(&lock_path, Some(&data_dir)).unwrap()
        else {
            panic!("initial acquisition must succeed");
        };

        // Simulate a duplicated or briefly inherited descriptor referencing
        // the same open file description as the lock owner.
        let duplicated = owner.file.try_clone().unwrap();

        let LockOutcome::HeldByOther(holder) =
            FileLock::try_acquire(&lock_path, Some(&data_dir)).unwrap()
        else {
            panic!("second opener must be rejected while the owner is alive");
        };
        let holder = holder.expect("holder metadata should be readable on Unix");
        assert_eq!(
            holder.pid,
            std::process::id(),
            "contending opener must see the active owner's PID"
        );

        drop(owner);

        // Even though `duplicated` still keeps the original open file
        // description alive, dropping `owner` must have explicitly unlocked it.
        let LockOutcome::Acquired(replacement) =
            FileLock::try_acquire(&lock_path, Some(&data_dir)).unwrap()
        else {
            panic!("new owner must acquire lock after previous owner drops");
        };

        drop(duplicated);

        assert!(
            matches!(
                FileLock::try_acquire(&lock_path, Some(&data_dir)).unwrap(),
                LockOutcome::HeldByOther(_)
            ),
            "replacement owner must hold a real exclusive lock"
        );

        drop(replacement);
    }

    #[test]
    fn describe_holder_includes_pid_when_known() {
        let with_pid = LockHolder {
            pid: 4242,
            data_dir: None,
        };
        assert_eq!(
            describe_holder(Some(&with_pid)),
            "another Cursor BYOK instance (PID 4242)"
        );
        assert_eq!(describe_holder(None), "another Cursor BYOK instance");
    }
}
