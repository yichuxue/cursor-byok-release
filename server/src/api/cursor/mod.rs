//! Wires the Cursor-facing API routes.

mod handlers;
pub mod proxy;

pub use handlers::{router, router_with_proxy, CursorApi};
pub(crate) use handlers::{router_in_directory, TakeoverGate};
