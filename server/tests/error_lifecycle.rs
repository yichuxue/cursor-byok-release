//! Verifies unique persisted and streamed terminal outcomes on RunInferenceSSE.
#[path = "support/fake_provider.rs"]
mod fake_provider;
#[path = "support/fixtures.rs"]
mod fixtures;

use std::{sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use cursor_server::{
    api::cursor::{self, proxy::CursorProxy},
    cursor::protocol::{
        connect,
        proto::{agent::v1 as agent, aiserver::v1 as ai, inference as pb},
    },
    model::{ModelConfigInput, ModelType, Usage, OPENAI_CHAT_ENDPOINT},
    network::NetworkClients,
    provider::{FinishReason, ModelEvent},
    Error,
};
use futures_util::StreamExt;
use prost::Message;
use tower::ServiceExt;

fn model_input() -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 1,
        display_name: "Lifecycle Model".into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://example.com/v1".into(),
        use_full_url: false,
        api_key: "test-key".into(),
        tooltip_data: "Lifecycle Model".into(),
        model_id: "lifecycle-model".into(),
        reasoning_effort: None,
        openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: serde_json::json!({}),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: serde_json::json!({}),
        context_window_tokens: Some(128_000),
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        anthropic_thinking_effort: None,
        thinking_budget_tokens: None,
    }
}

async fn append(
    router: &axum::Router,
    request_id: &str,
    seqno: i64,
    message: pb::RunInferenceClientMessage,
) {
    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.BidiService/BidiAppend")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    ai::BidiAppendRequest {
                        request_id: Some(ai::BidiRequestId {
                            request_id: request_id.into(),
                        }),
                        append_seqno: seqno,
                        data_binary: message.encode_to_vec(),
                        ..Default::default()
                    }
                    .encode_to_vec(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
}

#[tokio::test]
async fn provider_stream_failure_emits_single_invocation_error_without_retrying() {
    let (_directory, store) = fixtures::temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = fake_provider::FakeProvider::default();
    provider.push_results(vec![
        Ok(ModelEvent::Start {
            model_call_id: "attempt-0".into(),
        }),
        Ok(ModelEvent::TextStart),
        Ok(ModelEvent::TextDelta("partial ".into())),
        Ok(ModelEvent::ToolCallStart {
            index: 0,
            call_id: "failed-tool".into(),
            name: "Read".into(),
        }),
        Ok(ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"path\":".into(),
        }),
        Ok(ModelEvent::Usage(Usage {
            input_tokens: Some(17),
            ..Default::default()
        })),
        Err(Error::Provider("private upstream diagnostic".into())),
    ]);
    provider.push(vec![
        ModelEvent::Start {
            model_call_id: "attempt-1".into(),
        },
        ModelEvent::TextStart,
        ModelEvent::TextDelta("must not retry".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(FinishReason::Stop),
    ]);

    let proxy =
        CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
    let api = cursor::router_with_proxy(store, Arc::new(provider.clone()), proxy);
    let router = api.router();
    let request_id = "failed-invocation";

    append(
        &router,
        request_id,
        0,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "failed-conv".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await;
    append(
        &router,
        request_id,
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::InvokeModel(
                pb::RunInferenceInvokeModel {
                    invocation_id: "inv-fail".into(),
                    request: Some(pb::InferenceStreamRequest {
                        messages: vec![pb::InferenceCoreMessage {
                            role: 1,
                            content: Some(pb::inference_core_message::Content::Text(
                                "read file".into(),
                            )),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await;
    append(
        &router,
        request_id,
        2,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::FinishRun(
                Default::default(),
            )),
        },
    )
    .await;

    let response = router
        .oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    connect::encode_message(&agent::BidiRequestId {
                        request_id: request_id.into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();

    let mut text = String::new();
    let mut completed_tool = false;
    let mut end_error: Option<(i32, String)> = None;
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        for (flags, payload) in connect::decode_frames(&chunk).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                let end: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                assert_eq!(end, serde_json::json!({}));
                assert_eq!(
                    provider.requests().len(),
                    1,
                    "partial request must not retry"
                );
                assert_eq!(text, "partial ");
                assert!(
                    !completed_tool,
                    "incomplete tool call must not mark is_complete"
                );
                let (code, message) = end_error.expect("expected InvocationEnd error");
                assert_eq!(code, 13);
                assert!(!message.contains("private upstream diagnostic"));
                api.shutdown().await;
                return;
            }
            let server = pb::RunInferenceServerMessage::decode(payload).unwrap();
            match server.message {
                Some(pb::run_inference_server_message::Message::InvocationResponse(resp)) => {
                    if let Some(inner) = resp.response.and_then(|r| r.response) {
                        match inner {
                            pb::inference_stream_response::Response::TextPart(part) => {
                                text.push_str(&part.text);
                            }
                            pb::inference_stream_response::Response::ToolCallPart(tool)
                                if tool.is_complete =>
                            {
                                completed_tool = true;
                            }
                            _ => {}
                        }
                    }
                }
                Some(pb::run_inference_server_message::Message::InvocationEnd(end)) => {
                    assert_eq!(end.invocation_id, "inv-fail");
                    let error = end.error.expect("error");
                    assert!(end_error.replace((error.code, error.message)).is_none());
                }
                _ => {}
            }
        }
    }
}

#[tokio::test]
async fn aborted_finish_run_terminates_stream_with_one_end_frame() {
    let (_directory, store) = fixtures::temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = fake_provider::FakeProvider::default();
    provider.push_pending();

    let proxy =
        CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
    let api = cursor::router_with_proxy(store, Arc::new(provider.clone()), proxy);
    let router = api.router();
    let request_id = "abort-run";

    append(
        &router,
        request_id,
        0,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "abort-conv".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await;

    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    connect::encode_message(&agent::BidiRequestId {
                        request_id: request_id.into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(connect::decode_frames(&first).unwrap()[0].0, 0);

    append(
        &router,
        request_id,
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::FinishRun(
                pb::RunInferenceFinishRun {
                    aborted: true,
                    ..Default::default()
                },
            )),
        },
    )
    .await;

    let end = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(end, connect::encode_end_stream());
    assert!(stream.next().await.is_none());
    api.shutdown().await;
}
