use super::*;

fn entries() -> [(&'static str, &'static str, Value); 3] {
    [
        (
            "chat",
            "/byok/v1/chat/completions",
            json!({"messages":[{"role":"user","content":"question"}]}),
        ),
        (
            "responses",
            "/byok/v1/responses",
            json!({"input":"question"}),
        ),
        (
            "messages",
            "/byok/v1/messages",
            json!({"messages":[{"role":"user","content":"question"}],"max_tokens":99}),
        ),
    ]
}

#[tokio::test]
async fn unmapped_options_stop_before_stream_headers_registration_or_dispatch() {
    let fixture = native_fixture().await;
    for (source, path, request) in entries() {
        let mut options = vec![
            ("tool_choice", json!("none")),
            ("parallel_tool_calls", json!(false)),
            ("temperature", json!(0.2)),
            ("top_p", json!(0.8)),
            ("service_tier", json!("priority")),
            ("store", json!(false)),
            ("private-extension", json!("private-value")),
        ];
        match source {
            "chat" => options.extend([
                ("response_format", json!({"type":"json_object"})),
                ("reasoning_effort", json!("none")),
                ("stop", json!(["STOP"])),
                ("n", json!(2)),
            ]),
            "responses" => options.extend([
                ("text", json!({"format":{"type":"json_schema"}})),
                ("reasoning", json!({"effort":"low"})),
                ("previous_response_id", json!("private-prior")),
            ]),
            "messages" => options.extend([
                ("output_config", json!({"format":{"type":"json_schema"}})),
                ("thinking", json!({"type":"disabled"})),
                ("stop_sequences", json!(["STOP"])),
            ]),
            _ => unreachable!(),
        }
        for (target, _, _) in entries() {
            if source == target {
                continue;
            }
            for (field, value) in &options {
                for stream in [false, true] {
                    let mut body = request.clone();
                    body["model"] = json!(format!("{target}/native-model"));
                    body["stream"] = json!(stream);
                    body[*field] = value.clone();
                    let (status, detail) = send(
                        fixture.router.clone(),
                        "POST",
                        path,
                        Some(TEST_API_KEY),
                        body,
                    )
                    .await;
                    assert_eq!(
                        status,
                        StatusCode::BAD_REQUEST,
                        "{source} -> {target} {field}"
                    );
                    assert!(!detail.contains("private"));
                    if *field != "private-extension" {
                        assert!(detail.contains(field), "{detail}");
                    }
                }
            }
        }
    }
    assert!(fixture.requests.is_empty());
    assert!(fixture.store.llm_calls(1).await.unwrap().is_empty());
}

#[tokio::test]
async fn matching_protocols_keep_their_original_tool_output_and_reasoning_options() {
    let mut fixture = native_fixture().await;
    for (source, path, mut body) in entries() {
        let (options, raw) = match source {
            "chat" => (
                json!({"tool_choice":"none","response_format":{"type":"json_object"},"reasoning_effort":"none"}),
                r#"{"choices":[{"finish_reason":"stop"}]}"#,
            ),
            "responses" => (
                json!({"tool_choice":"none","text":{"format":{"type":"json_object"}},"reasoning":{"effort":"high"}}),
                r#"{"status":"completed"}"#,
            ),
            "messages" => (
                json!({"tool_choice":{"type":"auto"},"output_config":{"effort":"high"},"thinking":{"type":"disabled"}}),
                r#"{"stop_reason":"end_turn"}"#,
            ),
            _ => unreachable!(),
        };
        body.as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        body["model"] = json!(format!("{source}/native-model"));
        body["raw"] = json!(raw);
        let (status, detail) = send(
            fixture.router.clone(),
            "POST",
            path,
            Some(TEST_API_KEY),
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        body["model"] = json!("native-model");
        assert_eq!(fixture.requests.try_recv().unwrap().1, body);
    }
}

#[tokio::test]
async fn lossy_tools_images_and_signed_history_do_not_reach_any_other_protocol() {
    let fixture = native_fixture().await;
    for (source, path, original) in entries() {
        let variants = match source {
            "chat" => vec![
                json!({"tools":[{"type":"function","function":{"name":"lookup","strict":true,"parameters":{"type":"object"}}}]}),
                json!({"tools":[{"type":"custom","name":"lookup"}]}),
                json!({"messages":[{"role":"assistant","content":"hello","reasoning_content":"private"}]}),
                json!({"messages":[{"role":"assistant","content":null,"tool_calls":[{"type":"function","id":"call","function":{"name":"lookup","arguments":"{}"},"extra_content":{"google":{"thought_signature":"private"}}}]}]}),
                json!({"messages":[{"role":"tool","tool_call_id":"call","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}]}]}),
                json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"detail":"high","url":"data:image/png;base64,AA=="}}]}]}),
                json!({"messages":[{"role":"developer","content":[{"type":"file","file":{"file_id":"private"}}]},{"role":"user","content":"ask"}]}),
                json!({"max_completion_tokens":10,"max_tokens":9}),
            ],
            "responses" => vec![
                json!({"tools":[{"type":"function","name":"lookup","strict":true,"parameters":{"type":"object"}}]}),
                json!({"tools":[{"type":"web_search","name":"lookup"}]}),
                json!({"input":[{"type":"reasoning","encrypted_content":"private","content":"hello"}]}),
                json!({"input":[{"type":"function_call_output","call_id":"call","output":[{"type":"input_file","file_id":"private"}]}]}),
                json!({"input":[{"role":"user","content":[{"type":"input_image","detail":"low","image_url":"data:image/png;base64,AA=="}]}]}),
                json!({"max_output_tokens":0}),
            ],
            "messages" => vec![
                json!({"tools":[{"name":"lookup","strict":true,"input_schema":{"type":"object"}}]}),
                json!({"tools":[{"type":"web_search_20250305","name":"web_search"}]}),
                json!({"system":[{"type":"text","text":"hello","cache_control":{"type":"ephemeral"}}]}),
                json!({"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"private","signature":"private"}]}]}),
                json!({"messages":[{"role":"assistant","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA=="}}]}]}),
                json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"call","is_error":true,"content":"private"}]}]}),
                json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"call","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA=="}}]}]}]}),
                json!({"max_tokens":-1}),
            ],
            _ => unreachable!(),
        };
        for (target, _, _) in entries() {
            if source == target {
                continue;
            }
            for (index, variant) in variants.iter().enumerate() {
                let mut body = original.clone();
                body.as_object_mut()
                    .unwrap()
                    .extend(variant.as_object().unwrap().clone());
                body["model"] = json!(format!("{target}/native-model"));
                body["stream"] = json!(true);
                let (status, detail) = send(
                    fixture.router.clone(),
                    "POST",
                    path,
                    Some(TEST_API_KEY),
                    body,
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::BAD_REQUEST,
                    "{source} -> {target} {index}"
                );
                assert!(!detail.contains("private"));
            }
        }
    }
    assert!(fixture.requests.is_empty());
    assert!(fixture.store.llm_calls(1).await.unwrap().is_empty());
}

#[tokio::test]
async fn supported_multimodal_and_function_options_preserve_their_mapped_fields() {
    let mut fixture = native_fixture().await;
    let mut model = model_input();
    model.base_url = format!("http://127.0.0.1:{}/v1", fixture.port);
    model.model_id = "bound".into();
    fixture.store.create_model(&model).await.unwrap();
    let expected_schema = json!({"type":"object","properties":{"value":{"type":"string"}}});
    for (path, mut body) in [
        (
            "responses",
            json!({
                "instructions":"guide","max_output_tokens":121,"text":{"format":{"type":"text"}},
                "input":[
                    {"role":"user","content":[{"type":"input_text","text":"question"},{"type":"input_image","detail":"auto","image_url":"data:image/png;base64,AA=="}]},
                    {"type":"function_call","id":"fc_call","status":"completed","name":"lookup","call_id":"call","arguments":"{}"},
                    {"type":"function_call_output","call_id":"call","output":"result"}
                ],
                "tools":[{"type":"function","strict":false,"name":"lookup","parameters":expected_schema}]
            }),
        ),
        (
            "messages",
            json!({
                "system":[{"type":"text","text":"guide"}],"max_tokens":121,
                "messages":[
                    {"role":"user","content":[{"type":"text","text":"question"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA=="}}]},
                    {"role":"assistant","content":[{"type":"tool_use","name":"lookup","id":"call","input":{}}]},
                    {"role":"user","content":[{"type":"tool_result","tool_use_id":"call","is_error":false,"content":[{"type":"text","text":"result"}]}]}
                ],
                "tools":[{"name":"lookup","input_schema":expected_schema}]
            }),
        ),
    ] {
        body["model"] = json!("work/bound");
        let (status, detail) = send(
            fixture.router.clone(),
            "POST",
            &format!("/byok/v1/{path}"),
            Some(TEST_API_KEY),
            body,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        let (_, wire, _) = fixture.requests.try_recv().unwrap();
        assert_eq!(wire["max_completion_tokens"], 121);
        assert_eq!(wire["tools"][0]["function"]["parameters"], expected_schema);
        assert_eq!(wire["messages"][0]["content"], "guide");
        assert_eq!(
            wire["messages"][1]["content"],
            json!([
                {"type":"text","text":"question"},
                {"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}
            ])
        );
        assert_eq!(wire["messages"][2]["tool_calls"][0]["id"], "call");
        assert_eq!(
            wire["messages"][3],
            json!({"role":"tool","tool_call_id":"call","content":"result"})
        );
    }
    assert!(fixture.requests.is_empty());
    assert_eq!(fixture.store.llm_calls(3).await.unwrap().len(), 2);
}
