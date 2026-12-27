//! Probe which protocols a custom provider's Base URL answers.
//!
//! A probe has the shape Magpie's does (`internal/provider/test.go`, `probe`
//! and `streamAnswer`): the smallest request the gateway would send, streamed,
//! read only up to the model's first word. A detection is then answered at the
//! first token instead of at the end of a whole non-streamed completion, which
//! is what made the button feel slow. Each protocol is asked with a model made
//! for it (`detectModel` upstream), a host that can't be connected to is said
//! so once per run (`withUnreached`), and a model no chat-shaped probe can read
//! (embedding, rerank, image, speech) is given its reason without a request.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::Value;
use url::Url;

use crate::{
    Error, Result,
    calls::{CallRecorder, is_sensitive_header},
    provider::{FinishReason, ModelEvent},
};

use super::{
    adapters::{ProtocolKind, system_one},
    client::{auth_headers, resolve_endpoint},
};

/// How long one probe waits for the model's first word.
const DETECT_TIMEOUT: Duration = Duration::from_secs(12);
/// The most models one "each picked model" detection asks (Magpie's `DetectMax`).
const DETECT_MAX_MODELS: usize = 30;
/// How many of them are asked at a time (Magpie's `DetectWide`).
const DETECT_WIDE: usize = 8;
const MAX_PROBE_BODY_BYTES: usize = 8 * 1024;
/// A stream that says this much without a word still answered.
const MAX_PROBE_STREAM_BYTES: usize = 1024 * 1024;

/// What one protocol answered at the URL it was asked at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detection {
    pub protocol: ProtocolKind,
    pub ok: bool,
    pub status: Option<u32>,
    pub error: String,
    /// Time to the answer: the model's first word, not the end of its reply.
    pub ms: u32,
    pub base: String,
    pub model: String,
    /// Recorded call log id (`model-test-...`) when the probe was persisted to `CallStore`.
    pub call_id: Option<String>,
}

/// Per-model detections used by "each picked model".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelDetection {
    pub model: String,
    pub results: Vec<Detection>,
}

const PROTOCOLS: [ProtocolKind; 4] = [
    ProtocolKind::OpenAiChat,
    ProtocolKind::OpenAiResponses,
    ProtocolKind::Anthropic,
    ProtocolKind::Gemini,
];

/// The Base URL as `protocol` stores it: Anthropic's root, `/v1` for chat,
/// Responses, and System One (preserving an explicit `/decisions` endpoint).
pub(super) fn detect_base(base: &str, protocol: ProtocolKind) -> Result<String> {
    let mut url = base.trim().trim_end_matches('/').to_owned();
    if protocol == ProtocolKind::SystemOne && url.ends_with("/decisions") {
        let _parsed = Url::parse(&url)
            .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
        return Ok(url);
    }
    for suffix in [
        "/chat/completions",
        "/responses",
        "/v1/messages",
        "/messages",
        "/systemone",
        "/decisions",
    ] {
        if let Some(stripped) = url.strip_suffix(suffix) {
            let trimmed = stripped.trim_end_matches('/').to_owned();
            url = trimmed;
        }
    }
    match protocol {
        ProtocolKind::Anthropic => {
            let stripped = url.strip_suffix("/v1").map(str::to_owned);
            Ok(stripped.unwrap_or(url))
        }
        ProtocolKind::Gemini => {
            let models_url = super::client::resolve_models_url(&url, protocol)?;
            Ok(models_url
                .strip_suffix("/models")
                .unwrap_or(&models_url)
                .to_owned())
        }
        ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses | ProtocolKind::SystemOne => {
            let parsed = Url::parse(&url)
                .map_err(|error| Error::Config(format!("invalid provider base URL: {error}")))?;
            if parsed.path().trim_end_matches('/').is_empty() {
                Ok(format!("{url}/v1"))
            } else {
                Ok(url)
            }
        }
    }
}

/// How a probe asks the API: streamed, as the gateway asks it, or whole — the
/// second ask of a relay that keeps its models whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Body {
    Streamed,
    Whole,
}

/// The smallest request for `model` on `protocol`, streamed as the gateway
/// asks it: a stream is answered 200 before the model has said anything.
fn tiny_body(protocol: ProtocolKind, model: &str, asked: Body) -> Value {
    let mut value = match protocol {
        ProtocolKind::OpenAiChat => serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 1
        }),
        ProtocolKind::OpenAiResponses => serde_json::json!({
            "model": model,
            "input": "hi",
            "max_output_tokens": 1
        }),
        ProtocolKind::Anthropic => serde_json::json!({
            "model": model,
            "max_tokens": 1,
            "messages": [{"role": "user", "content": "hi"}]
        }),
        ProtocolKind::Gemini => serde_json::json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {"maxOutputTokens": 1}
        }),
        ProtocolKind::SystemOne => system_one::probe_body(model),
    };
    if asked == Body::Streamed
        && protocol != ProtocolKind::SystemOne
        && protocol != ProtocolKind::Gemini
        && let Some(object) = value.as_object_mut()
    {
        object.insert("stream".to_owned(), Value::Bool(true));
    }
    value
}

/// Whether the answer is a relay refusing the stream itself (400/422 naming
/// it), which is asked once more whole instead of being believed.
fn stream_refused(detection: &Detection) -> bool {
    !detection.ok
        && matches!(detection.status, Some(400 | 422))
        && detection.error.to_lowercase().contains("stream")
}

fn snippet(bytes: &[u8]) -> String {
    short(&String::from_utf8_lossy(bytes))
}

fn short(text: &str) -> String {
    text.trim().chars().take(180).collect()
}

fn failed(protocol: ProtocolKind, model: &str, base: String, error: String) -> Detection {
    Detection {
        protocol,
        ok: false,
        status: None,
        error,
        ms: 0,
        base,
        model: model.to_owned(),
        call_id: None,
    }
}

fn no_model(protocol: ProtocolKind) -> Detection {
    failed(
        protocol,
        "",
        String::new(),
        "no model to try: type one the vendor serves".into(),
    )
}

/// The root cause of `error`, without the request's URL wrapped around it.
fn root_cause(error: &(dyn std::error::Error + 'static)) -> String {
    let mut current = error;
    while let Some(source) = current.source() {
        current = source;
    }
    current.to_string()
}

/// The id's last path segment, lowercased: a relay lists `vendor/model`.
fn bare_id(model: &str) -> String {
    model
        .trim()
        .to_lowercase()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn is_claude(model: &str) -> bool {
    bare_id(model).starts_with("claude")
}

fn is_openai_model(model: &str) -> bool {
    let id = bare_id(model);
    id.starts_with("gpt-")
        || id.starts_with("codex")
        || (id.len() > 1 && id.starts_with('o') && id.as_bytes()[1].is_ascii_digit())
}

/// Why `model` can't be asked by a chat-shaped probe, if it can't: the APIs it
/// is made for are not ones these chat protocols answer.
fn unaskable(model: &str) -> Option<String> {
    let id = bare_id(model);
    if id.contains("rerank") {
        return Some("a rerank model: not a chat model, so nothing is asked here".into());
    }
    if id.contains("embed") || id.starts_with("bge-") || id.starts_with("voyage-") {
        return Some("an embedding model: not a chat model, so nothing is asked here".into());
    }
    if id.contains("whisper") || id.contains("transcribe") {
        return Some("a transcription model: not a chat model, so nothing is asked here".into());
    }
    if id.starts_with("tts-") || id.contains("-tts") {
        return Some("a speech model: not a chat model, so nothing is asked here".into());
    }
    if id.contains("image")
        || [
            "dall-e",
            "imagen",
            "seedream",
            "flux",
            "stable-diffusion",
            "sdxl",
            "cogview",
            "kolors",
        ]
        .iter()
        .any(|stem| id.starts_with(stem))
    {
        return Some("an image model: asked on the images API, not here".into());
    }
    None
}

fn is_gemini_model(model: &str) -> bool {
    let id = bare_id(model);
    id.starts_with("gemini") || id.starts_with("gemma")
}

fn is_chat_model(model: &str) -> bool {
    unaskable(model).is_none()
}

/// The model of `ids` to ask `protocol` with, as Magpie's `detectModel` picks
/// it: a chat model made for the API — a Claude on Messages, an `OpenAI` one on
/// Responses — else the first chat model.
fn pick_model(ids: &[String], protocol: ProtocolKind) -> String {
    let made = |id: &String| match protocol {
        ProtocolKind::Anthropic => is_claude(id),
        ProtocolKind::OpenAiResponses => is_openai_model(id),
        ProtocolKind::OpenAiChat => !is_claude(id) && !is_gemini_model(id),
        ProtocolKind::Gemini => is_gemini_model(id),
        ProtocolKind::SystemOne => false,
    };
    ids.iter()
        .find(|id| made(id) && is_chat_model(id))
        .or_else(|| ids.iter().find(|id| is_chat_model(id)))
        .cloned()
        .unwrap_or_default()
}

fn clean_ids(models: &[String]) -> Vec<String> {
    let mut ids = Vec::new();
    for model in models {
        let id = model.trim();
        if !id.is_empty() && !ids.iter().any(|existing: &String| existing == id) {
            ids.push(id.to_owned());
        }
    }
    ids.truncate(DETECT_MAX_MODELS);
    ids
}

/// One detection run: the client, the key, and the hosts already found
/// unreachable, shared by every probe in the run.
struct Probe<'a> {
    client: &'a reqwest::Client,
    secret: &'a str,
    unreached: Mutex<HashMap<String, String>>,
}

impl<'a> Probe<'a> {
    fn new(client: &'a reqwest::Client, secret: &'a str) -> Self {
        Self {
            client,
            secret,
            unreached: Mutex::new(HashMap::new()),
        }
    }

    fn unreached_on(&self, host: &str) -> Option<String> {
        self.unreached.lock().get(host).cloned()
    }

    /// A host a probe couldn't connect to is said so once: the run's other
    /// probes there fail at once with the same words, as Magpie's do.
    fn note_unreached(&self, host: &str, reason: &str) {
        self.unreached
            .lock()
            .insert(host.to_owned(), reason.to_owned());
    }

    async fn one(&self, base_url: &str, protocol: ProtocolKind, model: &str) -> Detection {
        self.one_recorded(base_url, protocol, model, None).await
    }

    async fn one_recorded(
        &self,
        base_url: &str,
        protocol: ProtocolKind,
        model: &str,
        recorder: Option<&CallRecorder>,
    ) -> Detection {
        let stored = match detect_base(base_url, protocol) {
            Ok(value) => value,
            Err(error) => return failed(protocol, model, String::new(), error.to_string()),
        };
        let endpoint = match resolve_endpoint(&stored, protocol, model) {
            Ok(value) => value,
            Err(error) => return failed(protocol, model, stored, error.to_string()),
        };
        let parsed = match Url::parse(&endpoint) {
            Ok(value) => value,
            Err(error) => {
                return failed(
                    protocol,
                    model,
                    stored,
                    format!("invalid detect URL: {error}"),
                );
            }
        };
        let Some(host) = parsed.host_str().map(str::to_owned) else {
            return failed(protocol, model, stored, "the URL names no host".into());
        };
        if let Some(reason) = self.unreached_on(&host) {
            return failed(protocol, model, stored, reason);
        }
        let model = model.trim();
        if model.is_empty() {
            return failed(
                protocol,
                "",
                stored,
                "no model to try: type one the vendor serves".into(),
            );
        }
        if protocol == ProtocolKind::SystemOne {
            return self
                .ask_system_one(&parsed, &host, model, &stored, recorder)
                .await;
        }
        if let Some(reason) = unaskable(model) {
            return failed(protocol, model, stored, reason);
        }
        let streamed = self
            .ask(
                &parsed,
                &host,
                protocol,
                model,
                &stored,
                Body::Streamed,
                true,
                recorder,
            )
            .await;
        // A relay that keeps its models whole says so at 400/422; it is asked
        // once more without the stream, as Magpie asks a `StreamOff` provider.
        if stream_refused(&streamed) {
            return self
                .ask(
                    &parsed,
                    &host,
                    protocol,
                    model,
                    &stored,
                    Body::Whole,
                    false,
                    recorder,
                )
                .await;
        }
        streamed
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "probe helper shares already-parsed endpoint parts, fallback flag, and optional call recorder"
    )]
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "single internal flag controls whether stream_refused skips recording a discarded first attempt"
    )]
    async fn ask(
        &self,
        parsed: &Url,
        host: &str,
        protocol: ProtocolKind,
        model: &str,
        stored: &str,
        body: Body,
        allow_whole_fallback: bool,
        recorder: Option<&CallRecorder>,
    ) -> Detection {
        let body_json = tiny_body(protocol, model, body);
        let mut headers = HashMap::from([
            ("accept".to_owned(), "text/event-stream".to_owned()),
            ("content-type".to_owned(), "application/json".to_owned()),
        ]);
        for (name, value) in auth_headers(protocol, self.secret, parsed) {
            headers.insert(name, value);
        }
        if protocol == ProtocolKind::Anthropic {
            headers.insert("anthropic-version".to_owned(), "2023-06-01".to_owned());
        }
        let mut request = self
            .client
            .post(parsed.clone())
            .timeout(DETECT_TIMEOUT)
            .body(body_json.to_string());
        let mut redacted_headers = serde_json::Map::new();
        for (name, value) in &headers {
            request = request.header(name, value);
            if !is_sensitive_header(name) {
                redacted_headers.insert(name.clone(), Value::String(value.clone()));
            }
        }
        if let Some(recorder) = recorder {
            recorder
                .request(Value::Object(redacted_headers), &body_json)
                .await;
        }
        let started = Instant::now();
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                let reason = if error.is_connect() {
                    let reason = format!("couldn't connect to {host}: {}", root_cause(&error));
                    self.note_unreached(host, &reason);
                    reason
                } else if error.is_timeout() {
                    format!("no answer in {}s", DETECT_TIMEOUT.as_secs())
                } else {
                    root_cause(&error)
                };
                return failed(protocol, model, stored.to_owned(), reason);
            }
        };
        let status_u16 = response.status().as_u16();
        let status = u32::from(status_u16);
        let (ok, error, error_body) = if (200..300).contains(&status) {
            if let Some(recorder) = recorder {
                recorder.response_headers(status_u16).await;
            }
            match first_word(response, recorder).await {
                Ok(()) => (true, String::new(), None),
                Err(reason) => (false, reason, None),
            }
        } else {
            let body = read_bounded(response, MAX_PROBE_BODY_BYTES).await;
            let error = snippet(&body);
            (false, error, Some(body))
        };
        let detection = Detection {
            protocol,
            ok,
            status: Some(status),
            error,
            ms: elapsed(started),
            base: stored.to_owned(),
            model: model.to_owned(),
            call_id: None,
        };
        if let Some(body) = error_body
            && !(allow_whole_fallback && stream_refused(&detection))
            && let Some(recorder) = recorder
        {
            recorder.response_headers(status_u16).await;
            if !body.is_empty() {
                recorder.response_chunk(&body).await;
            }
        }
        detection
    }

    async fn ask_system_one(
        &self,
        parsed: &Url,
        host: &str,
        model: &str,
        stored: &str,
        recorder: Option<&CallRecorder>,
    ) -> Detection {
        let body_json = system_one::probe_body(model);
        let mut headers = HashMap::from([
            ("accept".to_owned(), "application/json".to_owned()),
            ("content-type".to_owned(), "application/json".to_owned()),
        ]);
        for (name, value) in auth_headers(ProtocolKind::SystemOne, self.secret, parsed) {
            headers.insert(name, value);
        }
        let mut request = self
            .client
            .post(parsed.clone())
            .timeout(DETECT_TIMEOUT)
            .body(body_json.to_string());
        let mut redacted_headers = serde_json::Map::new();
        for (name, value) in &headers {
            request = request.header(name, value);
            if !is_sensitive_header(name) {
                redacted_headers.insert(name.clone(), Value::String(value.clone()));
            }
        }
        if let Some(recorder) = recorder {
            recorder
                .request(Value::Object(redacted_headers), &body_json)
                .await;
        }
        let started = Instant::now();
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                let reason = if error.is_connect() {
                    let reason = format!("couldn't connect to {host}: {}", root_cause(&error));
                    self.note_unreached(host, &reason);
                    reason
                } else if error.is_timeout() {
                    format!("no answer in {}s", DETECT_TIMEOUT.as_secs())
                } else {
                    root_cause(&error)
                };
                return failed(ProtocolKind::SystemOne, model, stored.to_owned(), reason);
            }
        };
        let status_u16 = response.status().as_u16();
        let status = u32::from(status_u16);
        if let Some(recorder) = recorder {
            recorder.response_headers(status_u16).await;
        }
        let body = read_bounded(response, MAX_PROBE_BODY_BYTES).await;
        if let Some(recorder) = recorder
            && !body.is_empty()
        {
            recorder.response_chunk(&body).await;
        }
        let (ok, error) = if (200..300).contains(&status) {
            match system_one::validate_probe_response(&body) {
                Ok(()) => {
                    if let Some(recorder) = recorder {
                        recorder.event(&ModelEvent::TextDelta("ok".into())).await;
                    }
                    (true, String::new())
                }
                Err(reason) => (false, reason),
            }
        } else {
            (false, snippet(&body))
        };
        Detection {
            protocol: ProtocolKind::SystemOne,
            ok,
            status: Some(status),
            error,
            ms: elapsed(started),
            base: stored.to_owned(),
            model: model.to_owned(),
            call_id: None,
        }
    }
}

fn elapsed(started: Instant) -> u32 {
    u32::try_from(started.elapsed().as_millis().min(u128::from(u32::MAX))).unwrap_or(u32::MAX)
}

async fn read_bounded(mut response: reqwest::Response, cap: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let room = cap.saturating_sub(body.len());
        if chunk.len() >= room {
            body.extend_from_slice(&chunk[..room]);
            break;
        }
        body.extend_from_slice(&chunk);
    }
    body
}

/// Reads `response` up to the model's first word, as Magpie's `streamAnswer`
/// does: a stream is answered 200 before the model says anything, and can
/// still fail inside it. Ending without a word is an answer, as it is there.
async fn first_word(
    mut response: reqwest::Response,
    recorder: Option<&CallRecorder>,
) -> std::result::Result<(), String> {
    let mut lines = StreamLines::default();
    let mut saw_bytes = false;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if !chunk.is_empty() {
                    saw_bytes = true;
                    if let Some(recorder) = recorder {
                        recorder.response_chunk(&chunk).await;
                    }
                }
                match lines.feed(&chunk) {
                    Verdict::Answer => {
                        if let Some(recorder) = recorder {
                            recorder.event(&ModelEvent::TextDelta("ok".into())).await;
                        }
                        return Ok(());
                    }
                    Verdict::Failed(reason) => return Err(reason),
                    Verdict::Pending => {}
                }
            }
            Ok(None) => {
                if saw_bytes && let Some(recorder) = recorder {
                    recorder.event(&ModelEvent::TextDelta("ok".into())).await;
                }
                return Ok(());
            }
            Err(error) if error.is_timeout() => {
                return Err(format!("no answer in {}s", DETECT_TIMEOUT.as_secs()));
            }
            Err(error) => {
                return Err(format!(
                    "the stream broke off before the model answered: {}",
                    root_cause(&error)
                ));
            }
        }
    }
}

/// What the stream has said so far.
enum Verdict {
    /// The model said its first word: the API answers.
    Answer,
    /// The stream itself said it failed.
    Failed(String),
    Pending,
}

/// The stream's lines, kept across reads so an event split between two
/// chunks is read whole.
#[derive(Default)]
struct StreamLines {
    pending: Vec<u8>,
    seen: usize,
}

impl StreamLines {
    fn feed(&mut self, chunk: &[u8]) -> Verdict {
        self.seen = self.seen.saturating_add(chunk.len());
        self.pending.extend_from_slice(chunk);
        while let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=position).collect();
            line.pop();
            if let Some(verdict) = judge(&String::from_utf8_lossy(&line)) {
                return verdict;
            }
        }
        if self.seen >= MAX_PROBE_STREAM_BYTES {
            return Verdict::Answer;
        }
        Verdict::Pending
    }
}

/// What one `data:` line of a stream says: an answer, a failure, or nothing yet.
fn judge(line: &str) -> Option<Verdict> {
    let data = line.trim().strip_prefix("data:")?.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    let event: Value = serde_json::from_str(data).ok()?;
    let kind = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "error"
        || kind == "response.failed"
        || is_set(event.get("error"))
        || is_set(event.pointer("/response/error"))
    {
        return Some(Verdict::Failed(stream_reason(&event, data)));
    }
    if kind.starts_with("content_block_")
        || kind == "response.output_item.added"
        || is_delta_event(kind)
    {
        return Some(Verdict::Answer);
    }
    let spoke = event
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| choices.iter().any(spoke))
        || event
            .get("candidates")
            .and_then(Value::as_array)
            .is_some_and(|candidates| {
                candidates.iter().any(|candidate| {
                    candidate
                        .pointer("/content/parts")
                        .and_then(Value::as_array)
                        .is_some_and(|parts| {
                            parts.iter().any(|part| {
                                part.get("text")
                                    .and_then(Value::as_str)
                                    .is_some_and(|text| !text.is_empty())
                                    || part.get("thought").and_then(Value::as_bool) == Some(true)
                                    || part.get("functionCall").is_some_and(|call| {
                                        token(call.get("name"))
                                            || call
                                                .get("args")
                                                .and_then(Value::as_object)
                                                .is_some_and(|args| !args.is_empty())
                                    })
                            })
                        })
                })
            });
    spoke.then_some(Verdict::Answer)
}

/// A Responses event that carries the model's first word: `response.x.delta`.
fn is_delta_event(kind: &str) -> bool {
    kind.strip_prefix("response.")
        .and_then(|rest| rest.rsplit_once('.'))
        .is_some_and(|(_, tail)| tail == "delta")
}

fn spoke(choice: &Value) -> bool {
    let Some(delta) = choice.get("delta") else {
        return false;
    };
    ["content", "reasoning", "reasoning_content"]
        .iter()
        .any(|field| {
            let value = delta.get(*field);
            token(value)
                || value.and_then(Value::as_array).is_some_and(|parts| {
                    parts.iter().any(|part| {
                        token(Some(part)) || token(part.get("text")) || token(part.get("thinking"))
                    })
                })
        })
        || delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|tools| {
                tools.iter().any(|tool| {
                    token(tool.get("id"))
                        || token(tool.pointer("/function/name"))
                        || token(tool.pointer("/function/arguments"))
                })
            })
}

fn token(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}

fn is_set(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !value.is_null())
}

fn stream_reason(event: &Value, raw: &str) -> String {
    for path in [
        "/error/message",
        "/error/msg",
        "/response/error/message",
        "/response/error",
        "/message",
        "/msg",
    ] {
        let text = event
            .pointer(path)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !text.is_empty() {
            return text.to_owned();
        }
    }
    short(raw)
}

/// Asks `model` on `protocol` at `base_url`, as the model row's test does:
/// the smallest request the gateway would send, read to the model's first word.
pub(super) async fn test_model(
    client: &reqwest::Client,
    base_url: &str,
    secret: &str,
    protocol: ProtocolKind,
    model: &str,
) -> Detection {
    test_model_recorded(client, base_url, secret, protocol, model, None).await
}

/// Runs [`test_model`] while optionally recording request, response headers,
/// stream chunks, timing, and terminal outcome to `recorder`.
pub(super) async fn test_model_recorded(
    client: &reqwest::Client,
    base_url: &str,
    secret: &str,
    protocol: ProtocolKind,
    model: &str,
    recorder: Option<&CallRecorder>,
) -> Detection {
    let detection = Probe::new(client, secret)
        .one_recorded(base_url, protocol, model, recorder)
        .await;
    if let Some(recorder) = recorder {
        if detection.ok {
            recorder.completed(FinishReason::Stop).await;
        } else {
            let message = match detection.status {
                Some(status) if !(200..300).contains(&status) && !detection.error.is_empty() => {
                    format!("HTTP {status}: {}", detection.error)
                }
                Some(status) if !(200..300).contains(&status) => format!("HTTP {status}"),
                _ => detection.error.clone(),
            };
            recorder.failed(&Error::Provider(message)).await;
        }
    }
    detection
}

/// Asks Chat, Responses, Anthropic and Gemini at `base_url`, each with the model of
/// `candidates` made for it, and says what each answered.
pub(super) async fn detect_protocols(
    client: &reqwest::Client,
    base_url: &str,
    secret: &str,
    candidates: &[String],
) -> Vec<Detection> {
    let ids = clean_ids(candidates);
    let probe = Probe::new(client, secret);
    let chat = pick_model(&ids, ProtocolKind::OpenAiChat);
    let responses = pick_model(&ids, ProtocolKind::OpenAiResponses);
    let anthropic = pick_model(&ids, ProtocolKind::Anthropic);
    let gemini = pick_model(&ids, ProtocolKind::Gemini);
    let (chat, responses, anthropic, gemini) = tokio::join!(
        probe.one(base_url, ProtocolKind::OpenAiChat, &chat),
        probe.one(base_url, ProtocolKind::OpenAiResponses, &responses),
        probe.one(base_url, ProtocolKind::Anthropic, &anthropic),
        probe.one(base_url, ProtocolKind::Gemini, &gemini),
    );
    vec![chat, responses, anthropic, gemini]
}

/// Asks each of `models` (capped) on every protocol, a few at a time.
pub(super) async fn detect_models(
    client: &reqwest::Client,
    base_url: &str,
    secret: &str,
    models: &[String],
) -> (Vec<ModelDetection>, Vec<Detection>) {
    let ids = clean_ids(models);
    let probe = Probe::new(client, secret);
    let semaphore = tokio::sync::Semaphore::new(DETECT_WIDE);
    let (probe, semaphore) = (&probe, &semaphore);
    let mut tasks = Vec::new();
    for (index, model) in ids.iter().enumerate() {
        for (slot, protocol) in PROTOCOLS.iter().enumerate() {
            tasks.push(async move {
                let Ok(_permit) = semaphore.acquire().await else {
                    return (
                        index,
                        slot,
                        failed(*protocol, model, String::new(), "detect cancelled".into()),
                    );
                };
                (index, slot, probe.one(base_url, *protocol, model).await)
            });
        }
    }
    let mut cells: Vec<Vec<Option<Detection>>> = ids
        .iter()
        .map(|_| PROTOCOLS.iter().map(|_| None).collect())
        .collect();
    for (index, slot, detection) in futures_util::future::join_all(tasks).await {
        cells[index][slot] = Some(detection);
    }
    let per_model: Vec<ModelDetection> = ids
        .iter()
        .zip(cells)
        .map(|(model, row)| ModelDetection {
            model: model.clone(),
            results: row.into_iter().flatten().collect(),
        })
        .collect();
    let summary = PROTOCOLS
        .into_iter()
        .map(|protocol| {
            per_model
                .iter()
                .flat_map(|item| item.results.iter())
                .find(|item| item.protocol == protocol && item.ok)
                .cloned()
                .or_else(|| {
                    per_model.first().and_then(|item| {
                        item.results
                            .iter()
                            .find(|result| result.protocol == protocol)
                            .cloned()
                    })
                })
                .unwrap_or_else(|| no_model(protocol))
        })
        .collect();
    (per_model, summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn ids(models: &[&str]) -> Vec<String> {
        models.iter().map(|model| (*model).to_owned()).collect()
    }

    #[test]
    fn detect_base_respells_openai_and_anthropic() {
        assert_eq!(
            detect_base("https://relay.example/v1", ProtocolKind::OpenAiChat).unwrap(),
            "https://relay.example/v1"
        );
        assert_eq!(
            detect_base("https://relay.example", ProtocolKind::OpenAiResponses).unwrap(),
            "https://relay.example/v1"
        );
        assert_eq!(
            detect_base(
                "https://relay.example/v1/chat/completions",
                ProtocolKind::OpenAiChat
            )
            .unwrap(),
            "https://relay.example/v1"
        );
        assert_eq!(
            detect_base("https://relay.example/v1", ProtocolKind::Anthropic).unwrap(),
            "https://relay.example"
        );
        assert_eq!(
            detect_base("https://relay.example/v1/messages", ProtocolKind::Anthropic).unwrap(),
            "https://relay.example"
        );
        assert_eq!(
            detect_base("https://openrouter.ai/api/v1", ProtocolKind::SystemOne).unwrap(),
            "https://openrouter.ai/api/v1"
        );
        assert_eq!(
            detect_base(
                "https://openrouter.ai/api/alpha/decisions",
                ProtocolKind::SystemOne
            )
            .unwrap(),
            "https://openrouter.ai/api/alpha/decisions"
        );
        assert_eq!(
            detect_base(
                "https://relay.example/v1beta/models/gemini-3-pro:streamGenerateContent?alt=sse",
                ProtocolKind::Gemini
            )
            .unwrap(),
            "https://relay.example/v1beta"
        );
        assert_eq!(
            detect_base("https://relay.example", ProtocolKind::Gemini).unwrap(),
            "https://relay.example/v1beta"
        );
    }

    #[test]
    fn probe_body_asks_for_a_stream() {
        for protocol in PROTOCOLS {
            let streamed = tiny_body(protocol, "m", Body::Streamed);
            if protocol == ProtocolKind::Gemini {
                assert_eq!(streamed.get("stream"), None);
                assert_eq!(streamed["generationConfig"]["maxOutputTokens"], 1);
            } else {
                assert_eq!(streamed.get("stream"), Some(&Value::Bool(true)));
            }
            let whole = tiny_body(protocol, "m", Body::Whole);
            assert_eq!(whole.get("stream"), None);
        }
    }

    #[test]
    fn picks_a_model_made_for_each_protocol() {
        let listed = ids(&["claude-opus-4-1", "gemini-3-pro", "gpt-5", "deepseek-v3"]);
        assert_eq!(
            pick_model(&listed, ProtocolKind::Anthropic),
            "claude-opus-4-1"
        );
        assert_eq!(pick_model(&listed, ProtocolKind::OpenAiResponses), "gpt-5");
        assert_eq!(pick_model(&listed, ProtocolKind::OpenAiChat), "gpt-5");
        assert_eq!(pick_model(&listed, ProtocolKind::Gemini), "gemini-3-pro");
        // one model alone is asked on every protocol, as Magpie does with a
        // model the user typed
        let only_claude = ids(&["claude-opus-4-1"]);
        assert_eq!(
            pick_model(&only_claude, ProtocolKind::OpenAiChat),
            "claude-opus-4-1"
        );
    }

    #[test]
    fn leaves_out_models_no_chat_probe_can_read() {
        let listed = ids(&["text-embedding-3-large", "gpt-5"]);
        assert_eq!(pick_model(&listed, ProtocolKind::OpenAiChat), "gpt-5");
        let only_embedding = ids(&["text-embedding-3-large"]);
        assert_eq!(pick_model(&only_embedding, ProtocolKind::OpenAiChat), "");
        assert!(unaskable("dall-e-3").is_some());
        assert!(unaskable("gpt-4o-transcribe").is_some());
        assert!(unaskable("bge-m3").is_some());
        assert!(unaskable("gpt-5").is_none());
    }

    #[test]
    fn reads_the_first_word_of_a_stream() {
        let mut lines = StreamLines::default();
        assert!(matches!(
            lines.feed(b"data: {\"type\":\"message_start\"}\n\n"),
            Verdict::Pending
        ));
        assert!(matches!(
            lines.feed(b"data: {\"type\":\"content_block_delta\",\"del"),
            Verdict::Pending
        ));
        assert!(matches!(
            lines.feed(b"ta\":{\"text\":\"h\"}}\n\n"),
            Verdict::Answer
        ));
        let mut gemini = StreamLines::default();
        assert!(matches!(
            gemini.feed(
                b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]}}]}\n"
            ),
            Verdict::Answer
        ));
    }

    #[test]
    fn ignores_empty_deltas_until_a_real_token_or_error() {
        let mut chat = StreamLines::default();
        for empty in [
            r#"data: {"choices":[{"delta":{"content":"","tool_calls":[]}}]}"#,
            r#"data: {"choices":[{"delta":{"content":false,"reasoning":false}}]}"#,
            r#"data: {"choices":[{"delta":{"content":{"metadata":"not a token"},"tool_calls":[{"type":"function"}]}}]}"#,
            r#"data: {"choices":[{"delta":{"content":[],"tool_calls":[{"index":0,"type":"function","function":{"name":"","arguments":""}}]}}]}"#,
        ] {
            assert!(matches!(
                chat.feed(format!("{empty}\n").as_bytes()),
                Verdict::Pending
            ));
        }
        match chat.feed(b"data: {\"error\":{\"message\":\"chat failed\"}}\n") {
            Verdict::Failed(reason) => assert_eq!(reason, "chat failed"),
            _ => panic!("error after empty chat deltas must fail"),
        }
        let mut gemini = StreamLines::default();
        for empty in [
            r#"data: {"candidates":[{"content":{"parts":[{"text":"","functionCall":null}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"thought":false,"functionCall":{}}]}}]}"#,
        ] {
            assert!(matches!(
                gemini.feed(format!("{empty}\n").as_bytes()),
                Verdict::Pending
            ));
        }
        match gemini.feed(b"data: {\"error\":{\"message\":\"gemini failed\"}}\n") {
            Verdict::Failed(reason) => assert_eq!(reason, "gemini failed"),
            _ => panic!("error after empty gemini parts must fail"),
        }
        for answer in [
            r#"data: {"choices":[{"delta":{"content":" "}}]}"#,
            r#"data: {"choices":[{"delta":{"content":[{"type":"text","text":"hi"}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"q\":1}"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":""}}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"text":" "}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"thought":true,"text":""}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":{}}}]}}]}"#,
        ] {
            let mut stream = StreamLines::default();
            assert!(matches!(
                stream.feed(format!("{answer}\n").as_bytes()),
                Verdict::Answer
            ));
        }
    }

    #[test]
    fn a_stream_that_says_it_failed_is_no_answer() {
        let mut lines = StreamLines::default();
        match lines.feed(b"data: {\"type\":\"error\",\"error\":{\"message\":\"boom\"}}\n") {
            Verdict::Failed(reason) => assert_eq!(reason, "boom"),
            _ => panic!("a stream error is a failed probe"),
        }
        let mut chat = StreamLines::default();
        assert!(matches!(
            chat.feed(b"data: {\"choices\":[{\"delta\":{\"content\":null}}]}\n"),
            Verdict::Pending
        ));
        assert!(matches!(
            chat.feed(b"data: {\"choices\":[{\"delta\":{\"reasoning\":\"r\"}}]}\n"),
            Verdict::Answer
        ));
    }

    fn probe_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("the probe client builds")
    }

    /// A relay that opens the stream, says one word, and keeps the rest of the
    /// reply coming: the answer is read at that word.
    #[tokio::test]
    async fn answers_at_the_first_word_without_reading_the_rest() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .await
                .unwrap();
            socket
                .write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"h\"}}]}\n\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(6)).await;
        });
        let client = probe_client();
        let probe = Probe::new(&client, "sk-test");
        let started = Instant::now();
        let detection = probe
            .one(&format!("http://{addr}"), ProtocolKind::OpenAiChat, "gpt-5")
            .await;
        assert!(detection.ok, "{detection:?}");
        assert_eq!(detection.status, Some(200));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "read to the end of the stream: {detection:?}"
        );
    }

    #[tokio::test]
    async fn a_stream_error_inside_200_fails_the_probe() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                      data: {\"type\":\"error\",\"error\":{\"message\":\"upstream refused\"}}\n\n",
                )
                .await
                .unwrap();
        });
        let client = probe_client();
        let probe = Probe::new(&client, "sk-test");
        let detection = probe
            .one(
                &format!("http://{addr}"),
                ProtocolKind::Anthropic,
                "claude-opus-4-1",
            )
            .await;
        assert!(!detection.ok, "{detection:?}");
        assert_eq!(detection.error, "upstream refused");
    }

    #[tokio::test]
    async fn a_relay_that_refuses_the_stream_is_asked_whole() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sender, mut received) = tokio::sync::mpsc::channel::<String>(4);
        tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0_u8; 8192];
                let read = socket.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..read]).to_string();
                let _ = sender.send(request).await;
                let (status, body) = if attempt == 0 {
                    (
                        "400 Bad Request",
                        r#"{"error":{"message":"streaming is not supported"}}"#,
                    )
                } else {
                    ("200 OK", r#"{"choices":[{"message":{"content":"hi"}}]}"#)
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let client = probe_client();
        let detection = Probe::new(&client, "sk-test")
            .one(&format!("http://{addr}"), ProtocolKind::OpenAiChat, "gpt-5")
            .await;
        assert!(detection.ok, "{detection:?}");
        let streamed = received.recv().await.unwrap();
        let whole = received.recv().await.unwrap();
        assert!(streamed.contains(r#""stream":true"#), "{streamed}");
        assert!(!whole.contains(r#""stream""#), "{whole}");
    }

    #[tokio::test]
    async fn an_unreachable_host_is_said_once_per_run() {
        let client = probe_client();
        let probe = Probe::new(&client, "sk-test");
        let base = "http://127.0.0.1:1";
        let first = probe.one(base, ProtocolKind::OpenAiChat, "gpt-5").await;
        assert!(!first.ok, "{first:?}");
        assert!(first.error.contains("couldn't connect to 127.0.0.1"));
        let started = Instant::now();
        let second = probe
            .one(base, ProtocolKind::OpenAiResponses, "gpt-5")
            .await;
        assert!(!second.ok, "{second:?}");
        assert_eq!(second.error, first.error);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "asked the dead host again: {second:?}"
        );
    }

    #[tokio::test]
    async fn test_model_asks_only_the_protocol_it_was_given() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sender, mut received) = tokio::sync::mpsc::channel::<String>(1);
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 8192];
            let read = socket.read(&mut buf).await.unwrap();
            let _ = sender
                .send(String::from_utf8_lossy(&buf[..read]).to_string())
                .await;
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"h\"}}]}\n\n",
                )
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let client = probe_client();
        let detection = test_model(
            &client,
            &format!("http://{addr}/v1"),
            "sk-test",
            ProtocolKind::OpenAiChat,
            "only-model",
        )
        .await;
        assert!(detection.ok, "{detection:?}");
        assert_eq!(detection.protocol, ProtocolKind::OpenAiChat);
        assert_eq!(detection.model, "only-model");
        let request = received.recv().await.unwrap();
        assert!(
            request.starts_with("POST /v1/chat/completions "),
            "{request}"
        );
        assert!(request.contains(r#""model":"only-model""#), "{request}");
    }

    #[tokio::test]
    async fn test_model_supports_system_one_ok_invalid_and_error_responses() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sender, mut received) = tokio::sync::mpsc::channel::<String>(3);
        tokio::spawn(async move {
            for idx in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0_u8; 8192];
                let read = socket.read(&mut buf).await.unwrap();
                let _ = sender
                    .send(String::from_utf8_lossy(&buf[..read]).to_string())
                    .await;
                let (status, body) = match idx {
                    0 => (
                        "200 OK",
                        r#"{"answers":{"ok":{"type":"noul","noul":0.99}}}"#,
                    ),
                    1 => ("200 OK", r#"{"unexpected":true}"#),
                    _ => ("401 Unauthorized", r#"{"error":"invalid api key"}"#),
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });

        let client = probe_client();
        let ok = test_model(
            &client,
            &format!("http://{addr}/api/v1"),
            "sk-test",
            ProtocolKind::SystemOne,
            "typesafe/jev-1.14",
        )
        .await;
        assert!(ok.ok, "{ok:?}");
        assert_eq!(ok.status, Some(200));
        let req = received.recv().await.unwrap();
        assert!(req.starts_with("POST /api/v1/systemone "), "{req}");
        assert!(req.contains(r#""type":"noul""#), "{req}");

        let invalid = test_model(
            &client,
            &format!("http://{addr}/api/v1"),
            "sk-test",
            ProtocolKind::SystemOne,
            "typesafe/jev-1.14",
        )
        .await;
        assert!(!invalid.ok, "{invalid:?}");
        assert_eq!(invalid.status, Some(200));
        assert!(invalid.error.contains("missing 'answers'"), "{invalid:?}");
        let _ = received.recv().await.unwrap();

        let unauthorized = test_model(
            &client,
            &format!("http://{addr}/api/v1"),
            "sk-test",
            ProtocolKind::SystemOne,
            "typesafe/jev-1.14",
        )
        .await;
        assert!(!unauthorized.ok, "{unauthorized:?}");
        assert_eq!(unauthorized.status, Some(401));
        assert!(
            unauthorized.error.contains("invalid api key"),
            "{unauthorized:?}"
        );
    }
}
