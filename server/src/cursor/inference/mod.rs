//! Adapts Cursor's client-owned Agent loop to configured model providers.
mod options;
mod project;
mod service;
pub(crate) mod subagent_models;
mod tasks;
pub(crate) mod upstream_sse;
pub(crate) mod upstream_wire;
mod usage;

pub(crate) use service::{decode_append, InferenceRoute, InferenceService, UpstreamRouteGuard};
