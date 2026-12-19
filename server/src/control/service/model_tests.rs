use std::{collections::BTreeMap, num::NonZeroUsize, sync::Arc, time::Duration};

use lru::LruCache;
use parking_lot::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{Error, Result};

mod image;
mod probe;
#[cfg(test)]
mod protocols;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelTestKind {
    Text,
    Tool,
    Image,
}

const MAX_ACTIVE: usize = 64;
const MAX_EARLY_CANCELLATIONS: usize = 256;
const EARLY_CANCEL_WINDOW: Duration = Duration::from_secs(30);
const MAX_ID_BYTES: usize = 512;

#[derive(Clone, Default)]
pub(super) struct ModelTests(Arc<Mutex<Registry>>);

struct Registry {
    active: BTreeMap<String, CancellationToken>,
    early: LruCache<String, Instant>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            active: BTreeMap::new(),
            early: LruCache::new(NonZeroUsize::new(MAX_EARLY_CANCELLATIONS).unwrap()),
        }
    }
}

pub(super) struct Reservation<'test> {
    registry: &'test ModelTests,
    id: &'test str,
    pub(super) cancellation: CancellationToken,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.registry.0.lock().active.remove(self.id);
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES
}

impl ModelTests {
    pub(super) fn reserve<'test>(&'test self, id: &'test str) -> Result<Reservation<'test>> {
        if !valid_id(id) {
            return Err(Error::Protocol("invalid model test ID".into()));
        }
        let mut registry = self.0.lock();
        if registry.active.contains_key(id) {
            return Err(Error::Protocol("model test ID already active".into()));
        }
        if registry
            .early
            .pop(id)
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return Err(Error::Cancelled);
        }
        if registry.active.len() >= MAX_ACTIVE {
            return Err(Error::Capacity("model test limit reached"));
        }
        let cancellation = CancellationToken::new();
        registry.active.insert(id.to_owned(), cancellation.clone());
        Ok(Reservation {
            registry: self,
            id,
            cancellation,
        })
    }

    pub(super) fn cancel(&self, id: &str) {
        if !valid_id(id) {
            return;
        }
        let cancellation = {
            let mut registry = self.0.lock();
            let Some(token) = registry.active.get(id) else {
                registry
                    .early
                    .put(id.to_owned(), Instant::now() + EARLY_CANCEL_WINDOW);
                return;
            };
            token.clone()
        };
        cancellation.cancel();
    }
}
