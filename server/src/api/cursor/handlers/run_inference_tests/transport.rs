use super::*;
use crate::cursor::{
    services::official_catalog::OfficialCatalog,
    transport::{ClientRequest, InferenceBudget},
};
use pb::{
    run_inference_client_message::Message as Client,
    run_inference_server_message::Message as Server,
};
use std::time::Duration;
use tokio::{
    sync::Semaphore,
    time::{advance, pause, timeout},
};

const REQUEST_ID: &str = "inference-order";

#[tokio::test]
async fn stale_upstream_timer_cannot_expire_a_reused_or_refreshed_route() {
    let (_data, store) = temp_store().await;
    let (_router, service) = router_with_upstream(
        store.clone(),
        Arc::new(FakeProvider::default()),
        "http://127.0.0.1:0".into(),
    );
    pause();
    service.mark_upstream(REQUEST_ID, [0; 32]).unwrap();
    tokio::task::yield_now().await;
    advance(Duration::from_secs(1799)).await;
    let Some(InferenceRoute::Upstream(first)) = service.route(REQUEST_ID) else {
        panic!("upstream route expired before its deadline");
    };
    service.finish_upstream(REQUEST_ID, &first);
    assert!(service.route(REQUEST_ID).is_none());
    service.mark_upstream(REQUEST_ID, [0; 32]).unwrap();
    tokio::task::yield_now().await;
    advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    assert!(matches!(
        service.route_for_append(REQUEST_ID, [0; 32]).unwrap(),
        Some(InferenceRoute::Upstream(_))
    ));
    tokio::task::yield_now().await;
    advance(Duration::from_secs(1799)).await;
    tokio::task::yield_now().await;
    assert!(matches!(
        service.route(REQUEST_ID),
        Some(InferenceRoute::Upstream(_))
    ));
    advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    assert!(service.route(REQUEST_ID).is_none());
    tokio::time::resume();
    service.shutdown().await;
    store.close().await;
}

#[tokio::test]
async fn upstream_route_keeps_its_generation_until_terminal_cleanup() {
    let (_data, store) = temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    let (router, service) = router_with_upstream(
        store.clone(),
        Arc::new(provider.clone()),
        "http://127.0.0.1:0".into(),
    );
    known_official(&service);
    service.mark_upstream(REQUEST_ID, [0; 32]).unwrap();
    let Some(InferenceRoute::Upstream(first)) = service.route(REQUEST_ID) else {
        panic!("expected an upstream route");
    };
    let Some(InferenceRoute::Upstream(delayed)) =
        service.route_for_append(REQUEST_ID, [0; 32]).unwrap()
    else {
        panic!("expected an upstream route");
    };
    assert!(Arc::ptr_eq(&first, &delayed));
    service.finish_upstream(REQUEST_ID, &first);
    assert!(service.route(REQUEST_ID).is_none());

    let start = Client::RunRequest(pb::RunInferenceRunRequest {
        conversation_id: "replacement".into(),
        requested_model: Some(pb::InferenceRequestedModel {
            model_id: model.model_hash,
            ..Default::default()
        }),
        ..Default::default()
    });
    let handshake = frame(0, start);
    append_raw(&router, handshake.clone()).await;
    let Some(InferenceRoute::Local(original)) = service.route(REQUEST_ID) else {
        panic!("replacement was not local");
    };
    service.finish_upstream(REQUEST_ID, &delayed);
    append_raw(&router, handshake).await;
    assert!(matches!(
        service.route(REQUEST_ID),
        Some(InferenceRoute::Local(run)) if Arc::ptr_eq(&original, &run)
    ));
    assert!(provider.requests().is_empty());
    service.shutdown().await;
    store.close().await;
}

#[tokio::test]
async fn finished_streams_release_stalled_bodies_at_expiry_or_shutdown() {
    for shutdown in [false, true] {
        let (_data, store) = temp_store().await;
        let model = store.create_model(&model_input()).await.unwrap();
        let budget = InferenceBudget::default();
        let slots = budget.subscribers.clone();
        let capacity = slots.available_permits();
        let proxy =
            CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
        let api = super::super::router_with_catalog(
            store.clone(),
            Arc::new(FakeProvider::default()),
            proxy,
            OfficialCatalog::new(),
            budget,
        );
        let router = api.router();
        let service = api.inference().clone();
        let start = Client::RunRequest(pb::RunInferenceRunRequest {
            conversation_id: "expiry".into(),
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: model.model_hash,
                ..Default::default()
            }),
            ..Default::default()
        });
        append_raw(&router, frame(0, start)).await;
        let mut stalled = subscribe(&router).await.into_body().into_data_stream();
        let ready = stalled.next().await.unwrap().unwrap();
        pause();
        append_raw(&router, frame(1, Client::FinishRun(Default::default()))).await;
        tokio::task::yield_now().await;
        advance(Duration::from_secs(299)).await;
        let mut replay = subscribe(&router).await.into_body().into_data_stream();
        assert_eq!(replay.next().await.unwrap().unwrap(), ready);
        assert_eq!(
            replay.next().await.unwrap().unwrap(),
            connect::encode_end_stream()
        );
        assert_eq!(slots.available_permits(), capacity - 1);
        let expected = if shutdown {
            service.shutdown().await;
            "canceled"
        } else {
            advance(Duration::from_secs(2)).await;
            tokio::task::yield_now().await;
            "unavailable"
        };
        assert!(service.route(REQUEST_ID).is_none());
        assert_eq!(slots.available_permits(), capacity);
        let terminal = stalled.next().await.unwrap().unwrap();
        let frames = connect::decode_frames(&terminal).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
        let error: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
        assert_eq!(error["error"]["code"], expected);
        assert!(stalled.next().await.is_none());
        tokio::time::resume();
        service.shutdown().await;
        store.close().await;
    }
}

#[tokio::test]
async fn a_stalled_http_body_releases_its_slot_when_its_replay_is_evicted() {
    let request = Arc::new(ClientRequest::new());
    let slots = Arc::new(Semaphore::new(1));
    let permit = slots.clone().try_acquire_owned().unwrap();
    let mut stream = super::super::local_stream(&request, permit)
        .into_body()
        .into_data_stream();
    let frame = connect::encode_message(&pb::RunInferenceServerMessage::default()).unwrap();
    for _ in 0..4096 {
        assert!(request.output.emit(frame.clone()));
    }
    assert_eq!(slots.available_permits(), 0);
    assert!(request.output.emit(frame));
    assert_eq!(slots.available_permits(), 1);
    let replacement = slots.clone().try_acquire_owned().unwrap();
    let mut late = super::super::local_stream(&request, replacement)
        .into_body()
        .into_data_stream();
    assert_eq!(slots.available_permits(), 1);
    for body in [&mut stream, &mut late] {
        let terminal = body.next().await.unwrap().unwrap();
        let frames = connect::decode_frames(&terminal).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
        let error: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
        assert_eq!(error["error"]["code"], "unavailable");
        assert!(body.next().await.is_none());
    }
    assert_eq!(slots.available_permits(), 1);
}

#[tokio::test]
async fn terminal_frame_releases_the_subscription_before_http_eof() {
    let request = Arc::new(ClientRequest::new());
    let slots = Arc::new(Semaphore::new(1));
    let subscribe = || {
        let permit = slots.clone().try_acquire_owned().unwrap();
        super::super::local_stream(&request, permit)
            .into_body()
            .into_data_stream()
    };
    let mut stream = subscribe();
    let frame = connect::encode_message(&pb::RunInferenceServerMessage::default()).unwrap();
    assert!(request.output.emit(frame.clone()));
    assert_eq!(stream.next().await.unwrap().unwrap(), frame);
    assert_eq!(slots.available_permits(), 0);
    request.finish();
    let end = connect::encode_end_stream();
    assert!(request.output.emit(end.clone()));
    assert!(request.output.close());
    assert_eq!(stream.next().await.unwrap().unwrap(), end);
    assert_eq!(slots.available_permits(), 1);

    let mut replay = subscribe();
    assert_eq!(replay.next().await.unwrap().unwrap(), frame);
    assert_eq!(replay.next().await.unwrap().unwrap(), end);
    assert_eq!(slots.available_permits(), 1);
    let history = Arc::downgrade(&request.output);
    drop(request);
    assert!(history.upgrade().is_none());
    assert!(stream.next().await.is_none());
    assert!(replay.next().await.is_none());
}

#[tokio::test]
async fn shutdown_releases_unpaired_subscriptions_and_rejects_late_requests() {
    let (_data, store) = temp_store().await;
    let (upstream, hits, server) = start_mock_upstream().await;
    let provider = FakeProvider::default();
    let (router, service) = router_with_upstream(store, Arc::new(provider.clone()), upstream);
    let subscribe = |path| {
        let body = agent::BidiRequestId {
            request_id: REQUEST_ID.to_owned(),
        };
        router.clone().oneshot(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(body.encode_to_vec()))
                .unwrap(),
        )
    };
    pause();
    let mut waiting = Box::pin(subscribe("/aiserver.v1.InferenceService/RunInferenceSSE"));
    assert!(futures_util::poll!(&mut waiting).is_pending());
    service.shutdown().await;
    let paths = [
        "/aiserver.v1.InferenceService/RunInferenceSSE",
        "/agent.v1.AgentService/RunSSE",
    ];
    for response in std::iter::once(waiting).chain(paths.map(|path| Box::pin(subscribe(path)))) {
        let response = timeout(Duration::from_secs(1), response)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    assert!(provider.requests().is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    server.abort();
}

fn frame(seqno: i64, message: Client) -> Vec<u8> {
    let payload = pb::RunInferenceClientMessage {
        message: Some(message),
    };
    bidi_append_bytes(REQUEST_ID, seqno, payload.encode_to_vec())
}

fn resolve(seqno: i64, id: &str) -> Vec<u8> {
    frame(
        seqno,
        Client::ResolveSubagentModels(pb::RunInferenceResolveSubagentModels {
            resolution_id: id.into(),
            ..Default::default()
        }),
    )
}

async fn setup() -> (tempfile::TempDir, Router, FakeProvider) {
    let (data, store) = temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    let router = router(store, provider.clone()).await;
    let start = Client::RunRequest(pb::RunInferenceRunRequest {
        conversation_id: "conversation-order".into(),
        requested_model: Some(pb::InferenceRequestedModel {
            model_id: model.model_hash,
            ..Default::default()
        }),
        ..Default::default()
    });
    append_raw(&router, frame(0, start)).await;
    (data, router, provider)
}

async fn subscribe(router: &Router) -> Response {
    router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    connect::encode_message(&agent::BidiRequestId {
                        request_id: REQUEST_ID.into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn out_of_order_frames_are_delivered_once_in_sequence() {
    let (_data, router, _provider) = setup().await;
    append_raw(&router, resolve(2, "two")).await;
    append_raw(&router, resolve(1, "one")).await;
    append_raw(&router, resolve(1, "one")).await;
    append_raw(&router, frame(3, Client::FinishRun(Default::default()))).await;
    let response = subscribe(&router).await;
    let mut stream = response.into_body().into_data_stream();
    assert!(matches!(
        next_message(&mut stream).await.message,
        Some(Server::RunReady(_))
    ));
    for expected in ["one", "two"] {
        let Some(Server::SubagentModelsResolved(resolved)) =
            next_message(&mut stream).await.message
        else {
            panic!("missing response for frame {expected}");
        };
        assert_eq!(resolved.resolution_id, expected);
    }
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        connect::encode_end_stream()
    );
}

#[tokio::test]
async fn conflicting_duplicates_are_rejected_without_changing_the_original_frame() {
    let (_data, router, _provider) = setup().await;
    append_raw(&router, resolve(1, "one")).await;
    assert_eq!(
        append_raw_expect_status(&router, resolve(1, "different")).await,
        StatusCode::BAD_REQUEST
    );
    append_raw(&router, resolve(3, "three")).await;
    assert_eq!(
        append_raw_expect_status(&router, resolve(3, "changed")).await,
        StatusCode::BAD_REQUEST
    );
    append_raw(&router, resolve(2, "two")).await;
    append_raw(&router, resolve(3, "three")).await;
}

#[tokio::test]
async fn missing_frame_expires_without_invoking_the_model_out_of_order() {
    let (_data, router, provider) = setup().await;
    let mut stream = subscribe(&router).await.into_body().into_data_stream();
    next_message(&mut stream).await;
    pause();
    let pending = frame(
        2,
        Client::InvokeModel(pb::RunInferenceInvokeModel {
            invocation_id: "blocked".into(),
            request: Some(Default::default()),
            ..Default::default()
        }),
    );
    append_raw(&router, pending.clone()).await;
    advance(Duration::from_secs(25)).await;
    append_raw(&router, pending).await;
    advance(Duration::from_secs(6)).await;
    let terminal = timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let (flags, payload) = connect::decode_frames(&terminal).unwrap().remove(0);
    assert_eq!(flags, connect::END_STREAM_FLAG);
    let error: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(error["error"]["code"], "invalid_argument");
    assert_eq!(
        append_raw_expect_status(&router, resolve(1, "late")).await,
        StatusCode::BAD_REQUEST
    );
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn a_subscription_without_a_handshake_has_a_deadline() {
    let (_data, store) = temp_store().await;
    let router = router(store, FakeProvider::default()).await;
    pause();
    let result = timeout(Duration::from_secs(61), subscribe(&router))
        .await
        .expect("an unpaired subscription must not wait forever");
    assert_eq!(result.status(), StatusCode::REQUEST_TIMEOUT);
}

#[tokio::test]
async fn run_inference_sse_fails_fast_when_seqno_zero_handshake_is_rejected() {
    let (_data, store) = temp_store().await;
    let (upstream, _hits, server) = start_mock_upstream().await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(FakeProvider::default()), upstream);
    known_official(&service);

    // Start RunInferenceSSE first, then reject BidiAppend seqno=0 on the same request_id & scope.
    let sse_router = router.clone();
    let sse = tokio::spawn(async move {
        sse_router
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: "fast-fail-sse".into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(30)).await;

    let bad_run = pb::RunInferenceClientMessage {
        message: Some(Client::RunRequest(pb::RunInferenceRunRequest {
            conversation_id: "conv-bad".into(),
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: "nonexistent-model".into(),
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    let bidi_body = bidi_append_bytes("fast-fail-sse", 0, bad_run.encode_to_vec());
    // A rejection from a different auth scope must NOT wake our waiting SSE stream.
    let foreign = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.BidiService/BidiAppend")
                .header(header::AUTHORIZATION, "Bearer different-scope")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(bidi_body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(foreign.status(), StatusCode::BAD_REQUEST);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !sse.is_finished(),
        "a foreign auth scope must not fail another scope's waiting RunInferenceSSE"
    );

    // Rejection from the matching auth scope wakes RunInferenceSSE immediately with HTTP 400.
    assert_eq!(
        append_raw_expect_status(&router, bidi_body).await,
        StatusCode::BAD_REQUEST
    );
    let response = timeout(Duration::from_secs(1), sse)
        .await
        .expect("RunInferenceSSE must fail fast instead of hanging 60s for 408")
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "invalid_argument");
    let message = json["message"].as_str().unwrap();
    assert!(message.contains("neither configured locally nor in the official catalog"));
    assert!(
        !message.contains("protocol error: protocol error:"),
        "error message must not double-prefix protocol error: {message}"
    );

    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn run_inference_sse_and_seqno_one_fail_fast_when_seqno_zero_rejected_before_subscribe() {
    let (_data, store) = temp_store().await;
    let (upstream, _hits, server) = start_mock_upstream().await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(FakeProvider::default()), upstream);
    known_official(&service);

    let request_id = "before-subscribe";
    let bad_run = pb::RunInferenceClientMessage {
        message: Some(Client::RunRequest(pb::RunInferenceRunRequest {
            conversation_id: "conv-before-subscribe".into(),
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: "nonexistent-model".into(),
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    assert_eq!(
        append_raw_expect_status(
            &router,
            bidi_append_bytes(request_id, 0, bad_run.encode_to_vec())
        )
        .await,
        StatusCode::BAD_REQUEST
    );

    // Follow-up seqno=1 must fail fast via wait_route_for_append without waiting 2s and without
    // consuming the handshake failure needed by RunInferenceSSE.
    let seq1_payload = pb::RunInferenceClientMessage {
        message: Some(Client::ResolveSubagentModels(
            pb::RunInferenceResolveSubagentModels {
                resolution_id: "after-failed-seq0".into(),
                ..Default::default()
            },
        )),
    };
    let seq1_response = timeout(
        Duration::from_secs(1),
        router.clone().oneshot(
            Request::post("/aiserver.v1.BidiService/BidiAppend")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(bidi_append_bytes(
                    request_id,
                    1,
                    seq1_payload.encode_to_vec(),
                )))
                .unwrap(),
        ),
    )
    .await
    .expect("seqno=1 must fail fast instead of waiting APPEND_ROUTE_WAIT")
    .unwrap();
    assert_eq!(seq1_response.status(), StatusCode::BAD_REQUEST);

    // RunInferenceSSE subscribing afterwards must still see and consume the recorded failure.
    let sse_response = timeout(
        Duration::from_secs(1),
        router.clone().oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    connect::encode_message(&agent::BidiRequestId {
                        request_id: request_id.into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        ),
    )
    .await
    .expect("RunInferenceSSE must fail fast when seqno=0 already failed")
    .unwrap();
    assert_eq!(sse_response.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(sse_response.into_body(), 4096)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "invalid_argument");
    let message = json["message"].as_str().unwrap();
    assert!(message.contains("neither configured locally nor in the official catalog"));
    assert!(
        !message.contains("protocol error: protocol error:"),
        "error message must not double-prefix protocol error: {message}"
    );

    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn foreign_scope_handshake_failure_cannot_overwrite_matching_scope_failure() {
    let (_data, store) = temp_store().await;
    let gemini = store
        .create_model(&ModelConfigInput {
            model_type: ModelType::Gemini,
            model_id: "gemini-text".into(),
            display_name: "Gemini Text".into(),
            ..model_input()
        })
        .await
        .unwrap();
    let (upstream, _hits, server) = start_mock_upstream().await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(FakeProvider::default()), upstream);
    known_official(&service);

    let request_id = "scope-isolated-failure";
    let matching_run = pb::RunInferenceClientMessage {
        message: Some(Client::RunRequest(pb::RunInferenceRunRequest {
            conversation_id: "conv-matching".into(),
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: gemini.model_hash,
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    let foreign_run = pb::RunInferenceClientMessage {
        message: Some(Client::RunRequest(pb::RunInferenceRunRequest {
            conversation_id: "conv-foreign".into(),
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: "nonexistent-model".into(),
                ..Default::default()
            }),
            ..Default::default()
        })),
    };

    // Matching scope fails first, then foreign scope fails on the same request_id.
    assert_eq!(
        append_raw_expect_status(
            &router,
            bidi_append_bytes(request_id, 0, matching_run.encode_to_vec())
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    let foreign_resp = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.BidiService/BidiAppend")
                .header(header::AUTHORIZATION, "Bearer foreign-scope")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(bidi_append_bytes(
                    request_id,
                    0,
                    foreign_run.encode_to_vec(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(foreign_resp.status(), StatusCode::BAD_REQUEST);

    // Matching scope's SSE must still receive its own failure (not overwritten by foreign scope).
    let sse_body = connect::encode_message(&agent::BidiRequestId {
        request_id: request_id.into(),
    })
    .unwrap();
    let matching_sse = timeout(
        Duration::from_secs(1),
        router.clone().oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(sse_body.clone()))
                .unwrap(),
        ),
    )
    .await
    .expect("matching scope RunInferenceSSE must still fail fast after foreign-scope failure")
    .unwrap();
    assert_eq!(matching_sse.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(matching_sse.into_body(), 4096)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "invalid_argument");
    assert!(json["message"]
        .as_str()
        .unwrap()
        .contains("does not support Agent"));

    // Foreign scope's SSE receives its own distinct failure.
    let foreign_sse = timeout(
        Duration::from_secs(1),
        router.clone().oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::AUTHORIZATION, "Bearer foreign-scope")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(sse_body))
                .unwrap(),
        ),
    )
    .await
    .expect("foreign scope RunInferenceSSE must fail fast with its own failure")
    .unwrap();
    assert_eq!(foreign_sse.status(), StatusCode::BAD_REQUEST);
    let foreign_body = axum::body::to_bytes(foreign_sse.into_body(), 4096)
        .await
        .unwrap();
    let foreign_json: serde_json::Value = serde_json::from_slice(&foreign_body).unwrap();
    assert_eq!(foreign_json["code"], "invalid_argument");
    assert!(foreign_json["message"]
        .as_str()
        .unwrap()
        .contains("neither configured locally nor in the official catalog"));

    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn run_inference_sse_preserves_model_revoked_and_capacity_handshake_errors() {
    let (_data, store) = temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let mut budget = InferenceBudget::default();
    budget.requests = Arc::new(Semaphore::new(0));
    let subscribers = budget.subscribers.clone();
    let capacity = subscribers.available_permits();
    let proxy =
        CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
    let api = super::super::router_with_catalog(
        store.clone(),
        Arc::new(FakeProvider::default()),
        proxy,
        OfficialCatalog::new(),
        budget,
    );
    let router = api.router();
    let service = api.inference().clone();

    // 1. ModelRevoked handshake failure returns HTTP 403 / "permission_denied" and frees permit.
    let revoked_router = router.clone();
    let revoked_sse = tokio::spawn(async move {
        revoked_router
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: "revoked-sse".into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    service.fail_handshake("revoked-sse", [0; 32], &crate::Error::ModelRevoked);
    let revoked_response = timeout(Duration::from_secs(1), revoked_sse)
        .await
        .expect("ModelRevoked must wake RunInferenceSSE immediately")
        .unwrap();
    assert_eq!(revoked_response.status(), StatusCode::FORBIDDEN);
    let revoked_body = axum::body::to_bytes(revoked_response.into_body(), 4096)
        .await
        .unwrap();
    let revoked_json: serde_json::Value = serde_json::from_slice(&revoked_body).unwrap();
    assert_eq!(revoked_json["code"], "permission_denied");
    assert_eq!(subscribers.available_permits(), capacity);

    // 2. Capacity handshake failure from BidiAppend(seqno=0) returns HTTP 429 / "resource_exhausted"
    // on both BidiAppend and RunInferenceSSE, releasing the subscriber permit immediately.
    let capacity_router = router.clone();
    let capacity_sse = tokio::spawn(async move {
        capacity_router
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: "capacity-sse".into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let valid_run = pb::RunInferenceClientMessage {
        message: Some(Client::RunRequest(pb::RunInferenceRunRequest {
            conversation_id: "conv-capacity".into(),
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: model.model_hash,
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    assert_eq!(
        append_raw_expect_status(
            &router,
            bidi_append_bytes("capacity-sse", 0, valid_run.encode_to_vec())
        )
        .await,
        StatusCode::TOO_MANY_REQUESTS
    );
    let capacity_response = timeout(Duration::from_secs(1), capacity_sse)
        .await
        .expect("Capacity error must wake RunInferenceSSE immediately")
        .unwrap();
    assert_eq!(capacity_response.status(), StatusCode::TOO_MANY_REQUESTS);
    let capacity_body = axum::body::to_bytes(capacity_response.into_body(), 4096)
        .await
        .unwrap();
    let capacity_json: serde_json::Value = serde_json::from_slice(&capacity_body).unwrap();
    assert_eq!(capacity_json["code"], "resource_exhausted");
    assert!(capacity_json["message"]
        .as_str()
        .unwrap()
        .contains("RunInference request limit reached"));
    assert_eq!(subscribers.available_permits(), capacity);

    service.shutdown().await;
    store.close().await;
}

#[tokio::test]
async fn is_connected_drains_body_and_returns_bare_empty_protobuf() {
    let (_data, store) = temp_store().await;
    let router = router(store.clone(), FakeProvider::default()).await;
    let drained = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = drained.clone();
    let body = Body::from_stream(stream::once(async move {
        observed.store(true, Ordering::SeqCst);
        Ok::<_, std::convert::Infallible>(Bytes::from_static(b"\x08\x01"))
    }));
    let response = router
        .oneshot(
            Request::post("/aiserver.v1.NetworkService/IsConnected")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(drained.load(Ordering::SeqCst));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/proto"
    );
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "0");
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert!(
        bytes.is_empty(),
        "IsConnected must return bare 0-byte unary protobuf"
    );
    store.close().await;
}

#[tokio::test]
async fn local_byok_start_does_not_block_on_stalled_available_models_and_seqno_1_waits_for_seqno_0()
{
    let (_data, store) = temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    // Stalled upstream that never responds (would stall 2.5s if local BYOK called get_or_fetch).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stalled_url = format!("http://{}", listener.local_addr().unwrap());
    let stalled_server = tokio::spawn(async move {
        let app = axum::Router::new().fallback(axum::routing::any(|| async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            StatusCode::OK
        }));
        axum::serve(listener, app).await.unwrap();
    });
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), stalled_url);

    // Send seqno = 1 BEFORE seqno = 0 arrives.
    let early_router = router.clone();
    let early = tokio::spawn(async move {
        early_router
            .oneshot(
                Request::post("/aiserver.v1.BidiService/BidiAppend")
                    .header(header::AUTHORIZATION, "Bearer official-jwt")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(resolve(1, "early-frame")))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let started = std::time::Instant::now();
    let start_msg = Client::RunRequest(pb::RunInferenceRunRequest {
        conversation_id: "conv-race".into(),
        requested_model: Some(pb::InferenceRequestedModel {
            model_id: model.model_hash,
            ..Default::default()
        }),
        ..Default::default()
    });
    let start_resp = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.BidiService/BidiAppend")
                .header(header::AUTHORIZATION, "Bearer official-jwt")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(frame(0, start_msg)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "local BYOK handshake must not block on upstream AvailableModels fetch"
    );
    let early_resp = timeout(Duration::from_secs(1), early)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(early_resp.status(), StatusCode::OK);

    service.shutdown().await;
    stalled_server.abort();
    store.close().await;
}

#[tokio::test]
async fn unaccepted_content_encoding_passes_through_to_tab_upstream() {
    let (_data, store) = temp_store().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tab_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let app = axum::Router::new().fallback(axum::routing::any(
            |headers: axum::http::HeaderMap, body: Bytes| async move {
                let enc = headers
                    .get(header::CONTENT_ENCODING)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                (
                    StatusCode::OK,
                    format!("{enc}:{}", String::from_utf8_lossy(&body)),
                )
            },
        ));
        axum::serve(listener, app).await.unwrap();
    });
    store
        .set_tab_settings(crate::store::TabSettings {
            mode: crate::store::TabMode::Custom,
            address: tab_url.clone(),
        })
        .await
        .unwrap();
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(FakeProvider::default()), tab_url);

    let response = router
        .oneshot(
            Request::post("/aiserver.v1.AiService/StreamCpp")
                .header(header::CONTENT_ENCODING, "x-custom-enc")
                .body(Body::from(&b"compressed-bytes"[..]))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "body: {:?}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(body, "x-custom-enc:compressed-bytes");

    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn shutdown_waits_for_tasks_from_previous_generation_after_concurrent_reset() {
    let (_data, store) = temp_store().await;
    let (_router, service) = router_with_upstream(
        store.clone(),
        Arc::new(FakeProvider::default()),
        "http://127.0.0.1:0".into(),
    );
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let started_clone = started.clone();
    let release_clone = release.clone();
    let aux_service = service.clone();
    let aux = tokio::spawn(async move {
        aux_service
            .auxiliary_call(CancellationToken::new(), |cancel| async move {
                started_clone.notify_one();
                cancel.cancelled().await;
                release_clone.notified().await;
                Ok(())
            })
            .await
    });
    started.notified().await;

    // Start reset() (swaps generation while old task still waits for `release`),
    // then immediately call shutdown() — shutdown must NOT return before the old task finishes!
    let reset_service = service.clone();
    let reset_task = tokio::spawn(async move { reset_service.reset().await });
    tokio::task::yield_now().await;

    let shutdown_fut = service.shutdown();
    tokio::pin!(shutdown_fut);
    assert!(
        timeout(Duration::from_millis(50), &mut shutdown_fut)
            .await
            .is_err(),
        "shutdown must wait for tasks from reset generation"
    );

    release.notify_waiters();
    timeout(Duration::from_secs(2), shutdown_fut).await.unwrap();
    timeout(Duration::from_secs(2), reset_task)
        .await
        .unwrap()
        .unwrap();
    let _ = aux.await;
    store.close().await;
}
