//! The `RunReady` handshake tables and configurable `AskQuestion` policy.

use nsh_core::element::PropEnum;
use nsh_core::prelude::JsObject;
use serde::{Deserialize, Serialize};

use crate::protocol::proto::inference::v1 as pb;

/// Execution mode for `Task` subagents in the local loop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, PropEnum)]
#[serde(rename_all = "kebab-case")]
pub enum SubagentMode {
    /// Subagents run synchronously and block until completion (`run_in_background` stripped).
    #[default]
    #[prop(rename = "sync")]
    Sync,
    /// Subagents default to running asynchronously in the background (`defaultSubagentsRunInBackground = true`).
    #[prop(rename = "async")]
    Async,
}

/// Cursor agent modes advertised in `RunReady.prompt_model_metadata.agent_mode_configs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PropEnum)]
#[serde(rename_all = "kebab-case")]
pub enum AskQuestionMode {
    #[prop(rename = "agent")]
    Agent,
    #[prop(rename = "chat")]
    Chat,
    #[prop(rename = "plan")]
    Plan,
    #[prop(rename = "debug")]
    Debug,
    #[prop(rename = "triage")]
    Triage,
    #[prop(rename = "multitask")]
    Multitask,
}

impl AskQuestionMode {
    /// Canonical wire order expected by Cursor's `modeConfigFromWire`.
    pub const ALL: [Self; 6] = [
        Self::Agent,
        Self::Chat,
        Self::Plan,
        Self::Debug,
        Self::Triage,
        Self::Multitask,
    ];

    /// The `mode_id` string sent on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Chat => "chat",
            Self::Plan => "plan",
            Self::Debug => "debug",
            Self::Triage => "triage",
            Self::Multitask => "multitask",
        }
    }
}

/// How strongly the client's system prompt encourages calling `AskQuestion`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, PropEnum)]
#[serde(rename_all = "kebab-case")]
pub enum AskQuestionGuidance {
    /// Neither `askQuestionDecisionGuidance` nor `askQuestionSystemPromptGuidance` is set.
    #[prop(rename = "off")]
    Off,
    /// Sets `askQuestionDecisionGuidance`: prompt guides the model to ask only when a user decision determines the next step.
    #[default]
    #[prop(rename = "decisions")]
    DecisionsOnly,
    /// Sets `askQuestionSystemPromptGuidance`: full prompt section encouraging structured options over text lists.
    #[prop(rename = "full")]
    Full,
}

fn default_enabled_modes() -> Vec<AskQuestionMode> {
    vec![AskQuestionMode::Agent, AskQuestionMode::Plan]
}

const fn default_true() -> bool {
    true
}

/// Persisted and live-configurable `AskQuestion` tool policy for the local loop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsObject)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JsObject DTO mirrors independent AskQuestion feature flags and wire toggles to TSX"
)]
pub struct AskQuestionSettings {
    /// Modes whose `RunInferenceAgentModeConfig.enable_ask_question_tool` is `true`.
    #[serde(default = "default_enabled_modes")]
    pub enabled_modes: Vec<AskQuestionMode>,
    /// Switches `AskQuestion` description to `buildAntiAskQuestionToolDescription`.
    #[serde(default = "default_true")]
    pub anti_tool_description: bool,
    /// Controls `askQuestionDecisionGuidance` vs `askQuestionSystemPromptGuidance`.
    #[serde(default)]
    pub guidance: AskQuestionGuidance,
    /// Injects `buildAntiAskQuestionUserRule` into `<user_rules>`.
    #[serde(default)]
    pub anti_user_rule: bool,
    /// Injects `buildAntiAskQuestionSystemReminder` into `<system_reminder>`.
    #[serde(default)]
    pub anti_system_reminder: bool,
    /// Maps to `RunInferenceAskQuestionConfig.auto_reject_first`.
    #[serde(default)]
    pub auto_reject_first: bool,
}

impl Default for AskQuestionSettings {
    fn default() -> Self {
        Self {
            enabled_modes: default_enabled_modes(),
            anti_tool_description: true,
            guidance: AskQuestionGuidance::DecisionsOnly,
            anti_user_rule: false,
            anti_system_reminder: false,
            auto_reject_first: false,
        }
    }
}

impl AskQuestionSettings {
    /// Deduplicates `enabled_modes` and orders them canonically.
    #[must_use]
    pub fn normalize(mut self) -> Self {
        self.enabled_modes = AskQuestionMode::ALL
            .into_iter()
            .filter(|mode| self.enabled_modes.contains(mode))
            .collect();
        self
    }

    /// Whether `AskQuestion` is advertised for `mode`.
    #[must_use]
    pub fn is_mode_enabled(&self, mode: AskQuestionMode) -> bool {
        self.enabled_modes.contains(&mode)
    }
}

/// The mode rows `RunReady` advertises to Cursor 3.32.10+.
///
/// Only `agent` and `plan` carry a switch tool, and both may only switch
/// between those two; every other mode answers in place. Per-mode
/// `enable_ask_question_tool` follows [`AskQuestionSettings::enabled_modes`]
/// (defaulting to `agent` + `plan`, while `plan` off falls back to inline
/// questions).
pub(super) fn agent_mode_configs(
    settings: &AskQuestionSettings,
) -> Vec<pb::RunInferenceAgentModeConfig> {
    const SWITCH: [&str; 2] = ["plan", "agent"];
    AskQuestionMode::ALL
        .into_iter()
        .map(|mode| pb::RunInferenceAgentModeConfig {
            mode_id: mode.as_str().into(),
            enable_ask_question_tool: settings.is_mode_enabled(mode),
            switch_mode_tool_config: matches!(mode, AskQuestionMode::Agent | AskQuestionMode::Plan)
                .then(|| pb::RunInferenceSwitchModeToolConfig {
                    target_modes: SWITCH.into_iter().map(str::to_owned).collect(),
                }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The client builds each turn's tool set and prompt from these rows, so
    /// the shape has to match the managed-local handshake: six rows in fixed
    /// order, a plan/agent switch on `agent` and `plan` only, and per-mode
    /// `AskQuestion` driven by [`AskQuestionSettings`].
    #[test]
    fn agent_mode_configs_default_to_plan_and_agent_ask_question() {
        let configs = agent_mode_configs(&AskQuestionSettings::default());
        let modes: Vec<&str> = configs
            .iter()
            .map(|config| config.mode_id.as_str())
            .collect();
        assert_eq!(
            modes,
            ["agent", "chat", "plan", "debug", "triage", "multitask"]
        );
        let enabled: Vec<&str> = configs
            .iter()
            .filter(|config| config.enable_ask_question_tool)
            .map(|config| config.mode_id.as_str())
            .collect();
        assert_eq!(enabled, ["agent", "plan"]);
        for config in &configs {
            let targets = config.switch_mode_tool_config.as_ref().map(|switch| {
                switch
                    .target_modes
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
            });
            let expected =
                matches!(config.mode_id.as_str(), "agent" | "plan").then(|| vec!["plan", "agent"]);
            assert_eq!(targets, expected, "mode {}", config.mode_id);
        }
    }

    #[test]
    fn agent_mode_configs_reflect_custom_enabled_modes_and_normalize_order() {
        let settings = AskQuestionSettings {
            enabled_modes: vec![
                AskQuestionMode::Debug,
                AskQuestionMode::Plan,
                AskQuestionMode::Debug,
            ],
            ..AskQuestionSettings::default()
        }
        .normalize();
        assert_eq!(
            settings.enabled_modes,
            vec![AskQuestionMode::Plan, AskQuestionMode::Debug]
        );
        let configs = agent_mode_configs(&settings);
        let enabled: Vec<&str> = configs
            .iter()
            .filter(|config| config.enable_ask_question_tool)
            .map(|config| config.mode_id.as_str())
            .collect();
        assert_eq!(enabled, ["plan", "debug"]);
    }
}
