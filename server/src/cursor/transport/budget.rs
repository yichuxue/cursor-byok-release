use std::{collections::HashMap, sync::Arc};

use parking_lot::Mutex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(crate) const MAX_ID_BYTES: usize = 512;
const MAX_UPSTREAM_REQUESTS: usize = 1024;

pub(crate) fn validate_request_id(request_id: &str) -> crate::Result<()> {
    if request_id.is_empty() || request_id.len() > MAX_ID_BYTES {
        return Err(crate::Error::Protocol("Invalid Cursor request ID".into()));
    }
    Ok(())
}

pub(crate) struct UpstreamPermit {
    owners: Arc<Mutex<HashMap<String, usize>>>,
    request_id: String,
}

impl Drop for UpstreamPermit {
    fn drop(&mut self) {
        let mut owners = self.owners.lock();
        if let Some(count) = owners.get_mut(&self.request_id) {
            *count -= 1;
            if *count == 0 {
                owners.remove(&self.request_id);
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct InferenceBudget {
    pub(crate) requests: Arc<Semaphore>,
    pub(super) upstream_requests: Arc<Mutex<HashMap<String, usize>>>,
    pub(crate) invocations: Arc<Semaphore>,
    pub(crate) subscribers: Arc<Semaphore>,
    pub(super) pending_bytes: Arc<Semaphore>,
    pub(super) replay_bytes: Arc<Semaphore>,
}

impl InferenceBudget {
    pub(crate) fn upstream_permit(&self, request_id: &str) -> crate::Result<UpstreamPermit> {
        validate_request_id(request_id)?;
        let mut owners = self.upstream_requests.lock();
        if let Some(count) = owners.get_mut(request_id) {
            *count += 1;
        } else if owners.len() < MAX_UPSTREAM_REQUESTS {
            owners.insert(request_id.into(), 1);
        } else {
            return Err(crate::Error::Capacity(
                "Cursor upstream route limit reached",
            ));
        }
        Ok(UpstreamPermit {
            owners: self.upstream_requests.clone(),
            request_id: request_id.into(),
        })
    }

    pub(crate) fn subscriber_permit(&self) -> crate::Result<OwnedSemaphorePermit> {
        self.subscribers
            .clone()
            .try_acquire_owned()
            .map_err(|_| crate::Error::Capacity("Cursor subscriber limit reached"))
    }
}

impl Default for InferenceBudget {
    fn default() -> Self {
        Self {
            requests: Arc::new(Semaphore::new(1024)),
            upstream_requests: Default::default(),
            invocations: Arc::new(Semaphore::new(64)),
            subscribers: Arc::new(Semaphore::new(256)),
            pending_bytes: Arc::new(Semaphore::new(128 * 1024 * 1024)),
            replay_bytes: Arc::new(Semaphore::new(128 * 1024 * 1024)),
        }
    }
}
