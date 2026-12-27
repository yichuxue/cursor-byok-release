//! The TSX-facing views of recorded calls.
//!
//! `lib.rs` keeps the `Calls` class that reads the store; these are the plain
//! data shapes it returns, plus the price enrichment the call log shows.

use nsh_core::prelude::*;

use super::{CallStatus, CallStorage, LlmCallRequest, LlmCallResponseChunk, LlmCallSummary};

/// Whether a recorded call is still running or has finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum CallStatusView {
    /// Accepted, waiting for the provider's first byte.
    Running,
    /// The provider finished the stream normally.
    Completed,
    /// The provider or the request failed.
    Error,
    /// The client dropped the stream before it finished.
    Cancelled,
    /// The app exited or restarted before the call reached a terminal state.
    Interrupted,
}

impl From<CallStatus> for CallStatusView {
    fn from(value: CallStatus) -> Self {
        match value {
            CallStatus::Running => Self::Running,
            CallStatus::Completed => Self::Completed,
            CallStatus::Error => Self::Error,
            CallStatus::Cancelled => Self::Cancelled,
            CallStatus::Interrupted => Self::Interrupted,
        }
    }
}

/// One recorded Magpie model call.
#[derive(Debug, Clone, PartialEq, JsObject)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "these are independent SQLite flags mirrored to TSX, not a mode switch"
)]
pub struct CallRecord {
    /// Invocation id from Cursor.
    pub call_id: String,
    /// Owning local run id.
    pub run_id: String,
    /// Cursor conversation id.
    pub conversation_id: String,
    /// Provider call index inside the run.
    pub provider_call_index: i64,
    /// Stable provider model id.
    pub model_hash: Option<String>,
    /// Provider family, such as `"custom"`.
    pub provider_type: String,
    /// Provider URL used for attribution.
    pub provider_url: String,
    /// Request family, such as `"custom"`.
    pub request_type: String,
    /// Provider URL used for the request.
    pub request_url: String,
    /// Upstream model id.
    pub model_id: String,
    /// Name shown in the picker.
    pub display_name: String,
    /// Effective reasoning effort.
    pub reasoning_effort: Option<String>,
    /// Whether the call asked for fast latency.
    pub fast: bool,
    /// Where the call is in its lifecycle.
    pub status: CallStatusView,
    /// Provider finish reason, when completed.
    pub finish_reason: Option<String>,
    /// When the call row was created.
    pub created_at_ms: i64,
    /// When the request started.
    pub request_started_at_ms: Option<i64>,
    /// When response headers arrived.
    pub response_headers_at_ms: Option<i64>,
    /// When the first response event arrived.
    pub first_event_at_ms: Option<i64>,
    /// When the first non-empty text arrived.
    pub first_text_at_ms: Option<i64>,
    /// When the first valid response event arrived.
    pub first_valid_response_at_ms: Option<i64>,
    /// When the call reached a terminal status.
    pub finished_at_ms: Option<i64>,
    /// Queue time before the request started.
    pub queue_ms: Option<i64>,
    /// Time to the upstream HTTP response headers.
    pub response_headers_ms: Option<i64>,
    /// Time to first text.
    pub ttft_ms: Option<i64>,
    /// Time to first valid response.
    pub ttfr_ms: Option<i64>,
    /// Total duration.
    pub duration_ms: Option<i64>,
    /// Input tokens.
    pub input_tokens: Option<i64>,
    /// Prompt tokens that occupied the context window when reported separately
    /// (for example Anthropic's `input + cache_read + cache_write`).
    pub context_input_tokens: Option<i64>,
    /// Output tokens.
    pub output_tokens: Option<i64>,
    /// Total tokens.
    pub total_tokens: Option<i64>,
    /// Cache-read tokens.
    pub cache_read_tokens: Option<i64>,
    /// Cache-write tokens.
    pub cache_write_tokens: Option<i64>,
    /// Reasoning tokens.
    pub reasoning_tokens: Option<i64>,
    /// What the call cost at the model's configured prices, in US dollars;
    /// absent when the model has no price.
    pub estimated_cost_usd: Option<f64>,
    /// Message count in the projected history.
    pub message_count: i64,
    /// Tool count in the projected prompt.
    pub tool_count: i64,
    /// Request body bytes.
    pub request_bytes: Option<i64>,
    /// Response bytes, including non-detailed metrics.
    pub response_bytes: i64,
    /// Raw network response chunk count.
    pub response_chunk_count: i64,
    /// HTTP status of the first plugin network request.
    pub http_status: Option<i64>,
    /// Error kind, when failed.
    pub error_kind: Option<String>,
    /// Error message, when failed.
    pub error_message: Option<String>,
    /// Whether this call asked to store request and response payloads.
    pub detailed: bool,
    /// Whether the stored request body was replaced because it exceeded the limit.
    pub request_truncated: bool,
    /// Whether later response chunks were omitted after reaching the storage limit.
    pub response_truncated: bool,
}

/// Counts of stored call records.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct CallStorageInfo {
    /// Number of call summaries.
    pub call_count: i64,
    /// Number of stored request payloads.
    pub request_count: i64,
    /// Number of stored response chunks.
    pub chunk_count: i64,
}

/// Call list, detailed-mode setting, and storage counts.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct CallsSnapshot {
    /// Newest calls first.
    pub calls: Vec<CallRecord>,
    /// Whether new calls store request and response payloads.
    pub detailed: bool,
    /// Storage counts.
    pub storage: CallStorageInfo,
    /// Whether a recent read or write failed.
    pub degraded: bool,
}

/// Stored request headers and body for a detailed call.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct CallRequestRecord {
    /// JSON text of the redacted headers.
    pub headers_json: String,
    /// JSON text of the request body.
    pub body_json: String,
    /// Request body bytes.
    pub byte_count: i64,
}

/// One stored response chunk.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct CallChunkRecord {
    /// Sequence number.
    pub seq: i64,
    /// Offset from request start.
    pub received_offset_ms: i64,
    /// Raw chunk text.
    pub data: String,
    /// Chunk bytes.
    pub byte_count: i64,
}

/// Full call, plus optional request and response payloads.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct CallDetail {
    /// Call summary.
    pub call: CallRecord,
    /// Request payload, present only for detailed calls.
    pub request: Option<CallRequestRecord>,
    /// Response chunks in sequence.
    pub chunks: Vec<CallChunkRecord>,
}

fn usage_context_input_tokens(usage: Option<&serde_json::Value>) -> Option<i64> {
    let value = usage?.get("context_input_tokens")?;
    value
        .as_i64()
        .filter(|tokens| *tokens >= 0)
        .or_else(|| value.as_u64().map(crate::saturating::i64_from_u64))
}

impl CallRecord {
    /// Builds the view, preferring the historical `estimated_cost_usd` snapshotted
    /// on the call row and falling back to `fallback_cost_usd` (computed from live
    /// model pricing) when the row predates cost snapshotting or had no price.
    pub(crate) fn from_summary(value: LlmCallSummary, fallback_cost_usd: Option<f64>) -> Self {
        let estimated_cost_usd = value.estimated_cost_usd.or(fallback_cost_usd);
        let context_input_tokens = usage_context_input_tokens(value.usage.as_ref());
        Self {
            call_id: value.call_id,
            run_id: value.run_id,
            conversation_id: value.conversation_id,
            provider_call_index: value.provider_call_index,
            model_hash: value.model_hash,
            provider_type: value.provider_type,
            provider_url: value.provider_url,
            request_type: value.request_type,
            request_url: value.request_url,
            model_id: value.model_id,
            display_name: value.display_name,
            reasoning_effort: value.reasoning_effort,
            fast: value.fast,
            status: value.status.into(),
            finish_reason: value.finish_reason,
            created_at_ms: value.created_at_ms,
            request_started_at_ms: value.request_started_at_ms,
            response_headers_at_ms: value.response_headers_at_ms,
            first_event_at_ms: value.first_event_at_ms,
            first_text_at_ms: value.first_text_at_ms,
            first_valid_response_at_ms: value.first_valid_response_at_ms,
            finished_at_ms: value.finished_at_ms,
            queue_ms: value.queue_ms,
            response_headers_ms: value.response_headers_ms,
            ttft_ms: value.ttft_ms,
            ttfr_ms: value.ttfr_ms,
            duration_ms: value.duration_ms,
            input_tokens: value.input_tokens,
            context_input_tokens,
            output_tokens: value.output_tokens,
            total_tokens: value.total_tokens,
            cache_read_tokens: value.cache_read_tokens,
            cache_write_tokens: value.cache_write_tokens,
            reasoning_tokens: value.reasoning_tokens,
            estimated_cost_usd,
            message_count: value.message_count,
            tool_count: value.tool_count,
            request_bytes: value.request_bytes,
            response_bytes: value.response_bytes,
            response_chunk_count: value.response_chunk_count,
            http_status: value.http_status,
            error_kind: value.error_kind,
            error_message: value.error_message,
            detailed: value.detailed,
            request_truncated: value.request_truncated,
            response_truncated: value.response_truncated,
        }
    }
}

impl From<CallStorage> for CallStorageInfo {
    fn from(value: CallStorage) -> Self {
        Self {
            call_count: value.call_count,
            request_count: value.request_count,
            chunk_count: value.chunk_count,
        }
    }
}

impl From<LlmCallRequest> for CallRequestRecord {
    fn from(value: LlmCallRequest) -> Self {
        Self {
            headers_json: value.headers.to_string(),
            body_json: value.body.to_string(),
            byte_count: value.byte_count,
        }
    }
}

impl From<LlmCallResponseChunk> for CallChunkRecord {
    fn from(value: LlmCallResponseChunk) -> Self {
        Self {
            seq: value.seq,
            received_offset_ms: value.received_offset_ms,
            data: value.data,
            byte_count: value.byte_count,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CallRecord, CallRequestRecord, CallStatus, CallStatusView, LlmCallRequest, LlmCallSummary,
        usage_context_input_tokens,
    };
    use serde_json::json;

    #[test]
    fn extracts_non_negative_context_input_tokens_from_usage_json() {
        assert_eq!(
            usage_context_input_tokens(Some(&serde_json::json!({
                "input_tokens": 50_000,
                "context_input_tokens": 65_000,
            }))),
            Some(65_000),
            "present context_input_tokens must be extracted"
        );
        assert_eq!(
            usage_context_input_tokens(Some(&serde_json::json!({
                "input_tokens": 50_000,
            }))),
            None,
            "absent context_input_tokens must return None"
        );
        assert_eq!(
            usage_context_input_tokens(Some(&serde_json::json!({
                "context_input_tokens": null,
            }))),
            None,
            "null context_input_tokens must return None"
        );
        assert_eq!(
            usage_context_input_tokens(Some(&serde_json::json!({
                "context_input_tokens": -5,
            }))),
            None,
            "negative context_input_tokens must return None"
        );
        assert_eq!(
            usage_context_input_tokens(None),
            None,
            "missing usage JSON must return None"
        );
        for (u, exp) in [
            (json!({"context_input_tokens": u64::MAX}), Some(i64::MAX)),
            (json!({"context_input_tokens": 12.5}), None),
            (json!({"context_input_tokens": "65000"}), None),
            (json!([65_000]), None),
        ] {
            assert_eq!(usage_context_input_tokens(Some(&u)), exp, "{u}");
        }
    }

    #[test]
    fn from_summary_and_request_distinguish_missing_fields_from_zeros() {
        let mut row = LlmCallSummary {
            call_id: "call-1".into(),
            run_id: "run-1".into(),
            conversation_id: "conv-1".into(),
            provider_call_index: 2,
            model_hash: None,
            provider_type: "custom".into(),
            provider_url: "custom://prov".into(),
            request_type: "anthropic".into(),
            request_url: "https://api.example/v1/messages".into(),
            model_id: "claude-sonnet".into(),
            display_name: "Claude Sonnet".into(),
            reasoning_effort: None,
            fast: false,
            status: CallStatus::Running,
            finish_reason: None,
            created_at_ms: 1_700_000_000_000,
            request_started_at_ms: None,
            response_headers_at_ms: None,
            first_event_at_ms: None,
            first_text_at_ms: None,
            first_valid_response_at_ms: None,
            finished_at_ms: None,
            queue_ms: None,
            response_headers_ms: None,
            ttft_ms: None,
            ttfr_ms: None,
            duration_ms: None,
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            usage: None,
            estimated_cost_usd: None,
            message_count: 3,
            tool_count: 1,
            request_bytes: None,
            response_bytes: 0,
            response_chunk_count: 0,
            http_status: None,
            error_kind: None,
            error_message: None,
            detailed: false,
            request_truncated: false,
            response_truncated: false,
        };
        let running = CallRecord::from_summary(row.clone(), None);
        assert_eq!(running.status, CallStatusView::Running);
        assert_eq!(running.provider_type, "custom");
        assert_eq!(running.estimated_cost_usd, None);
        assert_eq!(running.duration_ms, None);
        assert_eq!(running.input_tokens, None);
        assert_eq!(running.context_input_tokens, None);
        assert_eq!(
            (running.response_bytes, running.response_chunk_count),
            (0, 0)
        );
        assert_eq!(
            CallRecord::from_summary(row.clone(), Some(1.5)).estimated_cost_usd,
            Some(1.5)
        );

        (row.status, row.duration_ms, row.input_tokens) = (CallStatus::Completed, Some(0), Some(0));
        (row.estimated_cost_usd, row.usage) = (Some(0.0), Some(json!({"context_input_tokens": 0})));
        let end = CallRecord::from_summary(row, Some(1.5));
        assert_eq!(end.status, CallStatusView::Completed);
        let zeros = [end.duration_ms, end.input_tokens, end.context_input_tokens];
        assert_eq!(zeros, [Some(0); 3], "explicit zeros must be kept");
        assert_eq!(end.estimated_cost_usd, Some(0.0), "$0 snapshot wins");
        let req = CallRequestRecord::from(LlmCallRequest {
            headers: json!({"x-id": "1"}),
            body: json!({}),
            byte_count: 2,
        });
        assert_eq!(req.headers_json, r#"{"x-id":"1"}"#, "headers json");
        assert_eq!((req.body_json.as_str(), req.byte_count), ("{}", 2));
    }
}
