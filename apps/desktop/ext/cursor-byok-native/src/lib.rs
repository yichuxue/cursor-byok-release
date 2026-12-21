mod calls;
mod cursor_app;
mod export;
mod external_api;
mod limits;
mod model_test;
mod overview;
mod pricing;
mod remote_ssh;
mod runtime;
#[cfg(test)]
mod tests;

use std::{path::PathBuf, sync::Arc};

pub use calls::{CallAttempt, CallPage, CallQuery, CallRow};
pub use export::{CallExportDialog, CallExportResult};
pub use external_api::ExternalApiState;
pub use limits::ModelLimits;
pub use model_test::{ModelTestMetrics, ModelTestReceipt};
use nsh_core::prelude::*;
use overview::Usage;
pub use pricing::{ModelPricing, ModelPricingSnapshot};
pub use remote_ssh::{RemoteSshHost, RemoteSshRemoveResult};
use runtime::{DataDirectory, Runtime};

#[derive(JsObject)]
pub struct DesktopBuild {
    pub id: Option<String>,
    pub version: Option<String>,
    pub build: Option<u64>,
    pub development: Option<bool>,
}

#[cfg(target_os = "macos")]
fn canonicalize_prefix(path: &std::path::Path) -> Option<PathBuf> {
    let mut suffix = Vec::new();
    let mut current = path;
    loop {
        match current.canonicalize() {
            Ok(mut base) => {
                for component in suffix.into_iter().rev() {
                    base.push(component);
                }
                return Some(base);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let name = current.file_name()?;
                suffix.push(name.to_os_string());
                current = current.parent()?;
            }
            Err(_) => return None,
        }
    }
}

#[cfg(target_os = "macos")]
fn same_macos_support_dir(host: &std::path::Path, home: &std::path::Path, id: &str) -> bool {
    use std::path::Component;

    if !home.is_absolute()
        || !host.is_absolute()
        || id.is_empty()
        || home
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || host
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return false;
    }
    let expected_parent = home.join("Library/Application Support");
    let expected = expected_parent.join(id);
    if host == expected {
        return true;
    }
    if host.file_name() != Some(std::ffi::OsStr::new(id))
        || host
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return false;
    }
    let Some(host_parent) = host.parent() else {
        return false;
    };
    matches!(
        (canonicalize_prefix(host_parent), canonicalize_prefix(&expected_parent)),
        (Some(actual), Some(target)) if actual == target
    )
}

impl DesktopBuild {
    fn data_directory(&self, host: Option<PathBuf>, home: Option<PathBuf>) -> DataDirectory {
        let Some(host) = host else {
            return DataDirectory::Unavailable;
        };
        if self.development == Some(true) {
            return DataDirectory::local(host);
        }
        if self.development != Some(false)
            || self
                .version
                .as_ref()
                .is_none_or(|value| value.trim().is_empty())
            || self.build.is_none_or(|value| value == 0)
        {
            return DataDirectory::Unavailable;
        }
        let id = self.id.as_deref().unwrap_or_default();
        #[cfg(target_os = "macos")]
        if !home.is_some_and(|home| same_macos_support_dir(&host, &home, id)) {
            return DataDirectory::Unavailable;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = home;
        match id {
            "dev.cursorbyok.desktop" => DataDirectory::Installed,
            #[cfg(target_os = "macos")]
            "dev.cursorbyok.desktop.preview" => DataDirectory::local(host),
            _ => DataDirectory::Unavailable,
        }
    }
}

#[derive(JsObject)]
pub struct ChannelDraft {
    pub id: String,
    pub revision: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub api_key: String,
    pub use_full_url: bool,
}

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct DiscoveredModel {
    pub id: String,
    pub context_window_tokens: Option<i64>,
    pub max_input_tokens: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub image_input: Option<bool>,
}

impl From<cursor_server::control::DiscoveredModel> for DiscoveredModel {
    fn from(model: cursor_server::control::DiscoveredModel) -> Self {
        let tokens = |value| i64::try_from(value).ok();
        Self {
            id: model.id,
            context_window_tokens: model.context_window_tokens.and_then(tokens),
            max_input_tokens: model.max_input_tokens.and_then(tokens),
            max_output_tokens: model.max_output_tokens.and_then(tokens),
            image_input: model.image_input,
        }
    }
}

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct ChannelModel {
    pub id: String,
    pub model: String,
    pub selected: bool,
}

#[derive(JsObject)]
pub struct ChannelRow {
    pub id: String,
    pub revision: String,
    pub has_enabled_grant: bool,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub use_full_url: bool,
    pub models: Vec<ChannelModel>,
    pub default_model: String,
}

#[derive(JsObject)]
pub struct ModelContextHint {
    pub model: String,
    pub context_window_tokens: i64,
}

#[derive(JsObject)]
pub struct ModelRow {
    pub id: String,
    pub channel_id: String,
    pub name: String,
    pub model: String,
    pub protocol: String,
    pub origin: String,
    pub test_version: String,
    pub context_window_tokens: Option<i32>,
    pub is_default: bool,
}

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct CursorProxyState {
    pub ca_state: String,
    pub settings_applied: bool,
    pub proxy_url: Option<String>,
    pub ca_install_command: Option<String>,
}

impl From<cursor_server::local_app::CursorHarnessStatus> for CursorProxyState {
    fn from(status: cursor_server::local_app::CursorHarnessStatus) -> Self {
        use cursor_server::local_app::CaState;

        let ca_install_command = match status.ca {
            CaState::Untrusted => status.ca_install_command,
            CaState::Missing | CaState::Ready | CaState::Invalid => None,
        };
        let ca_state = match status.ca {
            CaState::Missing => "missing",
            CaState::Untrusted => "untrusted",
            CaState::Ready => "ready",
            CaState::Invalid => "invalid",
        }
        .into();
        Self {
            ca_state,
            settings_applied: status.settings_applied,
            proxy_url: status.proxy_url,
            ca_install_command,
        }
    }
}

#[derive(JsObject)]
pub struct Snapshot {
    pub cursor_enabled: bool,
    pub editor_inference_observed: bool,
    pub editor_unsupported_mode: bool,
    pub default_context_window: String,
    pub cursor_proxy: CursorProxyState,
    pub external_api: ExternalApiState,
    pub channels: Vec<ChannelRow>,
    pub models: Vec<ModelRow>,
    pub call_count: i64,
    pub trace_count: i64,
}

#[native_module("cursor-byok/native")]
fn native(registry: &mut Registry) {
    registry.class::<Gateway>();
}

#[class]
#[doc = "In-process desktop gateway for models, calls, settings, Cursor proxy takeover and external API."]
pub struct Gateway {
    runtime: Arc<Runtime>,
}

async fn run<Output: Send + 'static, Task>(
    this: Instance<Gateway>,
    operation: impl FnOnce(Arc<Runtime>) -> Task,
) -> Result<Output, String>
where
    Task: Future<Output = Result<Output, String>> + Send + 'static,
{
    let runtime = this.with(|gateway| gateway.runtime.clone());
    background(operation(runtime))
        .await
        .map_err(|_| "gateway task failed".to_owned())?
}

#[class]
impl Gateway {
    #[doc = "Creates a gateway from desktop build metadata. Invalid or incomplete metadata disables database access."]
    pub fn new(build: DesktopBuild) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let data_dir = build.data_directory(nsh_core::data_dir(), home);
        let version = build.version.unwrap_or_else(|| "0.0.0".into());
        #[cfg(not(test))]
        let runtime = Arc::new(Runtime::new(data_dir, version));
        #[cfg(test)]
        let runtime = {
            let mut runtime = Runtime::new(data_dir, version);
            if let Some(credentials) = engine_context::<cursor_server::store::Credentials>() {
                runtime = runtime.with_credentials((*credentials).clone());
            }
            let runtime = Arc::new(runtime);
            if let Some(slot) = engine_context::<std::sync::OnceLock<Arc<Runtime>>>() {
                let _ = slot.set(runtime.clone());
            }
            runtime
        };
        Self { runtime }
    }

    #[doc = "Subscribes after start to gateway changes and the current Cursor process state. The returned handle stops both callbacks."]
    pub fn on_change(
        &self,
        listener: Callback,
        #[args(state)] cursor_state: Callback<String>,
        cx: CallCx<'_>,
    ) -> Stop {
        let Some((mut changes, cancel)) = self.runtime.subscribe() else {
            return Stop::new(|| {});
        };
        let mut states = self.runtime.cursor_states();
        states.mark_changed();
        let stop = cancel.clone();
        cx.start(async move {
            spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break,
                        changed = changes.changed() => match changed {
                            Ok(()) => listener.post(()),
                            Err(_) => break,
                        },
                        changed = states.changed() => match changed {
                            Ok(()) => cursor_state.post((*states.borrow_and_update()).into()),
                            Err(_) => break,
                        },
                    }
                }
            });
        });
        Stop::new(move || stop.cancel())
    }

    #[doc = "Initializes the local gateway. Call before using data operations; resumes Cursor observation when it is enabled."]
    pub async fn start(this: Instance<Self>) -> Result<(), String> {
        let enabled = run(this.clone(), |runtime| async move { runtime.start().await }).await?;
        if enabled && let Some(observer) = cursor_app::Observer::start().await {
            run(this, |runtime| async move {
                runtime.resume_cursor_observer(observer).await
            })
            .await?;
        }
        Ok(())
    }

    #[doc = "Returns the current gateway snapshot. The snapshot excludes conversation and model response bodies."]
    pub async fn snapshot(this: Instance<Self>) -> Result<Snapshot, String> {
        run(this, |runtime| async move { runtime.snapshot().await }).await
    }

    #[doc = "Generates or regenerates the local CA certificate used by the Cursor HTTPS proxy."]
    pub async fn initialize_ca(this: Instance<Self>) -> Result<(), String> {
        let enabled = run(this.clone(), |runtime| async move {
            runtime.initialize_ca().await
        })
        .await?;
        if enabled && let Some(observer) = cursor_app::Observer::start().await {
            run(this, |runtime| async move {
                runtime.resume_cursor_observer(observer).await
            })
            .await?;
        }
        Ok(())
    }

    #[doc = "Lists concrete SSH hosts from ~/.ssh/config along with their managed Cursor BYOK RemoteForward and SetEnv LC_CURSOR_BYOK status."]
    pub async fn remote_ssh_hosts(this: Instance<Self>) -> Result<Vec<RemoteSshHost>, String> {
        run(
            this,
            |runtime| async move { runtime.remote_ssh_hosts().await },
        )
        .await
    }

    #[doc = "Probes remote sshd AcceptEnv LC_* support, installs an isolated per-client CA bundle and conditional shell profile gated by LC_CURSOR_BYOK on the remote host, and writes RemoteForward plus SetEnv LC_CURSOR_BYOK to ~/.ssh/config."]
    pub async fn configure_remote_ssh(
        this: Instance<Self>,
        alias: String,
    ) -> Result<RemoteSshHost, String> {
        run(this, |runtime| async move {
            runtime.configure_remote_ssh(alias).await
        })
        .await
    }

    #[doc = "Removes this client's managed RemoteForward and SetEnv LC_CURSOR_BYOK block from ~/.ssh/config and cleans up only this client's remote CA/profile artifacts when reachable, preserving other clients on shared accounts."]
    pub async fn remove_remote_ssh(
        this: Instance<Self>,
        alias: String,
    ) -> Result<RemoteSshRemoveResult, String> {
        run(this, |runtime| async move {
            runtime.remove_remote_ssh(alias).await
        })
        .await
    }

    #[doc = "Configures, starts or stops the persistent loopback external API listener."]
    pub async fn configure_external_api(
        this: Instance<Self>,
        enabled: bool,
        port: i64,
        api_key: String,
    ) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime.configure_external_api(enabled, port, api_key).await
        })
        .await
    }

    #[doc = "Reads a filtered page of call metadata. Call bodies and credentials are not returned."]
    pub async fn call_page(this: Instance<Self>, query: CallQuery) -> Result<CallPage, String> {
        run(
            this,
            |runtime| async move { runtime.call_page(query).await },
        )
        .await
    }

    #[doc = "Reads attempts for the exact call ID. Attempt records contain metadata and usage, not request or response bodies."]
    pub async fn call_attempts(
        this: Instance<Self>,
        call_id: String,
    ) -> Result<Vec<CallAttempt>, String> {
        run(this, |runtime| async move {
            runtime.call_attempts(call_id).await
        })
        .await
    }

    #[doc = "Exports matching call metadata through a native save dialog. Canceling the dialog returns a canceled result without exporting."]
    pub async fn export_calls(
        this: Instance<Self>,
        query: CallQuery,
        dialog: CallExportDialog,
    ) -> Result<CallExportResult, String> {
        let exporting = this.with(|gateway| gateway.runtime.start_export())?;
        let path = nsh_core::element::pick_save_path(
            nsh_core::file_dialog::SaveDialog::new()
                .file_name("cursor-byok-calls.json")
                .filter(nsh_core::file_dialog::FileFilter::new("JSON", ["json"]))
                .title(dialog.title)
                .button_label(dialog.save_label),
        );
        let Some((path, exporting)) = exporting.save_dialog_path(path).await? else {
            return Ok(CallExportResult::cancelled());
        };
        run(this, move |runtime| async move {
            runtime.export_calls_to(query, path, exporting).await
        })
        .await
    }

    #[doc = "Cancels the active call export. It is a no-op when no export is running."]
    pub async fn cancel_export(this: Instance<Self>) -> Result<(), String> {
        this.with(|gateway| gateway.runtime.cancel_export());
        Ok(())
    }

    #[doc = "Starts a usage overview query for the time range and model IDs, keyed by a monotonically increasing request ID."]
    pub fn overview(
        this: Instance<Self>,
        start_ms: i64,
        end_ms: i64,
        model_ids: Vec<String>,
        request_id: String,
    ) -> Result<Later<Usage>, String> {
        overview::validate_range(start_ms, end_ms)?;
        let active = this.with(|gateway| gateway.runtime.start_overview(&request_id))?;
        Ok(Later::new(run(this, move |runtime| async move {
            active
                .run(runtime.overview(start_ms, end_ms, model_ids))
                .await
        })))
    }

    #[doc = "Cancels the overview query with this request ID. A stale ID does not cancel a newer query."]
    pub fn cancel_overview(&self, request_id: String) -> Later<()> {
        let result = self.runtime.cancel_overview(&request_id);
        Later::new(async move { result })
    }

    #[doc = "Reads the saved API key for one channel on demand for the channel editor form."]
    pub async fn channel_api_key(
        this: Instance<Self>,
        id: String,
    ) -> Result<Option<String>, String> {
        run(
            this,
            |runtime| async move { runtime.channel_api_key(id).await },
        )
        .await
    }

    #[doc = "Queries the draft destination for model IDs and declared capabilities without testing models or saving limits. Limited to 20 seconds."]
    pub async fn discover_channel(
        this: Instance<Self>,
        draft: ChannelDraft,
    ) -> Result<Vec<DiscoveredModel>, String> {
        run(this, |runtime| async move {
            runtime.discover_channel(draft).await
        })
        .await
    }

    #[doc = "Saves a channel draft, its selected models, and optional discovered context windows. Saved keys are excluded from snapshots and read on demand via channel_api_key."]
    pub async fn save_channel(
        this: Instance<Self>,
        draft: ChannelDraft,
        models: Vec<String>,
        declared_contexts: Vec<ModelContextHint>,
    ) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime
                .save_channel_with_contexts(draft, models, declared_contexts)
                .await
        })
        .await
    }

    #[doc = "Deletes a channel, its models, and its unreferenced credentials while preserving historical call records."]
    pub async fn delete_channel(
        this: Instance<Self>,
        id: String,
        revision: String,
    ) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime.delete_channel(id, revision).await
        })
        .await
    }

    #[doc = "Deletes a single model and reconciles the default model while preserving historical call records. Removes the parent channel if no models remain."]
    pub async fn delete_model(
        this: Instance<Self>,
        id: String,
        revision: Option<String>,
    ) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime.delete_model(id, revision).await
        })
        .await
    }

    #[doc = "Updates the global default context window preset used for models without a custom override."]
    pub async fn set_default_context_window(
        this: Instance<Self>,
        preset: String,
    ) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime.set_default_context_window(preset).await
        })
        .await
    }

    #[doc = "Selects a model by its stable ID as the default for new calls."]
    pub async fn set_default(this: Instance<Self>, id: String) -> Result<(), String> {
        run(this, |runtime| async move { runtime.set_default(id).await }).await
    }

    #[doc = "Reads the configured global token prices. Prices are rates, not a provider billing statement."]
    pub async fn global_pricing(this: Instance<Self>) -> Result<ModelPricing, String> {
        run(
            this,
            |runtime| async move { runtime.global_pricing().await },
        )
        .await
    }

    #[doc = "Validates and saves the global token prices used for local cost estimates."]
    pub async fn set_global_pricing(
        this: Instance<Self>,
        pricing: ModelPricing,
    ) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime.set_global_pricing(pricing).await
        })
        .await
    }

    #[doc = "Reads context window and output limits for a model configuration version. Unset limits are empty strings."]
    pub async fn model_limits(
        this: Instance<Self>,
        id: String,
        version: String,
    ) -> Result<ModelLimits, String> {
        run(this, |runtime| async move {
            runtime.model_limits(&id, &version).await
        })
        .await
    }

    #[doc = "Validates and saves model token limits for the matching configuration version. Empty values clear limits."]
    pub async fn set_model_limits(
        this: Instance<Self>,
        id: String,
        version: String,
        limits: ModelLimits,
    ) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime.set_model_limits(&id, &version, limits).await
        })
        .await
    }

    #[doc = "Reads a model's price override and the inherited global prices."]
    pub async fn model_pricing(
        this: Instance<Self>,
        id: String,
    ) -> Result<ModelPricingSnapshot, String> {
        run(
            this,
            |runtime| async move { runtime.model_pricing(&id).await },
        )
        .await
    }

    #[doc = "Sets or clears a model price override. Custom rates are validated before saving."]
    pub async fn set_model_pricing(
        this: Instance<Self>,
        id: String,
        pricing: ModelPricing,
    ) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime.set_model_pricing(&id, pricing).await
        })
        .await
    }

    #[doc = "Enables or disables Cursor integration. The gateway must be started first."]
    pub async fn set_cursor_enabled(this: Instance<Self>, enabled: bool) -> Result<(), String> {
        let observer = if enabled {
            if !this.with(|gateway| gateway.runtime.is_started()) {
                return Err("gateway not started".into());
            }
            cursor_app::Observer::start().await
        } else {
            None
        };
        run(this, |runtime| async move {
            runtime.set_cursor_enabled(enabled, observer).await
        })
        .await
    }

    #[doc = "Runs a text test for the model identified by its stable ID."]
    pub async fn test_model(
        this: Instance<Self>,
        model: ModelRow,
    ) -> Result<ModelTestReceipt, String> {
        run(this, |runtime| runtime.test_model(&model)).await
    }

    #[doc = "Cancels one active model test by model ID, or all active model tests when omitted. It is a no-op when no matching test is running."]
    pub async fn cancel_test(this: Instance<Self>, model_id: Option<String>) -> Result<(), String> {
        this.with(|gateway| match model_id.as_deref().map(str::trim) {
            Some(id) if !id.is_empty() => gateway.runtime.cancel_model_test(id),
            _ => gateway.runtime.cancel_test(),
        });
        Ok(())
    }

    #[doc = "Shuts down the gateway and closes its database. The instance cannot be restarted afterward."]
    pub async fn shutdown(this: Instance<Self>) -> Result<(), String> {
        run(this, |runtime| async move {
            runtime.shutdown().await;
            Ok(())
        })
        .await
    }
}
