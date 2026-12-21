//! Keeps Cursor Agent traffic on HTTP/1.1 Connect while preserving upstream
//! `ServerConfigResponse` fields for signed-in accounts.

use axum::{
    body::Body,
    extract::Extension,
    http::{Request, Response},
};
use prost::Message;
use serde::Serialize;

use crate::{
    Error, Result,
    backend::proxy,
    harness,
    loop_service::{
        connect_frames::{encode_connect_frame, unwrap_unary_payload},
        upstream_wire::patch_server_config,
    },
};

const HTTP2_CONFIG_FORCE_ALL_DISABLED: i32 = 1;
/// Matches Cursor's `ExperimentRefreshService.MIN_POLL_INTERVAL_MS` (30s) so
/// local model catalog changes propagate via `BootstrapStatsig` without waiting
/// for the default 5-minute model catalog poll.
const CLIENT_STATSIG_POLL_INTERVAL_MS: i32 = 30_000;
const MAX_SERVER_CONFIG_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChatConfig {
    #[prost(int32, optional, tag = "13")]
    #[serde(skip_serializing_if = "Option::is_none")]
    client_statsig_poll_interval_ms: Option<i32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
#[serde(rename_all = "camelCase")]
struct ServerConfigResponse {
    #[prost(message, optional, tag = "5")]
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_config: Option<ChatConfig>,
    #[prost(string, tag = "6")]
    config_version: String,
    #[prost(int32, tag = "7")]
    http2_config: i32,
    #[prost(bool, optional, tag = "28")]
    #[serde(skip_serializing_if = "Option::is_none")]
    cli_sandbox_default_enabled: Option<bool>,
}

/// For real logged-in Cursor tokens, forwards `GetServerConfig` upstream and
/// wire-patches ONLY `http2_config = 1` so all other upstream fields (Bugbot,
/// Tab, Sync, etc.) survive intact. Falls back to the local stub for local-only
/// Cursor tokens or when upstream is unavailable/invalid.
pub async fn get(
    Extension(proxy): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let format = super::ConnectFormat::from_headers(request.headers());
    if harness::request_uses_local_cursor_token(request.headers()) {
        super::read_body(request.into_body()).await?;
        return local_response(format);
    }
    match proxy::forward_buffered(&proxy, request).await {
        Ok(upstream) if upstream.status.is_success() => {
            let patched = match format {
                super::ConnectFormat::Json => patch_upstream_json(upstream),
                super::ConnectFormat::Proto => patch_upstream_proto(upstream),
            };
            match patched {
                Ok(response) => Ok(response),
                Err(error) => {
                    tracing::warn!(%error, "Cursor GetServerConfig upstream payload invalid; using local stub");
                    local_response(format)
                }
            }
        }
        Ok(upstream) => {
            tracing::warn!(status = %upstream.status, "Cursor GetServerConfig upstream rejected request; using local stub");
            local_response(format)
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor GetServerConfig upstream unavailable; using local stub");
            local_response(format)
        }
    }
}

fn patch_upstream_proto(mut upstream: proxy::BufferedResponse) -> Result<Response<Body>> {
    let (framed, payload) = unwrap_unary_payload(&upstream.body, MAX_SERVER_CONFIG_BYTES)?;
    let patched = patch_server_config(
        payload.as_ref(),
        HTTP2_CONFIG_FORCE_ALL_DISABLED,
        CLIENT_STATSIG_POLL_INTERVAL_MS,
    )?;
    let body = if framed {
        upstream.headers.remove("connect-content-encoding");
        encode_connect_frame(0, &patched)?
    } else {
        patched.into()
    };
    Ok(upstream.with_body(body))
}

fn patch_upstream_json(upstream: proxy::BufferedResponse) -> Result<Response<Body>> {
    let mut root: serde_json::Value = serde_json::from_slice(&upstream.body)?;
    let object = root
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("GetServerConfig JSON response must be an object".into()))?;
    object.insert(
        "http2Config".into(),
        serde_json::Value::from(HTTP2_CONFIG_FORCE_ALL_DISABLED),
    );
    let chat_config = object
        .entry("chatConfig")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !chat_config.is_object() {
        *chat_config = serde_json::Value::Object(serde_json::Map::new());
    }
    if let Some(chat_map) = chat_config.as_object_mut() {
        chat_map.insert(
            "clientStatsigPollIntervalMs".into(),
            serde_json::Value::from(CLIENT_STATSIG_POLL_INTERVAL_MS),
        );
    }
    Ok(upstream.with_body(serde_json::to_vec(&root)?.into()))
}

fn local_response(format: super::ConnectFormat) -> Result<Response<Body>> {
    let config = server_config();
    match format {
        super::ConnectFormat::Json => super::json_response(&config),
        super::ConnectFormat::Proto => Ok(super::proto_response(&config)),
    }
}

fn server_config() -> ServerConfigResponse {
    ServerConfigResponse {
        chat_config: Some(ChatConfig {
            client_statsig_poll_interval_ms: Some(CLIENT_STATSIG_POLL_INTERVAL_MS),
        }),
        config_version: "cursor_byok_local_agent_v1".into(),
        http2_config: HTTP2_CONFIG_FORCE_ALL_DISABLED,
        cli_sandbox_default_enabled: Some(true),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use axum::{
        Router,
        body::{Bytes, to_bytes},
        http::{StatusCode, header},
        routing::post,
    };
    use futures_util::stream;

    use super::*;
    use crate::loop_service::upstream_wire::{
        encode_bytes_field, encode_varint_field, scan_fields,
    };

    #[test]
    fn forces_agent_cli_to_use_the_selected_legacy_endpoint() {
        let config = server_config();
        assert_eq!(config.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);
        assert_eq!(config.cli_sandbox_default_enabled, Some(true));
    }

    #[tokio::test]
    async fn forwards_real_token_and_patches_only_http2_config_preserving_unknown_fields() {
        // Simulate an upstream ServerConfigResponse with config_version (tag 6),
        // http2_config = 0 (tag 7), cli_sandbox (tag 28), and unknown Bugbot/Tab/Sync
        // fields (tags 42 and 99) that prost does not model.
        let mut upstream_payload = Vec::new();
        upstream_payload.extend(encode_bytes_field(6, b"upstream-v42"));
        upstream_payload.extend(encode_varint_field(7, 0));
        upstream_payload.extend(encode_varint_field(28, 0));
        upstream_payload.extend(encode_bytes_field(42, b"bugbot-tab-sync-blob"));
        upstream_payload.extend(encode_varint_field(99, 777));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let expected_blob = upstream_payload.clone();
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                "/aiserver.v1.ServerConfigService/GetServerConfig",
                post(move || {
                    let payload = expected_blob.clone();
                    async move { crate::backend::proto_bytes_response(payload) }
                }),
            );
            let _ = axum::serve(listener, app).await;
        });

        let proxy = proxy::CursorProxy::at(&upstream_url);
        let request = Request::post("/aiserver.v1.ServerConfigService/GetServerConfig")
            .header(header::AUTHORIZATION, "Bearer real-cursor-account-token")
            .body(Body::empty())
            .unwrap();
        let response = get(Extension(proxy), request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();

        let decoded = ServerConfigResponse::decode(body.as_ref()).unwrap();
        assert_eq!(decoded.config_version, "upstream-v42");
        assert_eq!(decoded.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);
        assert_eq!(
            decoded
                .chat_config
                .as_ref()
                .and_then(|chat| chat.client_statsig_poll_interval_ms),
            Some(CLIENT_STATSIG_POLL_INTERVAL_MS)
        );
        assert_eq!(decoded.cli_sandbox_default_enabled, Some(false));

        let fields = scan_fields(&body).unwrap();
        let tag42 = fields.iter().find(|field| field.number == 42).unwrap();
        assert_eq!(tag42.value, b"bugbot-tab-sync-blob");
        assert!(fields.iter().any(|field| field.number == 99));

        server.abort();
    }

    #[tokio::test]
    async fn local_token_drains_body_and_returns_local_stub_without_hitting_upstream() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let hit = Arc::new(AtomicBool::new(false));
        let hit_clone = Arc::clone(&hit);
        let server = tokio::spawn(async move {
            let app = Router::new().fallback(move || {
                let hit_clone = Arc::clone(&hit_clone);
                async move {
                    hit_clone.store(true, Ordering::SeqCst);
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            });
            let _ = axum::serve(listener, app).await;
        });

        let drained = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&drained);
        let body = Body::from_stream(stream::once(async move {
            observed.store(true, Ordering::SeqCst);
            Ok::<_, std::convert::Infallible>(Bytes::from_static(b"probe"))
        }));
        let request = Request::post("/aiserver.v1.ServerConfigService/GetServerConfig")
            .header(
                header::AUTHORIZATION,
                crate::backend::local_cursor_authorization_for_test(),
            )
            .body(body)
            .unwrap();
        let response = get(Extension(proxy::CursorProxy::at(&upstream_url)), request)
            .await
            .unwrap();
        assert!(drained.load(Ordering::SeqCst));
        assert!(!hit.load(Ordering::SeqCst));
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let decoded = ServerConfigResponse::decode(bytes).unwrap();
        assert_eq!(decoded.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);
        assert_eq!(decoded.config_version, "cursor_byok_local_agent_v1");
        server.abort();
    }

    #[tokio::test]
    async fn falls_back_to_local_stub_when_upstream_fails() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().fallback(|| async { StatusCode::BAD_GATEWAY });
            let _ = axum::serve(listener, app).await;
        });

        let request = Request::post("/aiserver.v1.ServerConfigService/GetServerConfig")
            .header(header::AUTHORIZATION, "Bearer real-cursor-account-token")
            .body(Body::empty())
            .unwrap();
        let response = get(Extension(proxy::CursorProxy::at(&upstream_url)), request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let decoded = ServerConfigResponse::decode(bytes).unwrap();
        assert_eq!(decoded.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);
        server.abort();
    }
}
