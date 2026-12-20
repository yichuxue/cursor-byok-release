//! Tracks ownership of individual Cursor settings across takeover and shutdown.
mod files;
mod jsonc;

#[cfg(all(target_os = "macos", feature = "editor-test"))]
mod editor;

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::files::{commit, Change};
use crate::{Error, Result};

type Settings = BTreeMap<String, Value>;

fn desktop_values(url: &str) -> Settings {
    Settings::from([
        ("http.proxy".into(), json!(url)),
        ("http.proxyKerberosServicePrincipal".into(), json!(url)),
        ("http.proxySupport".into(), json!("on")),
        ("cursor.general.disableHttp2".into(), json!(true)),
        ("http.experimental.systemCertificatesV2".into(), json!(true)),
        (
            "cursor.experimental.startupConnectTransport".into(),
            json!(false),
        ),
        (
            "cursorAgentHost.remoteInferenceRoute".into(),
            json!("always"),
        ),
    ])
}

fn machine_values(url: &str) -> Settings {
    Settings::from([
        ("http.useLocalProxyConfiguration".into(), json!(false)),
        ("http.proxy".into(), json!(url)),
        ("http.proxySupport".into(), json!("override")),
    ])
}

fn uses_real_home(home: &Path) -> bool {
    dirs::home_dir().as_deref() == Some(home)
}

pub(super) fn cursor_user_root(home: &Path) -> Result<PathBuf> {
    match std::env::consts::OS {
        "macos" => Ok(home.join("Library/Application Support/Cursor")),
        "windows" => {
            let root = if uses_real_home(home) {
                std::env::var_os("APPDATA")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join("AppData/Roaming"))
            } else {
                home.join("AppData/Roaming")
            };
            Ok(root.join("Cursor"))
        }
        "linux" => {
            let root = if uses_real_home(home) {
                std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"))
            } else {
                home.join(".config")
            };
            Ok(root.join("Cursor"))
        }
        platform => Err(Error::Config(format!(
            "Cursor settings are unsupported on {platform}"
        ))),
    }
}

fn desktop_settings_path(home: &Path) -> Result<PathBuf> {
    Ok(cursor_user_root(home)?.join("User/settings.json"))
}

fn cursor_server_present(home: &Path) -> bool {
    home.join(".cursor-server").is_dir()
}

fn machine_settings_path(home: &Path) -> PathBuf {
    home.join(".cursor-server/data/Machine/settings.json")
}

#[derive(Serialize, Deserialize)]
struct Owned {
    path: PathBuf,
    original: Settings,
    written: Settings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_from: Option<Settings>,
}

#[derive(Serialize, Deserialize)]
struct Ownership {
    desktop: Owned,
    machine: Option<Owned>,
}

fn valid_proxy_address(url: &str) -> bool {
    url.strip_prefix("http://")
        .and_then(|address| address.parse::<SocketAddr>().ok())
        .is_some_and(|address| address.ip().is_loopback() && address.port() != 0)
}

fn is_valid_proxy_subset(settings: &Settings, values: fn(&str) -> Settings) -> bool {
    settings
        .get("http.proxy")
        .and_then(Value::as_str)
        .is_some_and(|url| {
            if !valid_proxy_address(url) {
                return false;
            }
            let expected = values(url);
            !settings.is_empty()
                && settings
                    .iter()
                    .all(|(key, value)| expected.get(key) == Some(value))
        })
}

fn is_valid_pending_prior(
    prior: &Settings,
    original: &Settings,
    values: fn(&str) -> Settings,
) -> bool {
    prior
        .get("http.proxy")
        .and_then(Value::as_str)
        .is_some_and(|url| {
            if !valid_proxy_address(url) {
                return false;
            }
            let expected = values(url);
            !prior.is_empty()
                && prior.iter().all(|(key, value)| {
                    expected.get(key) == Some(value) || original.get(key) == Some(value)
                })
        })
}

fn is_stale_takeover_settings(prior: &Settings, values: fn(&str) -> Settings) -> bool {
    let Some(old_url) = prior.get("http.proxy").and_then(Value::as_str) else {
        return false;
    };
    if !is_valid_proxy_subset(prior, values) {
        return false;
    }
    let is_desktop_takeover = prior
        .get("http.proxyKerberosServicePrincipal")
        .and_then(Value::as_str)
        == Some(old_url)
        || (prior.get("http.proxySupport") == Some(&json!("on"))
            && prior.get("cursor.general.disableHttp2") == Some(&json!(true)));
    let is_machine_takeover = prior.get("http.useLocalProxyConfiguration") == Some(&json!(false))
        && prior.get("http.proxySupport") == Some(&json!("override"));
    is_desktop_takeover || is_machine_takeover
}

fn check_saveable_values(values: &Settings) -> Result<()> {
    for (key, value) in values {
        if value.is_object()
            || value.is_array()
            || value
                .as_str()
                .is_some_and(|text| text.contains(['@', '?', '#']))
        {
            return Err(Error::Config(format!(
                "cannot safely save Cursor setting: {key}"
            )));
        }
    }
    Ok(())
}

impl Owned {
    fn validate(
        &self,
        path: &Path,
        values: fn(&str) -> Settings,
        allow_subset: bool,
    ) -> Result<()> {
        let valid_proxy = |settings: &Settings| {
            if allow_subset {
                is_valid_proxy_subset(settings, values)
            } else {
                settings
                    .get("http.proxy")
                    .and_then(Value::as_str)
                    .is_some_and(|url| valid_proxy_address(url) && values(url) == *settings)
            }
        };
        if self.path != path
            || !valid_proxy(&self.written)
            || self.pending_from.as_ref().is_some_and(|prior| {
                prior != &self.original && !is_valid_pending_prior(prior, &self.original, values)
            })
            || self
                .original
                .keys()
                .any(|key| !self.written.contains_key(key))
        {
            return Err(Error::Config(
                "invalid Cursor settings ownership record".into(),
            ));
        }
        Ok(())
    }

    fn matches(&self, expected: Settings) -> Result<bool> {
        let current = jsonc::parse(files::read(&self.path)?.as_deref().unwrap_or_default())?;
        Ok(self.pending_from.is_none()
            && self.written == expected
            && expected
                .iter()
                .all(|(key, value)| current.get(key) == Some(value)))
    }

    fn prepare(
        path: PathBuf,
        previous: Option<Self>,
        written: Settings,
        values: fn(&str) -> Settings,
        changes: &mut Vec<Change>,
    ) -> Result<Self> {
        let mut change = Change::load(path.clone())?;
        let mut current = jsonc::parse(change.text())?;
        let prior: Settings = current
            .iter()
            .filter(|(key, _)| written.contains_key(*key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let original = if let Some(previous) = previous {
            let tracked_prior: Settings = prior
                .iter()
                .filter(|(key, _)| previous.written.contains_key(*key))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            if tracked_prior != previous.written
                && previous.pending_from.as_ref() != Some(&tracked_prior)
            {
                return Err(Error::Config(
                    "Cursor settings changed outside takeover".into(),
                ));
            }
            let added_prior: Settings = prior
                .iter()
                .filter(|(key, _)| !previous.written.contains_key(*key))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            check_saveable_values(&added_prior)?;
            let mut original = previous.original;
            original.extend(added_prior);
            original
        } else if is_stale_takeover_settings(&prior, values) {
            tracing::info!(
                path = %path.display(),
                "detected pre-receipt Cursor BYOK proxy settings; omitting stale loopback values from restore baseline"
            );
            Settings::new()
        } else {
            check_saveable_values(&prior)?;
            prior.clone()
        };
        current.extend(written.clone());
        change.after = Some(jsonc::patch(change.text(), &current, &written)?);
        changes.push(change);
        Ok(Self {
            path,
            original,
            pending_from: (prior != written).then_some(prior),
            written,
        })
    }

    fn restore(self) -> Result<Change> {
        let mut change = Change::load(self.path)?;
        let mut current = jsonc::parse(change.text())?;
        for (key, written) in &self.written {
            let prior = self
                .pending_from
                .as_ref()
                .and_then(|values| values.get(key));
            let value = current.get(key);
            if value != Some(written) && (value.is_none() || value != prior) {
                tracing::warn!(key, "preserved externally modified Cursor setting");
                continue;
            }
            if let Some(value) = self.original.get(key) {
                current.insert(key.clone(), value.clone());
            } else {
                current.remove(key);
            }
        }
        if change.before.is_some() {
            change.after = Some(jsonc::patch(change.text(), &current, &self.written)?);
        }
        Ok(change)
    }
}

pub(super) struct ProxySettings {
    home: Option<PathBuf>,
    receipt: PathBuf,
}

impl ProxySettings {
    pub(super) fn new(directory: &Path) -> Self {
        Self {
            #[cfg(not(test))]
            home: dirs::home_dir(),
            #[cfg(test)]
            home: None,
            receipt: directory.join("cursor-settings-owner.json"),
        }
    }

    #[cfg(feature = "editor-test")]
    fn for_home(directory: &Path, home: &Path) -> Self {
        Self {
            home: Some(home.to_owned()),
            receipt: directory.join("cursor-settings-owner.json"),
        }
    }

    fn home(&self) -> Result<&Path> {
        self.home
            .as_deref()
            .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))
    }

    fn ownership(&self, change: &Change, allow_subset: bool) -> Result<Option<Ownership>> {
        let Some(text) = &change.before else {
            return Ok(None);
        };
        let owned: Ownership = serde_json::from_str(text)
            .map_err(|_| Error::Config("invalid Cursor settings ownership record".into()))?;
        let home = self.home()?;
        owned
            .desktop
            .validate(&desktop_settings_path(home)?, desktop_values, allow_subset)?;
        if let Some(machine) = &owned.machine {
            machine.validate(&machine_settings_path(home), machine_values, allow_subset)?;
        }
        Ok(Some(owned))
    }

    pub(super) fn matches(&self, url: &str) -> Result<bool> {
        let Some(owned) = self.ownership(&Change::load(self.receipt.clone())?, true)? else {
            return Ok(false);
        };
        if !owned.desktop.matches(desktop_values(url))? {
            return Ok(false);
        }
        match owned.machine {
            Some(machine) => machine.matches(machine_values(url)),
            None => Ok(!cursor_server_present(self.home()?)),
        }
    }

    pub(super) fn apply(&self, url: &str) -> Result<()> {
        commit(self.plan_apply(url)?)
    }

    fn plan_apply(&self, url: &str) -> Result<Vec<Change>> {
        if !valid_proxy_address(url) {
            return Err(Error::Config(
                "Cursor proxy must be a nonzero HTTP loopback address".into(),
            ));
        }
        let home = self.home()?;
        let mut receipt = Change::load(self.receipt.clone())?;
        let (desktop, machine) = match self.ownership(&receipt, true)? {
            Some(previous) => (Some(previous.desktop), previous.machine),
            None => (None, None),
        };
        let mut changes = Vec::new();
        let desktop = Owned::prepare(
            desktop_settings_path(home)?,
            desktop,
            desktop_values(url),
            desktop_values,
            &mut changes,
        )?;
        let machine = if cursor_server_present(home) || machine.is_some() {
            Some(Owned::prepare(
                machine_settings_path(home),
                machine,
                machine_values(url),
                machine_values,
                &mut changes,
            )?)
        } else {
            None
        };
        let mut ownership = Ownership { desktop, machine };
        receipt.after = Some(serde_json::to_string(&ownership)?);
        ownership.desktop.pending_from = None;
        if let Some(machine) = &mut ownership.machine {
            machine.pending_from = None;
        }
        let committed = serde_json::to_string(&ownership)?;
        if receipt.after.as_ref() != Some(&committed) {
            changes.push(receipt.followed_by(committed));
        }
        changes.insert(0, receipt);
        Ok(changes)
    }

    pub(super) fn clear(&self) -> Result<()> {
        let receipt = Change::load(self.receipt.clone())?;
        let Some(owned) = self.ownership(&receipt, true)? else {
            return Ok(());
        };
        let mut changes = vec![owned.desktop.restore()?];
        if let Some(machine) = owned.machine {
            changes.push(machine.restore()?);
        }
        changes.push(receipt);
        commit(changes)
    }
}

#[cfg(feature = "editor-test")]
pub struct IsolatedEditorProfile {
    root: tempfile::TempDir,
    user_data_dir: PathBuf,
    settings: ProxySettings,
}

#[cfg(feature = "editor-test")]
impl IsolatedEditorProfile {
    pub fn new() -> Result<Self> {
        let mut directory = tempfile::Builder::new();
        directory.prefix("cursor-byok-editor-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            directory.permissions(std::fs::Permissions::from_mode(0o700));
        }
        #[cfg(target_os = "macos")]
        let root = directory.tempdir_in("/private/tmp");
        #[cfg(not(target_os = "macos"))]
        let root = directory.tempdir();
        let root = root.map_err(Error::from)?;
        let user_data_dir = cursor_user_root(root.path())?;
        let settings_path = user_data_dir.join("User/settings.json");
        if let Some(parent) = settings_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let baseline = json!({
            "http.proxy": "",
            "http.noProxy": ["localhost", "127.0.0.1"],
            "telemetry.telemetryLevel": "off",
            "update.mode": "none",
            "extensions.autoUpdate": false,
            "workbench.startupEditor": "none"
        });
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        use std::io::Write;
        options
            .open(&settings_path)?
            .write_all(&serde_json::to_vec_pretty(&baseline)?)?;
        Ok(Self {
            settings: ProxySettings::for_home(root.path(), root.path()),
            root,
            user_data_dir,
        })
    }

    pub fn home(&self) -> &Path {
        self.root.path()
    }

    pub fn user_data_dir(&self) -> &Path {
        &self.user_data_dir
    }

    fn ensure_inactive(&self) -> Result<()> {
        match self.home().join(".editor-active").symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
            Ok(_) => Err(Error::Config("isolated Cursor exit unconfirmed".into())),
        }
    }

    pub fn apply(&self, proxy: SocketAddr) -> Result<()> {
        self.ensure_inactive()?;
        if !proxy.ip().is_loopback() || proxy.port() == 0 {
            return Err(Error::Config(
                "isolated editor proxy must be a nonzero loopback address".into(),
            ));
        }
        self.settings.apply(&format!("http://{proxy}"))
    }

    pub fn restore(&self) -> Result<()> {
        self.ensure_inactive()?;
        self.settings.clear()
    }
}

#[cfg(feature = "editor-test")]
impl Drop for IsolatedEditorProfile {
    fn drop(&mut self) {
        if self.restore().is_err() {
            self.root.disable_cleanup(true);
            eprintln!(
                "Isolated Cursor profile retained at {}",
                self.home().display()
            );
        }
    }
}

#[cfg(all(test, feature = "editor-test"))]
mod isolated_profile_tests {
    use super::*;

    fn baseline(profile: &IsolatedEditorProfile) -> Settings {
        let desktop = desktop_settings_path(profile.home()).unwrap();
        jsonc::parse(&std::fs::read_to_string(desktop).unwrap()).unwrap()
    }

    #[test]
    fn isolated_profile_only_changes_and_restores_its_owned_settings() {
        let profile = IsolatedEditorProfile::new().unwrap();
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(profile.home().starts_with("/private/tmp"));
            let permissions = profile.home().metadata().unwrap().permissions();
            assert_eq!(permissions.mode() & 0o777, 0o700);
        }
        #[cfg(not(target_os = "macos"))]
        assert!(profile.home().starts_with(std::env::temp_dir()));
        assert!(profile.user_data_dir().starts_with(profile.home()));
        let original = baseline(&profile);
        assert_eq!(original["http.proxy"], "");
        assert_eq!(original["http.noProxy"], json!(["localhost", "127.0.0.1"]));

        let address = "127.0.0.1:49152".parse().unwrap();
        profile.apply(address).unwrap();
        let managed = baseline(&profile);
        assert_eq!(managed["http.proxy"], "http://127.0.0.1:49152");
        assert_eq!(managed["http.noProxy"], original["http.noProxy"]);
        assert_eq!(managed["telemetry.telemetryLevel"], "off");
        assert_eq!(managed["update.mode"], "none");

        profile.restore().unwrap();
        assert_eq!(baseline(&profile), original);
        assert!(!profile.settings.receipt.exists());
    }

    #[test]
    fn isolated_profile_blocks_changes_while_editor_exit_is_unconfirmed() {
        let profile = IsolatedEditorProfile::new().unwrap();
        profile.apply("127.0.0.1:49152".parse().unwrap()).unwrap();
        let managed = baseline(&profile);
        let active = profile.home().join(".editor-active");
        std::fs::write(&active, "").unwrap();
        assert!(profile.restore().is_err());
        assert!(profile.apply("127.0.0.1:49153".parse().unwrap()).is_err());
        assert_eq!(baseline(&profile), managed);
        assert!(profile.settings.receipt.exists());
        std::fs::remove_file(active).unwrap();
        profile.restore().unwrap();
        assert!(!profile.settings.receipt.exists());
    }

    #[test]
    fn isolated_profile_keeps_proxy_and_receipt_on_unconfirmed_exit() {
        let profile = IsolatedEditorProfile::new().unwrap();
        profile.apply("127.0.0.1:49152".parse().unwrap()).unwrap();
        let root = profile.home().to_owned();
        let settings = desktop_settings_path(&root).unwrap();
        let receipt = profile.settings.receipt.clone();
        let managed = std::fs::read(&settings).unwrap();
        std::fs::write(root.join(".editor-active"), "").unwrap();
        drop(profile);
        assert!(receipt.is_file());
        assert_eq!(std::fs::read(settings).unwrap(), managed);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn isolated_profile_preserves_external_edits_and_rejects_remote_proxy_addresses() {
        let profile = IsolatedEditorProfile::new().unwrap();
        let desktop = desktop_settings_path(profile.home()).unwrap();
        let original = baseline(&profile);
        let remote = "192.0.2.1:49152".parse().unwrap();
        assert!(profile.apply(remote).is_err());
        assert_eq!(baseline(&profile), original);

        profile.apply("127.0.0.1:49152".parse().unwrap()).unwrap();
        let mut modified = baseline(&profile);
        modified.insert("http.proxy".into(), json!(""));
        modified.insert("http.noProxy".into(), json!(["localhost"]));
        std::fs::write(&desktop, serde_json::to_vec_pretty(&modified).unwrap()).unwrap();
        profile.restore().unwrap();
        let restored = baseline(&profile);
        assert_eq!(restored["http.proxy"], "");
        assert_eq!(restored["http.noProxy"], json!(["localhost"]));
        assert!(!profile.settings.receipt.exists());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const PROXY: &str = "http://127.0.0.1:62354";

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    use std::sync::Mutex;

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn settings(home: &Path) -> ProxySettings {
        ProxySettings {
            home: Some(home.to_owned()),
            ..ProxySettings::new(home)
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> Settings {
        jsonc::parse(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn preserves_jsonc_and_first_original_across_restart_and_port_change() {
        let root = tempfile::tempdir().unwrap();
        let desktop = desktop_settings_path(root.path()).unwrap();
        let original = r#"{
  // untouched
  "editor": {"rules": ["}, //", {"http.proxy": "unmanaged"}]},
  "http.noProxy": ["localhost", /* preserve */ "example.com"],
  "http.proxy": /* before */ "http://corp:8080",
  "cursor.general.disableHttp2": false,
  "http.proxySupport": null,
}"#;
        write(&desktop, original);
        let manager = settings(root.path());
        manager.apply(PROXY).unwrap();
        let applied = read(&desktop);
        assert_eq!(applied["http.noProxy"], json!(["localhost", "example.com"]));
        assert_eq!(
            applied["cursor.experimental.startupConnectTransport"],
            false
        );
        assert_eq!(applied["cursorAgentHost.remoteInferenceRoute"], "always");
        assert_eq!(applied["http.proxy"], PROXY);
        let receipt = fs::read_to_string(&manager.receipt).unwrap();
        assert!(!receipt.contains("unmanaged"));
        assert!(!receipt.contains("http.noProxy"));
        let new_url = "http://127.0.0.1:5123";
        settings(root.path()).apply(new_url).unwrap();
        assert!(manager.matches(new_url).unwrap());
        manager.clear().unwrap();
        manager.clear().unwrap();
        assert_eq!(fs::read_to_string(&desktop).unwrap(), original);
        assert!(!manager.receipt.exists());
    }

    #[test]
    fn interrupted_port_change_restores_both_generations_without_reverting_user_edits() {
        for completed in [1, 2] {
            let root = tempfile::tempdir().unwrap();
            let desktop = desktop_settings_path(root.path()).unwrap();
            let machine = machine_settings_path(root.path());
            let original = r#"{"http.proxy":"http://corp:8080","http.noProxy":["localhost"]}"#;
            write(&desktop, original);
            write(&machine, original);
            let manager = settings(root.path());
            manager.apply(PROXY).unwrap();
            let next = "http://127.0.0.1:5123";
            let mut pending = manager.plan_apply(next).unwrap();
            pending.truncate(completed);
            commit(pending).unwrap();

            let text = fs::read_to_string(&machine).unwrap();
            let edited = text
                .replace("localhost", "new.bypass.invalid")
                .replace("override", "off");
            write(&machine, &edited);
            let restarted = settings(root.path());
            let receipt = fs::read(&restarted.receipt).unwrap();
            assert!(!restarted.matches(next).unwrap());
            assert!(restarted.apply(next).is_err());
            assert_eq!(fs::read(&restarted.receipt).unwrap(), receipt);
            assert_eq!(fs::read_to_string(&machine).unwrap(), edited);
            restarted.clear().unwrap();
            assert_eq!(fs::read_to_string(&desktop).unwrap(), original);
            let restored = read(&machine);
            assert_eq!(restored["http.proxy"], "http://corp:8080");
            assert_eq!(restored["http.noProxy"], json!(["new.bypass.invalid"]));
            assert_eq!(restored["http.proxySupport"], "off");
            assert!(!restored.contains_key("http.useLocalProxyConfiguration"));
            assert!(!restarted.receipt.exists());
        }
    }

    #[test]
    fn interrupted_apply_resumes_without_claiming_an_old_port_after_commit() {
        for initial in [true, false] {
            for completed in [1, 2, 3] {
                let root = tempfile::tempdir().unwrap();
                let desktop = desktop_settings_path(root.path()).unwrap();
                let machine = machine_settings_path(root.path());
                let original = r#"{"http.proxy":"http://corp:8080","http.noProxy":["localhost"]}"#;
                write(&desktop, original);
                write(&machine, original);
                let manager = settings(root.path());
                if !initial {
                    manager.apply(PROXY).unwrap();
                }
                let next = "http://127.0.0.1:5123";
                let mut pending = manager.plan_apply(next).unwrap();
                pending.truncate(completed);
                commit(pending).unwrap();

                let restarted = settings(root.path());
                assert!(!restarted.matches(next).unwrap());
                restarted.apply(next).unwrap();
                assert!(restarted.matches(next).unwrap());
                let text = fs::read_to_string(&machine).unwrap();
                write(&machine, &text.replace(next, PROXY));
                restarted.clear().unwrap();
                assert_eq!(fs::read_to_string(&desktop).unwrap(), original);
                assert_eq!(read(&machine)["http.proxy"], PROXY);
                assert_eq!(read(&machine)["http.noProxy"], json!(["localhost"]));
                assert!(!restarted.receipt.exists());
            }
        }
    }

    #[test]
    fn invalid_proxy_addresses_cannot_overwrite_a_recoverable_receipt() {
        let root = tempfile::tempdir().unwrap();
        let desktop = desktop_settings_path(root.path()).unwrap();
        let original = r#"{"http.proxy":"http://corp:8080","http.noProxy":["localhost"]}"#;
        write(&desktop, original);
        let manager = settings(root.path());
        manager.apply(PROXY).unwrap();
        let managed = fs::read(&desktop).unwrap();
        let receipt = fs::read(&manager.receipt).unwrap();
        for url in [
            "http://192.0.2.1:49152",
            "http://127.0.0.1:0",
            "https://127.0.0.1:49152",
            "http://127.0.0.1:49152?path=1",
        ] {
            assert!(manager.apply(url).is_err());
            assert_eq!(fs::read(&desktop).unwrap(), managed);
            assert_eq!(fs::read(&manager.receipt).unwrap(), receipt);
        }
        manager.clear().unwrap();
        assert_eq!(fs::read_to_string(&desktop).unwrap(), original);
    }

    #[test]
    fn never_clears_unowned_loopback_settings_or_uses_a_broken_receipt() {
        let root = tempfile::tempdir().unwrap();
        let manager = settings(root.path());
        let desktop = desktop_settings_path(root.path()).unwrap();
        let original = serde_json::to_string(&desktop_values(PROXY)).unwrap();
        write(&desktop, &original);
        manager.clear().unwrap();
        assert!(!manager.matches(PROXY).unwrap());
        write(&manager.receipt, "{}");
        assert!(manager.clear().is_err());
        assert!(manager.apply(PROXY).is_err());
        assert_eq!(fs::read_to_string(&desktop).unwrap(), original);
    }

    #[test]
    fn malformed_machine_file_prevents_any_change() {
        let root = tempfile::tempdir().unwrap();
        let manager = settings(root.path());
        write(&machine_settings_path(root.path()), "{invalid");
        assert!(manager.apply(PROXY).is_err());
        assert!(!manager.receipt.exists());
        assert!(!desktop_settings_path(root.path()).unwrap().exists());
    }

    #[tokio::test]
    async fn status_reports_drift_without_reapplying_or_restoring() {
        use crate::local_app::{CursorHarness, IntegrationState, Store};
        use std::sync::Arc;

        let root = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", root.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        store.set_cursor_takeover_enabled(true).await.unwrap();
        let mut harness = CursorHarness::in_directory(store, root.path());
        Arc::get_mut(&mut harness.inner).unwrap().settings = settings(root.path());
        harness.inner.settings.apply(PROXY).unwrap();
        *harness.inner.active_proxy.write() = Some((PROXY.into(), 62354));
        let desktop = desktop_settings_path(root.path()).unwrap();
        let modified = r#"{"http.proxy":"http://custom"}"#;
        write(&desktop, modified);
        let status = harness.status().await.unwrap();
        assert!(matches!(status.integration, IntegrationState::Degraded));
        assert!(!status.settings_applied);
        assert!(!status.restoring);
        assert_eq!(fs::read_to_string(&desktop).unwrap(), modified);
    }

    #[test]
    fn refuses_ambiguous_keys_or_proxy_credentials_before_recording() {
        let root = tempfile::tempdir().unwrap();
        let desktop = desktop_settings_path(root.path()).unwrap();
        let manager = settings(root.path());
        for original in [
            r#"{"http.proxy":"one", "http.proxy":"two"}"#,
            r#"{"http.proxy":"http://example@example.invalid"}"#,
        ] {
            write(&desktop, original);
            assert!(manager.apply(PROXY).is_err());
            assert!(!manager.receipt.exists());
            assert_eq!(fs::read_to_string(&desktop).unwrap(), original);
        }
    }

    #[test]
    fn without_cursor_server_does_not_create_it() {
        let home = tempfile::tempdir().unwrap();
        settings(home.path()).apply(PROXY).unwrap();
        assert!(!home.path().join(".cursor-server").exists());
        assert!(desktop_settings_path(home.path()).unwrap().is_file());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn custom_home_stays_under_home_when_xdg_config_home_set() {
        let _guard = ENV_LOCK.lock().unwrap();
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("XDG_CONFIG_HOME");
        // SAFETY: ENV_LOCK serializes mutation of process environment variables.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", outside.path()) };

        settings(home.path()).apply(PROXY).unwrap();

        let desktop = desktop_settings_path(home.path()).unwrap();
        assert!(desktop.starts_with(home.path()));
        assert!(desktop.is_file());
        assert!(!outside.path().join("Cursor").exists());

        match previous {
            Some(value) => unsafe { std::env::set_var("XDG_CONFIG_HOME", value) },
            None => unsafe { std::env::remove_var("XDG_CONFIG_HOME") },
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn custom_home_stays_under_home_when_appdata_set() {
        let _guard = ENV_LOCK.lock().unwrap();
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("APPDATA");
        // SAFETY: ENV_LOCK serializes mutation of process environment variables.
        unsafe { std::env::set_var("APPDATA", outside.path()) };

        settings(home.path()).apply(PROXY).unwrap();

        let desktop = desktop_settings_path(home.path()).unwrap();
        assert!(desktop.starts_with(home.path()));
        assert!(desktop.is_file());
        assert!(!outside.path().join("Cursor").exists());

        match previous {
            Some(value) => unsafe { std::env::set_var("APPDATA", value) },
            None => unsafe { std::env::remove_var("APPDATA") },
        }
    }

    #[test]
    fn with_cursor_server_writes_machine_settings() {
        let home = tempfile::tempdir().unwrap();
        let machine_dir = home.path().join(".cursor-server/data/Machine");
        fs::create_dir_all(&machine_dir).unwrap();
        let machine_path = machine_dir.join("settings.json");
        fs::write(
            &machine_path,
            r#"{
  // keep me
  "editor.fontSize": 14,
  "http.noProxy": ["localhost"]
}"#,
        )
        .unwrap();

        let manager = settings(home.path());
        manager.apply(PROXY).unwrap();
        let machine = read(&machine_path);
        assert_eq!(machine.get("editor.fontSize"), Some(&json!(14)));
        assert_eq!(machine["http.noProxy"], json!(["localhost"]));
        assert_eq!(machine["http.useLocalProxyConfiguration"], false);
        assert_eq!(machine["http.proxy"], PROXY);
        assert_eq!(machine["http.proxySupport"], "override");
        manager.clear().unwrap();
        assert!(fs::read_to_string(&machine_path)
            .unwrap()
            .contains("// keep me"));
    }

    #[test]
    fn settings_match_requires_machine_settings_when_cursor_server_exists() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join(".cursor-server")).unwrap();
        let manager = settings(home.path());
        manager.apply(PROXY).unwrap();
        assert!(manager.matches(PROXY).unwrap());

        let machine_path = machine_settings_path(home.path());
        fs::remove_file(&machine_path).unwrap();
        assert!(!manager.matches(PROXY).unwrap());
        assert!(manager.apply(PROXY).is_err());
        manager.clear().unwrap();
        assert!(!machine_path.exists());
    }

    #[test]
    fn user_edits_and_deletions_win_over_restore_on_both_targets() {
        let home = tempfile::tempdir().unwrap();
        let machine_dir = home.path().join(".cursor-server/data/Machine");
        fs::create_dir_all(&machine_dir).unwrap();
        let machine_path = machine_dir.join("settings.json");
        fs::write(
            &machine_path,
            r#"{"editor.fontSize": 16, "http.proxy": "http://127.0.0.1:18789"}"#,
        )
        .unwrap();
        let manager = settings(home.path());
        let desktop = desktop_settings_path(home.path()).unwrap();
        write(
            &desktop,
            r#"{"http.proxy":"old", "http.proxySupport":"off"}"#,
        );
        manager.apply(PROXY).unwrap();
        let mut edited = read(&desktop);
        edited.insert("http.proxy".into(), json!("custom"));
        edited.remove("http.proxySupport");
        let text = serde_json::to_string(&edited).unwrap();
        write(&desktop, &text);
        let mut machine = read(&machine_path);
        machine.insert("http.proxySupport".into(), json!("off"));
        write(&machine_path, &serde_json::to_string(&machine).unwrap());
        assert!(!manager.matches(PROXY).unwrap());
        assert!(manager.apply(PROXY).is_err());
        assert_eq!(fs::read_to_string(&desktop).unwrap(), text);
        manager.clear().unwrap();
        assert_eq!(
            read(&desktop),
            Settings::from([("http.proxy".into(), json!("custom"))])
        );
        let restored = read(&machine_path);
        assert_eq!(restored["editor.fontSize"], 16);
        assert_eq!(restored["http.proxy"], "http://127.0.0.1:18789");
        assert_eq!(restored["http.proxySupport"], "off");
        assert!(!restored.contains_key("http.useLocalProxyConfiguration"));
    }

    #[test]
    fn restores_historical_receipt_key_subsets_and_ignores_pre_receipt_loopback_proxy() {
        let root = tempfile::tempdir().unwrap();
        let desktop = desktop_settings_path(root.path()).unwrap();
        let manager = settings(root.path());

        // 1. Historical receipt with only a subset of today's managed keys must clear cleanly.
        let legacy_written = Settings::from([
            ("http.proxy".into(), json!(PROXY)),
            ("http.proxySupport".into(), json!("on")),
            ("cursor.general.disableHttp2".into(), json!(true)),
        ]);
        let legacy_receipt = Ownership {
            desktop: Owned {
                path: desktop.clone(),
                original: Settings::from([("http.proxy".into(), json!("http://corp:8080"))]),
                written: legacy_written.clone(),
                pending_from: None,
            },
            machine: None,
        };
        let mut on_disk = legacy_written;
        on_disk.insert("editor.fontSize".into(), json!(15));
        write(&desktop, &serde_json::to_string(&on_disk).unwrap());
        write(
            &manager.receipt,
            &serde_json::to_string(&legacy_receipt).unwrap(),
        );
        assert!(!manager.matches(PROXY).unwrap());
        manager.clear().unwrap();
        let restored = read(&desktop);
        assert_eq!(restored["http.proxy"], "http://corp:8080");
        assert_eq!(restored["editor.fontSize"], 15);
        assert!(!restored.contains_key("http.proxySupport"));
        assert!(!restored.contains_key("cursor.general.disableHttp2"));
        assert!(!manager.receipt.exists());

        // 2. Pre-receipt upgrade with stale Cursor BYOK loopback settings must not restore dead loopback proxy.
        let stale = json!({
            "editor.fontSize": 15,
            "http.proxy": "http://127.0.0.1:54321",
            "http.proxyKerberosServicePrincipal": "http://127.0.0.1:54321",
            "http.proxySupport": "on",
            "cursor.general.disableHttp2": true
        });
        write(&desktop, &serde_json::to_string(&stale).unwrap());
        manager.apply(PROXY).unwrap();
        assert!(manager.matches(PROXY).unwrap());
        manager.clear().unwrap();
        let cleared = read(&desktop);
        assert_eq!(cleared["editor.fontSize"], 15);
        assert!(!cleared.contains_key("http.proxy"));
        assert!(!cleared.contains_key("http.proxyKerberosServicePrincipal"));
        assert!(!cleared.contains_key("http.proxySupport"));
        assert!(!cleared.contains_key("cursor.general.disableHttp2"));
        assert!(!cleared.contains_key("cursorAgentHost.remoteInferenceRoute"));
    }

    #[test]
    fn upgrades_legacy_receipt_and_restores_existing_remote_inference_route() {
        let root = tempfile::tempdir().unwrap();
        let desktop = desktop_settings_path(root.path()).unwrap();
        let manager = settings(root.path());

        let legacy_written = Settings::from([
            ("http.proxy".into(), json!(PROXY)),
            ("http.proxyKerberosServicePrincipal".into(), json!(PROXY)),
            ("http.proxySupport".into(), json!("on")),
            ("cursor.general.disableHttp2".into(), json!(true)),
            ("http.experimental.systemCertificatesV2".into(), json!(true)),
            (
                "cursor.experimental.startupConnectTransport".into(),
                json!(false),
            ),
        ]);
        let legacy_receipt = Ownership {
            desktop: Owned {
                path: desktop.clone(),
                original: Settings::new(),
                written: legacy_written.clone(),
                pending_from: None,
            },
            machine: None,
        };
        let mut on_disk = legacy_written;
        on_disk.insert(
            "cursorAgentHost.remoteInferenceRoute".into(),
            json!("never"),
        );
        write(&desktop, &serde_json::to_string(&on_disk).unwrap());
        write(
            &manager.receipt,
            &serde_json::to_string(&legacy_receipt).unwrap(),
        );

        assert!(!manager.matches(PROXY).unwrap());
        manager.apply(PROXY).unwrap();
        assert!(manager.matches(PROXY).unwrap());
        assert_eq!(
            read(&desktop)["cursorAgentHost.remoteInferenceRoute"],
            "always"
        );

        manager.clear().unwrap();
        let restored = read(&desktop);
        assert_eq!(restored["cursorAgentHost.remoteInferenceRoute"], "never");
        assert!(!restored.contains_key("http.proxy"));
        assert!(!manager.receipt.exists());
    }

    #[test]
    fn interrupted_legacy_receipt_upgrade_recovers_on_apply_and_clear() {
        let legacy_written = Settings::from([
            ("http.proxy".into(), json!(PROXY)),
            ("http.proxyKerberosServicePrincipal".into(), json!(PROXY)),
            ("http.proxySupport".into(), json!("on")),
            ("cursor.general.disableHttp2".into(), json!(true)),
            ("http.experimental.systemCertificatesV2".into(), json!(true)),
            (
                "cursor.experimental.startupConnectTransport".into(),
                json!(false),
            ),
        ]);

        for completed in [1, 2] {
            for resume_with_apply in [true, false] {
                let root = tempfile::tempdir().unwrap();
                let desktop = desktop_settings_path(root.path()).unwrap();
                let manager = settings(root.path());
                let legacy_receipt = Ownership {
                    desktop: Owned {
                        path: desktop.clone(),
                        original: Settings::new(),
                        written: legacy_written.clone(),
                        pending_from: None,
                    },
                    machine: None,
                };
                let mut on_disk = legacy_written.clone();
                on_disk.insert(
                    "cursorAgentHost.remoteInferenceRoute".into(),
                    json!("never"),
                );
                write(&desktop, &serde_json::to_string(&on_disk).unwrap());
                write(
                    &manager.receipt,
                    &serde_json::to_string(&legacy_receipt).unwrap(),
                );

                let mut pending = manager.plan_apply(PROXY).unwrap();
                pending.truncate(completed);
                commit(pending).unwrap();

                let restarted = settings(root.path());
                assert!(!restarted.matches(PROXY).unwrap());
                if resume_with_apply {
                    restarted.apply(PROXY).unwrap();
                    assert!(restarted.matches(PROXY).unwrap());
                    assert_eq!(
                        read(&desktop)["cursorAgentHost.remoteInferenceRoute"],
                        "always"
                    );
                }

                restarted.clear().unwrap();
                let restored = read(&desktop);
                assert_eq!(restored["cursorAgentHost.remoteInferenceRoute"], "never");
                assert!(!restored.contains_key("http.proxy"));
                assert!(!restarted.receipt.exists());
            }
        }
    }
}
