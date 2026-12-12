//! Tracks running Tool executions and coordinates cancellation and cleanup.
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    },
};

use tokio::sync::Mutex;

use crate::{
    cursor::protocol::proto::agent::v1 as pb,
    model::{ModelSpec, SubagentKind, ToolCall},
    Error, Result,
};

use super::{
    edit::EditWrite,
    subagent_models::{self, ByokModel, SubagentModelRegistry},
};

#[derive(Clone, Default)]
pub struct CursorToolRuntime {
    next_id: Arc<AtomicU32>,
    execs: Arc<Mutex<HashMap<u32, PendingExec>>>,
    interactions: Arc<Mutex<HashMap<u32, PendingInteraction>>>,
    completed: Arc<Mutex<HashMap<u32, String>>>,
    interrupted: Arc<Mutex<HashSet<u32>>>,
}

pub(crate) struct PendingExec {
    pub call: ToolCall,
    pub context: ExecContext,
    pub started_at_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub stage: ExecStage,
}

pub(crate) enum ExecStage {
    Direct,
    DynamicMcp(pb::McpToolDefinition),
    EditRead,
    EditWrite(EditWrite),
}

#[derive(Clone, Debug, Default)]
pub struct ExecContext {
    pub conversation_id: String,
    pub root_conversation_id: String,
    pub default_subagent_model: String,
    pub subagent_overrides: Vec<(SubagentKind, SubagentModel)>,
    pub subagent_models: SubagentModelRegistry,
    pub byok_models: Vec<ByokModel>,
    pub allow_subagents: bool,
    pub subagents_disabled: bool,
    pub terminals_folder: String,
    pub admin_command_denylist: Vec<String>,
    pub mcp_routes: HashMap<(String, String), McpRoute>,
}

#[derive(Clone, Debug)]
pub struct McpRoute {
    pub name: String,
    pub provider_identifier: String,
    pub tool_name: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub enum SubagentModel {
    Model(ModelSpec),
    Disabled,
}

impl ExecContext {
    fn subagent_override(&self, kind: &SubagentKind) -> Option<&SubagentModel> {
        self.subagent_overrides
            .iter()
            .find_map(|(candidate, selection)| (candidate == kind).then_some(selection))
    }

    pub fn task_disabled(&self, call: &ToolCall) -> bool {
        if !call.name.eq_ignore_ascii_case("Task") {
            return false;
        }
        if self.subagents_disabled {
            return true;
        }
        let kind = task_subagent_kind(call);
        matches!(self.subagent_override(&kind), Some(SubagentModel::Disabled))
    }

    pub fn prepare_call(&self, call: &ToolCall) -> Result<ToolCall> {
        if !call.name.eq_ignore_ascii_case("Task") {
            return Ok(call.clone());
        }
        let arguments = call
            .arguments
            .as_object()
            .ok_or_else(|| Error::Protocol("Task arguments must be a JSON object".into()))?;
        let subagent_type = arguments
            .get("subagent_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("generalPurpose");
        if self.task_disabled(call) {
            return Ok(call.clone());
        }
        let explicit = arguments
            .get("model")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty() && !model.eq_ignore_ascii_case("inherit"));
        let resume = arguments
            .get("resume")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let mut prepared = call.clone();
        let prepared_arguments = prepared
            .arguments
            .as_object_mut()
            .expect("Task arguments were validated");
        match resume {
            Some(value) => {
                let normalized = if value.eq_ignore_ascii_case("self") {
                    "self".to_string()
                } else {
                    value.to_string()
                };
                prepared_arguments.insert("resume".into(), serde_json::Value::String(normalized));
            }
            None => {
                // Cursor can send an empty or whitespace `resume` for a new
                // task; removing it keeps the codec and result renderer on the
                // new-subagent path.
                prepared_arguments.remove("resume");
            }
        }

        // Resuming an existing agent must keep that agent's prior model unless
        // an explicit model is requested. `resume: "self"` forks a new agent
        // and still requires a model.
        if resume.is_some_and(|value| !value.eq_ignore_ascii_case("self")) {
            if let Some(requested) = explicit {
                let resolved = subagent_models::resolve(&self.byok_models, requested)?.to_string();
                prepared_arguments.insert("model".into(), serde_json::Value::String(resolved));
            } else {
                prepared_arguments.remove("model");
            }
            return Ok(prepared);
        }

        let selection = self.subagent_override(&SubagentKind::from_task_type(subagent_type));
        let (model, remembered_variant) = match (explicit, selection) {
            (Some(requested), _) => (
                subagent_models::resolve(&self.byok_models, requested)?.to_string(),
                None,
            ),
            (None, Some(SubagentModel::Model(selection))) => {
                (selection.model_id.clone(), Some(selection))
            }
            (None, Some(SubagentModel::Disabled)) => {
                unreachable!("disabled Task returned above")
            }
            (None, None) => (self.default_subagent_model.clone(), None),
        };
        if model.is_empty() {
            return Err(Error::Protocol(format!(
                "Task subagent type {subagent_type} has no model"
            )));
        }
        prepared_arguments.insert("model".into(), serde_json::Value::String(model));
        if let Some(selection) = remembered_variant {
            // The client only receives the model string; keep the selected
            // context/effort/fast variant for the child run keyed by this Task
            // call id. Without this the child falls back to saved defaults.
            self.subagent_models
                .remember(&call.call_id, selection.clone());
        }
        Ok(prepared)
    }
}

fn task_subagent_kind(call: &ToolCall) -> SubagentKind {
    let subagent_type = call
        .arguments
        .as_object()
        .and_then(|arguments| arguments.get("subagent_type"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("generalPurpose");
    SubagentKind::from_task_type(subagent_type)
}

pub(crate) struct PendingInteraction {
    pub call: ToolCall,
    pub started_at_ms: u64,
}

impl CursorToolRuntime {
    pub(crate) fn next_run(&self) -> Self {
        Self {
            next_id: self.next_id.clone(),
            execs: Arc::new(Mutex::new(HashMap::new())),
            interactions: Arc::new(Mutex::new(HashMap::new())),
            completed: Arc::new(Mutex::new(HashMap::new())),
            interrupted: self.interrupted.clone(),
        }
    }

    pub async fn reserve_exec(&self, call: &ToolCall, context: &ExecContext) -> Result<u32> {
        self.reserve_exec_stage(call, context, ExecStage::Direct, None)
            .await
    }

    pub(crate) async fn reserve_dynamic_mcp(
        &self,
        call: &ToolCall,
        context: &ExecContext,
        definition: &pb::McpToolDefinition,
    ) -> Result<u32> {
        self.reserve_exec_stage(
            call,
            context,
            ExecStage::DynamicMcp(definition.clone()),
            None,
        )
        .await
    }

    pub(crate) async fn reserve_edit_read(
        &self,
        call: &ToolCall,
        context: &ExecContext,
    ) -> Result<u32> {
        self.reserve_exec_stage(call, context, ExecStage::EditRead, None)
            .await
    }

    pub(crate) async fn reserve_edit_write(
        &self,
        call: &ToolCall,
        context: &ExecContext,
        write: EditWrite,
        started_at_ms: u64,
    ) -> Result<u32> {
        self.reserve_exec_stage(
            call,
            context,
            ExecStage::EditWrite(write),
            Some(started_at_ms),
        )
        .await
    }

    async fn reserve_exec_stage(
        &self,
        call: &ToolCall,
        context: &ExecContext,
        stage: ExecStage,
        started_at_ms: Option<u64>,
    ) -> Result<u32> {
        let id = self.next_id()?;
        self.execs.lock().await.insert(
            id,
            PendingExec {
                call: call.clone(),
                context: context.clone(),
                started_at_ms: started_at_ms.unwrap_or_else(now_ms),
                stdout: String::new(),
                stderr: String::new(),
                stage,
            },
        );
        Ok(id)
    }

    pub async fn reserve_interaction(&self, call: &ToolCall) -> Result<u32> {
        let id = self.next_id()?;
        self.interactions.lock().await.insert(
            id,
            PendingInteraction {
                call: call.clone(),
                started_at_ms: now_ms(),
            },
        );
        Ok(id)
    }

    pub async fn exec_call(&self, id: u32) -> Option<ToolCall> {
        self.execs
            .lock()
            .await
            .get(&id)
            .map(|entry| entry.call.clone())
    }

    pub async fn append_stdout(&self, id: u32, data: &str) -> bool {
        let mut entries = self.execs.lock().await;
        let Some(entry) = entries.get_mut(&id) else {
            return false;
        };
        entry.stdout.push_str(data);
        true
    }

    pub async fn append_stderr(&self, id: u32, data: &str) -> bool {
        let mut entries = self.execs.lock().await;
        let Some(entry) = entries.get_mut(&id) else {
            return false;
        };
        entry.stderr.push_str(data);
        true
    }

    pub(crate) async fn take_exec(&self, id: u32) -> Option<PendingExec> {
        let pending = self.execs.lock().await.remove(&id);
        if let Some(pending) = &pending {
            self.completed
                .lock()
                .await
                .insert(id, pending.call.call_id.clone());
        }
        pending
    }

    pub(crate) async fn take_interaction(&self, id: u32) -> Option<PendingInteraction> {
        let pending = self.interactions.lock().await.remove(&id);
        if let Some(pending) = &pending {
            self.completed
                .lock()
                .await
                .insert(id, pending.call.call_id.clone());
        }
        pending
    }

    pub async fn completed_call(&self, id: u32) -> Option<String> {
        self.completed.lock().await.get(&id).cloned()
    }

    pub async fn is_interrupted(&self, id: u32) -> bool {
        self.interrupted.lock().await.contains(&id)
    }

    pub async fn clear_completed(&self) {
        self.completed.lock().await.clear();
    }

    pub async fn discard_exec(&self, id: u32) {
        self.execs.lock().await.remove(&id);
    }

    pub async fn discard_interaction(&self, id: u32) {
        self.interactions.lock().await.remove(&id);
    }

    pub async fn drain_running(&self) -> Vec<u32> {
        let mut entries = self.execs.lock().await;
        let mut ids = entries.drain().map(|(id, _)| id).collect::<Vec<_>>();
        ids.sort_unstable();
        self.interactions.lock().await.clear();
        self.completed.lock().await.clear();
        self.interrupted.lock().await.clear();
        ids
    }

    pub async fn interrupt_for_run_replacement(&self) -> Vec<u32> {
        let mut execs = self.execs.lock().await;
        let mut abort_ids = execs.keys().copied().collect::<Vec<_>>();
        let mut interrupted_ids = abort_ids.clone();
        execs.clear();
        drop(execs);

        let mut interactions = self.interactions.lock().await;
        interrupted_ids.extend(interactions.keys().copied());
        interactions.clear();
        drop(interactions);

        self.completed.lock().await.clear();
        self.interrupted.lock().await.extend(interrupted_ids);
        abort_ids.sort_unstable();
        abort_ids
    }

    pub async fn interrupt_for_message(&self) -> Vec<u32> {
        let (abort_ids, interrupted_ids) = {
            let mut entries = self.execs.lock().await;
            let mut abort_ids = Vec::new();
            let mut interrupted_ids = Vec::new();
            entries.retain(|id, entry| {
                interrupted_ids.push(*id);
                let keep_running = entry.call.name.eq_ignore_ascii_case("Task");
                if !keep_running {
                    abort_ids.push(*id);
                }
                keep_running
            });
            (abort_ids, interrupted_ids)
        };
        let interaction_ids = {
            let mut interactions = self.interactions.lock().await;
            let ids = interactions.keys().copied().collect::<Vec<_>>();
            interactions.clear();
            ids
        };
        let mut interrupted = self.interrupted.lock().await;
        interrupted.extend(interrupted_ids);
        interrupted.extend(interaction_ids);
        let mut abort_ids = abort_ids;
        abort_ids.sort_unstable();
        abort_ids
    }

    pub async fn running_exec_ids(&self) -> Vec<u32> {
        let mut ids = self.execs.lock().await.keys().copied().collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    pub async fn running_task_exec_id(&self, call_id: &str) -> Option<u32> {
        self.execs
            .lock()
            .await
            .iter()
            .filter_map(|(id, entry)| {
                (entry.call.call_id == call_id && entry.call.name.eq_ignore_ascii_case("Task"))
                    .then_some(*id)
            })
            .min()
    }

    fn next_id(&self) -> Result<u32> {
        self.next_id
            .fetch_add(1, Ordering::Relaxed)
            .checked_add(1)
            .ok_or_else(|| Error::Protocol("Cursor message id space exhausted".into()))
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            index: 0,
            call_id: "call-1".into(),
            model_call_id: "model-call-1".into(),
            name: "Task".into(),
            arguments_text: arguments.to_string(),
            arguments,
            argument_error: None,
        }
    }

    fn context(subagent_overrides: Vec<(SubagentKind, SubagentModel)>) -> ExecContext {
        let mut byok = vec![ByokModel {
            hash: "aaaa".into(),
            model_id: "gpt-x".into(),
            display_name: "My Model (TT Switch)".into(),
            advertised_slug: String::new(),
        }];
        subagent_models::assign_slugs(&mut byok, &Default::default());
        ExecContext {
            default_subagent_model: "parent-hash".into(),
            subagent_overrides,
            byok_models: byok,
            ..Default::default()
        }
    }

    fn default_override(selection: SubagentModel) -> Vec<(SubagentKind, SubagentModel)> {
        vec![(SubagentKind::GeneralPurpose, selection)]
    }

    fn model(
        model_id: &str,
        context_tokens: u64,
        effort: &str,
        latency: crate::model::ModelLatency,
    ) -> ModelSpec {
        let mut model = ModelSpec::new(model_id);
        model.context_window_tokens = Some(context_tokens);
        model.reasoning.effort = Some(effort.into());
        model.reasoning.enabled = true;
        model.latency = latency;
        model
    }

    fn prepared_model(context: &ExecContext, arguments: serde_json::Value) -> String {
        context.prepare_call(&task(arguments)).unwrap().arguments["model"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn explicit_byok_model_overrides_cursor_setting() {
        let context = context(default_override(SubagentModel::Model(ModelSpec::new(
            "grok-x",
        ))));
        let mut byok = context.byok_models.clone();
        subagent_models::assign_slugs(&mut byok, &Default::default());
        let advertised = byok[0].advertised_slug.clone();
        for requested in [
            "aaaa",
            "gpt-x",
            "My Model (TT Switch)",
            advertised.as_str(),
            "MY MODEL",
        ] {
            assert_eq!(
                prepared_model(&context, serde_json::json!({ "model": requested })),
                "aaaa",
                "{requested}"
            );
        }
        assert!(context.subagent_models.get("call-1").is_none());
    }

    #[test]
    fn missing_or_inherit_model_falls_back_to_setting_then_parent() {
        let with_setting = context(default_override(SubagentModel::Model(ModelSpec::new(
            "grok-x",
        ))));
        let without_setting = context(Vec::new());
        for arguments in [
            serde_json::json!({}),
            serde_json::json!({ "model": "inherit" }),
            serde_json::json!({ "model": "" }),
        ] {
            assert_eq!(prepared_model(&with_setting, arguments.clone()), "grok-x");
            assert_eq!(prepared_model(&without_setting, arguments), "parent-hash");
        }
    }

    #[test]
    fn unknown_explicit_model_passes_through() {
        let context = context(default_override(SubagentModel::Model(ModelSpec::new(
            "grok-x",
        ))));
        assert_eq!(
            prepared_model(
                &context,
                serde_json::json!({ "model": "composer-2.5-fast" })
            ),
            "composer-2.5-fast"
        );
    }

    #[test]
    fn task_call_remembers_the_matching_override_for_the_child() {
        let explore = model(
            "explore-model",
            1_000_000,
            "max",
            crate::model::ModelLatency::Fast,
        );
        let shell = model(
            "shell-model",
            200_000,
            "high",
            crate::model::ModelLatency::Standard,
        );
        let context = context(vec![
            (
                SubagentKind::Named("explore".into()),
                SubagentModel::Model(explore),
            ),
            (
                SubagentKind::Named("shell".into()),
                SubagentModel::Model(shell),
            ),
        ]);

        let prepared = context
            .prepare_call(&task(serde_json::json!({
                "prompt": "do work",
                "description": "work",
                "subagent_type": "shell",
            })))
            .expect("prepare Task");

        assert_eq!(prepared.arguments["model"], "shell-model");
        let remembered = context
            .subagent_models
            .get("call-1")
            .expect("variant registered for the child");
        assert_eq!(remembered.context_window_tokens, Some(200_000));
        assert_eq!(remembered.reasoning.effort.as_deref(), Some("high"));
        assert_eq!(remembered.latency, crate::model::ModelLatency::Standard);
    }

    #[test]
    fn an_override_for_another_type_does_not_leak_into_the_task() {
        let explore = model(
            "explore-model",
            1_000_000,
            "max",
            crate::model::ModelLatency::Fast,
        );
        let context = context(vec![(
            SubagentKind::Named("explore".into()),
            SubagentModel::Model(explore),
        )]);

        let prepared = context
            .prepare_call(&task(serde_json::json!({
                "prompt": "do work",
                "description": "work",
                "subagent_type": "shell",
            })))
            .expect("prepare Task");

        assert_eq!(prepared.arguments["model"], "parent-hash");
        assert!(
            context.subagent_models.get("call-1").is_none(),
            "unmatched task must not register another type's variant"
        );
    }

    #[test]
    fn disabled_override_only_blocks_its_own_type() {
        let context = context(vec![
            (
                SubagentKind::Named("explore".into()),
                SubagentModel::Disabled,
            ),
            (
                SubagentKind::Named("shell".into()),
                SubagentModel::Model(model(
                    "shell-model",
                    200_000,
                    "high",
                    crate::model::ModelLatency::Standard,
                )),
            ),
        ]);

        assert!(!context.task_disabled(&task(serde_json::json!({ "subagent_type": "shell" }))));
        assert!(context.task_disabled(&task(serde_json::json!({ "subagent_type": "explore" }))));
    }

    #[test]
    fn general_purpose_uses_the_general_purpose_override() {
        let general = model(
            "general-model",
            128_000,
            "low",
            crate::model::ModelLatency::Standard,
        );
        let context = context(vec![(
            SubagentKind::GeneralPurpose,
            SubagentModel::Model(general),
        )]);

        let prepared = context
            .prepare_call(&task(serde_json::json!({
                "prompt": "do work",
                "description": "work",
                "subagent_type": "generalPurpose",
            })))
            .expect("prepare Task");

        assert_eq!(prepared.arguments["model"], "general-model");
        assert_eq!(
            context
                .subagent_models
                .get("call-1")
                .expect("variant registered")
                .context_window_tokens,
            Some(128_000)
        );
    }

    #[test]
    fn disabled_setting_keeps_task_unchanged() {
        let context = context(default_override(SubagentModel::Disabled));
        let call = task(serde_json::json!({ "model": "aaaa" }));
        assert!(context.task_disabled(&call));
        assert_eq!(context.prepare_call(&call).unwrap(), call);
    }

    #[test]
    fn resuming_an_existing_agent_omits_default_and_override_models() {
        let context = context(vec![(
            SubagentKind::Named("explore".into()),
            SubagentModel::Model(model(
                "override-model",
                200_000,
                "high",
                crate::model::ModelLatency::Standard,
            )),
        )]);

        for model_arg in [
            None,
            Some(serde_json::json!("inherit")),
            Some(serde_json::json!("  INHERIT  ")),
            Some(serde_json::json!("   ")),
            Some(serde_json::Value::Null),
        ] {
            let mut args = serde_json::json!({
                "prompt": "continue",
                "description": "work",
                "subagent_type": "explore",
                "resume": "  agent-1  ",
            });
            if let Some(value) = model_arg {
                args["model"] = value;
            }
            let prepared = context.prepare_call(&task(args)).expect("prepare Task");
            assert!(
                prepared.arguments.get("model").is_none(),
                "resume must keep prior model: {prepared:?}"
            );
            assert_eq!(prepared.arguments["resume"], "agent-1");
            assert!(context.subagent_models.get("call-1").is_none());
        }
    }

    #[test]
    fn resuming_an_existing_agent_resolves_an_explicit_model() {
        let context = context(Vec::new());
        let prepared = context
            .prepare_call(&task(serde_json::json!({
                "prompt": "continue",
                "description": "work",
                "subagent_type": "explore",
                "resume": "agent-1",
                "model": "gpt-x",
            })))
            .expect("prepare Task");

        assert_eq!(prepared.arguments["model"], "aaaa");
        assert!(context.subagent_models.get("call-1").is_none());
    }

    #[test]
    fn self_or_blank_resume_still_injects_a_model() {
        let context = context(Vec::new());
        let self_fork = context
            .prepare_call(&task(serde_json::json!({
                "prompt": "fork",
                "description": "work",
                "subagent_type": "explore",
                "resume": " SELF ",
            })))
            .expect("prepare self-fork Task");
        assert_eq!(self_fork.arguments["resume"], "self");
        assert_eq!(self_fork.arguments["model"], "parent-hash");

        let blank_resume = context
            .prepare_call(&task(serde_json::json!({
                "prompt": "new",
                "description": "work",
                "subagent_type": "explore",
                "resume": "   ",
            })))
            .expect("prepare blank-resume Task");
        assert!(blank_resume.arguments.get("resume").is_none());
        assert_eq!(blank_resume.arguments["model"], "parent-hash");
    }
}
