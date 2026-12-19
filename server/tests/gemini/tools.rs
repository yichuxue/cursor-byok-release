use super::*;

const CHAT: &str = "/byok/v1/chat/completions";

fn request(stream: bool) -> Value {
    json!({
        "model":"google/gemini-test", "stream":stream,
        "messages":[{"role":"system","content":"Be concise"},{"role":"user","content":"Lookup"}],
        "tools":[{"type":"function","function":{
            "name":"lookup", "description":"Look up a city",
            "parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}
        }}]
    })
}

#[tokio::test]
async fn signed_function_call_round_trips_from_json_chat_to_native_gemini() {
    let part = json!({"functionCall":{"id":"native-1","name":"lookup","args":{"city":"杭州"}},
        "thoughtSignature":"c2lnbmF0dXJlLUE="});
    let reply = json!({"candidates":[{"content":{"role":"model","parts":[{"text":"Checking"},part]},"finishReason":"STOP"}]});
    let answer =
        json!({"candidates":[{"content":{"parts":[{"text":"Sunny"}]},"finishReason":"STOP"}]});
    let (base, received, task) = script(vec![Reply::json(reply), Reply::json(answer)]).await;
    let (router, store, _directory) = gateway(&base).await;
    let mut config = input(&format!("{base}/v1beta/models/gemini-test:generateContent"));
    config.use_full_url = true;
    let hash = store.models().await.unwrap()[0].model_hash.clone();
    store.update_model(&hash, &config, None).await.unwrap();
    let mut chat = request(false);
    let (status, body) = send(router.clone(), CHAT, chat.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["choices"][0]["finish_reason"], "tool_calls");
    let message = &result["choices"][0]["message"];
    assert_eq!(
        message,
        &json!({"role":"assistant","content":"Checking","tool_calls":[{
            "type":"function","id":"native-1","function":{"name":"lookup","arguments":"{\"city\":\"杭州\"}"},
            "extra_content":{"google":{"thought_signature":"c2lnbmF0dXJlLUE="}}
        }]})
    );
    chat["messages"].as_array_mut().unwrap().extend([
        message.clone(),
        json!({"role":"tool","tool_call_id":"native-1","content":"Sunny"}),
    ]);
    let (status, body) = send(router, CHAT, chat).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["choices"][0]["message"]["content"], "Sunny");
    let requests = received.lock().await;
    assert_eq!(requests.len(), 2);
    let first = &requests[0].2;
    let next = &requests[1].2;
    assert_eq!(
        first["tools"],
        json!([{"functionDeclarations":[{
            "name":"lookup", "description":"Look up a city",
            "parametersJsonSchema":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}
        }]}])
    );
    assert_eq!(next["tools"], first["tools"]);
    assert_eq!(next["systemInstruction"], first["systemInstruction"]);
    assert_eq!(
        next["contents"],
        json!([
            first["contents"][0],
            {"role":"model","parts":[{"text":"Checking"},part]},
            {"role":"user","parts":[{"functionResponse":{"id":"native-1","name":"lookup","response":{"output":"Sunny"}}}]}
        ])
    );
    drop(requests);
    let calls = store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert_eq!(call.status, "completed");
        assert_eq!(
            store.llm_call_attempts(&call.call_id).await.unwrap().len(),
            1
        );
    }
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn parallel_sse_calls_keep_signatures_and_do_not_invent_native_ids() {
    let first = json!({"functionCall":{"name":"lookup","args":{"city":"Paris"}},
        "thoughtSignature":"c2lnbmF0dXJlLUE="});
    let second = json!({"functionCall":{"id":"native-2","name":"lookup","args":{"city":"Lima"}}});
    let events = [
        frame(json!({"responseId":"round-1","candidates":[{"content":{"parts":[first]}}]})),
        frame(json!({"candidates":[{"content":{"parts":[second]}}]})),
        frame(json!({"responseId":"round-1","candidates":[{"finishReason":"STOP"}]})),
        frame(json!({"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":5,"thoughtsTokenCount":2}})),
    ].concat();
    let answer =
        frame(json!({"candidates":[{"content":{"parts":[{"text":"OK"}]},"finishReason":"STOP"}]}));
    let (base, received, task) = script(vec![Reply::stream(events), Reply::stream(answer)]).await;
    let (router, store, _directory) = gateway(&base).await;
    let mut chat = request(true);
    let png = images::png_with_metadata();
    let jpeg = images::jpeg_with_thumbnail();
    chat["messages"][1]["content"] = json!([
        {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{png}")}},
        {"type":"text","text":"Compare cities"},
        {"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{jpeg}")}}
    ]);
    let (status, body) = send(router.clone(), CHAT, chat.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("data: [DONE]"), "{body}");
    let events: Vec<Value> = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).unwrap())
        .collect();
    assert_eq!(
        events[events.len() - 2]["choices"][0]["finish_reason"],
        "tool_calls"
    );
    assert_eq!(events.last().unwrap()["usage"]["completion_tokens"], 7);
    let deltas: Vec<_> = events
        .iter()
        .filter_map(|event| event.pointer("/choices/0/delta/tool_calls/0"))
        .collect();
    assert_eq!(deltas.len(), 4);
    let mut calls = Vec::new();
    for (index, pair) in deltas.as_chunks::<2>().0.iter().enumerate() {
        assert_eq!(pair[0]["index"], index);
        assert_eq!(pair[1]["index"], index);
        let mut call = pair[0].clone();
        call.as_object_mut().unwrap().remove("index");
        call["function"]["arguments"] = pair[1]["function"]["arguments"].clone();
        calls.push(call);
    }
    assert_eq!(
        calls[0]["extra_content"]["google"]["thought_signature"],
        first["thoughtSignature"]
    );
    assert!(calls[1].get("extra_content").is_none());
    assert_eq!(calls[1]["id"], "native-2");
    let generated = calls[0]["id"].as_str().unwrap();
    assert!(!generated.is_empty() && generated != "native-2");
    chat["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","content":null,"tool_calls":calls}),
        json!({"role":"tool","tool_call_id":"native-2","content":"sun"}),
        json!({"role":"tool","tool_call_id":generated,"content":"rain"}),
    ]);
    let mut unsupported = chat.clone();
    unsupported["messages"][4]["content"] = chat["messages"][1]["content"].clone();
    let (status, _) = send(router.clone(), CHAT, unsupported).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(received.lock().await.len(), 1);
    assert_eq!(store.llm_calls(10).await.unwrap().len(), 1);
    let (status, body) = send(router, CHAT, chat).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("data: [DONE]"));
    let requests = received.lock().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].2["contents"],
        json!([{"role":"user","parts":[
            {"inlineData":{"mimeType":"image/png","data":png}},
            {"text":"Compare cities"},
            {"inlineData":{"mimeType":"image/jpeg","data":jpeg}}
        ]}])
    );
    assert_eq!(
        requests[1].2["contents"],
        json!([
            requests[0].2["contents"][0],
            {"role":"model","parts":[first,second]},
            {"role":"user","parts":[
                {"functionResponse":{"name":"lookup","response":{"output":"rain"}}},
                {"functionResponse":{"id":"native-2","name":"lookup","response":{"output":"sun"}}}
            ]}
        ])
    );
    drop(requests);
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn unordered_tool_results_match_by_id_and_keep_the_signed_prefix_across_rounds() {
    let reply = json!({"candidates":[{"content":{"parts":[{"text":"OK"}]},"finishReason":"STOP"}]});
    for stream in [false, true] {
        let response = if stream {
            Reply::stream(frame(reply.clone()))
        } else {
            Reply::json(reply.clone())
        };
        let (base, received, task) = script(vec![response; 3]).await;
        let (router, store, _directory) = configured_gateway(&base, stream).await;
        let mut chat = request(stream);
        chat["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":"Checking","tool_calls":[
                {"id":"z","type":"function","function":{"name":"lookup","arguments":"{\"city\":\"Paris\"}"},
                    "extra_content":{"google":{"thought_signature":"c2lnMQ=="}}},
                {"id":"a","type":"function","function":{"name":"lookup","arguments":"{\"city\":\"Lima\"}"},
                    "extra_content":{"google":{"thought_signature":"c2lnMg=="}}}
            ]}),
            json!({"role":"tool","tool_call_id":"z","content":"rain"}),
            json!({"role":"tool","tool_call_id":"a","content":"sun"}),
        ]);
        let ordered = chat.clone();
        chat["messages"].as_array_mut().unwrap().swap(3, 4);
        let reversed = chat.clone();
        chat["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":"OK"}),
            json!({"role":"user","content":"Again"}),
            json!({"role":"assistant","tool_calls":[
                {"id":"d","type":"function","function":{"name":"lookup","arguments":"{}"},
                    "extra_content":{"google":{"thought_signature":"c2lnMw=="}}},
                {"id":"b","type":"function","function":{"name":"lookup","arguments":"{}"}},
                {"id":"c","type":"function","function":{"name":"lookup","arguments":"{}"}}
            ]}),
            json!({"role":"tool","tool_call_id":"b","content":"second"}),
            json!({"role":"tool","tool_call_id":"c","content":"third"}),
            json!({"role":"tool","tool_call_id":"d","content":"first"}),
        ]);
        for request in [ordered, reversed, chat] {
            let (status, body) = send(router.clone(), CHAT, request).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(body.contains("OK"));
        }
        let sent = received.lock().await;
        assert_eq!(sent.len(), 3);
        let first = &sent[0].2;
        assert_eq!(&sent[1].2, first);
        assert_eq!(
            first["contents"][1]["parts"],
            json!([
                {"text":"Checking"},
                {"functionCall":{"id":"z","name":"lookup","args":{"city":"Paris"}},"thoughtSignature":"c2lnMQ=="},
                {"functionCall":{"id":"a","name":"lookup","args":{"city":"Lima"}},"thoughtSignature":"c2lnMg=="}
            ])
        );
        assert_eq!(
            first["contents"][2]["parts"],
            json!([
                {"functionResponse":{"id":"z","name":"lookup","response":{"output":"rain"}}},
                {"functionResponse":{"id":"a","name":"lookup","response":{"output":"sun"}}}
            ])
        );
        let next = &sent[2].2;
        assert_eq!(next["systemInstruction"], first["systemInstruction"]);
        assert_eq!(next["tools"], first["tools"]);
        let history = next["contents"].as_array().unwrap();
        assert!(history.starts_with(first["contents"].as_array().unwrap()));
        assert_eq!(history.len(), 7);
        assert_eq!(
            history[6]["parts"],
            json!([
                {"functionResponse":{"id":"d","name":"lookup","response":{"output":"first"}}},
                {"functionResponse":{"id":"b","name":"lookup","response":{"output":"second"}}},
                {"functionResponse":{"id":"c","name":"lookup","response":{"output":"third"}}}
            ])
        );
        drop(sent);
        assert_eq!(store.llm_calls(10).await.unwrap().len(), 3);
        task.abort();
        store.close().await;
    }
}

#[tokio::test]
async fn invalid_chat_tool_rounds_fail_before_sending_or_registering_calls() {
    let (base, received, task) = script(vec![]).await;
    let (router, store, _directory) = gateway(&base).await;
    let mut chat = request(false);
    chat["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","tool_calls":[
            {"id":"a","type":"function","function":{"name":"lookup","arguments":"{}"},
             "extra_content":{"google":{"thought_signature":"c2ln"}}},
            {"id":"b","type":"function","function":{"name":"lookup","arguments":"{}"}}
        ]}),
        json!({"role":"tool","tool_call_id":"a","content":"first"}),
        json!({"role":"tool","tool_call_id":"b","content":"second"}),
    ]);
    let mut variants = Vec::new();
    for (pointer, value) in [
        ("/messages/2/tool_calls/0/extra_content", json!(null)),
        (
            "/messages/2/tool_calls/0/extra_content/google/thought_signature",
            json!("not base64"),
        ),
        (
            "/messages/2/tool_calls/0/function/arguments",
            json!("[1,2]"),
        ),
        ("/messages/2/tool_calls/1/function/name", json!("unknown")),
        ("/messages/2/tool_calls/1/id", json!("a")),
        ("/messages/2/tool_calls/1/id", json!("x".repeat(65))),
        ("/messages/4/tool_call_id", json!("a")),
        ("/messages/4/tool_call_id", json!("unknown")),
        ("/messages/4/tool_call_id", json!(42)),
        ("/messages/3", json!({"role":"user","content":"wait"})),
        (
            "/messages/4/content",
            json!([{"type":"text","text":"dropped"}]),
        ),
        ("/tools/0/function/parameters/type", json!("array")),
    ] {
        let mut invalid = chat.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        variants.push(invalid);
    }
    let mut invalid = chat.clone();
    invalid["messages"][2]["tool_calls"][0]
        .as_object_mut()
        .unwrap()
        .remove("extra_content");
    variants.push(invalid);
    let mut invalid = chat.clone();
    invalid["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","tool_calls":[
            {"id":"c","type":"function","function":{"name":"lookup","arguments":"{}"},
                "extra_content":{"google":{"thought_signature":"c2ln"}}}
        ]}),
        json!({"role":"tool","tool_call_id":"c","content":"third"}),
    ]);
    invalid["messages"].as_array_mut().unwrap().swap(4, 6);
    variants.push(invalid);
    let mut invalid = chat.clone();
    invalid["messages"].as_array_mut().unwrap().pop();
    variants.push(invalid);
    let mut invalid = chat.clone();
    invalid["tools"][0]["function"]["strict"] = json!(true);
    variants.push(invalid);
    let mut invalid = chat;
    invalid["messages"][2]["tool_calls"][1]["function"]["arguments"] = json!("{bad");
    variants.push(invalid);
    for mut invalid in variants {
        for stream in [true, false] {
            invalid["stream"] = json!(stream);
            let (status, _) = send(router.clone(), CHAT, invalid.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
    }
    assert!(received.lock().await.is_empty());
    assert!(store.llm_calls(10).await.unwrap().is_empty());
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn reused_history_id_rejects_the_entire_parallel_batch() {
    let response = json!({"candidates":[{"content":{"role":"model","parts":[
        {"functionCall":{"id":"new","name":"lookup","args":{"city":"Lima"}},"thoughtSignature":"c2ln"},
        {"functionCall":{"id":"previous","name":"lookup","args":{"city":"Paris"}}}
    ]},"finishReason":"STOP"}]});
    let (base, received, task) = script(vec![
        Reply::stream(frame(response.clone())),
        Reply::json(response),
    ])
    .await;
    let (router, store, _directory) = gateway(&base).await;
    let mut chat = request(true);
    chat["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant","tool_calls":[{
            "id":"previous","type":"function","function":{"name":"lookup","arguments":"{\"city\":\"London\"}"},
            "extra_content":{"google":{"thought_signature":"cHJpb3I="}}
        }]}),
        json!({"role":"tool","tool_call_id":"previous","content":"rain"}),
    ]);
    let (status, body) = send(router.clone(), CHAT, chat.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("event: error"));
    assert!(!body.contains("tool_calls") && !body.contains("[DONE]"));

    let mut config = input(&format!("{base}/v1beta/models/gemini-test:generateContent"));
    config.use_full_url = true;
    let hash = store.models().await.unwrap()[0].model_hash.clone();
    store.update_model(&hash, &config, None).await.unwrap();
    chat["stream"] = json!(false);
    let (status, body) = send(router, CHAT, chat).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(!body.contains("tool_calls"));
    assert_eq!(received.lock().await.len(), 2);
    task.abort();
    store.close().await;
}

#[tokio::test]
async fn incomplete_blocked_or_conflicting_calls_never_reach_clients_as_actions() {
    let signed =
        json!({"functionCall":{"id":"a","name":"lookup","args":{}},"thoughtSignature":"c2ln"});
    let start = frame(
        json!({"responseId":"round-1","candidates":[{"content":{"parts":[signed]}}],"usageMetadata":{"promptTokenCount":6}}),
    );
    let mut replies = vec![Reply::stream(start.clone())];
    for id in [json!("round-2"), json!(null), json!(""), json!(12)] {
        let stop = frame(
            json!({"responseId":id,"candidates":[{"finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":42}}),
        );
        replies.push(Reply::stream(format!("{start}{stop}")));
    }
    let stop = frame(json!({"candidates":[{"finishReason":"STOP"}]}));
    for invalid in [
        json!(null),
        json!({"candidates":[null]}),
        json!({"candidates":[[]]}),
    ] {
        replies.push(Reply::stream(format!("{start}{stop}{}", frame(invalid))));
    }
    for role in ["user", "", "assistant"] {
        replies.push(Reply::stream(frame(json!({
            "candidates":[{"content":{"role":role,"parts":[signed]},"finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":6}
        }))));
    }
    for reason in ["MAX_TOKENS", "SAFETY", "MALFORMED_FUNCTION_CALL"] {
        replies.push(Reply::stream(format!(
            "{start}{}",
            frame(json!({"candidates":[{"finishReason":reason}]}))
        )));
    }
    for part in [
        signed.clone(),
        json!({"text":"after a tool"}),
        json!({"functionCall":{"id":"b","name":"lookup","args":{},"willContinue":true}}),
        json!({"functionCall":{"id":"b","name":"unknown","args":{}}}),
        json!({"functionCall":{"id":"b","name":"lookup","args":[]}}),
        json!({"functionCall":{"id":"b","name":"lookup","args":{}},"thoughtSignature":"invalid!"}),
    ] {
        replies.push(Reply::stream(format!(
            "{start}{}",
            frame(json!({"candidates":[{"content":{"parts":[part]},"finishReason":"STOP"}]}))
        )));
    }
    replies.push(Reply::stream(frame(json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":{}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":6}}))));
    let count = replies.len();
    let (base, received, task) = script(replies).await;
    let (router, store, _directory) = gateway(&base).await;
    for _ in 0..count {
        let (status, body) = send(router.clone(), CHAT, request(true)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("event: error"));
        assert!(
            !body.contains("tool_calls")
                && !body.contains("[DONE]")
                && !body.contains("thought_signature")
        );
    }
    assert_eq!(received.lock().await.len(), count);
    let calls = store.llm_calls(100).await.unwrap();
    assert_eq!(calls.len(), count);
    for call in calls {
        assert_eq!(call.status, "error");
        assert_eq!(call.input_tokens, Some(6));
    }
    task.abort();
    store.close().await;
}
