use std::sync::Barrier;

use axum::{http::header::CONTENT_TYPE, routing::post, Router};
use serde_json::json;
use tokio::{sync::mpsc, time::timeout};

use super::*;
use crate::{
    app::DesktopGateway,
    control::{ControlService, ModelTestReceipt},
    model::{CatalogModel, ChannelInput, ModelInvocation, ProviderType, SelectionReason},
    provider::{FinishReason, ModelEvent, Provider, ProviderStream},
    store::{Credentials, ModelBinding},
};

struct TestRequest {
    call_id: String,
    events: mpsc::Sender<Result<ModelEvent>>,
}

#[derive(Clone)]
struct TestProvider(mpsc::Sender<TestRequest>);

impl Provider for TestProvider {
    fn bind_model(&self, _: ModelBinding) -> Option<Arc<dyn Provider>> {
        Some(Arc::new(self.clone()))
    }

    fn stream(&self, invocation: ModelInvocation, _: CancellationToken) -> ProviderStream {
        assert_eq!(
            invocation.selection_reason,
            Some(SelectionReason::TestTarget)
        );
        assert!(invocation.call_id.starts_with(crate::calls::MODEL_TEST));
        let (events, mut receiver) = mpsc::channel(2);
        assert!(self
            .0
            .try_send(TestRequest {
                call_id: invocation.call_id,
                events,
            })
            .is_ok());
        Box::pin(async_stream::stream! {
            while let Some(event) = receiver.recv().await {
                yield event;
            }
        })
    }
}

async fn target(control: &ControlService, url: &str) -> CatalogModel {
    control
        .save_channel(
            ChannelInput {
                id: None,
                name: "Local".into(),
                protocol: ProviderType::OpenAiChat,
                base_url: url.into(),
                use_full_url: false,
                api_key: "unused".into(),
            },
            &["shared".into()],
        )
        .await
        .unwrap();
    control.channel_catalog().await.unwrap().1.remove(0)
}

async fn confirmed(
    control: &ControlService,
    model: &CatalogModel,
    cancellation: CancellationToken,
) -> Result<ModelTestReceipt> {
    control
        .test_confirmed_model(
            &model.model_hash,
            &model.test_version,
            model.origin.as_deref().unwrap(),
            false,
            ModelTestKind::Text,
            cancellation,
        )
        .await
}

#[tokio::test]
async fn tool_probe_requires_exactly_one_matching_complete_call_and_respects_cancellation() {
    use ModelEvent::{Done, TextDelta, ToolCallArgumentsDelta, ToolCallEnd, ToolCallStart};

    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        Credentials::fixture(),
    )
    .await
    .unwrap();
    let mut control = gateway.control().clone();
    let (requests, mut received) = mpsc::channel(1);
    control.provider = Arc::new(TestProvider(requests));
    let model = target(&control, "https://test.invalid").await;
    let probe = |cancel| {
        control.test_confirmed_model(
            &model.model_hash,
            &model.test_version,
            model.origin.as_deref().unwrap(),
            false,
            ModelTestKind::Tool,
            cancel,
        )
    };
    let start = |id: &str, name: &str| ToolCallStart {
        index: 3,
        call_id: id.into(),
        name: name.into(),
    };
    let args = |index, text: &str| ToolCallArgumentsDelta {
        index,
        delta: text.into(),
    };
    let begin = start("call-id", "byok_probe");
    let expected = r#"{"value":42}"#;
    let payload = args(3, expected);
    let end = ToolCallEnd { index: 3 };
    let done = Done(FinishReason::ToolUse);
    let full = vec![begin.clone(), payload.clone(), end.clone()];
    let limit = expected.to_owned() + &" ".repeat(64 * 1024 - expected.len());
    let mut failures = vec![
        vec![],
        vec![TextDelta(expected.into())],
        vec![begin.clone(), payload.clone()],
        vec![begin.clone(), args(0, expected), end.clone()],
        vec![begin.clone(), payload.clone(), ToolCallEnd { index: 0 }],
        vec![start(" ", "byok_probe"), payload.clone(), end.clone()],
        vec![start("id", "other"), payload.clone(), end.clone()],
        vec![payload.clone(), begin.clone(), payload.clone(), end.clone()],
        [full.clone(), full.clone()].concat(),
        [full.clone(), vec![end.clone()]].concat(),
        [full.clone(), vec![args(3, " ")]].concat(),
        [full.clone(), vec![TextDelta("extra".into())]].concat(),
        [full.clone(), vec![Done(FinishReason::Length)]].concat(),
        [full, vec![Done(FinishReason::Stop)]].concat(),
    ];
    for invalid in [
        "",
        "[42]",
        r#"{"value":42"#,
        r#"{"value":43}"#,
        r#"{"value":"42"}"#,
        r#"{"value":42.0}"#,
        r#"{"value":42,"extra":true}"#,
        r#"{"value":43,"value":42}"#,
        &format!("{limit} "),
    ] {
        failures.push(vec![begin.clone(), args(3, invalid), end.clone()]);
    }
    timeout(Duration::from_secs(5), async {
        let valid = vec![begin, args(3, &limit), end];
        let cases = failures.into_iter().map(|events| (events, false));
        for (mut events, accepted) in cases.chain([(valid, true)]) {
            if !matches!(events.last(), Some(Done(_))) {
                events.push(done.clone());
            }
            let (receipt, id) = tokio::join!(probe(CancellationToken::new()), async {
                let request = received.recv().await.unwrap();
                for event in events {
                    request.events.send(Ok(event)).await.unwrap();
                }
                request.call_id
            });
            let receipt = receipt.unwrap();
            assert_eq!(receipt.call_id, id);
            if accepted {
                let result = receipt.result.unwrap();
                assert!(result.tokens_estimated && result.output_tokens > 0);
                assert!(result.output.is_empty());
            } else {
                assert!(matches!(receipt.result, Err(Error::Provider(_))));
            }
            assert!(received.is_empty());
        }
        let cancel = CancellationToken::new();
        let (receipt, request) = tokio::join!(probe(cancel.clone()), async {
            let request = received.recv().await.unwrap();
            request.events.send(Ok(payload)).await.unwrap();
            tokio::task::yield_now().await;
            cancel.cancel();
            request
        });
        let receipt = receipt.unwrap();
        assert_eq!(receipt.call_id, request.call_id);
        assert!(matches!(receipt.result, Err(Error::Cancelled)));
        assert!(request.events.is_closed() && received.is_empty());
    })
    .await
    .unwrap();
    gateway.close().await;
}

#[tokio::test]
async fn cancellation_while_binding_creates_no_receipt_or_request() {
    struct CancelOnBind(CancellationToken);

    impl Provider for CancelOnBind {
        fn bind_model(&self, _: ModelBinding) -> Option<Arc<dyn Provider>> {
            self.0.cancel();
            Some(Arc::new(Self(self.0.clone())))
        }

        fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
            panic!("cancelled before invocation");
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        Credentials::fixture(),
    )
    .await
    .unwrap();
    let mut control = gateway.control().clone();
    let cancellation = CancellationToken::new();
    control.provider = Arc::new(CancelOnBind(cancellation.clone()));
    let model = target(&control, "https://test.invalid").await;
    assert!(matches!(
        confirmed(&control, &model, cancellation.clone()).await,
        Err(Error::Cancelled)
    ));
    assert!(cancellation.is_cancelled());
    assert!(control.store.llm_calls(1).await.unwrap().is_empty());
    gateway.close().await;
}

#[tokio::test]
async fn confirmed_tests_preserve_invocation_ids_across_out_of_order_results() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        Credentials::fixture(),
    )
    .await
    .unwrap();
    let mut control = gateway.control().clone();
    let (requests, mut received) = mpsc::channel(3);
    control.provider = Arc::new(TestProvider(requests));
    let mut model = target(&control, "https://test.invalid").await;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        confirmed(&control, &model, cancelled).await,
        Err(Error::Cancelled)
    ));
    let version = std::mem::take(&mut model.test_version);
    assert!(matches!(
        confirmed(&control, &model, CancellationToken::new()).await,
        Err(Error::ModelRevoked)
    ));
    model.test_version = version;
    assert!(received.is_empty());

    timeout(Duration::from_secs(5), async {
        let cancel = CancellationToken::new();
        let pending = confirmed(&control, &model, cancel.clone());
        let (stopped, (first, second)) = tokio::join!(pending, async {
            let first = received.recv().await.unwrap();
            let (completed, second) = tokio::join!(
                confirmed(&control, &model, CancellationToken::new()),
                async {
                    let request = received.recv().await.unwrap();
                    request
                        .events
                        .try_send(Ok(ModelEvent::TextDelta("ok".into())))
                        .unwrap();
                    request
                        .events
                        .try_send(Ok(ModelEvent::Done(FinishReason::Stop)))
                        .unwrap();
                    request.call_id
                }
            );
            let completed = completed.unwrap();
            assert_eq!(completed.call_id, second);
            assert_eq!(completed.result.unwrap().output, "ok");
            assert_ne!(first.call_id, second);
            assert!(!first.events.is_closed());
            cancel.cancel();
            (first, second)
        });
        let stopped = stopped.unwrap();
        assert_eq!(stopped.call_id, first.call_id);
        assert!(matches!(stopped.result, Err(Error::Cancelled)));
        assert!(first.events.is_closed());

        let (failed, third) = tokio::join!(
            confirmed(&control, &model, CancellationToken::new()),
            async {
                let request = received.recv().await.unwrap();
                request
                    .events
                    .try_send(Err(Error::Provider("failed".into())))
                    .unwrap();
                request.call_id
            }
        );
        let failed = failed.unwrap();
        assert_eq!(failed.call_id, third);
        assert_ne!(failed.call_id, first.call_id);
        assert_ne!(failed.call_id, second);
        assert!(matches!(failed.result, Err(Error::Provider(_))));
        assert!(received.is_empty());
        for delivered_id in [&first.call_id, &second, &third] {
            let attempts = control.call_attempts(delivered_id).await.unwrap();
            let call = control.store.llm_call(delivered_id).await.unwrap();
            assert!(attempts.is_empty());
            assert!(call.is_none());
        }
    })
    .await
    .unwrap();
    gateway.close().await;
}

#[tokio::test]
async fn confirmed_receipts_identify_the_persisted_call_and_attempt() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        Credentials::fixture(),
    )
    .await
    .unwrap();
    let control = gateway.control();
    let (sent, mut requests) = mpsc::channel(4);
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let sent = sent.clone();
            async move {
                let (response, receive) = tokio::sync::oneshot::channel::<&'static str>();
                sent.try_send(response).unwrap();
                (
                    [(CONTENT_TYPE, "text/event-stream")],
                    receive.await.unwrap_or_default(),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let model = target(control, &url).await;
    const SUCCESS: &str = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    for (body, status) in [
        (Some(SUCCESS), "completed"),
        (
            Some("data: {\"error\":{\"message\":\"rejected\"}}\n\n"),
            "error",
        ),
        (None, "cancelled"),
    ] {
        let cancel = CancellationToken::new();
        let (receipt, pending_response) = timeout(Duration::from_secs(5), async {
            tokio::join!(confirmed(control, &model, cancel.clone()), async {
                let response = requests.recv().await.unwrap();
                if let Some(body) = body {
                    response.send(body).unwrap();
                    None
                } else {
                    cancel.cancel();
                    Some(response)
                }
            })
        })
        .await
        .expect("expected one model request and a terminal receipt");
        drop(pending_response);
        let receipt = receipt.unwrap();
        match status {
            "completed" => assert_eq!(receipt.result.unwrap().output, "ok"),
            "cancelled" => assert!(matches!(receipt.result, Err(Error::Cancelled))),
            _ => assert!(receipt.result.is_err()),
        }
        let call = control
            .store
            .llm_call(&receipt.call_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.status, status);
        assert_eq!(call.selection_reason, Some(SelectionReason::TestTarget));
        let attempts = control.call_attempts(&receipt.call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, status);
        assert!(requests.is_empty());
    }
    assert_eq!(control.calls(10).await.unwrap().len(), 3);
    server.abort();
    gateway.close().await;
}

#[derive(Clone)]
struct PendingProvider(mpsc::Sender<CancellationToken>);

impl Provider for PendingProvider {
    fn bind_model(&self, _: ModelBinding) -> Option<Arc<dyn Provider>> {
        Some(Arc::new(self.clone()))
    }

    fn stream(&self, _: ModelInvocation, cancellation: CancellationToken) -> ProviderStream {
        self.0.try_send(cancellation).unwrap();
        Box::pin(futures_util::stream::pending())
    }
}

#[tokio::test]
async fn duplicate_does_not_send_or_steal_cancellation_and_aborts_release_the_id() {
    let directory = tempfile::tempdir().unwrap();
    let gateway = DesktopGateway::open_with_credentials(
        directory.path(),
        "test".into(),
        Default::default(),
        Credentials::fixture(),
    )
    .await
    .unwrap();
    let mut control = gateway.control().clone();
    let (requests, mut received) = mpsc::channel(4);
    control.provider = Arc::new(PendingProvider(requests));
    let input = serde_json::from_value(json!({
        "type":"openai", "model_id":"test", "display_name":"Test",
        "base_url":"https://test.invalid", "api_key":"unused", "tooltip_data":"Test model"
    }))
    .unwrap();
    let model = control.store.create_model(&input).await.unwrap().model_hash;
    let start = |id: &'static str| {
        let service = control.clone();
        let model = model.clone();
        tokio::spawn(async move { service.test_model(&model, id).await })
    };
    timeout(Duration::from_secs(5), async {
        control.cancel_model_test("first");
        assert!(matches!(
            control.test_model(&model, "first").await,
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            control.test_model("missing", "first").await,
            Err(Error::RunNotFound(_))
        ));
        let first = start("first");
        let first_token = received.recv().await.unwrap();
        let parallel = start("parallel");
        let parallel_token = received.recv().await.unwrap();
        assert!(matches!(
            control.test_model(&model, "first").await,
            Err(Error::Protocol(_))
        ));
        assert!(received.is_empty());
        assert!(!first_token.is_cancelled());
        control.cancel_model_test("first");
        assert!(matches!(first.await.unwrap(), Err(Error::Cancelled)));
        assert!(first_token.is_cancelled());
        assert!(!parallel_token.is_cancelled());

        parallel.abort();
        assert!(parallel.await.unwrap_err().is_cancelled());
        assert!(parallel_token.is_cancelled());
        for id in ["first", "parallel"] {
            let next = start(id);
            let next_token = received.recv().await.unwrap();
            assert!(!next_token.is_cancelled());
            control.cancel_model_test(id);
            assert!(matches!(next.await.unwrap(), Err(Error::Cancelled)));
        }
        assert!(received.is_empty());
    })
    .await
    .unwrap();
    gateway.close().await;
}

#[test]
fn simultaneous_starts_have_one_owner() {
    let tests = ModelTests::default();
    let ready = Barrier::new(2);
    std::thread::scope(|scope| {
        let reserve = || {
            ready.wait();
            tests.reserve("shared")
        };
        let first = scope.spawn(reserve);
        let second = reserve();
        let first = first.join().unwrap();
        assert!(matches!(
            (first, second),
            (Ok(_), Err(Error::Protocol(_))) | (Err(Error::Protocol(_)), Ok(_))
        ));
    });
    assert!(tests.reserve("shared").is_ok());
}

#[test]
fn active_limit_never_evicts_a_live_or_cancelling_test() {
    let tests = ModelTests::default();
    let ids: Vec<_> = (0..MAX_ACTIVE).map(|index| index.to_string()).collect();
    let mut active: Vec<_> = ids.iter().map(|id| tests.reserve(id).unwrap()).collect();
    assert!(matches!(tests.reserve("extra"), Err(Error::Capacity(_))));
    for index in 0..=MAX_EARLY_CANCELLATIONS {
        tests.cancel(&format!("unknown-{index}"));
    }
    assert_eq!(tests.0.lock().early.len(), MAX_EARLY_CANCELLATIONS);
    assert!(matches!(tests.reserve("unknown-1"), Err(Error::Cancelled)));
    tests.cancel("0");
    tests.cancel("0");
    assert!(active[0].cancellation.is_cancelled());
    assert!(active[1..]
        .iter()
        .all(|test| !test.cancellation.is_cancelled()));
    assert!(matches!(tests.reserve("0"), Err(Error::Protocol(_))));
    assert!(matches!(
        tests.reserve("unknown-0"),
        Err(Error::Capacity(_))
    ));
    drop(active.swap_remove(0));
    assert!(tests.reserve("0").is_ok());
}

#[tokio::test(start_paused = true)]
async fn early_cancellations_expire_and_are_consumed_once() {
    let tests = ModelTests::default();
    for invalid in [String::new(), "x".repeat(MAX_ID_BYTES + 1)] {
        tests.cancel(&invalid);
        assert!(matches!(tests.reserve(&invalid), Err(Error::Protocol(_))));
    }
    assert!(tests.0.lock().early.is_empty());
    let id = "x".repeat(MAX_ID_BYTES);
    tests.cancel(&id);
    tests.cancel(&id);
    tests.cancel("expired");
    tokio::time::advance(EARLY_CANCEL_WINDOW - Duration::from_millis(1)).await;
    assert!(matches!(tests.reserve(&id), Err(Error::Cancelled)));
    let active = tests.reserve(&id).unwrap();
    let token = active.cancellation.clone();
    assert!(!token.is_cancelled());
    drop(active);
    assert!(token.is_cancelled());
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(tests.reserve("expired").is_ok());
}
