//! BYOK-model-backed web search execution for `/aiserver.v1.AiService/RunWebSearch`.
//!
//! Sends a single non-loop request to a configured BYOK model with
//! `NativeWebSearch::Enabled`, collects streamed text and `ModelEvent::Citation`
//! entries, and maps them into `RunWebSearchResponse` fields.

use std::collections::HashSet;
use std::time::Duration;

use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::{
    calls::{CallRecorder, CallStore, NewLlmCall, provider_request_url},
    model::{
        ContentPart, ModelInvocation, ModelLatency, ModelRequest, ModelSpec, NativeWebSearch,
        ProjectedContent, ProjectedMessage, PromptSpec, Reasoning, Role,
    },
    provider::ModelEvent,
    providers::ProviderStore,
    saturating,
};

use super::{SearchOutput, WebSearchDocument, extract_markdown_links};

const MODEL_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

const SEARCH_SYSTEM_PROMPT: &str = "\
You are a web search assistant. Search the web for the user's query using your web search capability and return a concise, factual summary with source URLs.";

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(crate) async fn run_byok_model_search(
    providers: &ProviderStore,
    calls: &CallStore,
    configured_model_id: Option<&str>,
    reasoning_effort: Option<&str>,
    turn_model_id: &str,
    search_term: &str,
    explanation: Option<&str>,
) -> std::result::Result<SearchOutput, String> {
    let model_id = resolve_model_id(providers, configured_model_id, turn_model_id)?;
    let catalog_model = providers
        .model(&model_id)
        .ok_or_else(|| format!("BYOK search model `{model_id}` is disabled or unavailable"))?;

    let mut prompt_text = format!("Search query: {search_term}");
    if let Some(reason) = explanation.map(str::trim).filter(|text| !text.is_empty()) {
        prompt_text.push_str("\nContext: ");
        prompt_text.push_str(reason);
    }

    let mut model = ModelSpec::new(&model_id);
    model.display_name = Some(catalog_model.display_name.clone());
    model.reasoning = reasoning_effort
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
        .map_or(Reasoning::Off, |effort| {
            Reasoning::Effort(effort.to_owned())
        });

    let invocation = ModelInvocation {
        call_id: format!("web-search-{}", uuid::Uuid::new_v4()),
        run_id: "web-search".to_owned(),
        conversation_id: "web-search".to_owned(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: SEARCH_SYSTEM_PROMPT.to_owned(),
                tools: Vec::new(),
                web_search: NativeWebSearch::Enabled,
            },
            model,
            history: vec![ProjectedMessage {
                message_id: "web-search-query".to_owned(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text { text: prompt_text }]),
            }],
        },
    };

    let recorder = start_recorder(calls, &invocation).await;
    let cancellation = CancellationToken::new();
    let _cancel_guard = CancelOnDrop(cancellation.clone());
    let stream = providers.stream_model(invocation, cancellation.clone(), Some(recorder.clone()));

    let outcome = tokio::time::timeout(
        MODEL_SEARCH_TIMEOUT,
        collect_search_stream(stream, &recorder),
    )
    .await;
    match outcome {
        Ok(inner) => inner,
        Err(_elapsed) => {
            cancellation.cancel();
            recorder.cancelled().await;
            Err("BYOK web search request timed out".to_owned())
        }
    }
}

fn resolve_model_id(
    providers: &ProviderStore,
    configured: Option<&str>,
    turn_model_id: &str,
) -> std::result::Result<String, String> {
    if let Some(id) = configured.map(str::trim).filter(|id| !id.is_empty()) {
        return Ok(id.to_owned());
    }
    let turn = turn_model_id.trim();
    if !turn.is_empty() && providers.model(turn).is_some() {
        return Ok(turn.to_owned());
    }
    Err("no BYOK search model selected and the current turn model is not a BYOK model".to_owned())
}

async fn start_recorder(store: &CallStore, invocation: &ModelInvocation) -> CallRecorder {
    let request = &invocation.request;
    let request_url = provider_request_url(&request.model.model_id);
    let display_name = request
        .model
        .display_name
        .clone()
        .unwrap_or_else(|| request_url.model.clone());
    CallRecorder::start(
        store.clone(),
        NewLlmCall {
            call_id: invocation.call_id.clone(),
            run_id: invocation.run_id.clone(),
            conversation_id: invocation.conversation_id.clone(),
            provider_call_index: saturating::i64_from_u64(invocation.provider_call_index),
            model_hash: request.model.model_id.clone(),
            provider_type: request_url.provider.clone(),
            provider_url: request_url.url.clone(),
            request_type: request_url.provider,
            request_url: request_url.url,
            model_id: request_url.model,
            display_name,
            reasoning_effort: request.model.reasoning.effort().map(str::to_owned),
            fast: request.model.latency == ModelLatency::Fast,
            message_count: request.history.len(),
            tool_count: 0,
            detailed: false,
        },
    )
    .await
}

async fn collect_search_stream(
    mut stream: crate::provider::ProviderStream,
    recorder: &CallRecorder,
) -> std::result::Result<SearchOutput, String> {
    let mut answer = String::new();
    let mut documents = Vec::new();
    let mut seen_urls = HashSet::new();
    let mut saw_done = false;

    while let Some(next) = stream.next().await {
        match next {
            Ok(event) => {
                recorder.event(&event).await;
                match event {
                    ModelEvent::TextDelta(delta) => answer.push_str(&delta),
                    ModelEvent::Citation { url, title, text } => {
                        if seen_urls.insert(url.clone()) {
                            documents.push(WebSearchDocument {
                                title: if title.trim().is_empty() {
                                    url.clone()
                                } else {
                                    title
                                },
                                url,
                                text,
                            });
                        }
                    }
                    ModelEvent::Done(_) => saw_done = true,
                    _ => {}
                }
            }
            Err(error) => {
                recorder.failed(&error).await;
                return Err(error.to_string());
            }
        }
    }

    if !saw_done && answer.trim().is_empty() && documents.is_empty() {
        let error = crate::Error::Provider("BYOK web search stream ended without Done".into());
        recorder.failed(&error).await;
        return Err(error.to_string());
    }

    if documents.is_empty() {
        documents = extract_markdown_links(&answer);
    }

    let trimmed_answer = answer.trim().to_owned();
    if trimmed_answer.is_empty() && documents.is_empty() {
        return Err("BYOK web search model returned no content".to_owned());
    }

    Ok(SearchOutput {
        answer: (!trimmed_answer.is_empty()).then_some(trimmed_answer),
        documents,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CallStore, ModelEvent, ModelInvocation, ModelRequest, ModelSpec, NativeWebSearch,
        PromptSpec, SearchOutput, collect_search_stream, start_recorder,
    };
    use crate::calls::{CallStatus, LlmCallSummary};
    use crate::{Error, Result, provider::FinishReason};

    type Run = (std::result::Result<SearchOutput, String>, LlmCallSummary);
    async fn run(events: Vec<Result<ModelEvent>>) -> Run {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = CallStore::at(dir.path().join("calls.db"));
        let inv = ModelInvocation {
            call_id: "c".into(),
            run_id: "r".into(),
            conversation_id: "c".into(),
            provider_call_index: 0,
            request: ModelRequest {
                prompt: PromptSpec {
                    instructions: String::new(),
                    tools: Vec::new(),
                    web_search: NativeWebSearch::Enabled,
                },
                model: ModelSpec::new("custom:p/m"),
                history: Vec::new(),
            },
        };
        let rec = start_recorder(&store, &inv).await;
        let out = collect_search_stream(Box::pin(futures_util::stream::iter(events)), &rec).await;
        (out, store.llm_call("c").await.expect("query").expect("row"))
    }

    #[tokio::test]
    async fn collect_search_stream_handles_citations_fallback_empty_and_errors() {
        let delta = |s: &str| Ok(ModelEvent::TextDelta(s.into()));
        let done = || Ok(ModelEvent::Done(FinishReason::Stop));
        let cite = |url: &str, title: &str, text: &str| {
            let (url, title, text) = (url.into(), title.into(), text.into());
            Ok(ModelEvent::Citation { url, title, text })
        };
        let (primary_res, primary_call) = run(vec![
            delta(" See [X](https://x.test) "),
            cite("https://a.test", "   ", "first"),
            cite("https://a.test", "Dup", "second"),
            cite("https://b.test", "Named", ""),
            done(),
        ])
        .await;
        let primary = primary_res.expect("primary");
        assert_eq!(primary.answer.as_deref(), Some("See [X](https://x.test)"));
        assert_eq!(primary.documents.len(), 2);
        assert_eq!(primary.documents[0].title, "https://a.test");
        assert_eq!(primary.documents[0].text, "first");
        assert_eq!(primary.documents[1].title, "Named");
        assert_eq!(primary_call.status, CallStatus::Completed);

        let (md_res, _) = run(vec![
            Ok(ModelEvent::ThinkingDelta("plan".into())),
            delta(" [Docs](https://docs.rs) "),
            delta("[ ](https://a.test) [Dup](https://docs.rs) [Bad](ftp://x)"),
            done(),
        ])
        .await;
        let links = md_res.expect("fallback").documents;
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].url, "https://docs.rs");
        assert_eq!(links[0].title, "Docs");
        assert_eq!(links[1].title, "https://a.test");

        let (no_done, no_done_call) = run(vec![delta("  ")]).await;
        assert!(no_done.err().expect("err").contains("ended without Done"));
        assert_eq!(no_done_call.status, CallStatus::Error);
        let (empty, empty_call) = run(vec![delta(" \n "), done()]).await;
        assert!(empty.err().expect("err").contains("returned no content"));
        assert_eq!(empty_call.status, CallStatus::Completed);
        assert_eq!(empty_call.error_message, None);
        let (mid, mid_call) = run(vec![
            delta("partial"),
            cite("https://a.test", "A", ""),
            Err(Error::Provider("upstream reset".into())),
        ])
        .await;
        assert_eq!(mid.err().expect("err"), "upstream reset");
        assert_eq!(mid_call.status, CallStatus::Error);
        assert_eq!(mid_call.error_message.as_deref(), Some("upstream reset"));
    }
}
