use crate::store::{overview::DAY_MS, StatisticsStorageScope, Store};
use sqlx::Row;

#[tokio::test]
async fn calendar_seeks_each_day_without_sorting_a_year_of_history() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    for (filter, index) in [
        (None, "llm_calls_calendar_created"),
        (Some(r#"["selected"]"#), "llm_calls_calendar_model"),
    ] {
        let sql = super::query(filter.is_some());
        let rows = sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}"))
            .bind(0_i64)
            .bind(365 * DAY_MS)
            .bind(filter)
            .fetch_all(store.pool())
            .await
            .unwrap();
        let plan = rows
            .iter()
            .map(|row| row.get::<&str, _>("detail"))
            .collect::<Vec<_>>()
            .join("; ");
        assert!(plan.contains(index), "{plan}");
        if filter.is_some() {
            assert!(plan.contains("model_hash=? AND created_at_ms>?"), "{plan}");
        }
        assert!(
            plan.contains("created_at_ms>? AND created_at_ms<?"),
            "{plan}"
        );
        assert!(plan.contains("cursor_official_calendar_received"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }
    store.close().await;
}

#[tokio::test]
async fn cleanup_preserves_usage_until_the_call_itself_is_removed() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("cleanup.db").display());
    let store = Store::connect(&url).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO llm_calls(
             call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
             request_type, request_url, model_id, display_name, status, created_at_ms,
             message_count, tool_count, detailed, total_tokens
         ) VALUES ('old', 'run', 'session', 0, 'plugin', '', 'plugin', '', 'local', 'local',
                   'completed', 1, 1, 0, 1, 7);
         INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
         VALUES ('old', '{}', '{}', 2);
         INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
         VALUES ('old-trace', 'cursor_official', 'completed', 2),
                ('boundary', 'cursor_official', 'completed', 3);",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for (scope, expected) in [
        (StatisticsStorageScope::Details, (3, 7, 1, 2)),
        (StatisticsStorageScope::All, (1, 0, 0, 1)),
    ] {
        let (_, cleanup) = store
            .prepare_statistics_cleanup(scope, Some(3))
            .await
            .unwrap();
        assert!(store
            .apply_statistics_cleanup(cleanup.unwrap())
            .await
            .unwrap());
        let (overview, calendar) = store
            .overview_with_calendar(0, DAY_MS, None, DAY_MS)
            .await
            .unwrap();
        let metrics = overview.metrics;
        let day = calendar.last().unwrap();
        assert_eq!(metrics.llm_calls, expected.0);
        assert_eq!(day.total_tokens, expected.1);
        assert_eq!(day.measured_calls, expected.2);
        assert_eq!(day.unknown_total_calls, expected.3);
        assert_eq!(metrics.token_usage, day.total_tokens);
        assert_eq!(metrics.measured_calls, day.measured_calls);
        assert_eq!(metrics.unknown_total_calls, day.unknown_total_calls);
    }
    store.close().await;
}

#[tokio::test]
async fn calendar_uses_utc_days_and_respects_selection_across_year_boundaries() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let start = 1_703_980_800_000;
    let end = start + 365 * DAY_MS;
    sqlx::query(
        "WITH samples(id, model, at_ms, total, reads) AS (VALUES
             ('before', 'selected', ?1 - 1, 90, NULL),
             ('first', 'selected', ?1, 0, NULL),
             ('other', 'other', ?1, 40, NULL),
             ('unknown', 'selected', ?1 + ?3 - 1, NULL, NULL),
             ('reads', 'selected', ?1 + ?3, NULL, 5),
             ('last', 'selected', ?2 - 1, 29, NULL),
             ('after', 'selected', ?2, 70, NULL)
         ) INSERT INTO llm_calls(
             call_id, run_id, conversation_id, provider_call_index, model_hash, provider_type,
             provider_url, request_type, request_url, model_id, display_name, status,
             created_at_ms, message_count, tool_count, detailed, total_tokens, cache_read_tokens
         ) SELECT id, id, id, 0, model, 'anthropic', '', 'anthropic', '', model, model,
                  'completed', at_ms, 1, 0, 0, total, reads FROM samples",
    )
    .bind(start)
    .bind(end)
    .bind(DAY_MS)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms) VALUES
            ('before', 'cursor_official', 'completed', ?1 - 1),
            ('official', 'cursor_official', 'completed', ?1),
            ('after', 'cursor_official', 'completed', ?2)",
    )
    .bind(start)
    .bind(end)
    .execute(store.pool())
    .await
    .unwrap();

    for (filter, first, calls) in [
        (None, (40, 2, 2), 6),
        (Some(r#"["selected"]"#), (0, 1, 1), 4),
    ] {
        let (overview, calendar) = store
            .overview_with_calendar(start, end, filter, end)
            .await
            .unwrap();
        assert_eq!(overview.metrics.llm_calls, calls);
        assert_eq!(calendar.len(), 365);
        assert_eq!(overview.token_usage_series.len(), calendar.len());
        for (index, day) in calendar.iter().enumerate() {
            let values = (
                day.total_tokens,
                day.measured_calls,
                day.unknown_total_calls,
            );
            let expected = match index {
                0 => first,
                1 => (5, 1, 1),
                364 => (29, 1, 0),
                _ => (0, 0, 0),
            };
            assert_eq!(values, expected, "day {index}");
            let bucket = &overview.token_usage_series[index];
            assert_eq!(day.start_ms, start + index as i64 * DAY_MS);
            assert_eq!(day.start_ms, bucket.bucket_start_ms);
            assert_eq!(day.total_tokens, bucket.token_usage);
            assert_eq!(day.measured_calls, bucket.measured_calls);
            assert_eq!(day.unknown_total_calls, bucket.unknown_total_calls);
        }
        let (narrow, full_year) = store
            .overview_with_calendar(end - 1, end, filter, end)
            .await
            .unwrap();
        assert_eq!(narrow.metrics.llm_calls, 1);
        assert_eq!(narrow.metrics.token_usage, 29);
        assert_eq!(full_year, calendar);
    }
    store.close().await;
}

#[tokio::test]
async fn calendar_and_totals_share_one_snapshot_during_writes() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("snapshot.db").display()
    );
    let store = Store::connect(&url).await.unwrap();
    let writer = store.clone();
    let task = tokio::spawn(async move {
        for number in 1..=50 {
            sqlx::query(
                "INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
                 VALUES (?, 'cursor_official', 'completed', 1)",
            )
            .bind(format!("official-{number}"))
            .execute(writer.pool())
            .await
            .unwrap();
        }
    });
    for _ in 0..20 {
        let (overview, calendar) = store
            .overview_with_calendar(0, DAY_MS, None, DAY_MS)
            .await
            .unwrap();
        let day = calendar.last().unwrap();
        assert_eq!(overview.metrics.llm_calls, day.unknown_total_calls);
        assert_eq!(
            overview.metrics.unknown_total_calls,
            day.unknown_total_calls
        );
        assert_eq!(overview.metrics.measured_calls, day.measured_calls);
    }
    task.await.unwrap();
    let (overview, calendar) = store
        .overview_with_calendar(0, DAY_MS, None, DAY_MS)
        .await
        .unwrap();
    assert_eq!(overview.metrics.llm_calls, 50);
    assert_eq!(calendar[364].unknown_total_calls, 50);
    store.close().await;
}

#[tokio::test]
async fn impossible_calendar_bounds_are_rejected_without_panicking() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    assert!(store
        .overview_with_calendar(0, DAY_MS, None, i64::MIN)
        .await
        .is_err());
    store.close().await;
}
