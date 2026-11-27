//! Records provider requests, responses, usage, and timing.
use std::{
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};

use tokio::sync::Mutex;

use crate::{
    model::{NewLlmCall, Usage},
    store::{now_ms, BufferedLlmChunk, LlmCallMetrics, Store},
    Result,
};

use super::{is_valid_response_event, FinishReason, ModelEvent};

pub(crate) fn recorded_headers(
    config: &crate::config::ProviderConfig,
    defaults: &[(&str, &str)],
) -> serde_json::Value {
    let mut output = serde_json::Map::new();
    for (name, value) in defaults {
        output.insert((*name).into(), (*value).into());
    }
    for (name, value) in &config.custom_headers {
        if crate::model::is_sensitive_header(name.as_str()) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            output.insert(name.as_str().into(), value.into());
        }
    }
    serde_json::Value::Object(output)
}

#[derive(Clone)]
pub struct CallRecorder {
    inner: Arc<Inner>,
}

pub(crate) struct CancelOnDrop {
    recorder: CallRecorder,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.recorder.is_finished() {
            return;
        }
        let recorder = self.recorder.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                call_id = recorder.call_id(),
                "unfinished LLM call dropped outside Tokio runtime"
            );
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = recorder.cancelled().await {
                tracing::warn!(call_id = recorder.call_id(), %error, "failed to mark dropped LLM call cancelled");
            }
        });
    }
}

struct Inner {
    store: Store,
    base_call: NewLlmCall,
    detailed: bool,
    attempt: Mutex<AttemptState>,
    next_generation: AtomicU64,
    finished: AtomicBool,
}

struct AttemptState {
    call_id: String,
    started: Instant,
    next_chunk: AtomicI64,
    chunks: ChunkBuffer,
    metrics: LlmCallMetrics,
}

impl AttemptState {
    fn new(call_id: String) -> Self {
        Self {
            call_id,
            started: Instant::now(),
            next_chunk: AtomicI64::new(0),
            chunks: ChunkBuffer::default(),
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

impl CallRecorder {
    pub async fn start(store: Store, mut call: NewLlmCall) -> Result<Self> {
        call.detailed = store.detailed_logging().await?;
        store.start_llm_call(&call).await?;
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                base_call: call.clone(),
                detailed: call.detailed,
                attempt: Mutex::new(AttemptState::new(call.call_id.clone())),
                next_generation: AtomicU64::new(0),
                finished: AtomicBool::new(false),
            }),
        })
    }

    pub fn detailed(&self) -> bool {
        self.inner.detailed
    }

    pub fn is_finished(&self) -> bool {
        self.inner.finished.load(Ordering::Acquire)
    }

    pub(crate) fn cancel_on_drop(&self) -> CancelOnDrop {
        CancelOnDrop {
            recorder: self.clone(),
        }
    }

    pub async fn request(
        &self,
        headers: serde_json::Value,
        body: &serde_json::Value,
    ) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        let body_json = serde_json::to_string(body)?;
        if self.inner.detailed {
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
        let mut attempt = self.inner.attempt.lock().await;
        let ttfb_ms = elapsed_ms(attempt.started);
        attempt.metrics.response_headers_at_ms = Some(now_ms());
        attempt.metrics.ttfb_ms = Some(ttfb_ms);
        attempt.metrics.http_status = Some(status);
        self.persist_metrics(&mut attempt).await
    }

    pub async fn response_chunk(&self, data: &[u8]) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        if !self.inner.detailed {
            if attempt.metrics.first_event_at_ms.is_none() {
                attempt.metrics.first_event_at_ms = Some(now_ms());
            }
            attempt.metrics.response_bytes_delta = attempt
                .metrics
                .response_bytes_delta
                .saturating_add(data.len() as i64);
            attempt.metrics.stream_event_count_delta =
                attempt.metrics.stream_event_count_delta.saturating_add(1);
            return Ok(());
        }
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
        {
            let mut attempt = self.inner.attempt.lock().await;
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
                self.persist_metrics(&mut attempt).await?;
            }
        }

        match event {
            ModelEvent::Usage(usage) => self.usage(*usage).await?,
            ModelEvent::Done(reason) => self.completed(*reason).await?,
            _ => {}
        }
        Ok(())
    }

    pub async fn usage(&self, usage: Usage) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        attempt.metrics.usage = Some(usage);
        // A report that arrives after the call finished would never be flushed otherwise.
        if self.is_finished() {
            self.persist_metrics(&mut attempt).await?;
        }
        Ok(())
    }

    pub async fn completed(&self, reason: FinishReason) -> Result<()> {
        self.finish("completed", Some(finish_reason(reason)), None, None)
            .await
    }

    pub async fn failed(&self, error: &crate::Error) -> Result<()> {
        self.finish(
            "error",
            None,
            Some(error_kind(error)),
            Some(&error.to_string()),
        )
        .await
    }

    pub async fn cancelled(&self) -> Result<()> {
        self.finish("cancelled", None, None, None).await
    }

    async fn finish(
        &self,
        status: &str,
        reason: Option<&str>,
        error_kind: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<()> {
        if self.is_finished() {
            return Ok(());
        }
        let mut attempt = self.inner.attempt.lock().await;
        if self.is_finished() {
            return Ok(());
        }
        self.flush_locked(&mut attempt).await?;
        self.persist_metrics(&mut attempt).await?;
        self.inner
            .store
            .finish_llm_call(
                &attempt.call_id,
                status,
                reason,
                elapsed_ms(attempt.started),
                error_kind,
                error_message,
            )
            .await?;
        self.inner.finished.store(true, Ordering::Release);
        Ok(())
    }

    /// Writes what the call has measured so far. Safe to repeat: each timestamp is
    /// written once, and the counters are added and then zeroed.
    async fn persist_metrics(&self, attempt: &mut AttemptState) -> Result<()> {
        self.inner
            .store
            .record_llm_call_metrics(&attempt.call_id, &attempt.metrics)
            .await?;
        attempt.metrics.response_bytes_delta = 0;
        attempt.metrics.stream_event_count_delta = 0;
        Ok(())
    }

    async fn flush_generation(&self, generation: u64) -> Result<()> {
        let mut attempt = self.inner.attempt.lock().await;
        if attempt.chunks.generation != generation {
            return Ok(());
        }
        self.flush_locked(&mut attempt).await
    }

    async fn flush_locked(&self, attempt: &mut AttemptState) -> Result<()> {
        let buffer = &mut attempt.chunks;
        if buffer.chunks.is_empty() {
            return Ok(());
        }
        let chunks = std::mem::take(&mut buffer.chunks);
        buffer.bytes = 0;
        buffer.first_chunk_at = None;
        if let Err(error) = self
            .inner
            .store
            .record_llm_chunks(&attempt.call_id, &chunks)
            .await
        {
            buffer.bytes = chunks.iter().map(|chunk| chunk.data.len()).sum();
            buffer.first_chunk_at = Some(Instant::now());
            buffer.chunks = chunks;
            return Err(error);
        }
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
        crate::Error::Provider(_) | crate::Error::Http(_) => "provider",
        crate::Error::Cancelled => "cancelled",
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
                model_hash: model.model_hash,
                provider_type: ProviderType::OpenAiChat,
                provider_url: "https://example.com".into(),
                request_type: ProviderType::OpenAiChat,
                request_url: "https://example.com/v1/chat/completions".into(),
                model_id: "test-model".into(),
                display_name: "Test Model".into(),
                reasoning_effort: None,
                fast: false,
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

    async fn started_call(call_id: &str) -> (tempfile::TempDir, Store, CallRecorder) {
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
                model_hash: "plugin:test/model".into(),
                provider_type: ProviderType::Plugin,
                provider_url: "plugin://test".into(),
                request_type: ProviderType::Plugin,
                request_url: "plugin://test".into(),
                model_id: "model".into(),
                display_name: "Model".into(),
                reasoning_effort: None,
                fast: false,
                message_count: 1,
                tool_count: 0,
                detailed: false,
            },
        )
        .await
        .unwrap();
        (directory, store, recorder)
    }

    async fn summary(store: &Store, call_id: &str) -> LlmCallSummary {
        store.llm_call(call_id).await.unwrap().unwrap()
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
        recorder.response_headers(200).await.unwrap();
        let live = summary(&store, "live-call").await;
        assert_eq!(live.status, "running");
        assert_eq!(live.http_status, Some(200));
        assert!(live.ttfb_ms.is_some());
        assert!(live.ttfr_ms.is_none() && live.ttft_ms.is_none());

        recorder.response_chunk(FIRST_CHUNK).await.unwrap();
        recorder
            .event(&ModelEvent::ThinkingDelta("thinking".into()))
            .await
            .unwrap();
        recorder
            .event(&ModelEvent::TextDelta("hi".into()))
            .await
            .unwrap();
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
}
