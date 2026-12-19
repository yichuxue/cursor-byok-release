use super::*;
use crate::cursor::{services::official_catalog::OfficialCatalog, transport::InferenceBudget};
use std::{future::Future, time::Duration};
use tokio::time::timeout;

const LEGACY: &str = "/agent.v1.AgentService/RunSSE";
const INFERENCE: &str = "/aiserver.v1.InferenceService/RunInferenceSSE";

fn subscribe(router: &Router, path: &str, id: &str) -> impl Future<Output = Response<Body>> {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/proto")
        .body(Body::from(
            agent::BidiRequestId {
                request_id: id.into(),
            }
            .encode_to_vec(),
        ))
        .unwrap();
    let router = router.clone();
    async move { router.oneshot(request).await.unwrap() }
}

#[tokio::test]
async fn unpaired_requests_share_admission_and_release_capacity_before_http_eof() {
    let (_directory, store) = temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    let budget = InferenceBudget::default();
    let slots = budget.subscribers.clone();
    let reserved = slots.clone().try_acquire_many_owned(255).unwrap();
    let proxy =
        CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
    let api = super::super::router_with_catalog(
        store.clone(),
        Arc::new(provider.clone()),
        proxy,
        OfficialCatalog::new(),
        budget,
    );
    let router = api.router();
    let service = api.inference().clone();

    for rejected in [LEGACY, INFERENCE] {
        let mut waiting = Box::pin(subscribe(&router, INFERENCE, "waiting"));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        assert_eq!(slots.available_permits(), 0);
        let rejected = timeout(
            Duration::from_secs(1),
            subscribe(&router, rejected, "other"),
        )
        .await
        .unwrap();
        assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
        drop(waiting);
        assert_eq!(slots.available_permits(), 1);
    }

    append(
        &router,
        "local",
        0,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "subscriber-budget".into(),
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
    let response = subscribe(&router, INFERENCE, "local").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(slots.available_permits(), 0);
    assert!(service.subscriber_permit().is_err());
    drop(response);
    assert_eq!(slots.available_permits(), 1);

    let mut body = subscribe(&router, INFERENCE, "local")
        .await
        .into_body()
        .into_data_stream();
    let _ready = body.next().await.unwrap().unwrap();
    append(
        &router,
        "local",
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::FinishRun(
                Default::default(),
            )),
        },
    )
    .await;
    let terminal = body.next().await.unwrap().unwrap();
    assert_eq!(terminal, connect::encode_end_stream());
    assert_eq!(slots.available_permits(), 1);
    drop(reserved);
    assert_eq!(slots.available_permits(), 256);
    assert!(provider.requests().is_empty());
    service.shutdown().await;
    store.close().await;
}

#[tokio::test]
async fn undecodable_run_sse_requires_a_slot_until_the_passthrough_body_is_dropped() {
    let (_directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    let upstream = Router::new().route(
        LEGACY,
        any(move |body: Bytes| {
            counted.fetch_add(1, Ordering::SeqCst);
            async move {
                Body::from_stream(
                    stream::iter([Ok::<_, std::io::Error>(body)]).chain(stream::pending()),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let (router, service) = router_with_upstream(store.clone(), Arc::new(provider.clone()), url);
    let _reserved: Vec<_> = (1..256)
        .map(|_| service.subscriber_permit().unwrap())
        .collect();
    let last = service.subscriber_permit().unwrap();
    let passthrough = || {
        let request = Request::post(LEGACY)
            .header(header::CONTENT_TYPE, "application/proto")
            .body(Body::from(vec![0xff]))
            .unwrap();
        timeout(Duration::from_secs(5), router.clone().oneshot(request))
    };

    let rejected = passthrough().await.unwrap().unwrap();
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    drop(last);

    let response = passthrough().await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(service.subscriber_permit().is_err());
    let mut body = response.into_body().into_data_stream();
    let chunk = timeout(Duration::from_secs(5), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(chunk.as_ref(), &[0xff]);
    let rejected = passthrough().await.unwrap().unwrap();
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    drop(body);
    assert!(service.subscriber_permit().is_ok());
    assert!(provider.requests().is_empty());
    service.shutdown().await;
    server.abort();
    store.close().await;
}
