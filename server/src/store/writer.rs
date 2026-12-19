//! Serializes write transactions that mutate Conversation state.
use std::sync::Arc;

use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard};

#[derive(Clone, Default)]
pub(crate) struct WriteCoordinator {
    lock: Arc<Mutex<()>>,
}

impl WriteCoordinator {
    pub(crate) async fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().await
    }

    pub(super) async fn lock_owned(&self) -> OwnedMutexGuard<()> {
        self.lock.clone().lock_owned().await
    }
}
