//! Owns one client-loop inference stream per Cursor request ID.
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
};

use axum::http::HeaderMap;
use parking_lot::{Mutex, RwLock};
use prost::Message;
use tokio::{
    sync::{watch, Notify, OwnedSemaphorePermit},
    task::JoinSet,
    time::Instant,
};
use tokio_util::{
    sync::{CancellationToken, DropGuard},
    task::TaskTracker,
};

use crate::{
    api::cursor::proxy::CursorProxy,
    calls,
    cursor::{
        protocol::{connect, proto::inference as pb},
        services::official_catalog::{OfficialCatalog, OfficialSlug, TokenKey},
        transport::{validate_request_id, ClientRequest, InferenceBudget, Replay, UpstreamPermit},
    },
    model::{parse_token_count, ModelInvocation, ModelSummary, ModelType, SelectionReason},
    provider::{ModelEvent, Provider},
    store::Store,
    Error, Result,
};

use super::{options::RunOptions, project, subagent_models};

/// Cursor's subagent model policies; `none` leaves model selection to the client.
const SUBAGENT_FORCE_POLICY_NONE: &str = "none";
const UPSTREAM_ROUTE_IDLE_TTL: std::time::Duration = std::time::Duration::from_secs(1800);
const FINISHED_TTL: std::time::Duration = std::time::Duration::from_secs(300);
const HANDSHAKE_FAILURE_TTL: std::time::Duration = std::time::Duration::from_secs(15);
const MAX_HANDSHAKE_FAILURES: usize = 1024;
const MAX_HANDSHAKE_ERROR_BYTES: usize = 1024;
const MAX_INVOCATIONS: usize = 4096;
const MAX_PARALLEL: usize = 16;
pub(super) use crate::cursor::transport::MAX_ID_BYTES;

type Routes = Mutex<HashMap<String, RegisteredRoute>>;

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        text.to_owned()
    } else {
        text[..text.floor_char_boundary(max_bytes)].to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandshakeError {
    Protocol(String),
    ModelRevoked,
    Capacity(&'static str),
}

impl HandshakeError {
    pub(crate) fn from_error(error: &Error) -> Option<Self> {
        match error {
            Error::Protocol(msg) => Some(Self::Protocol(truncate_utf8(
                msg,
                MAX_HANDSHAKE_ERROR_BYTES,
            ))),
            Error::ModelRevoked => Some(Self::ModelRevoked),
            Error::Capacity(msg) => Some(Self::Capacity(msg)),
            _ => None,
        }
    }

    fn into_error(self) -> Error {
        match self {
            Self::Protocol(msg) => Error::Protocol(msg),
            Self::ModelRevoked => Error::ModelRevoked,
            Self::Capacity(msg) => Error::Capacity(msg),
        }
    }

    fn to_error(&self) -> Error {
        match self {
            Self::Protocol(msg) => Error::Protocol(msg.clone()),
            Self::ModelRevoked => Error::ModelRevoked,
            Self::Capacity(msg) => Error::Capacity(msg),
        }
    }
}

struct FailedHandshake {
    error: HandshakeError,
    expires_at: Instant,
}

struct Generation {
    state: Arc<Routes>,
    failures: Mutex<HashMap<(String, TokenKey), FailedHandshake>>,
    changed: Arc<Notify>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
}

impl Generation {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(HashMap::new())),
            failures: Mutex::new(HashMap::new()),
            changed: Arc::new(Notify::new()),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
        }
    }
}

struct Observation {
    inference_observed: AtomicBool,
    unsupported_mode: AtomicBool,
    changes: watch::Sender<()>,
}

impl Observation {
    fn observe_inference(&self) {
        if !self.inference_observed.swap(true, Ordering::AcqRel) {
            self.changes.send_replace(());
        }
    }
}

#[derive(Clone)]
pub(crate) struct InferenceService {
    budget: InferenceBudget,
    store: Store,
    provider: Arc<dyn Provider>,
    catalog: OfficialCatalog,
    proxy: CursorProxy,
    observation: Arc<Observation>,
    stopped: CancellationToken,
    all_tasks: TaskTracker,
    generation: Arc<RwLock<Arc<Generation>>>,
}

pub(crate) enum InferenceRoute {
    Local(Arc<LocalRun>),
    Upstream(Arc<()>),
}

enum RegisteredRoute {
    Local(Arc<LocalRun>),
    Upstream(UpstreamRun),
}

impl RegisteredRoute {
    fn require_scope(&self, token: TokenKey) -> Result<()> {
        let owner = match self {
            Self::Local(run) => run.options.token,
            Self::Upstream(run) => Some(run.token),
        };
        if owner.is_some_and(|owner| owner != token) {
            return Err(Error::Protocol("RunInference request scope changed".into()));
        }
        Ok(())
    }

    fn snapshot(&self) -> InferenceRoute {
        match self {
            Self::Local(run) => InferenceRoute::Local(run.clone()),
            Self::Upstream(run) => InferenceRoute::Upstream(run.generation.clone()),
        }
    }
}

struct UpstreamRun {
    token: TokenKey,
    generation: Arc<()>,
    deadline: Instant,
    _permit: UpstreamPermit,
    _cancel_timer: DropGuard,
}

impl UpstreamRun {
    fn refresh(&mut self) {
        self.deadline = Instant::now() + UPSTREAM_ROUTE_IDLE_TTL;
    }
}

fn active_route<'a>(
    routes: &'a mut HashMap<String, RegisteredRoute>,
    request_id: &str,
) -> Option<&'a mut RegisteredRoute> {
    if matches!(routes.get(request_id)?, RegisteredRoute::Upstream(run) if run.deadline <= Instant::now())
    {
        routes.remove(request_id);
        return None;
    }
    routes.get_mut(request_id)
}

pub(crate) struct LocalRun {
    _permit: OwnedSemaphorePermit,
    pub(crate) client: Arc<ClientRequest>,
    options: RunOptions,
}

pub(crate) struct UpstreamRouteGuard {
    service: InferenceService,
    request_id: String,
    generation: Arc<()>,
}

impl UpstreamRouteGuard {
    pub(crate) fn finish(self) {
        self.service
            .finish_upstream(&self.request_id, &self.generation);
    }
}

struct LocalModel {
    display_name: String,
    model_type: ModelType,
    context_window_tokens: Option<u64>,
}

struct SubagentCatalog {
    choices: Vec<ModelSummary>,
    token: TokenKey,
    official: Vec<OfficialSlug>,
}

struct ServeContext {
    budget: InferenceBudget,
    provider: Arc<dyn Provider>,
    models: SubagentCatalog,
    run_id: String,
    conversation_id: String,
    model_id: String,
    via_alias: bool,
    model: Option<LocalModel>,
    client_user_agent: Option<String>,
    observation: Arc<Observation>,
}

fn client_user_agent(headers: &HeaderMap) -> Option<String> {
    let value = headers
        .get(axum::http::header::USER_AGENT)?
        .to_str()
        .ok()?
        .trim();
    if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return None;
    }
    Some(value.to_owned())
}

impl InferenceService {
    pub fn new(
        store: Store,
        provider: Arc<dyn Provider>,
        catalog: OfficialCatalog,
        proxy: CursorProxy,
        budget: InferenceBudget,
    ) -> Self {
        let observation = Arc::new(Observation {
            inference_observed: AtomicBool::new(false),
            unsupported_mode: AtomicBool::new(false),
            changes: store.call_changes.clone(),
        });
        Self {
            budget,
            store,
            provider,
            catalog,
            proxy,
            observation,
            stopped: CancellationToken::new(),
            all_tasks: TaskTracker::new(),
            generation: Arc::new(RwLock::new(Arc::new(Generation::new()))),
        }
    }

    fn current_generation(&self) -> Arc<Generation> {
        self.generation.read().clone()
    }

    pub(crate) fn generation_token(&self) -> CancellationToken {
        self.generation.read().shutdown.clone()
    }

    pub(crate) fn inference_observed(&self) -> bool {
        !self.is_stopped() && self.observation.inference_observed.load(Ordering::Acquire)
    }

    pub(crate) fn unsupported_mode(&self) -> bool {
        !self.is_stopped() && self.observation.unsupported_mode.load(Ordering::Acquire)
    }

    pub(crate) fn set_unsupported_mode(&self, unsupported: bool) {
        if !self.is_stopped()
            && self
                .observation
                .unsupported_mode
                .swap(unsupported, Ordering::AcqRel)
                != unsupported
        {
            self.observation.changes.send_replace(());
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.is_cancelled()
    }

    pub(crate) async fn stopped(&self) {
        self.stopped.cancelled().await;
    }

    pub(crate) async fn auxiliary_call<Output, Operation>(
        &self,
        cancellation: CancellationToken,
        operation: impl FnOnce(CancellationToken) -> Operation,
    ) -> Result<Output>
    where
        Output: Send + 'static,
        Operation: std::future::Future<Output = Result<Output>> + Send + 'static,
    {
        let _cancel_on_disconnect = cancellation.clone().drop_guard();
        let gen = self.current_generation();
        let task = {
            let _state = gen.state.lock();
            if self.is_stopped() || gen.shutdown.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let permit = self
                .budget
                .invocations
                .clone()
                .try_acquire_owned()
                .map_err(|_| Error::Capacity("model call limit reached"))?;
            let shutdown = gen.shutdown.clone();
            let all_task = self.all_tasks.token();
            let operation = operation(cancellation.clone());
            gen.tasks.spawn(async move {
                let _all_task = all_task;
                let _permit = permit;
                tokio::pin!(operation);
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => {
                        cancellation.cancel();
                        operation.await
                    },
                    result = &mut operation => result,
                }
            })
        };
        task.await
            .map_err(|_| Error::Provider("auxiliary call stopped".into()))?
    }

    pub(crate) async fn reset(&self) {
        let old = {
            let mut current = self.generation.write();
            if self.stopped.is_cancelled() {
                current.clone()
            } else {
                std::mem::replace(&mut *current, Arc::new(Generation::new()))
            }
        };
        {
            let mut state = old.state.lock();
            old.failures.lock().clear();
            old.shutdown.cancel();
            old.tasks.close();
            state.clear();
        }
        old.tasks.wait().await;
        let was_observed = self
            .observation
            .inference_observed
            .swap(false, Ordering::AcqRel);
        let was_unsupported = self
            .observation
            .unsupported_mode
            .swap(false, Ordering::AcqRel);
        if was_observed || was_unsupported {
            self.observation.changes.send_replace(());
        }
    }

    pub(crate) fn shutdown(&self) -> impl std::future::Future<Output = ()> {
        let all_tasks = self.all_tasks.clone();
        {
            let current = self.generation.write();
            let mut state = current.state.lock();
            current.failures.lock().clear();
            self.stopped.cancel();
            current.shutdown.cancel();
            current.tasks.close();
            all_tasks.close();
            state.clear();
        }
        async move {
            all_tasks.wait().await;
        }
    }

    pub fn catalog(&self) -> &OfficialCatalog {
        &self.catalog
    }

    pub(crate) fn subscriber_permit(&self) -> Result<OwnedSemaphorePermit> {
        self.budget.subscriber_permit()
    }

    #[cfg(test)]
    pub(crate) fn route(&self, request_id: &str) -> Option<InferenceRoute> {
        let gen = self.current_generation();
        let mut state = gen.state.lock();
        Some(active_route(&mut state, request_id)?.snapshot())
    }

    pub fn route_for_append(
        &self,
        request_id: &str,
        token: TokenKey,
    ) -> Result<Option<InferenceRoute>> {
        let gen = self.current_generation();
        let mut state = gen.state.lock();
        let Some(route) = active_route(&mut state, request_id) else {
            return Ok(None);
        };
        route.require_scope(token)?;
        if let RegisteredRoute::Upstream(run) = route {
            run.refresh();
        }
        Ok(Some(route.snapshot()))
    }

    pub(crate) fn upstream_guard(
        &self,
        request_id: impl Into<String>,
        generation: Arc<()>,
    ) -> UpstreamRouteGuard {
        UpstreamRouteGuard {
            service: self.clone(),
            request_id: request_id.into(),
            generation,
        }
    }

    pub async fn wait_route_for_append(
        &self,
        request_id: &str,
        token: TokenKey,
        timeout: std::time::Duration,
    ) -> Result<Option<InferenceRoute>> {
        let gen = self.current_generation();
        let failure_key = (request_id.to_owned(), token);
        let wait = async {
            loop {
                let changed = gen.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if self.stopped.is_cancelled() || gen.shutdown.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                {
                    let mut state = gen.state.lock();
                    if let Some(route) = active_route(&mut state, request_id) {
                        route.require_scope(token)?;
                        if let RegisteredRoute::Upstream(run) = route {
                            run.refresh();
                        }
                        return Ok(Some(route.snapshot()));
                    }
                    let mut failures = gen.failures.lock();
                    if let Some(failure) = failures.get(&failure_key).map(|entry| {
                        (entry.expires_at > Instant::now()).then(|| entry.error.to_error())
                    }) {
                        match failure {
                            Some(error) => return Err(error),
                            None => {
                                failures.remove(&failure_key);
                            }
                        }
                    }
                }
                tokio::select! {
                    biased;
                    _ = self.stopped.cancelled() => return Err(Error::Cancelled),
                    _ = gen.shutdown.cancelled() => return Err(Error::Cancelled),
                    _ = changed => {}
                }
            }
        };
        match tokio::time::timeout(timeout, wait).await {
            Ok(result) => result,
            Err(_) => Ok(None),
        }
    }

    pub(crate) fn fail_handshake(&self, request_id: &str, token: TokenKey, error: &Error) {
        let Some(failure) = HandshakeError::from_error(error) else {
            return;
        };
        self.record_handshake_failure(request_id, token, failure);
    }

    fn record_handshake_failure(&self, request_id: &str, token: TokenKey, error: HandshakeError) {
        let gen = self.current_generation();
        let mut state = gen.state.lock();
        if self.stopped.is_cancelled() || gen.shutdown.is_cancelled() {
            return;
        }
        if active_route(&mut state, request_id).is_some() {
            return;
        }
        let now = Instant::now();
        let key = (request_id.to_owned(), token);
        let mut failures = gen.failures.lock();
        if failures.len() >= MAX_HANDSHAKE_FAILURES {
            failures.retain(|_, entry| entry.expires_at > now);
        }
        if failures.len() >= MAX_HANDSHAKE_FAILURES && !failures.contains_key(&key) {
            return;
        }
        failures.insert(
            key,
            FailedHandshake {
                error,
                expires_at: now + HANDSHAKE_FAILURE_TTL,
            },
        );
        drop(failures);
        drop(state);
        gen.changed.notify_waiters();
    }

    pub async fn wait_route(&self, request_id: &str, token: TokenKey) -> Result<InferenceRoute> {
        let gen = self.current_generation();
        let failure_key = (request_id.to_owned(), token);
        loop {
            let changed = gen.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.stopped.is_cancelled() || gen.shutdown.is_cancelled() {
                return Err(Error::Cancelled);
            }
            {
                let mut state = gen.state.lock();
                if let Some(route) = active_route(&mut state, request_id) {
                    route.require_scope(token)?;
                    if let RegisteredRoute::Upstream(run) = route {
                        run.generation = Arc::new(());
                    }
                    return Ok(route.snapshot());
                }
                let mut failures = gen.failures.lock();
                if let Some(entry) = failures.remove(&failure_key) {
                    if entry.expires_at > Instant::now() {
                        return Err(entry.error.into_error());
                    }
                }
            }
            tokio::select! {
                biased;
                _ = self.stopped.cancelled() => return Err(Error::Cancelled),
                _ = gen.shutdown.cancelled() => return Err(Error::Cancelled),
                _ = changed => {}
            }
        }
    }

    pub async fn begin(
        &self,
        request_id: &str,
        seqno: i64,
        payload: &[u8],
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
        validate_request_id(request_id)?;
        if request.conversation_id.is_empty() {
            return Err(Error::Protocol(
                "RunInference conversation ID is required".into(),
            ));
        }
        let gen = self.current_generation();
        let token = OfficialCatalog::token_key(headers);
        let local_only = crate::local_app::request_uses_local_cursor_token(headers);
        let (mut store_models, mut binding) = self
            .store
            .inference_catalog(|models| models.iter().find(|model| model.model_hash == model_id))
            .await?;
        let requested_id = model_id;
        let mut official = Vec::new();
        let mut fetched_available = false;
        let (model_id, upstream) = if binding.is_some() {
            if !local_only {
                // Use cached official slugs without blocking local BYOK route registration
                // on a 2.5s upstream AvailableModels round-trip; only fetch on demand if a
                // subagent override explicitly references a non-local model slug.
                official = self.catalog.get(token);
            }
            (model_id.to_string(), false)
        } else if !local_only {
            let byok_hashes = store_models
                .iter()
                .map(|model| model.model_hash.clone())
                .collect::<HashSet<_>>();
            let cached = self.catalog.get(token);
            official = if !cached.is_empty() {
                cached
            } else {
                fetched_available = true;
                self.catalog
                    .fetch_available(token, headers, &self.proxy, &byok_hashes)
                    .await
            };
            if !is_official_slug(&official, model_id)
                && !fetched_available
                && !self.catalog.has_fresh_available(token)
            {
                fetched_available = true;
                official = self
                    .catalog
                    .fetch_available(token, headers, &self.proxy, &byok_hashes)
                    .await;
            }
            let reserved = official_reserved(&official);
            let mut selection_error = None;
            // The official lookup can take time. Resolve aliases against the
            // same fresh catalog snapshot that supplies the destination.
            (store_models, binding) = self
                .store
                .inference_catalog(|models| {
                    match resolve_by_display_name(models, model_id, &reserved) {
                        Ok(selected) => selected,
                        Err(error) => {
                            selection_error = Some(error);
                            None
                        }
                    }
                })
                .await?;
            if let Some(error) = selection_error {
                return Err(error);
            }
            match binding.as_ref().map(|binding| &binding.config) {
                Some(config) => {
                    tracing::info!(
                        request_id,
                        requested = model_id,
                        resolved = %config.model_hash,
                        "resolved BYOK subagent model by display name"
                    );
                    (config.model_hash.clone(), false)
                }
                None if is_official_slug(&official, model_id) => (model_id.to_string(), true),
                None => {
                    return Err(Error::Protocol(
                        "RunInference model is neither configured locally nor in the official catalog; refresh the model list and select a model".into(),
                    ));
                }
            }
        } else {
            let reserved = HashSet::new();
            let mut selection_error = None;
            (store_models, binding) = self
                .store
                .inference_catalog(|models| {
                    match resolve_by_display_name(models, model_id, &reserved) {
                        Ok(selected) => selected,
                        Err(error) => {
                            selection_error = Some(error);
                            None
                        }
                    }
                })
                .await?;
            if let Some(error) = selection_error {
                return Err(error);
            }
            match binding.as_ref().map(|binding| &binding.config) {
                Some(config) => (config.model_hash.clone(), false),
                None => {
                    return Err(Error::Protocol(
                        "RunInference requires a configured local model".into(),
                    ));
                }
            }
        };
        if let Err(error) = check_client_models(&store_models, &model_id, request, &official) {
            if !local_only
                && !fetched_available
                && error.maybe_official()
                && !self.catalog.has_fresh_available(token)
            {
                let byok_hashes = store_models
                    .iter()
                    .map(|model| model.model_hash.clone())
                    .collect::<HashSet<_>>();
                official = self
                    .catalog
                    .fetch_available(token, headers, &self.proxy, &byok_hashes)
                    .await;
                validate_client_models(&store_models, &model_id, request, &official)?;
            } else {
                return Err(error.into_error());
            }
        }
        let default_context_window = if !upstream && seqno == 0 {
            parse_token_count(&self.store.default_context_window().await?)
        } else {
            None
        };

        let mut state = gen.state.lock();
        if self.stopped.is_cancelled() || gen.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(existing) = active_route(&mut state, request_id) {
            existing.require_scope(token)?;
            match &mut *existing {
                RegisteredRoute::Local(run) if !upstream => {
                    run.client.append(seqno, payload, message.clone())?;
                }
                RegisteredRoute::Upstream(run) if upstream => run.refresh(),
                _ => return Err(Error::Protocol("RunInference route conflict".into())),
            }
            return Ok(existing.snapshot());
        }
        let route = if !upstream {
            if seqno != 0 {
                return Err(Error::Protocol(
                    "RunInference must start at sequence zero".into(),
                ));
            }
            tracing::info!(
                request_id,
                model_id,
                "routing Cursor RunInference to BYOK provider"
            );
            let provider = binding
                .and_then(|model| self.provider.bind_model(model))
                .unwrap_or_else(|| self.provider.clone());
            let model = store_models
                .iter()
                .find(|model| model.model_hash == model_id)
                .map(|model| LocalModel {
                    display_name: model.display_name.clone(),
                    model_type: model.model_type,
                    context_window_tokens: model
                        .context_window_tokens
                        .filter(|tokens| (1..=i32::MAX as u64).contains(tokens))
                        .or(default_context_window),
                });
            let models = SubagentCatalog {
                choices: store_models,
                token,
                official,
            };
            let run = Arc::new(LocalRun {
                _permit: self
                    .budget
                    .requests
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Error::Capacity("RunInference request limit reached"))?,
                client: Arc::new(ClientRequest::with_budget(&self.budget)),
                options: RunOptions::new(
                    &normalized_run_request(&models, request)?,
                    &model_id,
                    Some(models.token),
                )?,
            });
            run.client.append(seqno, payload, message.clone())?;
            self.set_unsupported_mode(false);
            let context = ServeContext {
                budget: self.budget.clone(),
                provider,
                models,
                run_id: request_id.into(),
                conversation_id: request.conversation_id.clone(),
                via_alias: requested_id != model_id,
                model_id,
                model,
                client_user_agent: client_user_agent(headers),
                observation: self.observation.clone(),
            };
            self.start(&gen, context, run.clone());
            RegisteredRoute::Local(run)
        } else {
            tracing::info!(
                request_id,
                model_id,
                "routing Cursor RunInference to Cursor upstream"
            );
            self.upstream_route(&gen, request_id, token)?
        };
        let snapshot = route.snapshot();
        state.insert(request_id.into(), route);
        gen.failures.lock().retain(|(id, _), _| id != request_id);
        drop(state);
        gen.changed.notify_waiters();
        Ok(snapshot)
    }

    fn start(&self, gen: &Arc<Generation>, context: ServeContext, run: Arc<LocalRun>) {
        let routes = Arc::downgrade(&gen.state);
        let shutdown = gen.shutdown.clone();
        let all_task = self.all_tasks.token();
        gen.tasks.spawn(async move {
            let _all_task = all_task;
            let request_id = context.run_id.clone();
            serve(context, &run, &routes, &shutdown).await;
            let weak_run = Arc::downgrade(&run);
            let output = Arc::downgrade(&run.client.output);
            drop(run);
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    if let Some(output) = output.upgrade() {
                        output.stop();
                    }
                    return;
                },
                _ = tokio::time::sleep(FINISHED_TTL) => {}
            }
            if let Some(output) = output.upgrade() {
                output.expire();
            }
            if let (Some(routes), Some(run)) = (routes.upgrade(), weak_run.upgrade()) {
                let mut state = routes.lock();
                if matches!(state.get(&request_id), Some(RegisteredRoute::Local(current)) if Arc::ptr_eq(current, &run))
                {
                    state.remove(&request_id);
                }
            }
        });
    }

    /// Marks `request_id` as an upstream route (or refreshes its idle TTL if already upstream).
    pub fn mark_upstream(&self, request_id: &str, token: TokenKey) -> Result<()> {
        let gen = self.current_generation();
        let mut state = gen.state.lock();
        if self.is_stopped() || gen.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(existing) = active_route(&mut state, request_id) {
            existing.require_scope(token)?;
            let RegisteredRoute::Upstream(run) = existing else {
                return Err(Error::Protocol("RunInference route conflict".into()));
            };
            run.refresh();
            return Ok(());
        }
        state.insert(
            request_id.into(),
            self.upstream_route(&gen, request_id, token)?,
        );
        gen.failures.lock().retain(|(id, _), _| id != request_id);
        drop(state);
        gen.changed.notify_waiters();
        Ok(())
    }

    fn upstream_route(
        &self,
        gen: &Arc<Generation>,
        request_id: &str,
        token: TokenKey,
    ) -> Result<RegisteredRoute> {
        let permit = self.budget.upstream_permit(request_id)?;
        let timer = CancellationToken::new();
        let mut deadline = Instant::now() + UPSTREAM_ROUTE_IDLE_TTL;
        let route = RegisteredRoute::Upstream(UpstreamRun {
            token,
            generation: Arc::new(()),
            deadline,
            _permit: permit,
            _cancel_timer: timer.clone().drop_guard(),
        });
        let state = Arc::downgrade(&gen.state);
        let request_id = request_id.to_owned();
        let all_task = self.all_tasks.token();
        gen.tasks.spawn(async move {
            let _all_task = all_task;
            loop {
                tokio::select! {
                    _ = timer.cancelled() => return,
                    _ = tokio::time::sleep_until(deadline) => {}
                }
                let Some(routes) = state.upgrade() else {
                    return;
                };
                let mut routes = routes.lock();
                if timer.is_cancelled() {
                    return;
                }
                let Some(RegisteredRoute::Upstream(run)) = active_route(&mut routes, &request_id)
                else {
                    return;
                };
                deadline = run.deadline;
            }
        });
        Ok(route)
    }

    /// Determines whether `model_id` resolves to a configured BYOK model.
    pub async fn is_local_model(&self, model_id: &str, headers: &HeaderMap) -> Result<bool> {
        let store_models = self.store.model_summaries().await?;
        if store_models
            .iter()
            .any(|model| model.model_hash == model_id)
        {
            return Ok(true);
        }
        if store_models.is_empty() {
            return Ok(false);
        }
        if crate::local_app::request_uses_local_cursor_token(headers) {
            return Ok(
                resolve_by_display_name(&store_models, model_id, &HashSet::new())?.is_some(),
            );
        }
        let token = OfficialCatalog::token_key(headers);
        let official = self.catalog.get(token);
        let reserved = official_reserved(&official);
        Ok(resolve_by_display_name(&store_models, model_id, &reserved)?.is_some())
    }

    pub fn finish_upstream(&self, request_id: &str, generation: &Arc<()>) {
        let gen = self.current_generation();
        let mut state = gen.state.lock();
        if matches!(state.get(request_id), Some(RegisteredRoute::Upstream(run)) if Arc::ptr_eq(&run.generation, generation))
        {
            state.remove(request_id);
        }
    }
}

fn resolve_by_display_name<'model>(
    models: &'model [ModelSummary],
    requested: &str,
    reserved: &HashSet<String>,
) -> Result<Option<&'model ModelSummary>> {
    let mut byok = subagent_models::models_from_summaries(models);
    subagent_models::assign_slugs(&mut byok, reserved);
    let Some(selected) = subagent_models::resolve_for_client(&byok, requested, reserved)? else {
        return Ok(None);
    };
    Ok(models
        .iter()
        .find(|model| model.model_hash == selected.hash))
}

enum ModelValidationError {
    Local(Error),
    UnknownModel(Error),
}

impl ModelValidationError {
    fn into_error(self) -> Error {
        match self {
            Self::Local(error) | Self::UnknownModel(error) => error,
        }
    }

    fn maybe_official(&self) -> bool {
        matches!(self, Self::UnknownModel(_))
    }
}

fn validate_client_models(
    models: &[ModelSummary],
    parent_model: &str,
    request: &pb::RunInferenceRunRequest,
    official: &[OfficialSlug],
) -> Result<()> {
    check_client_models(models, parent_model, request, official)
        .map_err(ModelValidationError::into_error)
}

fn check_client_models(
    models: &[ModelSummary],
    parent_model: &str,
    request: &pb::RunInferenceRunRequest,
    official: &[OfficialSlug],
) -> std::result::Result<(), ModelValidationError> {
    use pb::run_inference_subagent_model_override::Selection;

    let reserved = official_reserved(official);
    let mut byok = subagent_models::models_from_summaries(models);
    subagent_models::assign_slugs(&mut byok, &reserved);
    let resolve = |requested: &str| {
        if requested.is_empty() {
            return Err(ModelValidationError::Local(Error::Protocol(format!(
                "RunInference model {requested:?} is neither configured locally nor in the official catalog"
            ))));
        }
        match subagent_models::resolve_for_client(&byok, requested, &reserved)
            .map_err(ModelValidationError::Local)?
        {
            Some(model) if model.supports_agent => Ok(Some(model)),
            Some(_) => Err(ModelValidationError::Local(Error::Protocol(format!(
                "RunInference model {requested:?} does not support Agent"
            )))),
            None if is_official_slug(official, requested) => Ok(None),
            None => Err(ModelValidationError::UnknownModel(Error::Protocol(format!(
                "RunInference model {requested:?} is neither configured locally nor in the official catalog"
            )))),
        }
    };
    resolve(parent_model)?;
    let requested = request
        .requested_model
        .as_ref()
        .map(|model| model.model_id.as_str())
        .filter(|model| !model.is_empty())
        .ok_or_else(|| {
            ModelValidationError::Local(Error::Protocol("RunInference model is required".into()))
        })?;
    let selected = resolve(requested)?;
    if selected.map_or(requested, |model| model.hash.as_str()) != parent_model {
        return Err(ModelValidationError::Local(Error::Protocol(
            "RunInference model differs from the bound request".into(),
        )));
    }
    let overrides = request.subagent_model_overrides.iter().filter_map(|entry| {
        match entry.selection.as_ref()? {
            Selection::Model(model) => Some(model.model_id.as_str()),
            _ => None,
        }
    });
    for requested in overrides {
        if requested == "default" {
            continue;
        }
        resolve(requested)?;
    }
    // `selected_subagent_models` is Cursor's checked model-picker snapshot rather than an explicit
    // per-turn override. Keep rejecting text-only or ambiguous BYOK selections, while ignoring
    // stale disabled hashes or unseen official picker models so they cannot block unrelated turns.
    for model in &request.selected_subagent_models {
        let requested = model.model_id.as_str();
        if requested.is_empty() || requested == "default" {
            continue;
        }
        if let Some(local) = subagent_models::resolve_for_client(&byok, requested, &reserved)
            .map_err(ModelValidationError::Local)?
        {
            if !local.supports_agent {
                return Err(ModelValidationError::Local(Error::Protocol(format!(
                    "RunInference model {requested:?} does not support Agent"
                ))));
            }
        }
    }
    Ok(())
}

fn normalized_run_request(
    models: &SubagentCatalog,
    request: &pb::RunInferenceRunRequest,
) -> Result<pb::RunInferenceRunRequest> {
    let mut normalized = request.clone();
    let reserved = official_reserved(&models.official);
    let mut byok = subagent_models::models_from_summaries(&models.choices);
    subagent_models::assign_slugs(&mut byok, &reserved);
    for entry in &mut normalized.subagent_model_overrides {
        let Some(pb::run_inference_subagent_model_override::Selection::Model(selected)) =
            &mut entry.selection
        else {
            continue;
        };
        if let Some(model) =
            subagent_models::resolve_for_client(&byok, &selected.model_id, &reserved)?
        {
            selected.model_id.clone_from(&model.hash);
        }
    }
    Ok(normalized)
}

fn invocation_selection(
    request: &pb::InferenceStreamRequest,
    model_id: &str,
    models: &SubagentCatalog,
) -> Option<SelectionReason> {
    let mut reason = SelectionReason::RunBinding;
    for selected in [
        request.model_id.as_deref(),
        request
            .requested_model
            .as_ref()
            .map(|model| model.model_id.as_str()),
    ]
    .into_iter()
    .flatten()
    .filter(|selected| !selected.is_empty())
    {
        if selected != model_id {
            let reserved = official_reserved(&models.official);
            let resolved = resolve_by_display_name(&models.choices, selected, &reserved).ok()??;
            if resolved.model_hash != model_id {
                return None;
            }
        }
        reason = SelectionReason::InvocationModel;
    }
    Some(reason)
}

async fn serve(
    context: ServeContext,
    run: &Arc<LocalRun>,
    routes: &Weak<Routes>,
    shutdown: &CancellationToken,
) {
    let ServeContext {
        budget,
        provider,
        models,
        run_id,
        conversation_id,
        model_id,
        via_alias,
        model,
        client_user_agent,
        observation,
    } = context;
    let input = &run.client;
    let output = input.output.clone();
    let task_catalog = project::task_catalog(&models.choices, &official_reserved(&models.official));
    let mut seen = HashSet::new();
    let mut active = HashMap::<String, CancellationToken>::new();
    let mut tasks = JoinSet::<String>::new();
    let mut ready_sent = false;
    let mut draining = false;
    let mut provider_call_index = 0;
    let configured_context_window = model.as_ref().and_then(|model| model.context_window_tokens);
    let mut terminal = connect::encode_end_stream();
    while !draining || !tasks.is_empty() {
        use pb::run_inference_client_message::Message;
        let message = tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                terminal = connect::encode_error_end_stream(&connect::ConnectStreamError {
                    code: connect::ConnectCode::Canceled,
                    message: "Local inference stopped".into(),
                    details: Vec::new(),
                }).expect("serializable stream error");
                break;
            }
            result = tasks.join_next(), if !tasks.is_empty() => {
                if let Some(Ok(id)) = result {
                    active.remove(&id);
                }
                continue;
            }
            message = input.recv() => match message {
                Ok(message) => message,
                Err(error) => {
                    terminal = connect::encode_error_end_stream(&connect::ConnectStreamError {
                        code: connect::ConnectCode::InvalidArgument,
                        message: error.to_string(),
                        details: Vec::new(),
                    }).expect("serializable stream error");
                    break;
                }
            },
        };
        match message.message {
            Some(Message::RunRequest(request)) => {
                if ready_sent {
                    let conflict = validate_client_models(
                        &models.choices,
                        &model_id,
                        &request,
                        &models.official,
                    )
                    .err();
                    terminal = connect::encode_error_end_stream(&connect::ConnectStreamError {
                        code: connect::ConnectCode::InvalidArgument,
                        message: conflict.map_or_else(
                            || "RunInference permits only one RunRequest at sequence zero".into(),
                            |error| error.to_string(),
                        ),
                        details: Vec::new(),
                    })
                    .expect("serializable stream error");
                    break;
                }
                ready_sent = true;
                if run
                    .options
                    .selected
                    .context
                    .or(configured_context_window)
                    .is_none()
                {
                    tracing::info!(
                        request_id = %run_id,
                        model_id,
                        "inference_context_window_unknown"
                    );
                }
                let subagents =
                    subagent_model_config(&model_id, &models.choices, &request, &models.official);
                let ready = run_ready(&request, model.as_ref(), subagents);
                emit(
                    &output,
                    pb::run_inference_server_message::Message::RunReady(ready),
                );
            }
            Some(Message::InvokeModel(invoke)) => {
                let id = invoke.invocation_id;
                if id.is_empty() {
                    invocation_error(&output, id, "RunInference invocation ID is required");
                    continue;
                }
                if id.len() > MAX_ID_BYTES {
                    invocation_error(
                        &output,
                        String::new(),
                        "RunInference invocation ID too long",
                    );
                    continue;
                }
                if seen.contains(&id) {
                    continue;
                }
                if seen.len() >= MAX_INVOCATIONS {
                    invocation_failure(&output, id, 8, "RunInference invocation limit reached");
                    continue;
                }
                seen.insert(id.clone());
                if active.len() >= MAX_PARALLEL {
                    invocation_failure(&output, id, 8, "RunInference parallel limit reached");
                    continue;
                }
                let Ok(permit) = budget.invocations.clone().try_acquire_owned() else {
                    invocation_failure(&output, id, 8, "Gateway invocation limit reached");
                    continue;
                };
                if invoke.delta_base.is_some() || invoke.compressed_request.is_some() {
                    invocation_error(
                        &output,
                        id,
                        "RunInference delta or compressed requests are not supported",
                    );
                    continue;
                }
                let Some(request) = invoke.request else {
                    invocation_error(&output, id, "RunInference model request is missing");
                    continue;
                };
                let selection_reason = match invocation_selection(&request, &model_id, &models) {
                    None => {
                        invocation_error(&output, id, "Invocation model differs from RunRequest");
                        continue;
                    }
                    Some(_) if via_alias => SelectionReason::ClientAlias,
                    Some(reason) => reason,
                };
                let parent = request
                    .parent_request_id
                    .as_ref()
                    .filter(|id| !id.is_empty() && **id != run_id)
                    .and_then(|id| {
                        let routes = routes.upgrade()?;
                        let routes = routes.lock();
                        routes.get(id).map(RegisteredRoute::snapshot)
                    });
                let parent = match &parent {
                    Some(InferenceRoute::Local(parent)) => Some(&parent.options),
                    _ => None,
                };
                let defaults = run
                    .options
                    .defaults(&request, parent, configured_context_window);
                let projected = match project::project(&request, &model_id, defaults, &task_catalog)
                {
                    Ok(request) => request,
                    Err(error) => {
                        invocation_error(&output, id, &error.to_string());
                        continue;
                    }
                };
                let task_options = if run.options.same_conversation(&request) {
                    super::tasks::task_options(&projected.model)
                } else {
                    None
                };
                let cancellation = output.overflow.child_token();
                active.insert(id.clone(), cancellation.clone());
                let invocation = serve_invocation(
                    provider.clone(),
                    run.clone(),
                    cancellation,
                    id,
                    task_options,
                    calls::cursor(
                        None,
                        &run_id,
                        &conversation_id,
                        provider_call_index,
                        selection_reason,
                        client_user_agent.clone(),
                        projected,
                    ),
                    observation.clone(),
                );
                tasks.spawn(async move {
                    let _permit = permit;
                    invocation.await
                });
                provider_call_index += 1;
            }
            Some(Message::CancelInvocation(cancel)) => {
                if let Some(token) = active.get(&cancel.invocation_id) {
                    token.cancel();
                }
            }
            Some(Message::FinishRun(finish)) => {
                if finish.aborted {
                    break;
                }
                input.close_input();
                draining = true;
            }
            Some(Message::ResolveSubagentModels(resolve)) => {
                let resolved = resolve_subagent_models(resolve, &models.choices, &models.official);
                emit(
                    &output,
                    pb::run_inference_server_message::Message::SubagentModelsResolved(resolved),
                );
            }
            Some(
                Message::ClientHeartbeat(_)
                | Message::AgentEvent(_)
                | Message::RunRequestLog(_)
                | Message::ClientFirstCallTimings(_),
            )
            | None => {}
        }
    }
    input.finish();
    for token in active.values() {
        token.cancel();
    }
    while tasks.join_next().await.is_some() {}
    output.emit(terminal);
    output.close();
}

fn official_reserved(official: &[OfficialSlug]) -> HashSet<String> {
    std::iter::once("auto".to_owned())
        .chain(
            official.iter().flat_map(|slug| {
                std::iter::once(slug.slug.clone()).chain(slug.legacy_aliases.clone())
            }),
        )
        .collect()
}

fn is_official_slug(official: &[OfficialSlug], slug: &str) -> bool {
    if slug.is_empty() {
        return false;
    }
    slug == "auto"
        || official.iter().any(|model| {
            model.slug == slug || model.legacy_aliases.iter().any(|alias| alias == slug)
        })
}

fn is_byok_owned_slug(models: &[subagent_models::ByokModel], slug: &str) -> bool {
    models.iter().any(|model| {
        model.hash == slug || (!model.advertised_slug.is_empty() && model.advertised_slug == slug)
    })
}

fn local_feature_flags() -> HashMap<String, pb::RunInferenceFlagValue> {
    use pb::run_inference_flag_value::Value;
    let mut flags = HashMap::new();
    let entries: &[(&str, Value)] = &[
        ("closeStdin", Value::BoolValue(true)),
        ("disableBackgroundTaskFollowUp", Value::BoolValue(false)),
        ("enableAwaitForSubagents", Value::BoolValue(true)),
        ("enableBackgroundTaskProgress", Value::BoolValue(true)),
        ("enableBoundedSubagentAwait", Value::BoolValue(true)),
        ("enableDebugSubagent", Value::BoolValue(true)),
        ("enableEmptyResponseRetry", Value::BoolValue(true)),
        ("enableExploreSubagent", Value::BoolValue(true)),
        ("enableReadToolNegativeOffset", Value::BoolValue(true)),
        ("enableSandboxSharedBuildCache", Value::BoolValue(true)),
        ("longRunningJobs", Value::BoolValue(true)),
        ("nalLoopDetection", Value::BoolValue(true)),
        ("outputNotificationLimit", Value::NumberValue(1000.0)),
        ("subagentSupportInterrupt", Value::BoolValue(true)),
        ("useClientSideSubagent", Value::BoolValue(true)),
        ("dynamicToolProfile", Value::StringValue("final".into())),
    ];
    for (name, value) in entries {
        flags.insert(
            (*name).into(),
            pb::RunInferenceFlagValue {
                value: Some(value.clone()),
            },
        );
    }
    flags
}

fn run_ready(
    request: &pb::RunInferenceRunRequest,
    model: Option<&LocalModel>,
    subagents: pb::RunInferenceSubagentModelConfig,
) -> pb::RunInferenceRunReady {
    let (display_name, model_type) = model
        .map(|model| (model.display_name.clone(), model.model_type))
        .unwrap_or_else(|| (String::new(), ModelType::OpenAi));
    let anthropic = model_type == ModelType::Anthropic;
    let name = display_name.to_ascii_lowercase();
    let claude = anthropic && name.contains("claude");
    let gpt5 = !anthropic && name.starts_with("gpt-5");
    pb::RunInferenceRunReady {
        resolved_model: request.requested_model.clone(),
        routed_model_display_name: None,
        prompt_model_metadata: Some(pb::RunInferencePromptModelMetadata {
            vendor: if anthropic { "anthropic" } else { "openai" }.into(),
            prompt_version: "latest".into(),
            is_claude_4x: claude,
            is_sonnet4: claude && name.contains("sonnet"),
            is_gpt5_family: gpt5,
            is_gpt5: gpt5,
            persona: "auto".into(),
            self_identity_name: "Cursor".into(),
            enable_line_numbers: true,
            agent_mode_configs: agent_mode_configs(),
            ask_question_config: Some(pb::RunInferenceAskQuestionConfig {
                tool_name: "AskQuestion".into(),
                ..Default::default()
            }),
            feature_flags: local_feature_flags(),
            subagent_model_config: Some(subagents),
            ..Default::default()
        }),
        accepts_aborted_finish: true,
        accepts_subagent_model_resolution: true,
        ..Default::default()
    }
}

/// Advertises every configured BYOK model as a legal subagent model.
///
/// Cursor falls back to pinning subagents to the parent model (`force_policy =
/// "parent_pin"`) unless the run ships a subagent model catalog, which is why
/// Task calls collapsed to the parent model. `force_policy = "none"` keeps the
/// client's own resolution and the catalog is what the Task tool description
/// and the model argument are resolved against.
///
/// `parent_model` must be the model **slug** (`model_hash`), not the display
/// name: the client uses it as a key into `modelsBySlug`, so a display name
/// makes the parent model unresolvable and breaks Task calls that do not name
/// a model explicitly.
fn subagent_model_config(
    parent_model: &str,
    models: &[ModelSummary],
    request: &pb::RunInferenceRunRequest,
    official: &[OfficialSlug],
) -> pb::RunInferenceSubagentModelConfig {
    let reserved = official_reserved(official);
    let mut policies = subagent_models::summary_policies(models, &reserved);
    let mut byok = subagent_models::models_from_summaries(models);
    subagent_models::assign_slugs(&mut byok, &reserved);
    let mut existing = policies
        .iter()
        .map(|policy| policy.slug.clone())
        .collect::<HashSet<_>>();
    for slug in official {
        if is_byok_owned_slug(&byok, &slug.slug) || !existing.insert(slug.slug.clone()) {
            continue;
        }
        policies.push(pb::RunInferenceSubagentModelPolicy {
            slug: slug.slug.clone(),
            advertised: slug.advertised,
            valid: slug.valid,
            blocked: slug.blocked,
            requires_max_mode: false,
            representative_cost_dollars: 0.0,
            legacy_aliases: slug.legacy_aliases.clone(),
            turned_off_by_user: false,
        });
    }
    subagent_config(parent_model, request, policies)
}

fn subagent_config(
    parent_model: &str,
    request: &pb::RunInferenceRunRequest,
    policies: Vec<pb::RunInferenceSubagentModelPolicy>,
) -> pb::RunInferenceSubagentModelConfig {
    use pb::run_inference_subagent_model_override::Selection;
    let overrides = request
        .subagent_model_overrides
        .iter()
        .filter_map(|entry| {
            let (kind, model_id) = match entry.selection.as_ref()? {
                Selection::Model(model) if model.model_id == "default" => ("inherit", None),
                Selection::Model(model) if !model.model_id.is_empty() => {
                    ("model", Some(model.model_id.clone()))
                }
                Selection::Inherit(true) => ("inherit", None),
                Selection::Disabled(true) => ("disabled", None),
                _ => return None,
            };
            Some(pb::RunInferenceResolvedSubagentModelOverride {
                subagent_type: entry.subagent_type.clone(),
                kind: kind.into(),
                model_id,
            })
        })
        .collect();
    pb::RunInferenceSubagentModelConfig {
        force_policy: SUBAGENT_FORCE_POLICY_NONE.into(),
        force_model_id: None,
        parent_max_mode: false,
        models: policies,
        overrides,
        task_tool_omitted: false,
        parent_requested_model_name: parent_model.into(),
    }
}

/// Resolves the model slugs a client asks about before spawning subagents.
///
/// Only configured BYOK models can be resolved here; anything else is echoed
/// back untouched so the client keeps its own upstream resolution.
fn resolve_subagent_models(
    resolve: pb::RunInferenceResolveSubagentModels,
    models: &[ModelSummary],
    official: &[OfficialSlug],
) -> pb::RunInferenceSubagentModelsResolved {
    let mut byok = subagent_models::models_from_summaries(models);
    let reserved = official_reserved(official);
    subagent_models::assign_slugs(&mut byok, &reserved);
    resolved_models(resolve, |requested| {
        match subagent_models::resolve_for_client(&byok, requested, &reserved) {
            Ok(Some(model)) => return model.supports_agent.then(|| model.hash.clone()),
            Ok(None) => {}
            Err(_) => return None,
        }
        if is_official_slug(official, requested) && !is_byok_owned_slug(&byok, requested) {
            Some(requested.to_owned())
        } else {
            None
        }
    })
}

fn resolved_models(
    resolve: pb::RunInferenceResolveSubagentModels,
    lookup: impl Fn(&str) -> Option<String>,
) -> pb::RunInferenceSubagentModelsResolved {
    let resolved = resolve
        .requested_models
        .into_iter()
        .map(|requested| pb::RunInferenceResolvedSubagentModel {
            resolved_slug: lookup(&requested),
            requested,
            policy: None,
        })
        .collect();
    pb::RunInferenceSubagentModelsResolved {
        resolution_id: resolve.resolution_id,
        models: resolved,
    }
}

async fn serve_invocation(
    provider: Arc<dyn Provider>,
    run: Arc<LocalRun>,
    cancellation: CancellationToken,
    id: String,
    task_options: Option<crate::cursor::model_options::Options>,
    invocation: ModelInvocation,
    observation: Arc<Observation>,
) -> String {
    use pb::inference_stream_response::Response::ToolCallPart;

    let output = &run.client.output;
    let context_window_tokens = invocation.request.model.context_window_tokens;
    let mut tool_calls = HashMap::<usize, (String, String, String)>::new();
    let mut received_output = false;
    let on_event = |event| {
        if let ModelEvent::ToolCallStart { call_id, name, .. } = &event {
            run.options.tasks.start(call_id, name);
        }
        for response in model_responses(event, &id, &mut tool_calls, context_window_tokens) {
            if !received_output {
                received_output = is_model_output(&response);
            }
            let completed = match &response.response {
                Some(ToolCallPart(tool))
                    if tool.is_complete && project::is_task_tool(&tool.tool_name) =>
                {
                    Some(tool.tool_call_id.clone())
                }
                _ => None,
            };
            let message = pb::run_inference_server_message::Message::InvocationResponse(
                pb::RunInferenceInvocationResponse {
                    invocation_id: id.clone(),
                    response: Some(response),
                },
            );
            if let (Some(tool), Some(options)) = (completed, &task_options) {
                run.options
                    .tasks
                    .complete(&tool, options, || emit(output, message));
            } else {
                emit(output, message);
            }
        }
        Ok(())
    };
    let result = calls::execute(
        provider.as_ref(),
        invocation,
        cancellation.clone(),
        None,
        on_event,
    )
    .await;
    if received_output && result.is_ok() && !cancellation.is_cancelled() {
        observation.observe_inference();
    }
    let message = pb::RunInferenceInvocationEnd {
        invocation_id: id.clone(),
        error: result.err().map(|error| {
            let (code, message) = match error {
                Error::Cancelled => (1, "Model invocation cancelled"),
                Error::CredentialsUnavailable => {
                    (9, "Model credentials unavailable; check protected storage")
                }
                Error::ModelRevoked => (
                    7,
                    "Model access revoked, start a new request with an enabled model",
                ),
                _ => (13, "Model invocation failed"),
            };
            pb::RunInferenceInvocationError {
                code,
                message: message.into(),
                ..Default::default()
            }
        }),
        ..Default::default()
    };
    emit(
        output,
        pb::run_inference_server_message::Message::InvocationEnd(message),
    );
    id
}

fn is_model_output(response: &pb::InferenceStreamResponse) -> bool {
    use pb::inference_stream_response::Response;

    match &response.response {
        Some(Response::TextPart(part)) => !part.text.trim().is_empty(),
        Some(Response::ThinkingPart(part)) => !part.text.trim().is_empty(),
        Some(Response::ToolCallPart(tool)) => {
            tool.is_complete
                && !tool.tool_call_id.trim().is_empty()
                && !tool.tool_name.trim().is_empty()
        }
        _ => false,
    }
}

fn model_responses(
    event: ModelEvent,
    invocation_id: &str,
    tool_calls: &mut HashMap<usize, (String, String, String)>,
    context_window_tokens: Option<u64>,
) -> Vec<pb::InferenceStreamResponse> {
    use pb::inference_stream_response::Response;
    let response = match event {
        ModelEvent::Usage(usage) => {
            return super::usage::responses(usage, context_window_tokens);
        }
        ModelEvent::TextDelta(text) => Response::TextPart(pb::InferenceTextStreamPart {
            text,
            is_final: false,
        }),
        ModelEvent::TextEnd => Response::TextPart(pb::InferenceTextStreamPart {
            text: String::new(),
            is_final: true,
        }),
        ModelEvent::ThinkingDelta(text) => {
            Response::ThinkingPart(pb::InferenceThinkingStreamPart {
                text,
                is_final: false,
                ..Default::default()
            })
        }
        ModelEvent::ThinkingEnd => Response::ThinkingPart(pb::InferenceThinkingStreamPart {
            text: String::new(),
            is_final: true,
            ..Default::default()
        }),
        ModelEvent::ThinkingSignature(signature) => {
            Response::ThinkingPart(pb::InferenceThinkingStreamPart {
                text: String::new(),
                signature: Some(signature),
                is_final: true,
                ..Default::default()
            })
        }
        ModelEvent::RedactedThinking(data) => {
            Response::ThinkingPart(pb::InferenceThinkingStreamPart {
                text: String::new(),
                redacted_data: Some(data),
                is_final: true,
                ..Default::default()
            })
        }
        ModelEvent::ToolCallStart {
            index,
            call_id,
            name,
        } => {
            tool_calls.insert(index, (call_id.clone(), name.clone(), String::new()));
            Response::ToolCallPart(pb::InferenceToolCallStreamPart {
                tool_call_id: call_id,
                tool_name: name,
                args: String::new(),
                is_complete: false,
                tool_index: i32::try_from(index).ok(),
                ..Default::default()
            })
        }
        ModelEvent::ToolCallArgumentsDelta { index, delta } => {
            let Some((call_id, _, arguments)) = tool_calls.get_mut(&index) else {
                return Vec::new();
            };
            arguments.push_str(&delta);
            Response::ToolCallPart(pb::InferenceToolCallStreamPart {
                tool_call_id: call_id.clone(),
                tool_name: String::new(),
                args: delta,
                is_complete: false,
                tool_index: i32::try_from(index).ok(),
                ..Default::default()
            })
        }
        ModelEvent::ToolCallEnd { index } => {
            let Some((call_id, name, arguments)) = tool_calls.remove(&index) else {
                return Vec::new();
            };
            Response::ToolCallPart(pb::InferenceToolCallStreamPart {
                tool_call_id: call_id,
                tool_name: name,
                args: arguments,
                is_complete: true,
                tool_index: i32::try_from(index).ok(),
                ..Default::default()
            })
        }
        ModelEvent::Start { .. } => Response::InvocationId(pb::InferenceInvocationIdInfo {
            invocation_id: invocation_id.into(),
        }),
        ModelEvent::TextStart
        | ModelEvent::ThinkingStart
        | ModelEvent::ProviderReplayState(_)
        | ModelEvent::Done(_) => return Vec::new(),
    };
    vec![pb::InferenceStreamResponse {
        response: Some(response),
        ..Default::default()
    }]
}

fn agent_mode_configs() -> Vec<pb::RunInferenceAgentModeConfig> {
    const MODES: [&str; 6] = ["agent", "chat", "plan", "debug", "triage", "multitask"];
    const SWITCH: [&str; 5] = ["agent", "chat", "plan", "debug", "multitask"];
    MODES
        .into_iter()
        .map(|mode| pb::RunInferenceAgentModeConfig {
            mode_id: mode.into(),
            enable_ask_question_tool: true,
            switch_mode_tool_config: (mode == "agent").then(|| {
                pb::RunInferenceSwitchModeToolConfig {
                    target_modes: SWITCH.into_iter().map(str::to_owned).collect(),
                }
            }),
        })
        .collect()
}

fn invocation_error(output: &Replay, id: String, message: &str) {
    invocation_failure(output, id, 3, message);
}

fn invocation_failure(output: &Replay, id: String, code: i32, message: &str) {
    emit(
        output,
        pb::run_inference_server_message::Message::InvocationEnd(pb::RunInferenceInvocationEnd {
            invocation_id: id,
            error: Some(pb::RunInferenceInvocationError {
                code,
                message: message.into(),
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
}

fn emit(output: &Replay, message: pb::run_inference_server_message::Message) -> bool {
    let message = pb::RunInferenceServerMessage {
        message: Some(message),
    };
    connect::encode_message(&message).is_ok_and(|frame| output.emit(frame))
}

pub(crate) fn decode_append(data: &[u8]) -> Result<pb::RunInferenceClientMessage> {
    pb::RunInferenceClientMessage::decode(data).map_err(Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::cursor::proxy::CursorProxy,
        model::{ModelConfig, ModelConfigInput, ProviderType, OPENAI_CHAT_ENDPOINT},
        network::NetworkClients,
        provider::{Provider, ProviderStream},
        store::Store,
    };
    use axum::http::HeaderMap;
    use futures_util::stream;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    fn byok(hash: &str, model_id: &str, display_name: &str) -> ModelSummary {
        ModelSummary {
            model_hash: hash.into(),
            display_name: display_name.into(),
            model_type: ModelType::OpenAi,
            model_id: model_id.into(),
            provider_type: ProviderType::OpenAiResponses,
            is_default: false,
            context_window_tokens: None,
        }
    }

    fn request(resolution_id: &str, requested: &[&str]) -> pb::RunInferenceResolveSubagentModels {
        pb::RunInferenceResolveSubagentModels {
            resolution_id: resolution_id.into(),
            requested_models: requested.iter().map(|value| (*value).to_owned()).collect(),
        }
    }

    #[test]
    fn selected_gemini_cannot_reenter_the_agent_catalog() {
        let mut gemini = byok("gemini-hash", "gemini-text", "Gemini Text");
        gemini.model_type = ModelType::Gemini;
        gemini.provider_type = ProviderType::Gemini;
        let models = [byok("chat-hash", "chat-model", "Chat Model"), gemini];
        let requested = [
            "gemini-hash",
            "gemini-text",
            "Gemini Text",
            "gemini-text-gemini",
        ];
        let request = pb::RunInferenceRunRequest {
            selected_subagent_models: requested
                .iter()
                .map(|model_id| pb::InferenceRequestedModel {
                    model_id: (*model_id).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let config = subagent_model_config("chat-hash", &models, &request, &[]);
        assert!(config
            .models
            .iter()
            .any(|policy| { policy.slug == "chat-model" && policy.advertised && policy.valid }));
        assert!(config.models.iter().all(|policy| {
            !policy.slug.starts_with("gemini") && !policy.slug.contains("Gemini")
        }));
        let resolved =
            resolve_subagent_models(self::request("gemini-selection", &requested), &models, &[]);
        assert!(resolved
            .models
            .iter()
            .all(|model| model.resolved_slug.is_none()));
        assert_eq!(
            resolve_by_display_name(&models, "Gemini Text", &HashSet::new())
                .unwrap()
                .unwrap()
                .model_hash,
            "gemini-hash"
        );
    }

    #[test]
    fn gemini_alias_does_not_fall_back_to_another_local_or_official_model() {
        let mut gemini = byok("gemini-hash", "gemini-text", "Shared Model");
        gemini.model_type = ModelType::Gemini;
        gemini.provider_type = ProviderType::Gemini;
        let models = [byok("chat-hash", "chat-model", "Shared Model"), gemini];
        let official = [OfficialSlug {
            slug: "gemini-hash".into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec![],
        }];
        let resolved = resolve_subagent_models(
            request(
                "ambiguous-gemini",
                &["Shared Model", "gemini-hash", "gemini-text"],
            ),
            &models,
            &official,
        );
        assert!(resolved
            .models
            .iter()
            .all(|model| model.resolved_slug.is_none()));
    }

    #[test]
    fn official_ids_and_aliases_keep_their_destination_when_gemini_names_collide() {
        let mut gemini = byok("gemini-hash", "official-model", "Official Alias");
        gemini.model_type = ModelType::Gemini;
        gemini.provider_type = ProviderType::Gemini;
        let models = [gemini];
        let official = [OfficialSlug {
            slug: "official-model".into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec!["Official Alias".into()],
        }];
        let resolved = resolve_subagent_models(
            request("official-owner", &["official-model", "Official Alias"]),
            &models,
            &official,
        );
        for entry in resolved.models {
            assert_eq!(
                entry.resolved_slug.as_deref(),
                Some(entry.requested.as_str())
            );
        }
        for selected in ["official-model", "Official Alias"] {
            assert!(
                resolve_by_display_name(&models, selected, &official_reserved(&official))
                    .unwrap()
                    .is_none()
            );
            validate_client_models(
                &models,
                selected,
                &pb::RunInferenceRunRequest {
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: selected.into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                &official,
            )
            .unwrap();
        }
    }

    #[test]
    fn client_agent_main_selected_and_override_reject_text_only_models() {
        let mut gemini = byok("gemini-hash", "gemini-text", "Gemini Text");
        gemini.model_type = ModelType::Gemini;
        gemini.provider_type = ProviderType::Gemini;
        let models = [byok("chat-hash", "chat-model", "Chat Model"), gemini];
        for selected in [
            "gemini-hash",
            "gemini-text",
            "Gemini Text",
            "gemini-text-gemini",
        ] {
            for placement in ["main", "selected", "override"] {
                let mut request = pb::RunInferenceRunRequest::default();
                let selection = pb::InferenceRequestedModel {
                    model_id: selected.into(),
                    ..Default::default()
                };
                let main = match placement {
                    "main" => selected,
                    "selected" => {
                        request.selected_subagent_models.push(selection);
                        "chat-hash"
                    }
                    _ => {
                        request.subagent_model_overrides.push(
                            pb::RunInferenceSubagentModelOverride {
                                subagent_type: "explore".into(),
                                selection: Some(
                                    pb::run_inference_subagent_model_override::Selection::Model(
                                        selection,
                                    ),
                                ),
                            },
                        );
                        "chat-hash"
                    }
                };
                request.requested_model = Some(pb::InferenceRequestedModel {
                    model_id: main.into(),
                    ..Default::default()
                });
                let error = validate_client_models(&models, main, &request, &[]).unwrap_err();
                assert!(error.to_string().contains("does not support Agent"));
            }
        }
    }

    #[test]
    fn client_agent_choices_reject_ambiguous_names_without_switching_models() {
        let models = [
            byok("hash-a", "model-a", "Shared Model"),
            byok("hash-b", "model-b", "Shared Model"),
        ];
        assert!(resolve_by_display_name(&models, "Shared Model", &HashSet::new()).is_err());
        let request = pb::RunInferenceRunRequest {
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: "hash-a".into(),
                ..Default::default()
            }),
            subagent_model_overrides: vec![pb::RunInferenceSubagentModelOverride {
                subagent_type: "explore".into(),
                selection: Some(pb::run_inference_subagent_model_override::Selection::Model(
                    pb::InferenceRequestedModel {
                        model_id: "Shared Model".into(),
                        ..Default::default()
                    },
                )),
            }],
            ..Default::default()
        };
        let error = validate_client_models(&models, "hash-a", &request, &[]).unwrap_err();
        assert!(error.to_string().contains("ambiguous"));
    }

    #[test]
    fn client_agent_choices_require_a_known_destination() {
        use pb::run_inference_subagent_model_override::Selection;

        let models = [byok("chat-hash", "chat-model", "Chat Model")];
        let official = [OfficialSlug {
            slug: "official-model".into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec!["Official Alias".into()],
        }];
        for selected in ["", "unknown-model", "inherit", "disabled"] {
            let selection = pb::InferenceRequestedModel {
                model_id: selected.into(),
                ..Default::default()
            };
            let override_request = pb::RunInferenceRunRequest {
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: "chat-hash".into(),
                    ..Default::default()
                }),
                subagent_model_overrides: vec![pb::RunInferenceSubagentModelOverride {
                    subagent_type: "explore".into(),
                    selection: Some(Selection::Model(selection.clone())),
                }],
                ..Default::default()
            };
            assert!(
                validate_client_models(&models, "chat-hash", &override_request, &official).is_err()
            );

            // Advisory `selected_subagent_models` tolerates stale/unknown picker entries without
            // failing the turn and without advertising them in `subagent_model_config`.
            let picker_request = pb::RunInferenceRunRequest {
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: "chat-hash".into(),
                    ..Default::default()
                }),
                selected_subagent_models: vec![selection],
                ..Default::default()
            };
            validate_client_models(&models, "chat-hash", &picker_request, &official).unwrap();
            let config = subagent_model_config("chat-hash", &models, &picker_request, &official);
            assert!(config.models.iter().all(|policy| policy.slug != selected));
        }
        let request = pb::RunInferenceRunRequest {
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: "chat-hash".into(),
                ..Default::default()
            }),
            selected_subagent_models: [
                "chat-hash",
                "chat-model",
                "Chat Model",
                "official-model",
                "Official Alias",
                "auto",
                "default",
            ]
            .into_iter()
            .map(|selected| pb::InferenceRequestedModel {
                model_id: selected.into(),
                ..Default::default()
            })
            .collect(),
            subagent_model_overrides: vec![
                pb::RunInferenceSubagentModelOverride {
                    subagent_type: "explore".into(),
                    selection: Some(Selection::Inherit(true)),
                },
                pb::RunInferenceSubagentModelOverride {
                    subagent_type: "review".into(),
                    selection: Some(Selection::Disabled(true)),
                },
            ],
            ..Default::default()
        };
        validate_client_models(&models, "chat-hash", &request, &official).unwrap();
    }

    #[test]
    fn client_followup_requires_the_original_bound_parent_identity() {
        let models = [
            byok("chat-hash", "chat-model", "Chat Model"),
            byok("other-hash", "other-model", "Other Model"),
        ];
        for requested in ["", "unknown-model", "other-hash", "default", "auto"] {
            let request = pb::RunInferenceRunRequest {
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: requested.into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert!(validate_client_models(&models, "chat-hash", &request, &[]).is_err());
        }
        for requested in ["chat-hash", "chat-model", "Chat Model", "chat-model-chat-h"] {
            let request = pb::RunInferenceRunRequest {
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: requested.into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            validate_client_models(&models, "chat-hash", &request, &[]).unwrap();
        }
    }

    #[test]
    fn resolves_hashes_ids_and_display_names() {
        let models = [
            byok(
                "8c1030decdf858d7",
                "ttsw-codex-deepseek-v4.1-flash",
                "Deepseek V4.1 Flash (TT Switch)",
            ),
            byok(
                "0b9f3dcf3d1bcef5",
                "ttsw-codex-claude-sonnet-5.5",
                "Claude 5.5 Sonnet (TT Switch)",
            ),
        ];
        let resolved = resolve_subagent_models(
            request(
                "resolution-1",
                &[
                    "8c1030decdf858d7",
                    "ttsw-codex-claude-sonnet-5.5",
                    "Claude 5.5 Sonnet (TT Switch)",
                    "Claude 5.5 Sonnet",
                    "gpt-5.6-sol-medium",
                ],
            ),
            &models,
            &[],
        );
        assert_eq!(resolved.resolution_id, "resolution-1");
        let slugs = resolved
            .models
            .iter()
            .map(|model| (model.requested.as_str(), model.resolved_slug.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            slugs,
            vec![
                ("8c1030decdf858d7", Some("8c1030decdf858d7")),
                ("ttsw-codex-claude-sonnet-5.5", Some("0b9f3dcf3d1bcef5")),
                ("Claude 5.5 Sonnet (TT Switch)", Some("0b9f3dcf3d1bcef5")),
                ("Claude 5.5 Sonnet", Some("0b9f3dcf3d1bcef5")),
                ("gpt-5.6-sol-medium", None),
            ]
        );
    }

    #[test]
    fn keeps_one_entry_per_requested_model_without_models() {
        let resolved = resolve_subagent_models(
            request("resolution-2", &["inherit", "8c1030decdf858d7"]),
            &[],
            &[],
        );
        assert_eq!(resolved.resolution_id, "resolution-2");
        assert_eq!(resolved.models.len(), 2);
        assert!(resolved
            .models
            .iter()
            .all(|model| model.resolved_slug.is_none()));
    }

    #[test]
    fn echoes_unknown_frames_with_their_own_resolution_id() {
        let models = [byok(
            "0b9f3dcf3d1bcef5",
            "ttsw-codex-claude-sonnet-5.5",
            "Claude 5.5 Sonnet (TT Switch)",
        )];
        let resolved = resolve_subagent_models(request("", &[]), &models, &[]);
        assert!(resolved.resolution_id.is_empty());
        assert!(resolved.models.is_empty());
    }

    #[test]
    fn resolves_official_slug_when_catalog_contains_it() {
        let official = [OfficialSlug {
            slug: "gpt-5.6-sol-medium".into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec![],
        }];
        let resolved = resolve_subagent_models(
            request("resolution-official", &["gpt-5.6-sol-medium"]),
            &[],
            &official,
        );
        assert_eq!(
            resolved.models[0].resolved_slug.as_deref(),
            Some("gpt-5.6-sol-medium")
        );
    }

    #[test]
    fn run_ready_advertises_every_byok_model_without_pinning() {
        let models = [
            byok(
                "8c1030decdf858d7",
                "ttsw-codex-deepseek-v4.1-flash",
                "Deepseek V4.1 Flash (TT Switch)",
            ),
            byok(
                "0b9f3dcf3d1bcef5",
                "ttsw-codex-claude-sonnet-5.5",
                "Claude 5.5 Sonnet (TT Switch)",
            ),
        ];
        let local = LocalModel {
            display_name: "Deepseek V4.1 Flash (TT Switch)".into(),
            model_type: ModelType::OpenAi,
            context_window_tokens: None,
        };
        let ready = run_ready(
            &Default::default(),
            Some(&local),
            subagent_model_config("8c1030decdf858d7", &models, &Default::default(), &[]),
        );
        assert!(ready.routed_model_display_name.is_none());
        let metadata = ready
            .prompt_model_metadata
            .expect("prompt metadata is required");
        assert!(metadata.enable_line_numbers);
        assert_eq!(
            metadata
                .feature_flags
                .get("dynamicToolProfile")
                .and_then(|flag| flag.value.as_ref()),
            Some(&pb::run_inference_flag_value::Value::StringValue(
                "final".into()
            ))
        );
        let config = metadata
            .subagent_model_config
            .expect("subagent model config must be advertised");
        assert_eq!(config.force_policy, SUBAGENT_FORCE_POLICY_NONE);
        assert!(config.force_model_id.is_none());
        assert_eq!(config.parent_requested_model_name, "8c1030decdf858d7");
        assert!(!config.task_tool_omitted);
        assert!(
            config
                .models
                .iter()
                .any(|model| model.slug == config.parent_requested_model_name),
            "the parent slug must be part of the catalog so unnamed Task calls resolve"
        );
        let parent_hash = config
            .models
            .iter()
            .find(|model| model.slug == config.parent_requested_model_name)
            .expect("parent hash entry");
        assert!(!parent_hash.advertised);
        assert!(parent_hash.valid);
        let advertised = config
            .models
            .iter()
            .filter(|model| model.advertised)
            .map(|model| model.slug.as_str())
            .collect::<HashSet<_>>();
        assert!(advertised.contains("deepseek-v4.1-flash-tt-switch"));
        assert!(advertised.contains("claude-5.5-sonnet-tt-switch"));
        assert!(config
            .models
            .iter()
            .all(|model| !model.blocked && !model.turned_off_by_user && !model.requires_max_mode));
    }

    #[test]
    fn run_ready_still_advertises_an_empty_catalog_without_models() {
        let local = LocalModel {
            display_name: "GPT 6.1 Sol (TT Switch)".into(),
            model_type: ModelType::OpenAi,
            context_window_tokens: None,
        };
        let ready = run_ready(
            &Default::default(),
            Some(&local),
            subagent_model_config("4c3368f26587305a", &[], &Default::default(), &[]),
        );
        assert!(ready.routed_model_display_name.is_none());
        let config = ready
            .prompt_model_metadata
            .expect("prompt metadata is required")
            .subagent_model_config
            .expect("config is advertised even with no BYOK models");
        assert_eq!(config.force_policy, SUBAGENT_FORCE_POLICY_NONE);
        assert!(config.models.is_empty());
        assert_eq!(config.parent_requested_model_name, "4c3368f26587305a");
    }

    #[test]
    fn subagent_catalog_excludes_display_names_from_parent_lookup() {
        let models = [byok(
            "0b9f3dcf3d1bcef5",
            "ttsw-codex-claude-sonnet-5.5",
            "Claude 5.5 Sonnet (TT Switch)",
        )];
        let config = subagent_model_config("8c1030decdf858d7", &models, &Default::default(), &[]);
        assert_eq!(config.parent_requested_model_name, "8c1030decdf858d7");
        assert!(
            !config
                .models
                .iter()
                .any(|model| model.slug == "Deepseek V4.1 Flash (TT Switch)"),
            "display names must never be used as slugs"
        );
        assert!(config
            .models
            .iter()
            .any(|model| { model.slug == "claude-5.5-sonnet-tt-switch" && model.advertised }));
    }

    #[test]
    fn official_slug_keeps_ownership_of_an_unassigned_hash6_alias() {
        let models = [byok(
            "8c1030decdf858d7",
            "ttsw-codex-deepseek-v4.1-flash",
            "Deepseek V4.1 Flash (TT Switch)",
        )];
        let official = [OfficialSlug {
            slug: "deepseek-v4.1-flash-tt-switch-8c1030".into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec![],
        }];
        let resolved = resolve_subagent_models(
            request(
                "resolution-hash6",
                &[
                    "deepseek-v4.1-flash-tt-switch",
                    "deepseek-v4.1-flash-tt-switch-8c1030",
                ],
            ),
            &models,
            &official,
        );
        assert_eq!(
            resolved.models[0].resolved_slug.as_deref(),
            Some("8c1030decdf858d7")
        );
        assert_eq!(
            resolved.models[1].resolved_slug.as_deref(),
            Some("deepseek-v4.1-flash-tt-switch-8c1030")
        );
    }

    #[test]
    fn true_official_collision_keeps_clean_slug_official() {
        let models = [byok(
            "8c1030decdf858d7",
            "ttsw-codex-deepseek-v4.1-flash",
            "Deepseek V4.1 Flash (TT Switch)",
        )];
        let official = [OfficialSlug {
            slug: "deepseek-v4.1-flash-tt-switch".into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec![],
        }];
        let resolved = resolve_subagent_models(
            request(
                "resolution-true-collision",
                &[
                    "deepseek-v4.1-flash-tt-switch",
                    "deepseek-v4.1-flash-tt-switch-8c1030",
                ],
            ),
            &models,
            &official,
        );
        assert_eq!(
            resolved.models[0].resolved_slug.as_deref(),
            Some("deepseek-v4.1-flash-tt-switch")
        );
        assert_eq!(
            resolved.models[1].resolved_slug.as_deref(),
            Some("8c1030decdf858d7")
        );
    }

    #[derive(Default)]
    struct SilentProvider;

    impl Provider for SilentProvider {
        fn stream(
            &self,
            _invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> ProviderStream {
            let events: Vec<crate::Result<ModelEvent>> = Vec::new();
            Box::pin(stream::iter(events))
        }
    }

    fn deepseek_input() -> ModelConfigInput {
        ModelConfigInput {
            sort_order: 1,
            display_name: "Deepseek V4.1 Flash (TT Switch)".into(),
            group_name: None,
            model_type: ModelType::OpenAi,
            base_url: "http://127.0.0.1:15721".into(),
            use_full_url: false,
            api_key: "PROXY_MANAGED".into(),
            tooltip_data: "0.11x".into(),
            model_id: "ttsw-codex-deepseek-v4.1-flash".into(),
            reasoning_effort: None,
            openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
            openai_extra_params_enabled: false,
            openai_extra_params: serde_json::json!({}),
            custom_headers_enabled: false,
            custom_headers: serde_json::json!({}),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: serde_json::json!({}),
            context_window_tokens: Some(128_000),
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            anthropic_thinking_effort: None,
            thinking_budget_tokens: None,
        }
    }

    async fn inference_with_deepseek() -> (tempfile::TempDir, Store, ModelConfig) {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        let model = store.create_model(&deepseek_input()).await.unwrap();
        (directory, store, model)
    }

    fn run_request(model_id: &str) -> pb::RunInferenceClientMessage {
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conversation-hash6".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model_id.into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
    }

    fn assert_local(route: &InferenceRoute) {
        assert!(
            matches!(route, InferenceRoute::Local(_)),
            "expected BYOK Local route, got Upstream"
        );
    }

    #[tokio::test]
    async fn begin_rejects_a_text_only_parent_before_binding_the_request() {
        let (_directory, store, _model) = inference_with_deepseek().await;
        let gemini = store
            .create_model(&ModelConfigInput {
                model_type: ModelType::Gemini,
                model_id: "gemini-text".into(),
                display_name: "Gemini Text".into(),
                ..deepseek_input()
            })
            .await
            .unwrap();
        let proxy =
            CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
        let service = InferenceService::new(
            store.clone(),
            Arc::new(SilentProvider),
            OfficialCatalog::new(),
            proxy,
            InferenceBudget::default(),
        );
        let request = run_request(&gemini.model_hash);
        let result = service
            .begin(
                "text-only-parent",
                0,
                &request.encode_to_vec(),
                &request,
                &HeaderMap::new(),
            )
            .await;
        assert!(matches!(result, Err(Error::Protocol(_))));
        assert!(service.route("text-only-parent").is_none());
        service.shutdown().await;
        store.close().await;
    }

    #[tokio::test]
    async fn client_followup_run_request_cannot_select_a_text_only_subagent() {
        let (_directory, store, model) = inference_with_deepseek().await;
        let gemini = store
            .create_model(&ModelConfigInput {
                model_type: ModelType::Gemini,
                model_id: "gemini-text".into(),
                display_name: "Gemini Text".into(),
                ..deepseek_input()
            })
            .await
            .unwrap();
        let catalog = OfficialCatalog::new();
        catalog.remember_run_ready(
            [0; 32],
            vec![OfficialSlug {
                slug: "official-model".into(),
                advertised: true,
                valid: true,
                blocked: false,
                legacy_aliases: vec![],
            }],
        );
        let proxy =
            CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
        let service = InferenceService::new(
            store.clone(),
            Arc::new(SilentProvider),
            catalog,
            proxy,
            InferenceBudget::default(),
        );
        let request = run_request(&model.model_hash);
        let route = service
            .begin(
                "followup-selection",
                0,
                &request.encode_to_vec(),
                &request,
                &HeaderMap::new(),
            )
            .await
            .unwrap();
        let InferenceRoute::Local(run) = route else {
            panic!("expected local route");
        };
        let mut output = run.client.subscribe();
        let ready = output.recv().await.unwrap();
        assert_eq!(connect::decode_frames(&ready).unwrap()[0].0, 0);
        let mut followup = request;
        let Some(pb::run_inference_client_message::Message::RunRequest(request)) =
            followup.message.as_mut()
        else {
            unreachable!();
        };
        request
            .selected_subagent_models
            .push(pb::InferenceRequestedModel {
                model_id: gemini.model_hash,
                ..Default::default()
            });
        run.client
            .append(1, &followup.encode_to_vec(), followup.clone())
            .unwrap();
        let terminal = tokio::time::timeout(std::time::Duration::from_secs(2), output.recv())
            .await
            .unwrap()
            .unwrap();
        let frames = connect::decode_frames(&terminal).unwrap();
        assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
        let error: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
        assert_eq!(error["error"]["code"], "invalid_argument");
        assert!(error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("does not support Agent"));
        assert!(output.recv().await.is_none());
        service.shutdown().await;
        store.close().await;
    }

    #[tokio::test]
    async fn client_run_reuses_its_official_catalog_snapshot() {
        let (_directory, store, model) = inference_with_deepseek().await;
        let catalog = OfficialCatalog::new();
        let official = |slug: &str| OfficialSlug {
            slug: slug.into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec![],
        };
        catalog.remember_run_ready([0; 32], vec![official("official-before")]);
        let proxy =
            CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
        let service = InferenceService::new(
            store.clone(),
            Arc::new(SilentProvider),
            catalog.clone(),
            proxy,
            InferenceBudget::default(),
        );
        let request = run_request(&model.model_hash);
        let route = service
            .begin(
                "catalog-snapshot",
                0,
                &request.encode_to_vec(),
                &request,
                &HeaderMap::new(),
            )
            .await
            .unwrap();
        catalog.remember_run_ready([0; 32], vec![official("official-after")]);
        let InferenceRoute::Local(run) = route else {
            panic!("expected local route");
        };
        let mut output = run.client.subscribe();
        let ready = output.recv().await.unwrap();
        let frames = connect::decode_frames(&ready).unwrap();
        let ready = pb::RunInferenceServerMessage::decode(frames[0].1.clone()).unwrap();
        let Some(pb::run_inference_server_message::Message::RunReady(ready)) = ready.message else {
            panic!("expected RunReady");
        };
        let policies = ready
            .prompt_model_metadata
            .unwrap()
            .subagent_model_config
            .unwrap()
            .models;
        assert!(policies
            .iter()
            .any(|policy| policy.slug == "official-before"));
        assert!(!policies
            .iter()
            .any(|policy| policy.slug == "official-after"));
        let resolve = pb::RunInferenceClientMessage {
            message: Some(
                pb::run_inference_client_message::Message::ResolveSubagentModels(self::request(
                    "snapshot-resolution",
                    &["official-before", "official-after"],
                )),
            ),
        };
        run.client
            .append(1, &resolve.encode_to_vec(), resolve.clone())
            .unwrap();
        let resolved = output.recv().await.unwrap();
        let frames = connect::decode_frames(&resolved).unwrap();
        let resolved = pb::RunInferenceServerMessage::decode(frames[0].1.clone()).unwrap();
        let Some(pb::run_inference_server_message::Message::SubagentModelsResolved(resolved)) =
            resolved.message
        else {
            panic!("expected resolved models");
        };
        assert_eq!(
            resolved.models[0].resolved_slug.as_deref(),
            Some("official-before")
        );
        assert!(resolved.models[1].resolved_slug.is_none());
        service.shutdown().await;
        store.close().await;
    }

    #[tokio::test]
    async fn begin_routes_clean_and_hash6_byok_slugs_to_local() {
        let (_directory, store, model) = inference_with_deepseek().await;
        let token = [0u8; 32];
        let catalog = OfficialCatalog::new();
        catalog.remember_run_ready(
            token,
            vec![
                OfficialSlug {
                    slug: "composer-2".into(),
                    advertised: true,
                    valid: true,
                    blocked: false,
                    legacy_aliases: vec![],
                },
                OfficialSlug {
                    slug: "grok-4.6".into(),
                    advertised: true,
                    valid: true,
                    blocked: false,
                    legacy_aliases: vec![],
                },
            ],
        );
        let proxy =
            CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
        let service = InferenceService::new(
            store.clone(),
            Arc::new(SilentProvider),
            catalog,
            proxy.clone(),
            InferenceBudget::default(),
        );

        let clean = "deepseek-v4.1-flash-tt-switch";
        let hash6 = format!("{clean}-{}", &model.model_hash[..6]);
        let headers = HeaderMap::new();

        let clean_request = run_request(clean);
        let clean_route = service
            .begin(
                "req-clean",
                0,
                &clean_request.encode_to_vec(),
                &clean_request,
                &headers,
            )
            .await
            .unwrap();
        assert_local(&clean_route);

        let hash_request = run_request(&hash6);
        let hash_bytes = hash_request.encode_to_vec();
        let hash6_route = service
            .begin("req-hash6", 0, &hash_bytes, &hash_request, &headers)
            .await
            .unwrap();
        assert_local(&hash6_route);

        let polluted = OfficialCatalog::new();
        polluted.remember_run_ready(
            token,
            vec![OfficialSlug {
                slug: hash6.clone(),
                advertised: true,
                valid: true,
                blocked: false,
                legacy_aliases: vec![],
            }],
        );
        assert!(polluted.is_official_slug(token, &hash6));
        let polluted_service = InferenceService::new(
            store,
            Arc::new(SilentProvider),
            polluted,
            proxy,
            InferenceBudget::default(),
        );
        let official_route = polluted_service
            .begin(
                "req-polluted-hash6",
                0,
                &hash_bytes,
                &hash_request,
                &headers,
            )
            .await
            .unwrap();
        assert!(matches!(official_route, InferenceRoute::Upstream(_)));
    }

    #[tokio::test]
    async fn run_ready_variant_harvest_does_not_break_subsequent_official_or_byok_runs() {
        let (_directory, store, model) = inference_with_deepseek().await;
        let token = [0u8; 32];
        let catalog = OfficialCatalog::new();
        let slug = |name: &str| OfficialSlug {
            slug: name.into(),
            advertised: true,
            valid: true,
            blocked: false,
            legacy_aliases: vec![],
        };
        // Step 1: AvailableModels seeds top-level selectable official slugs.
        catalog.remember_available_models(
            token,
            vec![
                slug("grok-4.7"),
                slug("grok-4.6"),
                slug("claude-opus-5-5"),
                slug("gpt-6.2-sol"),
            ],
        );
        // Step 2: An upstream prewarm RunReady harvests ONLY expanded variant slugs.
        catalog.remember_run_ready(
            token,
            vec![
                slug("grok-4.7-high"),
                slug("cursor-grok-4.6-high"),
                slug("claude-opus-5-5-high"),
                slug("gpt-6.2-sol-high"),
            ],
        );
        let proxy =
            CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
        let service = InferenceService::new(
            store.clone(),
            Arc::new(SilentProvider),
            catalog,
            proxy,
            InferenceBudget::default(),
        );
        let picker_models = [
            "default",
            "grok-4.7",
            "grok-4.6",
            "claude-opus-5-5",
            "gpt-6.2-sol",
            "stale-disabled-byok-hash",
            model.model_hash.as_str(),
        ]
        .into_iter()
        .map(|id| pb::InferenceRequestedModel {
            model_id: id.into(),
            ..Default::default()
        })
        .collect::<Vec<_>>();

        // Step 3: Subsequent native official run (`grok-4.7`) must still route upstream.
        let official_msg = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-official".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: "grok-4.7".into(),
                        ..Default::default()
                    }),
                    selected_subagent_models: picker_models.clone(),
                    ..Default::default()
                },
            )),
        };
        let official_route = service
            .begin(
                "req-official-after-harvest",
                0,
                &official_msg.encode_to_vec(),
                &official_msg,
                &HeaderMap::new(),
            )
            .await
            .unwrap();
        assert!(matches!(official_route, InferenceRoute::Upstream(_)));

        // Step 4: Subsequent local BYOK run must still route locally even with picker official
        // models and stale disabled BYOK hashes in `selected_subagent_models`.
        let byok_msg = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-byok".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        ..Default::default()
                    }),
                    selected_subagent_models: picker_models,
                    ..Default::default()
                },
            )),
        };
        let byok_route = service
            .begin(
                "req-byok-after-harvest",
                0,
                &byok_msg.encode_to_vec(),
                &byok_msg,
                &HeaderMap::new(),
            )
            .await
            .unwrap();
        assert_local(&byok_route);
        service.shutdown().await;
        store.close().await;
    }

    struct RecordingUsageProvider {
        invocations: Arc<Mutex<Vec<ModelInvocation>>>,
    }

    impl Provider for RecordingUsageProvider {
        fn stream(
            &self,
            invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> ProviderStream {
            self.invocations.lock().push(invocation);
            let events: Vec<crate::Result<ModelEvent>> = vec![
                Ok(ModelEvent::Usage(crate::model::Usage {
                    input_tokens: Some(1_000),
                    output_tokens: Some(100),
                    total_tokens: Some(1_100),
                    cache_read_tokens: Some(0),
                    cache_write_tokens: Some(0),
                    ..Default::default()
                })),
                Ok(ModelEvent::TextDelta("ok".into())),
                Ok(ModelEvent::Done(crate::provider::FinishReason::Stop)),
            ];
            Box::pin(stream::iter(events))
        }
    }

    #[tokio::test]
    async fn parameterless_run_inference_falls_back_to_global_default_context_window() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}",
            directory.path().join("default-context.db").display()
        );
        let store = Store::connect(&url).await.unwrap();
        store.set_default_context_window("500k").await.unwrap();

        let mut no_limit_input = deepseek_input();
        no_limit_input.model_id = "no-limit-model".into();
        no_limit_input.display_name = "No Limit".into();
        no_limit_input.context_window_tokens = None;
        let no_limit = store.create_model(&no_limit_input).await.unwrap();

        let with_limit = store.create_model(&deepseek_input()).await.unwrap();

        let invocations = Arc::new(Mutex::new(Vec::new()));
        let provider = Arc::new(RecordingUsageProvider {
            invocations: invocations.clone(),
        });
        let proxy =
            CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
        let service = InferenceService::new(
            store.clone(),
            provider,
            OfficialCatalog::new(),
            proxy,
            InferenceBudget::default(),
        );

        let run_case =
            |request_id: &'static str, model_hash: String, context_param: Option<&'static str>| {
                let service = service.clone();
                async move {
                    let parameters = context_param
                        .map(|value| {
                            vec![pb::InferenceModelParameterValue {
                                id: "context".into(),
                                value: value.into(),
                            }]
                        })
                        .unwrap_or_default();
                    let start = pb::RunInferenceClientMessage {
                        message: Some(pb::run_inference_client_message::Message::RunRequest(
                            pb::RunInferenceRunRequest {
                                conversation_id: format!("conv-{request_id}"),
                                requested_model: Some(pb::InferenceRequestedModel {
                                    model_id: model_hash,
                                    parameters,
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        )),
                    };
                    let route = service
                        .begin(
                            request_id,
                            0,
                            &start.encode_to_vec(),
                            &start,
                            &HeaderMap::new(),
                        )
                        .await
                        .unwrap();
                    let InferenceRoute::Local(run) = route else {
                        panic!("expected local route");
                    };
                    let mut output = run.client.subscribe();
                    let _ready = output.recv().await.unwrap();

                    let invoke = pb::RunInferenceClientMessage {
                        message: Some(pb::run_inference_client_message::Message::InvokeModel(
                            pb::RunInferenceInvokeModel {
                                invocation_id: format!("inv-{request_id}"),
                                request: Some(pb::InferenceStreamRequest {
                                    messages: vec![pb::InferenceCoreMessage {
                                        role: 1,
                                        content: Some(pb::inference_core_message::Content::Text(
                                            "hi".into(),
                                        )),
                                        ..Default::default()
                                    }],
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                        )),
                    };
                    run.client
                        .append(1, &invoke.encode_to_vec(), invoke)
                        .unwrap();
                    let finish = pb::RunInferenceClientMessage {
                        message: Some(pb::run_inference_client_message::Message::FinishRun(
                            Default::default(),
                        )),
                    };
                    run.client
                        .append(2, &finish.encode_to_vec(), finish)
                        .unwrap();

                    let mut extended_max_tokens = None;
                    while let Some(frame) = output.recv().await {
                        for (flags, payload) in connect::decode_frames(&frame).unwrap() {
                            if flags & connect::END_STREAM_FLAG != 0 {
                                continue;
                            }
                            let msg = pb::RunInferenceServerMessage::decode(payload).unwrap();
                            if let Some(
                                pb::run_inference_server_message::Message::InvocationResponse(resp),
                            ) = msg.message
                            {
                                if let Some(
                                    pb::inference_stream_response::Response::ExtendedUsage(usage),
                                ) = resp.response.and_then(|inner| inner.response)
                                {
                                    extended_max_tokens = Some(usage.max_tokens);
                                }
                            }
                        }
                    }
                    extended_max_tokens
                }
            };

        // 1. Parameterless call on model without context window falls back to global 500k.
        let global_max = run_case("fallback-global", no_limit.model_hash.clone(), None).await;
        assert_eq!(global_max, Some(500_000));

        // 2. Parameterless call on model with 128k uses model's 128k instead of global 500k.
        let model_max = run_case("prefer-model", with_limit.model_hash.clone(), None).await;
        assert_eq!(model_max, Some(128_000));

        // 3. Explicit request parameter (800k) overrides both model and global default.
        let explicit_max = run_case("explicit-param", no_limit.model_hash, Some("800k")).await;
        assert_eq!(explicit_max, Some(800_000));

        let recorded: Vec<Option<u64>> = invocations
            .lock()
            .iter()
            .map(|inv| inv.request.model.context_window_tokens)
            .collect();
        assert_eq!(recorded, vec![Some(500_000), Some(128_000), Some(800_000)]);

        service.shutdown().await;
        store.close().await;
    }

    #[test]
    fn subagent_model_config_preserves_cjk_byok_and_official_run_ready_policies() {
        let models = [
            byok("cjk-hash-001", "qwen-max", "千问"),
            byok("fallback-hash", "fallback-model", "星火"),
            byok("ascii-hash-002", "deepseek-v4", "Deepseek V4"),
        ];
        let official = [
            OfficialSlug {
                slug: "fallback-hash-fallba".into(),
                advertised: true,
                valid: true,
                blocked: false,
                legacy_aliases: vec![],
            },
            OfficialSlug {
                slug: "blocked-official".into(),
                advertised: false,
                valid: true,
                blocked: true,
                legacy_aliases: vec!["blocked-legacy".into()],
            },
            OfficialSlug {
                slug: "hidden-official".into(),
                advertised: false,
                valid: false,
                blocked: false,
                legacy_aliases: vec!["hidden-legacy".into()],
            },
        ];
        let request = pb::RunInferenceRunRequest {
            selected_subagent_models: [
                "cjk-hash-001",
                "fallback-hash",
                "ascii-hash-002",
                "Deepseek V4",
                "blocked-official",
                "blocked-legacy",
                "hidden-official",
                "auto",
            ]
            .into_iter()
            .map(|id| pb::InferenceRequestedModel {
                model_id: id.into(),
                ..Default::default()
            })
            .collect(),
            ..Default::default()
        };

        let config = subagent_model_config("cjk-hash-001", &models, &request, &official);

        let cjk = config
            .models
            .iter()
            .find(|policy| policy.slug == "cjk-hash-001-cjk-ha")
            .expect("CJK BYOK advertised policy must exist");
        assert!(cjk.advertised);
        assert!(cjk.valid);

        let fallback = config
            .models
            .iter()
            .find(|policy| policy.slug == "fallback-hash")
            .expect("hash-fallback BYOK policy must exist");
        assert!(
            fallback.advertised,
            "BYOK model whose slug falls back to model.hash must remain advertised"
        );
        assert!(fallback.valid);

        let blocked = config
            .models
            .iter()
            .find(|policy| policy.slug == "blocked-official")
            .expect("blocked official policy must exist");
        assert!(blocked.blocked);
        assert!(!blocked.advertised);
        assert!(blocked.valid);
        assert_eq!(blocked.legacy_aliases, vec!["blocked-legacy"]);

        let hidden = config
            .models
            .iter()
            .find(|policy| policy.slug == "hidden-official")
            .expect("hidden official policy must exist");
        assert!(!hidden.blocked);
        assert!(!hidden.advertised);
        assert!(!hidden.valid);
        assert_eq!(hidden.legacy_aliases, vec!["hidden-legacy"]);

        for leaked in ["auto", "blocked-legacy", "hidden-legacy", "Deepseek V4"] {
            assert!(
                config.models.iter().all(|policy| policy.slug != leaked),
                "policy list must not leak standalone slug {leaked:?}"
            );
        }
        let unique_slugs = config
            .models
            .iter()
            .map(|policy| policy.slug.as_str())
            .collect::<HashSet<_>>();
        assert_eq!(
            unique_slugs.len(),
            config.models.len(),
            "policy list must not contain duplicate slugs"
        );
    }

    #[test]
    fn selected_subagent_models_rejects_ambiguous_byok_names() {
        let models = [
            byok("hash-a", "model-a", "Shared Model"),
            byok("hash-b", "model-b", "Shared Model"),
        ];
        let request = pb::RunInferenceRunRequest {
            requested_model: Some(pb::InferenceRequestedModel {
                model_id: "hash-a".into(),
                ..Default::default()
            }),
            selected_subagent_models: vec![pb::InferenceRequestedModel {
                model_id: "Shared Model".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let error = validate_client_models(&models, "hash-a", &request, &[]).unwrap_err();
        assert!(error.to_string().contains("ambiguous"));
    }

    #[tokio::test]
    async fn cold_catalog_upstream_failure_fetches_available_models_at_most_once() {
        use axum::{http::StatusCode, routing::any, Router};
        use std::sync::atomic::AtomicUsize;

        let (_directory, store, model) = inference_with_deepseek().await;
        let gemini = store
            .create_model(&ModelConfigInput {
                model_type: ModelType::Gemini,
                model_id: "gemini-text".into(),
                display_name: "Gemini Text".into(),
                ..deepseek_input()
            })
            .await
            .unwrap();

        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().fallback(any(move || {
                let counted = counted.clone();
                async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    StatusCode::SERVICE_UNAVAILABLE
                }
            }));
            axum::serve(listener, app).await.unwrap();
        });

        let proxy = CursorProxy::with_upstream(NetworkClients::new(store.clone()), upstream_url);
        let service = InferenceService::new(
            store.clone(),
            Arc::new(SilentProvider),
            OfficialCatalog::new(),
            proxy,
            InferenceBudget::default(),
        );

        // 1. Unknown parent model with cold catalog and failing upstream fetches at most once.
        let unknown = run_request("nonexistent-official");
        let err = service
            .begin(
                "cold-unknown",
                0,
                &unknown.encode_to_vec(),
                &unknown,
                &HeaderMap::new(),
            )
            .await;
        assert!(matches!(err, Err(Error::Protocol(_))));
        assert_eq!(hits.swap(0, Ordering::SeqCst), 1);

        // 2. Display-name BYOK alias + unknown subagent override still fetches at most once.
        let alias_with_override = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-alias-override".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: "Deepseek V4.1 Flash (TT Switch)".into(),
                        ..Default::default()
                    }),
                    subagent_model_overrides: vec![pb::RunInferenceSubagentModelOverride {
                        subagent_type: "explore".into(),
                        selection: Some(
                            pb::run_inference_subagent_model_override::Selection::Model(
                                pb::InferenceRequestedModel {
                                    model_id: "unknown-subagent".into(),
                                    ..Default::default()
                                },
                            ),
                        ),
                    }],
                    ..Default::default()
                },
            )),
        };
        let err = service
            .begin(
                "cold-alias-override",
                0,
                &alias_with_override.encode_to_vec(),
                &alias_with_override,
                &HeaderMap::new(),
            )
            .await;
        assert!(matches!(err, Err(Error::Protocol(_))));
        assert_eq!(hits.swap(0, Ordering::SeqCst), 1);

        // 3. Local-only validation errors (non-agent Gemini model, empty subagent override) do
        // not trigger any upstream AvailableModels fetch.
        let gemini_req = run_request(&gemini.model_hash);
        let err = service
            .begin(
                "cold-gemini",
                0,
                &gemini_req.encode_to_vec(),
                &gemini_req,
                &HeaderMap::new(),
            )
            .await;
        assert!(matches!(err, Err(Error::Protocol(_))));
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        let empty_override = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-empty-override".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash,
                        ..Default::default()
                    }),
                    subagent_model_overrides: vec![pb::RunInferenceSubagentModelOverride {
                        subagent_type: "explore".into(),
                        selection: Some(
                            pb::run_inference_subagent_model_override::Selection::Model(
                                pb::InferenceRequestedModel {
                                    model_id: String::new(),
                                    ..Default::default()
                                },
                            ),
                        ),
                    }],
                    ..Default::default()
                },
            )),
        };
        let err = service
            .begin(
                "cold-empty-override",
                0,
                &empty_override.encode_to_vec(),
                &empty_override,
                &HeaderMap::new(),
            )
            .await;
        assert!(matches!(err, Err(Error::Protocol(_))));
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        service.shutdown().await;
        server.abort();
        store.close().await;
    }

    #[tokio::test]
    async fn handshake_error_classifies_truncates_utf8_and_respects_shutdown() {
        let long_cjk = "中".repeat(500); // 1500 UTF-8 bytes
        let Some(HandshakeError::Protocol(truncated)) =
            HandshakeError::from_error(&Error::Protocol(long_cjk))
        else {
            panic!("expected HandshakeError::Protocol");
        };
        assert!(truncated.len() <= MAX_HANDSHAKE_ERROR_BYTES);
        assert_eq!(truncated.len(), 1023);
        assert!(truncated.chars().all(|ch| ch == '中'));

        assert_eq!(
            HandshakeError::from_error(&Error::Protocol("plain detail".into())),
            Some(HandshakeError::Protocol("plain detail".into()))
        );
        assert!(matches!(
            HandshakeError::from_error(&Error::ModelRevoked)
                .unwrap()
                .into_error(),
            Error::ModelRevoked
        ));
        assert!(matches!(
            HandshakeError::from_error(&Error::Capacity("limit"))
                .unwrap()
                .to_error(),
            Error::Capacity("limit")
        ));
        assert!(HandshakeError::from_error(&Error::Cancelled).is_none());
        assert!(HandshakeError::from_error(&Error::Provider("upstream".into())).is_none());

        let (_directory, store, _model) = inference_with_deepseek().await;
        let proxy =
            CursorProxy::with_upstream(NetworkClients::new(store.clone()), "http://127.0.0.1:0");
        let service = InferenceService::new(
            store.clone(),
            Arc::new(SilentProvider),
            OfficialCatalog::new(),
            proxy,
            InferenceBudget::default(),
        );
        service.shutdown().await;
        service.fail_handshake("after-shutdown", [0; 32], &Error::ModelRevoked);
        assert!(service.current_generation().failures.lock().is_empty());
        store.close().await;
    }
}
