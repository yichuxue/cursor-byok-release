use std::{sync::Arc, time::Duration};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::json;
use tokio::sync::{Barrier, Mutex};

use super::DiscoveredModel;
use crate::{
    app::DesktopGateway,
    control::{ControlService, ModelDiscoveryInput},
    model::{ChannelInput, ChannelSummary, ModelType, ProviderType, OPENAI_CHAT_ENDPOINT},
    Error,
};

mod declarations;
mod grants;

fn ids(models: &[DiscoveredModel]) -> Vec<&str> {
    models.iter().map(|model| model.id.as_str()).collect()
}

async fn gemini_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    custom_headers: &serde_json::Value,
) -> crate::Result<Vec<DiscoveredModel>> {
    super::fetch(
        client,
        ProviderType::Gemini,
        base_url,
        api_key,
        custom_headers,
        None,
    )
    .await
}

type Received = Arc<Mutex<Vec<(Uri, HeaderMap)>>>;

#[derive(Clone)]
struct Pages {
    received: Received,
    responses: Arc<Mutex<Vec<Response>>>,
    first_response_gate: Option<Arc<Barrier>>,
}

async fn page(State(pages): State<Pages>, uri: Uri, headers: HeaderMap) -> Response {
    let first = {
        let mut received = pages.received.lock().await;
        received.push((uri, headers));
        received.len() == 1
    };
    if let Some(gate) = pages.first_response_gate.filter(|_| first) {
        gate.wait().await;
        gate.wait().await;
    }
    let mut responses = pages.responses.lock().await;
    if responses.is_empty() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    responses.remove(0)
}

async fn upstream(responses: Vec<Response>) -> (String, Received, tokio::task::JoinHandle<()>) {
    gated_upstream(responses, None).await
}

async fn gated_upstream(
    responses: Vec<Response>,
    first_response_gate: Option<Arc<Barrier>>,
) -> (String, Received, tokio::task::JoinHandle<()>) {
    let received = Received::default();
    let router = Router::new().fallback(get(page)).with_state(Pages {
        received: received.clone(),
        responses: Arc::new(Mutex::new(responses)),
        first_response_gate,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/models-proxy/v1beta",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, received, task)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn discovery_paginates_on_the_configured_origin_and_uses_the_draft_key() {
    let key = "contract-draft-key";
    let (base, received, task) = upstream(vec![
        Json(json!({"models":[
            {"name":"models/gemini-b","supportedGenerationMethods":["generateContent","countTokens"]},
            {"name":"models/embedding","supportedGenerationMethods":["embedContent"]},
            {"name":"gemini-missing-prefix","supportedGenerationMethods":["generateContent"]},
            {"name":"models/","supportedGenerationMethods":["generateContent"]},
            {"name":"models/control\nname","supportedGenerationMethods":["generateContent"]},
            {"name":format!("models/{key}"),"supportedGenerationMethods":["generateContent"]}
        ],"nextPageToken":"opaque /+?=&"})).into_response(),
        Json(json!({"models":[
            {"name":"models/gemini-a","supportedGenerationMethods":["generateContent"]},
            {"name":"models/gemini-b","supportedGenerationMethods":["generateContent"]}
        ]})).into_response(),
    ]).await;
    let models = gemini_models(
        &client(),
        &base,
        key,
        &json!({"X-Goog-Api-Key":"wrong-key", "x-draft":"fresh", "Authorization":"unused",
            "api-key":"unused", "x-api-key":"unused", "Cookie":"unused"}),
    )
    .await
    .unwrap();
    assert_eq!(ids(&models), ["gemini-a", "gemini-b"]);
    let received = received.lock().await;
    assert_eq!(received.len(), 2);
    for (index, (uri, headers)) in received.iter().enumerate() {
        assert_eq!(uri.path(), "/models-proxy/v1beta/models");
        assert_eq!(headers.get_all("x-goog-api-key").iter().count(), 1);
        assert_eq!(headers["x-goog-api-key"], key);
        assert_eq!(headers["x-draft"], "fresh");
        assert!(!headers.contains_key("authorization"));
        assert!(!headers.contains_key("x-api-key"));
        assert!(!headers.contains_key("api-key"));
        assert!(!headers.contains_key("cookie"));
        let url = url::Url::parse(&format!("http://local{uri}")).unwrap();
        let query = url
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            query.get("pageSize").map(|value| value.as_ref()),
            Some("1000")
        );
        assert_eq!(
            query.get("pageToken").map(|value| value.as_ref()),
            (index == 1).then_some("opaque /+?=&")
        );
    }
    task.abort();
}

#[tokio::test]
async fn discovery_removes_only_the_stream_transport_query_from_a_full_endpoint() {
    for endpoint in [
        "gemini-test:generateContent",
        "gemini-test:streamGenerateContent",
        "gemini-test:streamGenerateContent?alt=sse",
    ] {
        let (base, received, task) =
            upstream(vec![Json(json!({"models":[{"name":"models/gemini-test",
                "supportedGenerationMethods":["generateContent"]}]}))
            .into_response()])
            .await;
        let models = gemini_models(
            &client(),
            &format!("{base}/models/{endpoint}"),
            "contract-key",
            &json!({}),
        )
        .await
        .unwrap();
        assert_eq!(ids(&models), ["gemini-test"]);
        let received = received.lock().await;
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].0.path(), "/models-proxy/v1beta/models");
        assert_eq!(received[0].0.query(), Some("pageSize=1000"));
        assert_eq!(received[0].1["x-goog-api-key"], "contract-key");
        task.abort();
    }
}

#[tokio::test]
async fn discovery_rejects_repeated_invalid_and_unbounded_pages() {
    for (pages, expected_requests) in [
        (
            vec![
                json!({"models":[],"nextPageToken":"repeat"}),
                json!({"models":[],"nextPageToken":"repeat"}),
            ],
            2,
        ),
        (vec![json!({"models":[],"nextPageToken":true})], 1),
        (vec![json!({"models":[],"nextPageToken":"contract-key"})], 1),
        (
            vec![json!({"models":[],"nextPageToken":"echo-contract-key"})],
            1,
        ),
        (
            vec![json!({"models":[],"nextPageToken":"a".repeat(4097)})],
            1,
        ),
        (vec![json!({"error":{"message":"unavailable"}})], 1),
        (vec![json!({"models":"invalid"})], 1),
        (
            vec![json!({"models":[],"padding":"x".repeat(2 * 1024 * 1024)})],
            1,
        ),
        (
            vec![
                json!({"models":(0..10_001).map(|index| json!({"name":format!("models/gemini-{index}"),"supportedGenerationMethods":["generateContent"]})).collect::<Vec<_>>()}),
            ],
            1,
        ),
    ] {
        let (base, received, task) = upstream(
            pages
                .into_iter()
                .map(|page| Json(page).into_response())
                .collect(),
        )
        .await;
        assert!(gemini_models(&client(), &base, "contract-key", &json!({}))
            .await
            .is_err());
        assert_eq!(received.lock().await.len(), expected_requests);
        task.abort();
    }
}

#[tokio::test]
async fn discovery_treats_next_page_tokens_as_opaque_data() {
    let token = "http://unrelated.invalid/leak?credential=value";
    let (base, received, task) = upstream(vec![
        Json(json!({"models":[],"nextPageToken":token})).into_response(),
        Json(json!({"models":[]})).into_response(),
    ])
    .await;
    assert!(gemini_models(&client(), &base, "contract-key", &json!({}))
        .await
        .unwrap()
        .is_empty());
    let received = received.lock().await;
    assert_eq!(received.len(), 2);
    assert_eq!(received[1].0.path(), "/models-proxy/v1beta/models");
    let url = url::Url::parse(&format!("http://local{}", received[1].0)).unwrap();
    assert_eq!(
        url.query_pairs()
            .find(|(name, _)| name == "pageToken")
            .unwrap()
            .1,
        token
    );
    task.abort();
}

#[tokio::test]
async fn discovery_limits_pages_and_never_exposes_error_bodies() {
    let pages = (0..100)
        .map(|index| Json(json!({"models":[],"nextPageToken":index.to_string()})).into_response())
        .collect();
    let (base, received, task) = upstream(pages).await;
    assert!(gemini_models(&client(), &base, "contract-key", &json!({}))
        .await
        .is_err());
    assert_eq!(received.lock().await.len(), 100);
    task.abort();
    let body = "upstream reflected a private value";
    let (base, received, task) =
        upstream(vec![(StatusCode::UNAUTHORIZED, body).into_response()]).await;
    let error = gemini_models(&client(), &base, "contract-key", &json!({}))
        .await
        .unwrap_err();
    assert!(!error.to_string().contains(body));
    assert_eq!(received.lock().await.len(), 1);
    task.abort();
}

async fn discover(model_type: ModelType, base_url: String) -> crate::Result<Vec<String>> {
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let result = desktop
        .control()
        .discover_models(&ModelDiscoveryInput {
            model_type,
            base_url,
            api_key: "draft-fixture".into(),
            custom_headers_enabled: true,
            custom_headers: json!({"x-draft": "fixture-header"}),
        })
        .await;
    desktop.close().await;
    result.map(|result| result.models)
}

async fn gateway(directory: &tempfile::TempDir) -> DesktopGateway {
    DesktopGateway::open(directory.path(), "test".into(), Default::default())
        .await
        .unwrap()
}

async fn saved_source(
    control: &ControlService,
    draft: &ModelDiscoveryInput,
    name: &str,
    key: &str,
) -> ChannelSummary {
    control
        .save_channel(
            ChannelInput {
                id: None,
                name: name.into(),
                protocol: draft.model_type.provider_type(OPENAI_CHAT_ENDPOINT),
                base_url: draft.base_url.clone(),
                use_full_url: false,
                api_key: key.into(),
            },
            &["same-model".into()],
        )
        .await
        .unwrap();
    channel_snapshot(control, name).await
}

async fn channel_snapshot(control: &ControlService, name: &str) -> ChannelSummary {
    let (channels, _) = control.channel_catalog().await.unwrap();
    channels.into_iter().find(|item| item.name == name).unwrap()
}

async fn discover_saved(
    control: &ControlService,
    draft: &ModelDiscoveryInput,
    channel: &ChannelSummary,
) -> crate::Result<Vec<String>> {
    let source = draft
        .api_key
        .is_empty()
        .then_some(channel.models[0].id.as_str());
    let result = control
        .discover_model_draft(draft, source, Some(channel))
        .await?;
    Ok(result.models)
}

fn saved_draft(base: &str) -> ModelDiscoveryInput {
    ModelDiscoveryInput {
        model_type: ModelType::OpenAi,
        base_url: base.into(),
        api_key: String::new(),
        custom_headers_enabled: true,
        custom_headers: json!({"x-draft": "fresh"}),
    }
}

#[tokio::test]
async fn standalone_model_discovery_does_not_need_a_channel_snapshot() {
    let (base, received, task) =
        upstream(vec![Json(json!({"data":["standalone"]})).into_response()]).await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let control = desktop.control();
    let key = uuid::Uuid::new_v4().to_string();
    let input = serde_json::from_value(json!({
        "display_name": "Standalone", "type": "openai", "model_id": "standalone",
        "base_url": base, "api_key": key, "openai_endpoint": OPENAI_CHAT_ENDPOINT,
        "tooltip_data": "fixture"
    }))
    .unwrap();
    let models = control.create_models(&[input]).await.unwrap();
    assert!(models[0].channel_id.is_none());
    let draft = saved_draft(&base);
    let result = control
        .discover_model_draft(&draft, Some(&models[0].model_hash), None)
        .await
        .unwrap();
    assert_eq!(result.models, ["standalone"]);
    desktop.close().await;
    let received = received.lock().await;
    assert_eq!(received.len(), 1);
    assert!(received[0].1["authorization"] == format!("Bearer {key}"));
    task.abort();
}

#[tokio::test]
async fn control_discovery_uses_only_the_explicit_saved_source_and_current_draft() {
    let key = uuid::Uuid::new_v4().to_string();
    let other_key = uuid::Uuid::new_v4().to_string();
    let (base, received, task) = upstream(vec![
        Json(json!({"data":["available", {"id":key}]})).into_response(),
        Json(json!({"data":["other-model"]})).into_response(),
        (StatusCode::UNAUTHORIZED, Json(json!({"error":key}))).into_response(),
    ])
    .await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let control = desktop.control();
    let draft = saved_draft(&base);
    let other = saved_source(control, &draft, "other", &other_key).await;
    let source = saved_source(control, &draft, "chosen", &key).await;
    let hash = &source.models[0].id;
    for snapshot in [None, Some(&other)] {
        assert!(control
            .discover_model_draft(&draft, Some(hash), snapshot)
            .await
            .is_err());
    }
    assert!(received.lock().await.is_empty());
    let result = discover_saved(control, &draft, &source).await.unwrap();
    assert!(result == ["available"]);
    assert!(draft.api_key.is_empty());
    assert_eq!(received.lock().await.len(), 1);
    let result = discover_saved(control, &draft, &other).await.unwrap();
    assert_eq!(result, ["other-model"]);

    let error = discover_saved(control, &draft, &source).await.unwrap_err();
    assert!(error.to_string().contains("401"));
    assert!(!format!("{error} {error:?}").contains(&key));
    desktop.close().await;
    let received = received.lock().await;
    assert_eq!(received.len(), 3);
    for ((uri, headers), expected) in received.iter().zip([&key, &other_key, &key]) {
        assert_eq!(uri, "/models-proxy/v1beta/v1/models");
        assert_eq!(headers["x-draft"], "fresh");
        assert_eq!(headers.get_all("authorization").iter().count(), 1);
        assert!(headers["authorization"] == format!("Bearer {expected}"));
    }
    task.abort();
}

#[tokio::test]
async fn control_discovery_rejects_conflicting_changed_and_disabled_sources_before_sending() {
    let (base, received, task) = upstream(vec![]).await;
    let (other, redirected, other_task) = upstream(vec![]).await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let control = desktop.control();
    let key = uuid::Uuid::new_v4().to_string();
    let draft = saved_draft(&base);
    let channel = saved_source(control, &draft, "chosen", &key).await;
    let source = &channel.models[0].id;
    saved_source(control, &draft, "other", &uuid::Uuid::new_v4().to_string()).await;
    let fresh = uuid::Uuid::new_v4().to_string();
    for changed in [
        saved_draft(&other),
        saved_draft(&format!("{base}/another-service")),
        ModelDiscoveryInput {
            model_type: ModelType::Anthropic,
            ..draft.clone()
        },
        ModelDiscoveryInput {
            api_key: fresh.clone(),
            ..draft.clone()
        },
    ] {
        let error = control
            .discover_model_draft(&changed, Some(source), Some(&channel))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Config(_)));
        let message = format!("{error} {error:?}");
        assert!(!message.contains(&key));
        assert!(!message.contains(&fresh));
    }
    assert_eq!(
        control
            .set_channel_models_enabled(std::slice::from_ref(source), false)
            .await
            .unwrap(),
        1
    );
    for revoked in ["missing", source.as_str()] {
        assert!(control
            .discover_model_draft(&draft, Some(revoked), Some(&channel))
            .await
            .is_err());
    }
    desktop.close().await;
    assert!(received.lock().await.is_empty());
    assert!(redirected.lock().await.is_empty());
    task.abort();
    other_task.abort();
}

#[tokio::test]
async fn control_discovery_cannot_send_when_credentials_are_unavailable() {
    let (base, received, task) = upstream(vec![]).await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let key = uuid::Uuid::new_v4().to_string();
    let draft = saved_draft(&base);
    let channel = saved_source(desktop.control(), &draft, "chosen", &key).await;
    desktop.close().await;

    let reopened = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        crate::store::Credentials::unavailable(),
    )
    .await
    .unwrap();
    let control = reopened.control();
    let models = control.models().await.unwrap();
    assert_eq!(models[0].model_hash, channel.models[0].id);
    let error = discover_saved(control, &draft, &channel).await.unwrap_err();
    assert!(matches!(error, Error::CredentialsUnavailable));
    let message = format!("{error} {error:?}");
    assert!(!message.contains(&key));
    assert!(!message.contains(&models[0].credential_ref));
    reopened.close().await;
    assert!(received.lock().await.is_empty());
    task.abort();
}

async fn disable_then_reenable(control: &ControlService, sources: &[String]) {
    for enabled in [false, true] {
        let changed = control
            .set_channel_models_enabled(sources, enabled)
            .await
            .unwrap();
        assert_eq!(changed, 1);
    }
}

#[tokio::test]
async fn control_discovery_revoked_after_key_lookup_cannot_start_the_first_request() {
    let (base, received, task) = upstream(vec![]).await;
    let directory = tempfile::tempdir().unwrap();
    let desktop = gateway(&directory).await;
    let control = desktop.control();
    let draft = saved_draft(&base);
    let channel = saved_source(control, &draft, "chosen", &uuid::Uuid::new_v4().to_string()).await;
    let source = &channel.models[0].id;
    let binding = control.store.model_binding(source).await.unwrap().unwrap();
    let key = control.store.model_api_key(&binding).await.unwrap();
    disable_then_reenable(control, std::slice::from_ref(source)).await;
    let result = super::fetch(
        &client(),
        ProviderType::OpenAiResponses,
        &base,
        &key,
        &draft.custom_headers,
        Some(super::SavedSource::Model(&control.store, &binding)),
    )
    .await;
    assert!(matches!(result, Err(Error::ModelRevoked)));
    desktop.close().await;
    assert!(received.lock().await.is_empty());
    task.abort();
}

#[tokio::test]
async fn control_discovery_revocation_during_network_wait_stops_fallback_and_pagination() {
    for (model_type, first) in [
        (ModelType::OpenAi, StatusCode::NOT_FOUND.into_response()),
        (
            ModelType::Anthropic,
            Json(json!({"data":["first"],"has_more":true,"last_id":"next"})).into_response(),
        ),
        (
            ModelType::Gemini,
            Json(json!({"models":[],"nextPageToken":"next"})).into_response(),
        ),
    ] {
        let gate = Arc::new(Barrier::new(2));
        let last = Json(json!({"data":["fresh"],"models":[{
            "name":"models/fresh","supportedGenerationMethods":["generateContent"]
        }]}))
        .into_response();
        let (base, received, task) = gated_upstream(vec![first, last], Some(gate.clone())).await;
        let directory = tempfile::tempdir().unwrap();
        let desktop = gateway(&directory).await;
        let control = desktop.control();
        let draft = ModelDiscoveryInput {
            model_type,
            ..saved_draft(&base)
        };
        let key = uuid::Uuid::new_v4().to_string();
        let channel = saved_source(control, &draft, "chosen", &key).await;
        let source = &channel.models[0].id;
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(discover_saved(control, &draft, &channel), async {
                gate.wait().await;
                disable_then_reenable(control, std::slice::from_ref(source)).await;
                gate.wait().await;
            })
        })
        .await
        .expect("waiting for HTTP must not block revocation");
        assert!(matches!(result, Err(Error::ModelRevoked)));
        assert!(discover_saved(control, &draft, &channel).await.is_err());
        assert_eq!(received.lock().await.len(), 1);
        let refreshed = channel_snapshot(control, "chosen").await;
        let fresh = discover_saved(control, &draft, &refreshed).await.unwrap();
        assert_eq!(fresh, ["fresh"]);
        desktop.close().await;
        let received = received.lock().await;
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].0, received[1].0);
        task.abort();
    }
}

#[tokio::test]
async fn control_discovery_never_follows_redirects_with_the_configured_key() {
    for model_type in [ModelType::Gemini, ModelType::OpenAi, ModelType::Anthropic] {
        let (base, received, task) = upstream(vec![
            (StatusCode::FOUND, [("location", "/unexpected")]).into_response(),
            Json(json!({"models":[], "data":[]})).into_response(),
        ])
        .await;
        assert!(discover(model_type, base).await.is_err());
        let received = received.lock().await;
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].1["x-draft"], "fixture-header");
        assert_eq!(
            received[0].0.path(),
            match model_type {
                ModelType::Gemini => "/models-proxy/v1beta/models",
                _ => "/models-proxy/v1beta/v1/models",
            }
        );
        task.abort();
    }
}

#[tokio::test]
async fn control_discovery_never_echoes_error_bodies_or_retries_authentication() {
    for model_type in [ModelType::OpenAi, ModelType::Anthropic] {
        let rejected = || {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":"draft-fixture"})),
            )
                .into_response()
        };
        let (base, received, task) = upstream(vec![rejected(), rejected()]).await;
        let error = discover(model_type, base).await.unwrap_err();
        assert!(error.to_string().contains("401"));
        assert!(!error.to_string().contains("draft-fixture"));
        assert_eq!(received.lock().await.len(), 1);
        task.abort();
    }
}

#[tokio::test]
async fn discovery_uses_the_same_prefix_and_auth_for_an_unversioned_directory() {
    for protocol in [
        ProviderType::OpenAiChat,
        ProviderType::OpenAiResponses,
        ProviderType::Anthropic,
    ] {
        let (base, received, task) = upstream(vec![
            StatusCode::NOT_FOUND.into_response(),
            Json(
                json!({"data":["standard", {"id":"stable"}, {"name":"stable"},
                {"id":"draft-fixture"}, "\n", " ", "x".repeat(513)]}),
            )
            .into_response(),
        ])
        .await;
        let (name, expected) = match protocol {
            ProviderType::Anthropic => ("x-api-key", "draft-fixture"),
            _ => ("authorization", "Bearer draft-fixture"),
        };
        let models = super::fetch(
            &client(),
            protocol,
            &base,
            "draft-fixture",
            &json!({(name): "older"}),
            None,
        )
        .await
        .unwrap();
        assert_eq!(ids(&models), ["stable", "standard"]);
        let received = received.lock().await;
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].0.path(), "/models-proxy/v1beta/v1/models");
        assert_eq!(received[1].0.path(), "/models-proxy/v1beta/models");
        for (_, headers) in received.iter() {
            assert_eq!(headers.get_all(name).iter().count(), 1);
            assert_eq!(headers[name], expected);
        }
        task.abort();
    }
}

#[tokio::test]
async fn anthropic_discovery_keeps_the_original_endpoint_and_rejects_partial_catalogs() {
    let cursor = "opaque ?&+/=cursor";
    for (second, expected) in [
        (
            Json(json!({"data":[{"id":"two"}, "one"], "has_more":false})).into_response(),
            Some(["one", "two"]),
        ),
        (
            Json(json!({"data":[], "has_more":true, "last_id":cursor})).into_response(),
            None,
        ),
        (
            Json(json!({"data":[], "has_more":true})).into_response(),
            None,
        ),
        (
            Json(json!({"data":[], "has_more":true, "last_id":"draft-fixture"})).into_response(),
            None,
        ),
        (
            Json(json!({"data":[], "has_more":"true"})).into_response(),
            None,
        ),
        (StatusCode::NOT_FOUND.into_response(), None),
    ] {
        let (base, received, task) = upstream(vec![
            Json(json!({"data":[{"id":"one"}], "has_more":true,"last_id":cursor})).into_response(),
            second,
            Json(json!({"data":["unexpected"]})).into_response(),
        ])
        .await;
        let result = super::fetch(
            &client(),
            ProviderType::Anthropic,
            &base,
            "draft-fixture",
            &json!({}),
            None,
        )
        .await;
        assert_eq!(result.as_deref().ok().map(ids), expected.map(Vec::from));
        let received = received.lock().await;
        assert_eq!(received.len(), 2);
        for (index, (uri, headers)) in received.iter().enumerate() {
            assert_eq!(uri.path(), "/models-proxy/v1beta/v1/models");
            assert_eq!(headers["anthropic-version"], "2023-06-01");
            let url = url::Url::parse(&format!("http://local{uri}")).unwrap();
            let query = url
                .query_pairs()
                .collect::<std::collections::BTreeMap<_, _>>();
            assert_eq!(query["limit"], "100");
            assert_eq!(
                query.get("after_id").map(|value| value.as_ref()),
                (index == 1).then_some(cursor)
            );
        }
        task.abort();
    }
}

#[tokio::test]
async fn discovery_rejects_malformed_and_oversized_directories_without_another_request() {
    for protocol in [ProviderType::OpenAiChat, ProviderType::Anthropic] {
        for body in [
            json!({"error":"fixture"}),
            json!({"data":{}}),
            json!({"data":[], "padding":"x".repeat(2 * 1024 * 1024)}),
        ] {
            let (base, received, task) = upstream(vec![Json(body).into_response()]).await;
            let result = super::fetch(
                &client(),
                protocol,
                &base,
                "draft-fixture",
                &json!({}),
                None,
            )
            .await;
            assert!(result.is_err());
            assert_eq!(received.lock().await.len(), 1);
            task.abort();
        }
    }
}

#[tokio::test]
async fn invalid_discovery_urls_are_rejected_before_sending() {
    let (base, received, task) = upstream(vec![]).await;
    let with_credentials = base.replacen("http://", "http://user:contract-value@", 1);
    for url in [
        with_credentials,
        format!("{base}?key=contract-value"),
        format!("{base}#fragment"),
        format!("{base}?alt=sse"),
        format!("{base}/models/gemini-test:generateContent?alt=sse"),
        format!("{base}/models/gemini-test:streamGenerateContent?alt=sse&key=contract-key"),
        format!("{base}/models/gemini-test:streamGenerateContent?alt=sse&alt=sse"),
    ] {
        assert!(gemini_models(&client(), &url, "contract-key", &json!({}))
            .await
            .is_err());
    }
    assert!(received.lock().await.is_empty());
    task.abort();
}
