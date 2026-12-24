//! Provider-independent model types used by the local loop.

mod inference;
mod message;
mod projection;
mod token_count;
mod tool;

pub const CUSTOM_MODEL_ID_PREFIX: &str = "custom:";

/// Unified model descriptor advertised to Cursor's picker and local loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogModel {
    pub id: String,
    pub model_id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub provider_type: String,
    pub max_output_tokens: Option<u64>,
    pub images: bool,
    /// The model's own input window; the picker offers no preset above it.
    pub context_window: Option<u64>,
    /// Reasoning depths the picker offers; `None` offers every depth.
    pub efforts: Option<Vec<String>>,
    /// Per-model default context preset (`"200k"`, `"500k"`, `"128000"`, etc.); `None` follows global setting.
    pub default_context: Option<String>,
    /// Per-model default reasoning effort (`"none"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`); `None` uses `"default"`.
    pub default_effort: Option<String>,
    /// Whether the picker offers the model's fast tier.
    pub fast: bool,
    /// Per-model default Fast preset; only effective when `fast` is also true.
    pub default_fast: bool,
}

pub use inference::{
    ModelInvocation, ModelLatency, ModelRequest, ModelSpec, NativeWebSearch, PromptSpec, Reasoning,
    Usage,
};
pub use message::{
    ContentPart, ProviderReplayState, Role, ToolCallContent, ToolResultContent, joined_text,
};
pub use projection::{ProjectedContent, ProjectedMessage};
pub use tool::ToolDefinition;

pub(crate) use token_count::parse_token_count;
