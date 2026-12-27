//! Atomic file replacement, so a crash cannot leave a half-written file.
//!
//! Cursor, the harness and the provider store all rewrite files while another
//! process may be reading them, so every write goes through a temporary file in
//! the same directory and a rename.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Replaces `path` with `data`, keeping the file's existing permissions.
///
/// # Errors
///
/// Fails when the parent directory cannot be created, the temporary file cannot
/// be written and flushed, or the rename fails.
pub(crate) fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    write_inner(path, data, ModeSource::Preserve, None)
}

/// Recheck a shared file after flushing the temporary, just before rename.
/// This narrows the race with uncoordinated writers; it isn't an atomic CAS.
pub(crate) fn write_if_unchanged(path: &Path, expected: &[u8], data: &[u8]) -> io::Result<()> {
    write_inner(path, data, ModeSource::Preserve, Some(expected))
}

/// Replaces `path` with `data` and sets `mode` on Unix; other platforms keep
/// whatever the filesystem gives the file.
///
/// # Errors
///
/// Same as [`write`], plus a failure to apply `mode`.
pub(crate) fn write_with_mode(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    write_inner(path, data, ModeSource::Explicit(mode), None)
}

/// Where the replacement's Unix mode comes from.
#[derive(Clone, Copy)]
enum ModeSource {
    /// Reuse the mode of the file being replaced; without one, the process umask
    /// decides (the same answer `fs::write` gives a new file).
    Preserve,
    /// Apply this mode, regardless of any previous file.
    Explicit(u32),
}

fn write_inner(
    path: &Path,
    data: &[u8],
    mode: ModeSource,
    expected: Option<&[u8]>,
) -> io::Result<()> {
    if expected.is_none()
        && let Some(parent) = path.parent()
    {
        fs::create_dir_all(parent)?;
    }
    let temporary = temporary_path(path);
    let mode = match mode {
        ModeSource::Preserve => existing_mode(path)?,
        ModeSource::Explicit(mode) => Some(mode),
    };
    let guard = write_file(&temporary, mode, |mut file| {
        io::Write::write_all(&mut file, data)?;
        file.sync_all()
    })?;
    if let Some(expected) = expected
        && (!fs::symlink_metadata(path)?.is_file() || fs::read(path)? != expected)
    {
        return Err(io::Error::other(format!(
            "{} changed before replacement",
            path.display()
        )));
    }
    // The rename carries the temporary's mode onto `path`, so the mode is
    // applied in exactly one place.
    let replaced = replace(&temporary, path);
    if replaced.is_ok() {
        // The temporary's path now belongs to `path`; forget the guard.
        std::mem::forget(guard);
    }
    replaced
}

/// The Unix mode of `path` if it already exists, else `None`.
#[cfg(unix)]
fn existing_mode(path: &Path) -> io::Result<Option<u32>> {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.permissions().mode() & 0o7777)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Windows keeps ACLs, which this module deliberately does not rewrite; a
/// replacing rename keeps the destination's ACL when one already exists.
#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the Unix path can fail, and `write_inner` asks both platforms the same `io::Result` question"
)]
fn existing_mode(_path: &Path) -> io::Result<Option<u32>> {
    Ok(None)
}

fn write_file(
    path: &Path,
    mode: Option<u32>,
    populate: impl FnOnce(fs::File) -> io::Result<()>,
) -> io::Result<TemporaryFile<'_>> {
    let file = create_temporary(path, mode)?;
    // Own cleanup only after `create_new` succeeds; write/sync/rename errors still clean up.
    let guard = TemporaryFile { path };
    populate(file)?;
    Ok(guard)
}

fn create_temporary(path: &Path, mode: Option<u32>) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    // Set private permissions at creation, before any bytes are visible.
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    options.open(path)
}

fn replace(temporary: &Path, path: &Path) -> io::Result<()> {
    // `fs::rename` overwrites an existing file on every supported platform,
    // including Windows (`MoveFileEx` with `MOVEFILE_REPLACE_EXISTING`). Deleting
    // the destination first would leave a window where neither file exists.
    fs::rename(temporary, path)
}

/// A sibling of `path`, so the rename stays on one filesystem. The random
/// suffix keeps two writers of the same file from sharing a temporary.
fn temporary_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |name| name.to_string_lossy().into_owned());
    path.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()))
}

/// Removes the temporary file unless the write completed and renamed it away.
#[derive(Debug)]
struct TemporaryFile<'a> {
    path: &'a Path,
}

impl Drop for TemporaryFile<'_> {
    fn drop(&mut self) {
        // The temporary file is disposable; a failed cleanup must not mask the
        // error the caller needs.
        if let Err(cleanup) = fs::remove_file(self.path) {
            tracing::debug!(%cleanup, "could not remove an atomic-write temporary file");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditional_write_rejects_same_length_edits_and_deleted_targets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared");
        fs::write(&path, b"edit").unwrap();
        assert!(write_if_unchanged(&path, b"orig", b"replacement").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"edit");
        write_if_unchanged(&path, b"edit", b"saved").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"saved");
        fs::remove_file(&path).unwrap();
        assert!(write_if_unchanged(&path, b"saved", b"replacement").is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn replaces_an_existing_file_and_leaves_no_temporary() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested").join("state.json");
        write(&path, b"first").unwrap();
        write(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");

        let left_over = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name() != "state.json")
            .count();
        assert_eq!(left_over, 0, "temporary files must not survive a write");
    }

    #[cfg(unix)]
    #[test]
    fn applies_the_requested_mode() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key.pem");
        write_with_mode(&path, b"secret", 0o600).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn an_unlabelled_write_preserves_the_existing_private_mode() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        write_with_mode(&path, b"first", 0o600).unwrap();
        write(&path, b"second").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "a rewrite must not widen 0600 to the umask");
        assert_eq!(fs::read(&path).unwrap(), b"second");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_write_leaves_no_temporary() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        write(&path, b"first").unwrap();
        // A directory at the temporary's target name is impossible to predict, so
        // provoke a failure by making the parent a file instead.
        let blocked = directory.path().join("blocked");
        fs::write(&blocked, b"not a directory").unwrap();
        assert!(write(&blocked.join("state.json"), b"data").is_err());
        let left_over = fs::read_dir(directory.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .count();
        assert_eq!(left_over, 0, "a failed write must clean its temporary");
    }

    #[test]
    fn existing_temporary_is_preserved_on_collision() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join(".state.json.fixed.tmp");
        fs::write(&temp, b"other writer").unwrap();
        let err =
            write_file(&temp, None, |_| panic!("must not open an existing file")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&temp).unwrap(), b"other writer");
    }

    #[test]
    fn write_sync_and_rename_failures_remove_created_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let failed = dir.path().join(".state.json.fail.tmp");
        let mut created = false;
        let err = write_file(&failed, None, |mut file| {
            io::Write::write_all(&mut file, b"partial")?;
            created = failed.exists();
            Err(io::Error::other("simulated write or sync failure"))
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(created && !failed.exists(), "failed write must clean up");
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        assert!(write_with_mode(&target, b"data", 0o600).is_err());
        assert!(target.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
