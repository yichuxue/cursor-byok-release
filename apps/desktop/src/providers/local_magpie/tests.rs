use super::*;
use crate::providers::ProviderStore;

const SAMPLE_PROVIDERS_STATE_JSON: &str = r#"{
        "version": "0.1.5627",
        "providers": {
            "providers": [
                {
                    "id": "acme-openai",
                    "name": "Acme",
                    "baseAPI": "responses",
                    "speaks": ["chat", "responses"],
                    "ready": true,
                    "off": false,
                    "unlisted": false,
                    "priceRate": 0.5,
                    "keptBy": { "gpt-hidden": ["group/hidden"] },
                    "models": [
                        {
                            "id": "gpt-6-astra",
                            "name": "GPT-6 Astra",
                            "on": true,
                            "context": 922000,
                            "output": 128000,
                            "images": true,
                            "efforts": ["low", "medium", "high", "xhigh", "max", "ultra"],
                            "canFast": true,
                            "list": {
                                "input": 10.0,
                                "output": 50.0,
                                "cache_read": 1.0,
                                "cache_write": 12.5,
                                "tiers": [{ "above": 272000, "input": 20.0, "output": 75.0, "cache_read": 2.0, "cache_write": 25.0 }]
                            }
                        },
                        {
                            "id": "gpt-override",
                            "name": "GPT Override",
                            "on": true,
                            "api": "chat",
                            "kept": ["low", "high"],
                            "price": { "input": 3.0, "output": 9.0, "cache_read": 0.0, "cache_write": 0.0 },
                            "list": { "input": 10.0, "output": 50.0 }
                        },
                        { "id": "gpt-hidden", "name": "Hidden", "on": true },
                        { "id": "gpt-off", "name": "Off", "on": false },
                        { "id": "gpt-disabled", "name": "Disabled", "on": true, "disabled": "glob-*" },
                        { "id": "gpt-noapi", "name": "NoAPI", "on": true, "noAPI": true },
                        { "id": "flux-1", "name": "Flux", "on": true, "kind": "image" }
                    ]
                },
                {
                    "id": "tokensmith",
                    "name": "TokenSmith",
                    "ready": true,
                    "off": false,
                    "speaks": ["anthropic"],
                    "baseAPI": "anthropic",
                    "models": [
                        {
                            "id": "claude-opus-5-5",
                            "name": "Claude Opus 5.5",
                            "on": true,
                            "context": 1000000,
                            "output": 128000,
                            "images": true,
                            "list": { "input": 4.0, "output": 20.0, "cache_read": 0.2, "cache_write": 5.0, "cache_write_1h": 8.0 }
                        }
                    ]
                },
                {
                    "id": "switched-off",
                    "name": "Off Provider",
                    "ready": true,
                    "off": true,
                    "models": [{ "id": "m1", "on": true }]
                },
                {
                    "id": "unlisted-prov",
                    "name": "Unlisted",
                    "ready": true,
                    "unlisted": true,
                    "models": [{ "id": "m2", "on": true }]
                },
                {
                    "id": "decider",
                    "name": "Decider",
                    "ready": true,
                    "decide": "https://decide.example",
                    "models": [{ "id": "jev", "on": true }]
                }
            ],
            "gateway": {
                "url": "http://127.0.0.1:4100",
                "groups": [
                    {
                        "id": "group/fast-gpt",
                        "name": "Fast GPT",
                        "efforts": ["low", "medium"],
                        "images": true,
                        "context": 500000,
                        "output": 64000,
                        "members": ["acme-openai/gpt-6-astra"]
                    }
                ]
            }
        }
    }"#;

#[test]
fn parses_providers_state_filtering_disabled_unlisted_and_media_models() {
    let parsed = parse_providers_state(SAMPLE_PROVIDERS_STATE_JSON).unwrap();
    assert_eq!(parsed.gateway_url.as_deref(), Some("http://127.0.0.1:4100"));
    let ids: Vec<&str> = parsed.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "group/fast-gpt",
            "acme-openai/gpt-6-astra",
            "acme-openai/gpt-override",
            "tokensmith/claude-opus-5-5",
            "decider/jev",
        ]
    );

    let group = &parsed.models[0];
    assert_eq!(group.display_name, "Fast GPT");
    assert_eq!(group.protocol, Some(ProtocolKind::OpenAiResponses));
    assert_eq!(group.efforts, Some(vec!["low".into(), "medium".into()]));

    let astra = &parsed.models[1];
    assert_eq!(astra.display_name, "GPT-6 Astra · Acme");
    assert_eq!(astra.protocol, Some(ProtocolKind::OpenAiResponses));
    assert_eq!(astra.context_window, Some(922_000));
    assert_eq!(astra.max_output_tokens, Some(128_000));
    assert!(astra.fast);
    assert_eq!(astra.efforts, None);
    let astra_price = astra.price.as_ref().unwrap();
    assert!((astra_price.input - 5.0).abs() < 1e-9);
    assert!((astra_price.tiers[0].input - 10.0).abs() < 1e-9);

    let overridden = &parsed.models[2];
    assert_eq!(overridden.protocol, Some(ProtocolKind::OpenAiChat));
    assert_eq!(overridden.efforts, Some(vec!["low".into(), "high".into()]));
    assert!((overridden.price.as_ref().unwrap().input - 3.0).abs() < 1e-9);

    let claude = &parsed.models[3];
    assert_eq!(claude.protocol, Some(ProtocolKind::Anthropic));
    assert_eq!(claude.price.as_ref().unwrap().cache_write_1h, Some(8.0));

    let decider = &parsed.models[4];
    assert_eq!(decider.protocol, Some(ProtocolKind::SystemOne));
}

#[test]
fn maps_gemini_models_to_the_native_protocol() {
    assert_eq!(
        choose_protocol(
            &[ProtocolKind::OpenAiChat, ProtocolKind::Gemini],
            "google/gemini-3-pro",
            None,
        ),
        ProtocolKind::Gemini
    );
    assert_eq!(
        choose_protocol(
            &[ProtocolKind::OpenAiChat, ProtocolKind::Gemini],
            "google/gemma-4",
            None,
        ),
        ProtocolKind::Gemini
    );
}

#[test]
fn marks_magpie_deciders_as_system_one_even_when_the_provider_speaks_chat() {
    // Mirror the real `openrouter` provider: it speaks chat and also lists
    // decision models under `deciders`; those models carry no `api`/`kind`,
    // so only the `deciders` membership tells them apart from chat models.
    let state = r#"{"version":"1","providers":{"providers":[
        {
            "id": "openrouter",
            "name": "OpenRouter",
            "ready": true,
            "chat": "https://openrouter.ai/api/v1",
            "decide": "https://openrouter.ai/api/v1",
            "speaks": ["chat", "anthropic"],
            "deciders": ["perplexity/pplx-decider-v1.3:free", "typesafe/jev-1.14"],
            "models": [
                { "id": "perplexity/pplx-decider-v1.3:free", "on": true },
                { "id": "typesafe/jev-1.14", "on": true },
                { "id": "custom/typed-decider", "kind": "decision", "on": true },
                { "id": "nvidia/nemotron-3.5-lightning:free", "on": true }
            ]
        }
    ]}}"#;
    let parsed = parse_providers_state(state).unwrap();
    let protocol = |id: &str| {
        parsed
            .models
            .iter()
            .find(|model| model.id == id)
            .and_then(|model| model.protocol)
    };
    assert_eq!(
        protocol("openrouter/perplexity/pplx-decider-v1.3:free"),
        Some(ProtocolKind::SystemOne)
    );
    assert_eq!(
        protocol("openrouter/typesafe/jev-1.14"),
        Some(ProtocolKind::SystemOne)
    );
    assert_eq!(
        protocol("openrouter/custom/typed-decider"),
        Some(ProtocolKind::SystemOne)
    );
    assert_eq!(
        protocol("openrouter/nvidia/nemotron-3.5-lightning:free"),
        Some(ProtocolKind::OpenAiChat),
        "a model outside `deciders` stays on the provider's chat protocol"
    );
}

#[test]
fn resolves_gateway_url_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path();

    assert_eq!(
        resolve_gateway_url(cfg, Some("http://127.0.0.1:4567/")),
        "http://127.0.0.1:4567"
    );
    assert_eq!(resolve_gateway_url(cfg, None), "http://127.0.0.1:3425");

    fs::write(cfg.join("settings.json"), r#"{"port": 4444}"#).unwrap();
    assert_eq!(
        resolve_gateway_url(cfg, Some("http://127.0.0.1:4567")),
        "http://127.0.0.1:4444"
    );

    fs::write(cfg.join("gateway.json"), r#"{"addr":"0.0.0.0:10100"}"#).unwrap();
    assert_eq!(resolve_gateway_url(cfg, None), "http://127.0.0.1:10100");

    fs::write(cfg.join("gateway.json"), r#"{"addr":"[::]:5555"}"#).unwrap();
    assert_eq!(resolve_gateway_url(cfg, None), "http://127.0.0.1:5555");
}

#[tokio::test]
async fn watcher_updates_in_memory_models_on_atomic_rename_without_persisting_them() {
    let dir = tempfile::tempdir().unwrap();
    let providers_path = dir.path().join("providers.json");
    let cfg_dir = dir.path().join("magpie-cfg");
    let cache_dir = dir.path().join("magpie-cache");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();

    let state_v1 = r#"{"version":"1","providers":{"providers":[{"id":"p1","name":"P1","ready":true,"speaks":["chat"],"models":[{"id":"m1","name":"Model 1","on":true}]}],"gateway":{"url":"http://127.0.0.1:3425","groups":[]}}}"#;
    fs::write(cache_dir.join("providers-state.json"), state_v1).unwrap();

    let store = ProviderStore::at_with_local_magpie(
        providers_path.clone(),
        cfg_dir.to_str().unwrap(),
        cache_dir.to_str().unwrap(),
    )
    .unwrap();
    let snap = store.snapshot();
    assert_eq!(snap.providers[0].id, LOCAL_MAGPIE_PROVIDER_ID);
    assert!(!snap.providers[0].enabled);
    assert!(
        snap.providers[0].models.is_empty(),
        "Local Magpie starts with no models"
    );
    assert!(
        store.configured_models().is_empty(),
        "a disabled provider configures no models"
    );
    assert!(!store.local_magpie_watching());
    let snap = store
        .set_provider_enabled(LOCAL_MAGPIE_PROVIDER_ID, crate::providers::Toggle::Enabled)
        .await
        .unwrap();
    assert!(store.local_magpie_watching());
    assert_eq!(snap.providers[0].models.len(), 1);
    assert_eq!(snap.providers[0].models[0].id, "p1/m1");

    // `providers.json` must never persist Local Magpie models or keys.
    let persisted = fs::read_to_string(&providers_path).unwrap();
    assert!(!persisted.contains("p1/m1"), "{persisted}");

    // Atomic write via temp + rename updates memory automatically.
    let state_v2 = r#"{"version":"1","providers":{"providers":[{"id":"p1","name":"P1","ready":true,"speaks":["chat"],"models":[{"id":"m1","name":"Model 1","on":true},{"id":"m2","name":"Model 2","on":true}]}],"gateway":{"url":"http://127.0.0.1:3425","groups":[]}}}"#;
    let tmp = cache_dir.join("providers-state.json.tmp");
    fs::write(&tmp, state_v2).unwrap();
    fs::rename(&tmp, cache_dir.join("providers-state.json")).unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let models = store.configured_models();
        if models.len() == 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for notify watcher to load m2, got {models:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    store
        .set_provider_enabled(LOCAL_MAGPIE_PROVIDER_ID, crate::providers::Toggle::Disabled)
        .await
        .unwrap();
    assert!(!store.local_magpie_watching());
    assert_eq!(store.snapshot().providers[0].models.len(), 2);
    assert!(
        store.configured_models().is_empty(),
        "a disabled provider configures no models"
    );

    let state_v3 = r#"{"version":"1","providers":{"providers":[{"id":"p1","name":"P1","ready":true,"speaks":["chat"],"models":[{"id":"m1","name":"Model 1","on":true},{"id":"m2","name":"Model 2","on":true},{"id":"m3","name":"Model 3","on":true}]}],"gateway":{"url":"http://127.0.0.1:3425","groups":[]}}}"#;
    let tmp = cache_dir.join("providers-state.json.tmp");
    fs::write(&tmp, state_v3).unwrap();
    fs::rename(&tmp, cache_dir.join("providers-state.json")).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(store.snapshot().providers[0].models.len(), 2);
    assert!(!store.local_magpie_watching());
}

#[tokio::test]
async fn falls_back_to_gateway_models_when_state_file_is_missing_or_stale() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    req.to_ascii_lowercase()
                        .contains("authorization: bearer magpie"),
                    "missing loopback magpie bearer token: {req}"
                );
                let body = r#"{"data":[{"id":"live/model-a","magpie_label":"Live Model A","magpie_prefers":"/v1/responses","context_window":200000,"max_output_tokens":32000,"modalities":{"input":["text","image"]},"reasoning_levels":["low","high"],"service_tiers":["priority"],"magpie_price":{"input":1.5,"output":6.0,"cache_read":0.15,"cache_write":1.8,"tiers":[{"above":100000,"input":3.0,"output":12.0,"cache_read":0.3,"cache_write":3.6}]}}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let cache_dir = dir.path().join("cache");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(
        cfg_dir.join("gateway.json"),
        format!(r#"{{"addr":"{addr}"}}"#),
    )
    .unwrap();

    let store = ProviderStore::at_with_local_magpie(
        dir.path().join("providers.json"),
        cfg_dir.to_str().unwrap(),
        cache_dir.to_str().unwrap(),
    )
    .unwrap();
    assert!(!store.local_magpie_watching());
    let snap = store.sync_local_magpie().await.unwrap();
    assert!(!store.local_magpie_watching());

    assert_eq!(snap.providers[0].models.len(), 1);
    let model = &snap.providers[0].models[0];
    assert_eq!(model.id, "live/model-a");
    assert_eq!(model.display_name, "Live Model A");
    assert_eq!(model.protocol, Some(ProtocolKind::OpenAiResponses));
    assert!(model.images);
    assert!(model.fast);
    assert!((model.price.as_ref().unwrap().input - 1.5).abs() < 1e-9);

    // Now write a stale providers-state.json older than providers.json -> still asks gateway.
    let stale_state = r#"{"version":"1","providers":{"providers":[{"id":"stale","name":"Stale","ready":true,"models":[{"id":"old","on":true}]}],"gateway":{"groups":[]}}}"#;
    fs::write(cache_dir.join("providers-state.json"), stale_state).unwrap();
    thread::sleep(Duration::from_millis(30));
    fs::write(cfg_dir.join("providers.json"), r#"{"providers":[]}"#).unwrap();

    let refreshed = store.sync_local_magpie().await.unwrap();
    assert_eq!(refreshed.providers[0].models[0].id, "live/model-a");

    // Stop the gateway: stale state file becomes the fallback rather than failing.
    server_task.abort();
    let _ = server_task.await;
    let fallback = store.sync_local_magpie().await.unwrap();
    assert_eq!(fallback.providers[0].models[0].id, "stale/old");
}

async fn setup_temp_local_magpie_store(
    gateway_addr: Option<SocketAddr>,
) -> (tempfile::TempDir, ProviderStore, String) {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let cache_dir = dir.path().join("cache");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    if let Some(addr) = gateway_addr {
        fs::write(
            cfg_dir.join("gateway.json"),
            format!(r#"{{"addr":"{addr}"}}"#),
        )
        .unwrap();
    }
    fs::write(
        cache_dir.join("providers-state.json"),
        r#"{"version":"1","providers":{"providers":[{"id":"tokensmith","name":"TokenSmith","ready":true,"baseAPI":"anthropic","speaks":["anthropic"],"models":[{"id":"claude-opus-5-5","name":"Claude Opus 5.5","on":true}]}],"gateway":{"groups":[]}}}"#,
    )
    .unwrap();

    let store = ProviderStore::at_with_local_magpie(
        dir.path().join("providers.json"),
        cfg_dir.to_str().unwrap(),
        cache_dir.to_str().unwrap(),
    )
    .unwrap();
    let pid = LOCAL_MAGPIE_PROVIDER_ID.to_owned();
    store
        .set_provider_enabled(&pid, crate::providers::Toggle::Enabled)
        .await
        .unwrap();
    (dir, store, pid)
}

#[tokio::test]
async fn enforces_read_only_guards_on_local_magpie() {
    use crate::providers::{AddModelInput, CallIdPolicy, ModelUpdate, Toggle};

    let (_dir, store, pid) = setup_temp_local_magpie_store(None).await;

    assert!(store.delete_provider(&pid).is_err());
    assert!(
        store
            .update_provider(
                &pid,
                "Renamed",
                "https://example.com",
                ProtocolKind::OpenAiChat
            )
            .is_err()
    );
    assert!(store.add_key(&pid, "k", "sk-12345678").is_err());
    assert!(store.update_key(&pid, "k1", "k", None).is_err());
    assert!(store.set_key_enabled(&pid, "k1", Toggle::Disabled).is_err());
    assert!(store.remove_key(&pid, "k1").is_err());
    assert!(
        store
            .add_models(
                &pid,
                vec![AddModelInput {
                    id: "extra".into(),
                    ..AddModelInput::default()
                }]
            )
            .is_err()
    );
    assert!(
        store
            .update_models(
                &pid,
                vec![ModelUpdate {
                    model_id: "tokensmith/claude-opus-5-5".into(),
                    display_name: "Edited".into(),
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
                    extra_params: None,
                }]
            )
            .is_err()
    );
    assert!(
        store
            .set_model_enabled(&pid, "tokensmith/claude-opus-5-5", Toggle::Disabled)
            .is_err()
    );
    assert!(
        store
            .set_models_enabled(
                &pid,
                &["tokensmith/claude-opus-5-5".into()],
                Toggle::Disabled
            )
            .is_err()
    );
    assert!(
        store
            .remove_model(&pid, "tokensmith/claude-opus-5-5")
            .is_err()
    );
    assert!(store.fetch_models(&pid, None, None).await.is_err());
}

#[tokio::test]
async fn streams_local_magpie_model_via_discovered_gateway() {
    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    use crate::{
        model::{
            ContentPart, ModelInvocation, ModelRequest, ModelSpec, NativeWebSearch,
            ProjectedContent, ProjectedMessage, PromptSpec, Role,
        },
        provider::ModelEvent,
        providers::store::custom_model_id,
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (req_tx, req_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0_u8; 8192];
        let read = socket.read(&mut buf).await.unwrap();
        let raw_req = String::from_utf8_lossy(&buf[..read]).into_owned();
        let _ = req_tx.send(raw_req);
        let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3}}}\n\n\
                   event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                   event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"pong\"}}\n\n\
                   event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                   event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n\
                   event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        socket.write_all(resp.as_bytes()).await.unwrap();
    });

    let (_dir, store, pid) = setup_temp_local_magpie_store(Some(addr)).await;
    let full_id = custom_model_id(&pid, "tokensmith/claude-opus-5-5");
    let invocation = ModelInvocation {
        call_id: "c1".into(),
        run_id: "r1".into(),
        conversation_id: "conv1".into(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: "hi".into(),
                tools: Vec::new(),
                web_search: NativeWebSearch::Disabled,
            },
            model: ModelSpec::new(&full_id),
            history: vec![ProjectedMessage {
                message_id: "m1".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text {
                    text: "ping".into(),
                }]),
            }],
        },
    };
    let events: Vec<_> = store
        .stream_model(invocation, CancellationToken::new(), None)
        .collect()
        .await;
    let items: Vec<_> = events.into_iter().map(Result::unwrap).collect();
    assert!(
        items
            .iter()
            .any(|event| matches!(event, ModelEvent::TextDelta(text) if text == "pong"))
    );
    let raw_req = req_rx.await.unwrap();
    assert!(
        raw_req.to_ascii_lowercase().contains("x-api-key: magpie"),
        "{raw_req}"
    );
    assert!(raw_req.contains("POST /v1/messages"), "{raw_req}");
}

async fn spawn_mock_magpie_gateway(
    models_body: &'static str,
    decide_body: Option<&'static str>,
) -> (
    SocketAddr,
    tokio::sync::oneshot::Receiver<String>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (decide_req_tx, decide_req_rx) = tokio::sync::oneshot::channel();
    let decide_req_tx = Arc::new(Mutex::new(Some(decide_req_tx)));

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let decide_tx = Arc::clone(&decide_req_tx);
            tokio::spawn(async move {
                let mut buf = [0_u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let first_line = req.lines().next().unwrap_or("");
                assert!(
                    req.to_ascii_lowercase()
                        .contains("authorization: bearer magpie"),
                    "missing loopback magpie bearer token: {req}"
                );
                let body = if first_line.starts_with("GET /v1/models ") {
                    models_body
                } else if first_line.starts_with("POST /v1/systemone ")
                    && let Some(decide) = decide_body
                {
                    if let Some(tx) = decide_tx.lock().take() {
                        let _ = tx.send(req);
                    }
                    decide
                } else {
                    panic!("unexpected gateway request: {first_line}");
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    (addr, decide_req_rx, task)
}

#[tokio::test]
async fn preserves_state_decision_models_when_stale_sync_uses_gateway_and_routes_decide() {
    use std::collections::BTreeMap;
    use tokio_util::sync::CancellationToken;

    use crate::providers::{DecisionAnswer, DecisionQuestion, DecisionRequest};

    let (addr, decide_req_rx, server_task) = spawn_mock_magpie_gateway(
        r#"{"data":[{"id":"openrouter/nvidia/nemotron-3.5-lightning:free","magpie_label":"Nemotron 3.5","magpie_prefers":"/v1/chat/completions"}]}"#,
        Some(r#"{"answers":{"ok":{"type":"noul","probability":0.95}}}"#),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let cache_dir = dir.path().join("cache");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(
        cfg_dir.join("gateway.json"),
        format!(r#"{{"addr":"{addr}"}}"#),
    )
    .unwrap();
    fs::write(
        cache_dir.join("providers-state.json"),
        r#"{"version":"1","providers":{"providers":[{"id":"openrouter","name":"OpenRouter","ready":true,"chat":"https://openrouter.ai/api/v1","decide":"https://openrouter.ai/api/v1","speaks":["chat"],"deciders":["typesafe/jev-1.14"],"models":[{"id":"typesafe/jev-1.14","name":"Jev 1.14","on":true},{"id":"nvidia/nemotron-3.5-lightning:free","name":"Nemotron 3.5","on":true}]}],"gateway":{"groups":[]}}}"#,
    )
    .unwrap();
    thread::sleep(Duration::from_millis(30));
    fs::write(cfg_dir.join("plugin-providers.json"), r#"{"providers":[]}"#).unwrap();

    let store = ProviderStore::at_with_local_magpie(
        dir.path().join("providers.json"),
        cfg_dir.to_str().unwrap(),
        cache_dir.to_str().unwrap(),
    )
    .unwrap();
    store
        .set_provider_enabled(LOCAL_MAGPIE_PROVIDER_ID, Toggle::Enabled)
        .await
        .unwrap();
    let snap = store.sync_local_magpie().await.unwrap();

    let chat_ids: Vec<_> = store
        .configured_models()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(
        chat_ids,
        vec!["custom:local-magpie/openrouter/nvidia/nemotron-3.5-lightning:free"]
    );

    let jev_custom_id = "custom:local-magpie/openrouter/typesafe/jev-1.14";
    assert!(store.model(jev_custom_id).is_none());
    let (catalog, protocol) = store.auto_review_model(jev_custom_id).unwrap();
    assert_eq!(catalog.id, jev_custom_id);
    assert_eq!(protocol, ProtocolKind::SystemOne);

    let snap_jev = snap.providers[0]
        .models
        .iter()
        .find(|m| m.id == "openrouter/typesafe/jev-1.14")
        .unwrap();
    assert_eq!(snap_jev.protocol, Some(ProtocolKind::SystemOne));

    let mut questions = BTreeMap::new();
    questions.insert(
        "ok".to_owned(),
        DecisionQuestion::Noul {
            instructions: "ok?".to_owned(),
            criteria: None,
        },
    );
    let response = store
        .decide_model(
            jev_custom_id,
            DecisionRequest {
                state: serde_json::json!("ok"),
                questions,
            },
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        response.answers.get("ok"),
        Some(DecisionAnswer::Noul { probability }) if (*probability - 0.95).abs() < 1e-9
    ));
    let raw_decide_req = decide_req_rx.await.unwrap();
    assert!(
        raw_decide_req.contains("POST /v1/systemone "),
        "{raw_decide_req}"
    );

    server_task.abort();
    let _ = server_task.await;
}

#[tokio::test]
async fn keeps_gateway_decision_models_when_state_file_is_missing() {
    let (addr, _decide_rx, server_task) = spawn_mock_magpie_gateway(
        r#"{"data":[{"id":"openrouter/typesafe/jev-1.14","kind":"decision","native_endpoints":["/v1/systemone"]}]}"#,
        None,
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let cache_dir = dir.path().join("cache");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(
        cfg_dir.join("gateway.json"),
        format!(r#"{{"addr":"{addr}"}}"#),
    )
    .unwrap();

    let store = ProviderStore::at_with_local_magpie(
        dir.path().join("providers.json"),
        cfg_dir.to_str().unwrap(),
        cache_dir.to_str().unwrap(),
    )
    .unwrap();
    store
        .set_provider_enabled(LOCAL_MAGPIE_PROVIDER_ID, Toggle::Enabled)
        .await
        .unwrap();
    let snap = store.sync_local_magpie().await.unwrap();

    assert_eq!(snap.providers[0].models.len(), 1);
    assert_eq!(
        snap.providers[0].models[0].protocol,
        Some(ProtocolKind::SystemOne)
    );
    let configured = store.configured_models();
    assert!(
        configured.is_empty(),
        "expected no configured models on a fresh store: {configured:?}"
    );
    assert_eq!(
        store
            .auto_review_model("custom:local-magpie/openrouter/typesafe/jev-1.14")
            .map(|(_, protocol)| protocol),
        Some(ProtocolKind::SystemOne)
    );

    server_task.abort();
    let _ = server_task.await;
}

#[test]
fn merge_state_decision_models_upgrades_duplicate_deciders_without_leaking_chat() {
    let snapshot = |id: &str, name: &str, protocol: ProtocolKind| ProviderModelSnapshot {
        id: id.into(),
        display_name: name.into(),
        protocol: Some(protocol),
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
        extra_params: None,
        enabled: true,
    };
    let mut gateway_models = vec![snapshot(
        "openrouter/typesafe/jev-1.14",
        "Jev 1.14",
        ProtocolKind::OpenAiChat,
    )];
    let state_models = vec![
        snapshot(
            "openrouter/typesafe/jev-1.14",
            "Jev 1.14 · OpenRouter",
            ProtocolKind::SystemOne,
        ),
        snapshot(
            "openrouter/nvidia/nemotron-3.5-lightning:free",
            "Nemotron",
            ProtocolKind::OpenAiChat,
        ),
    ];
    merge_state_decision_models(&mut gateway_models, state_models);
    assert_eq!(gateway_models.len(), 1);
    assert_eq!(gateway_models[0].protocol, Some(ProtocolKind::SystemOne));
}

const IMAGE_MODELS_STATE_JSON: &str = r#"{"version":"1","providers":{"providers":[
    {
        "id": "grok",
        "name": "Grok",
        "ready": true,
        "drawIds": ["grok-imagine-image", "grok-imagine-image-pro", "hidden-drawer"],
        "drawNames": {
            "grok-imagine-image": "Grok Imagine",
            "grok-imagine-image-pro": "Grok Imagine Quality"
        },
        "hiddenDrawers": ["hidden-drawer"],
        "models": [
            { "id": "grok-4.7", "name": "Grok 4.7", "on": true },
            { "id": "grok-imagine-image", "name": "Grok Imagine", "on": true, "kind": "image" },
            { "id": "grok-extra-image", "name": "Grok Extra", "on": true, "kind": "image" },
            { "id": "grok-off-image", "name": "Grok Off", "on": false, "kind": "image" }
        ]
    },
    {
        "id": "unlisted-drawer",
        "name": "DrawOnly",
        "ready": true,
        "unlisted": true,
        "noModels": true,
        "drawIds": ["flux-pro"],
        "drawNames": { "flux-pro": "Flux Pro" }
    },
    {
        "id": "off-provider",
        "name": "OffProvider",
        "ready": true,
        "off": true,
        "drawIds": ["should-skip"]
    }
],"gateway":{"url":"http://127.0.0.1:3425","groups":[]}}}"#;

#[test]
fn extracts_magpie_image_models_from_providers_state() {
    let parsed = parse_providers_state(IMAGE_MODELS_STATE_JSON).unwrap();
    let image_ids: Vec<(&str, &str)> = parsed
        .image_models
        .iter()
        .map(|m| (m.id.as_str(), m.display_name.as_str()))
        .collect();
    assert_eq!(
        image_ids,
        vec![
            ("grok/grok-imagine-image", "Grok Imagine · Grok"),
            ("grok/grok-imagine-image-pro", "Grok Imagine Quality · Grok"),
            ("grok/grok-extra-image", "Grok Extra · Grok"),
            ("unlisted-drawer/flux-pro", "Flux Pro · DrawOnly"),
        ]
    );
    assert_eq!(
        parsed
            .models
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["grok/grok-4.7"]
    );
}

#[tokio::test]
async fn syncs_magpie_image_models_from_gateway_and_falls_back_to_state() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let gateway_body = Arc::new(Mutex::new(
        r#"{"data":[{"id":"grok/grok-4.7","magpie_label":"Grok 4.7 · Grok"},{"id":"grok/grok-imagine-image","magpie_label":"Grok Imagine · Grok","kind":"image"}]}"#.to_owned(),
    ));
    let body_clone = Arc::clone(&gateway_body);
    let saw_drawers_header = Arc::new(Mutex::new(false));
    let saw_flag = Arc::clone(&saw_drawers_header);
    let server_task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body_ref = Arc::clone(&body_clone);
            let flag_ref = Arc::clone(&saw_flag);
            tokio::spawn(async move {
                let mut buf = [0_u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.to_ascii_lowercase().contains("x-magpie-drawers: 1") {
                    *flag_ref.lock() = true;
                }
                let body = body_ref.lock().clone();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let cache_dir = dir.path().join("cache");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(
        cfg_dir.join("gateway.json"),
        format!(r#"{{"addr":"{addr}"}}"#),
    )
    .unwrap();
    fs::write(
        cache_dir.join("providers-state.json"),
        IMAGE_MODELS_STATE_JSON,
    )
    .unwrap();
    thread::sleep(Duration::from_millis(30));
    fs::write(cfg_dir.join("providers.json"), r#"{"providers":[]}"#).unwrap();

    let store = ProviderStore::at_with_local_magpie(
        dir.path().join("providers.json"),
        cfg_dir.to_str().unwrap(),
        cache_dir.to_str().unwrap(),
    )
    .unwrap();
    store
        .set_provider_enabled(LOCAL_MAGPIE_PROVIDER_ID, Toggle::Enabled)
        .await
        .unwrap();
    let snap = store.sync_local_magpie().await.unwrap();
    assert!(*saw_drawers_header.lock());

    let img_models = &snap.providers[0]
        .local_magpie
        .as_ref()
        .unwrap()
        .image_models;
    assert_eq!(img_models.len(), 1);
    assert_eq!(img_models[0].id, "grok/grok-imagine-image");
    assert_eq!(img_models[0].display_name, "Grok Imagine · Grok");
    assert_eq!(
        store
            .configured_models()
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec!["custom:local-magpie/grok/grok-4.7"]
    );
    assert!(
        store
            .model("custom:local-magpie/grok/grok-imagine-image")
            .is_none()
    );
    assert!(
        store
            .auto_review_model("custom:local-magpie/grok/grok-imagine-image")
            .is_none()
    );

    // When gateway returns no image models, fall back to providers-state.json image models.
    *gateway_body.lock() =
        r#"{"data":[{"id":"grok/grok-4.7","magpie_label":"Grok 4.7 · Grok"}]}"#.to_owned();
    let fallback_snap = store.sync_local_magpie().await.unwrap();
    let fallback_imgs = &fallback_snap.providers[0]
        .local_magpie
        .as_ref()
        .unwrap()
        .image_models;
    assert_eq!(fallback_imgs.len(), 4);

    server_task.abort();
    let _ = server_task.await;
}

fn assert_local_magpie_overlay(snap: &crate::providers::ProvidersSnapshotData, op: &str) {
    let local = snap
        .providers
        .iter()
        .find(|p| p.kind == crate::providers::ProviderKind::LocalMagpie)
        .unwrap_or_else(|| panic!("{op}: LocalMagpie missing from snapshot"));
    assert!(
        local.local_magpie.is_some(),
        "{op}: LocalMagpie status overlay missing"
    );
    assert_eq!(
        local.models.len(),
        1,
        "{op}: LocalMagpie live models missing"
    );
    assert_eq!(local.models[0].id, "tokensmith/claude-opus-5-5");
}

#[tokio::test]
async fn custom_provider_writes_preserve_local_magpie_live_overlay() {
    use crate::providers::{AddModelInput, CallIdPolicy, ModelUpdate, Toggle};

    let (_dir, store, _local_pid) = setup_temp_local_magpie_store(None).await;
    let assert_overlay = assert_local_magpie_overlay;

    let (custom_id, snap) = store
        .create_provider(
            "Acme",
            "https://acme.example/v1",
            ProtocolKind::OpenAiChat,
            Some("k1"),
            Some("sk-111111111"),
        )
        .unwrap();
    assert_overlay(&snap, "create_provider");

    let snap = store
        .update_provider(
            &custom_id,
            "Acme Updated",
            "https://acme.example/v2",
            ProtocolKind::OpenAiResponses,
        )
        .unwrap();
    assert_overlay(&snap, "update_provider");

    let snap = store.add_key(&custom_id, "k2", "sk-222222222").unwrap();
    assert_overlay(&snap, "add_key");
    let key_id = snap
        .providers
        .iter()
        .find(|p| p.id == custom_id)
        .unwrap()
        .keys[1]
        .id
        .clone();

    let snap = store
        .update_key(&custom_id, &key_id, "k2-renamed", None)
        .unwrap();
    assert_overlay(&snap, "update_key");

    let snap = store
        .set_key_enabled(&custom_id, &key_id, Toggle::Disabled)
        .unwrap();
    assert_overlay(&snap, "set_key_enabled");

    let snap = store.remove_key(&custom_id, &key_id).unwrap();
    assert_overlay(&snap, "remove_key");

    let snap = store
        .add_models(
            &custom_id,
            vec![AddModelInput {
                id: "gpt-5".into(),
                display_name: "GPT-5".into(),
                ..AddModelInput::default()
            }],
        )
        .unwrap();
    assert_overlay(&snap, "add_models");

    let snap = store
        .update_models(
            &custom_id,
            vec![ModelUpdate {
                model_id: "gpt-5".into(),
                display_name: "GPT-5 Pro".into(),
                protocol: None,
                images: false,
                max_output_tokens: None,
                context_window: None,
                price: None,
                efforts: None,
                default_context: None,
                default_effort: None,
                fast: true,
                default_fast: false,
                call_id_policy: CallIdPolicy::default(),
                system_prompt: None,
                headers: Vec::new(),
                extra_params: None,
            }],
        )
        .unwrap();
    assert_overlay(&snap, "update_models");

    let snap = store
        .set_model_enabled(&custom_id, "gpt-5", Toggle::Disabled)
        .unwrap();
    assert_overlay(&snap, "set_model_enabled");

    let snap = store
        .set_models_enabled(&custom_id, &["gpt-5".into()], Toggle::Enabled)
        .unwrap();
    assert_overlay(&snap, "set_models_enabled");

    let snap = store.remove_model(&custom_id, "gpt-5").unwrap();
    assert_overlay(&snap, "remove_model");
}
