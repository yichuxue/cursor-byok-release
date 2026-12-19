//! Projects client-owned model calls into the provider-independent request.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{Map, Value};

use crate::cursor::model_options::Options;
use crate::{
    cursor::protocol::{
        json::{prost_json, prost_struct},
        proto::inference as pb,
    },
    model::{
        ContentPart, ModelRequest, ModelSpec, ModelSummary, ProjectedContent, ProjectedMessage,
        PromptSpec, ProviderReplayState, Role, ToolCallContent, ToolDefinition, ToolResultContent,
    },
    Error, Result,
};

pub(super) fn project(
    input: &pb::InferenceStreamRequest,
    model_id: &str,
    defaults: Options,
    task_catalog: &str,
) -> Result<ModelRequest> {
    let mut model = ModelSpec::new(model_id);
    if let Some(config) = &input.model_config {
        if let Some(tokens) = config.max_tokens {
            if tokens <= 0 {
                return Err(Error::Protocol(
                    "RunInference max_tokens must be positive".into(),
                ));
            }
            model.max_output_tokens = Some(tokens as u64);
        }
        let mut extra = Map::new();
        if let Some(value) = config.temperature {
            extra.insert("temperature".into(), Value::from(value));
        }
        if let Some(value) = config.top_p {
            extra.insert("top_p".into(), Value::from(value));
        }
        if !config.stop_sequences.is_empty() {
            extra.insert("stop".into(), Value::from(config.stop_sequences.clone()));
        }
        model.extra_params = Value::Object(extra);
    }
    defaults.apply(input.requested_model.as_ref(), &mut model)?;

    let tools = input
        .tools
        .iter()
        .map(|tool| {
            let parameters = tool
                .parameters
                .as_ref()
                .map(prost_struct)
                .unwrap_or_else(|| serde_json::json!({}));
            ToolDefinition {
                name: tool.name.clone(),
                description: if is_task_tool(&tool.name) {
                    format!("{}{task_catalog}", tool.description)
                } else {
                    tool.description.clone()
                },
                parameters: parameters.get("jsonSchema").cloned().unwrap_or(parameters),
            }
        })
        .collect();

    let mut instructions = Vec::new();
    let mut history = Vec::new();
    let mut system_prefix = true;
    for (index, message) in input.messages.iter().enumerate() {
        let role = match message.role {
            1 => Role::User,
            2 => Role::Assistant,
            3 => Role::Tool,
            4 => Role::System,
            value => {
                return Err(Error::Protocol(format!(
                    "RunInference message {index} has unsupported role {value}"
                )))
            }
        };
        let tool_result = matches!(
            message.content,
            Some(pb::inference_core_message::Content::ToolContent(_))
        );
        if tool_result != (role == Role::Tool)
            || (role != Role::Assistant && !message.tool_calls.is_empty())
        {
            return Err(Error::Protocol(format!(
                "RunInference message {index} has tool content inconsistent with its role"
            )));
        }
        let parts = match message.content.as_ref() {
            Some(pb::inference_core_message::Content::Text(text)) => {
                vec![ContentPart::Text { text: text.clone() }]
            }
            Some(pb::inference_core_message::Content::Parts(parts)) => {
                parts_from_wire(&parts.parts, &role, index)?
            }
            Some(pb::inference_core_message::Content::ToolContent(_)) | None => Vec::new(),
        };
        if role == Role::System && system_prefix {
            instructions.push(text_parts(&parts));
            continue;
        }
        system_prefix = false;

        if let Some(pb::inference_core_message::Content::ToolContent(content)) =
            message.content.as_ref()
        {
            if content.parts.is_empty()
                || content
                    .parts
                    .iter()
                    .any(|part| part.tool_call_id.trim().is_empty())
            {
                return Err(Error::Protocol(format!(
                    "RunInference message {index} requires identified tool results"
                )));
            }
            for (part_index, part) in content.parts.iter().enumerate() {
                let provider_parts = parts_from_wire(&part.experimental_content, &role, index)?;
                let content = part.result.as_ref().map(prost_json).unwrap_or(Value::Null);
                history.push(ProjectedMessage {
                    message_id: format!("cursor:{index}:tool:{part_index}"),
                    role: Role::Tool,
                    content: ProjectedContent::ToolResult(ToolResultContent {
                        call_id: part.tool_call_id.clone(),
                        name: part.tool_name.clone(),
                        content: match &content {
                            Value::String(text) => text.clone(),
                            value => value.to_string(),
                        },
                        is_error: part.is_error,
                        image: None,
                        provider_parts,
                    }),
                });
            }
            continue;
        }

        let content = if role == Role::Assistant {
            let calls = message
                .tool_calls
                .iter()
                .enumerate()
                .map(|(index, call)| {
                    let arguments = call
                        .raw_tool_call_args
                        .as_deref()
                        .filter(|raw| !raw.trim().is_empty())
                        .and_then(|raw| match serde_json::from_str(raw) {
                            Ok(value) => Some(value),
                            Err(error) => {
                                tracing::warn!(
                                    tool = %call.tool_name,
                                    call_id = %call.tool_call_id,
                                    %error,
                                    "malformed raw_tool_call_args in history; falling back to structured args"
                                );
                                None
                            }
                        })
                        .unwrap_or_else(|| {
                            call.args
                                .as_ref()
                                .map(prost_struct)
                                .unwrap_or_else(|| serde_json::json!({}))
                        });
                    Ok(ToolCallContent {
                        index,
                        call_id: call.tool_call_id.clone(),
                        name: call.tool_name.clone(),
                        arguments,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let thinking = message
                .reasoning_parts
                .iter()
                .map(|part| part.text.as_str())
                .collect::<String>();
            let blocks = message
                .reasoning_parts
                .iter()
                .filter_map(|part| {
                    if let Some(signature) = &part.signature {
                        Some(serde_json::json!({
                            "type": "thinking", "thinking": part.text, "signature": signature
                        }))
                    } else {
                        part.redacted_data.as_ref().map(
                            |data| serde_json::json!({"type": "redacted_thinking", "data": data}),
                        )
                    }
                })
                .collect::<Vec<_>>();
            let replay_state = (!blocks.is_empty()).then(|| ProviderReplayState {
                provider_kind: "anthropic".into(),
                value: serde_json::json!({"blocks": blocks}),
            });
            ProjectedContent::Assistant {
                text: text_parts(&parts),
                thinking,
                replay_state,
                calls,
            }
        } else {
            ProjectedContent::Parts(parts)
        };
        history.push(ProjectedMessage {
            message_id: format!("cursor:{index}"),
            role,
            content,
        });
    }
    Ok(ModelRequest {
        prompt: PromptSpec {
            instructions: instructions.join("\n\n"),
            tools,
        },
        model,
        history,
    })
}

/// Appends the BYOK model catalog to the Task tool description.
///
/// The Cursor client builds its own `Task` description on the RunInference
/// path, so the server cannot inject a catalog there the way it does while
/// compiling a Run. Only opaque hashes reach the model, which makes a display
/// name unusable as a `model` argument. Appending the mapping keeps display
/// names workable for Task calls.
pub(super) fn task_catalog(
    models: &[ModelSummary],
    reserved: &std::collections::HashSet<String>,
) -> String {
    if !models
        .iter()
        .any(|model| model.provider_type.supports_agent())
    {
        return String::new();
    }
    let mut description = String::from(
        "\n\nAdditional available subagent models (BYOK)\n\n\
         These configured models are also available for explicit model requests. \
         Pass the exact model value or hash shown below as model. \
         Display names are labels.\n",
    );
    let mut byok = super::subagent_models::models_from_summaries(models);
    super::subagent_models::assign_slugs(&mut byok, reserved);
    for model in byok.into_iter().filter(|model| model.supports_agent) {
        description.push_str(&format!(
            "\n- {}: model=\"{}\" (hash=\"{}\")",
            serde_json::json!(model.display_name),
            model.advertised_slug,
            model.hash,
        ));
    }
    description
}

pub(super) fn is_task_tool(name: &str) -> bool {
    name.eq_ignore_ascii_case("Task")
}

fn parts_from_wire(
    parts: &[pb::InferenceContentPart],
    role: &Role,
    index: usize,
) -> Result<Vec<ContentPart>> {
    parts
        .iter()
        .map(|part| match part.part.as_ref() {
            Some(pb::inference_content_part::Part::Text(text)) => Ok(ContentPart::Text {
                text: text.text.clone(),
            }),
            Some(pb::inference_content_part::Part::Image(image)) => {
                let unsupported = match role {
                    Role::Assistant => Some("assistant"),
                    Role::System => Some("system"),
                    Role::User | Role::Tool => None,
                };
                if let Some(name) = unsupported {
                    return Err(Error::Protocol(format!(
                        "RunInference message {index} cannot contain an image in the {name} role"
                    )));
                }
                let (mime_type, data) = image_data(&image.data, image.mime_type.as_deref())?;
                Ok(ContentPart::Image { mime_type, data })
            }
            Some(pb::inference_content_part::Part::File(_)) => Err(Error::Protocol(format!(
                "RunInference message {index} contains unsupported file content"
            ))),
            None => Err(Error::Protocol("RunInference content part is empty".into())),
        })
        .collect()
}

fn image_data(value: &str, fallback_mime: Option<&str>) -> Result<(String, Vec<u8>)> {
    let (mime_type, encoded) = if let Some((metadata, data)) = value
        .strip_prefix("data:")
        .and_then(|value| value.split_once(","))
    {
        (metadata.trim_end_matches(";base64"), data)
    } else {
        (fallback_mime.unwrap_or("image/png"), value)
    };
    let data = STANDARD
        .decode(encoded)
        .map_err(|error| Error::Protocol(format!("invalid RunInference image: {error}")))?;
    Ok((mime_type.into(), data))
}

fn text_parts(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use prost_types::{value::Kind, Struct, Value as ProtoValue};

    use super::*;

    fn task_catalog(models: &[ModelSummary]) -> String {
        super::task_catalog(models, &std::collections::HashSet::new())
    }

    #[test]
    fn unchanged_client_history_remains_an_exact_provider_prefix() {
        let mut input = pb::InferenceStreamRequest {
            messages: vec![text(4, "You are an assistant"), text(1, "First question")],
            ..Default::default()
        };
        let first = project(&input, "test-model", Options::default(), "").unwrap();
        input.messages.push(text(2, "First answer"));
        input.messages.push(text(1, "Second question"));
        let second = project(&input, "test-model", Options::default(), "").unwrap();

        assert_eq!(first.prompt.instructions, second.prompt.instructions);
        assert_eq!(first.history, second.history[..first.history.len()]);
    }

    #[test]
    fn tool_parameters_use_the_nested_json_schema() {
        let schema = Struct {
            fields: [(
                "type".into(),
                ProtoValue {
                    kind: Some(Kind::StringValue("object".into())),
                },
            )]
            .into_iter()
            .collect(),
        };
        let input = pb::InferenceStreamRequest {
            tools: vec![pb::InferenceAgentTool {
                name: "Shell".into(),
                parameters: Some(Struct {
                    fields: [(
                        "jsonSchema".into(),
                        ProtoValue {
                            kind: Some(Kind::StructValue(schema)),
                        },
                    )]
                    .into_iter()
                    .collect(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };

        let request = project(&input, "test-model", Options::default(), "").unwrap();
        assert_eq!(
            request.prompt.tools[0].parameters,
            serde_json::json!({"type":"object"})
        );
    }

    #[test]
    fn protobuf_float_integers_serialize_as_json_integers() {
        // minItems: 2.0 should become minItems: 2, not minItems: 2.0
        let schema = Struct {
            fields: [
                (
                    "type".into(),
                    ProtoValue {
                        kind: Some(Kind::StringValue("array".into())),
                    },
                ),
                (
                    "minItems".into(),
                    ProtoValue {
                        kind: Some(Kind::NumberValue(2.0)),
                    },
                ),
            ]
            .into_iter()
            .collect(),
        };

        let input = pb::InferenceStreamRequest {
            tools: vec![pb::InferenceAgentTool {
                name: "TodoWrite".into(),
                parameters: Some(schema),
                ..Default::default()
            }],
            ..Default::default()
        };

        let request = project(&input, "test-model", Options::default(), "").unwrap();
        let params = &request.prompt.tools[0].parameters;

        // Verify that minItems is an integer, not a float
        assert_eq!(params.get("minItems"), Some(&serde_json::json!(2)));

        // Serialize and verify the JSON doesn't contain "2.0"
        let serialized = serde_json::to_string(params).unwrap();
        assert!(serialized.contains("\"minItems\":2"));
        assert!(!serialized.contains("2.0"));
    }

    #[test]
    fn explicit_output_limit_must_be_positive_and_an_omitted_limit_stays_unset() {
        let request = |max_tokens| {
            project(
                &pb::InferenceStreamRequest {
                    model_config: Some(pb::InferenceModelConfig {
                        max_tokens,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                "test-model",
                Options::default(),
                "",
            )
        };
        for invalid in [i32::MIN, -1, 0] {
            assert!(matches!(request(Some(invalid)), Err(Error::Protocol(_))));
        }
        for valid in [None, Some(1), Some(i32::MAX)] {
            assert_eq!(
                request(valid).unwrap().model.max_output_tokens,
                valid.map(|value| value as u64)
            );
        }
    }

    #[test]
    fn selector_context_becomes_the_model_window() {
        for (value, tokens) in [("1", 1), ("200k", 200_000), ("2147483647", i32::MAX as u64)] {
            let request = project(
                &pb::InferenceStreamRequest {
                    requested_model: Some(requested_context(value)),
                    ..Default::default()
                },
                "test-model",
                configured(100_000),
                "",
            )
            .unwrap();
            assert_eq!(request.model.context_window_tokens, Some(tokens));
        }
    }

    #[test]
    fn configured_window_fills_in_when_the_selector_omits_context() {
        let request = project(
            &pb::InferenceStreamRequest::default(),
            "test-model",
            configured(128_000),
            "",
        )
        .unwrap();
        assert_eq!(request.model.context_window_tokens, Some(128_000));
        assert_eq!(request.model.max_output_tokens, None);
    }

    #[test]
    fn invalid_selector_context_is_a_protocol_error() {
        for value in ["huge", "-1", "0", "0k", "2147483648", "2148M"] {
            let result = project(
                &pb::InferenceStreamRequest {
                    requested_model: Some(requested_context(value)),
                    ..Default::default()
                },
                "test-model",
                configured(128_000),
                "",
            );
            assert!(matches!(
                result,
                Err(Error::Protocol(message)) if message.contains("invalid Cursor context token count")
            ));
        }
    }

    fn configured(tokens: u64) -> Options {
        Options {
            context: Some(tokens),
            ..Default::default()
        }
    }

    fn requested_context(value: &str) -> pb::InferenceRequestedModel {
        pb::InferenceRequestedModel {
            parameters: vec![pb::InferenceModelParameterValue {
                id: "context".into(),
                value: value.into(),
            }],
            ..Default::default()
        }
    }

    fn text(role: i32, content: &str) -> pb::InferenceCoreMessage {
        pb::InferenceCoreMessage {
            role,
            content: Some(pb::inference_core_message::Content::Text(content.into())),
            ..Default::default()
        }
    }

    fn byok(hash: &str, display_name: &str) -> ModelSummary {
        ModelSummary {
            model_hash: hash.into(),
            display_name: display_name.into(),
            model_type: crate::model::ModelType::OpenAi,
            model_id: "ttsw-codex-test".into(),
            provider_type: crate::model::ProviderType::OpenAiResponses,
            context_window_tokens: None,
            is_default: false,
        }
    }

    fn task_tool(description: &str) -> pb::InferenceAgentTool {
        pb::InferenceAgentTool {
            name: "Task".into(),
            description: description.into(),
            ..Default::default()
        }
    }

    #[test]
    fn gemini_is_omitted_from_task_catalog_without_changing_eligible_model_identity() {
        let mut gemini = byok("aaaaaa0000000000", "Shared Model");
        gemini.model_type = crate::model::ModelType::Gemini;
        gemini.provider_type = crate::model::ProviderType::Gemini;
        assert!(task_catalog(std::slice::from_ref(&gemini)).is_empty());
        let mut models = [byok("bbbbbb0000000000", "Shared Model"), gemini];
        let first = task_catalog(&models);
        assert!(first.contains("model=\"shared-model-bbbbbb\""));
        assert!(!first.contains("hash=\"aaaaaa0000000000\""));
        models.reverse();
        assert_eq!(first, task_catalog(&models));
    }

    #[test]
    fn task_catalog_collisions_keep_the_provider_prefix_stable_across_turns() {
        let mut models = [
            byok("bbbbbb0000000000", "Alpha (West)"),
            byok("aaaaaa0000000000", "Alpha (East)"),
        ];
        let mut input = pb::InferenceStreamRequest {
            messages: vec![text(4, "System"), text(1, "First")],
            tools: vec![task_tool("Spawn.")],
            ..Default::default()
        };
        let first = project(
            &input,
            "test-model",
            Default::default(),
            &task_catalog(&models),
        )
        .unwrap();
        assert_eq!(
            first.prompt.tools[0].description,
            concat!(
                "Spawn.\n\nAdditional available subagent models (BYOK)\n\n",
                "These configured models are also available for explicit model requests. ",
                "Pass the exact model value or hash shown below as model. ",
                "Display names are labels.\n",
                "\n- \"Alpha (East)\": model=\"alpha\" (hash=\"aaaaaa0000000000\")",
                "\n- \"Alpha (West)\": model=\"alpha-bbbbbb\" (hash=\"bbbbbb0000000000\")",
            )
        );
        models.reverse();
        input.messages.push(text(2, "First reply"));
        input.messages.push(text(1, "Second"));
        let second = project(
            &input,
            "test-model",
            Default::default(),
            &task_catalog(&models),
        )
        .unwrap();
        assert_eq!(first.prompt, second.prompt);
        assert_eq!(first.history, second.history[..first.history.len()]);
    }

    #[test]
    fn task_description_lists_byok_display_names_with_hashes() {
        let models = [
            byok("8c1030decdf858d7", "Deepseek V4.1 Flash (TT Switch)"),
            byok("0b9f3dcf3d1bcef5", "Claude 5.5 Sonnet (TT Switch)"),
        ];
        let input = pb::InferenceStreamRequest {
            tools: vec![task_tool("Spawn a subagent.")],
            ..Default::default()
        };
        let request = project(
            &input,
            "test-model",
            Default::default(),
            &task_catalog(&models),
        )
        .unwrap();
        let description = &request.prompt.tools[0].description;
        assert!(description.starts_with("Spawn a subagent."));
        assert!(description.contains("Additional available subagent models (BYOK)"));
        assert!(description.contains(
            "- \"Claude 5.5 Sonnet (TT Switch)\": model=\"claude-5.5-sonnet-tt-switch\" (hash=\"0b9f3dcf3d1bcef5\")"
        ));
        assert!(description.contains(
            "- \"Deepseek V4.1 Flash (TT Switch)\": model=\"deepseek-v4.1-flash-tt-switch\" (hash=\"8c1030decdf858d7\")"
        ));
        assert!(
            description.find("Claude 5.5 Sonnet").unwrap()
                < description.find("Deepseek V4.1 Flash").unwrap()
        );
    }

    #[test]
    fn non_task_tools_keep_their_description() {
        let models = [byok("0b9f3dcf3d1bcef5", "Claude 5.5 Sonnet (TT Switch)")];
        let input = pb::InferenceStreamRequest {
            tools: vec![pb::InferenceAgentTool {
                name: "Shell".into(),
                description: "Run a command.".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let request = project(
            &input,
            "test-model",
            Default::default(),
            &task_catalog(&models),
        )
        .unwrap();
        assert_eq!(request.prompt.tools[0].description, "Run a command.");
    }

    #[test]
    fn task_description_is_untouched_without_byok_models() {
        let input = pb::InferenceStreamRequest {
            tools: vec![task_tool("Spawn a subagent.")],
            ..Default::default()
        };
        let request =
            project(&input, "test-model", Default::default(), &task_catalog(&[])).unwrap();
        assert_eq!(request.prompt.tools[0].description, "Spawn a subagent.");
    }

    #[test]
    fn empty_or_malformed_raw_tool_call_args_fall_back_instead_of_failing_conversation() {
        let structured = Struct {
            fields: [(
                "path".into(),
                ProtoValue {
                    kind: Some(Kind::StringValue("src/main.rs".into())),
                },
            )]
            .into_iter()
            .collect(),
        };
        let input = pb::InferenceStreamRequest {
            messages: vec![pb::InferenceCoreMessage {
                role: 2,
                tool_calls: vec![
                    pb::InferenceToolCall {
                        tool_call_id: "call-empty".into(),
                        tool_name: "Read".into(),
                        raw_tool_call_args: Some("   ".into()),
                        args: Some(structured.clone()),
                    },
                    pb::InferenceToolCall {
                        tool_call_id: "call-broken-with-struct".into(),
                        tool_name: "Read".into(),
                        raw_tool_call_args: Some("{not-json".into()),
                        args: Some(structured),
                    },
                    pb::InferenceToolCall {
                        tool_call_id: "call-broken-empty".into(),
                        tool_name: "Read".into(),
                        raw_tool_call_args: Some("{truncated".into()),
                        args: None,
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let projected = project(&input, "test-model", Options::default(), "").unwrap();
        let ProjectedContent::Assistant { calls, .. } = &projected.history[0].content else {
            panic!("expected assistant message");
        };
        assert_eq!(
            calls[0].arguments,
            serde_json::json!({"path": "src/main.rs"})
        );
        assert_eq!(
            calls[1].arguments,
            serde_json::json!({"path": "src/main.rs"})
        );
        assert_eq!(calls[2].arguments, serde_json::json!({}));
    }
}
