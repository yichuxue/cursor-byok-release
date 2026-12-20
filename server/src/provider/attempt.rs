//! Sends one Provider HTTP attempt without applying retry policy.

#[cfg(test)]
mod interrupted;
mod sse;

use async_stream::try_stream;
use bytes::Bytes;
use eventsource_stream::Event;
use futures_util::Stream;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    calls::usage::StreamUsage,
    model::{ProviderType, Usage},
    Error, Result,
};

use super::CallRecorder;
pub(crate) use sse::NativeSse;

const RESPONSE_LIMIT: usize = 16 * 1024 * 1024;

pub(super) fn response_events(
    mut response: reqwest::Response,
    recorder: Option<&CallRecorder>,
) -> impl Stream<Item = Result<Event>> + '_ {
    try_stream! {
        let mut events = NativeSse::default();
        loop {
            let chunk = response.chunk().await?;
            if let (Some(recorder), Some(bytes)) = (recorder, chunk.as_ref()) {
                recorder.response_chunk(bytes).await?;
            }
            let mut bytes = chunk.as_deref().unwrap_or_default();
            while let Some(event) = events.next(&mut bytes, chunk.is_none()).await? {
                yield event;
            }
            if chunk.is_none() {
                break;
            }
        }
    }
}

pub(crate) fn response_media_type(response: &reqwest::Response) -> Option<&str> {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)?
        .to_str()
        .ok()?
        .split(';')
        .next()
        .map(str::trim)
}

pub(crate) fn is_json_response(response: &reqwest::Response) -> bool {
    response_media_type(response)
        .and_then(|media| media.split_once('/'))
        .is_some_and(|(kind, subtype)| {
            kind.eq_ignore_ascii_case("application")
                && (subtype.eq_ignore_ascii_case("json")
                    || subtype.rsplit_once('+').is_some_and(|(name, suffix)| {
                        !name.is_empty()
                            && !name.contains('/')
                            && suffix.eq_ignore_ascii_case("json")
                    }))
        })
}

pub(crate) fn reported_usage(protocol: ProviderType, value: &Value) -> Option<Usage> {
    let usage = match protocol {
        ProviderType::OpenAiChat => value.get("usage"),
        ProviderType::OpenAiResponses => value
            .pointer("/response/usage")
            .or_else(|| value.get("usage")),
        ProviderType::Anthropic => value
            .pointer("/message/usage")
            .or_else(|| value.get("usage")),
        ProviderType::Gemini => value.get("usageMetadata"),
    }?;
    usage
        .is_object()
        .then(|| super::native_usage(protocol, usage))
}

pub(crate) async fn observe_error_value(recorder: &CallRecorder, value: &Value) -> Result<()> {
    let protocol = recorder.request_type();
    if let Some(report) = reported_usage(protocol, value) {
        StreamUsage::default()
            .observe(Some(recorder), protocol, report)
            .await?;
    }
    Ok(())
}

pub(crate) async fn observe_error_usage(recorder: &CallRecorder, body: &[u8]) -> Result<()> {
    if body.is_empty() {
        return Ok(());
    }
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        return observe_error_value(recorder, &value).await;
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct ErrorSseUsage {
    events: NativeSse,
    usage: StreamUsage,
    ended: bool,
}

impl ErrorSseUsage {
    pub(crate) async fn observe(
        &mut self,
        recorder: &CallRecorder,
        chunk: Option<&[u8]>,
    ) -> Result<()> {
        if self.update(recorder.request_type(), chunk).await?.is_some() {
            recorder.usage_snapshot(self.usage).await?;
        }
        Ok(())
    }

    async fn update(
        &mut self,
        protocol: ProviderType,
        chunk: Option<&[u8]>,
    ) -> Result<Option<Usage>> {
        if self.ended {
            return Ok(None);
        }
        let before = self.usage.snapshot();
        let mut bytes = chunk.unwrap_or_default();
        loop {
            let event = match self.events.next(&mut bytes, chunk.is_none()).await {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(_) => {
                    self.ended = true;
                    self.events = NativeSse::default();
                    break;
                }
            };
            if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                if let Some(report) = reported_usage(protocol, &value) {
                    if protocol == ProviderType::Gemini {
                        let candidates = value
                            .pointer("/usageMetadata/candidatesTokenCount")
                            .and_then(Value::as_u64);
                        self.usage.observe_gemini(None, report, candidates).await?;
                    } else {
                        self.usage.observe(None, protocol, report).await?;
                    }
                }
            }
        }
        self.ended |= chunk.is_none();
        let after = self.usage.snapshot();
        Ok(after.filter(|_| after != before))
    }
}

pub(crate) async fn bounded_response(
    mut response: reqwest::Response,
    recorder: Option<&CallRecorder>,
) -> Result<Bytes> {
    let status = response.status();
    let oversized = || Error::Provider(format!("native upstream {status} response exceeds 16 MiB"));
    if response
        .content_length()
        .is_some_and(|length| length > RESPONSE_LIMIT as u64)
    {
        return Err(oversized());
    }
    let error_recorder = recorder.filter(|_| !status.is_success());
    let mut events = response_media_type(&response)
        .is_some_and(|media| media.eq_ignore_ascii_case("text/event-stream"))
        .then(ErrorSseUsage::default);
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.is_empty() {
            continue;
        }
        let remaining = RESPONSE_LIMIT - body.len();
        if let Some(recorder) = error_recorder {
            recorder.response_size(chunk.len()).await?;
            if let Some(events) = &mut events {
                let bounded = &chunk[..chunk.len().min(remaining)];
                events.observe(recorder, Some(bounded)).await?;
            }
        }
        if chunk.len() > remaining {
            return Err(oversized());
        }
        body.extend_from_slice(&chunk);
    }
    if let Some(recorder) = error_recorder {
        match &mut events {
            Some(events) => events.observe(recorder, None).await?,
            None => observe_error_usage(recorder, &body).await?,
        }
    }
    Ok(Bytes::from(body))
}

#[derive(Debug)]
pub(crate) enum Attempt {
    Response(reqwest::Response),
    Cancelled,
}

fn safe_provider_error_code(body: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<Value>(body).ok()?;
    let candidate = |raw: Option<&Value>| -> Option<String> {
        match raw? {
            Value::String(text) => {
                let trimmed = text.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    };
    let code = candidate(value.pointer("/error/code")).or_else(|| candidate(value.get("code")))?;
    let safe = !code.is_empty()
        && code.len() <= 32
        && !code.to_ascii_lowercase().starts_with("sk-")
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
    safe.then_some(code)
}

pub(crate) async fn send_once<F>(
    label: &str,
    expected_stream: bool,
    build: F,
    cancellation: &CancellationToken,
    recorder: Option<&CallRecorder>,
) -> Result<Attempt>
where
    F: FnOnce() -> reqwest::RequestBuilder,
{
    let response = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Ok(Attempt::Cancelled),
        response = CallRecorder::send_request(build(), recorder) => response,
    }?;
    let status = response.status();
    let redacted = recorder.is_some_and(CallRecorder::redacts_provider_errors);
    let mut error = if status.is_success() {
        if expected_stream && is_json_response(&response) {
            Error::Provider(format!("{label} returned JSON instead of SSE"))
        } else if response_media_type(&response)
            .is_some_and(|media| media.eq_ignore_ascii_case("application/problem+json"))
        {
            Error::Provider(format!("{label} returned application/problem+json"))
        } else {
            return Ok(Attempt::Response(response));
        }
    } else if redacted {
        match response.error_for_status_ref() {
            Err(error) => Error::from(error),
            Ok(_) => Error::Provider("model request was not accepted".into()),
        }
    } else {
        Error::Provider(format!("{label} {status}"))
    };
    let bytes = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Ok(Attempt::Cancelled),
        bytes = bounded_response(response, recorder) => bytes,
    }?;
    if !status.is_success() {
        let code = (!redacted)
            .then(|| safe_provider_error_code(&bytes))
            .flatten();
        tracing::warn!(
            provider = label,
            status = status.as_u16(),
            code = code.as_deref().unwrap_or(""),
            "provider returned error status"
        );
        if let Some(code) = code {
            error = Error::Provider(format!("{label} {status} (code {code})"));
        }
    }
    if let Some(recorder) = recorder.filter(|_| status.is_success() && !bytes.is_empty()) {
        recorder.response_size(bytes.len()).await?;
        observe_error_usage(recorder, &bytes).await?;
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn server(response: &'static [u8]) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await;
            socket.write_all(response).await.unwrap();
        });
        format!("http://{address}")
    }

    async fn request(url: &str, expected_stream: bool) -> Result<Attempt> {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        send_once(
            "test",
            expected_stream,
            || client.get(url),
            &CancellationToken::new(),
            None,
        )
        .await
    }

    #[test]
    fn only_explicit_json_media_types_change_stream_handling() {
        for (media, json) in [
            ("application/json", true),
            ("Application/JSON ; charset=utf-8", true),
            ("application/problem+json", true),
            ("application/vnd.example+JSON;version=2", true),
            ("application/+json", false),
            ("application/json-seq", false),
            ("application/x-ndjson", false),
            ("text/plain+json", false),
            ("text/event-stream; charset=utf-8", false),
            ("unknown/json", false),
        ] {
            let response = axum::http::Response::builder()
                .header(reqwest::header::CONTENT_TYPE, media)
                .body("")
                .unwrap();
            assert_eq!(is_json_response(&response.into()), json, "{media}");
        }
    }

    #[tokio::test]
    async fn json_success_is_only_valid_when_the_request_expects_json() {
        let json =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
        let url = server(json).await;
        let Attempt::Response(response) = request(&url, false).await.unwrap() else {
            panic!("expected JSON response");
        };
        assert_eq!(response.text().await.unwrap(), "{}");

        let url = server(json).await;
        let error = request(&url, true).await.unwrap_err();
        assert!(
            matches!(error, Error::Provider(message) if message == "test returned JSON instead of SSE")
        );
    }

    #[tokio::test]
    async fn problem_json_is_an_error_even_for_a_nonstreaming_request() {
        let url = server(b"HTTP/1.1 200 OK\r\nContent-Type: Application/Problem+JSON; charset=utf-8\r\nConnection: close\r\n\r\n{\"detail\":\"private\"}").await;
        let error = request(&url, false).await.unwrap_err();
        assert!(
            matches!(error, Error::Provider(message) if message == "test returned application/problem+json")
        );
    }

    #[tokio::test]
    async fn unexpected_json_respects_the_response_limit_before_reading() {
        let url = server(b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.test+json\r\nContent-Length: 16777217\r\n\r\n").await;
        let error = request(&url, true).await.unwrap_err();
        assert!(matches!(error, Error::Provider(message) if message.contains("exceeds 16 MiB")));
    }

    #[tokio::test]
    async fn non_success_status_is_one_failed_attempt() {
        let url =
            server(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\ndown").await;
        let error = request(&url, true).await.unwrap_err();
        assert!(
            matches!(error, Error::Provider(message) if message.contains("503") && !message.contains("down"))
        );
    }

    #[tokio::test]
    async fn non_success_json_preserves_safe_error_code_without_leaking_message() {
        let body = br#"{"error":{"code":"1302","message":"secret detail sk-live-123"}}"#;
        let response = format!(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            std::str::from_utf8(body).unwrap()
        );
        let url = server(Box::leak(response.into_bytes().into_boxed_slice())).await;
        let error = request(&url, true).await.unwrap_err();
        assert!(matches!(error, Error::Provider(ref message)
                if message == "test 429 Too Many Requests (code 1302)"
                && !message.contains("secret")));
        assert_eq!(
            safe_provider_error_code(br#"{"code":1313}"#).as_deref(),
            Some("1313")
        );
        assert_eq!(
            safe_provider_error_code(br#"{"error":{"code":"rate_limit_exceeded"}}"#).as_deref(),
            Some("rate_limit_exceeded")
        );
        assert_eq!(
            safe_provider_error_code(br#"{"error":{"code":"sk-secret"}}"#),
            None
        );
        assert_eq!(
            safe_provider_error_code(br#"{"error":{"code":"has spaces"}}"#),
            None
        );
    }

    #[test]
    fn safe_provider_error_code_falls_back_past_null_nested_code() {
        assert_eq!(
            safe_provider_error_code(br#"{"error":{"code":null},"code":1302}"#).as_deref(),
            Some("1302")
        );
        assert_eq!(
            safe_provider_error_code(br#"{"error":{"code":""},"code":"1302"}"#).as_deref(),
            Some("1302")
        );
        assert_eq!(
            safe_provider_error_code(br#"{"error":{"code":"sk-secret"},"code":1302}"#),
            None
        );
    }

    #[tokio::test]
    async fn response_body_transport_failure_is_one_failed_attempt() {
        let url =
            server(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\n\r\nshort").await;
        let error = request(&url, true).await.unwrap_err();
        assert!(matches!(error, Error::Http(_)));
    }

    #[tokio::test]
    async fn request_transport_failure_is_one_failed_attempt() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let url = format!("http://{address}");
        let error = request(&url, true).await.unwrap_err();
        assert!(matches!(error, Error::Http(_)));
    }
}
