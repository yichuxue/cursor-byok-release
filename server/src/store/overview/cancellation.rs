use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use parking_lot::Mutex;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tokio::{sync::oneshot, time::timeout};

use super::{Store, DAY_MS};

async fn database() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("overview.db");
    let mut store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    store.pool.close().await;
    store.pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(path))
        .await
        .unwrap();
    (directory, store)
}

async fn interrupt_scan(start_ms: i64, with_calendar: bool) {
    let (_directory, store) = database().await;
    let (started, scanning) = oneshot::channel();
    let (resume, paused) = oneshot::channel();
    let gate = Mutex::new(Some((started, paused)));
    let comparisons = Arc::new(AtomicUsize::new(0));
    let rows = comparisons.clone();
    let mut connection = store.pool.acquire().await.unwrap();
    connection
        .lock_handle()
        .await
        .unwrap()
        .create_collation("scan_gate", move |left, right| {
            rows.fetch_add(1, Ordering::Relaxed);
            if let Some((started, paused)) = gate.lock().take() {
                let _ = started.send(());
                let _ = paused.blocking_recv();
            }
            left.cmp(right)
        })
        .unwrap();
    sqlx::raw_sql(
        "CREATE TEMP TABLE cursor_run_traces(
             received_at_ms INTEGER, route TEXT COLLATE scan_gate, status TEXT
         );
         CREATE INDEX temp.cursor_official_calendar_received ON cursor_run_traces(received_at_ms);
         WITH RECURSIVE samples(number) AS (
             VALUES (1) UNION ALL SELECT number + 1 FROM samples WHERE number < 5000
         ) INSERT INTO cursor_run_traces SELECT 1, 'cursor_official', 'completed' FROM samples;",
    )
    .execute(&mut *connection)
    .await
    .unwrap();
    drop(connection);

    let overview = async {
        if with_calendar {
            store
                .overview_with_calendar(start_ms, DAY_MS, None, DAY_MS)
                .await
                .map(|(overview, _)| overview)
        } else {
            store
                .overview(Some(start_ms), Some(DAY_MS), None, None)
                .await
        }
    };
    tokio::select! {
        result = overview => {
            panic!("scan ended before cancellation: {:?}", result.err());
        }
        started = timeout(Duration::from_secs(3), scanning) => started.unwrap().unwrap(),
    }
    resume.send(()).unwrap();
    let next = timeout(
        Duration::from_secs(2),
        sqlx::query_scalar::<_, i64>("SELECT 42").fetch_one(store.pool()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(next, 42);
    let scanned = comparisons.load(Ordering::Relaxed);
    assert!((1..5000).contains(&scanned), "scanned {scanned} rows");
    store.close().await;
}

#[tokio::test]
async fn dropping_overview_interrupts_the_active_aggregate() {
    interrupt_scan(0, true).await;
}

#[tokio::test]
async fn dropping_an_overview_without_calendar_interrupts_the_active_aggregate() {
    interrupt_scan(0, false).await;
}

#[tokio::test]
async fn dropping_overview_interrupts_the_active_calendar_day() {
    interrupt_scan(DAY_MS - 1, true).await;
}

#[tokio::test]
async fn overview_budget_includes_waiting_for_the_connection() {
    let (_directory, store) = database().await;
    let held = store.pool.acquire().await.unwrap();
    tokio::time::pause();
    let result = timeout(
        Duration::from_secs(21),
        store.overview_with_calendar(0, DAY_MS, None, DAY_MS),
    )
    .await;
    tokio::time::resume();
    assert_eq!(
        result.unwrap().unwrap_err().to_string(),
        "store error: overview timed out"
    );
    drop(held);
    store.close().await;
}

#[tokio::test]
async fn normal_and_invalid_queries_leave_the_connection_reusable_without_a_handler() {
    let (_directory, store) = database().await;
    sqlx::query("CREATE TEMP TABLE connection_marker(value INTEGER)")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(store
        .overview_with_calendar(0, DAY_MS, None, i64::MIN)
        .await
        .is_err());
    store
        .overview_with_calendar(0, DAY_MS, None, DAY_MS)
        .await
        .unwrap();
    let sum: i64 = sqlx::query_scalar(
        "WITH RECURSIVE numbers(value) AS (
            VALUES (1) UNION ALL SELECT value + 1 FROM numbers WHERE value < 10000
         ) SELECT SUM(value) FROM numbers WHERE NOT EXISTS (SELECT 1 FROM connection_marker)",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(sum, 50_005_000);
    store.close().await;
}
