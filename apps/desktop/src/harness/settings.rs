//! Points Cursor's own HTTP stack at the local proxy.
//!
//! Cursor reads its proxy from `settings.json`; these seven keys plus
//! sanitized `http.noProxy` are the contract, edited surgically via [`jsonc`]
//! so user comments, key order, and formatting survive takeover and restore.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Error, Result,
    jsonc::{self, SettingsMap},
    proxy,
};

const NO_PROXY_KEY: &str = "http.noProxy";
/// The exact values takeover writes. A proxy is "managed" only when all of them
/// still hold, which is what keeps this app from deleting someone else's proxy.
const PROXY_KEY: &str = "http.proxy";
const KERBEROS_KEY: &str = "http.proxyKerberosServicePrincipal";
const SUPPORT_KEY: &str = "http.proxySupport";
const DISABLE_HTTP2_KEY: &str = "cursor.general.disableHttp2";
const SYSTEM_CERTS_KEY: &str = "http.experimental.systemCertificatesV2";
const STARTUP_CONNECT_TRANSPORT_KEY: &str = "cursor.experimental.startupConnectTransport";
const REMOTE_INFERENCE_ROUTE_KEY: &str = "cursorAgentHost.remoteInferenceRoute";

/// Every managed proxy key takeover writes; clearing removes or restores these.
const MANAGED_KEYS: [&str; 7] = [
    PROXY_KEY,
    KERBEROS_KEY,
    SUPPORT_KEY,
    DISABLE_HTTP2_KEY,
    SYSTEM_CERTS_KEY,
    STARTUP_CONNECT_TRANSPORT_KEY,
    REMOTE_INFERENCE_ROUTE_KEY,
];

const PROXY_SUPPORT_ON: &str = "on";
const REMOTE_INFERENCE_ROUTE_ALWAYS: &str = "always";
const SETTINGS_BACKUP_FILENAME: &str = "cursor-settings-backup.json";

/// Snapshot of Cursor's `http.noProxy` taken before takeover modified it,
/// paired with the exact entries takeover wrote so cleanup only restores when
/// the user did not edit `http.noProxy` in the meantime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoProxyBackup {
    /// Original JSON value of `http.noProxy`, or `None` when the key was absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<Value>,
    /// Sanitized `http.noProxy` entries written by takeover.
    pub written: Vec<String>,
}

/// Persisted snapshot of all pre-takeover values for managed keys (including
/// `http.proxy` with credentials or query/fragment characters, and `http.noProxy`).
/// Stored with mode `0o600` on Unix inside the app data directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsBackup {
    proxy_url: String,
    /// Original pre-takeover values for keys that existed before takeover.
    /// Keys absent here were absent before takeover and are deleted on restore.
    original: BTreeMap<String, Value>,
    /// Exact values written by takeover for every managed key (including `http.noProxy`).
    written: BTreeMap<String, Value>,
}

/// Cursor's user settings file, edited surgically in place.
#[derive(Debug)]
pub struct SettingsStore {
    path: PathBuf,
    backup_path: PathBuf,
}

/// Whether `settings.json` carries the exact proxy takeover writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSettings {
    /// No proxy URL is known, so there is nothing to compare against.
    NotConfigured,
    /// The managed keys are absent or were changed by someone else.
    Missing,
    /// Every managed key still holds what takeover wrote.
    Applied,
}

impl ManagedSettings {
    /// Whether the file holds the managed signature.
    #[must_use]
    pub fn is_applied(self) -> bool {
        self == Self::Applied
    }
}

impl SettingsStore {
    /// Cursor's real settings file, storing the pre-takeover restore backup in
    /// the app's managed data directory.
    ///
    /// # Errors
    ///
    /// Fails when the home directory or app data directory cannot be resolved,
    /// or the platform is unsupported.
    pub fn managed() -> Result<Self> {
        let data_dir = crate::storage::data_dir()?;
        Self::managed_in(&data_dir)
    }

    /// Cursor's real settings file, storing the pre-takeover restore backup
    /// under `data_dir`.
    ///
    /// # Errors
    ///
    /// Fails when the home directory cannot be resolved or the platform is one
    /// this app does not support.
    pub fn managed_in(data_dir: &Path) -> Result<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| Error::Config("cannot resolve the user home directory".into()))?;
        let path = match std::env::consts::OS {
            "macos" => home.join("Library/Application Support/Cursor/User/settings.json"),
            "windows" => std::env::var_os("APPDATA")
                .filter(|value| !value.is_empty())
                .map_or_else(|| home.join("AppData/Roaming"), PathBuf::from)
                .join("Cursor/User/settings.json"),
            "linux" => std::env::var_os("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map_or_else(|| home.join(".config"), PathBuf::from)
                .join("Cursor/User/settings.json"),
            platform => {
                return Err(Error::Config(format!(
                    "Cursor settings are unsupported on {platform}"
                )));
            }
        };
        Ok(Self {
            path,
            backup_path: data_dir.join(SETTINGS_BACKUP_FILENAME),
        })
    }

    /// A store over an explicit file, for tests.
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        let backup_path = path.with_file_name(format!(".{SETTINGS_BACKUP_FILENAME}"));
        Self { path, backup_path }
    }

    /// Writes every managed key and sanitizes `http.noProxy` surgically in place
    /// so user comments, key order, formatting, and non-Cursor exclusions stay
    /// intact while original pre-takeover values are recorded for restore.
    ///
    /// # Errors
    ///
    /// Fails when the existing file cannot be parsed or the patched file cannot
    /// be written.
    pub fn write_proxy_settings(&self, proxy_url: &str) -> Result<NoProxyBackup> {
        let raw_text = self.read_raw()?;
        let current = jsonc::parse(&raw_text)?;
        let existing_backup = self.read_backup()?;

        let mut original = if let Some(previous) = &existing_backup {
            let mut merged = previous.original.clone();
            // Adopt external edits or deletions to any managed key since
            // takeover last wrote it, as well as any newly added managed key
            // not tracked by an earlier backup.
            for key in MANAGED_KEYS {
                if current.get(key) != previous.written.get(key) {
                    match current.get(key) {
                        Some(value) => {
                            merged.insert(key.to_owned(), value.clone());
                        }
                        None => {
                            merged.remove(key);
                        }
                    }
                }
            }
            merged
        } else if is_stale_takeover_settings(&current) {
            tracing::info!(
                path = %self.path.display(),
                "detected stale loopback takeover settings without a backup; omitting stale loopback values from restore baseline"
            );
            let mut preserved = BTreeMap::new();
            if let Some(value) = current.get(NO_PROXY_KEY) {
                preserved.insert(NO_PROXY_KEY.to_owned(), value.clone());
            }
            preserved
        } else {
            let mut captured = BTreeMap::new();
            for key in all_tracked_keys() {
                if let Some(value) = current.get(key) {
                    captured.insert(key.to_owned(), value.clone());
                }
            }
            captured
        };

        // Determine the `http.noProxy` source to sanitize: if a backup already
        // exists and the user hasn't edited `http.noProxy` since takeover wrote
        // it, re-sanitize from the saved pre-takeover value; if the user edited
        // it during takeover, adopt their new value as the restore baseline.
        let no_proxy_original = if let Some(previous) = &existing_backup {
            if current.get(NO_PROXY_KEY) == previous.written.get(NO_PROXY_KEY) {
                previous.original.get(NO_PROXY_KEY).cloned()
            } else {
                let updated = current.get(NO_PROXY_KEY).cloned();
                match &updated {
                    Some(value) => {
                        original.insert(NO_PROXY_KEY.to_owned(), value.clone());
                    }
                    None => {
                        original.remove(NO_PROXY_KEY);
                    }
                }
                updated
            }
        } else {
            original.get(NO_PROXY_KEY).cloned()
        };

        let written_no_proxy = sanitize_settings_no_proxy(no_proxy_original.as_ref());
        let mut written = managed_values(proxy_url);
        written.insert(
            NO_PROXY_KEY.to_owned(),
            no_proxy_json_value(&written_no_proxy),
        );

        let mut target = current;
        let mut managed_set = BTreeSet::new();
        for (key, value) in &written {
            managed_set.insert(key.clone());
            target.insert(key.clone(), value.clone());
        }

        // Validate and render the JSONC patch BEFORE touching either the backup
        // file or `settings.json`, so malformed or duplicate-key files fail
        // cleanly with zero side effects.
        let patched = jsonc::patch(&raw_text, &target, &managed_set)?;

        let backup = SettingsBackup {
            proxy_url: proxy_url.to_owned(),
            original,
            written,
        };
        self.write_backup(&backup)?;
        if let Err(error) = self.write_raw(&patched) {
            if existing_backup.is_none() {
                self.remove_backup();
            }
            return Err(error);
        }

        Ok(NoProxyBackup {
            original: no_proxy_original,
            written: written_no_proxy,
        })
    }

    /// Restores pre-takeover values (or removes managed keys that were absent
    /// before takeover) when settings match `proxy_url`. Externally edited keys
    /// are preserved, and a loopback proxy belonging to another tool survives.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be parsed or rewritten.
    pub fn clear_proxy_settings(
        &self,
        proxy_url: &str,
        no_proxy_backup: Option<&NoProxyBackup>,
    ) -> Result<bool> {
        let raw_text = self.read_raw()?;
        let current = jsonc::parse(&raw_text)?;
        let existing_backup = self.read_backup()?;

        if let Some(backup) = existing_backup.filter(|saved| saved.proxy_url == proxy_url) {
            let mut target = current.clone();
            let mut touched = BTreeSet::new();

            for (key, written_value) in &backup.written {
                if current.get(key) != Some(written_value) {
                    continue;
                }
                touched.insert(key.clone());
                if let Some(original_value) = backup.original.get(key) {
                    target.insert(key.clone(), original_value.clone());
                } else {
                    target.remove(key);
                }
            }

            if !touched.is_empty() {
                let patched = jsonc::patch(&raw_text, &target, &touched)?;
                self.write_raw(&patched)?;
            }
            self.remove_backup();
            return Ok(!touched.is_empty());
        }

        if !matches_managed_proxy(&current, proxy_url) {
            return Ok(false);
        }

        let mut target = current.clone();
        let mut touched = BTreeSet::new();
        for key in MANAGED_KEYS {
            if target.remove(key).is_some() {
                touched.insert(key.to_owned());
            }
        }
        if let Some(backup) = no_proxy_backup
            && current.get(NO_PROXY_KEY) == Some(&no_proxy_json_value(&backup.written))
        {
            touched.insert(NO_PROXY_KEY.to_owned());
            match &backup.original {
                Some(original) => {
                    target.insert(NO_PROXY_KEY.to_owned(), original.clone());
                }
                None => {
                    target.remove(NO_PROXY_KEY);
                }
            }
        }
        let patched = jsonc::patch(&raw_text, &target, &touched)?;
        self.write_raw(&patched)?;
        self.remove_backup();
        Ok(true)
    }

    /// Whether the file currently holds the managed signature for `proxy_url`.
    /// Reads settings even when no proxy URL is known, so corruption is still
    /// visible to the status screen rather than looking like "disabled".
    ///
    /// # Errors
    ///
    /// Fails when the file exists but cannot be parsed.
    pub fn managed_state(&self, proxy_url: Option<&str>) -> Result<ManagedSettings> {
        let settings = self.read()?;
        let Some(url) = proxy_url else {
            return Ok(ManagedSettings::NotConfigured);
        };
        Ok(if matches_managed_proxy(&settings, url) {
            ManagedSettings::Applied
        } else {
            ManagedSettings::Missing
        })
    }

    /// Returns the proxy URL currently active in `settings.json` when all
    /// managed loopback keys match it.
    ///
    /// # Errors
    ///
    /// Fails when the file exists but cannot be parsed.
    pub fn active_managed_proxy_url(&self) -> Result<Option<String>> {
        let settings = self.read()?;
        let Some(proxy_url) = settings.get(PROXY_KEY).and_then(Value::as_str) else {
            return Ok(None);
        };
        Ok(matches_managed_proxy(&settings, proxy_url).then(|| proxy_url.to_owned()))
    }

    fn read_raw(&self) -> Result<String> {
        match fs::read_to_string(&self.path) {
            Ok(data) => Ok(data),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// Cursor's file is JSONC (`json5`), and a missing file is an empty one.
    fn read(&self) -> Result<SettingsMap> {
        jsonc::parse(&self.read_raw()?)
    }

    /// Cursor may be running: replace atomically, never truncate in place.
    fn write_raw(&self, text: &str) -> Result<()> {
        crate::storage::write(&self.path, text.as_bytes())?;
        Ok(())
    }

    fn read_backup(&self) -> Result<Option<SettingsBackup>> {
        let data = match fs::read_to_string(&self.backup_path) {
            Ok(data) => data,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        match serde_json::from_str(&data) {
            Ok(backup) => Ok(Some(backup)),
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %self.backup_path.display(),
                    "ignoring unreadable Cursor settings backup file"
                );
                Ok(None)
            }
        }
    }

    fn write_backup(&self, backup: &SettingsBackup) -> Result<()> {
        let mut data = serde_json::to_vec_pretty(backup)?;
        data.push(b'\n');
        // Owner-only on Unix because `original["http.proxy"]` may hold corporate proxy credentials.
        crate::storage::write_with_mode(&self.backup_path, &data, 0o600)?;
        Ok(())
    }

    fn remove_backup(&self) {
        if let Err(error) = fs::remove_file(&self.backup_path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(
                %error,
                path = %self.backup_path.display(),
                "could not remove Cursor settings backup file"
            );
        }
    }
}

fn all_tracked_keys() -> impl Iterator<Item = &'static str> {
    MANAGED_KEYS
        .into_iter()
        .chain(std::iter::once(NO_PROXY_KEY))
}

fn managed_values(proxy_url: &str) -> SettingsMap {
    SettingsMap::from([
        (PROXY_KEY.to_owned(), json!(proxy_url)),
        (KERBEROS_KEY.to_owned(), json!(proxy_url)),
        (SUPPORT_KEY.to_owned(), json!(PROXY_SUPPORT_ON)),
        (DISABLE_HTTP2_KEY.to_owned(), json!(true)),
        (SYSTEM_CERTS_KEY.to_owned(), json!(true)),
        (STARTUP_CONNECT_TRANSPORT_KEY.to_owned(), json!(false)),
        (
            REMOTE_INFERENCE_ROUTE_KEY.to_owned(),
            json!(REMOTE_INFERENCE_ROUTE_ALWAYS),
        ),
    ])
}

fn sanitize_settings_no_proxy(existing: Option<&Value>) -> Vec<String> {
    match existing {
        Some(Value::Array(items)) => {
            proxy::sanitize_no_proxy_entries(items.iter().filter_map(Value::as_str))
        }
        Some(Value::String(raw)) => proxy::sanitize_no_proxy_entries(raw.split([',', ';'])),
        _ => proxy::sanitize_no_proxy_entries(std::iter::empty()),
    }
}

fn no_proxy_json_value(entries: &[String]) -> Value {
    Value::Array(entries.iter().cloned().map(Value::String).collect())
}

/// Whether `settings` hold the exact managed signature for `proxy_url`.
fn matches_managed_proxy(settings: &SettingsMap, proxy_url: &str) -> bool {
    let loopback = loopback_host(proxy_url)
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1"));
    if !loopback {
        return false;
    }
    managed_values(proxy_url)
        .iter()
        .all(|(key, expected)| settings.get(key) == Some(expected))
}

/// Recognizes stale loopback proxy settings left behind before a backup file
/// existed, so re-applying takeover does not record a dead local proxy as the
/// user's original setting.
fn is_stale_takeover_settings(settings: &SettingsMap) -> bool {
    let Some(old_url) = settings.get(PROXY_KEY).and_then(Value::as_str) else {
        return false;
    };
    let loopback = loopback_host(old_url)
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1"));
    if !loopback {
        return false;
    }
    let expected = managed_values(old_url);
    let matches_subset = MANAGED_KEYS.iter().all(|key| {
        settings
            .get(*key)
            .is_none_or(|value| expected.get(*key) == Some(value))
    });
    matches_subset
        && (settings.get(KERBEROS_KEY).and_then(Value::as_str) == Some(old_url)
            || (settings.get(SUPPORT_KEY).and_then(Value::as_str) == Some(PROXY_SUPPORT_ON)
                && settings.get(DISABLE_HTTP2_KEY).and_then(Value::as_bool) == Some(true)))
}

/// The host of a proxy URL such as `http://127.0.0.1:41000`, lowercased.
fn loopback_host(value: &str) -> Option<String> {
    let value = value.trim();
    // Accept a bare `host:port` too; the scheme is irrelevant to the host check.
    let candidate = if value.contains("://") {
        value.to_owned()
    } else {
        format!("http://{value}")
    };
    match url::Url::parse(&candidate).ok()?.host()? {
        url::Host::Domain(domain) => Some(domain.to_ascii_lowercase()),
        url::Host::Ipv4(address) => Some(address.to_string()),
        url::Host::Ipv6(address) => Some(address.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(dir: &tempfile::TempDir) -> SettingsStore {
        SettingsStore::at(dir.path().join("settings.json"))
    }

    fn write_raw(settings: &SettingsStore, text: &str) {
        std::fs::write(&settings.path, text).unwrap();
    }

    #[test]
    fn writes_every_managed_key_sanitizes_no_proxy_and_restores_on_clear() {
        let dir = tempfile::tempdir().unwrap();
        let settings = store(&dir);
        write_raw(
            &settings,
            r#"{ "editor.fontSize": 14, "http.noProxy": "*.corp.internal, *.cursor.sh, *, localhost" }"#,
        );

        let backup = settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();

        assert!(
            settings
                .managed_state(Some("http://127.0.0.1:41000"))
                .unwrap()
                .is_applied()
        );
        let written = settings.read().unwrap();
        assert_eq!(written.get("editor.fontSize"), Some(&Value::from(14)));
        assert_eq!(
            written.get(STARTUP_CONNECT_TRANSPORT_KEY),
            Some(&Value::from(false))
        );
        assert_eq!(
            written.get(REMOTE_INFERENCE_ROUTE_KEY),
            Some(&Value::from(REMOTE_INFERENCE_ROUTE_ALWAYS))
        );
        assert_eq!(
            written.get(NO_PROXY_KEY),
            Some(&serde_json::json!([
                "*.corp.internal",
                "localhost",
                "127.0.0.1",
                "::1"
            ]))
        );
        assert_eq!(
            backup.original,
            Some(Value::from("*.corp.internal, *.cursor.sh, *, localhost"))
        );

        assert!(
            settings
                .clear_proxy_settings("http://127.0.0.1:41000", Some(&backup))
                .unwrap()
        );
        let restored = settings.read().unwrap();
        assert_eq!(restored.get("editor.fontSize"), Some(&Value::from(14)));
        assert_eq!(
            restored.get(NO_PROXY_KEY),
            Some(&Value::from("*.corp.internal, *.cursor.sh, *, localhost"))
        );
        assert!(!restored.contains_key(STARTUP_CONNECT_TRANSPORT_KEY));
        assert!(!restored.contains_key(REMOTE_INFERENCE_ROUTE_KEY));
    }

    #[test]
    fn preserves_jsonc_comments_and_restores_prior_proxy_with_special_chars_across_port_change() {
        let dir = tempfile::tempdir().unwrap();
        let settings = store(&dir);
        let original = r#"{
  // keep this comment
  "editor.fontSize": 14,
  "http.proxy": /* inline */ "http://alice:p@ss@corp.example:8080/p?x=1#frag",
  "http.proxySupport": "fallback",
  "cursor.general.disableHttp2": false,
  "cursor.experimental.startupConnectTransport": true,
  "cursorAgentHost.remoteInferenceRoute": "never",
  "http.noProxy": ["*.corp.internal", "*.cursor.sh"]
}
"#;
        write_raw(&settings, original);

        let backup1 = settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();
        let after_first = fs::read_to_string(&settings.path).unwrap();
        assert!(
            after_first.contains("// keep this comment"),
            "{after_first}"
        );
        assert!(after_first.contains("/* inline */"), "{after_first}");
        assert!(
            settings
                .managed_state(Some("http://127.0.0.1:41000"))
                .unwrap()
                .is_applied()
        );

        // Re-apply on a new port must keep the original pre-takeover values.
        let backup2 = settings
            .write_proxy_settings("http://127.0.0.1:41001")
            .unwrap();
        assert_eq!(backup2.original, backup1.original);
        assert!(
            settings
                .managed_state(Some("http://127.0.0.1:41001"))
                .unwrap()
                .is_applied()
        );

        assert!(
            settings
                .clear_proxy_settings("http://127.0.0.1:41001", Some(&backup2))
                .unwrap()
        );
        let restored_text = fs::read_to_string(&settings.path).unwrap();
        assert!(
            restored_text.contains("// keep this comment"),
            "{restored_text}"
        );
        assert!(restored_text.contains("/* inline */"), "{restored_text}");
        let restored = settings.read().unwrap();
        assert_eq!(
            restored.get(PROXY_KEY),
            Some(&json!("http://alice:p@ss@corp.example:8080/p?x=1#frag"))
        );
        assert_eq!(restored.get(SUPPORT_KEY), Some(&json!("fallback")));
        assert_eq!(restored.get(DISABLE_HTTP2_KEY), Some(&json!(false)));
        assert_eq!(
            restored.get(STARTUP_CONNECT_TRANSPORT_KEY),
            Some(&json!(true))
        );
        assert_eq!(
            restored.get(REMOTE_INFERENCE_ROUTE_KEY),
            Some(&json!("never"))
        );
        assert_eq!(
            restored.get(NO_PROXY_KEY),
            Some(&json!(["*.corp.internal", "*.cursor.sh"]))
        );
        assert!(!restored.contains_key(KERBEROS_KEY));
        assert!(!restored.contains_key(SYSTEM_CERTS_KEY));
        assert!(!settings.backup_path.exists());
    }

    #[test]
    fn clearing_restores_absent_no_proxy_and_preserves_user_edits() {
        let dir = tempfile::tempdir().unwrap();
        let settings = store(&dir);
        let backup = settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();
        assert_eq!(backup.original, None);
        assert_eq!(
            settings.read().unwrap().get(NO_PROXY_KEY),
            Some(&serde_json::json!(["localhost", "127.0.0.1", "::1"]))
        );

        assert!(
            settings
                .clear_proxy_settings("http://127.0.0.1:41000", Some(&backup))
                .unwrap()
        );
        assert!(settings.read().unwrap().is_empty());
        assert!(
            !settings
                .managed_state(Some("http://127.0.0.1:41000"))
                .unwrap()
                .is_applied()
        );

        // User edits `http.noProxy` while takeover is active: disabling must
        // keep their edited exclusions instead of overwriting them.
        let array_backup = {
            write_raw(
                &settings,
                r#"{ "http.noProxy": ["*.corp.local", "api2.cursor.sh"] }"#,
            );
            settings
                .write_proxy_settings("http://127.0.0.1:41000")
                .unwrap()
        };
        let mut edited = settings.read().unwrap();
        edited.insert(
            NO_PROXY_KEY.to_owned(),
            serde_json::json!(["*.corp.local", "my-dev.local", "localhost"]),
        );
        write_raw(&settings, &serde_json::to_string_pretty(&edited).unwrap());

        assert!(
            settings
                .clear_proxy_settings("http://127.0.0.1:41000", Some(&array_backup))
                .unwrap()
        );
        assert_eq!(
            settings.read().unwrap().get(NO_PROXY_KEY),
            Some(&serde_json::json!([
                "*.corp.local",
                "my-dev.local",
                "localhost"
            ]))
        );
    }

    #[test]
    fn stale_cleanup_only_removes_a_loopback_managed_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let settings = store(&dir);

        write_raw(
            &settings,
            r#"{ "http.proxy": "http://127.0.0.1:41000",
                 "http.proxyKerberosServicePrincipal": "http://127.0.0.1:41000",
                 "http.proxySupport": "on",
                 "cursor.general.disableHttp2": true,
                 "http.experimental.systemCertificatesV2": true,
                 "cursor.experimental.startupConnectTransport": false,
                 "cursorAgentHost.remoteInferenceRoute": "always" }"#,
        );
        assert!(
            settings
                .clear_proxy_settings("http://127.0.0.1:41000", None)
                .unwrap()
        );
        assert!(settings.read().unwrap().is_empty());

        write_raw(
            &settings,
            r#"{ "http.proxy": "http://corp-proxy.example:3128", "http.proxySupport": "on",
                 "cursor.general.disableHttp2": true,
                 "http.experimental.systemCertificatesV2": true }"#,
        );
        assert!(
            !settings
                .clear_proxy_settings("http://127.0.0.1:41000", None)
                .unwrap()
        );
        assert_eq!(settings.read().unwrap().len(), 4);

        write_raw(&settings, r#"{ "http.proxy": "http://127.0.0.1:41000" }"#);
        assert!(
            !settings
                .clear_proxy_settings("http://127.0.0.1:41000", None)
                .unwrap()
        );
        settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();
        assert!(
            !settings
                .clear_proxy_settings("http://127.0.0.1:41001", None)
                .unwrap()
        );
        assert!(
            settings
                .managed_state(Some("http://127.0.0.1:41000"))
                .unwrap()
                .is_applied()
        );
    }

    #[test]
    fn active_managed_proxy_url_requires_all_managed_loopback_keys() {
        let dir = tempfile::tempdir().unwrap();
        let settings = store(&dir);

        assert_eq!(settings.active_managed_proxy_url().unwrap(), None);

        write_raw(&settings, r#"{ "http.proxy": "http://127.0.0.1:41000" }"#);
        assert_eq!(settings.active_managed_proxy_url().unwrap(), None);

        write_raw(
            &settings,
            r#"{ "http.proxy": "http://corp-proxy.example:3128",
                 "http.proxyKerberosServicePrincipal": "http://corp-proxy.example:3128",
                 "http.proxySupport": "on",
                 "cursor.general.disableHttp2": true,
                 "http.experimental.systemCertificatesV2": true,
                 "cursor.experimental.startupConnectTransport": false,
                 "cursorAgentHost.remoteInferenceRoute": "always" }"#,
        );
        assert_eq!(settings.active_managed_proxy_url().unwrap(), None);

        settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();
        assert_eq!(
            settings.active_managed_proxy_url().unwrap().as_deref(),
            Some("http://127.0.0.1:41000")
        );
    }

    #[test]
    fn write_proxy_settings_adopts_external_edits_and_deletions_of_managed_keys() {
        let dir = tempfile::tempdir().unwrap();
        let settings = store(&dir);
        write_raw(
            &settings,
            r#"{
  "http.proxy": "http://old-corp.example:8080",
  "http.proxySupport": "fallback",
  "cursor.general.disableHttp2": false
}"#,
        );

        settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();

        // While takeover is active, the user externally edits `http.proxy` to a
        // new corporate proxy and deletes `cursor.general.disableHttp2`, while
        // leaving `http.proxySupport` untouched.
        let mut edited = settings.read().unwrap();
        edited.insert(PROXY_KEY.to_owned(), json!("http://new-corp.example:9090"));
        edited.remove(DISABLE_HTTP2_KEY);
        write_raw(&settings, &serde_json::to_string_pretty(&edited).unwrap());

        // Re-applying takeover on a new port must adopt the user's new baseline
        // instead of clinging to the stale `previous.original` values.
        let backup = settings
            .write_proxy_settings("http://127.0.0.1:41001")
            .unwrap();

        assert!(
            settings
                .clear_proxy_settings("http://127.0.0.1:41001", Some(&backup))
                .unwrap(),
            "clear_proxy_settings must restore managed settings"
        );
        let restored = settings.read().unwrap();
        assert_eq!(
            restored.get(PROXY_KEY),
            Some(&json!("http://new-corp.example:9090")),
            "externally edited http.proxy must be adopted as restore baseline"
        );
        assert!(
            !restored.contains_key(DISABLE_HTTP2_KEY),
            "externally deleted managed key must stay absent after restore"
        );
        assert_eq!(
            restored.get(SUPPORT_KEY),
            Some(&json!("fallback")),
            "unedited managed key must still restore its original pre-takeover value"
        );
    }

    #[test]
    fn clear_proxy_settings_fallback_removes_stale_mismatched_backup() {
        let dir = tempfile::tempdir().unwrap();
        let settings = store(&dir);
        write_raw(&settings, r#"{ "http.proxy": "http://stale-corp:8080" }"#);

        // Creates a backup for port 41000 recording `http://stale-corp:8080`.
        settings
            .write_proxy_settings("http://127.0.0.1:41000")
            .unwrap();
        assert!(
            settings.backup_path.exists(),
            "initial write_proxy_settings must create backup file"
        );

        // Simulate settings.json pointing at port 41001 while the stale backup
        // still references port 41000.
        write_raw(
            &settings,
            &serde_json::to_string_pretty(&managed_values("http://127.0.0.1:41001")).unwrap(),
        );

        assert!(
            settings
                .clear_proxy_settings("http://127.0.0.1:41001", None)
                .unwrap(),
            "fallback path must clear matching managed proxy settings"
        );
        assert!(
            !settings.backup_path.exists(),
            "fallback clear must delete stale mismatched backup file"
        );

        // A future takeover + clear must not resurrect the stale backup's values.
        let next_backup = settings
            .write_proxy_settings("http://127.0.0.1:41002")
            .unwrap();
        assert!(
            settings
                .clear_proxy_settings("http://127.0.0.1:41002", Some(&next_backup))
                .unwrap(),
            "subsequent clear must succeed"
        );
        assert!(
            settings.read().unwrap().is_empty(),
            "stale backup must not poison future restore baseline"
        );
    }
}
