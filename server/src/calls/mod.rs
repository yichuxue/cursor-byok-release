use uuid::Uuid;

use crate::model::{ContentPart, ModelInvocation, ModelRequest, ProjectedContent, SelectionReason};

mod authorization;
mod execution;
pub(crate) mod external;
#[cfg(test)]
mod tests;
pub(crate) mod usage;

pub(crate) use execution::{execute, Deadline, Execution};

const CURSOR: &str = "cursor-inference-";
const EDITOR: &str = "cursor-editor-";
pub(crate) const EDITOR_SELECTION: &str = "cursor-editor-selection-";
pub(crate) const AGENTS_WINDOW: &str = "cursor-agents-window-";
pub(crate) const MODEL_TEST: &str = "model-test-";
pub(crate) const MODEL_TEST_IMAGE: &str = "model-test-image-";
pub(crate) const AGENT_REVIEW_PREFIX: &str = "agent-review-";
pub(crate) const GROK_CLI_PREFIX: &str = "grok-cli-";
pub(crate) const LOCAL_ROUTE: &str = "local_byok";
pub(crate) const GIT_COMMIT: &str = "git_commit";
pub(crate) const ROUTE_PREFIXES: &[(&str, &str)] = &[
    (EDITOR, "cursor_editor"),
    (AGENTS_WINDOW, "cursor_agents_window"),
    (CURSOR, "cursor_inference"),
    (MODEL_TEST, "model_test"),
    (external::PREFIX, "external_api"),
];

#[derive(Clone, Copy)]
pub enum CursorWindow {
    Editor,
    AgentsWindow,
}

pub(crate) fn cursor(
    window: Option<CursorWindow>,
    run_id: &str,
    conversation_id: &str,
    provider_call_index: u64,
    selection_reason: SelectionReason,
    client_user_agent: Option<String>,
    request: ModelRequest,
) -> ModelInvocation {
    let source = match window {
        Some(CursorWindow::Editor) => EDITOR,
        Some(CursorWindow::AgentsWindow) => AGENTS_WINDOW,
        None => CURSOR,
    };
    ModelInvocation {
        call_id: format!("{source}{}", Uuid::new_v4()),
        run_id: run_id.into(),
        conversation_id: conversation_id.into(),
        provider_call_index,
        selection_reason: Some(selection_reason),
        client_user_agent,
        request,
    }
}

pub(crate) fn model_test(request: ModelRequest) -> ModelInvocation {
    let prefix = if !request.prompt.tools.is_empty() {
        "model-test-tool-"
    } else if request.history.iter().any(|message| {
        matches!(&message.content, ProjectedContent::Parts(parts)
            if parts.iter().any(|part| matches!(part, ContentPart::Image { .. })))
    }) {
        MODEL_TEST_IMAGE
    } else {
        MODEL_TEST
    };
    let call_id = format!("{prefix}{}", Uuid::new_v4());
    ModelInvocation {
        run_id: call_id.clone(),
        conversation_id: call_id.clone(),
        call_id,
        provider_call_index: 0,
        selection_reason: Some(SelectionReason::TestTarget),
        client_user_agent: None,
        request,
    }
}

pub(crate) fn route(call_id: &str, selection_reason: Option<SelectionReason>) -> &'static str {
    ROUTE_PREFIXES
        .iter()
        .find_map(|(prefix, route)| call_id.starts_with(prefix).then_some(*route))
        .unwrap_or(match selection_reason {
            Some(SelectionReason::InvocationModel) if call_id.starts_with(AGENT_REVIEW_PREFIX) => {
                "agent_review"
            }
            Some(SelectionReason::InvocationModel) if call_id.starts_with(GROK_CLI_PREFIX) => {
                "grok_cli"
            }
            Some(SelectionReason::CommitSetting) => GIT_COMMIT,
            _ => LOCAL_ROUTE,
        })
}

pub(crate) fn destination(endpoint: &str) -> Option<String> {
    http_target(endpoint).map(|(_, host)| host)
}

pub(crate) fn http_target(endpoint: &str) -> Option<(&'static str, String)> {
    let url = url::Url::parse(endpoint).ok()?;
    let scheme = match url.scheme() {
        "http" => "http",
        "https" => "https",
        _ => return None,
    };
    let host = &url[url::Position::BeforeHost..url::Position::AfterPort];
    url.has_host().then(|| (scheme, host.to_owned()))
}
