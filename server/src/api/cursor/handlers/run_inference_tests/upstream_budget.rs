use super::*;
use crate::cursor::{services::official_catalog::OfficialCatalog, transport::InferenceBudget};
use std::{collections::VecDeque, time::Duration};
use tokio::time::timeout;

const SUBSCRIBE: &str = "/aiserver.v1.InferenceService/RunInferenceSSE";

async fn scripted_upstream(
    subscriptions: impl IntoIterator<Item = (StatusCode, Bytes)>,
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let appends = Arc::new(AtomicUsize::new(0));
    let counted = appends.clone();
    let replies = Arc::new(Mutex::new(VecDeque::from_iter(subscriptions)));
    let upstream = Router::new()
        .route(
            "/aiserver.v1.BidiService/BidiAppend",
            any(move |_: Bytes| {
                counted.fetch_add(1, Ordering::SeqCst);
                async { StatusCode::OK }
            }),
        )
        .route(
            SUBSCRIBE,
            any(move |_: Bytes| {
                let reply = replies.lock().unwrap().pop_front().unwrap();
                async move { reply }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    (url, appends, server)
}

async fn subscribe(router: &Router, id: &str) -> Response {
    let body = agent::BidiRequestId {
        request_id: id.into(),
    }
    .encode_to_vec();
    let request = Request::post(SUBSCRIBE)
        .header(header::CONTENT_TYPE, "application/proto")
        .body(Body::from(body))
        .unwrap();
    timeout(Duration::from_secs(5), router.clone().oneshot(request))
        .await
        .expect("resubscription waited for another BidiAppend")
        .unwrap()
}

async fn read(response: Response) -> Bytes {
    axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap()
}

pub(super) fn run(model: &str) -> Vec<u8> {
    pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: "upstream-budget".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: model.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    }
    .encode_to_vec()
}

pub(super) fn agent_run(model: &str) -> Vec<u8> {
    agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(
            agent::AgentRunRequest {
                conversation_id: Some("legacy-agent-conversation".into()),
                requested_model: Some(agent::RequestedModel {
                    model_id: model.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    }
    .encode_to_vec()
}

fn finish(id: &str) -> Vec<u8> {
    let payload = pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::FinishRun(
            pb::RunInferenceFinishRun::default(),
        )),
    };
    bidi_append_bytes(id, 1, poison_prost(payload.encode_to_vec()))
}

#[tokio::test]
async fn tlv_finish_keeps_its_route_until_the_upstream_stream_terminates() {
    let (_directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    let end = connect::encode_end_stream();
    let (upstream, appends, server) =
        scripted_upstream([(StatusCode::OK, end.clone()), (StatusCode::OK, end.clone())]).await;
    let budget = InferenceBudget::default();
    let proxy = CursorProxy::with_upstream(NetworkClients::new(store.clone()), upstream);
    let api = super::super::router_with_catalog(
        store.clone(),
        Arc::new(provider.clone()),
        proxy,
        OfficialCatalog::new(),
        budget.clone(),
    );
    let router = api.router();
    let service = api.inference().clone();
    known_official(&service);
    let _occupied: Vec<_> = (1..1024)
        .map(|id| budget.upstream_permit(&format!("occupied-{id}")).unwrap())
        .collect();
    let id = "modern";
    append_raw(&router, bidi_append_bytes(id, 0, poison_prost(run("auto")))).await;
    assert!(service.route(id).is_some());
    let slots = budget.subscribers.available_permits();
    let old = subscribe(&router, id).await;
    let latest = subscribe(&router, id).await;
    assert_eq!(budget.subscribers.available_permits(), slots - 2);
    append_raw(&router, finish(id)).await;
    assert!(service.route(id).is_some(), "FinishRun only closes input");
    assert_eq!(read(old).await, end);
    assert_eq!(budget.subscribers.available_permits(), slots - 1);
    assert!(service.route(id).is_some(), "stale terminal removed route");
    assert!(matches!(
        budget.upstream_permit("next"),
        Err(crate::Error::Capacity(_))
    ));
    assert_eq!(read(latest).await, end);
    assert_eq!(budget.subscribers.available_permits(), slots);
    assert!(service.route(id).is_none());
    assert!(budget.upstream_permit("next").is_ok());
    assert_eq!(appends.load(Ordering::SeqCst), 2);
    assert!(provider.requests().is_empty());
    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn interrupted_upstream_subscriptions_can_resume_without_resending_the_handshake() {
    let (_directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    let limited = Bytes::from_static(b"limited");
    let terminal = connect::encode_error_end_stream(&connect::ConnectStreamError {
        code: connect::ConnectCode::Unavailable,
        message: "upstream stopped".into(),
        details: Vec::new(),
    })
    .unwrap();
    let (upstream, appends, server) = scripted_upstream([
        (StatusCode::OK, terminal.clone()),
        (StatusCode::TOO_MANY_REQUESTS, limited.clone()),
        (StatusCode::OK, Bytes::new()),
        (StatusCode::OK, Bytes::from_static(b"\x02\0\0\0\x04{")),
        (StatusCode::OK, Bytes::from_static(b"\x02\0\0\0\x02[]")),
        (StatusCode::OK, terminal.clone()),
    ])
    .await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&service);
    let id = "official-resume";
    append_raw(&router, bidi_append_bytes(id, 0, run("composer-2"))).await;
    let _held: Vec<_> = (1..256)
        .map(|_| service.subscriber_permit().unwrap())
        .collect();
    drop(subscribe(&router, id).await);
    assert!(service.route(id).is_some());
    let unavailable = subscribe(&router, id).await;
    assert_eq!(unavailable.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(read(unavailable).await, limited);
    assert!(service.route(id).is_some(), "HTTP failure removed route");
    for failure in ["missing", "truncated", "invalid"] {
        let output = read(subscribe(&router, id).await).await;
        let frames = connect::decode_frames(&output).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
        let error: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
        assert_eq!(error["error"]["code"], "unavailable");
        assert!(error["error"]["message"]
            .as_str()
            .unwrap()
            .contains(failure));
        assert!(service.route(id).is_some(), "{failure} end removed route");
    }
    assert_eq!(read(subscribe(&router, id).await).await, terminal);
    assert!(service.route(id).is_none());
    assert!(service.subscriber_permit().is_ok());
    assert_eq!(appends.load(Ordering::SeqCst), 1);
    assert!(provider.requests().is_empty());
    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn official_and_tlv_appends_share_capacity_until_routes_finish() {
    let (_directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let budget = InferenceBudget::default();
    let proxy = CursorProxy::with_upstream(NetworkClients::new(store.clone()), upstream);
    let api = super::super::router_with_catalog(
        store.clone(),
        Arc::new(provider.clone()),
        proxy,
        OfficialCatalog::new(),
        budget.clone(),
    );
    let router = api.router();
    let service = api.inference().clone();
    known_official(&service);

    let _occupied: Vec<_> = (1..1024)
        .map(|id| budget.upstream_permit(&format!("occupied-{id}")).unwrap())
        .collect();
    let held_slot = budget.upstream_permit("held").unwrap();
    let official = bidi_append_bytes("official", 0, run("composer-2"));
    let auto = poison_prost(run("auto"));
    assert!(pb::RunInferenceClientMessage::decode(auto.as_slice()).is_err());
    let fallback = bidi_append_bytes("fallback", 0, auto);
    for (id, body) in [("official", &official), ("fallback", &fallback)] {
        assert_eq!(
            append_raw_expect_status(&router, body.clone()).await,
            StatusCode::TOO_MANY_REQUESTS,
            "{id}"
        );
        assert!(service.route(id).is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(provider.requests().is_empty());
    }

    drop(held_slot);
    append_raw(&router, fallback).await;
    let Some(InferenceRoute::Upstream(held)) = service.route("fallback") else {
        panic!("missing TLV RunInference route");
    };
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        append_raw_expect_status(&router, official.clone()).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(service.route("official").is_none());

    service.finish_upstream("fallback", &held);
    assert!(service.route("fallback").is_none());
    let released = budget.upstream_permit("next").unwrap();
    drop(released);
    append_raw(&router, official).await;
    let Some(InferenceRoute::Upstream(current)) = service.route("official") else {
        panic!("missing official RunInference route");
    };
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert!(provider.requests().is_empty());
    service.finish_upstream("official", &current);
    assert!(budget.upstream_permit("next").is_ok());
    drop((held, current));
    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn legacy_agent_requires_a_known_destination_and_marks_unsupported_for_local_models() {
    let (_directory, store) = temp_store().await;
    let local_model = store.create_model(&model_input()).await.unwrap();
    let removed = store
        .create_model(&ModelConfigInput {
            display_name: "Removed".into(),
            model_id: "removed-id".into(),
            ..model_input()
        })
        .await
        .unwrap();
    store.delete_model(&removed.model_hash, None).await.unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    let id = "unresolved-legacy-agent";
    let unconfirmed = bidi_append_bytes(id, 0, agent_run("composer-2"));
    assert_eq!(
        append_raw_expect_status(&router, unconfirmed).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Local BYOK model on legacy AgentClientMessage is rejected and sets unsupported_mode.
    assert!(!service.unsupported_mode());
    let local_legacy = bidi_append_bytes("local-legacy", 0, agent_run(&local_model.model_hash));
    assert_eq!(
        append_raw_expect_status(&router, local_legacy).await,
        StatusCode::BAD_REQUEST
    );
    assert!(service.unsupported_mode());
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    known_official(&service);
    for model in ["unlisted", &removed.model_hash, "Auto"] {
        let body = bidi_append_bytes(id, 0, agent_run(model));
        let status = append_raw_expect_status(&router, body).await;
        assert_eq!(hits.load(Ordering::SeqCst), 0, "forwarded {model}");
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(service.route(id).is_none());
        assert!(provider.requests().is_empty());
    }
    append_raw(&router, bidi_append_bytes(id, 0, agent_run("composer-2"))).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    service.shutdown().await;
    server.abort();
    store.close().await;
}
