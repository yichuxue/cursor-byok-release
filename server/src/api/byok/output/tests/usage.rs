use axum::body::to_bytes;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{complete, projected, protocol, streamed, Output, Protocol};
use crate::{
    model::{ModelInvocation, NewLlmCall, ProviderType, Usage},
    provider::{CallScope, FinishReason, ModelEvent, Provider, ProviderStream},
    store::Store,
};

struct Reports {
    store: Store,
    source: ProviderType,
    reports: Vec<Usage>,
}

impl Provider for Reports {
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
        let store = self.store.clone();
        let source = self.source;
        let reports = self.reports.clone();
        Box::pin(async_stream::try_stream! {
            let recorder = scope.start(store, NewLlmCall {
                call_id: invocation.call_id,
                run_id: invocation.run_id,
                conversation_id: invocation.conversation_id,
                provider_call_index: 0,
                selection_reason: invocation.selection_reason,
                model_hash: "test".into(),
                provider_type: source,
                provider_url: "https://supplier.invalid".into(),
                request_type: source,
                request_url: "https://supplier.invalid".into(),
                model_id: "test".into(),
                display_name: "Test".into(),
                reasoning_effort: None,
                fast: false,
                context_window_tokens: None,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            }).await?;
            for report in reports {
                let event = ModelEvent::Usage(report);
                recorder.event(&event).await?;
                yield event;
            }
            let done = ModelEvent::Done(FinishReason::Stop);
            recorder.event(&done).await?;
            yield done;
        })
    }
}

async fn verify(provider: &Reports, protocol: Protocol, expected: Value, total: Option<i64>) {
    for stream in [false, true] {
        let request = protocol::parse(
            Protocol::Chat,
            &json!({"model":"local", "messages":[{"role":"user", "content":"test"}]}),
        )
        .unwrap()
        .request;
        let (id, call) = projected(provider, request, CancellationToken::new());
        let usage = if stream {
            let response = streamed(
                protocol,
                call,
                id.clone(),
                "local".into(),
                Output::default(),
                false,
            );
            let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
            let body = std::str::from_utf8(&bytes).unwrap();
            assert!(!body.contains("event: error"));
            let reports: Vec<_> = body
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter(|data| *data != "[DONE]")
                .map(|data| serde_json::from_str::<Value>(data).unwrap())
                .filter_map(|event| match protocol {
                    Protocol::Responses => event.pointer("/response/usage").cloned(),
                    _ => event.get("usage").cloned(),
                })
                .collect();
            assert_eq!(reports.len(), 1, "{body}");
            reports.into_iter().next().unwrap()
        } else {
            complete(protocol, call, &id, "local", Output::default())
                .await
                .unwrap()
                .0["usage"]
                .clone()
        };
        let saved = provider.store.llm_call(&id).await.unwrap().unwrap();
        assert_eq!(saved.status, "completed");
        assert_eq!(saved.total_tokens, total);
        let snapshot = Output {
            usage: Some(serde_json::from_value(saved.usage.unwrap()).unwrap()),
            ..Default::default()
        };
        assert_eq!(usage, snapshot.usage_json(protocol));
        assert_eq!(usage, expected, "{protocol:?}, stream={stream}");
    }
}

#[tokio::test]
async fn projected_usage_corrections_match_json_and_sse() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("usage.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let mut provider = Reports {
        store,
        source: ProviderType::Anthropic,
        reports: vec![
            Usage {
                cache_read_tokens: Some(2),
                output_tokens: Some(5),
                total_tokens: Some(12),
                ..Default::default()
            },
            Usage {
                cache_read_tokens: Some(3),
                output_tokens: Some(5),
                ..Default::default()
            },
        ],
    };
    for (protocol, expected) in [
        (
            Protocol::Chat,
            json!({"prompt_tokens":null,"completion_tokens":5,"total_tokens":null,"prompt_tokens_details":{"cached_tokens":3}}),
        ),
        (
            Protocol::Responses,
            json!({"input_tokens":null,"output_tokens":5,"total_tokens":null,"input_tokens_details":{"cached_tokens":3}}),
        ),
        (
            Protocol::Messages,
            json!({"input_tokens":null,"output_tokens":5,"cache_read_input_tokens":3}),
        ),
    ] {
        verify(&provider, protocol, expected, None).await;
    }
    provider.source = ProviderType::OpenAiChat;
    verify(
        &provider,
        Protocol::Responses,
        json!({"input_tokens":null,"output_tokens":5,"total_tokens":12,"input_tokens_details":{"cached_tokens":3}}),
        Some(12),
    ).await;
    provider.store.close().await;
}

#[tokio::test]
async fn projected_usage_preserves_partial_reports_and_explicit_zero() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("usage.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let mut provider = Reports {
        store,
        source: ProviderType::Anthropic,
        reports: vec![
            Usage {
                input_tokens: Some(7),
                total_tokens: Some(0),
                ..Default::default()
            },
            Usage {
                cache_write_tokens: Some(3),
                ..Default::default()
            },
            Usage {
                output_tokens: Some(2),
                ..Default::default()
            },
        ],
    };
    for (protocol, expected) in [
        (
            Protocol::Chat,
            json!({"prompt_tokens":10,"completion_tokens":2,"total_tokens":0}),
        ),
        (
            Protocol::Responses,
            json!({"input_tokens":10,"output_tokens":2,"total_tokens":0}),
        ),
        (
            Protocol::Messages,
            json!({"input_tokens":7,"output_tokens":2,"cache_creation_input_tokens":3}),
        ),
    ] {
        verify(&provider, protocol, expected, Some(0)).await;
    }
    provider.reports.push(Usage {
        output_tokens: Some(0),
        ..Default::default()
    });
    verify(
        &provider,
        Protocol::Chat,
        json!({"prompt_tokens":10,"completion_tokens":0,"total_tokens":10}),
        Some(10),
    )
    .await;
    provider.store.close().await;
}
