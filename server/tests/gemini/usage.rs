use super::*;

fn response_usage(path: &str, stream: bool, body: &str) -> (String, Value) {
    let frames = if stream {
        events(body)
    } else {
        vec![serde_json::from_str(body).unwrap()]
    };
    let last = frames.last().unwrap();
    let (id, usage) = match (path, stream) {
        ("responses", true) => {
            assert_eq!(last["type"], "response.completed");
            (&last["response"]["id"], &last["response"]["usage"])
        }
        ("messages", true) => {
            assert_eq!(last["type"], "message_stop");
            let delta = &frames[frames.len() - 2];
            assert_eq!(delta["type"], "message_delta");
            (&frames[0]["message"]["id"], &delta["usage"])
        }
        ("chat/completions", true) => {
            assert!(body.trim_end().ends_with("data: [DONE]"));
            assert_eq!(last["choices"], json!([]));
            (&last["id"], &last["usage"])
        }
        (_, false) => (&last["id"], &last["usage"]),
        _ => unreachable!(),
    };
    (id.as_str().unwrap().to_owned(), usage.clone())
}

fn expected_usage(
    path: &str,
    output: Option<i64>,
    reasoning: Option<i64>,
    total: Option<i64>,
) -> Value {
    let (input_key, output_key) = match path {
        "chat/completions" => ("prompt_tokens", "completion_tokens"),
        "responses" => ("input_tokens", "output_tokens"),
        "messages" => return json!({"input_tokens":7,"output_tokens":output}),
        _ => unreachable!(),
    };
    let mut usage = json!({(input_key):7,(output_key):output,"total_tokens":total});
    if let Some(reasoning) = reasoning {
        usage[format!("{output_key}_details")] = json!({"reasoning_tokens":reasoning});
    }
    usage
}

#[tokio::test]
async fn chat_stream_options_return_only_reported_usage_before_done() {
    let request = json!({
        "model":"google/gemini-test", "stream":true, "stream_options":{"include_usage":true},
        "messages":[{"role":"user","content":"hello"}]
    });
    let answer =
        json!({"candidates":[{"content":{"parts":[{"text":"answer"}]},"finishReason":"STOP"}]});
    let mut reported = answer.clone();
    reported["usageMetadata"] =
        json!({"promptTokenCount":7,"candidatesTokenCount":3,"thoughtsTokenCount":2});
    let failed = json!({"error":{"message":"failed"},"usageMetadata":{"promptTokenCount":7}});
    for upstream_stream in [false, true] {
        let replies = [&reported, &answer, &failed]
            .into_iter()
            .map(|value| {
                if upstream_stream {
                    Reply::stream(frame(value.clone()))
                } else {
                    Reply::json(value.clone())
                }
            })
            .collect();
        let (base, received, task) = script(replies).await;
        let (router, store, _directory) = configured_gateway(&base, upstream_stream).await;
        for (status, input, output, total) in [
            ("completed", Some(7), Some(5), Some(12)),
            ("completed", None, None, None),
            ("error", Some(7), None, None),
        ] {
            let (http, body) =
                send(router.clone(), "/byok/v1/chat/completions", request.clone()).await;
            assert_eq!(http, StatusCode::OK, "{body}");
            let frames = events(&body);
            let id = frames[0]["id"].as_str().unwrap();
            let last = frames.last().unwrap();
            let usage_frames = frames
                .iter()
                .filter(|event| !event["usage"].is_null())
                .count();
            if status == "error" {
                assert!(last["error"].is_object());
                assert!(!body.contains("[DONE]"));
                assert_eq!(usage_frames, 0);
            } else {
                assert!(body.trim_end().ends_with("data: [DONE]"));
                let finish = if total.is_some() {
                    assert_eq!(usage_frames, 1);
                    assert_eq!(last["id"], id);
                    assert_eq!(last["choices"], json!([]));
                    assert_eq!(
                        last["usage"],
                        expected_usage("chat/completions", output, Some(2), total)
                    );
                    &frames[frames.len() - 2]
                } else {
                    assert_eq!(usage_frames, 0);
                    last
                };
                assert_eq!(finish["choices"][0]["finish_reason"], "stop");
            }
            let call = store.llm_call(id).await.unwrap().unwrap();
            let attempts = store.llm_call_attempts(id).await.unwrap();
            assert_eq!(attempts.len(), 1);
            let attempt = &attempts[0];
            assert_eq!(call.status, status);
            assert_eq!(attempt.status, status);
            assert_eq!(call.input_tokens, input);
            assert_eq!(call.output_tokens, output);
            assert_eq!(call.total_tokens, total);
            assert_eq!(attempt.input_tokens, input);
            assert_eq!(attempt.output_tokens, output);
            assert_eq!(attempt.total_tokens, total);
            assert_eq!(call.estimated_cost_usd.is_some(), output.is_some());
            assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
        }
        let sent = received.lock().await;
        assert_eq!(sent.len(), 3);
        for (_, _, native) in sent.iter() {
            assert_eq!(
                native,
                &json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}]})
            );
        }
        drop(sent);
        task.abort();
        store.close().await;
    }
}

#[tokio::test]
async fn invalid_stream_options_make_no_gemini_calls() {
    let (base, received, task) = script(vec![]).await;
    let (router, store, _directory) = gateway(&base).await;
    for (path, mut body) in text_requests() {
        body["model"] = json!("google/gemini-test");
        for (stream, options) in [
            (None, json!({"include_usage":true})),
            (Some(false), json!({"include_usage":true})),
            (Some(true), json!(null)),
            (Some(true), json!({})),
            (Some(true), json!({"include_usage":false})),
            (Some(true), json!({"include_usage":"true"})),
            (Some(true), json!({"include_usage":true,"extra":true})),
        ] {
            if let Some(stream) = stream {
                body["stream"] = json!(stream);
            }
            body["stream_options"] = options;
            let (status, _) = send(router.clone(), &format!("/byok/v1/{path}"), body.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        }
        if path != "chat/completions" {
            body["stream_options"] = json!({"include_usage":true});
            let (status, _) = send(router.clone(), &format!("/byok/v1/{path}"), body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        }
    }
    assert!(received.lock().await.is_empty());
    assert!(store.llm_calls(10).await.unwrap().is_empty());
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn six_external_entries_distinguish_missing_gemini_thoughts_from_zero() {
    let cases = [
        (
            json!({"promptTokenCount":7,"candidatesTokenCount":3,"totalTokenCount":14}),
            None,
            None,
            Some(14),
        ),
        (
            json!({"promptTokenCount":7,"candidatesTokenCount":3,"totalTokenCount":10}),
            None,
            None,
            Some(10),
        ),
        (
            json!({"promptTokenCount":7,"candidatesTokenCount":3}),
            None,
            None,
            None,
        ),
        (
            json!({"promptTokenCount":7,"candidatesTokenCount":3,"thoughtsTokenCount":0}),
            Some(3),
            Some(0),
            Some(10),
        ),
        (
            json!({"promptTokenCount":7,"candidatesTokenCount":0,"thoughtsTokenCount":0}),
            Some(0),
            Some(0),
            Some(7),
        ),
    ];
    for upstream_stream in [false, true] {
        let replies = cases
            .iter()
            .flat_map(|(metadata, ..)| {
                let response = json!({
                    "candidates":[{"content":{"parts":[{"text":"answer"}]},"finishReason":"STOP"}],
                    "usageMetadata":metadata
                });
                let reply = if upstream_stream {
                    Reply::stream(frame(response))
                } else {
                    Reply::json(response)
                };
                std::iter::repeat_n(reply, 6)
            })
            .collect();
        let (base, received, task) = script(replies).await;
        let (router, store, _directory) = configured_gateway(&base, upstream_stream).await;
        for &(_, output, reasoning, total) in &cases {
            for (path, mut body) in text_requests() {
                body["model"] = json!("google/gemini-test");
                for stream in [false, true] {
                    body["stream"] = json!(stream);
                    let (status, answer) =
                        send(router.clone(), &format!("/byok/v1/{path}"), body.clone()).await;
                    assert_eq!(status, StatusCode::OK);
                    let (id, usage) = response_usage(path, stream, &answer);
                    assert_eq!(
                        usage,
                        expected_usage(path, output, reasoning, total),
                        "{path} stream={stream} upstream_stream={upstream_stream}"
                    );
                    let call = store.llm_call(&id).await.unwrap().unwrap();
                    assert_eq!(call.status, "completed");
                    assert_eq!(call.input_tokens, Some(7));
                    assert_eq!(call.output_tokens, output);
                    assert_eq!(call.reasoning_tokens, reasoning);
                    assert_eq!(call.total_tokens, total);
                    assert_eq!(call.estimated_cost_usd.is_some(), output.is_some());
                    let attempts = store.llm_call_attempts(&id).await.unwrap();
                    assert_eq!(attempts.len(), 1);
                    let attempt = &attempts[0];
                    assert_eq!(attempt.status, call.status);
                    let expected_limit = (path == "messages").then_some(100);
                    assert_eq!(attempt.max_output_tokens, expected_limit);
                    assert_eq!(attempt.input_tokens, call.input_tokens);
                    assert_eq!(attempt.output_tokens, call.output_tokens);
                    assert_eq!(attempt.reasoning_tokens, call.reasoning_tokens);
                    assert_eq!(attempt.total_tokens, call.total_tokens);
                    assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
                }
            }
        }
        assert_eq!(received.lock().await.len(), cases.len() * 6);
        assert_eq!(store.llm_calls(100).await.unwrap().len(), cases.len() * 6);
        task.abort();
        store.close().await;
    }
}
