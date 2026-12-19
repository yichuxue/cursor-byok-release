use std::time::{Duration, Instant};

use sqlx::Row;

use super::{page_queries, CallFilter, Store};

mod exact;
mod metrics;

const P95_BUDGET: Duration = Duration::from_millis(200);
const WARMUP: usize = 2;
const SAMPLES: usize = 20;
const DATASET: &str = "
    WITH RECURSIVE samples(number) AS (
        VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 900000
    )
    INSERT INTO llm_calls (
        call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
        request_type, request_url, model_id, display_name, status, created_at_ms,
        message_count, tool_count, detailed, duration_ms, input_tokens, output_tokens
    ) SELECT printf('cursor-editor-%07d', number), printf('run-%07d', number),
        printf('thread-%06d', number / 5), 0, 'plugin', '', 'plugin', '',
        printf('model-%02d', number / 20 % 10), 'synthetic',
        CASE WHEN number % 20 = 0 THEN 'error' ELSE 'completed' END,
        1750000000000 + number + (number - 1) / 9, 1, 0, 0, 40, 150, 20 FROM samples;
    WITH RECURSIVE samples(number) AS (
        VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 100000
    )
    INSERT INTO cursor_run_traces (
        request_id, route, conversation_id, model_id, status, received_at_ms, finished_at_ms
    ) SELECT printf('trace-%07d', number), 'cursor_official', printf('thread-%06d', number / 5),
        printf('model-%02d', number / 20 % 10),
        CASE WHEN number % 20 = 0 THEN 'error' ELSE 'completed' END,
        1750000000000 + number * 10, 1750000000040 + number * 10 FROM samples;";

async fn explain(store: &Store, filter: &CallFilter<'_>) -> [String; 2] {
    let (count, rows, pattern) = page_queries(filter);
    let mut plans = [String::new(), String::new()];
    for (index, (name, sql)) in [("count", count), ("page", rows)].into_iter().enumerate() {
        let statement = format!("EXPLAIN QUERY PLAN {sql}");
        let mut query = sqlx::query(&statement)
            .bind(filter.status)
            .bind(&pattern)
            .bind("[]")
            .bind(filter.range.as_ref().map(|range| range.start))
            .bind(filter.range.as_ref().map(|range| range.end))
            .bind("[]")
            .bind(filter.source);
        if name == "page" {
            query = query.bind(20_i64).bind(0_i64);
        }
        let plan = query.fetch_all(store.pool()).await.unwrap();
        let details = plan
            .iter()
            .map(|row| row.get::<&str, _>("detail"))
            .collect::<Vec<_>>();
        plans[index] = details.join("; ");
        eprintln!("{name}: {}", plans[index]);
    }
    plans
}

#[tokio::test]
async fn text_counts_and_exact_sessions_use_their_own_indexes() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let text = CallFilter {
        search: "Model-03",
        ..Default::default()
    };
    let [count, _] = explain(&store, &text).await;
    for index in ["llm_calls_status_search", "cursor_official_status_search"] {
        assert!(count.contains(index), "{count}");
    }
    let session = CallFilter {
        search_mode: super::CallSearchMode::SessionId,
        search: "thread-010000",
        ..Default::default()
    };
    for plan in explain(&store, &session).await {
        for index in [
            "llm_calls_session_created",
            "cursor_official_session_received",
        ] {
            assert!(plan.contains(index), "{plan}");
        }
    }
    store.close().await;
}

#[tokio::test]
#[ignore = "explicit performance gate: 1,000,000 synthetic calls, P95 <= 200 ms"]
async fn million_call_page_p95() {
    tokio::time::timeout(Duration::from_secs(180), benchmark())
        .await
        .expect("million-call benchmark exceeded 180 seconds");
}

async fn benchmark() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("calls.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let start = Instant::now();
    sqlx::raw_sql(DATASET).execute(store.pool()).await.unwrap();
    let bytes: i64 = sqlx::query_scalar(
        "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    let seed = start.elapsed();
    eprintln!("seed: {seed:?}, {bytes} bytes, warmup={WARMUP}, n={SAMPLES}");
    let mut failed = Vec::new();
    let mut scenarios = std::collections::BTreeMap::new();
    for (name, page, status, search, source, total) in [
        ("first", 1, None, "", None, 1_000_000),
        ("page-1000", 1000, None, "", None, 1_000_000),
        ("error", 1, Some("error"), "", None, 50_000),
        ("completed", 1, Some("completed"), "", None, 950_000),
        ("error-and-model", 1, Some("error"), "Model-03", None, 5_000),
        ("model", 1, None, "Model-03", None, 100_000),
        ("editor", 1, None, "", Some("cursor_editor"), 900_000),
        ("official", 1, None, "", Some("cursor_official"), 100_000),
        (
            "editor-errors",
            1,
            Some("error"),
            "",
            Some("cursor_editor"),
            45_000,
        ),
        (
            "editor-completed",
            1,
            Some("completed"),
            "",
            Some("cursor_editor"),
            855_000,
        ),
        ("empty-source", 1, None, "", Some("local_byok"), 0),
        ("empty-commit", 1, None, "", Some("git_commit"), 0),
    ] {
        eprintln!("case {name}");
        let filter = CallFilter {
            status,
            search,
            source,
            ..Default::default()
        };
        if page == 1 {
            explain(&store, &filter).await;
        }
        let mut samples = Vec::with_capacity(SAMPLES);
        for iteration in 0..WARMUP + SAMPLES {
            let start = Instant::now();
            let result = store.call_page(page, 20, filter.clone()).await.unwrap();
            let elapsed = start.elapsed();
            assert_eq!(
                (result.total, result.page, result.calls.len()),
                (total, page, total.min(20) as usize)
            );
            assert!(result
                .calls
                .windows(2)
                .all(|records| records[0].created_at_ms > records[1].created_at_ms));
            if iteration >= WARMUP {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let percentile = |percent: usize| samples[(SAMPLES * percent).div_ceil(100) - 1];
        eprintln!(
            "{name}: p50={:?} p95={:?} max={:?}",
            percentile(50),
            percentile(95),
            percentile(100)
        );
        scenarios.insert(name, percentile(95).as_nanos());
        if percentile(95) > P95_BUDGET {
            failed.push(name);
        }
    }
    store.close().await;
    eprintln!(
        "{}",
        serde_json::json!({
            "phase": "history", "rows": 1_000_000, "seed_ns": seed.as_nanos(),
            "bytes": bytes, "warmup": WARMUP, "samples": SAMPLES, "scenarios": scenarios,
        })
    );
    assert!(failed.is_empty(), "P95 exceeded {P95_BUDGET:?}: {failed:?}");
}
