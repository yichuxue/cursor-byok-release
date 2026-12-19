//! Builds the top-level Cursor server router.

use std::sync::Arc;

use crate::{api::cursor::CursorApi, network::NetworkClients, provider::Provider, store::Store};

pub fn router(store: Store, provider: Arc<dyn Provider>, clients: NetworkClients) -> CursorApi {
    super::cursor::router(store, provider, clients)
}
