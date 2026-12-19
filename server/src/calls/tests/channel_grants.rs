#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
use std::{collections::HashSet, convert::Infallible, fs::DirBuilder, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{header, HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::{
    api::byok,
    control::ControlService,
    model::{ChannelInput, ChannelSummary, ProviderType, SelectionReason, SendState},
    network::NetworkClients,
    provider::ProviderRouter,
    store::{Credentials, ExternalApiSettings, ProxyMode, ProxySettingsInput, Store},
};

const PRIMARY_KEY: &str = "fixture-channel-one";
const REPLACED_KEY: &str = "fixture-channel-one-replaced";
const PEER_KEY: &str = "fixture-channel-peer";
const CLIENT: &str = "fixture-external-client-key-00001";
const TIMEOUT: Duration = Duration::from_secs(5);

type Gate = mpsc::Sender<()>;
type Delivery = (String, String, bool);

fn upstream(deliveries: mpsc::Sender<Delivery>, gates: mpsc::Sender<Gate>) -> Router {
    let handler = move |headers: HeaderMap, Json(body): Json<Value>| {
        let deliveries = deliveries.clone();
        let gates = gates.clone();
        async move {
            let key = headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .unwrap_or_default()
                .to_owned();
            let model = body["model"].as_str().unwrap_or_default().to_owned();
            let stream = body["stream"] == true;
            deliveries.try_send((key, model, stream)).unwrap();
            assert!(!headers.contains_key("x-api-key"));
            assert!(!headers.contains_key("api-key"));
            assert!(!headers.contains_key(header::COOKIE));
            gated_stream(gates).await
        }
    };
    Router::new().route("/v1/chat/completions", post(handler))
}

async fn gated_stream(gates: mpsc::Sender<Gate>) -> Response {
    let (gate, mut steps) = mpsc::channel(1);
    assert!(gates.try_send(gate).is_ok());
    if steps.recv().await.is_none() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let chunks = async_stream::stream! {
        let first = json!({
            "model":"served", "choices":[{"delta":{"content":"partial"}}],
            "usage":{"prompt_tokens":7,"completion_tokens":2,"total_tokens":9}
        });
        yield Ok::<_, Infallible>(format!("data: {first}\n\n"));
        if steps.recv().await.is_some() {
            let last = json!({
                "model":"served", "choices":[{"delta":{"content":"tail"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":7,"completion_tokens":5,"total_tokens":12}
            });
            yield Ok(format!("data: {last}\n\ndata: [DONE]\n\n"));
        }
    };
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        Body::from_stream(chunks),
    )
        .into_response()
}

struct Fixture {
    control: ControlService,
    router: Router,
    shutdown: CancellationToken,
    store: Store,
    primary: ChannelSummary,
    calls: HashSet<String>,
    deliveries: mpsc::Receiver<Delivery>,
    gates: mpsc::Receiver<Gate>,
    _servers: JoinSet<()>,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let mount = root.join("credentials");
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.recursive(true).create(&mount).unwrap();
        let database = format!("sqlite://{}", root.join("calls.db").display());
        let store = Store::connect_with_credentials(&database, Credentials::provision(mount))
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (sender, deliveries) = mpsc::channel(8);
        let (gate_tx, gates) = mpsc::channel(4);
        let mock = upstream(sender, gate_tx);
        let mut servers = JoinSet::new();
        servers.spawn(async move { axum::serve(listener, mock).await.unwrap() });
        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: origin.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        store
            .set_external_api_settings(ExternalApiSettings {
                enabled: true,
                port: 0,
                api_key: CLIENT.into(),
            })
            .await
            .unwrap();
        let clients = NetworkClients::new(store.clone());
        let timeout = TIMEOUT * 4;
        let provider = Arc::new(ProviderRouter::new(
            store.clone(),
            clients.clone(),
            timeout,
            timeout,
        ));
        let control =
            ControlService::in_directory(store.clone(), provider.clone(), clients.clone(), root);
        let shutdown = CancellationToken::new();
        let native = byok::NativeForwarder::new(store.clone(), clients, timeout, timeout);
        let router = byok::router(store.clone(), provider, Some(native), shutdown.clone());
        for (name, key, model) in [("lab", PRIMARY_KEY, "alpha"), ("peer", PEER_KEY, "beta")] {
            control
                .save_channel(
                    ChannelInput {
                        id: None,
                        name: name.into(),
                        protocol: ProviderType::OpenAiChat,
                        base_url: format!("{origin}/v1"),
                        use_full_url: false,
                        api_key: key.into(),
                    },
                    &[model.into()],
                )
                .await
                .unwrap();
        }
        let primary = control
            .channel_catalog()
            .await
            .unwrap()
            .0
            .into_iter()
            .find(|channel| channel.name == "lab")
            .unwrap();
        Self {
            control,
            router,
            shutdown,
            store,
            primary,
            calls: HashSet::new(),
            deliveries,
            gates,
            _servers: servers,
            _directory: directory,
        }
    }

    async fn replace_primary_key(&mut self, key: &str) {
        let input = ChannelInput {
            id: Some(self.primary.id.clone()),
            name: self.primary.name.clone(),
            protocol: self.primary.protocol,
            base_url: self.primary.base_url.clone(),
            use_full_url: self.primary.use_full_url,
            api_key: key.into(),
        };
        self.control
            .save_channel_draft(input, &["alpha".into()], &self.primary.revision)
            .await
            .unwrap();
        self.primary = self
            .control
            .channel_catalog()
            .await
            .unwrap()
            .0
            .into_iter()
            .find(|channel| channel.id == self.primary.id)
            .unwrap();
    }

    async fn new_record(&mut self) -> crate::model::LlmCallSummary {
        let calls = self.store.llm_calls(32).await.unwrap();
        assert_eq!(calls.len(), self.calls.len() + 1);
        calls
            .into_iter()
            .find(|call| self.calls.insert(call.call_id.clone()))
            .unwrap()
    }
}

async fn consume(
    router: Router,
    path: &'static str,
    public_model: &'static str,
    partial: oneshot::Sender<()>,
) -> bool {
    let body = json!({
        "model": public_model, "stream": true, "max_tokens": 32,
        "messages": [{"role":"user","content":"hello"}]
    });
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-api-key", CLIENT)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    if response.status() == StatusCode::SERVICE_UNAVAILABLE {
        return false;
    }
    assert_eq!(response.status(), StatusCode::OK);
    let mut events = response.into_body().into_data_stream().eventsource();
    let mut partial = Some(partial);
    let mut tail = false;
    let mut completed = false;
    while let Some(event) = events.next().await {
        let event = event.unwrap();
        if event.data == "[DONE]" || event.event == "message_stop" {
            assert!(!completed);
            completed = true;
            continue;
        }
        let data: Value = serde_json::from_str(&event.data).unwrap();
        let text = data
            .pointer("/choices/0/delta/content")
            .or_else(|| data.pointer("/delta/text"))
            .and_then(Value::as_str);
        match text {
            Some("partial") => partial.take().unwrap().send(()).unwrap(),
            Some("tail") => {
                assert!(partial.is_none() && !tail && !completed);
                tail = true;
            }
            Some(_) => panic!("unexpected stream content"),
            None => {}
        }
    }
    assert_eq!(tail, completed);
    completed
}

struct Flight {
    gate: Gate,
    result: JoinHandle<bool>,
    id: String,
    received_text: bool,
}

impl Flight {
    async fn start(
        fixture: &mut Fixture,
        path: &'static str,
        public_model: &'static str,
        expected_key: &str,
        expected_model: &str,
        received_text: bool,
    ) -> Self {
        let (partial, visible) = oneshot::channel();
        let result = tokio::spawn(consume(fixture.router.clone(), path, public_model, partial));
        let gate = fixture.gates.recv().await.unwrap();
        assert_eq!(
            fixture.deliveries.try_recv().unwrap(),
            (expected_key.to_owned(), expected_model.to_owned(), true)
        );
        if received_text {
            gate.send(()).await.unwrap();
            visible.await.unwrap();
        }
        let call = fixture.new_record().await;
        assert_eq!(call.model_id, expected_model);
        assert_eq!(call.selection_reason, Some(SelectionReason::PublicName));
        Self {
            gate,
            result,
            id: call.call_id,
            received_text,
        }
    }

    async fn check(&self, store: &Store, status: &str) {
        let call = store.llm_call(&self.id).await.unwrap().unwrap();
        let attempts = store.llm_call_attempts(&self.id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert!(attempt.channel_grant_id.is_some());
        assert_eq!(call.status, status);
        assert_eq!(attempt.status, status);
        assert_eq!(call.finished_at_ms.is_some(), status != "running");
        assert_eq!(attempt.finished_at_ms, call.finished_at_ms);
        assert!(call.error_kind.is_none() && attempt.error_kind.is_none());
        if self.received_text {
            let output = if status == "completed" { 5 } else { 2 };
            assert_eq!(call.send_state, SendState::ResponseReceived);
            assert_eq!(call.http_status, Some(200));
            assert_eq!(call.input_tokens, Some(7));
            assert_eq!(call.output_tokens, Some(output));
            assert_eq!(call.total_tokens, Some(7 + output));
        } else {
            assert_eq!(call.send_state, SendState::SendStarted);
            assert!(call.http_status.is_none() && call.usage.is_none());
        }
    }
}

async fn check_replacement_isolation(received_text: bool) {
    let mut fixture = Fixture::new().await;
    let (primary_path, peer_path) = if received_text {
        ("/byok/v1/chat/completions", "/byok/v1/messages")
    } else {
        ("/byok/v1/messages", "/byok/v1/chat/completions")
    };
    timeout(TIMEOUT * 2, async {
        let mut held = Flight::start(
            &mut fixture,
            primary_path,
            "lab/alpha",
            PRIMARY_KEY,
            "alpha",
            received_text,
        )
        .await;
        let mut live =
            Flight::start(&mut fixture, peer_path, "peer/beta", PEER_KEY, "beta", true).await;
        held.check(&fixture.store, "running").await;
        live.check(&fixture.store, "running").await;
        fixture.replace_primary_key(REPLACED_KEY).await;
        assert!(!(&mut held.result).await.unwrap());
        held.gate.closed().await;
        held.check(&fixture.store, "cancelled").await;
        assert!(!fixture.shutdown.is_cancelled());
        assert!(!live.result.is_finished() && !live.gate.is_closed());
        live.check(&fixture.store, "running").await;
        live.gate.send(()).await.unwrap();
        assert!((&mut live.result).await.unwrap());
        live.check(&fixture.store, "completed").await;

        let mut next = Flight::start(
            &mut fixture,
            primary_path,
            "lab/alpha",
            REPLACED_KEY,
            "alpha",
            true,
        )
        .await;
        next.gate.send(()).await.unwrap();
        assert!((&mut next.result).await.unwrap());
        next.check(&fixture.store, "completed").await;
        assert!(fixture.deliveries.is_empty() && fixture.gates.is_empty());
    })
    .await
    .expect("key replacement cancellation must not wait for the provider deadline");
    fixture.store.close().await;
}

#[tokio::test]
async fn replacing_key_while_waiting_for_headers_cancels_only_that_channel() {
    check_replacement_isolation(false).await;
}

#[tokio::test]
async fn replacing_key_during_sse_preserves_partial_usage_and_peer_channel() {
    check_replacement_isolation(true).await;
}
