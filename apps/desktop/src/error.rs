//! Shared errors for the local loop backend.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything the local loop can fail with, plus how it maps onto HTTP.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Protocol(String),
    #[error("{0}")]
    Provider(String),
    #[error("run was cancelled")]
    Cancelled,
    #[error("timeout: {0}")]
    Timeout(String),
    #[error("busy: {0}")]
    Busy(String),
    #[error("{0}")]
    NotFound(String),
    /// An internal runtime task or bridge failed.
    #[error("{0}")]
    Runtime(String),
    /// A storage operation failed and the message is all there is to say.
    #[error("{0}")]
    Storage(String),
    /// A provider answered with a non-2xx status.
    #[error("HTTP {status}: {body}")]
    HttpStatus { status: u16, body: String },
    #[error(transparent)]
    Decode(#[from] prost::DecodeError),
    #[error(transparent)]
    Encode(#[from] prost::EncodeError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{}", format_error_chain(.0))]
    Http(#[from] reqwest::Error),
    /// SQLite failed; `context` says which operation it was.
    #[error("storage error while {context}: {source}")]
    Database {
        context: &'static str,
        #[source]
        source: sqlx::Error,
    },
    /// An operation failed for a reason the caller can only log; `context` says
    /// which operation, and the cause keeps its source chain.
    #[error("{context}: {source}")]
    Context {
        context: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// Formats an error together with its `source()` chain so transport failures
/// like `reqwest::Error` surface the root cause (DNS, TLS, reset, EOF) instead
/// of only `error sending request for url (...)`.
fn format_error_chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut current = error.source();
    while let Some(source) = current {
        message.push_str(": ");
        message.push_str(&source.to_string());
        current = source.source();
    }
    message
}

impl Error {
    /// Wraps a foreign failure with the operation that produced it, keeping the
    /// cause reachable through [`std::error::Error::source`].
    pub(crate) fn context(
        context: String,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::Context {
            context,
            source: Box::new(source),
        }
    }

    /// Wraps a SQLite failure with the statement or transaction it came from,
    /// so the log line names the operation instead of "a call-record query".
    pub(crate) fn database(context: &'static str, source: sqlx::Error) -> Self {
        Self::Database { context, source }
    }
}

impl From<sqlx::Error> for Error {
    /// Fallback for the `?` sites that map rows or run schema statements, where
    /// the enclosing function already names the operation. Statement sites in
    /// the call store go through `CallStore::fail` and carry a precise context.
    fn from(source: sqlx::Error) -> Self {
        Self::Database {
            context: "accessing the call-record database",
            source,
        }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Config(_) | Self::Protocol(_) | Self::Decode(_) | Self::Json(_) => {
                StatusCode::BAD_REQUEST
            }
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Provider(_) | Self::Http(_) | Self::HttpStatus { .. } => StatusCode::BAD_GATEWAY,
            Self::Cancelled => StatusCode::CONFLICT,
            Self::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
            Self::Busy(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Encode(_)
            | Self::Io(_)
            | Self::Storage(_)
            | Self::Database { .. }
            | Self::Context { .. }
            | Self::Runtime(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        tracing::warn!(%status, error = %self, "local loop request failed");
        let code = match status {
            StatusCode::BAD_REQUEST => "invalid_argument",
            StatusCode::NOT_FOUND => "not_found",
            StatusCode::CONFLICT => "aborted",
            StatusCode::GATEWAY_TIMEOUT => "deadline_exceeded",
            StatusCode::TOO_MANY_REQUESTS => "resource_exhausted",
            StatusCode::BAD_GATEWAY => "unavailable",
            _ => "internal",
        };
        let is_upstream_http = matches!(self, Self::Http(_) | Self::HttpStatus { .. });
        let response = (
            status,
            Json(serde_json::json!({ "code": code, "message": self.to_string() })),
        )
            .into_response();
        #[cfg(feature = "cursor-capture")]
        let response = {
            let mut response = response;
            if is_upstream_http {
                response.headers_mut().insert(
                    crate::harness::ROUTE_HEADER,
                    axum::http::HeaderValue::from_static("upstream"),
                );
            }
            response
        };
        #[cfg(not(feature = "cursor-capture"))]
        let _ = is_upstream_http;
        response
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderValue, header};
    use axum::{body::to_bytes, response::IntoResponse};

    use super::{Error, format_error_chain};

    #[derive(Debug, thiserror::Error)]
    #[error("outer")]
    struct Outer(#[source] Inner);

    #[derive(Debug, thiserror::Error)]
    #[error("inner cause")]
    struct Inner;

    #[test]
    fn format_error_chain_appends_nested_sources() {
        let error = Outer(Inner);
        assert_eq!(format_error_chain(&error), "outer: inner cause");
    }

    #[tokio::test]
    async fn local_errors_map_to_expected_http_responses() {
        let db_cause = sqlx::Error::RowNotFound;
        let db_msg = format!("storage error while saving call: {db_cause}");
        let json_type = HeaderValue::from_static("application/json");
        for (error, status, code, message) in [
            (
                Error::Config("bad config".into()),
                400,
                "invalid_argument",
                "bad config",
            ),
            (
                Error::Timeout("route wait".into()),
                504,
                "deadline_exceeded",
                "timeout: route wait",
            ),
            (Error::Cancelled, 409, "aborted", "run was cancelled"),
            (
                Error::Busy("queue full".into()),
                429,
                "resource_exhausted",
                "busy: queue full",
            ),
            (Error::NotFound("no run".into()), 404, "not_found", "no run"),
            (Error::Storage("locked".into()), 500, "internal", "locked"),
            (
                Error::database("saving call", sqlx::Error::RowNotFound),
                500,
                "internal",
                db_msg.as_str(),
            ),
        ] {
            let response = error.into_response();
            assert_eq!(response.status().as_u16(), status, "{code} status");
            let headers = response.headers();
            let content_type = headers.get(header::CONTENT_TYPE);
            assert_eq!(content_type, Some(&json_type), "{code} content-type");
            #[cfg(feature = "cursor-capture")]
            assert!(
                headers.get(crate::harness::ROUTE_HEADER).is_none(),
                "{code} route"
            );
            let bytes = to_bytes(response.into_body(), 4096)
                .await
                .expect("read body");
            let parsed: serde_json::Value = serde_json::from_slice(&bytes).expect("parse json");
            let expected = serde_json::json!({ "code": code, "message": message });
            assert_eq!(parsed, expected, "{code} body");
        }
    }
}
