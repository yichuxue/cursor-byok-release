use super::{history, search_filter, CallFilter, Store};
use crate::store::{CallMetric, CallSearchMode};

async fn assert_ids(store: &Store, filter: CallFilter<'_>, expected: &[&str]) {
    let page = store.call_page(1, 10, filter).await.unwrap();
    assert_eq!(page.total, expected.len() as i64);
    let ids: Vec<_> = page
        .calls
        .iter()
        .map(|call| call.call_id.as_str())
        .collect();
    assert_eq!(ids, expected);
}

#[tokio::test]
async fn exact_identifiers_keep_case_spaces_and_literal_characters_in_their_own_field() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET call_id = ' Á%_ID ', conversation_id = 'other' WHERE call_id = 'call-001';
         UPDATE llm_calls SET conversation_id = ' Á%_ID ' WHERE call_id = 'call-002';
         UPDATE llm_calls SET model_id = ' Á%_ID ' WHERE call_id = 'call-003';
         UPDATE llm_calls SET call_id = '   ', conversation_id = '' WHERE call_id = 'call-004';
         UPDATE llm_calls SET call_id = '', conversation_id = '   ' WHERE call_id = 'call-005';",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let routes = ["local_byok".into(), "cursor_official".into()];
    for (mode, expected) in [
        (CallSearchMode::CallId, " Á%_ID "),
        (CallSearchMode::SessionId, "call-002"),
    ] {
        for search in ["", "   ", "\t\n", "Á%_ID", " Á%_id ", " Á%_", "%_"] {
            let filter = CallFilter {
                search_mode: mode,
                search,
                routes: &routes,
                ..Default::default()
            };
            assert_ids(&store, filter, &[]).await;
        }
        let filter = CallFilter {
            search_mode: mode,
            search: " Á%_ID ",
            routes: &routes,
            ..Default::default()
        };
        assert_ids(&store, filter, &[expected]).await;
    }
    let text = search_filter(" \u{85} á%_id \u{feff} ");
    assert_eq!(text.search_mode, CallSearchMode::Text);
    assert_ids(&store, text, &["call-003", "call-002", " Á%_ID "]).await;
}

#[tokio::test]
async fn exact_call_id_uses_the_displayed_official_prefix_and_retains_local_collisions() {
    let (_directory, store) = history().await;
    sqlx::query("UPDATE llm_calls SET call_id = 'cursor:official' WHERE call_id = 'call-001'")
        .execute(store.pool())
        .await
        .unwrap();
    let filter = CallFilter {
        search_mode: CallSearchMode::CallId,
        search: "cursor:official",
        ..Default::default()
    };
    for (number, route) in [(1, "cursor_official"), (2, "local_byok")] {
        let page = store.call_page(number, 1, filter.clone()).await.unwrap();
        assert_eq!((page.page, page.total, page.calls.len()), (number, 2, 1));
        assert_eq!(page.calls[0].call_id, "cursor:official");
        assert_eq!(page.calls[0].route, route);
        let scoped = CallFilter {
            source: Some(route),
            ..filter.clone()
        };
        let selected = store.call_page(1, 10, scoped).await.unwrap();
        assert_eq!(selected.total, 1);
        assert_eq!(selected.calls[0].route, route);
    }
    for search in [
        "official",
        "Cursor:official",
        "cursor:off",
        "cursor:ignored",
    ] {
        let unmatched = CallFilter {
            search,
            ..filter.clone()
        };
        assert_ids(&store, unmatched, &[]).await;
    }
    for (metric, route) in [
        (CallMetric::Tokens, "local_byok"),
        (CallMetric::TokensMissing, "cursor_official"),
    ] {
        let scoped = CallFilter {
            metric: Some(metric),
            ..filter.clone()
        };
        let selected = store.call_page(1, 10, scoped).await.unwrap();
        assert_eq!(selected.total, 1);
        assert_eq!(selected.calls[0].route, route);
    }
}

#[tokio::test]
async fn exact_session_only_matches_recorded_session_ids() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET conversation_id = call_id WHERE call_id = 'call-001';
         INSERT INTO cursor_run_traces(request_id, route, conversation_id, status, received_at_ms)
         VALUES ('blank', 'cursor_official', '', 'completed', 2100),
                ('same-raw', 'cursor_official', 'same-raw', 'completed', 2200),
                ('same-prefixed', 'cursor_official', 'cursor:same-prefixed', 'completed', 2250),
                ('thread', 'cursor_official', 'thread-a', 'completed', 2300),
                ('ignored-thread', 'local_byok', 'thread-a', 'completed', 2400);",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let filter = CallFilter {
        search_mode: CallSearchMode::SessionId,
        search: "thread-a",
        ..Default::default()
    };
    assert_ids(
        &store,
        filter.clone(),
        &[
            "cursor:thread",
            "cursor-editor-old",
            "cursor-agents-window-old",
        ],
    )
    .await;
    for search in [
        "official",
        "blank",
        "hidden",
        "call-001",
        "THREAD-A",
        "thread",
        "same-raw",
        "cursor:same-prefixed",
    ] {
        let unmatched = CallFilter {
            search,
            ..filter.clone()
        };
        assert_ids(&store, unmatched, &[]).await;
    }
}
