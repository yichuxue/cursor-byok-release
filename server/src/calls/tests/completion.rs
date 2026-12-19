use std::{sync::Arc, time::Duration};

use axum::{http::header, routing::post, Router};
use serde_json::json;
use tokio::sync::{mpsc, Notify};

use super::*;
use crate::{
    calls::external::NativeOutcome,
    model::{ModelConfig, SendState},
    network::NetworkClients,
    provider::{CallRecorder, ProviderRouter},
    store::{now_ms, LlmCallMetrics, ModelBinding},
    Config,
};

pub(super) async fn native_response(
    store: &Store,
) -> (String, CallScope, CallRecorder, NativeOutcome) {
    registered_response(store, &fixture_model(store).await, CallScope::default()).await
}

async fn fixture_model(store: &Store) -> ModelConfig {
    let input = serde_json::from_value(json!({
        "display_name":"Fixture", "type":"openai", "model_id":"fixture",
        "base_url":"http://127.0.0.1", "openai_endpoint":"/v1/chat/completions",
        "api_key":"unused", "tooltip_data":"native completion tests"
    }))
    .unwrap();
    store.create_model(&input).await.unwrap()
}

async fn registered_response(
    store: &Store,
    model: &ModelConfig,
    scope: CallScope,
) -> (String, CallScope, CallRecorder, NativeOutcome) {
    let (call, parameters) = external::native(
        model,
        &model.request_url().unwrap(),
        &json!({"stream":true}),
    );
    let id = call.call_id.clone();
    let recorder = scope.start(store.clone(), call).await.unwrap();
    let metrics = LlmCallMetrics {
        request_parameters: Some(parameters),
        request_started_at_ms: Some(now_ms()),
        send_state: SendState::SendStarted,
        ..Default::default()
    };
    store
        .start_llm_attempt(&id, Some("127.0.0.1"), &metrics, None)
        .await
        .unwrap();
    recorder.response_headers(200).await.unwrap();
    recorder.response_chunk(b"delta").await.unwrap();
    let mut outcome = NativeOutcome::default();
    outcome
        .usage(
            &recorder,
            model.provider_type(),
            Usage {
                total_tokens: Some(17),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    (id, scope, recorder, outcome)
}

enum NativeEnd {
    Complete,
    Fail,
    Unseen,
}

async fn drop_native_consumer(end: NativeEnd) {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let (id, scope, recorder, mut outcome) = native_response(&store).await;
    let writer = store.writes.lock().await;
    let (status, reason, kind) = match end {
        NativeEnd::Complete => ("completed", Some("length"), None),
        NativeEnd::Fail => ("error", None, Some("provider")),
        NativeEnd::Unseen => ("cancelled", None, None),
    };
    if !matches!(end, NativeEnd::Unseen) {
        outcome.finish = Some(FinishReason::Length);
        let mut terminal = Box::pin(tokio::task::unconstrained(async {
            match end {
                NativeEnd::Complete => outcome.complete(&recorder).await,
                NativeEnd::Fail => NativeOutcome::fail(&recorder, "native upstream failed").await,
                NativeEnd::Unseen => unreachable!(),
            }
        }));
        assert!(futures_util::poll!(&mut terminal).is_pending());
        drop(terminal);
    }
    assert!(!recorder.is_finished());
    drop(recorder);
    drop(scope);
    drop(writer);
    store.pending_cancellations.close();
    tokio::time::timeout(Duration::from_secs(5), store.pending_cancellations.wait())
        .await
        .unwrap();
    let call = store.llm_call(&id).await.unwrap().unwrap();
    assert_eq!(call.status, status);
    assert_eq!(call.finish_reason.as_deref(), reason);
    assert_eq!(call.error_kind.as_deref(), kind);
    assert_eq!(call.send_state, SendState::ResponseReceived);
    assert_eq!(call.total_tokens, Some(17));
    assert_eq!((call.response_bytes, call.stream_event_count), (5, 1));
    assert!(call.finished_at_ms.is_some());
    let attempts = store.llm_call_attempts(&id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.finish_reason, call.finish_reason);
    assert_eq!(attempt.error_kind, call.error_kind);
    assert_eq!(attempt.finished_at_ms, call.finished_at_ms);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(attempt.response_bytes, call.response_bytes);
    assert_eq!(attempt.stream_event_count, call.stream_event_count);
    store.close().await;
}

#[tokio::test]
async fn native_drop_during_completion_preserves_the_finish_reason() {
    drop_native_consumer(NativeEnd::Complete).await;
}

#[tokio::test]
async fn native_drop_during_failure_preserves_the_provider_error() {
    drop_native_consumer(NativeEnd::Fail).await;
}

#[tokio::test]
async fn native_drop_before_a_terminal_event_is_still_cancellation() {
    drop_native_consumer(NativeEnd::Unseen).await;
}

async fn drop_after_validation(rejection: Option<&'static str>) {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let (id, scope, recorder, _) = native_response(&store).await;
    let writer = store.writes.lock().await;
    tokio::spawn(async move {
        while tokio::task::coop::has_budget_remaining() {
            tokio::task::coop::consume_budget().await;
        }
        let mut finish = Box::pin(scope.complete(FinishReason::Stop, rejection));
        assert!(futures_util::poll!(&mut finish).is_pending());
    })
    .await
    .unwrap();
    drop(writer);
    store.pending_cancellations.close();
    tokio::time::timeout(Duration::from_secs(5), store.pending_cancellations.wait())
        .await
        .unwrap();
    assert!(recorder.is_finished());
    let call = store.llm_call(&id).await.unwrap().unwrap();
    let attempts = store.llm_call_attempts(&id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let expected = if rejection.is_some() {
        "error"
    } else {
        "completed"
    };
    assert_eq!(call.status, expected);
    assert_eq!(call.finish_reason.as_deref(), Some("stop"));
    assert_eq!(call.error_kind.as_deref(), rejection.map(|_| "provider"));
    assert_eq!(call.total_tokens, Some(17));
    assert_eq!(attempts[0].status, call.status);
    assert_eq!(attempts[0].finish_reason, call.finish_reason);
    assert_eq!(attempts[0].error_kind, call.error_kind);
    assert_eq!(attempts[0].total_tokens, call.total_tokens);
    store.close().await;
}

#[tokio::test]
async fn exhausted_budget_does_not_cancel_validated_completion() {
    drop_after_validation(None).await;
}

#[tokio::test]
async fn exhausted_budget_does_not_cancel_validated_rejection() {
    drop_after_validation(Some("invalid output")).await;
}

#[tokio::test]
async fn native_completion_rollback_is_not_a_cancellation_and_can_retry_only_the_write() {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let (id, scope, recorder, outcome) = native_response(&store).await;
    sqlx::query(
        "CREATE TRIGGER reject_completion BEFORE UPDATE OF status ON llm_call_attempts
         BEGIN SELECT RAISE(ABORT, 'injected completion failure'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    assert!(matches!(
        outcome.complete(&recorder).await,
        Err(Error::Database(_))
    ));
    assert!(!recorder.is_finished());
    sqlx::query("DROP TRIGGER reject_completion")
        .execute(store.pool())
        .await
        .unwrap();
    drop(scope);
    store.pending_cancellations.close();
    store.pending_cancellations.wait().await;
    let call = store.llm_call(&id).await.unwrap().unwrap();
    assert_eq!(call.status, "running");
    assert_eq!(call.finished_at_ms, None);
    assert_eq!(
        store.llm_call_attempts(&id).await.unwrap()[0].status,
        "running"
    );
    assert!(recorder.cancelled().await.is_err());
    outcome.complete(&recorder).await.unwrap();
    assert!(recorder.is_finished());
    let call = store.llm_call(&id).await.unwrap().unwrap();
    assert_eq!(call.status, "completed");
    assert_eq!(call.finish_reason.as_deref(), Some("stop"));
    assert_eq!((call.response_bytes, call.stream_event_count), (5, 1));
    let attempts = store.llm_call_attempts(&id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, call.status);
    assert_eq!(attempts[0].total_tokens, Some(17));
    assert_eq!(attempts[0].response_bytes, call.response_bytes);
    store.close().await;
}

#[tokio::test]
async fn native_drop_cancellation_wins_over_a_later_completion() {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let (id, scope, recorder, outcome) = native_response(&store).await;
    let writer = store.writes.lock().await;
    drop(scope);
    let mut late = Box::pin(outcome.complete(&recorder));
    assert!(futures_util::poll!(&mut late).is_pending());
    drop(writer);
    late.await.unwrap();
    store.pending_cancellations.close();
    store.pending_cancellations.wait().await;
    let call = store.llm_call(&id).await.unwrap().unwrap();
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.finish_reason, None);
    assert_eq!(call.error_kind, None);
    assert_eq!(
        store.llm_call_attempts(&id).await.unwrap()[0].status,
        "cancelled"
    );
    store.close().await;
}

#[derive(Clone)]
struct UsageGate {
    router: Arc<dyn Provider>,
    ready: Arc<Notify>,
    resume: Arc<Notify>,
}

impl Provider for UsageGate {
    fn bind_model(&self, model: ModelBinding) -> Option<Arc<dyn Provider>> {
        Some(Arc::new(Self {
            router: self.router.bind_model(model)?,
            ..self.clone()
        }))
    }

    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream {
        self.stream_in_scope(invocation, cancellation, CallScope::default())
    }

    fn stream_in_scope(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
        scope: CallScope,
    ) -> ProviderStream {
        let mut stream = self.router.stream_in_scope(invocation, cancellation, scope);
        let gate = self.clone();
        Box::pin(async_stream::stream! {
            while let Some(event) = stream.next().await {
                if matches!(event, Ok(ModelEvent::Usage(_))) {
                    gate.ready.notify_one();
                    gate.resume.notified().await;
                }
                yield event;
            }
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Race {
    Valid,
    Invalid,
    BeforeDone,
    Dropped,
}

async fn race_validated_execution(race: Race) {
    let (sent, mut requests) = mpsc::channel(2);
    let route = post(move || async move {
        sent.try_send(()).unwrap();
        let answer = if race == Race::Invalid {
            "invalid"
        } else {
            "valid"
        };
        let delta = json!({"choices":[{"delta":{"content":answer}}]});
        let end = json!({"choices":[{"delta":{},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":25,"completion_tokens":8}});
        (
            [(header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {delta}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
        )
    });
    let router = Router::new().route("/v1/chat/completions", route);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let router: Arc<dyn Provider> = Arc::new(ProviderRouter::new(
        store.clone(),
        NetworkClients::new(store.clone()),
        config.provider_request_timeout,
        config.provider_stream_idle_timeout,
    ));
    let provider = UsageGate {
        router,
        ready: Arc::default(),
        resume: Arc::default(),
    };
    let input = serde_json::from_value(json!({
        "display_name":"Validated", "type":"openai", "model_id":"validated-model",
        "base_url":format!("http://{address}"), "openai_endpoint":"/v1/chat/completions",
        "api_key":"unused", "tooltip_data":"validated completion tests"
    }))
    .unwrap();
    let model = store.create_model(&input).await.unwrap();
    let binding = store
        .model_binding(&model.model_hash)
        .await
        .unwrap()
        .unwrap();
    let bound = provider.bind_model(binding).unwrap();
    let mut invocation = model_test(ModelRequest {
        model: model.default_request_model().unwrap(),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    });
    let id = format!("{AGENT_REVIEW_PREFIX}{}", uuid::Uuid::new_v4());
    invocation.call_id = id.clone();
    invocation.run_id = id.clone();
    invocation.selection_reason = Some(SelectionReason::InvocationModel);
    sqlx::raw_sql(
        "CREATE TABLE transitions (status TEXT NOT NULL);
         CREATE TRIGGER record_terminal AFTER UPDATE OF status ON llm_calls
         WHEN NEW.status != OLD.status
         BEGIN INSERT INTO transitions VALUES (NEW.status); END;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let token = CancellationToken::new();
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let mut text = String::new();
        let execution = execute(
            bound.as_ref(),
            invocation,
            token.clone(),
            None,
            move |event| match event {
                ModelEvent::TextDelta(delta) => {
                    text.push_str(&delta);
                    Ok(())
                }
                ModelEvent::Done(_) if text != "valid" => Err("invalid output"),
                _ => Ok(()),
            },
        );
        let mut execution = Box::pin(tokio::task::unconstrained(execution));
        tokio::select! {
            biased;
            _ = &mut execution => panic!("expected usage immediately before Done"),
            _ = provider.ready.notified() => {}
        }
        let writer = store.writes.lock().await;
        provider.resume.notify_one();
        if race != Race::BeforeDone {
            assert!(futures_util::poll!(&mut execution).is_pending());
        }
        if race == Race::Dropped {
            drop(execution);
            return None;
        }
        token.cancel();
        assert!(futures_util::poll!(&mut execution).is_pending());
        drop(writer);
        Some(execution.await)
    })
    .await
    .unwrap();
    server.abort();
    requests.try_recv().unwrap();
    assert!(requests.is_empty());
    store.pending_cancellations.close();
    store.pending_cancellations.wait().await;
    let call = store.llm_call(&id).await.unwrap().unwrap();
    let transitions = sqlx::query_scalar::<_, String>("SELECT status FROM transitions")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(transitions, [call.status.as_str()]);
    let attempts = store.llm_call_attempts(&id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].status, call.status);
    assert_eq!(attempts[0].finish_reason, call.finish_reason);
    assert_eq!(attempts[0].total_tokens, Some(33));
    assert_eq!(call.total_tokens, Some(33));
    match race {
        Race::Valid => {
            assert_eq!(call.status, "completed");
            assert_eq!(result.unwrap().unwrap(), FinishReason::Stop);
        }
        Race::Invalid => {
            assert_eq!(call.status, "error");
            assert_eq!(call.finish_reason.as_deref(), Some("stop"));
            assert_eq!(call.error_kind.as_deref(), Some("provider"));
            assert_eq!(attempts[0].error_kind, call.error_kind);
            assert!(matches!(result, Some(Err(Error::Provider(_)))));
        }
        Race::BeforeDone => {
            assert_eq!(call.status, "cancelled");
            assert_eq!(call.finish_reason, None);
            assert!(matches!(result, Some(Err(Error::Cancelled))));
        }
        Race::Dropped => {
            assert!(result.is_none());
            assert_eq!(call.status, "completed");
            assert_eq!(call.finish_reason.as_deref(), Some("stop"));
        }
    }
    store.close().await;
}

#[tokio::test]
async fn cancellation_during_completion_keeps_a_valid_review_report() {
    race_validated_execution(Race::Valid).await;
}

#[tokio::test]
async fn cancellation_during_completion_still_rejects_an_invalid_review() {
    race_validated_execution(Race::Invalid).await;
}

#[tokio::test]
async fn cancellation_before_done_does_not_promote_a_buffered_result() {
    race_validated_execution(Race::BeforeDone).await;
}

#[tokio::test]
async fn dropping_the_consumer_during_completion_keeps_the_validated_result() {
    race_validated_execution(Race::Dropped).await;
}

struct LateTools;

impl Provider for LateTools {
    fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
        Box::pin(stream::iter([
            Ok(ModelEvent::TextDelta("first".into())),
            Ok(ModelEvent::ToolCallStart {
                index: 0,
                call_id: "late".into(),
                name: "late".into(),
            }),
            Ok(ModelEvent::ToolCallEnd { index: 0 }),
            Ok(ModelEvent::Done(FinishReason::ToolUse)),
        ]))
    }
}

#[tokio::test]
async fn cancellation_ignores_late_tools_and_done_from_unscoped_providers() {
    let invocation = model_test(ModelRequest {
        model: ModelSpec::new("test"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    });
    let token = CancellationToken::new();
    let mut events = Vec::new();
    let result = execute(&LateTools, invocation, token.clone(), None, |event| {
        events.push(event);
        token.cancel();
        Ok(())
    })
    .await;
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(events, [ModelEvent::TextDelta("first".into())]);
}

#[tokio::test]
async fn projected_cancellation_wins_over_ready_tools_and_done() {
    let token = CancellationToken::new();
    let request = ModelRequest {
        model: ModelSpec::new("test"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    };
    let (_, mut call) = external::projected(&LateTools, request, token.clone());
    let first = call.next(Ok).await.unwrap();
    assert_eq!(first, (ModelEvent::TextDelta("first".into()), None));
    token.cancel();
    assert!(matches!(call.next(Ok).await, Err(Error::Cancelled)));
}

#[tokio::test]
async fn scope_completion_rollback_allows_only_the_same_result_to_be_retried() {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let model = fixture_model(&store).await;
    for rejection in [None, Some("rejected result")] {
        let (id, scope, recorder, _) =
            registered_response(&store, &model, CallScope::validated()).await;
        let reason = FinishReason::Length;
        recorder.event(&ModelEvent::Done(reason)).await.unwrap();
        assert!(!recorder.is_finished());
        sqlx::query(
            "CREATE TRIGGER reject_scope_finish BEFORE UPDATE OF status ON llm_call_attempts
             BEGIN SELECT RAISE(ABORT, 'injected scope completion failure'); END",
        )
        .execute(store.pool())
        .await
        .unwrap();
        assert!(matches!(
            scope.complete(reason, rejection).await,
            Err(Error::Database(_))
        ));
        let pending = store.llm_call(&id).await.unwrap().unwrap();
        let attempts = store.llm_call_attempts(&id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(pending.status, "running");
        assert_eq!(attempts[0].status, "running");
        assert!(pending.finished_at_ms.is_none() && attempts[0].finished_at_ms.is_none());
        sqlx::query("DROP TRIGGER reject_scope_finish")
            .execute(store.pool())
            .await
            .unwrap();
        let opposite = rejection.is_none().then_some("rejected result");
        assert!(scope.cancel().await.is_err());
        assert!(scope.complete(FinishReason::Stop, rejection).await.is_err());
        assert!(scope.complete(reason, opposite).await.is_err());
        assert!(!recorder.is_finished());
        let usage = scope.complete(reason, rejection).await.unwrap().unwrap();
        assert_eq!(usage.total_tokens, Some(17));
        assert!(recorder.is_finished());
        let call = store.llm_call(&id).await.unwrap().unwrap();
        let finished = store.llm_call_attempts(&id).await.unwrap();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].attempt_id, attempts[0].attempt_id);
        let expected = if rejection.is_some() {
            "error"
        } else {
            "completed"
        };
        assert_eq!(call.status, expected);
        assert_eq!(call.finish_reason.as_deref(), Some("length"));
        assert_eq!(call.error_kind.as_deref(), rejection.map(|_| "provider"));
        assert_eq!(call.error_message.as_deref(), rejection);
        assert_eq!((call.response_bytes, call.stream_event_count), (5, 1));
        assert_eq!(finished[0].status, call.status);
        assert_eq!(finished[0].finish_reason, call.finish_reason);
        assert_eq!(finished[0].error_kind, call.error_kind);
        assert_eq!(finished[0].finished_at_ms, call.finished_at_ms);
        assert_eq!(finished[0].total_tokens, Some(17));
        assert_eq!(finished[0].response_bytes, call.response_bytes);
    }
    store.close().await;
}

async fn abandon_completion(scope: &CallScope, rejection: Option<&'static str>) {
    let completion = scope.complete(FinishReason::ToolUse, rejection);
    let mut waiter = Box::pin(tokio::task::unconstrained(completion));
    assert!(futures_util::poll!(&mut waiter).is_pending());
}

#[tokio::test]
async fn scope_completion_does_not_report_success_while_the_first_write_is_pending() {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let model = fixture_model(&store).await;
    let (id, scope, recorder, _) =
        registered_response(&store, &model, CallScope::validated()).await;
    let writer = store.writes.lock().await;
    abandon_completion(&scope, None).await;
    abandon_completion(&scope, None).await;
    assert!(!recorder.is_finished());
    assert!(!store.pending_cancellations.is_empty());
    store.pending_cancellations.close();
    drop(writer);
    tokio::time::timeout(Duration::from_secs(5), store.pending_cancellations.wait())
        .await
        .unwrap();
    assert!(recorder.is_finished());
    let call = store.llm_call(&id).await.unwrap().unwrap();
    assert_eq!(call.status, "completed");
    assert_eq!(call.finish_reason.as_deref(), Some("tool_use"));
    assert_eq!(call.total_tokens, Some(17));
    drop(scope);
    assert!(store.pending_cancellations.is_empty());
    store.close().await;
}

#[tokio::test]
async fn scope_completion_batch_drop_drains_all_writes_without_cancelling_known_results() {
    let directory = tempfile::tempdir().unwrap();
    let config = Config::desktop_in(directory.path().into()).unwrap();
    let store = Store::connect(&config.database_url).await.unwrap();
    let model = fixture_model(&store).await;
    let mut responses = Vec::new();
    for _ in 0..12 {
        responses.push(registered_response(&store, &model, CallScope::validated()).await);
    }
    let writer = store.writes.lock().await;
    let mut expected = Vec::new();
    for (index, (id, scope, recorder, _)) in responses.into_iter().enumerate() {
        let status = match index % 3 {
            0 => "completed",
            1 => "error",
            _ => "cancelled",
        };
        if status != "cancelled" {
            abandon_completion(&scope, (status == "error").then_some("rejected result")).await;
        }
        assert!(!recorder.is_finished());
        expected.push((id, status));
    }
    store.pending_cancellations.close();
    let mut drained = Box::pin(store.pending_cancellations.wait());
    assert!(futures_util::poll!(&mut drained).is_pending());
    drop(writer);
    tokio::time::timeout(Duration::from_secs(5), drained)
        .await
        .unwrap();
    assert!(store.pending_cancellations.is_empty());
    for (id, status) in expected {
        let call = store.llm_call(&id).await.unwrap().unwrap();
        assert_eq!(call.status, status);
        assert_eq!(
            call.finish_reason.as_deref(),
            (status != "cancelled").then_some("tool_use")
        );
        assert_eq!(
            call.error_kind.as_deref(),
            (status == "error").then_some("provider")
        );
        assert_eq!(call.total_tokens, Some(17));
        assert_eq!((call.response_bytes, call.stream_event_count), (5, 1));
        let attempts = store.llm_call_attempts(&id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, call.status);
        assert_eq!(attempts[0].finished_at_ms, call.finished_at_ms);
        assert_eq!(attempts[0].total_tokens, call.total_tokens);
    }
    store.close().await;
}
