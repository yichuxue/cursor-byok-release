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
