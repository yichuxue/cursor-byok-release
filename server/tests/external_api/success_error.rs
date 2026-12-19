use super::*;

const PRIVATE: &str = "private-sentinel";
const CHAT: &str = "chat/completions";

async fn check_error(
    group: &str,
    media_type: &'static str,
    raw: &'static str,
    output: Option<i64>,
) {
    assert!(raw.contains(PRIVATE));
    let mut fixture = native_fixture_with_error(Some((StatusCode::OK, media_type, raw))).await;
    if group == "gemini" {
        let mut input = model_input();
        input.group_name = Some(group.into());
        input.model_type = ModelType::Gemini;
        input.model_id = "native-model".into();
        input.base_url = format!("http://127.0.0.1:{}", fixture.port);
        fixture.store.create_model(&input).await.unwrap();
    }
    let sse = media_type.starts_with("text/event-stream");
    let native = if group == "chat" { CHAT } else { group };
    let projected = match group {
        "chat" => "responses",
        "responses" => "messages",
        "messages" | "gemini" => CHAT,
        _ => unreachable!(),
    };
    let mut routes = vec![(projected, false), (projected, true)];
    if group != "gemini" {
        routes.push((native, true));
        if !sse {
            routes.push((native, false));
        }
    }
    for &(path, stream) in &routes {
        let detailed = !sse || !stream;
        fixture.store.set_detailed_logging(detailed).await.unwrap();
        let mut body = if path == "responses" {
            json!({"input":"hello"})
        } else {
            json!({"max_tokens":100,"messages":[{"role":"user","content":"hello"}]})
        };
        body["model"] = json!(format!("{group}/native-model"));
        body["stream"] = json!(stream);
        let response = fixture
            .router
            .clone()
            .oneshot(
                Request::post(format!("/byok/v1/{path}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, TEST_BEARER)
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        if path == native {
            assert_eq!(response.headers()[header::CONTENT_TYPE], media_type);
        }
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        assert!(fixture.requests.try_recv().is_ok() && fixture.requests.is_empty());
        if path == native {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(bytes, raw.as_bytes());
            continue;
        }
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(!text.contains(PRIVATE), "{group} -> {path} {media_type}");
        if stream {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(text.matches("event: error").count(), 1);
            for terminal in [
                "[DONE]",
                "response.completed",
                "response.incomplete",
                "message_stop",
                r#""finish_reason":"stop""#,
            ] {
                assert!(!text.contains(terminal), "{group} -> {path} {media_type}");
            }
        } else {
            assert_eq!(status, StatusCode::BAD_GATEWAY);
            let body: Value = serde_json::from_str(text).unwrap();
            assert!(body["error"]["message"].is_string());
        }
    }

    let calls = fixture.store.llm_calls(8).await.unwrap();
    assert_eq!(calls.len(), routes.len());
    for call in calls {
        let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        let history = serde_json::to_string(&(&call, &attempts)).unwrap();
        assert!(!history.contains(PRIVATE), "{group} {media_type}");
        if !sse || !call.detailed {
            let chunks = fixture.store.llm_call_chunks(&call.call_id).await.unwrap();
            assert!(chunks.is_empty(), "{group} {media_type}");
        }
        assert_eq!(call.status, "error", "{group} {media_type}");
        assert_eq!(call.error_kind.as_deref(), Some("provider"));
        assert_eq!(call.http_status, Some(200));
        assert_eq!(call.send_state, SendState::ResponseReceived);
        assert_eq!(call.response_bytes, raw.len() as i64);
        assert!(call.first_text_at_ms.is_none() && call.finish_reason.is_none());
        assert!(call.response_model_id.is_none() && attempt.response_model_id.is_none());
        assert_eq!(call.input_tokens, Some(7), "{group} {media_type}");
        assert_eq!(call.output_tokens, output, "{group} {media_type}");
        assert_eq!(call.total_tokens, output.map(|tokens| 7 + tokens));
        assert_eq!(attempt.status, call.status);
        assert_eq!(attempt.error_kind, call.error_kind);
        assert_eq!(attempt.send_state, call.send_state);
        assert_eq!(attempt.http_status, call.http_status);
        assert_eq!(attempt.response_bytes, call.response_bytes);
        assert_eq!(attempt.input_tokens, call.input_tokens);
        assert_eq!(attempt.output_tokens, call.output_tokens);
        assert_eq!(attempt.total_tokens, call.total_tokens);
        assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    }
}

#[tokio::test]
async fn error_events_override_success_markers_and_keep_partial_usage() {
    for (group, raw) in [
        (
            "chat",
            concat!(
                "event: error\r\n",
                r#"data: {"message":"private-sentinel","model":"private-sentinel","choices":[{"delta":{"content":"private-sentinel"},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":0}}"#,
                "\r\n\r\n",
            ),
        ),
        (
            "responses",
            concat!(
                "event: response.completed\n",
                r#"data: {"type":"response.completed","status":"failed","response":{"status":"completed","model":"private-sentinel","output_text":"private-sentinel","usage":{"input_tokens":7,"output_tokens":0}}}"#,
                "\n\n",
            ),
        ),
        (
            "messages",
            concat!(
                r#"data: {"type":"message_start","message":{"usage":{"input_tokens":7}}}"#,
                "\n\nevent: error\n",
                r#"data: {"type":"error","error":{"message":"private-sentinel"},"message":{"model":"private-sentinel"},"usage":{"output_tokens":0}}"#,
                "\n\n",
            ),
        ),
        (
            "gemini",
            concat!(
                r#"data: {"error":{"message":"private-sentinel"},"modelVersion":"private-sentinel","usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":0,"thoughtsTokenCount":0}}"#,
                "\n\n",
            ),
        ),
    ] {
        check_error(group, "text/event-stream", raw, Some(0)).await;
    }
}

#[tokio::test]
async fn json_errors_keep_usage_without_exposing_the_payload_in_history() {
    for (group, raw) in [
        (
            "chat",
            r#"{"error":{"message":"private-sentinel"},"model":"private-sentinel","choices":[{"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":4}}"#,
        ),
        (
            "responses",
            r#"{"type":"response.failed","response":{"status":"failed","model":"private-sentinel","error":{"message":"private-sentinel"},"usage":{"input_tokens":7,"output_tokens":4}}}"#,
        ),
        (
            "messages",
            r#"{"type":"error","error":{"message":"private-sentinel"},"message":{"model":"private-sentinel","usage":{"input_tokens":7,"output_tokens":4}}}"#,
        ),
        (
            "gemini",
            r#"{"error":{"message":"private-sentinel"},"modelVersion":"private-sentinel","usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3,"thoughtsTokenCount":1}}"#,
        ),
    ] {
        check_error(group, "application/json; charset=utf-8", raw, Some(4)).await;
    }
}

#[tokio::test]
async fn problem_json_with_http_ok_never_becomes_a_completed_response() {
    for (group, raw) in [
        (
            "chat",
            r#"{"status":409,"detail":"private-sentinel","model":"private-sentinel","choices":[{"finish_reason":"stop"}],"usage":{"prompt_tokens":7}}"#,
        ),
        (
            "responses",
            r#"{"status":409,"title":"private-sentinel","response":{"status":"completed","model":"private-sentinel","usage":{"input_tokens":7}}}"#,
        ),
        (
            "messages",
            r#"{"status":409,"detail":"private-sentinel","model":"private-sentinel","stop_reason":"end_turn","usage":{"input_tokens":7}}"#,
        ),
        (
            "gemini",
            r#"{"status":409,"title":"private-sentinel","modelVersion":"private-sentinel","usageMetadata":{"promptTokenCount":7}}"#,
        ),
    ] {
        check_error(group, "application/problem+json", raw, None).await;
    }
}
