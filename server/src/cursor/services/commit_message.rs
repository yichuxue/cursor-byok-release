//! Generates Git commit messages locally for Cursor's SCM action.
mod input;

use input::CommitInput;
use std::{sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    extract::{Extension, State},
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use prost::Message;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{
    api::cursor::proxy::{self, CursorProxy},
    calls,
    cursor::{
        inference::InferenceService,
        protocol::{connect, proto::aiserver::v1 as ai},
    },
    model::{
        ContentPart, ModelInvocation, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage,
        PromptSpec, Role, SelectionReason,
    },
    provider::{FinishReason, ModelEvent, Provider},
    store::{CommitSettings, ModelBinding, Store},
    Error, Result,
};

pub(crate) const PATH: &str = "/aiserver.v1.AiService/WriteGitCommitMessage";
const GENERATION_TIMEOUT: Duration = Duration::from_secs(180);
const REPLY_RESERVE: Duration = Duration::from_millis(700);
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 256 * 1024;
const TIMED_OUT: &str = "commit message generation timed out";

#[derive(Clone)]
pub(crate) struct CommitService {
    store: Store,
    provider: Arc<dyn Provider>,
    upstream: CursorProxy,
}

impl CommitService {
    pub(crate) fn new(store: Store, provider: Arc<dyn Provider>, upstream: CursorProxy) -> Self {
        Self {
            store,
            provider,
            upstream,
        }
    }
}

pub(crate) async fn write_git_commit_message(
    State(service): State<CommitService>,
    Extension(inference): Extension<InferenceService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let started = Instant::now();
    let settings = service.store.commit_settings().await?;
    if settings.is_direct() {
        return proxy::forward(Extension(service.upstream.clone()), request).await;
    }
    let (parts, body) = request.into_parts();
    let budget = match parts.headers.get("connect-timeout-ms") {
        None => GENERATION_TIMEOUT,
        Some(header) => {
            let millis = header
                .to_str()
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(|| Error::Protocol("invalid connect-timeout-ms".into()))?;
            Duration::from_millis(millis)
                .saturating_sub(REPLY_RESERVE)
                .min(GENERATION_TIMEOUT)
        }
    };
    let deadline = started + budget;
    if deadline <= Instant::now() {
        return Err(Error::Provider(TIMED_OUT.into()));
    }
    let (provider, invocation) = tokio::time::timeout_at(deadline, async {
        let body = to_bytes(body, MAX_REQUEST_BYTES)
            .await
            .map_err(|_| Error::Protocol("invalid or oversized commit request".into()))?;
        let request: ai::WriteGitCommitMessageRequest =
            connect::decode_unary_limited(&body, MAX_REQUEST_BYTES)?;
        prepare_commit(&service, &settings, &request).await
    })
    .await
    .map_err(|_| Error::Provider(TIMED_OUT.into()))??;
    let commit_message = inference
        .auxiliary_call(CancellationToken::new(), |cancellation| async move {
            generate(provider, invocation, deadline, cancellation).await
        })
        .await?;
    let payload = ai::WriteGitCommitMessageResponse { commit_message }.encode_to_vec();
    let mut response = Response::new(Body::from(payload));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    Ok(response)
}

async fn generate(
    provider: Arc<dyn Provider>,
    invocation: ModelInvocation,
    deadline: Instant,
    cancellation: CancellationToken,
) -> Result<String> {
    let mut generated = String::new();
    calls::execute(
        provider.as_ref(),
        invocation,
        cancellation,
        Some(calls::Deadline {
            at: deadline,
            message: TIMED_OUT,
        }),
        |event| {
            match event {
                ModelEvent::TextDelta(delta) => {
                    if generated.len().saturating_add(delta.len()) > MAX_MESSAGE_BYTES {
                        return Err("generated commit message exceeds size limit");
                    }
                    generated.push_str(&delta);
                }
                ModelEvent::ToolCallStart { .. }
                | ModelEvent::ToolCallArgumentsDelta { .. }
                | ModelEvent::ToolCallEnd { .. } => {
                    return Err("commit message generation must not invoke tools");
                }
                ModelEvent::Done(reason) if reason != FinishReason::Stop => {
                    return Err("incomplete commit message");
                }
                ModelEvent::Done(_) if clean_generated_commit_message(&generated).is_empty() => {
                    return Err("generated commit message is empty");
                }
                _ => {}
            }
            Ok(())
        },
    )
    .await?;
    Ok(clean_generated_commit_message(&generated))
}

async fn prepare_commit(
    service: &CommitService,
    settings: &CommitSettings,
    request: &ai::WriteGitCommitMessageRequest,
) -> Result<(Arc<dyn Provider>, ModelInvocation)> {
    if request.diffs.iter().all(|diff| diff.trim().is_empty()) {
        return Err(Error::Protocol("diffs are required".into()));
    }
    let (binding, input) = bound_input(&service.store, settings, request).await?;
    tracing::debug!(
        included_diffs = input.included_diffs,
        total_diffs = input.total_diffs,
        diff_chars = input.diff_chars,
        previous_commits = input.previous_commits,
        has_context = input.has_context,
        truncated = input.truncated,
        "prepared Git commit message input"
    );
    let provider = service
        .provider
        .bind_model(binding)
        .unwrap_or_else(|| service.provider.clone());
    Ok((
        provider,
        build_invocation(settings, input.text, input.max_output_tokens),
    ))
}

async fn bound_input(
    store: &Store,
    settings: &CommitSettings,
    request: &ai::WriteGitCommitMessageRequest,
) -> Result<(ModelBinding, CommitInput)> {
    let model_id = settings.model_id.trim();
    let binding = store.model_binding(model_id).await?.ok_or_else(|| {
        Error::Provider(format!(
            "commit model {model_id} is not configured; select a configured model in the commit settings"
        ))
    })?;
    let input = CommitInput::prepare(
        request,
        settings,
        binding.config.context_window_tokens,
        binding.config.configured_output_limit()?,
    )?;
    Ok((binding, input))
}

fn build_invocation(
    settings: &CommitSettings,
    text: String,
    max_output_tokens: u64,
) -> ModelInvocation {
    let call_id = format!("commit-message-{}", uuid::Uuid::new_v4());
    ModelInvocation {
        call_id: call_id.clone(),
        run_id: call_id.clone(),
        conversation_id: call_id,
        provider_call_index: 0,
        selection_reason: Some(SelectionReason::CommitSetting),
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: settings.effective_prompt().to_owned(),
                tools: Vec::new(),
            },
            model: ModelSpec {
                max_output_tokens: Some(max_output_tokens),
                ..ModelSpec::new(settings.model_id.trim())
            },
            history: vec![ProjectedMessage {
                message_id: "commit-message".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text }]),
            }],
        },
    }
}

fn clean_generated_commit_message(value: &str) -> String {
    const PREFIXES: [&str; 3] = ["commit message:", "git commit message:", "message:"];
    let unfenced = strip_code_fence(value);
    let mut result = unfenced.as_str();
    while let Some(prefix) = PREFIXES.iter().find(|prefix| {
        result
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    }) {
        result = result[prefix.len()..].trim_start();
    }
    result.to_owned()
}

fn strip_code_fence(value: &str) -> String {
    let trimmed = value.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_owned();
    }
    let mut lines = trimmed.lines();
    if lines.next().is_none() {
        return trimmed.to_owned();
    }
    let mut body: Vec<&str> = lines.collect();
    if body
        .last()
        .is_some_and(|line| line.trim_start().starts_with("```"))
    {
        body.pop();
    }
    body.join("\n").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_model_id_is_direct() {
        assert!(CommitSettings::default().is_direct());
        assert!(!CommitSettings {
            model_id: "  ".into(),
            ..CommitSettings::default()
        }
        .is_direct());
        assert!(!CommitSettings {
            model_id: "abc".into(),
            ..CommitSettings::default()
        }
        .is_direct());
    }

    #[test]
    fn configured_commit_model_has_local_selection_evidence_only() {
        let settings = CommitSettings {
            model_id: "release-notes".into(),
            ..CommitSettings::default()
        };
        let request = ai::WriteGitCommitMessageRequest {
            diffs: vec!["diff".into()],
            ..Default::default()
        };
        let input = CommitInput::prepare(&request, &settings, None, Some(128)).unwrap();
        let invocation = build_invocation(&settings, input.text, input.max_output_tokens);
        assert_eq!(invocation.request.model.model_id, settings.model_id);
        assert_eq!(invocation.request.model.max_output_tokens, Some(128));
        assert_eq!(
            invocation.selection_reason,
            Some(SelectionReason::CommitSetting)
        );
        let serialized = serde_json::to_value(&invocation).unwrap();
        assert!(serialized.get("selection_reason").is_none());
    }

    #[test]
    fn cleaning_strips_fences_and_prefixes() {
        let raw = "```\nCommit message: fix: 修复登录超时问题\n```";
        assert_eq!(clean_generated_commit_message(raw), "fix: 修复登录超时问题");
    }

    #[test]
    fn cleaning_skips_repeated_labels_without_changing_the_utf8_body() {
        let prefixes = "gIt CoMmIt MeSsAgE:  MESSAGE:\n".repeat(512);
        let body = "修复🚀\n\nMessage: keep this";
        let raw = format!("```text\r\n{prefixes}{body}\r\n```");
        assert_eq!(clean_generated_commit_message(&raw), body);
    }

    #[test]
    fn cleaning_returns_empty_for_blank_output() {
        assert_eq!(clean_generated_commit_message("  \n "), "");
    }
}
