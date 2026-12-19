use security_framework::os::macos::keychain::SecKeychain;

use crate::{Error, Result};

const SERVICE: &str = "dev.cursorbyok.desktop";
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

pub(super) fn read(id: &str) -> Result<String> {
    let (bytes, _item) = SecKeychain::default()
        .and_then(|keychain| keychain.find_generic_password(SERVICE, id))
        .map_err(|error| {
            tracing::warn!(
                operation = "read",
                os_status = error.code(),
                "macOS Keychain operation failed"
            );
            Error::CredentialsUnavailable
        })?;
    std::str::from_utf8(bytes.as_ref())
        .map(str::to_owned)
        .map_err(|_| Error::CredentialsUnavailable)
}

pub(super) fn create(id: &str, value: &str) -> Result<()> {
    SecKeychain::default()
        .and_then(|keychain| keychain.add_generic_password(SERVICE, id, value.as_bytes()))
        .map_err(|error| {
            tracing::warn!(
                operation = "create",
                os_status = error.code(),
                "macOS Keychain operation failed"
            );
            Error::CredentialsUnavailable
        })
}

pub(super) fn delete(id: &str) -> Result<()> {
    let keychain = SecKeychain::default().map_err(|error| {
        tracing::warn!(
            operation = "delete",
            os_status = error.code(),
            "macOS Keychain operation failed"
        );
        Error::CredentialsUnavailable
    })?;
    match keychain.find_generic_password(SERVICE, id) {
        Ok((_bytes, item)) => {
            item.delete();
            Ok(())
        }
        Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
        Err(error) => {
            tracing::warn!(
                operation = "delete",
                os_status = error.code(),
                "macOS Keychain operation failed"
            );
            Err(Error::CredentialsUnavailable)
        }
    }
}
