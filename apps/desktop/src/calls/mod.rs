//! Records Magpie provider calls for the Calls screen.

mod overview;
mod recorder;
mod store;
pub(crate) mod view;

pub use overview::{Overview, OverviewMetrics, TokenUsageBucket, TokenUsageGranularity};
pub use recorder::CallRecorder;
pub use store::{
    CallOutcome, CallSnapshot, CallStatus, CallStorage, CallStore, DEFAULT_LIST_LIMIT,
    LlmCallRequest, LlmCallResponseChunk, LlmCallSummary, NewLlmCall, PayloadStorage,
};
pub use view::{
    CallChunkRecord, CallDetail, CallRecord, CallRequestRecord, CallStatusView, CallStorageInfo,
    CallsSnapshot,
};

/// Whether a header must be kept out of the call log. These are the header
/// names that carry credentials across the providers we serve, so the log
/// filters them by name rather than trying to recognize key shapes.
pub fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "x-api-key"
            | "x-goog-api-key"
            | "api-key"
            | "cookie"
            | "set-cookie"
    )
}

/// Where a custom provider model's calls go, for the call records screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRequestUrl {
    /// The provider's own model id, without the `custom:<provider>/` prefix.
    pub model: String,
    /// The provider family recorded for the call.
    pub provider: String,
    /// The `custom://<provider>` URL the provider call went to.
    pub url: String,
}

/// Builds the call-record coordinates for a Cursor model id.
pub fn provider_request_url(model_id: &str) -> ProviderRequestUrl {
    if let Some(rest) = model_id.strip_prefix(crate::model::CUSTOM_MODEL_ID_PREFIX)
        && let Some((provider, model)) = rest.split_once('/')
        && !provider.is_empty()
        && !model.is_empty()
    {
        return ProviderRequestUrl {
            model: model.to_owned(),
            provider: "custom".into(),
            url: format!("custom://{provider}"),
        };
    }
    ProviderRequestUrl {
        model: model_id.to_owned(),
        provider: "custom".into(),
        url: format!("custom://{model_id}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_sensitive_header, provider_request_url};

    #[test]
    fn custom_request_url_uses_custom_scheme_and_provider() {
        let request = provider_request_url("custom:prov-1/openai/gpt-5");
        assert_eq!(request.model, "openai/gpt-5");
        assert_eq!(request.provider, "custom");
        assert_eq!(request.url, "custom://prov-1");
    }

    #[test]
    fn sensitive_headers_include_google_api_key() {
        assert!(is_sensitive_header("x-goog-api-key"));
        assert!(is_sensitive_header("X-Goog-Api-Key"));
        assert!(!is_sensitive_header("content-type"));
    }
}
