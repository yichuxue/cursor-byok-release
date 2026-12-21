//! Authenticated at-rest encryption for provider API keys.
//!
//! Master key material is a random 32-byte key stored in `<data_dir>/credential.key`:
//! - On Unix, written exclusively with `0o600` permissions (never following symlinks
//!   or accepting widened permissions or hardlinks).
//! - On Windows, DPAPI-sealed for the current user (`CryptProtectData` /
//!   `CryptUnprotectData` with `CRYPTPROTECT_UI_FORBIDDEN`) and zeroized after unsealing.
//!
//! Ciphertexts are encoded as `"enc:v1:<base64(nonce || ciphertext || tag)>"`
//! using AES-256-GCM with fresh 96-bit random nonces and versioned AAD.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use zeroize::Zeroizing;

use crate::{Error, Result};

pub(crate) const ENCRYPTED_PREFIX: &str = "enc:v1:";
const KEY_FILE_NAME: &str = "credential.key";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const MIN_BLOB_LEN: usize = NONCE_LEN + TAG_LEN;
const CREDENTIAL_AAD: &[u8] = b"cursor-byok:credential:v1";

/// AES-256-GCM cipher backed by a data directory's `credential.key`.
pub(crate) struct CredentialCipher {
    key: LessSafeKey,
    rng: SystemRandom,
}

impl fmt::Debug for CredentialCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialCipher")
            .field("key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl CredentialCipher {
    fn from_raw_key(raw: &Zeroizing<[u8; KEY_LEN]>) -> Result<Self> {
        let unbound = UnboundKey::new(&AES_256_GCM, raw.as_ref())
            .map_err(|_| Error::Storage("failed to initialize credential cipher".into()))?;
        Ok(Self {
            key: LessSafeKey::new(unbound),
            rng: SystemRandom::new(),
        })
    }

    /// Loads `<data_dir>/credential.key`, creating it atomically if absent.
    pub(crate) fn load_or_create(data_dir: &Path) -> Result<Self> {
        let raw = load_or_create_key(data_dir, KeyLoadMode::LoadOrCreate)?;
        Self::from_raw_key(&raw)
    }

    /// Loads an existing `<data_dir>/credential.key` without creating one.
    pub(crate) fn load_existing(data_dir: &Path) -> Result<Self> {
        let raw = load_or_create_key(data_dir, KeyLoadMode::ExistingOnly)?;
        Self::from_raw_key(&raw)
    }

    /// Encrypts `plaintext` into `"enc:v1:<base64(nonce || ciphertext || tag)>"`.
    pub(crate) fn encrypt(&self, plaintext: &str) -> Result<String> {
        let mut nonce_bytes = [0_u8; NONCE_LEN];
        self.rng
            .fill(&mut nonce_bytes)
            .map_err(|_| Error::Storage("failed to generate credential nonce".into()))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);

        let mut in_out = Zeroizing::new(Vec::with_capacity(plaintext.len() + TAG_LEN));
        in_out.extend_from_slice(plaintext.as_bytes());
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(CREDENTIAL_AAD), &mut *in_out)
            .map_err(|_| Error::Storage("failed to encrypt credential".into()))?;

        let mut blob = Vec::with_capacity(NONCE_LEN + in_out.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&in_out);
        Ok(format!("{ENCRYPTED_PREFIX}{}", STANDARD.encode(blob)))
    }

    /// Decrypts a `"enc:v1:..."` value produced by [`Self::encrypt`].
    pub(crate) fn decrypt(&self, value: &str) -> Result<String> {
        let Some(encoded) = value.strip_prefix(ENCRYPTED_PREFIX) else {
            return Err(Error::Storage(
                "stored credential is missing the required encryption prefix".into(),
            ));
        };
        let blob = STANDARD
            .decode(encoded)
            .map_err(|_| Error::Storage("stored credential has invalid base64 payload".into()))?;
        if blob.len() < MIN_BLOB_LEN {
            return Err(Error::Storage(
                "stored credential payload is truncated".into(),
            ));
        }
        let nonce_bytes: [u8; NONCE_LEN] = blob[..NONCE_LEN]
            .try_into()
            .map_err(|_| Error::Storage("stored credential has invalid nonce".into()))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);

        let mut buffer = Zeroizing::new(blob[NONCE_LEN..].to_vec());
        let plaintext = self
            .key
            .open_in_place(nonce, Aad::from(CREDENTIAL_AAD), &mut buffer)
            .map_err(|_| Error::Storage("failed to decrypt stored credential".into()))?;
        let text = std::str::from_utf8(plaintext)
            .map_err(|_| Error::Storage("decrypted credential is not valid UTF-8".into()))?;
        Ok(text.to_owned())
    }
}

/// Whether `value` carries the at-rest encryption envelope prefix.
pub(crate) fn is_encrypted(value: &str) -> bool {
    value.starts_with(ENCRYPTED_PREFIX)
}

/// Encrypts `plaintext` with `<data_dir>/credential.key`, creating the keyfile if absent.
pub(crate) fn encrypt_secret(data_dir: &Path, plaintext: &str) -> Result<String> {
    CredentialCipher::load_or_create(data_dir)?.encrypt(plaintext)
}

/// Decrypts an encrypted secret with `<data_dir>/credential.key`.
pub(crate) fn decrypt_secret(data_dir: &Path, value: &str) -> Result<String> {
    if !is_encrypted(value) {
        return Err(Error::Storage(
            "stored credential is missing the required encryption prefix".into(),
        ));
    }
    CredentialCipher::load_existing(data_dir)?.decrypt(value)
}

fn generate_key() -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let rng = SystemRandom::new();
    let mut raw = Zeroizing::new([0_u8; KEY_LEN]);
    rng.fill(raw.as_mut())
        .map_err(|_| Error::Storage("failed to generate credential master key".into()))?;
    Ok(raw)
}

fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join(KEY_FILE_NAME)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyLoadMode {
    ExistingOnly,
    LoadOrCreate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadKeyError {
    NotFound,
    #[cfg(unix)]
    TransientLinkCount,
    Invalid,
}

#[cfg(unix)]
fn load_or_create_key(data_dir: &Path, mode: KeyLoadMode) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    unix_keyfile::load_or_create(data_dir, mode)
}

#[cfg(windows)]
fn load_or_create_key(data_dir: &Path, mode: KeyLoadMode) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    windows_keyfile::load_or_create(data_dir, mode)
}

#[cfg(unix)]
mod unix_keyfile {
    use std::{
        fs,
        io::{ErrorKind, Read as _, Write as _},
        os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
        path::Path,
        time::Duration,
    };

    use zeroize::Zeroizing;

    use super::{KEY_FILE_NAME, KEY_LEN, KeyLoadMode, ReadKeyError, generate_key, key_path};
    use crate::{Error, Result};

    const KEY_LEN_U64: u64 = 32;

    fn read_verified(path: &Path) -> std::result::Result<Zeroizing<[u8; KEY_LEN]>, ReadKeyError> {
        let symlink_meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(ReadKeyError::NotFound);
            }
            Err(_) => return Err(ReadKeyError::Invalid),
        };
        if !symlink_meta.file_type().is_file()
            || !matches!(symlink_meta.mode() & 0o7777, 0o400 | 0o600)
            || symlink_meta.len() != KEY_LEN_U64
        {
            return Err(ReadKeyError::Invalid);
        }
        if symlink_meta.nlink() != 1 {
            return Err(if symlink_meta.nlink() == 2 {
                ReadKeyError::TransientLinkCount
            } else {
                ReadKeyError::Invalid
            });
        }

        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(ReadKeyError::NotFound);
            }
            Err(_) => return Err(ReadKeyError::Invalid),
        };
        let opened_meta = file.metadata().map_err(|_| ReadKeyError::Invalid)?;
        if !opened_meta.is_file()
            || opened_meta.dev() != symlink_meta.dev()
            || opened_meta.ino() != symlink_meta.ino()
            || !matches!(opened_meta.mode() & 0o7777, 0o400 | 0o600)
            || opened_meta.len() != KEY_LEN_U64
        {
            return Err(ReadKeyError::Invalid);
        }
        if opened_meta.nlink() != 1 {
            return Err(if opened_meta.nlink() == 2 {
                ReadKeyError::TransientLinkCount
            } else {
                ReadKeyError::Invalid
            });
        }

        let mut key = Zeroizing::new([0_u8; KEY_LEN]);
        file.read_exact(key.as_mut())
            .map_err(|_| ReadKeyError::Invalid)?;
        let mut trailing = [0_u8; 1];
        if file
            .read(&mut trailing)
            .map_err(|_| ReadKeyError::Invalid)?
            != 0
        {
            return Err(ReadKeyError::Invalid);
        }
        Ok(key)
    }

    fn read_with_link_retry(
        path: &Path,
    ) -> std::result::Result<Zeroizing<[u8; KEY_LEN]>, ReadKeyError> {
        const MAX_ATTEMPTS: usize = 12;
        for attempt in 0..MAX_ATTEMPTS {
            match read_verified(path) {
                Ok(key) => return Ok(key),
                Err(ReadKeyError::TransientLinkCount) if attempt + 1 < MAX_ATTEMPTS => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(ReadKeyError::TransientLinkCount) => return Err(ReadKeyError::Invalid),
                Err(error) => return Err(error),
            }
        }
        Err(ReadKeyError::Invalid)
    }

    fn write_temp_key(tmp_path: &Path, key: &[u8; KEY_LEN]) -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(tmp_path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || (meta.mode() & 0o7777) != 0o600 {
            return Err(Error::Storage(
                "temporary credential key file has unsafe metadata".into(),
            ));
        }
        file.write_all(key)?;
        file.sync_all()?;
        Ok(())
    }

    pub(super) fn load_or_create(
        data_dir: &Path,
        mode: KeyLoadMode,
    ) -> Result<Zeroizing<[u8; KEY_LEN]>> {
        let path = key_path(data_dir);
        match read_with_link_retry(&path) {
            Ok(key) => return Ok(key),
            Err(ReadKeyError::NotFound) if mode == KeyLoadMode::LoadOrCreate => {}
            Err(ReadKeyError::NotFound) => {
                return Err(Error::Storage(format!(
                    "credential key file {} is missing",
                    path.display()
                )));
            }
            Err(ReadKeyError::Invalid | ReadKeyError::TransientLinkCount) => {
                return Err(Error::Storage(format!(
                    "credential key file {} failed security validation",
                    path.display()
                )));
            }
        }

        fs::create_dir_all(data_dir)?;
        let key = generate_key()?;
        let tmp_path = data_dir.join(format!(
            ".{KEY_FILE_NAME}.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        if let Err(error) = write_temp_key(&tmp_path, &key) {
            let _ = fs::remove_file(&tmp_path);
            return Err(error);
        }

        // `hard_link` publishes exclusively without overwriting an existing keyfile.
        let link_result = fs::hard_link(&tmp_path, &path);
        let _ = fs::remove_file(&tmp_path);
        match link_result {
            Ok(()) => Ok(key),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => read_with_link_retry(&path)
                .map_err(|_| {
                    Error::Storage(format!(
                        "credential key file {} could not be verified after concurrent creation",
                        path.display()
                    ))
                }),
            Err(error) => Err(Error::Storage(format!(
                "failed to publish credential key file {}: {error}",
                path.display()
            ))),
        }
    }
}

#[cfg(windows)]
mod windows_keyfile {
    use std::{
        fs,
        io::{ErrorKind, Read as _, Write as _},
        os::windows::{
            ffi::OsStrExt as _,
            fs::{MetadataExt as _, OpenOptionsExt as _},
        },
        path::Path,
        time::Duration,
    };

    use windows_sys::Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_SHARING_VIOLATION,
            GetLastError, LocalFree,
        },
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_DELETE, FILE_SHARE_READ, MoveFileExW,
        },
    };
    use zeroize::Zeroizing;

    use super::{KEY_FILE_NAME, KEY_LEN, KeyLoadMode, ReadKeyError, generate_key, key_path};
    use crate::{Error, Result};

    const MAX_SEALED_KEY_LEN: usize = 4096;
    const MAX_SEALED_KEY_LEN_U64: u64 = 4096;

    fn seal(plaintext: &[u8; KEY_LEN]) -> Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(plaintext.len())
                .map_err(|_| Error::Storage("credential key exceeds DPAPI limit".into()))?,
            pbData: plaintext.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` points to valid `KEY_LEN` bytes for the duration of the call,
        // optional parameters are null, and `output` receives a DPAPI-allocated buffer.
        let ok = unsafe {
            CryptProtectData(
                &raw const input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err(Error::Storage("DPAPI failed to seal credential key".into()));
        }
        let len = usize::try_from(output.cbData).unwrap_or(0);
        let sealed = if (1..=MAX_SEALED_KEY_LEN).contains(&len) {
            // SAFETY: `CryptProtectData` succeeded and allocated `len` bytes at `output.pbData`.
            let slice = unsafe { std::slice::from_raw_parts(output.pbData, len) };
            Ok(slice.to_vec())
        } else {
            Err(Error::Storage(
                "DPAPI returned an invalid sealed key length".into(),
            ))
        };
        // SAFETY: `output.pbData` was allocated by `CryptProtectData` and is freed once here.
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
        // SAFETY: `input` points to `ciphertext` for the call duration and `output` receives
        // a DPAPI-allocated plaintext buffer.
        let ok = unsafe {
            CryptUnprotectData(
                &raw const input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err(ReadKeyError::Invalid);
        }
        let len = usize::try_from(output.cbData).unwrap_or(0);
        // SAFETY: `CryptUnprotectData` succeeded and allocated `len` writable bytes at `output.pbData`.
        let slice = unsafe { std::slice::from_raw_parts_mut(output.pbData, len) };
        let unsealed = if slice.len() == KEY_LEN {
            let mut key = Zeroizing::new([0_u8; KEY_LEN]);
            key.copy_from_slice(slice);
            Ok(key)
        } else {
            Err(ReadKeyError::Invalid)
        };
        zeroize::Zeroize::zeroize(slice);
        // SAFETY: `output.pbData` was allocated by `CryptUnprotectData` and is freed once here.
        unsafe {
            LocalFree(output.pbData.cast());
        }
        unsealed
    }

    fn wide_null(path: &Path) -> Result<Vec<u16>> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(Error::Storage("credential key path contains NUL".into()));
        }
        wide.push(0);
        Ok(wide)
    }

    fn is_regular_non_reparse(meta: &fs::Metadata) -> bool {
        let attrs = meta.file_attributes();
        meta.is_file() && (attrs & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) == 0
    }

    fn read_verified(path: &Path) -> std::result::Result<Zeroizing<[u8; KEY_LEN]>, ReadKeyError> {
        const MAX_SHARE_RETRIES: usize = 20;
        let sharing_violation = i32::try_from(ERROR_SHARING_VIOLATION).ok();
        let mut file = {
            let mut attempt = 0;
            loop {
                match fs::OpenOptions::new()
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
                        if error.raw_os_error() == sharing_violation
                            && attempt + 1 < MAX_SHARE_RETRIES =>
                    {
                        attempt += 1;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return Err(ReadKeyError::Invalid),
                }
            }
        };
        let meta = file.metadata().map_err(|_| ReadKeyError::Invalid)?;
        let file_len = meta.len();
        if !is_regular_non_reparse(&meta) || !(1..=MAX_SEALED_KEY_LEN_U64).contains(&file_len) {
            return Err(ReadKeyError::Invalid);
        }
        let len = usize::try_from(file_len).map_err(|_| ReadKeyError::Invalid)?;
        let mut sealed = vec![0_u8; len];
        file.read_exact(&mut sealed)
            .map_err(|_| ReadKeyError::Invalid)?;
        let mut trailing = [0_u8; 1];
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
        let sharing_violation = i32::try_from(ERROR_SHARING_VIOLATION).ok();
        for attempt in 0..10 {
            match fs::remove_file(path) {
                Ok(()) => return,
                Err(error) if error.kind() == ErrorKind::NotFound => return,
                Err(error)
                    if (error.raw_os_error() == sharing_violation
                        || error.kind() == ErrorKind::PermissionDenied)
                        && attempt + 1 < 10 =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return,
            }
        }
    }

    fn write_temp_sealed(tmp_path: &Path, sealed: &[u8]) -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(tmp_path)?;
        let meta = file.metadata()?;
        if !is_regular_non_reparse(&meta) {
            return Err(Error::Storage(
                "temporary credential key file has unsafe attributes".into(),
            ));
        }
        file.write_all(sealed)?;
        file.sync_all()?;
        Ok(())
    }

    pub(super) fn load_or_create(
        data_dir: &Path,
        mode: KeyLoadMode,
    ) -> Result<Zeroizing<[u8; KEY_LEN]>> {
        let path = key_path(data_dir);
        match read_verified(&path) {
            Ok(key) => return Ok(key),
            Err(ReadKeyError::NotFound) if mode == KeyLoadMode::LoadOrCreate => {}
            Err(ReadKeyError::NotFound) => {
                return Err(Error::Storage(format!(
                    "credential key file {} is missing",
                    path.display()
                )));
            }
            Err(ReadKeyError::Invalid) => {
                return Err(Error::Storage(format!(
                    "credential key file {} failed DPAPI validation",
                    path.display()
                )));
            }
        }

        fs::create_dir_all(data_dir)?;
        let key = generate_key()?;
        let sealed = seal(&key)?;
        let tmp_path = data_dir.join(format!(
            ".{KEY_FILE_NAME}.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        if let Err(error) = write_temp_sealed(&tmp_path, &sealed) {
            remove_temp(&tmp_path);
            return Err(error);
        }

        let (tmp_wide, final_wide) = match (wide_null(&tmp_path), wide_null(&path)) {
            (Ok(tmp_wide), Ok(final_wide)) => (tmp_wide, final_wide),
            (Err(error), _) | (_, Err(error)) => {
                remove_temp(&tmp_path);
                return Err(error);
            }
        };

        const MAX_MOVE_RETRIES: usize = 20;
        for attempt in 0..MAX_MOVE_RETRIES {
            // SAFETY: `tmp_wide` and `final_wide` are valid NUL-terminated UTF-16 paths; flags=0
            // refuses to replace an existing destination file.
            let ok = unsafe { MoveFileExW(tmp_wide.as_ptr(), final_wide.as_ptr(), 0) };
            if ok != 0 {
                return Ok(key);
            }
            // SAFETY: `GetLastError` reads the calling thread's last Win32 error code.
            let code = unsafe { GetLastError() };
            match code {
                ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS => {
                    remove_temp(&tmp_path);
                    return read_verified(&path).map_err(|_| {
                        Error::Storage(format!(
                            "credential key file {} could not be verified after concurrent creation",
                            path.display()
                        ))
                    });
                }
                ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION => match read_verified(&path) {
                    Ok(existing) => {
                        remove_temp(&tmp_path);
                        return Ok(existing);
                    }
                    Err(ReadKeyError::NotFound) if attempt + 1 < MAX_MOVE_RETRIES => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => {
                        remove_temp(&tmp_path);
                        return Err(Error::Storage(format!(
                            "credential key file {} could not be verified",
                            path.display()
                        )));
                    }
                },
                _ => {
                    remove_temp(&tmp_path);
                    return Err(Error::Storage(format!(
                        "failed to publish credential key file {} (Win32 error {code})",
                        path.display()
                    )));
                }
            }
        }
        remove_temp(&tmp_path);
        Err(Error::Storage(format!(
            "timed out publishing credential key file {}",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        CredentialCipher, ENCRYPTED_PREFIX, KEY_FILE_NAME, KEY_LEN, decrypt_secret, encrypt_secret,
        is_encrypted,
    };

    #[test]
    fn round_trips_with_fresh_nonces_and_hides_plaintext() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secret = "sk-live-secret-credential-测试-123456";

        let first = encrypt_secret(dir.path(), secret).expect("first encrypt");
        let second = encrypt_secret(dir.path(), secret).expect("second encrypt");

        assert!(is_encrypted(&first), "first ciphertext must carry prefix");
        assert!(is_encrypted(&second), "second ciphertext must carry prefix");
        assert_ne!(first, second, "each encryption must use a fresh nonce");
        assert!(
            !first.contains(secret),
            "ciphertext must never contain plaintext"
        );
        assert_eq!(
            decrypt_secret(dir.path(), &first).expect("first decrypt"),
            secret,
            "first ciphertext must decrypt to original secret"
        );
        assert_eq!(
            decrypt_secret(dir.path(), &second).expect("second decrypt"),
            secret,
            "second ciphertext must decrypt to original secret"
        );

        let key_file = dir.path().join(KEY_FILE_NAME);
        assert!(key_file.is_file(), "credential.key must be created");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&key_file)
                .expect("key metadata")
                .permissions()
                .mode()
                & 0o7777;
            assert_eq!(mode, 0o600, "credential.key must have 0600 permissions");
            assert_eq!(
                fs::read(&key_file).expect("key bytes").len(),
                KEY_LEN,
                "credential.key must hold 32 raw bytes on Unix"
            );
        }
    }

    #[test]
    fn rejects_tampering_wrong_key_and_malformed_inputs() {
        let dir_a = tempfile::tempdir().expect("tempdir a");
        let dir_b = tempfile::tempdir().expect("tempdir b");
        let cipher_a = CredentialCipher::load_or_create(dir_a.path()).expect("cipher a");
        let cipher_b = CredentialCipher::load_or_create(dir_b.path()).expect("cipher b");

        let encrypted = cipher_a.encrypt("sk-tamper-check").expect("encrypt");
        assert!(
            cipher_b.decrypt(&encrypted).is_err(),
            "a different master key must fail authentication"
        );

        let encoded = encrypted
            .strip_prefix(ENCRYPTED_PREFIX)
            .expect("prefix present");
        let mut raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
            .expect("valid base64");
        for index in 0..raw.len() {
            raw[index] ^= 0x01;
            let tampered = format!(
                "{ENCRYPTED_PREFIX}{}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &raw)
            );
            assert!(
                cipher_a.decrypt(&tampered).is_err(),
                "bit flip at byte {index} must fail AEAD authentication"
            );
            raw[index] ^= 0x01;
        }

        for invalid in [
            "sk-plaintext-secret",
            "enc:v2:AAAA",
            "enc:v1:not-valid-base64!!!",
            "enc:v1:AAAA",
        ] {
            assert!(
                cipher_a.decrypt(invalid).is_err(),
                "malformed ciphertext '{invalid}' must be rejected"
            );
        }
    }

    #[test]
    fn load_existing_fails_when_keyfile_is_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(
            CredentialCipher::load_existing(dir.path()).is_err(),
            "load_existing must not silently create credential.key"
        );
        assert!(
            !dir.path().join(KEY_FILE_NAME).exists(),
            "failed load_existing must leave no keyfile behind"
        );
    }

    #[test]
    fn concurrent_load_or_create_converges_on_one_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let barrier = std::sync::Barrier::new(6);
        let ciphertexts: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..6)
                .map(|index| {
                    let dir = dir.path();
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        encrypt_secret(dir, &format!("sk-worker-{index}")).expect("encrypt")
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("thread joined"))
                .collect()
        });
        let reader = CredentialCipher::load_existing(dir.path()).expect("reopen key");
        for (index, ciphertext) in ciphertexts.iter().enumerate() {
            assert_eq!(
                reader.decrypt(ciphertext).expect("shared key decrypt"),
                format!("sk-worker-{index}"),
                "all concurrent creators must share the winning master key"
            );
        }
        let entries: Vec<_> = fs::read_dir(dir.path())
            .expect("read_dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "temporary keyfiles must not linger after concurrent creation"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_rejects_bad_permissions_symlinks_hardlinks_and_wrong_lengths() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let dir = tempfile::tempdir().expect("tempdir");
        let _ = CredentialCipher::load_or_create(dir.path()).expect("create key");
        let path = dir.path().join(KEY_FILE_NAME);

        for bad_mode in [0o644, 0o640, 0o604, 0o700, 0o4600] {
            fs::set_permissions(&path, fs::Permissions::from_mode(bad_mode)).expect("chmod");
            assert!(
                CredentialCipher::load_existing(dir.path()).is_err(),
                "exposed mode {bad_mode:o} must be rejected"
            );
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).expect("chmod 0400");
        assert!(
            CredentialCipher::load_existing(dir.path()).is_ok(),
            "read-only owner mode 0400 must be accepted"
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");

        let alias = dir.path().join("alias.key");
        fs::hard_link(&path, &alias).expect("hard_link");
        assert!(
            CredentialCipher::load_existing(dir.path()).is_err(),
            "hardlinked keyfile must be rejected"
        );
        fs::remove_file(&alias).expect("remove alias");

        for bad_len in [0_usize, 31, 33] {
            fs::write(&path, vec![0xAB; bad_len]).expect("write bad length");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
            assert!(
                CredentialCipher::load_existing(dir.path()).is_err(),
                "wrong keyfile length {bad_len} must be rejected"
            );
        }

        let target_dir = tempfile::tempdir().expect("target dir");
        let target = target_dir.path().join("decoy.key");
        fs::write(&target, [0x22; KEY_LEN]).expect("write decoy");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).expect("chmod decoy");
        fs::remove_file(&path).expect("remove key");
        symlink(&target, &path).expect("symlink");
        assert!(
            CredentialCipher::load_existing(dir.path()).is_err(),
            "symlink keyfile must be rejected"
        );
    }
}
