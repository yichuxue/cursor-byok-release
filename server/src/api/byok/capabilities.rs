use serde_json::{Map, Value};

use super::{
    projection,
    protocol::{self, ParsedRequest, Protocol},
};
use crate::{
    model::{gemini, gemini::tools::Choice, ProjectedContent, ProjectedMessage},
    Error, Result,
};

pub(super) async fn gemini(protocol: Protocol, body: &Value) -> Result<ParsedRequest> {
    let allowed = match protocol {
        Protocol::Chat => &[
            "model",
            "stream",
            "stream_options",
            "messages",
            "max_tokens",
            "max_completion_tokens",
            "response_format",
            "tools",
            "tool_choice",
        ][..],
        Protocol::Responses => &[
            "model",
            "stream",
            "instructions",
            "input",
            "max_output_tokens",
            "text",
            "tools",
        ][..],
        Protocol::Messages => &[
            "model",
            "stream",
            "system",
            "messages",
            "max_tokens",
            "tools",
        ][..],
    };
    fields(body, allowed)?;
    if body.get("stream").is_some_and(|value| !value.is_boolean()) {
        return Err(unsupported());
    }
    if body
        .get("stream_options")
        .is_some_and(|options| !projection::valid_chat_stream_options(body, options))
    {
        return Err(unsupported());
    }
    let json_object = requests_json_object(protocol, body)?;
    if let Some(tools) = body.get("tools") {
        for tool in tools.as_array().ok_or_else(unsupported)? {
            if json_object || !matches!(protocol, Protocol::Chat) || tool["type"] != "function" {
                return Err(unsupported());
            }
            fields(tool, &["type", "function"])?;
            let function = &tool["function"];
            fields(function, &["name", "description", "parameters"])?;
            if function
                .get("description")
                .is_some_and(|value| !value.is_string())
                || !function["parameters"].is_object()
            {
                return Err(unsupported());
            }
        }
    }
    for name in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
        if let Some(value) = body.get(name) {
            if !value
                .as_u64()
                .is_some_and(|tokens| tokens > 0 && tokens <= i32::MAX as u64)
            {
                return Err(unsupported());
            }
        }
    }
    if body.get("max_tokens").is_some() && body.get("max_completion_tokens").is_some() {
        return Err(unsupported());
    }
    let mut images = gemini::ImageBudget::default();
    let mut rounds = Vec::new();
    match protocol {
        Protocol::Chat | Protocol::Messages => {
            if let Some(system) = body.get("system") {
                content(protocol, system, Some("system"), &mut images)?;
            }
            let messages = body
                .get("messages")
                .and_then(Value::as_array)
                .ok_or_else(unsupported)?;
            for message in messages {
                let role = message
                    .get("role")
                    .and_then(Value::as_str)
                    .ok_or_else(unsupported)?;
                if matches!(protocol, Protocol::Chat) {
                    if role == "tool" {
                        fields(message, &["role", "tool_call_id", "content"])?;
                        if !message["content"].is_string() {
                            return Err(unsupported());
                        }
                        continue;
                    }
                    if role == "assistant" && message.get("tool_calls").is_some() {
                        fields(message, &["role", "content", "tool_calls"])?;
                        let calls = message["tool_calls"].as_array().ok_or_else(unsupported)?;
                        if !calls.is_empty() {
                            if !(message["content"].is_null() || message["content"].is_string()) {
                                return Err(unsupported());
                            }
                            rounds.push(chat_signatures(calls)?);
                            continue;
                        }
                    } else {
                        fields(message, &["role", "content"])?;
                    }
                } else {
                    fields(message, &["role", "content"])?;
                }
                if !matches!(role, "user" | "assistant")
                    && !(matches!(protocol, Protocol::Chat)
                        && matches!(role, "system" | "developer"))
                {
                    return Err(unsupported());
                }
                content(
                    protocol,
                    message.get("content").ok_or_else(unsupported)?,
                    Some(role),
                    &mut images,
                )?;
            }
        }
        Protocol::Responses => {
            if body
                .get("instructions")
                .is_some_and(|value| !value.is_string())
            {
                return Err(unsupported());
            }
            let input = body.get("input").ok_or_else(unsupported)?;
            if !input.is_string() {
                for message in input.as_array().ok_or_else(unsupported)? {
                    fields(message, &["type", "role", "content"])?;
                    if message.get("type").is_some_and(|kind| kind != "message")
                        || !message
                            .get("role")
                            .is_none_or(|role| role == "user" || role == "assistant")
                    {
                        return Err(unsupported());
                    }
                    content(
                        protocol,
                        message.get("content").ok_or_else(unsupported)?,
                        message.get("role").and_then(Value::as_str),
                        &mut images,
                    )?;
                }
            }
        }
    }
    let mut parsed = protocol::parse(protocol, body)?;
    if let Some(choice) = body.get("tool_choice") {
        if json_object {
            return Err(unsupported());
        }
        parsed.request.model.extra_params = chat_choice(choice)?.options();
    } else if json_object {
        parsed.request.model.extra_params = gemini::json_object_options();
    }
    restore_chat_rounds(&mut parsed.request.history, rounds)?;
    gemini::tools::validate(&parsed.request)?;
    parsed.request = gemini::validate_images(parsed.request).await?;
    Ok(parsed)
}

fn restore_chat_rounds(
    mut history: &mut [ProjectedMessage],
    rounds: Vec<Map<String, Value>>,
) -> Result<()> {
    let mut rounds = rounds.into_iter();
    while let Some((message, tail)) = history.split_first_mut() {
        history = tail;
        let ProjectedContent::Assistant {
            calls,
            replay_state,
            ..
        } = &mut message.content
        else {
            continue;
        };
        if calls.is_empty() {
            continue;
        }
        *replay_state = Some(gemini::tools::replay(
            rounds.next().ok_or_else(unsupported)?,
        ));
        let (results, tail) = history
            .split_at_mut_checked(calls.len())
            .ok_or_else(unsupported)?;
        history = tail;
        for (index, call) in calls.iter().enumerate() {
            let remaining = &mut results[index..];
            let offset = remaining
                .iter()
                .position(|message| match &message.content {
                    ProjectedContent::ToolResult(result) => result.call_id == call.call_id,
                    _ => false,
                })
                .ok_or_else(unsupported)?;
            remaining.swap(0, offset);
        }
    }
    Ok(())
}

fn chat_choice(value: &Value) -> Result<Choice> {
    match value.as_str() {
        Some("auto") => Ok(Choice::Auto),
        Some("required") => Ok(Choice::Required),
        Some("none") => Ok(Choice::Disabled),
        None if value["type"] == "function" => {
            fields(value, &["type", "function"])?;
            let function = &value["function"];
            fields(function, &["name"])?;
            let name = function["name"].as_str().ok_or_else(unsupported)?;
            Ok(Choice::Function(name.into()))
        }
        _ => Err(unsupported()),
    }
}

fn requests_json_object(protocol: Protocol, body: &Value) -> Result<bool> {
    let format = match protocol {
        Protocol::Chat => body.get("response_format"),
        Protocol::Responses => {
            let Some(text) = body.get("text") else {
                return Ok(false);
            };
            fields(text, &["format"])?;
            Some(&text["format"])
        }
        Protocol::Messages => None,
    };
    let Some(format) = format else {
        return Ok(false);
    };
    fields(format, &["type"])?;
    match format["type"].as_str() {
        Some("text") => Ok(false),
        Some("json_object") => Ok(true),
        _ => Err(unsupported()),
    }
}

fn chat_signatures(calls: &[Value]) -> Result<Map<String, Value>> {
    if calls.len() > gemini::tools::MAX_CALLS {
        return Err(unsupported());
    }
    let mut signatures = Map::new();
    for call in calls {
        fields(call, &["id", "type", "function", "extra_content"])?;
        if call["type"] != "function" {
            return Err(unsupported());
        }
        fields(&call["function"], &["name", "arguments"])?;
        if let Some(extra) = call.get("extra_content") {
            fields(extra, &["google"])?;
            fields(&extra["google"], &["thought_signature"])?;
            let id = call["id"].as_str().ok_or_else(unsupported)?;
            signatures.insert(id.to_owned(), extra["google"]["thought_signature"].clone());
        }
    }
    Ok(signatures)
}

fn fields(value: &Value, allowed: &[&str]) -> Result<()> {
    let object = value.as_object().ok_or_else(unsupported)?;
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(unsupported());
    }
    Ok(())
}

fn content(
    protocol: Protocol,
    value: &Value,
    role: Option<&str>,
    images: &mut gemini::ImageBudget,
) -> Result<()> {
    if value.is_string() {
        return Ok(());
    }
    let parts = value.as_array().ok_or_else(unsupported)?;
    let single =
        role == Some("system") || (matches!(protocol, Protocol::Chat) && role != Some("user"));
    if parts.is_empty() || (single && parts.len() > 1) {
        return Err(unsupported());
    }
    for part in parts {
        let kind = part
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(unsupported)?;
        if kind == "text"
            || (matches!(protocol, Protocol::Responses)
                && matches!(kind, "input_text" | "output_text"))
        {
            fields(part, &["type", "text"])?;
            if !part.get("text").is_some_and(Value::is_string) {
                return Err(unsupported());
            }
        } else if role == Some("user") {
            images.reserve_base64(image_data(protocol, kind, part)?)?;
        } else {
            return Err(unsupported());
        }
    }
    Ok(())
}

fn image_data<'a>(protocol: Protocol, kind: &str, part: &'a Value) -> Result<&'a str> {
    let url = match (protocol, kind) {
        (Protocol::Chat, "image_url") => {
            fields(part, &["type", "image_url"])?;
            let image = part.get("image_url").ok_or_else(unsupported)?;
            fields(image, &["url"])?;
            image.get("url")
        }
        (Protocol::Responses, "input_image") => {
            fields(part, &["type", "image_url"])?;
            part.get("image_url")
        }
        (Protocol::Messages, "image") => {
            fields(part, &["type", "source"])?;
            let source = part.get("source").ok_or_else(unsupported)?;
            fields(source, &["type", "media_type", "data"])?;
            if source.get("type").is_none_or(|kind| kind != "base64")
                || !source.get("media_type").is_some_and(Value::is_string)
            {
                return Err(unsupported());
            }
            return source
                .get("data")
                .and_then(Value::as_str)
                .filter(|data| !data.starts_with("data:"))
                .ok_or_else(unsupported);
        }
        _ => return Err(unsupported()),
    };
    let (_, encoded) =
        protocol::image_data_url(url.and_then(Value::as_str).ok_or_else(unsupported)?)?;
    Ok(encoded)
}

fn unsupported() -> Error {
    Error::Protocol("Gemini conversion does not support this request field, parameter, tool, signature, or content type".into())
}
