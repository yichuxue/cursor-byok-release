//! Provider-independent model requests.

use serde::{Deserialize, Serialize};

use super::{ProjectedMessage, ToolDefinition};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelLatency {
    #[default]
    Standard,
    Fast,
}

/// How much reasoning a provider should do, when it supports any.
///
/// There is no "effort without enabling" state: a requested effort always
/// turns reasoning on, so the two cannot drift apart.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reasoning {
    /// Reasoning is off; providers omit their thinking blocks entirely.
    #[default]
    Off,
    /// Reasoning is on at the provider's own default depth.
    Adaptive,
    /// Reasoning is on at a named depth (`"low"`, `"medium"`, `"high"`).
    Effort(String),
}

impl Reasoning {
    /// Whether any reasoning was requested.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// The named depth, when the client asked for one.
    #[must_use]
    pub fn effort(&self) -> Option<&str> {
        match self {
            Self::Effort(effort) => Some(effort),
            Self::Off | Self::Adaptive => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelSpec {
    /// The `plugin:`/provider hash the caller routed to.
    pub model_id: String,
    /// The name to show in recorded calls; the provider's own id when absent.
    pub display_name: Option<String>,
    /// Whether reasoning is on, and at which depth.
    pub reasoning: Reasoning,
    /// Whether the caller asked for the provider's fast tier.
    pub latency: ModelLatency,
    /// When absent, the provider's default applies.
    pub max_output_tokens: Option<u64>,
    /// The window the client asked for, which bounds compaction, not the
    /// provider's own limit.
    pub context_window_tokens: Option<u64>,
    /// Sequences that end generation before the model would.
    #[serde(default)]
    pub stop_sequences: Vec<String>,
    /// Provider-specific sampling fields, merged into the request body by each
    /// adapter; a field a protocol owns (`model`, `messages`, `tools`, …) is
    /// rejected rather than silently replaced.
    #[serde(default)]
    pub extra_params: serde_json::Value,
}

impl ModelSpec {
    /// A spec for `model_id` with every optional knob left at its default.
    #[must_use]
    pub fn new(model_id: &str) -> Self {
        Self {
            model_id: model_id.to_owned(),
            display_name: None,
            reasoning: Reasoning::default(),
            latency: ModelLatency::Standard,
            max_output_tokens: None,
            context_window_tokens: None,
            stop_sequences: Vec::new(),
            extra_params: serde_json::json!({}),
        }
    }
}

/// Whether the provider should attach its built-in web-search tool to this
/// turn (used by the local `RunWebSearch` bridge when backed by a BYOK model).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NativeWebSearch {
    #[default]
    Disabled,
    Enabled,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PromptSpec {
    /// The system prompt: rules, agent instructions and the model catalog.
    pub instructions: String,
    /// Tools the provider may call for this turn.
    pub tools: Vec<ToolDefinition>,
    /// Attaches the provider's native web-search tool (e.g. `OpenAI` Responses
    /// `web_search` or Anthropic `web_search_20250305`).
    #[serde(default)]
    pub web_search: NativeWebSearch,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelRequest {
    /// The system prompt and tools of this turn.
    pub prompt: PromptSpec,
    /// Which model to call, and with which sampling knobs.
    pub model: ModelSpec,
    /// The conversation as the client sent it, oldest first.
    pub history: Vec<ProjectedMessage>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelInvocation {
    /// The call id the recorder and the invocation responses share.
    pub call_id: String,
    /// The client Run the call belongs to.
    pub run_id: String,
    /// Stable per conversation, so providers and plugins can key their caches.
    pub conversation_id: String,
    /// 0-based index of this call within the run, for the call log.
    pub provider_call_index: u64,
    /// Everything the provider is asked for.
    pub request: ModelRequest,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    /// Prompt tokens as the provider bills them.
    pub input_tokens: Option<u64>,
    /// Prompt tokens that actually occupied the context window, when a provider
    /// reports it separately (cache reads do not).
    pub context_input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    /// Prompt tokens served from the provider's cache.
    pub cache_read_tokens: Option<u64>,
    /// Prompt tokens written to the provider's cache.
    pub cache_write_tokens: Option<u64>,
    /// Output tokens the model spent on hidden reasoning.
    pub reasoning_tokens: Option<u64>,
}

impl Usage {
    /// The three counts every provider reports; the rest default to absent.
    ///
    /// `context_input_tokens` starts as `input_tokens` because most providers
    /// do not distinguish them.
    #[must_use]
    pub fn new(
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        total_tokens: Option<u64>,
    ) -> Self {
        Self {
            input_tokens,
            context_input_tokens: input_tokens,
            output_tokens,
            total_tokens,
            ..Self::default()
        }
    }

    /// The input tokens actually sent, when the provider reports it separately.
    #[must_use]
    pub fn with_context_input(mut self, tokens: Option<u64>) -> Self {
        self.context_input_tokens = tokens;
        self
    }

    /// Tokens served from the provider's prompt cache.
    #[must_use]
    pub fn with_cache_read(mut self, tokens: Option<u64>) -> Self {
        self.cache_read_tokens = tokens;
        self
    }

    /// Tokens written to the provider's prompt cache.
    #[must_use]
    pub fn with_cache_write(mut self, tokens: Option<u64>) -> Self {
        self.cache_write_tokens = tokens;
        self
    }

    /// Tokens the model spent on hidden reasoning.
    #[must_use]
    pub fn with_reasoning(mut self, tokens: Option<u64>) -> Self {
        self.reasoning_tokens = tokens;
        self
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, from_str as de};

    use super::{ModelLatency, ModelRequest, ModelSpec, NativeWebSearch, PromptSpec};
    use super::{Reasoning, Usage};

    #[test]
    fn legacy_request_defaults_and_reasoning_wire_compatibility() {
        let req: ModelRequest = de(
            r#"{"prompt":{"instructions":"Be brief.","tools":[]},"model":{"model_id":"gpt-5","reasoning":"off","latency":"standard"},"history":[]}"#,
        )
        .expect("legacy ModelRequest");
        assert_eq!(req.history.len(), 0);
        assert_eq!(req.prompt.instructions, "Be brief.");
        assert_eq!(req.prompt.tools.len(), 0);
        assert_eq!(req.prompt.web_search, NativeWebSearch::Disabled);
        let m = req.model;
        assert_eq!(m.model_id, "gpt-5");
        assert_eq!(m.stop_sequences.len(), 0);
        assert_eq!(m.extra_params, Value::Null);
        assert_eq!(m.display_name, None);
        assert_eq!([m.max_output_tokens, m.context_window_tokens], [None, None]);
        assert_eq!(m.reasoning, Reasoning::Off);
        assert_eq!(m.latency, ModelLatency::Standard);
        assert_eq!(Reasoning::default(), Reasoning::Off);
        assert_eq!(ModelLatency::default(), ModelLatency::Standard);
        assert_eq!(NativeWebSearch::default(), NativeWebSearch::Disabled);
        let off: Reasoning = de(r#""off""#).expect("off");
        let adaptive: Reasoning = de(r#""adaptive""#).expect("adaptive");
        let effort: Reasoning = de(r#"{"effort":"high"}"#).expect("effort");
        assert!(!off.is_enabled() && adaptive.is_enabled() && effort.is_enabled());
        assert_eq!(off.effort(), None);
        assert_eq!(adaptive.effort(), None);
        assert_eq!(effort.effort(), Some("high"));
        assert!(de::<ModelSpec>(r#"{"model_id":"m","reasoning":"off"}"#).is_err());
        assert!(de::<ModelSpec>(r#"{"model_id":"m","reasoning":"off","latency":"x"}"#).is_err());
        assert!(de::<PromptSpec>(r#"{"instructions":"","tools":[],"web_search":"x"}"#).is_err());
        for bad in [r#""effort""#, r#""high""#, r#"{"off":true}"#] {
            assert!(de::<Reasoning>(bad).is_err());
        }
    }

    #[test]
    fn usage_wire_compatibility_and_boundaries() {
        assert_eq!(de::<Usage>("{}").expect("empty"), Usage::default());
        let top = u64::MAX;
        for (wire, expected) in [
            (
                r#"{"input_tokens":120,"output_tokens":30,"total_tokens":150}"#,
                [Some(120), None, Some(30), Some(150), None, None, None],
            ),
            (
                r#"{"input_tokens":0,"context_input_tokens":0,"output_tokens":0,"total_tokens":0,"cache_read_tokens":0,"cache_write_tokens":0,"reasoning_tokens":0}"#,
                [Some(0); 7],
            ),
            (
                r#"{"input_tokens":0,"context_input_tokens":null}"#,
                [Some(0), None, None, None, None, None, None],
            ),
            (
                r#"{"input_tokens":50000,"context_input_tokens":65000,"output_tokens":1000,"total_tokens":66000,"cache_read_tokens":10000,"cache_write_tokens":5000,"reasoning_tokens":700}"#,
                [50_000, 65_000, 1_000, 66_000, 10_000, 5_000, 700].map(Some),
            ),
            (
                r#"{"input_tokens":18446744073709551615,"context_input_tokens":18446744073709551614,"output_tokens":18446744073709551613,"total_tokens":18446744073709551612,"cache_read_tokens":18446744073709551611,"cache_write_tokens":18446744073709551610,"reasoning_tokens":18446744073709551609}"#,
                [top, top - 1, top - 2, top - 3, top - 4, top - 5, top - 6].map(Some),
            ),
        ] {
            let u: Usage = de(wire).expect("valid usage JSON");
            assert_eq!(
                [
                    u.input_tokens,
                    u.context_input_tokens,
                    u.output_tokens,
                    u.total_tokens,
                    u.cache_read_tokens,
                    u.cache_write_tokens,
                    u.reasoning_tokens
                ],
                expected
            );
        }
        assert!(de::<Usage>(r#"{"input_tokens":-1}"#).is_err());
        assert!(de::<Usage>(r#"{"total_tokens":18446744073709551616}"#).is_err());
        assert!(de::<Usage>(r#"{"reasoning_tokens":"42"}"#).is_err());
    }
}
