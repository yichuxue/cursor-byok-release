use std::time::Duration;

use tokio::sync::mpsc;

use super::*;

fn request() -> ModelRequest {
    ModelRequest {
        model: ModelSpec::new("test"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        history: Vec::new(),
    }
}

struct Supplier(mpsc::Sender<CancellationToken>);

impl Provider for Supplier {
    fn stream(&self, _: ModelInvocation, cancellation: CancellationToken) -> ProviderStream {
        self.0.try_send(cancellation).unwrap();
        Box::pin(stream::pending())
    }
}

#[tokio::test]
async fn projected_drop_only_cancels_its_supplier_and_precancel_never_starts_one() {
    let (sent, mut tokens) = mpsc::channel(2);
    let provider = Supplier(sent);
    let shutdown = CancellationToken::new();
    let (_, first) = external::projected(&provider, request(), shutdown.clone());
    let (_, other) = external::projected(&provider, request(), shutdown.clone());
    let first_token = tokens.try_recv().unwrap();
    let other_token = tokens.try_recv().unwrap();
    assert!(!first_token.is_cancelled());
    drop(first);
    assert!(first_token.is_cancelled());
    assert!(!other_token.is_cancelled());
    assert!(!shutdown.is_cancelled());
    shutdown.cancel();
    assert!(other_token.is_cancelled());
    drop(other);
    let (_, mut cancelled) = external::projected(&provider, request(), shutdown);
    assert!(matches!(cancelled.next(Ok).await, Err(Error::Cancelled)));
    assert!(tokens.is_empty());
}

#[tokio::test]
async fn projected_drop_cancel_error_and_eof_keep_measured_usage_and_release_the_writer() {
    for (after_text, abandon) in [
        (AfterText::Pending, true),
        (AfterText::Pending, false),
        (AfterText::Failure, false),
        (AfterText::Eof, false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("projected.db");
        let store = Store::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        let provider = HoldsWriter(store.clone(), after_text);
        let token = CancellationToken::new();
        let (id, mut call) = external::projected(&provider, request(), token.clone());
        let (event, finish) = call.next(Ok).await.unwrap();
        assert_eq!(event, ModelEvent::TextDelta("first".into()));
        assert_eq!(finish, None);
        let stalled = matches!(after_text, AfterText::Pending);
        tokio::time::timeout(Duration::from_secs(3), async {
            if !abandon {
                let mut next = Box::pin(call.next(Ok));
                if stalled {
                    assert!(futures_util::poll!(&mut next).is_pending());
                    token.cancel();
                    assert!(matches!(next.await, Err(Error::Cancelled)));
                } else {
                    assert!(matches!(next.await, Err(Error::Provider(_))));
                }
            }
            drop(call);
            store.pending_cancellations.close();
            store.pending_cancellations.wait().await;
        })
        .await
        .unwrap();
        let recorded = store.llm_call(&id).await.unwrap().unwrap();
        assert_eq!(recorded.status, if stalled { "cancelled" } else { "error" });
        assert_eq!(
            recorded.error_kind.as_deref(),
            (!stalled).then_some("provider")
        );
        assert_eq!(recorded.finish_reason, None);
        assert_eq!(recorded.input_tokens, Some(8));
        assert_eq!(recorded.output_tokens, None);
        store.close().await;
    }
}
