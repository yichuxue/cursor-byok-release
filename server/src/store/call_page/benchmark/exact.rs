use std::time::{Duration, Instant};

use super::{explain, CallFilter, Store, DATASET, P95_BUDGET, SAMPLES, WARMUP};
use crate::store::CallSearchMode::{CallId, SessionId};

#[tokio::test]
#[ignore = "explicit performance gate for exact call and session IDs on one million records"]
async fn million_exact_id_page_p95() {
    tokio::time::timeout(Duration::from_secs(240), benchmark())
        .await
        .expect("exact ID benchmark exceeded 240 seconds");
}

async fn benchmark() {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("exact.db").display());
    let store = Store::connect(&url).await.unwrap();
    sqlx::raw_sql(DATASET).execute(store.pool()).await.unwrap();
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM llm_calls), (SELECT COUNT(*) FROM cursor_run_traces)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(counts, (900_000, 100_000));

    let editor = |number| (format!("cursor-editor-{number:07}"), "cursor_editor");
    let official = |number| (format!("cursor:trace-{number:07}"), "cursor_official");
    let mut failed = Vec::new();
    for (name, mode, search, source, expected) in [
        (
            "local-call",
            CallId,
            "cursor-editor-0450003",
            None,
            vec![editor(450_003)],
        ),
        (
            "official-call",
            CallId,
            "cursor:trace-0050003",
            None,
            vec![official(50_003)],
        ),
        (
            "local-session",
            SessionId,
            "thread-090000",
            None,
            (450_000..=450_004).rev().map(editor).collect(),
        ),
        (
            "official-session",
            SessionId,
            "thread-010000",
            Some("cursor_official"),
            (50_000..=50_004).rev().map(official).collect(),
        ),
        (
            "shared-session",
            SessionId,
            "thread-010000",
            None,
            (50_000..=50_004)
                .rev()
                .map(official)
                .chain((50_000..=50_004).rev().map(editor))
                .collect(),
        ),
        (
            "missing-local-call",
            CallId,
            "cursor-editor-0900001",
            None,
            vec![],
        ),
        (
            "missing-official-call",
            CallId,
            "cursor:trace-0100001",
            None,
            vec![],
        ),
        ("missing-session", SessionId, "thread-180001", None, vec![]),
    ] {
        let filter = CallFilter {
            search_mode: mode,
            search,
            source,
            ..Default::default()
        };
        eprintln!("case {name}");
        explain(&store, &filter).await;
        let mut samples = Vec::with_capacity(SAMPLES);
        for iteration in 0..WARMUP + SAMPLES {
            let start = Instant::now();
            let page = store.call_page(1, 20, filter.clone()).await.unwrap();
            let elapsed = start.elapsed();
            assert_eq!(page.page, 1, "{name}");
            assert_eq!(page.total, expected.len() as i64, "{name}");
            assert_eq!(page.calls.len(), expected.len(), "{name}");
            for (call, (id, route)) in page.calls.iter().zip(&expected) {
                assert_eq!(&call.call_id, id, "{name}");
                assert_eq!(call.route, *route, "{name}");
                if mode == SessionId {
                    assert_eq!(call.conversation_id, search, "{name}");
                }
            }
            if iteration >= WARMUP {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1];
        let count = expected.len();
        eprintln!("{name}: included={count} warmup={WARMUP} samples={SAMPLES} p95={p95:?}");
        if p95 > P95_BUDGET {
            failed.push(name);
        }
    }
    store.close().await;
    assert!(failed.is_empty(), "P95 exceeded {P95_BUDGET:?}: {failed:?}");
}
