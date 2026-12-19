use std::collections::HashMap;

use parking_lot::Mutex;

use super::{project::is_task_tool, service::MAX_ID_BYTES};
use crate::{
    cursor::model_options::Options,
    model::{ModelLatency, ModelSpec},
};

const MAX_TOOL_IDS: usize = 256;
const MAX_EFFORT_BYTES: usize = 512;

#[derive(Default)]
pub(super) struct TaskBindings {
    tools: Mutex<HashMap<String, Tool>>,
}

enum Tool {
    Pending,
    Complete(Options),
    Unavailable,
}

impl TaskBindings {
    pub(super) fn start(&self, id: &str, name: &str) {
        if id.len() > MAX_ID_BYTES || id.trim().is_empty() {
            return;
        }
        let mut tools = self.tools.lock();
        if let Some(previous) = tools.get_mut(id) {
            *previous = Tool::Unavailable;
        } else if tools.len() < MAX_TOOL_IDS {
            let initial = if is_task_tool(name) {
                Tool::Pending
            } else {
                Tool::Unavailable
            };
            tools.insert(id.to_owned(), initial);
        }
    }

    pub(super) fn complete(&self, id: &str, options: &Options, publish: impl FnOnce() -> bool) {
        let mut tools = self.tools.lock();
        if publish() {
            if let Some(tool @ Tool::Pending) = tools.get_mut(id) {
                *tool = Tool::Complete(options.clone());
            }
        }
    }

    pub(super) fn get(&self, id: &str) -> Option<Options> {
        match self.tools.lock().get(id) {
            Some(Tool::Complete(options)) => Some(options.clone()),
            _ => None,
        }
    }
}

pub(super) fn task_options(model: &ModelSpec) -> Option<Options> {
    if model
        .reasoning
        .effort
        .as_ref()
        .is_some_and(|effort| effort.len() > MAX_EFFORT_BYTES)
    {
        return None;
    }
    Some(Options {
        reasoning: (model.reasoning.enabled || model.reasoning.suppress_default)
            .then(|| model.reasoning.clone()),
        fast: match model.latency {
            ModelLatency::Fast => Some(true),
            ModelLatency::FastDisabled => Some(false),
            ModelLatency::Standard => None,
        },
        context: model.context_window_tokens,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_non_task_and_reused_ids_never_supply_a_sibling_variant() {
        let bindings = TaskBindings::default();
        let selected = Options {
            context: Some(64_000),
            ..Default::default()
        };
        bindings.start("live", "Task");
        assert_eq!(bindings.get("live"), None);
        bindings.complete("live", &selected, || true);
        assert_eq!(bindings.get("live"), Some(selected.clone()));
        bindings.start("live", "Task");
        assert_eq!(bindings.get("live"), None);
        bindings.complete("live", &Options::default(), || true);
        assert_eq!(bindings.get("live"), None);
        for (first, second) in [("Task", "Task"), ("Task", "Read"), ("Read", "Task")] {
            let bindings = TaskBindings::default();
            bindings.start("shared", first);
            bindings.start("shared", second);
            bindings.complete("shared", &selected, || true);
            bindings.complete("shared", &Options::default(), || true);
            assert_eq!(bindings.get("shared"), None);
        }
        bindings.start("other", "Read");
        bindings.complete("other", &selected, || true);
        assert_eq!(bindings.get("other"), None);
        bindings.start("failed", "Task");
        bindings.complete("failed", &selected, || false);
        assert_eq!(bindings.get("failed"), None);
    }

    #[test]
    fn a_full_run_cannot_forget_a_collision_or_rebind_an_untracked_id() {
        let bindings = TaskBindings::default();
        let selected = Options::default();
        for id in ["", " ", &"x".repeat(MAX_ID_BYTES + 1)] {
            bindings.start(id, "Task");
            bindings.complete(id, &selected, || true);
            assert_eq!(bindings.get(id), None);
        }
        for index in 0..MAX_TOOL_IDS {
            let id = index.to_string();
            bindings.start(&id, "Task");
            bindings.complete(&id, &selected, || true);
            assert_eq!(bindings.get(&id), Some(selected.clone()));
        }
        for id in ["extra", "0", "extra", "0"] {
            bindings.start(id, "Task");
            bindings.complete(id, &selected, || true);
            assert_eq!(bindings.get(id), None);
        }
        assert_eq!(bindings.get("1"), Some(selected));
        let mut model = ModelSpec::new("model");
        model.reasoning.enabled = true;
        model.reasoning.effort = Some("a".repeat(MAX_EFFORT_BYTES + 1));
        assert_eq!(task_options(&model), None);
    }
}
