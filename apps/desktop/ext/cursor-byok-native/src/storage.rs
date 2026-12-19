use cursor_server::store::StatisticsStoragePreview;
use nsh_core::prelude::*;

use crate::{export::ActiveExport, runtime::Runtime};

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct UpgradeBackup {
    pub version: i64,
    pub created_at_ms: i64,
    pub bytes: i64,
}

impl From<cursor_server::control::UpgradeBackup> for UpgradeBackup {
    fn from(backup: cursor_server::control::UpgradeBackup) -> Self {
        Self {
            version: backup.version,
            created_at_ms: backup.created_at_ms,
            bytes: backup.bytes,
        }
    }
}

pub(crate) fn backup_error(error: cursor_server::Error) -> &'static str {
    match error {
        cursor_server::Error::Capacity(_) => "upgrade backup limit exceeded",
        _ => "upgrade backups unavailable",
    }
}

pub(crate) struct StorageReading {
    pub(crate) active: ActiveExport,
    pub(crate) ticket: cursor_server::control::StatisticsCleanupPreview,
}

#[derive(JsObject)]
pub struct StoragePreviewQuery {
    pub scope: String,
    pub before_ms: Option<i64>,
}

#[derive(JsObject)]
pub struct StoragePreviewRows {
    pub calls: i64,
    pub attempts: i64,
    pub requests: i64,
    pub response_chunks: i64,
    pub traces: i64,
    pub artifacts: i64,
    pub blobs: i64,
}

#[derive(JsObject)]
pub struct StoragePreview {
    pub scope: String,
    pub before_ms: Option<i64>,
    pub cleanup_id: Option<String>,
    pub preview_only: bool,
    pub matched_calls: i64,
    pub matched_traces: i64,
    pub active_calls: i64,
    pub active_attempts: i64,
    pub active_traces: i64,
    pub affected: StoragePreviewRows,
    pub logical_content_bytes: i64,
    pub retained_shared_blobs: i64,
}

impl From<(StatisticsStoragePreview, Option<String>)> for StoragePreview {
    fn from((value, cleanup_id): (StatisticsStoragePreview, Option<String>)) -> Self {
        Self {
            scope: match value.scope {
                cursor_server::store::StatisticsStorageScope::Details => "details",
                cursor_server::store::StatisticsStorageScope::All => "all",
            }
            .into(),
            before_ms: value.before_ms,
            cleanup_id,
            preview_only: value.preview_only,
            matched_calls: value.matched_calls,
            matched_traces: value.matched_traces,
            active_calls: value.active_calls,
            active_attempts: value.active_attempts,
            active_traces: value.active_traces,
            affected: StoragePreviewRows {
                calls: value.affected.calls,
                attempts: value.affected.attempts,
                requests: value.affected.requests,
                response_chunks: value.affected.response_chunks,
                traces: value.affected.traces,
                artifacts: value.affected.artifacts,
                blobs: value.affected.blobs,
            },
            logical_content_bytes: value.logical_content_bytes,
            retained_shared_blobs: value.retained_shared_blobs,
        }
    }
}

impl Runtime {
    pub(crate) async fn preview_storage(
        &self,
        query: StoragePreviewQuery,
        reading: StorageReading,
    ) -> Result<Option<StoragePreview>, String> {
        tokio::select! {
            biased;
            _ = reading.active.cancellation.cancelled() => Ok(None),
            result = self.storage_preview_data(query, reading.ticket) => result.map(Some),
        }
    }
}
