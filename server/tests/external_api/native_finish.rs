use super::*;
use cursor_server::model::LlmCallSummary;

async fn recorded_reply(
    fixture: &mut NativeFixture,
    group: &str,
    mut request: Value,
    expected_limit: Option<i64>,
) -> LlmCallSummary {
    let path = match group {
        "chat" => "chat/completions",
        other => other,
    };
    let prior: HashSet<_> = fixture
        .store
        .llm_calls(100)
        .await
        .unwrap()
        .into_iter()
        .map(|call| call.call_id)
        .collect();
    request["model"] = json!(format!("{group}/native-model"));
    let (status, body) = send(
        fixture.router.clone(),
        "POST",
        &format!("/byok/v1/{path}"),
        Some(TEST_API_KEY),
        request.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, request["raw"].as_str().unwrap());
    request["model"] = json!("native-model");
    assert_eq!(fixture.requests.try_recv().unwrap().1, request);
    assert!(fixture.requests.is_empty());
    let calls = fixture.store.llm_calls(100).await.unwrap();
    assert_eq!(calls.len(), prior.len() + 1);
    let call = calls
        .into_iter()
        .find(|call| !prior.contains(&call.call_id))
        .unwrap();
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!(call.http_status, Some(200));
    assert_eq!(call.response_bytes, body.len() as i64);
    let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.max_output_tokens, expected_limit, "{group}");
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.finish_reason, call.finish_reason);
    assert_eq!(attempt.error_kind, call.error_kind);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.response_bytes, call.response_bytes);
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(attempt.first_text_at_ms, call.first_text_at_ms);
    assert_eq!(attempt.ttft_ms.is_some(), call.ttft_ms.is_some());
    call
}

async fn check_replies(stream: bool, cases: &[(&str, &str, Option<&str>)]) {
    let mut fixture = native_fixture().await;
    for &(group, raw, reason) in cases {
        let request = json!({"stream":stream,"raw":raw});
        let call = recorded_reply(&mut fixture, group, request, None).await;
        let expected = if reason.is_some() {
            "completed"
        } else {
            "error"
        };
        assert_eq!(call.status, expected, "{raw}");
        assert_eq!(call.finish_reason.as_deref(), reason, "{raw}");
        assert_eq!(
            call.error_kind.as_deref(),
            reason.is_none().then_some("provider")
        );
    }
}

#[tokio::test]
async fn native_output_limits_are_observed_without_changing_json_or_sse() {
    let mut fixture = native_fixture().await;
    for (group, fields, expected) in [
        ("chat", json!({"max_tokens":1}), Some(1)),
        (
            "chat",
            json!({"max_completion_tokens":i32::MAX}),
            Some(i64::from(i32::MAX)),
        ),
        (
            "chat",
            json!({"max_tokens":7,"max_completion_tokens":8}),
            None,
        ),
        (
            "chat",
            json!({"max_tokens":7,"max_completion_tokens":7}),
            None,
        ),
        (
            "chat",
            json!({"max_tokens":null,"max_completion_tokens":8}),
            None,
        ),
        ("chat", json!({"max_tokens":0}), None),
        ("chat", json!({"max_completion_tokens":"32"}), None),
        ("chat", json!({"max_output_tokens":32}), None),
        ("responses", json!({"max_output_tokens":77}), Some(77)),
        ("responses", json!({"max_output_tokens":1.5}), None),
        (
            "responses",
            json!({"max_output_tokens":i64::from(i32::MAX) + 1}),
            None,
        ),
        ("responses", json!({"max_completion_tokens":32}), None),
        ("messages", json!({"max_tokens":93}), Some(93)),
        ("messages", json!({"max_tokens":-1}), None),
        ("messages", json!({"max_tokens":false}), None),
        ("messages", json!({"max_output_tokens":32}), None),
    ] {
        let (json, sse) = match group {
            "chat" => (
                r#"{"choices":[{"finish_reason":"stop"}]}"#,
                "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            ),
            "responses" => (
                r#"{"status":"completed"}"#,
                "data: {\"type\":\"response.completed\"}\n\n",
            ),
            "messages" => (
                r#"{"stop_reason":"end_turn"}"#,
                "data: {\"type\":\"message_stop\"}\n\n",
            ),
            _ => unreachable!(),
        };
        for (stream, raw) in [(false, json), (true, sse)] {
            let mut request = fields.clone();
            request["stream"] = json!(stream);
            request["raw"] = json!(raw);
            let call = recorded_reply(&mut fixture, group, request, expected).await;
            assert_eq!(call.status, "completed", "{group} {fields} stream={stream}");
        }
    }
}

#[tokio::test]
async fn native_json_prioritizes_truncation_without_treating_tool_content_as_terminal() {
    check_replies(
        false,
        &[
            (
                "messages",
                r#"{"content":[{"type":"tool_use"}],"stop_reason":"model_context_window_exceeded"}"#,
                Some("length"),
            ),
            (
                "messages",
                r#"{"content":[{"type":"tool_use"}],"stop_reason":"end_turn"}"#,
                Some("tool_use"),
            ),
            ("messages", r#"{"content":[{"type":"tool_use"}]}"#, None),
            (
                "responses",
                r#"{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"function_call"}]}"#,
                Some("length"),
            ),
            ("responses", r#"{"status":"incomplete"}"#, Some("length")),
            (
                "responses",
                r#"{"status":"completed","output":[{"type":"function_call"}]}"#,
                Some("tool_use"),
            ),
            (
                "responses",
                r#"{"status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[{"type":"function_call"}]}"#,
                None,
            ),
            (
                "chat",
                r#"{"choices":[{"message":{"tool_calls":[{}]},"finish_reason":"length"}]}"#,
                Some("length"),
            ),
            (
                "chat",
                r#"{"choices":[{"message":{"function_call":{}},"finish_reason":"stop"}]}"#,
                Some("tool_use"),
            ),
            ("chat", r#"{"choices":[{"message":{"tool_calls":[{}]}}]}"#, None),
        ],
    )
    .await;
}

#[tokio::test]
async fn native_sse_prioritizes_truncation_across_tool_and_stop_events() {
    check_replies(
        true,
        &[
            (
                "messages",
                concat!(
                    "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\"}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"model_context_window_exceeded\"}}\n\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
                ),
                Some("length"),
            ),
            (
                "messages",
                concat!(
                    "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\"}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
                ),
                Some("tool_use"),
            ),
            (
                "responses",
                concat!(
                    "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\"}}\n\n",
                    "event: response.incomplete\ndata: {\"response\":{}}\n\n",
                ),
                Some("length"),
            ),
            (
                "responses",
                "data: {\"type\":\"response.incomplete\",\"response\":{\"output\":[{\"type\":\"function_call\"}]}}\n\n",
                Some("length"),
            ),
            (
                "responses",
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"incomplete\"}}\n\n",
                Some("length"),
            ),
            (
                "responses",
                "data: {\"type\":\"response.created\",\"response\":{\"status\":\"incomplete\"}}\n\n",
                None,
            ),
            (
                "chat",
                concat!(
                    "data: {\"choices\":[{\"finish_reason\":\"length\"}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{}]},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n",
                ),
                Some("length"),
            ),
            (
                "chat",
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{}]}}]}\n\n",
                    "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n",
                ),
                Some("tool_use"),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn native_stream_request_accepts_complete_vendor_json_and_records_it_once() {
    let raw = r#"{"model":"served","status":"incomplete","usage":{"output_tokens":5},"output":[{"type":"function_call"}]}"#;
    let mut fixture = native_fixture_with_error(Some((
        StatusCode::OK,
        "Application/Vnd.Test+Json; charset=UTF-8",
        raw,
    )))
    .await;
    fixture.store.set_detailed_logging(true).await.unwrap();
    let (status, body) = send(
        fixture.router.clone(),
        "POST",
        "/byok/v1/responses",
        Some(TEST_API_KEY),
        json!({"model":"responses/native-model","stream":true,"input":"fixture"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, raw);
    assert!(fixture.requests.try_recv().is_ok() && fixture.requests.is_empty());
    let calls = fixture.store.llm_calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.status, "completed");
    assert_eq!(call.finish_reason.as_deref(), Some("length"));
    assert_eq!(call.response_model_id.as_deref(), Some("served"));
    assert_eq!(call.output_tokens, Some(5));
    assert_eq!(call.response_bytes, raw.len() as i64);
    let chunks = fixture.store.llm_call_chunks(&call.call_id).await.unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].data, raw);
}

#[tokio::test]
async fn native_json_finds_visible_text_after_thinking_and_skips_non_text_blocks() {
    let mut fixture = native_fixture().await;
    for (group, reply, visible) in [
        (
            "messages",
            json!({"stop_reason":"end_turn", "content":[
                {"type":"thinking","thinking":"private"},
                {"type":"text","text":" \t"},
                {"type":"text","text":"正文"}
            ]}),
            true,
        ),
        (
            "messages",
            json!({"stop_reason":"tool_use", "content":[
                {"type":"thinking","text":"private"},
                {"type":"tool_use","text":"private"},
                {"type":"text","text":" \n"}
            ]}),
            false,
        ),
        (
            "responses",
            json!({"status":"completed","output_text":" ","output":[
                {"type":"reasoning","summary":[{"type":"summary_text","text":"private"}]},
                {"type":"message","content":[
                    {"type":"output_text","text":""},
                    {"type":"output_text","text":"正文"}
                ]}
            ]}),
            true,
        ),
        (
            "responses",
            json!({"status":"completed","output":[
                {"type":"reasoning","content":[{"type":"reasoning_text","text":"private"}]},
                {"type":"function_call","content":[{"type":"output_text","text":"private"}]},
                {"type":"message","content":[{"type":"reasoning_text","text":"private"}]}
            ]}),
            false,
        ),
    ] {
        let mut reply = reply;
        reply["usage"] = json!({"input_tokens":7,"output_tokens":4});
        let request = json!({"stream":false,"raw":reply.to_string()});
        let call = recorded_reply(&mut fixture, group, request, None).await;
        assert_eq!(call.status, "completed");
        assert_eq!(call.first_text_at_ms.is_some(), visible, "{reply}");
        assert_eq!(call.ttft_ms.is_some(), visible);
        assert_eq!(call.total_tokens, Some(11));
    }
}

#[tokio::test]
async fn native_sse_starts_text_timing_only_when_visible_content_arrives() {
    let mut fixture = native_fixture().await;
    for (group, hidden, visible) in [
        (
            "messages",
            concat!(
                "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"text\":\"private\"}}\n\n",
                "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"text\":\"private\"}}\n\n",
            ),
            concat!(
                "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"正文\"}}\n\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":7,\"output_tokens\":4}}\n\n",
                "data: {\"type\":\"message_stop\"}\n\n",
            ),
        ),
        (
            "responses",
            concat!(
                "data: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"private\"}\n\n",
                "data: {\"type\":\"response.function_call_arguments.delta\",\"delta\":\"private\"}\n\n",
            ),
            concat!(
                r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":7,"output_tokens":4},"output":[{"type":"reasoning"},{"type":"message","content":[{"type":"output_text","text":"正文"}]}]}}"#,
                "\n\n",
            ),
        ),
    ] {
        let raw = format!("{hidden}{visible}");
        let request = json!({"model":format!("{group}/native-model"), "stream":true,
            "raw":raw,"split":hidden.len()});
        let response = fixture
            .router
            .clone()
            .oneshot(
                Request::post(format!("/byok/v1/{group}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::AUTHORIZATION, TEST_BEARER)
                    .body(Body::from(request.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        assert_eq!(stream.next().await.unwrap().unwrap(), hidden);
        let running = fixture
            .store
            .llm_calls(3)
            .await
            .unwrap()
            .into_iter()
            .find(|call| call.status == "running")
            .unwrap();
        assert!(running.first_text_at_ms.is_none() && running.ttft_ms.is_none());
        fixture.resume.notify_one();
        assert_eq!(stream.next().await.unwrap().unwrap(), visible);
        let call = fixture
            .store
            .llm_call(&running.call_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.status, "completed");
        assert!(call.first_text_at_ms.is_some() && call.ttft_ms.is_some());
        assert_eq!(call.total_tokens, Some(11));
        assert_eq!(call.response_bytes, raw.len() as i64);
        let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].first_text_at_ms, call.first_text_at_ms);
        assert_eq!(attempts[0].total_tokens, call.total_tokens);
        assert!(fixture.requests.try_recv().is_ok() && fixture.requests.is_empty());
    }
}

#[tokio::test]
async fn native_chat_preserves_out_of_order_choices_in_json_and_interleaved_sse() {
    let mut fixture = native_fixture().await;
    let usage = json!({"prompt_tokens":7,"completion_tokens":4,"total_tokens":11});
    let reply = json!({"choices":[
        {"index":1,"message":{"role":"assistant","content":"首尾"},"finish_reason":"stop"},
        {"index":0,"message":{"role":"assistant","content":"中"},"finish_reason":"stop"}
    ],"usage":usage});
    let stream = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":1,"delta":{"content":"首"},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{"content":"中"},"finish_reason":"stop"}]}),
        json!({"choices":[{"index":1,"delta":{"content":"尾"},"finish_reason":"stop"}]}),
        json!({"choices":[],"usage":usage}),
    );
    for (stream, raw) in [(false, reply.to_string()), (true, stream)] {
        let request = json!({"stream":stream,"n":2,"raw":raw,
            "messages":[{"role":"user","content":"question"}]});
        let call = recorded_reply(&mut fixture, "chat", request, None).await;
        assert_eq!(call.status, "completed");
        assert_eq!(call.finish_reason.as_deref(), Some("stop"));
        assert!(call.error_kind.is_none() && call.error_message.is_none());
        assert!(call.first_text_at_ms.is_some() && call.ttft_ms.is_some());
        assert_eq!(call.total_tokens, Some(11));
    }
}

#[tokio::test]
async fn native_chat_any_rejection_fails_all_choices_and_retains_later_usage() {
    let mut fixture = native_fixture().await;
    let usage = json!({"prompt_tokens":7,"completion_tokens":4});
    for stream in [false, true] {
        let field = if stream { "delta" } else { "message" };
        for (second, problem) in [
            (json!({"finish_reason":"content_filter"}), "filtered"),
            (json!({(field):{"refusal":"private"}}), "refused"),
            (json!({"error":{"message":"private"}}), "choice error"),
        ] {
            let mut second = second;
            second["index"] = json!(1);
            let mut reply = json!({"model":"private","choices":[
                {"index":0,"finish_reason":"stop",(field):{"content":"private"}}, second
            ]});
            let raw = if stream {
                let tail = json!({"choices":[],"usage":usage});
                format!("data: {reply}\n\ndata: {tail}\n\ndata: [DONE]\n\n")
            } else {
                reply["usage"] = usage.clone();
                reply.to_string()
            };
            let request = json!({"stream":stream,"n":2,"raw":raw});
            let call = recorded_reply(&mut fixture, "chat", request, None).await;
            assert_eq!(call.status, "error", "{problem}");
            assert_eq!(call.error_kind.as_deref(), Some("provider"));
            let error = call.error_message.as_deref().unwrap();
            assert!(error.contains(problem) && !error.contains("private"));
            assert!(call.finish_reason.is_none() && call.response_model_id.is_none());
            assert!(call.first_text_at_ms.is_none() && call.ttft_ms.is_none());
            assert_eq!(call.input_tokens, Some(7));
            assert_eq!(call.output_tokens, Some(4));
            assert_eq!(call.total_tokens, Some(11));
        }
    }
}

#[tokio::test]
async fn native_chat_all_choices_contribute_visible_text_and_finish_priority() {
    let mut fixture = native_fixture().await;
    for stream in [false, true] {
        let field = if stream { "delta" } else { "message" };
        for (first, second, reason) in [
            ("stop", "stop", "stop"),
            ("stop", "tool_calls", "tool_use"),
            ("tool_calls", "length", "length"),
            ("length", "tool_calls", "length"),
        ] {
            let reply = json!({"choices":[
                {"index":0,"finish_reason":first,(field):{"content":" ","reasoning_content":"private"}},
                {"index":1,"finish_reason":second,(field):{"content":"正文","refusal":""}}
            ]});
            let raw = if stream {
                format!("data: {reply}\n\ndata: [DONE]\n\n")
            } else {
                reply.to_string()
            };
            let request = json!({"stream":stream,"n":2,"raw":raw});
            let call = recorded_reply(&mut fixture, "chat", request, None).await;
            assert_eq!(call.status, "completed");
            assert_eq!(call.finish_reason.as_deref(), Some(reason));
            assert!(call.first_text_at_ms.is_some() && call.ttft_ms.is_some());
        }
    }
    let reply = json!({"choices":[{"finish_reason":"stop"},{"finish_reason":null}]});
    let request = json!({"stream":false,"n":2,"raw":reply.to_string()});
    let call = recorded_reply(&mut fixture, "chat", request, None).await;
    assert_eq!(call.status, "error");
    assert!(call.finish_reason.is_none());
}
