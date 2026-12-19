use cursor_server::{
    model::SendState,
    store::{CallFilter, CallMetric, CallSearchMode, blank_call_identifier},
};
use nsh_core::prelude::*;

use crate::runtime::Runtime;

#[derive(JsObject)]
pub struct CallScope {
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub model_ids: Vec<String>,
}

#[derive(JsObject)]
pub struct CallQuery {
    pub page: i64,
    pub page_size: i64,
    pub status: String,
    pub source: Option<String>,
    pub metric: Option<String>,
    pub search: String,
    pub search_mode: Option<String>,
    pub routes: Vec<String>,
    pub scope: Option<CallScope>,
}

impl CallQuery {
    pub(crate) fn filter(&self) -> Result<CallFilter<'_>, String> {
        let search_mode = match self.search_mode.as_deref() {
            None => CallSearchMode::Text,
            Some(_) if blank_call_identifier(&self.search) || !self.routes.is_empty() => {
                return Err("invalid call search".into());
            }
            Some("call_id") => CallSearchMode::CallId,
            Some("session_id") => CallSearchMode::SessionId,
            Some(_) => return Err("invalid call search".into()),
        };
        let metric = match self.metric.as_deref() {
            None => None,
            Some("tokens") => Some(CallMetric::Tokens),
            Some("cache_hit") => Some(CallMetric::CacheHit),
            Some("cost") => Some(CallMetric::Cost),
            Some("tokens_missing") => Some(CallMetric::TokensMissing),
            Some("cache_hit_missing") => Some(CallMetric::CacheHitMissing),
            Some("cost_missing") => Some(CallMetric::CostMissing),
            Some(_) => return Err("invalid call metric".into()),
        };
        let (range, model_ids) = match &self.scope {
            Some(scope) => {
                let range = match (scope.start_ms, scope.end_ms) {
                    (Some(start), Some(end)) => {
                        crate::overview::validate_range(start, end)?;
                        Some(start..end)
                    }
                    (None, None) if !scope.model_ids.is_empty() => None,
                    _ => return Err("invalid call range".into()),
                };
                (range, scope.model_ids.as_slice())
            }
            None => (None, &[][..]),
        };
        Ok(CallFilter {
            status: (self.status != "all").then_some(self.status.as_str()),
            source: self.source.as_deref(),
            metric,
            search: &self.search,
            search_mode,
            routes: &self.routes,
            range,
            model_ids,
        })
    }
}

#[derive(JsObject)]
pub struct CallPage {
    pub page: i64,
    pub total: i64,
    pub calls: Vec<CallRow>,
}

#[derive(JsObject)]
pub struct CallRow {
    pub id: String,
    pub model: String,
    pub response_model_id: Option<String>,
    pub destination: Option<String>,
    pub protocol: String,
    pub selection_reason: Option<String>,
    pub reasoning_effort: Option<String>,
    pub fast: Option<bool>,
    pub context_window_tokens: Option<i32>,
    pub ttft_ms: Option<i64>,
    pub http_status: Option<i64>,
    pub status: String,
    pub send_state: String,
    pub created_ms: i64,
    pub duration_ms: i64,
    pub input_tokens: i64,
    pub fresh_input_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub output_tokens: i64,
    pub total_tokens: Option<i64>,
    pub input_per_million: Option<f64>,
    pub output_per_million: Option<f64>,
    pub cache_read_per_million: Option<f64>,
    pub cache_write_per_million: Option<f64>,
    pub estimated_cost_usd: f64,
    pub route: String,
    pub conversation_id: String,
}

#[derive(JsObject)]
pub struct CallAttempt {
    pub id: String,
    pub number: i64,
    pub channel_grant_id: Option<String>,
    pub status: String,
    pub send_state: String,
    pub destination: Option<String>,
    pub protocol: String,
    pub model_id: String,
    pub response_model_id: Option<String>,
    pub max_output_tokens: Option<i32>,
    pub created_at_ms: Option<i64>,
    pub started_at_ms: Option<i64>,
    pub response_at_ms: Option<i64>,
    pub first_event_at_ms: Option<i64>,
    pub first_text_at_ms: Option<i64>,
    pub finished_at_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub ttfb_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
    pub http_status: Option<i64>,
    pub finish_reason: Option<String>,
    pub error_kind: Option<String>,
    pub input_tokens: Option<i64>,
    pub fresh_input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    pub input_per_million: Option<f64>,
    pub output_per_million: Option<f64>,
    pub cache_read_per_million: Option<f64>,
    pub cache_write_per_million: Option<f64>,
    pub estimated_cost_usd: Option<f64>,
}

fn amount(value: Option<f64>) -> Option<f64> {
    value.filter(|amount| amount.is_finite() && *amount >= 0.0)
}

fn nonnegative(value: Option<i64>) -> Option<i64> {
    value.filter(|number| *number >= 0)
}

fn token_limit(value: Option<i64>) -> Option<i32> {
    i32::try_from(value?).ok().filter(|limit| *limit > 0)
}

fn context_window(route: &str, value: Option<i64>) -> Option<i32> {
    if route == "cursor_official" {
        return None;
    }
    token_limit(value)
}

fn sent_output_limit(state: SendState, value: Option<i64>) -> Option<i32> {
    match state {
        SendState::SendStarted | SendState::ResponseReceived => token_limit(value),
        SendState::FailedBeforeSend | SendState::Unknown => None,
    }
}

fn grant_id(value: Option<i64>, other: Option<i64>) -> Option<String> {
    match (value, other) {
        (Some(id), None) if id > 0 => Some(id.to_string()),
        _ => None,
    }
}

fn attempt_error(value: Option<String>) -> Option<String> {
    value.filter(|kind| {
        matches!(
            kind.as_str(),
            "model_revoked"
                | "configuration"
                | "provider"
                | "store"
                | "internal"
                | "timeout"
                | "capacity"
        )
    })
}

fn attempt_finish_reason(value: Option<String>) -> Option<String> {
    value.filter(|reason| matches!(reason.as_str(), "stop" | "length" | "tool_use"))
}

fn send_state(state: SendState) -> String {
    match state {
        SendState::FailedBeforeSend => "failed_before_send",
        SendState::SendStarted => "send_started",
        SendState::ResponseReceived => "response_received",
        SendState::Unknown => "unknown",
    }
    .into()
}

impl Runtime {
    pub async fn call_attempts(&self, id: String) -> Result<Vec<CallAttempt>, String> {
        let gateway = self.gateway().await?;
        let attempts = gateway
            .control()
            .call_attempts(&id)
            .await
            .map_err(|_| "call attempts unavailable")?;
        Ok(attempts
            .into_iter()
            .map(|attempt| CallAttempt {
                id: attempt.attempt_id,
                number: attempt.attempt_index,
                channel_grant_id: grant_id(attempt.channel_grant_id, attempt.deployment_grant_id),
                status: attempt.status,
                send_state: send_state(attempt.send_state),
                destination: attempt.destination,
                protocol: attempt.protocol,
                model_id: attempt.model_id,
                response_model_id: attempt.response_model_id,
                max_output_tokens: sent_output_limit(attempt.send_state, attempt.max_output_tokens),
                created_at_ms: nonnegative(Some(attempt.created_at_ms)),
                started_at_ms: nonnegative(attempt.request_started_at_ms),
                response_at_ms: nonnegative(attempt.response_headers_at_ms),
                first_event_at_ms: nonnegative(attempt.first_event_at_ms),
                first_text_at_ms: nonnegative(attempt.first_text_at_ms),
                finished_at_ms: nonnegative(attempt.finished_at_ms),
                duration_ms: nonnegative(attempt.duration_ms),
                ttfb_ms: nonnegative(attempt.ttfb_ms),
                ttft_ms: nonnegative(attempt.ttft_ms),
                http_status: attempt.http_status,
                finish_reason: attempt_finish_reason(attempt.finish_reason),
                error_kind: attempt_error(attempt.error_kind),
                input_tokens: nonnegative(attempt.input_tokens),
                fresh_input_tokens: nonnegative(attempt.fresh_input_tokens),
                output_tokens: nonnegative(attempt.output_tokens),
                total_tokens: nonnegative(attempt.total_tokens),
                cache_read_tokens: nonnegative(attempt.cache_read_tokens),
                cache_write_tokens: nonnegative(attempt.cache_write_tokens),
                reasoning_tokens: nonnegative(attempt.reasoning_tokens),
                input_per_million: amount(attempt.input_per_million),
                output_per_million: amount(attempt.output_per_million),
                cache_read_per_million: amount(attempt.cache_read_per_million),
                cache_write_per_million: amount(attempt.cache_write_per_million),
                estimated_cost_usd: amount(attempt.estimated_cost_usd),
            })
            .collect())
    }

    pub async fn call_page(&self, query: CallQuery) -> Result<CallPage, String> {
        let filter = query.filter()?;
        let gateway = self.gateway().await?;
        let result = gateway
            .control()
            .call_page(query.page, query.page_size, filter)
            .await
            .map_err(|_| "call history unavailable")?;
        Ok(CallPage {
            page: result.page,
            total: result.total,
            calls: result
                .calls
                .into_iter()
                .map(|call| CallRow {
                    id: call.call_id,
                    model: call.model_id,
                    response_model_id: call.response_model_id,
                    destination: call.destination,
                    protocol: call.protocol,
                    selection_reason: call.selection_reason.map(|reason| reason.as_str().into()),
                    reasoning_effort: call.reasoning_effort,
                    fast: call.fast,
                    context_window_tokens: context_window(&call.route, call.context_window_tokens),
                    ttft_ms: nonnegative(call.ttft_ms),
                    http_status: call.http_status,
                    status: call.status,
                    send_state: send_state(call.send_state),
                    created_ms: call.created_at_ms,
                    duration_ms: call.duration_ms.unwrap_or(-1),
                    input_tokens: call.input_tokens.unwrap_or(-1),
                    fresh_input_tokens: call.fresh_input_tokens,
                    cache_read_tokens: call.cache_read_tokens,
                    cache_write_tokens: call.cache_write_tokens,
                    output_tokens: call.output_tokens.unwrap_or(-1),
                    total_tokens: call.total_tokens,
                    input_per_million: amount(call.input_per_million),
                    output_per_million: amount(call.output_per_million),
                    cache_read_per_million: amount(call.cache_read_per_million),
                    cache_write_per_million: amount(call.cache_write_per_million),
                    estimated_cost_usd: amount(call.estimated_cost_usd).unwrap_or(-1.0),
                    route: call.route,
                    conversation_id: call.conversation_id,
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SendState, attempt_error, attempt_finish_reason, context_window, grant_id, nonnegative,
        sent_output_limit,
    };

    #[test]
    fn context_windows_require_a_positive_supported_snapshot_and_never_describe_official_traces() {
        assert_eq!(context_window("model_test", None), None);
        for invalid in [i64::MIN, -1, 0, i64::from(i32::MAX) + 1, i64::MAX] {
            assert_eq!(context_window("model_test", Some(invalid)), None);
        }
        for tokens in [1, 131_072, i32::MAX] {
            let value = Some(i64::from(tokens));
            assert_eq!(context_window("cursor_editor", value), Some(tokens));
            assert_eq!(context_window("cursor_official", value), None);
        }
    }

    #[test]
    fn output_limits_require_a_sent_attempt_and_a_positive_supported_value() {
        for state in [SendState::Unknown, SendState::FailedBeforeSend] {
            assert_eq!(sent_output_limit(state, Some(8192)), None);
        }
        for state in [SendState::SendStarted, SendState::ResponseReceived] {
            assert_eq!(sent_output_limit(state, None), None);
            for invalid in [i64::MIN, -1, 0, i64::from(i32::MAX) + 1, i64::MAX] {
                assert_eq!(sent_output_limit(state, Some(invalid)), None);
            }
            for valid in [1, 8192, i32::MAX] {
                assert_eq!(
                    sent_output_limit(state, Some(i64::from(valid))),
                    Some(valid)
                );
            }
        }
    }

    #[test]
    fn timeline_keeps_zero_and_omits_negative_or_missing_observations() {
        for invalid in [None, Some(-1), Some(i64::MIN)] {
            assert_eq!(nonnegative(invalid), None);
        }
        for known in [0, 1, 1_797_455_891_123] {
            assert_eq!(nonnegative(Some(known)), Some(known));
        }
    }

    #[test]
    fn grant_ids_are_positive_decimal_strings_even_above_js_safe_integer() {
        for unknown in [None, Some(i64::MIN), Some(-1), Some(0)] {
            assert_eq!(grant_id(unknown, None), None);
        }
        for id in [1, 9_007_199_254_740_993, i64::MAX] {
            assert_eq!(grant_id(Some(id), None), Some(id.to_string()));
        }
    }

    #[test]
    fn conflicting_channel_and_deployment_grants_hide_both_ids() {
        for (channel, deployment) in [(1, 2), (1, 1), (0, 2), (1, -1), (i64::MAX, 1)] {
            assert_eq!(grant_id(Some(channel), Some(deployment)), None);
            assert_eq!(grant_id(Some(deployment), Some(channel)), None);
        }
    }

    #[test]
    fn attempt_outcomes_accept_only_known_codes() {
        for reason in ["stop", "length", "tool_use"] {
            let value = Some(reason.to_owned());
            assert_eq!(attempt_finish_reason(value.clone()), value);
        }
        for kind in [
            "model_revoked",
            "configuration",
            "provider",
            "store",
            "internal",
            "timeout",
            "capacity",
        ] {
            let value = Some(kind.to_owned());
            assert_eq!(attempt_error(value.clone()), value);
        }
        for raw in [
            "provider: arbitrary text",
            "capacity: plugin details",
            "capacity ",
            "Capacity",
            "stop with details",
            "",
            "unknown",
        ] {
            assert_eq!(attempt_finish_reason(Some(raw.into())), None);
            assert_eq!(attempt_error(Some(raw.into())), None);
        }
        assert_eq!(attempt_finish_reason(None), None);
        assert_eq!(attempt_error(None), None);
    }
}
