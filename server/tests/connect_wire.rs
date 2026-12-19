//! Verifies captured Cursor Connect framing and protobuf compatibility.
#[path = "support/fake_cursor.rs"]
mod fake_cursor;
#[path = "support/fake_provider.rs"]
mod fake_provider;
#[path = "support/fixtures.rs"]
mod fixtures;

use std::{io::Write, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use cursor_server::{
    api::cursor::{self, proxy::CursorProxy},
    cursor::protocol::{
        connect,
        proto::{agent::v1 as pb, aiserver::v1 as ai, inference},
    },
    model::{ModelConfigInput, ModelType, OPENAI_CHAT_ENDPOINT},
    network::NetworkClients,
    provider::{FinishReason, ModelEvent},
};
use flate2::{write::GzEncoder, Compression};
use futures_util::StreamExt;
use prost::Message;
use tower::ServiceExt;

fn model_input() -> ModelConfigInput {
    ModelConfigInput {
        sort_order: 1,
        display_name: "Wire Model".into(),
        group_name: None,
        model_type: ModelType::OpenAi,
        base_url: "https://example.com/v1".into(),
        use_full_url: false,
        api_key: "test-key".into(),
        tooltip_data: "Wire Model".into(),
        model_id: "wire-model".into(),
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

#[test]
fn connect_envelope_is_flag_plus_big_endian_length_plus_protobuf() {
    let message = pb::BidiRequestId {
        request_id: "abc".into(),
    };
    let frame = connect::encode_message(&message).unwrap();
    assert_eq!(&frame[..5], &[0, 0, 0, 0, 5]);
    let decoded: pb::BidiRequestId = fake_cursor::decode_single(&frame).unwrap();
    assert_eq!(decoded.request_id, "abc");
}

#[test]
fn end_stream_matches_captured_connect_shape() {
    assert_eq!(
        connect::encode_end_stream().as_ref(),
        &[2, 0, 0, 0, 2, b'{', b'}']
    );
}

#[test]
fn error_end_stream_is_flagged_json_not_protobuf() {
    let frame = connect::encode_error_end_stream(&connect::ConnectStreamError {
        code: connect::ConnectCode::Unavailable,
        message: "overloaded".into(),
        details: vec![connect::ConnectErrorDetail {
            type_name: "aiserver.v1.ErrorDetails".into(),
            value: "AQ".into(),
        }],
    })
    .unwrap();
    let (flags, payload) = connect::decode_frames(&frame).unwrap().pop().unwrap();
    assert_eq!(flags, connect::END_STREAM_FLAG);
    let json: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(json["error"]["code"], "unavailable");
    assert_eq!(json["error"]["message"], "overloaded");
    assert_eq!(
        json["error"]["details"][0]["type"],
        "aiserver.v1.ErrorDetails"
    );
}

#[test]
fn cursor_error_details_subset_decodes_captured_wire_value() {
    let captured = "CAISVQoUQXV0aGVudGljYXRpb24gZXJyb3ISMklmIHlvdSBhcmUgbG9nZ2VkIGluLCB0cnkgbG9nZ2luZyBvdXQgYW5kIGJhY2sgaW4uIABSBwoFbG9naW4YAQ";
    let bytes = STANDARD_NO_PAD.decode(captured).unwrap();
    let details = ai::ErrorDetails::decode(bytes.as_slice()).unwrap();
    assert_eq!(details.error, 2, "ERROR_NOT_LOGGED_IN");
    assert_eq!(details.is_expected, Some(true));
    let custom = details.details.unwrap();
    assert_eq!(custom.title, "Authentication error");
    assert_eq!(custom.is_retryable, Some(false));
}

#[test]
fn captured_kv_ack_hex_decodes_as_agent_client_message() {
    let bytes = hex::decode("1a0408011a00").unwrap();
    let message = pb::AgentClientMessage::decode(bytes.as_slice()).unwrap();
    let Some(pb::agent_client_message::Message::KvClientMessage(kv)) = message.message else {
        panic!("expected KV client message")
    };
    assert_eq!(kv.id, 1);
    assert!(matches!(
        kv.message,
        Some(pb::kv_client_message::Message::SetBlobResult(_))
    ));
}

#[tokio::test]
async fn bidi_append_accepts_the_binary_and_hex_forms_from_cursor() {
    let (_directory, store) = fixtures::temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let proxy =
        CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
    let api = cursor::router_with_proxy(
        store,
        Arc::new(fake_provider::FakeProvider::default()),
        proxy,
    );
    let router = api.router();
    let start = inference::RunInferenceClientMessage {
        message: Some(
            inference::run_inference_client_message::Message::RunRequest(
                inference::RunInferenceRunRequest {
                    conversation_id: "wire-conv".into(),
                    requested_model: Some(inference::InferenceRequestedModel {
                        model_id: model.model_hash,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ),
        ),
    }
    .encode_to_vec();

    for (request_id, data, data_binary) in [
        ("binary", String::new(), start.clone()),
        ("hex", hex::encode(&start), Vec::new()),
    ] {
        let wire = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            append_seqno: 0,
            data,
            data_binary,
        }
        .encode_to_vec();
        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(wire))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{request_id} append");

        let sse = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&pb::BidiRequestId {
                            request_id: request_id.into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sse.status(), StatusCode::OK);
        let mut stream = sse.into_body().into_data_stream();
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let message: inference::RunInferenceServerMessage =
            fake_cursor::decode_single(&frame).unwrap();
        assert!(matches!(
            message.message,
            Some(inference::run_inference_server_message::Message::RunReady(
                _
            ))
        ));
    }
    api.shutdown().await;
}

#[tokio::test]
async fn bidi_append_gzip_body_is_decompressed_before_protobuf_decode() {
    let (_directory, store) = fixtures::temp_store().await;
    let clients = NetworkClients::new(store.clone());
    let wire = ai::BidiAppendRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: "gzip-request".into(),
        }),
        ..Default::default()
    }
    .encode_to_vec();
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&wire).unwrap();
    let compressed = encoder.finish().unwrap();

    let api = cursor::router(
        store,
        Arc::new(fake_provider::FakeProvider::default()),
        clients,
    );
    let response = api
        .router()
        .oneshot(
            Request::post("/aiserver.v1.BidiService/BidiAppend")
                .header(header::CONTENT_TYPE, "application/proto")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Body::from(compressed))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("BidiAppend contains no AgentClientMessage"));
    assert!(!text.contains("protobuf decode error"));
}

#[tokio::test]
async fn binary_first_append_routes_run_inference_and_streams_protobuf_until_completion() {
    let (_directory, store) = fixtures::temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = fake_provider::FakeProvider::default();
    provider.push(vec![
        ModelEvent::Start {
            model_call_id: "binary-call".into(),
        },
        ModelEvent::TextStart,
        ModelEvent::TextDelta("binary chat works".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let proxy =
        CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
    let api = cursor::router_with_proxy(store, Arc::new(provider.clone()), proxy);
    let router = api.router();
    let request_id = "binary-first-append";
    binary_append(
        &router,
        request_id,
        0,
        inference::RunInferenceClientMessage {
            message: Some(
                inference::run_inference_client_message::Message::RunRequest(
                    inference::RunInferenceRunRequest {
                        conversation_id: "binary-conversation".into(),
                        requested_model: Some(inference::InferenceRequestedModel {
                            model_id: model.model_hash,
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                ),
            ),
        },
    )
    .await;
    binary_append(
        &router,
        request_id,
        1,
        inference::RunInferenceClientMessage {
            message: Some(
                inference::run_inference_client_message::Message::InvokeModel(
                    inference::RunInferenceInvokeModel {
                        invocation_id: "inv-1".into(),
                        request: Some(inference::InferenceStreamRequest {
                            messages: vec![inference::InferenceCoreMessage {
                                role: 1,
                                content: Some(inference::inference_core_message::Content::Text(
                                    "Hello".into(),
                                )),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                ),
            ),
        },
    )
    .await;
    binary_append(
        &router,
        request_id,
        2,
        inference::RunInferenceClientMessage {
            message: Some(inference::run_inference_client_message::Message::FinishRun(
                Default::default(),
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
                    connect::encode_message(&pb::BidiRequestId {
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
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
            .await
            .expect("RunInferenceSSE response timed out")
            .expect("RunInferenceSSE ended before completion")
            .unwrap();
        for (flags, payload) in connect::decode_frames(&frame).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                let end: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                assert!(end.get("error").is_none(), "{end}");
                assert_eq!(text, "binary chat works");
                assert_eq!(provider.requests().len(), 1);
                api.shutdown().await;
                return;
            }
            let message = inference::RunInferenceServerMessage::decode(payload).unwrap();
            if let Some(inference::run_inference_server_message::Message::InvocationResponse(
                inv_resp,
            )) = message.message
            {
                if let Some(inference::inference_stream_response::Response::TextPart(part)) =
                    inv_resp.response.and_then(|r| r.response)
                {
                    text.push_str(&part.text);
                }
            }
        }
    }
}

async fn binary_append(
    router: &axum::Router,
    request_id: &str,
    seqno: i64,
    message: inference::RunInferenceClientMessage,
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
async fn bidi_append_rejects_missing_ambiguous_and_invalid_payloads() {
    let (_directory, store) = fixtures::temp_store().await;
    let api = cursor::router(
        store,
        Arc::new(fake_provider::FakeProvider::default()),
        NetworkClients::new(fixtures::temp_store().await.1),
    );
    let router = api.router();
    let base = ai::BidiAppendRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: "invalid-append".into(),
        }),
        ..Default::default()
    };
    let heartbeat = pb::AgentClientMessage {
        message: Some(pb::agent_client_message::Message::ClientHeartbeat(
            pb::ClientHeartbeat {},
        )),
    }
    .encode_to_vec();

    for invalid in [
        base.clone(),
        ai::BidiAppendRequest {
            data: hex::encode(&heartbeat),
            data_binary: heartbeat,
            ..base.clone()
        },
        ai::BidiAppendRequest {
            data_binary: vec![0xff],
            ..base
        },
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(invalid.encode_to_vec()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    api.shutdown().await;
}
