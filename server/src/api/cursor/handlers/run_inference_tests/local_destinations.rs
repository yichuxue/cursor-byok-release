use super::upstream_budget::{agent_run, run};
use super::*;
use crate::cursor::services::official_catalog::OfficialCatalog;

fn local_authorization() -> header::HeaderValue {
    crate::local_app::local_cursor_authorization()
        .parse()
        .unwrap()
}

fn local_router(router: Router) -> Router {
    with_authorization(router, local_authorization())
}

fn with_authorization(router: Router, authorization: header::HeaderValue) -> Router {
    router.layer(axum::middleware::map_request(
        move |mut request: Request<Body>| {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, authorization.clone());
            std::future::ready(request)
        },
    ))
}

#[tokio::test]
async fn local_catalog_rpcs_return_configured_models_without_contacting_cursor() {
    let (_directory, store) = temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    let router = local_router(router);
    for path in [
        "/aiserver.v1.AiService/AvailableModels",
        "/agent.v1.AgentService/GetUsableModels",
        "/aiserver.v1.AiService/GetUsableModels",
    ] {
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/proto")
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        assert!(body
            .windows(model.model_hash.len())
            .any(|part| part == model.model_hash.as_bytes()));
        assert_eq!(hits.load(Ordering::SeqCst), 0, "upstream request: {path}");
    }
    assert!(provider.requests().is_empty());
    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn a_different_scope_cannot_append_to_or_replace_an_official_subscription() {
    let (_directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    known_official(&service);
    let other = with_authorization(router.clone(), header::HeaderValue::from_static("fixture"));
    let local = local_router(router.clone());
    let id = "modern";
    let path = "/aiserver.v1.InferenceService/RunInferenceSSE";
    let payload = run("auto");
    append_raw(&router, bidi_append_bytes(id, 0, payload.clone())).await;
    let before = hits.load(Ordering::SeqCst);
    let append = bidi_append_bytes(id, 1, payload);
    for rejected in [&local, &other] {
        assert_eq!(
            append_raw_expect_status(rejected, append.clone()).await,
            StatusCode::BAD_REQUEST
        );
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/proto")
            .body(Body::from(
                agent::BidiRequestId {
                    request_id: id.into(),
                }
                .encode_to_vec(),
            ))
            .unwrap();
        let response = rejected.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(hits.load(Ordering::SeqCst), before);
    }
    append_raw(&router, append).await;
    assert_eq!(hits.load(Ordering::SeqCst), before + 1);
    assert!(provider.requests().is_empty());
    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn local_authorization_rejects_official_starts_without_fetching_the_catalog() {
    let (_directory, store) = temp_store().await;
    store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    let router = local_router(router);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::AUTHORIZATION, local_authorization());
    let token = OfficialCatalog::token_key(&headers);
    let catalog = service.catalog();
    for state in ["cold", "cached"] {
        if state == "cached" {
            known_official(&service);
            let models = catalog.get(OfficialCatalog::token_key(&Default::default()));
            catalog.remember_run_ready(token, models);
            assert!(catalog.is_official_slug(token, "composer-alias"));
        }
        for model in ["auto", "composer-2", "composer-alias"] {
            for (kind, payload) in [("agent", agent_run(model)), ("inference", run(model))] {
                let tlv = poison_prost(payload.clone());
                assert!(pb::RunInferenceClientMessage::decode(tlv.as_slice()).is_err());
                assert!(agent::AgentClientMessage::decode(tlv.as_slice()).is_err());
                let sniffed = upstream_wire::sniff_client_run_start(&tlv).unwrap();
                assert_eq!(sniffed.model_id, model);
                for (wire, frame) in [("proto", payload), ("tlv", tlv)] {
                    let id = format!("{state}-{model}-{kind}-{wire}");
                    let body = bidi_append_bytes(&id, 0, frame);
                    let status = append_raw_expect_status(&router, body).await;
                    assert_eq!(hits.load(Ordering::SeqCst), 0, "upstream request: {id}");
                    assert_eq!(status, StatusCode::BAD_REQUEST, "{id}");
                    assert!(service.route(&id).is_none(), "{id}");
                }
            }
        }
    }
    assert!(provider.requests().is_empty());
    service.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn local_authorization_completes_a_local_turn_without_contacting_cursor() {
    let (_directory, store) = temp_store().await;
    let model = store.create_model(&model_input()).await.unwrap();
    let provider = FakeProvider::default();
    let (upstream, hits, server) = start_mock_upstream().await;
    let (router, service) =
        router_with_upstream(store.clone(), Arc::new(provider.clone()), upstream);
    let router = local_router(router);
    complete_local_loop_turn(&router, &provider, &model.model_hash, "chat").await;
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].model.model_id, model.model_hash);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    service.shutdown().await;
    server.abort();
    store.close().await;
}
