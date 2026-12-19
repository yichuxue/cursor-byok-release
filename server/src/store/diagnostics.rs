use std::time::{Duration, Instant};

use serde::Serialize;
use sqlx::{Connection, Row, SqliteConnection};

use super::{deadline::TimedConnection, now_ms, Store};
use crate::{Error, Result};

#[cfg(test)]
mod tests;

const WINDOW_MS: i64 = 86_400_000;
const SAMPLE_LIMIT: usize = 5000;
const COLLECTION_TIMEOUT: Duration = Duration::from_secs(5);
const STATUSES: &[&str] = &[
    "running",
    "completed",
    "error",
    "cancelled",
    "interrupted",
    "unknown",
];
const SEND_STATES: &[&str] = &[
    "unknown",
    "failed_before_send",
    "send_started",
    "response_received",
];
const PROTOCOLS: &[&str] = &[
    "openai-chat",
    "openai-responses",
    "anthropic",
    "gemini",
    "cursor-run-sse",
    "unknown",
];
const ERRORS: &[&str] = &[
    "none",
    "model_revoked",
    "configuration",
    "provider",
    "store",
    "internal",
    "timeout",
    "capacity",
    "unknown",
];
const HTTP_STATUSES: &[&str] = &["none", "1xx", "2xx", "3xx", "4xx", "5xx", "unknown"];
const TRACE_DETAIL_STATUSES: &[&str] = &["unknown", "recording", "complete", "incomplete"];
const TRACE_DETAIL_ERRORS: &[&str] = &[
    "none",
    "queue_capacity",
    "payload_limit",
    "trace_buffer_limit",
    "global_buffer_limit",
    "sequence_conflict",
    "sequence_gap",
    "write_timeout",
    "write_failed",
    "recorder_dropped",
    "worker_shutdown",
    "unknown",
];

pub(super) fn call_error_kinds() -> &'static [&'static str] {
    &ERRORS[1..ERRORS.len() - 1]
}

#[derive(Clone, Debug, Serialize)]
pub struct LocalDiagnosticData {
    pub window_start_ms: i64,
    pub window_end_ms: i64,
    pub collection_duration_ms: u64,
    pub database: DiagnosticDatabase,
    pub calls: DiagnosticCalls,
    pub attempts: DiagnosticAggregate,
    pub trace_details: DiagnosticTraceDetails,
    pub performance: DiagnosticPerformance,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiagnosticDatabase {
    pub sqlite_version: String,
    pub journal_mode: &'static str,
    pub foreign_keys: bool,
    pub busy_timeout_ms: i64,
    pub page_size: i64,
    pub page_count: i64,
    pub freelist_count: i64,
    pub applied_migrations: i64,
    pub latest_migration: Option<i64>,
    pub pool_size: u32,
    pub pool_idle: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiagnosticCalls {
    pub custom: DiagnosticAggregate,
    pub official: DiagnosticAggregate,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiagnosticAggregate {
    pub total: i64,
    pub statuses: Vec<DiagnosticCount>,
    pub send_states: Vec<DiagnosticCount>,
    pub protocols: Vec<DiagnosticCount>,
    pub errors: Vec<DiagnosticCount>,
    pub http_statuses: Vec<DiagnosticCount>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiagnosticCount {
    pub category: &'static str,
    pub count: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiagnosticTraceDetails {
    pub total: i64,
    pub statuses: Vec<DiagnosticCount>,
    pub errors: Vec<DiagnosticCount>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiagnosticPerformance {
    pub eligible_calls: i64,
    pub sampled_calls: usize,
    pub sample_limit: usize,
    pub truncated: bool,
    pub includes_provider_network: bool,
    pub cpu_measured: bool,
    pub rss_measured: bool,
    pub queue: DiagnosticLatency,
    pub headers: DiagnosticLatency,
    pub first_response: DiagnosticLatency,
    pub first_text: DiagnosticLatency,
    pub duration: DiagnosticLatency,
}

#[derive(Clone, Debug, Serialize)]
pub struct DiagnosticLatency {
    pub observed: usize,
    pub missing: usize,
    pub p50_ms: Option<i64>,
    pub p95_ms: Option<i64>,
    pub max_ms: Option<i64>,
}

impl Store {
    pub(crate) async fn local_diagnostics(&self) -> Result<LocalDiagnosticData> {
        let started = Instant::now();
        match tokio::time::timeout(COLLECTION_TIMEOUT, self.diagnostic_snapshot(now_ms())).await {
            Ok(Ok(mut data)) => {
                data.collection_duration_ms =
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                Ok(data)
            }
            Ok(Err(_)) if started.elapsed() >= COLLECTION_TIMEOUT => {
                Err(Error::Store("local diagnostic collection timed out".into()))
            }
            Ok(Err(_)) => Err(Error::Store("local diagnostic collection failed".into())),
            Err(_) => Err(Error::Store("local diagnostic collection timed out".into())),
        }
    }

    async fn diagnostic_snapshot(&self, window_end_ms: i64) -> Result<LocalDiagnosticData> {
        let window_start_ms = window_end_ms.saturating_sub(WINDOW_MS);
        let mut connection =
            TimedConnection::acquire(&self.pool, Instant::now() + COLLECTION_TIMEOUT).await?;
        let mut transaction = connection.connection().begin().await?;
        let database = self.diagnostic_database(&mut transaction).await?;
        let custom = aggregate(
            &mut transaction,
            "SELECT status, send_state, request_type AS protocol, error_kind, http_status
             FROM llm_calls WHERE created_at_ms >= ?1 AND created_at_ms < ?2",
            window_start_ms,
            window_end_ms,
        )
        .await?;
        let official = aggregate(
            &mut transaction,
            "SELECT status, CASE WHEN first_response_at_ms IS NOT NULL
                                      OR http_status IS NOT NULL OR response_bytes > 0
                                 THEN 'response_received' ELSE 'unknown' END AS send_state,
                    'cursor-run-sse' AS protocol, NULL AS error_kind, http_status
             FROM cursor_run_traces WHERE route = 'cursor_official'
                  AND received_at_ms >= ?1 AND received_at_ms < ?2",
            window_start_ms,
            window_end_ms,
        )
        .await?;
        let attempts = aggregate(
            &mut transaction,
            "SELECT status, send_state, protocol, error_kind, http_status FROM llm_call_attempts
             WHERE created_at_ms >= ?1 AND created_at_ms < ?2",
            window_start_ms,
            window_end_ms,
        )
        .await?;
        let trace_details = trace_details(&mut transaction, window_start_ms, window_end_ms).await?;
        let samples = sqlx::query_as::<_, LatencySample>(
            "SELECT queue_ms, ttfb_ms, ttfr_ms, ttft_ms, duration_ms FROM llm_calls
             WHERE created_at_ms >= ?1 AND created_at_ms < ?2
               AND status IN ('completed', 'error', 'cancelled', 'interrupted')
             ORDER BY created_at_ms DESC, call_id DESC LIMIT ?3",
        )
        .bind(window_start_ms)
        .bind(window_end_ms)
        .bind(SAMPLE_LIMIT as i64)
        .fetch_all(&mut *transaction)
        .await?;
        transaction.commit().await?;
        connection.release().await?;
        let eligible_calls = custom
            .statuses
            .iter()
            .filter(|count| {
                matches!(
                    count.category,
                    "completed" | "error" | "cancelled" | "interrupted"
                )
            })
            .map(|count| count.count)
            .sum();
        let performance = DiagnosticPerformance {
            eligible_calls,
            sampled_calls: samples.len(),
            sample_limit: SAMPLE_LIMIT,
            truncated: eligible_calls > samples.len() as i64,
            includes_provider_network: true,
            cpu_measured: false,
            rss_measured: false,
            queue: latency(&samples, |sample| sample.queue_ms),
            headers: latency(&samples, |sample| sample.ttfb_ms),
            first_response: latency(&samples, |sample| sample.ttfr_ms),
            first_text: latency(&samples, |sample| sample.ttft_ms),
            duration: latency(&samples, |sample| sample.duration_ms),
        };
        Ok(LocalDiagnosticData {
            window_start_ms,
            window_end_ms,
            collection_duration_ms: 0,
            database,
            calls: DiagnosticCalls { custom, official },
            attempts,
            trace_details,
            performance,
        })
    }

    async fn diagnostic_database(
        &self,
        connection: &mut SqliteConnection,
    ) -> Result<DiagnosticDatabase> {
        let row = sqlx::query(
            "SELECT sqlite_version() AS sqlite_version,
                (SELECT journal_mode FROM pragma_journal_mode) AS journal_mode,
                (SELECT foreign_keys FROM pragma_foreign_keys) AS foreign_keys,
                (SELECT timeout FROM pragma_busy_timeout) AS busy_timeout_ms,
                (SELECT page_size FROM pragma_page_size) AS page_size,
                (SELECT page_count FROM pragma_page_count) AS page_count,
                (SELECT freelist_count FROM pragma_freelist_count) AS freelist_count,
                COUNT(*) AS applied_migrations, MAX(version) AS latest_migration
             FROM _sqlx_migrations WHERE success = 1",
        )
        .fetch_one(connection)
        .await?;
        let journal: &str = row.try_get("journal_mode")?;
        let journal_mode = ["wal", "delete", "truncate", "persist", "memory", "off"]
            .into_iter()
            .find(|known| *known == journal)
            .unwrap_or("unknown");
        Ok(DiagnosticDatabase {
            sqlite_version: row.try_get("sqlite_version")?,
            journal_mode,
            foreign_keys: row.try_get("foreign_keys")?,
            busy_timeout_ms: row.try_get("busy_timeout_ms")?,
            page_size: row.try_get("page_size")?,
            page_count: row.try_get("page_count")?,
            freelist_count: row.try_get("freelist_count")?,
            applied_migrations: row.try_get("applied_migrations")?,
            latest_migration: row.try_get("latest_migration")?,
            pool_size: self.pool.size(),
            pool_idle: self.pool.num_idle(),
        })
    }
}

async fn trace_details(
    connection: &mut SqliteConnection,
    window_start_ms: i64,
    window_end_ms: i64,
) -> Result<DiagnosticTraceDetails> {
    let groups = [
        ("statuses", "status", TRACE_DETAIL_STATUSES),
        ("errors", "error", TRACE_DETAIL_ERRORS),
    ];
    let columns = groups
        .iter()
        .flat_map(|(group, column, categories)| {
            categories.iter().enumerate().map(move |(index, category)| {
                format!("COUNT(*) FILTER (WHERE {column} = '{category}') AS {group}_{index}")
            })
        })
        .collect::<Vec<_>>()
        .join(", ");
    let row = sqlx::query(&format!(
        "SELECT COUNT(*) AS total, {columns} FROM (
            SELECT {status} AS status,
                   CASE WHEN detail_error IS NULL THEN 'none' ELSE {error} END AS error
            FROM cursor_run_traces WHERE received_at_ms >= ?1 AND received_at_ms < ?2
         )",
        status = known_category("detail_status", TRACE_DETAIL_STATUSES),
        error = known_category(
            "detail_error",
            &TRACE_DETAIL_ERRORS[1..TRACE_DETAIL_ERRORS.len() - 1]
        ),
    ))
    .bind(window_start_ms)
    .bind(window_end_ms)
    .fetch_one(connection)
    .await?;
    let counts =
        |group: &str, categories: &'static [&'static str]| -> Result<Vec<DiagnosticCount>> {
            categories
                .iter()
                .enumerate()
                .map(|(index, category)| {
                    Ok(DiagnosticCount {
                        category,
                        count: row.try_get(format!("{group}_{index}").as_str())?,
                    })
                })
                .collect()
        };
    Ok(DiagnosticTraceDetails {
        total: row.try_get("total")?,
        statuses: counts("statuses", TRACE_DETAIL_STATUSES)?,
        errors: counts("errors", TRACE_DETAIL_ERRORS)?,
    })
}

async fn aggregate(
    connection: &mut SqliteConnection,
    source: &str,
    window_start_ms: i64,
    window_end_ms: i64,
) -> Result<DiagnosticAggregate> {
    let groups = [
        ("statuses", "status", STATUSES),
        ("send_states", "send_state", SEND_STATES),
        ("protocols", "protocol", PROTOCOLS),
        ("errors", "error", ERRORS),
        ("http_statuses", "http_status", HTTP_STATUSES),
    ];
    let columns = groups
        .iter()
        .flat_map(|(group, column, categories)| {
            categories.iter().enumerate().map(move |(index, category)| {
                format!("COUNT(*) FILTER (WHERE {column} = '{category}') AS {group}_{index}")
            })
        })
        .collect::<Vec<_>>()
        .join(", ");
    let normalized = format!(
        "SELECT {status} AS status, {send_state} AS send_state, {protocol} AS protocol,
                CASE WHEN error_kind IS NULL AND status != 'error' THEN 'none'
                     ELSE {error} END AS error,
                CASE WHEN http_status IS NULL THEN 'none'
                     WHEN http_status BETWEEN 100 AND 199 THEN '1xx'
                     WHEN http_status BETWEEN 200 AND 299 THEN '2xx'
                     WHEN http_status BETWEEN 300 AND 399 THEN '3xx'
                     WHEN http_status BETWEEN 400 AND 499 THEN '4xx'
                     WHEN http_status BETWEEN 500 AND 599 THEN '5xx'
                     ELSE 'unknown' END AS http_status
         FROM ({source})",
        status = known_category("status", STATUSES),
        send_state = known_category("send_state", SEND_STATES),
        protocol = known_category("protocol", PROTOCOLS),
        error = known_category("error_kind", call_error_kinds()),
    );
    let row = sqlx::query(&format!(
        "SELECT COUNT(*) AS total, {columns} FROM ({normalized})"
    ))
    .bind(window_start_ms)
    .bind(window_end_ms)
    .fetch_one(connection)
    .await?;
    let counts =
        |group: &str, categories: &'static [&'static str]| -> Result<Vec<DiagnosticCount>> {
            categories
                .iter()
                .enumerate()
                .map(|(index, category)| {
                    Ok(DiagnosticCount {
                        category,
                        count: row.try_get(format!("{group}_{index}").as_str())?,
                    })
                })
                .collect()
        };
    Ok(DiagnosticAggregate {
        total: row.try_get("total")?,
        statuses: counts("statuses", STATUSES)?,
        send_states: counts("send_states", SEND_STATES)?,
        protocols: counts("protocols", PROTOCOLS)?,
        errors: counts("errors", ERRORS)?,
        http_statuses: counts("http_statuses", HTTP_STATUSES)?,
    })
}

fn known_category(column: &str, categories: &[&str]) -> String {
    let values = categories
        .iter()
        .map(|category| format!("'{category}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("CASE WHEN {column} IN ({values}) THEN {column} ELSE 'unknown' END")
}

#[derive(sqlx::FromRow)]
struct LatencySample {
    queue_ms: Option<i64>,
    ttfb_ms: Option<i64>,
    ttfr_ms: Option<i64>,
    ttft_ms: Option<i64>,
    duration_ms: Option<i64>,
}

fn latency(
    samples: &[LatencySample],
    value: impl Fn(&LatencySample) -> Option<i64>,
) -> DiagnosticLatency {
    let mut values = samples
        .iter()
        .filter_map(value)
        .filter(|value| *value >= 0)
        .collect::<Vec<_>>();
    values.sort_unstable();
    let percentile = |percent: usize| {
        values
            .get((values.len() * percent).div_ceil(100).saturating_sub(1))
            .copied()
    };
    DiagnosticLatency {
        observed: values.len(),
        missing: samples.len() - values.len(),
        p50_ms: percentile(50),
        p95_ms: percentile(95),
        max_ms: values.last().copied(),
    }
}
