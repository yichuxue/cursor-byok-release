//! Buffers, replays, broadcasts, and atomically closes downstream output.
//!
//! Every queue here is bounded. Replay history is retained across [`OutputHub::close`]
//! until [`OutputHub::expire`] runs (after `FINISHED_TTL`) so late or reconnecting
//! SSE readers can still replay a completed run. If replay history was evicted or
//! expired, or if a live subscriber falls behind, the hub delivers a Connect
//! `unavailable` end-stream error frame instead of silent truncation or clean EOF.

use std::collections::VecDeque;

use bytes::Bytes;
use tokio::sync::mpsc;

use super::connect_frames::{ConnectCode, static_error_end_stream};

/// Frames kept for a subscriber that attaches late.
pub(super) const MAX_REPLAY_FRAMES: usize = 4_096;
/// Bytes kept for the same replay.
const MAX_REPLAY_BYTES: usize = 64 * 1024 * 1024;
/// Frames a single subscriber queue holds before lagging — aligned with
/// [`MAX_REPLAY_FRAMES`] so replaying up to 4,096 frames never truncates.
/// Each channel is allocated with `SUBSCRIBER_QUEUE_FRAMES + 1` slots so the
/// final slot stays reserved for a Connect `unavailable` terminal error frame.
const SUBSCRIBER_QUEUE_FRAMES: usize = MAX_REPLAY_FRAMES;

/// Fans one run's frames out to the streams reading them.
#[derive(Debug, Default)]
pub struct OutputHub {
    state: parking_lot::Mutex<OutputState>,
}

#[derive(Debug, Default)]
struct OutputState {
    /// The frames emitted so far, oldest first, within both replay caps.
    history: VecDeque<Bytes>,
    /// Total bytes held in `history`, so the byte cap is O(1) to enforce.
    history_bytes: usize,
    subscribers: Vec<Subscriber>,
    /// No more frames will be emitted; replay history stays intact until `expire()`.
    closed: bool,
    /// At least one historical frame was evicted due to frame/byte caps.
    evicted: bool,
    /// Replay history was explicitly purged via `expire()`.
    expired: bool,
    /// Subscribers dropped because they fell behind.
    lagged: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OfferOutcome {
    Sent,
    Closed,
    Lagged,
}

#[derive(Debug)]
struct Subscriber {
    sender: mpsc::Sender<Bytes>,
}

impl Subscriber {
    /// Sends a durable stream frame without blocking, keeping 1 slot reserved
    /// for a Connect `unavailable` error frame if the subscriber lags.
    /// Distinguishes a closed receiver from buffer saturation so disconnects
    /// never increment `lagged`.
    fn offer_durable(&mut self, frame: &Bytes) -> OfferOutcome {
        if self.sender.is_closed() {
            return OfferOutcome::Closed;
        }
        if self.sender.capacity() <= 1 {
            return match self.sender.try_send(lagged_error_frame()) {
                Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => OfferOutcome::Lagged,
                Err(mpsc::error::TrySendError::Closed(_)) => OfferOutcome::Closed,
            };
        }
        match self.sender.try_send(frame.clone()) {
            Ok(()) => OfferOutcome::Sent,
            Err(mpsc::error::TrySendError::Full(_)) => {
                match self.sender.try_send(lagged_error_frame()) {
                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => OfferOutcome::Lagged,
                    Err(mpsc::error::TrySendError::Closed(_)) => OfferOutcome::Closed,
                }
            }
            Err(mpsc::error::TrySendError::Closed(_)) => OfferOutcome::Closed,
        }
    }

    /// Sends an ephemeral frame (such as a server heartbeat) without consuming
    /// the reserved error slot or dropping a temporarily busy subscriber.
    fn offer_live(&mut self, frame: &Bytes) -> bool {
        if self.sender.is_closed() {
            return false;
        }
        if self.sender.capacity() <= 1 {
            return true;
        }
        !matches!(
            self.sender.try_send(frame.clone()),
            Err(mpsc::error::TrySendError::Closed(_))
        )
    }
}

fn lagged_error_frame() -> Bytes {
    static_error_end_stream(
        ConnectCode::Unavailable,
        "RunInference stream consumer fell behind",
    )
}

fn replay_unavailable_frame() -> Bytes {
    static_error_end_stream(
        ConnectCode::Unavailable,
        "RunInference stream replay history is no longer available",
    )
}

impl OutputState {
    fn broadcast_durable(&mut self, frame: &Bytes) -> bool {
        if self.closed {
            return false;
        }
        let mut lagged = 0;
        self.subscribers
            .retain_mut(|subscriber| match subscriber.offer_durable(frame) {
                OfferOutcome::Sent => true,
                OfferOutcome::Closed => false,
                OfferOutcome::Lagged => {
                    lagged += 1;
                    false
                }
            });
        self.lagged += lagged;
        true
    }

    fn broadcast_live(&mut self, frame: &Bytes) -> bool {
        if self.closed {
            return false;
        }
        self.subscribers
            .retain_mut(|subscriber| subscriber.offer_live(frame));
        true
    }
}

impl OutputHub {
    /// The empty hub.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sends one frame to every live subscriber and keeps it for replay.
    ///
    /// Returns whether the frame was accepted; a closed hub drops it.
    pub fn emit(&self, frame: Bytes) -> bool {
        let mut state = self.state.lock();
        if !state.broadcast_durable(&frame) {
            return false;
        }
        let len = frame.len();
        state.history.push_back(frame);
        state.history_bytes += len;
        while state.history.len() > MAX_REPLAY_FRAMES
            || (state.history_bytes > MAX_REPLAY_BYTES && state.history.len() > 1)
        {
            if let Some(dropped) = state.history.pop_front() {
                state.history_bytes -= dropped.len();
                state.evicted = true;
            }
        }
        true
    }

    /// Sends one ephemeral frame (such as a server heartbeat) to every live
    /// subscriber without storing it in the replay history.
    pub fn emit_live(&self, frame: &Bytes) -> bool {
        self.state.lock().broadcast_live(frame)
    }

    /// A receiver that first replays the frames already emitted, then follows
    /// live output. A closed (but not yet expired) hub yields the full replay
    /// and then closes cleanly.
    ///
    /// If replay history was evicted or expired, emits a Connect `unavailable`
    /// end-stream error frame instead of silent truncation or clean EOF.
    pub fn subscribe(&self) -> mpsc::Receiver<Bytes> {
        let (sender, receiver) = mpsc::channel(SUBSCRIBER_QUEUE_FRAMES + 1);
        let mut state = self.state.lock();
        if state.expired || state.evicted {
            let _ = sender.try_send(replay_unavailable_frame());
            return receiver;
        }
        for frame in &state.history {
            if sender.capacity() <= 1 || sender.try_send(frame.clone()).is_err() {
                let (err_sender, err_receiver) = mpsc::channel(1);
                let _ = err_sender.try_send(replay_unavailable_frame());
                return err_receiver;
            }
        }
        if !state.closed {
            state.subscribers.push(Subscriber { sender });
        }
        receiver
    }

    /// Ends live emission while retaining replay history until [`OutputHub::expire`].
    /// Returns whether this call transitioned the hub to closed.
    pub fn close(&self) -> bool {
        let mut state = self.state.lock();
        if state.closed {
            return false;
        }
        state.closed = true;
        state.subscribers.clear();
        true
    }

    /// Closes the hub and releases its replay history. Subsequent late
    /// subscribers receive a Connect `unavailable` error end-stream frame.
    pub fn expire(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.expired = true;
        state.subscribers.clear();
        state.history.clear();
        state.history_bytes = 0;
    }

    /// How many subscribers were dropped for falling behind.
    #[must_use]
    pub fn lagged(&self) -> usize {
        self.state.lock().lagged
    }

    #[cfg(test)]
    pub(super) fn is_closed(&self) -> bool {
        self.state.lock().closed
    }

    #[cfg(test)]
    pub(super) fn has_history(&self) -> bool {
        !self.state.lock().history.is_empty()
    }

    #[cfg(test)]
    pub(super) fn has_lagged(&self) -> bool {
        self.state.lock().lagged > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loop_service::connect_frames::{END_STREAM_FLAG, EndStream, decode_end_stream};

    fn assert_unavailable_end_stream(frame: &Bytes) {
        assert!(frame.len() >= 5, "Connect frame needs 5-byte envelope");
        assert_ne!(frame[0] & END_STREAM_FLAG, 0, "must be Connect EndStream");
        let parsed = decode_end_stream(&frame[5..]).expect("valid Connect EndStream JSON");
        assert!(
            matches!(parsed, EndStream::Error { ref code, .. } if code == "unavailable"),
            "expected unavailable error frame, got {parsed:?}"
        );
    }

    #[tokio::test]
    async fn replays_history_to_a_late_subscriber_even_after_close_until_expire() {
        let hub = OutputHub::new();
        hub.emit(Bytes::from_static(b"first"));
        hub.emit(Bytes::from_static(b"second"));
        assert!(hub.close());
        assert!(hub.is_closed());
        assert!(
            hub.has_history(),
            "close must retain history for FINISHED_TTL"
        );
        assert!(!hub.emit(Bytes::from_static(b"late")));

        let mut late = hub.subscribe();
        assert_eq!(late.recv().await.unwrap(), Bytes::from_static(b"first"));
        assert_eq!(late.recv().await.unwrap(), Bytes::from_static(b"second"));
        assert!(late.recv().await.is_none());

        hub.expire();
        assert!(!hub.has_history());
        let mut after_expire = hub.subscribe();
        let error_frame = after_expire
            .recv()
            .await
            .expect("expired hub must emit Connect unavailable error frame");
        assert_unavailable_end_stream(&error_frame);
        assert!(after_expire.recv().await.is_none());
    }

    #[tokio::test]
    async fn replays_more_than_1024_frames_without_truncating() {
        let hub = OutputHub::new();
        let count = 2_048;
        for index in 0..count {
            hub.emit(Bytes::from(format!("f-{index}")));
        }
        hub.close();
        let mut receiver = hub.subscribe();
        let mut seen = 0;
        while let Some(frame) = receiver.recv().await {
            assert_eq!(frame, Bytes::from(format!("f-{seen}")));
            seen += 1;
        }
        assert_eq!(seen, count);
    }

    #[tokio::test]
    async fn a_slow_subscriber_receives_unavailable_error_instead_of_silent_eof() {
        let hub = OutputHub::new();
        let mut receiver = hub.subscribe();
        for _ in 0..(SUBSCRIBER_QUEUE_FRAMES + 10) {
            hub.emit(Bytes::from_static(b"frame"));
        }
        assert!(
            hub.has_lagged(),
            "a reader that never drains must be cut off"
        );
        let mut frames = Vec::new();
        while let Some(frame) = receiver.recv().await {
            frames.push(frame);
        }
        assert_eq!(frames.len(), SUBSCRIBER_QUEUE_FRAMES + 1);
        assert_unavailable_end_stream(frames.last().expect("terminal error frame"));
    }

    #[tokio::test]
    async fn evicted_replay_emits_unavailable_error_instead_of_partial_history() {
        let hub = OutputHub::new();
        let frame = Bytes::from(vec![0u8; MAX_REPLAY_BYTES / 4 + 1]);
        for _ in 0..8 {
            hub.emit(frame.clone());
        }
        let mut receiver = hub.subscribe();
        let first = receiver
            .recv()
            .await
            .expect("evicted replay must emit Connect unavailable error");
        assert_unavailable_end_stream(&first);
        assert!(receiver.recv().await.is_none());
    }

    #[test]
    fn emit_live_reaches_active_subscribers_without_entering_history() {
        let hub = OutputHub::new();
        let mut live = hub.subscribe();
        assert!(hub.emit_live(&Bytes::from_static(b"heartbeat")));
        assert_eq!(live.try_recv().unwrap(), Bytes::from_static(b"heartbeat"));
        assert!(!hub.has_history());
        let mut late = hub.subscribe();
        assert!(late.try_recv().is_err());
    }

    #[test]
    fn offer_durable_distinguishes_sent_closed_and_lagged() {
        // Sent when receiver is open and has > 1 slot remaining.
        let (sender, mut receiver) = mpsc::channel(2);
        let mut sub = Subscriber { sender };
        let frame = Bytes::from_static(b"frame");
        assert_eq!(
            sub.offer_durable(&frame),
            OfferOutcome::Sent,
            "open channel with spare capacity must return Sent"
        );
        assert_eq!(
            receiver.try_recv().unwrap(),
            frame,
            "sent frame must arrive"
        );

        // Closed when receiver is dropped before offer.
        let (sender, receiver) = mpsc::channel(2);
        let mut sub = Subscriber { sender };
        drop(receiver);
        assert_eq!(
            sub.offer_durable(&frame),
            OfferOutcome::Closed,
            "closed channel must return Closed"
        );

        // Lagged when receiver is open and only the reserved error slot remains.
        let (sender, mut receiver) = mpsc::channel(2);
        let mut sub = Subscriber { sender };
        assert_eq!(
            sub.offer_durable(&frame),
            OfferOutcome::Sent,
            "first frame consumes regular slot"
        );
        assert_eq!(
            sub.offer_durable(&frame),
            OfferOutcome::Lagged,
            "saturated open channel must return Lagged"
        );
        assert_eq!(
            receiver.try_recv().unwrap(),
            frame,
            "first frame stays queued"
        );
        let err_frame = receiver
            .try_recv()
            .expect("reserved error slot must hold Connect unavailable frame");
        assert_unavailable_end_stream(&err_frame);
    }

    #[test]
    fn disconnected_subscriber_is_removed_without_incrementing_lagged() {
        let hub = OutputHub::new();
        let dropped = hub.subscribe();
        let mut healthy = hub.subscribe();
        drop(dropped);

        assert!(
            hub.emit(Bytes::from_static(b"after-disconnect")),
            "hub must accept durable frame after one subscriber disconnects"
        );
        assert_eq!(
            hub.lagged(),
            0,
            "a disconnected subscriber must never increment lagged"
        );
        assert_eq!(
            healthy.try_recv().unwrap(),
            Bytes::from_static(b"after-disconnect"),
            "healthy subscriber must continue receiving frames"
        );
    }

    #[test]
    fn offer_live_skips_heartbeat_at_critical_capacity_without_evicting_subscriber() {
        let hub = OutputHub::new();
        let (slow_sender, mut slow) = mpsc::channel(2);
        let (fast_sender, mut fast) = mpsc::channel(2);
        hub.state.lock().subscribers.extend([
            Subscriber {
                sender: slow_sender,
            },
            Subscriber {
                sender: fast_sender,
            },
        ]);

        // Fill slow to its 1-slot reserved boundary while fast stays drained.
        assert!(hub.emit(Bytes::from_static(b"d1")), "emit d1");
        assert_eq!(fast.try_recv(), Ok(Bytes::from_static(b"d1")), "fast d1");

        // Heartbeat at critical capacity is skipped for slow without kicking it,
        // while the fast subscriber still receives it.
        assert!(hub.emit_live(&Bytes::from_static(b"hb1")), "emit hb1");
        assert_eq!(fast.try_recv(), Ok(Bytes::from_static(b"hb1")), "fast hb1");
        assert_eq!(hub.lagged(), 0, "skipped hb must not increment lagged");
        assert_eq!(
            hub.state.lock().subscribers.len(),
            2,
            "keep slow subscriber"
        );

        // Draining slow confirms hb1 was not queued and frees capacity for live frames.
        assert_eq!(slow.try_recv(), Ok(Bytes::from_static(b"d1")), "slow d1");
        assert_eq!(
            slow.try_recv(),
            Err(mpsc::error::TryRecvError::Empty),
            "skipped hb must not occupy the reserved error slot"
        );
        assert!(hub.emit_live(&Bytes::from_static(b"hb2")), "emit hb2");
        assert_eq!(slow.try_recv(), Ok(Bytes::from_static(b"hb2")), "slow hb2");
        assert_eq!(fast.try_recv(), Ok(Bytes::from_static(b"hb2")), "fast hb2");

        // Refill slow to critical capacity, skip another heartbeat, then overflow with
        // a durable frame to verify the reserved slot still delivers `unavailable`.
        assert!(hub.emit(Bytes::from_static(b"d2")), "emit d2");
        assert_eq!(fast.try_recv(), Ok(Bytes::from_static(b"d2")), "fast d2");
        assert!(hub.emit_live(&Bytes::from_static(b"hb3")), "emit hb3");
        assert_eq!(fast.try_recv(), Ok(Bytes::from_static(b"hb3")), "fast hb3");
        assert!(hub.emit(Bytes::from_static(b"d3")), "emit d3");
        assert_eq!(fast.try_recv(), Ok(Bytes::from_static(b"d3")), "fast d3");
        assert_eq!(hub.lagged(), 1, "durable overflow must increment lagged");
        assert_eq!(hub.state.lock().subscribers.len(), 1, "drop only slow");

        assert_eq!(slow.try_recv(), Ok(Bytes::from_static(b"d2")), "slow d2");
        let terminal = slow.try_recv().expect("reserved unavailable frame");
        assert_unavailable_end_stream(&terminal);
        assert_eq!(
            slow.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected),
            "lagged subscriber must close after unavailable frame"
        );
    }
}
