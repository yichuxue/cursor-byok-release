//! The app's own data directory: `~/.cursor-byok` (or `~/.cursor-byok-dev` in development).
//!
//! Every store (`harness.json`, `ca/`, `desktop.json`, `calls.db`,
//! `providers.json`, `rules/`) lives under this one path, so it is resolved
//! here rather than in any single owner. Takeover, the local loop backend,
//! custom providers and the desktop settings all need it; none of them should
//! have to depend on the
//! others to find it.
//!
//! Failures are [`std::io::Error`] because that is what both owners already
//! carry: an unresolvable home directory is an environment failure of the same
//! shape as an uncreatable directory.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

mod atomic;
pub(crate) mod credentials;
mod lock;
pub(crate) use atomic::{write, write_if_unchanged, write_with_mode};
pub(crate) use lock::{FileLock, LockHolder, LockOutcome, describe_holder};

const DIRECTORY_NAME: &str = ".cursor-byok";
const DEV_DIRECTORY_NAME: &str = ".cursor-byok-dev";
const DATA_DIR_ENV: &str = "CURSOR_BYOK_DATA_DIR";
const INSTANCE_LOCK_NAME: &str = "instance.lock";
const TAKEOVER_LOCK_DIR: &str = "cursor-byok";
const TAKEOVER_LOCK_NAME: &str = "takeover.lock";

enum InstanceLock {
    Owned(
        #[expect(
            dead_code,
            reason = "held for the process lifetime to keep the OS file lock active"
        )]
        FileLock,
    ),
    Contended,
    Unavailable,
}

static INSTANCE_LOCK: OnceLock<InstanceLock> = OnceLock::new();

/// The app's directory, created on first use, then reused for the process
/// lifetime so every store lands on the same path. A resolution failure is
/// cached too, so a broken environment keeps reporting the same error instead
/// of retrying the filesystem on every call.
pub(crate) fn data_dir() -> io::Result<PathBuf> {
    // `io::Error` is not `Clone`, so the cached failure keeps its kind and
    // message and is rebuilt on each call.
    static DATA_DIR: OnceLock<Result<PathBuf, (io::ErrorKind, String)>> = OnceLock::new();
    DATA_DIR
        .get_or_init(|| resolve().map_err(|error| (error.kind(), error.to_string())))
        .clone()
        .map_err(|(kind, message)| io::Error::new(kind, message))
}

/// A subdirectory of [`data_dir`], created on demand.
pub(crate) fn data_subdir(name: &str) -> io::Result<PathBuf> {
    let dir = data_dir()?.join(name);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Whether another live instance already holds `instance.lock` for the active
/// data directory.
pub(crate) fn data_dir_contended() -> bool {
    let _ = data_dir();
    matches!(INSTANCE_LOCK.get(), Some(InstanceLock::Contended))
}

/// Machine-wide lock file guarding Cursor's global configuration across
/// production and development data directories.
pub(crate) fn takeover_lock_path() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(TAKEOVER_LOCK_DIR)
        .join(TAKEOVER_LOCK_NAME)
}

fn running_from_nsh_dev_host(exe: Option<&Path>) -> bool {
    exe.and_then(Path::file_stem)
        .and_then(OsStr::to_str)
        .is_some_and(|stem| {
            stem.ends_with("-macos-host")
                || stem.ends_with("-linux-host")
                || stem.ends_with("-windows-host")
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeProfile {
    Production,
    Development,
}

fn runtime_profile() -> RuntimeProfile {
    if cfg!(debug_assertions) || running_from_nsh_dev_host(std::env::current_exe().ok().as_deref())
    {
        RuntimeProfile::Development
    } else {
        RuntimeProfile::Production
    }
}

fn resolve_data_dir_path(
    env_override: Option<&OsStr>,
    home: Option<PathBuf>,
    profile: RuntimeProfile,
) -> io::Result<PathBuf> {
    if let Some(raw) = env_override
        && !raw.is_empty()
        && raw.to_str().is_none_or(|text| !text.trim().is_empty())
    {
        let trimmed = raw.to_str().map_or(raw, |text| OsStr::new(text.trim()));
        return Ok(PathBuf::from(trimmed));
    }
    let home = home.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "cannot resolve the user home directory",
        )
    })?;
    let name = match profile {
        RuntimeProfile::Development => DEV_DIRECTORY_NAME,
        RuntimeProfile::Production => DIRECTORY_NAME,
    };
    Ok(home.join(name))
}

fn acquire_instance_lock(dir: &Path) -> InstanceLock {
    let lock_path = dir.join(INSTANCE_LOCK_NAME);
    match FileLock::try_acquire(&lock_path, Some(dir)) {
        Ok(LockOutcome::Acquired(lock)) => InstanceLock::Owned(lock),
        Ok(LockOutcome::HeldByOther(holder)) => {
            tracing::warn!(
                holder = %describe_holder(holder.as_ref()),
                dir = %dir.display(),
                "another instance already uses this data directory"
            );
            InstanceLock::Contended
        }
        Err(error) => {
            tracing::warn!(
                %error,
                dir = %dir.display(),
                "could not acquire data directory instance lock"
            );
            InstanceLock::Unavailable
        }
    }
}

fn resolve() -> io::Result<PathBuf> {
    let dir = resolve_data_dir_path(
        std::env::var_os(DATA_DIR_ENV).as_deref(),
        dirs::home_dir(),
        runtime_profile(),
    )?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    let _ = INSTANCE_LOCK.get_or_init(|| acquire_instance_lock(&dir));
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_override_takes_precedence_over_dev_and_default() {
        let home = Some(PathBuf::from("/Users/test"));
        let resolved = resolve_data_dir_path(
            Some(OsStr::new(" /tmp/custom-byok ")),
            home,
            RuntimeProfile::Development,
        )
        .unwrap();
        assert_eq!(resolved, PathBuf::from("/tmp/custom-byok"));
    }

    #[test]
    fn blank_env_override_falls_back_to_default() {
        let home = Some(PathBuf::from("/Users/test"));
        let resolved =
            resolve_data_dir_path(Some(OsStr::new("   ")), home, RuntimeProfile::Production)
                .unwrap();
        assert_eq!(resolved, PathBuf::from("/Users/test/.cursor-byok"));
    }

    #[test]
    fn dev_runtime_uses_dev_directory_and_release_uses_production() {
        let home = Some(PathBuf::from("/Users/test"));
        assert_eq!(
            resolve_data_dir_path(None, home.clone(), RuntimeProfile::Development).unwrap(),
            PathBuf::from("/Users/test/.cursor-byok-dev")
        );
        assert_eq!(
            resolve_data_dir_path(None, home, RuntimeProfile::Production).unwrap(),
            PathBuf::from("/Users/test/.cursor-byok")
        );
    }

    #[test]
    fn detects_nsh_dev_host_executables_across_platforms() {
        assert!(running_from_nsh_dev_host(Some(Path::new(
            "/tmp/nsh-app-nsh-app-cursor-byok-macos-host"
        ))));
        assert!(running_from_nsh_dev_host(Some(Path::new(
            "/tmp/nsh-app-nsh-app-cursor-byok-linux-host"
        ))));
        assert!(running_from_nsh_dev_host(Some(Path::new(
            r"C:\target\nsh-app-nsh-app-cursor-byok-windows-host.exe"
        ))));
        assert!(!running_from_nsh_dev_host(Some(Path::new(
            "/Applications/Cursor BYOK.app/Contents/MacOS/Cursor BYOK"
        ))));
        assert!(!running_from_nsh_dev_host(None));
    }
}
