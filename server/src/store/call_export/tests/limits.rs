use super::{export, history, CallFilter, SendState, Value};
use crate::{
    model::ProviderType,
    store::{CallSearchMode, LlmCallMetrics, ModelLimits},
};

#[tokio::test]
async fn cancelled_attempt_keeps_its_sent_limit_without_backfilling_history() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        r#"INSERT INTO model_channels(channel_id, name, protocol, base_url, created_at_ms, updated_at_ms)
           VALUES ('channel', 'Fixture', 'openai-chat', 'https://supplier.invalid', 1, 1);
           INSERT INTO channel_models(model_hash, channel_id, model_id, selected, created_at_ms)
           VALUES ('beta', 'channel', 'beta-model', 1, 1);
           UPDATE llm_call_requests SET body_json = '{"max_completion_tokens":512,"context_window_tokens":5120,"messages":"PRIVATE_BODY"}'
           WHERE call_id = 'cursor-editor-251';
           UPDATE llm_calls SET status = 'running', send_state = 'unknown', finish_reason = NULL,
               context_window_tokens = 8192, error_kind = NULL, error_message = NULL
           WHERE call_id = 'cursor-editor-249';"#,
    )
    .execute(store.pool())
    .await
    .unwrap();

    let id = "cursor-editor-249";
    let parameters = ProviderType::OpenAiChat.recorded_parameters(&serde_json::json!({
        "max_completion_tokens": 2048, "messages": "PRIVATE_PROMPT"
    }));
    store
        .start_llm_attempt(
            id,
            Some("supplier.invalid"),
            &LlmCallMetrics {
                send_state: SendState::SendStarted,
                request_started_at_ms: Some(1250),
                request_parameters: Some(parameters),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    store
        .finish_llm_call(id, "cancelled", None, 2, None, None)
        .await
        .unwrap();
    let model = store.channel_catalog().await.unwrap().1.remove(0);
    store
        .set_model_limits(
            &model.model_hash,
            &model.test_version,
            ModelLimits {
                context_window_tokens: Some(32768),
                max_output_tokens: Some(4096),
            },
        )
        .await
        .unwrap();

    let filter = CallFilter {
        model_ids: &["beta".into()],
        range: Some(1249..1252),
        ..Default::default()
    };
    let page = store.call_page(1, 2, filter.clone()).await.unwrap();
    let (summary, value, text) = export(&store, filter).await;
    assert_eq!((summary.exported_calls, summary.exported_attempts), (2, 3));
    assert!(!text.contains("PRIVATE_"));
    let historical = &value["calls"][0];
    assert_eq!(historical["call_id"], "cursor-editor-251");
    assert_eq!(page.calls[0].context_window_tokens, None);
    assert_eq!(
        historical["metadata"].get("context_window_tokens"),
        Some(&Value::Null)
    );
    for attempt in historical["attempts"].as_array().unwrap() {
        assert_eq!(attempt.get("max_output_tokens"), Some(&Value::Null));
    }
    let cancelled = &value["calls"][1];
    assert_eq!(cancelled["call_id"], id);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(page.calls[1].context_window_tokens, Some(8192));
    assert_eq!(cancelled["metadata"]["context_window_tokens"], 8192);
    let attempt = &cancelled["attempts"][0];
    assert_eq!(attempt["status"], "cancelled");
    assert_eq!(attempt["send_state"], "send_started");
    assert_eq!(attempt["max_output_tokens"], 2048);
    assert_eq!(attempt.get("output_tokens"), Some(&Value::Null));
    assert_eq!(attempt.get("estimated_cost_usd"), Some(&Value::Null));
}

#[tokio::test]
async fn history_and_export_only_accept_recorded_positive_integer_context_windows() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "PRAGMA ignore_check_constraints = ON;
         UPDATE llm_calls SET context_window_tokens = CASE provider_call_index
             WHEN 251 THEN 1
             WHEN 250 THEN 2147483647
             WHEN 249 THEN 0
             WHEN 248 THEN -1
             WHEN 247 THEN 1.5
             WHEN 246 THEN 2147483648
             WHEN 245 THEN 'PRIVATE_CONTEXT'
             WHEN 244 THEN x'3132'
         END WHERE provider_call_index >= 244;
         PRAGMA ignore_check_constraints = OFF;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        range: Some(1244..2001),
        ..Default::default()
    };
    let page = store.call_page(1, 10, filter.clone()).await.unwrap();
    let (summary, value, text) = export(&store, filter).await;
    assert_eq!(summary.exported_calls, 9);
    assert_eq!(page.calls.len(), 9);
    assert!(!text.contains("PRIVATE_"));
    assert_eq!(page.calls[0].route, "cursor_official");
    assert_eq!(page.calls[0].context_window_tokens, None);
    assert_eq!(value["calls"][0].get("metadata"), Some(&Value::Null));
    for (index, row) in page.calls.iter().enumerate().skip(1) {
        let expected = match row.call_id.as_str() {
            "cursor-editor-251" => Some(1),
            "cursor-editor-250" => Some(i64::from(i32::MAX)),
            _ => None,
        };
        let call = &value["calls"][index];
        assert_eq!(call["call_id"], row.call_id);
        assert_eq!(row.context_window_tokens, expected);
        assert_eq!(
            call["metadata"].get("context_window_tokens"),
            Some(&serde_json::json!(expected))
        );
    }
}

#[tokio::test]
async fn only_valid_limits_on_sent_attempts_reach_history_and_export() {
    let (_directory, store) = history().await;
    let id = "cursor-editor-251";
    for (stored, expected) in [
        ("1", Some(1)),
        ("2147483647", Some(i64::from(i32::MAX))),
        ("0", None),
        ("-1", None),
        ("1.5", None),
        ("2147483648", None),
        ("'PRIVATE_LIMIT'", None),
    ] {
        sqlx::raw_sql(&format!(
            "PRAGMA ignore_check_constraints = ON;
             UPDATE llm_call_attempts SET max_output_tokens = {stored} WHERE call_id = 'cursor-editor-251';
             PRAGMA ignore_check_constraints = OFF;"
        ))
        .execute(store.pool())
        .await
        .unwrap();
        let history = store.llm_call_attempts(id).await.unwrap();
        let filter = CallFilter {
            search: id,
            search_mode: CallSearchMode::CallId,
            ..Default::default()
        };
        let (summary, value, text) = export(&store, filter).await;
        assert_eq!(summary.exported_attempts, 2);
        assert!(!text.contains("PRIVATE_"));
        for (index, limit) in [None, expected].into_iter().enumerate() {
            let attempt = &value["calls"][0]["attempts"][index];
            assert_eq!(history[index].max_output_tokens, limit);
            assert_eq!(attempt["attempt_id"], history[index].attempt_id);
            assert_eq!(
                attempt.get("max_output_tokens"),
                Some(&serde_json::json!(limit))
            );
        }
    }
}
