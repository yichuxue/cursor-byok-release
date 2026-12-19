//! Keeps Cursor Agent traffic on the endpoint selected with `agent -e`.
use axum::{
    body::{to_bytes, Body},
    extract::Extension,
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use prost::Message;

use crate::{
    api::cursor::proxy::{self, CursorProxy},
    local_app, Error, Result,
};

const HTTP2_CONFIG_FORCE_ALL_DISABLED: i32 = 1;
const MAX_UNARY_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, PartialEq, Message)]
struct ServerConfigResponse {
    #[prost(string, tag = "6")]
    config_version: String,
    #[prost(int32, tag = "7")]
    http2_config: i32,
    #[prost(bool, optional, tag = "28")]
    cli_sandbox_default_enabled: Option<bool>,
}

pub async fn get(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    if !local_app::request_uses_local_cursor_token(request.headers()) {
        return proxy::forward(Extension(proxy), request).await;
    }
    to_bytes(request.into_body(), MAX_UNARY_BODY_BYTES)
        .await
        .map_err(|error| Error::Protocol(format!("cannot read request body: {error}")))?;
    let payload = server_config().encode_to_vec();
    let length = payload.len();
    let mut response = Response::new(Body::from(payload));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        length
            .to_string()
            .parse()
            .expect("body length is always a valid header value"),
    );
    Ok(response)
}

fn server_config() -> ServerConfigResponse {
    ServerConfigResponse {
        config_version: "cursor_byok_local_agent_v1".into(),
        http2_config: HTTP2_CONFIG_FORCE_ALL_DISABLED,
        cli_sandbox_default_enabled: Some(true),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    use axum::{body::Bytes, routing::post, Router};
    use futures_util::stream;

    use super::*;
    use crate::{network::NetworkClients, store::Store};

    #[test]
    fn forces_agent_cli_to_use_the_selected_legacy_endpoint() {
        let config = server_config();
        assert_eq!(config.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);
        assert_eq!(config.cli_sandbox_default_enabled, Some(true));
    }

    #[tokio::test]
    async fn forwards_non_local_tokens_and_drains_local_requests() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            dir.path().join("server_config.db").display()
        ))
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route(
                "/aiserver.v1.ServerConfigService/GetServerConfig",
                post(|| async { (StatusCode::OK, "from-upstream") }),
            );
            axum::serve(listener, app).await.unwrap();
        });
        let proxy = CursorProxy::with_upstream(NetworkClients::new(store.clone()), upstream_url);

        // Non-local Cursor token forwards upstream.
        let official_req = Request::post("/aiserver.v1.ServerConfigService/GetServerConfig")
            .header(header::AUTHORIZATION, "Bearer official-token")
            .body(Body::empty())
            .unwrap();
        let official_resp = get(Extension(proxy.clone()), official_req).await.unwrap();
        assert_eq!(official_resp.status(), StatusCode::OK);
        let official_body = to_bytes(official_resp.into_body(), 1024).await.unwrap();
        assert_eq!(official_body, "from-upstream");

        // Local token drains body and returns local protobuf config.
        let drained = Arc::new(AtomicBool::new(false));
        let observed = drained.clone();
        let body = Body::from_stream(stream::once(async move {
            observed.store(true, Ordering::SeqCst);
            Ok::<_, std::convert::Infallible>(Bytes::from_static(b"probe"))
        }));
        let local_req = Request::post("/aiserver.v1.ServerConfigService/GetServerConfig")
            .header(
                header::AUTHORIZATION,
                crate::local_app::local_cursor_authorization(),
            )
            .body(body)
            .unwrap();
        let local_resp = get(Extension(proxy), local_req).await.unwrap();
        assert!(drained.load(Ordering::SeqCst));
        assert_eq!(local_resp.status(), StatusCode::OK);
        let local_body = to_bytes(local_resp.into_body(), 1024).await.unwrap();
        let decoded = ServerConfigResponse::decode(local_body).unwrap();
        assert_eq!(decoded.http2_config, HTTP2_CONFIG_FORCE_ALL_DISABLED);

        server.abort();
        store.close().await;
    }
}
