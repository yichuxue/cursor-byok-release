//! Implements the OpenAI Chat Completions provider adapter.
use std::collections::BTreeMap;

use async_stream::try_stream;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use crate::{
    calls::usage::StreamUsage,
    config::ProviderConfig,
    model::{
        ContentPart, ModelInvocation, ModelLatency, ProjectedContent, ProjectedMessage,
        ProviderType, Role, ToolCallContent, Usage,
    },
    Error, Result,
};

use super::{
    apply_body_allowlist, apply_openai_prompt_cache_key,
    attempt::{response_events, send_once, Attempt},
    merge_extra_params,
    normalize::OpenAiToolIds,
    provider_event_error, CallRecorder, FinishReason, ModelEvent, OutputRejection, Provider,
    ProviderStream,
};

#[derive(Default)]
struct ChatToolState {
    call_id: String,
    name: String,
    arguments: String,
    invalid_arguments: bool,
    emitted_arguments: usize,
    started: bool,
}

pub struct OpenAiChatProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl OpenAiChatProvider {
    pub fn new(client: reqwest::Client, config: ProviderConfig) -> Self {
        Self {
            client,
            config,
            recorder: None,
        }
    }

    pub fn with_recorder(mut self, recorder: Option<CallRecorder>) -> Self {
        self.recorder = recorder;
        self
    }
}

impl Provider for OpenAiChatProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> ProviderStream {
        let client = self.client.clone();
        let config = self.config.clone();
        let recorder = self.recorder.clone();
        Box::pin(try_stream! {
            if let Some(recorder) = &recorder {
                recorder.preparing_request().await;
            }
            let ModelInvocation { call_id, request, .. } = invocation;
            tracing::debug!(
                model = %request.model.model_id,
                call_id = %call_id,
                history_len = request.history.len(),
                tools_count = request.prompt.tools.len(),
                "OpenAI Chat provider stream started"
            );
            let messages = openai_chat_messages(&request.prompt.instructions, &request.history)?;
            let mut body = json!({
                "model": request.model.model_id,
                "messages": messages,
                "stream": true,
                "stream_options": {"include_usage": true}
            });
            if !request.prompt.tools.is_empty() {
                body["tools"] = json!(request.prompt.tools.iter().map(|tool| json!({"type":"function","function":{
                    "name": tool.name, "description": tool.description, "parameters": tool.parameters
                }})).collect::<Vec<_>>());
            }
            apply_model(&mut body, &request.model, config.max_output_tokens)?;
            apply_openai_prompt_cache_key(&mut body, &request.model.model_id)?;
            apply_body_allowlist(&mut body, config.allowed_body_fields.as_ref())?;
            let recorder = recorder.map(|recorder| recorder.with_request_parameters(&body));
            let attempt = send_once(
                "OpenAI Chat",
                true,
                || client.post(&config.request_url)
                    .bearer_auth(&config.api_key).headers(config.custom_headers.clone()).json(&body),
                &cancellation,
                recorder.as_ref(),
            ).await?;
            let Attempt::Response(response) = attempt else { return };
            yield ModelEvent::Start { model_call_id: call_id };
            let source = response_events(response, recorder.as_ref());
            futures_util::pin_mut!(source);
            let mut text_open = false;
            let mut thinking_open = false;
            let mut reasoning = String::new();
            let mut tools = BTreeMap::<usize, ChatToolState>::new();
            let mut usage = StreamUsage::default();
            let mut rejection = OutputRejection::default();
            let strict_finish = recorder.as_ref().is_some_and(CallRecorder::requires_explicit_finish);
            let mut invalid_finish = false;
            let mut finish = None;
            let mut loop_iteration: u64 = 0;
            loop {
                loop_iteration += 1;
                let event = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {
                        tracing::debug!(
                            iteration = loop_iteration,
                            tool_count = tools.len(),
                            "OpenAI Chat stream cancelled"
                        );
                        return;
                    }
                    event = source.next() => event,
                };
                let event = event.ok_or_else(|| Error::Provider("OpenAI Chat stream ended without [DONE]".into()))??;
                if event.data == "[DONE]" {
                    if let Some(error) = provider_event_error("OpenAI Chat", Some(&event.event), &Value::Null) {
                        Err(error)?;
                    }
                    rejection.check()?;
                    if strict_finish && (finish.is_none() || invalid_finish) {
                        Err(Error::Provider("OpenAI Chat requires an explicit stop".into()))?;
                    }
                    break;
                }
                let value = super::response_object("OpenAI Chat", event.data.as_bytes())?;
                if let Some(update) = value.get("usage").filter(|value| value.is_object()) {
                    usage.observe(recorder.as_ref(), ProviderType::OpenAiChat, openai_usage(update)).await?;
                }
                if let Some(error) = provider_event_error("OpenAI Chat", Some(&event.event), &value) {
                    Err(error)?;
                }
                if rejection.observe_chat_conversion(&event.event, &value) {
                    continue;
                }
                if let Some(recorder) = &recorder { recorder.observe_response_model(&value).await; }
                let Some(choice) = value.get("choices").and_then(Value::as_array).and_then(|values| values.first()) else { continue; };
                let delta = choice.get("delta").unwrap_or(&Value::Null);
                if let Some(reasoning_delta) = delta.get("reasoning_content").or_else(|| delta.get("reasoning")).and_then(Value::as_str).filter(|text| !text.is_empty()) {
                    if !thinking_open { thinking_open = true; yield ModelEvent::ThinkingStart; }
                    reasoning.push_str(reasoning_delta);
                    yield ModelEvent::ThinkingDelta(reasoning_delta.into());
                }
                if let Some(content) = delta.get("content").and_then(Value::as_str).filter(|text| !text.is_empty()) {
                    if thinking_open { thinking_open = false; yield ModelEvent::ThinkingEnd; }
                    if !text_open { text_open = true; yield ModelEvent::TextStart; }
                    yield ModelEvent::TextDelta(content.into());
                }
                if let Some(tool_deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                    for (position, tool) in tool_deltas.iter().enumerate() {
                        let index = tool.get("index").and_then(Value::as_u64).map_or(position, |index| index as usize);
                        let id = tool.get("id").and_then(Value::as_str);
                        let function = tool.get("function").unwrap_or(&Value::Null);
                        let name = function.get("name").and_then(Value::as_str);
                        let arguments = function.get("arguments");
                        for event in update_chat_tool(index, id, name, arguments, &mut tools) { yield event; }
                    }
                }
                let reason = &choice["finish_reason"];
                if strict_finish && !reason.is_null() && (finish.is_some() || reason != "stop") {
                    invalid_finish = true;
                }
                if let Some(reason) = reason.as_str().filter(|_| finish != Some(FinishReason::Length)) {
                    finish = Some(map_finish(reason, !tools.is_empty()));
                }
            }
            if thinking_open { yield ModelEvent::ThinkingEnd; }
            if text_open { yield ModelEvent::TextEnd; }
            let finish = finish.unwrap_or(if tools.is_empty() { FinishReason::Stop } else { FinishReason::ToolUse });
            let completed = finish_chat_tools(tools, finish);
            let measured = usage.snapshot();
            if let Some(usage) = measured.filter(|_| completed.is_err()) { yield ModelEvent::Usage(usage); }
            for event in completed? { yield event; }
            if let Some(usage) = measured { yield ModelEvent::Usage(usage); }
            if !reasoning.is_empty() {
                yield ModelEvent::ProviderReplayState(crate::model::ProviderReplayState {
                    provider_kind: "openai_chat".into(),
                    value: json!({"reasoning_content": reasoning}),
                });
            }
            yield ModelEvent::Done(finish);
        })
    }
}

fn apply_model(
    body: &mut Value,
    model: &crate::model::ModelSpec,
    route_max_output_tokens: Option<u64>,
) -> Result<()> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| Error::Provider("OpenAI Chat request body is not an object".into()))?;
    if let Some(effort) = &model.reasoning.effort {
        object.insert("reasoning_effort".into(), json!(effort));
    }
    if model.latency == ModelLatency::Fast {
        object.insert("service_tier".into(), json!("fast"));
    }
    merge_extra_params(body, &model.extra_params)?;
    if body.get("n").is_some_and(|count| count != 1) {
        return Err(Error::Config("OpenAI Chat requires a single choice".into()));
    }
    if let Some(max) = model.max_output_tokens.or(route_max_output_tokens) {
        let field = if body.get("max_tokens").is_some() {
            "max_tokens"
        } else {
            "max_completion_tokens"
        };
        body[field] = max.into();
    }
    Ok(())
}

fn openai_chat_messages(instructions: &str, messages: &[ProjectedMessage]) -> Result<Vec<Value>> {
    let mut ids = OpenAiToolIds::default();
    let mut output = Vec::with_capacity(messages.len() + usize::from(!instructions.is_empty()));
    if !instructions.is_empty() {
        output.push(json!({"role": "system", "content": instructions}));
    }
    for message in messages {
        let mut value = Map::new();
        value.insert(
            "role".into(),
            Value::String(role_name(&message.role).into()),
        );
        match &message.content {
            ProjectedContent::Parts(parts) => {
                value.insert("content".into(), chat_content(&message.role, parts)?);
            }
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                ..
            } => {
                let replay_reasoning = replay_state
                    .as_ref()
                    .filter(|state| state.provider_kind == "openai_chat")
                    .and_then(|state| state.value.get("reasoning_content"))
                    .and_then(Value::as_str)
                    .filter(|reasoning| !reasoning.is_empty());

                // Chat Completions rejects an empty assistant content string. Tool-call
                // assistant messages use null content, while an assistant with no visible
                // content at all does not need to be sent.
                if text.is_empty() && calls.is_empty() && replay_reasoning.is_none() {
                    continue;
                }
                value.insert(
                    "content".into(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        Value::String(text.clone())
                    },
                );
                if let Some(reasoning) = replay_reasoning {
                    value.insert("reasoning_content".into(), Value::String(reasoning.into()));
                }
                if !calls.is_empty() {
                    value.insert(
                        "tool_calls".into(),
                        Value::Array(
                            calls
                                .iter()
                                .map(|call| openai_tool_call(call, ids.encode(&call.call_id)?))
                                .collect::<Result<Vec<_>>>()?,
                        ),
                    );
                }
            }
            ProjectedContent::ToolResult(result) => {
                value.insert(
                    "content".into(),
                    if result.provider_parts.is_empty() {
                        Value::String(result.content.clone())
                    } else {
                        chat_content(&Role::User, &result.provider_parts)?
                    },
                );
                value.insert(
                    "tool_call_id".into(),
                    Value::String(ids.encode(&result.call_id)?),
                );
            }
        }
        output.push(Value::Object(value));
    }
    Ok(output)
}

fn chat_content(_role: &Role, parts: &[ContentPart]) -> Result<Value> {
    let mut text = String::new();
    let mut only_text = true;
    for part in parts {
        match part {
            ContentPart::Text { text: part } => text.push_str(part),
            ContentPart::Image { .. } => {
                only_text = false;
                break;
            }
        }
    }
    if only_text {
        return Ok(Value::String(text));
    }
    Ok(Value::Array(
        parts
            .iter()
            .map(|part| match part {
                ContentPart::Text { text } => Ok(json!({"type":"text", "text":text})),
                ContentPart::Image { mime_type, data } => Ok(json!({
                    "type":"image_url",
                    "image_url":{"url":format!(
                        "data:{mime_type};base64,{}",
                        STANDARD.encode(data)
                    )},
                })),
            })
            .collect::<Result<Vec<_>>>()?,
    ))
}

fn openai_tool_call(call: &ToolCallContent, id: String) -> Result<Value> {
    Ok(json!({
        "id": id,
        "type": "function",
        "function": {
            "name": call.name,
            "arguments": serde_json::to_string(&call.arguments)?,
        }
    }))
}

fn role_name(role: &Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn map_finish(value: &str, has_tools: bool) -> FinishReason {
    match value {
        "tool_calls" | "function_call" => FinishReason::ToolUse,
        "length" => FinishReason::Length,
        // Observed tool calls outrank ordinary or unknown stop labels because
        // OpenAI-compatible servers commonly emit tools with `stop`.
        _ if has_tools => FinishReason::ToolUse,
        _ => FinishReason::Stop,
    }
}

fn update_chat_tool(
    index: usize,
    call_id: Option<&str>,
    name: Option<&str>,
    arguments: Option<&Value>,
    tools: &mut BTreeMap<usize, ChatToolState>,
) -> Vec<ModelEvent> {
    let tool = tools.entry(index).or_default();
    if let Some(call_id) = call_id {
        merge_chat_fragment(&mut tool.call_id, call_id);
    }
    if let Some(name) = name {
        merge_chat_fragment(&mut tool.name, name);
    }
    match arguments {
        Some(Value::String(fragment)) => tool.arguments.push_str(fragment),
        Some(_) => tool.invalid_arguments = true,
        None => {}
    }

    let mut events = Vec::new();
    if !tool.started && !tool.call_id.is_empty() && !tool.name.is_empty() {
        tool.started = true;
        events.push(ModelEvent::ToolCallStart {
            index,
            call_id: tool.call_id.clone(),
            name: tool.name.clone(),
        });
    }
    if tool.started && tool.emitted_arguments < tool.arguments.len() {
        let delta = tool.arguments[tool.emitted_arguments..].to_string();
        tool.emitted_arguments = tool.arguments.len();
        events.push(ModelEvent::ToolCallArgumentsDelta { index, delta });
    }
    events
}

fn finish_chat_tools(
    tools: BTreeMap<usize, ChatToolState>,
    finish: FinishReason,
) -> Result<Vec<ModelEvent>> {
    if !tools.is_empty() && finish == FinishReason::Length {
        return Err(Error::Provider(
            "OpenAI Chat returned truncated tool calls".into(),
        ));
    }
    let mut events = Vec::with_capacity(tools.len());
    for (index, mut tool) in tools {
        if tool.name.is_empty() {
            return Err(Error::Provider(
                "OpenAI Chat tool call is missing name".into(),
            ));
        }
        if tool.invalid_arguments
            || (!tool.arguments.is_empty()
                && !serde_json::from_str::<Value>(&tool.arguments)
                    .is_ok_and(|value| value.is_object()))
        {
            return Err(Error::Provider(
                "OpenAI Chat tool arguments must be a complete JSON object".into(),
            ));
        }
        if !tool.started {
            if tool.call_id.is_empty() {
                tool.call_id = format!("call-{index}");
            }
            events.push(ModelEvent::ToolCallStart {
                index,
                call_id: tool.call_id,
                name: tool.name,
            });
        }
        if tool.arguments.is_empty() {
            tool.arguments = "{}".into();
        }
        if tool.emitted_arguments == 0 {
            events.push(ModelEvent::ToolCallArgumentsDelta {
                index,
                delta: tool.arguments,
            });
        }
        events.push(ModelEvent::ToolCallEnd { index });
    }
    Ok(events)
}

fn merge_chat_fragment(target: &mut String, fragment: &str) {
    if target == fragment || target.ends_with(fragment) {
        return;
    }
    if fragment.starts_with(target.as_str()) {
        *target = fragment.into();
    } else {
        target.push_str(fragment);
    }
}

pub(crate) fn openai_usage(value: &Value) -> Usage {
    let input_tokens = value.get("prompt_tokens").and_then(Value::as_u64);
    Usage {
        input_tokens,
        context_input_tokens: input_tokens,
        output_tokens: value.get("completion_tokens").and_then(Value::as_u64),
        total_tokens: value.get("total_tokens").and_then(Value::as_u64),
        cache_read_tokens: value
            .pointer("/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_u64),
        cache_write_tokens: None,
        reasoning_tokens: value
            .pointer("/completion_tokens_details/reasoning_tokens")
            .and_then(Value::as_u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_tool_calls_outrank_ordinary_stop_reasons() {
        assert_eq!(map_finish("stop", true), FinishReason::ToolUse);
        assert_eq!(map_finish("", true), FinishReason::ToolUse);
    }

    #[test]
    fn content_filter_never_executes_observed_tool_calls() {
        let mut rejection = OutputRejection::default();
        let value =
            json!({"choices":[{"finish_reason":"content_filter", "delta":{"tool_calls":[{}]}}]});
        assert!(rejection.observe(ProviderType::OpenAiChat, None, &value));
        assert!(rejection.check().is_err());
    }

    #[test]
    fn only_chat_conversion_rejects_unrepresentable_content() {
        for output in [
            json!({"image_url":{"url":"private"}}),
            json!({"images":[{"url":"private"}]}),
            json!({"audio":{"data":"private"}}),
            json!({"files":[{"file_id":"private"}]}),
            json!({"attachments":["private"]}),
            json!({"content":{"text":"private"}}),
            json!({"content":[{"type":"image_url"}]}),
        ] {
            for field in ["delta", "message"] {
                let frame = json!({"choices":[{field:output, "finish_reason":"stop"}]});
                let mut direct = OutputRejection::default();
                assert!(!direct.observe(ProviderType::OpenAiChat, None, &frame));
                direct.check().unwrap();
                let mut converted = OutputRejection::default();
                assert!(converted.observe_chat_conversion("message", &frame));
                let error = converted.check().unwrap_err();
                assert!(!error.to_string().contains("private"));
            }
        }
        let text = json!({"choices":[{"delta":{"content":"{\"images\":[1]}","audio":null}}]});
        assert!(!OutputRejection::default().observe_chat_conversion("message", &text));
    }

    #[test]
    fn finish_reason_mapping_without_tool_calls_is_unchanged() {
        assert_eq!(map_finish("stop", false), FinishReason::Stop);
        assert_eq!(map_finish("", false), FinishReason::Stop);
        assert_eq!(map_finish("tool_calls", false), FinishReason::ToolUse);
        assert_eq!(map_finish("function_call", false), FinishReason::ToolUse);
    }

    #[test]
    fn a_truncated_response_stays_truncated_even_with_tool_calls() {
        assert_eq!(map_finish("length", true), FinishReason::Length);
        assert_eq!(map_finish("length", false), FinishReason::Length);
    }

    #[test]
    fn invalid_last_tool_prevents_completion_of_the_entire_batch() {
        for invalid in [
            json!("{\"private\":1"),
            json!("[1]"),
            json!("null"),
            json!("{} {}"),
            json!(" \n"),
            json!(null),
            json!({"private":1}),
        ] {
            let mut tools = BTreeMap::new();
            update_chat_tool(0, Some("one"), Some("read"), Some(&json!("{}")), &mut tools);
            update_chat_tool(1, Some("two"), Some("edit"), Some(&invalid), &mut tools);
            let error = finish_chat_tools(tools, FinishReason::ToolUse).unwrap_err();
            assert!(
                matches!(error, Error::Provider(message) if message.contains("arguments") && !message.contains("private"))
            );
        }
        let mut tools = BTreeMap::new();
        update_chat_tool(0, Some("one"), Some("read"), None, &mut tools);
        update_chat_tool(1, Some("two"), None, None, &mut tools);
        assert!(finish_chat_tools(tools, FinishReason::ToolUse).is_err());
    }

    #[test]
    fn a_length_finish_rejects_even_complete_tools_but_allows_partial_text() {
        let mut tools = BTreeMap::new();
        update_chat_tool(0, Some("one"), Some("read"), Some(&json!("{}")), &mut tools);
        assert!(finish_chat_tools(tools, FinishReason::Length).is_err());
        assert!(finish_chat_tools(BTreeMap::new(), FinishReason::Length)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn only_empty_tool_arguments_get_an_object_at_completion() {
        let mut tools = BTreeMap::new();
        update_chat_tool(0, Some("one"), Some("read"), Some(&json!("")), &mut tools);
        update_chat_tool(1, None, Some("edit"), None, &mut tools);
        update_chat_tool(2, Some("two"), Some("find"), Some(&json!("{")), &mut tools);
        update_chat_tool(2, None, None, Some(&json!("\"id\":1}")), &mut tools);
        assert_eq!(
            finish_chat_tools(tools, FinishReason::ToolUse).unwrap(),
            [
                ModelEvent::ToolCallArgumentsDelta {
                    index: 0,
                    delta: "{}".into(),
                },
                ModelEvent::ToolCallEnd { index: 0 },
                ModelEvent::ToolCallStart {
                    index: 1,
                    call_id: "call-1".into(),
                    name: "edit".into(),
                },
                ModelEvent::ToolCallArgumentsDelta {
                    index: 1,
                    delta: "{}".into(),
                },
                ModelEvent::ToolCallEnd { index: 1 },
                ModelEvent::ToolCallEnd { index: 2 },
            ]
        );
    }
}
