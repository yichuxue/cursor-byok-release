use serde_json::Value;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{usage::StreamUsage, Execution};
use crate::{
    model::{
        ModelConfig, ModelInvocation, ModelRequest, NewLlmCall, ProviderType, RecordedParameters,
        SelectionReason, Usage,
    },
    provider::{CallRecorder, FinishReason, ModelEvent, OutputRejection, Provider},
    Error, Result,
};

pub(super) const PREFIX: &str = "external-api:";

fn call_id() -> String {
    format!("{PREFIX}{}", Uuid::new_v4())
}

pub(crate) fn projected(
    provider: &dyn Provider,
    request: ModelRequest,
    cancellation: CancellationToken,
) -> (String, Execution) {
    let id = call_id();
    let invocation = ModelInvocation {
        call_id: id.clone(),
        run_id: id.clone(),
        conversation_id: id.clone(),
        provider_call_index: 0,
        selection_reason: Some(SelectionReason::PublicName),
        client_user_agent: None,
        request,
    };
    (id, Execution::new(provider, invocation, cancellation, None))
}

pub(crate) fn native(
    model: &ModelConfig,
    request_url: &str,
    body: &Value,
) -> (NewLlmCall, RecordedParameters) {
    let id = call_id();
    let session = id.clone();
    let parameters = model.provider_type().recorded_parameters(body);
    let call = NewLlmCall {
        call_id: id,
        run_id: session.clone(),
        conversation_id: session,
        provider_call_index: 0,
        selection_reason: Some(SelectionReason::PublicName),
        model_hash: model.model_hash.clone(),
        provider_type: model.provider_type(),
        provider_url: request_url.into(),
        request_type: model.provider_type(),
        request_url: request_url.into(),
        model_id: model.model_id.clone(),
        display_name: model.display_name.clone(),
        reasoning_effort: parameters.reasoning_effort.clone(),
        fast: parameters.fast,
        context_window_tokens: None,
        message_count: body
            .get("messages")
            .or_else(|| body.get("input"))
            .and_then(Value::as_array)
            .map_or(1, Vec::len),
        tool_count: body
            .get("tools")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
        detailed: false,
    };
    (call, parameters)
}

#[derive(Default)]
pub(crate) struct NativeOutcome {
    pub(crate) finish: Option<FinishReason>,
    pub(crate) rejection: OutputRejection,
    usage: StreamUsage,
    text_started: bool,
}

impl NativeOutcome {
    pub(crate) async fn text(&mut self, recorder: &CallRecorder, text: Option<&str>) -> Result<()> {
        if !self.text_started {
            if let Some(first) = text.and_then(|text| text.trim_start().chars().next()) {
                recorder
                    .event(&ModelEvent::TextDelta(first.to_string()))
                    .await?;
                self.text_started = true;
            }
        }
        Ok(())
    }

    pub(crate) async fn usage(
        &mut self,
        recorder: &CallRecorder,
        protocol: ProviderType,
        update: Usage,
    ) -> Result<()> {
        self.usage.observe(Some(recorder), protocol, update).await
    }

    pub(crate) async fn complete(&self, recorder: &CallRecorder) -> Result<()> {
        if let Err(error) = self.rejection.check() {
            return recorder.failed(&error).await;
        }
        recorder
            .completed(self.finish.unwrap_or(FinishReason::Stop))
            .await
    }

    pub(crate) async fn eof(recorder: &CallRecorder) -> Result<()> {
        if !recorder.is_finished() {
            Self::fail(recorder, "native upstream ended without a terminal event").await?;
        }
        Ok(())
    }

    pub(crate) async fn fail(recorder: &CallRecorder, message: &'static str) -> Result<()> {
        recorder.failed(&Error::Provider(message.into())).await
    }
}
