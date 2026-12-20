use std::{
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use tokio::{
    net::TcpListener,
    sync::{watch, Mutex},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

mod external;

pub use crate::calls::CursorWindow;
pub use crate::local_app::{RemoteSshHost, RemoteSshRemoveResult, RemoteSshStatus};
use crate::{
    api::cursor::{self, CursorApi},
    control::ControlService,
    cursor::transport::InferenceBudget,
    local_app::{CursorHarness, CursorHarnessStatus},
    network::NetworkClients,
    provider::{Provider, ProviderRouter},
    store::{Credentials, Store},
    Config, Error, Result,
};
pub use external::ExternalApiState;

pub struct DesktopGateway {
    budget: InferenceBudget,
    control: ControlService,
    provider: Arc<dyn Provider>,
    store: Store,
    harness: CursorHarness,
    cursor: CursorApi,
    cursor_accepting: Arc<AtomicBool>,
    service_addr: SocketAddr,
    service_stop: CancellationToken,
    service_task: Mutex<Option<JoinHandle<()>>>,
    external: external::ExternalApi,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorStatus {
    pub enabled: bool,
    pub editor_inference_observed: bool,
    pub editor_unsupported_mode: bool,
}

async fn ensure_previous_desktop_exited(data_dir: &Path) -> Result<()> {
    let marker = data_dir.join("desktop-instance.port");
    let port = match tokio::fs::read_to_string(&marker).await {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(value) => value.trim().parse::<u16>().map_err(|_| {
            Error::Store("cannot verify whether the previous desktop is still running".into())
        })?,
    };
    if port == 0 {
        let _ = tokio::fs::remove_file(&marker).await;
        return Ok(());
    }
    let probe = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    match tokio::time::timeout(Duration::from_secs(5), probe).await {
        Ok(Err(error)) if error.kind() == ErrorKind::ConnectionRefused => {
            let _ = tokio::fs::remove_file(&marker).await;
            Ok(())
        }
        _ => Err(Error::Store(
            "close the previous Cursor BYOK desktop before upgrading".into(),
        )),
    }
}

async fn bind_internal_service(desired_port: u16) -> Result<(TcpListener, SocketAddr)> {
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, desired_port)).await {
        Ok(listener) => listener,
        Err(error) if desired_port != 0 => {
            tracing::warn!(
                desired_port,
                %error,
                "configured Cursor service port unavailable; selecting an automatic loopback port"
            );
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?
        }
        Err(error) => return Err(error.into()),
    };
    let addr = listener.local_addr()?;
    Ok((listener, addr))
}

impl DesktopGateway {
    pub async fn open(
        data_dir: &Path,
        version: String,
        changes: watch::Sender<()>,
    ) -> Result<Self> {
        Self::start(data_dir, version, changes, None).await
    }

    pub async fn open_with_credentials(
        data_dir: &Path,
        version: String,
        changes: watch::Sender<()>,
        credentials: Credentials,
    ) -> Result<Self> {
        Self::start(data_dir, version, changes, Some(credentials)).await
    }

    async fn start(
        data_dir: &Path,
        version: String,
        changes: watch::Sender<()>,
        credentials: Option<Credentials>,
    ) -> Result<Self> {
        ensure_previous_desktop_exited(data_dir).await?;
        let mut config = Config::desktop_in(data_dir.to_path_buf())?;
        config.app_version = version;
        if let Some(credentials) = credentials {
            config.credentials = credentials;
        }
        let mut store = Store::for_config(&config).await?;
        store.reconcile_default_model().await?;
        store.call_changes = changes;

        let clients = NetworkClients::new(store.clone());
        let provider: Arc<ProviderRouter> = Arc::new(ProviderRouter::new(
            store.clone(),
            clients.clone(),
            config.provider_request_timeout,
            config.provider_stream_idle_timeout,
        ));
        let budget = InferenceBudget::default();
        let harness =
            CursorHarness::in_directory_with_clients(store.clone(), clients.clone(), data_dir);
        let cursor_accepting = Arc::new(AtomicBool::new(true));
        let gate = cursor::TakeoverGate::shared(cursor_accepting.clone(), harness.active_flag());
        let control = ControlService::with_harness(
            store.clone(),
            provider.clone(),
            clients.clone(),
            harness.clone(),
        );
        let cursor = cursor::router_in_directory(
            store.clone(),
            provider.clone(),
            clients.clone(),
            budget.clone(),
            data_dir,
            gate,
        );

        let desired_service_port = store.port_settings().await?.service_port;
        let (listener, bound_service_addr) = bind_internal_service(desired_service_port).await?;
        if bound_service_addr.port() != desired_service_port {
            store.set_service_port(bound_service_addr.port()).await?;
        }
        let service_stop = CancellationToken::new();
        let graceful = service_stop.clone();
        let router = cursor.router();
        let service_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    graceful.cancelled().await;
                })
                .await;
        });

        harness.set_backend_addr(bound_service_addr);
        if let Err(err) = harness.restore_if_enabled().await {
            tracing::warn!(%err, "Cursor takeover restore skipped on startup");
        }

        let gateway = Self {
            external: external::ExternalApi::new(&store, &clients, &config),
            budget,
            control,
            provider,
            store,
            harness,
            cursor,
            cursor_accepting,
            service_addr: bound_service_addr,
            service_stop,
            service_task: Mutex::new(Some(service_task)),
        };
        gateway.auto_start_external_api().await;
        Ok(gateway)
    }

    pub fn control(&self) -> &ControlService {
        &self.control
    }

    #[cfg(test)]
    pub(crate) fn service_addr(&self) -> SocketAddr {
        self.service_addr
    }

    #[cfg(test)]
    pub(crate) fn cursor_router(&self) -> axum::Router {
        self.cursor.router()
    }

    pub async fn cursor_harness_status(&self) -> Result<CursorHarnessStatus> {
        self.harness.status().await
    }

    pub async fn initialize_ca(&self) -> Result<CursorHarnessStatus> {
        let status = self.harness.initialize_ca().await?;
        if self.harness.is_active() {
            self.cursor_accepting.store(true, Ordering::Release);
        }
        self.store.call_changes.send_replace(());
        Ok(status)
    }

    pub async fn remote_ssh_hosts(&self) -> Result<Vec<RemoteSshHost>> {
        self.harness.remote_ssh_hosts().await
    }

    pub async fn configure_remote_ssh(&self, alias: &str) -> Result<RemoteSshHost> {
        self.harness.configure_remote_ssh(alias).await
    }

    pub async fn remove_remote_ssh(&self, alias: &str) -> Result<RemoteSshRemoveResult> {
        self.harness.remove_remote_ssh(alias).await
    }

    pub async fn set_cursor_enabled(&self, enabled: bool) -> Result<CursorHarnessStatus> {
        if !enabled {
            self.cursor_accepting.store(false, Ordering::Release);
            let result = self.harness.set_enabled(false).await;
            self.cursor.inference().reset().await;
            self.store.call_changes.send_replace(());
            return result;
        }
        let status = self.harness.set_enabled(true).await?;
        self.cursor.inference().reset().await;
        self.cursor_accepting.store(true, Ordering::Release);
        self.store.call_changes.send_replace(());
        Ok(status)
    }

    pub fn cursor_status(&self) -> CursorStatus {
        let _ = self.service_addr;
        CursorStatus {
            enabled: self.harness.is_active(),
            editor_inference_observed: self.cursor.inference().inference_observed(),
            editor_unsupported_mode: self.cursor.inference().unsupported_mode(),
        }
    }

    pub async fn cursor_restarted(&self, _window: CursorWindow) {
        self.cursor.inference().reset().await;
        self.store.call_changes.send_replace(());
    }

    pub async fn shutdown(&self) {
        self.cursor_accepting.store(false, Ordering::Release);
        let _ = self.harness.stop_for_shutdown().await;
        let _ = self.external.stop(&self.store.call_changes).await;
        self.service_stop.cancel();
        self.cursor.shutdown().await;
        if let Some(mut task) = self.service_task.lock().await.take() {
            if tokio::time::timeout(Duration::from_secs(5), &mut task)
                .await
                .is_err()
            {
                tracing::warn!("Cursor internal service did not exit within 5s; aborting");
                task.abort();
                let _ = task.await;
            }
        }
        self.store.close().await;
    }

    pub async fn close(self) {
        self.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cursor::protocol::{
            connect,
            proto::{agent::v1 as agent, aiserver::v1 as ai, inference as pb},
        },
        model::{ModelConfigInput, ModelType, OPENAI_CHAT_ENDPOINT},
    };
    use axum::{
        body::{to_bytes, Body},
        http::{header, Request, StatusCode},
        routing::post,
        Router,
    };
    use futures_util::StreamExt;
    use prost::Message;
    use tower::ServiceExt;

    async fn open(directory: &tempfile::TempDir) -> DesktopGateway {
        DesktopGateway::open(directory.path(), "test".into(), Default::default())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn open_binds_internal_service_with_addr_in_use_fallback_and_skips_missing_ca() {
        let directory = tempfile::tempdir().unwrap();
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let occupied_port = occupied.local_addr().unwrap().port();

        let first = open(&directory).await;
        assert!(first.service_addr().port() >= 1024);
        assert!(!first.cursor_status().enabled);
        let harness = first.cursor_harness_status().await.unwrap();
        assert!(matches!(harness.ca, crate::local_app::CaState::Missing));
        first.store.set_service_port(occupied_port).await.unwrap();
        first.shutdown().await;

        let reopened = open(&directory).await;
        assert_ne!(reopened.service_addr().port(), occupied_port);
        assert_eq!(
            reopened.store.port_settings().await.unwrap().service_port,
            reopened.service_addr().port()
        );
        let health = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!(
                "http://{}/__byok-api__/healthz",
                reopened.service_addr()
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::NO_CONTENT);
        reopened.shutdown().await;
    }

    #[tokio::test]
    async fn cursor_status_tracks_local_inference_and_unsupported_runsse_until_restart() {
        let directory = tempfile::tempdir().unwrap();
        let supplier = Router::new().route(
            OPENAI_CHAT_ENDPOINT,
            post(|| async {
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"observed\"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n",
                    ),
                )
            }),
        );
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let supplier_url = format!("http://{}", listener.local_addr().unwrap());
        let supplier_task = tokio::spawn(async move {
            axum::serve(listener, supplier).await.unwrap();
        });

        let gateway = open(&directory).await;
        let models = gateway
            .control()
            .create_models(&[ModelConfigInput {
                sort_order: 1,
                display_name: "Desktop BYOK".into(),
                group_name: None,
                model_type: ModelType::OpenAi,
                base_url: supplier_url,
                use_full_url: false,
                api_key: "test-key".into(),
                tooltip_data: "Desktop BYOK".into(),
                model_id: "gpt-test".into(),
                reasoning_effort: None,
                openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
                openai_extra_params_enabled: false,
                openai_extra_params: serde_json::json!({}),
                custom_headers_enabled: false,
                custom_headers: serde_json::json!({}),
                anthropic_extra_params_enabled: false,
                anthropic_extra_params: serde_json::json!({}),
                context_window_tokens: Some(128_000),
                max_completion_tokens: None,
                anthropic_max_tokens: None,
                anthropic_thinking_effort: None,
                thinking_budget_tokens: None,
            }])
            .await
            .unwrap();
        let router = gateway.cursor_router();
        let local_auth = crate::local_app::local_cursor_authorization();

        // 1. Local-token RunSSE marks unsupported_mode and returns Connect Unimplemented.
        let runsse = router
            .clone()
            .oneshot(
                Request::post("/agent.v1.AgentService/RunSSE")
                    .header(header::AUTHORIZATION, &local_auth)
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(runsse.status(), StatusCode::OK);
        let bytes = to_bytes(runsse.into_body(), 4096).await.unwrap();
        let frames = connect::decode_frames(&bytes).unwrap();
        assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
        let error: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
        assert_eq!(error["error"]["code"], "unimplemented");
        assert!(gateway.cursor_status().editor_unsupported_mode);
        assert!(!gateway.cursor_status().editor_inference_observed);

        // 2. Starting and completing a local BYOK RunInference call clears unsupported_mode
        // and sets editor_inference_observed.
        let request_id = "desktop-observed";
        let start = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-1".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: models[0].model_hash.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        };
        let append = |seqno, payload: pb::RunInferenceClientMessage| {
            let wire = ai::BidiAppendRequest {
                request_id: Some(ai::BidiRequestId {
                    request_id: request_id.into(),
                }),
                append_seqno: seqno,
                data_binary: payload.encode_to_vec(),
                ..Default::default()
            }
            .encode_to_vec();
            let router = router.clone();
            let auth = local_auth.clone();
            async move {
                let response = router
                    .oneshot(
                        Request::post("/aiserver.v1.BidiService/BidiAppend")
                            .header(header::AUTHORIZATION, auth)
                            .header(header::CONTENT_TYPE, "application/proto")
                            .body(Body::from(wire))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
            }
        };
        append(0, start).await;
        assert!(!gateway.cursor_status().editor_unsupported_mode);

        let stream_resp = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::AUTHORIZATION, &local_auth)
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: request_id.into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stream_resp.status(), StatusCode::OK);
        let mut stream = stream_resp.into_body().into_data_stream();
        let _ready = stream.next().await.unwrap().unwrap();

        let invoke = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::InvokeModel(
                pb::RunInferenceInvokeModel {
                    invocation_id: "inv-1".into(),
                    request: Some(pb::InferenceStreamRequest {
                        messages: vec![pb::InferenceCoreMessage {
                            role: 1,
                            content: Some(pb::inference_core_message::Content::Text("hi".into())),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        };
        append(1, invoke).await;
        append(
            2,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::FinishRun(
                    Default::default(),
                )),
            },
        )
        .await;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            if chunk[0] & connect::END_STREAM_FLAG != 0 {
                break;
            }
        }
        assert!(gateway.cursor_status().editor_inference_observed);

        // 3. cursor_restarted resets observation flags.
        gateway.cursor_restarted(CursorWindow::Editor).await;
        assert!(!gateway.cursor_status().editor_inference_observed);
        assert!(!gateway.cursor_status().editor_unsupported_mode);

        gateway.shutdown().await;
        supplier_task.abort();
    }

    #[tokio::test]
    async fn open_automatically_migrates_pre_1016_plaintext_database_and_preserves_catalog_and_calls(
    ) {
        use sqlx::{
            migrate::Migrator,
            sqlite::{SqliteConnectOptions, SqliteJournalMode},
            Connection, SqliteConnection,
        };
        use std::borrow::Cow;

        let all = sqlx::migrate!("./migrations");
        for legacy_version in [1000_i64, 1002_i64] {
            let directory = tempfile::tempdir().unwrap();
            let db_path = directory.path().join("cursor-byok.db");
            let mut connection = SqliteConnection::connect_with(
                &SqliteConnectOptions::new()
                    .filename(&db_path)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal),
            )
            .await
            .unwrap();
            let prefix = Migrator {
                migrations: Cow::Owned(
                    all.iter()
                        .take_while(|entry| entry.version <= legacy_version)
                        .cloned()
                        .collect(),
                ),
                ..Migrator::DEFAULT
            };
            prefix.run_direct(&mut connection).await.unwrap();
            sqlx::raw_sql(
                "INSERT INTO model_configs(
                    model_hash, sort_order, display_name, model_type, base_url, use_full_url,
                    api_key, tooltip_data, model_id, openai_endpoint, created_at_ms, updated_at_ms
                 ) VALUES (
                    'legacy-model-1', 1, 'Legacy GPT', 'openai', 'https://provider.invalid/v1', 0,
                    'legacy-plaintext-key', 'Legacy GPT', 'gpt-legacy', '/v1/responses', 10, 20
                 );
                 INSERT INTO llm_calls(
                    call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
                    provider_url, request_type, request_url, model_id, display_name, status,
                    created_at_ms, message_count, tool_count, detailed
                 ) VALUES (
                    'legacy-call-1', 'run-1', 'conv-1', 0, 'legacy-model-1', 'openai-responses',
                    'https://provider.invalid/v1', 'openai-responses',
                    'https://provider.invalid/v1/responses', 'gpt-legacy', 'Legacy GPT',
                    'completed', 30, 1, 0, 0
                 );
                 INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
                 VALUES ('cursor_takeover_enabled', 'true', 40);",
            )
            .execute(&mut connection)
            .await
            .unwrap();
            if legacy_version >= 1001 {
                sqlx::raw_sql(
                    "INSERT INTO model_channels(
                        channel_id, name, protocol, base_url, use_full_url, api_key,
                        created_at_ms, updated_at_ms
                     ) VALUES (
                        'legacy-00000001', 'Legacy', 'openai-responses',
                        'https://provider.invalid/v1', 0, 'legacy-plaintext-key', 10, 20
                     );
                     INSERT INTO channel_models(
                        model_hash, channel_id, model_id, selected, sort_order, created_at_ms
                     ) VALUES ('legacy-model-1', 'legacy-00000001', 'gpt-legacy', 1, 1, 10);",
                )
                .execute(&mut connection)
                .await
                .unwrap();
            }
            connection.close().await.unwrap();

            let gateway = DesktopGateway::open(directory.path(), "test".into(), Default::default())
                .await
                .unwrap();
            let (channels, models) = gateway.control().channel_catalog().await.unwrap();
            assert_eq!(channels.len(), 1);
            assert!(channels[0].has_enabled_grant);
            assert_eq!(models.len(), 1);
            assert_eq!(models[0].model_hash, "legacy-model-1");
            assert_eq!(models[0].model_id, "gpt-legacy");
            let storage = gateway.control().statistics_storage().await.unwrap();
            assert_eq!(storage.call_count, 1);
            let backups = gateway.control().upgrade_backups().await.unwrap();
            assert_eq!(backups.len(), 1);
            assert!(!gateway.cursor_status().enabled);
            gateway.shutdown().await;
        }
    }

    #[tokio::test]
    async fn ensure_previous_desktop_exited_deletes_stale_port_marker() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("desktop-instance.port");

        // Port 0 marker is stale and removed.
        std::fs::write(&marker, "0").unwrap();
        ensure_previous_desktop_exited(directory.path())
            .await
            .unwrap();
        assert!(!marker.exists());

        // Closed port marker gets ConnectionRefused and is removed.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        std::fs::write(&marker, port.to_string()).unwrap();
        ensure_previous_desktop_exited(directory.path())
            .await
            .unwrap();
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn takeover_gate_rejects_proxied_and_disabled_cursor_requests_immediately() {
        let directory = tempfile::tempdir().unwrap();
        let gateway = open(&directory).await;
        let router = gateway.cursor_router();
        let local_auth = crate::local_app::local_cursor_authorization();

        // While proxy is inactive, requests tagged as proxy-forwarded are rejected immediately.
        let proxied = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.NetworkService/IsConnected")
                    .header(
                        crate::api::cursor::proxy::UPSTREAM_URL_HEADER,
                        "https://api2.cursor.sh/aiserver.v1.NetworkService/IsConnected",
                    )
                    .header(header::AUTHORIZATION, &local_auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(proxied.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Once explicitly disabled, even direct Cursor routes reject immediately while healthz stays 204.
        gateway.set_cursor_enabled(false).await.unwrap();
        for path in [
            "/aiserver.v1.NetworkService/IsConnected",
            "/aiserver.v1.AiService/AvailableModels",
            "/agent.v1.AgentService/RunSSE",
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::post(path)
                        .header(header::AUTHORIZATION, &local_auth)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "disabled takeover must reject {path}"
            );
        }
        let health = router
            .oneshot(
                Request::get("/__byok-api__/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::NO_CONTENT);
        gateway.shutdown().await;
    }

    #[tokio::test]
    async fn open_reconciles_default_model_on_startup() {
        let directory = tempfile::tempdir().unwrap();
        let first = open(&directory).await;
        let models = first
            .control()
            .create_models(&[ModelConfigInput {
                sort_order: 1,
                display_name: "Startup Default".into(),
                group_name: None,
                model_type: ModelType::OpenAi,
                base_url: "https://provider.invalid/v1".into(),
                use_full_url: false,
                api_key: "test-key".into(),
                tooltip_data: "Startup Default".into(),
                model_id: "gpt-startup".into(),
                reasoning_effort: None,
                openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
                openai_extra_params_enabled: false,
                openai_extra_params: serde_json::json!({}),
                custom_headers_enabled: false,
                custom_headers: serde_json::json!({}),
                anthropic_extra_params_enabled: false,
                anthropic_extra_params: serde_json::json!({}),
                context_window_tokens: Some(128_000),
                max_completion_tokens: None,
                anthropic_max_tokens: None,
                anthropic_thinking_effort: None,
                thinking_budget_tokens: None,
            }])
            .await
            .unwrap();
        first.store.set_default_model_id(None).await.unwrap();
        assert_eq!(first.control().default_model_id().await.unwrap(), None);
        first.shutdown().await;

        let reopened = open(&directory).await;
        assert_eq!(
            reopened
                .control()
                .default_model_id()
                .await
                .unwrap()
                .as_deref(),
            Some(models[0].model_hash.as_str())
        );
        reopened.shutdown().await;
    }
}
