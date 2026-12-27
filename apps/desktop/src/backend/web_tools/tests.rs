//! Unit and integration tests for local Web Search & Web Fetch.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    routing::post,
};
use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

use crate::{
    backend::{
        self,
        proxy::CursorProxy,
        web_tools::{
            RunWebFetchRequest, RunWebFetchResponse, RunWebSearchRequest, RunWebSearchResponse,
            WebToolsRuntime,
            config::{
                FetchProviderKind, GrokSearchProtocol, SearchProviderConfig, SearchProviderKind,
                SearchProviderPatch, WebToolMode, WebToolsPatch, WebToolsSettings,
            },
            extract_markdown_links,
            fetch::{HostPolicy, fetch_andi, fetch_builtin_inner, validate_public_url},
            grok::{GrokSearchParams, resolve_grok_endpoint, search_grok},
            html::{html_to_markdown, parse_duckduckgo_html},
            run_web_fetch, run_web_search,
            search::search_andi,
        },
    },
    calls::CallStore,
    protocol,
    providers::{AddModelInput, CallIdPolicy, ProtocolKind, ProviderStore},
};

async fn spawn_http_mock(
    status_line: &'static str,
    content_type: &'static str,
    body: &'static str,
) -> (String, tokio::sync::oneshot::Receiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0_u8; 8192];
        let read = socket.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..read]).into_owned();
        let _ = tx.send(req);
        let resp = format!(
            "HTTP/1.1 {status_line}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(resp.as_bytes()).await.unwrap();
    });
    (format!("http://{addr}"), rx)
}

#[test]
fn html_to_markdown_strips_chrome_and_preserves_structure() {
    let html = r#"
    <!doctype html>
    <html>
      <head><title>Ignored</title><style>.x{}</style><script>alert(1)</script></head>
      <body>
        <nav><a href="/home">Home</a></nav>
        <main>
          <h1>Guide &amp; Docs</h1>
          <p>Read <a href="/docs/start">Getting Started</a> for <strong>fast</strong> setup.</p>
          <ul><li>First</li><li>Second</li></ul>
          <pre><code>let x = 1;</code></pre>
        </main>
        <footer>Copyright</footer>
      </body>
    </html>"#;
    let md = html_to_markdown(html, "https://example.com/blog/post");
    assert!(md.contains("# Guide & Docs"), "md={md}");
    assert!(
        md.contains("[Getting Started](https://example.com/docs/start)"),
        "md={md}"
    );
    assert!(md.contains("**fast**"), "md={md}");
    assert!(md.contains("- First"), "md={md}");
    assert!(md.contains("```\nlet x = 1;\n```"), "md={md}");
    assert!(!md.contains("Home"), "nav must be stripped: {md}");
    assert!(!md.contains("Copyright"), "footer must be stripped: {md}");
    assert!(!md.contains("alert(1)"), "script must be stripped: {md}");
}

#[test]
fn parses_duckduckgo_html_and_decodes_uddg_urls() {
    let html = r#"
    <div class="result">
      <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2Flearn&amp;rut=1">Learn &amp; Rust</a>
      <a class="result__snippet">Official Rust learning resources.</a>
    </div>"#;
    let refs = parse_duckduckgo_html(html, 5);
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].title, "Learn & Rust");
    assert_eq!(refs[0].url, "https://rust-lang.org/learn");
    assert_eq!(refs[0].chunk, "Official Rust learning resources.");
}

#[test]
fn validate_public_url_blocks_localhost_and_private_ips() {
    for blocked in [
        "http://localhost:3000/api",
        "http://sub.localhost/x",
        "http://127.0.0.1:8080/",
        "http://[::1]/",
        "http://10.0.0.5/secret",
        "http://172.16.0.1/",
        "http://192.168.1.1/",
        "http://169.254.169.254/latest/meta-data",
        "file:///etc/passwd",
    ] {
        assert!(
            validate_public_url(blocked).is_err(),
            "{blocked} must be rejected"
        );
    }
    let clean = validate_public_url("https://user:pass@example.com/docs?a=1").unwrap();
    assert_eq!(clean.as_str(), "https://example.com/docs?a=1");
}

#[test]
fn settings_persist_and_preserve_masked_secrets_when_patch_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("web-tools.json");
    let settings = WebToolsSettings::at(path.clone());
    let initial = settings.snapshot();
    assert_eq!(initial.search_mode, WebToolMode::Local);
    assert_eq!(initial.fetch_mode, WebToolMode::Local);
    assert_eq!(initial.fetch_provider, FetchProviderKind::Builtin);

    let updated = settings
        .update(&WebToolsPatch {
            search_mode: WebToolMode::Local,
            search_providers: vec![SearchProviderPatch {
                kind: SearchProviderKind::Tavily,
                enabled: true,
                api_key: Some("tvly-1234567890abcd".into()),
                base_url: None,
                model_id: None,
                reasoning_effort: None,
                grok_protocol: None,
                grok_x_search: None,
            }],
            search_parallel: true,
            search_max_results: 15,
            fetch_mode: WebToolMode::Local,
            fetch_provider: FetchProviderKind::Jina,
            fetch_andi_api_key: None,
            fetch_andi_base_url: None,
            fetch_jina_api_key: Some("jina-secret-9999".into()),
            fetch_firecrawl_api_key: None,
            fetch_firecrawl_base_url: None,
        })
        .unwrap();
    let tavily = updated
        .search_providers
        .iter()
        .find(|p| p.kind == SearchProviderKind::Tavily)
        .unwrap();
    assert!(tavily.enabled);
    assert!(tavily.has_api_key);
    assert_eq!(tavily.masked_api_key, "tvly...abcd");
    assert!(updated.fetch_jina_has_key);

    // Updating without passing api_key preserves saved secrets.
    let preserved = settings
        .update(&WebToolsPatch {
            search_mode: WebToolMode::Local,
            search_providers: vec![SearchProviderPatch {
                kind: SearchProviderKind::Tavily,
                enabled: true,
                api_key: None,
                base_url: None,
                model_id: None,
                reasoning_effort: None,
                grok_protocol: None,
                grok_x_search: None,
            }],
            search_parallel: false,
            search_max_results: 99,
            fetch_mode: WebToolMode::Local,
            fetch_provider: FetchProviderKind::Builtin,
            fetch_andi_api_key: None,
            fetch_andi_base_url: None,
            fetch_jina_api_key: None,
            fetch_firecrawl_api_key: None,
            fetch_firecrawl_base_url: None,
        })
        .unwrap();
    assert_eq!(preserved.search_max_results, 25);
    let reopened = WebToolsSettings::at(path);
    let reloaded = reopened.snapshot();
    assert!(reloaded.fetch_jina_has_key);
    assert!(
        reloaded
            .search_providers
            .iter()
            .find(|p| p.kind == SearchProviderKind::Tavily)
            .unwrap()
            .has_api_key
    );
}

#[tokio::test]
async fn builtin_fetch_converts_html_and_rejects_binary() {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let (base, _rx) = spawn_http_mock(
        "200 OK",
        "text/html; charset=utf-8",
        "<html><body><h1>Hello</h1><p>World</p></body></html>",
    )
    .await;
    let md = fetch_builtin_inner(&client, &base, HostPolicy::AllowAny)
        .await
        .unwrap();
    assert!(md.contains("# Hello"));
    assert!(md.contains("World"));

    let (bin_base, _rx) = spawn_http_mock("200 OK", "application/pdf", "%PDF-1.4").await;
    let err = fetch_builtin_inner(&client, &bin_base, HostPolicy::AllowAny)
        .await
        .unwrap_err();
    assert!(err.message.contains("binary content type"));
}

fn build_web_tools_test_router(
    dir: &std::path::Path,
    providers: ProviderStore,
    settings: Arc<WebToolsSettings>,
) -> Router {
    let calls = CallStore::at(dir.join("calls.db"));
    let runtime = WebToolsRuntime::new().unwrap();
    Router::new()
        .route("/aiserver.v1.AiService/RunWebSearch", post(run_web_search))
        .route("/aiserver.v1.AiService/RunWebFetch", post(run_web_fetch))
        .layer(axum::Extension(settings))
        .layer(axum::Extension(runtime))
        .layer(axum::Extension(providers))
        .layer(axum::Extension(calls))
        .layer(axum::Extension(CursorProxy::default()))
}

fn provider_patch(kind: SearchProviderKind) -> SearchProviderPatch {
    SearchProviderPatch {
        kind,
        enabled: false,
        api_key: None,
        base_url: None,
        model_id: None,
        reasoning_effort: None,
        grok_protocol: None,
        grok_x_search: None,
    }
}

#[tokio::test]
async fn run_web_search_executes_byok_model_with_native_search_and_citations() {
    let sse = concat!(
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Rust 2024 is stable.\"}\n\n",
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Rust 2024 is stable.\",\"annotations\":[{\"type\":\"url_citation\",\"url\":\"https://blog.rust-lang.org/\",\"title\":\"Rust Blog\"}]}]}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"total_tokens\":15}}}\n\n",
    );
    let (base_url, rx) = spawn_http_mock("200 OK", "text/event-stream", sse).await;

    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let (pid, _) = providers
        .create_provider(
            "OpenAI",
            &base_url,
            ProtocolKind::OpenAiResponses,
            None,
            Some("sk-test"),
        )
        .unwrap();
    providers
        .add_models(
            &pid,
            vec![AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                context_window: None,
                price: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: false,
                default_fast: false,
                call_id_policy: CallIdPolicy::default(),
                system_prompt: None,
                headers: Vec::new(),
            }],
        )
        .unwrap();

    let settings = Arc::new(WebToolsSettings::at(dir.path().join("web-tools.json")));
    settings
        .update(&WebToolsPatch {
            search_mode: WebToolMode::Local,
            search_providers: vec![
                SearchProviderPatch {
                    enabled: true,
                    reasoning_effort: Some("low".into()),
                    ..provider_patch(SearchProviderKind::ByokModel)
                },
                provider_patch(SearchProviderKind::Duckduckgo),
            ],
            search_parallel: false,
            search_max_results: 10,
            fetch_mode: WebToolMode::Local,
            fetch_provider: FetchProviderKind::Builtin,
            fetch_andi_api_key: None,
            fetch_andi_base_url: None,
            fetch_jina_api_key: None,
            fetch_firecrawl_api_key: None,
            fetch_firecrawl_base_url: None,
        })
        .unwrap();

    let app = build_web_tools_test_router(dir.path(), providers, settings);
    let req_bytes = protocol::encode_message(&RunWebSearchRequest {
        search_term: "rust 2024 edition".into(),
        explanation: Some("Check latest Rust edition".into()),
        model_id: format!("custom:{pid}/gpt-5"),
        snapshot_as_of: None,
        call_signature: None,
        turn_token: None,
    })
    .unwrap();
    let resp = app
        .oneshot(
            Request::post("/aiserver.v1.AiService/RunWebSearch")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(req_bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = backend::read_body(resp.into_body()).await.unwrap();
    let decoded = RunWebSearchResponse::decode(body.as_ref()).unwrap();
    assert_eq!(decoded.answer.as_deref(), Some("Rust 2024 is stable."));
    assert_eq!(decoded.documents.len(), 1);
    assert_eq!(decoded.documents[0].url, "https://blog.rust-lang.org/");
    assert_eq!(decoded.documents[0].title, "Rust Blog");

    let captured_http_req = rx.await.unwrap();
    assert!(
        captured_http_req.contains(r#""type":"web_search""#),
        "native web_search tool must be sent to Responses API: {captured_http_req}"
    );
    assert!(
        captured_http_req.contains(r#""effort":"low""#),
        "configured reasoning effort must be sent to Responses API: {captured_http_req}"
    );
}

#[tokio::test]
async fn run_web_fetch_rejects_localhost_with_proto_error() {
    let dir = tempfile::tempdir().unwrap();
    let providers = ProviderStore::at(dir.path().join("providers.json")).unwrap();
    let settings = Arc::new(WebToolsSettings::at(dir.path().join("web-tools.json")));
    let app = build_web_tools_test_router(dir.path(), providers, settings);

    let fetch_req = protocol::encode_message(&RunWebFetchRequest {
        url: "http://127.0.0.1:9999/secret".into(),
        snapshot_as_of: None,
        call_signature: None,
        turn_token: None,
    })
    .unwrap();
    let fetch_resp = app
        .oneshot(
            Request::post("/aiserver.v1.AiService/RunWebFetch")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(fetch_req))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fetch_resp.status(), StatusCode::OK);
    let fetch_body = backend::read_body(fetch_resp.into_body()).await.unwrap();
    let fetch_decoded = RunWebFetchResponse::decode(fetch_body.as_ref()).unwrap();
    match fetch_decoded.result {
        Some(backend::web_tools::run_web_fetch_response::Result::Error(err)) => {
            assert!(err.error.contains("blocked private or local URL host"));
            assert!(!err.is_timeout);
        }
        other => panic!("expected RunWebFetchError, got {other:?}"),
    }
}

#[test]
fn settings_persist_andi_and_grok_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("web-tools.json");
    let settings = WebToolsSettings::at(path.clone());

    let updated = settings
        .update(&WebToolsPatch {
            search_mode: WebToolMode::Local,
            search_providers: vec![
                SearchProviderPatch {
                    kind: SearchProviderKind::Andi,
                    enabled: true,
                    api_key: Some("andi-key-123456".into()),
                    base_url: Some("https://andi.example/".into()),
                    model_id: None,
                    reasoning_effort: None,
                    grok_protocol: None,
                    grok_x_search: None,
                },
                SearchProviderPatch {
                    kind: SearchProviderKind::Grok,
                    enabled: true,
                    api_key: Some("xai-secret-9876".into()),
                    base_url: Some("http://127.0.0.1:8000/v1".into()),
                    model_id: Some("grok-4-fast".into()),
                    reasoning_effort: None,
                    grok_protocol: Some(GrokSearchProtocol::ChatCompletions),
                    grok_x_search: Some(true),
                },
            ],
            search_parallel: true,
            search_max_results: 10,
            fetch_mode: WebToolMode::Local,
            fetch_provider: FetchProviderKind::Andi,
            fetch_andi_api_key: Some("andi-fetch-7777".into()),
            fetch_andi_base_url: Some("https://andi-fetch.example".into()),
            fetch_jina_api_key: None,
            fetch_firecrawl_api_key: None,
            fetch_firecrawl_base_url: None,
        })
        .unwrap();

    let andi = updated
        .search_providers
        .iter()
        .find(|p| p.kind == SearchProviderKind::Andi)
        .unwrap();
    assert!(andi.enabled);
    assert!(andi.has_api_key);
    assert_eq!(andi.masked_api_key, "andi...3456");
    assert_eq!(andi.base_url.as_deref(), Some("https://andi.example/"));
    assert_eq!(andi.grok_protocol, None);

    let grok = updated
        .search_providers
        .iter()
        .find(|p| p.kind == SearchProviderKind::Grok)
        .unwrap();
    assert!(grok.enabled);
    assert!(grok.has_api_key);
    assert_eq!(grok.masked_api_key, "xai-...9876");
    assert_eq!(grok.model_id.as_deref(), Some("grok-4-fast"));
    assert_eq!(
        grok.grok_protocol,
        Some(GrokSearchProtocol::ChatCompletions)
    );
    assert!(grok.grok_x_search);

    assert_eq!(updated.fetch_provider, FetchProviderKind::Andi);
    assert!(updated.fetch_andi_has_key);
    assert_eq!(updated.fetch_andi_masked_key, "andi...7777");
    assert_eq!(
        updated.fetch_andi_base_url.as_deref(),
        Some("https://andi-fetch.example")
    );

    let reloaded = WebToolsSettings::at(path).snapshot();
    assert_eq!(reloaded, updated);

    let default_grok = SearchProviderConfig {
        kind: SearchProviderKind::Grok,
        enabled: true,
        api_key: String::new(),
        base_url: None,
        model_id: None,
        reasoning_effort: None,
        grok_protocol: Some(GrokSearchProtocol::Responses),
        grok_x_search: false,
    };
    assert!(!default_grok.is_runnable());

    let custom_grok = SearchProviderConfig {
        base_url: Some("http://127.0.0.1:8000/v1".into()),
        ..default_grok
    };
    assert!(custom_grok.is_runnable());
}

#[tokio::test]
async fn search_andi_sends_x_api_key_and_parses_results() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let payload = r#"{
        "results": [
            {
                "title": "Andi Docs",
                "link": "https://docs.andiai.com/search",
                "desc": "Short fallback snippet",
                "extracts": ["First paragraph.", "Second paragraph."]
            },
            {
                "title": "Fallback Result",
                "url": "https://example.com/fallback",
                "desc": "Used when extracts are absent"
            }
        ],
        "results_type": "search"
    }"#;
    let (base, rx) = spawn_http_mock("200 OK", "application/json", payload).await;
    let docs = search_andi(&client, "andi-key", "rust async", 5, Some(&base))
        .await
        .unwrap();
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[0].title, "Andi Docs");
    assert_eq!(docs[0].url, "https://docs.andiai.com/search");
    assert_eq!(docs[0].text, "First paragraph.\nSecond paragraph.");
    assert_eq!(docs[1].url, "https://example.com/fallback");
    assert_eq!(docs[1].text, "Used when extracts are absent");

    let req = rx.await.unwrap();
    let lower = req.to_ascii_lowercase();
    assert!(
        req.starts_with("GET /api/v1/search?q=rust+async&limit=5&format=json&extracts=true "),
        "unexpected request line: {req}"
    );
    assert!(
        lower.contains("x-api-key: andi-key"),
        "missing header: {req}"
    );
}

#[tokio::test]
async fn fetch_andi_supports_context_markdown_and_json() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let err = fetch_andi(&client, "https://example.com", "", None)
        .await
        .unwrap_err();
    assert!(err.message.contains("API key"));

    let (md_base, rx1) = spawn_http_mock(
        "200 OK",
        "text/markdown; charset=utf-8",
        "# Example\n\nBody text",
    )
    .await;
    let md = fetch_andi(
        &client,
        "https://example.com/docs",
        "andi-key",
        Some(&md_base),
    )
    .await
    .unwrap();
    assert_eq!(md, "# Example\n\nBody text");
    let req1 = rx1.await.unwrap();
    assert!(
        req1.starts_with("GET /api/v1/fetch?url=https%3A%2F%2Fexample.com%2Fdocs&format=context "),
        "unexpected request: {req1}"
    );
    assert!(req1.to_ascii_lowercase().contains("x-api-key: andi-key"));

    let (json_base, _rx2) = spawn_http_mock(
        "200 OK",
        "application/json",
        r#"{"title":"Example","content":"Extracted JSON markdown"}"#,
    )
    .await;
    let json_md = fetch_andi(
        &client,
        "https://example.com/json",
        "andi-key",
        Some(&json_base),
    )
    .await
    .unwrap();
    assert_eq!(json_md, "Extracted JSON markdown");
}

#[test]
fn grok_endpoint_resolution() {
    assert_eq!(
        resolve_grok_endpoint(None, GrokSearchProtocol::Responses).unwrap(),
        "https://api.x.ai/v1/responses"
    );
    assert_eq!(
        resolve_grok_endpoint(
            Some("https://api.x.ai"),
            GrokSearchProtocol::ChatCompletions
        )
        .unwrap(),
        "https://api.x.ai/v1/chat/completions"
    );
    assert_eq!(
        resolve_grok_endpoint(Some("https://api.x.ai/v1/"), GrokSearchProtocol::Responses).unwrap(),
        "https://api.x.ai/v1/responses"
    );
    assert_eq!(
        resolve_grok_endpoint(
            Some("http://127.0.0.1:8000/v1"),
            GrokSearchProtocol::ChatCompletions
        )
        .unwrap(),
        "http://127.0.0.1:8000/v1/chat/completions"
    );
    assert_eq!(
        resolve_grok_endpoint(
            Some("https://proxy.example/custom/responses"),
            GrokSearchProtocol::Responses
        )
        .unwrap(),
        "https://proxy.example/custom/responses"
    );
}

#[tokio::test]
async fn search_grok_responses_sends_web_and_x_search_and_extracts_citations() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let payload = r#"{
        "id": "resp_1",
        "output": [{
            "type": "message",
            "content": [{
                "type": "output_text",
                "text": "Grok summary here.",
                "annotations": [{
                    "type": "url_citation",
                    "url": "https://x.ai/news",
                    "title": "xAI News"
                }]
            }]
        }],
        "citations": [
            "https://x.ai/news",
            "https://rust-lang.org/"
        ]
    }"#;
    let (base, rx) = spawn_http_mock("200 OK", "application/json", payload).await;
    let params = GrokSearchParams {
        api_key: "xai-key",
        base_url: Some(&base),
        model: Some("grok-4-1-fast"),
        protocol: GrokSearchProtocol::Responses,
        include_x_search: true,
        max_results: 5,
        explanation: Some("Check latest updates"),
    };
    let output = search_grok(&client, &params, "xAI updates").await.unwrap();
    assert_eq!(output.answer.as_deref(), Some("Grok summary here."));
    assert_eq!(output.documents.len(), 2);
    assert_eq!(output.documents[0].url, "https://x.ai/news");
    assert_eq!(output.documents[0].title, "xAI News");
    assert_eq!(output.documents[1].url, "https://rust-lang.org/");

    let req = rx.await.unwrap();
    assert!(req.starts_with("POST /v1/responses "), "req={req}");
    assert!(
        req.to_ascii_lowercase()
            .contains("authorization: bearer xai-key")
    );
    assert!(req.contains(r#""type":"web_search""#), "req={req}");
    assert!(req.contains(r#""type":"x_search""#), "req={req}");
}

#[tokio::test]
async fn search_grok_chat_completions_parses_json_and_sse_and_markdown_links() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let json_payload = r#"{
        "choices": [{
            "message": {
                "content": "Answer from grok2api."
            }
        }],
        "citations": ["https://example.com/a"]
    }"#;
    let (base1, rx1) = spawn_http_mock("200 OK", "application/json", json_payload).await;
    let custom_v1 = format!("{base1}/v1");
    let params1 = GrokSearchParams {
        api_key: "",
        base_url: Some(&custom_v1),
        model: None,
        protocol: GrokSearchProtocol::ChatCompletions,
        include_x_search: false,
        max_results: 5,
        explanation: None,
    };
    let out1 = search_grok(&client, &params1, "test query").await.unwrap();
    assert_eq!(out1.answer.as_deref(), Some("Answer from grok2api."));
    assert_eq!(out1.documents.len(), 1);
    assert_eq!(out1.documents[0].url, "https://example.com/a");
    let req1 = rx1.await.unwrap();
    assert!(req1.starts_with("POST /v1/chat/completions "), "req={req1}");
    assert!(!req1.to_ascii_lowercase().contains("authorization:"));
    assert!(!req1.contains("search_parameters"), "req={req1}");

    let sse_payload = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"See [Rust Docs](https://doc.rust-lang.org/)\"}}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (base2, _rx2) = spawn_http_mock("200 OK", "text/event-stream", sse_payload).await;
    let params2 = GrokSearchParams {
        api_key: "proxy-token",
        base_url: Some(&base2),
        model: Some("grok-4"),
        protocol: GrokSearchProtocol::ChatCompletions,
        include_x_search: false,
        max_results: 5,
        explanation: None,
    };
    let out2 = search_grok(&client, &params2, "rust docs").await.unwrap();
    assert_eq!(
        out2.answer.as_deref(),
        Some("See [Rust Docs](https://doc.rust-lang.org/)")
    );
    assert_eq!(out2.documents.len(), 1);
    assert_eq!(out2.documents[0].title, "Rust Docs");
    assert_eq!(out2.documents[0].url, "https://doc.rust-lang.org/");
}

fn assert_markdown_links(markdown: &str, expected: &[(&str, &str)]) {
    let docs = extract_markdown_links(markdown);
    let actual: Vec<(&str, &str)> = docs
        .iter()
        .map(|doc| (doc.title.as_str(), doc.url.as_str()))
        .collect();
    assert_eq!(actual.as_slice(), expected, "markdown={markdown}");
    assert!(
        docs.iter().all(|doc| doc.text.is_empty()),
        "extracted markdown link text must be empty: markdown={markdown}"
    );
}

#[test]
fn extract_markdown_links_handles_balanced_nested_and_consecutive_parens() {
    let markdown = concat!(
        "See [Rust](https://en.wikipedia.org/wiki/Rust_(programming_language)), ",
        "[Nested](https://example.com/wiki/Foo_(bar_(baz)_qux)), ",
        "[Multi](https://example.com/a_(1)/b_(2)#new())[Plain](http://example.com/plain), ",
        "(and [Spaced]( https://example.com/c_(d) ) plus [Tail](https://example.com/tail_(end))).",
    );
    assert_markdown_links(
        markdown,
        &[
            (
                "Rust",
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
            ),
            ("Nested", "https://example.com/wiki/Foo_(bar_(baz)_qux)"),
            ("Multi", "https://example.com/a_(1)/b_(2)#new()"),
            ("Plain", "http://example.com/plain"),
            ("Spaced", "https://example.com/c_(d)"),
            ("Tail", "https://example.com/tail_(end)"),
        ],
    );
}

#[test]
fn extract_markdown_links_preserves_order_deduplication_and_title_fallback() {
    let markdown = concat!(
        "[First](https://en.wikipedia.org/wiki/Foo_(bar)) ",
        "[](https://en.wikipedia.org/wiki/Empty_(title)) ",
        "[   ](http://example.com/blank_(title)) ",
        "[Duplicate]( https://en.wikipedia.org/wiki/Foo_(bar) ) ",
        "[Last](https://example.com/last_(item))",
    );
    assert_markdown_links(
        markdown,
        &[
            ("First", "https://en.wikipedia.org/wiki/Foo_(bar)"),
            (
                "https://en.wikipedia.org/wiki/Empty_(title)",
                "https://en.wikipedia.org/wiki/Empty_(title)",
            ),
            (
                "http://example.com/blank_(title)",
                "http://example.com/blank_(title)",
            ),
            ("Last", "https://example.com/last_(item)"),
        ],
    );
}

#[test]
fn extract_markdown_links_recovers_from_malformed_inputs_and_rejects_invalid_targets() {
    for invalid in [
        "[Truncated](https://en.wikipedia.org/wiki/Foo_(bar)",
        "[UnclosedInner](https://example.com/Foo_(bar",
        "[NoClose](https://example.com/unclosed",
        "[Whitespace](https://example.com/Foo (bar))",
        "[Newline](https://example.com/Foo_(bar)\n)",
        "[Relative](/wiki/Foo_(bar))",
        "[Script](javascript:alert(1))",
        "[Empty]()",
        "[Blank](   )",
        "https://en.wikipedia.org/wiki/Foo_(bar)",
    ] {
        let docs = extract_markdown_links(invalid);
        assert_eq!(
            docs.len(),
            0,
            "invalid input should yield no links: {invalid}"
        );
    }

    assert_markdown_links(
        "[Broken](https://en.wikipedia.org/wiki/Foo_(bar) and [Good](https://example.com/good_(1))",
        &[("Good", "https://example.com/good_(1)")],
    );
    assert_markdown_links(
        "(see [Broken](https://example.com/Foo_(bar and [Good](https://example.com/good_(2))))",
        &[("Good", "https://example.com/good_(2)")],
    );
    assert_markdown_links(
        "[Broken](https://example.com/Foo_(bar)[Good](https://example.com/good_(3))",
        &[("Good", "https://example.com/good_(3)")],
    );
    assert_markdown_links(
        "[Broken](https://example.com/Foo_(bar)\n[Good](https://example.com/good_(4))",
        &[("Good", "https://example.com/good_(4)")],
    );
    assert_markdown_links(
        "[Hover](https://example.com/Foo_(bar) \"tip\") [Good](https://example.com/good_(5))",
        &[("Good", "https://example.com/good_(5)")],
    );
    assert_markdown_links(
        "[First](https://example.com/a_(1))) [Second](https://example.com/b_(2))",
        &[
            ("First", "https://example.com/a_(1)"),
            ("Second", "https://example.com/b_(2)"),
        ],
    );
    assert_markdown_links(
        "[Outer]([Inner](https://example.com/nested_(link)))",
        &[("Inner", "https://example.com/nested_(link)")],
    );
}

#[test]
fn extract_markdown_links_handles_utf8_titles_urls_and_broken_prefixes() {
    let markdown = concat!(
        "参考：[维基：Rust（语言）](https://zh.wikipedia.org/wiki/Rust_(编程语言))、",
        "[🦀 示例](https://example.com/路径_(a_（b）))，以及",
        "[](https://example.com/函数_(数学))。",
    );
    assert_markdown_links(
        markdown,
        &[
            (
                "维基：Rust（语言）",
                "https://zh.wikipedia.org/wiki/Rust_(编程语言)",
            ),
            ("🦀 示例", "https://example.com/路径_(a_（b）)"),
            (
                "https://example.com/函数_(数学)",
                "https://example.com/函数_(数学)",
            ),
        ],
    );
    assert_markdown_links(
        "[残缺](https://example.com/文档_(未闭合)\u{3000}[正常](https://example.com/文档_(完整))",
        &[("正常", "https://example.com/文档_(完整)")],
    );
    assert_eq!(
        extract_markdown_links("[未闭合](https://zh.wikipedia.org/wiki/函数_(数学)").len(),
        0,
        "unclosed UTF-8 markdown link should yield no links"
    );
}
