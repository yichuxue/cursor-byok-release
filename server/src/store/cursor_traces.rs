//! Persists Cursor request traces and artifacts.
use sqlx::{Row, Sqlite, Transaction};

use crate::{
    model::{CursorRunTraceArtifact, CursorRunTraceSummary},
    Result,
};

use super::{now_ms, BlobId, Store};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug)]
pub(crate) struct BufferedCursorTraceChunk {
    pub(crate) source: String,
    pub(crate) data: Vec<u8>,
}

impl BufferedCursorTraceChunk {
    pub(crate) fn new(source: &str, data: &[u8]) -> Self {
        Self {
            source: source.into(),
            data: data.to_vec(),
        }
    }
}

impl Store {
    pub async fn start_cursor_trace_if_detailed(
        &self,
        request_id: &str,
        conversation_id: Option<&str>,
        route: &str,
        model_id: Option<&str>,
    ) -> Result<bool> {
        if self.cursor_trace_exists(request_id).await? {
            return Ok(true);
        }
        if !self.detailed_logging().await? {
            return Ok(false);
        }
        let _write = self.writes.lock().await;
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO cursor_run_traces(
                request_id, conversation_id, route, model_id, status, received_at_ms, detail_status
             ) VALUES (?, ?, ?, ?, 'running', ?, 'recording')",
        )
        .bind(request_id)
        .bind(conversation_id)
        .bind(route)
        .bind(model_id)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        if route == "cursor_official" && inserted.rows_affected() > 0 {
            self.call_changes.send_replace(());
        }
        Ok(true)
    }

    pub async fn cursor_trace_exists(&self, request_id: &str) -> Result<bool> {
        Ok(sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM cursor_run_traces WHERE request_id = ?)",
        )
        .bind(request_id)
        .fetch_one(&self.pool)
        .await?)
    }

    #[cfg(test)]
    pub(crate) async fn mark_cursor_trace_details_incomplete(
        &self,
        request_id: &str,
        reason: &str,
    ) -> Result<bool> {
        let _write = self.writes.lock().await;
        let updated = sqlx::query(
            "UPDATE cursor_run_traces SET detail_status = 'incomplete',
                    detail_error = COALESCE(detail_error, ?)
             WHERE request_id = ?",
        )
        .bind(reason)
        .bind(request_id)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() > 0)
    }

    #[cfg(test)]
    pub(crate) async fn finish_cursor_trace_recording(
        &self,
        request_id: &str,
        error: Option<&str>,
        detail_error: Option<&str>,
    ) -> Result<bool> {
        let _write = self.writes.lock().await;
        let official = sqlx::query_scalar::<_, String>(
            "UPDATE cursor_run_traces
             SET status = ?, finished_at_ms = ?, error_message = ?,
                 detail_status = CASE WHEN ? IS NOT NULL THEN 'incomplete'
                                      WHEN detail_status = 'recording' THEN 'complete'
                                      ELSE detail_status END,
                 detail_error = COALESCE(detail_error, ?)
             WHERE request_id = ? RETURNING route",
        )
        .bind(if error.is_some() {
            "error"
        } else {
            "completed"
        })
        .bind(now_ms())
        .bind(error)
        .bind(detail_error)
        .bind(detail_error)
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await?;
        if official.as_deref() == Some("cursor_official") {
            self.call_changes.send_replace(());
        }
        Ok(official.is_some())
    }

    #[cfg(test)]
    pub(crate) async fn cursor_trace_request_matches(
        &self,
        request_id: &str,
        sequence: i64,
        data: &[u8],
        metadata: &serde_json::Value,
    ) -> Result<Option<bool>> {
        let previous = sqlx::query(
            "SELECT blob_id, metadata_json FROM cursor_run_trace_artifacts
             WHERE request_id = ? AND artifact_type = 'bidi_request'
               AND json_extract(metadata_json, '$.append_seqno') = ?
               AND json_extract(metadata_json, '$.accepted') = 1
               AND json_extract(metadata_json, '$.route_outcome') = 'local'
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(request_id)
        .bind(sequence)
        .fetch_optional(&self.pool)
        .await?;
        previous
            .map(|row| {
                let blob_id: Vec<u8> = row.try_get("blob_id")?;
                let previous: serde_json::Value =
                    serde_json::from_str(row.try_get("metadata_json")?)?;
                Ok(
                    blob_id.as_slice() == BlobId::digest(data).as_bytes().as_slice()
                        && previous == *metadata,
                )
            })
            .transpose()
    }

    pub async fn append_cursor_trace_request(
        &self,
        request_id: &str,
        artifact_type: &str,
        source: &str,
        data: &[u8],
        metadata: &serde_json::Value,
    ) -> Result<bool> {
        let metadata_json = serde_json::to_string(metadata)?;
        let blob_id = BlobId::digest(data);
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::put_trace_blob_tx(&mut tx, &blob_id, data).await?;
        let written = Self::link_cursor_trace_artifact_tx(
            &mut tx,
            request_id,
            artifact_type,
            source,
            &blob_id,
            &metadata_json,
        )
        .await?;
        if !written {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query(
            "UPDATE cursor_run_traces
             SET request_bytes = request_bytes + ? WHERE request_id = ?",
        )
        .bind(as_i64(data.len()))
        .bind(request_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn append_cursor_trace_artifact(
        &self,
        request_id: &str,
        artifact_type: &str,
        source: &str,
        data: &[u8],
        metadata: &serde_json::Value,
    ) -> Result<bool> {
        let metadata_json = serde_json::to_string(metadata)?;
        let blob_id = BlobId::digest(data);
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::put_trace_blob_tx(&mut tx, &blob_id, data).await?;
        let written = Self::link_cursor_trace_artifact_tx(
            &mut tx,
            request_id,
            artifact_type,
            source,
            &blob_id,
            &metadata_json,
        )
        .await?;
        if !written {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn link_cursor_trace_artifact(
        &self,
        request_id: &str,
        artifact_type: &str,
        source: &str,
        blob_id: &BlobId,
        metadata: &serde_json::Value,
    ) -> Result<bool> {
        let metadata_json = serde_json::to_string(metadata)?;
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let written = Self::link_cursor_trace_artifact_tx(
            &mut tx,
            request_id,
            artifact_type,
            source,
            blob_id,
            &metadata_json,
        )
        .await?;
        if !written {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn put_trace_blob_tx(
        tx: &mut Transaction<'_, Sqlite>,
        blob_id: &BlobId,
        data: &[u8],
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO blobs(blob_id, data, created_at_ms, trace_only) VALUES (?, ?, ?, 1)
             ON CONFLICT(blob_id) DO NOTHING",
        )
        .bind(blob_id.as_bytes().as_slice())
        .bind(data)
        .bind(now_ms())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn link_cursor_trace_artifact_tx(
        tx: &mut Transaction<'_, Sqlite>,
        request_id: &str,
        artifact_type: &str,
        source: &str,
        blob_id: &BlobId,
        metadata_json: &str,
    ) -> Result<bool> {
        let next: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), -1) + 1
             FROM cursor_run_trace_artifacts WHERE request_id = ?",
        )
        .bind(request_id)
        .fetch_one(&mut **tx)
        .await?;
        let inserted = sqlx::query(
            "INSERT INTO cursor_run_trace_artifacts(
                request_id, seq, artifact_type, source, blob_id, metadata_json, created_at_ms
             ) SELECT ?, ?, ?, ?, ?, ?, ?
               WHERE EXISTS(SELECT 1 FROM cursor_run_traces WHERE request_id = ?)",
        )
        .bind(request_id)
        .bind(next)
        .bind(artifact_type)
        .bind(source)
        .bind(blob_id.as_bytes().as_slice())
        .bind(metadata_json)
        .bind(now_ms())
        .bind(request_id)
        .execute(&mut **tx)
        .await?;
        Ok(inserted.rows_affected() > 0)
    }

    pub async fn start_cursor_trace_response(&self, request_id: &str, status: u16) -> Result<bool> {
        let now = now_ms();
        let _write = self.writes.lock().await;
        let updated = sqlx::query(
            "UPDATE cursor_run_traces
             SET status = 'running', http_status = ?,
                 first_response_at_ms = COALESCE(first_response_at_ms, ?),
                 finished_at_ms = NULL, error_message = NULL
             WHERE request_id = ?",
        )
        .bind(status as i64)
        .bind(now)
        .bind(request_id)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() > 0)
    }

    pub async fn add_cursor_trace_response_chunk(
        &self,
        request_id: &str,
        source: &str,
        data: &[u8],
    ) -> Result<bool> {
        self.add_cursor_trace_response_chunks(
            request_id,
            &[BufferedCursorTraceChunk::new(source, data)],
        )
        .await
    }

    pub(crate) async fn add_cursor_trace_response_chunks(
        &self,
        request_id: &str,
        chunks: &[BufferedCursorTraceChunk],
    ) -> Result<bool> {
        if chunks.is_empty() {
            return self.cursor_trace_exists(request_id).await;
        }
        let response_bytes = chunks.iter().map(|chunk| chunk.data.len()).sum::<usize>();
        let _write = self.writes.lock().await;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for chunk in chunks {
            let metadata_json =
                serde_json::to_string(&serde_json::json!({"byte_count": chunk.data.len()}))?;
            let blob_id = BlobId::digest(&chunk.data);
            Self::put_trace_blob_tx(&mut tx, &blob_id, &chunk.data).await?;
            let written = Self::link_cursor_trace_artifact_tx(
                &mut tx,
                request_id,
                "run_sse_chunk",
                &chunk.source,
                &blob_id,
                &metadata_json,
            )
            .await?;
            if !written {
                tx.rollback().await?;
                return Ok(false);
            }
        }
        sqlx::query(
            "UPDATE cursor_run_traces
             SET response_bytes = response_bytes + ?,
                 response_event_count = response_event_count + ?,
                 first_response_at_ms = COALESCE(first_response_at_ms, ?)
             WHERE request_id = ?",
        )
        .bind(as_i64(response_bytes))
        .bind(chunks.len() as i64)
        .bind(now_ms())
        .bind(request_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn finish_cursor_trace(&self, request_id: &str, error: Option<&str>) -> Result<bool> {
        let _write = self.writes.lock().await;
        let official = sqlx::query_scalar::<_, String>(
            "UPDATE cursor_run_traces
             SET status = ?, finished_at_ms = ?, error_message = ?
             WHERE request_id = ? RETURNING route",
        )
        .bind(if error.is_some() {
            "error"
        } else {
            "completed"
        })
        .bind(now_ms())
        .bind(error)
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await?;
        if official.as_deref() == Some("cursor_official") {
            self.call_changes.send_replace(());
        }
        Ok(official.is_some())
    }

    pub async fn cursor_trace(&self, request_id: &str) -> Result<Option<CursorRunTraceSummary>> {
        sqlx::query(
            "SELECT request_id, conversation_id, route, model_id, status, detail_status,
                    detail_error, request_bytes, response_bytes, response_event_count,
                    http_status, received_at_ms, first_response_at_ms, finished_at_ms, error_message
             FROM cursor_run_traces WHERE request_id = ?",
        )
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await?
        .map(trace_from_row)
        .transpose()
    }

    pub async fn official_cursor_traces(&self, limit: i64) -> Result<Vec<CursorRunTraceSummary>> {
        let rows = sqlx::query(
            "SELECT request_id, conversation_id, route, model_id, status, detail_status,
                    detail_error, request_bytes, response_bytes, response_event_count,
                    http_status, received_at_ms, first_response_at_ms, finished_at_ms, error_message
             FROM cursor_run_traces
             WHERE route = 'cursor_official'
             ORDER BY received_at_ms DESC LIMIT ?",
        )
        .bind(limit.clamp(1, 500))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(trace_from_row).collect()
    }

    pub async fn cursor_trace_artifacts(
        &self,
        request_id: &str,
    ) -> Result<Vec<CursorRunTraceArtifact>> {
        let rows = sqlx::query(
            "SELECT a.seq, a.artifact_type, a.source, a.metadata_json,
                    a.created_at_ms, b.data
             FROM cursor_run_trace_artifacts a
             JOIN blobs b ON b.blob_id = a.blob_id
             WHERE a.request_id = ? ORDER BY a.seq",
        )
        .bind(request_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(CursorRunTraceArtifact {
                    seq: row.try_get("seq")?,
                    artifact_type: row.try_get("artifact_type")?,
                    source: row.try_get("source")?,
                    metadata: serde_json::from_str(row.try_get("metadata_json")?)?,
                    created_at_ms: row.try_get("created_at_ms")?,
                    data: row.try_get("data")?,
                })
            })
            .collect()
    }
}

fn trace_from_row(row: sqlx::sqlite::SqliteRow) -> Result<CursorRunTraceSummary> {
    Ok(CursorRunTraceSummary {
        request_id: row.try_get("request_id")?,
        conversation_id: row.try_get("conversation_id")?,
        route: row.try_get("route")?,
        model_id: row.try_get("model_id")?,
        status: row.try_get("status")?,
        detail_status: row.try_get("detail_status")?,
        detail_error: row.try_get("detail_error")?,
        request_bytes: row.try_get("request_bytes")?,
        response_bytes: row.try_get("response_bytes")?,
        response_event_count: row.try_get("response_event_count")?,
        http_status: row.try_get("http_status")?,
        received_at_ms: row.try_get("received_at_ms")?,
        first_response_at_ms: row.try_get("first_response_at_ms")?,
        finished_at_ms: row.try_get("finished_at_ms")?,
        error_message: row.try_get("error_message")?,
    })
}

fn as_i64(value: usize) -> i64 {
    value.min(i64::MAX as usize) as i64
}
