use super::{export, history, CallFilter, Store, Value};
use crate::store::{CallMetric, CallSearchMode};

async fn reconciled(store: &Store, filter: CallFilter<'_>, expected: usize) -> Vec<Value> {
    let (summary, mut document, text) = export(store, filter.clone()).await;
    assert!(!text.contains("PRIVATE_"));
    assert!(!summary.truncated);
    assert_eq!(summary.total_calls, expected as i64);
    assert_eq!(summary.exported_calls, summary.total_calls);
    let calls = std::mem::take(document["calls"].as_array_mut().unwrap());
    assert_eq!(calls.len(), expected);
    for number in 1..=expected.max(1).div_ceil(37) {
        let page = store
            .call_page(number as i64, 37, filter.clone())
            .await
            .unwrap();
        assert_eq!(page.total, summary.total_calls);
        assert_eq!(page.page, number as i64);
        let exported = &calls[(number - 1) * 37..(number * 37).min(expected)];
        assert_eq!(page.calls.len(), exported.len());
        for (row, call) in page.calls.iter().zip(exported) {
            assert_eq!(call["call_id"], row.call_id);
            assert_eq!(call["route"], row.route);
        }
    }
    calls
}

#[tokio::test]
async fn exact_session_exports_intersect_all_filters_across_pages() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET conversation_id = ' Target%_Thread ';
         UPDATE llm_calls SET input_tokens = NULL WHERE provider_call_index = 240;
         UPDATE llm_calls SET status = 'error' WHERE provider_call_index = 242;
         UPDATE llm_calls SET model_hash = 'beta' WHERE provider_call_index = 244;
         UPDATE llm_calls SET call_id = 'cursor-inference-246' WHERE provider_call_index = 246;
         UPDATE llm_calls SET conversation_id = ' Target%_Thread extra ' WHERE provider_call_index = 248;",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        search_mode: CallSearchMode::SessionId,
        search: " Target%_Thread ",
        routes: &["cursor_editor".into()],
        source: Some("cursor_editor"),
        model_ids: &["alpha".into()],
        status: Some("completed"),
        range: Some(1010..1250),
        metric: Some(CallMetric::Tokens),
    };
    let calls = reconciled(&store, filter.clone(), 115).await;
    for (call, number) in calls.iter().zip((10..=238).rev().step_by(2)) {
        assert_eq!(call["call_id"], format!("cursor-editor-{number:03}"));
        assert_eq!(call["conversation_id"], filter.search);
    }
    for search in ["", "  ", "Target%_Thread", " target%_thread ", " Target%_"] {
        let unmatched = CallFilter {
            search,
            ..filter.clone()
        };
        reconciled(&store, unmatched, 0).await;
    }
}

#[tokio::test]
async fn exact_call_export_keeps_both_sources_and_excludes_hidden_session_ids() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET call_id = 'cursor:official', conversation_id = 'local', created_at_ms = 2000
             WHERE provider_call_index = 1;
         UPDATE llm_calls SET conversation_id = call_id WHERE provider_call_index = 2;
         UPDATE llm_calls SET call_id = 'model-test-current', conversation_id = 'hidden'
             WHERE provider_call_index = 3;
         UPDATE llm_calls SET conversation_id = char(12288, 160, 65279) WHERE provider_call_index = 4;
         INSERT INTO cursor_run_traces(request_id, route, conversation_id, status, received_at_ms)
         VALUES ('same', 'cursor_official', 'same', 'completed', 2001),
                ('prefixed', 'cursor_official', 'cursor:prefixed', 'completed', 2002),
                ('valid', 'cursor_official', 'local', 'completed', 2003),
                ('blank', 'cursor_official', char(12288, 160, 65279), 'completed', 2004);",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        search_mode: CallSearchMode::CallId,
        search: "cursor:official",
        routes: &["cursor_editor".into()],
        ..Default::default()
    };
    let collision = reconciled(&store, filter.clone(), 2).await;
    assert_eq!(collision[0]["route"], "cursor_official");
    assert!(collision[0]["metadata"].is_null());
    assert!(collision[0]["conversation_id"].is_null());
    assert_eq!(collision[1]["route"], "local_byok");
    assert_eq!(collision[1]["conversation_id"], "local");
    assert_eq!(collision[1]["metadata"]["model_hash"], "beta");
    for (index, record) in collision.iter().enumerate() {
        let page = store
            .call_page(index as i64 + 1, 1, filter.clone())
            .await
            .unwrap();
        assert_eq!(page.calls[0].route, record["route"]);
    }
    for (call_id, hidden) in [
        ("cursor:official", "official"),
        ("cursor:same", "same"),
        ("cursor:prefixed", "cursor:prefixed"),
        ("cursor-editor-002", "cursor-editor-002"),
        ("cursor-editor-004", "\u{3000}\u{a0}\u{feff}"),
        ("cursor:blank", "\u{3000}\u{a0}\u{feff}"),
        ("model-test-current", "hidden"),
    ] {
        let by_call = CallFilter {
            source: call_id.starts_with("cursor:").then_some("cursor_official"),
            search: call_id,
            ..filter.clone()
        };
        let rows = reconciled(&store, by_call, 1).await;
        assert_eq!(rows[0]["call_id"], call_id);
        assert_eq!(rows[0].get("conversation_id"), Some(&Value::Null));
        let by_session = CallFilter {
            search_mode: CallSearchMode::SessionId,
            search: hidden,
            ..filter.clone()
        };
        reconciled(&store, by_session, 0).await;
    }
    let by_session = CallFilter {
        search_mode: CallSearchMode::SessionId,
        search: "local",
        ..filter
    };
    let rows = reconciled(&store, by_session, 2).await;
    assert_eq!(rows[0]["call_id"], "cursor:valid");
    assert_eq!(rows[1]["call_id"], "cursor:official");
    assert!(rows.iter().all(|row| row["conversation_id"] == "local"));
}
