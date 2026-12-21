//! Implements control API routing and shared state.
mod cleanup;
mod model_tests;

use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

pub use cleanup::StatisticsCleanupPreview;
pub use model_tests::ModelTestKind;

use super::discovery::{DiscoveredModel, SavedSource};
use crate::{
    calls,
    local_app::CursorHarness,
    model::{
        resolve_default_model_id, CatalogModel, ChannelInput, ChannelSummary,
        CursorRunTraceArtifact, CursorRunTraceSummary, LlmCallAttempt, LlmCallRequest,
        LlmCallResponseChunk, LlmCallSummary, ModelConfig, ModelConfigInput, ModelSummary,
        ModelType, Overview, ProviderType, UsageDay,
    },
    provider::Provider,
    store::{
        CallFilter, CallPage, CommitSettings, DesktopSettings, ExternalApiView, ModelBinding,
        ModelLimits, ModelPricing, PortSettings, ProxySettings, ProxySettingsInput,
        StatisticsStorage, Store, TabSettings, TokenPricingSettings, UpgradeBackup,
    },
    Error, Result,
};

#[derive(Clone)]
pub struct ControlService {
    pub(super) store: Store,
    cursor_harness: CursorHarness,
    provider: Arc<dyn Provider>,
    clients: crate::network::NetworkClients,
    model_tests: model_tests::ModelTests,
    cleanup: Arc<cleanup::Cleanup>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiscoveredModels {
    pub models: Vec<String>,
}

#[derive(Clone, Deserialize)]
pub struct ModelDiscoveryInput {
    #[serde(rename = "type")]
    pub model_type: ModelType,
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
    pub custom_headers_enabled: bool,
    #[serde(default = "empty_json_object")]
    pub custom_headers: serde_json::Value,
}

impl std::fmt::Debug for ModelDiscoveryInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelDiscoveryInput")
            .field("model_type", &self.model_type)
            .finish_non_exhaustive()
    }
}

fn empty_json_object() -> serde_json::Value {
    serde_json::json!({})
}

fn empty_json_object_ref() -> &'static serde_json::Value {
    static EMPTY: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    EMPTY.get_or_init(empty_json_object)
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelConnectivityResult {
    pub duration_ms: u64,
    pub first_valid_response_ms: Option<u64>,
    pub output_tokens: u64,
    pub tokens_per_second: f64,
    pub tokens_estimated: bool,
    pub output: String,
}

pub struct ModelTestReceipt {
    pub call_id: String,
    pub result: Result<ModelConnectivityResult>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CallDetail {
    pub call: CallSummary,
    pub request: Option<LlmCallRequest>,
    pub response_chunks: Vec<LlmCallResponseChunk>,
    pub cursor_trace: Option<CursorTraceDetail>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CallSummary {
    #[serde(flatten)]
    pub call: LlmCallSummary,
    pub call_kind: &'static str,
    pub route: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorTraceDetail {
    pub trace: CursorRunTraceSummary,
    pub artifacts: Vec<CursorTraceArtifactDetail>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorTraceArtifactDetail {
    pub seq: i64,
    pub artifact_type: String,
    pub source: String,
    pub metadata: serde_json::Value,
    pub created_at_ms: i64,
    pub byte_count: usize,
    pub encoding: &'static str,
    pub data: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct ObservabilitySettings {
    pub detailed: bool,
}

impl ControlService {
    pub fn new(
        store: Store,
        provider: Arc<dyn Provider>,
        clients: crate::network::NetworkClients,
    ) -> Result<Self> {
        Ok(Self::in_directory(
            store,
            provider,
            clients,
            &crate::config::managed_data_dir()?,
        ))
    }

    pub fn in_directory(
        store: Store,
        provider: Arc<dyn Provider>,
        clients: crate::network::NetworkClients,
        data_dir: &std::path::Path,
    ) -> Self {
        let cursor_harness = CursorHarness::in_directory(store.clone(), data_dir);
        Self::with_harness(store, provider, clients, cursor_harness)
    }

    pub(crate) fn with_harness(
        store: Store,
        provider: Arc<dyn Provider>,
        clients: crate::network::NetworkClients,
        cursor_harness: CursorHarness,
    ) -> Self {
        Self {
            cursor_harness,
            store,
            provider,
            clients,
            model_tests: model_tests::ModelTests::default(),
            cleanup: Default::default(),
        }
    }

    pub async fn close(self) {
        self.store.close().await;
    }

    pub fn cursor_harness(&self) -> &CursorHarness {
        &self.cursor_harness
    }

    pub async fn models(&self) -> Result<Vec<ModelConfig>> {
        self.store.models().await
    }

    pub async fn model_summaries(&self) -> Result<Vec<ModelSummary>> {
        self.store.model_choices().await
    }

    pub async fn channel_catalog(&self) -> Result<(Vec<ChannelSummary>, Vec<CatalogModel>)> {
        self.store.channel_catalog().await
    }

    pub async fn model_limits(&self, id: &str, version: &str) -> Result<ModelLimits> {
        self.store.model_limits(id, version).await
    }

    pub async fn set_model_limits(
        &self,
        id: &str,
        version: &str,
        limits: ModelLimits,
    ) -> Result<()> {
        self.store.set_model_limits(id, version, limits).await
    }

    #[cfg(test)]
    pub(crate) async fn save_channel(&self, input: ChannelInput, models: &[String]) -> Result<()> {
        self.store.save_channel(input, models).await
    }

    pub async fn save_channel_draft(
        &self,
        input: ChannelInput,
        models: &[String],
        revision: &str,
        declared_contexts: &std::collections::BTreeMap<String, u64>,
    ) -> Result<()> {
        self.store
            .save_channel_draft(input, models, revision, declared_contexts)
            .await
    }

    pub async fn channel_api_key(&self, id: &str) -> Result<Option<String>> {
        self.store.channel_api_key(id).await
    }

    pub async fn default_context_window(&self) -> Result<String> {
        self.store.default_context_window().await
    }

    pub async fn set_default_context_window(&self, preset: &str) -> Result<String> {
        self.store.set_default_context_window(preset).await
    }

    pub async fn set_channel_models_enabled(&self, ids: &[String], enabled: bool) -> Result<usize> {
        self.store.set_channel_models_enabled(ids, enabled).await
    }

    pub async fn discover_channel_draft(
        &self,
        mut input: ChannelInput,
        revision: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        input.validate()?;
        if let Some(key) = self.store.channel_discovery(&input, revision).await? {
            input.api_key = key;
        }
        super::discovery::models(
            &self.clients,
            input.protocol,
            &input.base_url,
            &input.api_key,
            empty_json_object_ref(),
            input
                .id
                .as_deref()
                .map(|id| SavedSource::Draft(&self.store, id, revision)),
        )
        .await
    }

    pub async fn default_model_id(&self) -> Result<Option<String>> {
        let available = self
            .store
            .model_summaries()
            .await?
            .into_iter()
            .map(|model| model.model_hash)
            .collect::<Vec<_>>();
        let stored = self.store.default_model_id().await?;
        Ok(resolve_default_model_id(stored.as_deref(), &available))
    }

    pub async fn set_default_model_id(&self, model_id: Option<&str>) -> Result<Option<String>> {
        let requested = model_id.map(str::trim);
        self.store.set_default_model_id(requested).await?;
        Ok(requested.map(str::to_owned))
    }

    pub async fn reconcile_default_model(&self) -> Result<()> {
        self.store.reconcile_default_model().await
    }

    pub async fn overview(
        &self,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        model_hashes: Option<&str>,
        bucket_ms: Option<i64>,
    ) -> Result<Overview> {
        self.store
            .overview(start_ms, end_ms, model_hashes, bucket_ms)
            .await
    }

    pub async fn overview_with_calendar(
        &self,
        start_ms: i64,
        end_ms: i64,
        model_hashes: Option<&str>,
        calendar_end: i64,
    ) -> Result<(Overview, Vec<UsageDay>)> {
        self.store
            .overview_with_calendar(start_ms, end_ms, model_hashes, calendar_end)
            .await
    }

    pub async fn create_models(&self, models: &[ModelConfigInput]) -> Result<Vec<ModelConfig>> {
        self.store.create_models(models).await
    }

    pub async fn create_models_from(
        &self,
        source_hash: &str,
        models: &[ModelConfigInput],
        revision: Option<&str>,
    ) -> Result<Vec<ModelConfig>> {
        self.store
            .create_models_from(source_hash, models, revision)
            .await
    }

    pub async fn reorder_models(&self, model_hashes: &[String]) -> Result<Vec<ModelConfig>> {
        self.store.reorder_models(model_hashes).await
    }

    pub async fn reorder_model_catalog(
        &self,
        previous: &[String],
        ordered: &[String],
    ) -> Result<()> {
        self.store
            .reorder_model_catalog(Some(previous), ordered)
            .await
    }

    pub async fn delete_channel(&self, id: &str, revision: &str) -> Result<()> {
        self.store.delete_channel(id, revision).await
    }

    pub async fn delete_model(&self, model_hash: &str, revision: Option<&str>) -> Result<()> {
        self.store.delete_model(model_hash, revision).await
    }

    pub async fn update_model(
        &self,
        model_hash: &str,
        input: &ModelConfigInput,
        revision: Option<&str>,
    ) -> Result<ModelConfig> {
        self.store.update_model(model_hash, input, revision).await
    }

    pub async fn test_model(
        &self,
        model_hash: &str,
        test_id: &str,
    ) -> Result<ModelConnectivityResult> {
        let test = self.model_tests.reserve(test_id)?;
        self.test_model_with_cancel(model_hash, test.cancellation.clone())
            .await
    }

    pub fn cancel_model_test(&self, test_id: &str) {
        self.model_tests.cancel(test_id);
    }

    pub async fn test_model_with_cancel(
        &self,
        model_hash: &str,
        cancellation: CancellationToken,
    ) -> Result<ModelConnectivityResult> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let binding = self
            .store
            .model_binding(model_hash)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("model {model_hash}")))?;
        self.test_bound_model(binding, ModelTestKind::Text, cancellation)
            .await?
            .result
    }

    pub async fn test_confirmed_model(
        &self,
        id: &str,
        version: &str,
        origin: &str,
        require_default: bool,
        kind: ModelTestKind,
        cancellation: CancellationToken,
    ) -> Result<ModelTestReceipt> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let binding = self
            .store
            .confirmed_model_binding(id, version, origin, require_default)
            .await?;
        binding.config.validate_isolated_options()?;
        self.test_bound_model(binding, kind, cancellation).await
    }

    async fn test_bound_model(
        &self,
        binding: ModelBinding,
        kind: ModelTestKind,
        cancellation: CancellationToken,
    ) -> Result<ModelTestReceipt> {
        let model = binding.config.default_request_model()?;
        let provider = self
            .provider
            .bind_model(binding)
            .ok_or_else(|| Error::Config("cannot pin the model test destination".into()))?;
        kind.run(provider.as_ref(), model, cancellation).await
    }

    pub async fn discover_models(&self, input: &ModelDiscoveryInput) -> Result<DiscoveredModels> {
        self.discover_model_draft(input, None, None).await
    }

    pub async fn discover_model_draft(
        &self,
        input: &ModelDiscoveryInput,
        source_hash: Option<&str>,
        channel: Option<&ChannelSummary>,
    ) -> Result<DiscoveredModels> {
        let base_url = crate::model::normalize_request_url(&input.base_url)?;
        if let Some(channel) = channel {
            self.store
                .require_channel_revision(&channel.id, &channel.revision)
                .await?;
        }
        let binding = match source_hash {
            Some(hash) => {
                if !input.api_key.is_empty() {
                    return Err(Error::Config("choose a single credential source".into()));
                }
                let source = self
                    .store
                    .model_binding(hash)
                    .await?
                    .ok_or(Error::ModelRevoked)?;
                if source.config.channel_id.as_deref() != channel.map(|row| row.id.as_str()) {
                    return Err(Error::ModelRevoked);
                }
                source.require_destination(input.model_type, &input.base_url)?;
                Some(source)
            }
            None if channel.is_some() && input.api_key.trim().is_empty() => {
                return Err(Error::Config(
                    "enter a key for this address and protocol".into(),
                ));
            }
            None => None,
        };
        let saved_key = match &binding {
            Some(source) => Some(self.store.model_api_key(source).await?),
            None => None,
        };
        let authorization = match channel {
            Some(channel) => Some(SavedSource::Draft(
                &self.store,
                &channel.id,
                &channel.revision,
            )),
            None => binding
                .as_ref()
                .map(|source| SavedSource::Model(&self.store, source)),
        };
        let models = super::discovery::models(
            &self.clients,
            match input.model_type {
                ModelType::OpenAi => ProviderType::OpenAiResponses,
                ModelType::Anthropic => ProviderType::Anthropic,
                ModelType::Gemini => ProviderType::Gemini,
            },
            &base_url,
            saved_key.as_deref().unwrap_or(&input.api_key),
            if input.custom_headers_enabled {
                &input.custom_headers
            } else {
                empty_json_object_ref()
            },
            authorization,
        )
        .await?;
        Ok(DiscoveredModels {
            models: models.into_iter().map(|model| model.id).collect(),
        })
    }

    pub async fn call_page(
        &self,
        page: i64,
        page_size: i64,
        filter: CallFilter<'_>,
    ) -> Result<CallPage> {
        self.store.call_page(page, page_size, filter).await
    }

    pub async fn call_attempts(&self, call_id: &str) -> Result<Vec<LlmCallAttempt>> {
        self.store.llm_call_attempts(call_id).await
    }

    pub async fn calls(&self, limit: i64) -> Result<Vec<CallSummary>> {
        let mut calls = self
            .store
            .llm_calls(limit)
            .await?
            .into_iter()
            .map(|call| {
                let route = calls::route(&call.call_id, call.selection_reason);
                CallSummary {
                    call,
                    call_kind: "provider_llm",
                    route,
                }
            })
            .collect::<Vec<_>>();
        calls.extend(
            self.store
                .official_cursor_traces(limit)
                .await?
                .into_iter()
                .map(official_call),
        );
        calls.sort_by_key(|call| std::cmp::Reverse(call.call.created_at_ms));
        calls.truncate(limit.clamp(1, 500) as usize);
        Ok(calls)
    }

    pub async fn call(&self, call_id: &str) -> Result<CallDetail> {
        if let Some(call) = self.store.llm_call(call_id).await? {
            let cursor_trace = self.cursor_trace_detail(&call.run_id).await?;
            let route = calls::route(&call.call_id, call.selection_reason);
            return Ok(CallDetail {
                request: self.store.llm_call_request(call_id).await?,
                response_chunks: self.store.llm_call_chunks(call_id).await?,
                call: CallSummary {
                    call,
                    call_kind: "provider_llm",
                    route,
                },
                cursor_trace,
            });
        }
        let request_id = call_id.strip_prefix("cursor:").unwrap_or(call_id);
        let trace = self
            .store
            .cursor_trace(request_id)
            .await?
            .filter(|trace| trace.route == "cursor_official")
            .ok_or_else(|| Error::RunNotFound(format!("call {call_id}")))?;
        Ok(CallDetail {
            call: official_call(trace.clone()),
            request: None,
            response_chunks: Vec::new(),
            cursor_trace: Some(self.cursor_trace_detail_from(trace).await?),
        })
    }

    async fn cursor_trace_detail(&self, request_id: &str) -> Result<Option<CursorTraceDetail>> {
        let Some(trace) = self.store.cursor_trace(request_id).await? else {
            return Ok(None);
        };
        Ok(Some(self.cursor_trace_detail_from(trace).await?))
    }

    async fn cursor_trace_detail_from(
        &self,
        trace: CursorRunTraceSummary,
    ) -> Result<CursorTraceDetail> {
        let artifacts = self
            .store
            .cursor_trace_artifacts(&trace.request_id)
            .await?
            .into_iter()
            .map(cursor_artifact)
            .collect();
        Ok(CursorTraceDetail { trace, artifacts })
    }

    pub async fn observability(&self) -> Result<ObservabilitySettings> {
        Ok(ObservabilitySettings {
            detailed: self.store.detailed_logging().await?,
        })
    }

    pub async fn set_observability(
        &self,
        settings: ObservabilitySettings,
    ) -> Result<ObservabilitySettings> {
        self.store.set_detailed_logging(settings.detailed).await?;
        Ok(settings)
    }

    pub async fn ports(&self) -> Result<PortSettings> {
        self.store.port_settings().await
    }

    pub async fn external_api_settings(&self) -> Result<ExternalApiView> {
        self.store.external_api_view().await
    }

    pub async fn set_ports(&self, settings: PortSettings) -> Result<PortSettings> {
        self.store.set_port_settings(settings).await?;
        Ok(settings)
    }

    pub async fn statistics_storage(&self) -> Result<StatisticsStorage> {
        self.store.statistics_storage().await
    }

    pub async fn upgrade_backups(&self) -> Result<Vec<UpgradeBackup>> {
        self.store.upgrade_backups().await
    }

    pub async fn proxy_settings(&self) -> Result<ProxySettings> {
        self.store.proxy_settings().await
    }

    pub async fn set_proxy_settings(&self, settings: ProxySettingsInput) -> Result<ProxySettings> {
        if settings.mode.is_custom() {
            let local_proxy_port = match self.cursor_harness.proxy_port().await {
                Some(port) => port,
                None => self.store.port_settings().await?.proxy_port,
            };
            crate::network::reject_self_proxy(&settings.address, local_proxy_port)?;
        }
        let settings = self.store.set_proxy_settings(settings).await?;
        self.clients.invalidate().await;
        Ok(settings)
    }

    pub async fn tab_settings(&self) -> Result<TabSettings> {
        self.store.tab_settings().await
    }

    pub async fn set_tab_settings(&self, settings: TabSettings) -> Result<TabSettings> {
        self.cursor_harness.set_tab_settings(settings).await
    }

    pub async fn desktop_settings(&self) -> Result<DesktopSettings> {
        self.store.desktop_settings().await
    }

    pub async fn set_desktop_settings(&self, settings: DesktopSettings) -> Result<()> {
        self.store.set_desktop_settings(settings).await
    }

    pub async fn commit_settings(&self) -> Result<CommitSettings> {
        self.store.commit_settings().await
    }

    pub async fn set_commit_settings(&self, settings: CommitSettings) -> Result<CommitSettings> {
        self.store.set_commit_settings(settings).await
    }

    pub async fn pricing_settings(&self) -> Result<TokenPricingSettings> {
        self.store.pricing_settings().await
    }

    pub async fn set_pricing_settings(
        &self,
        settings: TokenPricingSettings,
    ) -> Result<TokenPricingSettings> {
        self.store.set_pricing_settings(settings).await
    }

    pub async fn model_pricing(&self, id: &str) -> Result<ModelPricing> {
        self.store.model_pricing(id).await
    }

    pub async fn set_model_pricing(&self, id: &str, pricing: ModelPricing) -> Result<()> {
        self.store.set_model_pricing(id, pricing).await
    }
}

fn official_call(trace: CursorRunTraceSummary) -> CallSummary {
    let model_id = trace.model_id.clone().unwrap_or_else(|| "Cursor".into());
    let ttfb = trace
        .first_response_at_ms
        .map(|value| (value - trace.received_at_ms).max(0));
    let duration = trace
        .finished_at_ms
        .map(|value| (value - trace.received_at_ms).max(0));
    let error = trace.error_message.clone();
    CallSummary {
        call: LlmCallSummary {
            call_id: format!("cursor:{}", trace.request_id),
            run_id: trace.request_id.clone(),
            conversation_id: trace
                .conversation_id
                .clone()
                .unwrap_or_else(|| trace.request_id.clone()),
            provider_call_index: 0,
            selection_reason: None,
            model_hash: None,
            provider_type: "cursor-official".into(),
            provider_url: "https://api2.cursor.sh".into(),
            request_type: "cursor-run-sse".into(),
            request_url: "https://api2.cursor.sh/agent.v1.AgentService/RunSSE".into(),
            model_id: model_id.clone(),
            response_model_id: None,
            display_name: model_id,
            reasoning_effort: None,
            fast: None,
            context_window_tokens: None,
            status: trace.status.clone(),
            send_state: if trace.first_response_at_ms.is_some()
                || trace.http_status.is_some()
                || trace.response_bytes > 0
            {
                crate::model::SendState::ResponseReceived
            } else {
                crate::model::SendState::Unknown
            },
            finish_reason: None,
            created_at_ms: trace.received_at_ms,
            request_started_at_ms: Some(trace.received_at_ms),
            response_headers_at_ms: trace.first_response_at_ms,
            first_event_at_ms: trace.first_response_at_ms,
            first_text_at_ms: None,
            first_valid_response_at_ms: None,
            finished_at_ms: trace.finished_at_ms,
            queue_ms: None,
            ttfb_ms: ttfb,
            ttft_ms: None,
            ttfr_ms: None,
            duration_ms: duration,
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            estimated_cost_usd: None,
            usage: None,
            message_count: 0,
            tool_count: 0,
            request_bytes: Some(trace.request_bytes),
            response_bytes: trace.response_bytes,
            stream_event_count: trace.response_event_count,
            http_status: trace.http_status,
            error_kind: error.as_ref().map(|_| "cursor_official".into()),
            error_message: error,
            detailed: true,
        },
        call_kind: "cursor_official",
        route: "cursor_official",
    }
}

fn cursor_artifact(artifact: CursorRunTraceArtifact) -> CursorTraceArtifactDetail {
    let byte_count = artifact.data.len();
    let (encoding, data) = match readable_utf8(&artifact.data) {
        Some(value) => ("utf8", value.into()),
        None => ("base64", STANDARD.encode(&artifact.data)),
    };
    CursorTraceArtifactDetail {
        seq: artifact.seq,
        artifact_type: artifact.artifact_type,
        source: artifact.source,
        metadata: artifact.metadata,
        created_at_ms: artifact.created_at_ms,
        byte_count,
        encoding,
        data,
    }
}

fn readable_utf8(data: &[u8]) -> Option<&str> {
    let value = std::str::from_utf8(data).ok()?;
    value
        .chars()
        .all(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'))
        .then_some(value)
}

#[cfg(test)]
mod tests {
    use super::ModelDiscoveryInput;

    #[test]
    fn debug_omits_discovery_credentials_and_url() {
        let input: ModelDiscoveryInput = serde_json::from_value(serde_json::json!({
            "type": "anthropic", "base_url": "https://private.invalid/v1",
            "api_key": "private-key", "custom_headers_enabled": true,
            "custom_headers": {"private-header": "private-value"}
        }))
        .unwrap();
        assert!(!format!("{input:?}").contains("private"));
        assert!(!format!("{input:#?}").contains("private"));
    }
}
