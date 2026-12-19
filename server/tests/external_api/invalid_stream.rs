use super::*;
use bytes::Bytes;

const CHAT: &str = "chat/completions";
const EVENT_LIMIT: usize = 8 * 1024 * 1024;

async fn invalid_reply(group: &str, media_type: &'static str, raw: &'static str) {
    let mut fixture = native_fixture_with_error(Some((StatusCode::OK, media_type, raw))).await;
    let sse = media_type == "text/event-stream";
    let native = if group == "chat" { CHAT } else { group };
    let projected = if group == "chat" { "responses" } else { CHAT };
    let mut routes = vec![(projected, false), (projected, true)];
    if group == "gemini" {
        let mut model = model_input();
        model.group_name = Some(group.into());
        model.model_type = ModelType::Gemini;
        model.model_id = "native-model".into();
        model.base_url = format!("http://127.0.0.1:{}", fixture.port);
        if !sse {
            model
                .base_url
                .push_str("/v1beta/models/native-model:generateContent");
            model.use_full_url = true;
        }
        fixture.store.create_model(&model).await.unwrap();
    } else {
        routes.push((native, sse));
    }
    for &(path, stream) in &routes {
        let mut request = if path == "responses" {
            json!({"input":"hello"})
        } else {
            json!({"messages":[{"role":"user","content":"hello"}],"max_tokens":32})
        };
        request["model"] = json!(format!("{group}/native-model"));
        request["stream"] = json!(stream);
        let (status, body) = send(
            fixture.router.clone(),
            "POST",
            &format!("/byok/v1/{path}"),
            Some(TEST_API_KEY),
            request,
        )
        .await;
        assert!(fixture.requests.try_recv().is_ok() && fixture.requests.is_empty());
        if path == native {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body, raw);
        } else {
            assert_projected_failure(group, stream, status, &body);
        }
    }
    assert_failed_calls(&fixture, routes.len(), sse).await;
}

fn assert_projected_failure(group: &str, stream: bool, status: StatusCode, body: &str) {
    assert!(!body.contains("private-") && !body.contains("json error:"));
    if stream {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.matches("event: error").count(), 1, "{group}");
        assert_eq!(body.matches("upstream_error").count(), 1);
        assert!(!body.contains("[DONE]") && !body.contains("response.completed"));
    } else {
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{group}");
    }
}

async fn assert_failed_calls(fixture: &NativeFixture, count: usize, reported: bool) {
    let calls = fixture.store.llm_calls(4).await.unwrap();
    assert_eq!(calls.len(), count);
    for call in calls {
        assert_eq!(call.status, "error");
        assert_eq!(call.error_kind.as_deref(), Some("provider"));
        assert_eq!(call.send_state, SendState::ResponseReceived);
        assert_eq!(call.http_status, Some(200));
        assert!(call.finish_reason.is_none() && call.ttft_ms.is_none());
        assert_eq!(call.input_tokens, reported.then_some(7));
        assert_eq!(call.output_tokens, reported.then_some(0));
        assert_eq!(call.total_tokens, reported.then_some(7));
        assert_eq!(call.estimated_cost_usd.is_some(), reported);
        let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(attempt.status, call.status);
        assert_eq!(attempt.error_kind, call.error_kind);
        assert_eq!(attempt.send_state, call.send_state);
        assert_eq!(attempt.http_status, call.http_status);
        assert_eq!(attempt.response_bytes, call.response_bytes);
        assert!(attempt.finish_reason.is_none());
        assert_eq!(attempt.input_tokens, call.input_tokens);
        assert_eq!(attempt.output_tokens, call.output_tokens);
        assert_eq!(attempt.total_tokens, call.total_tokens);
        assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
        assert!(!serde_json::to_string(&(&call, attempt))
            .unwrap()
            .contains("private-"));
    }
}

async fn projected_sse(
    group: &str,
    stream: bool,
    chunks: Vec<Bytes>,
    keep_open: bool,
) -> (NativeFixture, StatusCode, String) {
    let mut fixture = native_fixture().await;
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let upstream = Router::new().route(
        "/{*path}",
        post(move |uri: Uri, Json(body): Json<Value>| {
            sent.send((uri, body)).unwrap();
            let chunks = chunks.clone();
            async move {
                let response = async_stream::stream! {
                    for chunk in chunks {
                        yield Ok::<_, std::convert::Infallible>(chunk);
                    }
                    if keep_open {
                        std::future::pending::<()>().await;
                    }
                };
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(response),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut input = model_input();
    input.model_id = "bounded".into();
    input.base_url = format!("http://{}", listener.local_addr().unwrap());
    match group {
        "chat" => {}
        "responses" => input.openai_endpoint = OPENAI_RESPONSES_ENDPOINT.into(),
        "messages" => input.model_type = ModelType::Anthropic,
        "gemini" => input.model_type = ModelType::Gemini,
        _ => unreachable!(),
    }
    fixture.store.create_model(&input).await.unwrap();
    fixture.server.abort();
    fixture.server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let (path, request) = if group == "chat" {
        (
            "responses",
            json!({"model":"work/bounded","stream":stream,"input":"hello"}),
        )
    } else {
        (
            CHAT,
            json!({"model":"work/bounded","stream":stream,"messages":[{"role":"user","content":"hello"}]}),
        )
    };
    let (status, body) = tokio::time::timeout(
        Duration::from_secs(6),
        send(
            fixture.router.clone(),
            "POST",
            &format!("/byok/v1/{path}"),
            Some(TEST_API_KEY),
            request,
        ),
    )
    .await
    .expect("oversized events must fail before upstream EOF or idle timeout");
    let (uri, request) = received.try_recv().unwrap();
    assert!(received.is_empty());
    if group == "gemini" {
        assert!(uri.path().ends_with(":streamGenerateContent"));
    } else {
        assert_eq!(request["stream"], true);
    }
    (fixture, status, body)
}

fn padded_event(prefix: &str, payload: &str, bytes: usize, suffix: &str) -> Bytes {
    let mut body = String::with_capacity(prefix.len() + bytes + suffix.len());
    body.push_str(prefix);
    body.push_str("data: ");
    body.push_str(payload);
    let line = format!("\r\ndata: {}", " ".repeat(8192));
    let end = prefix.len() + bytes - 4;
    while body.len() + line.len() <= end {
        body.push_str(&line);
    }
    body.extend(std::iter::repeat_n(' ', end - body.len()));
    body.push_str("\r\n\r\n");
    body.push_str(suffix);
    Bytes::from(body)
}

#[tokio::test]
async fn projected_sse_rejects_oversized_events_before_content_or_success() {
    for (group, usage, payload, terminal) in [
        (
            "chat",
            r#"{"usage":{"prompt_tokens":7,"completion_tokens":0}}"#,
            r#"{"choices":[{"delta":{"content":"private-chat"},"finish_reason":"stop"}]}"#,
            "data: [DONE]\r\n\r\n",
        ),
        (
            "responses",
            r#"{"usage":{"input_tokens":7,"output_tokens":0}}"#,
            r#"{"type":"response.output_text.delta","delta":"private-response"}"#,
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\r\n\r\n",
        ),
        (
            "messages",
            r#"{"usage":{"input_tokens":7,"output_tokens":0}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"private-message"}}"#,
            "event: message_stop\r\ndata: {}\r\n\r\n",
        ),
        (
            "gemini",
            r#"{"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":0,"thoughtsTokenCount":0}}"#,
            r#"{"candidates":[{"content":{"parts":[{"text":"private-gemini"}]},"finishReason":"STOP"}]}"#,
            "",
        ),
    ] {
        let prefix = format!("data: {usage}\r\n\r\n");
        let mut bytes = padded_event(&prefix, payload, EVENT_LIMIT + 1, terminal);
        let expected = bytes.len();
        let stream = group != "responses";
        let chunks = vec![bytes.split_to(EVENT_LIMIT / 2), bytes];
        let (fixture, status, body) = projected_sse(group, stream, chunks, false).await;
        assert_projected_failure(group, stream, status, &body);
        assert!(body.contains("8 MiB"), "{group}");
        assert_failed_calls(&fixture, 1, true).await;
        let call = fixture.store.llm_calls(1).await.unwrap().remove(0);
        assert!(call.error_message.unwrap().contains("8 MiB"));
        assert!((prefix.len() + EVENT_LIMIT + 1..=expected).contains(&(call.response_bytes as usize)));
    }
}

#[tokio::test]
async fn projected_sse_rejects_an_unfinished_event_without_waiting_for_a_delimiter() {
    let usage = "data: {\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":0}}\r\n\r\n";
    let prefix = "data: private-unfinished";
    let mut chunks = vec![Bytes::from(format!("{usage}{prefix}"))];
    let padding = Bytes::from(vec![b'x'; 65536]);
    chunks.extend(std::iter::repeat_n(padding.clone(), 127));
    chunks.push(padding.slice(..65536 + 1 - prefix.len()));
    let (fixture, status, body) = projected_sse("chat", true, chunks, true).await;
    assert_projected_failure("chat", true, status, &body);
    assert!(body.contains("8 MiB"));
    assert_failed_calls(&fixture, 1, true).await;
    let call = fixture.store.llm_calls(1).await.unwrap().remove(0);
    assert_eq!(call.response_bytes as usize, usage.len() + EVENT_LIMIT + 1);
}

#[tokio::test]
async fn projected_sse_allows_a_full_size_event_between_other_events_in_one_chunk() {
    let usage =
        "\u{feff}data: {\"usage\":\r\ndata: {\"prompt_tokens\":7,\"completion_tokens\":0}}\r\n\r\n";
    let payload = r#"{"choices":[{"delta":{"content":"hello"},"finish_reason":"stop"}]}"#;
    let mut bytes = padded_event(usage, payload, EVENT_LIMIT, "data: [DONE]\r\n\r\n");
    let expected = bytes.len();
    let chunks = vec![bytes.split_to(1), bytes];
    let (fixture, status, body) = projected_sse("chat", true, chunks, false).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("event: error"));
    assert!(body.contains("response.completed") && body.contains("hello"));
    let calls = fixture.store.llm_calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.status, "completed");
    assert_eq!(call.input_tokens, Some(7));
    assert_eq!(call.output_tokens, Some(0));
    assert_eq!(call.response_bytes as usize, expected);
}

#[tokio::test]
async fn non_object_sse_data_cannot_be_rescued_by_success_markers() {
    for (group, raw) in [
        (
            "chat",
            concat!(
                r#"data: {"usage":{"prompt_tokens":7,"completion_tokens":0}}"#,
                "\n\ndata: null\n\ndata: [DONE]\n\n",
            ),
        ),
        (
            "responses",
            concat!(
                r#"data: {"usage":{"input_tokens":7,"output_tokens":0}}"#,
                "\n\nevent: response.completed\ndata: [\"private-response\"]\n\n",
            ),
        ),
        (
            "messages",
            concat!(
                r#"data: {"usage":{"input_tokens":7,"output_tokens":0}}"#,
                "\n\nevent: message_stop\ndata: \"private-message\"\n\n",
            ),
        ),
        (
            "gemini",
            concat!(
                r#"data: {"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":0,"thoughtsTokenCount":0}}"#,
                "\n\ndata: false\n\n",
            ),
        ),
    ] {
        invalid_reply(group, "text/event-stream", raw).await;
    }
}

#[tokio::test]
async fn malformed_sse_data_is_a_provider_failure_with_prior_usage() {
    for (group, raw) in [
        (
            "chat",
            concat!(
                r#"data: {"usage":{"prompt_tokens":7,"completion_tokens":0}}"#,
                "\n\ndata: private-chat\n\n",
            ),
        ),
        (
            "responses",
            concat!(
                r#"data: {"usage":{"input_tokens":7,"output_tokens":0}}"#,
                "\n\ndata: {\"private-response\":\n\n",
            ),
        ),
        (
            "messages",
            concat!(
                r#"data: {"usage":{"input_tokens":7,"output_tokens":0}}"#,
                "\n\ndata: {private-message}\n\n",
            ),
        ),
        (
            "gemini",
            concat!(
                r#"data: {"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":0,"thoughtsTokenCount":0}}"#,
                "\n\ndata: private-gemini\n\n",
            ),
        ),
    ] {
        invalid_reply(group, "text/event-stream", raw).await;
    }
}

#[tokio::test]
async fn invalid_json_bodies_do_not_invent_usage_or_expose_parser_errors() {
    for group in ["chat", "responses", "messages", "gemini"] {
        for raw in [r#"["private-array"]"#, r#"{"private-json":"#] {
            invalid_reply(group, "application/json", raw).await;
        }
    }
}

#[tokio::test]
async fn sse_comments_and_non_data_fields_do_not_interrupt_valid_replies() {
    let raw = concat!(
        ": heartbeat\n\nevent: ping\n\nid: 1\nretry: 500\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let mut fixture =
        native_fixture_with_error(Some((StatusCode::OK, "text/event-stream", raw))).await;
    for (path, request) in [
        (
            CHAT,
            json!({"model":"chat/native-model","stream":true,"messages":[]}),
        ),
        (
            "responses",
            json!({"model":"chat/native-model","stream":true,"input":"hello"}),
        ),
    ] {
        let (status, body) = send(
            fixture.router.clone(),
            "POST",
            &format!("/byok/v1/{path}"),
            Some(TEST_API_KEY),
            request,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        if path == CHAT {
            assert_eq!(body, raw);
        } else {
            assert!(body.contains("response.completed") && body.contains("hello"));
        }
        assert!(fixture.requests.try_recv().is_ok() && fixture.requests.is_empty());
    }
    let calls = fixture.store.llm_calls(3).await.unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call.status == "completed"));
}
