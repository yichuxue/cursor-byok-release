use super::run_inference_tests::{router_with_upstream, temp_store, FakeProvider};
use super::*;
use crate::{
    app::{CursorWindow, DesktopGateway},
    control::ControlService,
    model::{
        ChannelInput, LlmCallAttempt, LlmCallSummary, ProviderType, SelectionReason, SendState,
    },
    network::NetworkClients,
    provider::ProviderRouter,
    store::{
        CommitSettings, Credentials, ModelLimits, ModelPricing, TabMode, TabSettings,
        TokenPricingSettings,
    },
    Config,
};
use axum::http::{Method, Uri};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{self, Duration},
};
use tower::ServiceExt;

async fn serve(app: Router) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

async fn upstream(
    name: &'static str,
    requests: mpsc::UnboundedSender<(&'static str, String, Bytes)>,
) -> (String, JoinHandle<()>) {
    let app = Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| async move {
            assert_eq!(method, Method::POST);
            assert_eq!(headers[header::CONTENT_TYPE], "application/proto");
            requests.send((name, uri.to_string(), body)).unwrap();
            name
        },
    );
    serve(app).await
}

fn commit_body() -> Bytes {
    connect::encode_message(&ai::WriteGitCommitMessageRequest {
        diffs: vec!["diff --git a/demo.rs b/demo.rs".into()],
        ..Default::default()
    })
    .unwrap()
}

async fn post_proto(router: &Router, path: &str, body: Bytes) -> Bytes {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/proto")
        .body(Body::from(body))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    to_bytes(response.into_body(), 4096).await.unwrap()
}

fn test_services(
    store: &Store,
    config: &Config,
    data_dir: &Path,
) -> (Arc<ProviderRouter>, ControlService) {
    let clients = NetworkClients::new(store.clone());
    let provider = Arc::new(ProviderRouter::new(
        store.clone(),
        clients.clone(),
        config.provider_request_timeout,
        config.provider_stream_idle_timeout,
    ));
    let control = ControlService::in_directory(store.clone(), provider.clone(), clients, data_dir);
    (provider, control)
}

#[tokio::test]
async fn direct_commit_uses_cursor_while_completion_uses_custom_tab() {
    let (_directory, store) = temp_store().await;
    let (requests, mut received) = mpsc::unbounded_channel();
    let (cursor, cursor_server) = upstream("cursor", requests.clone()).await;
    let (tab, tab_server) = upstream("tab", requests).await;
    store
        .set_tab_settings(TabSettings {
            mode: TabMode::Custom,
            address: tab,
        })
        .await
        .unwrap();
    let (router, inference) =
        router_with_upstream(store.clone(), Arc::new(FakeProvider::default()), cursor);
    let commit_path = "/aiserver.v1.AiService/WriteGitCommitMessage?request=commit";
    let commit = commit_body();
    let tab_path = "/aiserver.v1.AiService/StreamCpp?request=tab";
    let completion = Bytes::from_static(b"\x0a\x03tab");
    let commit_response = post_proto(&router, commit_path, commit.clone()).await;
    let tab_response = post_proto(&router, tab_path, completion.clone()).await;

    inference.shutdown().await;
    cursor_server.abort();
    tab_server.abort();
    store.close().await;

    assert_eq!(
        received.try_recv().unwrap(),
        ("cursor", commit_path.into(), commit)
    );
    assert_eq!(
        received.try_recv().unwrap(),
        ("tab", tab_path.into(), completion)
    );
    assert!(received.is_empty());
    assert_eq!(commit_response, "cursor");
    assert_eq!(tab_response, "tab");
}

#[derive(Clone, Copy)]
enum CommitEnd {
    Complete,
    Truncated,
    Empty,
    Filtered,
    Tool,
    Timeout,
    Shutdown,
}

fn supplier(requests: mpsc::UnboundedSender<Bytes>, end: CommitEnd) -> Router {
    Router::new().route(
        "/v1/chat/completions",
        post(move |body: Bytes| async move {
            requests.send(body).unwrap();
            let stream = async_stream::stream! {
                yield Ok::<_, std::convert::Infallible>("data: {\"usage\":{\"prompt_tokens\":10,\"prompt_tokens_details\":{\"cached_tokens\":4}}}\n\n");
                if matches!(end, CommitEnd::Empty) {
                    yield Ok("data: {\"choices\":[{\"delta\":{\"content\":\"Commit message:  \"}}]}\n\n");
                } else {
                    yield Ok("data: {\"choices\":[{\"delta\":{\"content\":\"fix: demo\"}}]}\n\n");
                }
                match end {
                    CommitEnd::Timeout | CommitEnd::Shutdown => std::future::pending::<()>().await,
                    CommitEnd::Tool => yield Ok("data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"tool\",\"function\":{\"name\":\"demo\"}}]}}]}\n\n"),
                    CommitEnd::Filtered => yield Ok("data: {\"choices\":[{\"finish_reason\":\"content_filter\"}]}\n\n"),
                    CommitEnd::Truncated => yield Ok("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n"),
                    CommitEnd::Complete | CommitEnd::Empty => yield Ok("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"),
                }
                yield Ok(concat!(
                    "data: {\"choices\":[],\"usage\":{\"completion_tokens\":3}}\n\n",
                    "data: [DONE]\n\n",
                ));
            };
            Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(stream))
                .unwrap()
        }),
    )
}

async fn wait_for_call(control: &ControlService, ready: impl Fn(&LlmCallSummary) -> bool) {
    time::timeout(Duration::from_secs(5), async {
        loop {
            let calls = control.calls(1).await.unwrap();
            if calls.first().is_some_and(|row| ready(&row.call)) {
                break;
            }
            time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("commit call did not reach the expected state");
}

pub(super) async fn configure_commit(control: &ControlService, url: &str) -> String {
    control
        .save_channel(
            ChannelInput {
                id: None,
                name: "Commit tests".into(),
                protocol: ProviderType::OpenAiChat,
                base_url: url.to_owned(),
                use_full_url: false,
                api_key: "unused".into(),
            },
            &["test-model".into()],
        )
        .await
        .unwrap();
    let (_, mut models) = control.channel_catalog().await.unwrap();
    let model = models.pop().unwrap();
    control
        .set_commit_settings(CommitSettings {
            model_id: model.model_hash.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    control
        .set_model_pricing(
            &model.model_hash,
            ModelPricing::Custom(TokenPricingSettings {
                input_per_million: 3.0,
                output_per_million: 8.0,
                cache_read_per_million: 1.0,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    model.model_hash
}

pub(super) async fn set_commit_limits(control: &ControlService, window: u64) {
    let model = control.channel_catalog().await.unwrap().1.remove(0);
    control
        .set_model_limits(
            &model.model_hash,
            &model.test_version,
            ModelLimits {
                context_window_tokens: Some(window),
                max_output_tokens: Some(128),
            },
        )
        .await
        .unwrap();
}

pub(super) async fn check_commit_limit(control: &ControlService, body: &serde_json::Value) {
    assert_eq!(body["max_completion_tokens"], 128);
    assert!(body.get("max_tokens").is_none());
    let calls = control.calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].route, "git_commit");
    assert!(!calls[0].call.detailed);
    let attempts = control.call_attempts(&calls[0].call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].send_state, SendState::ResponseReceived);
    assert_eq!(
        attempts[0].max_output_tokens,
        body["max_completion_tokens"].as_i64()
    );
}

fn commit_request() -> Request<Body> {
    Request::post(commit_message::PATH)
        .header(header::CONTENT_TYPE, "application/proto")
        .header("connect-timeout-ms", "30000")
        .body(Body::from(commit_body()))
        .unwrap()
}

async fn local_commit(end: CommitEnd) -> (Response<Body>, LlmCallSummary, LlmCallAttempt) {
    let (capture, mut requests) = mpsc::unbounded_channel();
    let (url, server) = serve(supplier(capture, end)).await;
    let (directory, store) = temp_store().await;
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let (provider, control) = test_services(&store, &config, directory.path());
    let model = configure_commit(&control, &url).await;
    let (router, inference) = router_with_upstream(store.clone(), provider, url);
    let response = tokio::spawn(router.oneshot(commit_request()));
    if matches!(end, CommitEnd::Timeout | CommitEnd::Shutdown) {
        wait_for_call(&control, |call| call.first_text_at_ms.is_some()).await;
        if matches!(end, CommitEnd::Timeout) {
            time::pause();
            time::advance(Duration::from_secs(31)).await;
            time::resume();
        } else {
            let writer = store.writes.lock().await;
            let stopping = inference.shutdown();
            tokio::pin!(stopping);
            assert!(time::timeout(Duration::from_millis(50), &mut stopping)
                .await
                .is_err());
            drop(writer);
            time::timeout(Duration::from_secs(5), stopping)
                .await
                .expect("shutdown did not drain the commit recorder");
            assert_cancelled(&control).await;
        }
    }
    let response = time::timeout(Duration::from_secs(5), response)
        .await
        .expect("commit request did not finish")
        .unwrap()
        .unwrap();
    wait_for_call(&control, |call| call.status != "running").await;
    let mut calls = control.calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    let row = calls.pop().unwrap();
    assert_eq!(row.route, "git_commit");
    assert_eq!(
        row.call.selection_reason,
        Some(SelectionReason::CommitSetting)
    );
    assert_eq!(row.call.model_hash, Some(model));
    assert_eq!(row.call.send_state, SendState::ResponseReceived);
    let mut attempts = control.call_attempts(&row.call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = attempts.pop().unwrap();
    assert_eq!(attempt.send_state, SendState::ResponseReceived);
    assert_eq!(row.call.input_tokens, Some(10));
    assert_eq!(row.call.cache_read_tokens, Some(4));
    assert_eq!(attempt.fresh_input_tokens, Some(6));
    assert_eq!(attempt.cache_read_tokens, row.call.cache_read_tokens);
    assert_eq!(attempt.output_tokens, row.call.output_tokens);
    assert_eq!(attempt.estimated_cost_usd, row.call.estimated_cost_usd);
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests.try_recv().unwrap()).unwrap();
    assert_eq!(
        attempt.max_output_tokens,
        Some(body["max_completion_tokens"].as_i64().unwrap())
    );
    inference.shutdown().await;
    server.abort();
    store.close().await;
    (response, row.call, attempt)
}

#[tokio::test]
async fn local_commit_rejects_a_tiny_window_before_sending_and_uses_updated_limits() {
    let (capture, mut requests) = mpsc::unbounded_channel();
    let (url, server) = serve(supplier(capture, CommitEnd::Complete)).await;
    let (directory, store) = temp_store().await;
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let (provider, control) = test_services(&store, &config, directory.path());
    configure_commit(&control, &url).await;
    let (router, inference) = router_with_upstream(store.clone(), provider, url);

    set_commit_limits(&control, 128).await;
    let rejected = router.clone().oneshot(commit_request()).await.unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    assert!(requests.is_empty());
    assert!(control.calls(1).await.unwrap().is_empty());

    set_commit_limits(&control, 4_096).await;
    let response = router.oneshot(commit_request()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests.try_recv().unwrap()).unwrap();
    assert_eq!(body["model"], "test-model");
    check_commit_limit(&control, &body).await;

    inference.shutdown().await;
    server.abort();
    store.close().await;
}

#[tokio::test]
async fn local_commit_records_one_priced_call_and_attempt() {
    let (response, call, attempt) = local_commit(CommitEnd::Complete).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let result: ai::WriteGitCommitMessageResponse = connect::decode_unary(&body).unwrap();
    assert_eq!(result.commit_message, "fix: demo");
    assert_eq!(call.status, "completed");
    assert_eq!(call.finish_reason.as_deref(), Some("stop"));
    assert_eq!(call.output_tokens, Some(3));
    assert_eq!(call.total_tokens, Some(13));
    assert!((call.estimated_cost_usd.unwrap() - 0.000046).abs() < f64::EPSILON);
    assert_eq!(attempt.status, "completed");
    assert_eq!(attempt.total_tokens, call.total_tokens);
}

#[tokio::test]
async fn invalid_commit_output_fails_the_call_but_preserves_the_provider_finish_reason() {
    for (end, reason) in [(CommitEnd::Truncated, "length"), (CommitEnd::Empty, "stop")] {
        let (response, call, attempt) = local_commit(end).await;
        assert!(!response.status().is_success());
        assert_eq!(call.status, "error", "reason: {reason}");
        assert_eq!(attempt.status, "error");
        assert_eq!(call.finish_reason.as_deref(), Some(reason));
        assert_eq!(attempt.finish_reason, call.finish_reason);
        assert_eq!(attempt.error_kind.as_deref(), Some("provider"));
        assert_eq!(attempt.output_tokens, Some(3));
        assert_eq!(attempt.total_tokens, Some(13));
        assert!((call.estimated_cost_usd.unwrap() - 0.000046).abs() < f64::EPSILON);
    }
}

#[tokio::test]
async fn local_commit_rejects_filtered_text_and_keeps_later_usage() {
    let (response, call, attempt) = local_commit(CommitEnd::Filtered).await;
    assert!(!response.status().is_success());
    assert_eq!(call.status, "error");
    assert_eq!(attempt.status, "error");
    assert_eq!(attempt.output_tokens, Some(3));
    assert_eq!(attempt.total_tokens, Some(13));
}

#[tokio::test]
async fn local_commit_rejects_tool_events_without_overwriting_usage_or_marking_cancelled() {
    let (response, call, attempt) = local_commit(CommitEnd::Tool).await;
    assert!(!response.status().is_success());
    assert_eq!(call.status, "error");
    assert_eq!(attempt.status, "error");
    assert_eq!(attempt.error_kind.as_deref(), Some("provider"));
    assert_eq!(attempt.output_tokens, None);
    assert_eq!(attempt.estimated_cost_usd, None);
}

#[tokio::test]
async fn local_commit_timeout_rejects_partial_text_and_fails_the_attempt() {
    let (response, call, attempt) = local_commit(CommitEnd::Timeout).await;
    assert!(!response.status().is_success());
    assert_eq!(call.status, "error");
    assert_eq!(call.error_kind.as_deref(), Some("timeout"));
    assert_eq!(attempt.status, "error");
    assert_eq!(attempt.error_kind.as_deref(), Some("timeout"));
    assert_eq!(attempt.output_tokens, None);
    assert_eq!(attempt.estimated_cost_usd, None);
}

#[tokio::test]
async fn shutdown_cancels_the_streaming_commit_and_attempt() {
    let (response, call, attempt) = local_commit(CommitEnd::Shutdown).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(call.status, "cancelled");
    assert_eq!(attempt.status, "cancelled");
}

async fn assert_cancelled(control: &ControlService) {
    let calls = control.calls(2).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].route, "git_commit");
    let call = &calls[0].call;
    assert_eq!(call.status, "cancelled");
    assert!(call.finished_at_ms.is_some());
    assert!(call.first_text_at_ms.is_some());
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!(call.input_tokens, Some(10));
    assert_eq!(call.output_tokens, None);
    let attempts = control.call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.status, "cancelled");
    assert_eq!(attempt.finished_at_ms, call.finished_at_ms);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.estimated_cost_usd, None);
}

#[tokio::test]
async fn cursor_restart_and_disable_drain_in_flight_commit_before_returning() {
    let limit = Duration::from_secs(5);
    for restart in [true, false] {
        let (capture, requests) = mpsc::unbounded_channel();
        let (url, server) = serve(supplier(capture, CommitEnd::Shutdown)).await;
        let directory = tempfile::tempdir().unwrap();
        let (events, _changes) = tokio::sync::watch::channel(());
        let gateway = DesktopGateway::open_with_credentials(
            directory.path(),
            "test".into(),
            events,
            Credentials::fixture(),
        )
        .await
        .unwrap();
        let control = gateway.control();
        configure_commit(control, &url).await;
        let router = gateway.cursor_router();
        let response = tokio::spawn(router.oneshot(commit_request()));
        wait_for_call(control, |call| {
            call.status == "running" && call.first_text_at_ms.is_some()
        })
        .await;
        time::timeout(limit, async {
            if restart {
                gateway.cursor_restarted(CursorWindow::Editor).await;
            } else {
                gateway.set_cursor_enabled(false).await.unwrap();
            }
        })
        .await
        .expect("gateway reset stalled on an active commit");
        assert_cancelled(control).await;
        let response = time::timeout(limit, response)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(requests.len(), 1);
        gateway.close().await;
        server.abort();
    }
}
