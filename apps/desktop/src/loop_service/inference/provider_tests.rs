use super::*;

async fn spawn_capturing_chat_server(
    sse: &'static str,
) -> (
    std::net::SocketAddr,
    tokio::sync::oneshot::Receiver<serde_json::Value>,
) {
    use axum::{Json, Router, http::header, response::IntoResponse, routing::post};

    let (body_tx, body_rx) = tokio::sync::oneshot::channel::<serde_json::Value>();
    let body_tx = Arc::new(Mutex::new(Some(body_tx)));
    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let body_tx = Arc::clone(&body_tx);
            move |Json(payload): Json<serde_json::Value>| async move {
                if let Some(tx) = body_tx.lock().take() {
                    let _ = tx.send(payload);
                }
                ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, body_rx)
}

async fn collect_custom_invocation_text(receiver: &mut mpsc::Receiver<Bytes>) -> String {
    let mut text = String::new();
    while let Some(bytes) = receiver.recv().await {
        let frame: pb::RunInferenceServerMessage = protocol::decode_unary(&bytes).unwrap();
        match frame.message {
            Some(pb::run_inference_server_message::Message::InvocationResponse(resp)) => {
                if let Some(pb::inference_stream_response::Response::TextPart(part)) =
                    resp.response.and_then(|r| r.response)
                {
                    text.push_str(&part.text);
                }
            }
            Some(pb::run_inference_server_message::Message::InvocationEnd(end)) => {
                assert!(end.error.is_none(), "unexpected error: {:?}", end.error);
                break;
            }
            _ => {}
        }
    }
    text
}

#[tokio::test]
async fn custom_provider_model_routes_to_local_inference_and_records_call() {
    let (addr, _body_rx) = spawn_capturing_chat_server(
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"pong\"},\"finish_reason\":null}]}\n\n\
         data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1,\"total_tokens\":4}}\n\n\
         data: [DONE]\n\n",
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "local-openai",
            &format!("http://{addr}"),
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-custom-secret-9999"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                ..Default::default()
            }],
        )
        .unwrap();
    let full_id = format!("custom:{pid}/gpt-5");
    let store = CallStore::at(root.path().join("calls.db"));
    let service = InferenceService::new(
        providers,
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        store.clone(),
    );
    let run_request = pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: "conversation".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: full_id.clone(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };
    let InferenceRoute::Local(run) = service.begin("custom-run", &run_request).await.unwrap()
    else {
        panic!("custom model must start a local run");
    };
    let (mut receiver, _subscription) = service.subscribe("custom-run".into(), Arc::clone(&run));
    run.append(0, run_request).await.unwrap();
    let _ready = receiver.recv().await.unwrap();
    run.append(
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::InvokeModel(
                pb::RunInferenceInvokeModel {
                    invocation_id: "inv-custom-1".into(),
                    request: Some(pb::InferenceStreamRequest {
                        messages: vec![pb::InferenceCoreMessage {
                            role: 1,
                            content: Some(pb::inference_core_message::Content::Text("ping".into())),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await
    .unwrap();
    assert_eq!(collect_custom_invocation_text(&mut receiver).await, "pong");
    let snapshot = store.snapshot(50).await;
    assert_eq!(snapshot.calls.len(), 1);
    assert_eq!(snapshot.calls[0].provider_type, "custom");
    assert_eq!(snapshot.calls[0].provider_url, format!("custom://{pid}"));
}

#[tokio::test]
async fn run_handshake_reasoning_and_fast_reach_provider_when_invoke_omits_requested_model() {
    let (addr, body_rx) = spawn_capturing_chat_server(
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n\
         data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1,\"total_tokens\":4}}\n\n\
         data: [DONE]\n\n",
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "local-openai",
            &format!("http://{addr}"),
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-custom-secret-9999"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                ..Default::default()
            }],
        )
        .unwrap();
    let full_id = format!("custom:{pid}/gpt-5");
    let store = CallStore::at(root.path().join("calls.db"));
    let service = InferenceService::new(
        providers,
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        store.clone(),
    );
    let run_request = pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: "conversation".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: full_id.clone(),
                    parameters: vec![
                        pb::InferenceModelParameterValue {
                            id: "context".into(),
                            value: "356k".into(),
                        },
                        pb::InferenceModelParameterValue {
                            id: "reasoning".into(),
                            value: "xhigh".into(),
                        },
                        pb::InferenceModelParameterValue {
                            id: "fast".into(),
                            value: "true".into(),
                        },
                    ],
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };
    let InferenceRoute::Local(run) = service.begin("effort-run", &run_request).await.unwrap()
    else {
        panic!("custom model must start a local run");
    };
    let (mut receiver, _subscription) = service.subscribe("effort-run".into(), Arc::clone(&run));
    run.append(0, run_request).await.unwrap();
    let _ready = receiver.recv().await.unwrap();
    run.append(
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::InvokeModel(
                pb::RunInferenceInvokeModel {
                    invocation_id: "inv-effort-1".into(),
                    request: Some(pb::InferenceStreamRequest {
                        messages: vec![pb::InferenceCoreMessage {
                            role: 1,
                            content: Some(pb::inference_core_message::Content::Text("ping".into())),
                            ..Default::default()
                        }],
                        requested_model: None,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await
    .unwrap();
    assert_eq!(collect_custom_invocation_text(&mut receiver).await, "ok");

    let captured = body_rx.await.unwrap();
    assert_eq!(captured["reasoning_effort"], "xhigh");
    assert_eq!(captured["service_tier"], "fast");

    let snapshot = store.snapshot(50).await;
    assert_eq!(snapshot.calls.len(), 1);
    assert_eq!(snapshot.calls[0].reasoning_effort.as_deref(), Some("xhigh"));
    assert!(snapshot.calls[0].fast);
}

async fn run_chat_invocation_with_messages(
    service: &InferenceService,
    run_id: &str,
    invocation_id: &str,
    model_id: &str,
    parameters: Vec<pb::InferenceModelParameterValue>,
    messages: Vec<pb::InferenceCoreMessage>,
) -> String {
    let run_request = pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: format!("conv-{run_id}"),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: model_id.to_owned(),
                    parameters,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };
    let InferenceRoute::Local(run) = service.begin(run_id, &run_request).await.unwrap() else {
        panic!("custom model must start a local run");
    };
    let (mut rx, _sub) = service.subscribe(run_id.to_owned(), Arc::clone(&run));
    run.append(0, run_request).await.unwrap();
    let _ready = rx.recv().await.unwrap();
    run.append(
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::InvokeModel(
                pb::RunInferenceInvokeModel {
                    invocation_id: invocation_id.to_owned(),
                    request: Some(pb::InferenceStreamRequest {
                        messages,
                        requested_model: None,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await
    .unwrap();
    collect_custom_invocation_text(&mut rx).await
}

async fn run_single_chat_invocation(
    service: &InferenceService,
    run_id: &str,
    invocation_id: &str,
    model_id: &str,
    parameters: Vec<pb::InferenceModelParameterValue>,
) -> String {
    run_chat_invocation_with_messages(
        service,
        run_id,
        invocation_id,
        model_id,
        parameters,
        vec![pb::InferenceCoreMessage {
            role: 1,
            content: Some(pb::inference_core_message::Content::Text("ping".into())),
            ..Default::default()
        }],
    )
    .await
}

async fn spawn_multi_capturing_chat_server(
    sse: &'static str,
) -> (
    std::net::SocketAddr,
    mpsc::UnboundedReceiver<serde_json::Value>,
) {
    use axum::{Json, Router, http::header, response::IntoResponse, routing::post};

    let (body_tx, body_rx) = mpsc::unbounded_channel::<serde_json::Value>();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<serde_json::Value>| {
            let body_tx = body_tx.clone();
            async move {
                let _ = body_tx.send(body);
                ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, body_rx)
}

#[tokio::test]
async fn default_fast_preset_applies_when_omitted_and_yields_to_explicit_fast_false() {
    let (addr, mut body_rx) = spawn_multi_capturing_chat_server(
        "data: {\"id\":\"cmpl-fast\",\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    )
    .await;

    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "Custom Fast",
            &format!("http://{addr}"),
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-custom-fast-secret"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                fast: true,
                default_fast: true,
                ..Default::default()
            }],
        )
        .unwrap();
    let full_id = format!("custom:{pid}/gpt-5");
    let store = CallStore::at(root.path().join("calls.db"));
    let service = InferenceService::new(
        providers,
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        store.clone(),
    );

    // Run 1: request omits `fast` -> per-model default_fast applies (`service_tier: "fast"`).
    assert_eq!(
        run_single_chat_invocation(
            &service,
            "fast-default-run",
            "inv-default-fast",
            &full_id,
            Vec::new()
        )
        .await,
        "ok",
        "omitted-fast invocation must succeed"
    );
    let captured_default = body_rx.recv().await.unwrap();
    assert_eq!(
        captured_default["service_tier"], "fast",
        "omitted fast must apply model default_fast and send service_tier=fast"
    );

    // Run 2: request explicitly sends `fast = "false"` -> overrides default_fast=true.
    assert_eq!(
        run_single_chat_invocation(
            &service,
            "fast-override-run",
            "inv-explicit-false",
            &full_id,
            vec![pb::InferenceModelParameterValue {
                id: "fast".into(),
                value: "false".into(),
            }],
        )
        .await,
        "ok",
        "explicit fast=false invocation must succeed"
    );
    let captured_false = body_rx.recv().await.unwrap();
    assert!(
        captured_false.get("service_tier").is_none(),
        "explicit fast=false must override default_fast=true and omit service_tier, got {captured_false}"
    );

    let snapshot = store.snapshot(50).await;
    assert_eq!(snapshot.calls.len(), 2, "both calls must be recorded");
    let omitted_call = snapshot
        .calls
        .iter()
        .find(|call| call.call_id == "inv-default-fast")
        .expect("default-fast call recorded");
    let override_call = snapshot
        .calls
        .iter()
        .find(|call| call.call_id == "inv-explicit-false")
        .expect("explicit-false call recorded");
    assert!(
        omitted_call.fast,
        "omitted-fast call must be recorded as fast"
    );
    assert!(
        !override_call.fast,
        "explicit fast=false call must be recorded as non-fast"
    );
}

fn user_image_message(data: &str, mime_type: Option<&str>) -> pb::InferenceCoreMessage {
    pb::InferenceCoreMessage {
        role: 1,
        content: Some(pb::inference_core_message::Content::Parts(
            pb::InferenceContentParts {
                parts: vec![
                    pb::InferenceContentPart {
                        part: Some(pb::inference_content_part::Part::Text(
                            pb::InferenceTextPart {
                                text: "describe".into(),
                                ..Default::default()
                            },
                        )),
                    },
                    pb::InferenceContentPart {
                        part: Some(pb::inference_content_part::Part::Image(
                            pb::InferenceImagePart {
                                data: data.to_owned(),
                                mime_type: mime_type.map(str::to_owned),
                                ..Default::default()
                            },
                        )),
                    },
                ],
            },
        )),
        ..Default::default()
    }
}

#[tokio::test]
async fn default_fast_preset_and_lenient_run_inference_image_path_coexist() {
    use base64::Engine as _;

    let (addr, mut body_rx) = spawn_multi_capturing_chat_server(
        "data: {\"id\":\"cmpl-img-fast\",\"choices\":[{\"delta\":{\"content\":\"seen\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    )
    .await;

    let root = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(root.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "Custom Vision Fast",
            &format!("http://{addr}"),
            crate::providers::ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-vision-fast-secret"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![crate::providers::AddModelInput {
                id: "gpt-5-vision".into(),
                display_name: "GPT-5 Vision".into(),
                images: true,
                fast: true,
                default_fast: true,
                ..Default::default()
            }],
        )
        .unwrap();
    let full_id = format!("custom:{pid}/gpt-5-vision");
    let store = CallStore::at(root.path().join("calls.db"));
    let service = InferenceService::new(
        providers,
        KnowledgeService::with_root(root.path().join("rules")).unwrap(),
        store,
    );

    let png_bytes: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xfb, 0xff];
    let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(png_bytes);
    let expected_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png_bytes)
    );
    let lenient_payload = format!("data:;charset=utf-8;base64,\n  {url_safe}  ");

    // Omitted fast -> default_fast applies AND lenient image normalizes to standard PNG data URL.
    assert_eq!(
        run_chat_invocation_with_messages(
            &service,
            "img-fast-default",
            "inv-img-fast",
            &full_id,
            Vec::new(),
            vec![user_image_message(&lenient_payload, Some("   "))],
        )
        .await,
        "seen"
    );
    let captured_default = body_rx.recv().await.unwrap();
    assert_eq!(captured_default["service_tier"], "fast");
    assert_eq!(
        captured_default["messages"][0]["content"][1]["image_url"]["url"],
        expected_url
    );

    // Explicit fast=false overrides default_fast while keeping lenient image decoding intact.
    assert_eq!(
        run_chat_invocation_with_messages(
            &service,
            "img-fast-explicit-false",
            "inv-img-nonfast",
            &full_id,
            vec![pb::InferenceModelParameterValue {
                id: "fast".into(),
                value: "false".into(),
            }],
            vec![user_image_message(&lenient_payload, Some("   "))],
        )
        .await,
        "seen"
    );
    let captured_nonfast = body_rx.recv().await.unwrap();
    assert!(captured_nonfast.get("service_tier").is_none());
    assert_eq!(
        captured_nonfast["messages"][0]["content"][1]["image_url"]["url"],
        expected_url
    );
}
