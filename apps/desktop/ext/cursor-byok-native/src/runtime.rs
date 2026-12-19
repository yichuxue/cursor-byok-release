use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use cursor_server::{
    app::{CursorWindow, DesktopGateway},
    control::{ModelTestKind, ObservabilitySettings},
    model::ChannelInput,
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell, RwLock, RwLockReadGuard, watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::{
    ChannelDraft, ChannelRow, CursorProxyState, DiscoveredModel, ExternalApiState, ModelRow,
    ModelTestReceipt, Snapshot, cursor_app, export, overview,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DataDirectory {
    Local(PathBuf),
    Installed,
    Unavailable,
}

impl DataDirectory {
    pub(crate) fn local(host: PathBuf) -> Self {
        if !host.is_absolute() {
            return Self::Unavailable;
        }
        let gateway = host.join("gateway");
        for path in [&host, &gateway] {
            match path.symlink_metadata() {
                Ok(metadata) if metadata.is_dir() => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Self::Unavailable,
            }
        }
        Self::Local(gateway)
    }
}

pub struct Runtime {
    data_dir: DataDirectory,
    version: String,
    service: RwLock<OnceCell<DesktopGateway>>,
    cursor_app: AsyncMutex<Option<DropGuard>>,
    cursor_state: watch::Sender<&'static str>,
    changes: watch::Sender<()>,
    testing: Mutex<Option<CancellationToken>>,
    exporting: export::ExportState,
    diagnostics: export::ExportState,
    storage_preview: export::ExportState,
    pub(crate) overview_queries: Arc<overview::OverviewQueries>,
    pub(crate) shutdown: CancellationToken,
}

struct ActiveTest {
    runtime: Arc<Runtime>,
    cancellation: CancellationToken,
}

pub(crate) fn gateway_error(error: cursor_server::Error, fallback: &'static str) -> &'static str {
    match error {
        cursor_server::Error::CredentialsUnavailable => "credentials unavailable",
        _ => fallback,
    }
}

impl Drop for ActiveTest {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.runtime.testing.lock().unwrap().take();
    }
}

impl Runtime {
    pub(crate) fn new(data_dir: DataDirectory, version: String) -> Self {
        Self {
            data_dir,
            version,
            service: RwLock::default(),
            cursor_app: AsyncMutex::default(),
            cursor_state: watch::Sender::new("unknown"),
            changes: watch::Sender::default(),
            testing: Mutex::default(),
            exporting: export::ExportState::new("an export is already running"),
            diagnostics: export::ExportState::new("diagnostics already running"),
            storage_preview: export::ExportState::new("storage preview already running"),
            overview_queries: Arc::default(),
            shutdown: CancellationToken::new(),
        }
    }

    pub(crate) fn is_started(&self) -> bool {
        !self.shutdown.is_cancelled()
            && self.service.try_read().is_ok_and(|cell| cell.initialized())
    }

    pub fn subscribe(&self) -> Option<(watch::Receiver<()>, CancellationToken)> {
        self.is_started()
            .then(|| (self.changes.subscribe(), self.shutdown.child_token()))
    }

    pub(crate) fn cursor_states(&self) -> watch::Receiver<&'static str> {
        self.cursor_state.subscribe()
    }

    pub(crate) fn start_export(&self) -> Result<export::ActiveExport, String> {
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        self.exporting.start(self.shutdown.child_token())
    }

    pub fn cancel_export(&self) {
        self.exporting.cancel();
    }

    pub(crate) fn start_diagnostics(&self) -> Result<export::ActiveExport, String> {
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        self.diagnostics.start(self.shutdown.child_token())
    }

    pub fn cancel_diagnostics(&self) {
        self.diagnostics.cancel();
    }

    pub(crate) async fn upgrade_backups(&self) -> Result<Vec<crate::UpgradeBackup>, String> {
        let gateway = self.ready_gateway("upgrade backups unavailable").await?;
        let backups = gateway
            .control()
            .upgrade_backups()
            .await
            .map_err(crate::storage::backup_error)?;
        Ok(backups
            .into_iter()
            .map(crate::UpgradeBackup::from)
            .collect())
    }

    pub(crate) fn start_storage_preview(&self) -> Result<crate::storage::StorageReading, String> {
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        let service = self
            .service
            .try_read()
            .map_err(|_| "storage preview unavailable")?;
        let gateway = service.get().ok_or("storage preview unavailable")?;
        let active = self.storage_preview.start(self.shutdown.child_token())?;
        let ticket = gateway.control().begin_statistics_cleanup_preview();
        Ok(crate::storage::StorageReading { active, ticket })
    }

    pub fn cancel_storage_preview(&self) {
        self.storage_preview.cancel();
    }

    pub(crate) async fn storage_preview_data(
        &self,
        query: crate::StoragePreviewQuery,
        ticket: cursor_server::control::StatisticsCleanupPreview,
    ) -> Result<crate::StoragePreview, String> {
        let scope = match query.scope.as_str() {
            "details" => cursor_server::store::StatisticsStorageScope::Details,
            "all" => cursor_server::store::StatisticsStorageScope::All,
            _ => return Err("invalid storage preview scope".into()),
        };
        if query
            .before_ms
            .is_some_and(|value| !(0..=8_640_000_000_000_000).contains(&value))
        {
            return Err("invalid storage preview time".into());
        }
        let _gateway = self.ready_gateway("storage preview unavailable").await?;
        ticket
            .confirmation(scope, query.before_ms)
            .await
            .map(crate::StoragePreview::from)
            .map_err(|_| "storage preview failed".into())
    }

    pub(crate) async fn clear_statistics(&self, id: String) -> Result<bool, String> {
        let gateway = self.ready_gateway("storage cleanup unavailable").await?;
        gateway
            .control()
            .clear_statistics_before(&id)
            .await
            .map_err(|_| "storage cleanup failed".into())
    }

    pub(crate) async fn detailed_logging(&self) -> Result<bool, String> {
        self.gateway()
            .await?
            .control()
            .observability()
            .await
            .map(|settings| settings.detailed)
            .map_err(|_| "recording status unavailable".into())
    }

    pub(crate) async fn disable_detailed_logging(&self) -> Result<(), String> {
        let gateway = self.gateway().await?;
        let control = gateway.control();
        let read = || async {
            control
                .observability()
                .await
                .map_err(|_| "recording status unavailable")
        };
        if read().await?.detailed {
            control
                .set_observability(ObservabilitySettings { detailed: false })
                .await
                .map_err(|_| "recording update failed")?;
            if read().await?.detailed {
                return Err("recording update failed".into());
            }
        }
        Ok(())
    }

    pub(crate) async fn local_diagnostic_report(&self) -> Result<serde_json::Value, String> {
        let gateway = self.ready_gateway("diagnostic data unavailable").await?;
        let cursor = gateway.cursor_status();
        let (data, harness, external) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                gateway.control().local_diagnostics(),
                gateway.cursor_harness_status(),
                gateway.external_api(),
            )
        })
        .await
        .map_err(|_| "diagnostic collection timed out")?;
        let data = data.map_err(|_| "diagnostic collection failed")?;
        let harness = harness.map_err(|_| "diagnostic collection failed")?;
        let cursor_integration = match harness.integration {
            cursor_server::local_app::IntegrationState::Disabled => "disabled",
            cursor_server::local_app::IntegrationState::Enabled => "enabled",
            cursor_server::local_app::IntegrationState::Degraded => "degraded",
        };
        let proxy: CursorProxyState = harness.into();
        let external: ExternalApiState =
            external.map_err(|_| "diagnostic collection failed")?.into();
        Ok(serde_json::json!({
            "schema_version": 1,
            "application": {
                "name": "Cursor BYOK",
                "version": self.version,
                "server_version": cursor_server::VERSION,
                "native_extension_version": env!("CARGO_PKG_VERSION"),
                "data_mode": match self.data_dir {
                    DataDirectory::Local(_) => "development",
                    DataDirectory::Installed => "installed",
                    DataDirectory::Unavailable => "unavailable",
                },
                "os": std::env::consts::OS,
                "architecture": std::env::consts::ARCH,
            },
            "runtime": {
                "cursor_enabled": cursor.enabled,
                "editor_connection": if cursor.enabled { "local_proxy" } else { "off" },
                "editor_inference_observed": cursor.editor_inference_observed,
                "editor_unsupported_mode": cursor.editor_unsupported_mode,
                "ca_state": proxy.ca_state,
                "cursor_integration": cursor_integration,
                "cursor_settings_applied": proxy.settings_applied,
                "external_api_enabled": external.enabled,
                "external_api_running": external.running,
            },
            "capabilities": {
                "provider_protocols": ["openai-chat", "openai-responses", "anthropic", "gemini"],
                "model_tests": ["text", "tool", "image"],
                "gemini": {
                    "text_only": false,
                    "tools": true,
                    "tools_scope": "external_api_chat_functions",
                    "tool_model_verified": false,
                    "image_input": true,
                    "image_input_scope": "external_api_inline_user",
                    "image_output": false,
                    "image_model_verified": false,
                    "json_object_scope": ["external_api_chat", "external_api_responses"],
                    "json_object_model_verified": false,
                    "custom_json_schema": false,
                    "signature_replay": true,
                    "signature_replay_scope": "external_api_chat_functions",
                    "cursor_agent": false,
                },
                "local_inference": ["RunInferenceSSE"],
                "whole_turn_run_sse": false,
                "client_discovery_verified": false,
                "desktop_interaction_latency_measured": false,
                "soak_72_hours_measured": false,
            },
            "data": data,
        }))
    }

    pub(crate) async fn start(&self) -> Result<bool, String> {
        let service = self.service.read().await;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        let gateway = service
            .get_or_try_init(|| async {
                let path = match &self.data_dir {
                    DataDirectory::Local(path) => path.clone(),
                    DataDirectory::Installed if !cfg!(test) => {
                        cursor_server::config::managed_data_dir()
                            .map_err(|_| "missing data directory")?
                    }
                    _ => return Err("missing data directory"),
                };
                let failure = |error| gateway_error(error, "gateway initialization failed");
                #[cfg(not(test))]
                let opened =
                    DesktopGateway::open(&path, self.version.clone(), self.changes.clone()).await;
                #[cfg(test)]
                let opened = DesktopGateway::open_with_credentials(
                    &path,
                    self.version.clone(),
                    self.changes.clone(),
                    crate::tests::credentials(&path).map_err(failure)?,
                )
                .await;
                opened.map_err(failure)
            })
            .await?;
        let enabled = gateway.cursor_status().enabled;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        Ok(enabled)
    }

    pub(crate) async fn gateway(&self) -> Result<RwLockReadGuard<'_, DesktopGateway>, String> {
        self.ready_gateway("gateway not started").await
    }

    async fn ready_gateway(
        &self,
        unavailable: &'static str,
    ) -> Result<RwLockReadGuard<'_, DesktopGateway>, String> {
        let service = self.service.read().await;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        RwLockReadGuard::try_map(service, OnceCell::get).map_err(|_| unavailable.into())
    }

    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        self.cursor_app.lock().await.take();
        self.cursor_state.send_replace("unknown");
        let mut service = self.service.write().await;
        if let Some(gateway) = service.take() {
            gateway.close().await;
        }
    }

    pub async fn initialize_ca(&self) -> Result<bool, String> {
        let gateway = self.gateway().await?;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        gateway
            .initialize_ca()
            .await
            .map_err(|error| gateway_error(error, "CA initialization failed"))?;
        Ok(gateway.cursor_status().enabled)
    }

    pub(crate) async fn resume_cursor_observer(
        self: &Arc<Self>,
        observer: cursor_app::Observer,
    ) -> Result<(), String> {
        let gateway = self.gateway().await?;
        let mut app = self.cursor_app.lock().await;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        if app.is_none() && gateway.cursor_status().enabled {
            *app = Some(self.observe_cursor(observer));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn attach_cursor_observer(
        self: &Arc<Self>,
        observer: cursor_app::Observer,
    ) -> Result<(), String> {
        let _gateway = self.gateway().await?;
        let mut app = self.cursor_app.lock().await;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        *app = Some(self.observe_cursor(observer));
        Ok(())
    }

    pub async fn set_cursor_enabled(
        self: &Arc<Self>,
        enabled: bool,
        observer: Option<cursor_app::Observer>,
    ) -> Result<(), String> {
        let gateway = self.gateway().await?;
        let mut app = self.cursor_app.lock().await;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        let result = gateway.set_cursor_enabled(enabled).await;
        if !enabled {
            if result.is_ok() || !gateway.cursor_status().enabled {
                app.take();
                self.cursor_state.send_replace("unknown");
            }
        } else if result.is_ok()
            && app.is_none()
            && let Some(observer) = observer
        {
            *app = Some(self.observe_cursor(observer));
        }
        result.map(|_| ()).map_err(|error| {
            match error {
                cursor_server::Error::Config(message)
                    if enabled
                        && message == "initialize and trust the CA before enabling Cursor" =>
                {
                    "ca trust required"
                }
                other => gateway_error(other, "cursor preference save failed"),
            }
            .into()
        })
    }

    fn observe_cursor(self: &Arc<Self>, mut observer: cursor_app::Observer) -> DropGuard {
        let stop = self.shutdown.child_token();
        let guard = stop.clone().drop_guard();
        let initial = *observer.updates.borrow_and_update();
        self.cursor_state.send_replace(initial.state);
        let mut generation = initial.generation;
        let runtime = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    result = observer.updates.changed() => if result.is_err() { break },
                }
                let Some(runtime) = runtime.upgrade() else {
                    break;
                };
                let Ok(gateway) = runtime.gateway().await else {
                    break;
                };
                let _app = runtime.cursor_app.lock().await;
                if stop.is_cancelled() {
                    break;
                }
                let next = *observer.updates.borrow_and_update();
                if next.generation != generation {
                    gateway.cursor_restarted(CursorWindow::Editor).await;
                    generation = next.generation;
                }
                runtime.cursor_state.send_replace(next.state);
            }
        });
        guard
    }

    pub async fn snapshot(&self) -> Result<Snapshot, String> {
        let gateway = self.gateway().await?;
        let control = gateway.control();
        let ((channels, models), storage, harness, external) = tokio::try_join!(
            control.channel_catalog(),
            control.statistics_storage(),
            gateway.cursor_harness_status(),
            gateway.external_api(),
        )
        .map_err(|error| gateway_error(error, "snapshot failed"))?;
        let default_id = models
            .iter()
            .find(|model| model.is_default)
            .map(|model| &model.model_hash);
        let channels = channels
            .into_iter()
            .map(|channel| {
                let mut row = ChannelRow {
                    id: channel.id,
                    revision: channel.revision,
                    has_enabled_grant: channel.has_enabled_grant,
                    name: channel.name,
                    protocol: channel.protocol.to_string(),
                    base_url: channel.base_url,
                    use_full_url: channel.use_full_url,
                    models: Vec::with_capacity(channel.models.len()),
                    default_model: String::new(),
                };
                for model in channel.models {
                    if default_id == Some(&model.id) {
                        row.default_model = model.model.clone();
                    }
                    row.models.push(crate::ChannelModel {
                        id: model.id,
                        model: model.model,
                        selected: model.selected,
                    });
                }
                row
            })
            .collect();
        let models = models
            .into_iter()
            .map(|model| ModelRow {
                channel_id: model.channel_id.unwrap_or_default(),
                protocol: model.provider_type.to_string(),
                origin: model.origin.unwrap_or_default(),
                test_version: model.test_version,
                is_default: model.is_default,
                supports_agent: model.provider_type.supports_agent(),
                id: model.model_hash,
                name: model.display_name,
                model: model.model_id,
            })
            .collect();
        let cursor = gateway.cursor_status();
        Ok(Snapshot {
            cursor_enabled: cursor.enabled,
            editor_inference_observed: cursor.editor_inference_observed,
            editor_unsupported_mode: cursor.editor_unsupported_mode,
            cursor_proxy: harness.into(),
            external_api: external.into(),
            channels,
            models,
            call_count: storage.call_count,
            trace_count: storage.trace_count,
        })
    }

    pub async fn discover_channel(
        &self,
        draft: ChannelDraft,
    ) -> Result<Vec<DiscoveredModel>, String> {
        let gateway = self.gateway().await?;
        let (input, revision) = draft.into_input()?;
        let request = gateway.control().discover_channel_draft(input, &revision);
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err("gateway closed".into()),
            result = tokio::time::timeout(Duration::from_secs(20), request) => {
                match result {
                    Ok(result) => result
                        .map(|models| models.into_iter().map(DiscoveredModel::from).collect())
                        .map_err(|error| gateway_error(error, "channel discovery failed").into()),
                    Err(_) => Err("channel discovery failed".into()),
                }
            }
        }
    }

    pub async fn save_channel(
        &self,
        draft: ChannelDraft,
        models: Vec<String>,
    ) -> Result<(), String> {
        let gateway = self.gateway().await?;
        let (input, revision) = draft.into_input()?;
        gateway
            .control()
            .save_channel_draft(input, &models, &revision)
            .await
            .map_err(|error| gateway_error(error, "channel save failed").into())
    }

    pub async fn set_models_enabled(&self, ids: &[String], enabled: bool) -> Result<(), String> {
        self.gateway()
            .await?
            .control()
            .set_channel_models_enabled(ids, enabled)
            .await
            .map(|_| ())
            .map_err(|_| "model selection failed".into())
    }

    pub async fn reorder_models(
        &self,
        previous: Vec<String>,
        ordered: Vec<String>,
    ) -> Result<(), String> {
        self.gateway()
            .await?
            .control()
            .reorder_model_catalog(&previous, &ordered)
            .await
            .map_err(|_| "model reorder failed".into())
    }

    pub async fn set_default(&self, id: String) -> Result<(), String> {
        if id.trim().is_empty() {
            return Err("missing model".into());
        }
        self.update_default(Some(&id)).await
    }

    pub async fn clear_default(&self) -> Result<(), String> {
        self.update_default(None).await
    }

    async fn update_default(&self, id: Option<&str>) -> Result<(), String> {
        self.gateway()
            .await?
            .control()
            .set_default_model_id(id)
            .await
            .map_err(|_| "default model unavailable")?;
        Ok(())
    }

    fn begin_test(self: &Arc<Self>) -> Result<ActiveTest, String> {
        let mut active = self.testing.lock().unwrap();
        if active.is_some() {
            return Err("test in progress".into());
        }
        let cancellation = self.shutdown.child_token();
        *active = Some(cancellation.clone());
        Ok(ActiveTest {
            runtime: self.clone(),
            cancellation,
        })
    }

    #[cfg(test)]
    pub fn test_model(
        self: &Arc<Self>,
        model: &ModelRow,
        require_default: bool,
    ) -> impl Future<Output = Result<ModelTestReceipt, String>> + use<> {
        self.test_model_kind(model, require_default, ModelTestKind::Text)
    }

    pub(crate) fn test_model_kind(
        self: &Arc<Self>,
        model: &ModelRow,
        require_default: bool,
        kind: ModelTestKind,
    ) -> impl Future<Output = Result<ModelTestReceipt, String>> + use<> {
        let test = self.begin_test();
        let id = model.id.clone();
        let version = model.test_version.clone();
        let origin = model.origin.clone();
        let was_default = model.is_default;
        async move {
            let test = test?;
            if require_default && !was_default {
                return Err("model test failed".into());
            }
            let gateway = test.runtime.gateway().await?;
            match gateway
                .control()
                .test_confirmed_model(
                    &id,
                    &version,
                    &origin,
                    require_default,
                    kind,
                    test.cancellation.clone(),
                )
                .await
            {
                Ok(receipt) if test.runtime.shutdown.is_cancelled() && receipt.result.is_err() => {
                    Err("model test failed".into())
                }
                Ok(receipt) => Ok(receipt.into()),
                Err(cursor_server::Error::Cancelled) if !test.runtime.shutdown.is_cancelled() => {
                    Ok(ModelTestReceipt::cancelled(String::new()))
                }
                Err(error) => Err(gateway_error(error, "model test failed").into()),
            }
        }
    }

    pub fn cancel_test(&self) {
        if let Some(active) = self.testing.lock().unwrap().as_ref() {
            active.cancel();
        }
    }
}

impl ChannelDraft {
    fn into_input(self) -> Result<(ChannelInput, String), String> {
        let input = ChannelInput {
            id: (!self.id.is_empty()).then_some(self.id),
            name: self.name,
            protocol: self.protocol.parse().map_err(|_| "invalid protocol")?,
            base_url: self.base_url,
            api_key: self.api_key,
            use_full_url: self.use_full_url,
        };
        Ok((input, self.revision))
    }
}
