use std::{sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::{FromRequest, Request},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::StreamExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zeroize::Zeroizing;

use super::{api_error, ApiState};

#[derive(Clone)]
pub(crate) struct LocalAccess {
    pub key: Arc<Zeroizing<String>>,
    pub invocations: Arc<Semaphore>,
}

#[derive(Clone)]
pub(super) enum Access {
    Stored,
    Local(LocalAccess),
}

impl ApiState {
    pub(super) fn local(&self) -> bool {
        matches!(self.access, Access::Local(_))
    }

    pub(super) async fn authorize(&self, headers: &HeaderMap) -> Result<(), Box<Response>> {
        if self.shutdown.is_cancelled() {
            return Err(Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()));
        }
        let granted = match &self.access {
            Access::Local(access) => has_access(headers, &access.key),
            Access::Stored => match self.store.active_external_api_key().await {
                Ok(Some(key)) => has_access(headers, &Zeroizing::new(key)),
                Ok(None) => {
                    return Err(Box::new(api_error(
                        StatusCode::FORBIDDEN,
                        "external API is disabled",
                    )))
                }
                Err(_) => {
                    return Err(Box::new(api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "external API credentials unavailable",
                    )))
                }
            },
        };
        if !granted {
            return Err(Box::new(api_error(
                StatusCode::UNAUTHORIZED,
                "invalid API key",
            )));
        }
        Ok(())
    }

    pub(super) async fn accept(
        &self,
        request: Request,
    ) -> Result<(HeaderMap, Value, Option<OwnedSemaphorePermit>), Box<Response>> {
        self.authorize(request.headers()).await?;
        let permit = match &self.access {
            Access::Stored => None,
            Access::Local(access) => Some(access.invocations.clone().try_acquire_owned().map_err(
                |_| {
                    Box::new(api_error(
                        StatusCode::TOO_MANY_REQUESTS,
                        "gateway is at capacity",
                    ))
                },
            )?),
        };
        let headers = forward_headers(request.headers());
        let Json(body) = tokio::time::timeout(
            Duration::from_secs(30),
            Json::<Value>::from_request(request, &()),
        )
        .await
        .map_err(|_| Box::new(StatusCode::REQUEST_TIMEOUT.into_response()))?
        .map_err(|error| Box::new(error.into_response()))?;
        Ok((headers, body, permit))
    }
}

pub(super) fn has_access(headers: &HeaderMap, key: &str) -> bool {
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(strip_bearer_prefix)
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok())
        })
        .unwrap_or_default();
    if supplied.is_empty() || key.is_empty() {
        return false;
    }
    let supplied_digest = Sha256::digest(supplied.as_bytes());
    let key_digest = Sha256::digest(key.as_bytes());
    bool::from(supplied_digest.as_slice().ct_eq(key_digest.as_slice()))
}

fn strip_bearer_prefix(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token)
}

pub(super) fn forward_headers(headers: &HeaderMap) -> HeaderMap {
    let mut upstream = HeaderMap::new();
    for name in [
        "accept",
        "anthropic-version",
        "anthropic-beta",
        "openai-beta",
    ] {
        if let Some(value) = headers.get(name) {
            upstream.insert(name, value.clone());
        }
    }
    upstream
}

pub(super) fn local_response(mut response: Response) -> Response {
    if response.status().is_redirection() {
        return api_error(StatusCode::BAD_GATEWAY, "provider redirect rejected");
    }
    if !response.status().is_success() {
        return api_error(response.status(), "model request failed");
    }
    let content_type = response.headers().get(header::CONTENT_TYPE).cloned();
    response.headers_mut().clear();
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    response
}

pub(super) fn hold(permit: OwnedSemaphorePermit, mut response: Response) -> Response {
    if !response.status().is_success() {
        response
            .headers_mut()
            .insert("x-should-retry", header::HeaderValue::from_static("false"));
    }
    response.map(|body| {
        Body::from_stream(async_stream::stream! {
            let _permit = permit;
            let mut stream = body.into_data_stream();
            while let Some(chunk) = stream.next().await {
                yield chunk;
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use axum::http::{header, HeaderMap, HeaderValue};

    use super::has_access;

    #[test]
    fn bearer_scheme_is_case_insensitive_and_key_comparison_rejects_mismatches() {
        let key = "synthetic-external-api-key-0123456789";
        for auth in [
            format!("Bearer {key}"),
            format!("bearer {key}"),
            format!("BEARER {key}"),
            format!("BeArEr {key}"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&auth).unwrap());
            assert!(has_access(&headers, key), "{auth}");
        }
        let mut x_api_key = HeaderMap::new();
        x_api_key.insert("x-api-key", HeaderValue::from_str(key).unwrap());
        assert!(has_access(&x_api_key, key));

        for invalid in [
            format!("Basic {key}"),
            format!("Bearer {key}-extra"),
            "Bearer short".to_owned(),
            "Bearer ".to_owned(),
            key.to_owned(),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::AUTHORIZATION,
                HeaderValue::from_str(&invalid).unwrap(),
            );
            assert!(!has_access(&headers, key), "{invalid}");
        }
        assert!(!has_access(&x_api_key, ""));
    }
}
