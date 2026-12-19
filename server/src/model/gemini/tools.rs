use std::collections::HashSet;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{
    model::{ModelRequest, ModelSpec, ProjectedContent, ProviderReplayState, Role},
    Error, Result,
};

pub(crate) const MAX_CALLS: usize = 128;
const CHAT_ONLY_PREFIX: &str = "call_byok_gemini_";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Choice {
    Auto,
    Required,
    Disabled,
    Function(String),
}

impl Choice {
    pub(crate) fn options(&self) -> Value {
        json!({"tool_choice":self})
    }

    pub(crate) fn from_model(model: &ModelSpec) -> Option<Self> {
        let choice = Self::deserialize(model.extra_params.get("tool_choice")?).ok()?;
        (model.extra_params == choice.options()).then_some(choice)
    }
}

pub(crate) fn chat_id(id: Option<&Value>) -> Option<String> {
    match id {
        None => Some(format!(
            "{CHAT_ONLY_PREFIX}{}",
            uuid::Uuid::new_v4().simple()
        )),
        Some(Value::String(id)) if valid_id(id) && !id.starts_with(CHAT_ONLY_PREFIX) => {
            Some(id.clone())
        }
        _ => None,
    }
}

pub(crate) fn native_id(id: &str) -> Option<&str> {
    (!id.starts_with(CHAT_ONLY_PREFIX)).then_some(id)
}

fn valid_id(id: &str) -> bool {
    match id.strip_prefix(CHAT_ONLY_PREFIX) {
        Some(suffix) => suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()),
        None => !id.is_empty() && id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_graphic()),
    }
}

pub(crate) fn valid_signature(value: &Value) -> bool {
    value.as_str().is_some_and(|signature| {
        !signature.is_empty()
            && signature.len() <= 1024 * 1024
            && STANDARD.decode(signature).is_ok()
    })
}

pub(crate) fn replay(signatures: Map<String, Value>) -> ProviderReplayState {
    ProviderReplayState {
        provider_kind: "gemini".into(),
        value: Value::Object(signatures),
    }
}

pub(crate) fn signatures(state: &ProviderReplayState) -> Option<&Map<String, Value>> {
    if state.provider_kind == "gemini" {
        state.value.as_object()
    } else {
        None
    }
}

pub(crate) fn validate(request: &ModelRequest) -> Result<Option<Choice>> {
    let mut names = HashSet::new();
    for tool in &request.prompt.tools {
        let name = tool.name.as_bytes();
        if name.is_empty()
            || name.len() > 64
            || !(name[0].is_ascii_alphabetic() || name[0] == b'_')
            || !name.iter().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':')
            })
            || !names.insert(tool.name.as_str())
            || tool
                .parameters
                .get("type")
                .is_none_or(|value| value != "object")
            || tool
                .parameters
                .get("properties")
                .is_some_and(|value| !value.is_object())
        {
            return Err(Error::Protocol(
                "Gemini requires unique function names and object parameter schemas".into(),
            ));
        }
    }
    let choice = Choice::from_model(&request.model);
    if (choice.is_some() && names.is_empty())
        || matches!(&choice, Some(Choice::Function(name)) if !names.contains(name.as_str()))
    {
        return Err(Error::Protocol(
            "Gemini function choice requires matching function declarations".into(),
        ));
    }
    let mut history = request.history.iter();
    let mut ids = HashSet::new();
    while let Some(message) = history.next() {
        let ProjectedContent::Assistant {
            calls,
            replay_state,
            thinking,
            ..
        } = &message.content
        else {
            if message.role == Role::Tool
                || matches!(message.content, ProjectedContent::ToolResult(_))
            {
                return Err(invalid_round());
            }
            continue;
        };
        if message.role != Role::Assistant || !thinking.is_empty() {
            return Err(invalid_round());
        }
        if calls.is_empty() && replay_state.is_none() {
            continue;
        }
        let signed = replay_state
            .as_ref()
            .and_then(signatures)
            .ok_or_else(invalid_round)?;
        if calls.is_empty() || calls.len() > MAX_CALLS || !signed.contains_key(&calls[0].call_id) {
            return Err(invalid_round());
        }
        let mut signature_count = 0;
        for (index, call) in calls.iter().enumerate() {
            if call.index != index
                || !valid_id(&call.call_id)
                || !ids.insert(&call.call_id)
                || !names.contains(call.name.as_str())
                || !call.arguments.is_object()
            {
                return Err(invalid_round());
            }
            if let Some(signature) = signed.get(&call.call_id) {
                if !valid_signature(signature) {
                    return Err(invalid_round());
                }
                signature_count += 1;
            }
            let message = history.next().ok_or_else(invalid_round)?;
            let ProjectedContent::ToolResult(result) = &message.content else {
                return Err(invalid_round());
            };
            if message.role != Role::Tool
                || result.call_id != call.call_id
                || result.name != call.name
                || result.image.is_some()
                || !result.provider_parts.is_empty()
            {
                return Err(invalid_round());
            }
        }
        if signature_count != signed.len() {
            return Err(invalid_round());
        }
    }
    Ok(choice)
}

fn invalid_round() -> Error {
    Error::Protocol("Gemini requires a signed first function call, unique IDs, and matching ordered text results".into())
}
