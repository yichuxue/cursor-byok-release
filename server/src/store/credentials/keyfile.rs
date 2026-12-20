use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::cipher::{generate_key, KEY_LEN};
use crate::{Error, Result};

pub(in crate::store) const KEY_FILE_NAME: &str = "credential.key";

pub(super) enum LoadOutcome {
    Loaded(Zeroizing<[u8; KEY_LEN]>),
    Created(Zeroizing<[u8; KEY_LEN]>),
    MissingReadOnly,
}

pub(in crate::store) fn key_path(db_path: &Path) -> Result<PathBuf> {
    Ok(parent_dir(db_path)?.join(KEY_FILE_NAME))
}

fn parent_dir(db_path: &Path) -> Result<&Path> {
    match db_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent),
        Some(_) => Ok(Path::new(".")),
        None => Err(Error::CredentialsUnavailable),
    }
}

pub(in crate::store) fn remove_created(db_path: &Path) {
    if let Ok(path) = key_path(db_path) {
        if let Err(error) = std::fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "failed to remove newly created credential keyfile after failed init"
                );
            }
        }
    }
}

#[cfg(unix)]
pub(super) fn load_or_create(db_path: &Path, writable: bool) -> Result<LoadOutcome> {
    use std::{
        fs::File,
        io::{Read, Write},
        os::unix::fs::MetadataExt,
    };

    use rustix::{
        fs::{linkat, open, openat, unlinkat, AtFlags, Mode, OFlags},
        io::Errno,
        process::geteuid,
    };

    enum ReadKeyError {
        NotFound,
        PermissionDenied,
        Invalid,
    }

    fn read_verified(
        directory: &File,
    ) -> std::result::Result<Zeroizing<[u8; KEY_LEN]>, ReadKeyError> {
        let flags =
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
        let mut file = match openat(directory, KEY_FILE_NAME, flags, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Err(ReadKeyError::NotFound),
            Err(Errno::ACCESS | Errno::PERM) => return Err(ReadKeyError::PermissionDenied),
            Err(_) => return Err(ReadKeyError::Invalid),
        };
        let metadata = file.metadata().map_err(|_| ReadKeyError::Invalid)?;
        if !metadata.is_file()
            || metadata.uid() != geteuid().as_raw()
            || metadata.nlink() != 1
            || !matches!(metadata.mode() & 0o7777, 0o400 | 0o600)
            || metadata.len() != KEY_LEN as u64
        {
            return Err(ReadKeyError::Invalid);
        }

        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        file.read_exact(key.as_mut())
            .map_err(|_| ReadKeyError::Invalid)?;
        let mut trailing = [0u8; 1];
        if file
            .read(&mut trailing)
            .map_err(|_| ReadKeyError::Invalid)?
            != 0
        {
            return Err(ReadKeyError::Invalid);
        }
        Ok(key)
    }

    fn publish_exclusive(
        directory: &File,
        tmp_name: &str,
    ) -> std::result::Result<(), (Errno, bool)> {
        #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
        {
            match rustix::fs::renameat_with(
                directory,
                tmp_name,
                directory,
                KEY_FILE_NAME,
                rustix::fs::RenameFlags::NOREPLACE,
            ) {
                Ok(()) => return Ok(()),
                Err(Errno::EXIST) => {
                    let _ = unlinkat(directory, tmp_name, AtFlags::empty());
                    return Err((Errno::EXIST, false));
                }
                Err(error)
                    if error == Errno::NOSYS
                        || error == Errno::INVAL
                        || error == Errno::NOTSUP
                        || error == Errno::OPNOTSUPP => {}
                Err(error) => {
                    let _ = unlinkat(directory, tmp_name, AtFlags::empty());
                    return Err((error, false));
                }
            }
        }
        let linked = linkat(
            directory,
            tmp_name,
            directory,
            KEY_FILE_NAME,
            AtFlags::empty(),
        );
        let _ = unlinkat(directory, tmp_name, AtFlags::empty());
        linked.map_err(|error| (error, true))
    }

    let parent = parent_dir(db_path)?;
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory = match open(parent, dir_flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::ACCESS | Errno::PERM | Errno::NOENT) if !writable => {
            return Ok(LoadOutcome::MissingReadOnly);
        }
        Err(_) => return Err(Error::CredentialsUnavailable),
    };

    match read_verified(&directory) {
        Ok(key) => return Ok(LoadOutcome::Loaded(key)),
        Err(ReadKeyError::NotFound) if !writable => return Ok(LoadOutcome::MissingReadOnly),
        Err(ReadKeyError::PermissionDenied) if !writable => {
            return Ok(LoadOutcome::MissingReadOnly);
        }
        Err(ReadKeyError::NotFound) => {}
        Err(ReadKeyError::PermissionDenied | ReadKeyError::Invalid) => {
            return Err(Error::CredentialsUnavailable);
        }
    }

    let key = generate_key()?;
    let tmp_name = format!(".{KEY_FILE_NAME}.{}.tmp", uuid::Uuid::new_v4().simple());
    let create_flags =
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut file = openat(&directory, &tmp_name, create_flags, Mode::RUSR | Mode::WUSR)
        .map(File::from)
        .map_err(|_| Error::CredentialsUnavailable)?;

    let written = (|| -> Result<()> {
        let metadata = file.metadata().map_err(|_| Error::CredentialsUnavailable)?;
        if !metadata.is_file()
            || metadata.uid() != geteuid().as_raw()
            || metadata.nlink() != 1
            || metadata.mode() & 0o7777 != 0o600
        {
            return Err(Error::CredentialsUnavailable);
        }
        file.write_all(key.as_ref())
            .map_err(|_| Error::CredentialsUnavailable)?;
        file.sync_all().map_err(|_| Error::CredentialsUnavailable)?;
        Ok(())
    })();
    drop(file);

    if let Err(error) = written {
        let _ = unlinkat(&directory, &tmp_name, AtFlags::empty());
        return Err(error);
    }

    match publish_exclusive(&directory, &tmp_name) {
        Ok(()) => {
            directory
                .sync_all()
                .map_err(|_| Error::CredentialsUnavailable)?;
            Ok(LoadOutcome::Created(key))
        }
        Err((Errno::EXIST, used_linkat)) => {
            let max_attempts = if used_linkat { 20 } else { 1 };
            for attempt in 0..max_attempts {
                match read_verified(&directory) {
                    Ok(existing) => return Ok(LoadOutcome::Loaded(existing)),
                    Err(ReadKeyError::Invalid) if attempt + 1 < max_attempts => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => return Err(Error::CredentialsUnavailable),
                }
            }
            Err(Error::CredentialsUnavailable)
        }
        Err(_) => Err(Error::CredentialsUnavailable),
    }
}

#[cfg(windows)]
pub(super) fn load_or_create(db_path: &Path, writable: bool) -> Result<LoadOutcome> {
    use std::{
        fs::File,
        io::{ErrorKind, Read, Write},
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    };

    use windows_sys::Win32::{
        Foundation::{
            GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS,
            ERROR_SHARING_VIOLATION,
        },
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
        Storage::FileSystem::{
            MoveFileExW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
    };

    use crate::store::windows_file::inspect;

    const MAX_SEALED_KEY_LEN: usize = 4096;

    enum ReadKeyError {
        NotFound,
        PermissionDenied,
        Invalid,
    }

    fn seal(plaintext: &[u8; KEY_LEN]) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(plaintext.len()).map_err(|_| Error::CredentialsUnavailable)?,
            pbData: plaintext.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        let ok = unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err(Error::CredentialsUnavailable);
        }
        let len = usize::try_from(output.cbData).unwrap_or(0);
        let sealed = if (1..=MAX_SEALED_KEY_LEN).contains(&len) {
            Ok(unsafe { std::slice::from_raw_parts(output.pbData, len) }.to_vec())
        } else {
            Err(Error::CredentialsUnavailable)
        };
        unsafe {
            LocalFree(output.pbData.cast());
        }
        sealed
    }

    fn unseal(ciphertext: &[u8]) -> std::result::Result<Zeroizing<[u8; KEY_LEN]>, ReadKeyError> {
        if !(1..=MAX_SEALED_KEY_LEN).contains(&ciphertext.len()) {
            return Err(ReadKeyError::Invalid);
        }
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(ciphertext.len()).map_err(|_| ReadKeyError::Invalid)?,
            pbData: ciphertext.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err(ReadKeyError::Invalid);
        }
        let len = usize::try_from(output.cbData).unwrap_or(0);
        let result = unsafe {
            let slice = std::slice::from_raw_parts_mut(output.pbData, len);
            let unsealed = if slice.len() == KEY_LEN {
                let mut key = Zeroizing::new([0u8; KEY_LEN]);
                key.copy_from_slice(slice);
                Ok(key)
            } else {
                Err(ReadKeyError::Invalid)
            };
            zeroize::Zeroize::zeroize(slice);
            LocalFree(output.pbData.cast());
            unsealed
        };
        result
    }

    fn wide_null(path: &Path) -> Result<Vec<u16>> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(Error::CredentialsUnavailable);
        }
        wide.push(0);
        Ok(wide)
    }

    fn read_verified(path: &Path) -> std::result::Result<Zeroizing<[u8; KEY_LEN]>, ReadKeyError> {
        const MAX_SHARE_RETRIES: usize = 20;
        let mut file = {
            let mut attempt = 0;
            loop {
                match File::options()
                    .read(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(path)
                {
                    Ok(file) => break file,
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        return Err(ReadKeyError::NotFound);
                    }
                    Err(error)
                        if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
                            && attempt + 1 < MAX_SHARE_RETRIES =>
                    {
                        attempt += 1;
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                        return Err(ReadKeyError::PermissionDenied);
                    }
                    Err(_) => return Err(ReadKeyError::Invalid),
                }
            }
        };
        let info = inspect(&file, false).map_err(|_| ReadKeyError::Invalid)?;
        let file_len = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
        if !(1..=MAX_SEALED_KEY_LEN as u64).contains(&file_len) {
            return Err(ReadKeyError::Invalid);
        }
        let mut sealed = vec![0u8; file_len as usize];
        file.read_exact(&mut sealed)
            .map_err(|_| ReadKeyError::Invalid)?;
        let mut trailing = [0u8; 1];
        if file
            .read(&mut trailing)
            .map_err(|_| ReadKeyError::Invalid)?
            != 0
        {
            return Err(ReadKeyError::Invalid);
        }
        unseal(&sealed)
    }

    fn remove_temp(path: &Path) {
        for attempt in 0..10 {
            match std::fs::remove_file(path) {
                Ok(()) => return,
                Err(error) if error.kind() == ErrorKind::NotFound => return,
                Err(error)
                    if (error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
                        || error.kind() == ErrorKind::PermissionDenied)
                        && attempt + 1 < 10 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => return,
            }
        }
    }

    let parent = parent_dir(db_path)?;
    let directory = match File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(parent)
    {
        Ok(file) => file,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::PermissionDenied
            ) && !writable =>
        {
            return Ok(LoadOutcome::MissingReadOnly);
        }
        Err(_) => return Err(Error::CredentialsUnavailable),
    };
    inspect(&directory, true).map_err(|_| Error::CredentialsUnavailable)?;

    let path = parent.join(KEY_FILE_NAME);
    match read_verified(&path) {
        Ok(key) => return Ok(LoadOutcome::Loaded(key)),
        Err(ReadKeyError::NotFound) if !writable => return Ok(LoadOutcome::MissingReadOnly),
        Err(ReadKeyError::PermissionDenied) if !writable => {
            return Ok(LoadOutcome::MissingReadOnly);
        }
        Err(ReadKeyError::NotFound) => {}
        Err(ReadKeyError::PermissionDenied | ReadKeyError::Invalid) => {
            return Err(Error::CredentialsUnavailable);
        }
    }

    let key = generate_key()?;
    let sealed = seal(&key)?;
    let tmp_path = parent.join(format!(
        ".{KEY_FILE_NAME}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&tmp_path)
        .map_err(|_| Error::CredentialsUnavailable)?;

    let written = (|| -> Result<()> {
        inspect(&file, false).map_err(|_| Error::CredentialsUnavailable)?;
        file.write_all(&sealed)
            .map_err(|_| Error::CredentialsUnavailable)?;
        file.sync_all().map_err(|_| Error::CredentialsUnavailable)?;
        Ok(())
    })();
    drop(file);

    if let Err(error) = written {
        remove_temp(&tmp_path);
        return Err(error);
    }

    let (tmp_wide, final_wide) = match (wide_null(&tmp_path), wide_null(&path)) {
        (Ok(tmp_wide), Ok(final_wide)) => (tmp_wide, final_wide),
        _ => {
            remove_temp(&tmp_path);
            return Err(Error::CredentialsUnavailable);
        }
    };

    const MAX_MOVE_RETRIES: usize = 20;
    for attempt in 0..MAX_MOVE_RETRIES {
        let ok = unsafe { MoveFileExW(tmp_wide.as_ptr(), final_wide.as_ptr(), 0) };
        if ok != 0 {
            return Ok(LoadOutcome::Created(key));
        }
        let code = unsafe { GetLastError() };
        match code {
            ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS => {
                remove_temp(&tmp_path);
                return match read_verified(&path) {
                    Ok(existing) => Ok(LoadOutcome::Loaded(existing)),
                    Err(_) => Err(Error::CredentialsUnavailable),
                };
            }
            ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION => match read_verified(&path) {
                Ok(existing) => {
                    remove_temp(&tmp_path);
                    return Ok(LoadOutcome::Loaded(existing));
                }
                Err(ReadKeyError::NotFound) if attempt + 1 < MAX_MOVE_RETRIES => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => {
                    remove_temp(&tmp_path);
                    return Err(Error::CredentialsUnavailable);
                }
            },
            _ => {
                remove_temp(&tmp_path);
                return Err(Error::CredentialsUnavailable);
            }
        }
    }
    remove_temp(&tmp_path);
    Err(Error::CredentialsUnavailable)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn directory_entries(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn creates_reloads_and_respects_readonly_missing_keyfile() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("cursor-byok.db");
        let path = directory.path().join(KEY_FILE_NAME);

        assert!(matches!(
            load_or_create(&db_path, false).unwrap(),
            LoadOutcome::MissingReadOnly
        ));
        assert!(!path.exists());
        assert!(directory_entries(directory.path()).is_empty());

        let created = match load_or_create(&db_path, true).unwrap() {
            LoadOutcome::Created(key) => key,
            _ => panic!("expected newly created key"),
        };
        assert_eq!(directory_entries(directory.path()), vec![KEY_FILE_NAME]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::read(&path).unwrap().as_slice(), created.as_ref());
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode, 0o600);
        }
        #[cfg(windows)]
        {
            let sealed = fs::read(&path).unwrap();
            assert!((1..=4096).contains(&sealed.len()));
            assert!(!sealed
                .windows(KEY_LEN)
                .any(|window| window == created.as_ref()));
        }

        let reloaded = match load_or_create(&db_path, true).unwrap() {
            LoadOutcome::Loaded(key) => key,
            _ => panic!("expected loaded key"),
        };
        assert_eq!(reloaded.as_ref(), created.as_ref());

        let readonly_loaded = match load_or_create(&db_path, false).unwrap() {
            LoadOutcome::Loaded(key) => key,
            _ => panic!("expected read-only load of existing key"),
        };
        assert_eq!(readonly_loaded.as_ref(), created.as_ref());
        assert_eq!(directory_entries(directory.path()), vec![KEY_FILE_NAME]);
    }

    #[test]
    fn concurrent_load_or_create_converges_on_one_key() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("race.db");
        let barrier = std::sync::Barrier::new(4);
        let keys: Vec<[u8; KEY_LEN]> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        match load_or_create(&db_path, true).unwrap() {
                            LoadOutcome::Created(key) | LoadOutcome::Loaded(key) => *key,
                            LoadOutcome::MissingReadOnly => panic!("expected writable key"),
                        }
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(keys.windows(2).all(|pair| pair[0] == pair[1]));
        assert_eq!(directory_entries(directory.path()), vec![KEY_FILE_NAME]);
    }

    #[test]
    fn staggered_concurrent_load_or_create_and_readonly_readers_never_see_partial_keyfile() {
        for round in 0..8 {
            let directory = tempfile::tempdir().unwrap();
            let db_path = directory.path().join(format!("stagger-{round}.db"));
            let results: Vec<Option<[u8; KEY_LEN]>> = std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for worker in 0..6 {
                    let writable = worker < 4;
                    let path = &db_path;
                    handles.push(scope.spawn(move || {
                        if worker % 2 == 1 {
                            std::thread::yield_now();
                        }
                        match load_or_create(path, writable).unwrap_or_else(|error| {
                            panic!("round {round} worker {worker} failed: {error}")
                        }) {
                            LoadOutcome::Created(key) | LoadOutcome::Loaded(key) => Some(*key),
                            LoadOutcome::MissingReadOnly => {
                                assert!(!writable);
                                None
                            }
                        }
                    }));
                }
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let observed: Vec<[u8; KEY_LEN]> = results.into_iter().flatten().collect();
            assert!(observed.len() >= 4);
            assert!(observed.windows(2).all(|pair| pair[0] == pair[1]));
            assert_eq!(directory_entries(directory.path()), vec![KEY_FILE_NAME]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_rejects_exposed_permissions_symlinks_hardlinks_directories_and_wrong_lengths() {
        use std::{
            fs::Permissions,
            os::unix::fs::{symlink, PermissionsExt},
        };

        // Exposed permissions (0o644, 0o640, 0o604, 0o700) rejected; 0o400 accepted.
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("test.db");
        let path = directory.path().join(KEY_FILE_NAME);
        assert!(matches!(
            load_or_create(&db_path, true).unwrap(),
            LoadOutcome::Created(_)
        ));
        for bad_mode in [0o644, 0o640, 0o604, 0o700, 0o4600] {
            fs::set_permissions(&path, Permissions::from_mode(bad_mode)).unwrap();
            assert!(
                matches!(
                    load_or_create(&db_path, true),
                    Err(Error::CredentialsUnavailable)
                ),
                "mode {bad_mode:o} must be rejected"
            );
            assert!(
                matches!(
                    load_or_create(&db_path, false),
                    Err(Error::CredentialsUnavailable)
                ),
                "read-only load must still reject tampered mode {bad_mode:o}"
            );
        }
        fs::set_permissions(&path, Permissions::from_mode(0o400)).unwrap();
        assert!(matches!(
            load_or_create(&db_path, true).unwrap(),
            LoadOutcome::Loaded(_)
        ));
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();

        // Hardlink rejected.
        fs::hard_link(&path, directory.path().join("alias.key")).unwrap();
        assert!(matches!(
            load_or_create(&db_path, true),
            Err(Error::CredentialsUnavailable)
        ));
        fs::remove_file(directory.path().join("alias.key")).unwrap();

        // Wrong lengths rejected.
        for bad_bytes in [vec![], vec![0xAA; 31], vec![0xAA; 33]] {
            fs::write(&path, &bad_bytes).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
            assert!(
                matches!(
                    load_or_create(&db_path, true),
                    Err(Error::CredentialsUnavailable)
                ),
                "length {} must be rejected",
                bad_bytes.len()
            );
        }

        // Symlink keyfile rejected without following target.
        let target_dir = tempfile::tempdir().unwrap();
        let target = target_dir.path().join("decoy.key");
        fs::write(&target, [0x11; KEY_LEN]).unwrap();
        fs::set_permissions(&target, Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&target, &path).unwrap();
        assert!(matches!(
            load_or_create(&db_path, true),
            Err(Error::CredentialsUnavailable)
        ));

        // Directory at credential.key rejected.
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(matches!(
            load_or_create(&db_path, true),
            Err(Error::CredentialsUnavailable)
        ));
    }
}
