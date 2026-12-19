use serde_json::Value;

use crate::{model::ProviderType, Error, Result};

#[derive(Default)]
pub(crate) struct OutputRejection(Option<&'static str>);

impl OutputRejection {
    pub(super) fn observe_chat_conversion(&mut self, event: &str, value: &Value) -> bool {
        if self.observe(ProviderType::OpenAiChat, Some(event), value) {
            return true;
        }
        let Some(choices) = value["choices"].as_array() else {
            return false;
        };
        if choices.iter().any(|choice| {
            unsupported_chat_output(&choice["delta"]) || unsupported_chat_output(&choice["message"])
        }) {
            self.0 = Some("OpenAI Chat returned unsupported media or structured content");
        } else if choices.len() > 1
            || choices
                .first()
                .and_then(|choice| choice.get("index"))
                .is_some_and(|index| index != 0)
        {
            self.0 = Some("OpenAI Chat returned multiple choices");
        }
        self.0.is_some()
    }

    pub(crate) fn observe(
        &mut self,
        protocol: ProviderType,
        event: Option<&str>,
        value: &Value,
    ) -> bool {
        self.0 = self.0.or_else(|| rejection(protocol, event, value));
        self.0.is_some()
    }

    pub(crate) fn check(&self) -> Result<()> {
        match self.0 {
            Some(message) => Err(Error::Provider(message.into())),
            None => Ok(()),
        }
    }
}

fn unsupported_chat_output(output: &Value) -> bool {
    let Some(fields) = output.as_object() else {
        return false;
    };
    fields.iter().any(|(name, value)| {
        let unsupported = match name.as_str() {
            "content" => !value.is_string(),
            "image" | "images" | "image_url" | "audio" | "video" | "file" | "files"
            | "attachments" => true,
            _ => false,
        };
        unsupported
            && match value {
                Value::Null => false,
                Value::String(text) => !text.is_empty(),
                Value::Array(items) => !items.is_empty(),
                Value::Object(fields) => !fields.is_empty(),
                Value::Bool(_) | Value::Number(_) => true,
            }
    })
}

fn rejection(protocol: ProviderType, event: Option<&str>, value: &Value) -> Option<&'static str> {
    match protocol {
        ProviderType::OpenAiChat => {
            let choices = value["choices"].as_array()?;
            if choices
                .iter()
                .any(|choice| choice["finish_reason"] == "error" || !choice["error"].is_null())
            {
                return Some("OpenAI Chat returned a choice error");
            }
            if choices
                .iter()
                .any(|choice| choice["finish_reason"] == "content_filter")
            {
                return Some("OpenAI Chat output was filtered");
            }
            choices
                .iter()
                .any(|choice| {
                    ["delta", "message"].into_iter().any(|field| {
                        choice[field]["refusal"]
                            .as_str()
                            .is_some_and(|text| !text.is_empty())
                    })
                })
                .then_some("OpenAI Chat refused the request")
        }
        ProviderType::OpenAiResponses => {
            let responses = [value, &value["response"]];
            if responses
                .iter()
                .any(|response| response["incomplete_details"]["reason"] == "content_filter")
            {
                return Some("OpenAI Responses output was filtered");
            }
            let refused = [value["type"].as_str(), event].into_iter().any(|kind| {
                matches!(
                    kind,
                    Some("response.refusal.delta" | "response.refusal.done")
                )
            }) || value["part"]["type"] == "refusal"
                || refused_item(&value["item"])
                || responses.iter().any(|response| {
                    response["output"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(refused_item))
                });
            refused.then_some("OpenAI Responses refused the request")
        }
        ProviderType::Anthropic => match value["delta"]["stop_reason"]
            .as_str()
            .or_else(|| value["stop_reason"].as_str())
        {
            Some("refusal") => Some("Anthropic refused the request"),
            Some("pause_turn") => Some("Anthropic paused the turn before completion"),
            _ => None,
        },
        ProviderType::Gemini => None,
    }
}

fn refused_item(item: &Value) -> bool {
    item["content"]
        .as_array()
        .is_some_and(|parts| parts.iter().any(|part| part["type"] == "refusal"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat_null_and_empty_fields_are_not_refusals() {
        let mut rejection = OutputRejection::default();
        for refusal in [Value::Null, json!("")] {
            let value = json!({"choices":[{"delta":{"refusal": refusal}}]});
            assert!(!rejection.observe(ProviderType::OpenAiChat, None, &value));
        }
        rejection.check().unwrap();
    }

    #[test]
    fn choice_errors_override_stop_without_exposing_the_message() {
        let protocol = ProviderType::OpenAiChat;
        for failed in [
            json!({"finish_reason":"error"}),
            json!({"error":{"message":"private reason"}}),
        ] {
            let mut rejection = OutputRejection::default();
            let success = json!({"finish_reason":"stop", "error":null});
            assert!(!rejection.observe(protocol, None, &json!({"choices":[success]})));
            assert!(rejection.observe(protocol, None, &json!({"choices":[success,failed]})));
            assert!(rejection.observe(protocol, None, &json!({"choices":[success]})));
            assert!(!rejection
                .check()
                .unwrap_err()
                .to_string()
                .contains("private"));
        }
    }

    #[test]
    fn responses_check_filter_and_refusal_in_both_envelope_and_payload() {
        let protocol = ProviderType::OpenAiResponses;
        let success = json!({"status":"completed","output":[{"content":[{"type":"output_text"}]}]});
        assert!(rejection(protocol, None, &json!({"response":success})).is_none());
        for mut value in [
            json!({"incomplete_details":{"reason":"content_filter"}}),
            json!({"output":[{"content":[{"type":"refusal"}]}]}),
        ] {
            assert!(rejection(protocol, None, &json!({"response":value})).is_some());
            value["response"] = success.clone();
            assert!(rejection(protocol, None, &value).is_some());
        }
    }

    #[test]
    fn later_events_cannot_turn_a_refusal_into_a_success() {
        let mut rejection = OutputRejection::default();
        let protocol = ProviderType::OpenAiResponses;
        assert!(rejection.observe(protocol, Some("response.refusal.done"), &Value::Null));
        assert!(rejection.observe(protocol, Some("response.completed"), &Value::Null));
        assert!(rejection.check().is_err());
    }
}
