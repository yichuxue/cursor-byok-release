//! Windows-only OS integrations for Cursor takeover:
//! - Reading the `LocalMachine` and `CurrentUser` `ROOT` certificate stores and
//!   explicitly installing the local CA into `CurrentUser\ROOT` via Win32
//!   `CryptoAPI` (triggering Windows' standard root-certificate confirmation
//!   dialog without UAC) without shelling out to `certutil`.
//! - Registering/removing the managed `grokk` CLI bin directory in `HKCU\Environment\Path`.

#[cfg(target_os = "windows")]
use std::{ffi::c_void, io, ptr, slice};

#[cfg(target_os = "windows")]
use windows_sys::Win32::Security::Cryptography::{
    CERT_CONTEXT, CERT_STORE_OPEN_EXISTING_FLAG, CERT_STORE_PROV_SYSTEM_W,
    CERT_STORE_READONLY_FLAG, CERT_SYSTEM_STORE_CURRENT_USER, CERT_SYSTEM_STORE_LOCAL_MACHINE,
    CertCloseStore, CertEnumCertificatesInStore, CertFreeCertificateContext, CertOpenStore,
};

#[cfg(target_os = "windows")]
use super::{Error, Result};

/// `CERT_STORE_PROV_SYSTEM_W` takes the store name as a null-terminated UTF-16
/// pointer, so `ROOT` has to be widened at compile time.
#[cfg(target_os = "windows")]
const ROOT_STORE: *const u16 = windows_sys::w!("ROOT");

#[cfg(target_os = "windows")]
pub fn is_installed(cert: &str) -> Result<bool> {
    let expected = pem::parse(cert)
        .map(pem::Pem::into_contents)
        .map_err(|error| Error::Config(format!("parse CA PEM: {error}")))?;
    let mut last_error = None;
    let mut checked_any = false;
    for (location, label) in [
        (CERT_SYSTEM_STORE_LOCAL_MACHINE, "LocalMachine"),
        (CERT_SYSTEM_STORE_CURRENT_USER, "CurrentUser"),
    ] {
        match RootStore::open(location, label).and_then(|store| {
            let found = store.contains(&expected);
            store.close()?;
            Ok(found)
        }) {
            Ok(true) => return Ok(true),
            Ok(false) => checked_any = true,
            Err(error) => last_error = Some(error),
        }
    }
    if checked_any {
        Ok(false)
    } else {
        Err(last_error.unwrap_or_else(|| {
            Error::Config("unable to open the Windows Root certificate store".into())
        }))
    }
}

#[cfg(target_os = "windows")]
pub fn install_trust(cert_pem: &str) -> Result<super::CaTrustInstallOutcome> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Security::Cryptography::{
        CERT_STORE_ADD_REPLACE_EXISTING, CertAddEncodedCertificateToStore, PKCS_7_ASN_ENCODING,
        X509_ASN_ENCODING,
    };

    let der = pem::parse(cert_pem)
        .map(pem::Pem::into_contents)
        .map_err(|error| Error::Config(format!("parse CA PEM: {error}")))?;
    let der_len = u32::try_from(der.len())
        .map_err(|_| Error::Config("local CA certificate exceeds Windows API size limit".into()))?;
    let store = RootStore::open_writable(CERT_SYSTEM_STORE_CURRENT_USER, "CurrentUser")?;
    // SAFETY: `store.0` is a writable `CurrentUser\ROOT` handle, `der` holds
    // `der_len` DER-encoded X.509 certificate bytes, and `ppCertContext` is
    // null because the caller does not retain the added context.
    let added = unsafe {
        CertAddEncodedCertificateToStore(
            store.0,
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            der.as_ptr(),
            der_len,
            CERT_STORE_ADD_REPLACE_EXISTING,
            ptr::null_mut(),
        )
    };
    if added == 0 {
        // SAFETY: reads the calling thread's Win32 last-error code immediately
        // after `CertAddEncodedCertificateToStore` failed, before closing.
        let code = unsafe { GetLastError() };
        let outcome = classify_windows_install_error(code);
        tracing::warn!(
            win32_error = code,
            ?outcome,
            "Windows CurrentUser\\ROOT certificate installation did not complete"
        );
        let _ = store.close();
        return Ok(outcome);
    }
    store.close()?;
    Ok(super::CaTrustInstallOutcome::Trusted)
}

#[cfg(any(test, target_os = "windows"))]
const WIN32_ERROR_CANCELLED: u32 = 1223;
#[cfg(any(test, target_os = "windows"))]
const WIN32_HRESULT_CANCELLED: u32 = 0x8007_04C7;

#[cfg(any(test, target_os = "windows"))]
pub(super) fn classify_windows_install_error(code: u32) -> super::CaTrustInstallOutcome {
    if matches!(code, WIN32_ERROR_CANCELLED | WIN32_HRESULT_CANCELLED) {
        super::CaTrustInstallOutcome::Cancelled
    } else {
        super::CaTrustInstallOutcome::Failed
    }
}

/// A Windows `ROOT` certificate store (`LocalMachine` or `CurrentUser`), closed
/// on drop when not closed explicitly.
#[cfg(target_os = "windows")]
struct RootStore(*mut c_void);

#[cfg(target_os = "windows")]
impl RootStore {
    fn open(location: u32, label: &str) -> Result<Self> {
        let flags = location | CERT_STORE_OPEN_EXISTING_FLAG | CERT_STORE_READONLY_FLAG;
        Self::open_with_flags(flags, label)
    }

    fn open_writable(location: u32, label: &str) -> Result<Self> {
        // Omit `CERT_STORE_OPEN_EXISTING_FLAG` so fresh Windows profiles can
        // initialize `CurrentUser\ROOT` on first write.
        Self::open_with_flags(location, label)
    }

    fn open_with_flags(flags: u32, label: &str) -> Result<Self> {
        // SAFETY: `CERT_STORE_PROV_SYSTEM_W` with a null-terminated wide store
        // name and a null provider handle opens the requested Root store.
        let handle =
            unsafe { CertOpenStore(CERT_STORE_PROV_SYSTEM_W, 0, 0, flags, ROOT_STORE.cast()) };
        if handle.is_null() {
            return Err(Error::Config(format!(
                "open the Windows {label} Root store: {}",
                io::Error::last_os_error()
            )));
        }
        Ok(Self(handle))
    }

    fn contains(&self, expected: &[u8]) -> bool {
        // SAFETY: `self.0` is an open store and the enumeration cursor starts
        // as null, which asks for the first certificate.
        let mut current =
            Certificate::owned(unsafe { CertEnumCertificatesInStore(self.0, ptr::null()) });
        while let Some(certificate) = current {
            if certificate.encoded() == expected {
                return true;
            }
            current = certificate.advance(self);
        }
        false
    }

    /// Closes the store and reports whether Windows accepted it.
    fn close(mut self) -> Result<()> {
        let handle = std::mem::replace(&mut self.0, ptr::null_mut());
        // SAFETY: `handle` came from `CertOpenStore` and is closed exactly once;
        // the null stored back tells `Drop` there is nothing left to close.
        let closed = unsafe { CertCloseStore(handle, 0) };
        if closed == 0 {
            return Err(Error::Config(format!(
                "close the Windows certificate store: {}",
                io::Error::last_os_error()
            )));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl Drop for RootStore {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        // SAFETY: a non-null handle came from `CertOpenStore` and is closed once
        // here; `Drop` cannot report the failure, and `close` does when asked.
        unsafe { CertCloseStore(self.0, 0) };
    }
}

/// One `CERT_CONTEXT` owned by this module until it is advanced or dropped.
#[cfg(target_os = "windows")]
struct Certificate(*const CERT_CONTEXT);

#[cfg(target_os = "windows")]
impl Certificate {
    fn owned(context: *const CERT_CONTEXT) -> Option<Self> {
        (!context.is_null()).then_some(Self(context))
    }

    /// The DER bytes of the certificate this context points at.
    fn encoded(&self) -> &[u8] {
        // SAFETY: a context returned by the enumeration is live, and
        // `pbCertEncoded`/`cbCertEncoded` describe one encoded certificate it
        // owns.
        let context = unsafe { &*self.0 };
        let length = usize::try_from(context.cbCertEncoded).expect("certificate length fits usize");
        // SAFETY: `pbCertEncoded` and `length` come from the live context above,
        // which this guard keeps alive for as long as the returned slice is
        // borrowed.
        unsafe { slice::from_raw_parts(context.pbCertEncoded, length) }
    }

    /// Frees this context and returns the next one in the store.
    ///
    /// `CertEnumCertificatesInStore` frees the context it is handed, so the
    /// guard is disarmed rather than freed twice.
    fn advance(mut self, store: &RootStore) -> Option<Self> {
        // SAFETY: `self.0` is a live context from this store; the enumeration
        // takes ownership of it and returns the following certificate, which
        // the caller wraps again.
        let next = unsafe { CertEnumCertificatesInStore(store.0, self.0) };
        self.0 = ptr::null();
        Self::owned(next)
    }
}

#[cfg(target_os = "windows")]
impl Drop for Certificate {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        // SAFETY: the context is still owned by this guard and is freed once.
        unsafe { CertFreeCertificateContext(self.0) };
    }
}

#[cfg(target_os = "windows")]
const ENVIRONMENT_SUBKEY: *const u16 = windows_sys::w!("Environment");
#[cfg(target_os = "windows")]
const INTERNET_SETTINGS_SUBKEY: *const u16 =
    windows_sys::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");
#[cfg(target_os = "windows")]
const ENVIRONMENT_PARAM: *const u16 = windows_sys::w!("Environment");
#[cfg(target_os = "windows")]
const WM_SETTINGCHANGE_TIMEOUT_MS: u32 = 5_000;

/// Raw `WinINET` proxy fields read from `HKCU\...\Internet Settings`.
#[cfg(target_os = "windows")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct WindowsInternetProxy {
    pub(super) server: Option<String>,
    pub(super) override_list: Option<String>,
}

/// Reads the active Windows `WinINET` user proxy settings when `ProxyEnable` is
/// non-zero. Returns `None` when disabled or unreadable.
#[cfg(target_os = "windows")]
pub(super) fn read_windows_system_proxy() -> Option<WindowsInternetProxy> {
    let key = RegKey::open_read_subkey(
        INTERNET_SETTINGS_SUBKEY,
        "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings",
    )
    .ok()
    .flatten()?;
    if key.get_u32("ProxyEnable").ok().flatten().unwrap_or(0) == 0 {
        return None;
    }
    Some(WindowsInternetProxy {
        server: key.get_string("ProxyServer").ok().flatten(),
        override_list: key.get_string("ProxyOverride").ok().flatten(),
    })
}

/// Whether the Windows user `Path` in `HKCU\Environment` already contains `entry`.
#[cfg(target_os = "windows")]
pub(super) fn user_path_contains(entry: &str) -> bool {
    let Ok(Some(key)) = RegKey::open_read() else {
        return false;
    };
    let Ok(Some(current)) = key.get_string("Path") else {
        return false;
    };
    windows_path_contains(&current, entry)
}

/// Adds `entry` to `HKCU\Environment\Path` (as `REG_EXPAND_SZ`) if absent, and
/// broadcasts `WM_SETTINGCHANGE`.
#[cfg(target_os = "windows")]
pub(super) fn ensure_user_path_entry(entry: &str) -> Result<()> {
    let current = match RegKey::open_read()? {
        Some(key) => key.get_string("Path")?.unwrap_or_default(),
        None => String::new(),
    };
    if windows_path_contains(&current, entry) {
        return Ok(());
    }
    let updated = add_windows_path_entry(&current, entry);
    let key = RegKey::open_write()?;
    key.set_expand_string("Path", &updated)?;
    notify_environment_changed();
    Ok(())
}

/// Removes `entry` from `HKCU\Environment\Path` if present, and broadcasts
/// `WM_SETTINGCHANGE`.
#[cfg(target_os = "windows")]
pub(super) fn remove_user_path_entry(entry: &str) -> Result<()> {
    let current = match RegKey::open_read()? {
        Some(key) => key.get_string("Path")?.unwrap_or_default(),
        None => return Ok(()),
    };
    let Some(updated) = remove_windows_path_entry(&current, entry) else {
        return Ok(());
    };
    let key = RegKey::open_write()?;
    key.set_expand_string("Path", &updated)?;
    notify_environment_changed();
    Ok(())
}

#[cfg(target_os = "windows")]
fn notify_environment_changed() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    };

    // SAFETY: `HWND_BROADCAST`, `WM_SETTINGCHANGE`, and `ENVIRONMENT_PARAM`
    // notify Explorer and top-level windows that `HKCU\Environment` changed;
    // `SMTO_ABORTIFHUNG` prevents hung windows from stalling CLI installation.
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            ENVIRONMENT_PARAM.addr().cast_signed(),
            SMTO_ABORTIFHUNG,
            WM_SETTINGCHANGE_TIMEOUT_MS,
            ptr::null_mut(),
        )
    };
    if sent == 0 {
        tracing::warn!(
            error = %io::Error::last_os_error(),
            "WM_SETTINGCHANGE broadcast for user PATH did not finish cleanly"
        );
    }
}

#[cfg(target_os = "windows")]
struct RegKey(windows_sys::Win32::System::Registry::HKEY);

#[cfg(target_os = "windows")]
impl RegKey {
    fn open_read() -> Result<Option<Self>> {
        Self::open_read_subkey(ENVIRONMENT_SUBKEY, "HKCU\\Environment")
    }

    fn open_read_subkey(subkey: *const u16, label: &str) -> Result<Option<Self>> {
        use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ, RegOpenKeyExW};

        let mut handle = ptr::null_mut();
        // SAFETY: `HKEY_CURRENT_USER` and `subkey` are valid static null-terminated
        // UTF-16 inputs and `handle` receives the opened registry key.
        let status =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &raw mut handle) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(win32_reg_error("open", label, status));
        }
        Ok(Some(Self(handle)))
    }

    fn open_write() -> Result<Self> {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, RegCreateKeyExW,
        };

        let mut handle = ptr::null_mut();
        // SAFETY: `HKEY_CURRENT_USER` and `ENVIRONMENT_SUBKEY` are valid static
        // inputs and `handle` receives the opened or created `HKCU\Environment` key.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                ENVIRONMENT_SUBKEY,
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                ptr::null(),
                &raw mut handle,
                ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(win32_reg_error("create", "HKCU\\Environment", status));
        }
        Ok(Self(handle))
    }

    fn get_u32(&self, name: &str) -> Result<Option<u32>> {
        use windows_sys::Win32::Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE,
        };
        use windows_sys::Win32::System::Registry::{RRF_RT_REG_DWORD, RegGetValueW};

        let wide_name = encode_wide(name);
        let mut value: u32 = 0;
        let mut byte_len =
            u32::try_from(std::mem::size_of::<u32>()).expect("u32 byte size always fits in u32");
        // SAFETY: `self.0` is an open registry key, `wide_name` is null-terminated
        // UTF-16, and `value` has space for `byte_len` bytes of `REG_DWORD`.
        let status = unsafe {
            RegGetValueW(
                self.0,
                ptr::null(),
                wide_name.as_ptr(),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                (&raw mut value).cast(),
                &raw mut byte_len,
            )
        };
        match status {
            ERROR_SUCCESS => Ok(Some(value)),
            ERROR_FILE_NOT_FOUND | ERROR_UNSUPPORTED_TYPE => Ok(None),
            other => Err(win32_reg_error("read", name, other)),
        }
    }

    fn get_string(&self, name: &str) -> Result<Option<String>> {
        use windows_sys::Win32::Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE,
        };
        use windows_sys::Win32::System::Registry::{
            RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
        };

        let wide_name = encode_wide(name);
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        for _ in 0..4 {
            let mut byte_len: u32 = 0;
            // SAFETY: `self.0` is an open registry key and `wide_name` is
            // null-terminated UTF-16; passing null `pvData` queries the size.
            let status = unsafe {
                RegGetValueW(
                    self.0,
                    ptr::null(),
                    wide_name.as_ptr(),
                    flags,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &raw mut byte_len,
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if status == ERROR_UNSUPPORTED_TYPE {
                return Ok(Some("<non-string>".to_owned()));
            }
            if status != ERROR_SUCCESS && status != ERROR_MORE_DATA {
                return Err(win32_reg_error("read", name, status));
            }
            if byte_len == 0 {
                return Ok(None);
            }
            let word_len = usize::try_from(byte_len)
                .map_err(|_| Error::Config(format!("registry value {name} length overflow")))?
                .div_ceil(2);
            let mut words = vec![0u16; word_len];
            let mut actual_bytes = u32::try_from(std::mem::size_of_val(words.as_slice()))
                .map_err(|_| Error::Config(format!("registry value {name} is too large")))?;
            // SAFETY: `words` is a writable buffer of `actual_bytes` bytes for `RegGetValueW`.
            let read_status = unsafe {
                RegGetValueW(
                    self.0,
                    ptr::null(),
                    wide_name.as_ptr(),
                    flags,
                    ptr::null_mut(),
                    words.as_mut_ptr().cast(),
                    &raw mut actual_bytes,
                )
            };
            match read_status {
                ERROR_SUCCESS => {
                    let read_words = usize::try_from(actual_bytes)
                        .map_or(words.len(), |bytes| bytes.div_ceil(2).min(words.len()));
                    return Ok(decode_reg_sz(&words[..read_words]));
                }
                ERROR_FILE_NOT_FOUND => return Ok(None),
                ERROR_MORE_DATA => {}
                ERROR_UNSUPPORTED_TYPE => return Ok(Some("<non-string>".to_owned())),
                other => return Err(win32_reg_error("read", name, other)),
            }
        }
        Err(Error::Process(format!(
            "HKCU\\Environment {name} kept changing while reading"
        )))
    }

    fn set_expand_string(&self, name: &str, value: &str) -> Result<()> {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{REG_EXPAND_SZ, RegSetValueExW};

        let wide_name = encode_wide(name);
        let wide_value = encode_wide(value);
        let byte_len = u32::try_from(std::mem::size_of_val(wide_value.as_slice()))
            .map_err(|_| Error::Config(format!("registry value {name} is too large")))?;
        // SAFETY: `self.0` is open with `KEY_SET_VALUE`, `wide_name` is
        // null-terminated UTF-16, and `wide_value` spans `byte_len` bytes.
        let status = unsafe {
            RegSetValueExW(
                self.0,
                wide_name.as_ptr(),
                0,
                REG_EXPAND_SZ,
                wide_value.as_ptr().cast(),
                byte_len,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(win32_reg_error("write", name, status))
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` came from `RegOpenKeyExW` or `RegCreateKeyExW` and is closed once.
            unsafe { windows_sys::Win32::System::Registry::RegCloseKey(self.0) };
        }
    }
}

#[cfg(target_os = "windows")]
fn win32_reg_error(action: &str, name: &str, status: u32) -> Error {
    let raw = i32::try_from(status).map_or_else(
        |_| format!("code {status}"),
        |code| io::Error::from_raw_os_error(code).to_string(),
    );
    Error::Process(format!("cannot {action} HKCU\\Environment {name}: {raw}"))
}

#[cfg(target_os = "windows")]
fn encode_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(any(test, target_os = "windows"))]
fn decode_reg_sz(words: &[u16]) -> Option<String> {
    let end = words
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(words.len());
    let decoded = String::from_utf16_lossy(&words[..end]);
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then_some(trimmed.to_owned())
}

#[cfg(any(test, target_os = "windows"))]
fn normalize_windows_path_entry(entry: &str) -> String {
    entry.trim().trim_end_matches(['\\', '/']).to_lowercase()
}

#[cfg(any(test, target_os = "windows"))]
fn windows_path_contains(path_value: &str, entry: &str) -> bool {
    let want = normalize_windows_path_entry(entry);
    !want.is_empty()
        && path_value
            .split(';')
            .any(|part| normalize_windows_path_entry(part) == want)
}

#[cfg(any(test, target_os = "windows"))]
fn add_windows_path_entry(path_value: &str, entry: &str) -> String {
    if windows_path_contains(path_value, entry) {
        return path_value.to_owned();
    }
    let trimmed = path_value.trim_end_matches(';');
    if trimmed.is_empty() {
        entry.to_owned()
    } else {
        format!("{trimmed};{entry}")
    }
}

#[cfg(any(test, target_os = "windows"))]
fn remove_windows_path_entry(path_value: &str, entry: &str) -> Option<String> {
    if !windows_path_contains(path_value, entry) {
        return None;
    }
    let want = normalize_windows_path_entry(entry);
    let kept: Vec<&str> = path_value
        .split(';')
        .filter(|part| !part.trim().is_empty() && normalize_windows_path_entry(part) != want)
        .collect();
    Some(kept.join(";"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_windows_registry_utf16_strings() {
        let mut units: Vec<u16> = " http://127.0.0.1:39831 \0ignored".encode_utf16().collect();
        assert_eq!(
            decode_reg_sz(&units).as_deref(),
            Some("http://127.0.0.1:39831")
        );
        units = "   \0".encode_utf16().collect();
        assert_eq!(decode_reg_sz(&units), None);
        assert_eq!(decode_reg_sz(&[]), None);
    }

    #[test]
    fn adds_and_removes_windows_path_entries_case_insensitively() {
        let entry = r"C:\Users\demo\.cursor-byok-next\cli\bin";
        let base = r"%USERPROFILE%\bin;C:\Tools";
        assert!(!windows_path_contains(base, entry));

        let added = add_windows_path_entry(base, entry);
        assert!(windows_path_contains(&added, entry));
        assert!(windows_path_contains(
            &added,
            r"c:\users\demo\.cursor-byok-next\cli\bin\"
        ));
        assert_eq!(add_windows_path_entry(&added, entry), added);

        let removed = remove_windows_path_entry(&added, entry).unwrap();
        assert_eq!(removed, base);
        assert_eq!(remove_windows_path_entry(&removed, entry), None);
    }

    #[test]
    fn classifies_windows_ca_install_error_codes() {
        assert_eq!(
            classify_windows_install_error(WIN32_ERROR_CANCELLED),
            super::super::CaTrustInstallOutcome::Cancelled
        );
        assert_eq!(
            classify_windows_install_error(WIN32_HRESULT_CANCELLED),
            super::super::CaTrustInstallOutcome::Cancelled
        );
        assert_eq!(
            classify_windows_install_error(5),
            super::super::CaTrustInstallOutcome::Failed
        );
        assert_eq!(
            classify_windows_install_error(0),
            super::super::CaTrustInstallOutcome::Failed
        );
    }
}
