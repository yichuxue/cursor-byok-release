use std::{convert::Infallible, future::pending};

use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    response::Response,
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use tokio_util::task::AbortOnDropHandle;

use super::{client, code, open, LIMIT};
use crate::{
    app::DesktopGateway,
    model::{ChannelInput, ProviderType, SendState},
    store::ModelLimits,
};

const ALLOWED: [(&str, &str); 4] = [
    ("accept", "text/event-stream"),
    ("openai-beta", "fixture=openai"),
    ("anthropic-version", "2023-06-01"),
    ("anthropic-beta", "fixture-anthropic"),
];

fn check_headers(headers: &HeaderMap, provider_key: &str, native: bool) {
    let bearer = format!("Bearer {provider_key}");
    assert_eq!(headers.get_all(header::AUTHORIZATION).iter().count(), 1);
    assert!(headers[header::AUTHORIZATION].as_bytes() == bearer.as_bytes());
    for name in ["x-api-key", "x-test", "x-test-client", "cookie"] {
        assert!(!headers.contains_key(name), "forwarded {name}");
    }
    if native {
        for (name, value) in ALLOWED {
            assert_eq!(headers[name], value);
        }
    }
}

async fn check_cancelled(gateway: &DesktopGateway, destination: &str, count: usize) {
    let control = gateway.control();
    let calls = control.calls(10).await.unwrap();
    assert_eq!(calls.len(), count);
    let mut before_headers = 0;
    let mut projected = 0;
    for row in calls {
        let call = row.call;
        assert_eq!(row.route, "external_api");
        assert_eq!(call.status, "cancelled");
        if let Some(window) = call.context_window_tokens {
            assert_eq!(window, 131_072);
            assert!(call.response_headers_at_ms.is_some());
            projected += 1;
        }
        assert!(call.finished_at_ms.is_some());
        assert!(call.error_kind.is_none() && call.error_message.is_none());
        assert!(call.finish_reason.is_none());
        assert!(call.input_tokens.is_none() && call.output_tokens.is_none());
        assert!(call.total_tokens.is_none() && call.estimated_cost_usd.is_none());
        if call.response_headers_at_ms.is_some() {
            assert_eq!(call.send_state, SendState::ResponseReceived);
            assert_eq!(call.http_status, Some(200));
            assert!(call.first_text_at_ms.is_some());
        } else {
            before_headers += 1;
            assert_eq!(call.send_state, SendState::SendStarted);
            assert!(call.http_status.is_none() && call.first_text_at_ms.is_none());
        }
        let attempts = control.call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(attempt.destination.as_deref(), Some(destination));
        assert_eq!(attempt.protocol, "openai-chat");
        assert_eq!(attempt.model_id, "chat-model");
        assert_eq!(attempt.status, call.status);
        assert!(attempt.finished_at_ms.is_some());
        assert_eq!(attempt.send_state, call.send_state);
        assert_eq!(attempt.http_status, call.http_status);
        assert_eq!(attempt.error_kind, call.error_kind);
        assert_eq!(attempt.finish_reason, call.finish_reason);
        assert_eq!(attempt.input_tokens, call.input_tokens);
        assert_eq!(attempt.output_tokens, call.output_tokens);
        assert_eq!(attempt.total_tokens, call.total_tokens);
        assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    }
    assert_eq!(before_headers, 1);
    assert_eq!(projected, 2);
    let metrics = control
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(metrics.llm_calls, count as i64);
    assert_eq!(metrics.cancelled_calls, metrics.llm_calls);
    assert_eq!(metrics.failed_calls, 0);
    assert_eq!(metrics.unknown_total_calls, metrics.llm_calls);
    assert_eq!(metrics.unknown_cost_calls, metrics.llm_calls);
}

#[tokio::test]
async fn stop_drains_native_and_projected_streams_and_a_request_awaiting_headers() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = open(&directory).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (sent, mut received) = mpsc::channel(8);
    let supplier = Router::new().route(
        "/v1/chat/completions",
        post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                let wait = body["messages"][0]["content"] == "before-headers";
                sent.try_send((headers, body)).unwrap();
                if wait {
                    pending::<()>().await;
                }
                let stream = async_stream::stream! {
                    let chunk = json!({"choices":[{"delta":{"content":"hello"}}]});
                    yield Ok::<_, Infallible>(format!("data: {chunk}\n\n"));
                    pending::<()>().await;
                };
                Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(stream))
                    .unwrap()
            },
        ),
    );
    let _server = AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(listener, supplier).await.unwrap()
    }));
    let provider_key = code();
    gateway
        .control()
        .save_channel(
            ChannelInput {
                id: None,
                name: "local-stream".into(),
                protocol: ProviderType::OpenAiChat,
                base_url: format!("http://{address}"),
                use_full_url: false,
                api_key: provider_key.clone(),
            },
            &["chat-model".into()],
        )
        .await
        .unwrap();
    let key = code();
    let model = gateway
        .control()
        .channel_catalog()
        .await
        .unwrap()
        .1
        .remove(0);
    gateway
        .control()
        .set_model_limits(
            &model.model_hash,
            &model.test_version,
            ModelLimits {
                context_window_tokens: Some(131_072),
                max_output_tokens: None,
            },
        )
        .await
        .unwrap();
    let active = gateway
        .configure_external_api(true, 0, key.clone())
        .await
        .unwrap();
    let origin = format!(
        "http://127.0.0.1:{}/byok/v1",
        active.listening_port.unwrap()
    );
    let client = client();
    let request = |endpoint: &str, text: &str| {
        let mut body = if endpoint == "responses" {
            json!({"input":text,"max_output_tokens":32,"background":false})
        } else {
            json!({"messages":[{"role":"user","content":text}],"max_tokens":32})
        };
        body["model"] = json!("local-stream/chat-model");
        body["stream"] = json!(true);
        let mut request = client
            .post(format!("{origin}/{endpoint}"))
            .header("x-test", "private")
            .header("x-test-client", "private")
            .header(header::COOKIE, "private=1")
            .json(&body);
        for (name, value) in ALLOWED {
            request = request.header(name, value);
        }
        if endpoint == "chat/completions" {
            request.header("x-api-key", &key)
        } else {
            request.bearer_auth(&key)
        }
    };
    let budget = &gateway.budget.invocations;
    let initial = budget.available_permits();
    let mut streams = Vec::new();
    for (endpoint, marker) in [
        ("chat/completions", "choices"),
        ("responses", "response.output_text.delta"),
        ("messages", "content_block_delta"),
    ] {
        let mut response = request(endpoint, endpoint).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut prefix = Vec::new();
        while !prefix.windows(5).any(|window| window == b"hello") {
            prefix.extend_from_slice(&response.chunk().await.unwrap().unwrap());
            assert!(prefix.len() < 8192);
        }
        assert!(std::str::from_utf8(&prefix).unwrap().contains(marker));
        let (headers, body) = received.try_recv().unwrap();
        check_headers(&headers, &provider_key, endpoint == "chat/completions");
        assert_eq!(body["model"], "chat-model");
        assert_eq!(body["stream"], true);
        assert_eq!(body["messages"][0]["content"], endpoint);
        assert!(body.get("context_window_tokens").is_none());
        let active = gateway.control().calls(10).await.unwrap();
        assert_eq!(active.len(), streams.len() + 1);
        assert_eq!(
            active
                .iter()
                .filter(|row| row.call.context_window_tokens == Some(131_072))
                .count(),
            streams.len()
        );
        streams.push((prefix, response));
    }
    let waiting = tokio::spawn(request("chat/completions", "before-headers").send());
    let (headers, body) = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    check_headers(&headers, &provider_key, true);
    assert_eq!(body["messages"][0]["content"], "before-headers");
    let count = streams.len() + 1;
    assert_eq!(budget.available_permits() + count, initial);
    let stopped = timeout(
        LIMIT,
        gateway.configure_external_api(false, 0, String::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!stopped.running && stopped.listening_port.is_none());
    assert_eq!(budget.available_permits(), initial);
    assert_eq!(
        waiting.await.unwrap().unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    for (mut bytes, response) in streams {
        bytes.extend_from_slice(&response.bytes().await.unwrap());
        let body = std::str::from_utf8(&bytes).unwrap();
        for marker in [
            "upstream_error",
            "event: error",
            "[DONE]",
            "message_stop",
            "response.completed",
            "response.incomplete",
            "response.failed",
        ] {
            assert!(!body.contains(marker), "cancelled stream emitted {marker}");
        }
    }
    assert!(received.try_recv().is_err());
    check_cancelled(&gateway, &address.to_string(), count).await;
    gateway.close().await;
}
