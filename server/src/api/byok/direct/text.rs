use super::{Protocol, Value};

pub(super) fn first<'value>(
    protocol: Protocol,
    event: Option<&str>,
    value: &'value Value,
) -> Option<&'value str> {
    match protocol {
        Protocol::Chat => value["choices"].as_array()?.iter().find_map(|choice| {
            ["delta", "message"].into_iter().find_map(|field| {
                let message = &choice[field];
                if matches!(message["role"].as_str(), Some("tool" | "function")) {
                    return None;
                }
                non_blank(&message["content"]).or_else(|| blocks(message, "text"))
            })
        }),
        Protocol::Messages => block(&value["delta"], "text_delta")
            .or_else(|| block(&value["content_block"], "text"))
            .or_else(|| blocks(value, "text"))
            .or_else(|| blocks(&value["message"], "text")),
        Protocol::Responses => match value["type"].as_str().or(event) {
            Some("response.output_text.delta") => non_blank(&value["delta"]),
            Some("response.output_text.done") => non_blank(&value["text"]),
            Some("response.content_part.added" | "response.content_part.done") => {
                block(&value["part"], "output_text")
            }
            Some("response.output_item.added" | "response.output_item.done") => {
                output_message(&value["item"])
            }
            _ => {
                let response = value.get("response").unwrap_or(value);
                non_blank(&response["output_text"]).or_else(|| {
                    response["output"]
                        .as_array()?
                        .iter()
                        .find_map(output_message)
                })
            }
        },
    }
}

fn output_message(item: &Value) -> Option<&str> {
    if item["type"] != "message" || matches!(item["role"].as_str(), Some("tool" | "function")) {
        return None;
    }
    blocks(item, "output_text")
}

fn blocks<'value>(message: &'value Value, kind: &str) -> Option<&'value str> {
    message["content"]
        .as_array()?
        .iter()
        .find_map(|part| block(part, kind))
}

fn block<'value>(part: &'value Value, kind: &str) -> Option<&'value str> {
    if part["type"] != kind {
        return None;
    }
    non_blank(&part["text"])
}

fn non_blank(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim_start().is_empty())
}
