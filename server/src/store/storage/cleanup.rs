use std::time::Duration;

use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection};
use tokio::time::Instant;

use super::{
    preview::matching_rows, StatisticsStoragePreview, StatisticsStorageRows,
    StatisticsStorageScope, Store,
};
use crate::{
    store::{deadline::TimedConnection, now_ms},
    Error, Result,
};

const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct StatisticsCleanup {
    preview: StatisticsStoragePreview,
    digest: [u8; 32],
    pub(super) expires_at: Instant,
}

impl StatisticsCleanup {
    pub(super) async fn prepare(
        connection: &mut SqliteConnection,
        preview: StatisticsStoragePreview,
    ) -> Result<Option<Self>> {
        let Some(before) = preview
            .before_ms
            .filter(|value| (0..now_ms()).contains(value))
        else {
            return Ok(None);
        };
        if preview.active_calls != 0
            || preview.active_attempts != 0
            || preview.active_traces != 0
            || preview.affected == StatisticsStorageRows::default()
        {
            return Ok(None);
        }
        Ok(Some(Self {
            preview,
            digest: identities(connection, before).await?,
            expires_at: Instant::now() + Duration::from_secs(120),
        }))
    }
}

async fn identities(connection: &mut SqliteConnection, before: i64) -> Result<[u8; 32]> {
    let matching = matching_rows(Some(before));
    let sql = format!("{matching}
        SELECT json_array('call', call_id, created_at_ms, status) FROM matching_calls
        UNION ALL SELECT json_array('attempt', call_id, attempt_id, status) FROM matching_attempts
        UNION ALL SELECT json_array('request', call_id, body_bytes) FROM matching_requests
        UNION ALL SELECT json_array('chunk', call_id, seq, data_bytes) FROM matching_chunks
        UNION ALL SELECT json_array('trace', request_id, received_at_ms, status, detail_status) FROM matching_traces
        UNION ALL SELECT json_array('artifact', request_id, seq, hex(blob_id)) FROM matching_artifacts
        UNION ALL SELECT json_array('blob', hex(blob_id)) FROM removable_blobs
        ORDER BY 1");
    let mut digest = Sha256::new();
    let mut rows = sqlx::query_scalar::<_, String>(&sql)
        .bind(before)
        .fetch(connection);
    while let Some(row) = rows.try_next().await? {
        digest.update((row.len() as u64).to_be_bytes());
        digest.update(row.as_bytes());
    }
    Ok(digest.finalize().into())
}

impl Store {
    pub(crate) async fn apply_statistics_cleanup(
        &self,
        cleanup: StatisticsCleanup,
    ) -> Result<bool> {
        self.apply_statistics_cleanup_with_timeout(cleanup, CLEANUP_TIMEOUT)
            .await
    }

    pub(super) async fn apply_statistics_cleanup_with_timeout(
        &self,
        cleanup: StatisticsCleanup,
        timeout: Duration,
    ) -> Result<bool> {
        let preview = cleanup.preview;
        let Some(before) = preview.before_ms else {
            return Ok(false);
        };
        let deadline = Instant::now() + timeout;
        let timed_out = || Error::Store("statistics cleanup timed out".into());
        let _write = tokio::time::timeout_at(deadline, self.writes.lock())
            .await
            .map_err(|_| timed_out())?;
        if Instant::now() >= cleanup.expires_at || before >= now_ms() {
            return Ok(false);
        }
        let mut connection = tokio::time::timeout_at(
            deadline,
            TimedConnection::acquire(&self.pool, deadline.into_std()),
        )
        .await
        .map_err(|_| timed_out())??;
        let mut transaction = connection
            .connection()
            .begin_with("BEGIN IMMEDIATE")
            .await?;
        let current =
            StatisticsStoragePreview::read(&mut transaction, preview.scope, Some(before)).await?;
        if current != preview
            || identities(&mut transaction, before).await? != cleanup.digest
            || Instant::now() >= cleanup.expires_at
        {
            transaction.rollback().await?;
            return Ok(false);
        }
        let affected = clear(&mut transaction, preview.scope, Some(before)).await?;
        if affected != preview.affected {
            transaction.rollback().await?;
            return Err(Error::Store(
                "statistics cleanup did not match the preview".into(),
            ));
        }
        if Instant::now() >= deadline {
            transaction.rollback().await?;
            return Err(timed_out());
        }
        transaction.commit().await?;
        self.call_changes.send_replace(());
        let _ = connection.release().await;
        Ok(true)
    }
}

pub(super) async fn clear(
    connection: &mut SqliteConnection,
    scope: StatisticsStorageScope,
    before: Option<i64>,
) -> Result<StatisticsStorageRows> {
    let matching = matching_rows(before);
    sqlx::query(&format!(
        "CREATE TEMP TABLE clear_statistics_blob_ids AS {matching} SELECT blob_id FROM removable_blobs"
    ))
    .bind(before)
    .execute(&mut *connection)
    .await?;
    let mut affected = StatisticsStorageRows::default();
    let calls = "call_id IN (SELECT call_id FROM matching_calls)";
    let traces = "request_id IN (SELECT request_id FROM matching_traces)";
    let details = [
        ("llm_call_requests", calls, &mut affected.requests),
        (
            "llm_call_response_chunks",
            calls,
            &mut affected.response_chunks,
        ),
        (
            "cursor_run_trace_artifacts",
            traces,
            &mut affected.artifacts,
        ),
    ];
    let summaries = (scope == StatisticsStorageScope::All).then_some([
        ("llm_call_attempts", calls, &mut affected.attempts),
        ("llm_calls", calls, &mut affected.calls),
        ("cursor_run_traces", traces, &mut affected.traces),
    ]);
    for (table, condition, count) in details.into_iter().chain(summaries.into_iter().flatten()) {
        let sql = format!("{matching} DELETE FROM {table} WHERE {condition}");
        *count = sqlx::query(&sql)
            .bind(before)
            .execute(&mut *connection)
            .await?
            .rows_affected() as i64;
    }
    affected.blobs = sqlx::query(
        "DELETE FROM blobs WHERE trace_only = 1 AND blob_id IN (SELECT blob_id FROM temp.clear_statistics_blob_ids)"
    ).execute(&mut *connection).await?.rows_affected() as i64;
    sqlx::query("DROP TABLE temp.clear_statistics_blob_ids")
        .execute(connection)
        .await?;
    Ok(affected)
}
