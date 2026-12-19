use super::*;
use cursor_server::model::LlmCallSummary;

fn request(path: &str, model: &str, stream: bool) -> Value {
    if path == "responses" {
        json!({"model":model,"stream":stream,"input":"hello"})
    } else {
        json!({"model":model,"stream":stream,"max_tokens":100,
            "messages":[{"role":"user","content":"hello"}]})
    }
}

#[tokio::test]
async fn interim_usage_write_failure_preserves_native_json_and_sse_without_resending() {
    let json = r#"{"choices":[{"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":4}}"#;
    let sse = concat!(
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":4}}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    for (stream, raw) in [(false, json), (true, sse)] {
        let mut fixture = native_fixture().await;
        sqlx::query(
            "CREATE TRIGGER reject_early_usage BEFORE UPDATE OF input_tokens ON llm_call_attempts
             WHEN NEW.input_tokens IS NOT NULL AND NEW.first_text_at_ms IS NULL
             BEGIN SELECT RAISE(ABORT, 'fixture early usage failure'); END",
        )
        .execute(fixture.store.pool())
        .await
        .unwrap();
        let mut body = request("chat/completions", "chat/native-model", stream);
        body["raw"] = json!(raw);
        let (status, content) = send(
            fixture.router.clone(),
            "POST",
            "/byok/v1/chat/completions",
            Some(TEST_API_KEY),
            body,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(content, raw);
        assert!(fixture.requests.try_recv().is_ok() && fixture.requests.is_empty());
        let calls = fixture.store.llm_calls(2).await.unwrap();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.status, "completed");
        assert_eq!(call.send_state, SendState::ResponseReceived);
        assert!(call.first_text_at_ms.is_some());
        assert_eq!(call.response_bytes, raw.len() as i64);
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.output_tokens, Some(4));
        assert_eq!(call.total_tokens, Some(11));
        let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, call.status);
        assert_eq!(attempts[0].response_bytes, call.response_bytes);
        assert_eq!(attempts[0].total_tokens, call.total_tokens);
        assert_eq!(attempts[0].estimated_cost_usd, call.estimated_cost_usd);
        fixture.store.close().await;
    }
}

#[tokio::test]
async fn projected_usage_merges_partial_corrections_before_rendering_the_total() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            port: 0,
            api_key: TEST_API_KEY.into(),
        })
        .await
        .unwrap();
    let initial = Usage {
        input_tokens: Some(8),
        context_input_tokens: Some(8),
        output_tokens: Some(5),
        total_tokens: Some(13),
        cache_read_tokens: Some(2),
        cache_write_tokens: Some(3),
        ..Usage::default()
    };
    for (path, expected) in [
        (
            "chat/completions",
            json!({"prompt_tokens":8,"completion_tokens":4,"total_tokens":12,
                "prompt_tokens_details":{"cached_tokens":0},
                "completion_tokens_details":{"reasoning_tokens":1}}),
        ),
        (
            "responses",
            json!({"input_tokens":8,"output_tokens":4,"total_tokens":12,
                "input_tokens_details":{"cached_tokens":0},
                "output_tokens_details":{"reasoning_tokens":1}}),
        ),
        (
            "messages",
            json!({"input_tokens":5,"output_tokens":4,
                "cache_read_input_tokens":0,"cache_creation_input_tokens":3}),
        ),
    ] {
        for stream in [false, true] {
            provider.push(vec![
                ModelEvent::Usage(initial),
                ModelEvent::Usage(initial),
                ModelEvent::Usage(Usage {
                    cache_read_tokens: Some(0),
                    output_tokens: Some(4),
                    ..Usage::default()
                }),
                ModelEvent::Usage(Usage {
                    reasoning_tokens: Some(1),
                    ..Usage::default()
                }),
                ModelEvent::Usage(Usage::default()),
                ModelEvent::Done(FinishReason::Stop),
            ]);
            let (status, body) = send(
                router.clone(),
                "POST",
                &format!("/byok/v1/{path}"),
                Some(TEST_API_KEY),
                request(path, "work/qwen/model", stream),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let reports = body
                .lines()
                .filter_map(|line| {
                    serde_json::from_str::<Value>(line.trim_start_matches("data: ")).ok()
                })
                .filter_map(|event| {
                    let response = event.get("response").unwrap_or(&event);
                    let usage = response.get("usage")?;
                    if path == "responses" {
                        assert_eq!(response["status"], "completed");
                        assert!(response.get("incomplete_details").is_none());
                    }
                    Some(usage.clone())
                })
                .collect::<Vec<_>>();
            assert_eq!(reports.len(), 1, "{path} stream={stream}");
            assert_eq!(reports[0], expected, "{path} stream={stream}");
        }
    }
    assert_eq!(provider.requests().len(), 6);
}

#[tokio::test]
async fn projected_responses_preserve_length_and_final_usage_in_json_sse_and_history() {
    let upstream = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":7}}\n\n",
        "data: {\"choices\":[],\"usage\":{\"completion_tokens\":4,\"completion_tokens_details\":{\"reasoning_tokens\":1}}}\n\n",
        "data: [DONE]\n\n",
    );
    let mut fixture =
        native_fixture_with_error(Some((StatusCode::OK, "text/event-stream", upstream))).await;
    for stream in [false, true] {
        let (status, body) = send(
            fixture.router.clone(),
            "POST",
            "/byok/v1/responses",
            Some(TEST_API_KEY),
            request("responses", "chat/native-model", stream),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (_, _, uri) = fixture.requests.try_recv().unwrap();
        assert!(uri.path().ends_with("/chat/completions"));
        assert!(fixture.requests.is_empty());
        let response = if stream {
            assert!(!body.contains("response.completed") && !body.contains("[DONE]"));
            assert_eq!(body.matches("event: response.incomplete").count(), 1);
            let mut tail = body.trim_end().lines().rev();
            let data = tail.next().unwrap().strip_prefix("data: ").unwrap();
            assert_eq!(tail.next(), Some("event: response.incomplete"));
            let event: Value = serde_json::from_str(data).unwrap();
            assert_eq!(event["type"], "response.incomplete");
            event["response"].clone()
        } else {
            serde_json::from_str(&body).unwrap()
        };
        assert_eq!(response["status"], "incomplete");
        assert_eq!(
            response["incomplete_details"],
            json!({"reason":"max_output_tokens"})
        );
        assert_eq!(response["output_text"], "partial");
        assert_eq!(
            response["usage"],
            json!({"input_tokens":7,"output_tokens":4,"total_tokens":11,
                "output_tokens_details":{"reasoning_tokens":1}})
        );
        let id = response["id"].as_str().unwrap();
        let call = fixture.store.llm_call(id).await.unwrap().unwrap();
        assert_eq!(call.status, "completed");
        assert_eq!(call.finish_reason.as_deref(), Some("length"));
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.output_tokens, Some(4));
        assert_eq!(call.total_tokens, Some(11));
        assert_eq!(call.reasoning_tokens, Some(1));
        let attempts = fixture.control.call_attempts(id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(attempt.status, call.status);
        assert_eq!(attempt.finish_reason, call.finish_reason);
        assert_eq!(attempt.input_tokens, call.input_tokens);
        assert_eq!(attempt.output_tokens, call.output_tokens);
        assert_eq!(attempt.total_tokens, call.total_tokens);
        assert_eq!(attempt.reasoning_tokens, call.reasoning_tokens);
    }
    assert_eq!(fixture.store.llm_calls(3).await.unwrap().len(), 2);
}

#[tokio::test]
async fn projected_messages_preserve_initial_text_and_first_text_timing() {
    macro_rules! message {
        ($($delta:literal)?) => {
            concat!(
                r#"data: {"type":"message_start","message":{"usage":{"input_tokens":7}}}"#, "\n\n",
                r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":" 首段 "}}"#, "\n\n",
                $("data: ", $delta, "\n\n",)?
                r#"data: {"type":"content_block_stop","index":0}"#, "\n\n",
                r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}"#, "\n\n",
                r#"data: {"type":"message_stop"}"#, "\n\n"
            )
        };
    }
    let continued = message!(
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"后续"}}"#
    );
    for (raw, expected) in [(message!(), " 首段 "), (continued, " 首段 后续")] {
        let mut fixture =
            native_fixture_with_error(Some((StatusCode::OK, "text/event-stream", raw))).await;
        for path in ["chat/completions", "responses"] {
            for stream in [false, true] {
                let (status, body) = send(
                    fixture.router.clone(),
                    "POST",
                    &format!("/byok/v1/{path}"),
                    Some(TEST_API_KEY),
                    request(path, "messages/native-model", stream),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{body}");
                let (_, sent, uri) = fixture.requests.try_recv().unwrap();
                assert!(uri.path().ends_with("/messages") && fixture.requests.is_empty());
                assert_eq!(sent["stream"], true);
                let frames: Vec<Value> = if stream {
                    assert!(!body.contains("event: error"), "{body}");
                    body.lines()
                        .filter_map(|line| line.strip_prefix("data: "))
                        .filter(|data| *data != "[DONE]")
                        .map(|data| serde_json::from_str(data).unwrap())
                        .collect()
                } else {
                    vec![serde_json::from_str(&body).unwrap()]
                };
                let last = frames.last().unwrap();
                let reply = last.get("response").unwrap_or(last);
                let delta = if path == "responses" {
                    assert_eq!(reply["status"], "completed");
                    assert_eq!(reply["output_text"], expected);
                    assert_eq!(reply["output"][0]["content"][0]["text"], expected);
                    assert_eq!(reply["usage"]["input_tokens"], 7);
                    assert_eq!(reply["usage"]["output_tokens"], 4);
                    "/delta"
                } else {
                    if !stream {
                        assert_eq!(reply["choices"][0]["message"]["content"], expected);
                    }
                    assert_eq!(reply["usage"]["prompt_tokens"], 7);
                    assert_eq!(reply["usage"]["completion_tokens"], 4);
                    "/choices/0/delta/content"
                };
                if stream {
                    let text: String = frames
                        .iter()
                        .filter_map(|frame| frame.pointer(delta)?.as_str())
                        .collect();
                    assert_eq!(text, expected, "{path}");
                }
                assert_eq!(reply["usage"]["total_tokens"], 11);
                let id = reply["id"].as_str().unwrap();
                let call = fixture.store.llm_call(id).await.unwrap().unwrap();
                assert_eq!(call.status, "completed");
                assert_eq!(call.finish_reason.as_deref(), Some("stop"));
                assert!(call.first_text_at_ms.is_some() && call.ttft_ms.is_some());
                assert_eq!(call.input_tokens, Some(7));
                assert_eq!(call.output_tokens, Some(4));
                assert_eq!(call.total_tokens, Some(11));
                let attempts = fixture.control.call_attempts(id).await.unwrap();
                assert_eq!(attempts.len(), 1);
                let attempt = &attempts[0];
                assert_eq!(attempt.status, call.status);
                assert_eq!(attempt.first_text_at_ms, call.first_text_at_ms);
                assert!(attempt.ttft_ms.is_some());
                assert_eq!(attempt.input_tokens, call.input_tokens);
                assert_eq!(attempt.output_tokens, call.output_tokens);
                assert_eq!(attempt.total_tokens, call.total_tokens);
            }
        }
        assert_eq!(fixture.store.llm_calls(5).await.unwrap().len(), 4);
    }
}

async fn failed_call(
    group: &str,
    path: &str,
    stream: bool,
    status: StatusCode,
    media_type: &'static str,
    raw: &'static str,
) -> LlmCallSummary {
    let mut fixture = native_fixture_with_error(Some((status, media_type, raw))).await;
    fixture.store.set_detailed_logging(true).await.unwrap();
    if group == "gemini" {
        let mut input = model_input();
        input.group_name = Some(group.into());
        input.model_type = ModelType::Gemini;
        input.model_id = "native-model".into();
        input.base_url = format!("http://127.0.0.1:{}", fixture.port);
        fixture.store.create_model(&input).await.unwrap();
    }
    let input = request(path, &format!("{group}/native-model"), stream);
    let response = fixture
        .router
        .clone()
        .oneshot(
            Request::post(format!("/byok/v1/{path}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, TEST_BEARER)
                .body(Body::from(input.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let direct = path.split('/').next() == Some(group);
    if direct {
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CONTENT_TYPE], media_type);
    } else if stream {
        assert_eq!(response.status(), StatusCode::OK);
    } else {
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    if direct {
        assert_eq!(body, raw.as_bytes());
    } else {
        let message = std::str::from_utf8(&body).unwrap();
        assert!(message.contains(status.as_str()) && !message.contains("private"));
        assert_eq!(message.contains("event: error"), stream);
    }
    assert!(fixture.requests.try_recv().is_ok() && fixture.requests.is_empty());
    let mut calls = fixture.store.llm_calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    let call = calls.pop().unwrap();
    let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(call.status, "error");
    assert_eq!(call.error_kind.as_deref(), Some("provider"));
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!(call.http_status, Some(i64::from(status.as_u16())));
    assert_eq!(call.response_bytes, raw.len() as i64);
    assert!(call.first_text_at_ms.is_none() && call.finish_reason.is_none());
    assert!(call.response_model_id.is_none());
    let message = call.error_message.as_deref().unwrap();
    assert!(message.contains(status.as_str()) && !message.contains("private"));
    assert!(call.detailed);
    assert!(fixture
        .store
        .llm_call_chunks(&call.call_id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.http_status, call.http_status);
    assert_eq!(attempt.response_bytes, call.response_bytes);
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(attempt.cache_read_tokens, call.cache_read_tokens);
    assert_eq!(attempt.cache_write_tokens, call.cache_write_tokens);
    assert_eq!(attempt.reasoning_tokens, call.reasoning_tokens);
    assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    call
}

#[tokio::test]
async fn non_success_json_only_contributes_reported_usage_to_the_failed_attempt() {
    for (group, paths, raw) in [
        (
            "chat",
            &["chat/completions", "responses"][..],
            r#"{"error":"private","choices":[{"finish_reason":"stop"}],"model":"private","usage":{"prompt_tokens":7,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":0},"completion_tokens_details":{"reasoning_tokens":2}}}"#,
        ),
        (
            "responses",
            &["responses", "messages"][..],
            r#"{"response":{"model":"private","status":"completed","output_text":"private","usage":{"input_tokens":7,"output_tokens":4,"input_tokens_details":{"cached_tokens":0},"output_tokens_details":{"reasoning_tokens":2}}}}"#,
        ),
        (
            "messages",
            &["messages", "chat/completions"][..],
            r#"{"message":{"model":"private","usage":{"input_tokens":7,"output_tokens":4,"cache_read_input_tokens":0,"cache_creation_input_tokens":3}},"stop_reason":"end_turn"}"#,
        ),
        (
            "gemini",
            &["chat/completions"][..],
            r#"{"error":"private","usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":2,"thoughtsTokenCount":2,"cachedContentTokenCount":0}}"#,
        ),
    ] {
        for path in paths {
            let call = failed_call(
                group,
                path,
                true,
                StatusCode::TOO_MANY_REQUESTS,
                "application/json",
                raw,
            )
            .await;
            assert_eq!(call.input_tokens, Some(7));
            assert_eq!(call.output_tokens, Some(4));
            assert_eq!(call.cache_read_tokens, Some(0));
            assert_eq!(call.cache_write_tokens, (group == "messages").then_some(3));
            assert_eq!(call.reasoning_tokens, (group != "messages").then_some(2));
            assert_eq!(
                call.total_tokens,
                Some(if group == "messages" { 14 } else { 11 })
            );
            assert!(call.estimated_cost_usd.is_some());
        }
    }
}

#[tokio::test]
async fn non_success_sse_keeps_zero_corrections_without_dispatching_terminal_events() {
    let raw = concat!(
        "data: {\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":1}}\r\n\r\n",
        "event: error\ndata: {\"error\":\"private\",\"usage\":{\"completion_tokens\":0}}\n\n",
        "data: [DONE]\n\n",
    );
    for path in ["chat/completions", "responses"] {
        let call = failed_call(
            "chat",
            path,
            false,
            StatusCode::BAD_GATEWAY,
            "text/event-stream; charset=utf-8",
            raw,
        )
        .await;
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.output_tokens, Some(0));
        assert_eq!(call.total_tokens, Some(7));
        assert_eq!(call.cache_read_tokens, None);
    }
}

#[tokio::test]
async fn forbidden_or_invalid_error_payloads_do_not_invent_usage_or_reveal_details() {
    for path in ["responses", "chat/completions"] {
        for (raw, input) in [
            ("private", None),
            (
                r#"{"error":{"message":"private","usage":{"input_tokens":5}}}"#,
                None,
            ),
            (
                r#"{"error":"private","usage":{"input_tokens":0,"output_tokens":-1}}"#,
                Some(0),
            ),
        ] {
            let call = failed_call(
                "responses",
                path,
                false,
                StatusCode::FORBIDDEN,
                "application/json",
                raw,
            )
            .await;
            assert_eq!(call.input_tokens, input);
            assert_eq!(call.output_tokens, None);
            assert_eq!(call.total_tokens, None);
            assert_eq!(call.estimated_cost_usd, None);
        }
    }
}
