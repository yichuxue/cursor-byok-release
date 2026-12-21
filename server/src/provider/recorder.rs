//! Records provider requests, responses, usage, and timing.
use std::{
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
        Arc, OnceLock,
    },
    time::Instant,
};

use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::{
    calls::usage::StreamUsage,
    model::{NewLlmCall, ProviderType, RecordedParameters, SendState, Usage},
    store::{now_ms, BufferedLlmChunk, LlmCallMetrics, ModelAccess, Store},
    Result,
};

use super::{is_valid_response_event, FinishReason, ModelEvent};

#[derive(Clone)]
pub struct CallRecorder {
    inner: Arc<Inner>,
    defer_completion: bool,
    model_access: Option<Arc<ModelAccess>>,
    parameters: Option<RecordedParameters>,
}

pub(crate) struct CancelOnDrop {
    recorder: CallRecorder,
}

#[derive(Clone, Default)]
pub struct CallScope {
    active: Arc<Mutex<Option<CancelOnDrop>>>,
    defer_completion: bool,
}

impl CallScope {
    pub(crate) fn validated() -> Self {
        Self {
            defer_completion: true,
            ..Self::default()
        }
    }

    pub(crate) async fn start(&self, store: Store, call: NewLlmCall) -> Result<CallRecorder> {
        let mut active = self.active.clone().lock_owned().await;
        if active.is_some() {
            return Err(crate::Error::Protocol("call already registered".into()));
        }
        let pending = store.pending_cancellations.clone();
        let defer_completion = self.defer_completion;
        pending
            .spawn(async move {
                let mut recorder = CallRecorder::start(store, call).await?;
                recorder.defer_completion = defer_completion;
                *active = Some(recorder.cancel_on_drop());
                Ok(recorder)
            })
            .await
            .map_err(|error| crate::Error::Store(format!("call registration failed: {error}")))?
    }

    pub(crate) async fn fail(&self, kind: &'static str, message: &str) -> Result<()> {
        self.finish("error", None, Some(kind), Some(message.to_owned()))
            .await
            .map(drop)
    }

    pub(crate) async fn cancel(&self) -> Result<()> {
        self.finish("cancelled", None, None, None).await.map(drop)
    }

    pub(crate) fn prior_failure(&self) -> Option<crate::Error> {
        let active = self.active.try_lock().ok()?;
        let terminal = active.as_ref()?.recorder.inner.terminal.get()?;
        if terminal.status != "error" {
            return None;
        }
        Some(match terminal.kind {
            Some("timeout") => crate::Error::Provider("provider timeout".into()),
            Some("model_revoked") => crate::Error::ModelRevoked,
            Some("configuration") => crate::Error::Config("invalid provider configuration".into()),
            Some("capacity") => crate::Error::Capacity("provider capacity exceeded"),
            Some("store") => crate::Error::Store("call storage failed".into()),
            _ => crate::Error::Provider("provider stream failed".into()),
        })
    }

    pub(crate) async fn complete(
        &self,
        reason: FinishReason,
        rejection: Option<&'static str>,
    ) -> Result<Option<Usage>> {
        let reason = Some(finish_reason(reason));
        match rejection {
            Some(message) => {
                self.finish("error", reason, Some("provider"), Some(message.into()))
                    .await
            }
            None => self.finish("completed", reason, None, None).await,
        }
    }

    async fn finish(
        &self,
        status: &'static str,
        reason: Option<&'static str>,
        kind: Option<&'static str>,
        message: Option<String>,
    ) -> Result<Option<Usage>> {
        let recorder = {
            let active = match self.active.try_lock() {
                Ok(active) => active,
                Err(_) => self.active.lock().await,
            };
            let Some(guard) = active.as_ref() else {
                return Ok(None);
            };
            guard.recorder.clone()
        };
        recorder.finish(status, reason, kind, message).await
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let Ok(owner) = self.recorder.inner.committing.clone().try_lock_owned() else {
            return;
        };
        if self.recorder.inner.terminal.get().is_some() {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            tracing::warn!(
                call_id = self.recorder.call_id(),
                "unfinished LLM call dropped outside Tokio runtime"
            );
            return;
        }
        drop(self.recorder.queue_finish(owner, Terminal::CANCELLED, None));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Terminal {
    status: &'static str,
    reason: Option<&'static str>,
    kind: Option<&'static str>,
}

impl Terminal {
    const CANCELLED: Self = Self {
        status: "cancelled",
        reason: None,
        kind: None,
    };
}

struct Inner {
    store: Store,
    base_call: NewLlmCall,
    strict_output: bool,
    attempt: Arc<Mutex<CallState>>,
    next_generation: AtomicU64,
    terminal: OnceLock<Terminal>,
    committing: Arc<Mutex<()>>,
    finished: AtomicBool,
}

struct CallState {
    call_id: String,
    preparing: bool,
    registration_started: bool,
    started: Instant,
    next_chunk: AtomicI64,
    chunks: ChunkBuffer,
    usage: StreamUsage,
    metrics: LlmCallMetrics,
}

enum UsageUpdate {
    Report(Usage),
    Snapshot(StreamUsage),
}

impl CallState {
    fn new(call_id: String) -> Self {
        Self {
            call_id,
            preparing: false,
            registration_started: false,
            started: Instant::now(),
            next_chunk: AtomicI64::new(0),
            chunks: ChunkBuffer::default(),
            usage: StreamUsage::default(),
            metrics: LlmCallMetrics::default(),
        }
    }
}

#[derive(Default)]
struct ChunkBuffer {
    chunks: Vec<BufferedLlmChunk>,
    bytes: usize,
    first_chunk_at: Option<Instant>,
    generation: u64,
}

const MAX_BUFFERED_CHUNKS: usize = 64;
const MAX_BUFFERED_BYTES: usize = 256 * 1024;
const MAX_BUFFER_AGE: std::time::Duration = std::time::Duration::from_millis(250);

fn recorded_url(endpoint: &str) -> String {
    crate::calls::http_target(endpoint)
        .map(|(scheme, host)| format!("{scheme}://{host}"))
        .unwrap_or_default()
}

/// Zero-allocation validator matching `serde_json::Value` parsing rules (number
/// ranges, UTF-16 surrogate pairs, and recursion depth) without building a DOM tree.
struct StrictJsonValue;

struct StrictJsonKey;

impl<'de> serde::Deserialize<'de> for StrictJsonKey {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct KeyVisitor;
        impl serde::de::Visitor<'_> for KeyVisitor {
            type Value = StrictJsonKey;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object key string")
            }

            fn visit_str<E>(self, _v: &str) -> std::result::Result<Self::Value, E> {
                Ok(StrictJsonKey)
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

impl<'de> serde::Deserialize<'de> for StrictJsonValue {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ValueVisitor;
        impl<'de> serde::de::Visitor<'de> for ValueVisitor {
            type Value = StrictJsonValue;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("any valid JSON value")
            }

            fn visit_bool<E>(self, _v: bool) -> std::result::Result<Self::Value, E> {
                Ok(StrictJsonValue)
            }

            fn visit_i64<E>(self, _v: i64) -> std::result::Result<Self::Value, E> {
                Ok(StrictJsonValue)
            }

            fn visit_u64<E>(self, _v: u64) -> std::result::Result<Self::Value, E> {
                Ok(StrictJsonValue)
            }

            fn visit_f64<E>(self, _v: f64) -> std::result::Result<Self::Value, E> {
                Ok(StrictJsonValue)
            }

            fn visit_str<E>(self, _v: &str) -> std::result::Result<Self::Value, E> {
                Ok(StrictJsonValue)
            }

            fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(StrictJsonValue)
            }

            fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                while seq.next_element::<StrictJsonValue>()?.is_some() {}
                Ok(StrictJsonValue)
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                while map.next_key::<StrictJsonKey>()?.is_some() {
                    map.next_value::<StrictJsonValue>()?;
                }
                Ok(StrictJsonValue)
            }
        }
        deserializer.deserialize_any(ValueVisitor)
    }
}

/// Validates and borrows already-serialized JSON request bodies without rebuilding
/// a `serde_json::Value` tree; payloads rejected by `serde_json::Value` are encoded
/// as a JSON string so `Store::llm_call_request` can always parse them back.
fn recorded_request_body_json(body: &[u8]) -> Result<std::borrow::Cow<'_, str>> {
    if let Ok(text) = std::str::from_utf8(body) {
        if serde_json::from_str::<StrictJsonValue>(text).is_ok() {
            return Ok(std::borrow::Cow::Borrowed(text));
        }
    }
    Ok(std::borrow::Cow::Owned(serde_json::to_string(
        &String::from_utf8_lossy(body),
    )?))
}

impl CallRecorder {
    pub async fn start(store: Store, mut call: NewLlmCall) -> Result<Self> {
        let route = crate::calls::route(&call.call_id, call.selection_reason);
        let strict_output = route == "agent_review"
            || call.call_id.starts_with(crate::calls::EDITOR_SELECTION)
            || call.call_id.starts_with(crate::calls::MODEL_TEST_IMAGE);
        call.detailed = !strict_output
            && !matches!(route, "grok_cli" | crate::calls::GIT_COMMIT)
            && store.detailed_logging().await?;
        call.provider_url = recorded_url(&call.provider_url);
        call.request_url = recorded_url(&call.request_url);
        store.start_llm_call(&call).await?;
        Ok(Self {
            defer_completion: false,
            model_access: None,
            parameters: None,
            inner: Arc::new(Inner {
                store,
                base_call: call.clone(),
                strict_output,
                attempt: Arc::new(Mutex::new(CallState::new(call.call_id.clone()))),
                next_generation: AtomicU64::new(0),
                terminal: OnceLock::new(),
                committing: Arc::default(),
                finished: AtomicBool::new(false),
            }),
        })
    }

    pub fn detailed(&self) -> bool {
        self.inner.base_call.detailed
    }

    pub(super) fn redacts_provider_errors(&self) -> bool {
        self.inner.strict_output
            || self.inner.base_call.selection_reason
                == Some(crate::model::SelectionReason::CommitSetting)
    }

    pub(super) fn requires_explicit_finish(&self) -> bool {
        self.inner.strict_output
    }

    pub(crate) fn request_type(&self) -> ProviderType {
        self.inner.base_call.request_type
    }

    pub(crate) async fn bind_access(&mut self, access: Arc<ModelAccess>) {
        let metrics = &mut self.inner.attempt.lock().await.metrics;
        metrics.channel_grant_id = access.channel_grant_id();
        self.model_access = Some(access);
    }

    pub(crate) async fn revocation(&self) -> crate::Error {
        match &self.model_access {
            Some(access) => access.revoked().await,
            None => std::future::pending().await,
        }
        match self.inner.attempt.lock().await.metrics.send_state {
            SendState::SendStarted | SendState::ResponseReceived => crate::Error::Cancelled,
            _ => crate::Error::ModelRevoked,
        }
    }

    pub(super) fn with_request_parameters(self, body: &serde_json::Value) -> Self {
        let parameters = self.request_type().recorded_parameters(body);
        self.with_parameters(parameters)
    }

    pub(crate) fn with_parameters(mut self, parameters: RecordedParameters) -> Self {
        self.parameters = Some(parameters);
        self
    }

    pub fn is_finished(&self) -> bool {
        self.inner.finished.load(Ordering::Acquire)
    }

    pub(crate) fn cancel_on_drop(&self) -> CancelOnDrop {
        CancelOnDrop {
            recorder: self.clone(),
        }
    }

    pub(crate) async fn preparing_request(&self) {
        self.inner.attempt.lock().await.preparing = true;
    }

    pub(crate) async fn send_request(
        builder: reqwest::RequestBuilder,
        recorder: Option<&Self>,
    ) -> Result<reqwest::Response> {
        let Some(recorder) = recorder else {
            return Ok(builder.send().await?);
        };
        let mut attempt = recorder.inner.attempt.clone().lock_owned().await;
        if recorder.inner.terminal.get().is_some() {
            return Err(crate::Error::Cancelled);
        }
        if matches!(
            attempt.metrics.send_state,
            SendState::SendStarted | SendState::ResponseReceived
        ) {
            return Err(crate::Error::Provider(
                "refusing to resend a model call whose previous delivery is uncertain".into(),
            ));
        }
        attempt.preparing = true;
        attempt.metrics.request_parameters = None;
        let (client, request) = builder.build_split();
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                attempt.metrics.send_state = SendState::FailedBeforeSend;
                attempt.registration_started = true;
                recorder
                    .inner
                    .store
                    .start_llm_attempt(
                        &attempt.call_id,
                        None,
                        &attempt.metrics,
                        Some("configuration"),
                    )
                    .await?;
                return Err(error.into());
            }
        };
        let destination = crate::calls::destination(request.url().as_str());
        let body = request.body().and_then(reqwest::Body::as_bytes);
        attempt.metrics.request_parameters = match recorder.parameters.clone() {
            Some(parameters) => Some(parameters),
            None => body
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
                .map(|value| recorder.request_type().recorded_parameters(&value)),
        };
        if let Some(body) = body {
            attempt.metrics.request_bytes = Some(body.len() as i64);
            if recorder.detailed() {
                let headers = request
                    .headers()
                    .iter()
                    .filter(|(name, _)| !crate::model::is_sensitive_header(name.as_str()))
                    .filter_map(|(name, value)| {
                        value.to_str().ok().map(|value| {
                            (
                                name.as_str().to_owned(),
                                serde_json::Value::String(value.to_owned()),
                            )
                        })
                    })
                    .collect::<serde_json::Map<_, _>>();
                let body_json = recorded_request_body_json(body)?;
                if let Err(error) = recorder
                    .inner
                    .store
                    .record_llm_request(
                        &attempt.call_id,
                        &serde_json::Value::Object(headers),
                        &body_json,
                    )
                    .await
                {
                    tracing::warn!(
                        call_id = %attempt.call_id,
                        %error,
                        "failed to record detailed LLM request body; continuing request"
                    );
                }
            }
        }
        let permission = match &recorder.model_access {
            Some(access) => match recorder.inner.store.authorize_access(access).await {
                Ok(permission) => Some(permission),
                Err(error) => {
                    recorder
                        .reject_send(&mut attempt, destination.as_deref(), &error)
                        .await?;
                    return Err(error);
                }
            },
            None => None,
        };
        let sending_metrics = LlmCallMetrics {
            send_state: SendState::SendStarted,
            request_started_at_ms: Some(now_ms()),
            ..attempt.metrics.clone()
        };
        attempt.registration_started = true;
        if let Err(error) = recorder
            .inner
            .store
            .start_llm_attempt(
                &attempt.call_id,
                destination.as_deref(),
                &sending_metrics,
                None,
            )
            .await
        {
            attempt.metrics.send_state = SendState::FailedBeforeSend;
            return Err(error);
        }
        if recorder.inner.terminal.get().is_some() {
            attempt.metrics.send_state = SendState::FailedBeforeSend;
            return Err(crate::Error::Cancelled);
        }
        let mut sending = std::pin::pin!(client.execute(request));
        attempt.metrics = sending_metrics;
        let first_poll = futures_util::poll!(sending.as_mut());
        drop(permission);
        if matches!(&first_poll, std::task::Poll::Ready(Err(error)) if error.is_builder()) {
            attempt.metrics.send_state = SendState::FailedBeforeSend;
            attempt.metrics.request_started_at_ms = None;
            attempt = recorder.persist_metrics(attempt).await?;
        }
        attempt.preparing = false;
        drop(attempt);
        let response = match first_poll {
            std::task::Poll::Ready(response) => response?,
            std::task::Poll::Pending => sending.await?,
        };
        recorder
            .response_headers(response.status().as_u16())
            .await?;
        Ok(response)
    }

    #[cfg(test)]
    pub async fn request(
        &self,
        headers: serde_json::Value,
        body: &serde_json::Value,
    ) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        let body_json = serde_json::to_string(body)?;
        if self.detailed() {
            self.inner
                .store
                .record_llm_request(&attempt.call_id, &headers, &body_json)
                .await?;
        }
        attempt.metrics.request_bytes = Some(body_json.len() as i64);
        Ok(())
    }

    /// The upstream has answered, so the running call can show its status and TTFB.
    pub async fn response_headers(&self, status: u16) -> Result<()> {
        let mut attempt = self.inner.attempt.clone().lock_owned().await;
        let ttfb_ms = elapsed_ms(attempt.started);
        attempt.metrics.send_state = SendState::ResponseReceived;
        attempt.metrics.response_headers_at_ms = Some(now_ms());
        attempt.metrics.ttfb_ms = Some(ttfb_ms);
        attempt.metrics.http_status = Some(status);
        self.persist_metrics(attempt).await.map(drop)
    }

    pub(crate) async fn response_size(&self, bytes: usize) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        if !self.is_finished() {
            attempt.metrics.first_event_at_ms.get_or_insert_with(now_ms);
            attempt.metrics.response_bytes_delta = attempt
                .metrics
                .response_bytes_delta
                .saturating_add(i64::try_from(bytes).unwrap_or(i64::MAX));
            attempt.metrics.stream_event_count_delta =
                attempt.metrics.stream_event_count_delta.saturating_add(1);
        }
        Ok(())
    }

    pub async fn response_chunk(&self, data: &[u8]) -> Result<()> {
        if !self.detailed() {
            return self.response_size(data.len()).await;
        }
        let mut attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        attempt.metrics.first_event_at_ms.get_or_insert_with(now_ms);
        let seq = attempt.next_chunk.fetch_add(1, Ordering::Relaxed);
        let schedule_flush = if attempt.chunks.chunks.is_empty() {
            attempt.chunks.generation = self
                .inner
                .next_generation
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            attempt.chunks.first_chunk_at = Some(Instant::now());
            Some(attempt.chunks.generation)
        } else {
            None
        };
        attempt.chunks.bytes += data.len();
        let elapsed = elapsed_ms(attempt.started);
        attempt
            .chunks
            .chunks
            .push(BufferedLlmChunk::new(seq, elapsed, data));
        let expired = attempt
            .chunks
            .first_chunk_at
            .is_some_and(|started| started.elapsed() >= MAX_BUFFER_AGE);
        if attempt.chunks.chunks.len() >= MAX_BUFFERED_CHUNKS
            || attempt.chunks.bytes >= MAX_BUFFERED_BYTES
            || expired
        {
            self.flush_locked(&mut attempt).await?;
        }
        drop(attempt);
        if let Some(generation) = schedule_flush {
            let recorder = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(MAX_BUFFER_AGE).await;
                if let Err(error) = recorder.flush_generation(generation).await {
                    tracing::warn!(call_id = recorder.call_id(), %error, "failed to flush LLM response chunks");
                }
            });
        }
        Ok(())
    }

    pub async fn event(&self, event: &ModelEvent) -> Result<()> {
        match event {
            ModelEvent::Usage(usage) => return self.usage(*usage).await,
            ModelEvent::Done(reason) => return self.completed(*reason).await,
            _ => {}
        }
        let mut attempt = self.inner.attempt.clone().lock_owned().await;
        let mut reached_milestone = false;
        if is_valid_response_event(event) && attempt.metrics.ttfr_ms.is_none() {
            attempt.metrics.first_valid_response_at_ms = Some(now_ms());
            attempt.metrics.ttfr_ms = Some(elapsed_ms(attempt.started));
            reached_milestone = true;
        }
        if let ModelEvent::TextDelta(delta) = event {
            if !delta.trim().is_empty() && attempt.metrics.ttft_ms.is_none() {
                attempt.metrics.first_text_at_ms = Some(now_ms());
                attempt.metrics.ttft_ms = Some(elapsed_ms(attempt.started));
                reached_milestone = true;
            }
        }
        if reached_milestone {
            return self.persist_metrics(attempt).await.map(drop);
        }
        Ok(())
    }

    pub async fn usage(&self, usage: Usage) -> Result<()> {
        if usage == Usage::default() {
            return Ok(());
        }
        self.queue_usage(UsageUpdate::Report(usage)).await
    }

    pub(crate) async fn usage_snapshot(&self, usage: StreamUsage) -> Result<()> {
        self.queue_usage(UsageUpdate::Snapshot(usage)).await
    }

    async fn queue_usage(&self, update: UsageUpdate) -> Result<()> {
        let recorder = self.clone();
        self.inner
            .store
            .pending_cancellations
            .spawn(async move { recorder.record_usage(update).await })
            .await
            .map_err(|error| crate::Error::Store(format!("usage recording failed: {error}")))?
    }

    async fn record_usage(&self, update: UsageUpdate) -> Result<()> {
        let mut attempt = self.inner.attempt.clone().lock_owned().await;
        match update {
            UsageUpdate::Report(report) => {
                attempt.usage.merge(self.request_type(), report);
            }
            UsageUpdate::Snapshot(snapshot) => attempt.usage = snapshot,
        }
        if attempt.metrics.usage == attempt.usage.snapshot() {
            return Ok(());
        }
        self.flush_metrics(attempt).await.map(drop)
    }

    pub(crate) async fn observe_response_model(&self, value: &serde_json::Value) {
        let reported = match self.inner.base_call.request_type {
            ProviderType::OpenAiChat => value.get("model"),
            ProviderType::OpenAiResponses => value.get("response").unwrap_or(value).get("model"),
            ProviderType::Anthropic => value.get("message").unwrap_or(value).get("model"),
            ProviderType::Gemini => value.get("modelVersion"),
        };
        let Some(id) = reported.and_then(serde_json::Value::as_str) else {
            return;
        };
        if id.is_empty()
            || id.len() > 256
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-_/:@+".contains(&byte))
        {
            return;
        }
        let mut attempt = self.inner.attempt.lock().await;
        if attempt.metrics.response_model_id.is_none() {
            attempt.metrics.response_model_id = Some(id.to_owned());
        }
    }

    async fn reject_send(
        &self,
        attempt: &mut CallState,
        destination: Option<&str>,
        error: &crate::Error,
    ) -> Result<()> {
        attempt.metrics.send_state = SendState::FailedBeforeSend;
        attempt.registration_started = true;
        self.inner
            .store
            .start_llm_attempt(
                &attempt.call_id,
                destination,
                &attempt.metrics,
                Some(error_kind(error)),
            )
            .await?;
        Ok(())
    }

    pub async fn completed(&self, reason: FinishReason) -> Result<()> {
        if self.defer_completion {
            return Ok(());
        }
        self.finish("completed", Some(finish_reason(reason)), None, None)
            .await
            .map(drop)
    }

    pub async fn failed(&self, error: &crate::Error) -> Result<()> {
        if matches!(error, crate::Error::Cancelled) {
            if self.defer_completion {
                return Ok(());
            }
            return self.cancelled().await;
        }
        self.finish(
            "error",
            None,
            Some(error_kind(error)),
            Some(error.to_string()),
        )
        .await
        .map(drop)
    }

    pub async fn cancelled(&self) -> Result<()> {
        self.finish("cancelled", None, None, None).await.map(drop)
    }

    async fn finish(
        &self,
        status: &'static str,
        reason: Option<&'static str>,
        kind: Option<&'static str>,
        message: Option<String>,
    ) -> Result<Option<Usage>> {
        let terminal = Terminal {
            status,
            reason,
            kind,
        };
        let owner = match self.inner.committing.clone().try_lock_owned() {
            Ok(owner) => owner,
            Err(_) => self.inner.committing.clone().lock_owned().await,
        };
        if self.is_finished() {
            return Ok(self.inner.attempt.lock().await.metrics.usage);
        }
        if self
            .inner
            .terminal
            .get()
            .is_some_and(|first| *first != terminal || *first == Terminal::CANCELLED)
        {
            return Err(crate::Error::Store(
                "previous call completion did not commit".into(),
            ));
        }
        self.queue_finish(owner, terminal, message)
            .await
            .map_err(|_| crate::Error::Store("call completion interrupted".into()))?
    }

    fn queue_finish(
        &self,
        owner: OwnedMutexGuard<()>,
        terminal: Terminal,
        message: Option<String>,
    ) -> tokio::task::JoinHandle<Result<Option<Usage>>> {
        self.inner.terminal.get_or_init(|| terminal);
        let recorder = self.clone();
        self.inner.store.pending_cancellations.spawn(async move {
            let _owner = owner;
            if terminal == Terminal::CANCELLED {
                return recorder.commit_cancellation().await;
            }
            let result = recorder.commit_finish(terminal, message.as_deref()).await;
            if result.is_err() {
                tracing::warn!(
                    call_id = recorder.call_id(),
                    "failed to commit LLM call completion"
                );
            }
            result
        })
    }

    async fn commit_cancellation(&self) -> Result<Option<Usage>> {
        let mut writes = 1;
        let mut result = self.commit_finish(Terminal::CANCELLED, None).await;
        for delay in [25, 100] {
            if !matches!(result, Err(crate::Error::Database(_))) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            writes += 1;
            result = self.commit_finish(Terminal::CANCELLED, None).await;
        }
        result.map_err(|_| {
            tracing::warn!(writes, "LLM cancellation write exhausted");
            crate::Error::Store("call cancellation did not commit".into())
        })
    }

    async fn commit_finish(
        &self,
        terminal: Terminal,
        message: Option<&str>,
    ) -> Result<Option<Usage>> {
        let Terminal {
            status,
            reason,
            kind,
        } = terminal;
        let mut attempt = self.inner.attempt.clone().lock_owned().await;
        if attempt.preparing && attempt.metrics.send_state == SendState::Unknown {
            if status == "error" {
                attempt.metrics.send_state = SendState::FailedBeforeSend;
            } else if status == "cancelled" && attempt.registration_started {
                attempt.metrics.cancelled_before_poll = true;
            }
        }
        if attempt.metrics.send_state == SendState::FailedBeforeSend
            && !attempt.registration_started
        {
            self.inner
                .store
                .start_llm_attempt(
                    &attempt.call_id,
                    crate::calls::destination(&self.inner.base_call.request_url).as_deref(),
                    &attempt.metrics,
                    kind,
                )
                .await?;
            attempt.registration_started = true;
        }
        self.flush_locked(&mut attempt).await?;
        let attempt = self.flush_metrics(attempt).await?;
        self.inner
            .store
            .finish_llm_call(
                &attempt.call_id,
                status,
                reason,
                elapsed_ms(attempt.started),
                kind,
                message,
            )
            .await?;
        self.inner.finished.store(true, Ordering::Release);
        Ok(attempt.metrics.usage)
    }

    /// Writes what the call has measured so far. Safe to repeat: each timestamp is
    /// written once, and the counters are added and then zeroed.
    async fn persist_metrics(
        &self,
        attempt: OwnedMutexGuard<CallState>,
    ) -> Result<OwnedMutexGuard<CallState>> {
        let has_delta = attempt.metrics.stream_event_count_delta != 0
            || attempt.metrics.response_bytes_delta != 0;
        if !has_delta {
            return self.flush_metrics(attempt).await;
        }
        let recorder = self.clone();
        self.inner
            .store
            .pending_cancellations
            .spawn(async move { recorder.flush_metrics(attempt).await })
            .await
            .map_err(|error| crate::Error::Store(format!("call metrics write failed: {error}")))?
    }

    async fn flush_metrics(
        &self,
        mut attempt: OwnedMutexGuard<CallState>,
    ) -> Result<OwnedMutexGuard<CallState>> {
        let metrics = LlmCallMetrics {
            usage: attempt.usage.snapshot(),
            ..attempt.metrics.clone()
        };
        let result = self
            .inner
            .store
            .record_llm_call_metrics(&attempt.call_id, &metrics)
            .await;
        if matches!(result, Err(crate::Error::Database(_))) && self.inner.terminal.get().is_none() {
            tracing::warn!(
                call_id = %attempt.call_id,
                "interim LLM metrics write failed, will retry on update or completion"
            );
            return Ok(attempt);
        }
        result?;
        attempt.metrics.usage = metrics.usage;
        attempt.metrics.response_bytes_delta = 0;
        attempt.metrics.stream_event_count_delta = 0;
        Ok(attempt)
    }

    async fn flush_generation(&self, generation: u64) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        if attempt.chunks.generation != generation {
            return Ok(());
        }
        self.flush_locked(&mut attempt).await
    }

    async fn flush_locked(&self, attempt: &mut CallState) -> Result<()> {
        let buffer = &mut attempt.chunks;
        if buffer.chunks.is_empty() {
            return Ok(());
        }
        if let Err(error) = self
            .inner
            .store
            .record_llm_chunks(&attempt.call_id, &buffer.chunks)
            .await
        {
            if matches!(error, crate::Error::Database(_)) {
                tracing::warn!(
                    call_id = %attempt.call_id,
                    %error,
                    dropped_chunks = buffer.chunks.len(),
                    dropped_bytes = buffer.bytes,
                    "failed to persist LLM response chunks; dropping batch and keeping counters"
                );
                attempt.metrics.response_bytes_delta = attempt
                    .metrics
                    .response_bytes_delta
                    .saturating_add(i64::try_from(buffer.bytes).unwrap_or(i64::MAX));
                attempt.metrics.stream_event_count_delta = attempt
                    .metrics
                    .stream_event_count_delta
                    .saturating_add(i64::try_from(buffer.chunks.len()).unwrap_or(i64::MAX));
                buffer.chunks.clear();
                buffer.bytes = 0;
                buffer.first_chunk_at = None;
                return Ok(());
            }
            return Err(error);
        }
        buffer.chunks.clear();
        buffer.bytes = 0;
        buffer.first_chunk_at = None;
        Ok(())
    }

    fn call_id(&self) -> String {
        self.inner
            .attempt
            .try_lock()
            .map(|attempt| attempt.call_id.clone())
            .unwrap_or_else(|_| self.inner.base_call.call_id.clone())
    }
}

fn elapsed_ms(started: Instant) -> i64 {
    started.elapsed().as_millis().min(i64::MAX as u128) as i64
}

fn finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolUse => "tool_use",
    }
}

fn error_kind(error: &crate::Error) -> &'static str {
    match error {
        crate::Error::Capacity(_) => "capacity",
        crate::Error::ModelRevoked => "model_revoked",
        crate::Error::Config(_) | crate::Error::CredentialsUnavailable => "configuration",
        crate::Error::Http(source) if source.is_timeout() => "timeout",
        crate::Error::Provider(_) | crate::Error::Http(_) => "provider",
        crate::Error::Database(_) | crate::Error::Store(_) => "store",
        _ => "internal",
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{
        LlmCallSummary, ModelConfigInput, ModelType, NewLlmCall, ProviderType, OPENAI_CHAT_ENDPOINT,
    };

    use super::*;

    #[test]
    fn recorded_addresses_keep_only_the_http_origin() {
        assert_eq!(
            recorded_url("https://alice@[::1]:8443/private?info=yes#hidden"),
            "https://[::1]:8443"
        );
        assert_eq!(
            recorded_url("http://EXAMPLE.invalid:80/raw"),
            "http://example.invalid"
        );
        assert_eq!(recorded_url("invalid"), "");
        assert_eq!(recorded_url("file:///private"), "");
        assert_eq!(recorded_url("plugin://test/example"), "");
    }

    #[tokio::test]
    async fn dropping_an_unfinished_call_guard_marks_the_call_cancelled() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let model = store
            .create_model(&ModelConfigInput {
                sort_order: 0,
                display_name: "Test Model".into(),
                group_name: None,
                model_type: ModelType::OpenAi,
                base_url: "https://example.com/v1/chat/completions".into(),
                use_full_url: true,
                api_key: "test-key".into(),
                tooltip_data: "Test Model".into(),
                model_id: "test-model".into(),
                reasoning_effort: None,
                openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
                openai_extra_params_enabled: false,
                openai_extra_params: serde_json::json!({}),
                custom_headers_enabled: false,
                custom_headers: serde_json::json!({}),
                anthropic_extra_params_enabled: false,
                anthropic_extra_params: serde_json::json!({}),
                context_window_tokens: None,
                max_completion_tokens: None,
                anthropic_max_tokens: None,
                anthropic_thinking_effort: None,
                thinking_budget_tokens: None,
            })
            .await
            .unwrap();
        let recorder = CallRecorder::start(
            store.clone(),
            NewLlmCall {
                call_id: "cancel-on-drop".into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                selection_reason: None,
                model_hash: model.model_hash,
                provider_type: ProviderType::OpenAiChat,
                provider_url: "https://example.com".into(),
                request_type: ProviderType::OpenAiChat,
                request_url: "https://example.com/v1/chat/completions".into(),
                model_id: "test-model".into(),
                display_name: "Test Model".into(),
                reasoning_effort: None,
                fast: false,
                context_window_tokens: None,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            },
        )
        .await
        .unwrap();

        drop(recorder.cancel_on_drop());

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let status: String =
                sqlx::query_scalar("SELECT status FROM llm_calls WHERE call_id = ?")
                    .bind("cancel-on-drop")
                    .fetch_one(store.pool())
                    .await
                    .unwrap();
            if status == "cancelled" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "unfinished recorder stayed running after its stream was dropped"
            );
            tokio::task::yield_now().await;
        }
    }

    const FIRST_CHUNK: &[u8] = b"data: {\"text\":\"hi\"}\n\n";

    pub(super) async fn started_call(call_id: &str) -> (tempfile::TempDir, Store, CallRecorder) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let recorder = CallRecorder::start(
            store.clone(),
            NewLlmCall {
                call_id: call_id.into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                selection_reason: None,
                model_hash: "test-model-hash".into(),
                provider_type: ProviderType::OpenAiChat,
                provider_url: "https://example.invalid".into(),
                request_type: ProviderType::OpenAiChat,
                request_url: "https://example.invalid/v1/chat/completions".into(),
                model_id: "model".into(),
                display_name: "Model".into(),
                reasoning_effort: None,
                fast: false,
                context_window_tokens: None,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            },
        )
        .await
        .unwrap();
        (directory, store, recorder)
    }

    pub(super) async fn summary(store: &Store, call_id: &str) -> LlmCallSummary {
        store.llm_call(call_id).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn selections_and_image_probes_require_explicit_finish_and_redaction() {
        for (call_id, strict) in [
            ("cursor-editor-selection-fixture", true),
            ("cursor-editor-fixture", false),
            ("model-test-image-fixture", true),
            ("model-test-tool-fixture", false),
            ("model-test-fixture", false),
        ] {
            let (_directory, store, recorder) = started_call(call_id).await;
            assert_eq!(recorder.requires_explicit_finish(), strict);
            assert_eq!(recorder.redacts_provider_errors(), strict);
            recorder.cancelled().await.unwrap();
            store.close().await;
        }
    }

    #[tokio::test]
    async fn usage_report_survives_dropping_its_stream_consumer() {
        let (_directory, store, recorder) = started_call("dropped-usage").await;
        let attempt = recorder.inner.attempt.lock().await;
        let reporter = recorder.clone();
        let report = tokio::spawn(async move {
            reporter
                .usage(Usage {
                    input_tokens: Some(23),
                    output_tokens: Some(7),
                    ..Default::default()
                })
                .await
        });
        tokio::task::yield_now().await;
        report.abort();
        assert!(report.await.unwrap_err().is_cancelled());
        drop(attempt);

        store.pending_cancellations.close();
        store.pending_cancellations.wait().await;
        recorder.preparing_request().await;
        recorder
            .failed(&crate::Error::Provider("fixture failure".into()))
            .await
            .unwrap();

        let call = summary(&store, "dropped-usage").await;
        assert_eq!(call.input_tokens, Some(23));
        assert_eq!(call.output_tokens, Some(7));
        let attempts = store.llm_call_attempts("dropped-usage").await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(
            (attempts[0].input_tokens, attempts[0].output_tokens),
            (Some(23), Some(7))
        );
        store.close().await;
    }

    #[tokio::test]
    async fn losing_the_stream_during_registration_never_leaves_a_running_call() {
        let (directory, store, recorder) = started_call("first").await;
        recorder.completed(FinishReason::Stop).await.unwrap();
        let mut call = recorder.inner.base_call.clone();
        for id in ["timeout", "cancelled"] {
            call.call_id = id.into();
            let scope = CallScope::default();
            let write = store.writes.lock().await;
            let mut registration = Box::pin(scope.start(store.clone(), call.clone()));
            assert!(futures_util::poll!(&mut registration).is_pending());
            drop(registration);
            if id == "timeout" {
                drop(write);
                scope.fail("timeout", "timed out").await.unwrap();
                let timed_out = summary(&store, id).await;
                assert_eq!(timed_out.status, "error");
                assert_eq!(timed_out.error_kind.as_deref(), Some("timeout"));
            } else {
                drop(scope);
                drop(write);
            }
        }
        store.close().await;
        let reopened = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        assert_eq!(summary(&reopened, "first").await.status, "completed");
        assert_eq!(summary(&reopened, "timeout").await.status, "error");
        assert_eq!(summary(&reopened, "cancelled").await.status, "cancelled");
        reopened.close().await;
    }

    #[tokio::test]
    async fn closing_store_waits_for_dropped_call_cancellation() {
        let (directory, store, recorder) = started_call("drop-before-close").await;
        drop(recorder.cancel_on_drop());
        store.close().await;
        let reopened = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let call = summary(&reopened, "drop-before-close").await;
        assert_eq!(call.status, "cancelled");
        assert_eq!(call.output_tokens, None);
        assert_eq!(call.send_state, SendState::Unknown);
        reopened.close().await;
    }

    #[tokio::test]
    async fn prepared_bytes_and_cancellation_without_a_send_remain_unknown() {
        let (_directory, store, recorder) = started_call("prepared").await;
        recorder.preparing_request().await;
        recorder
            .request(serde_json::json!({}), &serde_json::json!({"model": "test"}))
            .await
            .unwrap();
        recorder.cancelled().await.unwrap();
        let call = summary(&store, "prepared").await;
        assert_eq!(call.status, "cancelled");
        assert!(call.request_bytes.is_some());
        assert_eq!(call.request_started_at_ms, None);
        assert_eq!(call.queue_ms, None);
        assert_eq!(call.send_state, SendState::Unknown);
    }

    #[tokio::test]
    async fn local_conversion_and_request_builder_errors_are_pre_send_failures() {
        let (_directory, store, recorder) = started_call("conversion").await;
        recorder.preparing_request().await;
        recorder
            .failed(&crate::Error::Config("unsupported input".into()))
            .await
            .unwrap();
        let call = summary(&store, "conversion").await;
        assert_eq!(call.send_state, SendState::FailedBeforeSend);
        assert_eq!(call.request_started_at_ms, None);

        let (_directory, store, recorder) = started_call("builder").await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let builder = client.get("http://127.0.0.1/").header("test", "bad\nvalue");
        let error = CallRecorder::send_request(builder, Some(&recorder))
            .await
            .unwrap_err();
        recorder.failed(&error).await.unwrap();
        let call = summary(&store, "builder").await;
        assert_eq!(call.status, "error");
        assert_eq!(call.send_state, SendState::FailedBeforeSend);
        assert_eq!(call.request_started_at_ms, None);
        assert_eq!(call.http_status, None);
    }

    #[tokio::test]
    async fn restart_retains_a_started_send_without_claiming_a_response() {
        use tokio::io::AsyncReadExt;

        let (directory, store, recorder) = started_call("started").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = client.get(format!("http://{address}"));
        let timeout = std::time::Duration::from_secs(5);
        tokio::time::timeout(timeout, async {
            tokio::select! {
                result = CallRecorder::send_request(request, Some(&recorder)) => {
                    panic!("unexpected response: {result:?}");
                }
                _ = async {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    socket.read_exact(&mut [0; 1]).await.unwrap();
                    while summary(&store, "started").await.send_state != SendState::SendStarted {
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
        })
        .await
        .unwrap();
        store.close().await;
        let path = directory.path().join("test.db");
        let reopened = Store::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        let call = summary(&reopened, "started").await;
        assert_eq!(call.status, "interrupted");
        assert_eq!(call.send_state, SendState::SendStarted);
        assert!(call.request_started_at_ms.is_some());
        assert!(call.queue_ms.is_some());
        assert_eq!(call.http_status, None);
        assert_eq!(call.response_headers_at_ms, None);
    }

    #[tokio::test]
    async fn http_failure_has_response_evidence_in_both_call_projections() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (_directory, store, recorder) = started_call("upstream").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            socket
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = crate::provider::attempt::send_once(
            "test",
            true,
            || client.get(format!("http://{address}")),
            &tokio_util::sync::CancellationToken::new(),
            Some(&recorder),
        )
        .await
        .unwrap_err();
        upstream.await.unwrap();
        recorder.failed(&error).await.unwrap();
        let call = summary(&store, "upstream").await;
        assert_eq!(call.http_status, Some(503));
        assert_eq!(call.send_state, SendState::ResponseReceived);
        assert_eq!(
            serde_json::to_value(&call).unwrap()["send_state"],
            "response_received"
        );
        let history = store
            .call_page(
                1,
                20,
                crate::store::CallFilter {
                    status: Some("error"),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(history.total, 1);
        assert_eq!(history.calls[0].send_state, call.send_state);
    }

    #[tokio::test]
    async fn explicit_provider_cancellation_has_the_same_status_as_a_cancelled_stream() {
        let (_directory, store, recorder) = started_call("explicit-cancel").await;
        recorder.failed(&crate::Error::Cancelled).await.unwrap();
        let call = summary(&store, "explicit-cancel").await;
        assert_eq!(call.status, "cancelled");
        assert!(call.error_message.is_none());
    }

    /// A cancelled or replaced run closes its call rows before the recorder gets
    /// to finish; what the call measured must still land.
    #[tokio::test]
    async fn metrics_survive_when_the_row_is_closed_before_the_recorder_finishes() {
        let (_directory, store, recorder) = started_call("replaced-call").await;
        recorder
            .request(
                serde_json::json!({}),
                &serde_json::json!({ "prompt": "hi" }),
            )
            .await
            .unwrap();
        recorder.response_headers(200).await.unwrap();
        recorder.response_chunk(FIRST_CHUNK).await.unwrap();
        store
            .finish_llm_call("replaced-call", "cancelled", None, 7, None, None)
            .await
            .unwrap();
        recorder.cancelled().await.unwrap();

        let summary = summary(&store, "replaced-call").await;
        assert_eq!(summary.status, "cancelled");
        assert_eq!(summary.duration_ms, Some(7));
        assert_eq!(summary.http_status, Some(200));
        assert_eq!(
            summary.request_bytes,
            Some(r#"{"prompt":"hi"}"#.len() as i64)
        );
        assert_eq!(summary.response_bytes, FIRST_CHUNK.len() as i64);
        assert_eq!(summary.stream_event_count, 1);
        assert!(summary.ttfb_ms.is_some());
    }

    #[tokio::test]
    async fn running_calls_show_metrics_as_they_arrive() {
        let (_directory, store, recorder) = started_call("live-call").await;
        let mut changes = store.call_changes.subscribe();
        recorder.response_headers(200).await.unwrap();
        assert!(changes.has_changed().unwrap(), "response headers");
        changes.borrow_and_update();
        let live = summary(&store, "live-call").await;
        assert_eq!(live.status, "running");
        assert_eq!(live.http_status, Some(200));
        assert!(live.ttfb_ms.is_some());
        assert!(live.ttfr_ms.is_none() && live.ttft_ms.is_none());

        recorder.response_chunk(FIRST_CHUNK).await.unwrap();
        assert!(!changes.has_changed().unwrap());
        recorder
            .event(&ModelEvent::ThinkingDelta("thinking".into()))
            .await
            .unwrap();
        assert!(changes.has_changed().unwrap(), "first valid event");
        changes.borrow_and_update();
        recorder
            .event(&ModelEvent::TextDelta("hi".into()))
            .await
            .unwrap();
        assert!(changes.has_changed().unwrap(), "first text");
        changes.borrow_and_update();
        recorder
            .event(&ModelEvent::TextDelta(" there".into()))
            .await
            .unwrap();
        assert!(!changes.has_changed().unwrap());
        let live = summary(&store, "live-call").await;
        assert_eq!(live.status, "running");
        assert!(live.ttfr_ms.is_some() && live.ttft_ms.is_some());

        // Bytes and events are counted once although the row was flushed several times.
        recorder.completed(FinishReason::Stop).await.unwrap();
        let finished = summary(&store, "live-call").await;
        assert_eq!(finished.response_bytes, FIRST_CHUNK.len() as i64);
        assert_eq!(finished.stream_event_count, 1);
    }

    #[tokio::test]
    async fn usage_reported_after_the_call_finished_is_still_recorded() {
        let (_directory, store, recorder) = started_call("late-usage").await;
        recorder.completed(FinishReason::Stop).await.unwrap();
        recorder
            .usage(Usage {
                output_tokens: Some(12),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(summary(&store, "late-usage").await.output_tokens, Some(12));
    }

    #[test]
    fn recorded_request_body_json_borrows_valid_json_and_encodes_raw_bytes() {
        let json_bytes = br#"{"model":"gpt","escaped\nkey":"val\u0041","stream":true}"#;
        let borrowed = recorded_request_body_json(json_bytes).unwrap();
        assert!(matches!(borrowed, std::borrow::Cow::Borrowed(_)));
        assert_eq!(borrowed.as_ref(), std::str::from_utf8(json_bytes).unwrap());

        let deep = format!("{}{}", "[".repeat(130), "]".repeat(130));
        for rejected in [
            b"not-json".as_slice(),
            b"1e400".as_slice(),
            br#""\uD800""#.as_slice(),
            deep.as_bytes(),
        ] {
            let encoded = recorded_request_body_json(rejected).unwrap();
            assert!(matches!(encoded, std::borrow::Cow::Owned(_)));
            // Every stored body_json must remain parseable by Store::llm_call_request.
            assert!(serde_json::from_str::<serde_json::Value>(&encoded).is_ok());
        }
    }

    #[tokio::test]
    async fn auxiliary_request_headers_and_chunk_db_errors_do_not_abort_live_call() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (_directory, store, initial) = started_call("init").await;
        initial.completed(FinishReason::Stop).await.unwrap();
        store.set_detailed_logging(true).await.unwrap();
        let mut call = initial.inner.base_call.clone();
        call.call_id = "degraded-telemetry".into();
        let recorder = CallRecorder::start(store.clone(), call).await.unwrap();

        for ddl in [
            "CREATE TRIGGER fail_req BEFORE INSERT ON llm_call_requests
             BEGIN SELECT RAISE(ABORT, 'injected request write failure'); END",
            "CREATE TRIGGER fail_chunks BEFORE INSERT ON llm_call_response_chunks
             BEGIN SELECT RAISE(ABORT, 'injected chunk write failure'); END",
            "CREATE TRIGGER fail_interim_headers BEFORE UPDATE OF http_status ON llm_call_attempts
             WHEN NEW.http_status IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'injected headers write failure'); END",
        ] {
            sqlx::query(ddl).execute(store.pool()).await.unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            assert!(socket.read(&mut buf).await.unwrap() > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = CallRecorder::send_request(
            client
                .post(format!("http://{address}"))
                .json(&serde_json::json!({"model": "test"})),
            Some(&recorder),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 200);
        server.await.unwrap();

        // Overflow chunk buffer while chunk inserts fail: stream stays alive and counters survive.
        let chunk = vec![b'a'; MAX_BUFFERED_BYTES];
        recorder.response_chunk(&chunk).await.unwrap();
        recorder
            .event(&ModelEvent::TextDelta("ok".into()))
            .await
            .unwrap();

        // Recover metrics trigger before completion; salvaged byte/event counters land on finish.
        sqlx::query("DROP TRIGGER fail_interim_headers")
            .execute(store.pool())
            .await
            .unwrap();
        recorder.completed(FinishReason::Stop).await.unwrap();

        let finished = summary(&store, "degraded-telemetry").await;
        assert_eq!(finished.status, "completed");
        assert_eq!(finished.http_status, Some(200));
        assert!(finished.first_event_at_ms.is_some());
        assert_eq!(finished.response_bytes, chunk.len() as i64);
        assert_eq!(finished.stream_event_count, 1);
        assert!(store
            .llm_call_request("degraded-telemetry")
            .await
            .unwrap()
            .is_none());
        assert!(store
            .llm_call_chunks("degraded-telemetry")
            .await
            .unwrap()
            .is_empty());
        store.close().await;
    }
}

#[cfg(test)]
#[path = "recorder/attempt_tests.rs"]
mod attempt_tests;
