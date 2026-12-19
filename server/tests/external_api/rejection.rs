use super::*;
use bytes::Bytes;

async fn native_response(
    upstream_status: StatusCode,
    stream: bool,
    body: impl Fn() -> Body + Clone + Send + Sync + 'static,
) -> (NativeFixture, axum::response::Response) {
    let mut fixture = native_fixture().await;
    let upstream = Router::new().route(
        "/{*path}",
        post(move || {
            let body = body();
            async move { (upstream_status, body) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = model_input();
    input.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    input.model_id = "bounded".into();
    fixture.store.create_model(&input).await.unwrap();
    fixture.server.abort();
    fixture.server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let request = json!({"model":"work/bounded","messages":[],"stream":stream});
    let response = fixture
        .router
        .clone()
        .oneshot(
            Request::post("/byok/v1/chat/completions")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, TEST_BEARER)
                .body(Body::from(request.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    (fixture, response)
}

fn chunked(parts: Vec<Bytes>) -> Body {
    Body::from_stream(futures_util::stream::iter(
        parts.into_iter().map(Ok::<_, std::convert::Infallible>),
    ))
}

async fn assert_native_limit(
    fixture: &NativeFixture,
    upstream: StatusCode,
    limit: &str,
    input: Option<i64>,
) {
    let calls = fixture.store.llm_calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(call.status, "error");
    assert_eq!(attempt.status, "error");
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(call.http_status, Some(i64::from(upstream.as_u16())));
    assert_eq!(attempt.http_status, call.http_status);
    assert_eq!(call.error_kind.as_deref(), Some("provider"));
    assert_eq!(attempt.error_kind, call.error_kind);
    let message = call.error_message.as_deref().unwrap();
    assert!(message.contains(limit) && !message.contains("private"));
    assert_eq!(call.input_tokens, input);
    assert_eq!(attempt.input_tokens, input);
    assert!(call.output_tokens.is_none() && attempt.output_tokens.is_none());
    assert!(call.finish_reason.is_none() && attempt.finish_reason.is_none());
}

#[tokio::test]
async fn native_oversize_response_fails_before_returning_success_or_error_bodies() {
    const LIMIT: usize = 16 * 1024 * 1024;
    for upstream in [
        StatusCode::OK,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::BAD_GATEWAY,
    ] {
        let (fixture, response) = native_response(upstream, !upstream.is_success(), move || {
            if upstream == StatusCode::BAD_GATEWAY {
                let mut data = vec![b'x'; LIMIT + 1];
                data[..7].copy_from_slice(b"private");
                return Body::from(data);
            }
            let mut parts = vec![Bytes::from(vec![b'x'; 65536]); LIMIT / 65536];
            parts.push(Bytes::from_static(b"private"));
            chunked(parts)
        })
        .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let error = to_bytes(response.into_body(), 1024).await.unwrap();
        let text = std::str::from_utf8(&error).unwrap();
        assert!(text.contains("16 MiB") && !text.contains("private"));
        assert_native_limit(&fixture, upstream, "16 MiB", None).await;
    }
}

#[tokio::test]
async fn native_oversize_unfinished_sse_event_preserves_previous_usage() {
    let (fixture, response) = native_response(StatusCode::OK, true, || {
        let mut parts = vec![Bytes::from_static(
            b"data: {\"usage\":{\"prompt_tokens\":23}}\r\n\r\ndata: private",
        )];
        let line = Bytes::from(format!("\ndata: {}", "x".repeat(65536)));
        parts.extend(std::iter::repeat_n(line, 128));
        chunked(parts)
    })
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let mut failed = false;
    while let Some(chunk) = stream.next().await {
        if let Err(error) = chunk {
            assert!(error.to_string().contains("8 MiB"));
            failed = true;
        }
    }
    assert!(failed);
    assert_native_limit(&fixture, StatusCode::OK, "8 MiB", Some(23)).await;
}

#[tokio::test]
async fn native_sse_budget_resets_at_each_blank_line_without_changing_wire_bytes() {
    let frame = Bytes::from(format!(
        "data: {{\"padding\":\"{}\"}}\r\n\r\n",
        "x".repeat(131072)
    ));
    let mut parts = vec![frame; 65];
    parts.push(Bytes::from_static(b"data: [DONE]\n\n"));
    let expected = parts.concat();
    let (fixture, response) =
        native_response(StatusCode::OK, true, move || chunked(parts.clone())).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), expected.len())
        .await
        .unwrap();
    assert!(bytes.as_ref() == expected);
    let calls = fixture.store.llm_calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, "completed");
    assert_eq!(calls[0].response_bytes as usize, expected.len());
}

#[tokio::test]
async fn native_sse_metadata_survives_split_bom_multiline_fields_and_mixed_delimiters() {
    let mut fixture = native_fixture().await;
    let raw = "\u{feff}: ping\r\nevent: message\r\ndata: {\"usage\":\rdata: {\"prompt_tokens\":3}}\r\n\r\ndata: [DONE]\r\n\r\n";
    for split in [1, raw.find("\r\n\r\n").unwrap() + 1, raw.len() - 1] {
        let request = json!({"model":"chat/native-model","stream":true,"raw":raw,"split":split});
        let response = fixture
            .router
            .clone()
            .oneshot(
                Request::post("/byok/v1/chat/completions")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, TEST_BEARER)
                    .body(Body::from(request.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let mut chunks = response.into_body().into_data_stream();
        let first = chunks.next().await.unwrap().unwrap();
        assert_eq!(first, &raw.as_bytes()[..split]);
        fixture.resume.notify_one();
        let next = chunks.next().await.unwrap().unwrap();
        assert_eq!(next, &raw.as_bytes()[split..]);
        assert!(tokio::time::timeout(Duration::from_secs(1), chunks.next())
            .await
            .unwrap()
            .is_none());
        fixture.requests.try_recv().unwrap();
    }
    let calls = fixture.store.llm_calls(4).await.unwrap();
    assert_eq!(calls.len(), 3);
    for call in calls {
        assert_eq!(call.status, "completed");
        assert_eq!(call.input_tokens, Some(3));
    }
}

#[tokio::test]
async fn native_limits_are_inclusive_for_both_response_and_event_bytes() {
    for stream in [false, true] {
        let limit = if stream { 8 } else { 16 } * 1024 * 1024;
        let (prefix, end) = if stream {
            ("data: {}", "\r\n\r\n")
        } else {
            (r#"{"choices":[{"finish_reason":"stop"}]}"#, "")
        };
        let mut data = String::with_capacity(limit);
        data.push_str(prefix);
        data.extend(std::iter::repeat_n(' ', limit - prefix.len() - end.len()));
        data.push_str(end);
        if stream {
            data.push_str("data: [DONE]\r\r");
        }
        let expected = Bytes::from(data);
        let body = expected.clone();
        let (fixture, response) =
            native_response(StatusCode::OK, stream, move || Body::from(body.clone())).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), expected.len())
            .await
            .unwrap();
        assert!(bytes == expected);
        let calls = fixture.store.llm_calls(2).await.unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].status, "completed");
    }
}

async fn assert_native_rejection(group: &str, path: &str, first: &str, tail: Option<&str>) {
    let mut fixture = native_fixture().await;
    let raw = [first, tail.unwrap_or_default()].concat();
    let request = json!({
        "model": format!("{group}/native-model"),
        "stream": tail.is_some(),
        "split": tail.map(|_| first.len()),
        "raw": raw,
    });
    let response = fixture
        .router
        .clone()
        .oneshot(
            Request::post(format!("/byok/v1/{path}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, TEST_BEARER)
                .body(Body::from(request.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let actual = tokio::time::timeout(Duration::from_secs(3), async {
        let mut chunks = response.into_body().into_data_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = chunks.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
            if tail.is_some() && bytes.len() == first.len() {
                assert_eq!(bytes, first.as_bytes());
                fixture.resume.notify_one();
            }
        }
        bytes
    })
    .await
    .expect("native rejection did not finish at the protocol terminator");
    assert_eq!(actual, raw.as_bytes());
    assert_eq!(fixture.requests.try_recv().unwrap().1["raw"], raw);
    assert!(fixture.requests.is_empty());

    let calls = fixture.store.llm_calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!(attempt.send_state, SendState::ResponseReceived);
    assert_eq!(call.input_tokens, Some(7));
    assert_eq!(call.output_tokens, Some(4));
    assert_eq!(call.total_tokens, Some(11));
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(call.status, "error");
    assert_eq!(attempt.status, "error");
    assert!(call.finish_reason.is_none() && attempt.finish_reason.is_none());
    assert!(!call
        .error_message
        .as_deref()
        .unwrap_or_default()
        .contains("private reason"));
}

#[tokio::test]
async fn native_chat_choice_error_is_not_a_stop_even_if_usage_follows() {
    let first = "data: {\"choices\":[{\"finish_reason\":\"error\"}]}\n\n";
    let tail =
        "data: {\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    assert_native_rejection("chat", "chat/completions", first, Some(tail)).await;
    let raw = r#"{"choices":[{"finish_reason":"stop","error":{"message":"private reason"}}],"usage":{"prompt_tokens":7,"completion_tokens":4}}"#;
    assert_native_rejection("chat", "chat/completions", raw, None).await;
}

#[tokio::test]
async fn native_chat_filter_preserves_later_usage_and_done() {
    let first = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\n",
    );
    let tail = concat!(
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":4}}\n\n",
        "data: [DONE]\n\n",
    );
    assert_native_rejection("chat", "chat/completions", first, Some(tail)).await;
}

#[tokio::test]
async fn native_responses_refusal_overrides_completed_status() {
    let raw = r#"{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"partial"},{"type":"refusal","refusal":"declined"}]}],"usage":{"input_tokens":7,"output_tokens":4}}"#;
    assert_native_rejection("responses", "responses", raw, None).await;
}

#[tokio::test]
async fn native_messages_pause_turn_preserves_message_stop() {
    let first = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7}}}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"pause_turn\"},\"usage\":{\"output_tokens\":4}}\n\n",
    );
    let tail = "data: {\"type\":\"message_stop\"}\n\n";
    assert_native_rejection("messages", "messages", first, Some(tail)).await;
}

#[tokio::test]
async fn native_messages_refusal_keeps_reported_usage() {
    let raw = r#"{"type":"message","stop_reason":"refusal","content":[],"usage":{"input_tokens":7,"output_tokens":4}}"#;
    assert_native_rejection("messages", "messages", raw, None).await;
}
