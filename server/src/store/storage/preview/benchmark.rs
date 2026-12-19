use std::time::{Duration, Instant};

use super::{StatisticsCleanup, StatisticsStorageRows, StatisticsStorageScope, Store};
use crate::store::BlobId;

const ROWS: i64 = 1_000_000;
const OLDEST: i64 = 1_000;
const BEFORE: i64 = OLDEST + 1;
const WARMUP: usize = 2;
const SAMPLES: usize = 20;
const ARTIFACT: &[u8] = b"content";

async fn seed(store: &Store, rows: i64) {
    let mut transaction = store.pool().begin().await.unwrap();
    sqlx::query(
        "WITH RECURSIVE samples(number) AS (
            VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < ?1
         ) INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
            request_type, request_url, model_id, display_name, status, created_at_ms, finished_at_ms,
            message_count, tool_count, detailed, duration_ms, input_tokens, output_tokens, send_state
         ) SELECT printf('cursor-editor-%07d', number), printf('run-%07d', number),
            printf('thread-%06d', number / 5), 0, 'openai-chat', '', 'openai-chat', '',
            printf('model-%02d', number / 20 % 10), 'Sample', 'completed', number, number + 40,
            1, 0, number < ?2, 40, 150, 20, 'response_received' FROM samples WHERE number % 10 <> 0",
    )
    .bind(rows)
    .bind(BEFORE)
    .execute(&mut *transaction)
    .await
    .unwrap();
    sqlx::query(
        "WITH RECURSIVE samples(number) AS (
            VALUES (10) UNION ALL SELECT number + 10 FROM samples WHERE number < ?
         ) INSERT INTO cursor_run_traces (
            request_id, route, conversation_id, model_id, status, received_at_ms, finished_at_ms, detail_status
         ) SELECT printf('trace-%07d', number), 'cursor_official', printf('thread-%06d', number / 5),
            printf('model-%02d', number / 20 % 10), 'completed', number, number + 40, 'complete' FROM samples",
    )
    .bind(rows)
    .execute(&mut *transaction)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO llm_call_attempts (
            attempt_id, call_id, attempt_index, status, send_state, protocol, model_id, created_at_ms, finished_at_ms
         ) SELECT 'attempt-' || call_id, call_id, 1 + (created_at_ms < ?2 AND created_at_ms % 100 = 1),
            status, send_state, request_type, model_id,
            created_at_ms, finished_at_ms FROM llm_calls WHERE created_at_ms <= ?1",
    )
    .bind(rows)
    .bind(BEFORE)
    .execute(&mut *transaction)
    .await
    .unwrap();
    for sql in [
        "INSERT INTO llm_call_attempts (
            attempt_id, call_id, attempt_index, status, send_state, protocol, model_id, created_at_ms, finished_at_ms
         ) SELECT 'preflight-' || call_id, call_id, 1, 'error', 'failed_before_send', request_type,
            model_id, created_at_ms, created_at_ms FROM llm_calls WHERE created_at_ms < ? AND created_at_ms % 100 = 1",
        "INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
         SELECT call_id, '{}', '{}', 2 FROM llm_calls WHERE created_at_ms < ?",
        "INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
         SELECT call_id, 0, 10, x'0102', 2 FROM llm_calls WHERE created_at_ms < ?",
    ] {
        sqlx::query(sql)
            .bind(BEFORE)
            .execute(&mut *transaction)
            .await
            .unwrap();
    }
    let blob = BlobId::digest(ARTIFACT);
    sqlx::query("INSERT INTO blobs(blob_id, data, created_at_ms, trace_only) VALUES (?, ?, 1, 1)")
        .bind(blob.as_bytes().as_slice())
        .bind(ARTIFACT)
        .execute(&mut *transaction)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO cursor_run_trace_artifacts(request_id, seq, artifact_type, source, blob_id, created_at_ms)
         SELECT request_id, 0, 'sample', 'cursor_official', ?, received_at_ms
         FROM cursor_run_traces WHERE received_at_ms < ?",
    )
    .bind(blob.as_bytes().as_slice())
    .bind(BEFORE)
    .execute(&mut *transaction)
    .await
    .unwrap();
    transaction.commit().await.unwrap();
}

async fn confirm_with_writer(
    store: &Store,
    cleanup: StatisticsCleanup,
) -> (Duration, Duration, Duration) {
    let gate = store.writes.lock().await;
    let mut confirm = std::pin::pin!(store.apply_statistics_cleanup(cleanup));
    let mut writer = std::pin::pin!(store.writes.lock());
    assert!(futures_util::poll!(confirm.as_mut()).is_pending());
    assert!(futures_util::poll!(writer.as_mut()).is_pending());
    let started = Instant::now();
    drop(gate);
    let (confirmed, (wait, written)) = tokio::join!(
        async {
            assert!(confirm.await.unwrap());
            started.elapsed()
        },
        async {
            let _write = writer.await;
            let wait = started.elapsed();
            let change = sqlx::query(
                "INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
                 VALUES ('benchmark_write', 'true', 1)
                 ON CONFLICT(setting_key) DO UPDATE SET updated_at_ms = updated_at_ms + 1",
            )
            .execute(store.pool())
            .await
            .unwrap();
            assert_eq!(change.rows_affected(), 1);
            (wait, started.elapsed())
        }
    );
    (confirmed, wait, written)
}

fn timings(mut samples: Vec<Duration>) -> serde_json::Value {
    assert_eq!(samples.len(), SAMPLES);
    samples.sort_unstable();
    let percentile = |percent: usize| samples[(SAMPLES * percent).div_ceil(100) - 1].as_nanos();
    serde_json::json!({"p50": percentile(50), "p95": percentile(95), "max": percentile(100)})
}

#[tokio::test]
#[ignore = "explicit benchmark for timed cleanup and concurrent writes on one million records"]
async fn million_record_cleanup() {
    tokio::time::timeout(Duration::from_secs(300), benchmark())
        .await
        .expect("million-record cleanup benchmark exceeded 300 seconds");
}

async fn benchmark() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cleanup.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let started = Instant::now();
    seed(&store, ROWS).await;
    let seeded = started.elapsed();
    let bytes: i64 = sqlx::query_scalar(
        "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    eprintln!("seed={seeded:?}, bytes={bytes}, warmup={WARMUP}, samples={SAMPLES}");
    let mut previews = Vec::with_capacity(SAMPLES);
    let mut confirmations = Vec::with_capacity(SAMPLES);
    let mut waits = Vec::with_capacity(SAMPLES);
    let mut writes = Vec::with_capacity(SAMPLES);
    for iteration in 0..WARMUP + SAMPLES {
        if iteration != 0 {
            seed(&store, OLDEST).await;
        }
        let totals = store.statistics_storage().await.unwrap();
        assert_eq!((totals.call_count, totals.trace_count), (900_000, 100_000));
        let started = Instant::now();
        let (preview, cleanup) = store
            .prepare_statistics_cleanup(StatisticsStorageScope::All, Some(BEFORE))
            .await
            .unwrap();
        let elapsed = started.elapsed();
        assert_eq!(preview.matched_calls + preview.matched_traces, OLDEST);
        assert_eq!(
            preview.affected,
            StatisticsStorageRows {
                calls: 900,
                attempts: 910,
                requests: 900,
                response_chunks: 900,
                traces: 100,
                artifacts: 100,
                blobs: 1,
            }
        );
        assert_eq!(preview.logical_content_bytes, 3_600 + ARTIFACT.len() as i64);
        let (confirmed, wait, written) = confirm_with_writer(&store, cleanup.unwrap()).await;
        if iteration >= WARMUP {
            previews.push(elapsed);
            confirmations.push(confirmed);
            waits.push(wait);
            writes.push(written);
        }
    }
    let totals = store.statistics_storage().await.unwrap();
    assert_eq!((totals.call_count, totals.trace_count), (899_100, 99_900));
    let preserved: bool = sqlx::query_scalar(
        "SELECT (SELECT MIN(created_at_ms) FROM llm_calls) = ?1
            AND (SELECT MIN(received_at_ms) FROM cursor_run_traces) = ?1 + 9
            AND (SELECT COUNT(*) FROM llm_call_attempts) = 899100
            AND NOT EXISTS(SELECT 1 FROM llm_call_requests)
            AND NOT EXISTS(SELECT 1 FROM llm_call_response_chunks)
            AND NOT EXISTS(SELECT 1 FROM cursor_run_trace_artifacts)
            AND NOT EXISTS(SELECT 1 FROM blobs)
            AND (SELECT updated_at_ms FROM service_settings WHERE setting_key = 'benchmark_write') = ?2",
    )
    .bind(BEFORE)
    .bind((WARMUP + SAMPLES) as i64)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert!(preserved);
    store.close().await;
    eprintln!(
        "{}",
        serde_json::json!({
            "phase": "statistics_cleanup", "fixture": "mixed_history_v1", "rows": ROWS,
            "matched": OLDEST, "matched_attempts": 910, "scope": "all",
            "bytes": bytes, "seed_ns": seeded.as_nanos(), "warmup": WARMUP, "samples": SAMPLES,
            "preview_ns": timings(previews), "confirm_ns": timings(confirmations),
            "writer_wait_ns": timings(waits), "writer_total_ns": timings(writes),
        })
    );
}
