use std::time::{Duration, Instant};

use super::{explain, CallFilter, Store, P95_BUDGET, SAMPLES, WARMUP};
use crate::store::CallMetric;

const SAMPLES_SQL: &str = "
    WITH RECURSIVE samples(number) AS (
        VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 900000
    ), rows AS (
        SELECT number, number % 4 AS kind, CASE WHEN number % 4 = 1 THEN 1.0 END AS price
        FROM samples
    )
    INSERT INTO llm_calls (
        call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
        request_type, request_url, model_id, display_name, status, created_at_ms,
        message_count, tool_count, detailed, duration_ms, input_tokens, output_tokens,
        total_tokens, cache_read_tokens, input_per_million, output_per_million,
        cache_read_per_million, cache_write_per_million
    ) SELECT printf('cursor-editor-%07d', number), printf('run-%07d', number),
        printf('thread-%06d', number / 5), 0, 'plugin', '', 'plugin', '',
        printf('model-%02d', number / 20 % 10), 'sample', 'completed',
        1750000000000 + number + (number - 1) / 9, 1, 0, 0, 40,
        CASE kind WHEN 1 THEN 150 WHEN 2 THEN 0 END,
        CASE kind WHEN 1 THEN 20 WHEN 2 THEN 0 END,
        CASE WHEN kind = 3 THEN 50 END,
        CASE kind WHEN 1 THEN 25 WHEN 2 THEN 0 END,
        price, price, price, price FROM rows;
    WITH RECURSIVE samples(number) AS (
        VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 100000
    )
    INSERT INTO cursor_run_traces (
        request_id, route, conversation_id, model_id, status, received_at_ms, finished_at_ms
    ) SELECT printf('trace-%07d', number), 'cursor_official', printf('thread-%06d', number / 5),
        printf('model-%02d', number / 20 % 10), 'completed',
        1750000000000 + number * 10, 1750000000040 + number * 10 FROM samples;";

#[tokio::test]
#[ignore = "measure full and sparse overview queries on one million records"]
async fn million_overview_p95() {
    tokio::time::timeout(Duration::from_secs(360), overview())
        .await
        .expect("overview benchmark exceeded 360 seconds");
}

async fn overview() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("overview.db").display()
    );
    let store = Store::connect(&url).await.unwrap();
    sqlx::raw_sql(SAMPLES_SQL)
        .execute(store.pool())
        .await
        .unwrap();
    let start = 1_750_000_000_001_i64;
    let calendar_end = ((start + 999_999).div_euclid(86_400_000) + 1) * 86_400_000;
    for (count, with_calendar) in [
        (1_000_000, false),
        (1_000_000, true),
        (1_000, false),
        (1_000, true),
    ] {
        let reports = count / 40 * 9;
        let mut samples = Vec::with_capacity(SAMPLES);
        for iteration in 0..WARMUP + SAMPLES {
            let timer = Instant::now();
            let (result, elapsed) = if with_calendar {
                let (result, days) = store
                    .overview_with_calendar(start, start + count, None, calendar_end)
                    .await
                    .unwrap();
                let elapsed = timer.elapsed();
                assert_eq!(days.len(), 365);
                assert_eq!(
                    days.iter().map(|day| day.total_tokens).sum::<i64>(),
                    49_500_000
                );
                assert_eq!(
                    days.iter().map(|day| day.measured_calls).sum::<i64>(),
                    675_000
                );
                assert_eq!(
                    days.iter().map(|day| day.unknown_total_calls).sum::<i64>(),
                    325_000
                );
                (result, elapsed)
            } else {
                let result = store
                    .overview(Some(start), Some(start + count), None, None)
                    .await
                    .unwrap();
                (result, timer.elapsed())
            };
            let metrics = result.metrics;
            assert_eq!(metrics.llm_calls, count);
            assert_eq!(metrics.measured_calls, 3 * reports);
            assert_eq!(metrics.unknown_total_calls, count - 3 * reports);
            assert_eq!(metrics.unknown_usage_calls, count - 2 * reports);
            assert_eq!(metrics.unknown_cost_calls, count - reports);
            assert_eq!(metrics.token_usage, 220 * reports);
            assert_eq!(metrics.input_tokens, 125 * reports);
            assert_eq!(metrics.cache_read_tokens, 25 * reports);
            assert_eq!(metrics.output_tokens, 20 * reports);
            assert_eq!(metrics.cache_hit_calls, 2 * reports);
            let buckets = result.token_usage_series;
            assert_eq!(buckets.iter().map(|row| row.llm_calls).sum::<i64>(), count);
            assert_eq!(
                buckets.iter().map(|row| row.token_usage).sum::<i64>(),
                metrics.token_usage
            );
            if iteration >= WARMUP {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1];
        eprintln!(
            "overview: rows={count} calendar={with_calendar} warmup={WARMUP} samples={SAMPLES} p95={p95:?}"
        );
    }
    distributed_year(&store, start, calendar_end).await;
    store.close().await;
}

async fn distributed_year(store: &Store, first: i64, end: i64) {
    let start = end - 365 * 86_400_000;
    let spacing = (end - start) / 1_000_000;
    for (statement, expected) in [
        (
            "UPDATE llm_calls SET model_hash = model_id, created_at_ms = ?1 + (created_at_ms - ?2) * ?3",
            900_000,
        ),
        (
            "UPDATE cursor_run_traces SET received_at_ms = ?1 + (received_at_ms - ?2) * ?3,
             finished_at_ms = ?1 + (received_at_ms - ?2) * ?3 + 40",
            100_000,
        ),
    ] {
        let result = sqlx::query(statement)
            .bind(start)
            .bind(first)
            .bind(spacing)
            .execute(store.pool())
            .await
            .unwrap();
        assert_eq!(result.rows_affected(), expected);
    }
    for (filter, models, official) in [
        (None, 10, 100_000),
        (Some(r#"["model-00"]"#), 1, 0),
        (Some(r#"["model-00","model-05"]"#), 2, 0),
    ] {
        let mut samples = Vec::with_capacity(SAMPLES);
        for iteration in 0..WARMUP + SAMPLES {
            let timer = Instant::now();
            let (overview, days) = store
                .overview_with_calendar(start, start + 2_000 * spacing, filter, end)
                .await
                .unwrap();
            let elapsed = timer.elapsed();
            assert_eq!(overview.metrics.llm_calls, 180 * models + official / 500);
            assert_eq!(overview.metrics.token_usage, 45 * 220 * models);
            assert_eq!(days.len(), 365);
            assert!(days.iter().all(|day| day.measured_calls > 0));
            assert_eq!(
                days.iter().map(|day| day.total_tokens).sum::<i64>(),
                4_950_000 * models
            );
            assert_eq!(
                days.iter().map(|day| day.measured_calls).sum::<i64>(),
                67_500 * models
            );
            assert_eq!(
                days.iter().map(|day| day.unknown_total_calls).sum::<i64>(),
                22_500 * models + official
            );
            if iteration >= WARMUP {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1];
        eprintln!("year: models={models} official={official} warmup={WARMUP} samples={SAMPLES} p95={p95:?}");
    }
    minute_trends(store, start, spacing).await;
}

async fn minute_trends(store: &Store, first: i64, spacing: i64) {
    const MINUTE: i64 = 60_000;
    const DAY: i64 = 1440 * MINUTE;
    for active_minutes in [0, 60, 1440] {
        let end = first + active_minutes * MINUTE;
        let start = end - DAY;
        let mut expected = [0_i64; 1440];
        for timestamp in (first..end).step_by(spacing as usize) {
            expected[((timestamp - start) / MINUTE) as usize] += 1;
        }
        let count = expected.iter().sum::<i64>();
        let mut samples = Vec::with_capacity(SAMPLES);
        for iteration in 0..WARMUP + SAMPLES {
            let timer = Instant::now();
            let result = store
                .overview(Some(start), Some(end), None, Some(MINUTE))
                .await
                .unwrap();
            let elapsed = timer.elapsed();
            assert_eq!(result.metrics.llm_calls, count);
            assert_eq!(result.token_usage_series.len(), expected.len());
            for (index, bucket) in result.token_usage_series.iter().enumerate() {
                assert_eq!(bucket.bucket_start_ms, start + index as i64 * MINUTE);
                assert_eq!(bucket.llm_calls, expected[index], "minute {index}");
            }
            if iteration >= WARMUP {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1];
        eprintln!("minutes: active={active_minutes} rows={count} warmup={WARMUP} samples={SAMPLES} p95={p95:?}");
    }
}

#[tokio::test]
#[ignore = "explicit performance gate for six metric filters on one million records"]
async fn million_metric_page_p95() {
    tokio::time::timeout(Duration::from_secs(240), benchmark())
        .await
        .expect("metric benchmark exceeded 240 seconds");
}

async fn benchmark() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("metrics.db").display());
    let store = Store::connect(&url).await.unwrap();
    sqlx::raw_sql(SAMPLES_SQL)
        .execute(store.pool())
        .await
        .unwrap();
    let mut failed = Vec::new();
    for (metric, expected) in [
        (CallMetric::Tokens, 675_000),
        (CallMetric::TokensMissing, 325_000),
        (CallMetric::CacheHit, 450_000),
        (CallMetric::CacheHitMissing, 550_000),
        (CallMetric::Cost, 225_000),
        (CallMetric::CostMissing, 775_000),
    ] {
        let filter = CallFilter {
            metric: Some(metric),
            range: Some(1_750_000_000_000..1_750_001_000_001),
            ..Default::default()
        };
        explain(&store, &filter).await;
        let mut samples = Vec::with_capacity(SAMPLES);
        for iteration in 0..WARMUP + SAMPLES {
            let start = Instant::now();
            let page = store.call_page(1, 20, filter.clone()).await.unwrap();
            let elapsed = start.elapsed();
            assert_eq!((page.total, page.calls.len()), (expected, 20));
            if iteration >= WARMUP {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1];
        eprintln!("{metric:?}: included={expected} warmup={WARMUP} samples={SAMPLES} p95={p95:?}");
        if p95 > P95_BUDGET {
            failed.push(metric);
        }
    }
    store.close().await;
    assert!(failed.is_empty(), "P95 exceeded {P95_BUDGET:?}: {failed:?}");
}
