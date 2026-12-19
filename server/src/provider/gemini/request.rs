use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

use crate::{
    config::ProviderConfig,
    model::{
        gemini::{self, tools},
        ContentPart, ModelLatency, ModelRequest, ProjectedContent, Role,
    },
    Error, Result,
};

pub(super) async fn body(request: ModelRequest, config: &ProviderConfig) -> Result<Value> {
    let model = &request.model;
    let json_object = gemini::json_object(model);
    let choice = tools::validate(&request)?;
    if model.reasoning.enabled
        || model.reasoning.effort.is_some()
        || model.reasoning.suppress_default
        || model.latency != ModelLatency::Standard
        || model.supports_image_generation
        || (json_object && !request.prompt.tools.is_empty())
        || (!json_object
            && choice.is_none()
            && model
                .extra_params
                .as_object()
                .is_none_or(|extra| !extra.is_empty()))
        || config.allowed_body_fields.is_some()
    {
        return Err(unsupported());
    }
    let request = gemini::validate_images(request).await?;
    let mut contents = Vec::with_capacity(request.history.len());
    let mut history = request.history.iter();
    while let Some(message) = history.next() {
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "model",
            _ => return Err(unsupported()),
        };
        let mut responses = Vec::new();
        let parts = match &message.content {
            ProjectedContent::Parts(parts) => parts
                .iter()
                .map(|part| match part {
                    ContentPart::Text { text } => json!({"text":text}),
                    ContentPart::Image { mime_type, data } => {
                        json!({"inlineData":{"mimeType":mime_type,"data":STANDARD.encode(data)}})
                    }
                })
                .collect(),
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                ..
            } => {
                let mut parts = Vec::new();
                if !text.is_empty() || calls.is_empty() {
                    parts.push(json!({"text":text}));
                }
                let signatures = replay_state.as_ref().and_then(tools::signatures);
                for call in calls {
                    let mut part = json!({"functionCall":{"name":call.name,"args":call.arguments}});
                    if let Some(signature) = signatures.and_then(|values| values.get(&call.call_id))
                    {
                        part["thoughtSignature"] = signature.clone();
                    }
                    let Some(ProjectedContent::ToolResult(result)) =
                        history.next().map(|message| &message.content)
                    else {
                        return Err(unsupported());
                    };
                    let key = if result.is_error { "error" } else { "output" };
                    let mut response = json!({"functionResponse":{"name":call.name,"response":{(key):result.content}}});
                    if let Some(id) = tools::native_id(&call.call_id) {
                        part["functionCall"]["id"] = json!(id);
                        response["functionResponse"]["id"] = json!(id);
                    }
                    parts.push(part);
                    responses.push(response);
                }
                parts
            }
            _ => return Err(unsupported()),
        };
        if parts.is_empty() {
            return Err(Error::Protocol("Gemini messages require content".into()));
        }
        let mut content = json!({"role":role});
        content["parts"] = Value::Array(parts);
        contents.push(content);
        if !responses.is_empty() {
            let mut results = json!({"role":"user"});
            results["parts"] = Value::Array(responses);
            contents.push(results);
        }
    }
    if contents.is_empty() {
        return Err(Error::Protocol("Gemini requires input messages".into()));
    }
    let mut body = json!({});
    body["contents"] = Value::Array(contents);
    if !request.prompt.tools.is_empty() {
        let declarations: Vec<_> = request.prompt.tools.iter().map(|tool| json!({
            "name":tool.name, "description":tool.description, "parametersJsonSchema":tool.parameters
        })).collect();
        body["tools"] = json!([{"functionDeclarations":declarations}]);
    }
    if let Some(choice) = choice {
        body["toolConfig"]["functionCallingConfig"] = match choice {
            tools::Choice::Auto => json!({"mode":"AUTO"}),
            tools::Choice::Required => json!({"mode":"ANY"}),
            tools::Choice::Disabled => json!({"mode":"NONE"}),
            tools::Choice::Function(name) => json!({"mode":"ANY","allowedFunctionNames":[name]}),
        };
    }
    if !request.prompt.instructions.is_empty() {
        body["systemInstruction"] = json!({"parts":[{"text":request.prompt.instructions}]});
    }
    if json_object {
        body["generationConfig"] = request.model.extra_params;
    }
    if let Some(max) = request.model.max_output_tokens.or(config.max_output_tokens) {
        if max == 0 || max > i32::MAX as u64 {
            return Err(Error::Protocol(
                "Gemini max output tokens must be a positive 32-bit integer".into(),
            ));
        }
        body["generationConfig"]["maxOutputTokens"] = max.into();
    }
    Ok(body)
}

fn unsupported() -> Error {
    Error::Protocol("Gemini supports text, inline user images, and signed function calls without image generation, reasoning overrides, or extra parameters".into())
}
