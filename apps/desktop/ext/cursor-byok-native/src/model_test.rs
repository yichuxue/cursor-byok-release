use cursor_server::control::ModelConnectivityResult;
use nsh_core::prelude::*;

use crate::runtime::gateway_error;

#[derive(JsObject, Debug, PartialEq)]
pub struct ModelTestReceipt {
    pub call_id: String,
    pub status: String,
    pub issue: Option<String>,
    pub metrics: Option<ModelTestMetrics>,
}

#[derive(JsObject, Debug, PartialEq)]
pub struct ModelTestMetrics {
    pub duration_ms: i64,
    pub first_valid_response_ms: Option<i64>,
    pub output_tokens: String,
    pub tokens_estimated: bool,
    pub tokens_per_second: Option<f64>,
}

impl From<ModelConnectivityResult> for ModelTestMetrics {
    fn from(result: ModelConnectivityResult) -> Self {
        let speed = result.tokens_per_second;
        Self {
            duration_ms: i64::try_from(result.duration_ms).unwrap_or(i64::MAX),
            first_valid_response_ms: result
                .first_valid_response_ms
                .and_then(|value| i64::try_from(value).ok()),
            output_tokens: result.output_tokens.to_string(),
            tokens_estimated: result.tokens_estimated,
            tokens_per_second: (result.duration_ms > 0 && speed.is_finite() && speed >= 0.0)
                .then_some(speed),
        }
    }
}

impl ModelTestReceipt {
    pub(crate) fn cancelled(call_id: String) -> Self {
        Self {
            call_id,
            status: "cancelled".into(),
            issue: None,
            metrics: None,
        }
    }
}

impl From<cursor_server::control::ModelTestReceipt> for ModelTestReceipt {
    fn from(receipt: cursor_server::control::ModelTestReceipt) -> Self {
        let call_id = receipt.call_id;
        match receipt.result {
            Ok(metrics) => Self {
                call_id,
                status: "ok".into(),
                issue: None,
                metrics: Some(metrics.into()),
            },
            Err(cursor_server::Error::Cancelled) => Self::cancelled(call_id),
            Err(error) => Self {
                call_id,
                status: "failed".into(),
                issue: Some(gateway_error(error, "model test failed").into()),
                metrics: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_projection_preserves_counts_and_omits_content_and_invalid_rates() {
        for (duration_ms, tokens_per_second) in [(0, 0.0), (1, f64::INFINITY), (2, -1.0)] {
            let metrics = ModelTestMetrics::from(ModelConnectivityResult {
                duration_ms,
                first_valid_response_ms: None,
                tokens_estimated: true,
                output_tokens: u64::MAX,
                tokens_per_second,
                output: "private test text".into(),
            });
            assert_eq!(metrics.output_tokens, "18446744073709551615");
            assert!(metrics.tokens_estimated);
            assert_eq!(metrics.tokens_per_second, None);
            assert_eq!(metrics.first_valid_response_ms, None);
            assert!(!format!("{metrics:?}").contains("private test text"));
        }
    }
}
