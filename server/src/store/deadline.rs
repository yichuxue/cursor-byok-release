use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

use sqlx::{pool::PoolConnection, Sqlite, SqliteConnection, SqlitePool};

use crate::Result;

pub(super) struct TimedConnection {
    connection: PoolConnection<Sqlite>,
    cancelled: Arc<AtomicBool>,
    reusable: bool,
}

impl TimedConnection {
    pub(super) async fn acquire(pool: &SqlitePool, deadline: Instant) -> Result<Self> {
        let mut connection = Self {
            connection: pool.acquire().await?,
            cancelled: Arc::new(AtomicBool::new(false)),
            reusable: false,
        };
        let cancelled = Arc::clone(&connection.cancelled);
        connection
            .connection
            .lock_handle()
            .await?
            .set_progress_handler(1000, move || {
                !cancelled.load(Ordering::Relaxed) && Instant::now() < deadline
            });
        Ok(connection)
    }

    pub(super) fn connection(&mut self) -> &mut SqliteConnection {
        &mut self.connection
    }

    pub(super) async fn release(mut self) -> Result<()> {
        self.connection
            .lock_handle()
            .await?
            .remove_progress_handler();
        self.reusable = true;
        Ok(())
    }
}

impl Drop for TimedConnection {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if !self.reusable {
            self.connection.close_on_drop();
        }
    }
}
