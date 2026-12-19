use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axum::{
    extract::Request,
    http::{header, StatusCode},
    middleware::map_request,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;

use super::{client, code, open};
use crate::{
    app::DesktopGateway,
    model::{ChannelInput, ProviderType, SendState},
};

const PRIVATE: &str = "provider-private-diagnostic";
const MODEL: &str = "local-rejection/responses-model";

async fn reject(Json(body): Json<Value>) -> Response {
    let status = StatusCode::from_bytes(body["input"].as_str().unwrap().as_bytes()).unwrap();
    let mut response = (
        status,
        [
            ("x-provider-diagnostic", PRIVATE),
            ("set-cookie", "session=provider-private-diagnostic"),
            ("x-should-retry", "true"),
            ("retry-after", "0"),
        ],
        Json(json!({"error":{"message":PRIVATE}})),
    )
        .into_response();
    if status.is_redirection() {
        response.headers_mut().insert(
            header::LOCATION,
            header::HeaderValue::from_static("/provider-private-diagnostic"),
        );
    }
    response
}

struct Endpoint {
    request: reqwest::RequestBuilder,
    sends: Arc<AtomicUsize>,
    _server: AbortOnDropHandle<()>,
}

async fn start(gateway: &DesktopGateway) -> Endpoint {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let sends = Arc::new(AtomicUsize::default());
    let counter = sends.clone();
    let supplier = Router::new()
        .route("/v1/responses", post(reject))
        .fallback(|| async { StatusCode::OK })
        .layer(map_request(move |request: Request| {
            counter.fetch_add(1, Ordering::SeqCst);
            std::future::ready(request)
        }));
    let server = tokio::spawn(async move { axum::serve(listener, supplier).await.unwrap() });
    gateway
        .control()
        .save_channel(
            ChannelInput {
                id: None,
                name: "local-rejection".into(),
                protocol: ProviderType::OpenAiResponses,
                base_url: format!("http://{address}"),
                use_full_url: false,
                api_key: code(),
            },
            &["responses-model".into()],
        )
        .await
        .unwrap();
    let key = code();
    let active = gateway
        .configure_external_api(true, 0, key.clone())
        .await
        .unwrap();
    let port = active.listening_port.unwrap();
    Endpoint {
        request: client()
            .post(format!("http://127.0.0.1:{port}/byok/v1/responses"))
            .bearer_auth(key),
        sends,
        _server: AbortOnDropHandle::new(server),
    }
}

#[tokio::test]
async fn native_background_responses_are_rejected_before_call_registration_or_send() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = open(&directory).await;
    let endpoint = start(&gateway).await;
    for stream in [false, true] {
        let response = endpoint
            .request
            .try_clone()
            .unwrap()
            .json(&json!({"model":MODEL,"input":"401","stream":stream,"background":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert!(gateway.control().calls(1).await.unwrap().is_empty());
    gateway.close().await;
    assert_eq!(endpoint.sends.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn native_provider_errors_are_private_without_redirects_or_retries() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = open(&directory).await;
    let endpoint = start(&gateway).await;
    let cases = [
        (401, 401, false),
        (429, 429, true),
        (500, 500, false),
        (503, 503, true),
        (302, 502, false),
        (307, 502, true),
    ];
    for (index, (upstream, expected, stream)) in cases.into_iter().enumerate() {
        let response = endpoint
            .request
            .try_clone()
            .unwrap()
            .json(&json!({"model":MODEL,"input":upstream.to_string(),"stream":stream,"background":false}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), expected);
        let headers = response.headers();
        assert_eq!(headers.get_all("x-should-retry").iter().count(), 1);
        assert_eq!(headers["x-should-retry"], "false");
        for name in [
            "x-provider-diagnostic",
            "set-cookie",
            "retry-after",
            "location",
        ] {
            assert!(!headers.contains_key(name), "forwarded {name}");
        }
        for value in headers.values() {
            assert!(!value.to_str().unwrap_or_default().contains(PRIVATE));
        }
        assert!(!response.text().await.unwrap().contains(PRIVATE));
        assert_eq!(endpoint.sends.load(Ordering::SeqCst), index + 1);
    }
    let control = gateway.control();
    let calls = control.calls(10).await.unwrap();
    assert_eq!(calls.len(), cases.len());
    let mut statuses = Vec::new();
    for row in calls {
        let call = row.call;
        assert_eq!(call.status, "error");
        assert_eq!(call.send_state, SendState::ResponseReceived);
        let attempts = control.call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, call.status);
        assert_eq!(attempts[0].http_status, call.http_status);
        statuses.push(call.http_status.unwrap());
    }
    statuses.sort_unstable();
    assert_eq!(statuses, [302, 307, 401, 429, 500, 503]);
    gateway.close().await;
    assert_eq!(endpoint.sends.load(Ordering::SeqCst), cases.len());
}
