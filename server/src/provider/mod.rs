//! Defines the provider interface and exports provider implementations.
mod anthropic;
mod attempt;
mod event;
mod gemini;
mod normalize;
mod openai_chat;
mod openai_responses;
mod recorder;
mod rejection;
mod request_template;
mod router;

use std::{pin::Pin, sync::Arc};

use futures_util::Stream;
use tokio_util::sync::CancellationToken;

use crate::{model::ModelInvocation, Result};

pub use anthropic::AnthropicProvider;
pub(crate) use attempt::{
    bounded_response, is_json_response, reported_usage, response_media_type, NativeSse,
};
pub use event::*;
pub use gemini::GeminiProvider;
pub use openai_chat::OpenAiChatProvider;
pub use openai_responses::OpenAiResponsesProvider;
pub use recorder::{CallRecorder, CallScope};
pub(crate) use rejection::OutputRejection;
pub(crate) use router::custom_headers;

pub(crate) fn native_usage(
    kind: crate::model::ProviderType,
    value: &serde_json::Value,
) -> crate::model::Usage {
    match kind {
        crate::model::ProviderType::OpenAiChat => openai_chat::openai_usage(value),
        crate::model::ProviderType::OpenAiResponses => openai_responses::responses_usage(value),
        crate::model::ProviderType::Anthropic => anthropic::anthropic_usage(value),
        crate::model::ProviderType::Gemini => gemini::gemini_usage(value),
    }
}
pub use router::{build as build_provider, ProviderRouter};

pub type ProviderStream = Pin<Box<dyn Stream<Item = Result<ModelEvent>> + Send>>;

pub trait Provider: Send + Sync {
    /// A routing provider can pin its destination for a full client request.
    /// Direct protocol adapters already have a fixed destination.
    fn bind_model(&self, _model: crate::store::ModelBinding) -> Option<Arc<dyn Provider>> {
        None
    }

    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream;

    fn stream_in_scope(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
        _scope: CallScope,
    ) -> ProviderStream {
        self.stream(invocation, cancellation)
    }
}

fn response_object(label: &str, bytes: &[u8]) -> Result<serde_json::Value> {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .filter(serde_json::Value::is_object)
        .ok_or_else(|| crate::Error::Provider(format!("{label} returned an invalid JSON object")))
}

pub(crate) fn is_failure_event(event: Option<&str>, value: &serde_json::Value) -> bool {
    let failure = |kind| {
        matches!(
            kind,
            Some("error" | "response.failed" | "response.cancelled")
        )
    };
    failure(event)
        || failure(value["type"].as_str())
        || [value, &value["response"]].into_iter().any(|response| {
            matches!(response["status"].as_str(), Some("failed" | "cancelled"))
                || !response["error"].is_null()
        })
}

fn provider_event_error(
    label: &str,
    event: Option<&str>,
    value: &serde_json::Value,
) -> Option<crate::Error> {
    is_failure_event(event, value).then(|| crate::Error::Provider(format!("{label} error event")))
}

fn merge_extra_params(body: &mut serde_json::Value, extra: &serde_json::Value) -> Result<()> {
    let extra = extra
        .as_object()
        .ok_or_else(|| crate::Error::Config("model extra params must be an object".into()))?;
    let body = body
        .as_object_mut()
        .ok_or_else(|| crate::Error::Provider("provider request body must be an object".into()))?;
    for (name, value) in extra {
        if matches!(
            name.as_str(),
            "model"
                | "stream"
                | "messages"
                | "input"
                | "tools"
                | "system"
                | "instructions"
                | "prompt_cache_key"
        ) {
            return Err(crate::Error::Config(format!(
                "model extra params cannot replace {name}"
            )));
        }
        body.insert(name.clone(), value.clone());
    }
    Ok(())
}

fn apply_body_allowlist(
    body: &mut serde_json::Value,
    allowed: Option<&std::collections::HashSet<String>>,
) -> Result<()> {
    let Some(allowed) = allowed else {
        return Ok(());
    };
    body.as_object_mut()
        .ok_or_else(|| crate::Error::Provider("provider request body must be an object".into()))?
        .retain(|name, _| allowed.contains(name));
    Ok(())
}

fn apply_openai_prompt_cache_key(body: &mut serde_json::Value, model_id: &str) -> Result<()> {
    if !model_id.to_ascii_lowercase().contains("gpt") {
        return Ok(());
    }
    body.as_object_mut()
        .ok_or_else(|| crate::Error::Provider("provider request body must be an object".into()))?
        .insert(
            "prompt_cache_key".into(),
            serde_json::Value::String("cursor-byok".into()),
        );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sse_transport_errors_are_not_relabelled_as_parse_errors() {
        use futures_util::{stream, StreamExt};

        let chunks = stream::iter([
            Ok(bytes::Bytes::from_static(b"data: {}\r\n\r\ndata: partial")),
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
        ]);
        let response = axum::http::Response::new(reqwest::Body::wrap_stream(chunks));
        let events = attempt::response_events(response.into(), None);
        futures_util::pin_mut!(events);
        assert_eq!(events.next().await.unwrap().unwrap().data, "{}");
        assert!(matches!(
            events.next().await,
            Some(Err(crate::Error::Http(_)))
        ));
        assert!(events.next().await.is_none());
    }

    #[test]
    fn provider_error_events_never_include_upstream_text() {
        use serde_json::json;

        for value in [
            json!({"type": "error", "message": "private"}),
            json!({"error": "private"}),
            json!({"error": {"message": "private", "type": "server_error"}}),
            json!({"type": "response.failed", "response": {"error": {"message": "private"}}}),
            json!({"type": "response.completed", "response": {"error": "private"}}),
        ] {
            let error = provider_event_error("Gemini", None, &value).unwrap();
            assert!(
                matches!(error, crate::Error::Provider(message) if message == "Gemini error event")
            );
        }
    }

    #[test]
    fn explicit_failure_overrides_success_markers_at_either_level() {
        use serde_json::json;

        let completed = json!({"type": "response.completed", "status": "completed", "error": null});
        assert!(!is_failure_event(Some("response.completed"), &completed));
        for kind in ["error", "response.failed", "response.cancelled"] {
            assert!(is_failure_event(Some(kind), &completed));
            assert!(is_failure_event(
                Some("response.completed"),
                &json!({"type": kind})
            ));
        }
        for status in ["failed", "cancelled"] {
            assert!(is_failure_event(
                None,
                &json!({"status": status, "response": completed})
            ));
            assert!(is_failure_event(
                None,
                &json!({"status": "completed", "response": {"status": status}})
            ));
        }
    }
}
