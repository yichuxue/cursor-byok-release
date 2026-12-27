//! Local BYOK handler for `/aiserver.v1.AiService/WriteGitCommitMessage`.
//!
//! When a commit message model is configured in `CatalogSettings`, this module
//! generates git commit messages locally using the selected custom provider
//! instead of forwarding to Cursor upstream.

#[cfg(test)]
mod tests;

use std::{fmt::Write as _, sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::Extension,
    http::{Request, Response},
};
use futures_util::StreamExt;
use prost::Message;
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Result,
    backend::{
        catalog::CatalogSettings,
        proxy::{self, CursorProxy},
    },
    calls::{CallRecorder, CallStore, NewLlmCall, provider_request_url},
    model::{
        CatalogModel, ContentPart, ModelInvocation, ModelRequest, ModelSpec, NativeWebSearch,
        ProjectedContent, ProjectedMessage, PromptSpec, Reasoning, Role,
    },
    protocol,
    provider::{FinishReason, ModelEvent},
    providers::ProviderStore,
};

/// RPC path served locally when Commit Message generation is configured with a BYOK model.
pub(crate) const COMMIT_MESSAGE_PATHS: [&str; 1] = ["/aiserver.v1.AiService/WriteGitCommitMessage"];

const COMMIT_MESSAGE_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_DIFF_CHAR_BUDGET: usize = 16_000;
const MIN_DIFF_CHAR_BUDGET: usize = 4_000;
const MAX_DIFF_CHAR_BUDGET: usize = 48_000;
const DIFF_OVERHEAD_TOKENS: u64 = 2_000;
const CHARS_PER_TOKEN_ESTIMATE: u64 = 3;
const MAX_RECENT_COMMITS: usize = 8;
const MAX_EXPLICIT_CONTEXT_CHARS: usize = 4_000;

const SYSTEM_PROMPT: &str = "\
Write a concise git commit message for the provided diff. Follow the repository's recent style when examples are provided. Reply with only the commit message, no markdown.";

#[derive(Clone, PartialEq, Message)]
struct CursorRule {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(string, tag = "2")]
    description: String,
    #[prost(string, optional, tag = "3")]
    body: Option<String>,
    #[prost(bool, optional, tag = "5")]
    always_apply: Option<bool>,
    #[prost(string, optional, tag = "7")]
    full_path: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ExplicitContext {
    #[prost(string, tag = "1")]
    context: String,
    #[prost(string, optional, tag = "2")]
    repo_context: Option<String>,
    #[prost(message, repeated, tag = "3")]
    rules: Vec<CursorRule>,
    #[prost(string, optional, tag = "4")]
    mode_specific_context: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct WriteGitCommitMessageRequest {
    #[prost(string, repeated, tag = "1")]
    diffs: Vec<String>,
    #[prost(string, repeated, tag = "2")]
    previous_commit_messages: Vec<String>,
    #[prost(message, optional, tag = "3")]
    explicit_context: Option<ExplicitContext>,
}

#[derive(Clone, PartialEq, Message)]
struct WriteGitCommitMessageResponse {
    #[prost(string, tag = "1")]
    commit_message: String,
}

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Generates a Git commit message locally using the configured BYOK model, or
/// forwards upstream transparently when local generation is turned off.
pub(super) async fn generate(
    Extension(catalog): Extension<Arc<CatalogSettings>>,
    Extension(providers): Extension<ProviderStore>,
    Extension(calls): Extension<CallStore>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let Some(model_id) = catalog.commit_message_model() else {
        return proxy::forward_request(&proxy, request).await;
    };

    let (_parts, body) = super::buffered(request).await?;
    let decoded: WriteGitCommitMessageRequest = protocol::decode_unary(&body)?;

    let diffs: Vec<&str> = decoded
        .diffs
        .iter()
        .map(|diff| diff.trim())
        .filter(|diff| !diff.is_empty())
        .collect();
    if diffs.is_empty() {
        return Ok(super::proto_response(&WriteGitCommitMessageResponse {
            commit_message: String::new(),
        }));
    }

    let Some(catalog_model) = providers.model(&model_id) else {
        tracing::warn!(model_id = %model_id, "configured commit message model is disabled or missing");
        return Err(Error::Config(format!(
            "Commit message model `{model_id}` is disabled or unavailable; choose another model in System Settings."
        )));
    };

    let reasoning_effort = catalog.commit_message_reasoning_effort();
    let invocation = build_invocation(
        &model_id,
        &catalog_model,
        reasoning_effort.as_deref(),
        &decoded,
        &diffs,
    );
    let commit_message = execute_generation(&providers, &calls, invocation).await?;

    Ok(super::proto_response(&WriteGitCommitMessageResponse {
        commit_message,
    }))
}

fn build_invocation(
    model_id: &str,
    catalog_model: &CatalogModel,
    reasoning_effort: Option<&str>,
    request: &WriteGitCommitMessageRequest,
    diffs: &[&str],
) -> ModelInvocation {
    let prompt_text = format_user_prompt(
        diffs,
        &request.previous_commit_messages,
        request.explicit_context.as_ref(),
        diff_char_budget(catalog_model.context_window),
    );
    let mut model = ModelSpec::new(model_id);
    model.display_name = Some(catalog_model.display_name.clone());
    model.reasoning = reasoning_effort
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
        .map_or(Reasoning::Off, |effort| {
            Reasoning::Effort(effort.to_owned())
        });

    ModelInvocation {
        call_id: format!("commit-message-{}", uuid::Uuid::new_v4()),
        run_id: "commit-message".to_owned(),
        conversation_id: "commit-message".to_owned(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: SYSTEM_PROMPT.to_owned(),
                tools: Vec::new(),
                web_search: NativeWebSearch::Disabled,
            },
            model,
            history: vec![ProjectedMessage {
                message_id: "commit-message-request".to_owned(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text: prompt_text }]),
            }],
        },
    }
}

fn diff_char_budget(context_window: Option<u64>) -> usize {
    match context_window {
        Some(window) => usize::try_from(
            window
                .saturating_sub(DIFF_OVERHEAD_TOKENS)
                .saturating_mul(CHARS_PER_TOKEN_ESTIMATE),
        )
        .unwrap_or(usize::MAX)
        .clamp(MIN_DIFF_CHAR_BUDGET, MAX_DIFF_CHAR_BUDGET),
        None => DEFAULT_DIFF_CHAR_BUDGET,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

fn push_bounded(out: &mut String, remaining: &mut usize, text: &str) {
    for ch in text.chars().take(*remaining) {
        out.push(ch);
        *remaining -= 1;
    }
}

fn push_bounded_section(out: &mut String, remaining: &mut usize, segments: &[&str]) {
    if !out.is_empty() {
        push_bounded(out, remaining, "\n\n");
    }
    for &part in segments {
        if *remaining == 0 {
            break;
        }
        push_bounded(out, remaining, part);
    }
}

fn format_explicit_context(explicit: Option<&ExplicitContext>) -> Option<String> {
    let explicit = explicit?;
    let mut output = String::new();
    let mut remaining = MAX_EXPLICIT_CONTEXT_CHARS;
    for text in [
        Some(explicit.context.as_str()),
        explicit.repo_context.as_deref(),
        explicit.mode_specific_context.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|text| !text.is_empty())
    {
        push_bounded_section(&mut output, &mut remaining, &[text]);
        if remaining == 0 {
            return Some(output);
        }
    }
    for rule in &explicit.rules {
        if rule.always_apply != Some(true) {
            continue;
        }
        let Some(body) = rule
            .body
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        let label = rule
            .full_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .unwrap_or(rule.name.trim());
        if label.is_empty() {
            push_bounded_section(&mut output, &mut remaining, &[body]);
        } else {
            push_bounded_section(&mut output, &mut remaining, &["[", label, "]\n", body]);
        }
        if remaining == 0 {
            break;
        }
    }
    (!output.is_empty()).then_some(output)
}

fn format_user_prompt(
    diffs: &[&str],
    previous_commit_messages: &[String],
    explicit_context: Option<&ExplicitContext>,
    diff_budget: usize,
) -> String {
    let mut sections: Vec<String> = Vec::new();

    if let Some(context) = format_explicit_context(explicit_context) {
        sections.push(format!("Additional context:\n{context}"));
    }

    let recent: Vec<&str> = previous_commit_messages
        .iter()
        .map(|msg| msg.trim())
        .filter(|msg| !msg.is_empty())
        .take(MAX_RECENT_COMMITS)
        .collect();
    if !recent.is_empty() {
        let mut block = String::from("Recent commit messages:");
        for msg in recent {
            let _ = write!(block, "\n{msg}");
        }
        sections.push(block);
    }

    let combined_diff = diffs.join("\n\n---\n\n");
    let bounded_diff = truncate_chars(&combined_diff, diff_budget);
    sections.push(format!("Diff:\n{bounded_diff}"));

    sections.join("\n\n")
}

async fn execute_generation(
    providers: &ProviderStore,
    calls: &CallStore,
    invocation: ModelInvocation,
) -> Result<String> {
    let recorder = start_recorder(calls, &invocation).await;
    let cancellation = CancellationToken::new();
    let _cancel_guard = CancelOnDrop(cancellation.clone());

    let stream = providers.stream_model(invocation, cancellation.clone(), Some(recorder.clone()));

    let outcome =
        tokio::time::timeout(COMMIT_MESSAGE_TIMEOUT, collect_stream(stream, &recorder)).await;
    match outcome {
        Ok(inner) => inner,
        Err(_elapsed) => {
            cancellation.cancel();
            recorder.cancelled().await;
            Err(Error::Timeout(format!(
                "Commit message generation timed out after {}ms",
                COMMIT_MESSAGE_TIMEOUT.as_millis()
            )))
        }
    }
}

async fn collect_stream(
    mut stream: crate::provider::ProviderStream,
    recorder: &CallRecorder,
) -> Result<String> {
    let mut text_buffer = String::new();
    let mut saw_done = false;

    while let Some(item) = stream.next().await {
        match item {
            Ok(event) => {
                recorder.event(&event).await;
                match event {
                    ModelEvent::TextDelta(delta) => text_buffer.push_str(&delta),
                    ModelEvent::Done(_) => {
                        saw_done = true;
                        break;
                    }
                    _ => {}
                }
            }
            Err(error) => {
                recorder.failed(&error).await;
                return Err(error);
            }
        }
    }

    let cleaned = clean_commit_message(&text_buffer);
    if cleaned.is_empty() {
        let err = Error::Provider("Commit message model returned an empty response".to_owned());
        if !saw_done {
            recorder.failed(&err).await;
        }
        return Err(err);
    }

    if !saw_done {
        recorder.completed(FinishReason::Stop).await;
    }
    Ok(cleaned)
}

fn clean_commit_message(raw: &str) -> String {
    let no_cr = raw.replace('\r', "");
    let trimmed = no_cr.trim();
    let stripped = if let Some(after_open) = trimmed.strip_prefix("```") {
        let body = after_open
            .find('\n')
            .map_or(after_open, |newline| &after_open[newline + 1..]);
        body.strip_suffix("```").map_or(body.trim(), str::trim)
    } else {
        trimmed
    };
    stripped.to_owned()
}

async fn start_recorder(calls: &CallStore, invocation: &ModelInvocation) -> CallRecorder {
    let request = &invocation.request;
    let request_url = provider_request_url(&request.model.model_id);
    let display_name = request
        .model
        .display_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&request_url.model)
        .to_owned();
    CallRecorder::start(
        calls.clone(),
        NewLlmCall {
            call_id: invocation.call_id.clone(),
            run_id: invocation.run_id.clone(),
            conversation_id: invocation.conversation_id.clone(),
            provider_call_index: 0,
            model_hash: request.model.model_id.clone(),
            provider_type: request_url.provider.clone(),
            provider_url: request_url.url.clone(),
            request_type: request_url.provider,
            request_url: request_url.url,
            model_id: request_url.model,
            display_name,
            reasoning_effort: request.model.reasoning.effort().map(str::to_owned),
            fast: false,
            message_count: request.history.len(),
            tool_count: 0,
            detailed: false,
        },
    )
    .await
}
