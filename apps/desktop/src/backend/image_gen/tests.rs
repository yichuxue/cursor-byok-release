//! Unit and integration tests for local Image Generation (`RunGenerateImage`).

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use prost::Message;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tower::ServiceExt;

use crate::{
    backend::{
        self,
        image_gen::{
            GenerateImageReferenceImage, ImageGenCredentialSource, ImageGenMode, ImageGenPatch,
            ImageGenProtocol, ImageGenSettings, RunGenerateImageRequest, RunGenerateImageResponse,
            config::ImageGenConfig,
            gemini::resolve_gemini_endpoint,
            mime_from_base64_prefix,
            openai::{
                OpenAiImageEndpoint, build_multipart_body, map_aspect_ratio,
                parse_success_response, resolve_openai_endpoint,
            },
            run_generate_image, run_generate_image_response, sniff_image_mime, strip_data_uri,
        },
        proxy::CursorProxy,
    },
    calls::{CallStatus, CallStore, PayloadStorage},
    protocol,
    providers::{ProtocolKind, ProviderStore},
};

const TINY_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
const TINY_JPEG: &[u8] = b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00\x01";

#[derive(Clone, Default)]
struct RecordedHttpRequest {
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

type MockHandler =
    Arc<dyn Fn(RecordedHttpRequest) -> (StatusCode, Vec<(String, String)>, Vec<u8>) + Send + Sync>;

async fn spawn_axum_mock(handler: MockHandler) -> (String, Arc<Mutex<Vec<RecordedHttpRequest>>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let state = (Arc::clone(&recorded), handler);

    let handle_any =
        |State((log, handler)): State<(Arc<Mutex<Vec<RecordedHttpRequest>>>, MockHandler)>,
         req: Request<Body>| async move {
            let path = req
                .uri()
                .path_and_query()
                .map_or_else(|| "/".to_owned(), |pq| pq.as_str().to_owned());
            let headers = req
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .to_str()
                        .ok()
                        .map(|val| (name.as_str().to_owned(), val.to_owned()))
                })
                .collect();
            let body = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec();
            let entry = RecordedHttpRequest {
                path,
                headers,
                body,
            };
            log.lock().await.push(entry.clone());
            let (status, resp_headers, resp_body) = handler(entry);
            let mut builder = Response::builder().status(status);
            for (name, value) in resp_headers {
                builder = builder.header(name, value);
            }
            builder.body(Body::from(resp_body)).unwrap()
        };

    let app = Router::new()
        .route("/{*path}", post(handle_any).get(handle_any))
        .route("/", post(handle_any).get(handle_any))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), recorded)
}

fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

fn test_router(
    settings: Arc<ImageGenSettings>,
    providers: ProviderStore,
    calls: CallStore,
) -> Router {
    Router::new()
        .route(
            "/aiserver.v1.AiService/RunGenerateImage",
            post(run_generate_image),
        )
        .layer(axum::Extension(settings))
        .layer(axum::Extension(providers))
        .layer(axum::Extension(calls))
        .layer(axum::Extension(CursorProxy::default()))
}

async fn invoke_generate_image(
    router: Router,
    req: &RunGenerateImageRequest,
) -> RunGenerateImageResponse {
    let encoded = protocol::encode_message(req).unwrap();
    let response = router
        .oneshot(
            Request::post("/aiserver.v1.AiService/RunGenerateImage")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(encoded))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    RunGenerateImageResponse::decode(body.as_ref()).unwrap()
}

#[test]
fn settings_persist_defaults_masking_and_clearing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("image-gen.json");

    let settings = ImageGenSettings::at(path.clone());
    let initial = settings.snapshot();
    assert_eq!(initial.mode, ImageGenMode::Upstream);
    assert_eq!(initial.protocol, ImageGenProtocol::OpenAiImages);
    assert_eq!(
        initial.credential_source,
        ImageGenCredentialSource::Provider
    );
    assert!(!initial.has_api_key);
    assert_eq!(initial.masked_api_key, "");

    let updated = settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::Gemini,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: Some(" gemini-2.5-flash-image ".to_owned()),
            base_url: Some(" https://generativelanguage.googleapis.com ".to_owned()),
            api_key: Some("AIzaSySecret123456".to_owned()),
        })
        .unwrap();
    assert_eq!(updated.mode, ImageGenMode::Local);
    assert_eq!(updated.protocol, ImageGenProtocol::Gemini);
    assert_eq!(updated.credential_source, ImageGenCredentialSource::Custom);
    assert!(updated.has_api_key);
    assert_eq!(updated.masked_api_key, "AIza...3456");

    // Passing None preserves the existing key.
    let preserved = settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::Gemini,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: None,
            base_url: None,
            api_key: None,
        })
        .unwrap();
    assert!(preserved.has_api_key);
    assert_eq!(preserved.masked_api_key, "AIza...3456");

    // Passing Some("") clears the key.
    let cleared = settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Upstream,
            protocol: ImageGenProtocol::OpenAiImages,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: None,
            base_url: None,
            api_key: Some(String::new()),
        })
        .unwrap();
    assert!(!cleared.has_api_key);
    assert_eq!(cleared.masked_api_key, "");

    // Reopening from disk matches and malformed JSON falls back to defaults.
    let reopened = ImageGenSettings::at(path.clone()).snapshot();
    assert_eq!(reopened, cleared);

    std::fs::write(&path, "{not-valid-json").unwrap();
    let degraded = ImageGenSettings::at(path).snapshot();
    assert_eq!(degraded.mode, ImageGenMode::Upstream);
}

#[test]
fn openai_endpoint_and_aspect_ratio_resolution() {
    assert_eq!(
        resolve_openai_endpoint("https://api.openai.com", OpenAiImageEndpoint::Generations)
            .unwrap(),
        "https://api.openai.com/v1/images/generations"
    );
    assert_eq!(
        resolve_openai_endpoint("https://api.openai.com/v1", OpenAiImageEndpoint::Edits).unwrap(),
        "https://api.openai.com/v1/images/edits"
    );
    assert_eq!(
        resolve_openai_endpoint(
            "https://proxy.example/custom/chat/completions",
            OpenAiImageEndpoint::Generations
        )
        .unwrap(),
        "https://proxy.example/custom/images/generations"
    );
    assert_eq!(
        resolve_openai_endpoint(
            "https://proxy.example/v1/images/generations",
            OpenAiImageEndpoint::Edits
        )
        .unwrap(),
        "https://proxy.example/v1/images/edits"
    );

    assert_eq!(
        map_aspect_ratio("gpt-image-1", Some("16:9")),
        (Some("1536x1024"), None)
    );
    assert_eq!(
        map_aspect_ratio("dall-e-3", Some("9:16")),
        (Some("1024x1792"), None)
    );
    assert_eq!(
        map_aspect_ratio("dall-e-2", Some("16:9")),
        (Some("1024x1024"), None)
    );
    assert_eq!(
        map_aspect_ratio("grok-imagine-image", Some("16:9")),
        (None, Some("16:9"))
    );
    assert_eq!(
        map_aspect_ratio("xai/grok-imagine-image", Some("16:9")),
        (None, Some("16:9"))
    );
    assert_eq!(
        map_aspect_ratio("grok/grok-imagine-image-pro", Some("4:3")),
        (None, Some("4:3"))
    );
}

#[test]
fn gemini_endpoint_resolution_handles_versions_and_proxies() {
    assert_eq!(
        resolve_gemini_endpoint(
            "https://generativelanguage.googleapis.com",
            "gemini-2.5-flash-image"
        )
        .unwrap(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash-image:generateContent"
    );
    assert_eq!(
        resolve_gemini_endpoint(
            "https://proxy.example/gemini/v1beta",
            "models/gemini-3-pro-image-preview"
        )
        .unwrap(),
        "https://proxy.example/gemini/v1beta/models/gemini-3-pro-image-preview:generateContent"
    );
    assert_eq!(
        resolve_gemini_endpoint("https://proxy.example/v1/models", "nano-banana").unwrap(),
        "https://proxy.example/v1/models/nano-banana:generateContent"
    );
    assert_eq!(
        resolve_gemini_endpoint(
            "https://proxy.example/custom:generateContent",
            "gemini-2.5-flash-image"
        )
        .unwrap(),
        "https://proxy.example/custom:generateContent"
    );
}

#[test]
fn multipart_builder_and_mime_sniffing() {
    assert_eq!(sniff_image_mime(TINY_PNG), "image/png");
    assert_eq!(sniff_image_mime(TINY_JPEG), "image/jpeg");
    assert_eq!(sniff_image_mime(b"RIFF\x00\x00\x00\x00WEBP"), "image/webp");
    assert_eq!(sniff_image_mime(b"GIF89a\x01\x00"), "image/gif");

    let jpeg_b64 = BASE64_STANDARD.encode(TINY_JPEG);
    assert_eq!(mime_from_base64_prefix(&jpeg_b64), "image/jpeg");
    assert_eq!(
        strip_data_uri(&format!("data:image/jpeg;base64,{jpeg_b64}")),
        (Some("image/jpeg"), jpeg_b64.as_str())
    );

    let (boundary, body, summary) = build_multipart_body(
        "gpt-image-1",
        "Add a hat",
        Some("1024x1024"),
        None,
        &[
            GenerateImageReferenceImage {
                data: BASE64_STANDARD.encode(TINY_PNG),
                mime_type: "image/png".to_owned(),
            },
            GenerateImageReferenceImage {
                data: format!("data:image/jpeg;base64,{jpeg_b64}"),
                mime_type: String::new(),
            },
        ],
    )
    .unwrap();
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains(&format!("--{boundary}")));
    assert!(text.contains("name=\"image[]\"; filename=\"reference_0.png\""));
    assert!(text.contains("name=\"image[]\"; filename=\"reference_1.jpg\""));
    assert!(!text.contains("response_format"));
    assert_eq!(summary["endpoint"], "images/edits");
}

#[tokio::test]
async fn upstream_mode_forwards_request_to_proxy_without_local_execution() {
    // Point proxy forwarding at a closed local port or mock upstream URL; here
    // Upstream mode tries to forward via CursorProxy and fails cleanly when no
    // upstream URL header is present, proving local handler was bypassed.
    let dir = tempfile::tempdir().unwrap();
    let settings = Arc::new(ImageGenSettings::at(dir.path().join("image-gen.json")));
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));
    let router = test_router(settings, providers, calls.clone());

    let response = router
        .oneshot(
            Request::post("/aiserver.v1.AiService/RunGenerateImage")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    protocol::encode_message(&RunGenerateImageRequest {
                        description: "a red fox".to_owned(),
                        reference_images: Vec::new(),
                        model_id: "claude-4-sonnet".to_owned(),
                        max_mode: false,
                        aspect_ratio: None,
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    // Forwarding without `x-server-upstream-url` triggers proxy error (502),
    // confirming it went through `proxy::forward_request` rather than local execution.
    assert_ne!(response.status(), StatusCode::OK);
    let calls_after_proxy_error = calls.llm_calls(10).await.unwrap();
    assert!(
        calls_after_proxy_error.is_empty(),
        "unexpected LLM calls after the proxy error: {calls_after_proxy_error:?}"
    );
}

#[tokio::test]
async fn openai_b64_generation_records_call_and_omits_response_format_for_gpt_image() {
    let dir = tempfile::tempdir().unwrap();
    let png_b64 = BASE64_STANDARD.encode(TINY_PNG);
    let png_b64_resp = png_b64.clone();
    let (base_url, recorded) = spawn_axum_mock(Arc::new(move |_req| {
        let payload = json!({
            "data": [{ "b64_json": png_b64_resp }],
            "usage": {
                "input_tokens": 12,
                "output_tokens": 250,
                "total_tokens": 262
            }
        });
        (
            StatusCode::OK,
            vec![("content-type".to_owned(), "application/json".to_owned())],
            serde_json::to_vec(&payload).unwrap(),
        )
    }))
    .await;

    let settings = Arc::new(ImageGenSettings::at(dir.path().join("image-gen.json")));
    settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::OpenAiImages,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: Some("gpt-image-1".to_owned()),
            base_url: Some(base_url),
            api_key: Some("sk-openai-test-secret".to_owned()),
        })
        .unwrap();

    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));
    calls
        .set_detailed_logging(PayloadStorage::Detailed)
        .await
        .unwrap();
    let router = test_router(settings, providers, calls.clone());

    let decoded = invoke_generate_image(
        router,
        &RunGenerateImageRequest {
            description: "a glowing lantern".to_owned(),
            reference_images: Vec::new(),
            model_id: "custom:p/m".to_owned(),
            max_mode: false,
            aspect_ratio: Some("16:9".to_owned()),
        },
    )
    .await;

    match decoded.result {
        Some(run_generate_image_response::Result::Success(success)) => {
            assert_eq!(success.image_data, png_b64);
            assert_eq!(success.mime_type, "image/png");
        }
        other => panic!("expected Success, got {other:?}"),
    }

    let reqs = recorded.lock().await;
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/v1/images/generations");
    assert_eq!(
        header_value(&reqs[0].headers, "authorization").as_deref(),
        Some("Bearer sk-openai-test-secret")
    );
    let sent_json: Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(sent_json["model"], "gpt-image-1");
    assert_eq!(sent_json["size"], "1536x1024");
    assert!(sent_json.get("response_format").is_none());

    let logged = calls.llm_calls(10).await.unwrap();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].status, CallStatus::Completed);
    assert_eq!(logged[0].input_tokens, Some(12));
    assert_eq!(logged[0].output_tokens, Some(250));
    let req_detail = calls
        .llm_call_request(&logged[0].call_id)
        .await
        .unwrap()
        .unwrap();
    assert!(req_detail.headers.get("authorization").is_none());
}

async fn spawn_edits_redirect_mock() -> (String, Arc<Mutex<Vec<RecordedHttpRequest>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let download_url = format!("{base_url}/download/redirect");
    let recorded = Arc::new(Mutex::new(Vec::<RecordedHttpRequest>::new()));
    let recorded_clone = Arc::clone(&recorded);
    let app = Router::new()
        .route(
            "/v1/images/edits",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let recorded = Arc::clone(&recorded_clone);
                let download_url = download_url.clone();
                async move {
                    let hdrs = headers
                        .iter()
                        .filter_map(|(k, v)| {
                            v.to_str()
                                .ok()
                                .map(|s| (k.as_str().to_owned(), s.to_owned()))
                        })
                        .collect();
                    recorded.lock().await.push(RecordedHttpRequest {
                        path: "/v1/images/edits".to_owned(),
                        headers: hdrs,
                        body: body.to_vec(),
                    });
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            serde_json::to_vec(&json!({ "data": [{ "url": download_url }] }))
                                .unwrap(),
                        ))
                        .unwrap()
                }
            }),
        )
        .route(
            "/download/redirect",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header("location", "/download/final")
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/download/final",
            get(|| async {
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "image/jpeg")
                    .body(Body::from(TINY_JPEG.to_vec()))
                    .unwrap()
            }),
        );
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (base_url, recorded)
}

#[tokio::test]
async fn openai_url_redirect_download_and_edits_multipart() {
    let dir = tempfile::tempdir().unwrap();
    let (base_url, recorded) = spawn_edits_redirect_mock().await;

    let settings = Arc::new(ImageGenSettings::at(dir.path().join("image-gen.json")));
    settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::OpenAiImages,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: Some("dall-e-3".to_owned()),
            base_url: Some(base_url),
            api_key: Some("sk-edit-key".to_owned()),
        })
        .unwrap();

    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));
    let router = test_router(settings, providers, calls);

    let decoded = invoke_generate_image(
        router,
        &RunGenerateImageRequest {
            description: "make it sunset".to_owned(),
            reference_images: vec![GenerateImageReferenceImage {
                data: BASE64_STANDARD.encode(TINY_PNG),
                mime_type: "image/png".to_owned(),
            }],
            model_id: String::new(),
            max_mode: false,
            aspect_ratio: Some("9:16".to_owned()),
        },
    )
    .await;

    match decoded.result {
        Some(run_generate_image_response::Result::Success(success)) => {
            assert_eq!(success.image_data, BASE64_STANDARD.encode(TINY_JPEG));
            assert_eq!(success.mime_type, "image/jpeg");
        }
        other => panic!("expected Success, got {other:?}"),
    }

    let reqs = recorded.lock().await;
    assert_eq!(reqs.len(), 1);
    let ct = header_value(&reqs[0].headers, "content-type").unwrap();
    assert!(ct.starts_with("multipart/form-data; boundary="));
    let body_lossy = String::from_utf8_lossy(&reqs[0].body);
    assert!(body_lossy.contains("name=\"response_format\"\r\n\r\nb64_json"));
    assert!(body_lossy.contains("name=\"size\"\r\n\r\n1024x1792"));
    assert!(body_lossy.contains("name=\"image\"; filename=\"reference_0.png\""));
}

#[tokio::test]
async fn openai_moderation_error_propagates_status_and_safety_flag() {
    let dir = tempfile::tempdir().unwrap();
    let (base_url, _) = spawn_axum_mock(Arc::new(|_| {
        (
            StatusCode::BAD_REQUEST,
            vec![("content-type".to_owned(), "application/json".to_owned())],
            serde_json::to_vec(&json!({
                "error": {
                    "code": "moderation_blocked",
                    "message": "Your request was rejected by our safety system."
                }
            }))
            .unwrap(),
        )
    }))
    .await;

    let settings = Arc::new(ImageGenSettings::at(dir.path().join("image-gen.json")));
    settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::OpenAiImages,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: None,
            base_url: Some(base_url),
            api_key: Some("sk-key".to_owned()),
        })
        .unwrap();

    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));
    let router = test_router(settings, providers, calls.clone());

    let decoded = invoke_generate_image(
        router,
        &RunGenerateImageRequest {
            description: "blocked prompt".to_owned(),
            reference_images: Vec::new(),
            model_id: String::new(),
            max_mode: false,
            aspect_ratio: None,
        },
    )
    .await;

    match decoded.result {
        Some(run_generate_image_response::Result::Error(err)) => {
            assert_eq!(err.provider_status_code, Some(400));
            assert!(err.content_safety_blocked);
            assert!(err.error.contains("safety system"));
        }
        other => panic!("expected Error, got {other:?}"),
    }

    let logged = calls.llm_calls(10).await.unwrap();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].status, CallStatus::Error);
}

#[tokio::test]
async fn gemini_native_generation_via_reused_provider_and_redacted_logging() {
    let dir = tempfile::tempdir().unwrap();
    let out_b64 = BASE64_STANDARD.encode(TINY_JPEG);
    let out_b64_resp = out_b64.clone();
    let (base_url, recorded) = spawn_axum_mock(Arc::new(move |_| {
        let payload = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "Here is the generated image." },
                        { "inlineData": { "mimeType": "image/jpeg", "data": out_b64_resp } }
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 33,
                "candidatesTokenCount": 1290,
                "totalTokenCount": 1323
            }
        });
        (
            StatusCode::OK,
            vec![("content-type".to_owned(), "application/json".to_owned())],
            serde_json::to_vec(&payload).unwrap(),
        )
    }))
    .await;

    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let (provider_id, _) = providers
        .create_provider(
            "My Gemini Gateway",
            &base_url,
            ProtocolKind::OpenAiChat,
            Some("key-1"),
            Some("AIzaProviderKey9876"),
        )
        .unwrap();

    let settings = Arc::new(ImageGenSettings::at(dir.path().join("image-gen.json")));
    settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::Gemini,
            credential_source: ImageGenCredentialSource::Provider,
            provider_id: Some(provider_id.clone()),
            model: Some("gemini-3-pro-image-preview".to_owned()),
            base_url: None,
            api_key: None,
        })
        .unwrap();

    let calls = CallStore::at(dir.path().join("calls.db"));
    calls
        .set_detailed_logging(PayloadStorage::Detailed)
        .await
        .unwrap();
    let router = test_router(settings, providers, calls.clone());

    let ref_b64 = BASE64_STANDARD.encode(TINY_PNG);
    let decoded = invoke_generate_image(
        router,
        &RunGenerateImageRequest {
            description: "draw a robot cat".to_owned(),
            reference_images: vec![GenerateImageReferenceImage {
                data: ref_b64.clone(),
                mime_type: "image/png".to_owned(),
            }],
            model_id: String::new(),
            max_mode: false,
            aspect_ratio: Some("4:3".to_owned()),
        },
    )
    .await;

    match decoded.result {
        Some(run_generate_image_response::Result::Success(success)) => {
            assert_eq!(success.image_data, out_b64);
            assert_eq!(success.mime_type, "image/jpeg");
        }
        other => panic!("expected Success, got {other:?}"),
    }

    assert_gemini_request_and_call_log(&recorded, &calls, &provider_id, &ref_b64).await;
}

async fn assert_gemini_request_and_call_log(
    recorded: &Arc<Mutex<Vec<RecordedHttpRequest>>>,
    calls: &CallStore,
    provider_id: &str,
    ref_b64: &str,
) {
    let reqs = recorded.lock().await;
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].path,
        "/v1beta/models/gemini-3-pro-image-preview:generateContent"
    );
    assert_eq!(
        header_value(&reqs[0].headers, "x-goog-api-key").as_deref(),
        Some("AIzaProviderKey9876")
    );
    assert_eq!(
        header_value(&reqs[0].headers, "authorization").as_deref(),
        Some("Bearer AIzaProviderKey9876")
    );
    let sent: Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(
        sent["generationConfig"]["responseModalities"],
        json!(["TEXT", "IMAGE"])
    );
    assert_eq!(
        sent["generationConfig"]["imageConfig"]["aspectRatio"],
        "4:3"
    );
    assert_eq!(
        sent["contents"][0]["parts"][1]["inlineData"]["data"],
        ref_b64
    );

    let logged = calls.llm_calls(10).await.unwrap();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0].status, CallStatus::Completed);
    assert_eq!(logged[0].input_tokens, Some(33));
    assert_eq!(logged[0].output_tokens, Some(1290));
    assert_eq!(logged[0].provider_url, format!("custom://{provider_id}"));
    let req_detail = calls
        .llm_call_request(&logged[0].call_id)
        .await
        .unwrap()
        .unwrap();
    assert!(req_detail.headers.get("x-goog-api-key").is_none());
    assert!(req_detail.headers.get("authorization").is_none());
    assert!(
        req_detail.body["contents"][0]["parts"][1]["inlineData"]
            .get("data")
            .is_none()
    );
}

#[tokio::test]
async fn gemini_safety_block_and_missing_provider_errors() {
    let dir = tempfile::tempdir().unwrap();
    let (base_url, _) = spawn_axum_mock(Arc::new(|_| {
        (
            StatusCode::OK,
            vec![("content-type".to_owned(), "application/json".to_owned())],
            serde_json::to_vec(&json!({
                "candidates": [{
                    "finishReason": "IMAGE_SAFETY"
                }]
            }))
            .unwrap(),
        )
    }))
    .await;

    let settings = Arc::new(ImageGenSettings::at(dir.path().join("image-gen.json")));
    settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::Gemini,
            credential_source: ImageGenCredentialSource::Custom,
            provider_id: None,
            model: None,
            base_url: Some(base_url),
            api_key: Some("AIza-test".to_owned()),
        })
        .unwrap();

    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let calls = CallStore::at(dir.path().join("calls.db"));
    let router = test_router(Arc::clone(&settings), providers.clone(), calls.clone());

    let blocked = invoke_generate_image(
        router,
        &RunGenerateImageRequest {
            description: "unsafe prompt".to_owned(),
            reference_images: Vec::new(),
            model_id: String::new(),
            max_mode: false,
            aspect_ratio: None,
        },
    )
    .await;
    match blocked.result {
        Some(run_generate_image_response::Result::Error(err)) => {
            assert!(err.content_safety_blocked);
            assert!(err.error.contains("IMAGE_SAFETY"));
        }
        other => panic!("expected Error, got {other:?}"),
    }

    // Missing provider returns clean RunGenerateImageError.
    settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::OpenAiImages,
            credential_source: ImageGenCredentialSource::Provider,
            provider_id: Some("missing-provider".to_owned()),
            model: None,
            base_url: None,
            api_key: None,
        })
        .unwrap();
    let router = test_router(settings, providers, calls);
    let missing = invoke_generate_image(
        router,
        &RunGenerateImageRequest {
            description: "draw a tree".to_owned(),
            reference_images: Vec::new(),
            model_id: String::new(),
            max_mode: false,
            aspect_ratio: None,
        },
    )
    .await;
    match missing.result {
        Some(run_generate_image_response::Result::Error(err)) => {
            assert!(err.error.contains("missing-provider"));
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn config_default_serializes_cleanly() {
    let raw = serde_json::to_string(&ImageGenConfig::default()).unwrap();
    assert!(raw.contains("\"mode\":\"upstream\""));
    let _ = backend::image_gen::IMAGE_GEN_PATHS;
}

#[tokio::test]
async fn magpie_provider_routes_prefixed_grok_image_model_with_aspect_ratio() {
    let dir = tempfile::tempdir().unwrap();
    let png_b64 = BASE64_STANDARD.encode(TINY_PNG);
    let png_b64_resp = png_b64.clone();
    let (base_url, recorded) = spawn_axum_mock(Arc::new(move |_| {
        let payload = json!({
            "data": [{ "b64_json": png_b64_resp }]
        });
        (
            StatusCode::OK,
            vec![("content-type".to_owned(), "application/json".to_owned())],
            serde_json::to_vec(&payload).unwrap(),
        )
    }))
    .await;

    let magpie_cfg = dir.path().join("magpie-cfg");
    let magpie_cache = dir.path().join("magpie-cache");
    std::fs::create_dir_all(&magpie_cfg).unwrap();
    std::fs::create_dir_all(&magpie_cache).unwrap();
    let port = base_url.rsplit(':').next().unwrap().parse::<u16>().unwrap();
    std::fs::write(
        magpie_cfg.join("gateway.json"),
        format!(r#"{{"addr":"127.0.0.1:{port}"}}"#),
    )
    .unwrap();
    std::fs::write(
        magpie_cache.join("providers-state.json"),
        format!(
            r#"{{"version":"1","providers":{{"providers":[{{"id":"grok","name":"Grok","ready":true,"drawIds":["grok-imagine-image"]}}],"gateway":{{"url":"{base_url}","groups":[]}}}}}}"#
        ),
    )
    .unwrap();

    let providers = ProviderStore::at_with_local_magpie(
        dir.path().join("providers.json"),
        magpie_cfg.to_str().unwrap(),
        magpie_cache.to_str().unwrap(),
    )
    .unwrap();
    providers
        .set_provider_enabled("local-magpie", crate::providers::Toggle::Enabled)
        .await
        .unwrap();

    let settings = Arc::new(ImageGenSettings::at(dir.path().join("image-gen.json")));
    settings
        .update(&ImageGenPatch {
            mode: ImageGenMode::Local,
            protocol: ImageGenProtocol::OpenAiImages,
            credential_source: ImageGenCredentialSource::Provider,
            provider_id: Some("local-magpie".to_owned()),
            model: Some("grok/grok-imagine-image".to_owned()),
            base_url: None,
            api_key: None,
        })
        .unwrap();

    let calls = CallStore::at(dir.path().join("calls.db"));
    let router = test_router(settings, providers, calls);

    let decoded = invoke_generate_image(
        router,
        &RunGenerateImageRequest {
            description: "a cybernetic owl".to_owned(),
            reference_images: Vec::new(),
            model_id: String::new(),
            max_mode: false,
            aspect_ratio: Some("16:9".to_owned()),
        },
    )
    .await;

    match decoded.result {
        Some(run_generate_image_response::Result::Success(success)) => {
            assert_eq!(success.image_data, png_b64);
        }
        other => panic!("expected Success, got {other:?}"),
    }

    let reqs = recorded.lock().await;
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/v1/images/generations");
    assert_eq!(
        header_value(&reqs[0].headers, "authorization").as_deref(),
        Some("Bearer magpie")
    );
    let sent_json: Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(sent_json["model"], "grok/grok-imagine-image");
    assert_eq!(sent_json["aspect_ratio"], "16:9");
    assert!(sent_json.get("size").is_none());
}

#[tokio::test]
async fn openai_parse_success_response_rejects_empty_data_uri_and_falls_back_to_url() {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let (mock_base, recorded) = spawn_axum_mock(Arc::new(|_| {
        (
            StatusCode::OK,
            vec![("content-type".to_owned(), "image/jpeg".to_owned())],
            TINY_JPEG.to_vec(),
        )
    }))
    .await;
    let payload = |item: Value| serde_json::to_vec(&json!({ "data": [item] })).unwrap();
    let png = BASE64_STANDARD.encode(TINY_PNG);
    let jpg = BASE64_STANDARD.encode(TINY_JPEG);
    let uri = format!("data:image/jpeg;base64,{jpg}");
    let empty = "data:image/png;base64,";
    let blank = "data:image/png;base64, \t\n ";

    for (item, want) in [
        (json!({ "url": empty }), "data URI"),
        (json!({ "url": blank }), "data URI"),
        (json!({ "b64_json": empty }), "neither b64_json nor url"),
        (json!({ "b64_json": empty, "url": empty }), "data URI"),
    ] {
        let Err(err) = parse_success_response(&providers, &payload(item)).await else {
            panic!("expected empty payload error");
        };
        assert!(err.message.contains(want), "got {:?}", err.message);
    }
    assert_eq!(recorded.lock().await.len(), 0);

    let Ok(plain) = parse_success_response(&providers, &payload(json!({ "b64_json": png }))).await
    else {
        panic!("expected pure base64 success");
    };
    assert_eq!(plain.image_data, png);
    assert_eq!(plain.mime_type, "image/png");
    assert_eq!(plain.summary["source"], "b64_json");

    let fallback_url = format!("{mock_base}/img.jpg");
    for (item, source) in [
        (json!({ "b64_json": uri }), "b64_json"),
        (json!({ "url": uri }), "data_uri"),
        (json!({ "b64_json": blank, "url": uri }), "data_uri"),
        (json!({ "b64_json": " \t ", "url": uri }), "data_uri"),
        (json!({ "b64_json": empty, "url": fallback_url }), "url"),
    ] {
        let Ok(image) = parse_success_response(&providers, &payload(item)).await else {
            panic!("expected image success for source {source}");
        };
        assert_eq!(image.image_data, jpg);
        assert_eq!(image.mime_type, "image/jpeg");
        assert_eq!(image.summary["source"], source);
    }
    assert_eq!(recorded.lock().await.len(), 1);
}
