//! Server library root; exposes the application, API, runtime, persistence, and integration layers.
pub mod api;
pub mod app;
mod calls;
pub mod config;
pub mod control;
pub mod cursor;
pub mod error;
pub mod local_app;
pub mod model;
pub mod network;
pub mod provider;
pub mod store;

pub use config::Config;
pub use error::{Error, Result};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
