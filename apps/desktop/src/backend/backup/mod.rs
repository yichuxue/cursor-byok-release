//! Portable configuration backup export, inspection, and import.
//!
//! Backups capture every user-configured portable setting (`providers.json`,
//! `catalog.json`, `web-tools.json`, `image-gen.json`, `grok_cli.json`,
//! `harness.json`'s `preferredPort`, `desktop.json`, and TSX UI preferences)
//! while explicitly excluding machine-bound state (local CA keys, active
//! takeover/proxy runtime state, `daemon-patch/` backups, `cli/bin/` scripts,
//! call logs, rule mirrors, font caches, and OS login items).

mod crypto;

use std::{fmt::Write as _, fs, path::Path, sync::Arc};

use chrono::Utc;
use nsh_core::{
    element::{JsObject, PropEnum, pick_paths, pick_save_path},
    file_dialog::{FileFilter, OpenDialog, SaveDialog},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use self::crypto::{
    DecryptError, EncryptedPayload, EnvelopeSecrets, decrypt_payload, encrypt_payload, envelope_aad,
};
use crate::{
    Error, Result,
    backend::{
        catalog::{CatalogRollbackSnapshot, CatalogSettings, CatalogState},
        image_gen::{
            ImageGenSettings,
            config::{
                ImageGenConfig, SecretMode as ImageGenSecretMode,
                SecretRestoreMode as ImageGenSecretRestoreMode,
            },
        },
        web_tools::{
            WebToolsSettings,
            config::{
                SecretMode as WebToolsSecretMode, SecretRestoreMode as WebToolsSecretRestoreMode,
                WebToolsConfig, WebToolsRollbackSnapshot,
            },
        },
    },
    desktop::{AppAppearance, DockIcon},
    fonts::InterfaceFont,
    harness::{GrokCliSettings, PortChoice},
    providers::{
        CustomProviderRecord, ProviderImportMode, ProviderImportStats, ProviderStore,
        ProvidersRollbackSnapshot, SecretPolicy, summarize_backup_providers,
    },
};

pub const BACKUP_FORMAT: &str = "cursor-byok-backup";
pub const BACKUP_VERSION: u32 = 1;
const MAX_BACKUP_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Which sections of a backup to restore during import.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
pub enum BackupImportScope {
    /// Restore providers and all other portable settings present in the backup.
    #[default]
    #[prop(rename = "all")]
    All,
    /// Restore only custom providers (and Local Magpie config) without altering
    /// any other app settings.
    #[prop(rename = "providers-only")]
    ProvidersOnly,
}

/// How incoming custom providers interact with existing local providers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
pub enum BackupImportMode {
    /// Keep existing local custom providers not in the backup; add or update
    /// matching IDs from the backup.
    #[default]
    #[prop(rename = "merge")]
    Merge,
    /// Replace the local provider list with the backup's providers.
    #[prop(rename = "replace")]
    Replace,
}

impl From<BackupImportMode> for ProviderImportMode {
    fn from(value: BackupImportMode) -> Self {
        match value {
            BackupImportMode::Merge => Self::Merge,
            BackupImportMode::Replace => Self::Replace,
        }
    }
}

/// Outcome of inspecting a backup file before import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum BackupInspectStatus {
    /// Envelope decoded and validated; `preview` is populated.
    #[prop(rename = "ready")]
    Ready,
    /// Envelope is encrypted and no password has been supplied yet.
    #[prop(rename = "needs-password")]
    NeedsPassword,
    /// Envelope is encrypted and the supplied password failed decryption.
    #[prop(rename = "wrong-password")]
    WrongPassword,
}

/// Configuration sections present inside a backup payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum BackupSection {
    #[prop(rename = "providers")]
    Providers,
    #[prop(rename = "local-magpie")]
    LocalMagpie,
    #[prop(rename = "catalog")]
    Catalog,
    #[prop(rename = "web-tools")]
    WebTools,
    #[prop(rename = "image-gen")]
    ImageGen,
    #[prop(rename = "grok-cli")]
    GrokCli,
    #[prop(rename = "preferred-port")]
    PreferredPort,
    #[prop(rename = "desktop")]
    Desktop,
    #[prop(rename = "ui")]
    Ui,
}

/// Desktop shell settings carried in a backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsObject)]
#[serde(rename_all = "camelCase")]
pub struct BackupDesktopPreferences {
    #[serde(default = "default_true")]
    pub show_dock_icon: bool,
    #[serde(default)]
    pub silent_start: bool,
    #[serde(default)]
    pub interface_font: InterfaceFont,
}

impl Default for BackupDesktopPreferences {
    fn default() -> Self {
        Self {
            show_dock_icon: DockIcon::default().is_visible(),
            silent_start: false,
            interface_font: InterfaceFont::default(),
        }
    }
}

/// TSX-owned UI preferences carried in a backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsObject)]
#[serde(rename_all = "camelCase")]
pub struct BackupUiPreferences {
    #[serde(default)]
    pub appearance: AppAppearance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default = "default_true")]
    pub auto_update_check: bool,
}

impl Default for BackupUiPreferences {
    fn default() -> Self {
        Self {
            appearance: AppAppearance::default(),
            locale: None,
            auto_update_check: true,
        }
    }
}

impl BackupUiPreferences {
    fn normalize(mut self) -> Self {
        self.locale = self
            .locale
            .map(|tag| tag.trim().to_owned())
            .filter(|tag| !tag.is_empty());
        self
    }
}

/// Non-secret client state passed from TSX at export time so `Harness`,
/// `Desktop`, and `Storage` remain the sole owners of their state.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct BackupClientState {
    pub preferred_proxy_port: Option<u16>,
    pub grok_cli: GrokCliSettings,
    pub desktop: BackupDesktopPreferences,
    pub ui: BackupUiPreferences,
}

/// Wrapper preserving the distinction between "harness section absent" and
/// "harness section present with `preferredProxyPort: null` (Unset)".
#[derive(Debug, Clone, Copy, PartialEq, Eq, JsObject)]
pub struct BackupPortPreference {
    pub preferred_proxy_port: Option<u16>,
}

/// Non-secret sections returned after a successful import for TSX to apply
/// through `Harness`, `Desktop`, and `Storage`.
#[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
pub struct BackupImportedClientState {
    pub harness: Option<BackupPortPreference>,
    pub grok_cli: Option<GrokCliSettings>,
    pub desktop: Option<BackupDesktopPreferences>,
    pub ui: Option<BackupUiPreferences>,
}

/// Export options passed across the native boundary.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct BackupExportRequest {
    pub path: String,
    pub include_secrets: bool,
    pub password: Option<String>,
    pub app_version: String,
    pub client_state: BackupClientState,
}

/// Summary returned after writing a backup file.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct BackupExportResult {
    pub path: String,
    pub file_name: String,
    pub encrypted: bool,
    pub includes_secrets: bool,
    pub custom_provider_count: u32,
    pub model_count: u32,
    pub key_count: u32,
}

/// Decoded backup summary shown to the user before confirming import.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct BackupPreview {
    pub custom_provider_count: u32,
    pub model_count: u32,
    pub key_count: u32,
    pub sections: Vec<BackupSection>,
}

/// Result of reading and optionally decrypting a backup file for preview.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct BackupInspectResult {
    pub status: BackupInspectStatus,
    pub file_name: String,
    pub content_digest: String,
    pub format_version: u32,
    pub exported_at: String,
    pub app_version: String,
    pub encrypted: bool,
    pub includes_secrets: bool,
    pub preview: Option<BackupPreview>,
}

/// Import request passed across the native boundary.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct BackupImportRequest {
    pub path: String,
    pub expected_digest: String,
    pub scope: BackupImportScope,
    pub mode: BackupImportMode,
    pub password: Option<String>,
}

/// Result returned after importing a backup.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct BackupImportResult {
    pub scope: BackupImportScope,
    pub mode: BackupImportMode,
    pub includes_secrets: bool,
    pub providers_included: bool,
    pub custom_provider_count: u32,
    pub added_providers: u32,
    pub updated_providers: u32,
    pub preserved_providers: u32,
    pub model_count: u32,
    pub imported_client_state: BackupImportedClientState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupHarnessSection {
    #[serde(default)]
    preferred_port: PortChoice,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    providers: Option<Vec<CustomProviderRecord>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    catalog: Option<CatalogState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    web_tools: Option<WebToolsConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_gen: Option<ImageGenConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grok_cli: Option<GrokCliSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harness: Option<BackupHarnessSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    desktop: Option<BackupDesktopPreferences>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ui: Option<BackupUiPreferences>,
}

impl BackupPayload {
    const fn has_any_section(&self) -> bool {
        self.providers.is_some()
            || self.catalog.is_some()
            || self.web_tools.is_some()
            || self.image_gen.is_some()
            || self.grok_cli.is_some()
            || self.harness.is_some()
            || self.desktop.is_some()
            || self.ui.is_some()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupEnvelope {
    format: String,
    version: u32,
    exported_at: String,
    #[serde(default)]
    app_version: String,
    includes_secrets: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    encryption: Option<EncryptedPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    payload: Option<BackupPayload>,
}

/// Shared Rust-side stores coordinated by backup export and import.
#[derive(Clone)]
pub struct BackupStores {
    providers: ProviderStore,
    catalog: Arc<CatalogSettings>,
    web_tools: Arc<WebToolsSettings>,
    image_gen: Arc<ImageGenSettings>,
}

impl std::fmt::Debug for BackupStores {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupStores").finish_non_exhaustive()
    }
}

impl BackupStores {
    /// Connects to the process-wide shared stores.
    pub fn shared() -> Result<Self> {
        Ok(Self {
            providers: crate::providers::shared_store()?,
            catalog: crate::backend::catalog::shared_settings()?,
            web_tools: crate::backend::web_tools::shared_settings()?,
            image_gen: crate::backend::image_gen::shared_settings()?,
        })
    }

    #[cfg(test)]
    pub(crate) fn new(
        providers: ProviderStore,
        catalog: Arc<CatalogSettings>,
        web_tools: Arc<WebToolsSettings>,
        image_gen: Arc<ImageGenSettings>,
    ) -> Self {
        Self {
            providers,
            catalog,
            web_tools,
            image_gen,
        }
    }

    /// Exports all portable settings into an atomic `0o600` JSON backup file.
    pub fn export_to_path(&self, request: &BackupExportRequest) -> Result<BackupExportResult> {
        let target = non_empty_path(&request.path)?;
        let secret_policy = if request.include_secrets {
            SecretPolicy::Include
        } else {
            SecretPolicy::Redact
        };
        let web_secret_mode = if request.include_secrets {
            WebToolsSecretMode::Include
        } else {
            WebToolsSecretMode::Redact
        };
        let image_secret_mode = if request.include_secrets {
            ImageGenSecretMode::Include
        } else {
            ImageGenSecretMode::Redact
        };
        let envelope_secrets = if request.include_secrets {
            EnvelopeSecrets::Included
        } else {
            EnvelopeSecrets::Omitted
        };
        let password = match request.password.as_deref() {
            None => None,
            Some("") => {
                return Err(Error::Config(
                    "backup encryption password must not be empty".into(),
                ));
            }
            Some(value) => Some(value),
        };

        let providers = self.providers.export_backup(secret_policy);
        let provider_summary = summarize_backup_providers(&providers);
        let payload = BackupPayload {
            providers: Some(providers),
            catalog: Some(self.catalog.export_state()),
            web_tools: Some(self.web_tools.export_config(web_secret_mode)),
            image_gen: Some(self.image_gen.export_config(image_secret_mode)),
            grok_cli: Some(request.client_state.grok_cli.clone().normalize()),
            harness: Some(BackupHarnessSection {
                preferred_port: PortChoice::from_boundary(
                    request.client_state.preferred_proxy_port,
                ),
            }),
            desktop: Some(request.client_state.desktop),
            ui: Some(request.client_state.ui.clone().normalize()),
        };

        let envelope = build_envelope(payload, &request.app_version, envelope_secrets, password)?;
        let mut bytes = serde_json::to_vec_pretty(&envelope)?;
        bytes.push(b'\n');
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_BACKUP_FILE_BYTES {
            return Err(Error::Config(format!(
                "backup file exceeds the {} MiB limit",
                MAX_BACKUP_FILE_BYTES / (1024 * 1024)
            )));
        }

        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        crate::storage::write_with_mode(target, &bytes, 0o600)?;

        Ok(BackupExportResult {
            path: target.to_string_lossy().into_owned(),
            file_name: display_file_name(target),
            encrypted: password.is_some(),
            includes_secrets: request.include_secrets,
            custom_provider_count: saturating_u32(provider_summary.custom_provider_count),
            model_count: saturating_u32(provider_summary.model_count),
            key_count: saturating_u32(provider_summary.key_count),
        })
    }

    /// Reads and validates a backup file without modifying any local store.
    pub fn inspect_path(&self, path: &str, password: Option<&str>) -> Result<BackupInspectResult> {
        let _ = self;
        let target = non_empty_path(path)?;
        let (envelope, content_digest) = read_envelope(target)?;
        let file_name = display_file_name(target);
        let encrypted = envelope.encryption.is_some();

        match decode_payload(&envelope, password)? {
            DecodedEnvelope::NeedsPassword => Ok(BackupInspectResult {
                status: BackupInspectStatus::NeedsPassword,
                file_name,
                content_digest,
                format_version: envelope.version,
                exported_at: envelope.exported_at,
                app_version: envelope.app_version,
                encrypted,
                includes_secrets: envelope.includes_secrets,
                preview: None,
            }),
            DecodedEnvelope::WrongPassword => Ok(BackupInspectResult {
                status: BackupInspectStatus::WrongPassword,
                file_name,
                content_digest,
                format_version: envelope.version,
                exported_at: envelope.exported_at,
                app_version: envelope.app_version,
                encrypted,
                includes_secrets: envelope.includes_secrets,
                preview: None,
            }),
            DecodedEnvelope::Ready(payload) => {
                let secret_policy = if envelope.includes_secrets {
                    SecretPolicy::Include
                } else {
                    SecretPolicy::Redact
                };
                validate_payload(&payload, secret_policy)?;
                let preview = summarize_payload(&payload);
                Ok(BackupInspectResult {
                    status: BackupInspectStatus::Ready,
                    file_name,
                    content_digest,
                    format_version: envelope.version,
                    exported_at: envelope.exported_at,
                    app_version: envelope.app_version,
                    encrypted,
                    includes_secrets: envelope.includes_secrets,
                    preview: Some(preview),
                })
            }
        }
    }

    /// Validates and imports a backup according to `request.scope` and `request.mode`.
    ///
    /// Disk I/O and PBKDF2 key derivation run synchronously in [`Self::import_from_path_sync`]
    /// (called on the blocking pool from the native boundary); this wrapper then refreshes
    /// Local Magpie's async file watcher if providers changed.
    pub async fn import_from_path(
        &self,
        request: &BackupImportRequest,
    ) -> Result<BackupImportResult> {
        let stores = self.clone();
        let req = request.clone();
        let (result, refresh_magpie) =
            nsh_core::prelude::blocking(move || stores.import_from_path_sync(&req))
                .await
                .map_err(|error| Error::Runtime(format!("backup import task failed: {error}")))??;
        if refresh_magpie {
            self.providers.refresh_local_magpie_runtime().await;
        }
        Ok(result)
    }

    fn import_from_path_sync(
        &self,
        request: &BackupImportRequest,
    ) -> Result<(BackupImportResult, bool)> {
        let (envelope_secrets, secret_policy, payload) = decode_for_import(request)?;
        let preserve_existing_secrets =
            envelope_secrets == EnvelopeSecrets::Omitted && request.mode == BackupImportMode::Merge;
        let web_restore = if preserve_existing_secrets {
            WebToolsSecretRestoreMode::PreserveExisting
        } else {
            WebToolsSecretRestoreMode::Overwrite
        };
        let image_restore = if preserve_existing_secrets {
            ImageGenSecretRestoreMode::PreserveExisting
        } else {
            ImageGenSecretRestoreMode::Overwrite
        };

        let mut rollback_providers = None;
        let mut rollback_catalog = None;
        let mut rollback_web_tools = None;

        let provider_stats = if let Some(ref providers) = payload.providers {
            let (stats, snapshot) =
                self.providers
                    .import_backup_sync(providers, request.mode.into(), secret_policy)?;
            rollback_providers = Some(snapshot);
            Some(stats)
        } else {
            None
        };
        let touched_providers = provider_stats.is_some();

        if request.scope == BackupImportScope::ProvidersOnly {
            return Ok((
                build_import_result(
                    request,
                    envelope_secrets,
                    provider_stats,
                    BackupImportedClientState::default(),
                ),
                touched_providers,
            ));
        }

        if let Some(catalog) = payload.catalog {
            let snapshot = match self.catalog.snapshot_for_rollback() {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    self.rollback_written(rollback_web_tools, rollback_catalog, rollback_providers);
                    return Err(error);
                }
            };
            if let Err(error) = self.catalog.replace_state(catalog) {
                self.rollback_written(rollback_web_tools, rollback_catalog, rollback_providers);
                return Err(error);
            }
            rollback_catalog = Some(snapshot);
        }

        if let Some(web_tools) = payload.web_tools {
            let snapshot = match self.web_tools.snapshot_for_rollback() {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    self.rollback_written(rollback_web_tools, rollback_catalog, rollback_providers);
                    return Err(error);
                }
            };
            if let Err(error) = self.web_tools.replace_config(web_tools, web_restore) {
                self.rollback_written(rollback_web_tools, rollback_catalog, rollback_providers);
                return Err(error);
            }
            rollback_web_tools = Some(snapshot);
        }

        if let Some(image_gen) = payload.image_gen
            && let Err(error) = self.image_gen.replace_config(image_gen, image_restore)
        {
            self.rollback_written(rollback_web_tools, rollback_catalog, rollback_providers);
            return Err(error);
        }

        let imported_client_state = BackupImportedClientState {
            harness: payload.harness.map(|section| BackupPortPreference {
                preferred_proxy_port: section.preferred_port.as_boundary(),
            }),
            grok_cli: payload.grok_cli.map(GrokCliSettings::normalize),
            desktop: payload.desktop,
            ui: payload.ui.map(BackupUiPreferences::normalize),
        };

        Ok((
            build_import_result(
                request,
                envelope_secrets,
                provider_stats,
                imported_client_state,
            ),
            touched_providers,
        ))
    }

    fn rollback_written(
        &self,
        web_tools: Option<WebToolsRollbackSnapshot>,
        catalog: Option<CatalogRollbackSnapshot>,
        providers: Option<ProvidersRollbackSnapshot>,
    ) {
        if let Some(previous) = web_tools
            && let Err(error) = self.web_tools.restore_rollback(previous)
        {
            tracing::error!(%error, "failed to roll back web tools settings after backup import error");
        }
        if let Some(previous) = catalog
            && let Err(error) = self.catalog.restore_rollback(previous)
        {
            tracing::error!(%error, "failed to roll back catalog settings after backup import error");
        }
        if let Some(previous) = providers
            && let Err(error) = self.providers.restore_backup_rollback_sync(previous)
        {
            tracing::error!(%error, "failed to roll back providers after backup import error");
        }
    }
}

/// Opens the native save-file dialog for exporting a JSON backup.
pub async fn pick_export_path(suggested_name: String) -> Option<String> {
    let trimmed = suggested_name.trim();
    let file_name = if trimmed.is_empty() {
        default_backup_filename()
    } else {
        trimmed.to_owned()
    };
    let dialog = SaveDialog::new()
        .file_name(file_name)
        .filter(FileFilter::new("JSON", ["json"]));
    match pick_save_path(dialog).await {
        Ok(Some(path)) => Some(path.to_string_lossy().into_owned()),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(%error, "native backup save dialog could not show");
            None
        }
    }
}

/// Opens the native open-file dialog for selecting a JSON backup to import.
pub async fn pick_import_path() -> Option<String> {
    let dialog = OpenDialog::files().filter(FileFilter::new("JSON", ["json"]));
    match pick_paths(dialog).await {
        Ok(Some(paths)) => paths
            .into_iter()
            .next()
            .map(|path| path.to_string_lossy().into_owned()),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(%error, "native backup open dialog could not show");
            None
        }
    }
}

fn default_backup_filename() -> String {
    format!(
        "cursor-byok-backup-{}.json",
        Utc::now().format("%Y%m%d-%H%M%S")
    )
}

enum DecodedEnvelope {
    NeedsPassword,
    WrongPassword,
    Ready(Box<BackupPayload>),
}

fn build_envelope(
    payload: BackupPayload,
    app_version: &str,
    secrets: EnvelopeSecrets,
    password: Option<&str>,
) -> Result<BackupEnvelope> {
    let exported_at = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let app_version = app_version.trim().to_owned();
    let includes_secrets = secrets == EnvelopeSecrets::Included;
    if let Some(password) = password {
        let plaintext = serde_json::to_vec(&payload)?;
        let aad = envelope_aad(BACKUP_FORMAT, BACKUP_VERSION, secrets);
        let encryption = encrypt_payload(&plaintext, password, &aad)?;
        Ok(BackupEnvelope {
            format: BACKUP_FORMAT.to_owned(),
            version: BACKUP_VERSION,
            exported_at,
            app_version,
            includes_secrets,
            encryption: Some(encryption),
            payload: None,
        })
    } else {
        Ok(BackupEnvelope {
            format: BACKUP_FORMAT.to_owned(),
            version: BACKUP_VERSION,
            exported_at,
            app_version,
            includes_secrets,
            encryption: None,
            payload: Some(payload),
        })
    }
}

fn read_envelope(path: &Path) -> Result<(BackupEnvelope, String)> {
    let meta = fs::metadata(path)?;
    if meta.len() > MAX_BACKUP_FILE_BYTES {
        return Err(Error::Config(format!(
            "backup file exceeds the {} MiB limit",
            MAX_BACKUP_FILE_BYTES / (1024 * 1024)
        )));
    }
    let raw_bytes = fs::read(path)?;
    if u64::try_from(raw_bytes.len()).unwrap_or(u64::MAX) > MAX_BACKUP_FILE_BYTES {
        return Err(Error::Config(format!(
            "backup file exceeds the {} MiB limit",
            MAX_BACKUP_FILE_BYTES / (1024 * 1024)
        )));
    }
    let content_digest = sha256_hex(&raw_bytes);
    let envelope: BackupEnvelope = serde_json::from_slice(&raw_bytes)
        .map_err(|error| Error::Config(format!("invalid backup JSON: {error}")))?;
    if envelope.format != BACKUP_FORMAT {
        return Err(Error::Config(format!(
            "unrecognized backup format '{}'",
            envelope.format
        )));
    }
    if envelope.version != BACKUP_VERSION {
        return Err(Error::Config(format!(
            "unsupported backup version {} (supported: {BACKUP_VERSION})",
            envelope.version
        )));
    }
    match (&envelope.encryption, &envelope.payload) {
        (Some(_), None) | (None, Some(_)) => Ok((envelope, content_digest)),
        (Some(_), Some(_)) => Err(Error::Config(
            "backup file cannot contain both encrypted and plaintext payloads".into(),
        )),
        (None, None) => Err(Error::Config("backup file is missing its payload".into())),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn decode_payload(envelope: &BackupEnvelope, password: Option<&str>) -> Result<DecodedEnvelope> {
    if let Some(ref encrypted) = envelope.encryption {
        let Some(password) = normalize_password(password) else {
            return Ok(DecodedEnvelope::NeedsPassword);
        };
        let secrets = if envelope.includes_secrets {
            EnvelopeSecrets::Included
        } else {
            EnvelopeSecrets::Omitted
        };
        let aad = envelope_aad(&envelope.format, envelope.version, secrets);
        let plaintext = match decrypt_payload(encrypted, &password, &aad) {
            Ok(bytes) => bytes,
            Err(DecryptError::WrongPassword) => return Ok(DecodedEnvelope::WrongPassword),
            Err(DecryptError::InvalidEnvelope(message)) => return Err(Error::Config(message)),
        };
        let payload: BackupPayload = serde_json::from_slice(&plaintext).map_err(|error| {
            Error::Config(format!(
                "decrypted backup payload is not valid JSON: {error}"
            ))
        })?;
        return Ok(DecodedEnvelope::Ready(Box::new(payload)));
    }

    let payload = envelope
        .payload
        .clone()
        .ok_or_else(|| Error::Config("backup file is missing its payload".into()))?;
    Ok(DecodedEnvelope::Ready(Box::new(payload)))
}

fn decode_for_import(
    request: &BackupImportRequest,
) -> Result<(EnvelopeSecrets, SecretPolicy, Box<BackupPayload>)> {
    let target = non_empty_path(&request.path)?;
    let (envelope, actual_digest) = read_envelope(target)?;
    let expected_digest = request.expected_digest.trim();
    if expected_digest.is_empty() || !expected_digest.eq_ignore_ascii_case(&actual_digest) {
        return Err(Error::Config(
            "backup file changed since preview; please reopen the file and preview it again".into(),
        ));
    }
    let payload = match decode_payload(&envelope, request.password.as_deref())? {
        DecodedEnvelope::NeedsPassword => {
            return Err(Error::Config(
                "a password is required to decrypt this backup".into(),
            ));
        }
        DecodedEnvelope::WrongPassword => {
            return Err(Error::Config(
                "incorrect backup password or corrupted backup file".into(),
            ));
        }
        DecodedEnvelope::Ready(payload) => payload,
    };
    let secret_policy = if envelope.includes_secrets {
        SecretPolicy::Include
    } else {
        SecretPolicy::Redact
    };
    let envelope_secrets = if envelope.includes_secrets {
        EnvelopeSecrets::Included
    } else {
        EnvelopeSecrets::Omitted
    };
    validate_payload(&payload, secret_policy)?;
    if request.scope == BackupImportScope::ProvidersOnly && payload.providers.is_none() {
        return Err(Error::Config(
            "this backup does not contain any providers or models".into(),
        ));
    }
    Ok((envelope_secrets, secret_policy, payload))
}

fn validate_payload(payload: &BackupPayload, secrets: SecretPolicy) -> Result<()> {
    if !payload.has_any_section() {
        return Err(Error::Config(
            "backup file does not contain any recognizable settings".into(),
        ));
    }
    if let Some(ref providers) = payload.providers {
        ProviderStore::validate_backup(providers, secrets)?;
    }
    Ok(())
}

fn summarize_payload(payload: &BackupPayload) -> BackupPreview {
    let mut sections = Vec::new();
    let provider_summary = payload.providers.as_deref().map(summarize_backup_providers);
    if let Some(summary) = provider_summary {
        sections.push(BackupSection::Providers);
        if summary.has_local_magpie {
            sections.push(BackupSection::LocalMagpie);
        }
    }
    if payload.catalog.is_some() {
        sections.push(BackupSection::Catalog);
    }
    if payload.web_tools.is_some() {
        sections.push(BackupSection::WebTools);
    }
    if payload.image_gen.is_some() {
        sections.push(BackupSection::ImageGen);
    }
    if payload.grok_cli.is_some() {
        sections.push(BackupSection::GrokCli);
    }
    if payload.harness.is_some() {
        sections.push(BackupSection::PreferredPort);
    }
    if payload.desktop.is_some() {
        sections.push(BackupSection::Desktop);
    }
    if payload.ui.is_some() {
        sections.push(BackupSection::Ui);
    }

    let summary = provider_summary.unwrap_or_default();
    BackupPreview {
        custom_provider_count: saturating_u32(summary.custom_provider_count),
        model_count: saturating_u32(summary.model_count),
        key_count: saturating_u32(summary.key_count),
        sections,
    }
}

fn build_import_result(
    request: &BackupImportRequest,
    secrets: EnvelopeSecrets,
    stats: Option<ProviderImportStats>,
    imported_client_state: BackupImportedClientState,
) -> BackupImportResult {
    let providers_included = stats.is_some();
    let stats = stats.unwrap_or_default();
    BackupImportResult {
        scope: request.scope,
        mode: request.mode,
        includes_secrets: secrets == EnvelopeSecrets::Included,
        providers_included,
        custom_provider_count: saturating_u32(stats.total_custom_providers),
        added_providers: saturating_u32(stats.added_providers),
        updated_providers: saturating_u32(stats.updated_providers),
        preserved_providers: saturating_u32(stats.preserved_providers),
        model_count: saturating_u32(stats.total_models),
        imported_client_state,
    }
}

fn normalize_password(raw: Option<&str>) -> Option<String> {
    raw.filter(|value| !value.is_empty()).map(ToOwned::to_owned)
}

fn non_empty_path(raw: &str) -> Result<&Path> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::Config("backup file path must not be empty".into()));
    }
    Ok(Path::new(trimmed))
}

fn display_file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

const fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests;
