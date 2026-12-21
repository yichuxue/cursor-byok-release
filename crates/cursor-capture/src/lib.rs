//! Capture and inspect Cursor API traffic with the original debug UI.

mod capture;
mod config;
mod decode;
mod proxy;
mod record;
mod sink;
mod store;
mod types;
mod web;

pub use capture::CaptureBody;
pub use config::{Config, DEBUG_BASE_PATH, DEFAULT_SERVICE_ADDR, DEFAULT_UPSTREAM_URL};
pub use proxy::Server;
pub use record::{Recorder, Tee, TrafficMeta};
pub use store::{DEFAULT_SUMMARY_LIMIT, ExchangeStore, MAX_SUMMARY_LIMIT};
pub use types::{
    ConversationSummary, Exchange, ExchangeRoute, ExchangeState, ExchangeSummary, FrameView,
    Header, Payload, SummaryPage,
};
pub use web::{debug_router, debug_router_with};

#[cfg(test)]
mod tests;
