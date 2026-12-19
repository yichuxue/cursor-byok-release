use super::*;

macro_rules! completed {
    ($($frame:literal,)* => $fields:literal) => {
        concat!(
            $("data: ", $frame, "\n\n",)*
            r#"data: {"type":"response.completed","response":{"status":"completed","model":"served-v1","usage":{"input_tokens":7,"output_tokens":4,"total_tokens":11,"input_tokens_details":{"cached_tokens":2},"output_tokens_details":{"reasoning_tokens":1}},"#,
            $fields, "}}\n\n"
        )
    };
}

enum Reply<'a> {
    Text(&'a str),
    Tools(&'a str, &'a [(&'a str, &'a str)]),
    Truncated(&'a str),
    Error,
}

fn check_chat(frames: &[Value], stream: bool, text: &str, tools: &[(&str, &str)], reason: &str) {
    let choices = || frames.iter().map(|frame| &frame["choices"][0]);
    let parts = || choices().map(|choice| &choice[if stream { "delta" } else { "message" }]);
    assert_eq!(
        choices()
            .filter_map(|choice| choice["finish_reason"].as_str())
            .collect::<Vec<_>>(),
        [reason]
    );
    assert_eq!(
        parts()
            .filter_map(|part| part["content"].as_str())
            .collect::<String>(),
        text
    );
    let mut calls = Vec::new();
    for part in parts() {
        for call in part["tool_calls"].as_array().into_iter().flatten() {
            let index = if stream {
                call["index"].as_u64().unwrap() as usize
            } else {
                calls.len()
            };
            if let Some(id) = call["id"].as_str() {
                assert_eq!(index, calls.len());
                assert_eq!(call["function"]["name"], "lookup");
                calls.push((id, String::new()));
            }
            calls[index]
                .1
                .push_str(call["function"]["arguments"].as_str().unwrap());
        }
    }
    assert_eq!(calls.len(), tools.len());
    for ((id, arguments), expected) in calls.iter().zip(tools) {
        assert_eq!((*id, arguments.as_str()), *expected);
    }
}

fn check_messages(
    frames: &[Value],
    stream: bool,
    text: &str,
    tools: &[(&str, &str)],
    reason: &str,
) {
    let blocks = if stream {
        let mut blocks = Vec::new();
        let mut active = None;
        for frame in frames {
            let index = frame["index"].as_u64();
            match frame["type"].as_str().unwrap() {
                "content_block_start" => {
                    assert!(active.is_none());
                    assert_eq!(index, Some(blocks.len() as u64));
                    active = Some((frame["content_block"].clone(), String::new()));
                }
                "content_block_delta" => {
                    assert_eq!(index, Some(blocks.len() as u64));
                    let (block, data) = active.as_mut().unwrap();
                    let field = if block["type"] == "text" {
                        "text"
                    } else {
                        "partial_json"
                    };
                    data.push_str(frame["delta"][field].as_str().unwrap());
                }
                "content_block_stop" => {
                    assert_eq!(index, Some(blocks.len() as u64));
                    let (mut block, data) = active.take().unwrap();
                    if block["type"] == "text" {
                        block["text"] = Value::String(data);
                    } else {
                        block["input"] = serde_json::from_str(&data).unwrap();
                    }
                    blocks.push(block);
                }
                "message_delta" => assert_eq!(frame["delta"]["stop_reason"], reason),
                "message_start" | "message_stop" => {}
                _ => panic!("unexpected Messages event"),
            }
        }
        assert!(active.is_none());
        assert_eq!(
            frames
                .iter()
                .filter(|frame| frame["type"] == "message_delta")
                .count(),
            1
        );
        blocks
    } else {
        assert_eq!(frames[0]["stop_reason"], reason);
        frames[0]["content"].as_array().unwrap().clone()
    };
    let mut actual = String::new();
    let mut expected = tools.iter();
    for block in blocks {
        if block["type"] == "text" {
            actual.push_str(block["text"].as_str().unwrap());
        } else {
            let (id, arguments) = expected.next().unwrap();
            assert_eq!(
                block,
                json!({"type":"tool_use","id":id,"name":"lookup","input":serde_json::from_str::<Value>(arguments).unwrap()})
            );
        }
    }
    assert_eq!(actual, text);
    assert!(expected.next().is_none());
}

async fn check(raw: &'static str, reply: Reply<'_>) {
    let (text, tools, finish, chat_reason, messages_reason) = match reply {
        Reply::Text(text) => (text, &[][..], Some("stop"), "stop", "end_turn"),
        Reply::Tools(text, tools) => (text, tools, Some("tool_use"), "tool_calls", "tool_use"),
        Reply::Truncated(text) => (text, &[][..], Some("length"), "length", "max_tokens"),
        Reply::Error => ("", &[][..], None, "", ""),
    };
    let mut fixture =
        native_fixture_with_error(Some((StatusCode::OK, "text/event-stream", raw))).await;
    for path in ["chat/completions", "messages"] {
        let chat = path == "chat/completions";
        let tool = if chat {
            json!({"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}})
        } else {
            json!({"name":"lookup","input_schema":{"type":"object"}})
        };
        for stream in [false, true] {
            let request = json!({"model":"responses/native-model","messages":[{"role":"user","content":"hello"}],
                "tools":[tool],"max_tokens":64,"stream":stream});
            let (status, body) = send(
                fixture.router.clone(),
                "POST",
                &format!("/byok/v1/{path}"),
                Some(TEST_API_KEY),
                request,
            )
            .await;
            let (_, sent, uri) = fixture.requests.try_recv().unwrap();
            assert!(uri.path().ends_with("/responses") && fixture.requests.is_empty());
            assert_eq!(sent["stream"], true);
            assert_eq!(sent["model"], "native-model");
            assert_eq!(sent["max_output_tokens"], 64);
            assert!(sent.get("max_tokens").is_none());
            assert!(!body.contains("private-"), "{path} stream={stream}: {body}");
            if finish.is_none() {
                if stream {
                    assert_eq!(status, StatusCode::OK);
                    assert_eq!(body.matches("event: error").count(), 1, "{raw}");
                    assert_eq!(body.matches("upstream_error").count(), 1);
                    assert!(!body.contains("[DONE]") && !body.contains("message_stop"));
                } else {
                    assert_eq!(status, StatusCode::BAD_GATEWAY, "{raw}");
                }
                continue;
            }
            assert_eq!(status, StatusCode::OK, "{body}");
            let frames: Vec<Value> = if stream {
                assert!(!body.contains("event: error"), "{body}");
                assert_eq!(
                    body.matches(if chat {
                        "[DONE]"
                    } else {
                        "event: message_stop"
                    })
                    .count(),
                    1
                );
                body.lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                    .filter(|data| *data != "[DONE]")
                    .map(|data| serde_json::from_str(data).unwrap())
                    .collect()
            } else {
                vec![serde_json::from_str(&body).unwrap()]
            };
            let reports = frames
                .iter()
                .filter_map(|frame| frame["usage"].as_object())
                .collect::<Vec<_>>();
            assert_eq!(reports.len(), 1);
            if chat {
                check_chat(&frames, stream, text, tools, chat_reason);
                assert_eq!(reports[0]["prompt_tokens"], 7);
                assert_eq!(reports[0]["completion_tokens"], 4);
                assert_eq!(reports[0]["total_tokens"], 11);
            } else {
                check_messages(&frames, stream, text, tools, messages_reason);
                assert_eq!(reports[0]["input_tokens"], 5);
                assert_eq!(reports[0]["cache_read_input_tokens"], 2);
                assert_eq!(reports[0]["output_tokens"], 4);
            }
        }
    }
    let calls = fixture.store.llm_calls(5).await.unwrap();
    assert_eq!(calls.len(), 4);
    for call in calls {
        assert_eq!(
            call.status,
            if finish.is_some() {
                "completed"
            } else {
                "error"
            }
        );
        assert_eq!(call.finish_reason.as_deref(), finish);
        assert_eq!(call.send_state, SendState::ResponseReceived);
        assert_eq!(call.http_status, Some(200));
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.output_tokens, Some(4));
        assert_eq!(call.total_tokens, Some(11));
        assert_eq!(call.cache_read_tokens, Some(2));
        assert_eq!(call.reasoning_tokens, Some(1));
        if finish.is_some() {
            assert_eq!(call.response_model_id.as_deref(), Some("served-v1"));
            assert_eq!(call.ttft_ms.is_some(), !text.is_empty());
            assert_eq!(call.first_text_at_ms.is_some(), !text.is_empty());
        } else {
            assert_eq!(call.error_kind.as_deref(), Some("provider"));
        }
        let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(attempt.status, call.status);
        assert_eq!(attempt.max_output_tokens, Some(64));
        assert_eq!(attempt.error_kind, call.error_kind);
        assert_eq!(attempt.send_state, call.send_state);
        assert_eq!(attempt.response_model_id, call.response_model_id);
        assert_eq!(attempt.finish_reason, call.finish_reason);
        assert_eq!(attempt.input_tokens, call.input_tokens);
        assert_eq!(attempt.output_tokens, call.output_tokens);
        assert_eq!(attempt.total_tokens, call.total_tokens);
        assert_eq!(attempt.cache_read_tokens, call.cache_read_tokens);
        assert_eq!(attempt.reasoning_tokens, call.reasoning_tokens);
        assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
        assert!(!serde_json::to_string(&(&call, attempt))
            .unwrap()
            .contains("private-"));
    }
}

#[tokio::test]
async fn terminal_snapshot_supplies_text_and_parallel_calls_once() {
    check(
        completed!(=> r#""output_text":"仅终帧""#),
        Reply::Text("仅终帧"),
    )
    .await;
    let mixed = completed!(=> r#""output":[{"type":"reasoning","id":"rs_1","encrypted_content":"private-reasoning"},{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"答"},{"type":"output_text","text":"案"}]},{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"{\"q\":1}"},{"type":"function_call","id":"fc_2","call_id":"call_2","name":"lookup","arguments":"{\"q\":2}"}],"output_text":"答案""#);
    check(
        mixed,
        Reply::Tools(
            "答案",
            &[("call_1", r#"{"q":1}"#), ("call_2", r#"{"q":2}"#)],
        ),
    )
    .await;
}

#[tokio::test]
async fn structured_messages_and_done_parts_work_without_aggregate_text() {
    let structured = completed!(=> r#""output":[{"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"答"},{"type":"output_text","text":"答"}]},{"type":"message","id":"msg_2","role":"assistant","content":[{"type":"output_text","text":"答"}]}]"#);
    check(structured, Reply::Text("答答答")).await;
    let parts = completed!(
        r#"{"type":"response.content_part.done","output_index":0,"item_id":"msg_1","content_index":0,"part":{"type":"output_text","text":"甲"}}"#,
        r#"{"type":"response.output_text.done","output_index":0,"item_id":"msg_1","content_index":1,"text":"乙"}"#,
        r#"{"type":"response.output_item.done","output_index":1,"item":{"type":"message","id":"msg_2","content":[{"type":"output_text","text":"丙"}]}}"#,
        => r#""id":"resp_1""#
    );
    check(parts, Reply::Text("甲乙丙")).await;
    let suffix = completed!(
        r#"{"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"甲"}"#,
        => r#""output":[{"type":"message","content":[{"type":"output_text","text":"甲乙"},{"type":"output_text","text":"丙"}]}]"#
    );
    check(suffix, Reply::Text("甲乙丙")).await;
}

#[tokio::test]
async fn text_snapshots_reconcile_each_output_and_content_part() {
    let partial = completed!(
        r#"{"type":"response.output_text.delta","delta":"你"}"#,
        => r#""output_text":"你好""#
    );
    check(partial, Reply::Text("你好")).await;
    let parts = completed!(
        r#"{"type":"response.output_text.delta","output_index":0,"item_id":"msg_1","content_index":0,"delta":"你"}"#,
        r#"{"type":"response.output_text.done","output_index":0,"item_id":"msg_1","content_index":0,"text":"你好"}"#,
        r#"{"type":"response.content_part.done","output_index":0,"item_id":"msg_1","content_index":0,"part":{"type":"output_text","text":"你好"}}"#,
        r#"{"type":"response.output_text.done","output_index":0,"item_id":"msg_1","content_index":1,"text":"，"}"#,
        r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"message","id":"msg_1","content":[{"type":"output_text","text":"你好"},{"type":"output_text","text":"，"}]}}"#,
        r#"{"type":"response.output_text.delta","output_index":1,"item_id":"msg_2","content_index":0,"delta":"世"}"#,
        => r#""output":[{"type":"message","id":"msg_1","content":[{"type":"output_text","text":"你好"},{"type":"output_text","text":"，"}]},{"type":"message","id":"msg_2","content":[{"type":"output_text","text":"世界"}]}],"output_text":"你好，世界""#
    );
    check(parts, Reply::Text("你好，世界")).await;
}

#[tokio::test]
async fn tool_snapshots_complete_partial_or_duplicate_arguments_once() {
    let partial = completed!(
        r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup"}}"#,
        r#"{"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":"{\"q\":"}"#,
        => r#""output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"{\"q\":1}"}]"#
    );
    let repeated = completed!(
        r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup"}}"#,
        r#"{"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":"{\"q\":1}"}"#,
        r#"{"type":"response.function_call_arguments.done","output_index":0,"item_id":"fc_1","arguments":"{\"q\":1}"}"#,
        r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"{\"q\":1}"}}"#,
        => r#""output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"{\"q\":1}"}]"#
    );
    for raw in [partial, repeated] {
        check(raw, Reply::Tools("", &[("call_1", r#"{"q":1}"#)])).await;
    }
}

#[tokio::test]
async fn conflicting_snapshots_fail_without_a_success_marker_and_keep_usage() {
    macro_rules! invalid_terminal {
        ($status:literal, $envelope:literal) => {
            concat!(
                r#"data: {"type":"response.completed","#, $envelope,
                r#""response":{"status":""#, $status,
                r#"","model":"served-v1","usage":{"input_tokens":7,"output_tokens":4,"total_tokens":11,"input_tokens_details":{"cached_tokens":2},"output_tokens_details":{"reasoning_tokens":1}},"output":[{"type":"function_call","id":"fc_1","call_id":"private-tool","name":"lookup","arguments":"{}"}]}}"#,
                "\n\n"
            )
        };
    }
    for raw in [
        completed!(
            r#"{"type":"response.created","response":{"id":"resp_original","status":"in_progress"}}"#,
            => r#""id":"resp_replaced","output_text":"private-output""#
        ),
        invalid_terminal!("in_progress", ""),
        invalid_terminal!("queued", ""),
        invalid_terminal!("completed", r#""status":"in_progress","#),
        invalid_terminal!("completed", r#""status":"queued","#),
        invalid_terminal!(
            "completed",
            r#""incomplete_details":{"reason":"content_filter"},"#
        ),
        invalid_terminal!(
            "completed",
            r#""output":[{"type":"message","content":[{"type":"refusal","refusal":"private-refusal"}]}],"#
        ),
        completed!(=> r#""output":[{"type":"function_call","id":"fc_1","call_id":"private-other","name":"other","arguments":"{}"}]"#),
        completed!(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"private-tool","name":"lookup"}}"#,
            => r#""output":[{"type":"function_call","id":"fc_1","call_id":"private-tool","name":null,"arguments":"{}"}]"#
        ),
        completed!(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"private-tool","name":"lookup"}}"#,
            => r#""output":[{"type":"function_call","id":"fc_1","call_id":null,"name":"lookup","arguments":"{}"}]"#
        ),
        completed!(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"private-tool","name":"lookup"}}"#,
            => r#""output":[{"type":"function_call","id":"fc_1","call_id":"private-tool","name":"","arguments":"{}"}]"#
        ),
        completed!(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"private-tool","name":"lookup"}}"#,
            => r#""output":[{"type":"function_call","id":"fc_1","call_id":"","name":"lookup","arguments":"{}"}]"#
        ),
        completed!(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"private-delta","name":"lookup"}}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":"{}"}"#,
            => r#""output":[]"#
        ),
        completed!(
            r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"private-done","name":"lookup","arguments":"{}"}}"#,
            => r#""output":[]"#
        ),
        completed!(
            r#"{"type":"response.output_text.delta","output_index":0,"item_id":"msg_1","content_index":0,"delta":"visible"}"#,
            => r#""output":[]"#
        ),
        completed!(
            r#"{"type":"response.output_text.delta","output_index":0,"item_id":"msg_1","content_index":0,"delta":"visible"}"#,
            => r#""output":[{"type":"message","id":"msg_1","content":[]}]"#
        ),
        completed!(
            r#"{"type":"response.output_text.done","output_index":0,"item_id":"msg_1","content_index":0,"text":"visible"}"#,
            r#"{"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"private-omitted","name":"lookup","arguments":"{}"}}"#,
            => r#""output":[{"type":"message","id":"msg_1","content":[{"type":"output_text","text":"visible"}]}]"#
        ),
        completed!(=> r#""output":[{"type":"message","content":[{"type":"output_text","text":"private-structured"}]}],"output_text":"private-aggregate""#),
        completed!(
            r#"{"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":"visible"}"#,
            => r#""output":[{"type":"function_call","id":"fc_1","call_id":"private-call","name":"lookup","arguments":"{}"},{"type":"message","content":[{"type":"output_text","text":"private-conflict"}]}]"#
        ),
        completed!(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup"}}"#,
            => r#""output":[{"type":"function_call","id":"fc_1","call_id":"private-replaced","name":"lookup","arguments":"{}"}]"#
        ),
        completed!(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup"}}"#,
            => r#""output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"private-renamed","arguments":"{}"}]"#
        ),
        completed!(
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup"}}"#,
            r#"{"type":"response.function_call_arguments.done","output_index":0,"item_id":"fc_1","arguments":"{}"}"#,
            => r#""output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"{} "}]"#
        ),
        completed!(=> r#""output":[{"type":"message","content":[{"type":"output_text","text":"private-text"},{"type":"refusal","refusal":"private-refusal"}]}]"#),
        completed!(=> r#""error":{"message":"private-error"},"output_text":"private-output""#),
    ] {
        check(raw, Reply::Error).await;
    }
}

#[tokio::test]
async fn incomplete_response_retains_the_partial_text_without_starting_new_tools() {
    let raw = concat!(
        r#"data: {"type":"response.output_text.delta","delta":"partial"}"#,
        "\n\n",
        r#"data: {"type":"response.incomplete","response":{"status":"incomplete","model":"served-v1","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":7,"output_tokens":4,"total_tokens":11,"input_tokens_details":{"cached_tokens":2},"output_tokens_details":{"reasoning_tokens":1}},"output":[{"type":"message","content":[{"type":"output_text","text":"partial"}]},{"type":"function_call","id":"fc_1","call_id":"private-unfinished","name":"lookup","arguments":"{}"}]}}"#,
        "\n\n"
    );
    check(raw, Reply::Truncated("partial")).await;
    macro_rules! incomplete_message {
        ($prefix:literal) => {
            concat!(
                $prefix,
                r#"data: {"type":"response.incomplete","response":{"status":"incomplete","model":"served-v1","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":7,"output_tokens":4,"total_tokens":11,"input_tokens_details":{"cached_tokens":2},"output_tokens_details":{"reasoning_tokens":1}},"output":[{"type":"message","id":"msg_1","role":"assistant","status":"incomplete","content":[{"type":"output_text","text":"保留正文"}]},{"type":"reasoning","id":"rs_1","encrypted_content":"private-replay"},{"type":"function_call","id":"fc_1","call_id":"private-tool","name":"lookup","arguments":"{}"}]}}"#,
                "\n\n"
            )
        };
    }
    for snapshot in [
        incomplete_message!(""),
        incomplete_message!("data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"item_id\":\"msg_1\",\"content_index\":0,\"delta\":\"保留\"}\n\n"),
    ] {
        check(snapshot, Reply::Truncated("保留正文")).await;
    }
}

#[tokio::test]
async fn incomplete_response_discards_early_tool_metadata_arguments_and_finished_items() {
    macro_rules! interrupted {
        ($($frame:literal),+) => {
            concat!(
                r#"data: {"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"visible"}"#, "\n\n",
                $("data: ", $frame, "\n\n",)+
                r#"data: {"type":"response.incomplete","response":{"status":"incomplete","model":"served-v1","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":7,"output_tokens":4,"total_tokens":11,"input_tokens_details":{"cached_tokens":2},"output_tokens_details":{"reasoning_tokens":1}}}}"#, "\n\n"
            )
        };
    }
    for raw in [
        interrupted!(
            r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"private-call","name":"lookup","arguments":""}}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":"{\"q\":"}"#
        ),
        interrupted!(
            r#"{"type":"response.function_call_arguments.delta","output_index":1,"item_id":"fc_1","delta":"{\"q\":\"private-input\"}"}"#
        ),
        interrupted!(
            r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"private-call","name":"lookup"}}"#,
            r#"{"type":"response.function_call_arguments.done","output_index":1,"item_id":"fc_1","arguments":"{}"}"#,
            r#"{"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"private-call","name":"lookup","arguments":"{}"}}"#
        ),
    ] {
        check(raw, Reply::Truncated("visible")).await;
    }
}
