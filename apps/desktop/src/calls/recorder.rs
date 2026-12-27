//! Records provider requests, responses, usage, and timing.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use tokio::sync::{Mutex, mpsc};

use crate::{
    Result,
    provider::{FinishReason, ModelEvent, is_valid_response_event},
    saturating,
};

use super::{
    CallStore, NewLlmCall,
    store::{BufferedLlmChunk, CallOutcome, PayloadStorage},
};

#[derive(Clone)]
pub struct CallRecorder {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for CallRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The inner lock and channel state are not useful and could re-enter the
        // store, so only the identifying call id is shown.
        f.debug_struct("CallRecorder")
            .field("call_id", &self.inner.call_id)
            .finish_non_exhaustive()
    }
}

pub(crate) struct CancelOnDrop {
    /// Taken on drop, so cancelling a call never bumps the recorder's refcount.
    recorder: Option<CallRecorder>,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let Some(recorder) = self.recorder.take() else {
            return;
        };
        if recorder.is_finished() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                call_id = %recorder.inner.call_id,
                "unfinished LLM call dropped outside Tokio runtime"
            );
            return;
        };
        runtime.spawn(async move {
            recorder.cancelled().await;
        });
    }
}

enum SnapshottedPrice {
    Pending,
    Unpriced,
    Priced(crate::providers::ModelPrice),
}

struct Inner {
    store: CallStore,
    call_id: String,
    model_hash: String,
    request_type: String,
    storage: PayloadStorage,
    started: Instant,
    lifecycle: Mutex<Lifecycle>,
    observations: Mutex<Option<mpsc::Sender<Observation>>>,
    writer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    price: parking_lot::Mutex<SnapshottedPrice>,
    cache_write_1h_tokens: parking_lot::Mutex<Option<u64>>,
    finished: AtomicBool,
}

#[derive(Default)]
struct Lifecycle {
    first_text_recorded: bool,
    first_valid_response_recorded: bool,
}

struct Observation {
    data: Vec<u8>,
    elapsed_ms: i64,
}

const OBSERVATION_QUEUE: usize = 256;
const MAX_BUFFERED_CHUNKS: usize = 32;
const MAX_BUFFERED_BYTES: usize = 256 * 1024;
const MAX_BUFFER_AGE: std::time::Duration = std::time::Duration::from_millis(50);

struct ObservationWriter {
    store: CallStore,
    call_id: String,
    storage: PayloadStorage,
    started: Instant,
    receiver: mpsc::Receiver<Observation>,
    next_chunk: i64,
    chunks: Vec<BufferedLlmChunk>,
    bytes: usize,
    first_chunk_at: Option<Instant>,
}

impl ObservationWriter {
    fn new(
        store: CallStore,
        call_id: String,
        storage: PayloadStorage,
        started: Instant,
        receiver: mpsc::Receiver<Observation>,
    ) -> Self {
        Self {
            store,
            call_id,
            storage,
            started,
            receiver,
            next_chunk: 0,
            chunks: Vec::new(),
            bytes: 0,
            first_chunk_at: None,
        }
    }

    async fn run(mut self) {
        loop {
            let Some(first_chunk_at) = self.first_chunk_at.filter(|_| !self.chunks.is_empty())
            else {
                let Some(observation) = self.receiver.recv().await else {
                    self.flush().await;
                    return;
                };
                self.record(observation).await;
                continue;
            };
            let deadline = tokio::time::Instant::from_std(first_chunk_at + MAX_BUFFER_AGE);
            tokio::select! {
                received = self.receiver.recv() => {
                    let Some(observation) = received else {
                        self.flush().await;
                        return;
                    };
                    self.record(observation).await;
                }
                () = tokio::time::sleep_until(deadline) => {
                    self.flush().await;
                }
            }
        }
    }

    /// Adds one observation to the buffer, flushing when it is time to write.
    async fn record(&mut self, observation: Observation) {
        self.chunks.push(if self.storage.keeps_payloads() {
            BufferedLlmChunk::new(self.next_chunk, observation.elapsed_ms, &observation.data)
        } else {
            BufferedLlmChunk::metrics(
                self.next_chunk,
                observation.elapsed_ms,
                observation.data.len(),
            )
        });
        self.next_chunk += 1;
        self.bytes += observation.data.len();
        self.first_chunk_at.get_or_insert_with(Instant::now);
        if self.chunks.len() >= MAX_BUFFERED_CHUNKS || self.bytes >= MAX_BUFFERED_BYTES {
            self.flush().await;
        }
    }

    async fn flush(&mut self) {
        if self.chunks.is_empty() {
            return;
        }
        let chunks = std::mem::take(&mut self.chunks);
        self.bytes = 0;
        self.first_chunk_at = None;
        let first_event_at_ms = started_at_ms(self.started, chunks[0].elapsed_ms);
        if let Err(error) = self
            .store
            .record_llm_chunks(&self.call_id, &chunks, self.storage, first_event_at_ms)
            .await
        {
            self.store.mark_degraded();
            tracing::warn!(call_id = %self.call_id, %error, "cannot record LLM response chunks");
        }
    }
}

impl CallRecorder {
    /// Starts recording `call`, snapshotting the store's current storage mode.
    pub async fn start(store: CallStore, mut call: NewLlmCall) -> Self {
        let storage = store.payload_storage().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "cannot read LLM detailed logging");
            store.mark_degraded();
            PayloadStorage::Metrics
        });
        call.detailed = storage.keeps_payloads();
        if let Err(error) = store.start_llm_call(&call).await {
            tracing::warn!(call_id = %call.call_id, %error, "cannot start LLM call record");
            store.mark_degraded();
        }
        let (sender, receiver) = mpsc::channel(OBSERVATION_QUEUE);
        let started = Instant::now();
        let writer = tokio::spawn(
            ObservationWriter::new(
                store.clone(),
                call.call_id.clone(),
                storage,
                started,
                receiver,
            )
            .run(),
        );
        Self {
            inner: Arc::new(Inner {
                store,
                call_id: call.call_id,
                model_hash: call.model_hash,
                request_type: call.request_type,
                storage,
                started,
                lifecycle: Mutex::default(),
                observations: Mutex::new(Some(sender)),
                writer: Mutex::new(Some(writer)),
                price: parking_lot::Mutex::new(SnapshottedPrice::Pending),
                cache_write_1h_tokens: parking_lot::Mutex::new(None),
                finished: AtomicBool::new(false),
            }),
        }
    }

    /// Snapshots the model's price schedule for this call so historical cost
    /// remains accurate even if the model's pricing is later edited or removed.
    pub(crate) fn set_price(&self, price: Option<crate::providers::ModelPrice>) {
        *self.inner.price.lock() = match price {
            Some(price) => SnapshottedPrice::Priced(price),
            None => SnapshottedPrice::Unpriced,
        };
    }

    /// Records the portion of cache-write tokens billed at the 1-hour ephemeral
    /// cache rate (e.g. Anthropic `cache_creation.ephemeral_1h_input_tokens`).
    pub(crate) fn set_cache_write_1h(&self, tokens: u64) {
        *self.inner.cache_write_1h_tokens.lock() = Some(tokens);
    }

    /// Whether the call reached a terminal state already.
    pub fn is_finished(&self) -> bool {
        self.inner.finished.load(Ordering::Acquire)
    }

    pub(crate) fn cancel_on_drop(&self) -> CancelOnDrop {
        CancelOnDrop {
            recorder: Some(self.clone()),
        }
    }

    /// Records the request. Recording never fails the call: a write error only
    /// marks the store degraded, because the provider response is unaffected.
    pub async fn request(&self, headers: serde_json::Value, body: &serde_json::Value) {
        if self.is_finished() {
            return;
        }
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.is_finished() {
            return;
        }
        self.observe(
            self.inner
                .store
                .record_llm_request(&self.inner.call_id, &headers, body, self.inner.storage)
                .await,
            "cannot record LLM request",
        );
    }

    /// Records the upstream HTTP status. See [`CallRecorder::request`] for why
    /// this cannot fail.
    pub async fn response_headers(&self, status: u16) {
        if self.is_finished() {
            return;
        }
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.is_finished() {
            return;
        }
        self.observe(
            self.inner
                .store
                .record_llm_response_headers(
                    &self.inner.call_id,
                    elapsed_ms(self.inner.started),
                    status,
                )
                .await,
            "cannot record LLM response headers",
        );
    }

    /// Queues one raw response chunk. See [`CallRecorder::request`] for why
    /// this cannot fail.
    pub async fn response_chunk(&self, data: &[u8]) {
        if self.is_finished() {
            return;
        }
        let Some(sender) = self.inner.observations.lock().await.clone() else {
            return;
        };
        if sender
            .send(Observation {
                data: data.to_vec(),
                elapsed_ms: elapsed_ms(self.inner.started),
            })
            .await
            .is_err()
        {
            self.inner.store.mark_degraded();
            tracing::warn!(call_id = %self.inner.call_id, "LLM response recorder stopped");
        }
    }

    /// Records one parsed provider event, including the terminal `Done`. See
    /// [`CallRecorder::request`] for why this cannot fail.
    pub async fn event(&self, event: &ModelEvent) {
        if let ModelEvent::Done(reason) = event {
            self.completed(*reason).await;
            return;
        }
        if self.is_finished() {
            return;
        }
        let mut lifecycle = self.inner.lifecycle.lock().await;
        if self.is_finished() {
            return;
        }
        if is_valid_response_event(event) && !lifecycle.first_valid_response_recorded {
            match self
                .inner
                .store
                .record_llm_first_valid_response(
                    &self.inner.call_id,
                    elapsed_ms(self.inner.started),
                )
                .await
            {
                Ok(()) => lifecycle.first_valid_response_recorded = true,
                Err(error) => {
                    self.inner.store.mark_degraded();
                    tracing::warn!(call_id = %self.inner.call_id, %error, "cannot record first valid LLM response");
                }
            }
        }
        if let ModelEvent::TextDelta(delta) = event
            && !delta.trim().is_empty()
            && !lifecycle.first_text_recorded
        {
            match self
                .inner
                .store
                .record_llm_first_text(&self.inner.call_id, elapsed_ms(self.inner.started))
                .await
            {
                Ok(()) => lifecycle.first_text_recorded = true,
                Err(error) => {
                    self.inner.store.mark_degraded();
                    tracing::warn!(call_id = %self.inner.call_id, %error, "cannot record first LLM text");
                }
            }
        }
        drop(lifecycle);
        if let ModelEvent::Usage(usage) = event {
            self.usage(*usage).await;
        }
    }

    /// Records token usage together with the call's snapshotted USD cost.
    /// See [`CallRecorder::request`] for why this cannot fail.
    pub async fn usage(&self, usage: crate::model::Usage) {
        if self.is_finished() {
            return;
        }
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.is_finished() {
            return;
        }
        let price = {
            let mut slot = self.inner.price.lock();
            match &*slot {
                SnapshottedPrice::Priced(price) => Some(price.clone()),
                SnapshottedPrice::Unpriced => None,
                SnapshottedPrice::Pending => {
                    let resolved = crate::providers::shared_store()
                        .ok()
                        .and_then(|store| store.price(&self.inner.model_hash));
                    *slot = match &resolved {
                        Some(price) => SnapshottedPrice::Priced(price.clone()),
                        None => SnapshottedPrice::Unpriced,
                    };
                    resolved
                }
            }
        };
        let cache_write_1h = *self.inner.cache_write_1h_tokens.lock();
        let estimated_cost_usd = price.as_ref().and_then(|price| {
            price.cost_usd_for_usage(&usage, &self.inner.request_type, cache_write_1h)
        });
        self.observe(
            self.inner
                .store
                .record_llm_usage_with_cost(
                    &self.inner.call_id,
                    usage,
                    estimated_cost_usd,
                    price.as_ref(),
                )
                .await,
            "cannot record LLM usage",
        );
    }

    /// Marks the call completed. Finishing twice is a no-op.
    pub async fn completed(&self, reason: FinishReason) {
        self.finish(CallOutcome::completed(finish_reason(reason)))
            .await;
    }

    /// Marks the call failed, recording why.
    pub async fn failed(&self, error: &crate::Error) {
        let message = error.to_string();
        self.finish(CallOutcome::failed(error_kind(error), &message))
            .await;
    }

    /// Marks the call cancelled.
    pub async fn cancelled(&self) {
        self.finish(CallOutcome::cancelled()).await;
    }

    async fn finish(&self, mut outcome: CallOutcome<'_>) {
        if self.is_finished() {
            return;
        }
        let _lifecycle = self.inner.lifecycle.lock().await;
        if self.is_finished() {
            return;
        }
        self.inner.observations.lock().await.take();
        if let Some(writer) = self.inner.writer.lock().await.take()
            && let Err(error) = writer.await
        {
            self.inner.store.mark_degraded();
            tracing::warn!(call_id = %self.inner.call_id, %error, "LLM response recorder stopped unexpectedly");
        }
        // The caller's builders cannot know the elapsed time, so it is stamped
        // once here, at the only place that observes the finish.
        outcome.elapsed_ms = elapsed_ms(self.inner.started);
        if let Err(error) = self
            .inner
            .store
            .finish_llm_call(&self.inner.call_id, outcome)
            .await
        {
            self.inner.store.mark_degraded();
            tracing::warn!(call_id = %self.inner.call_id, %error, "cannot finish LLM call record");
        }
        self.inner.finished.store(true, Ordering::Release);
    }

    /// A failed record keeps the call going: the store is degraded, the
    /// response is unaffected.
    fn observe(&self, result: Result<()>, message: &str) {
        if let Err(error) = result {
            self.inner.store.mark_degraded();
            tracing::warn!(call_id = %self.inner.call_id, %error, "{message}");
        }
    }
}

fn started_at_ms(started: Instant, offset_ms: i64) -> i64 {
    crate::time::now_ms().saturating_sub(elapsed_ms(started).saturating_sub(offset_ms))
}

fn elapsed_ms(started: Instant) -> i64 {
    saturating::i64_from_u128(started.elapsed().as_millis())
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
        crate::Error::Cancelled | crate::Error::Timeout(_) => "cancelled",
        crate::Error::Storage(_) => "store",
        _ => "internal",
    }
}

#[cfg(test)]
mod tests {
    use crate::calls::{CallStatus, CallStore, NewLlmCall};

    use super::*;

    fn sample(call_id: &str) -> NewLlmCall {
        NewLlmCall {
            call_id: call_id.into(),
            run_id: "run".into(),
            conversation_id: "conversation".into(),
            provider_call_index: 0,
            model_hash: "custom:test-provider/model".into(),
            provider_type: "custom".into(),
            provider_url: "custom://test-provider".into(),
            request_type: "custom".into(),
            request_url: "custom://test-provider".into(),
            model_id: "model".into(),
            display_name: "Model".into(),
            reasoning_effort: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        }
    }

    #[tokio::test]
    async fn dropping_an_unfinished_call_guard_marks_the_call_cancelled() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let recorder = CallRecorder::start(store.clone(), sample("cancel-on-drop")).await;
        drop(recorder.cancel_on_drop());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let call = store.llm_call("cancel-on-drop").await.unwrap();
            let Some(status) = call.map(|call| call.status) else {
                tokio::task::yield_now().await;
                continue;
            };
            if status == CallStatus::Cancelled {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "unfinished recorder stayed running after its stream was dropped"
            );
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn events_record_timing_usage_and_completion() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let recorder = CallRecorder::start(store.clone(), sample("events")).await;
        recorder
            .event(&ModelEvent::ThinkingStart { summarized: false })
            .await;
        recorder.event(&ModelEvent::TextDelta("hello".into())).await;
        recorder
            .event(&ModelEvent::Usage(crate::model::Usage {
                input_tokens: Some(8),
                output_tokens: Some(2),
                total_tokens: Some(10),
                ..Default::default()
            }))
            .await;
        recorder.event(&ModelEvent::Done(FinishReason::Stop)).await;
        recorder.event(&ModelEvent::TextDelta("late".into())).await;
        recorder
            .event(&ModelEvent::Usage(crate::model::Usage {
                input_tokens: Some(99),
                ..Default::default()
            }))
            .await;
        recorder
            .event(&ModelEvent::Done(FinishReason::Length))
            .await;
        let call = store.llm_call("events").await.unwrap().unwrap();
        assert_eq!(call.status, CallStatus::Completed);
        assert_eq!(call.finish_reason.as_deref(), Some("stop"));
        assert_eq!(call.input_tokens, Some(8));
        assert!(call.ttfr_ms.is_some());
        assert!(call.ttft_ms.is_some());
    }

    #[tokio::test]
    async fn standard_mode_keeps_metrics_without_payloads() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let recorder = CallRecorder::start(store.clone(), sample("metrics")).await;
        recorder
            .request(
                serde_json::json!({"content-type": "application/json"}),
                &serde_json::json!({"model": "test"}),
            )
            .await;
        recorder.response_headers(200).await;
        recorder.response_chunk(b"data: [DONE]\n\n").await;
        recorder.completed(FinishReason::Stop).await;
        assert!(store.llm_call_request("metrics").await.unwrap().is_none());
        assert_eq!(
            store.llm_call_chunks("metrics").await.unwrap(),
            Vec::<crate::calls::LlmCallResponseChunk>::new()
        );
        let call = store.llm_call("metrics").await.unwrap().unwrap();
        assert_eq!(call.http_status, Some(200));
        assert_eq!(call.response_bytes, 14);
        assert_eq!(call.response_chunk_count, 1);
        assert!(!call.detailed);
    }

    #[tokio::test]
    async fn failed_and_cancelled_are_terminal() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let recorder = CallRecorder::start(store.clone(), sample("failed")).await;
        recorder
            .failed(&crate::Error::Provider("boom".into()))
            .await;
        recorder.cancelled().await;
        let call = store.llm_call("failed").await.unwrap().unwrap();
        assert_eq!(call.status, CallStatus::Error);
        assert_eq!(call.error_kind.as_deref(), Some("provider"));
        assert_eq!(call.error_message.as_deref(), Some("boom"));
    }

    #[tokio::test]
    async fn snapshots_historical_cost_with_tiers_and_cache_write_1h_and_prefers_snapshot_in_view()
    {
        use crate::calls::CallRecord;
        use crate::providers::ModelPrice;

        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let recorder = CallRecorder::start(store.clone(), sample("costed")).await;
        recorder.set_price(Some(ModelPrice {
            input: 5.0,
            output: 25.0,
            cache_read: 0.5,
            cache_write: 6.25,
            cache_write_1h: Some(10.0),
            tiers: Vec::new(),
        }));
        recorder.set_cache_write_1h(100_000);
        // Anthropic-style exclusive input (context_input_tokens > input_tokens).
        recorder
            .usage(
                crate::model::Usage::new(Some(100_000), Some(10_000), Some(310_000))
                    .with_context_input(Some(300_000))
                    .with_cache_read(Some(100_000))
                    .with_cache_write(Some(100_000)),
            )
            .await;
        recorder.completed(FinishReason::Stop).await;

        // 0.1M * $5 ($0.50) + 0.01M * $25 ($0.25) + 0.1M * $0.5 ($0.05) + 0.1M * $10 ($1.00) = $1.80.
        let summary = store.llm_call("costed").await.unwrap().unwrap();
        let snapshotted = summary.estimated_cost_usd.expect("snapshotted cost");
        assert!(
            (snapshotted - 1.80).abs() < 1e-9,
            "expected $1.80, got {snapshotted}"
        );

        // Even if live price later changes (fallback = $99.0), CallRecord preserves $1.80.
        let view = CallRecord::from_summary(summary, Some(99.0));
        assert!(
            (view.estimated_cost_usd.unwrap() - 1.80).abs() < 1e-9,
            "snapshotted cost must take precedence over live fallback"
        );
        assert_eq!(
            view.context_input_tokens,
            Some(300_000),
            "CallRecord must expose context_input_tokens from usage JSON"
        );

        // Unpriced / legacy NULL rows fall back cleanly to the caller's fallback cost.
        let unpriced_recorder = CallRecorder::start(store.clone(), sample("unpriced")).await;
        unpriced_recorder.set_price(None);
        unpriced_recorder
            .usage(crate::model::Usage::new(Some(1000), Some(500), Some(1500)))
            .await;
        unpriced_recorder.completed(FinishReason::Stop).await;
        let unpriced_summary = store.llm_call("unpriced").await.unwrap().unwrap();
        assert_eq!(unpriced_summary.estimated_cost_usd, None);
        assert_eq!(
            CallRecord::from_summary(unpriced_summary.clone(), None).estimated_cost_usd,
            None
        );
        assert_eq!(
            CallRecord::from_summary(unpriced_summary, Some(0.12)).estimated_cost_usd,
            Some(0.12)
        );
    }

    fn chunk_observation(index: usize) -> Observation {
        Observation {
            data: format!("c-{index:02}").into_bytes(),
            elapsed_ms: i64::try_from(index).unwrap(),
        }
    }

    #[tokio::test]
    async fn sub_threshold_chunks_flush_in_order_on_close_and_ignore_late_or_empty_writes() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        store
            .set_detailed_logging(PayloadStorage::Detailed)
            .await
            .unwrap();
        let recorder = CallRecorder::start(store.clone(), sample("sub-threshold")).await;
        for part in ["first", "second", "tail"] {
            recorder.response_chunk(part.as_bytes()).await;
        }
        recorder.completed(FinishReason::Stop).await;
        recorder.response_chunk(b"late").await;
        let chunks = store.llm_call_chunks("sub-threshold").await.unwrap();
        let rows: Vec<_> = chunks
            .iter()
            .map(|chunk| (chunk.seq, chunk.data.as_str(), chunk.byte_count))
            .collect();
        assert_eq!(rows, [(0, "first", 5), (1, "second", 6), (2, "tail", 4)]);
        let call = store.llm_call("sub-threshold").await.unwrap().unwrap();
        assert!(call.detailed && !call.response_truncated && call.first_event_at_ms.is_some());
        assert_eq!((call.response_chunk_count, call.response_bytes), (3, 15));
        let idle = CallRecorder::start(store.clone(), sample("empty-stream")).await;
        idle.completed(FinishReason::Stop).await;
        let empty = store.llm_call_chunks("empty-stream").await.unwrap();
        assert_eq!(empty.len(), 0);
        let blank = store.llm_call("empty-stream").await.unwrap().unwrap();
        assert_eq!((blank.response_chunk_count, blank.response_bytes), (0, 0));
        assert!(blank.first_event_at_ms.is_none());
    }

    #[tokio::test]
    async fn writer_flushes_at_chunk_threshold_then_flushes_partial_tail_on_close() {
        let directory = tempfile::tempdir().unwrap();
        let store = CallStore::at(directory.path().join("calls.db"));
        let id = "threshold-tail";
        let mut call = sample(id);
        call.detailed = true;
        store.start_llm_call(&call).await.unwrap();
        let (sender, receiver) = mpsc::channel(OBSERVATION_QUEUE);
        let mut writer = ObservationWriter::new(
            store.clone(),
            id.into(),
            PayloadStorage::Detailed,
            Instant::now(),
            receiver,
        );
        let limit = MAX_BUFFERED_CHUNKS;
        for index in 0..limit - 1 {
            writer.record(chunk_observation(index)).await;
        }
        assert_eq!(writer.chunks.len(), limit - 1);
        assert_eq!(store.llm_call_chunks(id).await.unwrap().len(), 0);
        writer.record(chunk_observation(limit - 1)).await;
        assert_eq!(writer.chunks.len(), 0);
        assert_eq!((writer.bytes, writer.first_chunk_at), (0, None));
        assert_eq!(store.llm_call_chunks(id).await.unwrap().len(), limit);
        let handle = tokio::spawn(writer.run());
        let total = limit + 3;
        for index in limit..total {
            assert!(sender.send(chunk_observation(index)).await.is_ok());
        }
        drop(sender);
        handle.await.unwrap();
        let chunks = store.llm_call_chunks(id).await.unwrap();
        assert_eq!(chunks.len(), total);
        for (index, chunk) in chunks.iter().enumerate() {
            let text = format!("c-{index:02}");
            assert_eq!(chunk.seq, i64::try_from(index).unwrap());
            assert_eq!(chunk.data, text);
            assert_eq!(chunk.byte_count, i64::try_from(text.len()).unwrap());
        }
        let expected_bytes: i64 = chunks.iter().map(|chunk| chunk.byte_count).sum();
        let summary = store.llm_call(id).await.unwrap().unwrap();
        assert_eq!(summary.response_chunk_count, i64::try_from(total).unwrap());
        assert_eq!(summary.response_bytes, expected_bytes);
        assert!(summary.first_event_at_ms.is_some() && !summary.response_truncated);
    }
}
