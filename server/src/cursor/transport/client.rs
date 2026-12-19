use std::{sync::Arc, time::Duration};

use parking_lot::Mutex;
use tokio::{
    sync::{Notify, OwnedSemaphorePermit},
    time::Instant,
};

use super::{InferenceBudget, Replay, ReplayReader, Sequence};
use crate::{cursor::protocol::proto::inference::RunInferenceClientMessage, Error, Result};

pub(crate) const HANDSHAKE: Duration = Duration::from_secs(60);
const GAP: Duration = Duration::from_secs(30);

pub(crate) struct ClientRequest {
    state: Mutex<State>,
    changed: Notify,
    pub(crate) output: Arc<Replay>,
}

struct State {
    sequence: Sequence<RunInferenceClientMessage>,
    gap: Option<Instant>,
    ended: bool,
}

impl ClientRequest {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_budget(&InferenceBudget::default())
    }

    pub(crate) fn with_budget(budget: &InferenceBudget) -> Self {
        Self {
            state: Mutex::new(State {
                sequence: Sequence::with_budget(budget.pending_bytes.clone()),
                gap: None,
                ended: false,
            }),
            changed: Notify::new(),
            output: Arc::new(Replay::with_budget(budget.replay_bytes.clone())),
        }
    }

    pub(crate) fn append(
        &self,
        seqno: i64,
        payload: &[u8],
        message: RunInferenceClientMessage,
    ) -> Result<()> {
        let mut state = self.state.lock();
        self.check_input(&state)?;
        let previous = state.sequence.missing();
        state.sequence.insert(seqno, payload, message)?;
        let missing = state.sequence.missing();
        if missing != previous {
            state.gap = missing.map(|_| Instant::now() + GAP);
        }
        drop(state);
        self.changed.notify_one();
        Ok(())
    }

    pub(crate) async fn recv(&self) -> Result<RunInferenceClientMessage> {
        loop {
            let changed = self.changed.notified();
            let deadline = {
                let mut state = self.state.lock();
                let deadline = self.check_input(&state)?;
                if let Some(message) = state.sequence.pop() {
                    return Ok(message);
                }
                deadline
            };
            let wake = async {
                tokio::select! {
                    _ = self.output.overflow.cancelled() => {}
                    _ = self.output.subscribers_changed.notified() => {}
                    _ = changed => {}
                }
            };
            if let Some(deadline) = deadline {
                let _ = tokio::time::timeout_at(deadline, wake).await;
            } else {
                wake.await;
            }
        }
    }

    pub(crate) fn close_input(&self) {
        let mut state = self.state.lock();
        state.gap = None;
        state.sequence.close();
    }

    pub(crate) fn finish(&self) {
        let mut state = self.state.lock();
        state.ended = true;
        state.gap = None;
        state.sequence.close();
    }

    pub(crate) fn subscribe_with_permit(&self, permit: OwnedSemaphorePermit) -> ReplayReader {
        self.output.reader(Some(permit))
    }

    #[cfg(test)]
    pub(crate) fn subscribe(&self) -> ReplayReader {
        self.output.subscribe()
    }

    fn check_input(&self, state: &State) -> Result<Option<Instant>> {
        if state.gap.is_some_and(|deadline| deadline <= Instant::now()) {
            return Err(Error::Protocol(
                "RunInference timed out waiting for a missing frame".into(),
            ));
        }
        let disconnected = self.output.subscriber_deadline(state.ended)?;
        Ok(state.gap.into_iter().chain(disconnected).min())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::protocol::proto::inference::run_inference_client_message::Message;
    use prost::Message as _;
    use tokio::time::{advance, timeout};

    async fn heartbeat(request: &ClientRequest, seqno: i64) {
        let message = RunInferenceClientMessage {
            message: Some(Message::ClientHeartbeat(Default::default())),
        };
        request
            .append(seqno, &message.encode_to_vec(), message.clone())
            .unwrap();
        let received = timeout(Duration::from_secs(1), request.recv())
            .await
            .unwrap();
        assert_eq!(received.unwrap(), message);
    }

    async fn expect_expired(request: &ClientRequest) {
        let result = timeout(Duration::from_secs(2), request.recv())
            .await
            .unwrap();
        assert!(matches!(result, Err(Error::Protocol(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn ten_thousand_permutations_survive_duplicate_upload_and_reconnect() {
        use bytes::Bytes;

        let mut seed = 0x7e57_u32;
        for round in 0..10_000 {
            let request = Arc::new(ClientRequest::new());
            let mut initial = request.subscribe();
            let mut order = [1, 2, 3, 4, 5, 6];
            for last in (1..order.len()).rev() {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                order.swap(last, seed as usize % (last + 1));
            }
            heartbeat(&request, 0).await;
            for seqno in order {
                let message = RunInferenceClientMessage {
                    message: Some(Message::InvokeModel(
                        crate::cursor::protocol::proto::inference::RunInferenceInvokeModel {
                            invocation_id: format!("{round}:{seqno}"),
                            ..Default::default()
                        },
                    )),
                };
                let payload = message.encode_to_vec();
                request.append(seqno, &payload, message.clone()).unwrap();
                request.append(seqno, &payload, message).unwrap();
            }
            for expected in 1..=6 {
                let frame = request.recv().await.unwrap();
                let Some(Message::InvokeModel(invoke)) = &frame.message else {
                    panic!("expected model invocation");
                };
                assert_eq!(invoke.invocation_id, format!("{round}:{expected}"));
                let id = Bytes::from(invoke.invocation_id.clone());
                assert!(request.output.emit(id.clone()));
                assert_eq!(initial.recv().await, Some(id));
                request
                    .append(expected, &frame.encode_to_vec(), frame)
                    .unwrap();
            }
            drop(initial);
            let mut resumed = request.subscribe();
            heartbeat(&request, 7).await;
            request.finish();
            request.output.close();
            for expected in 1..=6 {
                assert_eq!(
                    resumed.recv().await,
                    Some(Bytes::from(format!("{round}:{expected}")))
                );
            }
            assert_eq!(resumed.recv().await, None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_for_the_first_subscriber_expires_after_sixty_seconds() {
        let request = ClientRequest::new();
        advance(Duration::from_secs(59)).await;
        heartbeat(&request, 0).await;
        expect_expired(&request).await;
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_last_disconnect_starts_a_fresh_reconnect_window() {
        let request = Arc::new(ClientRequest::new());
        let first = request.subscribe();
        let second = request.subscribe();
        drop(first);
        advance(Duration::from_secs(301)).await;
        heartbeat(&request, 0).await;
        drop(second);
        advance(Duration::from_secs(299)).await;
        let reconnected = request.subscribe();
        advance(Duration::from_secs(2)).await;
        heartbeat(&request, 1).await;
        drop(reconnected);
        advance(Duration::from_secs(299)).await;
        heartbeat(&request, 2).await;
        expect_expired(&request).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_reader_cannot_keep_a_request_alive_after_eviction() {
        let budget = InferenceBudget::default();
        let capacity = budget.replay_bytes.available_permits();
        let request = Arc::new(ClientRequest::with_budget(&budget));
        let mut fast = request.subscribe();
        let mut stalled = request.subscribe();
        for _ in 0..4097 {
            assert!(request.output.emit(bytes::Bytes::from_static(b"x")));
            assert_eq!(fast.recv().await.unwrap(), "x");
        }
        advance(Duration::from_secs(301)).await;
        heartbeat(&request, 0).await;
        drop(fast);
        advance(Duration::from_secs(299)).await;
        heartbeat(&request, 1).await;
        let late = request.subscribe();
        expect_expired(&request).await;
        assert_eq!(budget.replay_bytes.available_permits(), capacity);
        assert!(stalled.recv().await.is_some());
        assert!(stalled.recv().await.is_none());
        drop(late);
    }

    #[tokio::test(start_paused = true)]
    async fn eviction_wakes_a_waiting_request_even_when_the_reader_never_polls_again() {
        let request = Arc::new(ClientRequest::new());
        let stalled = request.subscribe();
        let first = bytes::Bytes::from(vec![0; 8 * 1024 * 1024]);
        assert!(request.output.emit(first));
        let pending = request.clone();
        let waiting = tokio::spawn(async move { pending.recv().await });
        tokio::task::yield_now().await;
        assert!(request.output.emit(bytes::Bytes::from_static(b"x")));
        advance(Duration::from_secs(299)).await;
        assert!(!waiting.is_finished());
        drop(stalled);
        let result = timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            result,
            Err(Error::Protocol(message)) if message.contains("waiting for a subscriber")
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_subscription_cannot_revive_an_expired_request() {
        let request = Arc::new(ClientRequest::new());
        drop(request.subscribe());
        advance(Duration::from_secs(300)).await;
        let _late = request.subscribe();
        expect_expired(&request).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_incomplete_replay_cannot_extend_the_reconnect_deadline() {
        let request = Arc::new(ClientRequest::new());
        drop(request.subscribe());
        for _ in 0..4097 {
            assert!(request.output.emit(bytes::Bytes::from_static(b"one")));
        }
        advance(Duration::from_secs(299)).await;
        let mut rejected = request.subscribe();
        assert!(rejected.recv().await.is_some());
        assert!(rejected.recv().await.is_none());
        drop(rejected);
        expect_expired(&request).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_oversized_output_stops_the_pending_read_and_rejects_new_work() {
        let request = Arc::new(ClientRequest::new());
        let _reader = request.subscribe();
        let (result, ()) = tokio::join!(biased; timeout(Duration::from_secs(1), request.recv()), async {
            assert!(!request.output.emit(vec![0; 8 * 1024 * 1024 + 1].into()));
        });
        assert!(result.unwrap().is_err());
        assert!(request.append(0, &[], Default::default()).is_err());
    }
}
