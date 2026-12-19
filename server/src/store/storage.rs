//! Row accounting and cleanup for disposable observability data.

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

use super::Store;

mod cleanup;
mod preview;

pub(crate) use cleanup::StatisticsCleanup;
pub use preview::{StatisticsStoragePreview, StatisticsStorageRows};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct StatisticsStorage {
    pub call_count: i64,
    pub trace_count: i64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatisticsStorageScope {
    #[default]
    Details,
    All,
}

impl Store {
    pub async fn statistics_storage(&self) -> Result<StatisticsStorage> {
        let (call_count, trace_count) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT (SELECT COUNT(*) FROM llm_calls), (SELECT COUNT(*) FROM cursor_run_traces)",
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(StatisticsStorage {
            call_count,
            trace_count,
        })
    }

    pub async fn clear_statistics_storage(&self) -> Result<StatisticsStorage> {
        self.clear_statistics(StatisticsStorageScope::Details).await
    }

    pub async fn clear_all_statistics_storage(&self) -> Result<StatisticsStorage> {
        self.clear_statistics(StatisticsStorageScope::All).await
    }

    async fn clear_statistics(&self, scope: StatisticsStorageScope) -> Result<StatisticsStorage> {
        // A large cleanup must finish reclaiming the files even if the settings
        // page disconnects after the deletion transaction has committed.
        let store = self.clone();
        self.pending_cancellations
            .spawn(async move { store.clear_statistics_inner(scope).await })
            .await
            .map_err(|error| Error::Store(format!("statistics cleanup task failed: {error}")))?
    }

    async fn clear_statistics_inner(
        &self,
        scope: StatisticsStorageScope,
    ) -> Result<StatisticsStorage> {
        // Hold the existing write coordinator through deletion and compaction so
        // new trace chunks and conversation writes resume only after maintenance.
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        cleanup::clear(&mut transaction, scope, None).await?;
        transaction.commit().await?;
        self.call_changes.send_replace(());
        self.reclaim_storage_space().await.map_err(|error| {
            Error::Store(format!(
                "statistics records were cleared, but disk space reclamation did not finish: {error}"
            ))
        })?;
        self.statistics_storage().await
    }

    async fn reclaim_storage_space(&self) -> Result<()> {
        let mut connection = self.pool.acquire().await?;
        // DELETE leaves reusable pages in the database. VACUUM must run outside
        // the deletion transaction; the final checkpoint also releases the WAL.
        sqlx::query("VACUUM main").execute(&mut *connection).await?;
        let (busy, _, _) =
            sqlx::query_as::<_, (i64, i64, i64)>("PRAGMA main.wal_checkpoint(TRUNCATE)")
                .fetch_one(&mut *connection)
                .await?;
        if busy != 0 {
            return Err(Error::Store(
                "database readers prevented WAL truncation; close other database readers and retry cleanup"
                    .into(),
            ));
        }
        Ok(())
    }
}
