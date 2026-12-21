use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use cursor_server::{
    app::{CursorWindow, DesktopGateway},
    control::ModelTestKind,
    model::ChannelInput,
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell, RwLock, RwLockReadGuard, watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::{
    ChannelDraft, ChannelRow, DiscoveredModel, ModelRow, ModelTestReceipt, Snapshot, cursor_app,
    export, overview,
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
    #[cfg(test)]
    test_credentials: Option<cursor_server::store::Credentials>,
    service: RwLock<OnceCell<DesktopGateway>>,
    cursor_app: AsyncMutex<Option<DropGuard>>,
    cursor_state: watch::Sender<&'static str>,
    changes: watch::Sender<()>,
    testing: Mutex<ActiveTests>,
    exporting: export::ExportState,
    pub(crate) overview_queries: Arc<overview::OverviewQueries>,
    pub(crate) shutdown: CancellationToken,
}

#[derive(Default)]
struct ActiveTests {
    next_id: u64,
    tokens: HashMap<String, (u64, CancellationToken)>,
}

struct ActiveTest {
    runtime: Arc<Runtime>,
    model_id: String,
    id: u64,
    cancellation: CancellationToken,
}

pub(crate) fn gateway_error(error: cursor_server::Error, fallback: &'static str) -> &'static str {
    match error {
        cursor_server::Error::CredentialsUnavailable => "credentials unavailable",
        _ => fallback,
    }
}

pub(crate) fn default_context_window_error(error: cursor_server::Error) -> &'static str {
    match error {
        cursor_server::Error::Config(_) => "invalid default context window",
        other => gateway_error(other, "default context window save failed"),
    }
}

impl Drop for ActiveTest {
    fn drop(&mut self) {
        self.cancellation.cancel();
        let mut active = self.runtime.testing.lock().unwrap();
        if active
            .tokens
            .get(&self.model_id)
            .is_some_and(|(id, _)| *id == self.id)
        {
            active.tokens.remove(&self.model_id);
        }
    }
}

impl Runtime {
    pub(crate) fn new(data_dir: DataDirectory, version: String) -> Self {
        Self {
            data_dir,
            version,
            #[cfg(test)]
            test_credentials: None,
            service: RwLock::default(),
            cursor_app: AsyncMutex::default(),
            cursor_state: watch::Sender::new("unknown"),
            changes: watch::Sender::default(),
            testing: Mutex::default(),
            exporting: export::ExportState::new("an export is already running"),
            overview_queries: Arc::default(),
            shutdown: CancellationToken::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_credentials(
        mut self,
        credentials: cursor_server::store::Credentials,
    ) -> Self {
        self.test_credentials = Some(credentials);
        self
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
                let opened = match self.test_credentials.clone() {
                    Some(credentials) => {
                        DesktopGateway::open_with_credentials(
                            &path,
                            self.version.clone(),
                            self.changes.clone(),
                            credentials,
                        )
                        .await
                    }
                    None => {
                        DesktopGateway::open(&path, self.version.clone(), self.changes.clone())
                            .await
                    }
                };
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
        let service = self.service.read().await;
        if self.shutdown.is_cancelled() {
            return Err("gateway closed".into());
        }
        RwLockReadGuard::try_map(service, OnceCell::get).map_err(|_| "gateway not started".into())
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
        let ((channels, models), default_context_window, storage, harness, external) =
            tokio::try_join!(
                control.channel_catalog(),
                control.default_context_window(),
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
                context_window_tokens: model
                    .context_window_tokens
                    .and_then(|tokens| i32::try_from(tokens).ok())
                    .filter(|&tokens| tokens > 0),
                is_default: model.is_default,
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
            default_context_window,
            cursor_proxy: harness.into(),
            external_api: external.into(),
            channels,
            models,
            call_count: storage.call_count,
            trace_count: storage.trace_count,
        })
    }

    pub async fn channel_api_key(&self, id: String) -> Result<Option<String>, String> {
        let gateway = self.gateway().await?;
        gateway
            .control()
            .channel_api_key(&id)
            .await
            .map_err(|error| gateway_error(error, "channel key read failed").into())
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

    #[cfg(test)]
    pub async fn save_channel(
        &self,
        draft: ChannelDraft,
        models: Vec<String>,
    ) -> Result<(), String> {
        self.save_channel_with_contexts(draft, models, Vec::new())
            .await
    }

    pub async fn save_channel_with_contexts(
        &self,
        draft: ChannelDraft,
        models: Vec<String>,
        declared_contexts: Vec<crate::ModelContextHint>,
    ) -> Result<(), String> {
        let gateway = self.gateway().await?;
        let (input, revision) = draft.into_input()?;
        let selected: HashSet<&str> = models.iter().map(|model| model.trim()).collect();
        let mut contexts = BTreeMap::new();
        for hint in declared_contexts {
            let model = hint.model.trim();
            if model.is_empty() || !selected.contains(model) {
                continue;
            }
            let Some(tokens) = i32::try_from(hint.context_window_tokens)
                .ok()
                .filter(|&tokens| tokens > 0)
            else {
                continue;
            };
            contexts.entry(model.to_owned()).or_insert(tokens as u64);
        }
        gateway
            .control()
            .save_channel_draft(input, &models, &revision, &contexts)
            .await
            .map_err(|error| gateway_error(error, "channel save failed").into())
    }

    pub async fn delete_channel(&self, id: String, revision: String) -> Result<(), String> {
        let gateway = self.gateway().await?;
        gateway
            .control()
            .delete_channel(&id, &revision)
            .await
            .map_err(|error| match error {
                cursor_server::Error::Config(message) if message.contains("channel changed") => {
                    "channel stale".into()
                }
                other => gateway_error(other, "channel delete failed").into(),
            })
    }

    pub async fn delete_model(&self, id: String, revision: Option<String>) -> Result<(), String> {
        let gateway = self.gateway().await?;
        let trimmed = revision
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        gateway
            .control()
            .delete_model(&id, trimmed)
            .await
            .map_err(|error| match error {
                cursor_server::Error::Config(message) if message.contains("channel changed") => {
                    "channel stale".into()
                }
                other => gateway_error(other, "model delete failed").into(),
            })
    }

    pub async fn set_default_context_window(&self, preset: String) -> Result<(), String> {
        self.gateway()
            .await?
            .control()
            .set_default_context_window(&preset)
            .await
            .map(|_| ())
            .map_err(|error| default_context_window_error(error).into())
    }

    pub async fn set_default(&self, id: String) -> Result<(), String> {
        if id.trim().is_empty() {
            return Err("missing model".into());
        }
        self.gateway()
            .await?
            .control()
            .set_default_model_id(Some(&id))
            .await
            .map_err(|_| "default model unavailable")?;
        Ok(())
    }

    fn begin_test(self: &Arc<Self>, model_id: &str) -> Result<ActiveTest, String> {
        let mut active = self.testing.lock().unwrap();
        if active.tokens.contains_key(model_id) {
            return Err("test in progress".into());
        }
        active.next_id = active.next_id.wrapping_add(1);
        let id = active.next_id;
        let cancellation = self.shutdown.child_token();
        active
            .tokens
            .insert(model_id.to_owned(), (id, cancellation.clone()));
        Ok(ActiveTest {
            runtime: self.clone(),
            model_id: model_id.to_owned(),
            id,
            cancellation,
        })
    }

    pub fn test_model(
        self: &Arc<Self>,
        model: &ModelRow,
    ) -> impl Future<Output = Result<ModelTestReceipt, String>> + use<> {
        let test = self.begin_test(&model.id);
        let id = model.id.clone();
        let version = model.test_version.clone();
        let origin = model.origin.clone();
        async move {
            let test = test?;
            let gateway = test.runtime.gateway().await?;
            match gateway
                .control()
                .test_confirmed_model(
                    &id,
                    &version,
                    &origin,
                    false,
                    ModelTestKind::Text,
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
        let active = self.testing.lock().unwrap();
        for (_, token) in active.tokens.values() {
            token.cancel();
        }
    }

    pub fn cancel_model_test(&self, model_id: &str) {
        if let Some((_, token)) = self.testing.lock().unwrap().tokens.get(model_id) {
            token.cancel();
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
