//! Adapts Cursor's client-owned Agent loop to configured plugin providers.

pub(crate) mod connect_frames;
mod handshake;
mod inference;
mod knowledge;
mod model_vendor;
mod options;
mod output;
mod overflow;
mod project;
mod response_info;
mod run_ready;
pub(crate) mod subagent_models;
pub(crate) mod upstream_sse;
pub(crate) mod upstream_wire;

pub use handshake::{AskQuestionGuidance, AskQuestionMode, AskQuestionSettings, SubagentMode};
pub(crate) use inference::{InferenceRoute, InferenceService, decode_append};
pub(crate) use knowledge::{JournalEntry, JournalOp, KnowledgeService, RuleRecord, RuleStore};
