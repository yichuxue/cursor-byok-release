use axum::{
    Json, Router,
    http::{HeaderMap, header::CONTENT_TYPE},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc};

use super::{calls::completed_test, desktop, draft, recorded_calls};
use crate::{ChannelDraft, DiscoveredModel, ModelLimits};

pub(super) async fn provider() -> (String, mpsc::UnboundedReceiver<&'static str>) {
    let (received, requests) = mpsc::unbounded_channel();
    let discovery = received.clone();
    let router = Router::new()
        .route("/v1beta/models", get(move |headers: HeaderMap| async move {
            assert_eq!(headers["x-goog-api-key"], "fixture-only");
            assert!(!headers.contains_key("authorization"));
            discovery.send("catalog").unwrap();
            Json(json!({"models":[
                {"name":"models/gemini-text", "supportedGenerationMethods":["generateContent"],
                 "inputTokenLimit":1048576, "outputTokenLimit":8192},
                {"name":"models/embedding", "supportedGenerationMethods":["embedContent"]}
            ]}))
        }))
        .route("/v1beta/models/gemini-text:streamGenerateContent", post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers["x-goog-api-key"], "fixture-only");
            assert!(!headers.contains_key("authorization"));
            assert!(!body["contents"].as_array().unwrap().is_empty());
            received.send("model").unwrap();
            ([(CONTENT_TYPE, "text/event-stream")], concat!(
                "data: {\"modelVersion\":\"gemini-text-001\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello Gemini\"}]},\"finishReason\":\"STOP\"}],",
                "\"usageMetadata\":{\"promptTokenCount\":7,\"candidatesTokenCount\":3,\"thoughtsTokenCount\":0,\"totalTokenCount\":10}}\n\n"
            ))
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{address}"), requests)
}

#[tokio::test]
async fn gemini_desktop_catalog_and_text_tests_share_native_calls_without_editor_verification() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider().await;
    let input = || ChannelDraft {
        protocol: "gemini".into(),
        api_key: "fixture-only".into(),
        ..draft(&url, "Gemini")
    };
    assert!(runtime.snapshot().await.unwrap().models.is_empty());
    assert!(requests.is_empty());
    let models = runtime.discover_channel(input()).await.unwrap();
    assert_eq!(
        models,
        [DiscoveredModel {
            id: "gemini-text".into(),
            context_window_tokens: None,
            max_input_tokens: Some(1_048_576),
            max_output_tokens: Some(8192),
            image_input: None,
        }]
    );
    assert_eq!(requests.try_recv(), Ok("catalog"));
    assert!(recorded_calls(&runtime).await.is_empty());
    runtime
        .save_channel(input(), models.into_iter().map(|model| model.id).collect())
        .await
        .unwrap();
    let model = runtime.snapshot().await.unwrap().models.remove(0);
    assert_eq!(model.protocol, "gemini");
    assert!(!model.supports_agent);
    assert!(!model.is_default);
    assert_eq!(
        runtime
            .model_limits(&model.id, &model.test_version)
            .await
            .unwrap(),
        ModelLimits::default()
    );
    assert!(recorded_calls(&runtime).await.is_empty());
    assert!(requests.is_empty());
    let receipt = runtime.test_model(&model, false).await.unwrap();
    let metrics = receipt.metrics.as_ref().unwrap();
    assert!(!metrics.tokens_estimated);
    assert_eq!(metrics.output_tokens, "3");
    let call_id = completed_test(receipt);
    assert_eq!(requests.try_recv(), Ok("model"));
    let call = recorded_calls(&runtime).await.remove(0);
    assert!(call.id == call_id);
    assert_eq!(call.protocol, "gemini");
    assert_eq!(call.route, "model_test");
    assert_eq!(call.status, "completed");
    assert_eq!(call.response_model_id.as_deref(), Some("gemini-text-001"));
    assert_eq!((call.input_tokens, call.output_tokens), (7, 3));
    assert_eq!(runtime.call_attempts(call.id).await.unwrap().len(), 1);
    assert!(!runtime.snapshot().await.unwrap().editor_inference_observed);
    let report = runtime.local_diagnostic_report().await.unwrap();
    assert_eq!(report["capabilities"]["gemini"]["text_only"], false);
    assert_eq!(
        report["capabilities"]["gemini"]["image_input_scope"],
        "external_api_inline_user"
    );
    assert_eq!(
        report["capabilities"]["gemini"]["image_model_verified"],
        false
    );
    assert_eq!(report["capabilities"]["gemini"]["cursor_agent"], false);
    assert!(requests.is_empty());
    runtime.shutdown().await;
    let reopened = desktop(&directory).await;
    assert_eq!(reopened.snapshot().await.unwrap().models[0].id, model.id);
    assert_eq!(
        reopened.snapshot().await.unwrap().models[0].protocol,
        "gemini"
    );
    assert!(requests.is_empty());
    reopened.shutdown().await;
}
