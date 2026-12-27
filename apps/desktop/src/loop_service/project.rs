//! Projects client-owned model calls into the provider-independent request.

use std::{borrow::Cow, collections::HashSet, fmt::Write as _};

use base64::{
    Engine, alphabet,
    engine::{
        DecodePaddingMode,
        general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD},
    },
};
use serde_json::{Map, Value};

use super::{
    handshake::SubagentMode,
    options::{Options, parse_context_tokens},
    response_info::NativeReplayEnvelope,
    subagent_models,
};
use crate::{
    Error, Result,
    harness::GrokSideCallModels,
    model::{
        CatalogModel, ContentPart, ModelRequest, ModelSpec, NativeWebSearch, ProjectedContent,
        ProjectedMessage, PromptSpec, ProviderReplayState, Reasoning, Role, ToolCallContent,
        ToolDefinition, ToolResultContent, joined_text,
    },
    protocol::{prost_json, prost_struct, proto::inference::v1 as pb, try_json_struct_from_str},
};

/// `InferenceCoreMessage.role` values, matching `InferenceMessageRole` in
/// `protocols/cursor/run_inference.proto`. The generated bindings expose the
/// field as a bare `i32` (no `enum_type` mapping), so the numbers are repeated
/// here; keep them in step with the enum.
const ROLE_USER: i32 = 1;
const ROLE_ASSISTANT: i32 = 2;
const ROLE_TOOL: i32 = 3;
const ROLE_SYSTEM_MESSAGE: i32 = 4;

/// System prompt prefixes emitted by Grok CLI's `xai-grok-agent-host` daemon
/// side-call services (`createGrokSessionTitleService`,
/// `createGrokTurnSummaryService`, `createGrokConversationRecapService`,
/// `createGrokPromptSuggestionService`).
const GROK_SESSION_TITLE_SYSTEM_PREFIX: &str = "You are tasked with generating the session title.";
const GROK_TITLE_REFRESH_SYSTEM_PREFIX: &str =
    "Generate a session title for the conversation in <conversation></conversation>.";
const GROK_TURN_SUMMARY_SYSTEM_PREFIX: &str =
    "Write an ultra-short dashboard line that captures the AGENT'S REPLY to the user's message.";
const GROK_RECAP_SYSTEM_PREFIX: &str =
    "Write ONE sentence recap body for a user returning from idle,";
const GROK_PROMPT_SUGGESTION_SYSTEM_PREFIX: &str =
    "You predict the next line the USER will type into their coding agent.";
const GROK_PROMPT_SUGGESTION_RUN_PREFIX: &str = "xai-promptsuggest-";
const GROK_SESSION_TITLE_TOOL: &str = "session_title";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GrokSideCallKind {
    SessionSummary,
    PromptSuggestion,
}

impl GrokSideCallKind {
    const fn label(self) -> &'static str {
        match self {
            Self::SessionSummary => "session_summary",
            Self::PromptSuggestion => "prompt_suggestion",
        }
    }
}

fn classify_grok_side_call(
    run_id: &str,
    instructions: &str,
    tools: &[ToolDefinition],
) -> Option<GrokSideCallKind> {
    let trimmed = instructions.trim_start();
    if run_id.starts_with(GROK_PROMPT_SUGGESTION_RUN_PREFIX)
        || trimmed.starts_with(GROK_PROMPT_SUGGESTION_SYSTEM_PREFIX)
    {
        return Some(GrokSideCallKind::PromptSuggestion);
    }
    let is_first_prompt_title = trimmed.starts_with(GROK_SESSION_TITLE_SYSTEM_PREFIX)
        && tools
            .iter()
            .any(|tool| tool.name == GROK_SESSION_TITLE_TOOL);
    if is_first_prompt_title
        || trimmed.starts_with(GROK_TITLE_REFRESH_SYSTEM_PREFIX)
        || trimmed.starts_with(GROK_TURN_SUMMARY_SYSTEM_PREFIX)
        || trimmed.starts_with(GROK_RECAP_SYSTEM_PREFIX)
    {
        return Some(GrokSideCallKind::SessionSummary);
    }
    None
}

/// Reroutes a projected Grok CLI daemon side-call onto the user's configured
/// auxiliary model when `xai-grok-agent-host` omitted `requestedModel`.
///
/// The replacement model keeps the side-call's own `model_config` (max tokens,
/// temperature, top-p, stop sequences) while dropping main-session parameters
/// such as reasoning effort, `max_mode`, fast tier, and context override so a
/// lightweight summary model does not inherit incompatible main-model flags.
pub(crate) fn apply_grok_side_call_override(
    request: &mut ModelRequest,
    input: &pb::InferenceStreamRequest,
    run_id: &str,
    overrides: &GrokSideCallModels,
    models: &[CatalogModel],
) {
    let Some(kind) =
        classify_grok_side_call(run_id, &request.prompt.instructions, &request.prompt.tools)
    else {
        return;
    };
    let (configured, configured_effort) = match kind {
        GrokSideCallKind::SessionSummary => (
            overrides.session_summary.as_deref(),
            overrides.session_summary_reasoning_effort.as_deref(),
        ),
        GrokSideCallKind::PromptSuggestion => (
            overrides.prompt_suggestions.as_deref(),
            overrides.prompt_suggestions_reasoning_effort.as_deref(),
        ),
    };
    let Some(target_id) = configured.map(str::trim).filter(|id| !id.is_empty()) else {
        return;
    };
    let Some(target) = models.iter().find(|model| model.id == target_id) else {
        tracing::warn!(
            run_id,
            side_call = kind.label(),
            configured_model = target_id,
            fallback_model = %request.model.model_id,
            "configured Grok CLI side-call model is unavailable; keeping session model"
        );
        return;
    };
    let model_changed = request.model.model_id != target.id;
    let mut model = ModelSpec::new(&target.id);
    model.display_name = Some(target.display_name.clone());
    model.context_window_tokens = target.context_window;
    if let Some(effort) = configured_effort
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("default"))
    {
        if effort.eq_ignore_ascii_case("none") || effort.eq_ignore_ascii_case("off") {
            model.reasoning = Reasoning::Off;
        } else {
            model.reasoning = Reasoning::Effort(effort.to_owned());
        }
    }
    if let Some(config) = &input.model_config {
        apply_model_config(&mut model, config);
    }
    if model_changed {
        for message in &mut request.history {
            if let ProjectedContent::Assistant { replay_state, .. } = &mut message.content {
                *replay_state = None;
            }
        }
    }
    tracing::info!(
        run_id,
        side_call = kind.label(),
        from_model = %request.model.model_id,
        to_model = %target.id,
        reasoning_effort = model.reasoning.effort(),
        "rerouted Grok CLI side-call to configured auxiliary model"
    );
    request.model = model;
}

/// Projects one Cursor `RunInference` request onto the provider-independent
/// model request and returns the resolved 3-state [`Options`] so nested `Task`
/// subagent calls can inherit them.
pub(crate) fn project(
    input: &pb::InferenceStreamRequest,
    model_id: &str,
    defaults: Options,
    task_catalog: &str,
    subagent_mode: SubagentMode,
) -> Result<(ModelRequest, Options)> {
    let (model, resolved_options) = project_model(input, model_id, defaults)?;
    let instructions = Instructions::collect(&input.messages)?;
    Ok((
        ModelRequest {
            prompt: PromptSpec {
                instructions: instructions.text,
                tools: project_tools(input, task_catalog, subagent_mode),
                web_search: NativeWebSearch::Disabled,
            },
            model,
            history: project_history(
                &input.messages[instructions.consumed..],
                instructions.consumed,
                model_id,
            )?,
        },
        resolved_options,
    ))
}

/// Builds the model spec: context window, output limit, sampling params,
/// latency tier and reasoning effort, overlaying per-invocation parameters on
/// top of inherited run/parent `defaults`.
fn project_model(
    input: &pb::InferenceStreamRequest,
    model_id: &str,
    defaults: Options,
) -> Result<(ModelSpec, Options)> {
    let mut model = ModelSpec::new(model_id);
    if let Some(config) = &input.model_config {
        apply_model_config(&mut model, config);
    }
    let resolved = defaults.apply(input.requested_model.as_ref(), &mut model)?;
    Ok((model, resolved))
}

fn apply_model_config(model: &mut ModelSpec, config: &pb::InferenceModelConfig) {
    model.max_output_tokens = config
        .max_tokens
        .and_then(|value| u64::try_from(value).ok());
    model.stop_sequences.clone_from(&config.stop_sequences);
    let mut extra = Map::new();
    if let Some(value) = config.temperature.filter(|value| value.is_finite()) {
        extra.insert("temperature".into(), Value::from(value));
    }
    if let Some(value) = config.top_p.filter(|value| value.is_finite()) {
        extra.insert("top_p".into(), Value::from(value));
    }
    model.extra_params = Value::Object(extra);
}

fn project_tools(
    input: &pb::InferenceStreamRequest,
    task_catalog: &str,
    subagent_mode: SubagentMode,
) -> Vec<ToolDefinition> {
    input
        .tools
        .iter()
        .map(|tool| {
            let parameters = tool
                .parameters
                .as_ref()
                .map_or_else(|| serde_json::json!({}), prost_struct);
            let mut parameters = parameters.get("jsonSchema").cloned().unwrap_or(parameters);
            let base_description;
            let description_input =
                if subagent_mode == SubagentMode::Sync && is_task_tool(&tool.name) {
                    strip_run_in_background_param(&mut parameters);
                    base_description = strip_task_background_hint(&tool.description);
                    base_description.as_str()
                } else {
                    tool.description.as_str()
                };
            let description = if !task_catalog.is_empty() && is_task_tool(&tool.name) {
                format!("{description_input}{task_catalog}")
            } else {
                description_input.to_owned()
            };
            ToolDefinition {
                name: tool.name.clone(),
                description,
                parameters,
            }
        })
        .collect()
}

fn strip_run_in_background_param(parameters: &mut Value) {
    let Some(schema) = parameters.as_object_mut() else {
        return;
    };
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        properties.remove("run_in_background");
    }
    if let Some(Value::Array(required)) = schema.get_mut("required") {
        required.retain(|item| item.as_str() != Some("run_in_background"));
    }
}

fn strip_task_background_hint(description: &str) -> String {
    const MARKER: &str = "\n\nWhen an agent runs in the background,";
    let Some(start) = description.find(MARKER) else {
        return description.to_owned();
    };
    let rest = &description[start + MARKER.len()..];
    let after = rest.find("\n\n").map_or("", |end| &rest[end..]);
    let mut cleaned = String::with_capacity(description.len());
    cleaned.push_str(&description[..start]);
    cleaned.push_str(after);
    cleaned
}

/// The prompt instructions Cursor's leading system messages express, plus how
/// many messages they consumed.
struct Instructions {
    text: String,
    consumed: usize,
}

impl Instructions {
    /// Concatenates the leading system messages until the first non-system one.
    fn collect(messages: &[pb::InferenceCoreMessage]) -> Result<Self> {
        let mut segments = Vec::new();
        for (consumed, message) in messages.iter().enumerate() {
            if message.role != ROLE_SYSTEM_MESSAGE {
                return Ok(Self {
                    text: segments.join("\n\n"),
                    consumed,
                });
            }
            segments.push(joined_text(&parts(
                message.content.as_ref(),
                PartContext {
                    message_index: consumed,
                    tool_result_index: None,
                    source: ContentSource::System,
                },
            )?));
        }
        Ok(Self {
            text: segments.join("\n\n"),
            consumed: messages.len(),
        })
    }
}

/// Projects the conversation after `prefix_len` system messages. `index` keeps
/// message ids stable against the client's original array.
fn project_history(
    messages: &[pb::InferenceCoreMessage],
    prefix_len: usize,
    target_model_id: &str,
) -> Result<Vec<ProjectedMessage>> {
    let mut history = Vec::new();
    for (offset, message) in messages.iter().enumerate() {
        let index = prefix_len + offset;
        let role = message_role(message.role, index)?;
        if let Some(pb::inference_core_message::Content::ToolContent(content)) =
            message.content.as_ref()
        {
            history.extend(tool_results(index, &content.parts)?);
            continue;
        }
        let parts = parts(
            message.content.as_ref(),
            PartContext {
                message_index: index,
                tool_result_index: None,
                source: ContentSource::from_role(&role),
            },
        )?;
        let content = if role == Role::Assistant {
            assistant_content(message, &parts, target_model_id)
        } else {
            ProjectedContent::Parts(parts)
        };
        history.push(ProjectedMessage {
            message_id: format!("cursor:{index}"),
            role,
            content,
        });
    }
    Ok(history)
}

fn message_role(role: i32, index: usize) -> Result<Role> {
    match role {
        ROLE_USER => Ok(Role::User),
        ROLE_ASSISTANT => Ok(Role::Assistant),
        ROLE_TOOL => Ok(Role::Tool),
        ROLE_SYSTEM_MESSAGE => Ok(Role::System),
        value => Err(Error::Protocol(format!(
            "RunInference message {index} has unsupported role {value}"
        ))),
    }
}

fn tool_results(
    index: usize,
    parts: &[pb::InferenceToolResultPart],
) -> Result<Vec<ProjectedMessage>> {
    let mut results = Vec::with_capacity(parts.len());
    for (tool_result_index, part) in parts.iter().enumerate() {
        let provider_parts = parts_from_wire(
            &part.experimental_content,
            PartContext {
                message_index: index,
                tool_result_index: Some(tool_result_index),
                source: ContentSource::ToolResult,
            },
        )?;
        let content = part.result.as_ref().map_or(Value::Null, prost_json);
        results.push(ProjectedMessage {
            message_id: format!("cursor:{index}:tool:{tool_result_index}"),
            role: Role::Tool,
            content: ProjectedContent::ToolResult(ToolResultContent {
                call_id: part.tool_call_id.clone(),
                name: part.tool_name.clone(),
                content: match content {
                    Value::String(text) => text,
                    value => value.to_string(),
                },
                is_error: part.is_error,
                provider_parts,
            }),
        });
    }
    Ok(results)
}

fn reasoning_part_matches_target(part: &pb::InferenceReasoningPart, target_model_id: &str) -> bool {
    part.model_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .is_none_or(|name| name == target_model_id)
}

fn reasoning_parts_allow_native_replay(
    parts: &[pb::InferenceReasoningPart],
    target_model_id: &str,
) -> bool {
    let mut saw_explicit_model = false;
    for part in parts {
        if let Some(name) = part
            .model_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            saw_explicit_model = true;
            if name == target_model_id {
                return true;
            }
        }
    }
    !saw_explicit_model
}

fn anthropic_reasoning_block(part: &pb::InferenceReasoningPart) -> Option<Value> {
    let signature = part
        .signature
        .as_deref()
        .filter(|sig| !sig.trim().is_empty());
    let redacted = part
        .redacted_data
        .as_deref()
        .filter(|data| !data.trim().is_empty());
    if part.is_redacted {
        redacted.map(|data| serde_json::json!({"type": "redacted_thinking", "data": data}))
    } else if let Some(signature) = signature {
        Some(serde_json::json!({
            "type": "thinking",
            "thinking": part.text,
            "signature": signature,
        }))
    } else {
        redacted.map(|data| serde_json::json!({"type": "redacted_thinking", "data": data}))
    }
}

fn assistant_content(
    message: &pb::InferenceCoreMessage,
    parts: &[ContentPart],
    target_model_id: &str,
) -> ProjectedContent {
    let calls = message
        .tool_calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let raw_object = call
                .raw_tool_call_args
                .as_deref()
                .filter(|raw| !raw.trim().is_empty())
                .and_then(|raw| {
                    serde_json::from_str::<Value>(raw)
                        .ok()
                        .filter(Value::is_object)
                        .map(|parsed| (raw, parsed))
                });
            let (arguments, raw_arguments) = match raw_object {
                Some((raw, parsed)) => (
                    parsed,
                    try_json_struct_from_str(raw)
                        .is_none()
                        .then(|| raw.to_owned()),
                ),
                None => (
                    call.args
                        .as_ref()
                        .map_or_else(|| serde_json::json!({}), prost_struct),
                    None,
                ),
            };
            ToolCallContent {
                index,
                call_id: call.tool_call_id.clone(),
                name: call.tool_name.clone(),
                arguments,
                raw_arguments,
            }
        })
        .collect();
    let thinking = message
        .reasoning_parts
        .iter()
        .map(|part| part.text.as_str())
        .collect::<String>();
    let blocks = message
        .reasoning_parts
        .iter()
        .filter(|part| reasoning_part_matches_target(part, target_model_id))
        .filter_map(anthropic_reasoning_block)
        .collect::<Vec<_>>();
    let replay_state = message
        .anthropic_native_content
        .as_deref()
        .and_then(|raw| serde_json::from_str::<NativeReplayEnvelope>(raw).ok())
        .filter(|envelope| !envelope.state.provider_kind.is_empty())
        .filter(|envelope| {
            match envelope
                .model_id
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                Some(source_model) => source_model == target_model_id,
                None => {
                    reasoning_parts_allow_native_replay(&message.reasoning_parts, target_model_id)
                }
            }
        })
        .map(|envelope| envelope.state)
        .or_else(|| {
            (!blocks.is_empty()).then(|| ProviderReplayState {
                provider_kind: "anthropic".into(),
                value: serde_json::json!({"blocks": blocks}),
            })
        });
    ProjectedContent::Assistant {
        text: joined_text(parts),
        thinking,
        replay_state,
        calls,
    }
}

/// Renders the BYOK subagent model appendix appended to Cursor's `Task` tool
/// description using collision-safe advertised slugs that avoid `reserved`
/// official Cursor slugs.
pub(super) fn task_catalog(models: &[CatalogModel], reserved: &HashSet<String>) -> String {
    if models.is_empty() {
        return String::new();
    }
    let mut byok = subagent_models::models_from_catalog(models);
    subagent_models::assign_slugs(&mut byok, reserved);
    byok.sort_by(|left, right| {
        left.display_name
            .cmp(&right.display_name)
            .then_with(|| left.hash.cmp(&right.hash))
    });
    let mut description = String::from(
        "\n\nAdditional available subagent models (BYOK)\n\n\
         These configured models are also available for explicit model requests. \
         Pass the exact slug or model id shown below as model; \
         the server resolves both to the same model.\n",
    );
    for model in &byok {
        // Quoted and escaped the way the prompt format wants, since the name
        // can contain quotes or newlines.
        write!(
            description,
            "\n- {:?}: model=\"{}\"",
            model.display_name, model.advertised_slug
        )
        .expect("formatting into a String cannot fail");
        if model.advertised_slug != model.hash {
            write!(description, " (id: \"{}\")", model.hash)
                .expect("formatting into a String cannot fail");
        }
    }
    description
}

pub(super) fn is_task_tool(name: &str) -> bool {
    name.eq_ignore_ascii_case("Task")
}

/// The context window the client selected, if it selected one. A value that is not a token count is an error, not a silent default.
pub(crate) fn requested_context_window(
    requested: Option<&pb::InferenceRequestedModel>,
) -> Result<Option<u64>> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    requested
        .parameters
        .iter()
        .find(|parameter| parameter.id == "context")
        .map(|parameter| parse_context_tokens(&parameter.value))
        .transpose()
}

const IMAGE_BASE64_STANDARD: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);
const IMAGE_BASE64_URL_SAFE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContentSource {
    User,
    Assistant,
    System,
    ToolResult,
}

impl ContentSource {
    const fn from_role(role: &Role) -> Self {
        match role {
            Role::User => Self::User,
            Role::Assistant => Self::Assistant,
            Role::System => Self::System,
            Role::Tool => Self::ToolResult,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
            Self::ToolResult => "tool_result",
        }
    }
}

const MAX_MEDIA_TYPE_LEN: usize = 128;

#[derive(Clone, Copy, Debug)]
struct PartContext {
    message_index: usize,
    tool_result_index: Option<usize>,
    source: ContentSource,
}

#[derive(Clone, Copy, Debug)]
struct ImageLocation {
    message_index: usize,
    tool_result_index: Option<usize>,
    part_index: usize,
    source: ContentSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageEncoding {
    DataUrl,
    RawBase64,
    Empty,
}

impl ImageEncoding {
    const fn as_str(self) -> &'static str {
        match self {
            Self::DataUrl => "data_url",
            Self::RawBase64 => "raw_base64",
            Self::Empty => "empty",
        }
    }
}

fn parts(
    content: Option<&pb::inference_core_message::Content>,
    origin: PartContext,
) -> Result<Vec<ContentPart>> {
    match content {
        Some(pb::inference_core_message::Content::Text(text)) => {
            Ok(vec![ContentPart::Text { text: text.clone() }])
        }
        Some(pb::inference_core_message::Content::Parts(parts)) => {
            parts_from_wire(&parts.parts, origin)
        }
        Some(pb::inference_core_message::Content::ToolContent(_)) | None => Ok(Vec::new()),
    }
}

fn parts_from_wire(
    parts: &[pb::InferenceContentPart],
    origin: PartContext,
) -> Result<Vec<ContentPart>> {
    parts
        .iter()
        .enumerate()
        .map(|(part_index, part)| match part.part.as_ref() {
            Some(pb::inference_content_part::Part::Text(text)) => Ok(ContentPart::Text {
                text: text.text.clone(),
            }),
            Some(pb::inference_content_part::Part::Image(image)) => {
                let MediaData { mime_type, data } = image_data(
                    &image.data,
                    image.mime_type.as_deref(),
                    ImageLocation {
                        message_index: origin.message_index,
                        tool_result_index: origin.tool_result_index,
                        part_index,
                        source: origin.source,
                    },
                )?;
                Ok(ContentPart::Image { mime_type, data })
            }
            Some(pb::inference_content_part::Part::File(file)) => {
                let MediaData { mime_type, data } = file_data(&file.data, &file.media_type)?;
                Ok(ContentPart::File {
                    mime_type,
                    filename: file.filename.clone(),
                    data,
                })
            }
            None => Err(Error::Protocol("RunInference content part is empty".into())),
        })
        .collect()
}

/// A decoded media payload carried by one `RunInference` content part.
struct MediaData {
    mime_type: String,
    data: Vec<u8>,
}

/// Validated, lowercased `type/subtype` media type, or an empty/invalid marker
/// so untrusted input is never echoed into errors or logs.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedMime {
    Valid(String),
    Empty,
    Invalid,
}

impl ParsedMime {
    fn diagnostic_label(&self) -> &str {
        match self {
            Self::Valid(mime) => mime.as_str(),
            Self::Empty => "<empty>",
            Self::Invalid => "<invalid>",
        }
    }
}

enum MediaPayload<'a> {
    Base64(&'a str),
    MalformedDataUrl(&'static str),
}

/// One `data:` URI, or the bare base64 payload with its fallback media type.
struct MediaUri<'a> {
    mime_type: ParsedMime,
    payload: MediaPayload<'a>,
    encoding: ImageEncoding,
}

fn is_media_type_token(segment: &str) -> bool {
    !segment.is_empty()
        && segment.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_'
                )
        })
}

fn parse_media_type(value: &str) -> ParsedMime {
    let head = value.split(';').next().unwrap_or("").trim_ascii();
    if head.is_empty() {
        return ParsedMime::Empty;
    }
    if head.len() > MAX_MEDIA_TYPE_LEN {
        return ParsedMime::Invalid;
    }
    let Some((kind, subtype)) = head.split_once('/') else {
        return ParsedMime::Invalid;
    };
    if is_media_type_token(kind) && is_media_type_token(subtype) {
        ParsedMime::Valid(head.to_ascii_lowercase())
    } else {
        ParsedMime::Invalid
    }
}

fn merge_media_types(primary: ParsedMime, fallback: ParsedMime) -> ParsedMime {
    match primary {
        ParsedMime::Valid(_) => primary,
        ParsedMime::Empty => fallback,
        ParsedMime::Invalid => match fallback {
            ParsedMime::Valid(_) => fallback,
            ParsedMime::Empty | ParsedMime::Invalid => ParsedMime::Invalid,
        },
    }
}

fn strip_data_scheme(value: &str) -> Option<&str> {
    value
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("data:"))
        .map(|_| &value[5..])
}

/// Splits `data:[<mime>][;<params>];base64,<payload>` or keeps `value` as a bare
/// base64 payload. Non-base64 or comma-less `data:` URIs are rejected explicitly.
fn split_media_uri<'a>(value: &'a str, fallback_mime: &'a str) -> MediaUri<'a> {
    let fallback = parse_media_type(fallback_mime);
    let trimmed = value.trim_ascii();
    if trimmed.is_empty() {
        return MediaUri {
            mime_type: fallback,
            payload: MediaPayload::Base64(""),
            encoding: ImageEncoding::Empty,
        };
    }
    if let Some(after_scheme) = strip_data_scheme(trimmed) {
        let Some((metadata, data)) = after_scheme.split_once(',') else {
            return MediaUri {
                mime_type: fallback,
                payload: MediaPayload::MalformedDataUrl(
                    "malformed data URL: missing ',' separator",
                ),
                encoding: ImageEncoding::DataUrl,
            };
        };
        let Some((before_base64, last_param)) = metadata.rsplit_once(';') else {
            return MediaUri {
                mime_type: parse_media_type(metadata),
                payload: MediaPayload::MalformedDataUrl("data URL must use ;base64 encoding"),
                encoding: ImageEncoding::DataUrl,
            };
        };
        if !last_param.trim_ascii().eq_ignore_ascii_case("base64") {
            return MediaUri {
                mime_type: parse_media_type(metadata),
                payload: MediaPayload::MalformedDataUrl("data URL must use ;base64 encoding"),
                encoding: ImageEncoding::DataUrl,
            };
        }
        return MediaUri {
            mime_type: merge_media_types(parse_media_type(before_base64), fallback),
            payload: MediaPayload::Base64(data),
            encoding: ImageEncoding::DataUrl,
        };
    }
    MediaUri {
        mime_type: fallback,
        payload: MediaPayload::Base64(trimmed),
        encoding: ImageEncoding::RawBase64,
    }
}

fn strip_ascii_whitespace(encoded: &str) -> Cow<'_, [u8]> {
    let bytes = encoded.as_bytes();
    if bytes.iter().any(u8::is_ascii_whitespace) {
        Cow::Owned(
            bytes
                .iter()
                .copied()
                .filter(|byte| !byte.is_ascii_whitespace())
                .collect(),
        )
    } else {
        Cow::Borrowed(bytes)
    }
}

fn decode_image_base64(encoded: &str) -> std::result::Result<Vec<u8>, String> {
    let cleaned = strip_ascii_whitespace(encoded);
    if cleaned.is_empty() {
        return Err("empty payload".into());
    }
    let engine = if cleaned.iter().any(|&byte| byte == b'-' || byte == b'_') {
        &IMAGE_BASE64_URL_SAFE
    } else {
        &IMAGE_BASE64_STANDARD
    };
    let data = engine
        .decode(cleaned.as_ref())
        .map_err(|error| error.to_string())?;
    if data.is_empty() {
        return Err("empty payload".into());
    }
    Ok(data)
}

fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    "image/png"
}

fn image_decode_error(
    location: ImageLocation,
    mime_type: &ParsedMime,
    encoding: ImageEncoding,
    data_len: usize,
    reason: &str,
) -> Error {
    let mime_label = mime_type.diagnostic_label();
    tracing::warn!(
        message_index = location.message_index,
        tool_result_index = location.tool_result_index,
        part_index = location.part_index,
        source = location.source.as_str(),
        mime_type = mime_label,
        encoding = encoding.as_str(),
        data_len,
        reason,
        "failed to decode RunInference image"
    );
    let mut details = format!(
        "source={}, message_index={}",
        location.source.as_str(),
        location.message_index
    );
    if let Some(tool_result_index) = location.tool_result_index {
        let _ = write!(details, ", tool_result_index={tool_result_index}");
    }
    let _ = write!(
        details,
        ", part_index={}, mime_type={mime_label}, encoding={}, data_len={data_len}",
        location.part_index,
        encoding.as_str()
    );
    Error::Protocol(format!("invalid RunInference image ({details}): {reason}"))
}

fn image_data(
    value: &str,
    fallback_mime: Option<&str>,
    location: ImageLocation,
) -> Result<MediaData> {
    let MediaUri {
        mime_type,
        payload,
        encoding,
    } = split_media_uri(value, fallback_mime.unwrap_or(""));
    let encoded = match payload {
        MediaPayload::Base64(encoded) => encoded,
        MediaPayload::MalformedDataUrl(reason) => {
            return Err(image_decode_error(
                location,
                &mime_type,
                encoding,
                value.len(),
                reason,
            ));
        }
    };
    let data = decode_image_base64(encoded).map_err(|reason| {
        image_decode_error(location, &mime_type, encoding, value.len(), &reason)
    })?;
    let resolved_mime = match mime_type {
        ParsedMime::Valid(mime) => mime,
        ParsedMime::Empty | ParsedMime::Invalid => sniff_image_mime(&data).to_owned(),
    };
    Ok(MediaData {
        mime_type: resolved_mime,
        data,
    })
}

fn file_data(value: &str, fallback_mime: &str) -> Result<MediaData> {
    let MediaUri {
        mime_type, payload, ..
    } = split_media_uri(value, fallback_mime);
    let ParsedMime::Valid(mime_type) = mime_type else {
        return Err(Error::Protocol(
            "RunInference file content requires a media type".into(),
        ));
    };
    let encoded = match payload {
        MediaPayload::Base64(encoded) => encoded,
        MediaPayload::MalformedDataUrl(reason) => {
            return Err(Error::Protocol(format!(
                "invalid RunInference file: {reason}"
            )));
        }
    };
    let data = STANDARD
        .decode(encoded)
        .map_err(|error| Error::Protocol(format!("invalid RunInference file: {error}")))?;
    Ok(MediaData { mime_type, data })
}

#[cfg(test)]
mod tests {
    use prost_types::{Struct, Value as ProtoValue, value::Kind};

    use super::*;
    use crate::model::ModelLatency;

    fn project_with_run_model(
        input: &pb::InferenceStreamRequest,
        model_id: &str,
        run_requested: Option<&pb::InferenceRequestedModel>,
        models: &[CatalogModel],
        subagent_mode: SubagentMode,
    ) -> Result<ModelRequest> {
        let defaults = run_requested
            .map(Options::parse)
            .transpose()?
            .unwrap_or_default();
        let catalog = task_catalog(models, &HashSet::new());
        project(input, model_id, defaults, &catalog, subagent_mode).map(|(request, _)| request)
    }

    #[test]
    fn sampling_config_projects_stop_sequences_out_of_extra_params() {
        let input = pb::InferenceStreamRequest {
            messages: vec![text(1, "hello")],
            model_config: Some(pb::InferenceModelConfig {
                temperature: Some(0.3),
                top_p: Some(0.7),
                stop_sequences: vec!["STOP".into(), "END".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        let request =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        assert_eq!(request.model.stop_sequences, vec!["STOP", "END"]);
        assert_eq!(request.model.extra_params["temperature"], 0.3_f32);
        assert_eq!(request.model.extra_params["top_p"], 0.7_f32);
        assert!(request.model.extra_params.get("stop").is_none());
    }

    #[test]
    fn sampling_config_skips_non_finite_values_and_keeps_valid_fields() {
        use serde_json::json;

        for (temperature, top_p, expected_extra) in [
            (f32::NAN, 0.7_f32, json!({ "top_p": 0.7_f32 })),
            (f32::INFINITY, 0.0_f32, json!({ "top_p": 0.0_f32 })),
            (f32::NEG_INFINITY, 0.5_f32, json!({ "top_p": 0.5_f32 })),
            (0.0_f32, f32::NAN, json!({ "temperature": 0.0_f32 })),
            (0.3_f32, f32::INFINITY, json!({ "temperature": 0.3_f32 })),
            (
                0.0_f32,
                f32::NEG_INFINITY,
                json!({ "temperature": 0.0_f32 }),
            ),
            (f32::NAN, f32::INFINITY, json!({})),
            (f32::NEG_INFINITY, f32::NAN, json!({})),
            (
                0.0_f32,
                0.0_f32,
                json!({ "temperature": 0.0_f32, "top_p": 0.0_f32 }),
            ),
        ] {
            let input = pb::InferenceStreamRequest {
                messages: vec![text(1, "hello")],
                model_config: Some(pb::InferenceModelConfig {
                    max_tokens: Some(256),
                    temperature: Some(temperature),
                    top_p: Some(top_p),
                    stop_sequences: vec!["STOP".into(), "END".into()],
                    ..Default::default()
                }),
                ..Default::default()
            };
            let request =
                project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync)
                    .unwrap();
            assert_eq!(
                request.model.extra_params, expected_extra,
                "temperature={temperature:?} top_p={top_p:?}"
            );
            assert_eq!(request.model.max_output_tokens, Some(256));
            assert_eq!(request.model.stop_sequences, vec!["STOP", "END"]);
        }
    }

    #[test]
    fn unchanged_client_history_remains_an_exact_provider_prefix() {
        let mut input = pb::InferenceStreamRequest {
            messages: vec![text(4, "You are an assistant"), text(1, "First question")],
            ..Default::default()
        };
        let first =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        input.messages.push(text(2, "First answer"));
        input.messages.push(text(1, "Second question"));
        let second =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();

        assert_eq!(first.prompt.instructions, second.prompt.instructions);
        assert_eq!(first.history, second.history[..first.history.len()]);
    }

    #[test]
    fn tool_parameters_use_the_nested_json_schema() {
        let schema = Struct {
            fields: [(
                "type".into(),
                ProtoValue {
                    kind: Some(Kind::StringValue("object".into())),
                },
            )]
            .into_iter()
            .collect(),
        };
        let input = pb::InferenceStreamRequest {
            tools: vec![pb::InferenceAgentTool {
                name: "Shell".into(),
                parameters: Some(Struct {
                    fields: [(
                        "jsonSchema".into(),
                        ProtoValue {
                            kind: Some(Kind::StructValue(schema)),
                        },
                    )]
                    .into_iter()
                    .collect(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };

        let request =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        assert_eq!(
            request.prompt.tools[0].parameters,
            serde_json::json!({"type":"object"})
        );
    }

    #[test]
    fn projects_file_parts_with_their_filename_media_type_and_bytes() {
        let input = pb::InferenceStreamRequest {
            messages: vec![pb::InferenceCoreMessage {
                role: 1,
                content: Some(pb::inference_core_message::Content::Parts(
                    pb::InferenceContentParts {
                        parts: vec![pb::InferenceContentPart {
                            part: Some(pb::inference_content_part::Part::File(
                                pb::InferenceFilePart {
                                    data: "data:application/pdf;base64,JVBERi0x".into(),
                                    media_type: "application/octet-stream".into(),
                                    filename: Some("report.pdf".into()),
                                    ..Default::default()
                                },
                            )),
                        }],
                    },
                )),
                ..Default::default()
            }],
            ..Default::default()
        };
        let request =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        assert_eq!(
            request.history[0].content,
            ProjectedContent::Parts(vec![ContentPart::File {
                mime_type: "application/pdf".into(),
                filename: Some("report.pdf".into()),
                data: b"%PDF-1".to_vec(),
            }])
        );
    }

    #[test]
    fn empty_or_invalid_raw_tool_call_args_fall_back_to_empty_object() {
        let input = pb::InferenceStreamRequest {
            messages: vec![pb::InferenceCoreMessage {
                role: ROLE_ASSISTANT,
                tool_calls: vec![
                    pb::InferenceToolCall {
                        tool_call_id: "c1".into(),
                        tool_name: "ping".into(),
                        args: None,
                        raw_tool_call_args: Some(String::new()),
                    },
                    pb::InferenceToolCall {
                        tool_call_id: "c2".into(),
                        tool_name: "lookup".into(),
                        args: None,
                        raw_tool_call_args: Some("not json".into()),
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let request =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        let ProjectedContent::Assistant { calls, .. } = &request.history[0].content else {
            panic!("expected assistant message");
        };
        assert_eq!(calls[0].arguments, serde_json::json!({}));
        assert_eq!(calls[1].arguments, serde_json::json!({}));
    }

    #[test]
    fn run_requested_model_supplies_reasoning_fast_and_context_when_invoke_omits_it() {
        let run_requested = pb::InferenceRequestedModel {
            model_id: "custom:p/gpt-5".into(),
            max_mode: false,
            parameters: vec![
                pb::InferenceModelParameterValue {
                    id: "context".into(),
                    value: "356k".into(),
                },
                pb::InferenceModelParameterValue {
                    id: "reasoning".into(),
                    value: "xhigh".into(),
                },
                pb::InferenceModelParameterValue {
                    id: "fast".into(),
                    value: "true".into(),
                },
            ],
            built_in_model: false,
        };
        let invoke = pb::InferenceStreamRequest {
            messages: vec![text(1, "hello")],
            ..Default::default()
        };

        let projected = project_with_run_model(
            &invoke,
            "custom:p/gpt-5",
            Some(&run_requested),
            &[],
            SubagentMode::Sync,
        )
        .unwrap();
        assert_eq!(projected.model.reasoning, Reasoning::Effort("xhigh".into()));
        assert_eq!(projected.model.latency, ModelLatency::Fast);
        assert_eq!(projected.model.context_window_tokens, Some(356_000));
    }

    #[test]
    fn invoke_requested_model_overrides_run_parameters() {
        let run_requested = pb::InferenceRequestedModel {
            model_id: "custom:p/gpt-5".into(),
            max_mode: false,
            parameters: vec![
                pb::InferenceModelParameterValue {
                    id: "context".into(),
                    value: "356k".into(),
                },
                pb::InferenceModelParameterValue {
                    id: "reasoning".into(),
                    value: "high".into(),
                },
                pb::InferenceModelParameterValue {
                    id: "fast".into(),
                    value: "true".into(),
                },
            ],
            built_in_model: false,
        };
        let invoke = pb::InferenceStreamRequest {
            messages: vec![text(1, "hello")],
            requested_model: Some(pb::InferenceRequestedModel {
                parameters: vec![
                    pb::InferenceModelParameterValue {
                        id: "reasoning".into(),
                        value: "low".into(),
                    },
                    pb::InferenceModelParameterValue {
                        id: "fast".into(),
                        value: "false".into(),
                    },
                ],
                ..Default::default()
            }),
            ..Default::default()
        };

        let projected = project_with_run_model(
            &invoke,
            "custom:p/gpt-5",
            Some(&run_requested),
            &[],
            SubagentMode::Sync,
        )
        .unwrap();
        assert_eq!(projected.model.reasoning, Reasoning::Effort("low".into()));
        assert_eq!(projected.model.latency, ModelLatency::Standard);
        assert_eq!(projected.model.context_window_tokens, Some(356_000));
    }

    #[test]
    fn default_effort_is_never_forwarded_as_literal_provider_effort() {
        let run_requested = pb::InferenceRequestedModel {
            model_id: "custom:p/gpt-5".into(),
            parameters: vec![pb::InferenceModelParameterValue {
                id: "reasoning".into(),
                value: "default".into(),
            }],
            ..Default::default()
        };
        let invoke = pb::InferenceStreamRequest {
            messages: vec![text(1, "hello")],
            ..Default::default()
        };
        let projected = project_with_run_model(
            &invoke,
            "custom:p/gpt-5",
            Some(&run_requested),
            &[],
            SubagentMode::Sync,
        )
        .unwrap();
        assert_eq!(projected.model.reasoning, Reasoning::Off);
        assert_eq!(projected.model.reasoning.effort(), None);
    }

    #[test]
    fn thinking_and_reasoning_effort_parameters_project_cleanly() {
        let invoke = pb::InferenceStreamRequest {
            messages: vec![text(1, "hello")],
            requested_model: Some(pb::InferenceRequestedModel {
                parameters: vec![
                    pb::InferenceModelParameterValue {
                        id: "thinking".into(),
                        value: "true".into(),
                    },
                    pb::InferenceModelParameterValue {
                        id: "reasoning_effort".into(),
                        value: "medium".into(),
                    },
                ],
                ..Default::default()
            }),
            ..Default::default()
        };
        let projected =
            project_with_run_model(&invoke, "custom:p/gpt-5", None, &[], SubagentMode::Sync)
                .unwrap();
        assert_eq!(
            projected.model.reasoning,
            Reasoning::Effort("medium".into())
        );

        let disabled = pb::InferenceStreamRequest {
            messages: vec![text(1, "hello")],
            requested_model: Some(pb::InferenceRequestedModel {
                max_mode: true,
                parameters: vec![pb::InferenceModelParameterValue {
                    id: "thinking".into(),
                    value: "false".into(),
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let projected =
            project_with_run_model(&disabled, "custom:p/gpt-5", None, &[], SubagentMode::Sync)
                .unwrap();
        assert_eq!(projected.model.reasoning, Reasoning::Off);
    }

    #[test]
    fn max_mode_enables_adaptive_reasoning_and_none_or_off_disables_it() {
        let max_only = pb::InferenceRequestedModel {
            max_mode: true,
            ..Default::default()
        };
        let invoke = pb::InferenceStreamRequest {
            messages: vec![text(1, "hello")],
            ..Default::default()
        };
        let adaptive = project_with_run_model(
            &invoke,
            "custom:p/gpt-5",
            Some(&max_only),
            &[],
            SubagentMode::Sync,
        )
        .unwrap();
        assert_eq!(adaptive.model.reasoning, Reasoning::Adaptive);

        for disabled in ["none", "off"] {
            let run_requested = pb::InferenceRequestedModel {
                max_mode: true,
                parameters: vec![pb::InferenceModelParameterValue {
                    id: "reasoning".into(),
                    value: disabled.into(),
                }],
                ..Default::default()
            };
            let off = project_with_run_model(
                &invoke,
                "custom:p/gpt-5",
                Some(&run_requested),
                &[],
                SubagentMode::Sync,
            )
            .unwrap();
            assert_eq!(off.model.reasoning, Reasoning::Off);
        }
    }

    #[test]
    fn sync_subagent_mode_strips_run_in_background_and_background_hint_from_task() {
        let properties = Struct {
            fields: [
                (
                    "prompt".into(),
                    ProtoValue {
                        kind: Some(Kind::StructValue(Struct::default())),
                    },
                ),
                (
                    "run_in_background".into(),
                    ProtoValue {
                        kind: Some(Kind::StructValue(Struct::default())),
                    },
                ),
            ]
            .into_iter()
            .collect(),
        };
        let schema = Struct {
            fields: [
                (
                    "type".into(),
                    ProtoValue {
                        kind: Some(Kind::StringValue("object".into())),
                    },
                ),
                (
                    "properties".into(),
                    ProtoValue {
                        kind: Some(Kind::StructValue(properties)),
                    },
                ),
                (
                    "required".into(),
                    ProtoValue {
                        kind: Some(Kind::ListValue(prost_types::ListValue {
                            values: vec![
                                ProtoValue {
                                    kind: Some(Kind::StringValue("prompt".into())),
                                },
                                ProtoValue {
                                    kind: Some(Kind::StringValue("run_in_background".into())),
                                },
                            ],
                        })),
                    },
                ),
            ]
            .into_iter()
            .collect(),
        };
        let input = pb::InferenceStreamRequest {
            tools: vec![pb::InferenceAgentTool {
                name: "Task".into(),
                description: "Launch a subagent.\n\nWhen an agent runs in the background, you will be automatically notified when it completes.".into(),
                parameters: Some(schema),
                ..Default::default()
            }],
            ..Default::default()
        };

        let sync =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        let sync_tool = &sync.prompt.tools[0];
        assert!(
            sync_tool.parameters["properties"]
                .get("run_in_background")
                .is_none()
        );
        assert!(sync_tool.parameters["properties"].get("prompt").is_some());
        assert_eq!(
            sync_tool.parameters["required"],
            serde_json::json!(["prompt"])
        );
        assert_eq!(sync_tool.description, "Launch a subagent.");

        let async_mode =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Async).unwrap();
        let async_tool = &async_mode.prompt.tools[0];
        assert!(
            async_tool.parameters["properties"]
                .get("run_in_background")
                .is_some()
        );
        assert!(
            async_tool
                .description
                .contains("When an agent runs in the background,")
        );
    }

    fn sample_grok_title_input() -> (
        Vec<CatalogModel>,
        pb::InferenceRequestedModel,
        pb::InferenceStreamRequest,
    ) {
        let models = vec![
            CatalogModel {
                id: "custom:p/main".into(),
                model_id: "main".into(),
                display_name: "Main Model".into(),
                description: None,
                provider_type: "openai".into(),
                max_output_tokens: None,
                images: false,
                context_window: Some(200_000),
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: true,
                default_fast: false,
            },
            CatalogModel {
                id: "custom:p/free".into(),
                model_id: "free".into(),
                display_name: "Free Summary".into(),
                description: None,
                provider_type: "openai".into(),
                max_output_tokens: None,
                images: false,
                context_window: Some(32_000),
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: false,
                default_fast: false,
            },
        ];
        let run_requested = pb::InferenceRequestedModel {
            model_id: "custom:p/main".into(),
            max_mode: true,
            parameters: vec![
                pb::InferenceModelParameterValue {
                    id: "effort".into(),
                    value: "high".into(),
                },
                pb::InferenceModelParameterValue {
                    id: "fast".into(),
                    value: "true".into(),
                },
                pb::InferenceModelParameterValue {
                    id: "context".into(),
                    value: "200k".into(),
                },
            ],
            ..Default::default()
        };
        let input = pb::InferenceStreamRequest {
            messages: vec![
                text(
                    ROLE_SYSTEM_MESSAGE,
                    "You are tasked with generating the session title. The user is asking...",
                ),
                text(ROLE_USER, "<user_query>\nhello\n</user_query>"),
            ],
            tools: vec![pb::InferenceAgentTool {
                name: "session_title".into(),
                description: "Final session title".into(),
                parameters: None,
                ..Default::default()
            }],
            model_config: Some(pb::InferenceModelConfig {
                max_tokens: Some(128),
                temperature: Some(0.5),
                top_p: None,
                stop_sequences: vec!["\n".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        (models, run_requested, input)
    }

    #[test]
    fn grok_side_call_override_reroutes_session_title_and_drops_main_model_flags() {
        let (models, run_requested, input) = sample_grok_title_input();
        let mut request = project_with_run_model(
            &input,
            "custom:p/main",
            Some(&run_requested),
            &models,
            SubagentMode::Sync,
        )
        .unwrap();
        let overrides = GrokSideCallModels {
            session_summary: Some("custom:p/free".into()),
            session_summary_reasoning_effort: None,
            prompt_suggestions: None,
            prompt_suggestions_reasoning_effort: None,
        };

        apply_grok_side_call_override(
            &mut request,
            &input,
            "7c282ec7-531d-47f4-ab1a-a2b395b31132",
            &overrides,
            &models,
        );

        assert_eq!(request.model.model_id, "custom:p/free");
        assert_eq!(request.model.display_name.as_deref(), Some("Free Summary"));
        assert_eq!(request.model.context_window_tokens, Some(32_000));
        assert_eq!(request.model.reasoning, Reasoning::Off);
        assert_eq!(request.model.latency, ModelLatency::Standard);
        assert_eq!(request.model.max_output_tokens, Some(128));
        assert_eq!(request.model.stop_sequences, vec!["\n"]);
        assert_eq!(request.model.extra_params["temperature"], 0.5);
    }

    #[test]
    fn grok_side_call_override_applies_reasoning_effort_even_on_same_model() {
        let (models, run_requested, input) = sample_grok_title_input();
        let mut request = project_with_run_model(
            &input,
            "custom:p/main",
            Some(&run_requested),
            &models,
            SubagentMode::Sync,
        )
        .unwrap();
        let overrides = GrokSideCallModels {
            session_summary: Some("custom:p/main".into()),
            session_summary_reasoning_effort: Some("low".into()),
            prompt_suggestions: None,
            prompt_suggestions_reasoning_effort: None,
        };

        apply_grok_side_call_override(
            &mut request,
            &input,
            "7c282ec7-531d-47f4-ab1a-a2b395b31132",
            &overrides,
            &models,
        );

        assert_eq!(request.model.model_id, "custom:p/main");
        assert_eq!(request.model.reasoning, Reasoning::Effort("low".into()));
    }

    #[test]
    fn grok_side_call_override_covers_all_daemon_side_calls_and_leaves_main_turns_alone() {
        let models = vec![
            CatalogModel {
                id: "custom:p/summary".into(),
                model_id: "summary".into(),
                display_name: "Summary".into(),
                description: None,
                provider_type: "openai".into(),
                max_output_tokens: None,
                images: false,
                context_window: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: false,
                default_fast: false,
            },
            CatalogModel {
                id: "custom:p/suggest".into(),
                model_id: "suggest".into(),
                display_name: "Suggest".into(),
                description: None,
                provider_type: "openai".into(),
                max_output_tokens: None,
                images: false,
                context_window: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: false,
                default_fast: false,
            },
        ];
        let overrides = GrokSideCallModels {
            session_summary: Some("custom:p/summary".into()),
            session_summary_reasoning_effort: None,
            prompt_suggestions: Some("custom:p/suggest".into()),
            prompt_suggestions_reasoning_effort: Some("medium".into()),
        };

        for (run_id, system, expected) in [
            (
                "run-1",
                "Generate a session title for the conversation in <conversation></conversation>.",
                "custom:p/summary",
            ),
            (
                "run-2",
                "Write an ultra-short dashboard line that captures the AGENT'S REPLY to the user's message.",
                "custom:p/summary",
            ),
            (
                "run-3",
                "Write ONE sentence recap body for a user returning from idle, based on the session.",
                "custom:p/summary",
            ),
            (
                "xai-promptsuggest-1234",
                "You predict the next line the USER will type into their coding agent.",
                "custom:p/suggest",
            ),
            (
                "run-main",
                "You are a helpful coding assistant.",
                "custom:p/main",
            ),
        ] {
            let input = pb::InferenceStreamRequest {
                messages: vec![text(ROLE_SYSTEM_MESSAGE, system), text(ROLE_USER, "hi")],
                ..Default::default()
            };
            let mut request =
                project_with_run_model(&input, "custom:p/main", None, &models, SubagentMode::Sync)
                    .unwrap();
            apply_grok_side_call_override(&mut request, &input, run_id, &overrides, &models);
            assert_eq!(request.model.model_id, expected, "run_id={run_id}");
        }
    }

    #[test]
    fn grok_side_call_override_keeps_session_model_when_configured_model_missing() {
        let input = pb::InferenceStreamRequest {
            messages: vec![
                text(
                    ROLE_SYSTEM_MESSAGE,
                    "Write an ultra-short dashboard line that captures the AGENT'S REPLY to the user's message.",
                ),
                text(ROLE_USER, "hi"),
            ],
            ..Default::default()
        };
        let mut request =
            project_with_run_model(&input, "custom:p/main", None, &[], SubagentMode::Sync).unwrap();
        let overrides = GrokSideCallModels {
            session_summary: Some("custom:p/deleted".into()),
            session_summary_reasoning_effort: Some("low".into()),
            prompt_suggestions: None,
            prompt_suggestions_reasoning_effort: None,
        };

        apply_grok_side_call_override(&mut request, &input, "run-1", &overrides, &[]);

        assert_eq!(request.model.model_id, "custom:p/main");
    }

    #[test]
    fn assistant_history_accepts_multiple_reasoning_signatures_and_skips_empty_or_foreign_parts() {
        let input = pb::InferenceStreamRequest {
            messages: vec![
                text(ROLE_USER, "step"),
                pb::InferenceCoreMessage {
                    role: ROLE_ASSISTANT,
                    content: Some(pb::inference_core_message::Content::Text("done".into())),
                    reasoning_parts: vec![
                        pb::InferenceReasoningPart {
                            text: "first ".into(),
                            signature: Some("sig-1".into()),
                            model_name: Some("custom:p/claude".into()),
                            ..Default::default()
                        },
                        pb::InferenceReasoningPart {
                            is_redacted: true,
                            text: String::new(),
                            signature: Some(String::new()),
                            redacted_data: Some("opaque-1".into()),
                            model_name: Some("custom:p/claude".into()),
                            ..Default::default()
                        },
                        pb::InferenceReasoningPart {
                            text: "blank-sig ".into(),
                            signature: Some("   ".into()),
                            redacted_data: Some(" \t ".into()),
                            model_name: Some("custom:p/claude".into()),
                            ..Default::default()
                        },
                        pb::InferenceReasoningPart {
                            text: "foreign ".into(),
                            signature: Some("gemini-thought-sig".into()),
                            model_name: Some("custom:p/gemini".into()),
                            ..Default::default()
                        },
                        pb::InferenceReasoningPart {
                            text: "second".into(),
                            signature: Some("sig-2".into()),
                            model_name: None,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let request =
            project_with_run_model(&input, "custom:p/claude", None, &[], SubagentMode::Sync)
                .unwrap();
        let ProjectedContent::Assistant {
            text,
            thinking,
            replay_state,
            ..
        } = &request.history[1].content
        else {
            panic!("expected assistant message");
        };
        assert_eq!(text, "done");
        assert_eq!(thinking, "first blank-sig foreign second");
        let state = replay_state.as_ref().expect("matching signed blocks kept");
        assert_eq!(state.provider_kind, "anthropic");
        assert_eq!(
            state.value["blocks"],
            serde_json::json!([
                { "type": "thinking", "thinking": "first ", "signature": "sig-1" },
                { "type": "redacted_thinking", "data": "opaque-1" },
                { "type": "thinking", "thinking": "second", "signature": "sig-2" },
            ])
        );
    }

    #[test]
    fn cross_model_switch_drops_foreign_reasoning_signatures_and_native_replay_state() {
        let legacy_native = serde_json::to_string(&ProviderReplayState {
            provider_kind: "openai_responses".into(),
            value: serde_json::json!({ "items": [{ "type": "reasoning", "encrypted_content": "enc" }] }),
        })
        .unwrap();
        let tagged_native = serde_json::to_string(&NativeReplayEnvelope {
            state: ProviderReplayState {
                provider_kind: "openai_responses".into(),
                value: serde_json::json!({ "items": [{ "type": "reasoning", "encrypted_content": "enc-tagged" }] }),
            },
            model_id: Some("custom:p1/gpt-5".into()),
        })
        .unwrap();
        let input = pb::InferenceStreamRequest {
            messages: vec![
                text(ROLE_USER, "hi"),
                pb::InferenceCoreMessage {
                    role: ROLE_ASSISTANT,
                    content: Some(pb::inference_core_message::Content::Text("reply".into())),
                    reasoning_parts: vec![
                        pb::InferenceReasoningPart {
                            text: "other model thought".into(),
                            signature: Some("foreign-sig".into()),
                            model_name: Some("custom:p1/gpt-5".into()),
                            ..Default::default()
                        },
                        pb::InferenceReasoningPart {
                            text: " unattributed".into(),
                            signature: None,
                            model_name: None,
                            ..Default::default()
                        },
                    ],
                    anthropic_native_content: Some(legacy_native.clone()),
                    ..Default::default()
                },
                pb::InferenceCoreMessage {
                    role: ROLE_ASSISTANT,
                    content: Some(pb::inference_core_message::Content::Text("reply2".into())),
                    reasoning_parts: vec![],
                    anthropic_native_content: Some(tagged_native),
                    ..Default::default()
                },
                pb::InferenceCoreMessage {
                    role: ROLE_ASSISTANT,
                    content: Some(pb::inference_core_message::Content::Text("reply3".into())),
                    reasoning_parts: vec![],
                    anthropic_native_content: Some(legacy_native),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let switched =
            project_with_run_model(&input, "custom:p2/gpt-5", None, &[], SubagentMode::Sync)
                .unwrap();
        let ProjectedContent::Assistant {
            thinking,
            replay_state,
            ..
        } = &switched.history[1].content
        else {
            panic!("expected assistant message");
        };
        assert_eq!(thinking, "other model thought unattributed");
        assert!(
            replay_state.is_none(),
            "explicit foreign model_name must drop legacy native replay state even alongside an unattributed part"
        );
        let ProjectedContent::Assistant { replay_state, .. } = &switched.history[2].content else {
            panic!("expected tagged assistant message");
        };
        assert!(
            replay_state.is_none(),
            "model_id-tagged native replay state must be dropped on cross-provider switch even when reasoning_parts is empty"
        );
        let ProjectedContent::Assistant { replay_state, .. } = &switched.history[3].content else {
            panic!("expected legacy unattributed assistant message");
        };
        assert!(
            replay_state.is_some(),
            "legacy untagged native replay state without reasoning_parts attribution stays available"
        );

        let same_model =
            project_with_run_model(&input, "custom:p1/gpt-5", None, &[], SubagentMode::Sync)
                .unwrap();
        let ProjectedContent::Assistant { replay_state, .. } = &same_model.history[2].content
        else {
            panic!("expected tagged assistant message");
        };
        assert!(
            replay_state.is_some(),
            "model_id-tagged native replay state is preserved for the matching model"
        );
    }

    #[test]
    fn grok_side_call_override_clears_replay_state_only_when_model_changes() {
        let (models, run_requested, mut input) = sample_grok_title_input();
        input.messages.push(pb::InferenceCoreMessage {
            role: ROLE_ASSISTANT,
            content: Some(pb::inference_core_message::Content::Text("prev".into())),
            reasoning_parts: vec![pb::InferenceReasoningPart {
                text: "plan".into(),
                signature: Some("sig-main".into()),
                model_name: Some("custom:p/main".into()),
                ..Default::default()
            }],
            ..Default::default()
        });

        let mut switched = project_with_run_model(
            &input,
            "custom:p/main",
            Some(&run_requested),
            &models,
            SubagentMode::Sync,
        )
        .unwrap();
        let switch_overrides = GrokSideCallModels {
            session_summary: Some("custom:p/free".into()),
            session_summary_reasoning_effort: None,
            prompt_suggestions: None,
            prompt_suggestions_reasoning_effort: None,
        };
        apply_grok_side_call_override(&mut switched, &input, "run-1", &switch_overrides, &models);
        let ProjectedContent::Assistant { replay_state, .. } = &switched.history[1].content else {
            panic!("expected assistant message");
        };
        assert!(replay_state.is_none());

        let mut same = project_with_run_model(
            &input,
            "custom:p/main",
            Some(&run_requested),
            &models,
            SubagentMode::Sync,
        )
        .unwrap();
        let same_overrides = GrokSideCallModels {
            session_summary: Some("custom:p/main".into()),
            session_summary_reasoning_effort: Some("low".into()),
            prompt_suggestions: None,
            prompt_suggestions_reasoning_effort: None,
        };
        apply_grok_side_call_override(&mut same, &input, "run-1", &same_overrides, &models);
        let ProjectedContent::Assistant { replay_state, .. } = &same.history[1].content else {
            panic!("expected assistant message");
        };
        assert!(replay_state.is_some());
    }

    fn text(role: i32, content: &str) -> pb::InferenceCoreMessage {
        pb::InferenceCoreMessage {
            role,
            content: Some(pb::inference_core_message::Content::Text(content.into())),
            ..Default::default()
        }
    }

    fn image_part(data: impl Into<String>, mime_type: Option<&str>) -> pb::InferenceContentPart {
        pb::InferenceContentPart {
            part: Some(pb::inference_content_part::Part::Image(
                pb::InferenceImagePart {
                    data: data.into(),
                    mime_type: mime_type.map(str::to_owned),
                    ..Default::default()
                },
            )),
        }
    }

    fn text_part(content: &str) -> pb::InferenceContentPart {
        pb::InferenceContentPart {
            part: Some(pb::inference_content_part::Part::Text(
                pb::InferenceTextPart {
                    text: content.into(),
                    ..Default::default()
                },
            )),
        }
    }

    fn user_parts_message(parts: Vec<pb::InferenceContentPart>) -> pb::InferenceCoreMessage {
        pb::InferenceCoreMessage {
            role: ROLE_USER,
            content: Some(pb::inference_core_message::Content::Parts(
                pb::InferenceContentParts { parts },
            )),
            ..Default::default()
        }
    }

    fn tool_result_message(
        experimental_content: Vec<pb::InferenceContentPart>,
    ) -> pb::InferenceCoreMessage {
        pb::InferenceCoreMessage {
            role: ROLE_TOOL,
            content: Some(pb::inference_core_message::Content::ToolContent(
                pb::InferenceToolResultContent {
                    parts: vec![pb::InferenceToolResultPart {
                        tool_call_id: "call-1".into(),
                        tool_name: "read_image".into(),
                        result: Some(ProtoValue {
                            kind: Some(Kind::StringValue("ok".into())),
                        }),
                        is_error: false,
                        experimental_content,
                        ..Default::default()
                    }],
                },
            )),
            ..Default::default()
        }
    }

    #[derive(Debug, Default)]
    struct CapturedEvent {
        level: String,
        fields: Vec<(String, String)>,
    }

    impl CapturedEvent {
        fn field(&self, name: &str) -> Option<&str> {
            self.fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }

        fn contains_text(&self, needle: &str) -> bool {
            self.fields.iter().any(|(_, value)| value.contains(needle))
        }
    }

    #[derive(Clone, Default)]
    struct EventCapture {
        events: std::sync::Arc<parking_lot::Mutex<Vec<CapturedEvent>>>,
    }

    impl EventCapture {
        fn take(&self) -> Vec<CapturedEvent> {
            std::mem::take(&mut *self.events.lock())
        }
    }

    struct FieldCollector {
        fields: Vec<(String, String)>,
    }

    impl tracing::field::Visit for FieldCollector {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.fields
                .push((field.name().to_owned(), value.to_owned()));
        }

        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.fields
                .push((field.name().to_owned(), value.to_string()));
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.fields
                .push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    impl tracing::Subscriber for EventCapture {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut collector = FieldCollector { fields: Vec::new() };
            event.record(&mut collector);
            self.events.lock().push(CapturedEvent {
                level: event.metadata().level().as_str().to_owned(),
                fields: collector.fields,
            });
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    #[test]
    fn user_image_decodes_whitespace_unpadded_and_url_safe_base64() {
        use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

        let jpeg_one_pad = b"\xFF\xD8\xFF\xFB\xEF";
        let jpeg_two_pad = b"\xFF\xD8\xFF\xFE";
        let std_padded = STANDARD.encode(jpeg_one_pad);
        let with_whitespace = format!("  {}\r\n\t{}  \n", &std_padded[..4], &std_padded[4..]);
        let std_unpadded_one = STANDARD_NO_PAD.encode(jpeg_one_pad);
        let std_unpadded_two = STANDARD_NO_PAD.encode(jpeg_two_pad);
        let url_padded = URL_SAFE.encode(jpeg_one_pad);
        let url_unpadded_one = URL_SAFE_NO_PAD.encode(jpeg_one_pad);
        let url_unpadded_two = URL_SAFE_NO_PAD.encode(jpeg_two_pad);
        assert!(url_unpadded_one.contains('-') && url_unpadded_one.contains('_'));
        assert!(url_unpadded_two.contains('_'));

        let input = pb::InferenceStreamRequest {
            messages: vec![user_parts_message(vec![
                image_part(with_whitespace, Some("image/jpeg")),
                image_part(std_unpadded_one, Some("image/jpeg")),
                image_part(std_unpadded_two, Some("image/jpeg")),
                image_part(url_padded, Some("image/jpeg")),
                image_part(url_unpadded_one, Some("image/jpeg")),
                image_part(url_unpadded_two, Some("image/jpeg")),
            ])],
            ..Default::default()
        };

        let request =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        assert_eq!(
            request.history[0].content,
            ProjectedContent::Parts(vec![
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg_one_pad.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg_one_pad.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg_two_pad.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg_one_pad.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg_one_pad.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg_two_pad.to_vec(),
                },
            ])
        );
    }

    #[test]
    fn user_image_strips_data_url_parameters_and_sniffs_blank_mime_types() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00";
        let jpeg = b"\xFF\xD8\xFF\xE0\x00";
        let gif87 = b"GIF87a\x01\x00";
        let gif89 = b"GIF89a\x01\x00";
        let webp = b"RIFF\x04\x00\x00\x00WEBP";
        let unknown = b"opaque-image-bytes";

        let input = pb::InferenceStreamRequest {
            messages: vec![user_parts_message(vec![
                image_part(
                    format!(
                        "data:image/jpeg;charset=utf-8;base64,{}",
                        STANDARD.encode(jpeg)
                    ),
                    None,
                ),
                image_part(
                    format!(
                        "data: image/webp ; charset=utf-8 ; base64,{}",
                        STANDARD.encode(webp)
                    ),
                    Some("image/png"),
                ),
                image_part(STANDARD.encode(png), Some("")),
                image_part(STANDARD.encode(jpeg), Some("   \t ")),
                image_part(format!("data:;base64,{}", STANDARD.encode(gif87)), None),
                image_part(
                    format!("data:  ;base64,{}", STANDARD.encode(gif89)),
                    Some(""),
                ),
                image_part(STANDARD.encode(webp), None),
                image_part(STANDARD.encode(unknown), Some("  ")),
            ])],
            ..Default::default()
        };

        let request =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        let ProjectedContent::Parts(parts) = &request.history[0].content else {
            panic!("expected user parts");
        };
        let mimes: Vec<&str> = parts
            .iter()
            .map(|part| match part {
                ContentPart::Image { mime_type, .. } => mime_type.as_str(),
                other => panic!("expected image part, got {other:?}"),
            })
            .collect();
        assert_eq!(
            mimes,
            vec![
                "image/jpeg",
                "image/webp",
                "image/png",
                "image/jpeg",
                "image/gif",
                "image/gif",
                "image/webp",
                "image/png",
            ]
        );
    }

    #[test]
    fn tool_result_experimental_content_images_support_lenient_base64_and_mime_normalization() {
        use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};

        let jpeg = b"\xFF\xD8\xFF\xFB\xEF";
        let webp = b"RIFF\x04\x00\x00\x00WEBP\xFB\xEF";
        let gif = b"GIF89a\x01\x00";
        let unknown = b"raw-tool-image";

        let jpeg_b64 = STANDARD.encode(jpeg);
        let input = pb::InferenceStreamRequest {
            messages: vec![tool_result_message(vec![
                image_part(
                    format!(
                        "data:image/jpeg;charset=utf-8;base64,{}\n{}",
                        &jpeg_b64[..4],
                        &jpeg_b64[4..]
                    ),
                    None,
                ),
                image_part(URL_SAFE_NO_PAD.encode(webp), Some("  ")),
                image_part(format!("data:;base64,{}", STANDARD.encode(gif)), Some("")),
                image_part(STANDARD_NO_PAD.encode(unknown), None),
            ])],
            ..Default::default()
        };

        let request =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        let ProjectedContent::ToolResult(tool_result) = &request.history[0].content else {
            panic!("expected tool result");
        };
        assert_eq!(
            tool_result.provider_parts,
            vec![
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/webp".into(),
                    data: webp.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/gif".into(),
                    data: gif.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/png".into(),
                    data: unknown.to_vec(),
                },
            ]
        );
    }

    #[test]
    fn invalid_user_images_return_protocol_error_and_warn_without_payload() {
        let capture = EventCapture::default();

        // Invalid raw base64: message_index = 1 (after leading system message), part_index = 1.
        let secret_user_payload = "SECRET_USER_PAYLOAD_NOT_VALID!!!";
        let user_invalid = pb::InferenceStreamRequest {
            messages: vec![
                text(ROLE_SYSTEM_MESSAGE, "sys"),
                user_parts_message(vec![
                    text_part("check image"),
                    image_part(secret_user_payload, Some("image/jpeg")),
                ]),
            ],
            ..Default::default()
        };
        let err = tracing::subscriber::with_default(capture.clone(), || {
            project_with_run_model(&user_invalid, "test-model", None, &[], SubagentMode::Sync)
                .unwrap_err()
        });
        let Error::Protocol(message) = err else {
            panic!("expected protocol error, got {err:?}");
        };
        assert!(message.contains("source=user"), "message={message}");
        assert!(message.contains("message_index=1"), "message={message}");
        assert!(message.contains("part_index=1"), "message={message}");
        assert!(
            message.contains("mime_type=image/jpeg"),
            "message={message}"
        );
        assert!(message.contains("encoding=raw_base64"), "message={message}");
        assert!(
            message.contains(&format!("data_len={}", secret_user_payload.len())),
            "message={message}"
        );
        assert!(
            !message.contains("SECRET_USER_PAYLOAD"),
            "error must not leak payload: {message}"
        );

        let events = capture.take();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].level, "WARN");
        assert_eq!(events[0].field("source"), Some("user"));
        assert_eq!(events[0].field("message_index"), Some("1"));
        assert_eq!(events[0].field("part_index"), Some("1"));
        assert_eq!(events[0].field("mime_type"), Some("image/jpeg"));
        assert_eq!(events[0].field("encoding"), Some("raw_base64"));
        assert_eq!(
            events[0].field("data_len"),
            Some(secret_user_payload.len().to_string().as_str())
        );
        assert!(!events[0].contains_text("SECRET_USER_PAYLOAD"));

        // Whitespace-only empty payload.
        let user_empty = pb::InferenceStreamRequest {
            messages: vec![user_parts_message(vec![image_part(" \r\n\t ", None)])],
            ..Default::default()
        };
        let err = tracing::subscriber::with_default(capture.clone(), || {
            project_with_run_model(&user_empty, "test-model", None, &[], SubagentMode::Sync)
                .unwrap_err()
        });
        let Error::Protocol(message) = err else {
            panic!("expected protocol error for empty image, got {err:?}");
        };
        assert!(message.contains("source=user"), "message={message}");
        assert!(message.contains("encoding=empty"), "message={message}");
        assert!(message.contains("data_len=5"), "message={message}");
        let events = capture.take();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].level, "WARN");
        assert_eq!(events[0].field("source"), Some("user"));
        assert_eq!(events[0].field("encoding"), Some("empty"));
        assert_eq!(events[0].field("data_len"), Some("5"));

        // Malformed data URL without comma must not leak payload.
        let no_comma = "data:image/png;base64SECRET_NO_COMMA";
        let malformed_data_url = pb::InferenceStreamRequest {
            messages: vec![user_parts_message(vec![image_part(
                no_comma,
                Some("image/png"),
            )])],
            ..Default::default()
        };
        let err = tracing::subscriber::with_default(capture.clone(), || {
            project_with_run_model(
                &malformed_data_url,
                "test-model",
                None,
                &[],
                SubagentMode::Sync,
            )
            .unwrap_err()
        });
        let Error::Protocol(message) = err else {
            panic!("expected protocol error for malformed data URL, got {err:?}");
        };
        assert!(message.contains("encoding=data_url"), "message={message}");
        assert!(!message.contains("SECRET_NO_COMMA"), "message={message}");
        let events = capture.take();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].field("encoding"), Some("data_url"));
        assert!(!events[0].contains_text("SECRET_NO_COMMA"));
    }

    #[test]
    fn invalid_tool_result_images_return_protocol_error_and_warn_without_payload() {
        let capture = EventCapture::default();

        // Tool result experimental_content with invalid data URL payload.
        let secret_tool_data = "data:image/png;charset=utf-8;base64,SECRET_TOOL_PAYLOAD!!!";
        let tool_invalid = pb::InferenceStreamRequest {
            messages: vec![
                text(ROLE_SYSTEM_MESSAGE, "sys"),
                text(ROLE_USER, "hi"),
                tool_result_message(vec![
                    text_part("caption"),
                    image_part(secret_tool_data, None),
                ]),
            ],
            ..Default::default()
        };
        let err = tracing::subscriber::with_default(capture.clone(), || {
            project_with_run_model(&tool_invalid, "test-model", None, &[], SubagentMode::Sync)
                .unwrap_err()
        });
        let Error::Protocol(message) = err else {
            panic!("expected protocol error for tool image, got {err:?}");
        };
        assert!(message.contains("source=tool_result"), "message={message}");
        assert!(message.contains("message_index=2"), "message={message}");
        assert!(message.contains("part_index=1"), "message={message}");
        assert!(message.contains("mime_type=image/png"), "message={message}");
        assert!(message.contains("encoding=data_url"), "message={message}");
        assert!(
            message.contains(&format!("data_len={}", secret_tool_data.len())),
            "message={message}"
        );
        assert!(
            !message.contains("SECRET_TOOL_PAYLOAD"),
            "error must not leak payload: {message}"
        );

        let events = capture.take();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].level, "WARN");
        assert_eq!(events[0].field("source"), Some("tool_result"));
        assert_eq!(events[0].field("message_index"), Some("2"));
        assert_eq!(events[0].field("part_index"), Some("1"));
        assert_eq!(events[0].field("mime_type"), Some("image/png"));
        assert_eq!(events[0].field("encoding"), Some("data_url"));
        assert_eq!(
            events[0].field("data_len"),
            Some(secret_tool_data.len().to_string().as_str())
        );
        assert!(!events[0].contains_text("SECRET_TOOL_PAYLOAD"));
    }

    #[test]
    fn empty_tool_result_data_url_reports_tool_result_and_part_indices() {
        let capture = EventCapture::default();
        let empty_data_url = "data:image/webp;base64,  \n ";
        let tool_empty_data_url = pb::InferenceStreamRequest {
            messages: vec![pb::InferenceCoreMessage {
                role: ROLE_TOOL,
                content: Some(pb::inference_core_message::Content::ToolContent(
                    pb::InferenceToolResultContent {
                        parts: vec![
                            pb::InferenceToolResultPart {
                                tool_call_id: "call-0".into(),
                                tool_name: "noop".into(),
                                result: Some(ProtoValue {
                                    kind: Some(Kind::StringValue("ok".into())),
                                }),
                                ..Default::default()
                            },
                            pb::InferenceToolResultPart {
                                tool_call_id: "call-1".into(),
                                tool_name: "read_image".into(),
                                result: Some(ProtoValue {
                                    kind: Some(Kind::StringValue("ok".into())),
                                }),
                                experimental_content: vec![
                                    text_part("prefix"),
                                    image_part(empty_data_url, None),
                                ],
                                ..Default::default()
                            },
                        ],
                    },
                )),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = tracing::subscriber::with_default(capture.clone(), || {
            project_with_run_model(
                &tool_empty_data_url,
                "test-model",
                None,
                &[],
                SubagentMode::Sync,
            )
            .unwrap_err()
        });
        let Error::Protocol(message) = err else {
            panic!("expected protocol error for empty data URL, got {err:?}");
        };
        assert!(message.contains("source=tool_result"), "message={message}");
        assert!(message.contains("tool_result_index=1"), "message={message}");
        assert!(message.contains("part_index=1"), "message={message}");
        assert!(
            message.contains("mime_type=image/webp"),
            "message={message}"
        );
        assert!(message.contains("encoding=data_url"), "message={message}");
        assert!(
            message.contains(&format!("data_len={}", empty_data_url.len())),
            "message={message}"
        );
        let events = capture.take();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].field("source"), Some("tool_result"));
        assert_eq!(events[0].field("tool_result_index"), Some("1"));
        assert_eq!(events[0].field("part_index"), Some("1"));
        assert_eq!(events[0].field("encoding"), Some("data_url"));
    }

    #[test]
    fn user_image_normalizes_uppercase_data_url_param_only_and_non_webp_riff() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00";
        let jpeg = b"\xFF\xD8\xFF\xE0\x00";
        let short_riff = b"RIFF\x04\x00";
        let wave_riff = b"RIFF\x04\x00\x00\x00WAVE";
        let unknown = b"param-only-bytes";

        let input = pb::InferenceStreamRequest {
            messages: vec![user_parts_message(vec![
                image_part(
                    format!("DATA:IMAGE/PNG;BASE64,{}", STANDARD.encode(png)),
                    None,
                ),
                image_part(
                    format!(
                        "DATA:IMAGE/JPEG;CHARSET=UTF-8;BASE64,{}",
                        STANDARD.encode(jpeg)
                    ),
                    None,
                ),
                image_part(
                    format!("data:charset=utf-8;base64,{}", STANDARD.encode(jpeg)),
                    None,
                ),
                image_part(
                    format!("data:charset=utf-8;base64,{}", STANDARD.encode(unknown)),
                    None,
                ),
                image_part(STANDARD.encode(short_riff), None),
                image_part(STANDARD.encode(wave_riff), Some("")),
            ])],
            ..Default::default()
        };

        let request =
            project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync).unwrap();
        assert_eq!(
            request.history[0].content,
            ProjectedContent::Parts(vec![
                ContentPart::Image {
                    mime_type: "image/png".into(),
                    data: png.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/jpeg".into(),
                    data: jpeg.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/png".into(),
                    data: unknown.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/png".into(),
                    data: short_riff.to_vec(),
                },
                ContentPart::Image {
                    mime_type: "image/png".into(),
                    data: wave_riff.to_vec(),
                },
            ])
        );
    }

    #[test]
    fn rejects_non_base64_and_sensitive_malformed_data_urls_without_leaking() {
        let capture = EventCapture::default();

        for (raw_data, fallback_mime, expected_mime) in [
            ("data:image/png,abcd", None, "image/png"),
            ("data:image/png;charset=utf-8,abcd", None, "image/png"),
            ("data:base64,iVBORw0KGgo=", None, "<invalid>"),
            ("data:SENSITIVE_FRAGMENT,bad", None, "<invalid>"),
            ("data:SENSITIVE_FRAGMENT;base64,bad", None, "<invalid>"),
            (
                "not-valid-base64!!!",
                Some("SENSITIVE_FALLBACK"),
                "<invalid>",
            ),
        ] {
            let input = pb::InferenceStreamRequest {
                messages: vec![user_parts_message(vec![image_part(
                    raw_data,
                    fallback_mime,
                )])],
                ..Default::default()
            };
            let err = tracing::subscriber::with_default(capture.clone(), || {
                project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync)
                    .unwrap_err()
            });
            let Error::Protocol(message) = err else {
                panic!("expected protocol error for {raw_data:?}, got {err:?}");
            };
            assert!(
                message.contains(&format!("mime_type={expected_mime}")),
                "raw={raw_data:?} message={message}"
            );
            assert!(
                !message.contains("SENSITIVE_FRAGMENT") && !message.contains("SENSITIVE_FALLBACK"),
                "error leaked sensitive header: {message}"
            );

            let events = capture.take();
            assert_eq!(events.len(), 1, "raw={raw_data:?}");
            assert_eq!(events[0].level, "WARN");
            assert_eq!(events[0].field("mime_type"), Some(expected_mime));
            assert!(!events[0].contains_text("SENSITIVE_FRAGMENT"));
            assert!(!events[0].contains_text("SENSITIVE_FALLBACK"));
        }
    }

    #[test]
    fn rejects_mixed_alphabet_padding_only_and_non_ascii_whitespace_images() {
        let capture = EventCapture::default();

        for (label, raw_data) in [
            ("mixed_alphabet", "+/AB-_CD"),
            ("padding_only_two", "=="),
            ("padding_only_four", "===="),
            ("leading_nbsp", "\u{00A0}iVBORw0KGgo="),
            ("embedded_nbsp", "iVBO\u{00A0}Rw0KGgo="),
            (
                "data_url_ideographic_space",
                "data:image/png;base64,iVBO\u{3000}Rw0KGgo=",
            ),
        ] {
            let input = pb::InferenceStreamRequest {
                messages: vec![user_parts_message(vec![image_part(
                    raw_data,
                    Some("image/png"),
                )])],
                ..Default::default()
            };
            let err = tracing::subscriber::with_default(capture.clone(), || {
                project_with_run_model(&input, "test-model", None, &[], SubagentMode::Sync)
                    .unwrap_err()
            });
            let Error::Protocol(message) = err else {
                panic!("expected protocol error for {label}, got {err:?}");
            };
            assert!(
                message.contains("invalid RunInference image"),
                "{label}: {message}"
            );
            let events = capture.take();
            assert_eq!(events.len(), 1, "{label}");
            assert_eq!(events[0].level, "WARN", "{label}");
        }
    }
}
