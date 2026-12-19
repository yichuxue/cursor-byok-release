use axum::{body::to_bytes, routing::post, Router};

use super::*;
use crate::{
    cursor::services::official_catalog::OfficialCatalog, network::NetworkClients, store::Store,
};

const AVAILABLE: &str = "/aiserver.v1.AiService/AvailableModels";

fn catalog_bytes(name: &str) -> Vec<u8> {
    AvailableModelsAddition {
        models: vec![AvailableModel {
            name: name.into(),
            ..Default::default()
        }],
        ..Default::default()
    }
    .encode_to_vec()
}

async fn upstream(body: Bytes) -> Response<Body> {
    let (status, payload) = match body.as_ref() {
        [0x50, 1] => (StatusCode::OK, catalog_bytes("user")),
        [0x50, 3] => (StatusCode::SERVICE_UNAVAILABLE, b"busy".to_vec()),
        _ => (StatusCode::OK, catalog_bytes("other")),
    };
    Response::builder()
        .status(status)
        .header("x-seen-body", hex::encode(body))
        .body(Body::from(payload))
        .unwrap()
}

#[tokio::test]
async fn non_user_catalogs_neither_consume_nor_replace_the_user_catalog() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("catalog.db").display()
    ))
    .await
    .unwrap();
    let local = serde_json::from_value(serde_json::json!({
        "type": "gemini", "display_name": "Local", "base_url": "https://example.invalid",
        "api_key": "fixture", "tooltip_data": "Text", "model_id": "local"
    }))
    .unwrap();
    let model = store.create_model(&local).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = CursorProxy::with_upstream(
        NetworkClients::new(store.clone()),
        format!("http://{}", listener.local_addr().unwrap()),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route(AVAILABLE, post(upstream)))
            .await
            .unwrap()
    });
    let catalog = OfficialCatalog::new();
    let query = |body: Vec<u8>| {
        available_models(
            State(store.clone()),
            Extension(proxy.clone()),
            Extension(catalog.clone()),
            Request::post(AVAILABLE).body(Body::from(body)).unwrap(),
        )
    };
    let response = query(vec![0x50, 1]).await.unwrap();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    let merged = AvailableModelsAddition::decode(body).unwrap();
    assert_eq!(merged.models.len(), 2);
    assert_eq!(merged.models[1].name, model.model_hash);
    for body in [
        vec![0x50, 2],
        vec![0x50, 3],
        vec![0x50, 4],
        vec![0x48, 1],
        vec![0x6a, 0],
        vec![0, 0, 0, 0, 2, 0x50, 3],
    ] {
        let response = query(body.clone()).await.unwrap();
        let (status, expected) = if body == [0x50, 3] {
            (StatusCode::SERVICE_UNAVAILABLE, b"busy".to_vec())
        } else {
            (StatusCode::OK, catalog_bytes("other"))
        };
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()["x-seen-body"], hex::encode(&body));
        assert_eq!(
            to_bytes(response.into_body(), 65536).await.unwrap(),
            expected
        );
        assert!(catalog.is_official_slug([0; 32], "user"));
        assert!(!catalog.is_official_slug([0; 32], "other"));
        assert_eq!(
            catalog.cached_available_models_payload([0; 32]).unwrap(),
            catalog_bytes("user")
        );
    }
    server.abort();
    store.close().await;
}
