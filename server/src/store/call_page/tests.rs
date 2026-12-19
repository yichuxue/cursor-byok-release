use super::{CallFilter, Store};

mod exact;
mod metrics;

fn search_filter(search: &str) -> CallFilter<'_> {
    CallFilter {
        search,
        ..Default::default()
    }
}

fn status_filter(status: &str) -> CallFilter<'_> {
    CallFilter {
        status: Some(status),
        ..Default::default()
    }
}

async fn history() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("calls.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    sqlx::raw_sql(
        "WITH RECURSIVE samples(number) AS (
            VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 501
         ), history(call_id, conversation_id, model_id, status, created_at_ms) AS (
            SELECT printf('call-%03d', number), 'recent', 'common', 'completed', 1000 FROM samples
            UNION ALL VALUES
                ('cursor-editor-old', 'thread-a', 'Rare%_Model-Árvore', 'error', 100),
                ('cursor-agents-window-old', 'thread-a', 'RareXYModel', 'completed', 100),
                ('cursor-inference-old', 'thread-b', 'common', 'error', 100),
                ('model-test-old', 'hidden', 'test', 'completed', 100),
                ('external-api:old', 'thread-c', 'common', 'running', 100)
         )
         INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
            request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed, duration_ms, input_tokens, output_tokens
         ) SELECT call_id, call_id, conversation_id, 0, 'plugin', '', 'plugin', '', model_id,
                  model_id, status, created_at_ms, 1, 0, 0, 20, 35, 8 FROM history;
         INSERT INTO cursor_run_traces (request_id, route, status, received_at_ms, finished_at_ms)
         VALUES ('official', 'cursor_official', 'completed', 2000, 2042),
                ('ignored', 'local_byok', 'completed', 3000, 3001);",
    )
    .execute(store.pool())
    .await
    .unwrap();
    (directory, store)
}

#[tokio::test]
async fn call_destination_only_exposes_the_http_host_and_port() {
    let (_directory, store) = history().await;
    for (endpoint, host) in [
        (
            "https://example.invalid:9443/api/private?note=hidden#hash",
            Some("example.invalid:9443"),
        ),
        ("http://[::1]:9000/v1/", Some("[::1]:9000")),
        (
            "https://fixture@example.invalid/v1",
            Some("example.invalid"),
        ),
        ("plugin://local/path", None),
        ("not a URL", None),
    ] {
        sqlx::query(
            "UPDATE llm_calls SET request_url = ?, request_type = 'openai-chat', ttft_ms = 0,
              response_model_id = 'version-2', http_status = 200 WHERE call_id = 'call-501'",
        )
        .bind(endpoint)
        .execute(store.pool())
        .await
        .unwrap();
        let page = store
            .call_page(1, 5, search_filter("call-501"))
            .await
            .unwrap();
        let row = &page.calls[0];
        assert_eq!(row.destination.as_deref(), host);
        assert_eq!(row.model_id, "common");
        assert_eq!(row.response_model_id.as_deref(), Some("version-2"));
        assert_eq!(row.protocol, "openai-chat");
        assert_eq!((row.ttft_ms, row.http_status), (Some(0), Some(200)));
    }
    let page = store.call_page(1, 1, Default::default()).await.unwrap();
    let official = &page.calls[0];
    assert_eq!(official.protocol, "cursor-run-sse");
    assert!(official.response_model_id.is_none());
    assert!(official.destination.is_none());
    assert!(official.ttft_ms.is_none());
}

#[tokio::test]
async fn merged_pages_are_stable_across_tied_timestamps_and_clamp_to_bounds() {
    let (_directory, store) = history().await;
    let first = store.call_page(0, 0, Default::default()).await.unwrap();
    assert_eq!((first.page, first.calls.len()), (1, 1));
    let official = &first.calls[0];
    assert_eq!(official.call_id, "cursor:official");
    assert_eq!(official.route, "cursor_official");
    assert!(official.conversation_id.is_empty());
    assert_eq!(official.model_id, "Cursor");
    assert_eq!(official.created_at_ms, 2000);
    assert_eq!(official.duration_ms, Some(42));
    assert_eq!(official.total_tokens, None);
    assert_eq!(
        (official.input_tokens, official.output_tokens),
        (None, None)
    );

    let mut calls = Vec::new();
    for page in [1, 2, 3, 4, 5, 999] {
        let result = store
            .call_page(page, 200, Default::default())
            .await
            .unwrap();
        assert_eq!(result.page, page.min(6));
        assert_eq!(result.total, 507);
        assert_eq!(result.calls.len(), if page < 6 { 100 } else { 7 });
        calls.extend(result.calls);
    }
    assert!(calls.windows(2).all(|pair| {
        (pair[0].created_at_ms, &pair[0].call_id) > (pair[1].created_at_ms, &pair[1].call_id)
    }));
    assert_eq!(calls[1].call_id, "call-501");
    assert_eq!(calls[501].call_id, "call-001");
    for call in &calls[1..] {
        assert_eq!(
            call.route,
            crate::calls::route(&call.call_id, call.selection_reason)
        );
    }
}

#[tokio::test]
async fn filters_match_literal_text_and_localized_sources_before_pagination() {
    let (_directory, store) = history().await;
    for search in [" RE%_M ", "%", "_", "TOR-OLD", "árvore"] {
        let result = store.call_page(1, 20, search_filter(search)).await.unwrap();
        assert_eq!(result.total, 1);
        let call = &result.calls[0];
        assert_eq!(call.call_id, "cursor-editor-old");
        assert_eq!(call.status, "error");
        assert_eq!((call.input_tokens, call.output_tokens), (Some(35), Some(8)));
    }
    let session = store
        .call_page(
            1,
            20,
            CallFilter {
                search: " THREAD-A ",
                ..status_filter("completed")
            },
        )
        .await
        .unwrap();
    assert_eq!(session.total, 1);
    assert_eq!(session.calls[0].route, "cursor_agents_window");

    let routes = ["cursor_agents_window".into(), "cursor_inference".into()];
    let source = store
        .call_page(
            2,
            1,
            CallFilter {
                routes: &routes,
                ..search_filter("Cursor 推理")
            },
        )
        .await
        .unwrap();
    assert_eq!((source.page, source.total), (2, 2));
    assert_eq!(source.calls[0].route, "cursor_agents_window");
    let errors = store
        .call_page(
            1,
            20,
            CallFilter {
                routes: &routes,
                search: "thread-a",
                ..status_filter("error")
            },
        )
        .await
        .unwrap();
    assert_eq!(errors.total, 2);
    assert_eq!(errors.calls[0].route, "cursor_inference");
    assert_eq!(errors.calls[1].route, "cursor_editor");

    let test = store.call_page(1, 20, search_filter("test")).await.unwrap();
    assert!(test.calls[0].conversation_id.is_empty());
    let empty = store
        .call_page(9, 20, search_filter("hidden"))
        .await
        .unwrap();
    assert_eq!((empty.page, empty.total), (1, 0));
    assert!(empty.calls.is_empty());
}

#[tokio::test]
async fn exact_source_intersects_search_scope_and_status_before_paging() {
    let (_directory, store) = history().await;
    for (source, total, first) in [
        ("cursor_editor", 1, "cursor-editor-old"),
        ("cursor_inference", 2, "cursor-inference-old"),
        ("model_test", 1, "model-test-old"),
        ("external_api", 1, "external-api:old"),
        ("local_byok", 501, "call-501"),
        ("cursor_official", 1, "cursor:official"),
    ] {
        let page = store
            .call_page(
                1,
                1,
                CallFilter {
                    source: Some(source),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total, total, "{source}");
        assert_eq!(page.calls[0].call_id, first);
    }
    let routes = ["cursor_editor".into()];
    let filter = CallFilter {
        source: Some("cursor_inference"),
        routes: &routes,
        status: Some("completed"),
        search: "thread-a",
        range: Some(100..101),
        ..Default::default()
    };
    let page = store.call_page(2, 1, filter.clone()).await.unwrap();
    assert_eq!((page.total, page.page), (1, 1));
    assert_eq!(page.calls[0].call_id, "cursor-agents-window-old");
    for source in ["external_api", "cursor_official", "*", "not-a-route"] {
        let page = store
            .call_page(
                1,
                1,
                CallFilter {
                    source: Some(source),
                    ..filter.clone()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total, 0);
    }
}

#[tokio::test]
async fn git_commit_requires_a_recorded_commit_setting_on_a_local_call() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET selection_reason = 'commit_setting'
            WHERE call_id IN ('call-501', 'call-499') OR created_at_ms = 100;
         UPDATE llm_calls SET call_id = 'commit-message-old' WHERE call_id = 'call-500';
         UPDATE llm_calls SET selection_reason = 'prepared_run' WHERE call_id = 'call-498';",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for (source, total, first) in [
        ("git_commit", 2, "call-501"),
        ("local_byok", 499, "commit-message-old"),
        ("cursor_editor", 1, "cursor-editor-old"),
        ("cursor_inference", 2, "cursor-inference-old"),
        ("model_test", 1, "model-test-old"),
        ("external_api", 1, "external-api:old"),
    ] {
        let page = store
            .call_page(
                1,
                3,
                CallFilter {
                    source: Some(source),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total, total, "{source}");
        assert_eq!(page.calls[0].call_id, first);
        assert_eq!(page.calls[0].route, source);
        for call in page.calls {
            assert_eq!(
                call.route,
                crate::calls::route(&call.call_id, call.selection_reason)
            );
        }
    }
    let routes = ["git_commit".into()];
    let filter = CallFilter {
        search: "Git 提交",
        routes: &routes,
        ..Default::default()
    };
    let page = store.call_page(2, 1, filter.clone()).await.unwrap();
    assert_eq!((page.total, page.page), (2, 2));
    assert_eq!(page.calls[0].call_id, "call-499");
    let local = store
        .call_page(
            1,
            10,
            CallFilter {
                source: Some("local_byok"),
                ..filter
            },
        )
        .await
        .unwrap();
    assert_eq!(local.total, 0);
}

#[tokio::test]
async fn indexed_literal_search_preserves_case_folding_and_field_boundaries() {
    let (_directory, store) = history().await;
    sqlx::query("UPDATE llm_calls SET model_id = 'ſKy+Test' WHERE call_id = 'cursor-editor-old'")
        .execute(store.pool())
        .await
        .unwrap();
    for text in ["sky+test", "ſKY+TEST", "SKY+Test", "cursor:OFFICIAL"] {
        let result = store.call_page(1, 20, search_filter(text)).await.unwrap();
        assert_eq!(result.total, 1, "{text}");
    }
    for text in ["Testcursor-editor", "Test\0cursor-editor", "oldthread-a"] {
        let result = store.call_page(1, 20, search_filter(text)).await.unwrap();
        assert_eq!(result.total, 0, "{text}");
    }
}

#[tokio::test]
async fn overview_and_history_agree_on_statuses_usage_and_interrupted_calls_after_restart() {
    let (directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET status = 'cancelled', input_tokens = NULL, output_tokens = NULL,
                model_hash = 'stopped' WHERE call_id = 'cursor-inference-old';
         UPDATE llm_calls SET duration_ms = NULL, input_tokens = 0, output_tokens = 0
                WHERE status = 'running';
         INSERT INTO cursor_run_traces (request_id, route, status, received_at_ms)
         VALUES ('unfinished', 'cursor_official', 'running', 100);",
    )
    .execute(store.pool())
    .await
    .unwrap();
    let before = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(before.running_calls, 2);
    assert_eq!(before.interrupted_calls, 0);
    assert_eq!(before.failed_calls, 1);
    assert_eq!(before.cancelled_calls, 1);
    store.close().await;

    let path = directory.path().join("calls.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let overview = store
        .overview(Some(100), Some(1000), None, None)
        .await
        .unwrap();
    let metrics = overview.metrics;
    assert_eq!(metrics.llm_calls, 6);
    assert_eq!(metrics.successful_calls, 2);
    assert_eq!(metrics.failed_calls, 1);
    assert_eq!(metrics.cancelled_calls, 1);
    assert_eq!(metrics.running_calls, 0);
    assert_eq!(metrics.interrupted_calls, 2);
    assert_eq!(metrics.success_rate(), Some(2.0 / 3.0));
    assert_eq!(metrics.unknown_usage_calls, 2);
    assert_eq!(metrics.token_usage, 3 * (35 + 8));
    assert_eq!(overview.token_usage_series[0].unknown_usage_calls, 2);
    assert_eq!(
        overview.token_usage_series[0].total_tokens(),
        metrics.token_usage
    );
    let interrupted = store
        .call_page(1, 20, status_filter("interrupted"))
        .await
        .unwrap();
    assert_eq!(interrupted.total, 2);
    assert!(interrupted
        .calls
        .iter()
        .all(|call| call.duration_ms.is_none()));
    let filtered = store
        .overview(None, None, Some(r#"["stopped"]"#), None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(filtered.llm_calls, 1);
    assert_eq!(filtered.cancelled_calls, 1);
    assert_eq!(filtered.success_rate(), None);
    assert_eq!(filtered.unknown_usage_calls, 1);
    let all = store
        .overview(None, None, None, None)
        .await
        .unwrap()
        .metrics;
    assert_eq!(
        all.llm_calls,
        store
            .call_page(1, 20, Default::default())
            .await
            .unwrap()
            .total
    );
    for (status, count) in [
        ("completed", all.successful_calls),
        ("error", all.failed_calls),
        ("cancelled", all.cancelled_calls),
        ("interrupted", all.interrupted_calls),
        ("running", all.running_calls),
    ] {
        let page = store.call_page(1, 20, status_filter(status)).await.unwrap();
        assert_eq!(count, page.total, "{status}");
    }
}

#[tokio::test]
async fn overview_drill_down_uses_historical_identity_and_exact_half_open_bounds() {
    let (_directory, store) = history().await;
    sqlx::raw_sql(
        "UPDATE llm_calls SET model_hash = 'first', model_id = 'shared'
         WHERE call_id IN ('call-001', 'call-002', 'cursor-editor-old');
         UPDATE llm_calls SET model_hash = 'second', model_id = 'shared'
         WHERE call_id IN ('call-003', 'cursor-inference-old');
         UPDATE cursor_run_traces SET model_id = 'shared';",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for (range, ids, expected) in [
        (100..1000, vec![], 5),
        (100..2001, vec![], 507),
        (2000..2001, vec![], 1),
        (100..1000, vec!["first".into()], 1),
        (1000..2000, vec!["first".into()], 2),
        (1000..2001, vec!["first".into(), "second".into()], 3),
        (100..2001, vec!["removed".into()], 0),
    ] {
        let json = (!ids.is_empty()).then(|| serde_json::to_string(&ids).unwrap());
        let metrics = store
            .overview(Some(range.start), Some(range.end), json.as_deref(), None)
            .await
            .unwrap()
            .metrics;
        assert_eq!(metrics.llm_calls, expected);
        for (status, count) in [
            (None, metrics.llm_calls),
            (Some("completed"), metrics.successful_calls),
            (Some("error"), metrics.failed_calls),
            (Some("running"), metrics.running_calls),
        ] {
            let page = store
                .call_page(
                    999,
                    1,
                    CallFilter {
                        status,
                        range: Some(range.clone()),
                        model_ids: &ids,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!((page.total, page.page), (count, count.max(1)));
            assert_eq!(page.calls.len(), usize::from(count > 0));
            for row in page.calls {
                assert!(range.contains(&row.created_at_ms));
                assert!(ids.is_empty() || row.route != "cursor_official");
            }
        }
    }
    let matched = store
        .call_page(
            1,
            20,
            CallFilter {
                status: Some("error"),
                source: Some("cursor_inference"),
                metric: None,
                search: "Cursor 推理",
                search_mode: super::CallSearchMode::Text,
                routes: &["cursor_inference".into()],
                range: Some(100..1000),
                model_ids: &["second".into()],
            },
        )
        .await
        .unwrap();
    assert_eq!(matched.total, 1);
    assert_eq!(matched.calls[0].call_id, "cursor-inference-old");
}
