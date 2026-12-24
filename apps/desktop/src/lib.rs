//! The app's Rust code: what `App.tsx` imports from `cursor-byok/native`. Their
//! TypeScript declarations are generated from these types into
//! `.nsh/types/cursor-byok/native.d.ts`.
//!
//! `harness/` is the port of cursor-byok's `local_app`: it is what makes Cursor
//! willing to talk to this app (proxy, CA, local account). The screens that
//! drive it come next; this file is the typed boundary they will call.

pub mod backend;
pub mod calls;
pub mod desktop;
pub mod error;
pub mod fonts;
pub mod harness;
pub mod loop_service;
pub mod model;
pub mod protocol;
pub mod provider;
pub mod providers;
mod saturating;
mod storage;
mod time;

pub use error::{Error, Result};

use std::sync::{Arc, OnceLock};

use nsh_core::prelude::*;
use parking_lot::Mutex;
use tokio::sync::watch;

use self::backend::Backend;
pub use self::backend::backup::{
    BackupClientState, BackupDesktopPreferences, BackupExportRequest, BackupExportResult,
    BackupImportMode, BackupImportRequest, BackupImportResult, BackupImportScope,
    BackupImportedClientState, BackupInspectResult, BackupInspectStatus, BackupPortPreference,
    BackupPreview, BackupSection, BackupUiPreferences,
};
pub use self::backend::image_gen::{
    ImageGenCredentialSource, ImageGenMode, ImageGenPatch, ImageGenProtocol, ImageGenState,
};
pub use self::backend::web_tools::{
    FetchProviderKind, GrokSearchProtocol, SearchProviderKind, SearchProviderPatch,
    SearchProviderView, WebToolMode, WebToolsPatch, WebToolsState,
};
pub use self::calls::{
    CallChunkRecord, CallDetail, CallRecord, CallRequestRecord, CallStatusView, CallStorageInfo,
    CallsSnapshot, Overview, OverviewMetrics, TokenUsageBucket, TokenUsageGranularity,
};
use self::calls::{CallStore, PayloadStorage};
pub use self::desktop::{AppAppearance, WindowPresence};
pub use self::fonts::InterfaceFont;
use self::harness::{
    AgentsWindowAction as HarnessAgentsWindowAction, AgentsWindowState as HarnessAgentsWindowState,
    AgentsWindowStatus, CaState as HarnessCa,
    CaTrustInstallOutcome as HarnessCaTrustInstallOutcome, CursorHarness, Error as HarnessError,
    GrokCliStatus, HarnessPaths, HarnessStatus, IntegrationState as HarnessIntegration,
    TakeoverDiagnostic as HarnessTakeoverDiagnostic,
};
pub use self::harness::{
    GrokCliSettings, RemoteSsh, RemoteSshHostView, RemoteSshRemoveResultView, RemoteSshStatusView,
};
pub use self::loop_service::{
    AskQuestionGuidance, AskQuestionMode, AskQuestionSettings, SubagentMode,
};
pub use self::providers::{
    CallIdPolicy, CustomProviderView, DetectModelsView, DetectionView, FetchedModelView,
    KeyModelsView, LocalMagpieStatusView, ModelDetectionView, ProtocolKind, ProviderCreateResult,
    ProviderImageModelView, ProviderKeyView, ProviderKind, ProviderModelView, Providers,
    ProvidersSnapshot, RevealedKeyView,
};

/// The crate's UI set (`nsh.json` `"rust"`).
#[native_module("cursor-byok/native")]
fn native(registry: &mut Registry) {
    registry
        .class::<Harness>()
        .class::<Providers>()
        .class::<Calls>()
        .class::<Desktop>()
        .class::<Models>()
        .class::<WebTools>()
        .class::<ImageGen>()
        .class::<Backup>()
        .class::<RemoteSsh>();
}

/// The model picker's own settings, as the settings screen shows them.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct ModelsState {
    /// The context-size preset Cursor preselects for local models.
    pub default_context: backend::ContextPreset,
    /// The user-selected default BYOK model id (`custom:<provider>/<model>`),
    /// or `null` when falling back to the first configured model.
    pub default_model: Option<String>,
    /// The configured BYOK model id (`custom:<provider>/<model>`) used for
    /// local Auto-Review classification, or `null` when disabled.
    pub auto_review_model: Option<String>,
    /// Optional reasoning effort override for local Auto-Review classification,
    /// or `null` for the provider's default.
    pub auto_review_reasoning_effort: Option<String>,
    /// The configured BYOK model id (`custom:<provider>/<model>`) used for
    /// local Git commit message generation, or `null` when disabled.
    pub commit_message_model: Option<String>,
    /// Optional reasoning effort override for local Git commit message
    /// generation, or `null` for the provider's default.
    pub commit_message_reasoning_effort: Option<String>,
    /// Per-mode enablement and prompt/behavior options for `AskQuestion`.
    pub ask_question: AskQuestionSettings,
    /// Execution mode for `Task` subagents (`sync` or `async`).
    pub subagent_mode: SubagentMode,
    /// When true, Cursor's picker lists only this app's models.
    pub hide_official_models: bool,
}

/// Model picker settings shared with the local loop.
///
/// Create one and keep it for the app's lifetime: it owns the settings the
/// catalog handlers read.
#[class]
pub struct Models {
    settings: Arc<backend::catalog::CatalogSettings>,
}

impl Models {
    fn state_from(settings: &backend::catalog::CatalogSettings) -> ModelsState {
        ModelsState {
            default_context: settings.default_context(),
            default_model: settings.default_model(),
            auto_review_model: settings.auto_review_model(),
            auto_review_reasoning_effort: settings.auto_review_reasoning_effort(),
            commit_message_model: settings.commit_message_model(),
            commit_message_reasoning_effort: settings.commit_message_reasoning_effort(),
            ask_question: settings.ask_question(),
            subagent_mode: settings.subagent_mode(),
            hide_official_models: settings.hide_official_models(),
        }
    }
}

impl std::fmt::Debug for Models {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Models")
            .field("default_context", &self.settings.default_context())
            .field("auto_review_model", &self.settings.auto_review_model())
            .field(
                "auto_review_reasoning_effort",
                &self.settings.auto_review_reasoning_effort(),
            )
            .field(
                "commit_message_model",
                &self.settings.commit_message_model(),
            )
            .field(
                "commit_message_reasoning_effort",
                &self.settings.commit_message_reasoning_effort(),
            )
            .field("ask_question", &self.settings.ask_question())
            .field("subagent_mode", &self.settings.subagent_mode())
            .field(
                "hide_official_models",
                &self.settings.hide_official_models(),
            )
            .finish()
    }
}

#[class]
impl Models {
    /// Opens the picker settings the catalog handlers already read.
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            settings: backend::catalog::shared_settings()?,
        })
    }

    /// The saved picker and Auto-Review model settings.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "the #[class] binding is async-only; a sync member would change the generated TSX type"
    )]
    pub async fn snapshot(this: Instance<Self>) -> ModelsState {
        this.with(|models| Self::state_from(&models.settings))
    }

    /// Remembers the preset Cursor preselects. The catalog handlers read the
    /// same instance, so the picker changes without restarting the backend.
    pub async fn set_default_context(
        this: Instance<Self>,
        preset: backend::ContextPreset,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        blocking(move || worker.set_default_context(preset))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }

    /// Saves the user-selected default BYOK model id, or `null` to clear it.
    pub async fn set_default_model(
        this: Instance<Self>,
        model_id: Option<String>,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        blocking(move || worker.set_default_model(model_id))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }

    /// Sets the BYOK model used for local Auto-Review classification, or `null`
    /// to disable local Auto-Review and forward upstream.
    pub async fn set_auto_review_model(
        this: Instance<Self>,
        model_id: Option<String>,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        blocking(move || worker.set_auto_review_model(model_id))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }

    /// Sets the reasoning effort override for local Auto-Review classification,
    /// or `null` for the provider's default.
    pub async fn set_auto_review_reasoning_effort(
        this: Instance<Self>,
        effort: Option<String>,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        blocking(move || worker.set_auto_review_reasoning_effort(effort))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }

    /// Sets the BYOK model used for local Git commit message generation, or
    /// `null` to turn local generation off and forward upstream.
    pub async fn set_commit_message_model(
        this: Instance<Self>,
        model_id: Option<String>,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        blocking(move || worker.set_commit_message_model(model_id))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }

    /// Sets the reasoning effort override for local Git commit message
    /// generation, or `null` for the provider's default.
    pub async fn set_commit_message_reasoning_effort(
        this: Instance<Self>,
        effort: Option<String>,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        blocking(move || worker.set_commit_message_reasoning_effort(effort))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }

    /// Saves the `AskQuestion` tool mode enablement and prompt options.
    pub async fn set_ask_question(
        this: Instance<Self>,
        config: AskQuestionSettings,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        blocking(move || worker.set_ask_question(config))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }

    /// Saves the `Task` subagent execution mode (`sync` or `async`).
    pub async fn set_subagent_mode(
        this: Instance<Self>,
        mode: SubagentMode,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        blocking(move || worker.set_subagent_mode(mode))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }

    /// Saves whether Cursor's picker omits official subscription models.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the native boundary takes the switch's boolean directly"
    )]
    pub async fn set_hide_official_models(
        this: Instance<Self>,
        hide: bool,
    ) -> Result<ModelsState, Error> {
        let settings = this.with(|models| Arc::clone(&models.settings));
        let worker = Arc::clone(&settings);
        let official = if hide {
            backend::catalog::OfficialModels::Hidden
        } else {
            backend::catalog::OfficialModels::Shown
        };
        blocking(move || worker.set_official_models(official))
            .await
            .map_err(|error| Error::Runtime(format!("model settings task failed: {error}")))??;
        Ok(Self::state_from(&settings))
    }
}

/// Web Search & Web Fetch settings shared with the local HTTP backend.
#[class]
pub struct WebTools {
    settings: Arc<backend::web_tools::WebToolsSettings>,
}

impl std::fmt::Debug for WebTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebTools").finish_non_exhaustive()
    }
}

#[class]
impl WebTools {
    /// Opens the Web Tools settings the backend handlers already read.
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            settings: backend::web_tools::shared_settings()?,
        })
    }

    /// The saved Web Search and Web Fetch configuration (redacted secrets).
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "the #[class] binding is async-only; a sync member would change the generated TSX type"
    )]
    pub async fn snapshot(this: Instance<Self>) -> WebToolsState {
        this.with(|web_tools| web_tools.settings.snapshot())
    }

    /// Saves Web Tools settings atomically, preserving secrets left as `None`.
    pub async fn update(
        this: Instance<Self>,
        patch: WebToolsPatch,
    ) -> Result<WebToolsState, Error> {
        let settings = this.with(|web_tools| Arc::clone(&web_tools.settings));
        blocking(move || settings.update(&patch))
            .await
            .map_err(|error| Error::Runtime(format!("web tools settings task failed: {error}")))?
    }
}

/// Image Generation settings shared with the local HTTP backend.
#[class]
pub struct ImageGen {
    settings: Arc<backend::image_gen::ImageGenSettings>,
}

impl std::fmt::Debug for ImageGen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageGen").finish_non_exhaustive()
    }
}

#[class]
impl ImageGen {
    /// Opens the Image Generation settings the backend handler already reads.
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            settings: backend::image_gen::shared_settings()?,
        })
    }

    /// The saved Image Generation configuration (redacted secret).
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "the #[class] binding is async-only; a sync member would change the generated TSX type"
    )]
    pub async fn snapshot(this: Instance<Self>) -> ImageGenState {
        this.with(|image_gen| image_gen.settings.snapshot())
    }

    /// Saves Image Generation settings atomically, preserving secrets left as `None`.
    pub async fn update(
        this: Instance<Self>,
        patch: ImageGenPatch,
    ) -> Result<ImageGenState, Error> {
        let settings = this.with(|image_gen| Arc::clone(&image_gen.settings));
        blocking(move || settings.update(&patch))
            .await
            .map_err(|error| Error::Runtime(format!("image gen settings task failed: {error}")))?
    }
}

/// Portable configuration backup export, inspection, and import.
#[class]
pub struct Backup {
    stores: backend::backup::BackupStores,
}

impl std::fmt::Debug for Backup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backup").finish_non_exhaustive()
    }
}

#[class]
impl Backup {
    /// Connects to the process-wide shared stores.
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            stores: backend::backup::BackupStores::shared()?,
        })
    }

    /// Opens the native save dialog for a JSON backup file.
    pub async fn pick_export_path(this: Instance<Self>, suggested_name: String) -> Option<String> {
        let _ = this;
        backend::backup::pick_export_path(suggested_name).await
    }

    /// Opens the native open dialog to choose a JSON backup file to import.
    pub async fn pick_import_path(this: Instance<Self>) -> Option<String> {
        let _ = this;
        backend::backup::pick_import_path().await
    }

    /// Exports all portable settings to `request.path` atomically (`0o600` on Unix).
    pub async fn export_backup(
        this: Instance<Self>,
        request: BackupExportRequest,
    ) -> Result<BackupExportResult, Error> {
        let stores = this.with(|backup| backup.stores.clone());
        blocking(move || stores.export_to_path(&request))
            .await
            .map_err(|error| Error::Runtime(format!("backup export task failed: {error}")))?
    }

    /// Inspects a backup file (and decrypts it when `password` is supplied) without
    /// mutating any local configuration.
    pub async fn inspect_backup(
        this: Instance<Self>,
        path: String,
        password: Option<String>,
    ) -> Result<BackupInspectResult, Error> {
        let stores = this.with(|backup| backup.stores.clone());
        blocking(move || stores.inspect_path(&path, password.as_deref()))
            .await
            .map_err(|error| Error::Runtime(format!("backup inspect task failed: {error}")))?
    }

    /// Validates and restores a backup file according to `request.scope` and `request.mode`.
    pub async fn import_backup(
        this: Instance<Self>,
        request: BackupImportRequest,
    ) -> Result<BackupImportResult, Error> {
        let stores = this.with(|backup| backup.stores.clone());
        stores.import_from_path(&request).await
    }
}

/// Desktop shell settings shared with TSX.
#[derive(Debug, Clone, Copy, PartialEq, Eq, JsObject)]
pub struct DesktopState {
    /// The saved choice; this setting has no effect on other platforms.
    pub show_dock_icon: bool,
    /// Whether the app starts hidden in the tray without showing the main window.
    pub silent_start: bool,
    /// Windows only: platform font stack vs cached enhanced CJK+Latin UI font.
    pub interface_font: InterfaceFont,
    /// Whether the optional enhanced font is currently cached on disk.
    pub enhanced_font_cached: bool,
    /// Byte size of the cached enhanced font file (`0` when absent).
    pub enhanced_font_bytes: i64,
}

impl DesktopState {
    fn from_parts(settings: &desktop::DesktopSettings, font_cache: &fonts::FontCache) -> Self {
        let (enhanced_font_cached, enhanced_font_bytes) = font_cache.status();
        Self {
            show_dock_icon: settings.dock_icon().is_visible(),
            silent_start: settings.launch_mode().is_silent(),
            interface_font: settings.interface_font(),
            enhanced_font_cached,
            enhanced_font_bytes,
        }
    }
}

struct DesktopInner {
    settings: parking_lot::Mutex<desktop::DesktopSettings>,
    font_cache: fonts::FontCache,
    window_presence: parking_lot::Mutex<WindowPresence>,
    /// Serializes `AppKit` Dock policy transitions across concurrent calls.
    dock_sync: tokio::sync::Mutex<()>,
    /// Serializes font download, cache read, and cache clear operations.
    font_sync: tokio::sync::Mutex<()>,
    /// The appearance last handed to `AppKit`; `None` before any was. Asking
    /// for the same one again then costs no trip to the main thread.
    applied: parking_lot::Mutex<Option<AppAppearance>>,
}

/// Desktop shell settings. macOS restores and applies the Dock choice at startup.
#[class]
pub struct Desktop {
    inner: Arc<DesktopInner>,
}

impl std::fmt::Debug for Desktop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Locks are deliberately not taken: a Debug call must not block on or
        // re-enter the settings the UI is using.
        f.debug_struct("Desktop").finish_non_exhaustive()
    }
}

#[class]
impl Desktop {
    /// Restores the desktop shell's saved settings.
    pub fn new() -> Result<Self, Error> {
        let settings = desktop::DesktopSettings::managed()?;
        let font_cache = fonts::FontCache::managed()?;
        let initial_presence = WindowPresence::at_launch(settings.launch_mode());
        Ok(Self {
            inner: Arc::new(DesktopInner {
                settings: parking_lot::Mutex::new(settings),
                font_cache,
                window_presence: parking_lot::Mutex::new(initial_presence),
                dock_sync: tokio::sync::Mutex::new(()),
                font_sync: tokio::sync::Mutex::new(()),
                applied: parking_lot::Mutex::new(None),
            }),
        })
    }

    /// Reads the saved shell settings without changing `AppKit`.
    ///
    /// Async because the generated TSX binding groups every member of a class
    /// the same way; there is nothing to await.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "the #[class] binding is async-only; a sync member would change the generated TSX type"
    )]
    pub async fn snapshot(this: Instance<Self>) -> DesktopState {
        this.with(|desktop| {
            DesktopState::from_parts(&desktop.inner.settings.lock(), &desktop.inner.font_cache)
        })
    }

    /// Applies the restored Dock setting after the native window is mounted.
    pub async fn restore(this: Instance<Self>) {
        let inner = this.with(|desktop| Arc::clone(&desktop.inner));
        let _sync = inner.dock_sync.lock().await;
        let preference = inner.settings.lock().dock_icon();
        let presence = *inner.window_presence.lock();
        let effective = presence.dock_icon(preference);
        if let Err(error) = desktop::set_dock_icon(effective, presence).await {
            tracing::warn!(%error, "could not restore the Dock icon setting");
        }
    }

    /// Shows or hides the Dock icon and remembers the choice across launches.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the native boundary takes the switch's boolean directly"
    )]
    pub async fn set_dock_icon_visible(
        this: Instance<Self>,
        visible: bool,
    ) -> Result<DesktopState, Error> {
        let requested = if visible {
            desktop::DockIcon::Visible
        } else {
            desktop::DockIcon::Hidden
        };
        let inner = this.with(|desktop| Arc::clone(&desktop.inner));
        let _sync = inner.dock_sync.lock().await;
        let presence = *inner.window_presence.lock();
        let effective = presence.dock_icon(requested);
        let transition = desktop::set_dock_icon(effective, presence).await?;
        let saved = {
            let mut settings = inner.settings.lock();
            settings
                .set_dock_icon(requested)
                .map(|()| DesktopState::from_parts(&settings, &inner.font_cache))
        };
        match saved {
            Ok(state) => Ok(state),
            Err(error) => {
                // `AppKit` already changed policy; put the previous state back
                // rather than leaving the window out of sync with the file.
                if let desktop::DockPolicyTransition::Changed(previous) = transition
                    && let Err(rollback) = desktop::set_dock_icon(previous, presence).await
                {
                    tracing::error!(%rollback, "could not roll back the Dock icon setting");
                }
                Err(error)
            }
        }
    }

    /// Saves whether the app starts hidden in the system tray without showing
    /// the main window. Takes effect on the next launch.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the native boundary takes the switch's boolean directly"
    )]
    pub async fn set_silent_start(
        this: Instance<Self>,
        enabled: bool,
    ) -> Result<DesktopState, Error> {
        let inner = this.with(|desktop| Arc::clone(&desktop.inner));
        let _sync = inner.dock_sync.lock().await;
        let mut settings = inner.settings.lock();
        let launch_mode = if enabled {
            desktop::LaunchMode::Silent
        } else {
            desktop::LaunchMode::Normal
        };
        settings.set_launch_mode(launch_mode)?;
        Ok(DesktopState::from_parts(&settings, &inner.font_cache))
    }

    /// Saves the Windows interface font choice without downloading.
    pub async fn set_interface_font(
        this: Instance<Self>,
        font: InterfaceFont,
    ) -> Result<DesktopState, Error> {
        let inner = this.with(|desktop| Arc::clone(&desktop.inner));
        let _sync = inner.font_sync.lock().await;
        let mut settings = inner.settings.lock();
        settings.set_interface_font(font)?;
        Ok(DesktopState::from_parts(&settings, &inner.font_cache))
    }

    /// Reads the cached Windows enhanced font bytes from disk if present and valid.
    pub async fn read_cached_font(this: Instance<Self>) -> Result<Option<Vec<u8>>, Error> {
        let inner = this.with(|desktop| Arc::clone(&desktop.inner));
        let _sync = inner.font_sync.lock().await;
        let cache = inner.font_cache.clone();
        blocking(move || cache.read_valid())
            .await
            .map_err(|error| Error::Runtime(format!("font cache task failed: {error}")))?
    }

    /// Returns cached enhanced font bytes or downloads and caches them on demand,
    /// then persists `InterfaceFont::Enhanced` as the active preference.
    pub async fn install_enhanced_font(this: Instance<Self>) -> Result<Vec<u8>, Error> {
        let inner = this.with(|desktop| Arc::clone(&desktop.inner));
        let _sync = inner.font_sync.lock().await;
        let bytes = inner.font_cache.install().await?;
        inner
            .settings
            .lock()
            .set_interface_font(InterfaceFont::Enhanced)?;
        Ok(bytes)
    }

    /// Deletes the cached enhanced font file and switches back to `System` if
    /// `Enhanced` was active.
    pub async fn clear_enhanced_font_cache(this: Instance<Self>) -> Result<DesktopState, Error> {
        let inner = this.with(|desktop| Arc::clone(&desktop.inner));
        let _sync = inner.font_sync.lock().await;
        let cache = inner.font_cache.clone();
        blocking(move || cache.clear())
            .await
            .map_err(|error| Error::Runtime(format!("font cache clear task failed: {error}")))??;
        let mut settings = inner.settings.lock();
        if settings.interface_font() == InterfaceFont::Enhanced {
            settings.set_interface_font(InterfaceFont::System)?;
        }
        Ok(DesktopState::from_parts(&settings, &inner.font_cache))
    }

    /// Updates whether any window is open so macOS hides the Dock icon when
    /// the last window closes to the tray and restores it on reopen.
    pub async fn set_window_presence(
        this: Instance<Self>,
        presence: WindowPresence,
    ) -> Result<(), Error> {
        let inner = this.with(|desktop| {
            *desktop.inner.window_presence.lock() = presence;
            Arc::clone(&desktop.inner)
        });
        let _sync = inner.dock_sync.lock().await;
        let latest = *inner.window_presence.lock();
        let preference = inner.settings.lock().dock_icon();
        let effective = latest.dock_icon(preference);
        let _ = desktop::set_dock_icon(effective, latest).await?;
        Ok(())
    }

    /// Applies the app's appearance to the title bar the platform draws.
    ///
    /// The screens call `setColorScheme` themselves, which NSH applies to its
    /// views; the title bar above them is the platform's and follows this.
    /// The choice itself lives in TSX storage, so nothing is saved here; a
    /// repeat of the choice already applied changes nothing.
    pub async fn set_appearance(
        this: Instance<Self>,
        appearance: AppAppearance,
    ) -> Result<(), Error> {
        let inner = this.with(|desktop| Arc::clone(&desktop.inner));
        if *inner.applied.lock() == Some(appearance) {
            return Ok(());
        }
        desktop::set_app_appearance(appearance).await?;
        *inner.applied.lock() = Some(appearance);
        Ok(())
    }

    /// Opens the native folder picker and returns the chosen path, or `null`
    /// when the user cancels or the dialog cannot be shown.
    pub async fn pick_directory(this: Instance<Self>) -> Option<String> {
        let _ = this;
        desktop::pick_directory().await
    }
}

/// Whether the system trusts the local CA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum CaState {
    /// No CA yet.
    Missing,
    /// Generated, but not installed into the system's trust store.
    Untrusted,
    /// Trusted: takeover may start.
    Ready,
    /// The pair is incomplete, mismatched or expired.
    Invalid,
}

impl From<HarnessCa> for CaState {
    fn from(value: HarnessCa) -> Self {
        match value {
            HarnessCa::Missing => Self::Missing,
            HarnessCa::Untrusted => Self::Untrusted,
            HarnessCa::Ready => Self::Ready,
            HarnessCa::Invalid => Self::Invalid,
        }
    }
}

/// Outcome of an explicit user-triggered CA trust installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum CaTrustInstallOutcome {
    /// The CA is confirmed trusted in the system store.
    Trusted,
    /// The user canceled the OS authorization or trust confirmation prompt.
    Cancelled,
    /// Automatic elevation is unavailable on this OS/environment.
    Unavailable,
    /// Installation failed or did not result in a trusted CA.
    Failed,
}

impl From<HarnessCaTrustInstallOutcome> for CaTrustInstallOutcome {
    fn from(value: HarnessCaTrustInstallOutcome) -> Self {
        match value {
            HarnessCaTrustInstallOutcome::Trusted => Self::Trusted,
            HarnessCaTrustInstallOutcome::Cancelled => Self::Cancelled,
            HarnessCaTrustInstallOutcome::Unavailable => Self::Unavailable,
            HarnessCaTrustInstallOutcome::Failed => Self::Failed,
        }
    }
}

/// Result of `harness.installCaTrust()`, carrying both the classified outcome
/// and the freshly probed harness state.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct CaTrustInstallResult {
    pub outcome: CaTrustInstallOutcome,
    pub harness: HarnessState,
}

/// How much of takeover is working right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum IntegrationState {
    Disabled,
    Enabled,
    /// The proxy and Cursor's settings disagree: one of them is stale.
    Degraded,
}

impl From<HarnessIntegration> for IntegrationState {
    fn from(value: HarnessIntegration) -> Self {
        match value {
            HarnessIntegration::Disabled => Self::Disabled,
            HarnessIntegration::Enabled => Self::Enabled,
            HarnessIntegration::Degraded => Self::Degraded,
        }
    }
}

/// Observed on-disk state of Cursor's Agents Window (`daemon.cjs`) proxy hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum AgentsWindowPatchState {
    /// No Cursor `daemon.cjs` installation was discovered.
    NotFound,
    /// `daemon.cjs` exists and does not carry our managed proxy hook.
    Disabled,
    /// Every discovered `daemon.cjs` carries our current managed proxy hook.
    Enabled,
    /// At least one target carries an older block or targets disagree.
    Outdated,
    /// The user previously enabled Agents Window, but `daemon.cjs` is now clean
    /// (for example after a Cursor update overwrote it).
    Overwritten,
    /// At least one target could not be read or inspected.
    Unreadable,
}

impl From<HarnessAgentsWindowState> for AgentsWindowPatchState {
    fn from(value: HarnessAgentsWindowState) -> Self {
        match value {
            HarnessAgentsWindowState::NotFound => Self::NotFound,
            HarnessAgentsWindowState::Disabled => Self::Disabled,
            HarnessAgentsWindowState::Enabled => Self::Enabled,
            HarnessAgentsWindowState::Outdated => Self::Outdated,
            HarnessAgentsWindowState::Overwritten => Self::Overwritten,
            HarnessAgentsWindowState::Unreadable => Self::Unreadable,
        }
    }
}

/// Staged Agents Window helper action waiting for terminal or elevated execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum AgentsWindowPendingAction {
    /// Apply or refresh the managed `daemon.cjs` proxy hook.
    Apply,
    /// Strip the managed proxy hook and restore the original `daemon.cjs`.
    Restore,
}

impl From<HarnessAgentsWindowAction> for AgentsWindowPendingAction {
    fn from(value: HarnessAgentsWindowAction) -> Self {
        match value {
            HarnessAgentsWindowAction::Apply => Self::Apply,
            HarnessAgentsWindowAction::Restore => Self::Restore,
        }
    }
}

/// Independent Agents Window (`daemon.cjs`) integration state shown in the UI.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct AgentsWindowState {
    /// Observed on-disk state of discovered `daemon.cjs` files.
    pub state: AgentsWindowPatchState,
    /// Discovered existing `daemon.cjs` file paths.
    pub target_paths: Vec<String>,
    /// Present when direct writing hit OS permission limits and a verified
    /// helper script is staged and awaiting execution.
    pub pending_action: Option<AgentsWindowPendingAction>,
    /// Copyable terminal command for the staged helper script.
    pub manual_command: Option<String>,
    /// Whether the platform can launch the staged command directly in Terminal
    /// or via OS elevation.
    pub can_run_in_terminal: bool,
    /// Whether this platform offers macOS App Management privacy settings.
    pub can_open_app_management: bool,
}

impl From<AgentsWindowStatus> for AgentsWindowState {
    fn from(value: AgentsWindowStatus) -> Self {
        Self {
            state: value.state.into(),
            target_paths: value.target_paths,
            pending_action: value.pending_action.map(Into::into),
            manual_command: value.manual_command,
            can_run_in_terminal: value.can_run_in_terminal,
            can_open_app_management: value.can_open_app_management,
        }
    }
}

/// Native `grok` / `cursor-agent` CLI shell wrapper state.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct GrokCliState {
    /// Whether this platform supports installing a managed shell wrapper.
    pub supported: bool,
    /// Whether the managed wrapper script and shell rc block are installed.
    pub installed: bool,
    /// Target shell rc path (e.g. `~/.zshrc`), when supported.
    pub rc_path: Option<String>,
    /// Copyable `source` command (when installed) or one-shot env prefix.
    pub command: String,
    /// Whether `~/.grok/config.toml` defines a direct `base_url` override.
    pub direct_override: bool,
    /// Auxiliary call settings injected by `grokk`.
    pub settings: GrokCliSettings,
}

impl From<GrokCliStatus> for GrokCliState {
    fn from(value: GrokCliStatus) -> Self {
        Self {
            supported: value.supported,
            installed: value.installed,
            rc_path: value.rc_path,
            command: value.command,
            direct_override: value.direct_override,
            settings: value.settings,
        }
    }
}

impl From<HarnessStatus> for HarnessState {
    fn from(value: HarnessStatus) -> Self {
        Self {
            platform: value.platform,
            ca: value.ca.into(),
            integration: value.integration.into(),
            settings_applied: value.settings_applied,
            proxy_url: value.proxy_url,
            proxy_port: value.proxy_port,
            preferred_proxy_port: value.preferred_proxy_port,
            data_dir: value.data_dir,
            ca_install_command: value.ca_install_command,
            agents_window: value.agents_window.into(),
            grok_cli: value.grok_cli.into(),
            observed_requests: i64::try_from(value.observed_requests).unwrap_or(i64::MAX),
            last_observed_at_ms: value.last_observed_at_ms,
            last_observed_path: value.last_observed_path,
        }
    }
}

/// The takeover state a screen shows.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct HarnessState {
    /// The OS, as Rust names it (`"macos"`, `"windows"`, `"linux"`).
    pub platform: String,
    /// Whether the system trusts the local CA.
    pub ca: CaState,
    /// Whether Cursor is actually routed through this app.
    pub integration: IntegrationState,
    /// Whether Cursor's settings hold exactly this app's proxy.
    pub settings_applied: bool,
    /// The proxy Cursor should use, present only while it runs.
    pub proxy_url: Option<String>,
    /// The port the proxy bound.
    pub proxy_port: Option<u16>,
    /// The port the user chose in system settings. `0` asks the OS to pick;
    /// `null` means no choice was saved, so the last bound port is reused.
    pub preferred_proxy_port: Option<u16>,
    /// Where this app keeps its own files (`harness.json`, `ca/`, plugins).
    pub data_dir: String,
    /// Transparent manual terminal command that trusts the CA as fallback when
    /// one-click OS authorization is unavailable or canceled.
    pub ca_install_command: Option<String>,
    /// Independent Agents Window (`daemon.cjs`) hook state and staged fallback command.
    pub agents_window: AgentsWindowState,
    /// Native `grok` / `cursor-agent` CLI shell wrapper state.
    pub grok_cli: GrokCliState,
    /// Number of real `*.cursor.sh` requests observed by the current proxy session.
    pub observed_requests: i64,
    /// Unix timestamp (ms) of the latest observed `*.cursor.sh` request, if any.
    pub last_observed_at_ms: Option<i64>,
    /// Path of the latest observed `*.cursor.sh` request, if any.
    pub last_observed_path: Option<String>,
}

/// Live end-to-end diagnostic report from `harness.diagnose()`.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "diagnostic report maps independent boolean checks 1:1 across the JS boundary"
)]
pub struct TakeoverDiagnosticState {
    pub proxy_running: bool,
    pub proxy_url: Option<String>,
    pub settings_applied: bool,
    pub ca_state: CaState,
    pub backend_attached: bool,
    pub proxy_roundtrip_ok: bool,
    pub proxy_roundtrip_ms: Option<i64>,
    pub proxy_roundtrip_error: Option<String>,
    pub observed_requests: i64,
    pub last_observed_at_ms: Option<i64>,
    pub last_observed_path: Option<String>,
    pub agents_window_state: AgentsWindowPatchState,
}

impl From<HarnessTakeoverDiagnostic> for TakeoverDiagnosticState {
    fn from(value: HarnessTakeoverDiagnostic) -> Self {
        Self {
            proxy_running: value.proxy_running,
            proxy_url: value.proxy_url,
            settings_applied: value.settings_applied,
            ca_state: value.ca_state.into(),
            backend_attached: value.backend_attached,
            proxy_roundtrip_ok: value.proxy_roundtrip_ok,
            proxy_roundtrip_ms: value
                .proxy_roundtrip_ms
                .map(|ms| i64::try_from(ms).unwrap_or(i64::MAX)),
            proxy_roundtrip_error: value.proxy_roundtrip_error,
            observed_requests: i64::try_from(value.observed_requests).unwrap_or(i64::MAX),
            last_observed_at_ms: value.last_observed_at_ms,
            last_observed_path: value.last_observed_path,
            agents_window_state: value.agents_window_state.into(),
        }
    }
}

/// Cursor takeover: points Cursor at the local proxy, signs the certificates it
/// accepts, and signs it in to a local account.
///
/// Create one and keep it for the app's lifetime: it owns the proxy task.
#[class]
pub struct Harness {
    inner: Arc<CursorHarness>,
    backend: watch::Receiver<Option<String>>,
}

impl std::fmt::Debug for Harness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `CursorHarness` already redacts its own state; the backend address is a
        // small non-secret value and is what makes this object identifiable.
        f.debug_struct("Harness")
            .field("inner", &self.inner)
            .field("backend", &self.backend.borrow().clone())
            .finish()
    }
}

// A class: `new Harness()`, `await harness.status()`, `await harness.setEnabled(true)`.
#[class]
impl Harness {
    /// Restores the proxy port and the on/off intent of the previous run.
    pub fn new() -> Result<Self, HarnessError> {
        let paths = HarnessPaths::managed()?;
        #[cfg(feature = "cursor-capture")]
        let inner = CursorHarness::with_capture(
            paths,
            harness::ProxyCapture {
                recorder: cursor_capture::Recorder::new(shared_exchange_store()),
                enabled: shared_capture_enabled(),
            },
        );
        #[cfg(not(feature = "cursor-capture"))]
        let inner = CursorHarness::new(paths);
        Ok(Self {
            inner: Arc::new(inner),
            backend: backend_addr(),
        })
    }

    /// The current state. Also heals a takeover whose proxy went away.
    pub async fn status(this: Instance<Self>) -> Result<HarnessState, HarnessError> {
        let (harness, mut backend) =
            this.with(|harness| (Arc::clone(&harness.inner), harness.backend.clone()));
        let attachment = attach_backend(&harness, &mut backend).await;
        let mut status = harness.status().await;
        if let Err(error) = attachment {
            tracing::warn!(%error, "could not attach local backend while probing harness status");
            if status.proxy_url.is_some() {
                status.integration = HarnessIntegration::Degraded;
            }
        }
        Ok(status.into())
    }

    /// Runs an active end-to-end takeover self-check (local proxy listener,
    /// HTTPS MITM round-trip, backend attachment, CA trust, observed Cursor
    /// traffic, and Agents Window hook) without mutating Cursor settings.
    pub async fn diagnose(this: Instance<Self>) -> Result<TakeoverDiagnosticState, HarnessError> {
        let harness = this.with(|harness| Arc::clone(&harness.inner));
        Ok(harness.diagnose().await.into())
    }

    /// Turns takeover on or off. Enabling fails, without touching Cursor, when
    /// the CA is not trusted yet; check `ca` in the status first.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the switch maps 1:1 to a TSX boolean; an enum would only move the translation to the screen"
    )]
    pub async fn set_enabled(
        this: Instance<Self>,
        enabled: bool,
    ) -> Result<HarnessState, HarnessError> {
        let (harness, mut backend) =
            this.with(|harness| (Arc::clone(&harness.inner), harness.backend.clone()));
        if enabled {
            attach_backend(&harness, &mut backend).await?;
        }
        harness.set_takeover(enabled.into()).await.map(Into::into)
    }

    /// Connects the local service after it starts listening. Existing takeover
    /// starts routing locally and receives its local account at the same time.
    pub async fn set_backend_addr(this: Instance<Self>, addr: String) -> Result<(), HarnessError> {
        let addr = addr.parse().map_err(|error| {
            HarnessError::Config(format!("invalid local backend address: {error}"))
        })?;
        this.with(|harness| Arc::clone(&harness.inner))
            .set_backend_addr(addr, backend::provides)
            .await
    }

    /// Initializes the local CA when missing or invalid, triggers the platform
    /// trust authorization dialog, and returns the classified outcome together
    /// with the freshly probed harness state. Only called on an explicit user click.
    pub async fn install_ca_trust(
        this: Instance<Self>,
    ) -> Result<CaTrustInstallResult, HarnessError> {
        let harness = this.with(|harness| Arc::clone(&harness.inner));
        let worker = Arc::clone(&harness);
        let outcome = blocking(move || worker.install_ca_trust())
            .await
            .map_err(|error| {
                HarnessError::Process(format!("CA trust installation task failed: {error}"))
            })??;
        let status = harness.status().await;
        Ok(CaTrustInstallResult {
            outcome: outcome.into(),
            harness: status.into(),
        })
    }

    /// Remembers the port takeover should bind; `0` lets the OS pick and `null`
    /// clears the choice. Takes effect the next time takeover starts.
    pub async fn set_preferred_port(
        this: Instance<Self>,
        port: Option<u16>,
    ) -> Result<HarnessState, HarnessError> {
        this.with(|harness| Arc::clone(&harness.inner))
            .set_preferred_port(port)
            .await
            .map(Into::into)
    }

    /// Applies or removes the independent Agents Window (`daemon.cjs`) proxy hook.
    ///
    /// When direct writes hit OS permission restrictions, a verified helper script
    /// is staged under `<data_dir>/daemon-patch/` and returned via `agentsWindow`.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the switch maps 1:1 to a TSX boolean; an enum would only move the translation to the screen"
    )]
    pub async fn set_agents_window_enabled(
        this: Instance<Self>,
        enabled: bool,
    ) -> Result<HarnessState, HarnessError> {
        this.with(|harness| Arc::clone(&harness.inner))
            .set_agents_window(enabled.into())
            .await
            .map(Into::into)
    }

    /// Launches the staged Agents Window helper script in Terminal / OS elevation.
    pub async fn run_agents_window_command(
        this: Instance<Self>,
    ) -> Result<HarnessState, HarnessError> {
        this.with(|harness| Arc::clone(&harness.inner))
            .run_agents_window_command()
            .await
            .map(Into::into)
    }

    /// Opens macOS System Settings -> Privacy & Security -> App Management.
    pub async fn open_app_management_settings(this: Instance<Self>) -> Result<(), HarnessError> {
        this.with(|harness| Arc::clone(&harness.inner))
            .open_app_management_settings()
            .await
    }

    /// Installs or removes the managed shell wrapper for the native `grok` CLI.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the switch maps 1:1 to a TSX boolean; an enum would only move the translation to the screen"
    )]
    pub async fn set_grok_cli_enabled(
        this: Instance<Self>,
        enabled: bool,
    ) -> Result<HarnessState, HarnessError> {
        this.with(|harness| Arc::clone(&harness.inner))
            .set_grok_cli(enabled.into())
            .await
            .map(Into::into)
    }

    /// Saves the auxiliary call settings for the managed `grokk` CLI launcher
    /// and refreshes the installed launcher script when present.
    pub async fn set_grok_cli_settings(
        this: Instance<Self>,
        settings: GrokCliSettings,
    ) -> Result<HarnessState, HarnessError> {
        this.with(|harness| Arc::clone(&harness.inner))
            .set_grok_cli_settings(settings)
            .await
            .map(Into::into)
    }

    /// Drops the proxy a crashed run left in Cursor's settings. `true` when it
    /// removed something.
    pub async fn cleanup_stale_settings(this: Instance<Self>) -> Result<bool, HarnessError> {
        this.with(|harness| Arc::clone(&harness.inner))
            .cleanup_stale_settings()
            .await
    }

    /// Restores Cursor settings, cleans up any injected local account, stops the
    /// proxy, and drains open tunnels on app exit without changing the saved
    /// takeover preference.
    pub async fn shutdown(this: Instance<Self>) {
        this.with(|harness| Arc::clone(&harness.inner))
            .shutdown()
            .await;
    }

    /// Quits Cursor so a freshly written proxy setting applies at once. `false`
    /// when Cursor was not running.
    pub async fn quit_cursor() -> Result<bool, HarnessError> {
        harness::quit_cursor().await
    }

    /// Reports whether Cursor is currently running (`"running"`, `"stopped"`, or `"unknown"`).
    pub async fn cursor_app_state() -> String {
        harness::cursor_app_state().await
    }

    /// Whether outbound Cursor API traffic is being recorded.
    #[cfg(feature = "cursor-capture")]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "nsh class methods take Instance by value, same as the rest of this impl"
    )]
    pub fn capture_enabled(this: Instance<Self>) -> bool {
        this.with(|harness| harness.inner.capture_enabled())
    }

    /// Turns capture on or off and persists the choice. The running proxy
    /// picks up the new value without a restart.
    #[cfg(feature = "cursor-capture")]
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the switch maps 1:1 to a TSX boolean; an enum would only move the translation to the screen"
    )]
    pub async fn set_capture_enabled(
        this: Instance<Self>,
        enabled: bool,
    ) -> Result<(), HarnessError> {
        let harness = this.with(|harness| Arc::clone(&harness.inner));
        let _ = harness.set_capture_enabled(enabled).await?;
        Ok(())
    }

    /// The debug UI, on the same port as the local backend, when that backend
    /// is listening.
    #[cfg(feature = "cursor-capture")]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "nsh class methods take Instance by value, same as the rest of this impl"
    )]
    pub fn debugger_url(this: Instance<Self>) -> Option<String> {
        this.with(|harness| {
            harness
                .backend
                .borrow()
                .as_ref()
                .map(|addr| format!("http://{addr}{}/", cursor_capture::DEBUG_BASE_PATH))
        })
    }

    /// Drops every recorded exchange. Turning capture off does not do this.
    #[cfg(feature = "cursor-capture")]
    pub async fn clear_captures(this: Instance<Self>) -> Result<(), HarnessError> {
        drop(this);
        blocking(|| {
            shared_exchange_store().clear().map_err(|error| {
                HarnessError::Process(format!("cannot clear captured exchanges: {error}"))
            })
        })
        .await
        .map_err(|error| HarnessError::Process(format!("clear captures task failed: {error}")))?
    }
}

fn call_token_option(value: Option<i64>) -> Option<u64> {
    value.and_then(|value| u64::try_from(value).ok())
}

fn summary_usage(summary: &calls::LlmCallSummary) -> Option<model::Usage> {
    let parsed = summary
        .usage
        .as_ref()
        .and_then(|value| serde_json::from_value::<model::Usage>(value.clone()).ok());
    let input_tokens = parsed
        .and_then(|usage| usage.input_tokens)
        .or_else(|| call_token_option(summary.input_tokens));
    let output_tokens = parsed
        .and_then(|usage| usage.output_tokens)
        .or_else(|| call_token_option(summary.output_tokens));
    let total_tokens = parsed
        .and_then(|usage| usage.total_tokens)
        .or_else(|| call_token_option(summary.total_tokens));
    let cache_read_tokens = parsed
        .and_then(|usage| usage.cache_read_tokens)
        .or_else(|| call_token_option(summary.cache_read_tokens));
    let cache_write_tokens = parsed
        .and_then(|usage| usage.cache_write_tokens)
        .or_else(|| call_token_option(summary.cache_write_tokens));
    let reasoning_tokens = parsed
        .and_then(|usage| usage.reasoning_tokens)
        .or_else(|| call_token_option(summary.reasoning_tokens));
    let context_input_tokens = parsed.and_then(|usage| usage.context_input_tokens);
    if input_tokens.is_none()
        && output_tokens.is_none()
        && total_tokens.is_none()
        && cache_read_tokens.is_none()
        && cache_write_tokens.is_none()
        && reasoning_tokens.is_none()
        && context_input_tokens.is_none()
    {
        return None;
    }
    Some(model::Usage {
        input_tokens,
        context_input_tokens,
        output_tokens,
        total_tokens,
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens,
    })
}

/// What a stored call cost at its model's current prices.
fn call_cost(
    price: Option<&providers::ModelPrice>,
    summary: &calls::LlmCallSummary,
) -> Option<f64> {
    let price = price?;
    let usage = summary_usage(summary)?;
    price.cost_usd_for_usage(&usage, &summary.request_type, None)
}

/// The shared custom providers store, when it can be opened.
fn call_price_store() -> Option<providers::ProviderStore> {
    providers::shared_store().ok()
}

/// Fills every record's estimated cost from the prices its model carries now.
fn calls_with_costs(
    snapshot: calls::CallSnapshot,
    prices: Option<&providers::ProviderStore>,
) -> CallsSnapshot {
    CallsSnapshot {
        calls: snapshot
            .calls
            .into_iter()
            .map(|call| {
                let price = prices.and_then(|store| store.price(call.model_hash.as_deref()?));
                let cost = call_cost(price.as_ref(), &call);
                CallRecord::from_summary(call, cost)
            })
            .collect(),
        detailed: snapshot.detailed,
        storage: snapshot.storage.into(),
        degraded: snapshot.degraded,
    }
}

/// Magpie model-call records.
///
/// Create one and keep it for the app's lifetime: it shares the store with the
/// local loop.
#[class]
pub struct Calls {
    store: CallStore,
}

impl std::fmt::Debug for Calls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `CallStore` owns the SQLite pool; naming the wrapper keeps its Debug
        // independent of database connection state.
        f.debug_struct("Calls").field("store", &self.store).finish()
    }
}

#[class]
impl Calls {
    /// Opens the shared call store used by the local loop.
    pub fn new() -> Self {
        Self::default()
    }

    /// Newest calls, the detailed-mode setting, and storage counts.
    pub async fn snapshot(this: Instance<Self>) -> CallsSnapshot {
        let store = this.with(|calls| calls.store.clone());
        let prices = call_price_store();
        calls_with_costs(
            store.snapshot(calls::DEFAULT_LIST_LIMIT).await,
            prices.as_ref(),
        )
    }

    /// Lists up to `limit` newest calls (clamped to the store's retained limit).
    pub async fn list(this: Instance<Self>, limit: u32) -> CallsSnapshot {
        let store = this.with(|calls| calls.store.clone());
        let prices = call_price_store();
        let count = usize::try_from(limit).unwrap_or(calls::DEFAULT_LIST_LIMIT);
        calls_with_costs(store.snapshot(count).await, prices.as_ref())
    }

    /// Prompts the user for a destination JSON file and writes `content` atomically.
    /// Returns the chosen filename on success, or `null` when the user cancels.
    pub async fn export_json(
        this: Instance<Self>,
        suggested_name: String,
        content: String,
    ) -> Result<Option<String>, Error> {
        drop(this);
        let dialog = nsh_core::file_dialog::SaveDialog::new()
            .file_name(suggested_name)
            .filter(nsh_core::file_dialog::FileFilter::new("JSON", ["json"]));
        let picked = nsh_core::element::pick_save_path(dialog)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "native calls export save dialog could not show");
                Error::Runtime(format!("export save dialog failed: {error}"))
            })?;
        let Some(path) = picked else {
            return Ok(None);
        };
        let file_name = path.file_name().map_or_else(
            || path.to_string_lossy().into_owned(),
            |name| name.to_string_lossy().into_owned(),
        );
        blocking(move || crate::storage::write(&path, content.as_bytes()))
            .await
            .map_err(|error| Error::Runtime(format!("export write task failed: {error}")))??;
        Ok(Some(file_name))
    }

    /// Full call, or `null` after the record was deleted.
    pub async fn detail(
        this: Instance<Self>,
        call_id: String,
    ) -> Result<Option<CallDetail>, Error> {
        let store = this.with(|calls| calls.store.clone());
        let Some(call) = store.llm_call(&call_id).await? else {
            return Ok(None);
        };
        let request = store.llm_call_request(&call_id).await?;
        let chunks = store.llm_call_chunks(&call_id).await?;
        let prices = call_price_store();
        let price = prices
            .as_ref()
            .and_then(|store| store.price(call.model_hash.as_deref()?));
        Ok(Some(CallDetail {
            call: {
                let cost = call_cost(price.as_ref(), &call);
                CallRecord::from_summary(call, cost)
            },
            request: request.map(Into::into),
            chunks: chunks.into_iter().map(Into::into).collect(),
        }))
    }

    /// Turns detailed recording on or off for later calls.
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "the toggle maps 1:1 to a TSX boolean, so the boundary takes the same bool the UI binds to"
    )]
    pub async fn set_detailed(
        this: Instance<Self>,
        detailed: bool,
    ) -> Result<CallsSnapshot, Error> {
        let store = this.with(|calls| calls.store.clone());
        let storage = if detailed {
            PayloadStorage::Detailed
        } else {
            PayloadStorage::Metrics
        };
        store.set_detailed_logging(storage).await?;
        let prices = call_price_store();
        Ok(calls_with_costs(
            store.snapshot(calls::DEFAULT_LIST_LIMIT).await,
            prices.as_ref(),
        ))
    }

    /// Deletes stored request and response payloads, keeping summaries.
    pub async fn clear_details(this: Instance<Self>) -> Result<CallsSnapshot, Error> {
        let prices = call_price_store();
        let snapshot = this
            .with(|calls| calls.store.clone())
            .clear_details()
            .await?;
        Ok(calls_with_costs(snapshot, prices.as_ref()))
    }

    /// Deletes every recorded call.
    pub async fn clear_all(this: Instance<Self>) -> Result<CallsSnapshot, Error> {
        let prices = call_price_store();
        let snapshot = this.with(|calls| calls.store.clone()).clear_all().await?;
        Ok(calls_with_costs(snapshot, prices.as_ref()))
    }

    /// Usage totals and a filled token series for the selected range.
    ///
    /// An unreadable store returns zeros and an empty series; the calls
    /// snapshot then reports `degraded`.
    pub async fn overview(
        this: Instance<Self>,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Vec<String>,
        bucket_ms: Option<i64>,
    ) -> Overview {
        this.with(|calls| calls.store.clone())
            .overview(start_ms, end_ms, &model_hashes, bucket_ms)
            .await
    }
}

impl Default for Calls {
    /// The store is process-wide, so `Default` and `new` are the same operation.
    fn default() -> Self {
        Self {
            store: shared_call_store(),
        }
    }
}

struct BackendWatch {
    sender: watch::Sender<Option<String>>,
    state: Mutex<BackendState>,
    /// Kept alive for as long as the process runs: the backend owns the axum
    /// task Cursor talks to, so dropping it would close the port.
    backend: OnceLock<Backend>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BackendState {
    Idle,
    Starting,
    Running,
}

fn backend_watch() -> &'static Arc<BackendWatch> {
    BACKEND.get_or_init(|| {
        let (sender, _) = watch::channel(None);
        Arc::new(BackendWatch {
            sender,
            state: Mutex::new(BackendState::Idle),
            backend: OnceLock::new(),
        })
    })
}

fn backend_state(watch: &BackendWatch) -> parking_lot::MutexGuard<'_, BackendState> {
    watch.state.lock()
}

fn backend_addr() -> watch::Receiver<Option<String>> {
    backend_watch().sender.subscribe()
}

fn start_backend(providers: providers::ProviderStore) {
    start_backend_on(
        Arc::clone(backend_watch()),
        Backend::start(
            providers,
            shared_call_store(),
            #[cfg(feature = "cursor-capture")]
            Some(shared_exchange_store()),
        ),
    );
}

fn start_backend_on(
    watch: Arc<BackendWatch>,
    start: impl std::future::Future<Output = Result<Backend>> + Send + 'static,
) {
    // Synchronous members run on the engine thread; an async member retries later.
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        tracing::debug!("the local loop backend waits for a runtime");
        return;
    };
    {
        let mut state = backend_state(&watch);
        if *state != BackendState::Idle {
            return;
        }
        *state = BackendState::Starting;
    }
    let starting = runtime.spawn(start);
    runtime.spawn(async move {
        match starting.await {
            Ok(Ok(backend)) => {
                let addr = backend.addr().to_string();
                *backend_state(&watch) = BackendState::Running;
                watch.sender.send_replace(Some(addr));
                if watch.backend.set(backend).is_err() {
                    tracing::error!("the local loop backend started twice");
                }
            }
            Ok(Err(error)) => {
                *backend_state(&watch) = BackendState::Idle;
                watch.sender.send_replace(None);
                tracing::error!(%error, "cannot start the local loop backend");
            }
            Err(error) => {
                *backend_state(&watch) = BackendState::Idle;
                watch.sender.send_replace(None);
                tracing::error!(%error, "local loop backend startup task failed");
            }
        }
    });
}

async fn attach_backend(
    harness: &CursorHarness,
    backend: &mut watch::Receiver<Option<String>>,
) -> std::result::Result<(), HarnessError> {
    if backend.borrow().is_none()
        && let Ok(provider_store) = providers::shared_store()
    {
        start_backend(provider_store);
    }
    if backend.borrow().is_none() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), backend.changed()).await;
    }
    // Bind the address before the branch so the `watch::Ref` is released here
    // and does not stay borrowed across `set_backend_addr`'s await.
    let addr = backend.borrow().clone();
    if let Some(addr) = addr {
        let addr = addr.parse().map_err(|error| {
            HarnessError::Config(format!("invalid local backend address: {error}"))
        })?;
        harness.set_backend_addr(addr, backend::provides).await?;
    }
    Ok(())
}

static CALL_STORE: OnceLock<CallStore> = OnceLock::new();
static BACKEND: OnceLock<Arc<BackendWatch>> = OnceLock::new();
#[cfg(feature = "cursor-capture")]
static EXCHANGE_STORE: OnceLock<cursor_capture::ExchangeStore> = OnceLock::new();
#[cfg(feature = "cursor-capture")]
static CAPTURE_ENABLED: OnceLock<Arc<std::sync::atomic::AtomicBool>> = OnceLock::new();

pub(crate) fn shared_call_store() -> CallStore {
    if let Some(store) = CALL_STORE.get() {
        return store.clone();
    }
    let store = CallStore::at(crate::storage::data_dir().map_or_else(
        |error| {
            tracing::error!(%error, "cannot open LLM call records");
            std::env::temp_dir().join("cursor-byok-calls.db")
        },
        |dir| dir.join("calls.db"),
    ));
    CALL_STORE.get_or_init(|| store.clone()).clone()
}

/// The process-wide capture store. Production uses the same SQLite file as the
/// standalone `cursor-capture` CLI (`cursor-proxy-debugger.db` under the app
/// data directory), opening it lazily on first capture or debug-UI access so
/// `Harness::new()` and `start_backend()` never block UI startup or tokio
/// worker threads. If opening fails on first use, it degrades to the
/// in-memory window instead of failing startup.
#[cfg(feature = "cursor-capture")]
fn shared_exchange_store() -> cursor_capture::ExchangeStore {
    EXCHANGE_STORE
        .get_or_init(|| {
            let path = crate::storage::data_dir().map_or_else(
                |error| {
                    tracing::error!(%error, "cannot resolve the cursor-capture database path");
                    std::env::temp_dir().join("cursor-proxy-debugger.db")
                },
                |dir| dir.join("cursor-proxy-debugger.db"),
            );
            cursor_capture::ExchangeStore::persistent_lazy(&path, 200)
        })
        .clone()
}

/// The process-wide capture switch, shared with the running MITM proxy.
/// Initialized to `false` until [`Harness::new`] (or [`Harness::set_capture_enabled`])
/// writes the value from `harness.json`.
#[cfg(feature = "cursor-capture")]
fn shared_capture_enabled() -> Arc<std::sync::atomic::AtomicBool> {
    Arc::clone(CAPTURE_ENABLED.get_or_init(|| Arc::new(std::sync::atomic::AtomicBool::new(false))))
}

#[cfg(test)]
mod backend_lifecycle_tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use parking_lot::Mutex;
    use tokio::sync::{Notify, watch};

    use super::{BackendState, backend_state, start_backend_on};
    use crate::{Result, backend::Backend};

    fn isolated_watch() -> Arc<super::BackendWatch> {
        let (sender, _) = watch::channel(None);
        Arc::new(super::BackendWatch {
            sender,
            state: Mutex::new(BackendState::Idle),
            backend: std::sync::OnceLock::new(),
        })
    }

    async fn wait_for_state(watch: &super::BackendWatch, expected: BackendState) {
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if *backend_state(watch) == expected {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("backend did not reach {expected:?}"));
    }

    async fn wait_for_attempts(attempts: &AtomicUsize) {
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while attempts.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("backend startup future was not polled");
    }

    #[test]
    fn startup_outside_a_runtime_stays_idle() {
        let watch = isolated_watch();
        let started = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::clone(&started);
        start_backend_on(Arc::clone(&watch), async move {
            attempts.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<Result<Backend>>().await
        });
        assert_eq!(started.load(Ordering::SeqCst), 0);
        assert_eq!(*backend_state(&watch), BackendState::Idle);
    }

    #[tokio::test]
    async fn concurrent_calls_start_only_once() {
        let watch = isolated_watch();
        let release = Arc::new(Notify::new());
        let attempts = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let release = Arc::clone(&release);
            let attempts = Arc::clone(&attempts);
            start_backend_on(Arc::clone(&watch), async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                release.notified().await;
                std::future::pending::<Result<Backend>>().await
            });
        }
        wait_for_state(&watch, BackendState::Starting).await;
        wait_for_attempts(&attempts).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(*watch.sender.borrow(), None);
    }

    #[tokio::test]
    async fn startup_failure_wakes_waiters_and_allows_a_retry() {
        let watch = isolated_watch();
        let mut receiver = watch.sender.subscribe();
        start_backend_on(Arc::clone(&watch), async {
            Err(crate::Error::Protocol("injected startup failure".into()))
        });
        tokio::time::timeout(std::time::Duration::from_secs(1), receiver.changed())
            .await
            .expect("startup failure must wake the status waiter")
            .unwrap();
        assert_eq!(*receiver.borrow(), None);
        assert_eq!(*backend_state(&watch), BackendState::Idle);

        let attempts = Arc::new(AtomicUsize::new(0));
        let retried = Arc::clone(&attempts);
        start_backend_on(Arc::clone(&watch), async move {
            retried.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<Result<Backend>>().await
        });
        wait_for_state(&watch, BackendState::Starting).await;
        wait_for_attempts(&attempts).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn startup_panic_also_allows_a_retry() {
        let watch = isolated_watch();
        start_backend_on(Arc::clone(&watch), async {
            panic!("injected startup panic");
        });
        wait_for_state(&watch, BackendState::Idle).await;
        start_backend_on(
            Arc::clone(&watch),
            std::future::pending::<Result<Backend>>(),
        );
        wait_for_state(&watch, BackendState::Starting).await;
    }
}

#[cfg(test)]
mod harness_bindings_tests {
    use nsh_core::element::{Class, MemberKind};

    use super::Harness;

    const CAPTURE_METHODS: [&str; 4] = [
        "captureEnabled",
        "setCaptureEnabled",
        "debuggerUrl",
        "clearCaptures",
    ];

    #[test]
    fn harness_capture_bindings_match_feature_as_instance_methods() {
        let members = <Harness as Class>::DEF.members;
        for name in CAPTURE_METHODS {
            let found = members.iter().find(|member| member.name == name);
            if cfg!(feature = "cursor-capture") {
                let member = found.unwrap_or_else(|| {
                    panic!("{name} must be generated on Harness when cursor-capture is enabled")
                });
                assert_eq!(
                    member.kind,
                    MemberKind::Method,
                    "{name} must be an instance method on Harness, not {:?}",
                    member.kind
                );
            } else {
                assert!(
                    found.is_none(),
                    "{name} must be absent from Harness when cursor-capture is disabled"
                );
            }
        }
    }
}

#[cfg(test)]
mod call_cost_tests {
    use super::call_cost;
    use crate::{
        calls::{CallStatus, LlmCallSummary},
        model::Usage,
        providers::ModelPrice,
    };

    fn empty_summary(request_type: &str) -> LlmCallSummary {
        LlmCallSummary {
            call_id: "call-1".into(),
            run_id: "run-1".into(),
            conversation_id: "conv-1".into(),
            provider_call_index: 0,
            model_hash: Some("custom:p/m".into()),
            provider_type: "custom".into(),
            provider_url: "custom://p".into(),
            request_type: request_type.into(),
            request_url: "custom://p".into(),
            model_id: "m".into(),
            display_name: "M".into(),
            reasoning_effort: None,
            fast: false,
            status: CallStatus::Running,
            finish_reason: None,
            created_at_ms: 0,
            request_started_at_ms: None,
            response_headers_at_ms: None,
            first_event_at_ms: None,
            first_text_at_ms: None,
            first_valid_response_at_ms: None,
            finished_at_ms: None,
            queue_ms: None,
            response_headers_ms: None,
            ttft_ms: None,
            ttfr_ms: None,
            duration_ms: None,
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            usage: None,
            estimated_cost_usd: None,
            message_count: 1,
            tool_count: 0,
            request_bytes: None,
            response_bytes: 0,
            response_chunk_count: 0,
            http_status: None,
            error_kind: None,
            error_message: None,
            detailed: false,
            request_truncated: false,
            response_truncated: false,
        }
    }

    #[test]
    fn usage_less_call_returns_none_instead_of_zero() {
        let price = ModelPrice {
            input: 10.0,
            output: 20.0,
            cache_read: 1.0,
            cache_write: 5.0,
            cache_write_1h: None,
            tiers: Vec::new(),
        };
        let running = empty_summary("custom");
        assert_eq!(
            call_cost(Some(&price), &running),
            None,
            "usage-less call must return None rather than Some(0.0)"
        );

        let mut error_with_empty_usage = empty_summary("custom");
        error_with_empty_usage.status = CallStatus::Error;
        error_with_empty_usage.usage = Some(serde_json::json!({}));
        assert_eq!(
            call_cost(Some(&price), &error_with_empty_usage),
            None,
            "error call with empty usage JSON must return None"
        );
    }

    #[test]
    fn openai_fallback_cost_subtracts_cached_tokens_without_double_counting() {
        let price = ModelPrice {
            input: 10.0,
            output: 20.0,
            cache_read: 1.0,
            cache_write: 0.0,
            cache_write_1h: None,
            tiers: Vec::new(),
        };
        let mut summary = empty_summary("custom");
        summary.status = CallStatus::Completed;
        summary.input_tokens = Some(1_000);
        summary.cache_read_tokens = Some(800);
        summary.output_tokens = Some(0);
        // 200 fresh @ $10/M ($0.002) + 800 cache read @ $1/M ($0.0008) = $0.0028.
        let cost = call_cost(Some(&price), &summary).expect("fallback cost computed");
        assert!(
            (cost - 0.0028).abs() < 1e-12,
            "expected $0.0028 (200 fresh + 800 cache read), got {cost}"
        );
    }

    #[test]
    fn anthropic_fallback_cost_uses_usage_json_context_input_tokens() {
        let price = ModelPrice {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
            cache_write_1h: None,
            tiers: Vec::new(),
        };
        let usage = Usage::new(Some(50_000), Some(1_000), Some(66_000))
            .with_context_input(Some(65_000))
            .with_cache_read(Some(10_000))
            .with_cache_write(Some(5_000));
        let mut summary = empty_summary("custom");
        summary.status = CallStatus::Completed;
        summary.input_tokens = Some(50_000);
        summary.output_tokens = Some(1_000);
        summary.cache_read_tokens = Some(10_000);
        summary.cache_write_tokens = Some(5_000);
        summary.usage = Some(serde_json::to_value(usage).unwrap());
        // 50k @ $3 ($0.15) + 1k @ $15 ($0.015) + 10k @ $0.3 ($0.003) + 5k @ $3.75 ($0.01875) = $0.18675.
        let cost = call_cost(Some(&price), &summary).expect("fallback cost computed");
        assert!(
            (cost - 0.18675).abs() < 1e-12,
            "expected $0.18675 for Anthropic exclusive usage, got {cost}"
        );
    }
}
