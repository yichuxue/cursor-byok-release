//! Forwards matching HTTP protocols without projecting provider messages.
use std::time::Duration;

use async_stream::try_stream;
use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    response::Response,
};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    calls::external::{self, NativeOutcome},
    model::ModelConfig,
    network::NetworkClients,
    provider::{
        bounded_response, custom_headers, is_failure_event, is_json_response, reported_usage,
        response_media_type, CallRecorder, CallScope, FinishReason, NativeSse,
    },
    store::{ModelBinding, Store},
    Error, Result,
};

use super::protocol::Protocol;

enum NativeFrame<'frame> {
    Json,
    Problem,
    Event(&'frame str),
}

async fn observe_events(
    events: &mut NativeSse,
    chunk: Option<&[u8]>,
    protocol: Protocol,
    recorder: &CallRecorder,
    outcome: &mut NativeOutcome,
) -> Result<()> {
    let mut bytes = chunk.unwrap_or_default();
    while !recorder.is_finished() {
        let Some(event) = events.next(&mut bytes, chunk.is_none()).await? else {
            break;
        };
        if matches!(protocol, Protocol::Chat)
            && event.data == "[DONE]"
            && matches!(event.event.as_str(), "" | "message")
        {
            outcome.complete(recorder).await?;
        } else {
            observe_json(
                protocol,
                recorder,
                outcome,
                NativeFrame::Event(&event.event),
                event.data.as_bytes(),
            )
            .await?;
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct NativeForwarder {
    store: Store,
    clients: NetworkClients,
    request_timeout: Duration,
    stream_idle_timeout: Duration,
}

impl NativeForwarder {
    pub fn new(
        store: Store,
        clients: NetworkClients,
        request_timeout: Duration,
        stream_idle_timeout: Duration,
    ) -> Self {
        Self {
            store,
            clients,
            request_timeout,
            stream_idle_timeout,
        }
    }

    pub(super) async fn forward(
        &self,
        protocol: Protocol,
        incoming_headers: &HeaderMap,
        mut body: Value,
        binding: &ModelBinding,
        shutdown: CancellationToken,
    ) -> Result<Response> {
        let model = &binding.config;
        let request_url = model.request_url()?;
        body["model"] = Value::String(model.model_id.clone());
        let (new_call, parameters) = external::native(model, &request_url, &body);
        let call_id = new_call.call_id.clone();
        let guard = CallScope::default();
        let (recorder, api_key) = guard
            .start_model(&self.store, new_call, binding, &shutdown)
            .await?;
        let recorder = recorder.with_parameters(parameters);
        let send = async {
            let headers = upstream_headers(protocol, incoming_headers, model, &api_key, &call_id)?;
            let client = self.clients.provider_client(self.request_timeout).await?;
            let request = client.post(&request_url).headers(headers).json(&body);
            CallRecorder::send_request(request, Some(&recorder)).await
        };
        let result = tokio::select! {
            biased;
            _ = shutdown.cancelled() => Err(Error::Cancelled),
            error = recorder.revocation() => Err(error),
            result = send => result,
        };
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                recorder.failed(&error).await?;
                return Err(error);
            }
        };
        let status = response.status();
        let headers = response.headers().clone();
        if body["stream"] != true || !status.is_success() || is_json_response(&response) {
            let frame = if response_media_type(&response)
                .is_some_and(|media| media.eq_ignore_ascii_case("application/problem+json"))
            {
                NativeFrame::Problem
            } else {
                NativeFrame::Json
            };
            let bytes = match tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    recorder.cancelled().await?;
                    return Err(Error::Cancelled);
                }
                error = recorder.revocation() => Err(error),
                result = bounded_response(response, Some(&recorder)) => result,
            } {
                Ok(bytes) => bytes,
                Err(error) => {
                    recorder.failed(&error).await?;
                    return Err(error);
                }
            };
            if status.is_success() {
                observe_json(
                    protocol,
                    &recorder,
                    &mut NativeOutcome::default(),
                    frame,
                    &bytes,
                )
                .await?;
                NativeOutcome::eof(&recorder).await?;
            } else {
                recorder
                    .failed(&Error::Provider(format!("upstream returned {status}")))
                    .await?;
            }
            return Ok(build_response(status, &headers, Body::from(bytes)));
        }

        let request_timeout = self.request_timeout;
        let idle_timeout = self.stream_idle_timeout;
        let output = try_stream! {
            let scope = guard;
            let mut outcome = NativeOutcome::default();
            let mut upstream = response.bytes_stream();
            let mut events = NativeSse::default();
            enum StreamStep {
                Shutdown,
                Revoked(Error),
                Next(
                    std::result::Result<
                        Option<std::result::Result<Bytes, reqwest::Error>>,
                        tokio::time::error::Elapsed,
                    >,
                ),
            }
            while !recorder.is_finished() {
                let next = match tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => StreamStep::Shutdown,
                    error = recorder.revocation() => StreamStep::Revoked(error),
                    result = tokio::time::timeout(idle_timeout, upstream.next()) => StreamStep::Next(result),
                } {
                    StreamStep::Shutdown => {
                        recorder.cancelled().await?;
                        return;
                    }
                    StreamStep::Revoked(error) => {
                        let _ = recorder.failed(&error).await;
                        if !matches!(error, Error::Cancelled) {
                            Err::<(), Error>(error)?;
                        }
                        return;
                    }
                    StreamStep::Next(result) => result,
                };
                let chunk = match next {
                    Ok(Some(Ok(chunk))) => Some(chunk),
                    Ok(None) => None,
                    Ok(Some(Err(error))) if error.is_timeout() => {
                        fail_timeout(&scope, "request", request_timeout).await?
                    }
                    Ok(Some(Err(error))) => {
                        let error = Error::Http(error.without_url());
                        recorder.failed(&error).await?;
                        Err::<Option<Bytes>, Error>(error)?
                    }
                    Err(_) => fail_timeout(&scope, "stream idle", idle_timeout).await?,
                };
                if let Some(bytes) = &chunk {
                    if bytes.is_empty() { continue; }
                    recorder.response_chunk(bytes).await?;
                }
                if let Err(error) = observe_events(&mut events, chunk.as_deref(), protocol, &recorder, &mut outcome).await {
                    let _ = recorder.failed(&error).await;
                    Err::<(), Error>(error)?;
                }
                let Some(chunk) = chunk else { break };
                yield chunk;
            }
            NativeOutcome::eof(&recorder).await?;
        };
        let output = output.map(|result: Result<Bytes>| result);
        Ok(build_response(status, &headers, Body::from_stream(output)))
    }
}

async fn fail_timeout(
    scope: &CallScope,
    boundary: &str,
    timeout: Duration,
) -> Result<Option<Bytes>> {
    let error = Error::Provider(format!(
        "native upstream {boundary} timeout after {} ms",
        timeout.as_millis()
    ));
    scope.fail("timeout", &error.to_string()).await?;
    Err(error)
}

fn upstream_headers(
    protocol: Protocol,
    incoming_headers: &HeaderMap,
    model: &ModelConfig,
    api_key: &str,
    call_id: &str,
) -> Result<HeaderMap> {
    let mut upstream_headers = HeaderMap::new();
    for (name, value) in incoming_headers {
        if !crate::model::is_sensitive_header(name.as_str())
            && !matches!(
                name.as_str(),
                "host"
                    | "content-length"
                    | "content-type"
                    | "connection"
                    | "transfer-encoding"
                    | "accept-encoding"
                    | "proxy-authenticate"
                    | "te"
                    | "trailer"
                    | "upgrade"
            )
        {
            upstream_headers.append(name, value.clone());
        }
    }
    if model.custom_headers_enabled {
        upstream_headers.extend(custom_headers(&model.custom_headers, call_id)?);
    }
    let (name, value) = match protocol {
        Protocol::Messages => {
            if !upstream_headers.contains_key("anthropic-version") {
                upstream_headers.insert(
                    "anthropic-version",
                    header::HeaderValue::from_static("2023-06-01"),
                );
            }
            (
                header::HeaderName::from_static("x-api-key"),
                header::HeaderValue::from_str(api_key),
            )
        }
        Protocol::Chat | Protocol::Responses => (
            header::AUTHORIZATION,
            header::HeaderValue::from_str(&format!("Bearer {api_key}")),
        ),
    };
    let mut value = value.map_err(|_| Error::CredentialsUnavailable)?;
    value.set_sensitive(true);
    upstream_headers.insert(name, value);
    Ok(upstream_headers)
}

fn build_response(status: StatusCode, headers: &HeaderMap, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    for (name, value) in headers {
        if !matches!(
            name.as_str(),
            "content-length" | "content-encoding" | "transfer-encoding" | "connection"
        ) {
            response.headers_mut().append(name, value.clone());
        }
    }
    response
}

async fn observe_json(
    protocol: Protocol,
    recorder: &CallRecorder,
    outcome: &mut NativeOutcome,
    frame: NativeFrame<'_>,
    bytes: &[u8],
) -> Result<()> {
    let event = match frame {
        NativeFrame::Event(name) => Some(name),
        NativeFrame::Json | NativeFrame::Problem => None,
    };
    let value = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
    if let Some(usage) = reported_usage(protocol.provider_type(), &value) {
        outcome
            .usage(recorder, protocol.provider_type(), usage)
            .await?;
    }
    let failure = if !value.is_object() {
        Some("invalid native upstream JSON")
    } else if matches!(frame, NativeFrame::Problem) || is_failure_event(event, &value) {
        Some("native upstream returned an error")
    } else {
        None
    };
    if let Some(message) = failure {
        if event.is_none() {
            recorder.response_size(bytes.len()).await?;
        }
        return NativeOutcome::fail(recorder, message).await;
    }
    let rejected = outcome
        .rejection
        .observe(protocol.provider_type(), event, &value);
    let terminal =
        observe_finish(protocol, outcome, event, &value) || (rejected && event.is_none());
    let accepted = !rejected && (event.is_some() || terminal);
    if event.is_none() {
        if accepted {
            recorder.response_chunk(bytes).await?;
        } else {
            recorder.response_size(bytes.len()).await?;
        }
    }
    if accepted {
        recorder.observe_response_model(&value).await;
        outcome
            .text(recorder, text::first(protocol, event, &value))
            .await?;
    }
    if terminal {
        outcome.complete(recorder).await?;
    }
    Ok(())
}

fn observe_finish(
    protocol: Protocol,
    outcome: &mut NativeOutcome,
    event: Option<&str>,
    value: &Value,
) -> bool {
    let kind = value["type"].as_str().or(event);
    match protocol {
        Protocol::Chat => {
            let Some(choices) = value["choices"].as_array() else {
                return false;
            };
            let mut terminal = event.is_none() && !choices.is_empty();
            for choice in choices {
                let reason = choice["finish_reason"].as_str();
                terminal &= reason.is_some_and(|reason| !reason.is_empty());
                let has_tool = ["delta", "message"].into_iter().any(|field| {
                    let message = &choice[field];
                    message["tool_calls"]
                        .as_array()
                        .is_some_and(|tools| !tools.is_empty())
                        || message["function_call"].is_object()
                });
                observe_reason(outcome, reason, has_tool);
            }
            terminal
        }
        Protocol::Messages => {
            let reason = value["delta"]["stop_reason"]
                .as_str()
                .or_else(|| value["stop_reason"].as_str());
            let has_tool = value["content_block"]["type"] == "tool_use"
                || value["content"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["type"] == "tool_use"));
            observe_reason(outcome, reason, has_tool);
            if event.is_some() {
                kind == Some("message_stop")
            } else {
                reason.is_some_and(|reason| !reason.is_empty())
            }
        }
        Protocol::Responses => {
            let response = value.get("response").unwrap_or(value);
            let status = response["status"]
                .as_str()
                .or_else(|| value["status"].as_str());
            let incomplete =
                kind == Some("response.incomplete") || event == Some("response.incomplete");
            if incomplete || status == Some("incomplete") {
                outcome.finish = Some(FinishReason::Length);
            } else {
                let has_tool = value["item"]["type"] == "function_call"
                    || response["output"].as_array().is_some_and(|items| {
                        items.iter().any(|item| item["type"] == "function_call")
                    });
                observe_reason(
                    outcome,
                    response["incomplete_details"]["reason"].as_str(),
                    has_tool,
                );
            }
            if event.is_some() {
                incomplete || kind == Some("response.completed")
            } else {
                matches!(status, Some("completed" | "incomplete"))
            }
        }
    }
}

fn observe_reason(outcome: &mut NativeOutcome, reason: Option<&str>, has_tool: bool) {
    if matches!(
        reason,
        Some("length" | "max_tokens" | "max_output_tokens" | "model_context_window_exceeded")
    ) {
        outcome.finish = Some(FinishReason::Length);
    } else if outcome.finish.is_none()
        && (has_tool || matches!(reason, Some("tool_calls" | "tool_use" | "function_call")))
    {
        outcome.finish = Some(FinishReason::ToolUse);
    }
}

mod text;
#[cfg(test)]
mod timeout;
