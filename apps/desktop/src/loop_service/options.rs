//! Parses Cursor model parameters (`reasoning`, `effort`, `reasoning_effort`,
//! `thinking`, `fast`, `context`) and carries parent→child Task option inheritance.

use std::collections::{HashMap, HashSet};

use parking_lot::Mutex;

use super::project::is_task_tool;
use crate::{
    Error, Result,
    backend::{ContextPreset, catalog::TokenKey},
    model::{CatalogModel, ModelLatency, ModelSpec, Reasoning, parse_token_count},
    protocol::proto::inference::v1 as pb,
};

const MAX_TOOL_IDS: usize = 256;
const MAX_ID_BYTES: usize = 256;
const MAX_EFFORT_BYTES: usize = 512;

/// Three-state reasoning option parsed from Cursor `InferenceRequestedModel`
/// parameters before folding onto [`Reasoning`].
///
/// Keeping `Disabled` distinct from `None` (unset / `"default"`) allows a child
/// Task to explicitly disable thinking (`reasoning=none` or `thinking=false`)
/// even when its parent run had reasoning enabled, while `"default"` leaves the
/// option unset so provider defaults or parent inheritance apply cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReasoningOption {
    Disabled,
    Adaptive,
    Effort(String),
}

impl ReasoningOption {
    fn inherit_from(&mut self, parent: &Self) {
        // A bare `thinking=true` toggle (Adaptive) keeps the parent's explicit
        // effort when the parent was running with a named reasoning effort.
        if matches!(self, Self::Adaptive)
            && let Self::Effort(effort) = parent
        {
            *self = Self::Effort(effort.clone());
        }
    }
}

/// Optional per-run / per-invocation model parameters inherited across
/// run handshake → parent Task → child Task → invocation override.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) reasoning: Option<ReasoningOption>,
    /// True when the client explicitly chose `"default"` for reasoning effort so
    /// a per-model `default_effort` fallback does not override that choice.
    pub(crate) explicit_default_reasoning: bool,
    pub(crate) fast: Option<bool>,
    pub(crate) context: Option<u64>,
}

impl Options {
    /// Builds base fallback options from one [`CatalogModel`]'s configured
    /// window and per-model default context / reasoning effort / fast presets.
    pub(crate) fn from_catalog_model(model: &CatalogModel) -> Self {
        Self {
            reasoning: resolve_model_default_effort(model),
            explicit_default_reasoning: false,
            fast: resolve_model_default_fast(model),
            context: resolve_model_default_context(model),
        }
    }

    /// Parses one Cursor `InferenceRequestedModel` into 3-state [`Options`].
    ///
    /// - `"effort" | "reasoning" | "reasoning_effort"`:
    ///   - `""` is treated as unset; `"default"` (case-insensitive) leaves
    ///     `reasoning` unset while marking `explicit_default_reasoning` so a
    ///     per-model default effort preset does not override an explicit
    ///     provider-default choice.
    ///   - `"none"` or `"off"` (case-insensitive) maps to `ReasoningOption::Disabled`.
    ///   - Any other non-empty value maps to `ReasoningOption::Effort(...)`.
    /// - `"thinking"`: boolean (`true` -> `Adaptive` unless a named effort is
    ///   already selected; `false` -> `Disabled`).
    /// - `"fast"`: boolean (`true` / `false`).
    /// - `"context"`: validated token count in `1..=i32::MAX`.
    pub(crate) fn parse(model: &pb::InferenceRequestedModel) -> Result<Self> {
        let mut options = Self::default();
        if model.max_mode {
            options.reasoning = Some(ReasoningOption::Adaptive);
        }
        for parameter in &model.parameters {
            match parameter.id.as_str() {
                "effort" | "reasoning" | "reasoning_effort" => {
                    let effort = parameter.value.trim();
                    if effort.is_empty() {
                        continue;
                    }
                    if effort.eq_ignore_ascii_case("default") {
                        if options.reasoning.is_none() {
                            options.explicit_default_reasoning = true;
                        }
                        continue;
                    }
                    options.explicit_default_reasoning = false;
                    if effort.eq_ignore_ascii_case("none") || effort.eq_ignore_ascii_case("off") {
                        options.reasoning = Some(ReasoningOption::Disabled);
                    } else {
                        options.reasoning = Some(ReasoningOption::Effort(effort.to_owned()));
                    }
                }
                "thinking" => {
                    let enabled = parse_bool_parameter("thinking", &parameter.value)?;
                    options.explicit_default_reasoning = false;
                    if enabled {
                        if !matches!(options.reasoning, Some(ReasoningOption::Effort(_))) {
                            options.reasoning = Some(ReasoningOption::Adaptive);
                        }
                    } else {
                        options.reasoning = Some(ReasoningOption::Disabled);
                    }
                }
                "fast" => {
                    options.fast = Some(parse_bool_parameter("fast", &parameter.value)?);
                }
                "context" => {
                    options.context = Some(parse_context_tokens(&parameter.value)?);
                }
                _ => {}
            }
        }
        Ok(options)
    }

    /// Overlays explicit child/invocation options on top of inherited defaults.
    pub(crate) fn overlay(&mut self, explicit: &Self) {
        if let Some(reasoning) = &explicit.reasoning {
            let mut selected = reasoning.clone();
            if let Some(parent) = &self.reasoning {
                selected.inherit_from(parent);
            }
            self.reasoning = Some(selected);
            self.explicit_default_reasoning = false;
        } else if explicit.explicit_default_reasoning {
            self.reasoning = None;
            self.explicit_default_reasoning = true;
        }
        self.fast = explicit.fast.or(self.fast);
        self.context = explicit.context.or(self.context);
    }

    /// Applies optional per-invocation `requested_model` overrides, configures
    /// `model`, and returns the resolved [`Options`] (so nested `Task` tool calls
    /// can inherit them).
    pub(crate) fn apply(
        mut self,
        requested: Option<&pb::InferenceRequestedModel>,
        model: &mut ModelSpec,
    ) -> Result<Self> {
        if let Some(requested) = requested {
            self.overlay(&Self::parse(requested)?);
        }
        self.configure(model);
        Ok(self)
    }

    pub(crate) fn configure(&self, model: &mut ModelSpec) {
        model.reasoning = match &self.reasoning {
            None | Some(ReasoningOption::Disabled) => Reasoning::Off,
            Some(ReasoningOption::Adaptive) => Reasoning::Adaptive,
            Some(ReasoningOption::Effort(effort)) => Reasoning::Effort(effort.clone()),
        };
        model.latency = if self.fast == Some(true) {
            ModelLatency::Fast
        } else {
            ModelLatency::Standard
        };
        if let Some(context) = self.context {
            model.context_window_tokens = Some(context);
        }
    }

    fn within_bounds(&self) -> bool {
        !matches!(
            &self.reasoning,
            Some(ReasoningOption::Effort(effort)) if effort.len() > MAX_EFFORT_BYTES
        )
    }
}

fn parse_bool_parameter(name: &str, value: &str) -> Result<bool> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        Ok(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        Ok(false)
    } else {
        Err(Error::Protocol(format!(
            "invalid Cursor {name} boolean parameter: {value}"
        )))
    }
}

/// Validates a Cursor context window token count (`1..=i32::MAX`).
pub(crate) fn parse_context_tokens(value: &str) -> Result<u64> {
    let max_tokens = u64::try_from(i32::MAX).expect("i32::MAX fits in u64");
    parse_token_count(value)
        .filter(|tokens| (1..=max_tokens).contains(tokens))
        .ok_or_else(|| Error::Protocol(format!("invalid Cursor context token count: {value}")))
}

fn resolve_model_default_context(model: &CatalogModel) -> Option<u64> {
    let Some(configured) = model.default_context.as_deref() else {
        return model.context_window;
    };
    let supported = parse_context_tokens(configured).ok().filter(|&tokens| {
        let is_standard = ContextPreset::ALL
            .iter()
            .any(|preset| preset.tokens() == tokens)
            && model.context_window.is_none_or(|window| tokens <= window);
        let matches_custom_window = model.context_window == Some(tokens);
        is_standard || matches_custom_window
    });
    if let Some(tokens) = supported {
        Some(tokens)
    } else {
        tracing::warn!(
            model_id = %model.id,
            default_context = configured,
            context_window = ?model.context_window,
            "model defaultContext preset is not supported by its context window; falling back"
        );
        model.context_window
    }
}

fn resolve_model_default_effort(model: &CatalogModel) -> Option<ReasoningOption> {
    let configured = model.default_effort.as_deref()?.trim();
    if configured.is_empty() || configured.eq_ignore_ascii_case("default") {
        return None;
    }
    if configured.eq_ignore_ascii_case("none") || configured.eq_ignore_ascii_case("off") {
        return Some(ReasoningOption::Disabled);
    }
    let normalized = configured.to_ascii_lowercase();
    let is_named = matches!(
        normalized.as_str(),
        "low" | "medium" | "high" | "xhigh" | "max"
    );
    let allowed = is_named
        && model.efforts.as_ref().is_none_or(|efforts| {
            efforts.is_empty() || efforts.iter().any(|item| item == &normalized)
        });
    if allowed {
        Some(ReasoningOption::Effort(normalized))
    } else {
        tracing::warn!(
            model_id = %model.id,
            default_effort = configured,
            allowed_efforts = ?model.efforts,
            "model defaultEffort preset is not supported by its reasoning levels; falling back"
        );
        None
    }
}

fn resolve_model_default_fast(model: &CatalogModel) -> Option<bool> {
    if !model.default_fast {
        return None;
    }
    if !model.fast {
        tracing::warn!(
            model_id = %model.id,
            "model defaultFast preset is enabled while fast capability is disabled; falling back to false"
        );
        return None;
    }
    Some(true)
}

#[derive(Debug)]
enum ToolBinding {
    Pending,
    Complete(Options),
    Unavailable,
}

/// Records the resolved model [`Options`] of each completed `Task` tool call on
/// a parent run so the spawned child subagent run can inherit them.
#[derive(Debug, Default)]
pub(crate) struct TaskBindings {
    tools: Mutex<HashMap<String, ToolBinding>>,
}

impl TaskBindings {
    pub(crate) fn start(&self, id: &str, name: &str) {
        if id.len() > MAX_ID_BYTES || id.trim().is_empty() {
            return;
        }
        let mut tools = self.tools.lock();
        if let Some(previous) = tools.get_mut(id) {
            *previous = ToolBinding::Unavailable;
        } else if tools.len() < MAX_TOOL_IDS {
            let initial = if is_task_tool(name) {
                ToolBinding::Pending
            } else {
                ToolBinding::Unavailable
            };
            tools.insert(id.to_owned(), initial);
        }
    }

    pub(crate) fn complete(&self, id: &str, options: &Options) {
        if !options.within_bounds() {
            return;
        }
        let mut tools = self.tools.lock();
        if let Some(tool @ ToolBinding::Pending) = tools.get_mut(id) {
            *tool = ToolBinding::Complete(options.clone());
        }
    }

    pub(crate) fn get(&self, id: &str) -> Option<Options> {
        match self.tools.lock().get(id) {
            Some(ToolBinding::Complete(options)) => Some(options.clone()),
            _ => None,
        }
    }
}

/// Run-scoped model options and `Task` bindings owned by each local `Run`.
#[derive(Debug)]
pub(crate) struct RunOptions {
    conversation: String,
    pub(crate) token: Option<TokenKey>,
    model: String,
    task: Option<String>,
    pub(crate) selected: Options,
    pub(crate) tasks: TaskBindings,
    overrides: HashMap<String, (String, Options)>,
}

impl RunOptions {
    pub(crate) fn new(
        request: &pb::RunInferenceRunRequest,
        model: &str,
        token: Option<TokenKey>,
    ) -> Result<Self> {
        use pb::run_inference_subagent_model_override::Selection;

        let mut seen_tasks = HashSet::new();
        let mut overrides = HashMap::new();
        for entry in &request.subagent_model_overrides {
            if entry.subagent_type.trim().is_empty() {
                return Err(Error::Protocol(
                    "Cursor Task model override requires a task type".into(),
                ));
            }
            if !seen_tasks.insert(entry.subagent_type.as_str()) {
                return Err(Error::Protocol(
                    "duplicate Cursor Task model override".into(),
                ));
            }
            let selected = match &entry.selection {
                Some(Selection::Model(selected)) if !selected.model_id.trim().is_empty() => {
                    selected
                }
                Some(Selection::Inherit(true) | Selection::Disabled(true)) => continue,
                _ => {
                    return Err(Error::Protocol(
                        "Cursor Task model override has no active selection".into(),
                    ));
                }
            };
            let target = if selected.model_id == "default" {
                model.to_owned()
            } else {
                selected.model_id.clone()
            };
            let value = (target, Options::parse(selected)?);
            overrides.insert(entry.subagent_type.clone(), value);
        }
        Ok(Self {
            conversation: request.conversation_id.clone(),
            token,
            model: model.to_owned(),
            task: request.subagent_type_name.clone(),
            selected: request
                .requested_model
                .as_ref()
                .map(Options::parse)
                .transpose()?
                .unwrap_or_default(),
            tasks: TaskBindings::default(),
            overrides,
        })
    }

    #[cfg(test)]
    pub(crate) fn empty(conversation: &str, model: &str) -> Self {
        Self {
            conversation: conversation.to_owned(),
            token: None,
            model: model.to_owned(),
            task: None,
            selected: Options::default(),
            tasks: TaskBindings::default(),
            overrides: HashMap::new(),
        }
    }

    pub(crate) fn same_conversation(&self, input: &pb::InferenceStreamRequest) -> bool {
        input
            .conversation_id
            .as_ref()
            .is_none_or(|id| id == &self.conversation)
    }

    /// Computes effective default [`Options`] for one invocation on this run,
    /// layering model defaults (configured window + per-model default presets)
    /// → parent Task/run options (when scoped to the same conversation, token,
    /// and model) → parent subagent override → this run's handshake selection.
    pub(crate) fn defaults(
        &self,
        input: &pb::InferenceStreamRequest,
        parent: Option<&Self>,
        model_defaults: Options,
    ) -> Options {
        let mut options = model_defaults;
        if let Some(parent) = parent.filter(|parent| {
            self.same_conversation(input)
                && parent.token == self.token
                && parent.conversation == self.conversation
        }) {
            if parent.model == self.model {
                let task = input
                    .parent_agent_tool_call_id
                    .as_deref()
                    .and_then(|id| parent.tasks.get(id));
                options.overlay(task.as_ref().unwrap_or(&parent.selected));
            }
            let task = input.subagent_type.as_ref().or(self.task.as_ref());
            if let Some((target, params)) = task.and_then(|name| parent.overrides.get(name))
                && target == &self.model
            {
                options.overlay(params);
            }
        }
        options.overlay(&self.selected);
        options
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(values: &[(&str, &str)]) -> pb::InferenceRequestedModel {
        pb::InferenceRequestedModel {
            model_id: "custom:p/model".into(),
            parameters: values
                .iter()
                .map(|(id, value)| pb::InferenceModelParameterValue {
                    id: (*id).into(),
                    value: (*value).into(),
                })
                .collect(),
            ..Default::default()
        }
    }

    fn run(values: &[(&str, &str)]) -> RunOptions {
        RunOptions::new(
            &pb::RunInferenceRunRequest {
                conversation_id: "thread".into(),
                requested_model: Some(selection(values)),
                ..Default::default()
            },
            "custom:p/model",
            None,
        )
        .unwrap()
    }

    #[test]
    fn default_effort_is_unset_and_none_or_off_is_disabled() {
        for value in ["", "default", "DEFAULT"] {
            let parsed = Options::parse(&selection(&[("reasoning", value)])).unwrap();
            assert_eq!(parsed.reasoning, None, "value={value}");
        }
        for value in ["none", "NONE", "off", "Off"] {
            let parsed = Options::parse(&selection(&[("reasoning", value)])).unwrap();
            assert_eq!(
                parsed.reasoning,
                Some(ReasoningOption::Disabled),
                "value={value}"
            );
        }
        let effort = Options::parse(&selection(&[("reasoning_effort", "xhigh")])).unwrap();
        assert_eq!(
            effort.reasoning,
            Some(ReasoningOption::Effort("xhigh".into()))
        );
    }

    #[test]
    fn malformed_parameters_return_protocol_error() {
        for bad in [
            ("context", "bad"),
            ("context", "0"),
            ("fast", "maybe"),
            ("thinking", "yes"),
        ] {
            assert!(Options::parse(&selection(&[bad])).is_err(), "pair={bad:?}");
        }
    }

    #[test]
    fn same_model_inherits_missing_options_within_same_scope_only() {
        let mut parent = run(&[("fast", "true"), ("effort", "high"), ("context", "200k")]);
        let child = run(&[("fast", "false")]);
        let input = pb::InferenceStreamRequest::default();

        let inherited = child.defaults(
            &input,
            Some(&parent),
            Options {
                context: Some(32_000),
                ..Default::default()
            },
        );
        assert_eq!(inherited.context, Some(200_000));
        assert_eq!(inherited.fast, Some(false));
        assert_eq!(
            inherited.reasoning,
            Some(ReasoningOption::Effort("high".into()))
        );

        let mut model = ModelSpec::new("custom:p/model");
        let resolved = inherited
            .apply(Some(&selection(&[("thinking", "false")])), &mut model)
            .unwrap();
        assert_eq!(resolved.reasoning, Some(ReasoningOption::Disabled));
        assert_eq!(model.reasoning, Reasoning::Off);
        assert_eq!(model.latency, ModelLatency::Standard);

        // Cross-token or cross-conversation parents never leak options.
        let isolated = child.defaults(&input, None, Options::default());
        parent.token = Some([1; 32]);
        assert_eq!(
            child.defaults(&input, Some(&parent), Options::default()),
            isolated
        );
        parent.token = None;
        parent.conversation = "other".into();
        assert_eq!(
            child.defaults(&input, Some(&parent), Options::default()),
            isolated
        );
    }

    #[test]
    fn nested_task_inherits_parent_task_bindings_by_tool_call_id() {
        let root = run(&[("effort", "high"), ("fast", "true"), ("context", "200k")]);
        let middle = run(&[("context", "64k")]);
        let leaf = run(&[]);
        let mut model = ModelSpec::new("custom:p/model");
        let middle_resolved = middle
            .defaults(
                &pb::InferenceStreamRequest::default(),
                Some(&root),
                Options::default(),
            )
            .apply(Some(&selection(&[("fast", "false")])), &mut model)
            .unwrap();
        middle.tasks.start("task-call-1", "Task");
        middle.tasks.complete("task-call-1", &middle_resolved);

        let input = pb::InferenceStreamRequest {
            parent_agent_tool_call_id: Some("task-call-1".into()),
            ..Default::default()
        };
        let inherited = leaf.defaults(&input, Some(&middle), Options::default());
        assert_eq!(inherited.context, Some(64_000));
        assert_eq!(inherited.fast, Some(false));
        assert_eq!(
            inherited.reasoning,
            Some(ReasoningOption::Effort("high".into()))
        );
    }

    #[test]
    fn task_bindings_invalidate_duplicate_start_and_keep_first_complete() {
        let bindings = TaskBindings::default();
        let first = Options::parse(&selection(&[("effort", "high"), ("fast", "true")])).unwrap();
        let second = Options::parse(&selection(&[("effort", "low"), ("fast", "false")])).unwrap();
        let isolated = Options::parse(&selection(&[("context", "128k")])).unwrap();

        bindings.start("other", "Task");
        bindings.complete("other", &isolated);

        // Duplicate start before or after completion permanently invalidates the id.
        bindings.start("dup-pending", "Task");
        bindings.start("dup-pending", "Task");
        bindings.complete("dup-pending", &first);
        assert_eq!(bindings.get("dup-pending"), None, "dup pending start");

        bindings.start("dup-active", "Task");
        bindings.complete("dup-active", &first);
        assert_eq!(bindings.get("dup-active").as_ref(), Some(&first), "active");
        bindings.start("dup-active", "Task");
        assert_eq!(bindings.get("dup-active"), None, "cleared on dup start");
        bindings.complete("dup-active", &second);
        assert_eq!(bindings.get("dup-active"), None, "stays unavailable");

        // Duplicate complete cannot overwrite previously effective options.
        bindings.start("sticky", "Task");
        bindings.complete("sticky", &first);
        bindings.complete("sticky", &second);
        assert_eq!(bindings.get("sticky").as_ref(), Some(&first), "keep first");
        assert_eq!(bindings.get("other").as_ref(), Some(&isolated), "other id");
    }

    #[test]
    fn non_task_tool_cannot_steal_parent_options_while_independent_task_succeeds() {
        let parent = run(&[("effort", "low")]);
        let child = run(&[]);
        let invoked = Options::parse(&selection(&[("effort", "high"), ("fast", "true")])).unwrap();

        parent.tasks.start("shell-1", "Shell");
        parent.tasks.complete("shell-1", &invoked);
        assert_eq!(parent.tasks.get("shell-1"), None, "non-Task ignored");
        parent.tasks.start("shell-1", "Task");
        parent.tasks.complete("shell-1", &invoked);
        assert_eq!(parent.tasks.get("shell-1"), None, "reused non-Task id");

        let shell_call = pb::InferenceStreamRequest {
            parent_agent_tool_call_id: Some("shell-1".into()),
            ..Default::default()
        };
        assert_eq!(
            child.defaults(&shell_call, Some(&parent), Options::default()),
            parent.selected,
            "non-Task id must not steal invoked options"
        );

        parent.tasks.start("task-ok", "Task");
        parent.tasks.complete("task-ok", &invoked);
        let valid_request = pb::InferenceStreamRequest {
            parent_agent_tool_call_id: Some("task-ok".into()),
            ..Default::default()
        };
        assert_eq!(
            child.defaults(&valid_request, Some(&parent), Options::default()),
            invoked,
            "independent Task id must inherit invoked options"
        );
    }

    #[test]
    fn thinking_toggle_inherits_parent_effort_when_true_and_disables_when_false() {
        let input = pb::InferenceStreamRequest::default();
        let parent = run(&[("effort", "medium")]);
        let child_on = run(&[("thinking", "true")]);
        let child_off = run(&[("thinking", "false")]);

        assert_eq!(
            child_on
                .defaults(&input, Some(&parent), Options::default())
                .reasoning,
            Some(ReasoningOption::Effort("medium".into()))
        );
        assert_eq!(
            child_off
                .defaults(&input, Some(&parent), Options::default())
                .reasoning,
            Some(ReasoningOption::Disabled)
        );
        assert_eq!(
            child_on
                .defaults(&input, Some(&child_off), Options::default())
                .reasoning,
            Some(ReasoningOption::Adaptive)
        );
    }

    fn preset_model(
        context_window: Option<u64>,
        efforts: Option<Vec<String>>,
        default_context: Option<&str>,
        default_effort: Option<&str>,
    ) -> CatalogModel {
        CatalogModel {
            id: "custom:p/model".into(),
            model_id: "model".into(),
            display_name: "Model".into(),
            description: None,
            provider_type: "p".into(),
            max_output_tokens: None,
            images: false,
            context_window,
            efforts,
            default_context: default_context.map(str::to_owned),
            default_effort: default_effort.map(str::to_owned),
            fast: true,
            default_fast: false,
        }
    }

    #[test]
    fn model_default_presets_apply_when_omitted_and_yield_to_explicit_params() {
        let input = pb::InferenceStreamRequest::default();
        let base = Options::from_catalog_model(&preset_model(
            Some(500_000),
            None,
            Some("356k"),
            Some("high"),
        ));

        // Omitted client params inherit model defaults.
        let omitted = run(&[]).defaults(&input, None, base.clone());
        assert_eq!(omitted.context, Some(356_000));
        assert_eq!(
            omitted.reasoning,
            Some(ReasoningOption::Effort("high".into()))
        );

        // Explicit "default" clears per-model default effort back to provider default.
        let explicit_default =
            run(&[("reasoning", "default")]).defaults(&input, None, base.clone());
        assert_eq!(explicit_default.context, Some(356_000));
        assert_eq!(explicit_default.reasoning, None);

        // Explicit named effort / none / context always win.
        let explicit_override =
            run(&[("context", "200k"), ("reasoning", "low")]).defaults(&input, None, base);
        assert_eq!(explicit_override.context, Some(200_000));
        assert_eq!(
            explicit_override.reasoning,
            Some(ReasoningOption::Effort("low".into()))
        );

        // Per-invocation "default" also overrides run defaults.
        let mut spec = ModelSpec::new("custom:p/model");
        let applied = omitted
            .apply(Some(&selection(&[("reasoning", "default")])), &mut spec)
            .unwrap();
        assert_eq!(applied.reasoning, None);
        assert_eq!(spec.reasoning, Reasoning::Off);
    }

    #[test]
    fn unsupported_model_default_presets_fall_back_safely() {
        let unsupported = Options::from_catalog_model(&preset_model(
            Some(200_000),
            Some(vec!["low".into(), "medium".into()]),
            Some("1m"),
            Some("xhigh"),
        ));
        assert_eq!(unsupported.context, Some(200_000));
        assert_eq!(unsupported.reasoning, None);

        let custom = Options::from_catalog_model(&preset_model(
            Some(128_000),
            None,
            Some("128000"),
            Some("none"),
        ));
        assert_eq!(custom.context, Some(128_000));
        assert_eq!(custom.reasoning, Some(ReasoningOption::Disabled));
    }

    #[test]
    fn model_default_fast_applies_when_omitted_and_yields_to_explicit_params() {
        let input = pb::InferenceStreamRequest::default();

        let mut fast_preset = preset_model(Some(200_000), None, None, None);
        fast_preset.fast = true;
        fast_preset.default_fast = true;
        let base_fast = Options::from_catalog_model(&fast_preset);

        // Omitted fast parameter applies per-model default_fast = true.
        let omitted = run(&[]).defaults(&input, None, base_fast.clone());
        let mut spec = ModelSpec::new("custom:p/model");
        let resolved = omitted.clone().apply(None, &mut spec).unwrap();
        assert_eq!(
            resolved.fast,
            Some(true),
            "omitted fast must apply default_fast=true"
        );
        assert_eq!(
            spec.latency,
            ModelLatency::Fast,
            "omitted fast must configure Fast latency"
        );

        // Explicit fast=false in run handshake overrides default_fast=true.
        let explicit_run_false =
            run(&[("fast", "false")]).defaults(&input, None, base_fast.clone());
        let mut spec = ModelSpec::new("custom:p/model");
        let resolved = explicit_run_false.apply(None, &mut spec).unwrap();
        assert_eq!(
            resolved.fast,
            Some(false),
            "explicit fast=false at handshake must override default_fast=true"
        );
        assert_eq!(
            spec.latency,
            ModelLatency::Standard,
            "explicit fast=false at handshake must configure Standard latency"
        );

        // Explicit fast=false at invocation overrides default_fast=true.
        let mut spec = ModelSpec::new("custom:p/model");
        let resolved = omitted
            .apply(Some(&selection(&[("fast", "false")])), &mut spec)
            .unwrap();
        assert_eq!(
            resolved.fast,
            Some(false),
            "explicit fast=false at invocation must override default_fast=true"
        );
        assert_eq!(
            spec.latency,
            ModelLatency::Standard,
            "explicit fast=false at invocation must configure Standard latency"
        );

        // Child Task omitting fast inherits parent's explicit fast=false rather than reverting to default_fast.
        let parent = run(&[("fast", "false")]);
        let child = run(&[]);
        let inherited = child.defaults(&input, Some(&parent), base_fast);
        assert_eq!(
            inherited.fast,
            Some(false),
            "child omitting fast must preserve parent's explicit fast=false"
        );
    }

    #[test]
    fn model_default_fast_off_and_unsupported_fallback_respect_explicit_params() {
        let input = pb::InferenceStreamRequest::default();

        // default_fast=false stays Standard when omitted, but respects explicit fast=true.
        let base_standard =
            Options::from_catalog_model(&preset_model(Some(200_000), None, None, None));
        let mut spec = ModelSpec::new("custom:p/model");
        let omitted_std = run(&[])
            .defaults(&input, None, base_standard.clone())
            .apply(None, &mut spec)
            .unwrap();
        assert_eq!(
            omitted_std.fast, None,
            "default_fast=false leaves fast unset"
        );
        assert_eq!(
            spec.latency,
            ModelLatency::Standard,
            "default_fast=false uses Standard latency"
        );

        let mut spec = ModelSpec::new("custom:p/model");
        let explicit_true = run(&[("fast", "true")])
            .defaults(&input, None, base_standard)
            .apply(None, &mut spec)
            .unwrap();
        assert_eq!(
            explicit_true.fast,
            Some(true),
            "explicit fast=true must win over default_fast=false"
        );
        assert_eq!(
            spec.latency,
            ModelLatency::Fast,
            "explicit fast=true must configure Fast latency"
        );

        // Illegal combination (fast=false, default_fast=true) safely falls back to Standard when omitted.
        let mut illegal = preset_model(Some(200_000), None, None, None);
        illegal.fast = false;
        illegal.default_fast = true;
        let base_illegal = Options::from_catalog_model(&illegal);
        let mut spec = ModelSpec::new("custom:p/model");
        let resolved_illegal = run(&[])
            .defaults(&input, None, base_illegal)
            .apply(None, &mut spec)
            .unwrap();
        assert_eq!(
            resolved_illegal.fast, None,
            "illegal fast=false + default_fast=true must not apply default fast"
        );
        assert_eq!(
            spec.latency,
            ModelLatency::Standard,
            "illegal fast=false + default_fast=true must configure Standard latency"
        );
    }
}
