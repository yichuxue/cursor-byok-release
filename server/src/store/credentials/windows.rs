use std::{
    fs::File,
    io::{Read, Seek, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Component, Path, Prefix},
    ptr::{self, NonNull},
    slice,
};

use windows_sys::Win32::{
    Foundation::{GetLastError, LocalFree, ERROR_NOT_FOUND},
    Security::{
        Credentials::{
            CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW,
            CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
        },
        Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    },
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ,
    },
};

use crate::{store::windows_file::inspect, Error, Result};

pub(super) const MAX_SYSTEM_BYTES: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;

fn unavailable() -> Error {
    Error::Config("Windows Credential Manager unavailable".into())
}

fn valid(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

fn target(id: &str) -> Vec<u16> {
    format!("Cursor BYOK/credential/{id}\0")
        .encode_utf16()
        .collect()
}

struct Credential(NonNull<CREDENTIALW>);

impl Credential {
    fn find(id: &str) -> Result<Option<Self>> {
        let name = target(id);
        let mut pointer = ptr::null_mut();
        if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut pointer) } == 0 {
            return match unsafe { GetLastError() } {
                ERROR_NOT_FOUND => Ok(None),
                code => {
                    tracing::warn!(
                        operation = "read",
                        win32_error = code,
                        "Windows Credential Manager operation failed"
                    );
                    Err(unavailable())
                }
            };
        }
        Ok(Some(Self(NonNull::new(pointer).ok_or_else(unavailable)?)))
    }

    fn bytes(&self) -> Result<&[u8]> {
        let credential = unsafe { self.0.as_ref() };
        if credential.CredentialBlob.is_null()
            || !(1..=CRED_MAX_CREDENTIAL_BLOB_SIZE).contains(&credential.CredentialBlobSize)
        {
            return Err(unavailable());
        }
        Ok(unsafe {
            slice::from_raw_parts(
                credential.CredentialBlob,
                credential.CredentialBlobSize as usize,
            )
        })
    }
}

impl Drop for Credential {
    fn drop(&mut self) {
        unsafe { CredFree(self.0.as_ptr().cast()) };
    }
}

pub(super) fn read(id: &str) -> Result<String> {
    let credential = Credential::find(id)?
        .ok_or_else(|| Error::Config("Windows credential not found".into()))?;
    let value = std::str::from_utf8(credential.bytes()?).map_err(|_| unavailable())?;
    if !valid(value) {
        return Err(unavailable());
    }
    Ok(value.to_owned())
}

pub(super) fn create(id: &str, value: &str) -> Result<()> {
    if value.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize || !valid(value) {
        return Err(Error::Config("invalid Windows credential format".into()));
    }
    if let Some(existing) = Credential::find(id)? {
        return verify(existing.bytes()?, value);
    }
    let mut name = target(id);
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: name.as_mut_ptr(),
        CredentialBlobSize: value.len() as u32,
        CredentialBlob: value.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..CREDENTIALW::default()
    };
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        let code = unsafe { GetLastError() };
        tracing::warn!(
            operation = "create",
            win32_error = code,
            "Windows Credential Manager operation failed"
        );
        return Err(unavailable());
    }
    verify(read(id)?.as_bytes(), value)
}

pub(super) fn delete(id: &str) -> Result<()> {
    let name = target(id);
    if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
        return match unsafe { GetLastError() } {
            ERROR_NOT_FOUND => Ok(()),
            code => {
                tracing::warn!(
                    operation = "delete",
                    win32_error = code,
                    "Windows Credential Manager operation failed"
                );
                Err(unavailable())
            }
        };
    }
    Ok(())
}

fn verify(actual: &[u8], expected: &str) -> Result<()> {
    if actual != expected.as_bytes() {
        return Err(Error::Config(
            "Windows credential reference conflict".into(),
        ));
    }
    Ok(())
}

const MAX_PLAIN: usize = 64 * 1024;
const MAX_SEALED: usize = 128 * 1024;

fn mount_error() -> Error {
    Error::Config("protected Windows credential mount unavailable".into())
}

fn open_mount(root: &Path, id: &str) -> Result<Vec<File>> {
    if !root.is_absolute()
        || root.file_name().is_none()
        || !matches!(root.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || root.components().any(|part| part == Component::ParentDir)
        || id.len() != 36
        || !uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
    {
        return Err(mount_error());
    }
    let mut path = std::path::PathBuf::new();
    let mut handles = Vec::new();
    for part in root.components() {
        path.push(part);
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        let directory = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(&path)
            .map_err(|_| mount_error())?;
        inspect(&directory, true).map_err(|_| mount_error())?;
        handles.push(directory);
    }
    Ok(handles)
}

enum Operation {
    Protect,
    Unprotect,
}

fn transform(id: &str, input: &[u8], operation: Operation) -> Result<Vec<u8>> {
    let (input_limit, output_limit) = match operation {
        Operation::Protect => (MAX_PLAIN, MAX_SEALED),
        Operation::Unprotect => (MAX_SEALED, MAX_PLAIN),
    };
    if !(1..=input_limit).contains(&input.len()) {
        return Err(mount_error());
    }
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let binding = format!("Cursor BYOK/credential/{id}");
    let entropy = blob(binding.as_bytes());
    let input = blob(input);
    let mut output = CRYPT_INTEGER_BLOB::default();
    let success = match operation {
        Operation::Protect => unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                &entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        },
        Operation::Unprotect => unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                &entropy,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        },
    };
    if success == 0 || output.pbData.is_null() {
        return Err(mount_error());
    }
    let length = output.cbData as usize;
    let result = if (1..=output_limit).contains(&length) {
        let bytes = unsafe { slice::from_raw_parts_mut(output.pbData, length) };
        let result = bytes.to_vec();
        if matches!(operation, Operation::Unprotect) {
            for byte in bytes {
                unsafe { ptr::write_volatile(byte, 0) };
            }
        }
        Ok(result)
    } else {
        Err(mount_error())
    };
    unsafe { LocalFree(output.pbData.cast()) };
    result
}

fn decrypt(file: &mut File, id: &str) -> Result<String> {
    let info = inspect(file, false).map_err(|_| mount_error())?;
    let length = info.nFileSizeLow as usize;
    if info.nFileSizeHigh != 0 || !(1..=MAX_SEALED).contains(&length) {
        return Err(mount_error());
    }
    let mut encrypted = vec![0; length];
    file.read_exact(&mut encrypted).map_err(|_| mount_error())?;
    let value = String::from_utf8(transform(id, &encrypted, Operation::Unprotect)?)
        .map_err(|_| mount_error())?;
    if !valid(&value) {
        return Err(mount_error());
    }
    Ok(value)
}

pub(super) fn read_mount(root: &Path, id: &str) -> Result<String> {
    let _directories = open_mount(root, id)?;
    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root.join(id))
        .map_err(|_| mount_error())?;
    decrypt(&mut file, id)
}

pub(super) fn create_mount(root: &Path, id: &str, value: &str) -> Result<()> {
    let _directories = open_mount(root, id)?;
    if value.len() > MAX_PLAIN || !valid(value) {
        return Err(mount_error());
    }
    let encrypted = transform(id, value.as_bytes(), Operation::Protect)?;
    let mut file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root.join(id))
        .map_err(|_| mount_error())?;
    inspect(&file, false).map_err(|_| mount_error())?;
    file.write_all(&encrypted).map_err(|_| mount_error())?;
    file.sync_all().map_err(|_| mount_error())?;
    file.rewind().map_err(|_| mount_error())?;
    verify(decrypt(&mut file, id)?.as_bytes(), value)
}

pub(super) fn delete_mount(root: &Path, id: &str) -> Result<()> {
    let _directories = open_mount(root, id)?;
    let path = root.join(id);
    let file = match File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(mount_error()),
    };
    inspect(&file, false).map_err(|_| mount_error())?;
    drop(file);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(mount_error()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const ID: &str = "06537487-901c-45f3-9bed-491c33ed2e31";
    const OTHER: &str = "5d8e476a-adf8-43dd-a3be-3c170a357820";
    const SAMPLE: &str = "Windows mount test fixture 测试";

    #[test]
    fn mounted_credential_is_bound_to_its_reference_and_cannot_be_recreated() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        create_mount(root, ID, SAMPLE).unwrap();
        let sealed = fs::read(root.join(ID)).unwrap();
        assert!(!sealed
            .windows(SAMPLE.len())
            .any(|bytes| bytes == SAMPLE.as_bytes()));
        for value in [SAMPLE, "different"] {
            let error = create_mount(root, ID, value).unwrap_err().to_string();
            assert!(!error.contains(ID) && !error.contains(SAMPLE) && !error.contains(value));
        }
        assert!(sealed == fs::read(root.join(ID)).unwrap());
        assert!(read_mount(root, ID).unwrap() == SAMPLE);
        fs::write(root.join(OTHER), sealed).unwrap();
        assert!(read_mount(root, OTHER).is_err());
    }

    #[test]
    fn mount_refuses_plaintext_invalid_references_and_hard_links() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::write(root.join(ID), SAMPLE).unwrap();
        assert!(read_mount(root, ID).is_err());
        assert!(create_mount(root, ID, SAMPLE).is_err());
        assert!(fs::read(root.join(ID)).unwrap() == SAMPLE.as_bytes());
        assert!(create_mount(root, "../invalid", SAMPLE).is_err());
        create_mount(root, OTHER, SAMPLE).unwrap();
        fs::hard_link(root.join(OTHER), root.join("link")).unwrap();
        assert!(read_mount(root, OTHER).is_err());
        assert!(create_mount(root, OTHER, SAMPLE).is_err());
    }
}
