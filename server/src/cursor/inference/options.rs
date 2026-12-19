use std::collections::{HashMap, HashSet};

use super::tasks::TaskBindings;
use crate::{
    cursor::{
        model_options::Options, protocol::proto::inference as pb,
        services::official_catalog::TokenKey,
    },
    model::ModelSpec,
    Error, Result,
};

impl Options {
    fn parse(model: &pb::InferenceRequestedModel) -> Result<Self> {
        Self::from_parameters(
            model.max_mode,
            model
                .parameters
                .iter()
                .map(|parameter| (parameter.id.as_str(), parameter.value.as_str())),
        )
    }

    fn overlay(&mut self, explicit: &Self) {
        if let Some(reasoning) = &explicit.reasoning {
            let mut selected = reasoning.clone();
            if let Some(parent) = &self.reasoning {
                selected.inherit(parent);
            }
            self.reasoning = Some(selected);
        }
        self.fast = explicit.fast.or(self.fast);
        self.context = explicit.context.or(self.context);
    }

    pub(super) fn apply(
        mut self,
        requested: Option<&pb::InferenceRequestedModel>,
        model: &mut ModelSpec,
    ) -> Result<()> {
        if let Some(requested) = requested {
            self.overlay(&Self::parse(requested)?);
        }
        self.configure(model);
        Ok(())
    }
}

pub(super) struct RunOptions {
    conversation: String,
    pub(super) token: Option<TokenKey>,
    model: String,
    task: Option<String>,
    pub(super) selected: Options,
    pub(super) tasks: TaskBindings,
    overrides: HashMap<String, (String, Options)>,
}

impl RunOptions {
    pub(super) fn new(
        request: &pb::RunInferenceRunRequest,
        model: &str,
        token: Option<TokenKey>,
    ) -> Result<Self> {
        use pb::run_inference_subagent_model_override::Selection;

        let mut tasks = HashSet::new();
        let mut overrides = HashMap::new();
        for entry in &request.subagent_model_overrides {
            if entry.subagent_type.trim().is_empty() {
                return Err(Error::Protocol(
                    "Cursor Task model override requires a task type".into(),
                ));
            }
            if !tasks.insert(entry.subagent_type.as_str()) {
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
                    ))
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
            tasks: TaskBindings::default(),
            selected: request
                .requested_model
                .as_ref()
                .map(Options::parse)
                .transpose()?
                .unwrap_or_default(),
            overrides,
        })
    }

    pub(super) fn same_conversation(&self, input: &pb::InferenceStreamRequest) -> bool {
        input
            .conversation_id
            .as_ref()
            .is_none_or(|id| id == &self.conversation)
    }

    pub(super) fn defaults(
        &self,
        input: &pb::InferenceStreamRequest,
        parent: Option<&Self>,
        configured_window: Option<u64>,
    ) -> Options {
        let mut options = Options {
            context: configured_window,
            ..Default::default()
        };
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
            if let Some((target, params)) = task.and_then(|name| parent.overrides.get(name)) {
                if target == &self.model {
                    options.overlay(params);
                }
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
            model_id: "model".into(),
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
            "model",
            None,
        )
        .unwrap()
    }

    #[test]
    fn same_model_inherits_only_missing_options_in_the_same_scope() {
        let mut parent = run(&[("fast", "true"), ("effort", "high"), ("context", "200k")]);
        let child = run(&[("fast", "false")]);
        let input = pb::InferenceStreamRequest::default();
        let inherited = child.defaults(&input, Some(&parent), Some(32_000));
        assert_eq!(inherited.context, Some(200_000));
        assert_eq!(inherited.fast, Some(false));
        assert_eq!(inherited.reasoning, parent.selected.reasoning);
        let mut model = ModelSpec::new("model");
        inherited
            .apply(Some(&selection(&[("thinking", "false")])), &mut model)
            .unwrap();
        assert!(!model.reasoning.enabled);
        assert!(model.reasoning.suppress_default);
        assert_eq!(model.reasoning.effort, None);
        let isolated = child.defaults(&input, None, None);
        parent.token = Some([1; 32]);
        assert_eq!(child.defaults(&input, Some(&parent), None), isolated);
        parent.token = None;
        parent.conversation = "elsewhere".into();
        assert_eq!(child.defaults(&input, Some(&parent), None), isolated);
    }

    #[test]
    fn a_nested_task_inherits_the_merged_child_options_only_in_its_own_scope() {
        let root = run(&[("effort", "high"), ("fast", "true"), ("context", "200k")]);
        let middle = run(&[("context", "64k")]);
        let leaf = run(&[]);
        let mut model = ModelSpec::new("model");
        middle
            .defaults(&Default::default(), Some(&root), None)
            .apply(Some(&selection(&[("fast", "false")])), &mut model)
            .unwrap();
        let options = super::super::tasks::task_options(&model).unwrap();
        middle.tasks.start("nested", "Task");
        middle.tasks.complete("nested", &options, || true);
        let mut input = pb::InferenceStreamRequest {
            parent_agent_tool_call_id: Some("nested".into()),
            ..Default::default()
        };
        let inherited = leaf.defaults(&input, Some(&middle), None);
        assert_eq!(inherited.context, Some(64_000));
        assert_eq!(inherited.fast, Some(false));
        assert_eq!(inherited.reasoning, root.selected.reasoning);
        input.conversation_id = Some("another".into());
        assert_eq!(
            leaf.defaults(&input, Some(&middle), None),
            Options::default()
        );
    }

    #[test]
    fn malformed_handshake_options_are_not_silently_replaced() {
        for values in [
            [("context", "bad")],
            [("fast", "bad")],
            [("thinking", "bad")],
        ] {
            assert!(Options::parse(&selection(&values)).is_err());
        }
    }

    #[test]
    fn default_and_disabled_variants_are_distinct() {
        for value in ["", "default"] {
            let options = Options::parse(&selection(&[("reasoning", value)])).unwrap();
            assert_eq!(options.reasoning, None);
        }
        let options = Options::parse(&selection(&[("reasoning", "none")])).unwrap();
        assert!(options.reasoning.unwrap().suppress_default);
    }

    #[test]
    fn thinking_toggle_inherits_only_a_matching_active_effort() {
        let input = pb::InferenceStreamRequest::default();
        let parent = run(&[("effort", "medium")]);
        let child = run(&[("thinking", "true")]);
        let options = child.defaults(&input, Some(&parent), None);
        assert_eq!(options.reasoning, parent.selected.reasoning);

        let disabled = run(&[("thinking", "false")]);
        let options = disabled.defaults(&input, Some(&parent), None);
        assert_eq!(options.reasoning, disabled.selected.reasoning);

        let options = child.defaults(&input, Some(&disabled), None);
        assert_eq!(options.reasoning, child.selected.reasoning);
    }
}
