//! In-memory capture window, SQLite persistence, and SSE notifications.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::broadcast;

use crate::decode::hydrate_stored_exchange;
use crate::types::{
    ConversationSummary, Error, Exchange, ExchangeSummary, Header, Result, StoreEvent,
    StoreEventKind, SummaryPage,
};

const EVENT_CAPACITY: usize = 256;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Newest-first window the debug UI loads unless the caller asks for another size.
pub const DEFAULT_SUMMARY_LIMIT: u32 = 500;
/// Hard cap so `/api/exchanges` cannot dump the whole table into the browser.
pub const MAX_SUMMARY_LIMIT: u32 = 2_000;

thread_local! {
    /// How many [`ExchangeStore::apply_update`] closures are running on this
    /// thread. The store lock is not reentrant, so a callback that reached back
    /// into the store would deadlock; this turns that into a reported failure.
    static UPDATE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Marks the scope in which a caller's update closure runs under the lock.
struct UpdateScope;

impl UpdateScope {
    fn enter() -> Self {
        UPDATE_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for UpdateScope {
    fn drop(&mut self) {
        UPDATE_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Whether this thread is inside an update closure, and so must not take the
/// store lock again.
fn inside_update() -> bool {
    UPDATE_DEPTH.with(std::cell::Cell::get) > 0
}

/// Why a reentrant call was refused.
///
/// Kept apart from [`Inner::last_error`] because the write that usually follows
/// a successful update clears that field, which would hide the violation, and
/// because reporting it must not touch the lock the caller already holds.
#[derive(Debug, Default)]
struct Refusals(Mutex<Option<String>>);

impl Refusals {
    /// Records a refused call without touching the store lock.
    fn record(&self, operation: &str) {
        *self.0.lock() = Some(format!(
            "{operation} was called from inside an update closure and was refused"
        ));
    }
}

/// Reports a refused reentrant call without blocking on the lock it would
/// deadlock on. Returns `true` when the call must be refused.
fn refuse_reentrancy(store: &ExchangeStore, operation: &'static str) -> bool {
    if !inside_update() {
        return false;
    }
    store.refusals.record(operation);
    true
}

/// Attaches the failed operation to a wrapped error.
trait Context<T> {
    fn context(self, operation: &'static str) -> Result<T>;
}

impl<T> Context<T> for std::result::Result<T, rusqlite::Error> {
    fn context(self, operation: &'static str) -> Result<T> {
        self.map_err(|source| Error::database(operation, source))
    }
}

impl<T> Context<T> for std::result::Result<T, serde_json::Error> {
    fn context(self, operation: &'static str) -> Result<T> {
        self.map_err(|source| Error::json(operation, source))
    }
}

/// Whether an update should also be written through to SQLite.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Persistence {
    /// Persist the exchange after the update (finished state).
    Write,
    /// Leave the last persisted row alone (streaming progress).
    Skip,
}

/// A new exchange, as returned by `ExchangeStore::create`.
#[derive(Clone, Debug)]
#[must_use]
pub(crate) struct CaptureId {
    generation: u64,
    number: String,
    /// When this capture started. Duration is pinned from this, never from
    /// wall-clock minus `started_at` after decode.
    started: Instant,
}

impl CaptureId {
    /// Elapsed capture time, pinned from [`Instant`] rather than wall clock.
    pub(crate) fn elapsed_ms(&self) -> i64 {
        i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX)
    }
}

/// Dropped capture jobs, updated without taking the store lock.
#[derive(Debug, Default)]
struct Dropped {
    count: AtomicU64,
    last: Mutex<Option<String>>,
}

impl Dropped {
    fn note(&self, message: &str) {
        self.count.fetch_add(1, Ordering::Relaxed);
        *self.last.lock() = Some(message.to_owned());
    }

    fn reset(&self) {
        self.count.store(0, Ordering::Relaxed);
        *self.last.lock() = None;
    }

    fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    fn last(&self) -> Option<String> {
        self.last.lock().clone()
    }
}

#[derive(Clone)]
pub struct ExchangeStore {
    inner: Arc<Mutex<Inner>>,
    events: broadcast::Sender<StoreEvent>,
    /// Names of calls refused because they ran inside an update closure. Separate
    /// from `Inner` so recording one never takes the lock the caller holds.
    refusals: Arc<Refusals>,
    /// Clear generation. The forwarding path reads this without the store lock;
    /// writers still re-check under the lock before inserting.
    generation: Arc<AtomicU64>,
    /// Queue-full (and similar) drops. Independent of the store lock so a slow
    /// SQLite write cannot stall `note_error` on the forwarding path.
    dropped: Arc<Dropped>,
}

impl std::fmt::Debug for ExchangeStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never take the store lock here: `Debug` is reachable from callbacks
        // that already hold it, and a re-entrant lock would deadlock.
        f.debug_struct("ExchangeStore")
            .field("subscribers", &self.events.receiver_count())
            .finish_non_exhaustive()
    }
}

enum BackingDb {
    Memory,
    Pending(PathBuf),
    Open(Connection),
    Failed,
}

struct Inner {
    next_number: u64,
    max: usize,
    order: Vec<String>,
    exchanges: HashMap<String, Exchange>,
    db: BackingDb,
    database_path: String,
    /// The most recent persistence failure, cleared by the next success.
    last_error: Option<String>,
}

impl ExchangeStore {
    /// Creates a store that keeps at most `max` exchanges in memory.
    #[must_use]
    pub fn memory(max: i32) -> Self {
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                next_number: 1,
                max: usize::try_from(max.max(1)).unwrap_or(usize::MAX),
                order: Vec::new(),
                exchanges: HashMap::new(),
                db: BackingDb::Memory,
                database_path: String::new(),
                last_error: None,
            })),
            events,
            refusals: Arc::new(Refusals::default()),
            generation: Arc::new(AtomicU64::new(0)),
            dropped: Arc::new(Dropped::default()),
        }
    }

    /// Creates a store backed by the SQLite file at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the database's directory cannot be created,
    /// and [`Error::Database`] when the database cannot be opened, migrated or
    /// read.
    pub fn persistent(path: impl AsRef<Path>, max: i32) -> Result<Self> {
        let path = path.as_ref();
        let (db, next_number) = open_database(path)?;
        let store = Self::memory(max);
        {
            let mut inner = store.inner.lock();
            inner.next_number = next_number;
            inner.db = BackingDb::Open(db);
            inner.database_path = path.display().to_string();
        }
        Ok(store)
    }

    /// Creates a store backed by the SQLite file at `path`, deferring directory
    /// creation, database opening, and schema setup until the first read or write.
    ///
    /// If opening fails on first use, the store records the error in
    /// [`StoreStatus::last_error`] and degrades to the in-memory window.
    #[must_use]
    pub fn persistent_lazy(path: impl AsRef<Path>, max: i32) -> Self {
        let path = path.as_ref();
        let store = Self::memory(max);
        {
            let mut inner = store.inner.lock();
            inner.database_path = path.display().to_string();
            inner.db = BackingDb::Pending(path.to_path_buf());
        }
        store
    }

    /// Snapshots the current clear generation so an asynchronous capture can
    /// check whether [`ExchangeStore::clear`] ran before its write landed.
    ///
    /// The forwarding path must not take the store lock here: writers hold that
    /// lock across SQLite I/O.
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) fn create(&self, exchange: Exchange) -> CaptureId {
        let (id, event) = {
            let mut inner = self.inner.lock();
            let _ = ensure_db_locked(&mut inner);
            Self::create_locked(&mut inner, self.generation(), exchange)
        };
        self.publish(event);
        id
    }

    fn create_locked(
        inner: &mut Inner,
        generation: u64,
        mut exchange: Exchange,
    ) -> (CaptureId, StoreEvent) {
        let id = CaptureId {
            generation,
            number: inner.next_number.to_string(),
            started: Instant::now(),
        };
        inner.next_number += 1;
        exchange.summary.id.clone_from(&id.number);
        let request_id = exchange.summary.request_id.clone();
        let conversation_id = exchange.summary.conversation_id.clone();
        cache_exchange(inner, exchange);
        if !request_id.is_empty() || !conversation_id.is_empty() {
            associate_conversation_locked(inner, &id.number, &request_id, conversation_id);
        }
        persist_locked(inner, &id.number);
        let event = StoreEvent {
            kind: StoreEventKind::Created,
            id: Some(id.number.clone()),
        };
        (id, event)
    }

    pub(crate) fn update(&self, id: &CaptureId, apply: impl FnOnce(&mut Exchange)) {
        self.apply_update(id, apply, Persistence::Write);
    }

    pub(crate) fn update_transient(&self, id: &CaptureId, apply: impl FnOnce(&mut Exchange)) {
        self.apply_update(id, apply, Persistence::Skip);
    }

    /// Applies `apply` to the cached exchange and notifies subscribers.
    ///
    /// # Reentrancy
    ///
    /// `apply` runs while the store's lock is held: it must only touch the
    /// exchange it is given. Calling back into this store from it (or doing
    /// decoding that should have happened before) would either block on the
    /// non-reentrant lock or hold it for the length of that work. The
    /// [`UpdateScope`] below turns such a call into a degraded answer instead
    /// of a hang; keep expensive work outside this call.
    fn apply_update(
        &self,
        id: &CaptureId,
        apply: impl FnOnce(&mut Exchange),
        persistence: Persistence,
    ) {
        let event = {
            let mut inner = self.inner.lock();
            if id.generation != self.generation() {
                return;
            }
            let number = id.number.as_str();
            if !inner.exchanges.contains_key(number) {
                match load_persisted_locked(&mut inner, number) {
                    Ok(Some(loaded)) => cache_exchange(&mut inner, loaded),
                    Ok(None) => return,
                    Err(err) => {
                        inner.last_error = Some(err.to_string());
                        return;
                    }
                }
            }
            let Some(exchange) = inner.exchanges.get_mut(number) else {
                return;
            };
            let previous_request_id = exchange.summary.request_id.clone();
            let previous_conversation_id = exchange.summary.conversation_id.clone();
            {
                let _guard = UpdateScope::enter();
                apply(exchange);
            }
            if exchange.summary.request_id != previous_request_id
                || exchange.summary.conversation_id != previous_conversation_id
            {
                let request_id = exchange.summary.request_id.clone();
                let conversation_id = exchange.summary.conversation_id.clone();
                associate_conversation_locked(&mut inner, number, &request_id, conversation_id);
            }
            if persistence == Persistence::Write {
                persist_locked(&mut inner, number);
            }
            StoreEvent {
                kind: StoreEventKind::Updated,
                id: Some(number.to_owned()),
            }
        };
        self.publish(event);
    }

    /// Lists the newest [`DEFAULT_SUMMARY_LIMIT`] exchange summaries.
    ///
    /// Filtered to `conversation_id` when non-empty. Never returns the whole
    /// table: use [`ExchangeStore::summaries_page`] to page further.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the database cannot be read, and
    /// [`Error::Json`] when a stored payload cannot be decoded.
    pub fn summaries(&self, conversation_id: &str) -> Result<Vec<ExchangeSummary>> {
        Ok(self
            .summaries_page(conversation_id, DEFAULT_SUMMARY_LIMIT, 0)?
            .items)
    }

    /// Lists a newest-first page of exchange summaries.
    ///
    /// `limit` of `0` uses [`DEFAULT_SUMMARY_LIMIT`]. The applied limit is
    /// capped at [`MAX_SUMMARY_LIMIT`] so a caller cannot dump the whole table.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the database cannot be read, and
    /// [`Error::Json`] when a stored payload cannot be decoded.
    pub fn summaries_page(
        &self,
        conversation_id: &str,
        limit: u32,
        offset: u32,
    ) -> Result<SummaryPage> {
        let limit = clamp_summary_limit(limit);
        if refuse_reentrancy(self, "summaries") {
            return Ok(empty_summary_page(limit, offset));
        }
        let mut inner = self.inner.lock();
        let conversation = conversation_id.trim();
        let Some(db) = ensure_db_locked(&mut inner) else {
            // The memory branch must apply the same filter, order, and page as
            // the SQL one, or the two paths disagree for the same call.
            return Ok(memory_summaries(&inner, conversation, limit, offset));
        };
        let total = count_summaries(db, conversation)?;
        // Only the summary columns are read: `payload_json` holds whole bodies,
        // and loading it just to summarise would scale memory with history size.
        // `summary_json` is exactly the shape `ExchangeSummary` serializes to, so
        // this path never needs to deserialize the full payload.
        let rows = {
            let sql = if conversation.is_empty() {
                "SELECT id, summary_json FROM exchanges
                 ORDER BY started_at_ms DESC, id DESC LIMIT ?1 OFFSET ?2"
            } else {
                "SELECT id, summary_json FROM exchanges WHERE conversation_id = ?1
                 ORDER BY started_at_ms DESC, id DESC LIMIT ?2 OFFSET ?3"
            };
            let mut stmt = db.prepare(sql).context("preparing the summary read")?;
            let read_row =
                |row: &rusqlite::Row<'_>| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?));
            let limit_i = i64::from(limit);
            let offset_i = i64::from(offset);
            let mapped = if conversation.is_empty() {
                stmt.query_map(params![limit_i, offset_i], read_row)
            } else {
                stmt.query_map(params![conversation, limit_i, offset_i], read_row)
            }
            .context("querying exchange summaries")?;
            let mut rows = Vec::new();
            for row in mapped {
                rows.push(row.context("reading a summary row")?);
            }
            rows
        };
        // Reuse the cached (authoritative, in-memory) summary when one exists;
        // otherwise decode only the small persisted summary.
        let mut items = Vec::with_capacity(rows.len());
        for (id, summary_json) in rows {
            if let Some(current) = inner.exchanges.get(&id) {
                items.push(current.summary.clone());
                continue;
            }
            let summary: ExchangeSummary =
                serde_json::from_slice(&summary_json).context("decoding a summary row")?;
            items.push(summary);
        }
        Ok(SummaryPage {
            items,
            total,
            limit,
            offset,
        })
    }

    /// Loads one exchange, from the cache or the database.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the database cannot be read, and
    /// [`Error::Json`] when the stored payload cannot be decoded.
    pub fn get(&self, id: &str) -> Result<Option<Exchange>> {
        if refuse_reentrancy(self, "get") {
            return Ok(None);
        }
        let mut inner = self.inner.lock();
        if let Some(exchange) = inner.exchanges.get(id) {
            return Ok(Some(exchange.clone()));
        }
        load_persisted_locked(&mut inner, id)
    }

    /// Deletes every exchange from the cache and the database.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the rows cannot be deleted.
    pub fn clear(&self) -> Result<()> {
        if refuse_reentrancy(self, "clear") {
            return Ok(());
        }
        let event = {
            let mut inner = self.inner.lock();
            if let Some(db) = ensure_db_locked(&mut inner) {
                if let Err(err) = db
                    .execute("DELETE FROM exchanges", [])
                    .context("clearing rows")
                {
                    inner.last_error = Some(err.to_string());
                    return Err(err);
                }
                inner.last_error = None;
            } else if matches!(inner.db, BackingDb::Memory) {
                inner.last_error = None;
            }
            inner.order.clear();
            inner.exchanges.clear();
            *self.refusals.0.lock() = None;
            self.dropped.reset();
            self.generation.fetch_add(1, Ordering::Release);
            inner.next_number = 1;
            StoreEvent {
                kind: StoreEventKind::Cleared,
                id: None,
            }
        };
        self.publish(event);
        Ok(())
    }

    /// Groups the stored exchanges by conversation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the aggregate query fails.
    pub fn conversations(&self) -> Result<Vec<ConversationSummary>> {
        if refuse_reentrancy(self, "conversations") {
            return Ok(Vec::new());
        }
        let mut inner = self.inner.lock();
        if let Some(db) = ensure_db_locked(&mut inner) {
            let rows = {
                let mut stmt = db
                    .prepare(
                        "SELECT conversation_id, COUNT(*), MAX(started_at_ms),
                                COALESCE(SUM(request_bytes), 0), COALESCE(SUM(response_bytes), 0)
                         FROM exchanges GROUP BY conversation_id ORDER BY MAX(started_at_ms) DESC",
                    )
                    .context("preparing the conversation query")?;
                let mapped = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i32>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    })
                    .context("querying conversations")?;
                let mut collected = Vec::new();
                for row in mapped {
                    collected.push(row.context("reading a conversation row")?);
                }
                collected
            };
            let mut result = Vec::new();
            for (conversation_id, exchange_count, started_at_ms, request_bytes, response_bytes) in
                rows
            {
                result.push(ConversationSummary {
                    conversation_id,
                    exchange_count,
                    last_started_at: DateTime::from_timestamp_millis(started_at_ms)
                        .unwrap_or_else(Utc::now),
                    request_bytes,
                    response_bytes,
                });
            }
            return Ok(result);
        }
        let mut groups: HashMap<String, ConversationSummary> = HashMap::new();
        for exchange in inner.exchanges.values() {
            let group = groups
                .entry(exchange.summary.conversation_id.clone())
                .or_insert_with(|| ConversationSummary {
                    conversation_id: exchange.summary.conversation_id.clone(),
                    exchange_count: 0,
                    last_started_at: exchange.summary.started_at,
                    request_bytes: 0,
                    response_bytes: 0,
                });
            group.exchange_count += 1;
            group.request_bytes += exchange.summary.request_bytes;
            group.response_bytes += exchange.summary.response_bytes;
            if exchange.summary.started_at > group.last_started_at {
                group.last_started_at = exchange.summary.started_at;
            }
        }
        let mut result: Vec<_> = groups.into_values().collect();
        result.sort_by_key(|left| std::cmp::Reverse(left.last_started_at));
        Ok(result)
    }

    /// The store's database path and last persistence failure.
    #[must_use]
    pub fn status(&self) -> StoreStatus {
        if refuse_reentrancy(self, "status") {
            return StoreStatus::default();
        }
        let inner = self.inner.lock();
        let refused = self.refusals.0.lock().clone();
        StoreStatus {
            database_path: inner.database_path.clone(),
            // A refused reentrant call outranks a persistence error: it means the
            // capture path violated the store's contract, so it is not hidden by a
            // later successful write. Queue drops are independent of that write,
            // so a later success must not hide them.
            last_error: refused
                .or_else(|| inner.last_error.clone())
                .or_else(|| self.dropped.last()),
            dropped_count: self.dropped.count(),
        }
    }

    /// Subscribes to the store's change events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<StoreEvent> {
        self.events.subscribe()
    }

    /// Records a dropped capture job. Does not take the store lock: a slow
    /// SQLite write must not stall the forwarding path when the queue is full.
    pub fn note_error(&self, message: &str) {
        self.dropped.note(message);
    }

    fn publish(&self, event: StoreEvent) {
        // No subscriber is a normal state (the debug UI is closed).
        let _ = self.events.send(event);
    }
}

/// Where the store keeps its database and the last write failure, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreStatus {
    /// Absolute path of the SQLite file; empty for the in-memory store.
    pub database_path: String,
    /// Last persistence error, cleared by the next successful write, or the
    /// last queue-drop message when no persistence error is pending.
    pub last_error: Option<String>,
    /// Capture jobs refused because the sink queue was full.
    pub dropped_count: u64,
}

fn cache_exchange(inner: &mut Inner, exchange: Exchange) {
    let id = exchange.summary.id.clone();
    inner.exchanges.insert(id.clone(), exchange);
    inner.order.insert(0, id);
    while inner.order.len() > inner.max {
        if let Some(oldest) = inner.order.pop() {
            inner.exchanges.remove(&oldest);
        }
    }
}

fn open_database(path: &Path) -> Result<(Connection, u64)> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|source| Error::io("creating the SQLite directory", source))?;
    }
    let db = Connection::open(path).context("opening the database")?;
    db.busy_timeout(SQLITE_BUSY_TIMEOUT)
        .context("setting the busy timeout")?;
    initialize_schema(&db)?;
    let maximum: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(CAST(id AS INTEGER)), 0) FROM exchanges",
            [],
            |row| row.get(0),
        )
        .context("reading the highest exchange id")?;
    let next_number = u64::try_from(maximum.max(0)).unwrap_or(u64::MAX) + 1;
    Ok((db, next_number))
}

fn ensure_db_locked(inner: &mut Inner) -> Option<&mut Connection> {
    if matches!(inner.db, BackingDb::Pending(_)) {
        let BackingDb::Pending(path) = std::mem::replace(&mut inner.db, BackingDb::Failed) else {
            unreachable!();
        };
        match open_database(&path) {
            Ok((db, next_number)) => {
                inner.next_number = inner.next_number.max(next_number);
                inner.db = BackingDb::Open(db);
            }
            Err(err) => {
                inner.last_error = Some(err.to_string());
                inner.db = BackingDb::Failed;
            }
        }
    }
    match &mut inner.db {
        BackingDb::Open(db) => Some(db),
        BackingDb::Memory | BackingDb::Pending(_) | BackingDb::Failed => None,
    }
}

/// Persists an exchange row: the summary columns the list API needs plus the
/// full payload for the detail view. Both are written together so a summary
/// never disagrees with its payload.
fn persist_locked(inner: &mut Inner, id: &str) {
    if !inner.exchanges.contains_key(id) {
        return;
    }
    let _ = ensure_db_locked(inner);
    let (BackingDb::Open(db), Some(exchange)) = (&mut inner.db, inner.exchanges.get(id)) else {
        return;
    };
    let written = (|| -> Result<()> {
        let payload = serde_json::to_vec(exchange).context("encoding an exchange")?;
        let summary = serde_json::to_vec(&exchange.summary).context("encoding a summary")?;
        db.execute(
            "INSERT INTO exchanges (
                id, started_at_ms, conversation_id, request_id, state, request_bytes,
                response_bytes, payload_json, summary_json, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(id) DO UPDATE SET
                started_at_ms = excluded.started_at_ms,
                conversation_id = excluded.conversation_id,
                request_id = excluded.request_id,
                state = excluded.state,
                request_bytes = excluded.request_bytes,
                response_bytes = excluded.response_bytes,
                payload_json = excluded.payload_json,
                summary_json = excluded.summary_json,
                updated_at_ms = excluded.updated_at_ms",
            params![
                exchange.summary.id,
                exchange.summary.started_at.timestamp_millis(),
                exchange.summary.conversation_id,
                exchange.summary.request_id,
                exchange.summary.state.label(),
                exchange.summary.request_bytes,
                exchange.summary.response_bytes,
                payload,
                summary,
                Utc::now().timestamp_millis()
            ],
        )
        .context("writing an exchange row")
        .map(|_changed| ())
    })();
    match written {
        Ok(()) => inner.last_error = None,
        Err(err) => inner.last_error = Some(err.to_string()),
    }
}

/// Persists a row hydrated on demand during `get`.
fn persist_hydrated_row(inner: &mut Inner, exchange: &Exchange) {
    let Some(db) = ensure_db_locked(inner) else {
        return;
    };
    let written = (|| -> Result<()> {
        let payload = serde_json::to_vec(exchange).context("encoding a hydrated exchange")?;
        let summary =
            serde_json::to_vec(&exchange.summary).context("encoding a hydrated summary")?;
        db.execute(
            "UPDATE exchanges
             SET payload_json = ?, summary_json = ?, conversation_id = ?, request_id = ?, updated_at_ms = ?
             WHERE id = ?",
            params![
                payload,
                summary,
                exchange.summary.conversation_id,
                exchange.summary.request_id,
                Utc::now().timestamp_millis(),
                exchange.summary.id
            ],
        )
        .context("writing a hydrated exchange")
        .map(|_changed| ())
    })();
    if let Err(err) = written {
        inner.last_error = Some(err.to_string());
    }
}

/// Loads one exchange from SQLite, hydrating legacy payloads on demand.
fn load_persisted_locked(inner: &mut Inner, id: &str) -> Result<Option<Exchange>> {
    let Some(db) = ensure_db_locked(inner) else {
        return Ok(None);
    };
    let row = db
        .query_row(
            "SELECT payload_json, conversation_id FROM exchanges WHERE id = ?",
            [id],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .context("loading an exchange row")?;
    let Some((payload, conversation_id)) = row else {
        return Ok(None);
    };
    let mut persisted: Exchange =
        serde_json::from_slice(&payload).context("decoding a stored exchange")?;
    persisted.summary.conversation_id = conversation_id;
    if hydrate_stored_exchange(&mut persisted).is_changed() {
        persist_hydrated_row(inner, &persisted);
    }
    Ok(Some(persisted))
}

fn associate_conversation_locked(
    inner: &mut Inner,
    id: &str,
    request_id: &str,
    mut conversation_id: String,
) {
    if request_id.is_empty() {
        return;
    }
    if conversation_id.is_empty()
        && let Some(found) = inner
            .exchanges
            .values()
            .find(|candidate| {
                candidate.summary.request_id == request_id
                    && !candidate.summary.conversation_id.is_empty()
            })
            .map(|candidate| candidate.summary.conversation_id.clone())
    {
        conversation_id = found;
    }
    if conversation_id.is_empty()
        && let Some(db) = ensure_db_locked(inner)
        && let Ok(found) = db.query_row(
            "SELECT conversation_id FROM exchanges
             WHERE request_id = ? AND conversation_id != ''
             ORDER BY started_at_ms DESC LIMIT 1",
            [request_id],
            |row| row.get::<_, String>(0),
        )
    {
        conversation_id = found;
    }
    if conversation_id.is_empty() {
        return;
    }
    if let Some(current) = inner.exchanges.get_mut(id) {
        current.summary.conversation_id.clone_from(&conversation_id);
    }
    let mut related = Vec::new();
    for candidate in inner.exchanges.values_mut() {
        if candidate.summary.request_id == request_id
            && candidate.summary.conversation_id.is_empty()
        {
            candidate
                .summary
                .conversation_id
                .clone_from(&conversation_id);
            related.push(candidate.summary.id.clone());
        }
    }
    for id in related {
        persist_locked(inner, &id);
    }
    if let Some(db) = ensure_db_locked(inner)
        && let Err(err) = db
            .execute(
                "UPDATE exchanges SET conversation_id = ?, updated_at_ms = ?
                 WHERE request_id = ? AND conversation_id = ''",
                params![conversation_id, Utc::now().timestamp_millis(), request_id],
            )
            .context("associating stored rows with a conversation")
    {
        inner.last_error = Some(err.to_string());
    }
}

/// Sorts the request's headers by name, hiding credential values.
#[must_use]
pub fn sorted_headers(headers: &http::HeaderMap) -> Vec<Header> {
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for (name, value) in headers {
        let value = value
            .to_str()
            .map_or_else(|_| "<non-utf8>".to_owned(), str::to_owned);
        grouped
            .entry(name.as_str().to_owned())
            .or_default()
            .push(value);
    }
    let mut result: Vec<Header> = grouped
        .into_iter()
        .map(|(name, values)| {
            let mut value = values.join(", ");
            if is_sensitive_header(&name) && !value.is_empty() {
                value = "[已隐藏]".into();
            }
            Header { name, value }
        })
        .collect();
    result.sort_by(|left, right| left.name.cmp(&right.name));
    result
}

fn clamp_summary_limit(limit: u32) -> u32 {
    if limit == 0 {
        DEFAULT_SUMMARY_LIMIT
    } else {
        limit.min(MAX_SUMMARY_LIMIT)
    }
}

fn empty_summary_page(limit: u32, offset: u32) -> SummaryPage {
    SummaryPage {
        items: Vec::new(),
        total: 0,
        limit,
        offset,
    }
}

fn memory_summaries(inner: &Inner, conversation: &str, limit: u32, offset: u32) -> SummaryPage {
    let mut items: Vec<ExchangeSummary> = inner
        .order
        .iter()
        .filter_map(|id| inner.exchanges.get(id))
        .filter(|item| conversation.is_empty() || item.summary.conversation_id == conversation)
        .map(|item| item.summary.clone())
        .collect();
    items.sort_by(|left, right| {
        right
            .started_at
            .cmp(&left.started_at)
            .then_with(|| right.id.cmp(&left.id))
    });
    let total = u64::try_from(items.len()).unwrap_or(u64::MAX);
    let skip = usize::try_from(offset).unwrap_or(usize::MAX);
    let take = usize::try_from(limit).unwrap_or(usize::MAX);
    let items = items.into_iter().skip(skip).take(take).collect();
    SummaryPage {
        items,
        total,
        limit,
        offset,
    }
}

fn count_summaries(db: &Connection, conversation: &str) -> Result<u64> {
    let count: i64 = if conversation.is_empty() {
        db.query_row("SELECT COUNT(*) FROM exchanges", [], |row| row.get(0))
    } else {
        db.query_row(
            "SELECT COUNT(*) FROM exchanges WHERE conversation_id = ?",
            [conversation],
            |row| row.get(0),
        )
    }
    .context("counting exchange summaries")?;
    Ok(u64::try_from(count.max(0)).unwrap_or(0))
}

fn initialize_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA secure_delete = ON;
         CREATE TABLE IF NOT EXISTS exchanges (
            id TEXT PRIMARY KEY,
            started_at_ms INTEGER NOT NULL,
            conversation_id TEXT NOT NULL DEFAULT '',
            request_id TEXT NOT NULL DEFAULT '',
            state TEXT NOT NULL DEFAULT '',
            request_bytes INTEGER NOT NULL DEFAULT 0,
            response_bytes INTEGER NOT NULL DEFAULT 0,
            payload_json BLOB NOT NULL,
            summary_json BLOB NOT NULL DEFAULT '{}',
            updated_at_ms INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS exchanges_request_idx ON exchanges(request_id);
         CREATE INDEX IF NOT EXISTS exchanges_started_idx
            ON exchanges(started_at_ms DESC, id DESC);",
    )
    .context("initializing the schema")?;
    ensure_conversation_covering_index(db)
}

fn ensure_conversation_covering_index(db: &Connection) -> Result<()> {
    let columns: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM pragma_index_info('exchanges_conversation_started_idx')",
            [],
            |row| row.get(0),
        )
        .context("inspecting the conversation index")?;
    if columns == 4 {
        return Ok(());
    }
    // Same index name as the old `(conversation_id, started_at_ms DESC)` so the
    // count of indexes does not grow. Rebuilt only when the column set differs.
    db.execute_batch(
        "DROP INDEX IF EXISTS exchanges_conversation_started_idx;
         CREATE INDEX exchanges_conversation_started_idx
            ON exchanges(conversation_id, started_at_ms DESC, request_bytes, response_bytes);",
    )
    .context("replacing the conversation covering index")
}

fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "cookie" | "set-cookie" | "proxy-authorization" | "x-api-key"
    )
}
