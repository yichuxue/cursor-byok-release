use std::time::{Duration, Instant};

use serde::Serialize;
use sqlx::{Connection, SqliteConnection};

use super::{StatisticsCleanup, StatisticsStorageScope, Store};
use crate::store::deadline::TimedConnection;
use crate::{Error, Result};

#[cfg(test)]
mod benchmark;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct StatisticsStoragePreview {
    pub scope: StatisticsStorageScope,
    pub before_ms: Option<i64>,
    pub preview_only: bool,
    pub matched_calls: i64,
    pub matched_traces: i64,
    pub active_calls: i64,
    pub active_attempts: i64,
    pub active_traces: i64,
    pub affected: StatisticsStorageRows,
    pub logical_content_bytes: i64,
    pub retained_shared_blobs: i64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct StatisticsStorageRows {
    pub calls: i64,
    pub attempts: i64,
    pub requests: i64,
    pub response_chunks: i64,
    pub traces: i64,
    pub artifacts: i64,
    pub blobs: i64,
}

#[derive(sqlx::FromRow)]
struct PreviewCounts {
    matched_calls: i64,
    matched_traces: i64,
    active_calls: i64,
    active_attempts: i64,
    active_traces: i64,
    attempts: i64,
    requests: i64,
    response_chunks: i64,
    artifacts: i64,
    blobs: i64,
    logical_content_bytes: i64,
    retained_shared_blobs: i64,
}

const PREVIEW_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn matching_rows(before: Option<i64>) -> String {
    let (calls, traces, join) = if before.is_some() {
        ("created_at_ms < ?1", "received_at_ms < ?1", "CROSS JOIN")
    } else {
        ("?1 IS NULL", "?1 IS NULL", "JOIN")
    };
    format!(
        "
WITH matching_calls AS (
    SELECT call_id, status, created_at_ms FROM llm_calls WHERE {calls}
), matching_traces AS (
    SELECT request_id, status, detail_status, received_at_ms FROM cursor_run_traces WHERE {traces}
), matching_attempts AS (
    SELECT a.call_id, a.attempt_id, a.status FROM matching_calls c
    {join} llm_call_attempts a ON a.call_id = c.call_id
), matching_requests AS (
    SELECT r.call_id, length(CAST(r.body_json AS BLOB)) AS body_bytes FROM matching_calls c
    {join} llm_call_requests r ON r.call_id = c.call_id
), matching_chunks AS (
    SELECT c.call_id, c.seq, length(CAST(c.data AS BLOB)) AS data_bytes FROM matching_calls m
    {join} llm_call_response_chunks c ON c.call_id = m.call_id
), matching_artifacts AS (
    SELECT a.request_id, a.seq, a.blob_id FROM matching_traces t
    {join} cursor_run_trace_artifacts a ON a.request_id = t.request_id
), candidate_blobs AS (
    SELECT DISTINCT blob_id FROM matching_artifacts
), removable_blobs AS MATERIALIZED (
    SELECT b.blob_id, length(CAST(b.data AS BLOB)) AS data_bytes FROM candidate_blobs c
    CROSS JOIN blobs b ON b.blob_id = c.blob_id
    WHERE b.trace_only = 1 AND NOT EXISTS (
        SELECT 1 FROM cursor_run_trace_artifacts a
        WHERE a.blob_id = b.blob_id AND NOT EXISTS (
            SELECT 1 FROM matching_traces t WHERE t.request_id = a.request_id
        )
    ) AND NOT EXISTS (
        SELECT 1 FROM blob_edges e
        WHERE e.parent_blob_id = b.blob_id OR e.child_blob_id = b.blob_id
    )
)
"
    )
}

const COUNTS: &str = "
SELECT
    (SELECT COUNT(*) FROM matching_calls) AS matched_calls,
    (SELECT COUNT(*) FROM matching_traces) AS matched_traces,
    (SELECT COUNT(*) FROM matching_calls WHERE status = 'running') AS active_calls,
    (SELECT COUNT(*) FROM matching_attempts WHERE status = 'running') AS active_attempts,
    (SELECT COUNT(*) FROM matching_traces WHERE status = 'running' OR detail_status = 'recording') AS active_traces,
    (SELECT COUNT(*) FROM matching_attempts) AS attempts,
    (SELECT COUNT(*) FROM matching_requests) AS requests,
    (SELECT COUNT(*) FROM matching_chunks) AS response_chunks,
    (SELECT COUNT(*) FROM matching_artifacts) AS artifacts,
    (SELECT COUNT(*) FROM removable_blobs) AS blobs,
    COALESCE((SELECT SUM(body_bytes) FROM matching_requests), 0)
        + COALESCE((SELECT SUM(data_bytes) FROM matching_chunks), 0)
        + COALESCE((SELECT SUM(data_bytes) FROM removable_blobs), 0) AS logical_content_bytes,
    (SELECT COUNT(*) FROM candidate_blobs)
        - (SELECT COUNT(*) FROM removable_blobs) AS retained_shared_blobs
";

impl Store {
    pub async fn statistics_storage_preview(
        &self,
        scope: StatisticsStorageScope,
        before_ms: Option<i64>,
    ) -> Result<StatisticsStoragePreview> {
        self.storage_snapshot(scope, before_ms, false)
            .await
            .map(|(preview, _)| preview)
    }

    pub(crate) async fn prepare_statistics_cleanup(
        &self,
        scope: StatisticsStorageScope,
        before_ms: Option<i64>,
    ) -> Result<(StatisticsStoragePreview, Option<StatisticsCleanup>)> {
        self.storage_snapshot(scope, before_ms, true).await
    }

    async fn storage_snapshot(
        &self,
        scope: StatisticsStorageScope,
        before_ms: Option<i64>,
        prepare: bool,
    ) -> Result<(StatisticsStoragePreview, Option<StatisticsCleanup>)> {
        let started = Instant::now();
        match tokio::time::timeout(
            PREVIEW_TIMEOUT,
            self.statistics_storage_preview_inner(
                scope,
                before_ms,
                prepare,
                started + PREVIEW_TIMEOUT,
            ),
        )
        .await
        {
            Ok(Ok(preview)) => Ok(preview),
            Ok(Err(_)) if started.elapsed() >= PREVIEW_TIMEOUT => {
                Err(Error::Store("statistics storage preview timed out".into()))
            }
            Ok(Err(_)) => Err(Error::Store("statistics storage preview failed".into())),
            Err(_) => Err(Error::Store("statistics storage preview timed out".into())),
        }
    }

    async fn statistics_storage_preview_inner(
        &self,
        scope: StatisticsStorageScope,
        before_ms: Option<i64>,
        prepare: bool,
        deadline: Instant,
    ) -> Result<(StatisticsStoragePreview, Option<StatisticsCleanup>)> {
        let mut connection = TimedConnection::acquire(&self.pool, deadline).await?;
        let mut transaction = connection.connection().begin().await?;
        let preview = StatisticsStoragePreview::read(&mut transaction, scope, before_ms).await?;
        let cleanup = if prepare {
            StatisticsCleanup::prepare(&mut transaction, preview).await?
        } else {
            None
        };
        transaction.commit().await?;
        connection.release().await?;
        Ok((preview, cleanup))
    }
}

impl StatisticsStoragePreview {
    pub(super) async fn read(
        connection: &mut SqliteConnection,
        scope: StatisticsStorageScope,
        before_ms: Option<i64>,
    ) -> Result<Self> {
        let counts =
            sqlx::query_as::<_, PreviewCounts>(&format!("{}{COUNTS}", matching_rows(before_ms)))
                .bind(before_ms)
                .fetch_one(connection)
                .await?;
        let delete_summaries = scope == StatisticsStorageScope::All;
        Ok(StatisticsStoragePreview {
            scope,
            before_ms,
            preview_only: true,
            matched_calls: counts.matched_calls,
            matched_traces: counts.matched_traces,
            active_calls: counts.active_calls,
            active_attempts: counts.active_attempts,
            active_traces: counts.active_traces,
            affected: StatisticsStorageRows {
                calls: if delete_summaries {
                    counts.matched_calls
                } else {
                    0
                },
                attempts: if delete_summaries { counts.attempts } else { 0 },
                requests: counts.requests,
                response_chunks: counts.response_chunks,
                traces: if delete_summaries {
                    counts.matched_traces
                } else {
                    0
                },
                artifacts: counts.artifacts,
                blobs: counts.blobs,
            },
            logical_content_bytes: counts.logical_content_bytes,
            retained_shared_blobs: counts.retained_shared_blobs,
        })
    }
}
