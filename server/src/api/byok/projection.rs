use serde_json::{json, Value};

use super::protocol::{self, ParsedRequest, Protocol};
use crate::{Error, Result};

pub(super) fn valid_chat_stream_options(body: &Value, options: &Value) -> bool {
    body["stream"] == true && options == &json!({"include_usage":true})
}

pub(super) fn parse(protocol: Protocol, body: &Value) -> Result<ParsedRequest> {
    let fields = body.as_object().ok_or_else(|| unsupported("request"))?;
    for (field, value) in fields {
        match (protocol, field.as_str()) {
            (_, "model") => {}
            (_, "tools") => {
                for tool in array(value, "tools")? {
                    function(protocol, tool)?;
                }
            }
            (Protocol::Messages, "system") => text(value)?,
            (Protocol::Responses, "input") if value.is_string() => {}
            (Protocol::Chat | Protocol::Messages, "messages") | (Protocol::Responses, "input") => {
                for item in array(value, "messages")? {
                    message(protocol, item)?;
                }
            }
            (_, "stream") if value.is_boolean() => {}
            (Protocol::Responses, "instructions") if value.is_string() => {}
            (Protocol::Chat | Protocol::Messages, "max_tokens")
            | (Protocol::Chat, "max_completion_tokens")
            | (Protocol::Responses, "max_output_tokens")
                if value.as_u64().is_some_and(|tokens| tokens > 0) => {}
            (Protocol::Chat, "n") if value == 1 => {}
            (Protocol::Chat, "stream_options") if valid_chat_stream_options(body, value) => {}
            (Protocol::Chat, "response_format") if value == &json!({"type":"text"}) => {}
            (Protocol::Responses, "text") if value == &json!({"format":{"type":"text"}}) => {}
            (_, name) => return Err(unsupported(option_name(name))),
        }
    }
    if fields.contains_key("max_completion_tokens") && fields.contains_key("max_tokens") {
        return Err(unsupported("max_tokens with max_completion_tokens"));
    }
    protocol::parse(protocol, body)
}

fn array<'value>(value: &'value Value, field: &str) -> Result<&'value [Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| unsupported(field))
}

fn only(value: &Value, fields: &[&str], context: &str) -> Result<()> {
    let object = value.as_object().ok_or_else(|| unsupported(context))?;
    if object.keys().any(|key| !fields.contains(&key.as_str())) {
        return Err(unsupported(context));
    }
    Ok(())
}

fn function(protocol: Protocol, tool: &Value) -> Result<()> {
    let (function, schema) = match protocol {
        Protocol::Chat if tool["type"] == "function" => {
            only(tool, &["type", "function"], "tools")?;
            (&tool["function"], "parameters")
        }
        Protocol::Responses if tool["type"] == "function" => (tool, "parameters"),
        Protocol::Messages if tool.get("type").is_none_or(|kind| kind == "custom") => {
            (tool, "input_schema")
        }
        _ => return Err(unsupported("tools.type")),
    };
    if function.get("strict").is_some_and(|strict| strict != false) {
        return Err(unsupported("tools.strict"));
    }
    let fields = ["type", "name", "description", "strict", schema];
    let offset = usize::from(matches!(protocol, Protocol::Chat));
    only(function, &fields[offset..], "tools")?;
    if function.get(schema).is_some_and(|value| !value.is_object())
        || function
            .get("description")
            .is_some_and(|value| !value.is_string())
    {
        return Err(unsupported("tools"));
    }
    Ok(())
}

fn message(protocol: Protocol, item: &Value) -> Result<()> {
    let role = item["role"].as_str();
    match protocol {
        Protocol::Chat => match role {
            Some("tool") => {
                only(item, &["role", "content", "tool_call_id", "name"], "tool")?;
                return text(&item["content"]);
            }
            Some("assistant") => return chat_assistant(item),
            Some("user" | "system" | "developer") => only(item, &["role", "content"], "message")?,
            _ => return Err(unsupported("role")),
        },
        Protocol::Responses => {
            if item
                .get("status")
                .is_some_and(|status| status != "completed")
            {
                return Err(unsupported("input.status"));
            }
            let kind = item
                .get("type")
                .map(|kind| kind.as_str().unwrap_or_default());
            match kind {
                Some("function_call") => {
                    return only(
                        item,
                        &["type", "id", "call_id", "name", "arguments", "status"],
                        "function_call",
                    );
                }
                Some("function_call_output") => {
                    only(
                        item,
                        &["type", "id", "call_id", "output", "status"],
                        "function_call_output",
                    )?;
                    return text(&item["output"]);
                }
                Some("message") | None => only(
                    item,
                    &["type", "role", "content", "id", "status"],
                    "input message",
                )?,
                _ => return Err(unsupported("input.type")),
            }
            if item.get("role").is_some() && !matches!(role, Some("assistant" | "user")) {
                return Err(unsupported("role"));
            }
        }
        Protocol::Messages => {
            only(item, &["role", "content"], "message")?;
            if !matches!(role, Some("assistant" | "user")) {
                return Err(unsupported("role"));
            }
        }
    }
    content(protocol, role, &item["content"])
}

fn chat_assistant(item: &Value) -> Result<()> {
    only(item, &["role", "content", "tool_calls"], "assistant fields")?;
    if let Some(calls) = item.get("tool_calls") {
        let calls = array(calls, "tool_calls")?;
        for call in calls {
            only(call, &["type", "id", "function"], "tool_calls")?;
            if call["type"] != "function" {
                return Err(unsupported("tool_calls.type"));
            }
            only(&call["function"], &["name", "arguments"], "tool function")?;
        }
        if !calls.is_empty() && item["content"].is_null() {
            return Ok(());
        }
    }
    text(&item["content"])
}

fn content(protocol: Protocol, role: Option<&str>, content: &Value) -> Result<()> {
    if content.is_string() {
        return Ok(());
    }
    for part in array(content, "content")? {
        match (protocol, role, part["type"].as_str()) {
            (Protocol::Messages, Some("assistant"), Some("tool_use")) => {
                only(part, &["type", "id", "name", "input"], "tool_use")?;
            }
            (Protocol::Messages, Some("user"), Some("tool_result")) => {
                only(
                    part,
                    &["type", "tool_use_id", "content", "is_error"],
                    "tool_result",
                )?;
                if part.get("is_error").is_some_and(|value| value != false) {
                    return Err(unsupported("tool_result.is_error"));
                }
                text(&part["content"])?;
            }
            (Protocol::Chat, Some("user"), Some("image_url")) => {
                only(part, &["type", "image_url"], "image_url")?;
                only(&part["image_url"], &["url", "detail"], "image_url")?;
                image_url(&part["image_url"], "url")?;
            }
            (Protocol::Responses, Some("user") | None, Some("input_image")) => {
                only(part, &["type", "image_url", "detail"], "input_image")?;
                image_url(part, "image_url")?;
            }
            (Protocol::Messages, Some("user"), Some("image")) => {
                only(part, &["type", "source"], "image")?;
                let source = &part["source"];
                only(source, &["type", "media_type", "data"], "image.source")?;
                if source["type"] != "base64"
                    || !source["media_type"].is_string()
                    || source["data"]
                        .as_str()
                        .is_none_or(|data| data.starts_with("data:"))
                {
                    return Err(unsupported("image.source"));
                }
            }
            _ => text_part(part)?,
        }
    }
    Ok(())
}

fn image_url(image: &Value, field: &str) -> Result<()> {
    if !image[field].is_string() {
        return Err(unsupported("image URL"));
    }
    if image.get("detail").is_some_and(|detail| detail != "auto") {
        return Err(unsupported("image detail"));
    }
    Ok(())
}

fn text(value: &Value) -> Result<()> {
    if !value.is_string() {
        for part in array(value, "text content")? {
            text_part(part)?;
        }
    }
    Ok(())
}

fn text_part(part: &Value) -> Result<()> {
    only(part, &["type", "text", "annotations"], "content block")?;
    if !matches!(
        part["type"].as_str(),
        Some("text" | "input_text" | "output_text")
    ) || !part["text"].is_string()
        || part
            .get("annotations")
            .is_some_and(|annotations| !annotations.as_array().is_some_and(Vec::is_empty))
    {
        return Err(unsupported("non-text content or annotations"));
    }
    Ok(())
}

fn option_name(name: &str) -> &'static str {
    const KNOWN: &[&str] = &[
        "tool_choice",
        "parallel_tool_calls",
        "function_call",
        "functions",
        "response_format",
        "text",
        "output_config",
        "output_format",
        "reasoning",
        "reasoning_effort",
        "thinking",
        "service_tier",
        "temperature",
        "top_p",
        "top_k",
        "n",
        "stop",
        "stop_sequences",
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
        "stream",
        "stream_options",
        "instructions",
        "store",
        "previous_response_id",
        "include",
        "metadata",
        "cache_control",
        "conversation",
        "truncation",
    ];
    KNOWN
        .iter()
        .copied()
        .find(|field| *field == name)
        .unwrap_or("unknown request field")
}

fn unsupported(field: &str) -> Error {
    Error::Protocol(format!(
        "cross-protocol conversion cannot preserve {field}; use a matching protocol or remove this option"
    ))
}
