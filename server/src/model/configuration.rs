//! Defines model and provider configuration.
use std::{fmt, str::FromStr};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

pub const OPENAI_RESPONSES_ENDPOINT: &str = "/v1/responses";
pub const OPENAI_CHAT_ENDPOINT: &str = "/v1/chat/completions";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum ProviderType {
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "gemini")]
    Gemini,
}

impl ProviderType {
    pub fn supports_agent(self) -> bool {
        self != Self::Gemini
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai-chat",
            Self::OpenAiResponses => "openai-responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }
}

impl fmt::Display for ProviderType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ProviderType {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "openai-chat" => Ok(Self::OpenAiChat),
            "openai-responses" => Ok(Self::OpenAiResponses),
            "anthropic" => Ok(Self::Anthropic),
            "gemini" => Ok(Self::Gemini),
            _ => Err(Error::Config(format!("unsupported provider type: {value}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelType {
    OpenAi,
    Anthropic,
    Gemini,
}

impl ModelType {
    pub(crate) fn provider_type(self, openai_endpoint: &str) -> ProviderType {
        match self {
            Self::Anthropic => ProviderType::Anthropic,
            Self::Gemini => ProviderType::Gemini,
            Self::OpenAi if openai_endpoint == OPENAI_RESPONSES_ENDPOINT => {
                ProviderType::OpenAiResponses
            }
            Self::OpenAi => ProviderType::OpenAiChat,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }
}

impl FromStr for ModelType {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "openai" => Ok(Self::OpenAi),
            "anthropic" => Ok(Self::Anthropic),
            "gemini" => Ok(Self::Gemini),
            _ => Err(Error::Config(format!("unsupported model type: {value}"))),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ModelConfigInput {
    #[serde(default)]
    pub sort_order: i64,
    pub display_name: String,
    /// 供应商分组的自定义显示名;同一 base_url 主机下的模型共享。
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(rename = "type")]
    pub model_type: ModelType,
    pub base_url: String,
    #[serde(default)]
    pub use_full_url: bool,
    pub api_key: String,
    pub tooltip_data: String,
    pub model_id: String,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub openai_endpoint: String,
    #[serde(default)]
    pub openai_extra_params_enabled: bool,
    #[serde(default = "empty_object")]
    pub openai_extra_params: serde_json::Value,
    #[serde(default)]
    pub custom_headers_enabled: bool,
    #[serde(default = "empty_object")]
    pub custom_headers: serde_json::Value,
    #[serde(default)]
    pub anthropic_extra_params_enabled: bool,
    #[serde(default = "empty_object")]
    pub anthropic_extra_params: serde_json::Value,
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub anthropic_max_tokens: Option<u64>,
    #[serde(default)]
    pub anthropic_thinking_effort: Option<String>,
    pub thinking_budget_tokens: Option<u64>,
}

impl fmt::Debug for ModelConfigInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModelConfigInput")
            .field("model_type", &self.model_type)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize)]
pub struct ModelConfig {
    /// Opaque, stable identity of this configured model. It is persisted as
    /// Cursor's model name, so editing the display name, API key, or endpoint
    /// must not change it; otherwise Cursor drops the user's saved selection.
    pub model_hash: String,
    pub sort_order: i64,
    pub display_name: String,
    pub group_name: Option<String>,
    #[serde(rename = "type")]
    pub model_type: ModelType,
    pub base_url: String,
    pub use_full_url: bool,
    #[serde(skip)]
    pub credential_ref: String,
    pub channel_id: Option<String>,
    pub tooltip_data: String,
    pub model_id: String,
    pub reasoning_effort: Option<String>,
    pub openai_endpoint: String,
    pub openai_extra_params_enabled: bool,
    pub openai_extra_params: serde_json::Value,
    pub custom_headers_enabled: bool,
    #[serde(skip)]
    pub custom_headers: serde_json::Value,
    pub anthropic_extra_params_enabled: bool,
    pub anthropic_extra_params: serde_json::Value,
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub anthropic_max_tokens: Option<u64>,
    pub anthropic_thinking_effort: Option<String>,
    pub thinking_budget_tokens: Option<u64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl fmt::Debug for ModelConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModelConfig")
            .field("provider_type", &self.provider_type())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub struct ModelSummary {
    pub model_hash: String,
    pub display_name: String,
    pub model_id: String,
    pub model_type: ModelType,
    pub provider_type: ProviderType,
    pub context_window_tokens: Option<u64>,
    pub is_default: bool,
}

impl ModelSummary {
    pub(crate) fn distinguish_names(models: &mut [Self]) {
        use std::collections::HashMap;

        let short_label = |model: &Self| {
            let id = &model.model_hash;
            format!("{} · {}", model.display_name, id.get(..6).unwrap_or(id))
        };
        let mut names = HashMap::new();
        let mut labels = HashMap::new();
        for model in models.iter() {
            *names.entry(model.model_hash.to_lowercase()).or_insert(0) += 1;
            *names.entry(model.display_name.to_lowercase()).or_insert(0) += 1;
            *labels.entry(short_label(model).to_lowercase()).or_insert(0) += 1;
        }
        for model in models {
            if names[&model.display_name.to_lowercase()] == 1 {
                continue;
            }
            let short = short_label(model);
            let key = short.to_lowercase();
            if labels[&key] == 1 && !names.contains_key(&key) {
                model.display_name = short;
                continue;
            }
            let full = format!("{} · {}", model.display_name, model.model_hash);
            let mut label = full.clone();
            let mut suffix = 2;
            while names.contains_key(&label.to_lowercase()) {
                label = format!("{full} #{suffix}");
                suffix += 1;
            }
            model.display_name = label;
        }
    }
}

impl ModelConfig {
    pub fn provider_type(&self) -> ProviderType {
        self.model_type.provider_type(&self.openai_endpoint)
    }

    pub fn request_url(&self) -> Result<String> {
        resolve_request_url(
            self.model_type,
            &self.base_url,
            &self.openai_endpoint,
            self.use_full_url,
            &self.model_id,
        )
    }

    pub fn max_output_tokens(&self) -> Option<u64> {
        match self.model_type {
            ModelType::OpenAi | ModelType::Gemini => self.max_completion_tokens,
            ModelType::Anthropic => self.anthropic_max_tokens.or(self.max_completion_tokens),
        }
    }

    pub fn extra_params(&self) -> &serde_json::Value {
        match self.model_type {
            ModelType::OpenAi if self.openai_extra_params_enabled => &self.openai_extra_params,
            ModelType::Anthropic if self.anthropic_extra_params_enabled => {
                &self.anthropic_extra_params
            }
            _ => empty_object_ref(),
        }
    }

    pub(crate) fn configured_effort(&self) -> Option<&str> {
        match self.model_type {
            ModelType::OpenAi => self.reasoning_effort.as_deref(),
            ModelType::Anthropic => self.anthropic_thinking_effort.as_deref(),
            ModelType::Gemini => None,
        }
    }

    pub fn configure(&self, model: &mut super::ModelSpec) {
        model.display_name = Some(self.display_name.clone());
        // A request-selected context is authoritative.  Use the saved model
        // value only when Cursor did not send a context parameter.
        if model.context_window_tokens.is_none() {
            model.context_window_tokens = self.context_window_tokens;
        }
        if model.reasoning.effort.is_none() && !model.reasoning.suppress_default {
            model.reasoning.effort = self.configured_effort().map(str::to_owned);
        }
        model.reasoning.enabled |= model.reasoning.effort.is_some();
    }
}

pub fn normalize_model_input(input: &ModelConfigInput) -> Result<ModelConfigInput> {
    if input.model_type == ModelType::Gemini
        && (input.reasoning_effort.is_some()
            || input.anthropic_thinking_effort.is_some()
            || input.thinking_budget_tokens.is_some()
            || input.anthropic_max_tokens.is_some()
            || input.openai_extra_params_enabled
            || input.anthropic_extra_params_enabled)
    {
        return Err(Error::Config(
            "Gemini text models do not support reasoning overrides or other protocol parameters"
                .into(),
        ));
    }
    let display_name = required(&input.display_name, "model display name")?;
    let group_name = input
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(String::from);
    let base_url = normalize_request_url(&input.base_url)?;
    let api_key = required(&input.api_key, "model API key")?;
    let tooltip_data = required(&input.tooltip_data, "model tooltip")?;
    let model_id = required(&input.model_id, "model id")?;
    let reasoning_effort = normalize_effort(input.reasoning_effort.as_deref())?;
    let anthropic_thinking_effort = match input.model_type {
        ModelType::Anthropic => normalize_effort(input.anthropic_thinking_effort.as_deref())?,
        ModelType::OpenAi | ModelType::Gemini => None,
    };
    let openai_endpoint = match input.model_type {
        ModelType::OpenAi => normalize_openai_endpoint(&input.openai_endpoint)?,
        ModelType::Anthropic | ModelType::Gemini => String::new(),
    };
    validate_object(&input.openai_extra_params, "OpenAI extra params")?;
    validate_object(&input.anthropic_extra_params, "Anthropic extra params")?;
    validate_headers(&input.custom_headers)?;

    let normalized = ModelConfigInput {
        sort_order: input.sort_order.max(0),
        display_name,
        group_name,
        model_type: input.model_type,
        base_url,
        use_full_url: input.use_full_url,
        api_key,
        tooltip_data,
        model_id,
        reasoning_effort: (input.model_type == ModelType::OpenAi)
            .then_some(reasoning_effort)
            .flatten(),
        openai_endpoint,
        openai_extra_params_enabled: input.model_type == ModelType::OpenAi
            && input.openai_extra_params_enabled,
        openai_extra_params: if input.model_type == ModelType::OpenAi {
            input.openai_extra_params.clone()
        } else {
            empty_object()
        },
        custom_headers_enabled: input.custom_headers_enabled,
        custom_headers: input.custom_headers.clone(),
        anthropic_extra_params_enabled: input.model_type == ModelType::Anthropic
            && input.anthropic_extra_params_enabled,
        anthropic_extra_params: if input.model_type == ModelType::Anthropic {
            input.anthropic_extra_params.clone()
        } else {
            empty_object()
        },
        context_window_tokens: positive(input.context_window_tokens, "context window")?,
        max_completion_tokens: positive(input.max_completion_tokens, "max completion tokens")?,
        anthropic_max_tokens: positive(input.anthropic_max_tokens, "Anthropic max tokens")?,
        anthropic_thinking_effort,
        thinking_budget_tokens: positive(input.thinking_budget_tokens, "thinking budget")?,
    };
    resolve_request_url(
        normalized.model_type,
        &normalized.base_url,
        &normalized.openai_endpoint,
        normalized.use_full_url,
        &normalized.model_id,
    )?;
    Ok(normalized)
}

/// Generates a stable identity for a newly created model. The value is opaque
/// to Cursor and is only used as the persisted model name, so it must not be
/// derived from editable fields.
pub fn new_model_identity() -> String {
    let identity = uuid::Uuid::new_v4();
    hex::encode(&identity.as_bytes()[..8])
}

/// Content hash used only to reject duplicate model configurations. It is
/// intentionally independent of `ModelConfig::model_hash`: rows created before
/// the identity split kept their old content hash in this column.
pub fn config_hash(input: &ModelConfigInput) -> Result<String> {
    let normalized = normalize_model_input(input)?;
    let request_url = resolve_request_url(
        normalized.model_type,
        &normalized.base_url,
        &normalized.openai_endpoint,
        normalized.use_full_url,
        &normalized.model_id,
    )?;
    let mut parts = vec![
        request_url,
        normalized.model_id,
        normalized.api_key,
        normalized.display_name,
    ];
    if normalized.model_type == ModelType::OpenAi {
        parts.push(normalized.openai_endpoint);
    }
    let digest = Sha256::digest(parts.join("\n").as_bytes());
    Ok(hex::encode(&digest[..8]))
}

pub fn resolve_default_model_id(stored: Option<&str>, available: &[String]) -> Option<String> {
    let selected = stored?.trim();
    available
        .iter()
        .find(|id| !selected.is_empty() && id.as_str() == selected)
        .cloned()
}

pub fn normalize_request_url(value: &str) -> Result<String> {
    let value = value.trim();
    let url = Url::parse(value)
        .map_err(|error| Error::Config(format!("invalid model request URL: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::Config(
            "model request URL must be an HTTP(S) URL with a host".into(),
        ));
    }
    if url.fragment().is_some() {
        return Err(Error::Config(
            "model request URL cannot contain a fragment".into(),
        ));
    }
    Ok(value.into())
}

pub fn resolve_request_url(
    model_type: ModelType,
    base_url: &str,
    openai_endpoint: &str,
    use_full_url: bool,
    model_id: &str,
) -> Result<String> {
    if model_type == ModelType::Gemini {
        return super::gemini::request_url(base_url, model_id, use_full_url);
    }
    let base_url = normalize_request_url(base_url)?;
    let endpoint = match model_type {
        ModelType::OpenAi => normalize_openai_endpoint(openai_endpoint)?,
        ModelType::Anthropic => "/v1/messages".into(),
        ModelType::Gemini => unreachable!("Gemini URLs include the selected model"),
    };
    if use_full_url {
        return Ok(base_url);
    }
    append_standard_endpoint(&base_url, &endpoint)
}

fn append_standard_endpoint(base_url: &str, endpoint: &str) -> Result<String> {
    let mut url = Url::parse(base_url)
        .map_err(|error| Error::Config(format!("invalid model server URL: {error}")))?;
    let base_path = url.path().trim_end_matches('/').to_string();
    let endpoint = if has_trailing_version(&base_path) {
        endpoint.strip_prefix("/v1").unwrap_or(endpoint)
    } else {
        endpoint
    };
    url.set_path(&format!("{base_path}{endpoint}"));
    normalize_request_url(url.as_str())
}

fn has_trailing_version(path: &str) -> bool {
    let Some(segment) = path.rsplit('/').next() else {
        return false;
    };
    segment.strip_prefix('v').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

pub fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "x-api-key"
            | "x-goog-api-key"
            | "api-key"
            | "cookie"
            | "set-cookie"
    )
}

fn normalize_openai_endpoint(value: &str) -> Result<String> {
    match value.trim() {
        "" | OPENAI_RESPONSES_ENDPOINT => Ok(OPENAI_RESPONSES_ENDPOINT.into()),
        OPENAI_CHAT_ENDPOINT => Ok(OPENAI_CHAT_ENDPOINT.into()),
        value => Err(Error::Config(format!(
            "unsupported OpenAI endpoint: {value}"
        ))),
    }
}

fn normalize_effort(value: Option<&str>) -> Result<Option<String>> {
    let value = value.unwrap_or_default().trim().to_ascii_lowercase();
    if value.is_empty() {
        return Ok(None);
    }
    if matches!(value.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
        Ok(Some(value))
    } else {
        Err(Error::Config(format!(
            "unsupported reasoning effort: {value}"
        )))
    }
}

fn positive(value: Option<u64>, label: &str) -> Result<Option<u64>> {
    match value {
        Some(0) => Err(Error::Config(format!("{label} must be greater than zero"))),
        value => Ok(value),
    }
}

fn required(value: &str, label: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        Err(Error::Config(format!("{label} cannot be empty")))
    } else {
        Ok(value.into())
    }
}

fn validate_object(value: &serde_json::Value, label: &str) -> Result<()> {
    if value.is_object() {
        Ok(())
    } else {
        Err(Error::Config(format!("{label} must be a JSON object")))
    }
}

fn validate_headers(value: &serde_json::Value) -> Result<()> {
    validate_object(value, "custom headers")?;
    for (name, value) in value.as_object().expect("validated object") {
        if name.trim().is_empty() || !value.is_string() {
            return Err(Error::Config(
                "custom headers must have non-empty names and string values".into(),
            ));
        }
    }
    Ok(())
}

fn empty_object() -> serde_json::Value {
    serde_json::json!({})
}

fn empty_object_ref() -> &'static serde_json::Value {
    static EMPTY: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    EMPTY.get_or_init(empty_object)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReasoningSpec {
    pub enabled: bool,
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suppress_default: bool,
}

impl ReasoningSpec {
    pub(crate) fn disabled() -> Self {
        Self {
            suppress_default: true,
            ..Default::default()
        }
    }

    pub(crate) fn inherit(&mut self, parent: &Self) {
        if self.suppress_default || self.effort.is_some() {
            return;
        }
        if !self.enabled {
            self.clone_from(parent);
        } else if !parent.suppress_default {
            self.effort.clone_from(&parent.effort);
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelLatency {
    #[default]
    Standard,
    FastDisabled,
    Fast,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelSpec {
    pub model_id: String,
    pub display_name: Option<String>,
    pub reasoning: ReasoningSpec,
    pub latency: ModelLatency,
    pub max_output_tokens: Option<u64>,
    pub context_window_tokens: Option<u64>,
    #[serde(default)]
    pub supports_image_generation: bool,
    #[serde(default)]
    pub extra_params: serde_json::Value,
}

impl fmt::Debug for ModelSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModelSpec")
            .field("latency", &self.latency)
            .field("reasoning_enabled", &self.reasoning.enabled)
            .finish_non_exhaustive()
    }
}

impl ModelSpec {
    pub fn new(model_id: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            display_name: None,
            reasoning: ReasoningSpec::default(),
            latency: ModelLatency::Standard,
            max_output_tokens: None,
            context_window_tokens: None,
            supports_image_generation: false,
            extra_params: serde_json::json!({}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        config_hash, new_model_identity, resolve_default_model_id, ModelConfigInput, ModelSpec,
        ModelSummary, ModelType, ProviderType,
    };

    #[tokio::test]
    async fn debug_omits_model_credentials_headers_and_extra_parameters() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("models.db").display());
        let store = crate::store::Store::connect(&url).await.unwrap();
        let mut input: ModelConfigInput = serde_json::from_value(serde_json::json!({
            "type": "openai", "display_name": "private-name", "model_id": "private-id",
            "base_url": "https://private.invalid/v1?token=private-query",
            "api_key": "private-key", "tooltip_data": "private-tooltip",
            "custom_headers_enabled": true, "custom_headers": {"private-header": "private-value"},
            "openai_extra_params_enabled": true, "openai_extra_params": {"data": "private-openai"},
            "anthropic_extra_params": {"data": "private-anthropic"}
        }))
        .unwrap();
        let saved = store.create_model(&input).await.unwrap();
        let mut spec = ModelSpec::new(&saved.model_id);
        spec.extra_params = saved.extra_params().clone();
        for value in [&input as &dyn std::fmt::Debug, &saved, &spec] {
            assert!(!format!("{value:?}").contains("private"));
            assert!(!format!("{value:#?}").contains("private"));
        }
        assert!(uuid::Uuid::parse_str(&saved.credential_ref).is_ok());
        assert_ne!(saved.credential_ref, input.api_key);
        assert!(saved.custom_headers == input.custom_headers);
        let serialized = serde_json::to_string(&saved).unwrap();
        assert!(!serialized.contains(&saved.credential_ref));
        assert!(!serialized.contains(&input.api_key));
        assert!(!serialized.contains("private-value"));
        assert!(spec.extra_params == input.openai_extra_params);
        let fingerprint = config_hash(&input).unwrap();
        input.api_key.push('2');
        assert_ne!(config_hash(&input).unwrap(), fingerprint);
        store.close().await;
    }

    #[test]
    fn gemini_text_protocol_does_not_advertise_agent_support() {
        assert!(!ProviderType::Gemini.supports_agent());
        for protocol in [
            ProviderType::OpenAiChat,
            ProviderType::OpenAiResponses,
            ProviderType::Anthropic,
        ] {
            assert!(protocol.supports_agent());
        }
    }

    #[test]
    fn duplicate_labels_keep_their_identity_in_either_order() {
        let rows = [
            ("aaaaaa0000000001", "Alpha", "Alpha · aaaaaa0000000001"),
            ("aaaaaa0000000002", "ALPHA", "ALPHA · aaaaaa0000000002"),
            ("bbbbbb0000000003", "Alpha", "Alpha · bbbbbb"),
            ("cccccc0000000004", "Alpha", "Alpha · cccccc0000000004 #2"),
            ("dddddd0000000005", "Alpha · cccccc", "Alpha · cccccc"),
            (
                "eeeeee0000000006",
                "Alpha · cccccc0000000004",
                "Alpha · cccccc0000000004",
            ),
            (
                "ffffff0000000007",
                "aaaaaa0000000001",
                "aaaaaa0000000001 · ffffff",
            ),
        ];
        for reverse in [false, true] {
            let mut models = rows.map(|(id, name, _)| ModelSummary {
                model_hash: id.into(),
                display_name: name.into(),
                model_id: format!("upstream-{id}"),
                model_type: ModelType::OpenAi,
                provider_type: ProviderType::OpenAiChat,
                context_window_tokens: None,
                is_default: id == rows[0].0,
            });
            if reverse {
                models.reverse();
            }
            ModelSummary::distinguish_names(&mut models);
            if reverse {
                models.reverse();
            }
            for (model, (id, _, expected)) in models.iter().zip(rows) {
                assert_eq!(model.display_name, expected);
                assert_eq!(model.model_hash, id);
                assert_eq!(model.model_id, format!("upstream-{id}"));
                assert_eq!(model.is_default, id == rows[0].0);
            }
        }
    }

    #[test]
    fn new_model_identities_are_opaque_and_distinct() {
        let first = new_model_identity();
        let second = new_model_identity();
        assert_eq!(first.len(), 16);
        assert_eq!(second.len(), 16);
        assert_ne!(first, second);
    }

    #[test]
    fn sorting_cannot_set_or_replace_the_default() {
        let mut available = vec!["first".to_owned(), "second".to_owned()];
        for _ in 0..2 {
            assert_eq!(
                resolve_default_model_id(Some(" second "), &available).as_deref(),
                Some("second")
            );
            for missing in [None, Some(""), Some("   "), Some("deleted")] {
                assert_eq!(resolve_default_model_id(missing, &available), None);
            }
            available.reverse();
        }
        assert_eq!(resolve_default_model_id(Some("second"), &[]), None);
        assert_eq!(resolve_default_model_id(None, &[]), None);
    }
}
