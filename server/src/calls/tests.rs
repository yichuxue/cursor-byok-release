use super::*;
use crate::{
    model::{ModelSpec, NewLlmCall, PromptSpec, ProviderType, Usage},
    provider::{CallScope, FinishReason, ModelEvent, Provider, ProviderStream},
    store::Store,
    Error,
};
use futures_util::{stream, StreamExt};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

mod cancellation;
mod channel_grants;
mod completion;
mod projected;

struct OpenAfterDone;

struct StallAfterFirstText;

#[derive(Clone, Copy)]
enum AfterText {
    Pending,
    Eof,
    Failure,
    Timeout,
    ProviderError,
}

struct HoldsWriter(Store, AfterText);

impl Provider for HoldsWriter {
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
        _: CancellationToken,
        scope: CallScope,
    ) -> ProviderStream {
        let store = self.0.clone();
        let after_text = self.1;
        Box::pin(async_stream::try_stream! {
            let call = NewLlmCall {
                call_id: invocation.call_id,
                run_id: invocation.run_id,
                conversation_id: invocation.conversation_id,
                provider_call_index: 0,
                selection_reason: invocation.selection_reason,
                model_hash: "test-model-hash".into(),
                provider_type: ProviderType::OpenAiChat,
                provider_url: "https://example.invalid".into(),
                request_type: ProviderType::OpenAiChat,
                request_url: "https://example.invalid/v1/chat/completions".into(),
                model_id: "test".into(),
                display_name: "Test".into(),
                reasoning_effort: None,
                fast: false,
                context_window_tokens: None,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            };
            let recorder = scope.start(store.clone(), call).await?;
            recorder.usage(Usage { input_tokens: Some(8), ..Default::default() }).await?;
            let writer = store.writes.lock().await;
            yield ModelEvent::TextDelta("first".into());
            match after_text {
                AfterText::Pending => std::future::pending::<()>().await,
                AfterText::Eof => {},
                AfterText::Failure => Err(Error::Provider("failed after usage".into()))?,
                AfterText::Timeout => {
                    drop(writer);
                    scope.fail("timeout", "provider idle timeout").await?;
                    Err(Error::Provider("provider idle timeout".into()))?;
                }
                AfterText::ProviderError => {
                    drop(writer);
                    let error = Error::Provider("private-provider-failure".into());
                    recorder.failed(&error).await?;
                    Err(error)?;
                }
            }
        })
    }
}

async fn assert_writer_released_on_failure(reject_event: bool) {
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("writer.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let provider = HoldsWriter(store.clone(), AfterText::Pending);
    let invocation = model_test(ModelRequest {
        model: ModelSpec::new("test"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    });
    let id = invocation.call_id.clone();
    let mut received = false;
    let result = execute(
        &provider,
        invocation,
        CancellationToken::new(),
        Some(Deadline {
            at: Instant::now() + Duration::from_millis(500),
            message: "timed out",
        }),
        |_| {
            received = true;
            if reject_event {
                return Err("rejected event");
            }
            Ok(())
        },
    );
    let result = tokio::time::timeout(Duration::from_secs(2), result).await;
    assert!(received);
    let error = result
        .expect("failure handling waited on the provider's own write lock")
        .unwrap_err();
    let expected = if reject_event {
        "rejected event"
    } else {
        "timed out"
    };
    assert!(matches!(error, Error::Provider(message) if message == expected));
    let call = store.llm_call(&id).await.unwrap().unwrap();
    assert_eq!(call.status, "error");
    assert_eq!(
        call.error_kind.as_deref(),
        Some(if reject_event { "provider" } else { "timeout" })
    );
    assert_eq!(call.input_tokens, Some(8));
    assert_eq!(call.output_tokens, None);
    store.close().await;
}

#[tokio::test]
async fn deadline_releases_the_supplier_write_lock_before_recording_failure() {
    assert_writer_released_on_failure(false).await;
}

#[tokio::test]
async fn event_rejection_releases_the_supplier_write_lock_before_recording_failure() {
    assert_writer_released_on_failure(true).await;
}

#[tokio::test]
async fn stream_failure_preserves_the_first_terminal_write_error() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("terminal.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_terminal BEFORE UPDATE OF status ON llm_calls
         WHEN NEW.status = 'error'
         BEGIN SELECT RAISE(ABORT, 'injected terminal write failure'); END",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for after_text in [AfterText::Timeout, AfterText::Failure] {
        let provider = HoldsWriter(store.clone(), after_text);
        let invocation = model_test(ModelRequest {
            model: ModelSpec::new("test"),
            prompt: PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            },
            history: Vec::new(),
        });
        let id = invocation.call_id.clone();
        let call = execute(
            &provider,
            invocation,
            CancellationToken::new(),
            None,
            |_| Ok(()),
        );
        let error = tokio::time::timeout(std::time::Duration::from_secs(3), call)
            .await
            .unwrap()
            .unwrap_err();
        assert!(matches!(error, Error::Database(_)), "{error}");
        assert!(error
            .to_string()
            .contains("injected terminal write failure"));
        let recorded = store.llm_call(&id).await.unwrap().unwrap();
        assert_eq!(recorded.status, "running");
        assert_eq!(recorded.error_kind, None);
        assert_eq!(recorded.input_tokens, Some(8));
    }
    store.close().await;
}

#[test]
fn the_gateway_owns_selection_evidence_not_serialized_invocations() {
    let invocation = model_test(ModelRequest {
        model: ModelSpec::new("test"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    });
    assert_eq!(
        invocation.selection_reason,
        Some(SelectionReason::TestTarget)
    );
    let mut payload = serde_json::to_value(&invocation).unwrap();
    assert!(payload.get("selection_reason").is_none());
    payload["selection_reason"] = "public_name".into();
    let decoded: ModelInvocation = serde_json::from_value(payload).unwrap();
    assert_eq!(decoded.request, invocation.request);
    assert_eq!(decoded.selection_reason, None);
}

impl Provider for StallAfterFirstText {
    fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
        let first = stream::iter([Ok(ModelEvent::TextDelta("first".into()))]);
        Box::pin(first.chain(stream::pending()))
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_interrupts_a_provider_that_stops_polling_its_token() {
    let invocation = model_test(ModelRequest {
        model: ModelSpec::new("test"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    });
    let token = CancellationToken::new();
    let result = execute(
        &StallAfterFirstText,
        invocation,
        token.clone(),
        None,
        |_| {
            token.cancel();
            Ok(())
        },
    );
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), result)
        .await
        .expect("the provider can no longer block cancellation");
    assert!(matches!(result, Err(Error::Cancelled)));
}

impl Provider for OpenAfterDone {
    fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
        let events = stream::iter([
            Ok(ModelEvent::TextDelta("answer".into())),
            Ok(ModelEvent::Done(FinishReason::Stop)),
        ]);
        Box::pin(events.chain(stream::pending()))
    }
}

#[tokio::test(start_paused = true)]
async fn done_finishes_the_call_without_waiting_for_the_connection_to_close() {
    let invocation = model_test(ModelRequest {
        model: ModelSpec::new("test"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    });
    let mut events = Vec::new();
    let call = execute(
        &OpenAfterDone,
        invocation,
        CancellationToken::new(),
        None,
        |event| {
            events.push(event);
            Ok(())
        },
    );
    tokio::time::timeout(std::time::Duration::from_secs(1), call)
        .await
        .expect("Done must be terminal")
        .unwrap();
    assert_eq!(
        events,
        [
            ModelEvent::TextDelta("answer".into()),
            ModelEvent::Done(FinishReason::Stop)
        ]
    );
}
