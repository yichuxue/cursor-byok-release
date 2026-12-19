use super::*;

#[tokio::test]
async fn failed_frames_keep_reported_usage_without_emitting_content_or_retrying() {
    let usage = json!({"promptTokenCount":7,"cachedContentTokenCount":2});
    let blocked = json!({"promptFeedback":{"blockReason":"SAFETY"},"usageMetadata":usage});
    let failed = json!({"error":{"message":"failed"},"usageMetadata":usage});
    let conflicting = json!({
        "candidates":[{"content":{"parts":[{"text":"ignored"}]},"finishReason":"STOP"}],
        "usageMetadata":usage
    });
    for (call_id, reply) in [
        ("blocked", Reply::stream(frame(blocked.clone()))),
        ("failed", Reply::stream(frame(failed))),
        (
            "sse-error",
            Reply::stream(format!("event: error\n{}", frame(conflicting))),
        ),
        ("blocked-json", Reply::json(blocked)),
    ] {
        let streaming = reply.content_type == "text/event-stream";
        let (base, received, task) = script(vec![reply]).await;
        let (_directory, store) = fixtures::temp_store().await;
        let mut config = input(&base);
        if !streaming {
            config.base_url = format!("{base}/v1beta/models/gemini-test:generateContent");
            config.use_full_url = true;
        }
        let model = store.create_model(&config).await.unwrap();
        let provider = routed_provider(&store);
        let events = provider
            .stream(
                invocation(&model.model_hash, call_id),
                CancellationToken::new(),
            )
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(
            events.as_slice(),
            [
                Ok(ModelEvent::Start { .. }),
                Err(cursor_server::Error::Provider(_))
            ]
        ));
        assert_eq!(received.lock().await.len(), 1);
        let call = store.llm_call(call_id).await.unwrap().unwrap();
        assert_eq!(call.status, "error");
        assert_eq!(call.send_state, SendState::ResponseReceived);
        assert_eq!(call.input_tokens, Some(7), "{call_id}");
        assert_eq!(call.cache_read_tokens, Some(2));
        assert_eq!(call.output_tokens, None);
        assert_eq!(call.estimated_cost_usd, None);
        let attempts = store.llm_call_attempts(call_id).await.unwrap();
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(attempt.status, call.status);
        assert_eq!(attempt.send_state, call.send_state);
        assert_eq!(attempt.input_tokens, call.input_tokens);
        assert_eq!(attempt.cache_read_tokens, call.cache_read_tokens);
        assert_eq!(attempt.output_tokens, call.output_tokens);
        assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
        task.abort();
        store.close().await;
    }
}
