//! Anthropic Messages request body and SSE → `ModelEvent`.

use serde_json::{Value, json};

use super::{
    CallIdPolicy, CoreMessage, ProtocolParser, SawTool, ToolNames, core_message, encode_base64,
    map_text_field, object_mut, parse_object, text_field,
};
use crate::{
    Error, Result,
    model::{
        ContentPart, ModelInvocation, ModelRequest, NativeWebSearch, ProjectedContent,
        ProjectedMessage,
    },
    provider::{FinishReason, ModelEvent},
};

const REPLAY_KIND: &str = "anthropic";
const DEFAULT_MAX_TOKENS: u64 = 65_000;
const MIN_CLAMPED_MAX_TOKENS: u64 = 1_024;
const TOKENS_PER_MESSAGE_OVERHEAD: u64 = 8;
const TOKENS_PER_TOOL_CALL_OVERHEAD: u64 = 6;
const TOKENS_PER_IMAGE: u64 = 1_024;
const TOKENS_PER_PDF_PAGE_BYTES: u64 = 4_096;

/// Anthropic rejects images and documents outside user turns, where `OpenAI`
/// accepts them anywhere. A `bool` here would read as `anthropic_parts(.., true)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attachments {
    Allowed,
    Forbidden,
}

/// The Anthropic turn a block is appended to. Anthropic merges consecutive
/// blocks of the same role, so the role decides whether to append or start a
/// new message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnthropicRole {
    Assistant,
    User,
}

impl AnthropicRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::User => "user",
        }
    }
}

struct UsageState {
    input: Option<u64>,
    output: Option<u64>,
    total: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    cache_write_1h: Option<u64>,
    reasoning: Option<u64>,
}

/// One open content block, with the state its deltas accumulate into.
///
/// Anthropic reports blocks by index and opens them with a type; keeping the
/// type and its buffers in one map means a `thinking` block cannot exist
/// without a place for its text and signature.
enum BlockState {
    Text,
    Thinking {
        text: String,
        signature: String,
    },
    Tool,
    /// A block type this adapter does not model. It is tracked only so its
    /// stop event is accepted instead of being read as a protocol error.
    Other,
}

impl BlockState {
    fn from_type(kind: &str) -> Self {
        match kind {
            "text" => Self::Text,
            "thinking" => Self::Thinking {
                text: String::new(),
                signature: String::new(),
            },
            "tool_use" => Self::Tool,
            _ => Self::Other,
        }
    }
}

pub(super) struct Parser {
    tool_names: ToolNames,
    recorder: Option<crate::calls::CallRecorder>,
    /// Open blocks by index, in Anthropic's own order so stops are emitted in
    /// the order the stream opened them.
    blocks: std::collections::BTreeMap<usize, BlockState>,
    thinking_blocks: Vec<Value>,
    usage: UsageState,
    saw_usage: bool,
    saw_tool: SawTool,
    finish: Option<FinishReason>,
    terminal: bool,
}

impl Parser {
    #[cfg(test)]
    pub(super) fn new(tool_names: ToolNames) -> Self {
        Self::with_recorder(tool_names, None)
    }

    pub(super) fn with_recorder(
        tool_names: ToolNames,
        recorder: Option<crate::calls::CallRecorder>,
    ) -> Self {
        Self {
            tool_names,
            recorder,
            blocks: std::collections::BTreeMap::new(),
            thinking_blocks: Vec::new(),
            usage: empty_usage(),
            saw_usage: false,
            saw_tool: SawTool::Absent,
            finish: None,
            terminal: false,
        }
    }

    fn close_block(&mut self, index: usize, state: BlockState, emit: &mut dyn FnMut(ModelEvent)) {
        match state {
            BlockState::Text => emit(ModelEvent::TextEnd),
            BlockState::Thinking { text, signature } => {
                emit(ModelEvent::ThinkingEnd);
                if !signature.is_empty() {
                    self.thinking_blocks.push(json!({
                        "type": "thinking",
                        "thinking": text,
                        "signature": signature,
                    }));
                    emit(ModelEvent::ThinkingSignature(signature));
                }
            }
            BlockState::Tool => emit(ModelEvent::ToolCallEnd { index }),
            BlockState::Other => {}
        }
    }

    fn close_remaining(&mut self, emit: &mut dyn FnMut(ModelEvent)) {
        let remaining = std::mem::take(&mut self.blocks);
        for (index, state) in remaining {
            self.close_block(index, state, emit);
        }
    }

    fn message_start(&mut self, value: &Value) {
        if let Some(message_usage) = value
            .get("message")
            .and_then(Value::as_object)
            .and_then(|message| message.get("usage"))
        {
            self.saw_usage = true;
            merge_usage(&mut self.usage, &anthropic_usage(message_usage));
        }
    }

    fn content_block_start(
        &mut self,
        value: &Value,
        emit: &mut dyn FnMut(ModelEvent),
    ) -> Result<()> {
        let index = required_index(value)?;
        let block = value.get("content_block").and_then(Value::as_object);
        let kind = required_type(block)?;
        self.blocks.insert(index, BlockState::from_type(kind));
        match kind {
            "text" => emit(ModelEvent::TextStart),
            "thinking" => emit(ModelEvent::ThinkingStart {
                // This adapter always requests `display: "summarized"` (see
                // `build_body`), so a thinking block's text is Anthropic's
                // display summary of its reasoning, never raw chain of thought.
                summarized: true,
            }),
            "redacted_thinking" => {
                let data = map_text_field(block, "data")
                    .ok_or_else(|| Error::Provider("Anthropic event is missing data".into()))?;
                self.thinking_blocks
                    .push(json!({ "type": "redacted_thinking", "data": data }));
                emit(ModelEvent::RedactedThinking(data.to_owned()));
            }
            "tool_use" => {
                let (Some(call_id), Some(name)) =
                    (map_text_field(block, "id"), map_text_field(block, "name"))
                else {
                    return Err(Error::Provider(
                        "Anthropic event is missing id or name".into(),
                    ));
                };
                self.saw_tool = SawTool::Present;
                emit(ModelEvent::ToolCallStart {
                    index,
                    call_id: call_id.to_owned(),
                    name: self.tool_names.restore(name),
                });
            }
            "web_search_tool_result" => {
                if let Some(items) = block
                    .and_then(|block| block.get("content"))
                    .and_then(Value::as_array)
                {
                    for item in items.iter().filter_map(Value::as_object) {
                        let Some(url) = map_text_field(Some(item), "url").filter(|u| !u.is_empty())
                        else {
                            continue;
                        };
                        let title = map_text_field(Some(item), "title").unwrap_or("");
                        let text = map_text_field(Some(item), "cited_text")
                            .or_else(|| map_text_field(Some(item), "text"))
                            .unwrap_or("");
                        emit(ModelEvent::Citation {
                            url: url.to_owned(),
                            title: title.to_owned(),
                            text: text.to_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn content_block_delta(
        &mut self,
        value: &Value,
        emit: &mut dyn FnMut(ModelEvent),
    ) -> Result<()> {
        let index = required_index(value)?;
        let delta = value.get("delta").and_then(Value::as_object);
        let delta_kind = required_type(delta)?;
        match delta_kind {
            "text_delta" => {
                if let Some(delta_text) =
                    map_text_field(delta, "text").filter(|text| !text.is_empty())
                {
                    self.open_implicit_block(delta_kind, index, emit);
                    emit(ModelEvent::TextDelta(delta_text.to_owned()));
                }
            }
            "thinking_delta" => {
                if let Some(delta_text) =
                    map_text_field(delta, "thinking").filter(|text| !text.is_empty())
                {
                    self.open_implicit_block(delta_kind, index, emit);
                    if let Some(BlockState::Thinking { text, .. }) = self.blocks.get_mut(&index) {
                        text.push_str(delta_text);
                    }
                    emit(ModelEvent::ThinkingDelta(delta_text.to_owned()));
                }
            }
            "signature_delta" => {
                self.open_implicit_block(delta_kind, index, emit);
                if let Some(signature) = map_text_field(delta, "signature")
                    && let Some(BlockState::Thinking {
                        signature: slot, ..
                    }) = self.blocks.get_mut(&index)
                {
                    slot.push_str(signature);
                }
            }
            "input_json_delta" => {
                if let Some(partial) = map_text_field(delta, "partial_json") {
                    self.saw_tool = SawTool::Present;
                    emit(ModelEvent::ToolCallArgumentsDelta {
                        index,
                        delta: partial.to_owned(),
                    });
                }
            }
            "citations_delta" => {
                if let Some(citation) = delta
                    .and_then(|delta| delta.get("citation"))
                    .and_then(Value::as_object)
                    && let Some(url) =
                        map_text_field(Some(citation), "url").filter(|u| !u.is_empty())
                {
                    let title = map_text_field(Some(citation), "title").unwrap_or("");
                    let text = map_text_field(Some(citation), "cited_text").unwrap_or("");
                    emit(ModelEvent::Citation {
                        url: url.to_owned(),
                        title: title.to_owned(),
                        text: text.to_owned(),
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Some gateways skip `content_block_start` and open straight into a delta.
    fn open_implicit_block(
        &mut self,
        delta_kind: &str,
        index: usize,
        emit: &mut dyn FnMut(ModelEvent),
    ) {
        let kind = match delta_kind {
            "text_delta" => "text",
            "thinking_delta" | "signature_delta" => "thinking",
            _ => return,
        };
        if let std::collections::btree_map::Entry::Vacant(entry) = self.blocks.entry(index) {
            entry.insert(BlockState::from_type(kind));
            if kind == "text" {
                emit(ModelEvent::TextStart);
            } else {
                emit(ModelEvent::ThinkingStart { summarized: true });
            }
        }
    }

    fn content_block_stop(
        &mut self,
        value: &Value,
        emit: &mut dyn FnMut(ModelEvent),
    ) -> Result<()> {
        let index = required_index(value)?;
        if let Some(state) = self.blocks.remove(&index) {
            self.close_block(index, state, emit);
        }
        Ok(())
    }

    fn message_delta(&mut self, value: &Value) {
        if let Some(usage) = value.get("usage").filter(|usage| !usage.is_null()) {
            self.saw_usage = true;
            let update = anthropic_usage(usage);
            merge_usage(&mut self.usage, &update);
        }
        if let Some(reason) = value
            .get("delta")
            .and_then(Value::as_object)
            .and_then(|delta| map_text_field(Some(delta), "stop_reason"))
        {
            self.finish = Some(map_stop(reason, self.saw_tool));
        }
    }

    fn finish_stream(&mut self, emit: &mut dyn FnMut(ModelEvent)) {
        self.close_remaining(emit);
        if !self.thinking_blocks.is_empty() {
            emit(ModelEvent::ProviderReplayState(
                crate::model::ProviderReplayState {
                    provider_kind: REPLAY_KIND.into(),
                    value: json!({ "blocks": std::mem::take(&mut self.thinking_blocks) }),
                },
            ));
        }
        if self.saw_usage {
            if let (Some(recorder), Some(tokens_1h)) = (&self.recorder, self.usage.cache_write_1h) {
                recorder.set_cache_write_1h(tokens_1h);
            }
            let context_input_tokens = self.usage.input.map(|input| {
                input
                    .saturating_add(self.usage.cache_read.unwrap_or_default())
                    .saturating_add(self.usage.cache_write.unwrap_or_default())
            });
            let total_tokens = self.usage.total.or_else(|| {
                context_input_tokens
                    .zip(self.usage.output)
                    .map(|(input, output)| input.saturating_add(output))
            });
            emit(ModelEvent::Usage(
                crate::model::Usage::new(self.usage.input, self.usage.output, total_tokens)
                    .with_context_input(context_input_tokens)
                    .with_cache_read(self.usage.cache_read)
                    .with_cache_write(self.usage.cache_write)
                    .with_reasoning(self.usage.reasoning),
            ));
        }
        emit(ModelEvent::Done(final_reason(self.finish, self.saw_tool)));
    }
}

impl ProtocolParser for Parser {
    fn push_data(
        &mut self,
        payload: &str,
        event: &str,
        emit: &mut dyn FnMut(ModelEvent),
    ) -> Result<bool> {
        if payload == "[DONE]" {
            return Ok(false);
        }
        let value = parse_object(payload, "Anthropic")?;
        if let Some(error) = event_error(&value) {
            return Err(Error::Provider(format!("Anthropic error: {error}")));
        }
        let kind = match event {
            "" | "message" => text_field(&value, "type").unwrap_or(event),
            kind => kind,
        };
        match kind {
            "message_start" => self.message_start(&value),
            "content_block_start" => self.content_block_start(&value, emit)?,
            "content_block_delta" => self.content_block_delta(&value, emit)?,
            "content_block_stop" => self.content_block_stop(&value, emit)?,
            "message_delta" => self.message_delta(&value),
            "message_stop" => {
                self.terminal = true;
                self.finish_stream(emit);
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }

    fn finish(&mut self, emit: &mut dyn FnMut(ModelEvent)) -> Result<()> {
        if !self.terminal && self.finish.is_some() {
            self.terminal = true;
            self.finish_stream(emit);
        }
        if !self.terminal {
            return Err(Error::Provider(
                "Anthropic stream ended without message_stop".into(),
            ));
        }
        Ok(())
    }
}

pub(super) fn build_body(
    model: &str,
    invocation: &ModelInvocation,
    tool_names: &ToolNames,
    call_id_policy: CallIdPolicy,
) -> Result<Value> {
    let request = &invocation.request;
    let mut messages = anthropic_messages(&request.history, tool_names, call_id_policy)?;
    mark_cache_breakpoint(&mut messages);
    let system = if request.prompt.instructions.is_empty() {
        Value::String(String::new())
    } else {
        json!([{
            "type": "text",
            "text": request.prompt.instructions,
            "cache_control": { "type": "ephemeral" },
        }])
    };
    let max_tokens = resolved_max_tokens(request);
    let mut body = json!({
        "model": model,
        "system": system,
        "messages": messages,
        "max_tokens": max_tokens,
        "stream": true,
    });
    let object = object_mut(&mut body)?;
    let mut tools: Vec<Value> = request
        .prompt
        .tools
        .iter()
        .enumerate()
        .map(|(index, tool)| {
            let mut value = json!({
                "name": tool_names.alias(&tool.name),
                "description": tool.description,
                "input_schema": tool.parameters,
            });
            if index + 1 == request.prompt.tools.len()
                && request.prompt.web_search == NativeWebSearch::Disabled
                && let Some(object) = value.as_object_mut()
            {
                object.insert("cache_control".into(), json!({ "type": "ephemeral" }));
            }
            value
        })
        .collect();
    if request.prompt.web_search == NativeWebSearch::Enabled {
        tools.push(json!({
            "type": "web_search_20250305",
            "name": "web_search",
        }));
    }
    if !tools.is_empty() {
        object.insert("tools".into(), Value::Array(tools));
    }
    if request.model.reasoning.is_enabled() {
        object.insert(
            "thinking".into(),
            json!({ "type": "adaptive", "display": "summarized" }),
        );
    }
    if let Some(effort) = request.model.reasoning.effort() {
        object.insert("output_config".into(), json!({ "effort": effort }));
    }
    super::merge_extra_params(&mut body, &request.model.extra_params)?;
    super::apply_stop_sequences(&mut body, "stop_sequences", &request.model.stop_sequences)?;
    Ok(body)
}

/// Resolves Anthropic `max_tokens`, clamping `max_output_tokens` (or the
/// default `65_000`) to `context_window - estimated_input` (with a floor up to
/// `1_024`) so Anthropic does not reject large prompts with HTTP 400 when
/// `input + max_tokens > context_window`.
fn resolved_max_tokens(request: &ModelRequest) -> u64 {
    let desired = request
        .model
        .max_output_tokens
        .unwrap_or(DEFAULT_MAX_TOKENS);
    let Some(window) = request.model.context_window_tokens else {
        return desired;
    };
    let estimated_input = estimate_input_tokens(request);
    let floor = MIN_CLAMPED_MAX_TOKENS.min(desired).min(window).max(1);
    let remaining = window.saturating_sub(estimated_input);
    remaining.min(desired).max(floor)
}

fn estimate_input_tokens(request: &ModelRequest) -> u64 {
    let instructions = estimate_text_tokens(&request.prompt.instructions);
    let tools = request.prompt.tools.iter().fold(0_u64, |total, tool| {
        total.saturating_add(estimate_json_tokens(tool))
    });
    let history = request.history.iter().fold(0_u64, |total, message| {
        total.saturating_add(estimate_message_tokens(message))
    });
    instructions.saturating_add(tools).saturating_add(history)
}

fn estimate_message_tokens(message: &ProjectedMessage) -> u64 {
    let content = match &message.content {
        ProjectedContent::Parts(parts) => estimate_parts_tokens(parts),
        ProjectedContent::Assistant {
            text,
            thinking,
            replay_state: _,
            calls,
        } => {
            let calls = calls.iter().fold(0_u64, |total, call| {
                total
                    .saturating_add(TOKENS_PER_TOOL_CALL_OVERHEAD)
                    .saturating_add(estimate_text_tokens(&call.call_id))
                    .saturating_add(estimate_text_tokens(&call.name))
                    .saturating_add(estimate_json_tokens(&call.arguments))
            });
            estimate_text_tokens(text)
                .saturating_add(estimate_text_tokens(thinking))
                .saturating_add(calls)
        }
        ProjectedContent::ToolResult(result) => {
            let content = if result.provider_parts.is_empty() {
                estimate_text_tokens(&result.content)
            } else {
                estimate_parts_tokens(&result.provider_parts)
            };
            estimate_text_tokens(&result.call_id)
                .saturating_add(estimate_text_tokens(&result.name))
                .saturating_add(content)
        }
    };
    TOKENS_PER_MESSAGE_OVERHEAD.saturating_add(content)
}

fn estimate_parts_tokens(parts: &[ContentPart]) -> u64 {
    parts.iter().fold(0_u64, |total, part| {
        let tokens = match part {
            ContentPart::Text { text } => estimate_text_tokens(text),
            ContentPart::Image { mime_type, .. } => {
                TOKENS_PER_IMAGE.saturating_add(estimate_text_tokens(mime_type))
            }
            ContentPart::File {
                mime_type, data, ..
            } => {
                if mime_type.starts_with("text/") {
                    estimate_text_tokens(&String::from_utf8_lossy(data))
                } else {
                    let byte_len = u64::try_from(data.len()).unwrap_or(u64::MAX);
                    byte_len
                        .div_ceil(TOKENS_PER_PDF_PAGE_BYTES)
                        .max(1)
                        .saturating_mul(TOKENS_PER_IMAGE)
                }
            }
        };
        total.saturating_add(tokens)
    })
}

fn estimate_json_tokens(value: &impl serde::Serialize) -> u64 {
    serde_json::to_string(value)
        .map(|text| estimate_text_tokens(&text))
        .unwrap_or_default()
}

fn estimate_text_tokens(text: &str) -> u64 {
    let text = text.trim();
    if text.is_empty() {
        return 0;
    }
    let characters = u64::try_from(text.chars().count()).unwrap_or(u64::MAX);
    let newlines =
        u64::try_from(text.bytes().filter(|byte| *byte == b'\n').count()).unwrap_or(u64::MAX);
    characters.div_ceil(4).saturating_add(newlines).max(1)
}

fn anthropic_parts(parts: &[ContentPart], allow_attachments: Attachments) -> Result<Vec<Value>> {
    let mut content = Vec::new();
    for part in parts {
        match part {
            ContentPart::Text { text } => {
                if !text.is_empty() {
                    content.push(json!({ "type": "text", "text": text }));
                }
            }
            ContentPart::Image { .. } | ContentPart::File { .. }
                if allow_attachments == Attachments::Forbidden =>
            {
                return Err(Error::Provider(
                    "Anthropic only accepts attachments in user messages".into(),
                ));
            }
            ContentPart::Image { mime_type, data } => {
                content.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": mime_type,
                        "data": encode_base64(data),
                    },
                }));
            }
            ContentPart::File {
                mime_type,
                filename,
                data,
            } => {
                if mime_type == "application/pdf" {
                    content.push(json!({
                        "type": "document",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": encode_base64(data),
                        },
                    }));
                    continue;
                }
                if !mime_type.starts_with("text/") {
                    return Err(Error::Provider(
                        "Anthropic Messages only supports PDF and plain-text file attachments"
                            .into(),
                    ));
                }
                let mut document = json!({
                    "type": "document",
                    "source": {
                        "type": "plain_text",
                        "media_type": "text/plain",
                        "data": String::from_utf8_lossy(data),
                    },
                });
                if let Some(filename) = filename {
                    object_mut(&mut document)?.insert("title".into(), filename.clone().into());
                }
                content.push(document);
            }
        }
    }
    Ok(content)
}

fn is_thinking_block(block: &Value) -> bool {
    matches!(
        block
            .as_object()
            .and_then(|map| map_text_field(Some(map), "type")),
        Some("thinking" | "redacted_thinking")
    )
}

fn valid_replay_block(block: &Value) -> Option<Value> {
    let map = block.as_object()?;
    match map_text_field(Some(map), "type")? {
        "thinking" => {
            let signature =
                map_text_field(Some(map), "signature").filter(|sig| !sig.trim().is_empty())?;
            let thinking = map_text_field(Some(map), "thinking").unwrap_or("");
            Some(json!({
                "type": "thinking",
                "thinking": thinking,
                "signature": signature,
            }))
        }
        "redacted_thinking" => {
            let data = map_text_field(Some(map), "data").filter(|data| !data.trim().is_empty())?;
            Some(json!({
                "type": "redacted_thinking",
                "data": data,
            }))
        }
        _ => None,
    }
}

fn replay_blocks(value: &Value) -> Vec<Value> {
    value
        .as_object()
        .and_then(|value| value.get("blocks"))
        .and_then(Value::as_array)
        .map(|blocks| blocks.iter().filter_map(valid_replay_block).collect())
        .unwrap_or_default()
}

fn push_anthropic(output: &mut Vec<Value>, role: AnthropicRole, content: Vec<Value>) {
    let name = role.as_str();
    if let Some(last) = output.last_mut()
        && last
            .as_object()
            .is_some_and(|last| map_text_field(Some(last), "role") == Some(name))
        && let Some(existing) = last
            .as_object_mut()
            .and_then(|last| last.get_mut("content"))
            .and_then(Value::as_array_mut)
    {
        if role == AnthropicRole::Assistant && content.iter().any(is_thinking_block) {
            let (mut thinking, other): (Vec<Value>, Vec<Value>) = existing
                .drain(..)
                .chain(content)
                .partition(is_thinking_block);
            thinking.extend(other);
            *existing = thinking;
        } else {
            existing.extend(content);
        }
        return;
    }
    output.push(json!({ "role": name, "content": content }));
}

fn anthropic_messages(
    messages: &[crate::model::ProjectedMessage],
    tool_names: &ToolNames,
    call_id_policy: CallIdPolicy,
) -> Result<Vec<Value>> {
    let mut output = Vec::new();
    for message in messages {
        match core_message(message)? {
            CoreMessage::Assistant {
                text,
                replay_state,
                tool_calls,
            } => {
                let mut content = Vec::new();
                if let Some(state) = replay_state
                    && state.provider_kind == REPLAY_KIND
                {
                    content.extend(replay_blocks(&state.value));
                }
                if !text.is_empty() {
                    content.push(json!({ "type": "text", "text": text.as_ref() }));
                }
                for tool_call in tool_calls {
                    content.push(json!({
                        "type": "tool_use",
                        "id": call_id_policy.apply(&tool_call.call_id),
                        "name": tool_names.alias(&tool_call.name),
                        "input": tool_call.arguments,
                    }));
                }
                if !content.is_empty() {
                    push_anthropic(&mut output, AnthropicRole::Assistant, content);
                }
            }
            CoreMessage::Tool(result) => {
                push_anthropic(
                    &mut output,
                    AnthropicRole::User,
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": call_id_policy.apply(&result.call_id),
                        "content": if result.provider_parts.is_empty() {
                            Value::String(result.content.clone())
                        } else {
                            anthropic_parts(&result.provider_parts, Attachments::Allowed)?.into()
                        },
                    })],
                );
            }
            CoreMessage::System(content) => {
                let parts = anthropic_parts(content, Attachments::Forbidden)?;
                if !parts.is_empty() {
                    push_anthropic(&mut output, AnthropicRole::User, parts);
                }
            }
            CoreMessage::User(content) => {
                let parts = anthropic_parts(content, Attachments::Allowed)?;
                if !parts.is_empty() {
                    push_anthropic(&mut output, AnthropicRole::User, parts);
                }
            }
        }
    }
    Ok(output)
}

fn mark_cache_breakpoint(messages: &mut [Value]) {
    for message in messages.iter_mut().rev() {
        let Some(object) = message.as_object_mut() else {
            continue;
        };
        if map_text_field(Some(object), "role") != Some("user") {
            continue;
        }
        let Some(content) = object.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for block in content.iter_mut().rev() {
            let Some(block) = block.as_object_mut() else {
                continue;
            };
            if let Some("text" | "image" | "document" | "tool_result") =
                map_text_field(Some(block), "type")
            {
                block.insert("cache_control".into(), json!({ "type": "ephemeral" }));
                return;
            }
        }
    }
}

/// Anthropic names the error class, so keep it in front of the message.
fn event_error(value: &Value) -> Option<String> {
    super::event_error_detail(value).map(|(kind, message)| match kind {
        Some(kind) => format!("{kind}: {message}"),
        None => message,
    })
}

fn empty_usage() -> UsageState {
    UsageState {
        input: None,
        output: None,
        total: None,
        cache_read: None,
        cache_write: None,
        cache_write_1h: None,
        reasoning: None,
    }
}

fn anthropic_usage(value: &Value) -> UsageState {
    let usage = value.as_object();
    let cache_creation = usage
        .and_then(|map| map.get("cache_creation"))
        .and_then(Value::as_object);
    let ephemeral_five_min = super::map_count(cache_creation, "ephemeral_5m_input_tokens");
    let ephemeral_one_hour = super::map_count(cache_creation, "ephemeral_1h_input_tokens");
    let cache_write = super::map_count(usage, "cache_creation_input_tokens").or_else(|| {
        (ephemeral_five_min.is_some() || ephemeral_one_hour.is_some()).then(|| {
            ephemeral_five_min
                .unwrap_or(0)
                .saturating_add(ephemeral_one_hour.unwrap_or(0))
        })
    });
    UsageState {
        input: super::map_count(usage, "input_tokens"),
        output: super::map_count(usage, "output_tokens"),
        total: super::map_count(usage, "total_tokens"),
        cache_read: super::map_count(usage, "cache_read_input_tokens"),
        cache_write,
        cache_write_1h: ephemeral_one_hour,
        reasoning: None,
    }
}

fn merge_usage_field(total: Option<u64>, update: Option<u64>) -> Option<u64> {
    match update {
        None => total,
        Some(update) => Some(total.map_or(update, |total| total.max(update))),
    }
}

fn merge_usage(total: &mut UsageState, update: &UsageState) {
    total.input = merge_usage_field(total.input, update.input);
    total.output = merge_usage_field(total.output, update.output);
    total.total = merge_usage_field(total.total, update.total);
    total.cache_read = merge_usage_field(total.cache_read, update.cache_read);
    total.cache_write = merge_usage_field(total.cache_write, update.cache_write);
    total.cache_write_1h = merge_usage_field(total.cache_write_1h, update.cache_write_1h);
    let context = total.input.map(|input| {
        input
            .saturating_add(total.cache_read.unwrap_or(0))
            .saturating_add(total.cache_write.unwrap_or(0))
    });
    if let (Some(context), Some(output)) = (context, total.output) {
        total.total = Some(context.saturating_add(output));
    }
}

fn map_stop(reason: &str, saw_tool: SawTool) -> FinishReason {
    match reason {
        "tool_use" => FinishReason::ToolUse,
        "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
        "end_turn" | "stop_sequence" | "pause_turn" | "refusal" => FinishReason::Stop,
        _ if saw_tool == SawTool::Present => FinishReason::ToolUse,
        _ => FinishReason::Stop,
    }
}

fn final_reason(finish: Option<FinishReason>, saw_tool: SawTool) -> FinishReason {
    if finish == Some(FinishReason::Length) {
        return FinishReason::Length;
    }
    if saw_tool == SawTool::Present {
        FinishReason::ToolUse
    } else {
        finish.unwrap_or(FinishReason::Stop)
    }
}

fn required_index(value: &Value) -> Result<usize> {
    super::count_field(value, "index")
        .ok_or_else(|| Error::Provider("Anthropic event is missing index".into()))
}

fn required_type(value: Option<&serde_json::Map<String, Value>>) -> Result<&str> {
    map_text_field(value, "type")
        .ok_or_else(|| Error::Provider("Anthropic event is missing type".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{
            ContentPart, ProjectedContent, ProjectedMessage, ProviderReplayState, Reasoning, Role,
            ToolCallContent, ToolDefinition, ToolResultContent, Usage,
        },
        providers::adapters::{ToolNames, collect_events, tests::invocation},
    };

    fn names(invocation: &crate::model::ModelInvocation) -> ToolNames {
        ToolNames::new(invocation)
    }

    #[test]
    fn marks_cache_breakpoints_and_defaults_max_tokens() {
        let mut invocation = invocation();
        invocation.request.prompt.tools = vec![ToolDefinition {
            name: "lookup".into(),
            description: "Look up".into(),
            parameters: json!({ "type": "object" }),
        }];
        invocation.request.model.reasoning = Reasoning::Effort("high".into());
        let body = build_body(
            "claude-sonnet-4-5",
            &invocation,
            &names(&invocation),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert_eq!(body["max_tokens"], 65_000);
        assert_eq!(
            body["system"],
            json!([{
                "type": "text",
                "text": "You are concise.",
                "cache_control": { "type": "ephemeral" },
            }])
        );
        assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["output_config"]["effort"], "high");
        assert!(body.get("prompt_cache_key").is_none());
    }

    #[test]
    fn clamps_default_max_tokens_to_remaining_context_window() {
        // Explicit max_output_tokens is preserved when it fits within the context window.
        let mut explicit = invocation();
        explicit.request.model.max_output_tokens = Some(12_345);
        explicit.request.model.context_window_tokens = Some(20_000);
        let body = build_body(
            "claude-sonnet-4-5",
            &explicit,
            &names(&explicit),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert_eq!(body["max_tokens"], 12_345);

        // Large prompt in a 200k window clamps below the 65k default.
        let mut large = invocation();
        large.request.model.context_window_tokens = Some(200_000);
        large.request.history = vec![ProjectedMessage {
            message_id: "m-large".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text {
                // ~180_000 estimated input tokens (4 chars per token).
                text: "a".repeat(720_000),
            }]),
        }];
        let body = build_body(
            "claude-sonnet-4-5",
            &large,
            &names(&large),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        let clamped = body["max_tokens"].as_u64().unwrap();
        assert!(
            clamped < DEFAULT_MAX_TOKENS && clamped > MIN_CLAMPED_MAX_TOKENS,
            "expected max_tokens between floor and default, got {clamped}"
        );
        assert!(
            clamped <= 20_000,
            "expected max_tokens <= ~20_000, got {clamped}"
        );

        // Prompt exceeding window clamps cleanly to the 1024 minimum floor.
        let mut huge = invocation();
        huge.request.model.context_window_tokens = Some(200_000);
        huge.request.history = vec![ProjectedMessage {
            message_id: "m-huge".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text {
                text: "b".repeat(1_000_000),
            }]),
        }];
        let body = build_body(
            "claude-sonnet-4-5",
            &huge,
            &names(&huge),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert_eq!(body["max_tokens"], MIN_CLAMPED_MAX_TOKENS);
    }

    #[test]
    fn clamps_explicit_max_output_tokens_to_remaining_context_window() {
        // Explicit 64_000 on a 200_000 window with a ~180_000-token prompt must clamp down safely.
        let mut large = invocation();
        large.request.model.max_output_tokens = Some(64_000);
        large.request.model.context_window_tokens = Some(200_000);
        large.request.history = vec![ProjectedMessage {
            message_id: "m-large-explicit".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text {
                text: "a".repeat(720_000),
            }]),
        }];
        let body = build_body(
            "claude-sonnet-4-5",
            &large,
            &names(&large),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        let clamped = body["max_tokens"].as_u64().unwrap();
        assert!(
            (MIN_CLAMPED_MAX_TOKENS..=20_000).contains(&clamped),
            "expected explicit max_output_tokens=64_000 to clamp to remaining window (~20k), got {clamped}"
        );

        // Explicit max_output_tokens smaller than MIN_CLAMPED_MAX_TOKENS must never be inflated.
        let mut small_cap = invocation();
        small_cap.request.model.max_output_tokens = Some(512);
        small_cap.request.model.context_window_tokens = Some(200_000);
        small_cap.request.history = vec![ProjectedMessage {
            message_id: "m-huge-small-cap".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text {
                text: "b".repeat(1_000_000),
            }]),
        }];
        let body = build_body(
            "claude-sonnet-4-5",
            &small_cap,
            &names(&small_cap),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert_eq!(body["max_tokens"], 512);
    }

    #[test]
    fn replays_thinking_and_merges_roles() {
        let mut invocation = invocation();
        invocation.request.prompt.instructions.clear();
        invocation.request.history = vec![
            ProjectedMessage {
                message_id: "m1".into(),
                role: Role::System,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text: "sys".into() }]),
            },
            ProjectedMessage {
                message_id: "m2".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text: "ask".into() }]),
            },
            ProjectedMessage {
                message_id: "m3".into(),
                role: Role::Assistant,
                content: ProjectedContent::Assistant {
                    text: "ok".into(),
                    thinking: String::new(),
                    replay_state: Some(ProviderReplayState {
                        provider_kind: REPLAY_KIND.into(),
                        value: json!({
                            "blocks": [
                                { "type": "thinking", "thinking": "", "signature": "sig" },
                                { "type": "redacted_thinking", "data": "opaque" },
                            ]
                        }),
                    }),
                    calls: vec![ToolCallContent {
                        index: 0,
                        call_id: "call-1".into(),
                        name: "lookup".into(),
                        arguments: json!({ "q": "weather" }),
                        raw_arguments: None,
                    }],
                },
            },
            ProjectedMessage {
                message_id: "m4".into(),
                role: Role::Tool,
                content: ProjectedContent::ToolResult(ToolResultContent {
                    call_id: "call-1".into(),
                    name: "lookup".into(),
                    content: "sunny".into(),
                    is_error: false,
                    provider_parts: Vec::new(),
                }),
            },
            ProjectedMessage {
                message_id: "m5".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text {
                    text: "thanks".into(),
                }]),
            },
        ];
        let body = build_body(
            "claude-sonnet-4-5",
            &invocation,
            &names(&invocation),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert_eq!(body["system"], "");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"].as_array().unwrap().len(), 2);
        assert_eq!(body["messages"][1]["content"][0]["type"], "thinking");
        assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(
            body["messages"][2]["content"][1]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn accepts_user_images_and_rejects_system_images() {
        let mut invocation = invocation();
        invocation.request.history = vec![ProjectedMessage {
            message_id: "m1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![
                ContentPart::Text { text: "see".into() },
                ContentPart::Image {
                    mime_type: "image/png".into(),
                    data: vec![0, 1, 2, 3],
                },
            ]),
        }];
        let body = build_body(
            "claude-sonnet-4-5",
            &invocation,
            &names(&invocation),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert_eq!(body["messages"][0]["content"][1]["type"], "image");

        invocation.request.history = vec![ProjectedMessage {
            message_id: "m1".into(),
            role: Role::System,
            content: ProjectedContent::Parts(vec![ContentPart::Image {
                mime_type: "image/png".into(),
                data: vec![0, 1, 2, 3],
            }]),
        }];
        let error = build_body(
            "claude-sonnet-4-5",
            &invocation,
            &names(&invocation),
            CallIdPolicy::Preserve,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Anthropic only accepts attachments in user messages"
        );
    }

    #[test]
    fn parses_text_thinking_usage_and_stop() {
        let events = collect_events(
            &mut Parser::new(names(&invocation())),
            &[
                r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":20,"cache_creation_input_tokens":30}}}"#,
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"why"}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hi"}}"#,
                r#"{"type":"content_block_stop","index":1}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        )
        .unwrap();
        assert_eq!(
            events,
            vec![
                ModelEvent::ThinkingStart { summarized: true },
                ModelEvent::ThinkingDelta("why".into()),
                ModelEvent::ThinkingEnd,
                ModelEvent::ThinkingSignature("sig".into()),
                ModelEvent::TextStart,
                ModelEvent::TextDelta("Hi".into()),
                ModelEvent::TextEnd,
                ModelEvent::ProviderReplayState(crate::model::ProviderReplayState {
                    provider_kind: REPLAY_KIND.into(),
                    value: json!({ "blocks": [{ "type": "thinking", "thinking": "why", "signature": "sig" }] }),
                }),
                ModelEvent::Usage(crate::model::Usage {
                    input_tokens: Some(10),
                    context_input_tokens: Some(60),
                    output_tokens: Some(2),
                    total_tokens: Some(62),
                    cache_read_tokens: Some(20),
                    cache_write_tokens: Some(30),
                    reasoning_tokens: None,
                }),
                ModelEvent::Done(FinishReason::Stop),
            ]
        );
    }

    #[test]
    fn replays_empty_thinking_with_signature_and_redacted() {
        let events = collect_events(
            &mut Parser::new(names(&invocation())),
            &[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-only"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"opaque"}}"#,
                r#"{"type":"content_block_stop","index":1}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        )
        .unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            ModelEvent::ProviderReplayState(state)
                if state.value["blocks"].as_array().unwrap().len() == 2
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ModelEvent::ThinkingSignature(signature) if signature == "sig-only"
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ModelEvent::RedactedThinking(data) if data == "opaque"
        )));
    }

    #[test]
    fn maps_tool_use_and_length() {
        let events = collect_events(
            &mut Parser::new(names(&invocation())),
            &[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call-1","name":"lookup"}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"q\":"}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"a\"}"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        )
        .unwrap();
        assert_eq!(events.last(), Some(&ModelEvent::Done(FinishReason::Length)));
    }

    #[test]
    fn finishes_after_message_delta_without_stop() {
        let events = collect_events(
            &mut Parser::new(names(&invocation())),
            &[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
            ],
        )
        .unwrap();
        assert_eq!(
            events.last(),
            Some(&ModelEvent::Done(FinishReason::ToolUse))
        );
    }

    #[test]
    fn missing_message_stop_fails() {
        let error = collect_events(
            &mut Parser::new(names(&invocation())),
            &[r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#],
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Anthropic stream ended without message_stop"
        );
    }

    #[test]
    fn a_thinking_block_keeps_its_text_and_signature_together() {
        let events = collect_events(
            &mut Parser::new(names(&invocation())),
            &[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"a"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"thinking","thinking":""}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"b"}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"signature_delta","signature":"sig-b"}}"#,
                r#"{"type":"content_block_stop","index":1}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        )
        .unwrap();
        // Each block's signature belongs to that block's own text, never a
        // sibling's: only index 1 signs, and it signs "b".
        let replay = events
            .iter()
            .find_map(|event| match event {
                ModelEvent::ProviderReplayState(state) => Some(&state.value),
                _ => None,
            })
            .expect("a signed block produces replay state");
        assert_eq!(
            replay["blocks"],
            json!([{ "type": "thinking", "thinking": "b", "signature": "sig-b" }])
        );
    }

    #[test]
    fn an_unknown_block_type_is_tolerated_and_never_closed() {
        let events = collect_events(
            &mut Parser::new(names(&invocation())),
            &[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"future_block"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        )
        .unwrap();
        assert_eq!(events, vec![ModelEvent::Done(FinishReason::Stop)]);
    }

    #[test]
    fn a_delta_before_its_start_opens_the_block_implicitly() {
        let events = collect_events(
            &mut Parser::new(names(&invocation())),
            &[
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"implicit"}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        )
        .unwrap();
        assert_eq!(
            events,
            vec![
                ModelEvent::ThinkingStart { summarized: true },
                ModelEvent::ThinkingDelta("implicit".into()),
                ModelEvent::ThinkingEnd,
                ModelEvent::ThinkingSignature("sig".into()),
                ModelEvent::ProviderReplayState(crate::model::ProviderReplayState {
                    provider_kind: REPLAY_KIND.into(),
                    value: json!({ "blocks": [
                        { "type": "thinking", "thinking": "implicit", "signature": "sig" }
                    ] }),
                }),
                ModelEvent::Done(FinishReason::Stop),
            ]
        );
    }

    #[test]
    fn ignores_empty_text_and_thinking_deltas() {
        let events = collect_events(
            &mut Parser::new(names(&invocation())),
            &[
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"why"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":""}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hi"}}"#,
                r#"{"type":"content_block_stop","index":1}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        )
        .unwrap();
        assert_eq!(
            events,
            vec![
                ModelEvent::ThinkingStart { summarized: true },
                ModelEvent::ThinkingDelta("why".into()),
                ModelEvent::ThinkingEnd,
                ModelEvent::TextStart,
                ModelEvent::TextDelta("Hi".into()),
                ModelEvent::TextEnd,
                ModelEvent::Done(FinishReason::Stop),
            ]
        );
    }

    #[test]
    fn includes_native_web_search_tool_and_extracts_citations() {
        let mut req = invocation();
        req.request.prompt.web_search = NativeWebSearch::Enabled;
        let body = build_body(
            "claude-sonnet-4-6",
            &req,
            &names(&req),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert_eq!(
            body["tools"],
            json!([{ "type": "web_search_20250305", "name": "web_search" }])
        );

        let events = collect_events(
            &mut Parser::new(names(&req)),
            &[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"web_search_tool_result","tool_use_id":"srv_1","content":[{"type":"web_search_result","url":"https://docs.rs","title":"Docs.rs"}]}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"citations_delta","citation":{"type":"web_search_result_location","url":"https://rust-lang.org","title":"Rust","cited_text":"Rust is fast."}}}"#,
                r#"{"type":"content_block_stop","index":1}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        )
        .unwrap();
        assert!(events.contains(&ModelEvent::Citation {
            url: "https://docs.rs".into(),
            title: "Docs.rs".into(),
            text: String::new(),
        }));
        assert!(events.contains(&ModelEvent::Citation {
            url: "https://rust-lang.org".into(),
            title: "Rust".into(),
            text: "Rust is fast.".into(),
        }));
    }

    #[test]
    fn merged_assistant_turns_keep_valid_thinking_blocks_first_and_drop_malformed_replay_blocks() {
        let mut req = invocation();
        req.request.history = vec![
            ProjectedMessage {
                message_id: "u1".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text: "go".into() }]),
            },
            ProjectedMessage {
                message_id: "a1".into(),
                role: Role::Assistant,
                content: ProjectedContent::Assistant {
                    text: "first".into(),
                    thinking: String::new(),
                    replay_state: Some(ProviderReplayState {
                        provider_kind: REPLAY_KIND.into(),
                        value: json!({
                            "blocks": [
                                { "type": "thinking", "thinking": "t1", "signature": "sig-1" },
                                { "type": "thinking", "thinking": "bad", "signature": "   " },
                                { "type": "redacted_thinking", "data": "\t" },
                            ]
                        }),
                    }),
                    calls: Vec::new(),
                },
            },
            ProjectedMessage {
                message_id: "a2".into(),
                role: Role::Assistant,
                content: ProjectedContent::Assistant {
                    text: "second".into(),
                    thinking: String::new(),
                    replay_state: Some(ProviderReplayState {
                        provider_kind: REPLAY_KIND.into(),
                        value: json!({
                            "blocks": [
                                { "type": "thinking", "thinking": "t2", "signature": "sig-2" },
                                { "type": "redacted_thinking", "data": "opaque-2" },
                            ]
                        }),
                    }),
                    calls: Vec::new(),
                },
            },
        ];
        let body = build_body(
            "claude-sonnet-4-6",
            &req,
            &names(&req),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        let content = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(
            content,
            &vec![
                json!({ "type": "thinking", "thinking": "t1", "signature": "sig-1" }),
                json!({ "type": "thinking", "thinking": "t2", "signature": "sig-2" }),
                json!({ "type": "redacted_thinking", "data": "opaque-2" }),
                json!({ "type": "text", "text": "first" }),
                json!({ "type": "text", "text": "second" }),
            ]
        );
    }

    fn assert_single_usage(payloads: &[&str], expected: Usage, cache_write_1h: Option<u64>) {
        let mut parser = Parser::new(names(&invocation()));
        let events = collect_events(&mut parser, payloads).expect("valid Anthropic SSE stream");
        assert_eq!(
            events,
            vec![
                ModelEvent::Usage(expected),
                ModelEvent::Done(FinishReason::Stop),
            ],
            "stream must emit exactly one Usage before Done"
        );
        assert_eq!(
            parser.usage.cache_write_1h, cache_write_1h,
            "1h cache-write tokens must match expected value"
        );
    }

    #[test]
    fn merges_cache_creation_tiers_once_across_repeated_and_decreasing_deltas() {
        assert_single_usage(
            &[
                r#"{"type":"message_start","message":{"usage":{"input_tokens":100,"cache_read_input_tokens":200,"cache_creation":{"ephemeral_5m_input_tokens":30,"ephemeral_1h_input_tokens":70},"output_tokens":4}}}"#,
                r#"{"type":"message_delta","usage":{"input_tokens":100,"cache_read_input_tokens":200,"cache_creation":{"ephemeral_5m_input_tokens":30,"ephemeral_1h_input_tokens":70},"output_tokens":25}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":40,"cache_read_input_tokens":50,"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":20},"output_tokens":12}}"#,
                r#"{"type":"message_stop"}"#,
            ],
            Usage::new(Some(100), Some(25), Some(425))
                .with_context_input(Some(400))
                .with_cache_read(Some(200))
                .with_cache_write(Some(100)),
            Some(70),
        );
    }

    #[test]
    fn prefers_explicit_cache_creation_tokens_and_saturates_usage_sums() {
        assert_single_usage(
            &[
                r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":20,"cache_creation_input_tokens":25,"cache_creation":{"ephemeral_5m_input_tokens":40,"ephemeral_1h_input_tokens":60}}}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}"#,
                r#"{"type":"message_stop"}"#,
            ],
            Usage::new(Some(10), Some(5), Some(60))
                .with_context_input(Some(55))
                .with_cache_read(Some(20))
                .with_cache_write(Some(25)),
            Some(60),
        );
        assert_eq!(
            anthropic_usage(&json!({
                "cache_creation_input_tokens": 0,
                "cache_creation": { "ephemeral_5m_input_tokens": 4, "ephemeral_1h_input_tokens": 6 },
            }))
            .cache_write,
            Some(0)
        );

        let near_max = u64::MAX - 5;
        let start = format!(
            r#"{{"type":"message_start","message":{{"usage":{{"input_tokens":{near_max},"cache_read_input_tokens":10,"cache_creation":{{"ephemeral_5m_input_tokens":{near_max},"ephemeral_1h_input_tokens":10}}}}}}}}"#
        );
        assert_single_usage(
            &[
                &start,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":20}}"#,
                r#"{"type":"message_stop"}"#,
            ],
            Usage::new(Some(near_max), Some(20), Some(u64::MAX))
                .with_context_input(Some(u64::MAX))
                .with_cache_read(Some(10))
                .with_cache_write(Some(u64::MAX)),
            Some(10),
        );
    }
}
