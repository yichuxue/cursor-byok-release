use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::{
    calls::usage::StreamUsage,
    model::{gemini::tools, ModelRequest, ProjectedContent, Usage},
    Error, Result,
};

use super::super::{provider_event_error, CallRecorder, FinishReason, ModelEvent};

#[derive(Default)]
pub(super) struct ResponseState {
    response_id: Option<String>,
    text_open: bool,
    thinking_open: bool,
    finish: Option<FinishReason>,
    usage: StreamUsage,
    declared: HashSet<String>,
    choice: Option<tools::Choice>,
    call_ids: HashSet<String>,
    calls: Vec<(String, String, String)>,
    signatures: Map<String, Value>,
    tool_bytes: usize,
}

impl ResponseState {
    pub(super) fn new(request: &ModelRequest) -> Self {
        let mut call_ids = HashSet::new();
        for message in &request.history {
            if let ProjectedContent::Assistant { calls, .. } = &message.content {
                call_ids.extend(calls.iter().map(|call| call.call_id.clone()));
            }
        }
        Self {
            choice: tools::Choice::from_model(&request.model),
            declared: request
                .prompt
                .tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect(),
            call_ids,
            ..Self::default()
        }
    }

    fn function(&mut self, part: &Map<String, Value>) -> Result<()> {
        let invalid =
            || Error::Provider("Gemini returned an invalid or unsupported function call".into());
        let call = part["functionCall"].as_object().ok_or_else(invalid)?;
        if part
            .keys()
            .any(|key| !matches!(key.as_str(), "functionCall" | "thoughtSignature"))
            || call
                .keys()
                .any(|key| !matches!(key.as_str(), "name" | "id" | "args"))
            || self.calls.len() >= tools::MAX_CALLS
        {
            return Err(invalid());
        }
        let id = tools::chat_id(call.get("id")).ok_or_else(invalid)?;
        let name = call
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| self.declared.contains(*name))
            .ok_or_else(invalid)?;
        let args = call
            .get("args")
            .filter(|value| value.is_object())
            .ok_or_else(invalid)?
            .to_string();
        if !self.call_ids.insert(id.clone()) {
            return Err(invalid());
        }
        self.tool_bytes += args.len();
        if let Some(signature) = part.get("thoughtSignature") {
            if !tools::valid_signature(signature) {
                return Err(invalid());
            }
            self.tool_bytes += signature.as_str().unwrap_or_default().len();
            self.signatures.insert(id.to_owned(), signature.clone());
        } else if self.calls.is_empty() {
            return Err(invalid());
        }
        if self.tool_bytes > 1024 * 1024 {
            return Err(Error::Provider("Gemini function calls exceed 1 MiB".into()));
        }
        self.calls.push((id, name.into(), args));
        Ok(())
    }

    pub(super) async fn observe_metadata(
        &mut self,
        value: &Value,
        recorder: Option<&CallRecorder>,
    ) -> Result<()> {
        if !value.is_object() {
            return Err(Error::Provider("invalid Gemini response".into()));
        }
        if let Some(id) = value.get("responseId") {
            let id = id
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| Error::Provider("invalid Gemini response ID".into()))?;
            if let Some(previous) = &self.response_id {
                if previous != id {
                    return Err(Error::Provider(
                        "Gemini response ID changed mid-stream".into(),
                    ));
                }
            } else {
                self.response_id = Some(id.to_owned());
            }
        }
        if let Some(metadata) = value.get("usageMetadata").filter(|value| value.is_object()) {
            for name in [
                "promptTokenCount",
                "candidatesTokenCount",
                "thoughtsTokenCount",
                "totalTokenCount",
                "cachedContentTokenCount",
            ] {
                if metadata.get(name).is_some_and(|value| !value.is_u64()) {
                    return Err(Error::Provider(
                        "Gemini returned an invalid token count".into(),
                    ));
                }
            }
            self.usage
                .observe_gemini(
                    recorder,
                    gemini_usage(metadata),
                    metadata.get("candidatesTokenCount").and_then(Value::as_u64),
                )
                .await?;
        }
        Ok(())
    }

    pub(super) async fn observe(
        &mut self,
        value: &Value,
        recorder: Option<&CallRecorder>,
    ) -> Result<Vec<ModelEvent>> {
        self.observe_metadata(value, recorder).await?;
        if let Some(error) = provider_event_error("Gemini", None, value) {
            return Err(error);
        }
        let events = self.observe_content(value)?;
        if let Some(recorder) = recorder {
            recorder.observe_response_model(value).await;
        }
        Ok(events)
    }

    fn observe_content(&mut self, value: &Value) -> Result<Vec<ModelEvent>> {
        if let Some(reason) = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
        {
            if reason != "BLOCK_REASON_UNSPECIFIED" {
                return Err(Error::Provider("Gemini blocked the input prompt".into()));
            }
        }
        let Some(candidates) = value.get("candidates") else {
            return Ok(Vec::new());
        };
        let candidates = candidates
            .as_array()
            .ok_or_else(|| Error::Provider("invalid Gemini candidates".into()))?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        if candidates.len() != 1
            || candidates[0]
                .get("index")
                .is_some_and(|index| index.as_u64() != Some(0))
        {
            return Err(Error::Provider(
                "Gemini returned unsupported multiple candidates".into(),
            ));
        }
        let candidate = candidates[0]
            .as_object()
            .ok_or_else(|| Error::Provider("invalid Gemini candidate".into()))?;
        let mut events = Vec::new();
        if let Some(content) = candidate.get("content") {
            let parts = content_parts(content)?;
            if self.finish.is_some() && !parts.is_empty() {
                return Err(Error::Provider(
                    "Gemini returned content after its finish reason".into(),
                ));
            }
            for part in parts {
                let object = part
                    .as_object()
                    .ok_or_else(|| Error::Provider("invalid Gemini content part".into()))?;
                if object.contains_key("functionCall") {
                    self.function(object)?;
                    continue;
                }
                if !self.calls.is_empty()
                    || object
                        .keys()
                        .any(|key| !matches!(key.as_str(), "text" | "thought"))
                {
                    return Err(Error::Provider(
                        "Gemini returned unsupported signed or non-text content".into(),
                    ));
                }
                let text = part
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Provider("Gemini content is missing text".into()))?;
                let thought = match part.get("thought") {
                    None => false,
                    Some(Value::Bool(thought)) => *thought,
                    _ => return Err(Error::Provider("invalid Gemini thought flag".into())),
                };
                if text.is_empty() {
                    continue;
                }
                if thought {
                    if self.text_open {
                        self.text_open = false;
                        events.push(ModelEvent::TextEnd);
                    }
                    if !self.thinking_open {
                        self.thinking_open = true;
                        events.push(ModelEvent::ThinkingStart);
                    }
                    events.push(ModelEvent::ThinkingDelta(text.into()));
                } else {
                    if self.thinking_open {
                        self.thinking_open = false;
                        events.push(ModelEvent::ThinkingEnd);
                    }
                    if !self.text_open {
                        self.text_open = true;
                        events.push(ModelEvent::TextStart);
                    }
                    events.push(ModelEvent::TextDelta(text.into()));
                }
            }
        }
        if let Some(reason) = candidate.get("finishReason") {
            let reason = reason
                .as_str()
                .ok_or_else(|| Error::Provider("invalid Gemini finish reason".into()))?;
            let finish = match reason {
                "STOP" if !self.calls.is_empty() => FinishReason::ToolUse,
                "STOP" => FinishReason::Stop,
                "MAX_TOKENS" if self.calls.is_empty() => FinishReason::Length,
                "FINISH_REASON_UNSPECIFIED" => return Ok(events),
                _ => {
                    return Err(Error::Provider(
                        "Gemini did not complete generation successfully".into(),
                    ))
                }
            };
            if self.finish.is_some_and(|previous| previous != finish) {
                return Err(Error::Provider(
                    "Gemini returned conflicting finish reasons".into(),
                ));
            }
            self.finish = Some(finish);
        }
        Ok(events)
    }

    pub(super) fn finish(self) -> Result<Vec<ModelEvent>> {
        let finish = self
            .finish
            .ok_or_else(|| Error::Provider("Gemini stream ended without a finish reason".into()))?;
        let follows_choice = match &self.choice {
            Some(tools::Choice::Disabled) => self.calls.is_empty(),
            Some(tools::Choice::Required) => !self.calls.is_empty(),
            Some(tools::Choice::Function(expected)) => {
                !self.calls.is_empty() && self.calls.iter().all(|(_, name, _)| name == expected)
            }
            Some(tools::Choice::Auto) | None => true,
        };
        if finish != FinishReason::Length && !follows_choice {
            return Err(Error::Provider(
                "Gemini did not follow the requested function choice".into(),
            ));
        }
        let mut events = Vec::new();
        if self.text_open {
            events.push(ModelEvent::TextEnd);
        }
        if self.thinking_open {
            events.push(ModelEvent::ThinkingEnd);
        }
        if !self.calls.is_empty() {
            events.push(ModelEvent::ProviderReplayState(tools::replay(
                self.signatures,
            )));
            for (index, (call_id, name, delta)) in self.calls.into_iter().enumerate() {
                events.push(ModelEvent::ToolCallStart {
                    index,
                    call_id,
                    name,
                });
                events.push(ModelEvent::ToolCallArgumentsDelta { index, delta });
                events.push(ModelEvent::ToolCallEnd { index });
            }
        }
        if let Some(usage) = self.usage.snapshot() {
            events.push(ModelEvent::Usage(usage));
        }
        events.push(ModelEvent::Done(finish));
        Ok(events)
    }
}

fn content_parts(value: &Value) -> Result<&[Value]> {
    let content = value
        .as_object()
        .ok_or_else(|| Error::Provider("invalid Gemini content".into()))?;
    if content
        .keys()
        .any(|key| !matches!(key.as_str(), "role" | "parts"))
    {
        return Err(Error::Provider(
            "Gemini returned unsupported signed or non-text content".into(),
        ));
    }
    let parts = match content.get("parts") {
        None => &[][..],
        Some(parts) => parts
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| Error::Provider("invalid Gemini content parts".into()))?,
    };
    if content
        .get("role")
        .is_some_and(|role| !(role == "model" || role == "" && parts.is_empty()))
    {
        return Err(Error::Provider("invalid Gemini content role".into()));
    }
    Ok(parts)
}

pub(crate) fn gemini_usage(value: &Value) -> Usage {
    let candidates = value.get("candidatesTokenCount").and_then(Value::as_u64);
    let reasoning = value.get("thoughtsTokenCount").and_then(Value::as_u64);
    Usage {
        input_tokens: value.get("promptTokenCount").and_then(Value::as_u64),
        context_input_tokens: value.get("promptTokenCount").and_then(Value::as_u64),
        output_tokens: candidates.and_then(|output| output.checked_add(reasoning?)),
        total_tokens: value.get("totalTokenCount").and_then(Value::as_u64),
        cache_read_tokens: value.get("cachedContentTokenCount").and_then(Value::as_u64),
        reasoning_tokens: reasoning,
        ..Default::default()
    }
}
