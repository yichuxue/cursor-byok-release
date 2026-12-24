//! Publishes configured Magpie models into Cursor's picker.

mod display;
mod molten_cache;
pub(crate) mod official_catalog;

pub(crate) use molten_cache::invalidate_molten_model_catalog_cache;
pub(crate) use official_catalog::{OfficialCatalog, OfficialSlug, TokenKey};

use std::{collections::HashSet, fs, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::{Body, Bytes},
    extract::Extension,
    http::{HeaderValue, Request, Response, StatusCode, header},
};
use bytes::{BufMut, BytesMut};
use parking_lot::{Mutex, RwLock};
use prost::Message;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::{
    Error, Result,
    backend::{
        ContextChoice, ContextPreset,
        proxy::{self, CursorProxy},
    },
    harness,
    loop_service::{
        AskQuestionSettings, SubagentMode,
        connect_frames::{decode_unary_limited, unwrap_unary_payload},
    },
    model::CatalogModel,
    protocol::proto::agent::v1 as agent,
    providers::ProviderStore,
};

const CLI_LOCAL_MODEL_API_KEY: &str = "cursor-byok-local";
const REQUEST_LIMIT: usize = 64 * 1024;
const MAX_CATALOG_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_EFFORT: &str = "default";
/// Upstream timeout for `AvailableModels` / `GetUsableModels` when a cached
/// official catalog is already available to serve on failover.
const CATALOG_WARM_UPSTREAM_TIMEOUT: Duration = Duration::from_secs(4);
/// Upstream timeout when no cached official catalog exists yet so slow initial
/// logins do not prematurely fail closed while still avoiding 30s stalls.
const CATALOG_COLD_UPSTREAM_TIMEOUT: Duration = Duration::from_secs(10);

const BASE_EFFORTS: [(&str, &str); 2] = [("default", "Default"), ("none", "Off")];

const NAMED_EFFORTS: [(&str, &str); 5] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
];
/// Cursor shows no degradation warning for `0`.
const DEGRADATION_NONE: i32 = 0;
/// Section index of the plugin group in the model picker.
const NAMED_MODEL_SECTION: i32 = 1;
/// Vendor id Cursor reserves for user-provided models.
const VENDOR_ID_BYOK: i32 = 6;
/// `AvailableModelsResponse.ModelPickerBadge.Variant.VARIANT_ACCENT`.
const BADGE_VARIANT_ACCENT: i32 = 1;
/// Fallback badge label if a local catalog entry has no provider name.
const FALLBACK_BYOK_BADGE_LABEL: &str = "BYOK";

#[derive(Clone, PartialEq, Message)]
struct AvailableModelsRequest {
    #[prost(bool, tag = "9")]
    for_automations: bool,
    #[prost(int32, tag = "10")]
    scope: i32,
    #[prost(string, optional, tag = "13")]
    admin_settings_group_public_id: Option<String>,
}

fn require_user_scope(body: &[u8], format: super::ConnectFormat) -> Result<()> {
    match format {
        super::ConnectFormat::Proto => {
            let request = decode_unary_limited::<AvailableModelsRequest>(body, REQUEST_LIMIT)?;
            if request.for_automations
                || !matches!(request.scope, 0 | 1)
                || request.admin_settings_group_public_id.is_some()
            {
                return Err(Error::Protocol(
                    "Expected a user model catalog request".into(),
                ));
            }
            Ok(())
        }
        super::ConnectFormat::Json => {
            if body.trim_ascii().is_empty() {
                return Ok(());
            }
            let value: serde_json::Value = serde_json::from_slice(body)?;
            let Some(object) = value.as_object() else {
                return Err(Error::Protocol(
                    "Expected a JSON object for AvailableModels request".into(),
                ));
            };
            let for_automations = object
                .get("forAutomations")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let non_user_scope = match object.get("scope") {
                None | Some(serde_json::Value::Null) => false,
                Some(serde_json::Value::Number(num)) => !matches!(num.as_i64(), Some(0 | 1)),
                Some(serde_json::Value::String(text)) => !matches!(
                    text.as_str(),
                    "MODEL_SCOPE_UNSPECIFIED" | "MODEL_SCOPE_USER"
                ),
                Some(_) => true,
            };
            let has_admin_group = object
                .get("adminSettingsGroupPublicId")
                .is_some_and(|field| !field.is_null());
            if for_automations || non_user_scope || has_admin_group {
                return Err(Error::Protocol(
                    "Expected a user model catalog request".into(),
                ));
            }
            Ok(())
        }
    }
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct AvailableModelsAddition {
    #[prost(string, repeated, tag = "1")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    model_names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    models: Vec<AvailableModel>,
    /// Cursor keeps Auto (the routed-model view) unless this is true. Only set
    /// when the picker is local-only; merging it into an official reply would
    /// hide Auto even while official models are still listed.
    #[prost(bool, tag = "11")]
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    use_model_parameters: bool,
    #[prost(message, optional, tag = "15")]
    #[serde(skip_serializing_if = "Option::is_none")]
    display_configuration: Option<ModelPickerDisplayConfiguration>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelPickerDisplayConfiguration {
    #[prost(message, optional, tag = "1")]
    #[serde(skip_serializing_if = "Option::is_none")]
    routed_model_view_config: Option<RoutedModelViewConfig>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct RoutedModelViewConfig {
    #[prost(bool, optional, tag = "5")]
    #[serde(skip_serializing_if = "Option::is_none")]
    hide_routed_model_view: Option<bool>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct AvailableModel {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bool, tag = "2")]
    default_on: bool,
    #[prost(bool, optional, tag = "5")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_agent: Option<bool>,
    #[prost(int32, optional, tag = "6")]
    #[serde(skip_serializing_if = "Option::is_none")]
    degradation_status: Option<i32>,
    #[prost(message, optional, tag = "8")]
    #[serde(skip_serializing_if = "Option::is_none")]
    tooltip_data: Option<TooltipData>,
    #[prost(bool, optional, tag = "9")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_thinking: Option<bool>,
    #[prost(bool, optional, tag = "10")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_images: Option<bool>,
    #[prost(bool, optional, tag = "14")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_max_mode: Option<bool>,
    #[prost(string, optional, tag = "17")]
    #[serde(skip_serializing_if = "Option::is_none")]
    client_display_name: Option<String>,
    #[prost(string, optional, tag = "18")]
    #[serde(skip_serializing_if = "Option::is_none")]
    server_model_name: Option<String>,
    #[prost(bool, optional, tag = "19")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_non_max_mode: Option<bool>,
    #[prost(message, optional, tag = "20")]
    #[serde(skip_serializing_if = "Option::is_none")]
    tooltip_data_for_max_mode: Option<TooltipData>,
    #[prost(bool, optional, tag = "21")]
    #[serde(skip_serializing_if = "Option::is_none")]
    is_recommended_for_background_composer: Option<bool>,
    #[prost(bool, optional, tag = "22")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_plan_mode: Option<bool>,
    #[prost(string, optional, tag = "24")]
    #[serde(skip_serializing_if = "Option::is_none")]
    inputbox_short_model_name: Option<String>,
    #[prost(bool, optional, tag = "25")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_sandboxing: Option<bool>,
    #[prost(bool, optional, tag = "26")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_cmd_k: Option<bool>,
    #[prost(message, repeated, tag = "29")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    parameter_definitions: Vec<ModelParameterDefinition>,
    #[prost(message, repeated, tag = "30")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    variants: Vec<ModelVariant>,
    #[prost(string, repeated, tag = "36")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    legacy_slugs: Vec<String>,
    #[prost(int32, optional, tag = "38")]
    #[serde(skip_serializing_if = "Option::is_none")]
    named_model_section_index: Option<i32>,
    #[prost(string, optional, tag = "41")]
    #[serde(skip_serializing_if = "Option::is_none")]
    vendor_name: Option<String>,
    #[prost(message, optional, tag = "42")]
    #[serde(skip_serializing_if = "Option::is_none")]
    vendor: Option<AvailableModelVendor>,
    /// Whether Cursor may show Auto-Review (Smart Auto) for this model.
    #[prost(bool, optional, tag = "45")]
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_smart_mode_classifier: Option<bool>,
    /// Persistent channel badge shown next to each local BYOK model in Cursor's
    /// picker so local models stay distinguishable from official Cursor models.
    #[prost(message, repeated, tag = "48")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    model_picker_badges: Vec<ModelPickerBadge>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct TooltipData {
    #[prost(string, optional, tag = "7")]
    #[serde(skip_serializing_if = "Option::is_none")]
    markdown_content: Option<String>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelParameterDefinition {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(string, optional, tag = "3")]
    #[serde(skip_serializing_if = "Option::is_none")]
    markdown_tooltip: Option<String>,
    #[prost(message, optional, tag = "4")]
    #[serde(skip_serializing_if = "Option::is_none")]
    parameter_type: Option<ModelParameterType>,
    #[prost(bool, optional, tag = "5")]
    #[serde(skip_serializing_if = "Option::is_none")]
    is_cycleable_by_hotkey: Option<bool>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelParameterType {
    #[prost(message, optional, tag = "1")]
    #[serde(skip_serializing_if = "Option::is_none")]
    boolean_parameter: Option<BooleanParameter>,
    #[prost(message, optional, tag = "2")]
    #[serde(skip_serializing_if = "Option::is_none")]
    enum_parameter: Option<EnumParameter>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct BooleanParameter {
    #[prost(message, repeated, tag = "1")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    values: Vec<BooleanParameterValue>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct BooleanParameterValue {
    #[prost(string, tag = "1")]
    value: String,
    #[prost(string, optional, tag = "2")]
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[prost(bool, optional, tag = "3")]
    #[serde(skip_serializing_if = "Option::is_none")]
    increases_model_cost: Option<bool>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct EnumParameter {
    #[prost(message, repeated, tag = "1")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    values: Vec<EnumParameterValue>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct EnumParameterValue {
    #[prost(string, tag = "1")]
    value: String,
    #[prost(string, optional, tag = "2")]
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelVariant {
    #[prost(message, repeated, tag = "1")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    parameter_values: Vec<ModelParameterValue>,
    #[prost(string, tag = "2")]
    display_name: String,
    #[prost(bool, tag = "3")]
    is_max_mode: bool,
    #[prost(bool, optional, tag = "4")]
    #[serde(skip_serializing_if = "Option::is_none")]
    is_default_max_config: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    #[serde(skip_serializing_if = "Option::is_none")]
    is_default_non_max_config: Option<bool>,
    #[prost(message, optional, tag = "6")]
    #[serde(skip_serializing_if = "Option::is_none")]
    tooltip_data: Option<TooltipData>,
    #[prost(string, optional, tag = "8")]
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name_outside_picker: Option<String>,
    #[prost(string, optional, tag = "9")]
    #[serde(skip_serializing_if = "Option::is_none")]
    variant_string_representation: Option<String>,
    #[prost(string, optional, tag = "11")]
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_slug: Option<String>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelParameterValue {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    value: String,
}

/// Modeled from `aiserver.v1.AvailableModelsResponse.ModelPickerBadge` to mark
/// each local BYOK model row with its channel name in Cursor's picker.
#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelPickerBadge {
    #[prost(string, tag = "1")]
    label: String,
    #[prost(int32, tag = "2")]
    variant: i32,
    #[prost(bool, tag = "3")]
    dismiss_on_selection: bool,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct AvailableModelVendor {
    #[prost(int32, tag = "1")]
    id: i32,
    #[prost(string, tag = "2")]
    display_name: String,
}

#[derive(Clone, PartialEq, Message)]
struct UsableModelsAddition {
    #[prost(message, repeated, tag = "1")]
    models: Vec<agent::ModelDetails>,
}

#[derive(Clone, PartialEq, Message)]
struct DefaultModelResponse {
    #[prost(string, tag = "1")]
    model: String,
    #[prost(string, tag = "2")]
    thinking_model: String,
    #[prost(bool, tag = "3")]
    max_mode: bool,
    #[prost(string, tag = "4")]
    next_default_set_date: String,
}

#[derive(Clone, PartialEq, Message)]
struct DefaultModelNudgeDataResponse {
    #[prost(string, tag = "1")]
    nudge_date: String,
    #[prost(bool, tag = "2")]
    should_default_switch_on_new_chat: bool,
    #[prost(string, repeated, tag = "3")]
    models_with_no_default_switch: Vec<String>,
    #[prost(string, tag = "4")]
    conversion_model_override: String,
}

/// The catalog settings the picker publishes: the preset marked default plus
/// optional BYOK models used for local Auto-Review and commit message generation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CatalogState {
    #[serde(default)]
    default_context: ContextPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_review_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_review_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commit_message_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commit_message_reasoning_effort: Option<String>,
    #[serde(default)]
    ask_question: AskQuestionSettings,
    #[serde(default)]
    subagent_mode: SubagentMode,
    /// When true, Cursor's picker lists only this app's models (no official
    /// subscription models, and Auto is hidden).
    #[serde(default)]
    hide_official_models: bool,
}

/// The app's model picker settings, persisted next to the takeover state.
/// `RwLock` because every catalog RPC reads it and one settings call writes it.
#[derive(Debug)]
pub struct CatalogSettings {
    path: PathBuf,
    invalidate_external_caches: bool,
    state: RwLock<CatalogState>,
    persist_lock: Mutex<()>,
    default_model_tx: watch::Sender<Option<String>>,
    hide_official_models_tx: watch::Sender<bool>,
    auto_review_tx: watch::Sender<Option<String>>,
    ask_question_tx: watch::Sender<AskQuestionSettings>,
    subagent_mode_tx: watch::Sender<SubagentMode>,
}

fn normalize_optional_model(model: Option<String>) -> Option<String> {
    model
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

fn normalize_state(state: &mut CatalogState) {
    state.default_model = normalize_optional_model(state.default_model.take());
    state.auto_review_model = normalize_optional_model(state.auto_review_model.take());
    state.auto_review_reasoning_effort =
        normalize_optional_effort(state.auto_review_reasoning_effort.take());
    state.commit_message_model = normalize_optional_model(state.commit_message_model.take());
    state.commit_message_reasoning_effort =
        normalize_optional_effort(state.commit_message_reasoning_effort.take());
    state.ask_question = state.ask_question.clone().normalize();
}

pub(crate) fn normalize_optional_effort(effort: Option<String>) -> Option<String> {
    let effort = effort?.trim().to_ascii_lowercase();
    NAMED_EFFORTS
        .iter()
        .any(|(value, _)| *value == effort)
        .then_some(effort)
}

impl CatalogSettings {
    /// Loads the picker settings from the app's data directory.
    ///
    /// # Errors
    ///
    /// Fails when `~/.cursor-byok-next` cannot be resolved.
    pub fn managed() -> Result<Self> {
        let mut settings = Self::at(crate::storage::data_dir()?.join("catalog.json"));
        settings.invalidate_external_caches = true;
        Ok(settings)
    }

    /// A settings store over an explicit file, for tests. A missing or unreadable
    /// file means the default preset: the picker setting is cosmetic and must
    /// never keep Cursor from getting a model list.
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        let mut state = match fs::read_to_string(&path) {
            Ok(data) => match serde_json::from_str::<CatalogState>(&data) {
                Ok(state) => state,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        path = %path.display(),
                        "catalog.json is not valid JSON; using the default context preset"
                    );
                    CatalogState::default()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => CatalogState::default(),
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "cannot read catalog.json; using the default context preset"
                );
                CatalogState::default()
            }
        };
        normalize_state(&mut state);
        let (default_model_tx, _) = watch::channel(state.default_model.clone());
        let (hide_official_models_tx, _) = watch::channel(state.hide_official_models);
        let (auto_review_tx, _) = watch::channel(state.auto_review_model.clone());
        let (ask_question_tx, _) = watch::channel(state.ask_question.clone());
        let (subagent_mode_tx, _) = watch::channel(state.subagent_mode);
        Self {
            path,
            invalidate_external_caches: false,
            state: RwLock::new(state),
            persist_lock: Mutex::new(()),
            default_model_tx,
            hide_official_models_tx,
            auto_review_tx,
            ask_question_tx,
            subagent_mode_tx,
        }
    }

    /// The preset the picker marks default.
    pub fn default_context(&self) -> ContextPreset {
        self.state.read().default_context
    }

    /// The user-selected default BYOK model id (`custom:<provider>/<model>`), or
    /// `None` to fall back to the first configured local model.
    pub fn default_model(&self) -> Option<String> {
        self.state.read().default_model.clone()
    }

    /// Live subscription to the selected default BYOK model id.
    pub fn subscribe_default_model(&self) -> watch::Receiver<Option<String>> {
        self.default_model_tx.subscribe()
    }

    /// Live subscription to whether official Cursor models (and Auto) are hidden.
    pub fn subscribe_hide_official_models(&self) -> watch::Receiver<bool> {
        self.hide_official_models_tx.subscribe()
    }

    /// The configured BYOK model id (`custom:<provider>/<model>`) for local
    /// Auto-Review classification, or `None` when disabled.
    pub fn auto_review_model(&self) -> Option<String> {
        self.state.read().auto_review_model.clone()
    }

    /// Optional reasoning effort override for local Auto-Review classification
    /// (`"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`), or `None` for the
    /// provider's default.
    pub fn auto_review_reasoning_effort(&self) -> Option<String> {
        self.state.read().auto_review_reasoning_effort.clone()
    }

    /// The configured BYOK model id (`custom:<provider>/<model>`) for local
    /// Git commit message generation, or `None` when disabled.
    pub fn commit_message_model(&self) -> Option<String> {
        self.state.read().commit_message_model.clone()
    }

    /// Optional reasoning effort override for local Git commit message
    /// generation, or `None` for the provider's default.
    pub fn commit_message_reasoning_effort(&self) -> Option<String> {
        self.state.read().commit_message_reasoning_effort.clone()
    }

    /// Live subscription to the selected Auto-Review model id.
    pub fn subscribe_auto_review(&self) -> watch::Receiver<Option<String>> {
        self.auto_review_tx.subscribe()
    }

    /// The configured `AskQuestion` tool policy for the local loop.
    pub fn ask_question(&self) -> AskQuestionSettings {
        self.state.read().ask_question.clone()
    }

    /// Live subscription to the `AskQuestion` tool policy.
    pub fn subscribe_ask_question(&self) -> watch::Receiver<AskQuestionSettings> {
        self.ask_question_tx.subscribe()
    }

    /// The configured subagent execution mode for the local loop.
    pub fn subagent_mode(&self) -> SubagentMode {
        self.state.read().subagent_mode
    }

    /// Live subscription to the subagent execution mode.
    pub fn subscribe_subagent_mode(&self) -> watch::Receiver<SubagentMode> {
        self.subagent_mode_tx.subscribe()
    }

    /// Whether Cursor's picker should omit official subscription models.
    pub fn hide_official_models(&self) -> bool {
        self.official_models() == OfficialModels::Hidden
    }

    fn official_models(&self) -> OfficialModels {
        if self.state.read().hide_official_models {
            OfficialModels::Hidden
        } else {
            OfficialModels::Shown
        }
    }

    /// Remembers the preset, atomically, keeping it only once the write landed.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub fn set_default_context(&self, preset: ContextPreset) -> Result<()> {
        self.update_state(|state| state.default_context = preset)
    }

    /// Saves the user-selected default BYOK model id, or `None` to clear it.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub fn set_default_model(&self, model: Option<String>) -> Result<()> {
        let normalized = normalize_optional_model(model);
        self.update_state(|state| state.default_model = normalized)
    }

    /// Saves the BYOK model used for Auto-Review classification, or `None` to
    /// turn local Auto-Review off and forward upstream.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub fn set_auto_review_model(&self, model: Option<String>) -> Result<()> {
        let normalized = normalize_optional_model(model);
        self.update_state(|state| state.auto_review_model = normalized)
    }

    /// Saves the reasoning effort override for local Auto-Review classification,
    /// or `None` to omit reasoning parameters and use the provider's default.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub fn set_auto_review_reasoning_effort(&self, effort: Option<String>) -> Result<()> {
        let normalized = normalize_optional_effort(effort);
        self.update_state(|state| state.auto_review_reasoning_effort = normalized)
    }

    /// Saves the BYOK model used for local Git commit message generation, or
    /// `None` to turn local generation off and forward upstream.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub fn set_commit_message_model(&self, model: Option<String>) -> Result<()> {
        let normalized = normalize_optional_model(model);
        self.update_state(|state| state.commit_message_model = normalized)
    }

    /// Saves the reasoning effort override for local Git commit message
    /// generation, or `None` to omit reasoning parameters and use the
    /// provider's default.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub fn set_commit_message_reasoning_effort(&self, effort: Option<String>) -> Result<()> {
        let normalized = normalize_optional_effort(effort);
        self.update_state(|state| state.commit_message_reasoning_effort = normalized)
    }

    /// Saves the `AskQuestion` tool policy and broadcasts it to future local runs.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub fn set_ask_question(&self, config: AskQuestionSettings) -> Result<()> {
        let normalized = config.normalize();
        self.update_state(|state| state.ask_question = normalized)
    }

    /// Saves the subagent execution mode and broadcasts it to future local runs.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub fn set_subagent_mode(&self, mode: SubagentMode) -> Result<()> {
        self.update_state(|state| state.subagent_mode = mode)
    }

    /// Saves whether Cursor's picker omits official subscription models.
    /// Catalog handlers read the same instance on the next RPC; Cursor has to
    /// refresh the picker to see the change.
    ///
    /// # Errors
    ///
    /// Fails when the directory cannot be created, the state cannot be
    /// serialized, or the file cannot be written.
    pub(crate) fn set_official_models(&self, models: OfficialModels) -> Result<()> {
        self.update_state(|state| state.hide_official_models = models.hidden())
    }

    pub(crate) fn export_state(&self) -> CatalogState {
        self.state.read().clone()
    }

    pub(crate) fn snapshot_for_rollback(&self) -> Result<CatalogRollbackSnapshot> {
        let _persist = self.persist_lock.lock();
        let state = self.state.read().clone();
        let disk_bytes = match fs::read(&self.path) {
            Ok(data) => Some(data),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        Ok(CatalogRollbackSnapshot { state, disk_bytes })
    }

    pub(crate) fn restore_rollback(&self, snapshot: CatalogRollbackSnapshot) -> Result<()> {
        let persist = self.persist_lock.lock();
        match snapshot.disk_bytes.as_deref() {
            Some(data) => {
                if let Some(parent) = self.path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                crate::storage::write(&self.path, data)?;
            }
            None => match fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
        }
        let default_model = snapshot.state.default_model.clone();
        let official_models = if snapshot.state.hide_official_models {
            OfficialModels::Hidden
        } else {
            OfficialModels::Shown
        };
        let auto_review = snapshot.state.auto_review_model.clone();
        let ask_question = snapshot.state.ask_question.clone();
        let subagent_mode = snapshot.state.subagent_mode;
        *self.state.write() = snapshot.state;
        self.broadcast_watches(
            default_model,
            official_models,
            auto_review,
            ask_question,
            subagent_mode,
        );
        drop(persist);
        if self.invalidate_external_caches {
            invalidate_molten_model_catalog_cache();
        }
        Ok(())
    }

    pub(crate) fn replace_state(&self, mut next: CatalogState) -> Result<()> {
        normalize_state(&mut next);
        self.update_state(|state| *state = next)
    }

    fn update_state(&self, mutate: impl FnOnce(&mut CatalogState)) -> Result<()> {
        let persist = self.persist_lock.lock();
        let mut state = self.state.read().clone();
        mutate(&mut state);
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut data = serde_json::to_vec_pretty(&state)?;
        data.push(b'\n');
        crate::storage::write(&self.path, &data)?;
        let default_model = state.default_model.clone();
        let official_models = if state.hide_official_models {
            OfficialModels::Hidden
        } else {
            OfficialModels::Shown
        };
        let auto_review = state.auto_review_model.clone();
        let ask_question = state.ask_question.clone();
        let subagent_mode = state.subagent_mode;
        *self.state.write() = state;
        self.broadcast_watches(
            default_model,
            official_models,
            auto_review,
            ask_question,
            subagent_mode,
        );
        drop(persist);
        if self.invalidate_external_caches {
            invalidate_molten_model_catalog_cache();
        }
        Ok(())
    }

    fn broadcast_watches(
        &self,
        default_model: Option<String>,
        official_models: OfficialModels,
        auto_review: Option<String>,
        ask_question: AskQuestionSettings,
        subagent_mode: SubagentMode,
    ) {
        let hide_official_models = official_models.hidden();
        self.default_model_tx.send_if_modified(|current| {
            if *current == default_model {
                false
            } else {
                *current = default_model;
                true
            }
        });
        self.hide_official_models_tx.send_if_modified(|current| {
            if *current == hide_official_models {
                false
            } else {
                *current = hide_official_models;
                true
            }
        });
        self.auto_review_tx.send_if_modified(|current| {
            if *current == auto_review {
                false
            } else {
                *current = auto_review;
                true
            }
        });
        self.ask_question_tx.send_if_modified(|current| {
            if *current == ask_question {
                false
            } else {
                *current = ask_question;
                true
            }
        });
        self.subagent_mode_tx.send_if_modified(|current| {
            if *current == subagent_mode {
                false
            } else {
                *current = subagent_mode;
                true
            }
        });
    }
}

/// Raw pre-import catalog state used to roll back a partially failed backup import.
pub(crate) struct CatalogRollbackSnapshot {
    state: CatalogState,
    disk_bytes: Option<Vec<u8>>,
}

/// The one picker-settings instance of this process.
///
/// The backend answers Cursor's catalog RPCs from it and the settings screen
/// writes it, so both sides must observe the same in-memory state instead of
/// two readers of one file disagreeing until the next launch.
static SHARED: std::sync::OnceLock<Arc<CatalogSettings>> = std::sync::OnceLock::new();

/// The process-wide settings, loaded on first use.
///
/// # Errors
///
/// Fails the first time when `~/.cursor-byok-next` cannot be resolved.
pub fn shared_settings() -> Result<Arc<CatalogSettings>> {
    if let Some(settings) = SHARED.get() {
        return Ok(Arc::clone(settings));
    }
    let settings = Arc::new(CatalogSettings::managed()?);
    Ok(Arc::clone(SHARED.get_or_init(|| settings)))
}

/// Merges the configured local models into Cursor's `AvailableModels`, using
/// token-scoped official catalog caching on transient failures and failing
/// closed for real accounts when no official catalog has been cached yet.
pub async fn available_models(
    Extension(providers): Extension<ProviderStore>,
    Extension(proxy): Extension<CursorProxy>,
    Extension(settings): Extension<Arc<CatalogSettings>>,
    Extension(official_catalog): Extension<OfficialCatalog>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    available_models_with_timeouts(
        providers,
        proxy,
        settings,
        official_catalog,
        request,
        CATALOG_WARM_UPSTREAM_TIMEOUT,
        CATALOG_COLD_UPSTREAM_TIMEOUT,
    )
    .await
}

async fn available_models_with_timeouts(
    providers: ProviderStore,
    proxy: CursorProxy,
    settings: Arc<CatalogSettings>,
    official_catalog: OfficialCatalog,
    request: Request<Body>,
    warm_timeout: Duration,
    cold_timeout: Duration,
) -> Result<Response<Body>> {
    let local_auth = harness::request_uses_local_cursor_token(request.headers());
    let format = super::ConnectFormat::from_headers(request.headers());
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, REQUEST_LIMIT)
        .await
        .map_err(|_| Error::Protocol("Cannot read AvailableModels request".into()))?;
    if let Err(error) = require_user_scope(&body, format) {
        if local_auth {
            return Err(error);
        }
        return proxy::forward_bytes(&proxy, parts, body).await;
    }

    let local_models = providers.configured_models();
    tracing::info!(
        local_model_count = local_models.len(),
        "appending local models to Cursor AvailableModels"
    );
    let addition = build_available_models_addition(&providers, &settings, &local_models);
    let official_models = settings.official_models();
    if official_models == OfficialModels::Hidden {
        tracing::info!("hiding Cursor official models; publishing local catalog only");
        return local_catalog_response(&addition, format);
    }
    if local_auth {
        return local_catalog_response(&addition, format);
    }

    let token = OfficialCatalog::token_key(&parts.headers);
    let cursor_auth = CursorAuth::from_headers(&parts.headers);
    let byok_hashes: HashSet<String> = local_models.iter().map(|model| model.id.clone()).collect();
    let has_cache = match format {
        super::ConnectFormat::Proto => official_catalog
            .cached_available_models_payload(token)
            .is_some(),
        super::ConnectFormat::Json => official_catalog
            .cached_available_models_json(token)
            .is_some(),
    };
    let timeout = if has_cache {
        warm_timeout
    } else {
        cold_timeout
    };
    let request = Request::from_parts(parts, Body::from(body));
    match proxy::forward_buffered_with_timeout(&proxy, request, timeout).await {
        Ok(upstream) => merge_available_models(
            upstream,
            &addition,
            format,
            &official_catalog,
            token,
            &byok_hashes,
            cursor_auth,
        ),
        Err(error) => {
            tracing::warn!(%error, "Cursor AvailableModels upstream unavailable");
            fallback_available_models(
                &official_catalog,
                token,
                &byok_hashes,
                &addition,
                format,
                cursor_auth,
            )
        }
    }
}

/// Merges the configured local models into `GetUsableModels`, which is what the CLI reads.
pub async fn usable_models(
    Extension(providers): Extension<ProviderStore>,
    Extension(proxy): Extension<CursorProxy>,
    Extension(settings): Extension<Arc<CatalogSettings>>,
    Extension(official_catalog): Extension<OfficialCatalog>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    usable_models_with_timeouts(
        providers,
        proxy,
        settings,
        official_catalog,
        request,
        CATALOG_WARM_UPSTREAM_TIMEOUT,
        CATALOG_COLD_UPSTREAM_TIMEOUT,
    )
    .await
}

async fn usable_models_with_timeouts(
    providers: ProviderStore,
    proxy: CursorProxy,
    settings: Arc<CatalogSettings>,
    official_catalog: OfficialCatalog,
    request: Request<Body>,
    warm_timeout: Duration,
    cold_timeout: Duration,
) -> Result<Response<Body>> {
    let local_auth = harness::request_uses_local_cursor_token(request.headers());
    let local_models = providers.configured_models();
    tracing::info!(
        local_model_count = local_models.len(),
        "appending local models to Cursor GetUsableModels"
    );
    let local = usable_models_addition(&local_models).encode_to_vec();
    if settings.official_models() == OfficialModels::Hidden || local_auth {
        super::read_body(request.into_body()).await?;
        if settings.official_models() == OfficialModels::Hidden {
            tracing::info!("hiding Cursor official models; publishing local GetUsableModels only");
        }
        return Ok(local_proto_response(local));
    }

    let token = OfficialCatalog::token_key(request.headers());
    let cursor_auth = CursorAuth::from_headers(request.headers());
    let timeout = if official_catalog
        .cached_usable_models_payload(token)
        .is_some()
    {
        warm_timeout
    } else {
        cold_timeout
    };
    match proxy::forward_buffered_with_timeout(&proxy, request, timeout).await {
        Ok(upstream) => merge_usable_models(upstream, local, &official_catalog, token, cursor_auth),
        Err(error) => {
            tracing::warn!(%error, "Cursor GetUsableModels upstream unavailable");
            Ok(fallback_usable_models(&official_catalog, token, local))
        }
    }
}

pub(crate) fn select_default_local_model<'a>(
    local_models: &'a [CatalogModel],
    preferred: Option<&str>,
) -> Option<&'a CatalogModel> {
    preferred
        .and_then(|id| local_models.iter().find(|model| model.id == id))
        .or_else(|| local_models.first())
}

/// Answers `GetDefaultModelForCli` with the selected (or first) configured local
/// model, or forwards upstream when no local models are configured on a real Cursor account.
pub async fn default_model_for_cli(
    Extension(providers): Extension<ProviderStore>,
    Extension(settings): Extension<Arc<CatalogSettings>>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let local_auth = harness::request_uses_local_cursor_token(request.headers());
    let local_models = providers.configured_models();
    if !local_auth && local_models.is_empty() {
        return proxy::forward_request(&proxy, request).await;
    }
    super::read_body(request.into_body()).await?;
    let preferred = settings.default_model();
    Ok(local_proto_response(
        agent::GetDefaultModelForCliResponse {
            model: select_default_local_model(&local_models, preferred.as_deref())
                .map(usable_plugin_model),
        }
        .encode_to_vec(),
    ))
}

/// Answers `GetDefaultModel` with the selected (or first) configured local model,
/// or forwards upstream when no local models are configured on a real Cursor account.
pub async fn default_model(
    Extension(providers): Extension<ProviderStore>,
    Extension(settings): Extension<Arc<CatalogSettings>>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let local_auth = harness::request_uses_local_cursor_token(request.headers());
    let local_models = providers.configured_models();
    if !local_auth && local_models.is_empty() {
        return proxy::forward_request(&proxy, request).await;
    }
    super::read_body(request.into_body()).await?;
    let preferred = settings.default_model();
    let model = select_default_local_model(&local_models, preferred.as_deref())
        .map(|model| model.id.clone())
        .unwrap_or_default();
    Ok(local_proto_response(
        DefaultModelResponse {
            thinking_model: model.clone(),
            model,
            max_mode: false,
            next_default_set_date: String::new(),
        }
        .encode_to_vec(),
    ))
}

/// Answers `GetDefaultModelNudgeData`: no nudge, and every local model exempt
/// from a default switch, or forwards upstream when no local models are configured
/// on a real Cursor account.
pub async fn default_model_nudge(
    Extension(providers): Extension<ProviderStore>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let local_auth = harness::request_uses_local_cursor_token(request.headers());
    let local_models = providers.configured_models();
    if !local_auth && local_models.is_empty() {
        return proxy::forward_request(&proxy, request).await;
    }
    super::read_body(request.into_body()).await?;
    Ok(local_proto_response(
        DefaultModelNudgeDataResponse {
            nudge_date: "0".into(),
            should_default_switch_on_new_chat: false,
            models_with_no_default_switch: local_models
                .iter()
                .map(|model| model.id.clone())
                .collect(),
            conversion_model_override: String::new(),
        }
        .encode_to_vec(),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorAuth {
    RealAccount,
    Anonymous,
}

impl CursorAuth {
    fn from_headers(headers: &axum::http::HeaderMap) -> Self {
        if headers.contains_key(header::AUTHORIZATION) || headers.contains_key(header::COOKIE) {
            Self::RealAccount
        } else {
            Self::Anonymous
        }
    }

    const fn is_real_account(self) -> bool {
        matches!(self, Self::RealAccount)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WireFraming {
    Raw,
    ConnectFrame,
}

fn is_auth_rejection(status: StatusCode) -> bool {
    matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
}

fn is_transient_catalog_status(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        )
}

fn merge_available_models(
    upstream: proxy::BufferedResponse,
    addition: &AvailableModelsAddition,
    format: super::ConnectFormat,
    catalog: &OfficialCatalog,
    token: TokenKey,
    byok_hashes: &HashSet<String>,
    cursor_auth: CursorAuth,
) -> Result<Response<Body>> {
    if !upstream.status.is_success() {
        if is_auth_rejection(upstream.status) {
            catalog.forget_token(token);
            tracing::warn!(
                status = %upstream.status,
                "Cursor AvailableModels upstream rejected credentials; evicted cached official catalog"
            );
            return if cursor_auth.is_real_account() {
                Ok(upstream.into_response())
            } else {
                local_catalog_response(addition, format)
            };
        }
        if !is_transient_catalog_status(upstream.status) {
            tracing::warn!(
                status = %upstream.status,
                "Cursor AvailableModels upstream returned non-transient error; passing through"
            );
            return Ok(upstream.into_response());
        }
        tracing::warn!(
            status = %upstream.status,
            "Cursor AvailableModels upstream transiently rejected request"
        );
        return fallback_available_models(
            catalog,
            token,
            byok_hashes,
            addition,
            format,
            cursor_auth,
        );
    }

    match format {
        super::ConnectFormat::Proto => merge_available_models_proto(
            upstream,
            addition,
            catalog,
            token,
            byok_hashes,
            cursor_auth,
        ),
        super::ConnectFormat::Json => merge_available_models_json(
            upstream,
            addition,
            catalog,
            token,
            byok_hashes,
            cursor_auth,
        ),
    }
}

fn merge_available_models_proto(
    mut upstream: proxy::BufferedResponse,
    addition: &AvailableModelsAddition,
    catalog: &OfficialCatalog,
    token: TokenKey,
    byok_hashes: &HashSet<String>,
    cursor_auth: CursorAuth,
) -> Result<Response<Body>> {
    let (framed, payload) = match unwrap_unary_payload(
        &upstream.body,
        MAX_CATALOG_DECOMPRESSED_BYTES,
    ) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                %error,
                "Cursor model catalog frame unsupported for BYOK merge; failing open with upstream response"
            );
            return Ok(upstream.into_response());
        }
    };
    if !official_catalog::has_official_models(&payload) {
        tracing::warn!("Cursor AvailableModels returned no official models");
        return fallback_available_models(
            catalog,
            token,
            byok_hashes,
            addition,
            super::ConnectFormat::Proto,
            cursor_auth,
        );
    }
    catalog.remember_available_models_payload(token, &payload);
    if let Ok(slugs) = official_catalog::slugs_from_available_models_payload(&payload, byok_hashes)
        && !slugs.is_empty()
    {
        catalog.remember_available_models(token, slugs);
    }
    let extra = addition.encode_to_vec();
    let framing = if framed {
        upstream.headers.remove("connect-content-encoding");
        WireFraming::ConnectFrame
    } else {
        WireFraming::Raw
    };
    let body = append_catalog_bytes(framing, &payload, &extra)?;
    Ok(upstream.with_body(body))
}

fn merge_available_models_json(
    upstream: proxy::BufferedResponse,
    addition: &AvailableModelsAddition,
    catalog: &OfficialCatalog,
    token: TokenKey,
    byok_hashes: &HashSet<String>,
    cursor_auth: CursorAuth,
) -> Result<Response<Body>> {
    if !official_catalog::has_official_models_json(&upstream.body) {
        tracing::warn!("Cursor AvailableModels JSON returned no official models");
        return fallback_available_models(
            catalog,
            token,
            byok_hashes,
            addition,
            super::ConnectFormat::Json,
            cursor_auth,
        );
    }
    catalog.remember_available_models_json(token, upstream.body.clone());
    let slugs = official_catalog::slugs_from_available_models_json(&upstream.body, byok_hashes);
    if !slugs.is_empty() {
        catalog.remember_available_models(token, slugs);
    }
    let Ok(merged) = merge_json_catalog(&upstream.body, addition) else {
        tracing::warn!(
            "Cursor model catalog upstream JSON could not be merged; failing open with upstream response"
        );
        return Ok(upstream.into_response());
    };
    Ok(upstream.with_body(merged.into()))
}

fn fallback_available_models(
    catalog: &OfficialCatalog,
    token: TokenKey,
    byok_hashes: &HashSet<String>,
    addition: &AvailableModelsAddition,
    format: super::ConnectFormat,
    cursor_auth: CursorAuth,
) -> Result<Response<Body>> {
    match format {
        super::ConnectFormat::Proto => {
            if let Some(official) = catalog.cached_available_models_payload(token) {
                catalog.seed_from_persisted_catalog(token, byok_hashes);
                let local = addition.encode_to_vec();
                tracing::warn!(
                    official_bytes = official.len(),
                    local_bytes = local.len(),
                    "serving cached official Cursor catalog merged with live BYOK models"
                );
                let merged = append_catalog_bytes(WireFraming::Raw, &official, &local)?;
                return Ok(local_proto_response(merged));
            }
        }
        super::ConnectFormat::Json => {
            if let Some(official) = catalog.cached_available_models_json(token) {
                let slugs =
                    official_catalog::slugs_from_available_models_json(&official, byok_hashes);
                if !slugs.is_empty() {
                    catalog.remember_available_models(token, slugs);
                }
                if let Ok(merged) = merge_json_catalog(&official, addition) {
                    tracing::warn!(
                        official_bytes = official.len(),
                        merged_bytes = merged.len(),
                        "serving cached official Cursor JSON catalog merged with live BYOK models"
                    );
                    return Ok(local_json_bytes_response(merged));
                }
            }
        }
    }
    if cursor_auth.is_real_account() {
        return Err(missing_catalog_error());
    }
    tracing::warn!("serving local-only Cursor catalog for unauthenticated or local-token request");
    local_catalog_response(addition, format)
}

/// Refuses to answer a real Cursor account with a partial local-only catalog.
/// Cursor prunes every hidden model missing from a successful 200 response, so
/// a local-only fallback would silently reset `aiSettings.modelOverrideDisabled`.
fn missing_catalog_error() -> Error {
    tracing::error!(
        "no complete official Cursor catalog is cached; refusing to serve a partial catalog that would reset model preferences"
    );
    Error::Provider(
        "Cursor AvailableModels is unavailable and no official catalog is cached".into(),
    )
}

fn merge_usable_models(
    mut upstream: proxy::BufferedResponse,
    extra: Vec<u8>,
    catalog: &OfficialCatalog,
    token: TokenKey,
    cursor_auth: CursorAuth,
) -> Result<Response<Body>> {
    if !upstream.status.is_success() {
        if is_auth_rejection(upstream.status) {
            catalog.forget_token(token);
            tracing::warn!(
                status = %upstream.status,
                "Cursor GetUsableModels upstream rejected credentials; evicted cached official catalog"
            );
            return if cursor_auth.is_real_account() {
                Ok(upstream.into_response())
            } else {
                Ok(local_proto_response(extra))
            };
        }
        if !is_transient_catalog_status(upstream.status) {
            tracing::warn!(
                status = %upstream.status,
                "Cursor GetUsableModels upstream returned non-transient error; passing through"
            );
            return Ok(upstream.into_response());
        }
        tracing::warn!(
            status = %upstream.status,
            "Cursor GetUsableModels upstream transiently rejected request"
        );
        return Ok(fallback_usable_models(catalog, token, extra));
    }
    let (framed, payload) = match unwrap_unary_payload(
        &upstream.body,
        MAX_CATALOG_DECOMPRESSED_BYTES,
    ) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                %error,
                "Cursor model catalog frame unsupported for BYOK merge; failing open with upstream response"
            );
            return Ok(upstream.into_response());
        }
    };
    if official_catalog::has_usable_models(&payload) {
        catalog.remember_usable_models_payload(token, &payload);
    }
    let framing = if framed {
        upstream.headers.remove("connect-content-encoding");
        WireFraming::ConnectFrame
    } else {
        WireFraming::Raw
    };
    let body = append_catalog_bytes(framing, &payload, &extra)?;
    Ok(upstream.with_body(body))
}

fn fallback_usable_models(
    catalog: &OfficialCatalog,
    token: TokenKey,
    local: Vec<u8>,
) -> Response<Body> {
    if let Some(official) = catalog.cached_usable_models_payload(token) {
        tracing::warn!(
            official_bytes = official.len(),
            local_bytes = local.len(),
            "serving cached official Cursor usable models merged with live BYOK models"
        );
        if let Ok(merged) = append_catalog_bytes(WireFraming::Raw, &official, &local) {
            return local_proto_response(merged);
        }
    }
    tracing::warn!("Cursor GetUsableModels using local catalog");
    local_proto_response(local)
}

fn append_catalog_bytes(framing: WireFraming, payload: &[u8], extra: &[u8]) -> Result<Bytes> {
    let total = payload
        .len()
        .checked_add(extra.len())
        .ok_or_else(|| Error::Protocol("catalog response size overflow".into()))?;
    match framing {
        WireFraming::ConnectFrame => {
            let len_u32 = u32::try_from(total)
                .map_err(|_| Error::Protocol("catalog Connect frame exceeds 4 GiB".into()))?;
            let mut merged = BytesMut::with_capacity(5 + total);
            merged.put_u8(0);
            merged.put_u32(len_u32);
            merged.extend_from_slice(payload);
            merged.extend_from_slice(extra);
            Ok(merged.freeze())
        }
        WireFraming::Raw => {
            let mut merged = BytesMut::with_capacity(total);
            merged.extend_from_slice(payload);
            merged.extend_from_slice(extra);
            Ok(merged.freeze())
        }
    }
}

fn local_catalog_response(
    addition: &AvailableModelsAddition,
    format: super::ConnectFormat,
) -> Result<Response<Body>> {
    match format {
        super::ConnectFormat::Json => {
            let mut response = super::json_response(addition)?;
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(response)
        }
        super::ConnectFormat::Proto => Ok(local_proto_response(addition.encode_to_vec())),
    }
}

fn local_proto_response(body: impl Into<Bytes>) -> Response<Body> {
    let mut response = super::proto_bytes_response(body);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn local_json_bytes_response(body: impl Into<Bytes>) -> Response<Body> {
    let mut response = super::json_bytes_response(body);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn merge_json_catalog(upstream_body: &[u8], addition: &AvailableModelsAddition) -> Result<Vec<u8>> {
    let mut root: serde_json::Value = serde_json::from_slice(upstream_body)?;
    let Some(root_map) = root.as_object_mut() else {
        return Err(crate::Error::Protocol(
            "AvailableModels JSON response must be an object".into(),
        ));
    };
    let serde_json::Value::Object(mut extra) = serde_json::to_value(addition)? else {
        return Ok(serde_json::to_vec(&root)?);
    };
    for key in ["modelNames", "models"] {
        if let Some(serde_json::Value::Array(items)) = extra.remove(key) {
            let entry = root_map
                .entry(key)
                .or_insert_with(|| serde_json::Value::Array(Vec::new()));
            if let Some(target) = entry.as_array_mut() {
                target.extend(items);
            } else {
                *entry = serde_json::Value::Array(items);
            }
        }
    }
    for (key, value) in extra {
        root_map.insert(key, value);
    }
    Ok(serde_json::to_vec(&root)?)
}

/// Whether a variant turns on the "Fast" cost tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FastMode {
    Off,
    On,
}

impl FastMode {
    const ALL: [Self; 2] = [Self::Off, Self::On];

    const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmartModeClassifier {
    Off,
    Supported,
}

impl SmartModeClassifier {
    const fn wire_value(self) -> Option<bool> {
        match self {
            Self::Off => None,
            Self::Supported => Some(true),
        }
    }
}

/// Whether Cursor's picker includes the official subscription catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OfficialModels {
    Shown,
    Hidden,
}

impl OfficialModels {
    const fn hidden(self) -> bool {
        matches!(self, Self::Hidden)
    }
}

fn build_available_models_addition(
    providers: &ProviderStore,
    settings: &CatalogSettings,
    local_models: &[CatalogModel],
) -> AvailableModelsAddition {
    let default_context = settings.default_context();
    let smart_mode = if settings
        .auto_review_model()
        .as_deref()
        .is_some_and(|id| providers.auto_review_model(id).is_some())
    {
        SmartModeClassifier::Supported
    } else {
        SmartModeClassifier::Off
    };
    available_models_addition(
        local_models,
        default_context,
        smart_mode,
        settings.official_models(),
    )
}

/// Deterministic 16-hex fingerprint of the live local picker catalog.
///
/// Embedded into `BootstrapStatsig` so Cursor detects model/channel/picker
/// edits on its 30s poll and immediately re-fetches `AvailableModels`. Hashes
/// the picker-visible inputs directly instead of allocating expanded variants.
pub(crate) fn catalog_revision(providers: &ProviderStore, settings: &CatalogSettings) -> String {
    use sha2::{Digest, Sha256};

    fn hash_str(hasher: &mut Sha256, value: &str) {
        let len = u64::try_from(value.len()).unwrap_or(u64::MAX);
        hasher.update(len.to_le_bytes());
        hasher.update(value.as_bytes());
    }

    fn hash_opt_str(hasher: &mut Sha256, value: Option<&str>) {
        match value {
            Some(text) => {
                hasher.update([1_u8]);
                hash_str(hasher, text);
            }
            None => hasher.update([0_u8]),
        }
    }

    let local_models = providers.configured_models();
    let smart_mode = settings
        .auto_review_model()
        .as_deref()
        .is_some_and(|id| providers.auto_review_model(id).is_some());

    let mut hasher = Sha256::new();
    hash_str(&mut hasher, settings.default_context().value());
    hasher.update([u8::from(settings.official_models().hidden())]);
    hasher.update([u8::from(smart_mode)]);
    let count = u64::try_from(local_models.len()).unwrap_or(u64::MAX);
    hasher.update(count.to_le_bytes());
    for model in &local_models {
        hash_str(&mut hasher, &model.id);
        hash_str(&mut hasher, &model.model_id);
        hash_str(&mut hasher, &model.display_name);
        hash_opt_str(&mut hasher, model.description.as_deref());
        hash_str(&mut hasher, &model.provider_type);
        hasher.update([
            u8::from(model.images),
            u8::from(model.fast),
            u8::from(model.fast && model.default_fast),
        ]);
        match model.context_window {
            Some(tokens) => {
                hasher.update([1_u8]);
                hasher.update(tokens.to_le_bytes());
            }
            None => hasher.update([0_u8]),
        }
        match model.efforts.as_deref() {
            Some(efforts) => {
                hasher.update([1_u8]);
                let effort_count = u64::try_from(efforts.len()).unwrap_or(u64::MAX);
                hasher.update(effort_count.to_le_bytes());
                for effort in efforts {
                    hash_str(&mut hasher, effort);
                }
            }
            None => hasher.update([0_u8]),
        }
        hash_opt_str(&mut hasher, model.default_context.as_deref());
        hash_opt_str(&mut hasher, model.default_effort.as_deref());
    }
    hex::encode(&hasher.finalize()[..8])
}

fn available_models_addition(
    local_models: &[CatalogModel],
    default_context: ContextPreset,
    smart_mode: SmartModeClassifier,
    official_models: OfficialModels,
) -> AvailableModelsAddition {
    let local_only = official_models.hidden();
    AvailableModelsAddition {
        model_names: local_models.iter().map(|model| model.id.clone()).collect(),
        models: local_models
            .iter()
            .map(|model| available_plugin_model(model, default_context, smart_mode))
            .collect(),
        use_model_parameters: local_only,
        display_configuration: local_only.then_some(ModelPickerDisplayConfiguration {
            routed_model_view_config: Some(RoutedModelViewConfig {
                hide_routed_model_view: Some(true),
            }),
        }),
    }
}

fn usable_models_addition(local_models: &[CatalogModel]) -> UsableModelsAddition {
    UsableModelsAddition {
        models: local_models.iter().map(usable_plugin_model).collect(),
    }
}

fn available_plugin_model(
    model: &CatalogModel,
    default_context: ContextPreset,
    smart_mode: SmartModeClassifier,
) -> AvailableModel {
    let tooltip = TooltipData {
        markdown_content: model.description.clone(),
    };
    let variants = model_variants(model, &tooltip, default_context);
    let legacy_slugs = variants
        .iter()
        .filter_map(|variant| variant.legacy_slug.clone())
        .collect();
    AvailableModel {
        name: model.id.clone(),
        default_on: true,
        supports_agent: Some(true),
        degradation_status: Some(DEGRADATION_NONE),
        tooltip_data: Some(tooltip.clone()),
        supports_thinking: Some(true),
        supports_images: Some(model.images),
        supports_max_mode: Some(false),
        client_display_name: Some(model.display_name.clone()),
        server_model_name: Some(model.id.clone()),
        supports_non_max_mode: Some(true),
        tooltip_data_for_max_mode: Some(tooltip),
        is_recommended_for_background_composer: Some(false),
        supports_plan_mode: Some(true),
        inputbox_short_model_name: Some(model.display_name.clone()),
        supports_sandboxing: Some(true),
        supports_cmd_k: Some(false),
        parameter_definitions: model_parameters(model),
        variants,
        legacy_slugs,
        named_model_section_index: Some(NAMED_MODEL_SECTION),
        vendor_name: Some(model.provider_type.clone()),
        vendor: Some(AvailableModelVendor {
            id: VENDOR_ID_BYOK,
            display_name: model.provider_type.clone(),
        }),
        supports_smart_mode_classifier: smart_mode.wire_value(),
        model_picker_badges: vec![model_picker_badge(model)],
    }
}

fn model_picker_badge(model: &CatalogModel) -> ModelPickerBadge {
    let provider = model.provider_type.trim();
    let label = if provider.is_empty() {
        FALLBACK_BYOK_BADGE_LABEL
    } else {
        provider
    };
    ModelPickerBadge {
        label: label.to_owned(),
        variant: BADGE_VARIANT_ACCENT,
        dismiss_on_selection: false,
    }
}

fn model_parameters(model: &CatalogModel) -> Vec<ModelParameterDefinition> {
    let mut parameters = vec![ModelParameterDefinition {
        id: "context".into(),
        name: "Context".into(),
        markdown_tooltip: Some("Context size used to trigger conversation compaction.".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: None,
            enum_parameter: Some(EnumParameter {
                values: allowed_contexts(model)
                    .into_iter()
                    .map(|choice| EnumParameterValue {
                        value: choice.value().into(),
                        display_name: Some(choice.label().into()),
                    })
                    .collect(),
            }),
        }),
        is_cycleable_by_hotkey: Some(false),
    }];
    // Cursor only shows the effort picker when the model declares the parameter,
    // so every local model advertises it, narrowed to the levels it offers.
    parameters.push(ModelParameterDefinition {
        id: "reasoning".into(),
        name: "Effort".into(),
        markdown_tooltip: Some("Effort the model uses to generate its response.".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: None,
            enum_parameter: Some(EnumParameter {
                values: allowed_efforts(model)
                    .into_iter()
                    .map(|(value, display_name)| EnumParameterValue {
                        value: value.into(),
                        display_name: Some(display_name.into()),
                    })
                    .collect(),
            }),
        }),
        is_cycleable_by_hotkey: Some(true),
    });
    let mut fast_values = vec![BooleanParameterValue {
        value: "false".into(),
        display_name: None,
        increases_model_cost: None,
    }];
    if model.fast {
        fast_values.push(BooleanParameterValue {
            value: "true".into(),
            display_name: Some("Fast".into()),
            increases_model_cost: Some(true),
        });
    }
    parameters.push(ModelParameterDefinition {
        id: "fast".into(),
        name: "Fast".into(),
        markdown_tooltip: Some("Significantly faster but consumes more usage".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: Some(BooleanParameter {
                values: fast_values,
            }),
            enum_parameter: None,
        }),
        is_cycleable_by_hotkey: Some(false),
    });
    parameters
}

/// The context choices the picker offers for a model.
///
/// The presets that fit the model's window come first. When that window is not
/// one of them, it follows as the picker's custom row, so the fullest size the
/// model accepts stays selectable (a 922K model gets `922K (Custom)`).
fn allowed_contexts(model: &CatalogModel) -> Vec<ContextChoice> {
    let mut choices: Vec<ContextChoice> = ContextPreset::ALL
        .into_iter()
        .filter(|preset| {
            model
                .context_window
                .is_none_or(|tokens| preset.tokens() <= tokens)
        })
        .map(ContextChoice::preset)
        .collect();
    if let Some(tokens) = model.context_window
        && !ContextPreset::ALL
            .iter()
            .any(|preset| preset.tokens() == tokens)
    {
        choices.push(ContextChoice::window(tokens));
    }
    choices
}

/// The reasoning levels a model offers, in the picker's canonical order.
/// `"default"` (provider default) and `"none"` (Off) are always offered first,
/// followed by the model's supported named reasoning levels.
fn allowed_efforts(model: &CatalogModel) -> Vec<(&'static str, &'static str)> {
    let mut efforts = BASE_EFFORTS.to_vec();
    let Some(configured) = model.efforts.as_ref() else {
        efforts.extend_from_slice(&NAMED_EFFORTS);
        return efforts;
    };
    let allowed: Vec<(&'static str, &'static str)> = NAMED_EFFORTS
        .iter()
        .copied()
        .filter(|(value, _)| configured.iter().any(|effort| effort == value))
        .collect();
    if allowed.is_empty() {
        efforts.extend_from_slice(&NAMED_EFFORTS);
    } else {
        efforts.extend(allowed);
    }
    efforts
}

/// The naming context shared by every variant of one model.
struct VariantLabels<'a> {
    name: &'a str,
    display_name: &'a str,
    context: &'a ContextChoice,
    /// Token count of the context choice marked default; its variant carries the bare model name.
    default_context_tokens: u64,
    /// The effort marked default (`"default"` or a per-model default effort preset).
    default_effort: &'a str,
    /// Whether the default variant enables the Fast tier (only true when `model.fast` is also true).
    default_fast: bool,
}

/// The two axes a variant selects on: reasoning effort and the Fast tier.
#[derive(Clone, Copy)]
struct VariantSelection<'a> {
    effort: (&'a str, &'a str),
    fast: FastMode,
}

fn resolve_default_context_tokens(
    model: &CatalogModel,
    contexts: &[ContextChoice],
    default_context: ContextPreset,
) -> u64 {
    // Guarantee every model has a default context variant even when its
    // configured window is smaller than the global default preset (e.g., 128K
    // when the global default is 200K, or 356K when the global default is 500K).
    let fallback = if contexts
        .iter()
        .any(|choice| choice.tokens() == default_context.tokens())
    {
        default_context.tokens()
    } else {
        contexts
            .iter()
            .map(ContextChoice::tokens)
            .max()
            .unwrap_or_else(|| default_context.tokens())
    };
    let Some(configured) = model.default_context.as_deref() else {
        return fallback;
    };
    let matched = contexts
        .iter()
        .find(|choice| choice.value().eq_ignore_ascii_case(configured))
        .or_else(|| {
            crate::model::parse_token_count(configured)
                .and_then(|tokens| contexts.iter().find(|choice| choice.tokens() == tokens))
        });
    if let Some(choice) = matched {
        choice.tokens()
    } else {
        tracing::warn!(
            model_id = %model.id,
            default_context = configured,
            context_window = ?model.context_window,
            fallback_tokens = fallback,
            "model defaultContext preset is not supported by its context choices; falling back"
        );
        fallback
    }
}

fn resolve_default_effort<'a>(model: &CatalogModel, efforts: &[(&'a str, &'a str)]) -> &'a str {
    let Some(configured) = model.default_effort.as_deref() else {
        return DEFAULT_EFFORT;
    };
    if let Some((value, _)) = efforts
        .iter()
        .find(|(value, _)| value.eq_ignore_ascii_case(configured))
    {
        value
    } else {
        tracing::warn!(
            model_id = %model.id,
            default_effort = configured,
            allowed_efforts = ?model.efforts,
            "model defaultEffort preset is not supported by its reasoning levels; falling back to default"
        );
        DEFAULT_EFFORT
    }
}

fn resolve_default_fast(model: &CatalogModel) -> bool {
    if model.default_fast && !model.fast {
        tracing::warn!(
            model_id = %model.id,
            "model defaultFast preset is enabled while fast capability is disabled; falling back to false"
        );
        return false;
    }
    model.fast && model.default_fast
}

fn model_variants(
    model: &CatalogModel,
    tooltip: &TooltipData,
    default_context: ContextPreset,
) -> Vec<ModelVariant> {
    let contexts = allowed_contexts(model);
    let efforts = allowed_efforts(model);
    let default_context_tokens = resolve_default_context_tokens(model, &contexts, default_context);
    let default_effort = resolve_default_effort(model, &efforts);
    let default_fast = resolve_default_fast(model);
    let fast_modes: Vec<FastMode> = if model.fast {
        FastMode::ALL.to_vec()
    } else {
        vec![FastMode::Off]
    };
    let mut variants = Vec::with_capacity(contexts.len() * efforts.len() * fast_modes.len());
    for context in &contexts {
        let labels = VariantLabels {
            name: &model.id,
            display_name: &model.display_name,
            context,
            default_context_tokens,
            default_effort,
            default_fast,
        };
        for effort in &efforts {
            for fast in &fast_modes {
                variants.push(model_variant(
                    &labels,
                    tooltip,
                    VariantSelection {
                        effort: *effort,
                        fast: *fast,
                    },
                ));
            }
        }
    }
    variants
}

fn model_variant(
    labels: &VariantLabels<'_>,
    tooltip: &TooltipData,
    selection: VariantSelection<'_>,
) -> ModelVariant {
    let VariantLabels {
        name,
        display_name,
        context,
        default_context_tokens,
        default_effort,
        default_fast,
    } = *labels;
    let VariantSelection { effort, fast } = selection;
    let (effort, effort_name) = effort;
    let preset = context;
    let context = preset.value();
    let fast = fast.is_on();
    let mut suffix = Vec::with_capacity(3);
    if preset.tokens() != default_context_tokens {
        suffix.push(preset.label());
    }
    if effort != default_effort {
        suffix.push(effort_name);
    }
    if fast {
        suffix.push("Fast");
    }
    let suffix = suffix.join(" ");
    let display_name = if suffix.is_empty() {
        display_name.to_owned()
    } else {
        format!(
            "{display_name} <span style=\"color: var(--cursor-text-tertiary);\">{suffix}</span>"
        )
    };
    let is_default = preset.tokens() == default_context_tokens
        && fast == default_fast
        && effort == default_effort;
    let parameter_values = vec![
        ModelParameterValue {
            id: "context".into(),
            value: context.into(),
        },
        ModelParameterValue {
            id: "reasoning".into(),
            value: effort.into(),
        },
        ModelParameterValue {
            id: "fast".into(),
            value: fast.to_string(),
        },
    ];
    ModelVariant {
        parameter_values,
        display_name: display_name.clone(),
        is_max_mode: false,
        is_default_max_config: is_default.then_some(true),
        is_default_non_max_config: is_default.then_some(true),
        tooltip_data: Some(tooltip.clone()),
        display_name_outside_picker: Some(display_name),
        variant_string_representation: Some(format!(
            "{name}[context={context},reasoning={effort},fast={fast}]"
        )),
        legacy_slug: Some(format!(
            "{name}-{context}-{effort}{}",
            if fast { "-fast" } else { "" }
        )),
    }
}

fn cli_local_model_credentials() -> agent::model_details::Credentials {
    agent::model_details::Credentials::ApiKeyCredentials(agent::ApiKeyCredentials {
        api_key: CLI_LOCAL_MODEL_API_KEY.into(),
        base_url: None,
    })
}

fn usable_plugin_model(model: &CatalogModel) -> agent::ModelDetails {
    agent::ModelDetails {
        model_id: model.id.clone(),
        display_model_id: model.id.clone(),
        display_name: model.display_name.clone(),
        display_name_short: model.display_name.clone(),
        thinking_details: Some(agent::ThinkingDetails::default()),
        credentials: Some(cli_local_model_credentials()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod fail_closed_tests {
    use axum::{
        Router,
        body::{Body, to_bytes},
        extract::Extension,
        http::{Request, StatusCode, header},
        response::{IntoResponse, Response},
        routing::post,
    };
    use std::sync::Arc;
    use tower::ServiceExt;

    use super::{
        CatalogSettings, CursorProxy, OfficialCatalog, available_models, missing_catalog_error,
    };
    use crate::{Error, providers::ProviderStore};

    #[tokio::test]
    async fn missing_catalog_error_maps_to_retryable_502_unavailable() {
        let error = missing_catalog_error();
        assert!(
            matches!(error, Error::Provider(_)),
            "missing_catalog_error must use Error::Provider, got {error:?}"
        );
        let response = error.into_response();
        assert_eq!(
            response.status(),
            StatusCode::BAD_GATEWAY,
            "missing_catalog_error must map to HTTP 502 Bad Gateway"
        );
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            payload["code"], "unavailable",
            "missing_catalog_error must return Connect code 'unavailable'"
        );
    }

    #[tokio::test]
    async fn available_models_fail_closed_returns_502_unavailable_without_cache() {
        let dir = tempfile::tempdir().unwrap();
        let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
        let settings = Arc::new(CatalogSettings::at(dir.path().join("catalog.json")));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            let app = Router::new().fallback(|| async {
                let mut response = Response::new(Body::from("upstream outage"));
                *response.status_mut() = StatusCode::BAD_GATEWAY;
                response
            });
            let _ = axum::serve(listener, app).await;
        });

        let app = Router::new()
            .route("/catalog", post(available_models))
            .layer(Extension(providers))
            .layer(Extension(CursorProxy::at(&format!("http://{addr}"))))
            .layer(Extension(settings))
            .layer(Extension(OfficialCatalog::new()));

        let response = app
            .oneshot(
                Request::post("/catalog")
                    .header(header::AUTHORIZATION, "Bearer real-token-no-cache")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::BAD_GATEWAY,
            "fail-closed AvailableModels without cache must return HTTP 502"
        );
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            payload["code"], "unavailable",
            "fail-closed AvailableModels without cache must return Connect code 'unavailable'"
        );
        upstream.abort();
    }
}
