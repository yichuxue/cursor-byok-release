//! Owns one client-loop inference stream per Cursor request ID.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{Arc, Weak},
    time::Duration,
};

use axum::http::HeaderMap;
use bytes::Bytes;
use futures_util::{StreamExt, future::Shared};
use parking_lot::Mutex;
use prost::Message;
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Mutex as AsyncMutex, Notify, mpsc, watch},
    task::JoinSet,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Result,
    backend::catalog::{OfficialCatalog, OfficialSlug},
    calls::{CallRecorder, CallStore, NewLlmCall, provider_request_url},
    harness::{self, GrokSideCallModels},
    loop_service::{
        connect_frames::{ConnectCode, static_error_end_stream},
        handshake::{AskQuestionSettings, SubagentMode, agent_mode_configs},
        knowledge::KnowledgeService,
        model_vendor::{self, LocalModel},
        options::{Options, RunOptions},
        output::OutputHub,
        overflow, project,
        response_info::{ResponseEncoder, stream_response},
        run_ready, subagent_models,
        upstream_sse::RecorderCancelGuard,
    },
    model::{CUSTOM_MODEL_ID_PREFIX, CatalogModel, ModelInvocation, ModelLatency},
    protocol::{
        self,
        proto::{agent::v1 as agent, inference::v1 as pb},
    },
    provider::{FinishReason, ModelEvent},
    providers::ProviderStore,
    saturating,
};

const DISCONNECTED_RUN_GRACE: Duration = Duration::from_secs(300);
/// How long a completed local run retains its route and [`OutputHub`] replay
/// history after `FinishRun` so late or reconnecting `RunInferenceSSE` readers
/// can still replay the full stream before the run is reaped.
const FINISHED_TTL: Duration = Duration::from_secs(300);
/// How long `RunInferenceSSE` waits for `BidiAppend` to record a route, and
/// how long a local Run may exist with no SSE subscriber. Matches Cursor's
/// `StallDetector` default `failTimeoutMs` (30 s): past that the client has
/// already given up, so hanging here only leaks the serve task and any
/// in-flight plugin HTTP.
const RUN_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `AppendInbox` waits for a missing `BidiAppend` sequence gap before
/// terminating the run with a Connect `invalid_argument` error instead of
/// hanging forever emitting heartbeats.
const APPEND_GAP_TIMEOUT: Duration = Duration::from_secs(30);
/// Cursor's local-loop `StallDetector` resets only on inbound server frames
/// (default `failTimeoutMs` is 30 s). Emitting heartbeats at 10 s matches
/// Cursor's `SERVER_HEARTBEAT_INTERVAL_MS` so slow TTFT or long local tools do
/// not cut the run.
const SERVER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
/// Client frames a run may buffer before `BidiAppend` starts waiting on the
/// consumer, so a slow turn applies backpressure instead of growing without end.
const RUN_INPUT_QUEUE_FRAMES: usize = 64;
/// Cursor's `BidiBaseTransport` allows up to `BIDI_APPEND_WINDOW` (32)
/// unacknowledged `BidiAppend` RPCs in flight at once, so frames after
/// `RunReady` (such as a small `ClientHeartbeat` or `FinishRun` overtaking a
/// large `InvokeModel`, or a retried request) can arrive out of order. Keep
/// double that window while still rejecting unbounded sequence jumps.
const MAX_APPEND_REORDER_WINDOW: i64 = 64;
/// How many delivered frame SHA-256 digests are kept to distinguish idempotent
/// `BidiAppend` retries from conflicting duplicate payloads.
const DELIVERED_DIGEST_HISTORY: usize = 1_024;
/// How long a failed handshake error is remembered so a waiting or late
/// `RunInferenceSSE` fails immediately instead of waiting 30s.
const HANDSHAKE_FAILURE_TTL: Duration = Duration::from_secs(15);
const MAX_HANDSHAKE_FAILURES: usize = 1_024;
/// Maximum lifetime of an unclosed `InferenceRoute::Upstream` route entry
/// before it is swept on subsequent run starts, preventing unbounded growth
/// if a client never opens `RunInferenceSSE` or never sends `FinishRun`.
const UPSTREAM_ROUTE_TTL: Duration = Duration::from_hours(1);
/// How long a closed legacy `RunSSE` rendezvous slot waits for an in-flight
/// `BidiAppend(0)` to attach and replay its terminal outcome before sweeping.
const LEGACY_CLOSED_SLOT_TTL: Duration = Duration::from_secs(60);
const OFFICIAL_CURSOR_ORIGIN: &str = "https://api2.cursor.sh";
const OFFICIAL_RUN_INFERENCE_SSE_PATH: &str = "/aiserver.v1.InferenceService/RunInferenceSSE";
const OFFICIAL_AGENT_RUN_SSE_PATH: &str = "/agent.v1.AgentService/RunSSE";
/// The `RunInferenceInvocationError` codes Cursor reads: 13 is an internal
/// failure, 3 is a rejected argument, matching gRPC's own numbering.
const INVOCATION_CODE_INTERNAL: i32 = 13;
const INVOCATION_CODE_INVALID_ARGUMENT: i32 = 3;

struct FailedHandshake {
    error: Arc<Error>,
    expires_at: Instant,
}

struct UpstreamEntry {
    started: Instant,
    token: u64,
    recorder: Option<CallRecorder>,
    unclaimed_cancel: Option<RecorderCancelGuard>,
}

#[derive(Clone, Debug)]
enum LegacyOutcome {
    Completed(FinishReason),
    Failed(String),
    Cancelled,
}

#[derive(Debug)]
enum LegacySlotState {
    Waiting {
        status: Option<u16>,
        outcome: Option<LegacyOutcome>,
        closed_at: Option<Instant>,
    },
    Attached {
        recorder: CallRecorder,
        cancel: Option<RecorderCancelGuard>,
        pending_status: Option<u16>,
    },
}

struct LegacySlotEntry {
    started: Instant,
    token: u64,
    slot: Arc<Mutex<LegacySlotState>>,
}

struct LegacySlotCleanup {
    upstream: Weak<Mutex<UpstreamTracking>>,
    request_id: String,
    token: u64,
}

impl LegacySlotCleanup {
    fn remove(self) {
        let Some(upstream) = self.upstream.upgrade() else {
            return;
        };
        let mut tracking = upstream.lock();
        if tracking
            .legacy_slots
            .get(&self.request_id)
            .is_some_and(|entry| entry.token == self.token)
        {
            tracking.legacy_slots.remove(&self.request_id);
        }
    }
}

/// Rendezvous handle owned by an active legacy `AgentService/RunSSE` stream.
///
/// If `RunSSE` runs ahead of `BidiAppend(0)`, HTTP status and terminal outcome
/// are buffered until `start_legacy_upstream_call` attaches the `CallRecorder`.
/// Dropping an unfinished handle cancels the attached recorder (or marks the
/// waiting slot cancelled for late attachment).
pub(crate) struct LegacyStreamHandle {
    slot: Arc<Mutex<LegacySlotState>>,
    cleanup: Option<LegacySlotCleanup>,
}

impl std::fmt::Debug for LegacyStreamHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyStreamHandle")
            .finish_non_exhaustive()
    }
}

impl LegacyStreamHandle {
    pub(crate) fn is_finished(&self) -> bool {
        match &*self.slot.lock() {
            LegacySlotState::Waiting { outcome, .. } => outcome.is_some(),
            LegacySlotState::Attached { recorder, .. } => recorder.is_finished(),
        }
    }

    pub(crate) async fn response_headers(&self, status: u16) {
        let attached = {
            let mut state = self.slot.lock();
            match &mut *state {
                LegacySlotState::Waiting {
                    status: observed, ..
                } => {
                    *observed = Some(status);
                    None
                }
                LegacySlotState::Attached {
                    recorder,
                    pending_status,
                    ..
                } => {
                    *pending_status = None;
                    Some(recorder.clone())
                }
            }
        };
        if let Some(recorder) = attached {
            recorder.response_headers(status).await;
        }
    }

    pub(crate) async fn completed(&self, reason: FinishReason) {
        let attached = {
            let mut state = self.slot.lock();
            match &mut *state {
                LegacySlotState::Waiting { outcome, .. } => {
                    if outcome.is_none() {
                        *outcome = Some(LegacyOutcome::Completed(reason));
                    }
                    None
                }
                LegacySlotState::Attached {
                    recorder,
                    pending_status,
                    ..
                } => Some((recorder.clone(), pending_status.take())),
            }
        };
        if let Some((recorder, pending_status)) = attached {
            if let Some(status) = pending_status {
                recorder.response_headers(status).await;
            }
            recorder.completed(reason).await;
        }
    }

    pub(crate) async fn failed(&self, error: &Error) {
        let attached = {
            let mut state = self.slot.lock();
            match &mut *state {
                LegacySlotState::Waiting { outcome, .. } => {
                    if outcome.is_none() {
                        *outcome = Some(if matches!(error, Error::Cancelled) {
                            LegacyOutcome::Cancelled
                        } else {
                            LegacyOutcome::Failed(error.to_string())
                        });
                    }
                    None
                }
                LegacySlotState::Attached {
                    recorder,
                    pending_status,
                    ..
                } => Some((recorder.clone(), pending_status.take())),
            }
        };
        if let Some((recorder, pending_status)) = attached {
            if let Some(status) = pending_status {
                recorder.response_headers(status).await;
            }
            recorder.failed(error).await;
        }
    }
}

impl Drop for LegacyStreamHandle {
    fn drop(&mut self) {
        let (cancel, remove_slot) = {
            let mut state = self.slot.lock();
            match &mut *state {
                LegacySlotState::Waiting {
                    outcome, closed_at, ..
                } => {
                    if outcome.is_none() {
                        *outcome = Some(LegacyOutcome::Cancelled);
                    }
                    *closed_at = Some(Instant::now());
                    (None, false)
                }
                LegacySlotState::Attached { cancel, .. } => (cancel.take(), true),
            }
        };
        if remove_slot && let Some(cleanup) = self.cleanup.take() {
            cleanup.remove();
        }
        drop(cancel);
    }
}

async fn apply_legacy_outcome(recorder: &CallRecorder, outcome: LegacyOutcome) {
    match outcome {
        LegacyOutcome::Completed(reason) => recorder.completed(reason).await,
        LegacyOutcome::Failed(message) => recorder.failed(&Error::Provider(message)).await,
        LegacyOutcome::Cancelled => recorder.cancelled().await,
    }
}

#[derive(Default)]
struct UpstreamTracking {
    next_token: u64,
    entries: HashMap<String, UpstreamEntry>,
    legacy_slots: HashMap<String, LegacySlotEntry>,
}

impl UpstreamTracking {
    fn sweep_expired(&mut self, routes: &mut HashMap<String, InferenceRoute>, now: Instant) {
        self.entries.retain(|id, entry| {
            let keep = now.saturating_duration_since(entry.started) < UPSTREAM_ROUTE_TTL;
            if !keep && matches!(routes.get(id), Some(InferenceRoute::Upstream)) {
                routes.remove(id);
            }
            keep
        });
        self.legacy_slots.retain(|_, entry| {
            let state = entry.slot.lock();
            match &*state {
                LegacySlotState::Waiting {
                    closed_at: Some(closed),
                    ..
                } => now.saturating_duration_since(*closed) < LEGACY_CLOSED_SLOT_TTL,
                LegacySlotState::Waiting {
                    closed_at: None, ..
                }
                | LegacySlotState::Attached { .. } => {
                    now.saturating_duration_since(entry.started) < UPSTREAM_ROUTE_TTL
                }
            }
        });
    }
}

#[derive(Clone)]
pub(crate) struct InferenceService {
    state: Arc<Mutex<HashMap<String, InferenceRoute>>>,
    upstream: Arc<Mutex<UpstreamTracking>>,
    pending: Arc<Mutex<HashMap<String, RouteDecision>>>,
    failures: Arc<Mutex<HashMap<String, FailedHandshake>>>,
    changed: Arc<Notify>,
    providers: ProviderStore,
    knowledge: KnowledgeService,
    calls: CallStore,
    official_catalog: OfficialCatalog,
    default_model: watch::Receiver<Option<String>>,
    hide_official_models: watch::Receiver<bool>,
    auto_review_model: watch::Receiver<Option<String>>,
    ask_question: watch::Receiver<AskQuestionSettings>,
    subagent_mode: watch::Receiver<SubagentMode>,
    grok_side_call_models: watch::Receiver<GrokSideCallModels>,
}

type RouteDecision = Shared<tokio::sync::oneshot::Receiver<Result<InferenceRoute, Arc<Error>>>>;

/// Only the first start owns this entry. Dropping its future removes the entry
/// and closes the channel, so existing followers fail rather than leaking upstream.
struct Resolving<'a> {
    service: &'a InferenceService,
    id: &'a str,
}

impl Drop for Resolving<'_> {
    fn drop(&mut self) {
        self.service.pending.lock().remove(self.id);
    }
}

async fn decision(waiting: RouteDecision) -> Result<InferenceRoute> {
    waiting
        .await
        .map_err(|_| Error::Cancelled)?
        .map_err(|error| route_error(&error))
}

// Preserve the HTTP classification of start validation and plugin lookup for
// concurrent requests; the general application error is not Clone.
fn route_error(error: &Error) -> Error {
    match error {
        Error::NotFound(message) => Error::NotFound(message.clone()),
        Error::Protocol(message) => Error::Protocol(message.clone()),
        other => Error::Runtime(other.to_string()),
    }
}

impl std::fmt::Debug for InferenceService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InferenceService")
            .finish_non_exhaustive()
    }
}

/// Where one Cursor request is served: a run this app owns, or Cursor itself.
#[derive(Clone)]
pub(crate) enum InferenceRoute {
    Local(Arc<Run>),
    Upstream,
}

impl std::fmt::Debug for InferenceRoute {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(_) => formatter.write_str("Local(..)"),
            Self::Upstream => formatter.write_str("Upstream"),
        }
    }
}

/// One client-loop inference run: its input channel, output hub, sequence inbox,
/// model options, subscriptions and cancellation.
pub(crate) struct Run {
    input: mpsc::Sender<pb::RunInferenceClientMessage>,
    output: Arc<OutputHub>,
    inbox: AsyncMutex<AppendInbox>,
    subscriptions: Mutex<Subscriptions>,
    cancellation: CancellationToken,
    options: RunOptions,
}

struct PendingFrame {
    message: pb::RunInferenceClientMessage,
    digest: [u8; 32],
}

struct AppendInbox {
    next: i64,
    pending: BTreeMap<i64, PendingFrame>,
    /// Sliding window of SHA-256 digests for the last [`DELIVERED_DIGEST_HISTORY`]
    /// delivered sequence numbers, oldest first.
    delivered: VecDeque<[u8; 32]>,
    /// Digests of buffered frames discarded when input closed, so idempotent
    /// retries of already-acknowledged frames still succeed while conflicting
    /// payloads fail.
    acked_at_close: HashMap<i64, [u8; 32]>,
    /// Active missing sequence number and the instant its gap opened.
    gap_since: Option<(i64, Instant)>,
    gap_tx: watch::Sender<Option<Instant>>,
}

impl AppendInbox {
    fn new() -> (Self, watch::Receiver<Option<Instant>>) {
        let (gap_tx, gap_rx) = watch::channel(None);
        (
            Self {
                next: 0,
                pending: BTreeMap::new(),
                delivered: VecDeque::new(),
                acked_at_close: HashMap::new(),
                gap_since: None,
                gap_tx,
            },
            gap_rx,
        )
    }

    fn record_delivered(&mut self, digest: [u8; 32]) {
        if self.delivered.len() == DELIVERED_DIGEST_HISTORY {
            self.delivered.pop_front();
        }
        self.delivered.push_back(digest);
        self.next = self.next.saturating_add(1);
    }

    fn missing_seqno(&self) -> Option<i64> {
        for (expected, actual) in (self.next..).zip(self.pending.keys()) {
            if expected != *actual {
                return Some(expected);
            }
        }
        None
    }

    fn sync_gap(&mut self) {
        let missing = self.missing_seqno();
        match (missing, self.gap_since) {
            (Some(seq), Some((prev, _))) if seq == prev => {}
            (Some(seq), _) => {
                let now = Instant::now();
                self.gap_since = Some((seq, now));
                self.gap_tx.send_replace(Some(now + APPEND_GAP_TIMEOUT));
            }
            (None, Some(_)) => {
                self.gap_since = None;
                self.gap_tx.send_replace(None);
            }
            (None, None) => {}
        }
    }

    fn check_duplicate(&self, seqno: i64, digest: [u8; 32]) -> Result<bool> {
        if seqno < self.next {
            let distance = self.next.saturating_sub(seqno);
            let distance = usize::try_from(distance).ok();
            let Some(index) = distance.and_then(|dist| self.delivered.len().checked_sub(dist))
            else {
                return Err(Error::Protocol(format!(
                    "RunInference sequence {seqno} too old to verify"
                )));
            };
            if self.delivered[index] == digest {
                return Ok(true);
            }
            return Err(Error::Protocol(format!(
                "RunInference sequence {seqno} has conflicting content"
            )));
        }
        if let Some(existing) = self.pending.get(&seqno) {
            if existing.digest == digest {
                return Ok(true);
            }
            return Err(Error::Protocol(format!(
                "RunInference sequence {seqno} has conflicting content"
            )));
        }
        if let Some(&existing) = self.acked_at_close.get(&seqno) {
            if existing == digest {
                return Ok(true);
            }
            return Err(Error::Protocol(format!(
                "RunInference sequence {seqno} has conflicting content"
            )));
        }
        Ok(false)
    }

    fn discard_payloads(&mut self) {
        for (seqno, frame) in std::mem::take(&mut self.pending) {
            self.acked_at_close.insert(seqno, frame.digest);
        }
        self.gap_since = None;
        self.gap_tx.send_replace(None);
    }
}

#[derive(Default)]
struct Subscriptions {
    active: usize,
    generation: u64,
}

/// Keeps a run alive while a client stream is attached; dropping the last one starts the disconnect grace timer.
pub(crate) struct Subscription {
    service: InferenceService,
    request_id: String,
    run: Arc<Run>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let Some(generation) = self.run.detach_subscriber() else {
            return;
        };
        let state = Arc::downgrade(&self.service.state);
        let run = Arc::downgrade(&self.run);
        // `Drop` hands the guard the id by move so no copy of the key is made.
        let request_id = std::mem::take(&mut self.request_id);
        tokio::spawn(async move {
            tokio::time::sleep(DISCONNECTED_RUN_GRACE).await;
            let (Some(state), Some(run)) = (state.upgrade(), run.upgrade()) else {
                return;
            };
            expire_local(&state, &request_id, &run, generation);
        });
    }
}

/// Removes an upstream route from [`InferenceService`] when the associated
/// `RunInferenceSSE` stream completes, errors, or is dropped without `FinishRun`.
#[derive(Debug)]
pub(crate) struct UpstreamSubscription {
    service: InferenceService,
    request_id: String,
    token: Option<u64>,
    recorder: Option<CallRecorder>,
    cancel: Option<RecorderCancelGuard>,
}

impl UpstreamSubscription {
    pub(crate) fn take_recorder(&mut self) -> (Option<CallRecorder>, Option<RecorderCancelGuard>) {
        (self.recorder.take(), self.cancel.take())
    }
}

impl Drop for UpstreamSubscription {
    fn drop(&mut self) {
        let removed = {
            let mut routes = self.service.state.lock();
            let mut upstream = self.service.upstream.lock();
            let matches_instance = match (self.token, upstream.entries.get(&self.request_id)) {
                (Some(expected), Some(entry)) => entry.token == expected,
                (None, None) => true,
                _ => false,
            };
            if matches_instance {
                if matches!(routes.get(&self.request_id), Some(InferenceRoute::Upstream)) {
                    routes.remove(&self.request_id);
                }
                upstream.entries.remove(&self.request_id)
            } else {
                None
            }
        };
        drop(removed);
    }
}

struct ServeContext {
    output: Arc<OutputHub>,
    providers: ProviderStore,
    calls: CallStore,
    run_id: String,
    conversation_id: String,
    model_id: String,
    model: Option<LocalModel>,
    official: Vec<OfficialSlug>,
    auto_review_active: bool,
    ask_question: AskQuestionSettings,
    subagent_mode: SubagentMode,
    grok_side_call_models: GrokSideCallModels,
    knowledge: KnowledgeService,
    state: Arc<Mutex<HashMap<String, InferenceRoute>>>,
    run: Weak<Run>,
}

impl InferenceService {
    /// The service over custom providers, the rule store and the call log,
    /// with local Auto-Review classification disabled and default `AskQuestion` settings.
    #[cfg(test)]
    pub fn new(providers: ProviderStore, knowledge: KnowledgeService, calls: CallStore) -> Self {
        let (_, default_model) = watch::channel(None);
        let (_, hide_official_models) = watch::channel(false);
        let (_, auto_review_model) = watch::channel(None);
        let (_, ask_question) = watch::channel(AskQuestionSettings::default());
        let (_, subagent_mode) = watch::channel(SubagentMode::default());
        let (_, grok_side_call_models) = watch::channel(GrokSideCallModels::default());
        Self::with_settings(
            providers,
            knowledge,
            calls,
            default_model,
            hide_official_models,
            auto_review_model,
            ask_question,
            subagent_mode,
            grok_side_call_models,
        )
    }

    /// The service over custom providers, the rule store, the call log, and
    /// live subscriptions to the default BYOK model, official-model visibility,
    /// Auto-Review model, `AskQuestion`, subagent mode, and Grok CLI side-call
    /// model overrides.
    #[expect(
        clippy::too_many_arguments,
        reason = "wires shared runtime stores and live settings channels once at startup"
    )]
    pub fn with_settings(
        providers: ProviderStore,
        knowledge: KnowledgeService,
        calls: CallStore,
        default_model: watch::Receiver<Option<String>>,
        hide_official_models: watch::Receiver<bool>,
        auto_review_model: watch::Receiver<Option<String>>,
        ask_question: watch::Receiver<AskQuestionSettings>,
        subagent_mode: watch::Receiver<SubagentMode>,
        grok_side_call_models: watch::Receiver<GrokSideCallModels>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(HashMap::new())),
            upstream: Arc::new(Mutex::new(UpstreamTracking::default())),
            pending: Arc::default(),
            failures: Arc::new(Mutex::new(HashMap::new())),
            changed: Arc::new(Notify::new()),
            providers,
            knowledge,
            calls,
            official_catalog: OfficialCatalog::new(),
            default_model,
            hide_official_models,
            auto_review_model,
            ask_question,
            subagent_mode,
            grok_side_call_models,
        }
    }

    /// Attaches a live default BYOK model channel in tests.
    #[cfg(test)]
    #[must_use]
    pub fn with_default_model(mut self, default_model: watch::Receiver<Option<String>>) -> Self {
        self.default_model = default_model;
        self
    }

    /// Attaches a live `hide_official_models` channel in tests.
    #[cfg(test)]
    #[must_use]
    pub fn with_hide_official_models(
        mut self,
        hide_official_models: watch::Receiver<bool>,
    ) -> Self {
        self.hide_official_models = hide_official_models;
        self
    }

    /// Attaches a shared token-scoped [`OfficialCatalog`] to this service.
    #[must_use]
    pub fn with_official_catalog(mut self, official_catalog: OfficialCatalog) -> Self {
        self.official_catalog = official_catalog;
        self
    }

    /// The route recorded for `request_id`, if any.
    pub fn route(&self, request_id: &str) -> Option<InferenceRoute> {
        self.state.lock().get(request_id).cloned()
    }

    /// Records a handshake failure for `request_id` and wakes any waiting
    /// `RunInferenceSSE` reader immediately so it fails right away instead of
    /// hanging for 30 seconds.
    pub fn fail_handshake(&self, request_id: &str, error: &Error) {
        if request_id.is_empty() || self.route(request_id).is_some() {
            return;
        }
        let now = Instant::now();
        let mut failures = self.failures.lock();
        if failures.len() >= MAX_HANDSHAKE_FAILURES {
            failures.retain(|_, entry| entry.expires_at > now);
        }
        if failures.len() >= MAX_HANDSHAKE_FAILURES && !failures.contains_key(request_id) {
            return;
        }
        failures.insert(
            request_id.to_owned(),
            FailedHandshake {
                error: Arc::new(route_error(error)),
                expires_at: now + HANDSHAKE_FAILURE_TTL,
            },
        );
        drop(failures);
        self.changed.notify_waiters();
    }

    fn take_handshake_failure(&self, request_id: &str) -> Option<Error> {
        let mut failures = self.failures.lock();
        let entry = failures.remove(request_id)?;
        (entry.expires_at > Instant::now()).then(|| route_error(&entry.error))
    }

    /// Waits until `request_id` has a route or records a handshake failure.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Protocol`] if `request_id` is empty, propagates any
    /// immediate `begin()` handshake error, or times out after
    /// [`RUN_HANDSHAKE_TIMEOUT`].
    pub async fn wait_route(&self, request_id: &str) -> Result<InferenceRoute> {
        if request_id.is_empty() {
            return Err(Error::Protocol(
                "RunInference request_id is required".into(),
            ));
        }
        tokio::time::timeout(RUN_HANDSHAKE_TIMEOUT, async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some(route) = self.followup_route(request_id).await? {
                    return Ok(route);
                }
                if let Some(error) = self.take_handshake_failure(request_id) {
                    return Err(error);
                }
                changed.await;
            }
        })
        .await
        .map_err(|_| {
            Error::Timeout(format!(
                "RunInferenceSSE waited for BidiAppend route {request_id} for {}s",
                RUN_HANDSHAKE_TIMEOUT.as_secs()
            ))
        })?
    }

    /// A shared Bidi frame with no start only belongs to us if its id has
    /// already been claimed. Never wait for unrelated protocols' ids.
    pub async fn followup_route(&self, request_id: &str) -> Result<Option<InferenceRoute>> {
        let waiting = {
            let pending = self.pending.lock();
            match pending.get(request_id) {
                Some(waiting) => waiting.clone(),
                None => return Ok(self.route(request_id)),
            }
        };
        decision(waiting).await.map(Some)
    }

    #[cfg(test)]
    async fn begin_with(
        &self,
        request_id: &str,
        resolve: impl std::future::Future<Output = Result<InferenceRoute>>,
    ) -> Result<InferenceRoute> {
        self.begin_with_resolved(request_id, async move {
            resolve.await.map(|route| (route, None))
        })
        .await
    }

    async fn begin_with_resolved(
        &self,
        request_id: &str,
        resolve: impl std::future::Future<
            Output = Result<(InferenceRoute, Option<(CallRecorder, RecorderCancelGuard)>)>,
        >,
    ) -> Result<InferenceRoute> {
        use futures_util::FutureExt;
        let claim = {
            let mut pending = self.pending.lock();
            if let Some(route) = self.route(request_id) {
                return Ok(route);
            }
            match pending.entry(request_id.into()) {
                std::collections::hash_map::Entry::Occupied(entry) => Err(entry.get().clone()),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let (publish, waiting) = tokio::sync::oneshot::channel();
                    entry.insert(waiting.shared());
                    Ok(publish)
                }
            }
        };
        let publish = match claim {
            Ok(publish) => publish,
            Err(waiting) => return decision(waiting).await,
        };
        let _claim = Resolving {
            service: self,
            id: request_id,
        };
        self.changed.notify_waiters();
        let resolved = resolve.await;
        let result = match resolved {
            Ok((route, upstream_call)) => {
                self.failures.lock().remove(request_id);
                let now = Instant::now();
                let replaced = {
                    let mut routes = self.state.lock();
                    let mut upstream = self.upstream.lock();
                    upstream.sweep_expired(&mut routes, now);
                    routes.insert(request_id.into(), route.clone());
                    match &route {
                        InferenceRoute::Upstream => {
                            upstream.next_token = upstream.next_token.wrapping_add(1);
                            let token = upstream.next_token;
                            let (recorder, unclaimed_cancel) = match upstream_call {
                                Some((recorder, cancel)) => (Some(recorder), Some(cancel)),
                                None => (None, None),
                            };
                            upstream.entries.insert(
                                request_id.into(),
                                UpstreamEntry {
                                    started: now,
                                    token,
                                    recorder,
                                    unclaimed_cancel,
                                },
                            )
                        }
                        InferenceRoute::Local(_) => upstream.entries.remove(request_id),
                    }
                };
                drop(replaced);
                self.changed.notify_waiters();
                Ok(route)
            }
            Err(error) => {
                self.fail_handshake(request_id, &error);
                Err(error)
            }
        };
        let _ = publish.send(
            result
                .as_ref()
                .cloned()
                .map_err(|error| Arc::new(route_error(error))),
        );
        result
    }

    /// Records the route for a run's first message using default (empty) headers.
    #[cfg(test)]
    pub async fn begin(
        &self,
        request_id: &str,
        message: &pb::RunInferenceClientMessage,
    ) -> Result<InferenceRoute> {
        self.begin_with_headers(request_id, message, &HeaderMap::new())
            .await
    }

    /// Records the route for a run's first message, starting a local run when
    /// the model is a configured custom provider model and protecting official
    /// Cursor slugs harvested for the caller's auth token.
    ///
    /// # Errors
    ///
    /// Fails when `message` does not start a run, required ids are missing,
    /// model selection is ambiguous, or a local-only token requests an unknown model.
    pub async fn begin_with_headers(
        &self,
        request_id: &str,
        message: &pb::RunInferenceClientMessage,
        headers: &HeaderMap,
    ) -> Result<InferenceRoute> {
        self.begin_with_resolved(request_id, async {
            let route = self.resolve_start(request_id, message, headers)?;
            let recorded = if matches!(route, InferenceRoute::Upstream)
                && let Some(pb::run_inference_client_message::Message::RunRequest(run)) =
                    message.message.as_ref()
            {
                let model_id = run
                    .requested_model
                    .as_ref()
                    .map(|model| model.model_id.as_str())
                    .filter(|id| !id.is_empty())
                    .unwrap_or("cursor");
                let request_url = official_request_url(headers, OFFICIAL_RUN_INFERENCE_SSE_PATH);
                Some(
                    self.start_official_call(
                        request_id,
                        &run.conversation_id,
                        model_id,
                        "cursor-run-sse",
                        &request_url,
                    )
                    .await,
                )
            } else {
                None
            };
            Ok((route, recorded))
        })
        .await
    }

    async fn start_official_call(
        &self,
        request_id: &str,
        conversation_id: &str,
        model_id: &str,
        request_type: &str,
        request_url: &str,
    ) -> (CallRecorder, RecorderCancelGuard) {
        let call_id = format!("cursor:{request_id}:{}", uuid::Uuid::new_v4().simple());
        let recorder = CallRecorder::start(
            self.calls.clone(),
            NewLlmCall {
                call_id,
                run_id: "cursor-official".to_owned(),
                conversation_id: conversation_id.to_owned(),
                provider_call_index: 0,
                model_hash: String::new(),
                provider_type: "cursor".to_owned(),
                provider_url: OFFICIAL_CURSOR_ORIGIN.to_owned(),
                request_type: request_type.to_owned(),
                request_url: request_url.to_owned(),
                model_id: model_id.to_owned(),
                display_name: model_id.to_owned(),
                reasoning_effort: None,
                fast: false,
                message_count: 0,
                tool_count: 0,
                detailed: false,
            },
        )
        .await;
        recorder.set_price(None);
        let cancel = RecorderCancelGuard::new(recorder.clone());
        (recorder, cancel)
    }

    fn register_legacy_recorder(
        &self,
        request_id: &str,
        recorder: &CallRecorder,
        cancel: RecorderCancelGuard,
    ) -> LegacyAttachAction {
        let now = Instant::now();
        let mut routes = self.state.lock();
        let mut upstream = self.upstream.lock();
        upstream.sweep_expired(&mut routes, now);
        if let Some(existing) = upstream
            .entries
            .get(request_id)
            .and_then(|entry| entry.recorder.clone())
        {
            return LegacyAttachAction::UseExisting {
                existing,
                loser_cancel: cancel,
            };
        }
        if let Some(entry) = upstream.legacy_slots.get(request_id) {
            let mut slot = entry.slot.lock();
            match &*slot {
                LegacySlotState::Attached {
                    recorder: existing, ..
                } => {
                    return LegacyAttachAction::UseExisting {
                        existing: existing.clone(),
                        loser_cancel: cancel,
                    };
                }
                LegacySlotState::Waiting {
                    status,
                    outcome,
                    closed_at,
                } => {
                    let observed_status = *status;
                    let observed_outcome = outcome.clone();
                    let already_closed = closed_at.is_some();
                    let (slot_cancel, replay_cancel, pending_status) = if observed_outcome.is_some()
                    {
                        (None, Some(cancel), None)
                    } else {
                        (Some(cancel), None, observed_status)
                    };
                    *slot = LegacySlotState::Attached {
                        recorder: recorder.clone(),
                        cancel: slot_cancel,
                        pending_status,
                    };
                    drop(slot);
                    if already_closed {
                        upstream.legacy_slots.remove(request_id);
                    }
                    return LegacyAttachAction::Replay {
                        status: observed_status,
                        outcome: observed_outcome,
                        cancel: replay_cancel,
                    };
                }
            }
        }
        upstream.next_token = upstream.next_token.wrapping_add(1);
        let token = upstream.next_token;
        upstream.entries.insert(
            request_id.to_owned(),
            UpstreamEntry {
                started: now,
                token,
                recorder: Some(recorder.clone()),
                unclaimed_cancel: Some(cancel),
            },
        );
        LegacyAttachAction::Inserted
    }

    /// Starts and tracks a `cursor_official` call record for a legacy
    /// `AgentService/RunSSE` run initiated through `BidiAppend`.
    pub async fn start_legacy_upstream_call(
        &self,
        request_id: &str,
        conversation_id: &str,
        model_id: &str,
        headers: &HeaderMap,
    ) -> CallRecorder {
        if let Some(existing) = self.upstream_recorder(request_id) {
            return existing;
        }
        let request_url = official_request_url(headers, OFFICIAL_AGENT_RUN_SSE_PATH);
        let (recorder, cancel) = self
            .start_official_call(
                request_id,
                conversation_id,
                model_id,
                "cursor-agent-sse",
                &request_url,
            )
            .await;
        match self.register_legacy_recorder(request_id, &recorder, cancel) {
            LegacyAttachAction::Inserted => recorder,
            LegacyAttachAction::UseExisting {
                existing,
                loser_cancel,
            } => {
                drop(loser_cancel);
                existing
            }
            LegacyAttachAction::Replay {
                status,
                outcome,
                cancel,
            } => {
                let _cancel = cancel;
                if let Some(code) = status {
                    recorder.response_headers(code).await;
                }
                if let Some(outcome) = outcome {
                    apply_legacy_outcome(&recorder, outcome).await;
                }
                recorder
            }
        }
    }

    /// Returns the active `cursor_official` call recorder for `request_id`, if any.
    pub fn upstream_recorder(&self, request_id: &str) -> Option<CallRecorder> {
        let upstream = self.upstream.lock();
        if let Some(recorder) = upstream
            .entries
            .get(request_id)
            .and_then(|entry| entry.recorder.clone())
        {
            return Some(recorder);
        }
        upstream
            .legacy_slots
            .get(request_id)
            .and_then(|entry| match &*entry.slot.lock() {
                LegacySlotState::Attached { recorder, .. } => Some(recorder.clone()),
                LegacySlotState::Waiting { .. } => None,
            })
    }

    /// Claims an existing legacy `AgentService/RunSSE` recorder or registers a
    /// waiting rendezvous slot when `RunSSE` arrives ahead of `BidiAppend(0)`.
    /// Returns `None` when `request_id` already belongs to a `RunInferenceSSE` route.
    pub fn claim_legacy_stream(&self, request_id: &str) -> Option<LegacyStreamHandle> {
        let now = Instant::now();
        let mut routes = self.state.lock();
        if routes.contains_key(request_id) {
            return None;
        }
        let mut upstream = self.upstream.lock();
        upstream.sweep_expired(&mut routes, now);
        drop(routes);
        upstream.next_token = upstream.next_token.wrapping_add(1);
        let token = upstream.next_token;
        let state = match upstream
            .entries
            .remove(request_id)
            .and_then(|entry| entry.recorder.map(|rec| (rec, entry.unclaimed_cancel)))
        {
            Some((recorder, unclaimed_cancel)) => {
                let cancel =
                    unclaimed_cancel.unwrap_or_else(|| RecorderCancelGuard::new(recorder.clone()));
                LegacySlotState::Attached {
                    recorder,
                    cancel: Some(cancel),
                    pending_status: None,
                }
            }
            None => LegacySlotState::Waiting {
                status: None,
                outcome: None,
                closed_at: None,
            },
        };
        let slot = Arc::new(Mutex::new(state));
        upstream.legacy_slots.insert(
            request_id.to_owned(),
            LegacySlotEntry {
                started: now,
                token,
                slot: Arc::clone(&slot),
            },
        );
        Some(LegacyStreamHandle {
            slot,
            cleanup: Some(LegacySlotCleanup {
                upstream: Arc::downgrade(&self.upstream),
                request_id: request_id.to_owned(),
                token,
            }),
        })
    }

    fn resolve_default_local_model(&self) -> Option<CatalogModel> {
        let local_models = self.providers.configured_models();
        let preferred = self.default_model.borrow().clone();
        crate::backend::catalog::select_default_local_model(&local_models, preferred.as_deref())
            .cloned()
    }

    /// Checks whether a model id resolves to a local BYOK model (including any
    /// `custom:` prefixed id) without letting BYOK display aliases hijack known
    /// official slugs or Cursor's `"default"` Auto sentinel. Used to prevent
    /// leaking local models on fallback `BidiAppend`.
    pub fn is_local_model(&self, model_id: &str, headers: &HeaderMap) -> Result<bool> {
        if model_id == "default" {
            return Ok(false);
        }
        if model_id.starts_with(CUSTOM_MODEL_ID_PREFIX) || self.providers.model(model_id).is_some()
        {
            return Ok(true);
        }
        let local_only = harness::request_uses_local_cursor_token(headers);
        let reserved = if local_only {
            HashSet::new()
        } else {
            let token = OfficialCatalog::token_key(headers);
            self.official_catalog.slug_set(token)
        };
        Ok(self.resolve_by_display_name(model_id, &reserved)?.is_some())
    }

    fn resolve_start(
        &self,
        request_id: &str,
        message: &pb::RunInferenceClientMessage,
        headers: &HeaderMap,
    ) -> Result<InferenceRoute> {
        let Some(pb::run_inference_client_message::Message::RunRequest(request)) =
            message.message.as_ref()
        else {
            return Err(Error::Protocol(
                "first RunInference message must start a run".into(),
            ));
        };
        let model_id = request
            .requested_model
            .as_ref()
            .map(|model| model.model_id.as_str())
            .filter(|model| !model.is_empty())
            .ok_or_else(|| Error::Protocol("RunInference model is required".into()))?;
        if request.conversation_id.is_empty() {
            return Err(Error::Protocol(
                "RunInference conversation ID is required".into(),
            ));
        }
        let local_only = harness::request_uses_local_cursor_token(headers);
        let token = OfficialCatalog::token_key(headers);
        let official = if local_only {
            Vec::new()
        } else {
            self.official_catalog.get(token)
        };
        let reserved = official_reserved(&official);

        let allow_default_byok = local_only || *self.hide_official_models.borrow();
        let configured = self.providers.model(model_id);
        let (model_id, configured) = match configured {
            Some(config) => (model_id.to_owned(), Some(config)),
            None if model_id.starts_with(CUSTOM_MODEL_ID_PREFIX) => (model_id.to_owned(), None),
            None if model_id == "default" => match allow_default_byok
                .then(|| self.resolve_default_local_model())
                .flatten()
            {
                Some(config) => {
                    tracing::info!(
                        request_id,
                        requested = model_id,
                        resolved = %config.id,
                        "resolved Cursor default model to configured BYOK model"
                    );
                    (config.id.clone(), Some(config))
                }
                None => (model_id.to_owned(), None),
            },
            None => match self.resolve_by_display_name(model_id, &reserved)? {
                Some(config) => {
                    tracing::info!(
                        request_id,
                        requested = model_id,
                        resolved = %config.id,
                        "resolved BYOK subagent model by display name"
                    );
                    (config.id.clone(), Some(config))
                }
                None => (model_id.to_owned(), None),
            },
        };
        let model_id = model_id.as_str();
        let local = configured.is_some() || model_id.starts_with(CUSTOM_MODEL_ID_PREFIX);
        if !local {
            if local_only {
                return Err(Error::Protocol(
                    "RunInference requires a configured local model".into(),
                ));
            }
            tracing::info!(
                request_id,
                model_id,
                "routing Cursor RunInference to Cursor upstream"
            );
            return Ok(InferenceRoute::Upstream);
        }
        let all_models = self.providers.configured_models();
        let normalized = normalize_run_request(request, &all_models, &reserved)?;
        let run_options = RunOptions::new(&normalized, model_id, (!local_only).then_some(token))?;
        Ok(self.spawn_local_run(
            request_id,
            request,
            model_id,
            configured,
            official,
            run_options,
        ))
    }

    fn spawn_local_run(
        &self,
        request_id: &str,
        request: &pb::RunInferenceRunRequest,
        model_id: &str,
        configured: Option<CatalogModel>,
        official: Vec<OfficialSlug>,
        run_options: RunOptions,
    ) -> InferenceRoute {
        let configured_auto_review = self.auto_review_model.borrow().clone();
        let auto_review_active = match configured_auto_review.as_deref() {
            Some(id) if self.providers.auto_review_model(id).is_some() => true,
            Some(id) => {
                tracing::warn!(
                    request_id,
                    auto_review_model = id,
                    "configured Auto-Review model is unavailable; classifier disabled for this run"
                );
                false
            }
            None => false,
        };
        tracing::info!(
            request_id,
            model_id,
            auto_review_active,
            "routing Cursor RunInference to BYOK provider"
        );
        let (sender, receiver) = mpsc::channel(RUN_INPUT_QUEUE_FRAMES);
        let (run, gap_rx) = Run::new(sender, run_options);
        tokio::spawn(serve(
            ServeContext {
                output: run.output_hub(),
                providers: self.providers.clone(),
                calls: self.calls.clone(),
                run_id: request_id.into(),
                conversation_id: request.conversation_id.clone(),
                model_id: model_id.into(),
                model: configured.map(|model| LocalModel {
                    display_name: model.display_name,
                    model_id: model.model_id,
                    provider_type: model.provider_type,
                }),
                official,
                auto_review_active,
                ask_question: self.ask_question.borrow().clone().normalize(),
                subagent_mode: *self.subagent_mode.borrow(),
                grok_side_call_models: self.grok_side_call_models.borrow().clone(),
                knowledge: self.knowledge.clone(),
                state: Arc::clone(&self.state),
                run: Arc::downgrade(&run),
            },
            receiver,
            gap_rx,
            run.cancellation(),
        ));
        InferenceRoute::Local(run)
    }

    /// Attaches a client stream to `run`, replaying output already emitted.
    pub fn subscribe(
        &self,
        request_id: String,
        run: Arc<Run>,
    ) -> (mpsc::Receiver<Bytes>, Subscription) {
        (
            run.attach_subscriber(),
            Subscription {
                service: self.clone(),
                request_id,
                run,
            },
        )
    }

    /// Tracks an active upstream `RunInferenceSSE` stream so its route is
    /// removed when the stream completes, errors, or disconnects without `FinishRun`.
    pub fn subscribe_upstream(&self, request_id: String) -> UpstreamSubscription {
        let (token, recorder, cancel) =
            self.upstream
                .lock()
                .entries
                .get_mut(&request_id)
                .map_or((None, None, None), |entry| {
                    (
                        Some(entry.token),
                        entry.recorder.clone(),
                        entry.unclaimed_cancel.take(),
                    )
                });
        UpstreamSubscription {
            service: self.clone(),
            request_id,
            token,
            recorder,
            cancel,
        }
    }

    /// Forgets a request id once its client said `FinishRun` (for upstream routes).
    pub fn finish(&self, request_id: &str) {
        let removed = {
            let mut routes = self.state.lock();
            if matches!(routes.get(request_id), Some(InferenceRoute::Upstream)) {
                routes.remove(request_id);
            }
            self.upstream.lock().entries.remove(request_id)
        };
        drop(removed);
    }

    fn resolve_by_display_name(
        &self,
        requested: &str,
        reserved: &HashSet<String>,
    ) -> Result<Option<CatalogModel>> {
        let models = self.providers.configured_models();
        let mut byok = subagent_models::models_from_catalog(&models);
        subagent_models::assign_slugs(&mut byok, reserved);
        let Some(selected) = subagent_models::resolve_for_client(&byok, requested, reserved)?
        else {
            return Ok(None);
        };
        let hash = selected.hash.clone();
        Ok(models.into_iter().find(|model| model.id == hash))
    }
}

enum LegacyAttachAction {
    Inserted,
    UseExisting {
        existing: CallRecorder,
        loser_cancel: RecorderCancelGuard,
    },
    Replay {
        status: Option<u16>,
        outcome: Option<LegacyOutcome>,
        cancel: Option<RecorderCancelGuard>,
    },
}

fn official_request_url(headers: &HeaderMap, endpoint_path: &str) -> String {
    let fallback = format!("{OFFICIAL_CURSOR_ORIGIN}{endpoint_path}");
    let Some(raw) = headers
        .get(harness::UPSTREAM_URL_HEADER)
        .and_then(|value| value.to_str().ok())
    else {
        return fallback;
    };
    let Ok(parsed) = reqwest::Url::parse(raw) else {
        return fallback;
    };
    let Some(host) = parsed.host_str() else {
        return fallback;
    };
    if parsed.scheme() != "https" || !harness::is_cursor_host(host) {
        return fallback;
    }
    let port = parsed
        .port()
        .map_or_else(String::new, |port| format!(":{port}"));
    format!("https://{host}{port}{endpoint_path}")
}

fn official_reserved(official: &[OfficialSlug]) -> HashSet<String> {
    official
        .iter()
        .flat_map(|slug| std::iter::once(slug.slug.clone()).chain(slug.legacy_aliases.clone()))
        .collect()
}

fn normalize_run_request(
    request: &pb::RunInferenceRunRequest,
    models: &[CatalogModel],
    reserved: &HashSet<String>,
) -> Result<pb::RunInferenceRunRequest> {
    let mut normalized = request.clone();
    let mut byok = subagent_models::models_from_catalog(models);
    subagent_models::assign_slugs(&mut byok, reserved);
    for entry in &mut normalized.subagent_model_overrides {
        let Some(pb::run_inference_subagent_model_override::Selection::Model(selected)) =
            &mut entry.selection
        else {
            continue;
        };
        if let Some(model) =
            subagent_models::resolve_for_client(&byok, &selected.model_id, reserved)?
        {
            selected.model_id.clone_from(&model.hash);
        }
    }
    Ok(normalized)
}

impl Run {
    fn new(
        input: mpsc::Sender<pb::RunInferenceClientMessage>,
        options: RunOptions,
    ) -> (Arc<Self>, watch::Receiver<Option<Instant>>) {
        let (inbox, gap_rx) = AppendInbox::new();
        (
            Arc::new(Self {
                input,
                output: Arc::new(OutputHub::new()),
                inbox: AsyncMutex::new(inbox),
                subscriptions: Mutex::default(),
                cancellation: CancellationToken::new(),
                options,
            }),
            gap_rx,
        )
    }

    /// Appends one client message (encoding its protobuf bytes for SHA-256
    /// duplicate verification).
    #[cfg(test)]
    pub async fn append(
        self: &Arc<Self>,
        seqno: i64,
        message: pb::RunInferenceClientMessage,
    ) -> Result<()> {
        let encoded = message.encode_to_vec();
        self.append_raw(seqno, &encoded, message).await
    }

    /// Appends one client message using its raw wire `payload` bytes for SHA-256
    /// conflicting-duplicate verification, buffering out-of-order frames within
    /// [`MAX_APPEND_REORDER_WINDOW`] and arming the [`APPEND_GAP_TIMEOUT`] watch
    /// while a sequence gap remains open.
    pub async fn append_raw(
        self: &Arc<Self>,
        seqno: i64,
        payload: &[u8],
        message: pb::RunInferenceClientMessage,
    ) -> Result<()> {
        let _drain = DrainOnDrop(Arc::downgrade(self));
        let mut inbox = self.inbox.lock().await;
        if seqno < 0 {
            return Err(Error::Protocol(format!(
                "RunInference append sequence {seqno} is negative"
            )));
        }
        // Resume any contiguous buffered frames whose prior drain was cancelled
        // while waiting for channel capacity.
        drain_ready(&self.input, &mut inbox).await;

        let digest: [u8; 32] = Sha256::digest(payload).into();
        if inbox.check_duplicate(seqno, digest)? {
            return Ok(());
        }
        if seqno != inbox.next {
            let ahead = seqno.saturating_sub(inbox.next);
            if ahead >= MAX_APPEND_REORDER_WINDOW {
                return Err(Error::Protocol(format!(
                    "RunInference append sequence {seqno} differs from expected {} (exceeds reorder window {MAX_APPEND_REORDER_WINDOW})",
                    inbox.next
                )));
            }
            if self.input.is_closed() {
                inbox.discard_payloads();
                return Err(Error::Protocol("RunInference stream has ended".into()));
            }
            inbox
                .pending
                .insert(seqno, PendingFrame { message, digest });
            inbox.sync_gap();
            return Ok(());
        }
        if let Ok(permit) = self.input.reserve().await {
            permit.send(message);
            inbox.record_delivered(digest);
        } else {
            inbox.discard_payloads();
            return Err(Error::Protocol("RunInference stream has ended".into()));
        }
        drain_ready(&self.input, &mut inbox).await;
        Ok(())
    }

    async fn close_input(owner: &Weak<Self>, input: mpsc::Receiver<pb::RunInferenceClientMessage>) {
        // A drainer can hold the inbox lock waiting for capacity. Wake it first.
        drop(input);
        if let Some(run) = owner.upgrade() {
            run.inbox.lock().await.discard_payloads();
        }
    }

    fn output_hub(&self) -> Arc<OutputHub> {
        Arc::clone(&self.output)
    }

    fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    fn attach_subscriber(&self) -> mpsc::Receiver<Bytes> {
        let mut subscriptions = self.subscriptions.lock();
        subscriptions.active += 1;
        subscriptions.generation += 1;
        drop(subscriptions);
        self.output.subscribe()
    }

    fn detach_subscriber(&self) -> Option<u64> {
        let mut subscriptions = self.subscriptions.lock();
        subscriptions.active -= 1;
        (subscriptions.active == 0).then_some(subscriptions.generation)
    }

    fn idle_at(&self, generation: u64) -> bool {
        let subscriptions = self.subscriptions.lock();
        subscriptions.active == 0 && subscriptions.generation == generation
    }

    fn shut_down(&self) {
        self.cancellation.cancel();
        self.output.expire();
    }

    fn never_subscribed(&self) -> bool {
        self.idle_at(0)
    }

    fn continue_drain_if_pending(self: &Arc<Self>) {
        if let Ok(inbox) = self.inbox.try_lock()
            && !inbox.pending.contains_key(&inbox.next)
        {
            return;
        }
        let run = Arc::clone(self);
        tokio::spawn(async move {
            let mut inbox = run.inbox.lock().await;
            drain_ready(&run.input, &mut inbox).await;
        });
    }
}

/// Continues draining already-acked frames if this `append` is cancelled while
/// waiting for channel capacity. Locals drop in reverse order, so the inbox
/// lock is released before this runs.
struct DrainOnDrop(Weak<Run>);

impl Drop for DrainOnDrop {
    fn drop(&mut self) {
        let Some(run) = self.0.upgrade() else {
            return;
        };
        run.continue_drain_if_pending();
    }
}

async fn drain_ready(input: &mpsc::Sender<pb::RunInferenceClientMessage>, inbox: &mut AppendInbox) {
    while inbox.pending.contains_key(&inbox.next) {
        let Ok(permit) = input.reserve().await else {
            // The caller's own `seqno` was already delivered (e.g.
            // `FinishRun`) and a trailing frame (such as `ClientHeartbeat`)
            // had already been acked when buffered, so drop remaining buffered
            // frames without failing the caller.
            inbox.discard_payloads();
            return;
        };
        let expected = inbox.next;
        if let Some(queued) = inbox.pending.remove(&expected) {
            permit.send(queued.message);
            inbox.record_delivered(queued.digest);
        }
    }
    inbox.sync_gap();
}

/// Cancels a local run and forgets its route when the subscription generation
/// still matches. Generation `0` is the never-subscribed handshake.
fn expire_local(
    state: &Mutex<HashMap<String, InferenceRoute>>,
    request_id: &str,
    run: &Arc<Run>,
    generation: u64,
) {
    if !run.idle_at(generation) {
        return;
    }
    run.shut_down();
    remove_local_route(state, request_id, run);
}

fn remove_local_route(
    state: &Mutex<HashMap<String, InferenceRoute>>,
    request_id: &str,
    run: &Arc<Run>,
) {
    let mut routes = state.lock();
    if matches!(routes.get(request_id), Some(InferenceRoute::Local(current)) if Arc::ptr_eq(current, run))
    {
        routes.remove(request_id);
    }
}

fn remove_weak_route(
    state: &Mutex<HashMap<String, InferenceRoute>>,
    request_id: &str,
    run: &Weak<Run>,
) {
    if let Some(run) = run.upgrade() {
        remove_local_route(state, request_id, &run);
    }
}

fn never_subscribed(run: &Weak<Run>) -> bool {
    run.upgrade().is_some_and(|run| run.never_subscribed())
}

async fn serve(
    context: ServeContext,
    mut input: mpsc::Receiver<pb::RunInferenceClientMessage>,
    mut gap_rx: watch::Receiver<Option<Instant>>,
    cancellation: CancellationToken,
) {
    let ServeContext {
        output,
        providers,
        calls,
        run_id,
        conversation_id,
        model_id,
        model,
        official,
        auto_review_active,
        ask_question,
        subagent_mode,
        grok_side_call_models,
        knowledge,
        state,
        run,
    } = context;
    let handshake = tokio::time::sleep(RUN_HANDSHAKE_TIMEOUT);
    tokio::pin!(handshake);
    let models = providers.configured_models();
    let reserved = official_reserved(&official);
    let task_catalog = project::task_catalog(&models, &reserved);
    let run_setup = RunSetup {
        run_id: &run_id,
        conversation_id: &conversation_id,
        model_id: &model_id,
        models: &models,
        model: model.as_ref(),
        official: &official,
        reserved: &reserved,
        task_catalog: &task_catalog,
        auto_review_active,
        ask_question: &ask_question,
        subagent_mode,
        grok_side_call_models: &grok_side_call_models,
        state: &state,
        run: &run,
    };
    let mut loop_state = LoopState {
        output: Arc::clone(&output),
        cancellation: cancellation.clone(),
        invocations: Arc::new(Mutex::new(HashMap::new())),
        tasks: JoinSet::new(),
        exit: None,
        provider_call_index: 0,
    };
    let mut heartbeat = tokio::time::interval(SERVER_HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate tick at t=0 so `RunReady` is still emitted first.
    heartbeat.tick().await;
    loop {
        let gap_deadline = *gap_rx.borrow_and_update();
        let message = tokio::select! {
            biased;
            () = loop_state.cancellation.cancelled() => {
                loop_state.exit = Some(RunExit::Disconnected);
                break;
            }
            () = handshake.as_mut(), if never_subscribed(&run) => {
                loop_state.exit = Some(RunExit::Disconnected);
                break;
            }
            () = wait_optional_deadline(gap_deadline) => {
                tracing::warn!(run_id = %run_id, "RunInference missing BidiAppend sequence timed out");
                loop_state.exit = Some(RunExit::GapTimeout);
                break;
            }
            changed = gap_rx.changed() => {
                if changed.is_ok() {
                    continue;
                }
                break;
            }
            _ = heartbeat.tick() => {
                emit_heartbeat(&output);
                continue;
            }
            message = input.recv() => message,
        };
        let Some(message) = message else {
            break;
        };
        if loop_state
            .handle(&run_setup, &providers, &calls, &knowledge, message)
            .await
        {
            break;
        }
    }
    let exit = loop_state.finish(input, &run).await;
    reap_run_output(exit, &output, &cancellation, &state, &run_id, &run).await;
}

async fn wait_optional_deadline(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn reap_run_output(
    exit: RunExit,
    output: &OutputHub,
    cancellation: &CancellationToken,
    state: &Mutex<HashMap<String, InferenceRoute>>,
    run_id: &str,
    run: &Weak<Run>,
) {
    output.close();
    if exit == RunExit::Disconnected {
        cancellation.cancel();
        output.expire();
        remove_weak_route(state, run_id, run);
        return;
    }
    // Retain the completed run's route and replay history for `FINISHED_TTL` so
    // late or reconnecting SSE readers can still replay `RunReady`, output, and
    // the terminal `EndStream` frame before the run is reaped.
    tokio::select! {
        biased;
        () = cancellation.cancelled() => {}
        () = tokio::time::sleep(FINISHED_TTL) => {}
    }
    output.expire();
    remove_weak_route(state, run_id, run);
}

/// How a Run's client loop ended, decided inside the loop and acted on once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunExit {
    /// The client sent `FinishRun` and asked for a normal finish.
    Finished,
    /// The client sent `FinishRun` with `aborted`.
    Aborted,
    /// A missing `BidiAppend` sequence gap exceeded [`APPEND_GAP_TIMEOUT`].
    GapTimeout,
    /// The client's stream went away before `FinishRun`.
    Disconnected,
}

impl RunExit {
    /// Whether the run's own invocations must be cancelled on the way out.
    fn cancels_invocations(self) -> bool {
        matches!(self, Self::Aborted | Self::GapTimeout | Self::Disconnected)
    }
}

/// Per-stream state owned by [`serve`].
struct LoopState {
    output: Arc<OutputHub>,
    cancellation: CancellationToken,
    invocations: Arc<Mutex<HashMap<String, CancellationToken>>>,
    tasks: JoinSet<()>,
    exit: Option<RunExit>,
    provider_call_index: u64,
}

impl LoopState {
    /// Applies one client frame. Returns whether the run loop should stop.
    async fn handle(
        &mut self,
        setup: &RunSetup<'_>,
        providers: &ProviderStore,
        calls: &CallStore,
        knowledge: &KnowledgeService,
        message: pb::RunInferenceClientMessage,
    ) -> bool {
        use pb::run_inference_client_message::Message;
        match message.message {
            Some(Message::RunRequest(request)) => {
                let ready =
                    Self::run_ready_message(setup, &request, knowledge.local_cursor_rules().await);
                emit(&self.output, ready);
                false
            }
            Some(Message::InvokeModel(invoke)) => {
                self.start_invocation(setup, providers, calls, setup.models, invoke)
                    .await;
                false
            }
            Some(Message::CancelInvocation(cancel)) => {
                self.cancel_invocation(&cancel.invocation_id);
                false
            }
            Some(Message::FinishRun(finish)) => {
                self.exit = Some(if finish.aborted {
                    RunExit::Aborted
                } else {
                    RunExit::Finished
                });
                true
            }
            Some(Message::ResolveSubagentModels(resolve)) => {
                emit(
                    &self.output,
                    pb::run_inference_server_message::Message::SubagentModelsResolved(
                        resolve_subagent_models(resolve, setup.models, setup.reserved),
                    ),
                );
                false
            }
            Some(
                Message::ClientHeartbeat(_)
                | Message::AgentEvent(_)
                | Message::RunRequestLog(_)
                | Message::ClientFirstCallTimings(_),
            )
            | None => false,
        }
    }

    fn run_ready_message(
        setup: &RunSetup<'_>,
        request: &pb::RunInferenceRunRequest,
        rules: Vec<agent::CursorRule>,
    ) -> pb::run_inference_server_message::Message {
        let requested_window = project::requested_context_window(request.requested_model.as_ref())
            .ok()
            .flatten();
        if requested_window.is_none() {
            tracing::info!(
                model_id = setup.model_id,
                "inference_context_window_unknown"
            );
        }
        let defaults = setup.run_ready_defaults(request);
        pb::run_inference_server_message::Message::RunReady(pb::RunInferenceRunReady {
            summarization: Some(run_ready::summarization_config(
                defaults.resolved_model.as_ref(),
                requested_window,
            )),
            prompt_model_metadata: Some(setup.prompt_model_metadata(request, requested_window)),
            non_file_rules: rules,
            ..defaults
        })
    }

    async fn start_invocation(
        &mut self,
        setup: &RunSetup<'_>,
        providers: &ProviderStore,
        calls: &CallStore,
        models: &[CatalogModel],
        invoke: pb::RunInferenceInvokeModel,
    ) {
        let id = invoke.invocation_id.clone();
        if invoke.delta_base.is_some() || invoke.compressed_request.is_some() {
            invocation_error(
                &self.output,
                id,
                "RunInference delta or compressed requests are not supported",
            );
            return;
        }
        let Some(input) = invoke.request else {
            invocation_error(&self.output, id, "RunInference model request is missing");
            return;
        };
        let current_run = setup.run.upgrade();
        let parent_run = input
            .parent_request_id
            .as_deref()
            .filter(|parent_id| !parent_id.is_empty() && *parent_id != setup.run_id)
            .and_then(|parent_id| match setup.state.lock().get(parent_id) {
                Some(InferenceRoute::Local(run)) => Some(Arc::clone(run)),
                _ => None,
            });
        let configured_window = models
            .iter()
            .find(|model| model.id == setup.model_id)
            .and_then(|model| model.context_window);
        let defaults = match current_run.as_deref() {
            Some(current) => current.options.defaults(
                &input,
                parent_run.as_deref().map(|run| &run.options),
                configured_window,
            ),
            None => Options {
                context: configured_window,
                ..Default::default()
            },
        };
        let (mut request, resolved_options) = match project::project(
            &input,
            setup.model_id,
            defaults,
            setup.task_catalog,
            setup.subagent_mode,
        ) {
            Ok(projected) => projected,
            Err(error) => {
                invocation_error(&self.output, id, &error.to_string());
                return;
            }
        };
        project::apply_grok_side_call_override(
            &mut request,
            &input,
            setup.run_id,
            setup.grok_side_call_models,
            models,
        );
        let context_window_tokens = request.model.context_window_tokens;
        let cancellation = self.cancellation.child_token();
        self.invocations
            .lock()
            .insert(id.clone(), cancellation.clone());
        let recorder = start_recorder(setup, calls, &id, self.provider_call_index, &request).await;
        self.tasks.spawn(serve_invocation(InvocationJob {
            providers: providers.clone(),
            output: Arc::clone(&self.output),
            invocations: Arc::clone(&self.invocations),
            cancellation,
            recorder,
            invocation: ModelInvocation {
                call_id: id,
                run_id: setup.run_id.to_owned(),
                conversation_id: setup.conversation_id.to_owned(),
                provider_call_index: self.provider_call_index,
                request,
            },
            context_window_tokens,
            subagent_mode: setup.subagent_mode,
            run: Weak::clone(setup.run),
            resolved_options,
        }));
        self.provider_call_index += 1;
    }

    fn cancel_invocation(&self, id: &str) {
        if let Some(token) = self.invocations.lock().remove(id) {
            token.cancel();
        }
    }

    fn cancel_all(&self) {
        for (_, token) in self.invocations.lock().drain() {
            token.cancel();
        }
    }

    /// Closes the write side before waiting for unfinished invocations.
    async fn finish(
        mut self,
        input: mpsc::Receiver<pb::RunInferenceClientMessage>,
        run: &Weak<Run>,
    ) -> RunExit {
        let exit = self.exit.unwrap_or(RunExit::Disconnected);
        if exit.cancels_invocations() {
            self.cancel_all();
        }
        Run::close_input(run, input).await;
        while let Some(joined) = self.tasks.join_next().await {
            if let Err(error) = joined
                && !error.is_cancelled()
            {
                tracing::warn!(%error, "a RunInference invocation panicked");
            }
        }
        if self.output.lagged() > 0 {
            tracing::warn!(
                lagged = self.output.lagged(),
                "dropped a lagging RunInference subscriber; output is incomplete for lagged consumers"
            );
        }
        match exit {
            RunExit::Finished | RunExit::Aborted => {
                self.output.emit(protocol::encode_end_stream());
            }
            RunExit::GapTimeout => {
                self.output.emit(static_error_end_stream(
                    ConnectCode::InvalidArgument,
                    "RunInference input sequence timed out waiting for missing frame",
                ));
            }
            RunExit::Disconnected => {}
        }
        exit
    }
}

/// The identity a Run carries into every invocation and into `RunReady`.
struct RunSetup<'a> {
    run_id: &'a str,
    conversation_id: &'a str,
    model_id: &'a str,
    models: &'a [CatalogModel],
    model: Option<&'a LocalModel>,
    official: &'a [OfficialSlug],
    reserved: &'a HashSet<String>,
    task_catalog: &'a str,
    auto_review_active: bool,
    ask_question: &'a AskQuestionSettings,
    subagent_mode: SubagentMode,
    grok_side_call_models: &'a GrokSideCallModels,
    state: &'a Mutex<HashMap<String, InferenceRoute>>,
    run: &'a Weak<Run>,
}

impl RunSetup<'_> {
    fn run_ready_defaults(&self, request: &pb::RunInferenceRunRequest) -> pb::RunInferenceRunReady {
        let routed_model_display_name = self
            .model
            .map(|model| model.display_name.as_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        pb::RunInferenceRunReady {
            resolved_model: Some(self.resolved_requested_model(request)),
            supports_self_summary: run_ready::SUPPORTS_SELF_SUMMARY,
            self_summary_flavor: Some(model_vendor::self_summary_flavor(self.model).into()),
            self_summary_include_transcript: true,
            routed_model_display_name,
            accepts_client_heartbeat: true,
            accepts_agent_events: true,
            accepts_aborted_finish: true,
            accepts_subagent_model_resolution: true,
            ..pb::RunInferenceRunReady::default()
        }
    }

    fn resolved_requested_model(
        &self,
        request: &pb::RunInferenceRunRequest,
    ) -> pb::InferenceRequestedModel {
        let mut resolved = request.requested_model.clone().unwrap_or_default();
        self.model_id.clone_into(&mut resolved.model_id);
        resolved
    }

    fn prompt_model_metadata(
        &self,
        request: &pb::RunInferenceRunRequest,
        context_window_tokens: Option<u64>,
    ) -> pb::RunInferencePromptModelMetadata {
        let identity = model_vendor::identity(self.model);
        pb::RunInferencePromptModelMetadata {
            vendor: identity.vendor.into(),
            prompt_version: identity.prompt_version.into(),
            is_claude_4x: identity.claude,
            is_sonnet4: identity.sonnet,
            is_sonnet45: identity.sonnet45,
            is_opus45: identity.opus45,
            is_opus46: identity.opus46,
            is_opus48: identity.opus48,
            is_opus5: identity.opus5,
            is_opus55: identity.opus55,
            is_gemini3: identity.gemini3,
            is_gpt5_family: identity.gpt5,
            is_gpt5: identity.gpt5,
            is_gpt51: identity.gpt51,
            is_gpt52: identity.gpt52,
            is_gpt56: identity.gpt56,
            persona: "auto".into(),
            self_identity_name: "Cursor".into(),
            agent_token_limit: context_window_tokens.and_then(saturating::option_i32_from_u64),
            agent_mode_configs: agent_mode_configs(self.ask_question),
            use_new_plan_mode_prompts: Some(false),
            enable_line_numbers: true,
            use_sparse_read_line_numbers: true,
            loop_nudge: Some(pb::RunInferenceLoopNudgeConfig {
                min_repetitions: 2,
                min_message_length: 10,
                inject_reminder: true,
            }),
            ask_question_config: Some(pb::RunInferenceAskQuestionConfig {
                tool_name: "AskQuestion".into(),
                auto_reject_first: self.ask_question.auto_reject_first,
            }),
            subagent_model_config: Some(run_ready::subagent_model_config(
                self.model_id,
                self.models,
                request,
                self.official,
            )),
            feature_flags: run_ready::prompt_feature_flags(self.ask_question, self.subagent_mode),
            smart_mode_classifier_mode: self.auto_review_active.then_some(true),
            smart_mode_classifier_shadow_mode: self.auto_review_active.then_some(false),
            smart_mode_classifier_invoked_files: self.auto_review_active.then_some(true),
            ..Default::default()
        }
    }
}

fn overflow_response(message: &str) -> Option<pb::InferenceStreamResponse> {
    overflow::is_context_overflow(message).then(|| {
        stream_response(pb::inference_stream_response::Response::Error(
            pb::InferenceStreamError {
                message: message.into(),
                code: "context_length_exceeded".into(),
                is_input_token_limit_error: true,
                error_type: pb::InferenceStreamErrorType::InputTokenLimit.into(),
                ..Default::default()
            },
        ))
    })
}

fn resolve_subagent_models(
    resolve: pb::RunInferenceResolveSubagentModels,
    models: &[CatalogModel],
    reserved: &HashSet<String>,
) -> pb::RunInferenceSubagentModelsResolved {
    let mut byok = subagent_models::models_from_catalog(models);
    subagent_models::assign_slugs(&mut byok, reserved);
    let resolved = resolve
        .requested_models
        .iter()
        .map(|requested| {
            let hash = subagent_models::resolve_for_client(&byok, requested, reserved)
                .ok()
                .flatten()
                .map(|model| model.hash.clone());
            pb::RunInferenceResolvedSubagentModel {
                requested: requested.clone(),
                resolved_slug: hash,
                policy: None,
            }
        })
        .collect();
    pb::RunInferenceSubagentModelsResolved {
        resolution_id: resolve.resolution_id,
        models: resolved,
    }
}

struct InvocationJob {
    providers: ProviderStore,
    output: Arc<OutputHub>,
    invocations: Arc<Mutex<HashMap<String, CancellationToken>>>,
    cancellation: CancellationToken,
    recorder: CallRecorder,
    invocation: ModelInvocation,
    context_window_tokens: Option<u64>,
    subagent_mode: SubagentMode,
    run: Weak<Run>,
    resolved_options: Options,
}

fn track_task_tool_event(
    event: &ModelEvent,
    run: &Weak<Run>,
    resolved_options: &Options,
    active_tool_calls: &mut HashMap<usize, String>,
) {
    match event {
        ModelEvent::ToolCallStart {
            index,
            call_id,
            name,
        } => {
            if let Some(active_run) = run.upgrade() {
                active_run.options.tasks.start(call_id, name);
            }
            active_tool_calls.insert(*index, call_id.clone());
        }
        ModelEvent::ToolCallEnd { index } => {
            if let Some(call_id) = active_tool_calls.remove(index)
                && let Some(active_run) = run.upgrade()
            {
                active_run
                    .options
                    .tasks
                    .complete(&call_id, resolved_options);
            }
        }
        _ => {}
    }
}

async fn serve_invocation(job: InvocationJob) {
    let InvocationJob {
        providers,
        output,
        invocations,
        cancellation,
        recorder,
        invocation,
        context_window_tokens,
        subagent_mode,
        run,
        resolved_options,
    } = job;
    let id = invocation.call_id.clone();
    let model = invocation.request.model.model_id.clone();
    let _cancel_on_drop = recorder.cancel_on_drop();
    let mut stream =
        providers.stream_model(invocation, cancellation.clone(), Some(recorder.clone()));
    let mut encoder = ResponseEncoder::with_subagent_mode(
        model,
        format!("msg_{}", uuid::Uuid::new_v4()),
        subagent_mode,
    );
    let mut error = None;
    let mut active_tool_calls: HashMap<usize, String> = HashMap::new();
    let mut send = |response: pb::InferenceStreamResponse| {
        emit(
            &output,
            pb::run_inference_server_message::Message::InvocationResponse(
                pb::RunInferenceInvocationResponse {
                    invocation_id: id.clone(),
                    response: Some(response),
                },
            ),
        );
    };
    while let Some(next) = tokio::select! {
        () = cancellation.cancelled() => None,
        next = stream.next() => next,
    } {
        match next {
            Ok(event) => {
                track_task_tool_event(&event, &run, &resolved_options, &mut active_tool_calls);
                recorder.event(&event).await;
                encoder.push(&event, context_window_tokens, &mut send);
            }
            Err(value) => {
                let message = value.to_string();
                if let Some(response) = overflow_response(&message) {
                    send(response);
                }
                recorder.failed(&value).await;
                error = Some(message);
                break;
            }
        }
    }
    if error.is_none()
        && let Some(active_run) = run.upgrade()
    {
        for call_id in active_tool_calls.into_values() {
            active_run
                .options
                .tasks
                .complete(&call_id, &resolved_options);
        }
    }
    if !recorder.is_finished() {
        if cancellation.is_cancelled() {
            recorder.cancelled().await;
        } else {
            let ended = Error::Provider("provider stream ended without Done".into());
            recorder.failed(&ended).await;
            if error.is_none() {
                error = Some(ended.to_string());
            }
        }
    }
    invocations.lock().remove(&id);
    if error.is_none()
        && let Some(info) = encoder.finish()
    {
        send(stream_response(
            pb::inference_stream_response::Response::ResponseInfo(info),
        ));
    }
    emit(
        &output,
        pb::run_inference_server_message::Message::InvocationEnd(pb::RunInferenceInvocationEnd {
            invocation_id: id,
            error: error.map(|message| pb::RunInferenceInvocationError {
                code: INVOCATION_CODE_INTERNAL,
                message,
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
}

fn invocation_error(output: &OutputHub, id: String, message: &str) {
    emit(
        output,
        pb::run_inference_server_message::Message::InvocationEnd(pb::RunInferenceInvocationEnd {
            invocation_id: id,
            error: Some(pb::RunInferenceInvocationError {
                code: INVOCATION_CODE_INVALID_ARGUMENT,
                message: message.into(),
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
}

fn emit(output: &OutputHub, message: pb::run_inference_server_message::Message) {
    let message = pb::RunInferenceServerMessage {
        message: Some(message),
    };
    if let Ok(frame) = protocol::encode_message(&message) {
        output.emit(frame);
    }
}

fn emit_heartbeat(output: &OutputHub) {
    let message = pb::RunInferenceServerMessage {
        message: Some(pb::run_inference_server_message::Message::Heartbeat(
            pb::RunInferenceHeartbeat::default(),
        )),
    };
    if let Ok(frame) = protocol::encode_message(&message) {
        output.emit_live(&frame);
    }
}

/// Decodes one `BidiAppend` payload into the client message it carries.
pub(crate) fn decode_append(data: &[u8]) -> Result<pb::RunInferenceClientMessage> {
    pb::RunInferenceClientMessage::decode(data).map_err(Error::from)
}

async fn start_recorder(
    setup: &RunSetup<'_>,
    store: &CallStore,
    call_id: &str,
    provider_call_index: u64,
    request: &crate::model::ModelRequest,
) -> CallRecorder {
    let request_url = provider_request_url(&request.model.model_id);
    let display_name = request
        .model
        .display_name
        .clone()
        .or_else(|| setup.model.map(|model| model.display_name.clone()))
        .unwrap_or_else(|| request_url.model.clone());
    CallRecorder::start(
        store.clone(),
        NewLlmCall {
            call_id: call_id.into(),
            run_id: setup.run_id.into(),
            conversation_id: setup.conversation_id.into(),
            provider_call_index: saturating::i64_from_u64(provider_call_index),
            model_hash: request.model.model_id.clone(),
            provider_type: request_url.provider.clone(),
            provider_url: request_url.url.clone(),
            request_type: request_url.provider.clone(),
            request_url: request_url.url,
            model_id: request_url.model,
            display_name,
            reasoning_effort: request.model.reasoning.effort().map(str::to_owned),
            fast: request.model.latency == ModelLatency::Fast,
            message_count: request.history.len(),
            tool_count: request.prompt.tools.len(),
            detailed: false,
        },
    )
    .await
}

#[cfg(test)]
mod auto_review_tests;
#[cfg(test)]
mod provider_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod lifecycle_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use bytes::Bytes;
    use tokio::{sync::mpsc, task::JoinSet};

    use super::{InferenceRoute, InferenceService, LoopState, Run, RunExit, UPSTREAM_ROUTE_TTL};
    use crate::{
        calls::CallStore,
        loop_service::{
            connect_frames::{END_STREAM_FLAG, EndStream, decode_end_stream},
            knowledge::KnowledgeService,
            options::RunOptions,
            output::MAX_REPLAY_FRAMES,
        },
        protocol::{self, proto::inference::v1 as pb},
        providers::ProviderStore,
    };

    fn official_run_request(model_id: &str) -> pb::RunInferenceClientMessage {
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-upstream".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model_id.into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
    }

    #[tokio::test]
    async fn finish_still_emits_end_stream_to_healthy_and_replay_subscribers_after_another_lags() {
        let (sender, input) = mpsc::channel(4);
        let (run, _gap_rx) = Run::new(sender, RunOptions::empty("conv-lag", "custom:test/m"));
        let output = run.output_hub();

        let _slow_rx = output.subscribe();
        let mut healthy_rx = output.subscribe();

        // Push `slow_rx` into lag using ephemeral heartbeats plus durable frames
        // while keeping durable history strictly under `MAX_REPLAY_FRAMES` so
        // replay history stays un-evicted for `FINISHED_TTL` readers.
        let heartbeat = Bytes::from_static(b"hb");
        for _ in 0..8 {
            assert!(
                output.emit_live(&heartbeat),
                "live heartbeat emission must succeed"
            );
            let _ = healthy_rx.try_recv().expect("healthy drains heartbeat");
        }
        let durable = Bytes::from_static(b"data");
        for _ in 0..=(MAX_REPLAY_FRAMES - 8) {
            assert!(
                output.emit(durable.clone()),
                "durable frame emission must succeed"
            );
            let _ = healthy_rx.try_recv().expect("healthy drains durable frame");
        }
        assert_eq!(
            output.lagged(),
            1,
            "slow subscriber must have been dropped as lagged"
        );

        let state = LoopState {
            output: Arc::clone(&output),
            cancellation: run.cancellation(),
            invocations: Arc::default(),
            tasks: JoinSet::new(),
            exit: Some(RunExit::Finished),
            provider_call_index: 0,
        };
        let weak = Arc::downgrade(&run);
        let exit = state.finish(input, &weak).await;
        assert_eq!(
            exit,
            RunExit::Finished,
            "finish must return RunExit::Finished"
        );

        let healthy_end = healthy_rx
            .try_recv()
            .expect("healthy subscriber must receive terminal Connect EndStream");
        assert!(
            protocol::chunk_ends_stream(&healthy_end),
            "terminal frame delivered to healthy subscriber must end the Connect stream"
        );

        assert!(
            output.close(),
            "closing output must transition hub to closed"
        );
        let mut late_rx = output.subscribe();
        let mut last_frame = None;
        while let Some(frame) = late_rx.recv().await {
            last_frame = Some(frame);
        }
        let replay_end = last_frame.expect("FINISHED_TTL replay buffer must contain frames");
        assert!(
            protocol::chunk_ends_stream(&replay_end),
            "replayed stream must end with the terminal Connect EndStream frame"
        );
    }

    #[tokio::test]
    async fn finish_gap_timeout_still_emits_error_end_stream_after_another_subscriber_lags() {
        let (sender, input) = mpsc::channel(4);
        let (run, _gap_rx) = Run::new(sender, RunOptions::empty("conv-gap", "custom:test/m"));
        let output = run.output_hub();

        let _slow_rx = output.subscribe();
        let mut healthy_rx = output.subscribe();
        let durable = Bytes::from_static(b"data");
        for _ in 0..=MAX_REPLAY_FRAMES {
            let _ = output.emit(durable.clone());
            let _ = healthy_rx.try_recv();
        }
        assert_eq!(
            output.lagged(),
            1,
            "slow subscriber must be counted as lagged"
        );

        let state = LoopState {
            output: Arc::clone(&output),
            cancellation: run.cancellation(),
            invocations: Arc::default(),
            tasks: JoinSet::new(),
            exit: Some(RunExit::GapTimeout),
            provider_call_index: 0,
        };
        let weak = Arc::downgrade(&run);
        let exit = state.finish(input, &weak).await;
        assert_eq!(
            exit,
            RunExit::GapTimeout,
            "finish must preserve RunExit::GapTimeout"
        );

        let end_frame = healthy_rx
            .try_recv()
            .expect("healthy subscriber must still receive Connect invalid_argument error frame");
        assert!(
            end_frame.len() >= 5 && end_frame[0] & END_STREAM_FLAG != 0,
            "gap timeout frame must be a Connect EndStream frame"
        );
        let parsed = decode_end_stream(&end_frame[5..]).expect("valid Connect EndStream JSON");
        assert!(
            matches!(parsed, EndStream::Error { ref code, .. } if code == "invalid_argument"),
            "expected invalid_argument error frame, got {parsed:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn upstream_subscription_drop_and_ttl_sweep_prevent_upstream_route_leaks() {
        let root = tempfile::tempdir().unwrap();
        let service = InferenceService::new(
            ProviderStore::at(root.path().join("providers.json")).unwrap(),
            KnowledgeService::with_root(root.path().join("rules")).unwrap(),
            CallStore::at(root.path().join("calls.db")),
        );

        let route = service
            .begin("sub-drop", &official_run_request("claude-4.5-sonnet"))
            .await
            .unwrap();
        assert!(
            matches!(route, InferenceRoute::Upstream),
            "official model must route Upstream"
        );
        let subscription = service.subscribe_upstream("sub-drop".into());
        assert!(
            matches!(service.route("sub-drop"), Some(InferenceRoute::Upstream)),
            "upstream route must stay registered while subscription is held"
        );
        drop(subscription);
        assert!(
            service.route("sub-drop").is_none(),
            "dropping UpstreamSubscription must remove the upstream route"
        );

        // An upstream route whose client never opens RunInferenceSSE or sends
        // FinishRun must be swept once UPSTREAM_ROUTE_TTL elapses.
        let stale = service
            .begin("stale-upstream", &official_run_request("claude-4.5-sonnet"))
            .await
            .unwrap();
        assert!(
            matches!(stale, InferenceRoute::Upstream),
            "stale request must route Upstream"
        );
        tokio::time::advance(UPSTREAM_ROUTE_TTL + Duration::from_secs(1)).await;

        let fresh = service
            .begin("fresh-upstream", &official_run_request("claude-4.5-sonnet"))
            .await
            .unwrap();
        assert!(
            matches!(fresh, InferenceRoute::Upstream),
            "fresh request must route Upstream"
        );
        assert!(
            service.route("stale-upstream").is_none(),
            "stale upstream route older than UPSTREAM_ROUTE_TTL must be swept"
        );
        assert!(
            matches!(
                service.route("fresh-upstream"),
                Some(InferenceRoute::Upstream)
            ),
            "fresh upstream route must remain registered"
        );
    }
}
