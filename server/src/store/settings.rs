//! Persists application settings.
use serde::{Deserialize, Deserializer, Serialize};
use sqlx::SqliteConnection;
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, Result};

use super::{credentials::CredentialStore, models::MODEL_CATALOG, now_ms, Store};

#[cfg(test)]
mod credentials;

const PORT_SETTINGS_KEY: &str = "network_ports";
const PROXY_SETTINGS_KEY: &str = "outbound_proxy";
const TAB_SETTINGS_KEY: &str = "cursor_tab";
const DESKTOP_SETTINGS_KEY: &str = "desktop_lifecycle";
const COMMIT_SETTINGS_KEY: &str = "commit_settings";
const CURSOR_TAKEOVER_ENABLED_KEY: &str = "cursor_takeover_enabled";
const PRICING_SETTINGS_KEY: &str = "token_pricing";
const EXTERNAL_API_SETTINGS_KEY: &str = "external_api";
const DEFAULT_CONTEXT_WINDOW_KEY: &str = "default_context_window";
pub(crate) const DEFAULT_MODEL_ID_KEY: &str = "default_model";

pub(crate) const DEFAULT_CONTEXT_WINDOW: &str = "200k";
pub(crate) const DEFAULT_CONTEXT_PRESETS: [(&str, &str); 5] = [
    ("200k", "200K"),
    ("356k", "356K"),
    ("500k", "500K"),
    ("800k", "800K"),
    ("1m", "1M"),
];

fn is_default_context_preset(value: &str) -> bool {
    DEFAULT_CONTEXT_PRESETS
        .iter()
        .any(|(preset, _)| *preset == value)
}

/// Embedded default system prompts for commit message generation.
pub const DEFAULT_COMMIT_PROMPT_ZH_CN: &str = include_str!("../../prompt/cursor/commit/zh-CN.md");
pub const DEFAULT_COMMIT_PROMPT_EN_US: &str = include_str!("../../prompt/cursor/commit/en-US.md");
pub const DEFAULT_COMMIT_DIFF_LIMIT: usize = 40_000;

pub const PUBLIC_TAB_SERVICE_URL: &str = "https://tab.leokun.cn";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct PortSettings {
    pub proxy_port: u16,
    pub service_port: u16,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ExternalApiSettings {
    pub enabled: bool,
    #[serde(default)]
    pub port: u16,
    pub api_key: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ExternalApiView {
    pub enabled: bool,
    #[serde(default)]
    pub port: u16,
    pub has_api_key: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct StoredExternalApi {
    enabled: bool,
    #[serde(default)]
    port: u16,
    credential_ref: String,
}

impl StoredExternalApi {
    async fn view_on(&self, connection: &mut SqliteConnection) -> Result<ExternalApiView> {
        Ok(ExternalApiView {
            enabled: self.enabled,
            port: self.port,
            has_api_key: CredentialStore::exists_on(connection, &self.credential_ref).await?,
        })
    }
}

pub(crate) fn validate_external_api_port(port: u16) -> Result<()> {
    if port == 0 || port >= 1024 {
        Ok(())
    } else {
        Err(Error::Config("invalid external settings".into()))
    }
}

pub(crate) fn validate_external_api_key(api_key: &str) -> Result<()> {
    if (32..=128).contains(&api_key.len())
        && api_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        Ok(())
    } else {
        Err(Error::Config("invalid external settings".into()))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct TokenPricingSettings {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub cache_read_per_million: f64,
    pub cache_write_per_million: f64,
}

impl Default for TokenPricingSettings {
    fn default() -> Self {
        Self {
            input_per_million: 5.0,
            output_per_million: 25.0,
            cache_read_per_million: 0.5,
            cache_write_per_million: 6.25,
        }
    }
}

impl TokenPricingSettings {
    pub fn valid(&self) -> bool {
        [
            self.input_per_million,
            self.output_per_million,
            self.cache_read_per_million,
            self.cache_write_per_million,
        ]
        .into_iter()
        .all(|rate| rate.is_finite() && rate >= 0.0 && (rate * i64::MAX as f64 * 4.0).is_finite())
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    Default,
    Custom,
}

impl ProxyMode {
    pub fn is_custom(self) -> bool {
        self == Self::Custom
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TabMode {
    Public,
    #[default]
    Direct,
    Custom,
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct TabSettings {
    pub mode: TabMode,
    pub address: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct DesktopSettings {
    #[serde(default)]
    pub silent_start: bool,
    #[serde(default = "default_true")]
    pub show_dock_icon: bool,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            silent_start: false,
            show_dock_icon: true,
        }
    }
}

fn default_true() -> bool {
    true
}

impl TabSettings {
    pub fn service_url(&self) -> Option<&str> {
        match self.mode {
            TabMode::Public => Some(PUBLIC_TAB_SERVICE_URL),
            TabMode::Direct => None,
            TabMode::Custom => Some(&self.address),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum CommitPromptLocale {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl CommitPromptLocale {
    pub fn from_interface_language(value: &str) -> Self {
        if value.eq_ignore_ascii_case("zh-CN") {
            Self::ZhCn
        } else {
            Self::EnUs
        }
    }

    pub fn default_prompt(self) -> &'static str {
        match self {
            Self::ZhCn => DEFAULT_COMMIT_PROMPT_ZH_CN.trim(),
            Self::EnUs => DEFAULT_COMMIT_PROMPT_EN_US.trim(),
        }
    }
}

impl<'de> Deserialize<'de> for CommitPromptLocale {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_interface_language(&value))
    }
}

/// User preferences for Git commit message generation.
///
/// Empty `model_id` means 直连: forward the original Cursor RPC unchanged.
/// A non-empty value is the stable identifier of a configured model, and the
/// request is generated locally through that model.
#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct CommitSettings {
    pub model_id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub prompt_locale: CommitPromptLocale,
    #[serde(default = "default_commit_diff_limit")]
    pub diff_limit: usize,
}

fn default_commit_diff_limit() -> usize {
    DEFAULT_COMMIT_DIFF_LIMIT
}

impl Default for CommitSettings {
    fn default() -> Self {
        Self {
            model_id: String::new(),
            prompt: String::new(),
            prompt_locale: CommitPromptLocale::default(),
            diff_limit: DEFAULT_COMMIT_DIFF_LIMIT,
        }
    }
}

impl CommitSettings {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(1_000..=DEFAULT_COMMIT_DIFF_LIMIT).contains(&self.diff_limit) {
            return Err(crate::Error::Config(
                "commit diff limit must be between 1000 and 40000 characters".into(),
            ));
        }
        if self.prompt.len() > 64 * 1024 {
            return Err(crate::Error::Config(
                "commit prompt must not exceed 64 KiB".into(),
            ));
        }
        if !self.model_id.is_empty() && self.model_id.trim().is_empty() {
            return Err(crate::Error::Config(
                "commit model ID must not contain only whitespace".into(),
            ));
        }
        Ok(())
    }

    pub fn is_direct(&self) -> bool {
        self.model_id.is_empty()
    }

    pub fn effective_prompt(&self) -> &str {
        let trimmed = self.prompt.trim();
        if trimmed.is_empty() {
            self.prompt_locale.default_prompt()
        } else {
            trimmed
        }
    }
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ProxySettingsInput {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub password: Option<String>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub has_password: bool,
}

#[derive(Clone, Default)]
pub(crate) struct ProxySettingsSecret {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub password: String,
}

#[derive(Default, Deserialize, Serialize)]
struct StoredProxy {
    mode: ProxyMode,
    address: String,
    auth_enabled: bool,
    username: String,
    credential_ref: String,
}

impl StoredProxy {
    async fn view_on(self, connection: &mut SqliteConnection) -> Result<ProxySettings> {
        let has_password = CredentialStore::exists_on(connection, &self.credential_ref).await?;
        Ok(ProxySettings {
            mode: self.mode,
            address: self.address,
            auth_enabled: self.auth_enabled,
            username: self.username,
            has_password,
        })
    }
}

macro_rules! debug_settings {
    ($settings:ident, $($field:ident),+) => {
        impl std::fmt::Debug for $settings {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.debug_struct(stringify!($settings))
                    $(.field(stringify!($field), &self.$field))+
                    .finish_non_exhaustive()
            }
        }
    };
}

debug_settings!(ExternalApiSettings, enabled, port);
debug_settings!(TabSettings, mode);
debug_settings!(CommitSettings, prompt_locale, diff_limit);
debug_settings!(ProxySettingsInput, mode, auth_enabled);
debug_settings!(ProxySettings, mode, auth_enabled, has_password);
debug_settings!(ProxySettingsSecret, mode, auth_enabled);

pub(super) fn validate_proxy_address(mode: ProxyMode, address: &str) -> Result<()> {
    if !mode.is_custom() && address.is_empty() {
        return Ok(());
    }
    let invalid = || Error::Config("invalid proxy address".into());
    let parsed = url::Url::parse(address).map_err(|_| invalid())?;
    if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
        return Err(Error::Config(
            "proxy address must use http, https, socks5, or socks5h".into(),
        ));
    }
    if address.contains('@')
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return Err(Error::Config(
            "provide only the proxy scheme, host and port; enter credentials separately".into(),
        ));
    }
    reqwest::Proxy::all(address).map_err(|_| invalid())?;
    Ok(())
}

pub(super) fn validate_migrated_setting(name: &str, value: &str) -> Result<()> {
    match name {
        EXTERNAL_API_SETTINGS_KEY => {
            let settings: StoredExternalApi =
                serde_json::from_str(value).map_err(|_| Error::CredentialsUnavailable)?;
            if settings.enabled && settings.credential_ref.is_empty() {
                return Err(Error::CredentialsUnavailable);
            }
        }
        PROXY_SETTINGS_KEY => {
            read_proxy_settings(value)?;
        }
        _ => return Err(Error::CredentialsUnavailable),
    }
    Ok(())
}

fn read_proxy_settings(value: &str) -> Result<StoredProxy> {
    if !value.trim_start().starts_with('{') {
        return Err(Error::CredentialsUnavailable);
    }
    let settings = match serde_json::from_str::<StoredProxy>(value) {
        Ok(settings) => settings,
        Err(_) => {
            let row: serde_json::Value =
                serde_json::from_str(value).map_err(|_| Error::CredentialsUnavailable)?;
            if row["mode"]
                .as_str()
                .is_some_and(|mode| !matches!(mode, "default" | "custom"))
                && row["auth_enabled"].as_bool() == Some(false)
                && row["address"]
                    .as_str()
                    .is_some_and(|address| !address.contains('@'))
                && ["credential_ref", "password"]
                    .iter()
                    .all(|key| row.get(*key).is_none_or(|value| value == ""))
            {
                tracing::warn!("ignoring unknown outbound proxy mode without credentials");
                return Ok(StoredProxy::default());
            }
            return Err(Error::CredentialsUnavailable);
        }
    };
    validate_proxy_address(settings.mode, &settings.address)?;
    if !settings.auth_enabled && !settings.credential_ref.is_empty() {
        return Err(Error::CredentialsUnavailable);
    }
    Ok(settings)
}

impl Store {
    async fn setting_json(&self, key: &str) -> Result<Option<String>> {
        let mut connection = self.pool.acquire().await?;
        Self::setting_json_on(&mut connection, key).await
    }

    async fn setting_json_on(
        connection: &mut SqliteConnection,
        key: &str,
    ) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT value_json FROM service_settings WHERE setting_key = ?")
                .bind(key)
                .fetch_optional(connection)
                .await?,
        )
    }

    async fn stored_credential_ref_on(
        connection: &mut SqliteConnection,
        key: &str,
    ) -> Result<String> {
        let Some(raw) = Self::setting_json_on(connection, key).await? else {
            return Ok(String::new());
        };
        Ok(serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|value| value.get("credential_ref")?.as_str().map(str::to_owned))
            .unwrap_or_default())
    }

    /// Returns the persisted global default context window preset (`200k`..`1m`).
    pub async fn default_context_window(&self) -> Result<String> {
        let Some(raw) = self.setting_json(DEFAULT_CONTEXT_WINDOW_KEY).await? else {
            return Ok(DEFAULT_CONTEXT_WINDOW.to_owned());
        };
        match serde_json::from_str::<String>(&raw) {
            Ok(value) => {
                let normalized = value.trim().to_ascii_lowercase();
                if is_default_context_preset(&normalized) {
                    Ok(normalized)
                } else {
                    tracing::warn!(
                        setting = DEFAULT_CONTEXT_WINDOW_KEY,
                        value = %value,
                        fallback = DEFAULT_CONTEXT_WINDOW,
                        "ignoring invalid default context window preset"
                    );
                    Ok(DEFAULT_CONTEXT_WINDOW.to_owned())
                }
            }
            Err(error) => {
                tracing::warn!(
                    setting = DEFAULT_CONTEXT_WINDOW_KEY,
                    %error,
                    fallback = DEFAULT_CONTEXT_WINDOW,
                    "ignoring malformed default context window setting"
                );
                Ok(DEFAULT_CONTEXT_WINDOW.to_owned())
            }
        }
    }

    pub async fn set_default_context_window(&self, preset: &str) -> Result<String> {
        let normalized = preset.trim().to_ascii_lowercase();
        if !is_default_context_preset(&normalized) {
            return Err(Error::Config(
                "invalid default context window preset".into(),
            ));
        }
        let value_json = serde_json::to_string(&normalized)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
             VALUES (?, ?, ?)
             ON CONFLICT(setting_key) DO UPDATE SET
             value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(DEFAULT_CONTEXT_WINDOW_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(normalized)
    }

    /// Returns the explicitly persisted default model ID, if any.
    pub async fn default_model_id(&self) -> Result<Option<String>> {
        self.setting_json(DEFAULT_MODEL_ID_KEY)
            .await?
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or(Ok(None))
    }

    pub async fn set_default_model_id(&self, model_id: Option<&str>) -> Result<()> {
        let model_id = model_id.map(str::trim);
        if model_id == Some("") {
            return Err(crate::Error::Config("missing default model ID".into()));
        }
        self.write_model_setting(
            DEFAULT_MODEL_ID_KEY,
            serde_json::to_string(&model_id)?,
            model_id,
            "model is not configured",
        )
        .await
    }

    async fn write_model_setting(
        &self,
        key: &str,
        value_json: String,
        model_id: Option<&str>,
        unavailable: &'static str,
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        let saved = sqlx::query(&format!(
            "{MODEL_CATALOG}
             INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
             SELECT ?1, ?2, ?3 WHERE ?4 IS NULL OR EXISTS (
                 SELECT 1 FROM catalog WHERE model_hash = ?4 AND selected = 1
             )
             ON CONFLICT(setting_key) DO UPDATE SET
             value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms"
        ))
        .bind(key)
        .bind(value_json)
        .bind(now_ms())
        .bind(model_id)
        .execute(&self.pool)
        .await?;
        if saved.rows_affected() != 1 {
            return Err(crate::Error::Config(unavailable.into()));
        }
        Ok(())
    }

    async fn stored_external_api(&self) -> Result<StoredExternalApi> {
        let mut connection = self.pool.acquire().await?;
        Self::stored_external_api_on(&mut connection).await
    }

    async fn stored_external_api_on(
        connection: &mut SqliteConnection,
    ) -> Result<StoredExternalApi> {
        let Some(value) = Self::setting_json_on(connection, EXTERNAL_API_SETTINGS_KEY).await?
        else {
            return Ok(StoredExternalApi::default());
        };
        if !value.trim_start().starts_with('{') {
            return Err(Error::CredentialsUnavailable);
        }
        let stored: StoredExternalApi =
            serde_json::from_str(&value).map_err(|_| Error::CredentialsUnavailable)?;
        validate_external_api_port(stored.port)?;
        Ok(stored)
    }

    pub async fn external_api_view(&self) -> Result<ExternalApiView> {
        let mut connection = self.pool.acquire().await?;
        let stored = Self::stored_external_api_on(&mut connection).await?;
        stored.view_on(&mut connection).await
    }

    pub(crate) async fn stored_external_api_config(
        &self,
    ) -> Result<(ExternalApiView, Option<String>)> {
        let mut connection = self.pool.acquire().await?;
        let stored = Self::stored_external_api_on(&mut connection).await?;
        let view = stored.view_on(&mut connection).await?;
        let key = if stored.credential_ref.is_empty() {
            None
        } else {
            let mut secret = self
                .credentials
                .read_on(&mut connection, &stored.credential_ref)
                .await?;
            Some(std::mem::take(&mut *secret))
        };
        Ok((view, key))
    }

    pub async fn set_external_api_enabled(&self, enabled: bool) -> Result<ExternalApiView> {
        let verified = if enabled {
            let settings = self.stored_external_api().await?;
            if settings.credential_ref.is_empty() {
                return Err(Error::Config(
                    "external API key is required when enabled".into(),
                ));
            }
            let existing = self.credentials.read(&settings.credential_ref).await?;
            validate_external_api_key(&existing)?;
            Some(settings.credential_ref)
        } else {
            None
        };
        let _write = self.writes.lock().await;
        let mut connection = self.pool.acquire().await?;
        let mut settings = Self::stored_external_api_on(&mut connection).await?;
        if verified.is_some_and(|reference| reference != settings.credential_ref) {
            return Err(Error::Config(
                "external API credential changed; confirm the current selection again".into(),
            ));
        }
        if settings.enabled != enabled {
            let saved = sqlx::query(
                "UPDATE service_settings SET value_json = json_set(value_json, '$.enabled', json(?)),
                    updated_at_ms = ? WHERE setting_key = ?",
            )
            .bind(if enabled { "true" } else { "false" })
            .bind(now_ms())
            .bind(EXTERNAL_API_SETTINGS_KEY)
            .execute(&mut *connection)
            .await?;
            if saved.rows_affected() != 1 {
                return Err(Error::Store("external API switch was not saved".into()));
            }
            settings.enabled = enabled;
        }
        settings.view_on(&mut connection).await
    }

    pub(crate) async fn active_external_api_key(&self) -> Result<Option<String>> {
        let settings = self.stored_external_api().await?;
        if !settings.enabled {
            return Ok(None);
        }
        if settings.credential_ref.is_empty() {
            return Err(Error::CredentialsUnavailable);
        }
        self.credentials
            .read(&settings.credential_ref)
            .await
            .map(|mut secret| Some(std::mem::take(&mut *secret)))
    }

    #[cfg(test)]
    pub(super) async fn external_api_settings(&self) -> Result<ExternalApiSettings> {
        let settings = self.stored_external_api().await?;
        let key = if settings.enabled {
            if settings.credential_ref.is_empty() {
                return Err(Error::CredentialsUnavailable);
            }
            let mut secret = self.credentials.read(&settings.credential_ref).await?;
            Some(std::mem::take(&mut *secret))
        } else {
            None
        };
        Ok(ExternalApiSettings {
            enabled: key.is_some(),
            port: settings.port,
            api_key: key.unwrap_or_default(),
        })
    }

    pub async fn set_external_api_settings(
        &self,
        mut settings: ExternalApiSettings,
    ) -> Result<ExternalApiView> {
        let mut raw_key = Zeroizing::new(std::mem::take(&mut settings.api_key));
        validate_external_api_port(settings.port)?;
        let mut api_key = Zeroizing::new(raw_key.trim().to_owned());
        raw_key.zeroize();
        if !api_key.is_empty() {
            validate_external_api_key(&api_key)?;
        }
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let previous_ref =
            Self::stored_credential_ref_on(&mut transaction, EXTERNAL_API_SETTINGS_KEY).await?;
        let credential_ref = if !api_key.is_empty() {
            let reference = self
                .credentials
                .save_on(&mut transaction, api_key.as_str())
                .await;
            api_key.zeroize();
            reference?
        } else {
            let existing = Self::stored_external_api_on(&mut transaction).await?;
            if settings.enabled {
                if existing.credential_ref.is_empty() {
                    return Err(Error::Config("invalid external settings".into()));
                }
                let secret = self
                    .credentials
                    .read_on(&mut transaction, &existing.credential_ref)
                    .await?;
                validate_external_api_key(&secret)?;
            }
            existing.credential_ref
        };
        if settings.enabled && credential_ref.is_empty() {
            return Err(Error::Config("invalid external settings".into()));
        }
        let saved = StoredExternalApi {
            enabled: settings.enabled,
            port: settings.port,
            credential_ref,
        };
        let value_json = serde_json::to_string(&saved)?;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(EXTERNAL_API_SETTINGS_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&mut *transaction)
            .await?;
        if !previous_ref.is_empty() && previous_ref != saved.credential_ref {
            self.credentials
                .delete_if_unreferenced_on(&mut transaction, &previous_ref)
                .await?;
        }
        let view = saved.view_on(&mut transaction).await?;
        transaction.commit().await?;
        Ok(view)
    }

    pub(crate) async fn cursor_takeover_enabled(&self) -> Result<bool> {
        self.read_switch(CURSOR_TAKEOVER_ENABLED_KEY, false).await
    }

    pub(crate) async fn set_cursor_takeover_enabled(&self, enabled: bool) -> Result<()> {
        self.save_switch(CURSOR_TAKEOVER_ENABLED_KEY, enabled).await
    }

    async fn read_switch(&self, key: &str, initial: bool) -> Result<bool> {
        self.setting_json(key)
            .await?
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or(Ok(initial))
    }

    async fn save_switch(&self, key: &str, enabled: bool) -> Result<()> {
        let value_json = serde_json::to_string(&enabled)?;
        let _write = self.writes.lock().await;
        let saved = sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(key)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        if saved.rows_affected() != 1 {
            return Err(crate::Error::Store("switch setting was not saved".into()));
        }
        Ok(())
    }

    async fn stored_proxy_settings(&self) -> Result<StoredProxy> {
        let mut connection = self.pool.acquire().await?;
        Self::stored_proxy_settings_on(&mut connection).await
    }

    async fn stored_proxy_settings_on(connection: &mut SqliteConnection) -> Result<StoredProxy> {
        Self::setting_json_on(connection, PROXY_SETTINGS_KEY)
            .await?
            .as_deref()
            .map_or_else(|| Ok(StoredProxy::default()), read_proxy_settings)
    }

    pub(crate) async fn proxy_settings_secret(&self) -> Result<ProxySettingsSecret> {
        let settings = self.stored_proxy_settings().await?;
        let password = if settings.mode.is_custom()
            && settings.auth_enabled
            && !settings.credential_ref.is_empty()
        {
            let mut secret = self.credentials.read(&settings.credential_ref).await?;
            std::mem::take(&mut *secret)
        } else {
            String::new()
        };
        Ok(ProxySettingsSecret {
            mode: settings.mode,
            address: settings.address,
            auth_enabled: settings.auth_enabled,
            username: settings.username,
            password,
        })
    }

    pub async fn proxy_settings(&self) -> Result<ProxySettings> {
        let mut connection = self.pool.acquire().await?;
        let stored = Self::stored_proxy_settings_on(&mut connection).await?;
        stored.view_on(&mut connection).await
    }

    pub async fn set_proxy_settings(&self, mut input: ProxySettingsInput) -> Result<ProxySettings> {
        let mut password = Zeroizing::new(input.password.take().unwrap_or_default());
        let address = input.address.trim().to_owned();
        let username = input.username.trim().to_owned();
        validate_proxy_address(input.mode, &address)?;
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let previous_ref =
            Self::stored_credential_ref_on(&mut transaction, PROXY_SETTINGS_KEY).await?;
        let credential_ref = if !input.auth_enabled {
            password.zeroize();
            String::new()
        } else if !password.is_empty() {
            let reference = self
                .credentials
                .save_on(&mut transaction, password.as_str())
                .await;
            password.zeroize();
            reference?
        } else {
            let existing = Self::stored_proxy_settings_on(&mut transaction).await?;
            if !existing.credential_ref.is_empty()
                && (existing.address != address || existing.username != username)
            {
                return Err(Error::Config(
                    "re-enter the proxy password after changing the address or username".into(),
                ));
            }
            if input.mode.is_custom() && !existing.credential_ref.is_empty() {
                let _ = self
                    .credentials
                    .read_on(&mut transaction, &existing.credential_ref)
                    .await?;
            }
            existing.credential_ref
        };
        let settings = StoredProxy {
            mode: input.mode,
            address,
            auth_enabled: input.auth_enabled,
            username,
            credential_ref,
        };
        let value_json = serde_json::to_string(&settings)?;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(PROXY_SETTINGS_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&mut *transaction)
            .await?;
        if !previous_ref.is_empty() && previous_ref != settings.credential_ref {
            self.credentials
                .delete_if_unreferenced_on(&mut transaction, &previous_ref)
                .await?;
        }
        let view = settings.view_on(&mut transaction).await?;
        transaction.commit().await?;
        Ok(view)
    }

    pub async fn tab_settings(&self) -> Result<TabSettings> {
        self.setting_json(TAB_SETTINGS_KEY)
            .await?
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(TabSettings::default()))
    }

    pub async fn set_tab_settings(&self, mut settings: TabSettings) -> Result<TabSettings> {
        settings.address = settings.address.trim().trim_end_matches('/').to_owned();
        if settings.mode == TabMode::Custom {
            let parsed = url::Url::parse(&settings.address).map_err(|error| {
                crate::Error::Config(format!("invalid TAB service address: {error}"))
            })?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(crate::Error::Config(
                    "TAB service address must use http or https".into(),
                ));
            }
            if parsed.host_str().is_none()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err(crate::Error::Config(
                    "TAB service address must be a base URL without a query or fragment".into(),
                ));
            }
        }
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(TAB_SETTINGS_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(settings)
    }

    pub async fn port_settings(&self) -> Result<PortSettings> {
        self.setting_json(PORT_SETTINGS_KEY)
            .await?
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(PortSettings::default()))
    }

    pub async fn set_port_settings(&self, settings: PortSettings) -> Result<()> {
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(PORT_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_service_port(&self, port: u16) -> Result<()> {
        let mut settings = self.port_settings().await?;
        settings.service_port = port;
        self.set_port_settings(settings).await
    }

    pub async fn set_proxy_port(&self, port: u16) -> Result<()> {
        let mut settings = self.port_settings().await?;
        settings.proxy_port = port;
        self.set_port_settings(settings).await
    }

    pub async fn desktop_settings(&self) -> Result<DesktopSettings> {
        self.setting_json(DESKTOP_SETTINGS_KEY)
            .await?
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(DesktopSettings::default()))
    }

    pub async fn set_desktop_settings(&self, settings: DesktopSettings) -> Result<()> {
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(DESKTOP_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn commit_settings(&self) -> Result<CommitSettings> {
        let settings = self
            .setting_json(COMMIT_SETTINGS_KEY)
            .await?
            .as_deref()
            .map(serde_json::from_str::<CommitSettings>)
            .transpose()?
            .unwrap_or_default();
        settings.validate()?;
        Ok(settings)
    }

    pub async fn set_commit_settings(&self, settings: CommitSettings) -> Result<CommitSettings> {
        settings.validate()?;
        let settings = CommitSettings {
            model_id: settings.model_id.trim().to_owned(),
            prompt: settings.prompt.trim().to_owned(),
            ..settings
        };
        self.write_model_setting(
            COMMIT_SETTINGS_KEY,
            serde_json::to_string(&settings)?,
            (!settings.is_direct()).then_some(settings.model_id.as_str()),
            "commit model is unavailable",
        )
        .await?;
        Ok(settings)
    }

    pub async fn pricing_settings(&self) -> Result<TokenPricingSettings> {
        self.setting_json(PRICING_SETTINGS_KEY)
            .await?
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(TokenPricingSettings::default()))
    }

    pub async fn set_pricing_settings(
        &self,
        settings: TokenPricingSettings,
    ) -> Result<TokenPricingSettings> {
        if !settings.valid() {
            return Err(crate::Error::Config("invalid token price".into()));
        }
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(PRICING_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        read_proxy_settings, CommitPromptLocale, CommitSettings, ExternalApiSettings, ProxyMode,
        ProxySettingsInput, Store, StoredProxy, TokenPricingSettings, DEFAULT_COMMIT_PROMPT_EN_US,
        DEFAULT_COMMIT_PROMPT_ZH_CN, PROXY_SETTINGS_KEY,
    };
    use crate::model::{ChannelInput, ProviderType};

    /// The `outbound_proxy` row exactly as builds before the `system` -> `default`
    /// rename wrote it.
    const LEGACY_PROXY_ROW: &str =
        r#"{"mode":"system","address":"","auth_enabled":false,"username":"","password":""}"#;

    #[tokio::test]
    async fn debug_omits_private_settings_without_changing_saved_values() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        let input = ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: "https://private.invalid".into(),
            auth_enabled: true,
            username: "private-user".into(),
            password: Some("private-password".into()),
        };
        let saved = store.set_proxy_settings(input.clone()).await.unwrap();
        let secret = store.proxy_settings_secret().await.unwrap();
        assert!(Some(&secret.password) == input.password.as_ref());
        let external = ExternalApiSettings {
            enabled: true,
            port: 8123,
            api_key: "private-key-000000000000000000000".into(),
        };
        let tab = super::TabSettings {
            mode: super::TabMode::Custom,
            address: "https://private.invalid".into(),
        };
        let commit = CommitSettings {
            prompt: "private instructions".into(),
            ..Default::default()
        };
        for value in [
            &input as &dyn std::fmt::Debug,
            &saved,
            &secret,
            &external,
            &tab,
            &commit,
        ] {
            assert!(!format!("{value:?}").contains("private"));
            assert!(!format!("{value:#?}").contains("private"));
        }
        store.close().await;
    }

    #[test]
    fn commit_prompt_locale_maps_unknown_interface_languages_to_english() {
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""zh-CN""#).unwrap(),
            CommitPromptLocale::ZhCn
        );
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""en-US""#).unwrap(),
            CommitPromptLocale::EnUs
        );
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""fr-FR""#).unwrap(),
            CommitPromptLocale::EnUs
        );
        assert_eq!(
            serde_json::to_string(&CommitPromptLocale::EnUs).unwrap(),
            r#""en-US""#
        );
    }

    #[test]
    fn default_commit_prompt_follows_its_saved_locale() {
        for (prompt_locale, expected) in [
            (CommitPromptLocale::ZhCn, DEFAULT_COMMIT_PROMPT_ZH_CN),
            (CommitPromptLocale::EnUs, DEFAULT_COMMIT_PROMPT_EN_US),
        ] {
            let settings = CommitSettings {
                prompt_locale,
                ..CommitSettings::default()
            };
            assert_eq!(settings.effective_prompt(), expected.trim());
        }
    }

    #[test]
    fn custom_commit_prompt_does_not_change_with_locale() {
        for prompt_locale in [CommitPromptLocale::ZhCn, CommitPromptLocale::EnUs] {
            let settings = CommitSettings {
                prompt: "custom prompt".into(),
                prompt_locale,
                ..CommitSettings::default()
            };
            assert_eq!(settings.effective_prompt(), "custom prompt");
        }
    }

    #[tokio::test]
    async fn commit_selection_queued_behind_revocation_cannot_overwrite_saved_settings() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        let (mut channel, model_id) = commit_channel(&store).await;
        channel.api_key.clear();
        let original = CommitSettings {
            model_id,
            prompt: "original".into(),
            ..Default::default()
        };
        store.set_commit_settings(original.clone()).await.unwrap();
        let revision = store.channel_catalog().await.unwrap().0[0].revision.clone();
        let write = store.writes.lock().await;
        let empty = std::collections::BTreeMap::new();
        let disable = store.save_channel_draft(channel, &[], &revision, &empty);
        tokio::pin!(disable);
        assert!(futures_util::poll!(&mut disable).is_pending());
        let save = store.set_commit_settings(CommitSettings {
            prompt: "replacement".into(),
            ..original.clone()
        });
        tokio::pin!(save);
        assert!(futures_util::poll!(&mut save).is_pending());
        drop(write);
        let (disabled, saved) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(disable, save)
        })
        .await
        .unwrap();
        disabled.unwrap();
        assert!(matches!(saved, Err(crate::Error::Config(_))));
        assert_eq!(store.commit_settings().await.unwrap(), original);
        store.set_commit_settings(Default::default()).await.unwrap();
        assert!(store.commit_settings().await.unwrap().is_direct());
        store.close().await;
    }

    async fn commit_channel(store: &Store) -> (ChannelInput, String) {
        let channel = |id| ChannelInput {
            id,
            name: "Commit".into(),
            protocol: ProviderType::OpenAiChat,
            base_url: "https://fixture.invalid/v1".into(),
            use_full_url: false,
            api_key: "fixture".into(),
        };
        store
            .save_channel(channel(None), &["model".into()])
            .await
            .unwrap();
        let (channels, models) = store.channel_catalog().await.unwrap();
        (
            channel(Some(channels[0].id.clone())),
            models[0].model_hash.clone(),
        )
    }

    #[tokio::test]
    async fn commit_settings_default_missing_budgets_and_round_trip_limits() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        let initial = store.commit_settings().await.unwrap();
        assert!(initial.is_direct());
        assert_eq!(initial.diff_limit, 40_000);
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, 1)",
        )
        .bind(super::COMMIT_SETTINGS_KEY)
        .bind(r#"{"model_id":"saved","prompt":"custom","prompt_locale":"en-US"}"#)
        .execute(store.pool())
        .await
        .unwrap();
        let saved = store.commit_settings().await.unwrap();
        assert_eq!(saved.model_id, "saved");
        assert_eq!(saved.prompt, "custom");
        assert_eq!(saved.prompt_locale, CommitPromptLocale::EnUs);
        assert_eq!(saved.diff_limit, 40_000);
        assert!(store.set_commit_settings(saved.clone()).await.is_err());
        assert_eq!(store.commit_settings().await.unwrap(), saved);

        let (_, model_id) = commit_channel(&store).await;
        for diff_limit in [1_000, 40_000] {
            let settings = CommitSettings {
                model_id: format!("  {model_id}  "),
                prompt: "🙂".repeat(16 * 1024),
                diff_limit,
                ..Default::default()
            };
            let saved = store.set_commit_settings(settings).await.unwrap();
            assert_eq!(saved.model_id, model_id);
            assert_eq!(saved.prompt.len(), 64 * 1024);
            assert_eq!(saved.diff_limit, diff_limit);
            assert_eq!(store.commit_settings().await.unwrap(), saved);
        }
        store.close().await;
    }

    #[tokio::test]
    async fn invalid_commit_settings_cannot_overwrite_a_valid_row_or_fall_back_to_direct() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        let (_, model_id) = commit_channel(&store).await;
        let settings = CommitSettings {
            model_id,
            diff_limit: 2_000,
            ..Default::default()
        };
        for invalid in [
            CommitSettings {
                diff_limit: 999,
                ..Default::default()
            },
            CommitSettings {
                diff_limit: 40_001,
                ..Default::default()
            },
            CommitSettings {
                prompt: "🙂".repeat(16 * 1024) + " ",
                ..Default::default()
            },
            CommitSettings {
                model_id: " \t\u{3000}".into(),
                ..Default::default()
            },
        ] {
            store.set_commit_settings(settings.clone()).await.unwrap();
            let json = serde_json::to_string(&invalid).unwrap();
            assert!(store.set_commit_settings(invalid).await.is_err());
            assert_eq!(store.commit_settings().await.unwrap(), settings);
            sqlx::query("UPDATE service_settings SET value_json = ? WHERE setting_key = ?")
                .bind(json)
                .bind(super::COMMIT_SETTINGS_KEY)
                .execute(store.pool())
                .await
                .unwrap();
            assert!(store.commit_settings().await.is_err());
        }
        store.close().await;
    }

    #[test]
    fn commit_settings_require_an_explicit_recipient_even_when_the_prompt_changes() {
        assert!(serde_json::from_str::<CommitSettings>(r#"{"prompt":"test"}"#).is_err());
        assert!(serde_json::from_str::<CommitSettings>(r#"{"model_id":null}"#).is_err());
        let direct = serde_json::from_str::<CommitSettings>(r#"{"model_id":""}"#).unwrap();
        assert!(direct.is_direct());
    }

    #[test]
    fn default_proxy_mode_uses_the_default_wire_value() {
        assert_eq!(ProxyMode::default(), ProxyMode::Default);
        assert_eq!(
            serde_json::to_string(&ProxyMode::default()).unwrap(),
            "\"default\""
        );
        assert_eq!(
            serde_json::from_str::<ProxyMode>("\"default\"").unwrap(),
            ProxyMode::Default
        );
        assert!(serde_json::from_str::<ProxyMode>("\"system\"").is_err());
    }

    #[test]
    fn an_unreadable_proxy_row_reads_as_no_proxy() {
        assert!(serde_json::from_str::<StoredProxy>(LEGACY_PROXY_ROW).is_err());

        let settings = read_proxy_settings(LEGACY_PROXY_ROW).unwrap();
        assert_eq!(settings.mode, ProxyMode::Default);
        assert!(settings.address.is_empty());
        assert!(!settings.auth_enabled);
    }

    #[tokio::test]
    async fn a_proxy_row_from_an_older_build_stays_replaceable() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, 0)",
        )
        .bind(PROXY_SETTINGS_KEY)
        .bind(LEGACY_PROXY_ROW)
        .execute(store.pool())
        .await
        .unwrap();

        // Reading must not fail: every outbound client is built from this value.
        assert_eq!(
            store.proxy_settings().await.unwrap().mode,
            ProxyMode::Default
        );

        // And the settings page must be able to overwrite the row that broke it.
        let saved = store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7890".into(),
                auth_enabled: false,
                username: String::new(),
                password: None,
            })
            .await
            .unwrap();
        assert_eq!(saved.mode, ProxyMode::Custom);
        assert_eq!(saved.address, "http://127.0.0.1:7890");
    }

    #[tokio::test]
    async fn token_pricing_settings_persists_and_reads_back() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.pricing_settings().await.unwrap(),
            TokenPricingSettings::default()
        );

        let custom = TokenPricingSettings {
            input_per_million: 3.0,
            output_per_million: 15.0,
            cache_read_per_million: 0.3,
            cache_write_per_million: 3.75,
        };
        let saved = store.set_pricing_settings(custom).await.unwrap();
        assert_eq!(saved, custom);

        assert_eq!(store.pricing_settings().await.unwrap(), custom);
        for invalid in [-0.1, f64::NAN, f64::INFINITY, f64::MAX] {
            assert!(store
                .set_pricing_settings(TokenPricingSettings {
                    input_per_million: invalid,
                    ..custom
                })
                .await
                .is_err());
            assert_eq!(store.pricing_settings().await.unwrap(), custom);
        }
        let free = TokenPricingSettings {
            input_per_million: 0.0,
            ..custom
        };
        assert_eq!(store.set_pricing_settings(free).await.unwrap(), free);
    }

    #[tokio::test]
    async fn default_model_id_persists_and_can_be_cleared() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(store.default_model_id().await.unwrap(), None);
        store
            .save_channel(
                crate::model::ChannelInput {
                    id: None,
                    name: "Test".into(),
                    protocol: crate::model::ProviderType::OpenAiChat,
                    base_url: "https://test.invalid".into(),
                    use_full_url: false,
                    api_key: "unused".into(),
                },
                &["model-id".into()],
            )
            .await
            .unwrap();
        let model_id = store.model_summaries().await.unwrap().remove(0).model_hash;
        store.set_default_model_id(Some(&model_id)).await.unwrap();
        assert!(store.set_default_model_id(Some("   ")).await.is_err());
        assert!(store.set_default_model_id(Some("model-id")).await.is_err());
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some(model_id.as_str())
        );
        store.set_default_model_id(None).await.unwrap();
        store.close().await;
        assert_eq!(
            Store::connect(&url)
                .await
                .unwrap()
                .default_model_id()
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn safe_defaults_keep_tab_direct_and_cursor_takeover_disabled() {
        assert_eq!(super::TabMode::default(), super::TabMode::Direct);
        assert_eq!(super::TabSettings::default().service_url(), None);

        let directory = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}",
            directory.path().join("defaults.db").display()
        );
        let store = Store::connect(&url).await.unwrap();
        assert_eq!(
            store.tab_settings().await.unwrap().mode,
            super::TabMode::Direct
        );
        assert!(!store.cursor_takeover_enabled().await.unwrap());
        store.close().await;
    }

    #[tokio::test]
    async fn external_api_requires_a_key_validates_port_and_preserves_reference_when_omitted() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.external_api_settings().await.unwrap(),
            ExternalApiSettings::default()
        );
        for invalid in [
            ExternalApiSettings {
                enabled: true,
                port: 0,
                api_key: String::new(),
            },
            ExternalApiSettings {
                enabled: false,
                port: 1023,
                api_key: String::new(),
            },
            ExternalApiSettings {
                enabled: true,
                port: 8080,
                api_key: "too-short".into(),
            },
            ExternalApiSettings {
                enabled: true,
                port: 8080,
                api_key: "x".repeat(129),
            },
            ExternalApiSettings {
                enabled: true,
                port: 8080,
                api_key: format!("{}!", "x".repeat(31)),
            },
        ] {
            assert!(store.set_external_api_settings(invalid).await.is_err());
        }
        let key = "local-test-key_0123456789-abcdef0";
        let settings = ExternalApiSettings {
            enabled: true,
            port: 18080,
            api_key: key.into(),
        };
        assert_eq!(
            store
                .set_external_api_settings(settings.clone())
                .await
                .unwrap(),
            super::ExternalApiView {
                enabled: true,
                port: 18080,
                has_api_key: true,
            }
        );
        let disabled = store
            .set_external_api_settings(ExternalApiSettings {
                enabled: false,
                port: 19090,
                api_key: String::new(),
            })
            .await
            .unwrap();
        assert_eq!(
            disabled,
            super::ExternalApiView {
                enabled: false,
                port: 19090,
                has_api_key: true,
            }
        );
        let reenabled = store
            .set_external_api_settings(ExternalApiSettings {
                enabled: true,
                port: 19090,
                api_key: String::new(),
            })
            .await
            .unwrap();
        assert_eq!(
            reenabled,
            super::ExternalApiView {
                enabled: true,
                port: 19090,
                has_api_key: true,
            }
        );
        store.close().await;
        assert_eq!(
            Store::connect(&url)
                .await
                .unwrap()
                .external_api_settings()
                .await
                .unwrap(),
            ExternalApiSettings {
                enabled: true,
                port: 19090,
                api_key: key.into(),
            }
        );
    }

    #[tokio::test]
    async fn default_context_window_persists_presets_normalizes_and_falls_back_on_malformed_json() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("context.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(store.default_context_window().await.unwrap(), "200k");

        for preset in ["200k", "356k", "500k", "800k", "1m"] {
            assert_eq!(
                store.set_default_context_window(preset).await.unwrap(),
                preset
            );
            assert_eq!(store.default_context_window().await.unwrap(), preset);
        }

        assert_eq!(
            store.set_default_context_window(" 500K ").await.unwrap(),
            "500k"
        );
        assert_eq!(store.default_context_window().await.unwrap(), "500k");

        for invalid in ["", "   ", "128k", "2m", "invalid"] {
            assert!(
                store.set_default_context_window(invalid).await.is_err(),
                "expected invalid preset {invalid:?} to fail"
            );
            assert_eq!(store.default_context_window().await.unwrap(), "500k");
        }

        for malformed in ["not-json", "123", "null", "\"999k\"", "\"\""] {
            sqlx::query(
                "INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
                 VALUES (?1, ?2, 1)
                 ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json",
            )
            .bind(super::DEFAULT_CONTEXT_WINDOW_KEY)
            .bind(malformed)
            .execute(store.pool())
            .await
            .unwrap();
            assert_eq!(
                store.default_context_window().await.unwrap(),
                "200k",
                "expected fallback for stored JSON {malformed:?}"
            );
        }

        store.close().await;
    }
}
