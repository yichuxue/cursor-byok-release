use super::*;

const CHAT: &str = "/byok/v1/chat/completions";

fn request(choice: Value, stream: bool) -> Value {
    json!({
        "model":"google/gemini-test", "stream":stream, "tool_choice":choice,
        "messages":[{"role":"user","content":"Check local time"}],
        "tools":[
            {"type":"function","function":{"name":"lookup","description":"Find city","parameters":{"type":"object"}}},
            {"type":"function","function":{"name":"clock","description":"Read time","parameters":{"type":"object"}}}
        ]
    })
}

fn clock() -> Value {
    json!({"type":"function","function":{"name":"clock"}})
}

fn call(name: &str, id: &str) -> Value {
    json!({"functionCall":{"id":id,"name":name,"args":{}},"thoughtSignature":"c2ln"})
}

fn reply(parts: &[Value], stream: bool) -> Reply {
    let usage = json!({"promptTokenCount":7});
    if stream {
        let mut frames = frame(json!({"usageMetadata":usage}));
        for part in parts {
            frames.push_str(&frame(json!({"candidates":[{"content":{"parts":[part]}}]})));
        }
        frames.push_str(&frame(json!({"candidates":[{"finishReason":"STOP"}]})));
        Reply::stream(frames)
    } else {
        Reply::json(
            json!({"usageMetadata":usage,"candidates":[{"content":{"parts":parts},"finishReason":"STOP"}]}),
        )
    }
}

#[tokio::test]
async fn tool_choice_changes_only_the_next_call_not_declarations_or_signed_history() {
    let rounds = [
        (
            json!("auto"),
            json!({"mode":"AUTO"}),
            call("lookup", "first"),
        ),
        (
            clock(),
            json!({"mode":"ANY","allowedFunctionNames":["clock"]}),
            call("clock", "second"),
        ),
        (
            json!("required"),
            json!({"mode":"ANY"}),
            call("lookup", "third"),
        ),
        (
            json!("none"),
            json!({"mode":"NONE"}),
            json!({"text":"Noon"}),
        ),
    ];
    let replies = rounds
        .iter()
        .map(|(_, _, part)| reply(std::slice::from_ref(part), false))
        .collect();
    let (base, received, task) = script(replies).await;
    let (router, store, _directory) = configured_gateway(&base, false).await;
    let mut chat = request(json!("auto"), false);
    let mut history = vec![json!({"role":"user","parts":[{"text":"Check local time"}]})];
    for (choice, config, part) in &rounds {
        chat["tool_choice"] = choice.clone();
        let (status, body) = send(router.clone(), CHAT, chat.clone()).await;
        assert_eq!(status, StatusCode::OK, "{choice}: {body}");
        let native = received.lock().await.last().unwrap().2.clone();
        assert_eq!(
            native["toolConfig"],
            json!({"functionCallingConfig":config})
        );
        assert_eq!(
            native["tools"],
            json!([{"functionDeclarations":[
                {"name":"lookup","description":"Find city","parametersJsonSchema":{"type":"object"}},
                {"name":"clock","description":"Read time","parametersJsonSchema":{"type":"object"}}
            ]}])
        );
        assert_eq!(native["contents"], json!(history));
        let answer: Value = serde_json::from_str(&body).unwrap();
        let result = &answer["choices"][0];
        if let Some(function) = part.get("functionCall") {
            assert_eq!(result["finish_reason"], "tool_calls");
            let message = &result["message"];
            assert_eq!(
                message["tool_calls"][0]["function"]["name"],
                function["name"]
            );
            chat["messages"].as_array_mut().unwrap().extend([
                message.clone(),
                json!({"role":"tool","tool_call_id":function["id"],"content":"ok"}),
            ]);
            history.extend([
                json!({"role":"model","parts":[part]}),
                json!({"role":"user","parts":[{"functionResponse":{
                    "name":function["name"],"id":function["id"],"response":{"output":"ok"}
                }}]}),
            ]);
        } else {
            assert_eq!(result["finish_reason"], "stop");
            assert_eq!(result["message"]["content"], "Noon");
        }
    }
    assert_eq!(received.lock().await.len(), rounds.len());
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn tool_choice_violations_fail_without_exposing_partial_actions_or_losing_usage() {
    let cases = [
        (json!("none"), vec![call("lookup", "one")]),
        (clock(), vec![call("lookup", "one")]),
        (clock(), vec![call("clock", "one"), call("lookup", "two")]),
        (clock(), vec![json!({"text":"No action"})]),
        (json!("required"), vec![json!({"text":"No action"})]),
    ];
    for stream in [false, true] {
        let replies = cases
            .iter()
            .map(|(_, parts)| reply(parts, stream))
            .collect();
        let (base, received, task) = script(replies).await;
        let (router, store, _directory) = configured_gateway(&base, stream).await;
        for (choice, parts) in &cases {
            let (status, body) = send(router.clone(), CHAT, request(choice.clone(), stream)).await;
            assert!(
                !body.contains("tool_calls") && !body.contains("thought_signature"),
                "{choice} {parts:?}: {body}"
            );
            if stream {
                assert_eq!(status, StatusCode::OK);
                assert_eq!(body.matches("event: error").count(), 1, "{choice}: {body}");
                assert!(!body.contains("[DONE]"));
                assert!(events(&body)
                    .iter()
                    .all(|event| event["choices"][0]["finish_reason"].is_null()));
            } else {
                assert_eq!(status, StatusCode::BAD_GATEWAY, "{choice}: {body}");
                assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_object());
            }
        }
        assert_eq!(received.lock().await.len(), cases.len());
        let calls = store.llm_calls(10).await.unwrap();
        assert_eq!(calls.len(), cases.len());
        for call in calls {
            assert_eq!(call.status, "error");
            assert_eq!(call.send_state, SendState::ResponseReceived);
            assert_eq!(call.input_tokens, Some(7));
            assert_eq!(call.output_tokens, None);
        }
        task.abort();
        store.close().await;
    }
}

#[tokio::test]
async fn invalid_or_ambiguous_tool_choice_never_registers_or_sends_a_call() {
    let (base, received, task) = script(vec![]).await;
    let (router, store, _directory) = gateway(&base).await;
    for stream in [false, true] {
        let mut invalid: Vec<_> = [
            json!(null),
            json!(true),
            json!("any"),
            json!("clock"),
            json!({}),
            json!({"type":"function","function":{"name":"missing"}}),
            json!({"type":"function","function":{"name":" clock "}}),
            json!({"type":"function","name":"clock"}),
            json!({"type":"tool","name":"clock"}),
            json!({"type":"function","function":{"name":"clock","arguments":"{}"}}),
            json!({"type":"function","function":{"name":"clock"},"name":"lookup"}),
        ]
        .into_iter()
        .map(|choice| request(choice, stream))
        .collect();
        let mut missing = request(json!("auto"), stream);
        missing.as_object_mut().unwrap().remove("tools");
        invalid.push(missing);
        for (field, value) in [
            ("tools", json!([])),
            ("response_format", json!({"type":"json_object"})),
            ("parallel_tool_calls", json!(false)),
            ("function_call", json!("none")),
        ] {
            let mut body = request(clock(), stream);
            body[field] = value;
            invalid.push(body);
        }
        for body in invalid {
            let (status, detail) = send(router.clone(), CHAT, body.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {detail}");
        }
    }
    assert!(received.lock().await.is_empty());
    assert!(store.llm_calls(10).await.unwrap().is_empty());
    task.abort();
    store.close().await;
}
