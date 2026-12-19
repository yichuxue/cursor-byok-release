use std::{future::Future, sync::Arc};

use parking_lot::Mutex;
use uuid::Uuid;

use super::ControlService;
use crate::{
    store::{StatisticsCleanup, StatisticsStoragePreview, StatisticsStorageScope, Store},
    Error, Result,
};

#[derive(Default)]
pub(super) struct Cleanup {
    latest: Mutex<Slot>,
    applying: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct Slot {
    id: String,
    prepared: Option<StatisticsCleanup>,
}

pub struct StatisticsCleanupPreview {
    id: String,
    cleanup: Arc<Cleanup>,
    store: Store,
}

impl StatisticsCleanupPreview {
    pub async fn confirmation(
        self,
        scope: StatisticsStorageScope,
        before_ms: Option<i64>,
    ) -> Result<(StatisticsStoragePreview, Option<String>)> {
        drop(self.cleanup.applying.lock().await);
        let (preview, prepared) = self
            .store
            .prepare_statistics_cleanup(scope, before_ms)
            .await?;
        let mut slot = self.cleanup.latest.lock();
        if slot.id != self.id || prepared.is_none() {
            return Ok((preview, None));
        }
        slot.prepared = prepared;
        Ok((preview, Some(self.id)))
    }
}

impl ControlService {
    pub fn begin_statistics_cleanup_preview(&self) -> StatisticsCleanupPreview {
        let id = Uuid::new_v4().to_string();
        *self.cleanup.latest.lock() = Slot {
            id: id.clone(),
            prepared: None,
        };
        StatisticsCleanupPreview {
            id,
            cleanup: self.cleanup.clone(),
            store: self.store.clone(),
        }
    }

    pub async fn clear_statistics_before(&self, id: &str) -> Result<bool> {
        let (cleanup, guard) = {
            let mut slot = self.cleanup.latest.lock();
            if slot.id != id {
                return Ok(false);
            }
            let Ok(guard) = self.cleanup.applying.clone().try_lock_owned() else {
                return Ok(false);
            };
            let Some(cleanup) = slot.prepared.take() else {
                return Ok(false);
            };
            (cleanup, guard)
        };
        let store = self.store.clone();
        self.store
            .pending_cancellations
            .spawn(async move {
                let _guard = guard;
                store.apply_statistics_cleanup(cleanup).await
            })
            .await
            .map_err(|_| Error::Store("statistics cleanup interrupted".into()))?
    }

    pub fn statistics_storage_preview(
        &self,
        scope: StatisticsStorageScope,
        before_ms: Option<i64>,
    ) -> impl Future<Output = Result<StatisticsStoragePreview>> + '_ {
        *self.cleanup.latest.lock() = Slot::default();
        self.store.statistics_storage_preview(scope, before_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::DesktopGateway, store::Credentials};

    const ALL: StatisticsStorageScope = StatisticsStorageScope::All;

    async fn fixture() -> (tempfile::TempDir, DesktopGateway) {
        let directory = tempfile::tempdir().unwrap();
        let gateway = DesktopGateway::open_with_credentials(
            directory.path(),
            "test".into(),
            Default::default(),
            Credentials::fixture(),
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO cursor_run_traces(
                request_id, route, status, detail_status, received_at_ms, finished_at_ms
             ) VALUES ('old', 'cursor_official', 'completed', 'complete', 10, 11),
                      ('edge', 'cursor_official', 'completed', 'complete', 20, 21)",
        )
        .execute(gateway.control().store.pool())
        .await
        .unwrap();
        (directory, gateway)
    }

    async fn preview_id(control: &ControlService) -> String {
        let (preview, id) = control
            .begin_statistics_cleanup_preview()
            .confirmation(ALL, Some(20))
            .await
            .unwrap();
        assert!(preview.preview_only);
        assert_eq!(preview.matched_traces, 1);
        let id = id.unwrap();
        assert_eq!(Uuid::parse_str(&id).unwrap().get_version_num(), 4);
        id
    }

    #[tokio::test]
    async fn rejected_or_never_polled_previews_revoke_confirmation_immediately() {
        let (_directory, gateway) = fixture().await;
        let control = gateway.control();
        let id = preview_id(control).await;
        let rejected = control.begin_statistics_cleanup_preview();
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        drop(rejected);
        let id = preview_id(control).await;
        let cancelled = control
            .begin_statistics_cleanup_preview()
            .confirmation(ALL, Some(20));
        drop(cancelled);
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        let id = preview_id(control).await;
        drop(control.statistics_storage_preview(ALL, None));
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        assert_eq!(control.statistics_storage().await.unwrap().trace_count, 2);
        gateway.close().await;
    }

    #[tokio::test]
    async fn delayed_first_poll_cannot_replace_a_newer_confirmation() {
        let (_directory, gateway) = fixture().await;
        let control = gateway.control();
        let older = control.begin_statistics_cleanup_preview();
        let latest = preview_id(control).await;
        let (preview, id) = tokio::spawn(older.confirmation(ALL, Some(20)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preview.matched_traces, 1);
        assert!(id.is_none());
        assert!(control.clear_statistics_before(&latest).await.unwrap());
        gateway.close().await;
    }

    #[tokio::test]
    async fn clones_share_only_the_latest_exact_single_use_id() {
        let (_directory, gateway) = fixture().await;
        let control = gateway.control();
        let other = control.clone();
        let older = preview_id(control).await;
        let id = preview_id(&other).await;
        assert_ne!(id, older);
        assert!(!control.clear_statistics_before(&older).await.unwrap());
        assert!(!control
            .clear_statistics_before(&format!(" {id}"))
            .await
            .unwrap());
        let (first, second) = tokio::join!(
            control.clear_statistics_before(&id),
            other.clear_statistics_before(&id)
        );
        assert_ne!(first.unwrap(), second.unwrap());
        assert!(!other.clear_statistics_before(&id).await.unwrap());
        assert_eq!(control.statistics_storage().await.unwrap().trace_count, 1);
        gateway.close().await;
    }

    #[tokio::test]
    async fn superseded_and_cancelled_reads_cannot_restore_an_old_confirmation() {
        let (_directory, gateway) = fixture().await;
        let control = gateway.control();
        for cancel in [true, false] {
            let id = preview_id(control).await;
            let pool = control.store.pool();
            let mut held = Vec::new();
            for _ in 0..pool.options().get_max_connections() {
                held.push(pool.acquire().await.unwrap());
            }
            let mut pending = Box::pin(
                control
                    .begin_statistics_cleanup_preview()
                    .confirmation(ALL, Some(20)),
            );
            assert!(futures_util::poll!(&mut pending).is_pending());
            assert!(!control.clear_statistics_before(&id).await.unwrap());
            drop(held);
            if cancel {
                drop(pending);
                assert!(!control.clear_statistics_before(&id).await.unwrap());
            } else {
                let latest = preview_id(control).await;
                assert!(pending.await.unwrap().1.is_none());
                assert!(control.clear_statistics_before(&latest).await.unwrap());
            }
        }
        assert_eq!(control.statistics_storage().await.unwrap().trace_count, 1);
        gateway.close().await;
    }

    #[tokio::test]
    async fn preview_only_empty_and_failed_reads_invalidate_previous_ids() {
        let (_directory, gateway) = fixture().await;
        let control = gateway.control();
        let id = preview_id(control).await;
        control
            .statistics_storage_preview(ALL, Some(20))
            .await
            .unwrap();
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        for cutoff in [None, Some(10)] {
            let id = preview_id(control).await;
            let (_, no_id) = control
                .begin_statistics_cleanup_preview()
                .confirmation(ALL, cutoff)
                .await
                .unwrap();
            assert!(no_id.is_none());
            assert!(!control.clear_statistics_before(&id).await.unwrap());
        }
        let id = preview_id(control).await;
        control.store.pool().close().await;
        assert!(control
            .begin_statistics_cleanup_preview()
            .confirmation(ALL, Some(20))
            .await
            .is_err());
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        gateway.close().await;
    }

    #[tokio::test]
    async fn changed_targets_and_storage_errors_consume_the_confirmation() {
        let (_directory, gateway) = fixture().await;
        let control = gateway.control();
        let id = preview_id(control).await;
        sqlx::query("UPDATE cursor_run_traces SET received_at_ms = 19 WHERE request_id = 'edge'")
            .execute(control.store.pool())
            .await
            .unwrap();
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        sqlx::query("UPDATE cursor_run_traces SET received_at_ms = 20 WHERE request_id = 'edge'")
            .execute(control.store.pool())
            .await
            .unwrap();
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        let id = preview_id(control).await;
        control.store.pool().close().await;
        assert!(control.clear_statistics_before(&id).await.is_err());
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        gateway.close().await;
    }

    #[tokio::test]
    async fn confirmed_cleanup_survives_a_disconnected_caller_and_drains_on_shutdown() {
        let (_directory, gateway) = fixture().await;
        let control = gateway.control();
        let id = preview_id(control).await;
        let write = control.store.writes.lock().await;
        let mut clearing = Box::pin(control.clear_statistics_before(&id));
        assert!(futures_util::poll!(&mut clearing).is_pending());
        drop(clearing);
        assert!(!control.clear_statistics_before(&id).await.unwrap());
        drop(write);
        control.store.pending_cancellations.close();
        control.store.pending_cancellations.wait().await;
        assert_eq!(control.statistics_storage().await.unwrap().trace_count, 1);
        gateway.close().await;
    }
}
