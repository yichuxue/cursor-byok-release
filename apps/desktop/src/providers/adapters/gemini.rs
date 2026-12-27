//! Gemini `GenerateContent` request body and SSE → `ModelEvent`.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::tools::{ToolCalls, ToolState};
use super::{
    CallIdPolicy, CoreMessage, ProtocolParser, SawTool, ToolNames, core_message, encode_base64,
    map_text_field, object_mut, parse_object,
};
use crate::{
    Error, Result,
    model::{ContentPart, ModelInvocation, NativeWebSearch, Usage},
    provider::{FinishReason, ModelEvent},
};

const REPLAY_KIND: &str = "gemini";

pub(super) struct Parser {
    text_open: bool,
    thinking_open: bool,
    tools: ToolCalls,
    open_tool: Option<usize>,
    tool_names: ToolNames,
    replay_parts: Vec<Value>,
    usage: Option<Usage>,
    finish: Option<FinishReason>,
    terminal: bool,
    cited_urls: HashSet<String>,
}

impl Parser {
    pub(super) fn new(tool_names: ToolNames) -> Self {
        Self {
            text_open: false,
            thinking_open: false,
            tools: ToolCalls::new(),
            open_tool: None,
            tool_names,
            replay_parts: Vec::new(),
            usage: None,
            finish: None,
            terminal: false,
            cited_urls: HashSet::new(),
        }
    }

    fn close_thinking(&mut self, emit: &mut dyn FnMut(ModelEvent)) {
        if self.thinking_open {
            self.thinking_open = false;
            emit(ModelEvent::ThinkingEnd);
        }
    }

    fn close_text(&mut self, emit: &mut dyn FnMut(ModelEvent)) {
        if self.text_open {
            self.text_open = false;
            emit(ModelEvent::TextEnd);
        }
    }

    fn thought(&mut self, text: &str, signature: Option<&str>, emit: &mut dyn FnMut(ModelEvent)) {
        self.close_text(emit);
        if !text.is_empty() || signature.is_some() {
            if !self.thinking_open {
                self.thinking_open = true;
                // `includeThoughts` returns Gemini's thought summaries.
                emit(ModelEvent::ThinkingStart { summarized: true });
            }
            if !text.is_empty() {
                emit(ModelEvent::ThinkingDelta(text.to_owned()));
            }
        }
        if let Some(signature) = signature {
            self.close_thinking(emit);
            emit(ModelEvent::ThinkingSignature(signature.to_owned()));
        }
    }

    fn text(&mut self, text: &str, emit: &mut dyn FnMut(ModelEvent)) {
        if text.is_empty() {
            return;
        }
        self.close_thinking(emit);
        if !self.text_open {
            self.text_open = true;
            emit(ModelEvent::TextStart);
        }
        emit(ModelEvent::TextDelta(text.to_owned()));
    }

    fn function_call(
        &mut self,
        call: &Map<String, Value>,
        emit: &mut dyn FnMut(ModelEvent),
    ) -> Result<()> {
        let name = map_text_field(Some(call), "name")
            .filter(|name| !name.is_empty())
            .ok_or_else(|| Error::Provider("Gemini functionCall is missing name".into()))?;
        if let Some(open) = self.open_tool
            && self
                .tools
                .get(&open)
                .and_then(ToolState::name_text)
                .is_some_and(|existing| existing != name)
        {
            return Err(Error::Provider(
                "Gemini functionCall continuation name does not match open tool".into(),
            ));
        }
        self.close_thinking(emit);
        self.close_text(emit);
        let supplied_id = map_text_field(Some(call), "id").filter(|id| !id.is_empty());
        let continuing = call.get("willContinue").and_then(Value::as_bool) == Some(true);
        let index = self.open_tool.take().unwrap_or(self.tools.len());
        let tool = self.tools.entry(index).or_default();
        tool.fill_identity(supplied_id, Some(name));
        tool.default_call_id(index);
        if let Some(arguments) = call.get("args") {
            let encoded = match arguments {
                Value::String(raw) => raw.clone(),
                other => serde_json::to_string(other)?,
            };
            tool.push_arguments(&encoded);
        }
        for event in [
            tool.take_start(index, &self.tool_names),
            tool.take_arguments_delta(index),
        ]
        .into_iter()
        .flatten()
        {
            emit(event);
        }
        if continuing {
            self.open_tool = Some(index);
        } else {
            self.open_tool = None;
            if let Some(event) = self
                .tools
                .get_mut(&index)
                .and_then(|tool| tool.take_end(index))
            {
                emit(event);
            }
        }
        Ok(())
    }

    fn emit_grounding(&mut self, candidate: &Map<String, Value>, emit: &mut dyn FnMut(ModelEvent)) {
        let chunks = candidate
            .get("groundingMetadata")
            .and_then(|metadata| metadata.get("groundingChunks"))
            .and_then(Value::as_array);
        for chunk in chunks.into_iter().flatten().filter_map(Value::as_object) {
            let web = chunk.get("web").and_then(Value::as_object).unwrap_or(chunk);
            let Some(url) = map_text_field(Some(web), "uri")
                .filter(|url| !url.is_empty())
                .filter(|url| self.cited_urls.insert((*url).to_owned()))
            else {
                continue;
            };
            emit(ModelEvent::Citation {
                url: url.to_owned(),
                title: map_text_field(Some(web), "title").unwrap_or("").to_owned(),
                text: String::new(),
            });
        }
    }

    fn candidate(
        &mut self,
        candidate: &Map<String, Value>,
        emit: &mut dyn FnMut(ModelEvent),
    ) -> Result<()> {
        let parts = candidate
            .get("content")
            .and_then(|content| content.get("parts"))
            .and_then(Value::as_array);
        for part in parts.into_iter().flatten().filter_map(Value::as_object) {
            self.replay_parts.push(Value::Object(part.clone()));
            let signature = map_text_field(Some(part), "thoughtSignature")
                .filter(|signature| !signature.is_empty());
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                self.thought(
                    map_text_field(Some(part), "text").unwrap_or(""),
                    signature,
                    emit,
                );
            } else if let Some(text) = map_text_field(Some(part), "text") {
                self.text(text, emit);
            }
            if let Some(call) = part.get("functionCall").and_then(Value::as_object) {
                self.function_call(call, emit)?;
            }
        }
        self.emit_grounding(candidate, emit);
        if let Some(reason) = map_text_field(Some(candidate), "finishReason") {
            self.finish = Some(map_finish(reason, SawTool::from_count(self.tools.len())));
        }
        Ok(())
    }

    fn complete(&mut self, emit: &mut dyn FnMut(ModelEvent)) {
        self.close_thinking(emit);
        self.close_text(emit);
        for (index, tool) in &mut self.tools {
            if let Some(event) = tool.take_end(*index) {
                emit(event);
            }
        }
        if let Some(usage) = self.usage.take() {
            emit(ModelEvent::Usage(usage));
        }
        if !self.replay_parts.is_empty() {
            emit(ModelEvent::ProviderReplayState(
                crate::model::ProviderReplayState {
                    provider_kind: REPLAY_KIND.into(),
                    value: json!({ "parts": std::mem::take(&mut self.replay_parts) }),
                },
            ));
        }
        emit(ModelEvent::Done(self.finish.unwrap_or(FinishReason::Stop)));
        self.terminal = true;
    }
}

impl ProtocolParser for Parser {
    fn push_data(
        &mut self,
        payload: &str,
        _event: &str,
        emit: &mut dyn FnMut(ModelEvent),
    ) -> Result<bool> {
        if payload == "[DONE]" {
            return Ok(false);
        }
        let value = parse_object(payload, "Gemini")?;
        if let Some((kind, message)) = super::event_error_detail(&value) {
            return Err(Error::Provider(match kind {
                Some(kind) => format!("Gemini {kind}: {message}"),
                None => format!("Gemini error: {message}"),
            }));
        }
        if let Some(reason) = value
            .get("promptFeedback")
            .and_then(|feedback| feedback.get("blockReason"))
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
        {
            return Err(Error::Provider(format!(
                "Gemini blocked the prompt: {reason}"
            )));
        }
        if let Some(usage) = value.get("usageMetadata").and_then(gemini_usage) {
            self.usage = Some(usage);
        }
        if let Some(candidate) = value
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| candidates.first())
            .and_then(Value::as_object)
        {
            self.candidate(candidate, emit)?;
        }
        if self.finish.is_some() {
            self.complete(emit);
            return Ok(true);
        }
        Ok(false)
    }

    fn finish(&mut self, emit: &mut dyn FnMut(ModelEvent)) -> Result<()> {
        if !self.terminal && self.finish.is_some() {
            self.complete(emit);
        }
        if !self.terminal {
            return Err(Error::Provider(
                "Gemini stream ended without finishReason".into(),
            ));
        }
        Ok(())
    }
}

pub(super) fn build_body(
    _model: &str,
    invocation: &ModelInvocation,
    tool_names: &ToolNames,
    call_id_policy: CallIdPolicy,
) -> Result<Value> {
    let request = &invocation.request;
    let (contents, history_instructions) =
        gemini_contents(&request.history, tool_names, call_id_policy)?;
    let instructions = [
        request.prompt.instructions.as_str(),
        history_instructions.as_str(),
    ]
    .into_iter()
    .filter(|text| !text.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    let mut body = json!({ "contents": contents });
    if !instructions.is_empty() {
        object_mut(&mut body)?.insert(
            "systemInstruction".into(),
            json!({ "parts": [{ "text": instructions }] }),
        );
    }
    apply_tools(&mut body, request, tool_names)?;
    let generation = generation_config(&request.model)?;
    if generation
        .as_object()
        .is_some_and(|config| !config.is_empty())
    {
        object_mut(&mut body)?.insert("generationConfig".into(), generation);
    }
    Ok(body)
}

fn generation_config(model: &crate::model::ModelSpec) -> Result<Value> {
    let mut config = Map::new();
    if !model.extra_params.is_null() {
        let extra = model
            .extra_params
            .as_object()
            .ok_or_else(|| Error::Protocol("model extra params must be an object".into()))?;
        for (name, value) in extra {
            let name = match name.as_str() {
                "top_p" => "topP",
                "top_k" => "topK",
                other => other,
            };
            config.insert(name.to_owned(), value.clone());
        }
    }
    if let Some(tokens) = model.max_output_tokens {
        config.insert("maxOutputTokens".into(), tokens.into());
    }
    if !model.stop_sequences.is_empty() {
        config.insert(
            "stopSequences".into(),
            Value::from(model.stop_sequences.clone()),
        );
    }
    if model.reasoning.is_enabled() {
        let mut thinking = json!({ "includeThoughts": true });
        let object = object_mut(&mut thinking)?;
        if let Some(effort) = model.reasoning.effort() {
            let normalized = effort.to_ascii_lowercase();
            let level = match normalized.as_str() {
                "low" => "LOW",
                "medium" => "MEDIUM",
                "high" | "xhigh" | "max" => "HIGH",
                other => other,
            };
            object.insert("thinkingLevel".into(), level.into());
        } else {
            object.insert("thinkingBudget".into(), (-1).into());
        }
        config.insert("thinkingConfig".into(), thinking);
    }
    Ok(Value::Object(config))
}

fn apply_tools(
    body: &mut Value,
    request: &crate::model::ModelRequest,
    tool_names: &ToolNames,
) -> Result<()> {
    let mut tools = Vec::new();
    if !request.prompt.tools.is_empty() {
        let declarations = request
            .prompt
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool_names.alias(&tool.name),
                    "description": tool.description,
                    "parameters": normalize_schema(&tool.parameters),
                })
            })
            .collect::<Vec<_>>();
        tools.push(json!({ "functionDeclarations": declarations }));
        object_mut(body)?.insert(
            "toolConfig".into(),
            json!({ "functionCallingConfig": { "mode": "AUTO" } }),
        );
    }
    if request.prompt.web_search == NativeWebSearch::Enabled {
        tools.push(json!({ "googleSearch": {} }));
    }
    if !tools.is_empty() {
        object_mut(body)?.insert("tools".into(), Value::Array(tools));
    }
    Ok(())
}

fn normalize_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(object) => {
            let mut normalized = Map::new();
            for (key, value) in object {
                let value = if key == "type" {
                    value.as_str().map_or_else(
                        || normalize_schema(value),
                        |kind| Value::String(kind.to_ascii_uppercase()),
                    )
                } else {
                    normalize_schema(value)
                };
                normalized.insert(key.clone(), value);
            }
            if !normalized.contains_key("type") && normalized.contains_key("properties") {
                normalized.insert("type".into(), "OBJECT".into());
            }
            Value::Object(normalized)
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize_schema).collect()),
        other => other.clone(),
    }
}

fn gemini_contents(
    history: &[crate::model::ProjectedMessage],
    tool_names: &ToolNames,
    call_id_policy: CallIdPolicy,
) -> Result<(Vec<Value>, String)> {
    let mut contents = Vec::new();
    let mut instructions = Vec::new();
    for message in history {
        match core_message(message)? {
            CoreMessage::System(parts) => {
                let text = system_text(parts)?;
                if !text.is_empty() {
                    instructions.push(text);
                }
            }
            CoreMessage::User(parts) => {
                push_content(&mut contents, "user", content_parts(parts));
            }
            CoreMessage::Assistant {
                text,
                replay_state,
                tool_calls,
            } => {
                let replayed = replay_state
                    .filter(|state| state.provider_kind == REPLAY_KIND)
                    .map(|state| replay_parts(&state.value))
                    .transpose()?
                    .unwrap_or_default();
                let parts = if replayed.is_empty() {
                    assistant_parts(text.as_ref(), tool_calls, tool_names)
                } else {
                    replayed
                };
                push_content(&mut contents, "model", parts);
            }
            CoreMessage::Tool(result) => {
                push_content(
                    &mut contents,
                    "user",
                    vec![function_response(result, tool_names, call_id_policy)?],
                );
            }
        }
    }
    Ok((contents, instructions.join("\n\n")))
}

fn system_text(parts: &[ContentPart]) -> Result<String> {
    let mut text = String::new();
    for part in parts {
        match part {
            ContentPart::Text { text: part } => text.push_str(part),
            ContentPart::Image { .. } | ContentPart::File { .. } => {
                return Err(Error::Provider(
                    "Gemini only accepts attachments in user messages".into(),
                ));
            }
        }
    }
    Ok(text)
}

fn content_parts(parts: &[ContentPart]) -> Vec<Value> {
    let mut content = Vec::new();
    for part in parts {
        match part {
            ContentPart::Text { text } if !text.is_empty() => {
                content.push(json!({ "text": text }));
            }
            ContentPart::Text { .. } => {}
            ContentPart::Image { mime_type, data }
            | ContentPart::File {
                mime_type, data, ..
            } => {
                content.push(inline_data(mime_type, data));
            }
        }
    }
    content
}

fn inline_data(mime_type: &str, data: &[u8]) -> Value {
    json!({
        "inlineData": {
            "mimeType": mime_type,
            "data": encode_base64(data),
        }
    })
}

fn assistant_parts(
    text: &str,
    calls: &[crate::model::ToolCallContent],
    tool_names: &ToolNames,
) -> Vec<Value> {
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({ "text": text }));
    }
    for call in calls {
        // Native Gemini rejects an `id` manufactured by another protocol;
        // signed native calls retain their original id through replay_parts.
        parts.push(json!({
            "functionCall": {
                "name": tool_names.alias(&call.name),
                "args": call.arguments,
            }
        }));
    }
    parts
}

fn replay_parts(value: &Value) -> Result<Vec<Value>> {
    let parts = value
        .get("parts")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Provider("Gemini replay state is missing parts".into()))?;
    parts
        .iter()
        .map(|part| {
            let source = part.as_object().ok_or_else(|| {
                Error::Provider("Gemini replay state contains a non-object part".into())
            })?;
            let mut projected = Map::new();
            for field in ["text", "thought", "thoughtSignature", "functionCall"] {
                if let Some(value) = source.get(field) {
                    if field == "functionCall" {
                        let call = value.as_object().ok_or_else(|| {
                            Error::Provider("Gemini replay functionCall must be an object".into())
                        })?;
                        let mut projected_call = Map::new();
                        for call_field in ["name", "args"] {
                            if let Some(value) = call.get(call_field) {
                                projected_call.insert(call_field.into(), value.clone());
                            }
                        }
                        // Gemini accepts these two request fields. Streaming-only
                        // `willContinue` and response `id` values must not be sent back.
                        projected.insert(field.into(), Value::Object(projected_call));
                    } else {
                        projected.insert(field.into(), value.clone());
                    }
                }
            }
            Ok(Value::Object(projected))
        })
        .collect()
}

fn function_response(
    result: &crate::model::ToolResultContent,
    tool_names: &ToolNames,
    call_id_policy: CallIdPolicy,
) -> Result<Value> {
    let mut response = json!({
        "functionResponse": {
            "name": tool_names.alias(&result.name),
            "response": {
                "content": result.content,
                "isError": result.is_error,
            },
        }
    });
    if !result.call_id.is_empty() {
        object_mut(&mut response)?["functionResponse"]
            .as_object_mut()
            .ok_or_else(|| Error::Provider("Gemini functionResponse must be an object".into()))?
            .insert("id".into(), call_id_policy.apply(&result.call_id).into());
    }
    let attachments = result
        .provider_parts
        .iter()
        .filter(|part| !matches!(part, ContentPart::Text { .. }))
        .map(|part| match part {
            ContentPart::Image { mime_type, data }
            | ContentPart::File {
                mime_type, data, ..
            } => inline_data(mime_type, data),
            ContentPart::Text { .. } => unreachable!("text parts were filtered"),
        })
        .collect::<Vec<_>>();
    if !attachments.is_empty() {
        object_mut(&mut response)?["functionResponse"]
            .as_object_mut()
            .ok_or_else(|| Error::Provider("Gemini functionResponse must be an object".into()))?
            .insert("parts".into(), Value::Array(attachments));
    }
    Ok(response)
}

fn push_content(output: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(last) = output.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(existing) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        existing.extend(parts);
        return;
    }
    output.push(json!({ "role": role, "parts": parts }));
}

fn gemini_usage(value: &Value) -> Option<Usage> {
    let usage = value.as_object()?;
    let input = super::map_count(Some(usage), "promptTokenCount");
    let output = super::map_count(Some(usage), "candidatesTokenCount");
    let total = super::map_count(Some(usage), "totalTokenCount");
    let cache_read = super::map_count(Some(usage), "cachedContentTokenCount");
    let reasoning = super::map_count(Some(usage), "thoughtsTokenCount");
    if input.is_none()
        && output.is_none()
        && total.is_none()
        && cache_read.is_none()
        && reasoning.is_none()
    {
        return None;
    }
    Some(
        Usage::new(input, output, total)
            .with_cache_read(cache_read)
            .with_reasoning(reasoning),
    )
}

fn map_finish(reason: &str, saw_tool: SawTool) -> FinishReason {
    match reason.to_ascii_uppercase().as_str() {
        "MAX_TOKENS" => FinishReason::Length,
        _ if saw_tool == SawTool::Present => FinishReason::ToolUse,
        _ => FinishReason::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{
            ContentPart, ProjectedContent, ProjectedMessage, ProviderReplayState, Reasoning, Role,
            ToolCallContent, ToolDefinition, ToolResultContent,
        },
        providers::adapters::{ToolNames, collect_events, tests::invocation},
    };

    fn names(invocation: &ModelInvocation) -> ToolNames {
        ToolNames::new(invocation)
    }

    #[test]
    fn builds_native_generation_config_tools_and_attachments() {
        let mut invocation = invocation();
        invocation.request.model.max_output_tokens = Some(128);
        invocation.request.model.stop_sequences = vec!["STOP".into()];
        invocation.request.model.reasoning = Reasoning::Effort("xhigh".into());
        invocation.request.model.extra_params = json!({ "temperature": 0.2, "top_p": 0.9 });
        invocation.request.prompt.web_search = NativeWebSearch::Enabled;
        invocation.request.prompt.tools = vec![ToolDefinition {
            name: "a.b".into(),
            description: "Look up".into(),
            parameters: json!({
                "properties": { "q": { "type": "string" } }
            }),
        }];
        invocation.request.history = vec![ProjectedMessage {
            message_id: "m1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![
                ContentPart::Text { text: "see".into() },
                ContentPart::Image {
                    mime_type: "image/png".into(),
                    data: vec![0, 1, 2, 3],
                },
                ContentPart::File {
                    mime_type: "application/pdf".into(),
                    filename: Some("report.pdf".into()),
                    data: b"%PDF-1".to_vec(),
                },
            ]),
        }];
        let body = build_body(
            "gemini-3-pro",
            &invocation,
            &names(&invocation),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert!(body.get("model").is_none());
        assert!(body.get("stream").is_none());
        assert_eq!(
            body["systemInstruction"]["parts"][0]["text"],
            "You are concise."
        );
        assert_eq!(body["contents"][0]["role"], "user");
        assert_eq!(
            body["contents"][0]["parts"][1]["inlineData"]["data"],
            "AAECAw=="
        );
        assert_eq!(
            body["contents"][0]["parts"][2]["inlineData"]["mimeType"],
            "application/pdf"
        );
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 128);
        assert_eq!(body["generationConfig"]["stopSequences"], json!(["STOP"]));
        assert_eq!(body["generationConfig"]["topP"], 0.9);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
        assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], "a_b");
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["parameters"]["type"],
            "OBJECT"
        );
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["parameters"]["properties"]["q"]["type"],
            "STRING"
        );
        assert_eq!(body["tools"][1]["googleSearch"], json!({}));
    }

    #[test]
    fn replays_signed_provider_parts_and_merges_tool_results() {
        let mut invocation = invocation();
        invocation.request.prompt.instructions.clear();
        invocation.request.history = vec![
            ProjectedMessage {
                message_id: "m1".into(),
                role: Role::Assistant,
                content: ProjectedContent::Assistant {
                    text: "answer".into(),
                    thinking: "why".into(),
                    replay_state: Some(ProviderReplayState {
                        provider_kind: REPLAY_KIND.into(),
                        value: json!({ "parts": [
                            { "text": "why", "thought": true, "thoughtSignature": "sig" },
                            { "functionCall": { "id": "native-id", "name": "lookup", "args": { "q": "a" }, "willContinue": false }, "thoughtSignature": "call-sig" }
                        ] }),
                    }),
                    calls: vec![ToolCallContent {
                        index: 0,
                        call_id: "call-1".into(),
                        name: "lookup".into(),
                        arguments: json!({ "q": "a" }),
                        raw_arguments: None,
                    }],
                },
            },
            ProjectedMessage {
                message_id: "m2".into(),
                role: Role::Tool,
                content: ProjectedContent::ToolResult(ToolResultContent {
                    call_id: "call-1".into(),
                    name: "lookup".into(),
                    content: "one".into(),
                    is_error: false,
                    provider_parts: Vec::new(),
                }),
            },
            ProjectedMessage {
                message_id: "m3".into(),
                role: Role::Tool,
                content: ProjectedContent::ToolResult(ToolResultContent {
                    call_id: "call-2".into(),
                    name: "lookup".into(),
                    content: "two".into(),
                    is_error: true,
                    provider_parts: Vec::new(),
                }),
            },
        ];
        let body = build_body(
            "gemini-3-pro",
            &invocation,
            &names(&invocation),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        let model = &body["contents"][0];
        assert_eq!(model["role"], "model");
        assert_eq!(
            model["parts"].as_array().unwrap().len(),
            2,
            "replay must not duplicate text/calls"
        );
        assert_eq!(model["parts"][0]["thoughtSignature"], "sig");
        assert_eq!(model["parts"][1]["thoughtSignature"], "call-sig");
        assert!(model["parts"][1]["functionCall"].get("id").is_none());
        assert!(
            model["parts"][1]["functionCall"]
                .get("willContinue")
                .is_none()
        );
        let responses = body["contents"][1]["parts"].as_array().unwrap();
        assert_eq!(
            responses.len(),
            2,
            "consecutive tool results share one user turn"
        );
        assert_eq!(responses[0]["functionResponse"]["id"], "call-1");
        assert_eq!(
            responses[0]["functionResponse"]["response"]["content"],
            "one"
        );
        assert_eq!(
            responses[1]["functionResponse"]["response"]["isError"],
            true
        );
    }

    #[test]
    fn parses_thoughts_signatures_calls_grounding_and_usage() {
        let mut invocation = invocation();
        invocation.request.prompt.tools = vec![ToolDefinition {
            name: "a.b".into(),
            description: String::new(),
            parameters: json!({ "type": "object" }),
        }];
        let events = collect_events(
            &mut Parser::new(names(&invocation)),
            &[
                r#"{"candidates":[{"content":{"parts":[{"text":"why","thought":true,"thoughtSignature":"sig"}]}}]}"#,
                r#"{"candidates":[{"content":{"parts":[{"text":"Hi"}]}}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":15,"cachedContentTokenCount":3,"thoughtsTokenCount":3}}"#,
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"id":"call-1","name":"a_b","args":{"q":"a"}},"thoughtSignature":"call-sig"}]},"finishReason":"STOP","groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://example.com","title":"Example"}}]}}]}"#,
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
                ModelEvent::ToolCallStart {
                    index: 0,
                    call_id: "call-1".into(),
                    name: "a.b".into()
                },
                ModelEvent::ToolCallArgumentsDelta {
                    index: 0,
                    delta: r#"{"q":"a"}"#.into()
                },
                ModelEvent::ToolCallEnd { index: 0 },
                ModelEvent::Citation {
                    url: "https://example.com".into(),
                    title: "Example".into(),
                    text: String::new()
                },
                ModelEvent::Usage(Usage {
                    input_tokens: Some(10),
                    context_input_tokens: Some(10),
                    output_tokens: Some(2),
                    total_tokens: Some(15),
                    cache_read_tokens: Some(3),
                    cache_write_tokens: None,
                    reasoning_tokens: Some(3),
                }),
                ModelEvent::ProviderReplayState(ProviderReplayState {
                    provider_kind: REPLAY_KIND.into(),
                    value: json!({ "parts": [
                        { "text": "why", "thought": true, "thoughtSignature": "sig" },
                        { "text": "Hi" },
                        { "functionCall": { "id": "call-1", "name": "a_b", "args": { "q": "a" } }, "thoughtSignature": "call-sig" }
                    ] }),
                }),
                ModelEvent::Done(FinishReason::ToolUse),
            ]
        );
    }

    #[test]
    fn continues_a_tool_call_until_will_continue_is_false() {
        let events = collect_events(
            &mut Parser::new(ToolNames::default()),
            &[
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":"{\"q\":","willContinue":true}}]}}]}"#,
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":"\"a\"}"}}]},"finishReason":"STOP"}]}"#,
            ],
        )
        .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, ModelEvent::ToolCallStart { .. }))
                .count(),
            1
        );
        let arguments = events
            .iter()
            .filter_map(|event| match event {
                ModelEvent::ToolCallArgumentsDelta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(arguments, r#"{"q":"a"}"#);
    }

    #[test]
    fn rejects_mismatched_name_during_tool_call_continuation() {
        let mut parser = Parser::new(ToolNames::default());
        let mut events = Vec::new();
        let first = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup_secret","args":"{\"q\":","willContinue":true}}]}}]}"#;
        let second = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"delete_secret","args":"\"bad\"}"}}]},"finishReason":"STOP"}]}"#;
        let mut emit = |event: ModelEvent| events.push(event);
        assert!(!parser.push_data(first, "", &mut emit).unwrap());
        let error = parser.push_data(second, "", &mut emit).unwrap_err();
        assert!(matches!(
            error,
            Error::Provider(msg) if msg == "Gemini functionCall continuation name does not match open tool"
        ));
        assert_eq!(events.len(), 2);
        assert!(
            matches!(&events[0], ModelEvent::ToolCallStart { index: 0, name, .. } if name == "lookup_secret")
        );
        assert!(
            matches!(&events[1], ModelEvent::ToolCallArgumentsDelta { index: 0, delta } if delta == r#"{"q":"#)
        );
    }

    #[test]
    fn starts_new_tool_call_after_continuation_finishes() {
        let payloads = [
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":"{\"q\":","willContinue":true}}]}}]}"#,
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":"\"a\"}","willContinue":false}}]}}]}"#,
            r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"fetch","args":{"id":1}}}]},"finishReason":"STOP"}]}"#,
        ];
        let events = collect_events(&mut Parser::new(ToolNames::default()), &payloads).unwrap();
        let mut trace = Vec::new();
        for event in &events {
            match event {
                ModelEvent::ToolCallStart {
                    index,
                    call_id,
                    name,
                } => {
                    trace.push((*index, call_id.as_str(), name.as_str()));
                }
                ModelEvent::ToolCallArgumentsDelta { index, delta } => {
                    trace.push((*index, "delta", delta.as_str()));
                }
                ModelEvent::ToolCallEnd { index } => trace.push((*index, "end", "")),
                _ => {}
            }
        }
        assert_eq!(
            trace,
            [
                (0, "call-0", "lookup"),
                (0, "delta", r#"{"q":"#),
                (0, "delta", r#""a"}"#),
                (0, "end", ""),
                (1, "call-1", "fetch"),
                (1, "delta", r#"{"id":1}"#),
                (1, "end", ""),
            ]
        );
        assert_eq!(
            events.last(),
            Some(&ModelEvent::Done(FinishReason::ToolUse))
        );
    }

    #[test]
    fn reports_prompt_blocks_errors_and_truncated_streams() {
        let error = collect_events(
            &mut Parser::new(ToolNames::default()),
            &[r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#],
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "Gemini blocked the prompt: SAFETY");
        let error = collect_events(
            &mut Parser::new(ToolNames::default()),
            &[r#"{"error":{"status":"INVALID_ARGUMENT","message":"bad request"}}"#],
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "Gemini error: bad request");
        let error = collect_events(
            &mut Parser::new(ToolNames::default()),
            &[r#"{"candidates":[{"content":{"parts":[{"text":"partial"}]}}]}"#],
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Gemini stream ended without finishReason"
        );
    }

    #[test]
    fn rejects_system_attachments_and_foreign_replay_is_not_sent_as_native_parts() {
        let mut invocation = invocation();
        invocation.request.history = vec![ProjectedMessage {
            message_id: "m1".into(),
            role: Role::System,
            content: ProjectedContent::Parts(vec![ContentPart::Image {
                mime_type: "image/png".into(),
                data: vec![0],
            }]),
        }];
        let error = build_body(
            "gemini",
            &invocation,
            &names(&invocation),
            CallIdPolicy::Preserve,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Gemini only accepts attachments in user messages"
        );

        invocation.request.history = vec![ProjectedMessage {
            message_id: "m2".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: "ok".into(),
                thinking: String::new(),
                replay_state: Some(ProviderReplayState {
                    provider_kind: "anthropic".into(),
                    value: json!({ "blocks": [] }),
                }),
                calls: Vec::new(),
            },
        }];
        let body = build_body(
            "gemini",
            &invocation,
            &names(&invocation),
            CallIdPolicy::Preserve,
        )
        .unwrap();
        assert_eq!(body["contents"][0]["parts"], json!([{ "text": "ok" }]));
    }

    fn tool_result_message(message_id: &str, call_id: &str, name: &str) -> ProjectedMessage {
        ProjectedMessage {
            message_id: message_id.into(),
            role: Role::Tool,
            content: ProjectedContent::ToolResult(ToolResultContent {
                call_id: call_id.into(),
                name: name.into(),
                content: "ok".into(),
                is_error: false,
                provider_parts: Vec::new(),
            }),
        }
    }

    #[test]
    fn aliases_mcp_dotted_and_long_tool_names_identically_across_declarations_calls_and_responses()
    {
        let dotted = "mcp.server.fetch_page";
        let long_name = "user-eamodio.gitlens-extension-GitKraken-pull_request_create_review";
        let orphaned = "legacy.mcp.removed_tool";
        assert!(
            long_name.chars().count() > 64,
            "fixture tool name must exceed 64 characters"
        );

        let mut invocation = invocation();
        invocation.request.prompt.tools = [dotted, long_name]
            .into_iter()
            .map(|name| ToolDefinition {
                name: name.into(),
                description: String::new(),
                parameters: json!({ "type": "object" }),
            })
            .collect();
        invocation.request.history = vec![
            ProjectedMessage {
                message_id: "m1".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text: "go".into() }]),
            },
            ProjectedMessage {
                message_id: "m2".into(),
                role: Role::Assistant,
                content: ProjectedContent::Assistant {
                    text: String::new(),
                    thinking: String::new(),
                    replay_state: None,
                    calls: vec![
                        ToolCallContent {
                            index: 0,
                            call_id: "call-dotted".into(),
                            name: dotted.into(),
                            arguments: json!({ "url": "https://example.com" }),
                            raw_arguments: None,
                        },
                        ToolCallContent {
                            index: 1,
                            call_id: "call-long".into(),
                            name: long_name.into(),
                            arguments: json!({ "pr": 42 }),
                            raw_arguments: None,
                        },
                    ],
                },
            },
            tool_result_message("m3", "call-dotted", dotted),
            tool_result_message("m4", "call-long", long_name),
            tool_result_message("m5", "call-orphan", orphaned),
        ];

        let tool_names = names(&invocation);
        let body = build_body(
            "gemini-3-pro",
            &invocation,
            &tool_names,
            CallIdPolicy::Preserve,
        )
        .unwrap();

        let decls = body["tools"][0]["functionDeclarations"].as_array().unwrap();
        let model_parts = body["contents"][1]["parts"].as_array().unwrap();
        let response_parts = body["contents"][2]["parts"].as_array().unwrap();

        let dotted_alias = tool_names.alias(dotted);
        let long_alias = tool_names.alias(long_name);
        let orphan_alias = tool_names.alias(orphaned);

        assert_eq!(dotted_alias, "mcp_server_fetch_page");
        assert_eq!(long_alias.chars().count(), 64);
        assert_eq!(orphan_alias, "legacy_mcp_removed_tool");

        for (index, expected) in [(0, dotted_alias.as_ref()), (1, long_alias.as_ref())] {
            assert_eq!(decls[index]["name"], expected);
            assert_eq!(model_parts[index]["functionCall"]["name"], expected);
            assert_eq!(response_parts[index]["functionResponse"]["name"], expected);
        }
        assert_eq!(
            response_parts[2]["functionResponse"]["name"],
            orphan_alias.as_ref()
        );
        assert_eq!(tool_names.restore(&orphan_alias), orphaned);
    }
}
