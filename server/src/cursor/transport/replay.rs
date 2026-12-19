use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use parking_lot::Mutex;
use tokio::{
    sync::{Notify, OwnedSemaphorePermit, Semaphore},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::protocol::connect::{self, ConnectCode, ConnectStreamError},
    Error, Result,
};

const RECONNECT: Duration = Duration::from_secs(300);

pub(crate) struct Replay {
    max_frames: usize,
    max_bytes: usize,
    budget: Arc<Semaphore>,
    history: Mutex<History>,
    changed: Notify,
    pub(super) subscribers_changed: Notify,
    pub(crate) overflow: CancellationToken,
}

#[derive(Default)]
struct History {
    frames: VecDeque<(Bytes, OwnedSemaphorePermit)>,
    first: usize,
    bytes: usize,
    end: Option<End>,
    readers: HashMap<u64, Cursor>,
    next_reader: u64,
    deadline: Option<Instant>,
}

impl History {
    fn discard_first(&mut self) {
        let (expired, _) = self.frames.pop_front().expect("nonempty replay");
        self.bytes -= expired.len();
        self.first += 1;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Complete,
    Overflow,
    Expired,
    Stopped,
}

struct Cursor {
    next: usize,
    _permit: Option<OwnedSemaphorePermit>,
}

pub struct ReplayReader {
    replay: Arc<Replay>,
    id: Option<u64>,
}

#[cfg(test)]
impl Default for Replay {
    fn default() -> Self {
        Self::new(4096, 8 * 1024 * 1024)
    }
}

impl Replay {
    #[cfg(test)]
    fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            max_frames,
            max_bytes,
            ..Self::with_budget(Arc::new(Semaphore::new(max_bytes)))
        }
    }

    pub(super) fn with_budget(budget: Arc<Semaphore>) -> Self {
        Self {
            max_frames: 4096,
            max_bytes: 8 * 1024 * 1024,
            budget,
            history: Mutex::new(History {
                deadline: Some(Instant::now() + super::HANDSHAKE),
                ..Default::default()
            }),
            changed: Notify::new(),
            subscribers_changed: Notify::new(),
            overflow: CancellationToken::new(),
        }
    }

    pub(crate) fn emit(&self, frame: Bytes) -> bool {
        let mut history = self.history.lock();
        if history.end.is_some() {
            return false;
        }
        let previous = history.first;
        while !history.frames.is_empty()
            && (history.frames.len() >= self.max_frames
                || history.bytes + frame.len() > self.max_bytes)
        {
            history.discard_first();
        }
        if history.first != previous {
            let first = history.first;
            history.readers.retain(|_, cursor| cursor.next >= first);
            self.release_unreadable(&mut history);
        }
        let unreadable = history.first > 0 && history.readers.is_empty();
        if frame.len() <= self.max_bytes && unreadable {
            drop(history);
            self.changed.notify_waiters();
            return true;
        }
        let permit = (!unreadable && frame.len() <= self.max_bytes)
            .then(|| {
                self.budget
                    .clone()
                    .try_acquire_many_owned(frame.len() as u32)
                    .ok()
            })
            .flatten();
        let accepted = if let Some(permit) = permit {
            history.bytes += frame.len();
            history.frames.push_back((frame, permit));
            true
        } else {
            history.first += history.frames.len() + 1;
            history.readers.clear();
            self.release_unreadable(&mut history);
            history.end = Some(End::Overflow);
            false
        };
        drop(history);
        if !accepted {
            self.overflow.cancel();
        }
        self.changed.notify_waiters();
        accepted
    }

    fn release_unreadable(&self, history: &mut History) {
        if history.readers.is_empty() && history.deadline.is_none() {
            history.deadline = Some(Instant::now() + RECONNECT);
            self.subscribers_changed.notify_one();
        }
        if history.first == 0 {
            return;
        }
        if let Some(next) = history.readers.values().map(|cursor| cursor.next).min() {
            while history.first < next {
                history.discard_first();
            }
        } else {
            history.frames = VecDeque::new();
            history.bytes = 0;
        }
    }

    pub(super) fn subscriber_deadline(&self, finished: bool) -> Result<Option<Instant>> {
        let history = self.history.lock();
        if history.end == Some(End::Overflow) {
            return Err(Error::Protocol(
                "RunInference output exceeded the replay window".into(),
            ));
        }
        if finished {
            return Ok(None);
        }
        if history
            .deadline
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            return Err(Error::Protocol(
                "RunInference timed out waiting for a subscriber".into(),
            ));
        }
        Ok(history.deadline)
    }

    pub(crate) fn close(&self) -> bool {
        let mut history = self.history.lock();
        if history.end.is_some() {
            return false;
        }
        history.end = Some(End::Complete);
        drop(history);
        self.changed.notify_waiters();
        true
    }

    pub(crate) fn expire(&self) {
        self.retire(End::Expired);
    }

    pub(crate) fn stop(&self) {
        self.retire(End::Stopped);
    }

    fn retire(&self, end: End) {
        let mut history = self.history.lock();
        history.end = Some(end);
        history.readers = HashMap::new();
        history.frames = VecDeque::new();
        history.bytes = 0;
        drop(history);
        self.changed.notify_waiters();
    }

    #[cfg(test)]
    pub(super) fn subscribe(self: &Arc<Self>) -> ReplayReader {
        self.reader(None)
    }

    pub(super) fn reader(self: &Arc<Self>, permit: Option<OwnedSemaphorePermit>) -> ReplayReader {
        let mut history = self.history.lock();
        let id = history.next_reader;
        history.next_reader += 1;
        if history.first == 0 && matches!(history.end, None | Some(End::Complete)) {
            history.readers.insert(
                id,
                Cursor {
                    next: 0,
                    _permit: permit,
                },
            );
            if history
                .deadline
                .is_some_and(|deadline| deadline > Instant::now())
            {
                history.deadline = None;
                self.subscribers_changed.notify_one();
            }
        }
        ReplayReader {
            replay: self.clone(),
            id: Some(id),
        }
    }
}

impl ReplayReader {
    pub async fn recv(&mut self) -> Option<Bytes> {
        let id = self.id?;
        loop {
            let changed = self.replay.changed.notified();
            {
                let mut history = self.replay.history.lock();
                let History {
                    readers,
                    first,
                    frames,
                    ..
                } = &mut *history;
                let Some(cursor) = readers.get_mut(&id) else {
                    self.id = None;
                    let end = history.end;
                    drop(history);
                    return Some(replay_error(end));
                };
                if let Some((frame, _)) = frames.get(cursor.next - *first) {
                    let frame = frame.clone();
                    let at_front = cursor.next == *first;
                    cursor.next += 1;
                    if at_front {
                        self.replay.release_unreadable(&mut history);
                    }
                    return Some(frame);
                }
                if history.end.is_some() {
                    break;
                }
            }
            changed.await;
        }
        self.detach();
        None
    }

    fn detach(&mut self) {
        if let Some(id) = self.id.take() {
            let mut history = self.replay.history.lock();
            if history.readers.remove(&id).is_some() {
                self.replay.release_unreadable(&mut history);
            }
        }
    }
}

impl Drop for ReplayReader {
    fn drop(&mut self) {
        self.detach();
    }
}

fn replay_error(end: Option<End>) -> Bytes {
    let (code, message) = match end {
        Some(End::Stopped) => (ConnectCode::Canceled, "Local inference stopped"),
        Some(End::Expired) => (
            ConnectCode::Unavailable,
            "RunInference replay window expired",
        ),
        _ => (
            ConnectCode::Unavailable,
            "Output exceeded the replay window",
        ),
    };
    connect::encode_error_end_stream(&ConnectStreamError {
        code,
        message: message.into(),
        details: Vec::new(),
    })
    .expect("static replay error is serializable")
}

#[cfg(test)]
mod consumed;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn assert_replay_error(reader: &mut ReplayReader) {
        let frame = reader.recv().await.unwrap();
        let frames = connect::decode_frames(&frame).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, connect::END_STREAM_FLAG);
        let payload: serde_json::Value = serde_json::from_slice(&frames[0].1).unwrap();
        assert_eq!(payload["error"]["code"], "unavailable");
        assert_eq!(reader.recv().await, None);
    }

    #[tokio::test]
    async fn shared_budget_pressure_stops_only_the_writer_that_exceeds_it() {
        let budget = Arc::new(Semaphore::new(5));
        let first = Arc::new(Replay::with_budget(budget.clone()));
        let other = Arc::new(Replay::with_budget(budget.clone()));
        assert!(first.emit(Bytes::from("one")));
        assert!(other.emit(Bytes::from("ok")));
        let mut reader = other.subscribe();
        assert_eq!(reader.recv().await.unwrap(), "ok");
        assert!(!other.emit(Bytes::from("!")));
        assert!(other.overflow.is_cancelled());
        assert_replay_error(&mut reader).await;
        assert!(first.emit(Bytes::from("ok")));
        assert!(!first.overflow.is_cancelled());
        first.close();
        assert_eq!(budget.available_permits(), 0);
        drop(first);
        assert_eq!(budget.available_permits(), 5);
    }

    #[tokio::test]
    async fn closed_history_replays_all_frames_at_the_exact_limits() {
        let replay = Arc::new(Replay::new(2, 6));
        assert!(replay.emit(Bytes::from("one")));
        assert!(replay.emit(Bytes::from("two")));
        assert!(replay.close());
        assert!(!replay.close());
        assert!(!replay.emit(Bytes::from("late")));
        let mut reader = replay.subscribe();
        assert_eq!(reader.recv().await.unwrap(), "one");
        assert_eq!(reader.recv().await.unwrap(), "two");
        assert_eq!(reader.recv().await, None);
    }

    #[tokio::test]
    async fn frame_eviction_only_ends_lagging_and_late_readers() {
        let replay = Arc::new(Replay::new(2, 64));
        let mut fast = replay.subscribe();
        let mut slow = replay.subscribe();
        for text in ["one", "two", "three"] {
            assert!(replay.emit(Bytes::from(text)));
            assert_eq!(fast.recv().await.unwrap(), text);
        }
        assert_replay_error(&mut slow).await;
        assert_replay_error(&mut replay.subscribe()).await;
        assert!(replay.emit(Bytes::from("four")));
        assert_eq!(fast.recv().await.unwrap(), "four");
    }

    #[tokio::test]
    async fn byte_limit_can_evict_multiple_frames_without_splicing_the_output() {
        let replay = Arc::new(Replay::new(16, 6));
        let mut reader = replay.subscribe();
        assert!(replay.emit(Bytes::from("one")));
        assert_eq!(reader.recv().await.unwrap(), "one");
        assert!(replay.emit(Bytes::from("two")));
        assert!(replay.emit(Bytes::from("three")));
        replay.close();
        assert_replay_error(&mut reader).await;
    }

    #[tokio::test]
    async fn oversized_frame_closes_the_stream_with_one_error_per_reader() {
        let replay = Arc::new(Replay::new(2, 3));
        let mut reader = replay.subscribe();
        assert!(replay.emit(Bytes::from("one")));
        assert_eq!(reader.recv().await.unwrap(), "one");
        assert!(!replay.emit(Bytes::from("oversized")));
        assert!(!replay.emit(Bytes::from("two")));
        assert_replay_error(&mut reader).await;
        assert_replay_error(&mut replay.subscribe()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn emitting_and_closing_wake_all_pending_readers() {
        let replay = Arc::new(Replay::default());
        let mut first = replay.subscribe();
        let mut second = replay.subscribe();
        tokio::time::timeout(Duration::from_secs(1), async {
            let (left, right, ()) = tokio::join!(biased; first.recv(), second.recv(), async {
                assert!(replay.emit(Bytes::from("live")));
            });
            assert_eq!(left.unwrap(), "live");
            assert_eq!(right.unwrap(), "live");
            let (left, right, ()) = tokio::join!(biased; first.recv(), second.recv(), async {
                assert!(replay.close());
            });
            assert_eq!(left, None);
            assert_eq!(right, None);
        })
        .await
        .expect("readers must not miss notifications");
    }
}
