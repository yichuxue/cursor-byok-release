use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{image, ModelTestKind};
use crate::{
    calls,
    control::{ModelConnectivityResult, ModelTestReceipt},
    model::{
        ContentPart, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage, PromptSpec, Role,
        ToolDefinition,
    },
    provider::{is_valid_response_event, FinishReason, ModelEvent, Provider},
    Error, Result,
};

const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const PROBE: &str = "byok_probe";

impl ModelTestKind {
    fn prepare(self, model: ModelSpec) -> Result<(ModelRequest, Reply)> {
        let (prompt, tools) = match self {
            Self::Text => (
                "Output the numbers 1 through 120 separated by a single space. No commas, no newlines, no explanation.",
                Vec::new(),
            ),
            Self::Tool => (
                "Call byok_probe exactly once with the integer value 42. Do not output any text.",
                vec![ToolDefinition {
                    name: PROBE.into(),
                    description: "Return the requested integer for a tool call test.".into(),
                    parameters: json!({
                        "type":"object", "properties":{"value":{"type":"integer"}},
                        "required":["value"], "additionalProperties":false
                    }),
                }],
            ),
            Self::Image => (image::PROMPT, Vec::new()),
        };
        let mut parts = vec![ContentPart::Text {
            text: prompt.into(),
        }];
        let mut reply = Reply::default();
        if self == Self::Image {
            let (part, answer) = image::challenge()?;
            parts.push(part);
            reply.image_answer = Some(answer);
        }
        let request = ModelRequest {
            prompt: PromptSpec {
                instructions: String::new(),
                tools,
            },
            model,
            history: vec![ProjectedMessage {
                message_id: "connectivity-test".into(),
                role: Role::User,
                content: ProjectedContent::Parts(parts),
            }],
        };
        Ok((request, reply))
    }

    pub(in crate::control::service) async fn run(
        self,
        provider: &dyn Provider,
        model: ModelSpec,
        cancellation: CancellationToken,
    ) -> Result<ModelTestReceipt> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (request, mut reply) = self.prepare(model)?;
        let invocation = calls::model_test(request);
        let call_id = invocation.call_id.clone();
        let started = Instant::now();
        let mut first_valid_response_ms = None;
        let mut output_tokens = None;
        let result = calls::execute(
            provider,
            invocation,
            cancellation,
            Some(calls::Deadline {
                at: tokio::time::Instant::now() + Duration::from_secs(45),
                message: "model connectivity test timed out after 45 seconds",
            }),
            |event| {
                if first_valid_response_ms.is_none() && is_valid_response_event(&event) {
                    first_valid_response_ms = Some(started.elapsed().as_millis() as u64);
                }
                match event {
                    ModelEvent::Usage(usage) => {
                        output_tokens = usage.output_tokens.or(output_tokens);
                    }
                    ModelEvent::Done(reason) => return reply.validate(self, reason),
                    event => reply.record(self, event),
                }
                Ok(())
            },
        )
        .await
        .map(|_| {
            let elapsed = started.elapsed();
            let output = reply.output.trim();
            let tokens_estimated = output_tokens.is_none();
            let output_tokens = output_tokens.unwrap_or_else(|| match self {
                Self::Text | Self::Image => output.split_whitespace().count() as u64,
                Self::Tool => (PROBE.len() + output.len()).div_ceil(4) as u64,
            });
            ModelConnectivityResult {
                duration_ms: elapsed.as_millis() as u64,
                first_valid_response_ms,
                output_tokens,
                tokens_per_second: if elapsed.is_zero() {
                    0.0
                } else {
                    output_tokens as f64 / elapsed.as_secs_f64()
                },
                tokens_estimated,
                output: match self {
                    Self::Text => output.to_owned(),
                    Self::Tool | Self::Image => String::new(),
                },
            }
        });
        Ok(ModelTestReceipt { call_id, result })
    }
}

#[derive(Default)]
struct Reply {
    output: String,
    image_answer: Option<image::Answer>,
    tool: Option<usize>,
    ended: bool,
    error: Option<&'static str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    value: i64,
}

impl Reply {
    fn record(&mut self, kind: ModelTestKind, event: ModelEvent) {
        if self.error.is_some() {
            return;
        }
        let delta = match (kind, event) {
            (ModelTestKind::Text | ModelTestKind::Image, ModelEvent::TextDelta(text)) => text,
            (ModelTestKind::Tool, ModelEvent::TextDelta(text)) if !text.trim().is_empty() => {
                self.error = Some("tool test received unexpected text");
                return;
            }
            (
                ModelTestKind::Tool,
                ModelEvent::ToolCallStart {
                    index,
                    call_id,
                    name,
                },
            ) if self.tool.is_none() && name == PROBE && !call_id.trim().is_empty() => {
                self.tool = Some(index);
                return;
            }
            (ModelTestKind::Tool, ModelEvent::ToolCallArgumentsDelta { index, delta })
                if self.tool == Some(index) && !self.ended =>
            {
                delta
            }
            (ModelTestKind::Tool, ModelEvent::ToolCallEnd { index })
                if self.tool == Some(index) && !self.ended =>
            {
                self.ended = true;
                return;
            }
            (
                _,
                ModelEvent::ToolCallStart { .. }
                | ModelEvent::ToolCallArgumentsDelta { .. }
                | ModelEvent::ToolCallEnd { .. },
            ) => {
                self.error = Some("model connectivity test received an unexpected tool call");
                return;
            }
            _ => return,
        };
        if delta.len() > MAX_OUTPUT_BYTES - self.output.len() {
            self.error = Some("model connectivity test output exceeds 64 KiB");
        } else {
            self.output.push_str(&delta);
        }
    }

    fn validate(&self, kind: ModelTestKind, reason: FinishReason) -> Result<(), &'static str> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let output = self.output.trim();
        match (kind, reason) {
            (_, FinishReason::Length) => Err("model connectivity test output was truncated"),
            (ModelTestKind::Text | ModelTestKind::Image, FinishReason::ToolUse) => {
                Err("model connectivity test received an unexpected tool call")
            }
            (ModelTestKind::Text, _) if output.is_empty() => {
                Err("model connectivity test received no visible text")
            }
            (ModelTestKind::Text, _) => Ok(()),
            (ModelTestKind::Image, FinishReason::Stop) => {
                if self
                    .image_answer
                    .as_ref()
                    .is_some_and(|answer| answer.matches(output))
                {
                    Ok(())
                } else {
                    Err("image test requires four matching colors")
                }
            }
            (ModelTestKind::Tool, FinishReason::ToolUse)
                if self.ended
                    && output.starts_with('{')
                    && matches!(serde_json::from_str(output), Ok(Arguments { value: 42 })) =>
            {
                Ok(())
            }
            (ModelTestKind::Tool, _) => Err("tool test requires one complete matching call"),
        }
    }
}
