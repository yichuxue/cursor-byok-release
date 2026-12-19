use super::*;

const CHAT: &str = "/byok/v1/chat/completions";
const RESPONSES: &str = "/byok/v1/responses";
const MESSAGES: &str = "/byok/v1/messages";
const CLIENTS: [(&str, bool); 4] = [
    (CHAT, false),
    (CHAT, true),
    (RESPONSES, false),
    (RESPONSES, true),
];

fn request(path: &str, stream: bool, format: Value) -> Value {
    let mut body = json!({"model":"google/gemini-test","stream":stream});
    if path == CHAT {
        body["messages"] = json!([{"role":"user","content":"answer"}]);
        body["max_completion_tokens"] = json!(37);
        body["response_format"] = format;
    } else {
        body["input"] = json!("answer");
        body["max_output_tokens"] = json!(37);
        body["text"] = json!({"format":format});
    }
    body
}

fn reply(stream: bool, parts: &[&str], finish: &str) -> Reply {
    let mut content = vec![json!({"thought":true,"text":"private-thought"})];
    content.extend(parts.iter().map(|text| json!({"text":text})));
    let mut end = json!({
        "candidates":[{"finishReason":finish}],
        "usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3,"thoughtsTokenCount":2}
    });
    if stream {
        let mut events = String::new();
        for part in content {
            events.push_str(&frame(json!({"candidates":[{"content":{"parts":[part]}}]})));
        }
        events.push_str(&frame(end));
        Reply::stream(events)
    } else {
        end["candidates"][0]["content"] = json!({"parts":content});
        Reply::json(end)
    }
}

fn check_answer(body: &str, path: &str, stream: bool, expected: &str, truncated: bool) {
    assert!(!body.contains("private-thought") && !body.contains("event: error"));
    let finish = if truncated { "length" } else { "stop" };
    let status = if truncated { "incomplete" } else { "completed" };
    let response: Value = if stream {
        let frames = events(body);
        let text: String = frames
            .iter()
            .filter_map(|event| {
                if path == CHAT {
                    event["choices"][0]["delta"]["content"].as_str()
                } else if event["type"] == "response.output_text.delta" {
                    event["delta"].as_str()
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(text, expected);
        let last = frames.last().unwrap();
        if path == CHAT {
            assert!(body.trim_end().ends_with("data: [DONE]"));
            let reasons: Vec<_> = frames
                .iter()
                .filter_map(|event| event["choices"][0]["finish_reason"].as_str())
                .collect();
            assert_eq!(reasons, [finish]);
            last.clone()
        } else {
            assert_eq!(last["type"], format!("response.{status}"));
            last["response"].clone()
        }
    } else {
        serde_json::from_str(body).unwrap()
    };
    if path == RESPONSES {
        assert_eq!(response["output_text"], expected);
        assert_eq!(response["status"], status);
        if truncated {
            assert_eq!(response["output"][0]["status"], "incomplete");
            assert_eq!(
                response["incomplete_details"]["reason"],
                "max_output_tokens"
            );
        }
    } else if !stream {
        assert_eq!(response["choices"][0]["message"]["content"], expected);
        assert_eq!(response["choices"][0]["finish_reason"], finish);
    }
    assert_eq!(response["usage"]["total_tokens"], 12);
}

async fn check_calls(store: &Store, count: usize, status: &str, finish: Option<&str>) {
    let calls = store.llm_calls(100).await.unwrap();
    assert_eq!(calls.len(), count);
    for call in calls {
        assert_eq!(call.status, status);
        assert_eq!(call.send_state, SendState::ResponseReceived);
        if let Some(reason) = finish {
            assert_eq!(call.finish_reason.as_deref(), Some(reason));
        }
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.output_tokens, Some(5));
        assert_eq!(call.reasoning_tokens, Some(2));
        assert_eq!(call.total_tokens, Some(12));
        let attempts = store.llm_call_attempts(&call.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(attempt.status, call.status);
        assert_eq!(attempt.max_output_tokens, Some(37));
        assert_eq!(attempt.finish_reason, call.finish_reason);
        assert_eq!(attempt.send_state, call.send_state);
        assert_eq!(attempt.total_tokens, call.total_tokens);
        assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    }
}

#[tokio::test]
async fn json_objects_and_explicit_text_keep_their_format_across_json_and_sse() {
    let cases = [
        ("json_object", &["{}"][..]),
        (
            "json_object",
            &[r#"{"city":"杭"#, r#"州","data":[true,7]}"#][..],
        ),
        ("text", &["plain ", "answer"][..]),
    ];
    for upstream_stream in [false, true] {
        let replies = cases
            .iter()
            .flat_map(|(_, parts)| {
                std::iter::repeat_n(reply(upstream_stream, parts, "STOP"), CLIENTS.len())
            })
            .collect();
        let (base, received, task) = script(replies).await;
        let (router, store, _directory) = configured_gateway(&base, upstream_stream).await;
        for (kind, parts) in cases {
            let mut generation = json!({"maxOutputTokens":37});
            if kind == "json_object" {
                generation["responseMimeType"] = json!("application/json");
                generation["responseJsonSchema"] = json!({"type":"object"});
            }
            for (path, stream) in CLIENTS {
                let body = request(path, stream, json!({"type":kind}));
                let (status, answer) = send(router.clone(), path, body).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{path} {kind} stream={stream}: {answer}"
                );
                check_answer(&answer, path, stream, &parts.concat(), false);
                let requests = received.lock().await;
                let (uri, _, native) = requests.last().unwrap();
                let method = if upstream_stream {
                    "streamGenerateContent?alt=sse"
                } else {
                    "generateContent"
                };
                assert_eq!(uri, &format!("/v1beta/models/gemini-test:{method}"));
                assert_eq!(native["generationConfig"], generation);
                assert_eq!(
                    native["contents"],
                    json!([{"role":"user","parts":[{"text":"answer"}]}])
                );
            }
        }
        let count = CLIENTS.len() * cases.len();
        assert_eq!(received.lock().await.len(), count);
        check_calls(&store, count, "completed", Some("stop")).await;
        task.abort();
        store.close().await;
    }
}

#[tokio::test]
async fn invalid_json_objects_fail_once_without_a_success_terminal_and_keep_usage() {
    let cases = [
        "[]",
        "42",
        "null",
        r#"{"broken":"#,
        "{} {}",
        r#"{"text":"\uD800"}"#,
        r#"{"n":1e400}"#,
    ];
    for upstream_stream in [false, true] {
        let replies = cases
            .iter()
            .flat_map(|&text| {
                std::iter::repeat_n(reply(upstream_stream, &[text], "STOP"), CLIENTS.len())
            })
            .collect();
        let (base, received, task) = script(replies).await;
        let (router, store, _directory) = configured_gateway(&base, upstream_stream).await;
        for text in cases {
            for (path, stream) in CLIENTS {
                let body = request(path, stream, json!({"type":"json_object"}));
                let (status, answer) = send(router.clone(), path, body).await;
                assert!(!answer.contains("private-thought"));
                if stream {
                    assert_eq!(status, StatusCode::OK);
                    assert_eq!(
                        answer.matches("event: error").count(),
                        1,
                        "{path} {text}: {answer}"
                    );
                    assert!(!answer.contains("[DONE]"));
                    for event in [
                        "response.output_text.done",
                        "response.content_part.done",
                        "response.output_item.done",
                    ] {
                        assert!(!answer.contains(event), "{path}: {event}");
                    }
                    let frames = events(&answer);
                    assert!(frames.last().unwrap()["error"].is_object());
                    for event in frames {
                        assert!(event["choices"][0]["finish_reason"].is_null());
                        assert_ne!(event["type"], "response.completed");
                        assert_ne!(event["type"], "response.incomplete");
                    }
                } else {
                    assert_eq!(status, StatusCode::BAD_GATEWAY, "{path} {text}: {answer}");
                    let error: Value = serde_json::from_str(&answer).unwrap();
                    assert!(error["error"].is_object());
                }
            }
        }
        let count = CLIENTS.len() * cases.len();
        assert_eq!(received.lock().await.len(), count);
        check_calls(&store, count, "error", None).await;
        task.abort();
        store.close().await;
    }
}

#[tokio::test]
async fn output_limit_preserves_partial_json_and_reports_truncation() {
    let partial = r#"{"city":"#;
    let replies = vec![reply(true, &[partial], "MAX_TOKENS"); CLIENTS.len()];
    let (base, received, task) = script(replies).await;
    let (router, store, _directory) = gateway(&base).await;
    for (path, stream) in CLIENTS {
        let body = request(path, stream, json!({"type":"json_object"}));
        let (status, answer) = send(router.clone(), path, body).await;
        assert_eq!(status, StatusCode::OK);
        check_answer(&answer, path, stream, partial, true);
    }
    assert_eq!(received.lock().await.len(), CLIENTS.len());
    check_calls(&store, CLIENTS.len(), "completed", Some("length")).await;
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn unsupported_formats_and_tool_combinations_make_no_calls() {
    let (base, received, task) = script(vec![]).await;
    let (router, store, _directory) = gateway(&base).await;
    for (path, stream) in CLIENTS {
        let mut invalid = vec![];
        for format in [
            json!(null),
            json!("json_object"),
            json!({}),
            json!({"type":"unknown"}),
            json!({"type":"json_object","override":true}),
            json!({"type":"text","schema":{}}),
            json!({"type":"json_schema","name":"reply","schema":{"type":"object"}}),
        ] {
            invalid.push(request(path, stream, format));
        }
        let mut mixed = request(path, stream, json!({"type":"json_object"}));
        mixed["tools"] = if path == CHAT {
            json!([{"type":"function","function":{"name":"lookup","parameters":{"type":"object","properties":{}}}}])
        } else {
            json!([{"type":"function","name":"lookup","parameters":{"type":"object","properties":{}}}])
        };
        invalid.push(mixed);
        let mut misplaced = request(path, stream, json!({"type":"text"}));
        if path == CHAT {
            misplaced["text"] = json!({"format":{"type":"json_object"}});
            invalid.push(request(
                path,
                stream,
                json!({"type":"json_schema","json_schema":{"name":"reply","schema":{"type":"object"}}}),
            ));
        } else {
            misplaced["response_format"] = json!({"type":"json_object"});
            for text in [
                json!({}),
                json!(null),
                json!({"format":{"type":"text"},"verbosity":"low"}),
            ] {
                let mut body = request(path, stream, json!({"type":"text"}));
                body["text"] = text;
                invalid.push(body);
            }
        }
        invalid.push(misplaced);
        for body in invalid {
            let (status, detail) = send(router.clone(), path, body.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {body}: {detail}");
        }
    }
    for stream in [false, true] {
        for (field, value) in [
            ("response_format", json!({"type":"json_object"})),
            ("text", json!({"format":{"type":"json_object"}})),
            (
                "output_config",
                json!({"format":{"type":"json_schema","schema":{"type":"object"}}}),
            ),
        ] {
            let mut body = json!({"model":"google/gemini-test","stream":stream,"max_tokens":37,
                "messages":[{"role":"user","content":"answer"}]});
            body[field] = value;
            let (status, detail) = send(router.clone(), MESSAGES, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {detail}");
        }
    }
    assert!(received.lock().await.is_empty());
    assert!(store.llm_calls(100).await.unwrap().is_empty());
    task.abort();
    store.close().await;
}
