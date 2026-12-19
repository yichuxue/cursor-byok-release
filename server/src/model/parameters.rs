use serde::Deserialize;
use serde_json::Value;

use super::{ModelConfig, ModelLatency, ModelSpec, ModelType, ProviderType};
use crate::{Error, Result};

pub(crate) const OUTPUT_LIMIT_FIELDS: &[&str] =
    &["max_tokens", "max_completion_tokens", "max_output_tokens"];

pub(crate) const RECORDED_EFFORTS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

impl ModelConfig {
    pub(crate) fn validate_isolated_options(&self) -> Result<()> {
        let protocol = self.provider_type();
        let options = self
            .extra_params()
            .as_object()
            .ok_or_else(|| Error::Config("model extra params must be an object".into()))?;
        for (name, value) in options {
            match (protocol, name.as_str()) {
                (_, field) if protocol.accepts_output_limit(field) => {}
                (_, "temperature" | "top_p") if value.is_number() => {}
                (ProviderType::OpenAiChat, "n") if value.as_u64() == Some(1) => {}
                (ProviderType::OpenAiChat | ProviderType::OpenAiResponses, "store")
                    if value == false => {}
                _ => {
                    return Err(Error::Config(
                        "unsupported model options for an isolated call".into(),
                    ))
                }
            }
        }
        Ok(())
    }

    pub(crate) fn configured_output_limit(&self) -> Result<Option<u64>> {
        let mut limit = self.max_output_tokens();
        let options = self
            .extra_params()
            .as_object()
            .ok_or_else(|| Error::Config("model extra params must be an object".into()))?;
        for &field in OUTPUT_LIMIT_FIELDS {
            if let Some(value) = options.get(field) {
                if !self.provider_type().accepts_output_limit(field) {
                    return Err(Error::Config(
                        "output limit does not match the model protocol".into(),
                    ));
                }
                let value = value
                    .as_u64()
                    .filter(|tokens| (1..=i32::MAX as u64).contains(tokens))
                    .ok_or_else(|| Error::Config("invalid model output limit".into()))?;
                limit = Some(limit.unwrap_or(value).min(value));
            }
        }
        Ok(limit)
    }

    pub(crate) fn default_request_model(&self) -> Result<ModelSpec> {
        let mut model = ModelSpec::new(&self.model_hash);
        self.configure(&mut model);
        model.max_output_tokens = self.configured_output_limit()?;
        Ok(model)
    }

    pub(crate) fn filter_overrides(&self, model: &mut ModelSpec) {
        let Some(extra) = model.extra_params.as_object_mut() else {
            return;
        };
        let provider = self.provider_type();
        if model.max_output_tokens.is_some() {
            let use_max_tokens = provider == ProviderType::OpenAiChat
                && self.extra_params().get("max_tokens").is_some()
                && self.extra_params().get("max_completion_tokens").is_none();
            for &field in OUTPUT_LIMIT_FIELDS {
                if field != "max_tokens" || !use_max_tokens {
                    extra.remove(field);
                }
            }
        }
        if self.model_type == ModelType::OpenAi
            && (model.latency == ModelLatency::Fast
                || (model.latency == ModelLatency::FastDisabled
                    && is_fast_tier(extra.get("service_tier"))))
        {
            extra.remove("service_tier");
        }
        if self.model_type == ModelType::Anthropic
            && model.latency == ModelLatency::FastDisabled
            && extra.get("speed").is_some_and(|value| value == "fast")
        {
            extra.remove("speed");
        }
        let disabled = model.reasoning.suppress_default;
        let effort = model.reasoning.effort.as_deref();
        let nested = match provider {
            ProviderType::Anthropic => {
                if disabled
                    || (model.reasoning.enabled
                        && extra
                            .get("thinking")
                            .is_some_and(|value| value["type"] == "disabled"))
                {
                    extra.remove("thinking");
                }
                "output_config"
            }
            ProviderType::OpenAiChat => {
                if disabled || effort.is_some() {
                    extra.remove("reasoning_effort");
                }
                return;
            }
            ProviderType::OpenAiResponses if disabled => {
                extra.remove("reasoning");
                return;
            }
            ProviderType::OpenAiResponses => "reasoning",
            ProviderType::Gemini => return,
        };
        let Some(options) = extra.get_mut(nested).and_then(Value::as_object_mut) else {
            return;
        };
        if disabled {
            options.remove("effort");
            if options.is_empty() {
                extra.remove(nested);
            }
        } else if let Some(effort) = effort {
            options.insert("effort".into(), effort.into());
        } else if let Some(configured) = self.configured_effort() {
            options.entry("effort").or_insert_with(|| configured.into());
        }
    }
}

fn is_fast_tier(value: Option<&Value>) -> bool {
    matches!(value.and_then(Value::as_str), Some("fast" | "priority"))
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RecordedParameters {
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) fast: bool,
    pub(crate) max_output_tokens: Option<i64>,
}

fn present<'de, Input: serde::Deserializer<'de>>(
    input: Input,
) -> std::result::Result<Option<Value>, Input::Error> {
    Value::deserialize(input).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ParameterFields {
    reasoning_effort: Value,
    reasoning: Value,
    output_config: Value,
    service_tier: Value,
    speed: Value,
    #[serde(deserialize_with = "present")]
    max_tokens: Option<Value>,
    #[serde(deserialize_with = "present")]
    max_completion_tokens: Option<Value>,
    max_output_tokens: Value,
    #[serde(rename = "generationConfig")]
    generation_config: Value,
}

impl ProviderType {
    pub(crate) fn accepts_output_limit(self, field: &str) -> bool {
        matches!(
            (self, field),
            (Self::OpenAiChat, "max_tokens" | "max_completion_tokens")
                | (Self::OpenAiResponses, "max_output_tokens")
                | (Self::Anthropic, "max_tokens")
        )
    }

    pub(crate) fn recorded_parameters(self, body: &Value) -> RecordedParameters {
        if !body.is_object() {
            return RecordedParameters::default();
        }
        self.parameters(ParameterFields::deserialize(body).ok())
    }

    fn parameters(self, fields: Option<ParameterFields>) -> RecordedParameters {
        let Some(fields) = fields else {
            return RecordedParameters::default();
        };
        let effort = match self {
            Self::Anthropic => fields.output_config["effort"].as_str(),
            Self::OpenAiChat => fields.reasoning_effort.as_str(),
            Self::OpenAiResponses => fields.reasoning["effort"].as_str(),
            Self::Gemini => None,
        };
        let fast = match self {
            Self::OpenAiChat | Self::OpenAiResponses => is_fast_tier(Some(&fields.service_tier)),
            Self::Anthropic => fields.speed == "fast",
            Self::Gemini => false,
        };
        let output = match self {
            Self::OpenAiChat => match (&fields.max_tokens, &fields.max_completion_tokens) {
                (Some(value), None) | (None, Some(value)) => Some(value),
                _ => None,
            },
            Self::OpenAiResponses => Some(&fields.max_output_tokens),
            Self::Anthropic => fields.max_tokens.as_ref(),
            Self::Gemini => fields.generation_config.get("maxOutputTokens"),
        };
        RecordedParameters {
            reasoning_effort: effort
                .filter(|name| RECORDED_EFFORTS.contains(name))
                .map(str::to_owned),
            fast,
            max_output_tokens: output
                .and_then(Value::as_i64)
                .filter(|tokens| (1..=i64::from(i32::MAX)).contains(tokens)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn output_limits_come_from_the_declared_wire_protocol_only() {
        let body = json!({
            "max_tokens": 23,
            "max_output_tokens": 31,
            "generationConfig": {"maxOutputTokens": 47},
            "messages": [{"max_tokens": 101}]
        });
        for (protocol, expected) in [
            (ProviderType::OpenAiChat, Some(23)),
            (ProviderType::OpenAiResponses, Some(31)),
            (ProviderType::Anthropic, Some(23)),
            (ProviderType::Gemini, Some(47)),
        ] {
            let projected = protocol.recorded_parameters(&body);
            assert_eq!(projected.max_output_tokens, expected);
        }
    }

    #[test]
    fn invalid_or_ambiguous_limits_stay_unknown_without_hiding_other_metadata() {
        let protocol = ProviderType::OpenAiChat;
        for (mut body, expected) in [
            (json!({"max_completion_tokens": 1}), Some(1)),
            (json!({"max_tokens": i32::MAX}), Some(i64::from(i32::MAX))),
            (json!({"max_tokens": 0}), None),
            (json!({"max_tokens": i64::from(i32::MAX) + 1}), None),
            (json!({"max_tokens": -1}), None),
            (json!({"max_tokens": "4096"}), None),
            (json!({"max_tokens": 4.5}), None),
            (
                json!({"max_tokens": 1, "max_completion_tokens": null}),
                None,
            ),
            (json!({"max_tokens": 2, "max_completion_tokens": 2}), None),
            (json!({"max_output_tokens": 8}), None),
            (json!({"metadata": {"max_tokens": 42}}), None),
        ] {
            body["service_tier"] = json!("priority");
            let projected = protocol.recorded_parameters(&body);
            assert_eq!(projected.max_output_tokens, expected);
            assert!(projected.fast);
        }
    }

    #[test]
    fn metadata_uses_only_the_target_protocol_and_known_effort_names() {
        let body = json!({
            "reasoning_effort": "medium",
            "reasoning": { "effort": "unrelated-input" },
            "output_config": { "effort": "high" },
            "service_tier": "priority"
        });
        for (provider, expected, fast) in [
            (ProviderType::Anthropic, Some("high"), false),
            (ProviderType::OpenAiChat, Some("medium"), true),
            (ProviderType::OpenAiResponses, None, true),
            (ProviderType::Gemini, None, false),
        ] {
            let recorded = provider.recorded_parameters(&body);
            assert_eq!(recorded.reasoning_effort.as_deref(), expected);
            assert_eq!(recorded.fast, fast);
        }
    }

    #[test]
    fn positional_arrays_are_not_request_options() {
        let body = json!(["high", {"effort":"low"}, {"effort":"max"}, "priority", "fast"]);
        for protocol in [
            ProviderType::OpenAiChat,
            ProviderType::OpenAiResponses,
            ProviderType::Anthropic,
        ] {
            let recorded = protocol.recorded_parameters(&body);
            assert!(recorded.reasoning_effort.is_none());
            assert!(!recorded.fast);
        }
    }

    #[test]
    fn unrelated_or_invalid_options_do_not_hide_independent_fields() {
        let body = json!({
            "reasoning": false,
            "reasoning_effort": "minimal",
            "output_config": {"effort": []},
            "speed": "fast",
            "service_tier": "fast"
        });
        for protocol in [
            ProviderType::OpenAiChat,
            ProviderType::OpenAiResponses,
            ProviderType::Anthropic,
        ] {
            let recorded = protocol.recorded_parameters(&body);
            assert_eq!(
                recorded.reasoning_effort.as_deref(),
                (protocol == ProviderType::OpenAiChat).then_some("minimal")
            );
            assert!(recorded.fast);
        }
    }
}
