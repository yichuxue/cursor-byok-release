//! Defines provider-independent model requests and streaming responses.
use serde::{Deserialize, Serialize};

use super::{ModelSpec, ProjectedMessage, SelectionReason, ToolDefinition};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PromptSpec {
    pub instructions: String,
    pub tools: Vec<ToolDefinition>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelRequest {
    pub prompt: PromptSpec,
    pub model: ModelSpec,
    pub history: Vec<ProjectedMessage>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelInvocation {
    pub call_id: String,
    pub run_id: String,
    pub conversation_id: String,
    pub provider_call_index: u64,
    #[serde(skip)]
    pub selection_reason: Option<SelectionReason>,
    #[serde(skip)]
    pub client_user_agent: Option<String>,
    pub request: ModelRequest,
}
