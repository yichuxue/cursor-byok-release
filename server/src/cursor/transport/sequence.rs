use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{Error, Result};

const MAX_GAP: i64 = 64;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const HISTORY: usize = 1024;

pub(crate) struct Sequence<Message> {
    next: i64,
    pending: BTreeMap<i64, Frame<Message>>,
    pending_bytes: usize,
    budget: Arc<Semaphore>,
    delivered: VecDeque<[u8; 32]>,
    closed: bool,
}

struct Frame<Message> {
    message: Message,
    digest: [u8; 32],
    bytes: usize,
    _permit: OwnedSemaphorePermit,
}

#[cfg(test)]
impl<Message> Default for Sequence<Message> {
    fn default() -> Self {
        Self::with_budget(Arc::new(Semaphore::new(2 * MAX_BYTES)))
    }
}

impl<Message> Sequence<Message> {
    pub(super) fn with_budget(budget: Arc<Semaphore>) -> Self {
        Self {
            next: 0,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            budget,
            delivered: VecDeque::new(),
            closed: false,
        }
    }
}

impl<Message> Sequence<Message> {
    pub(crate) fn missing(&self) -> Option<i64> {
        for (expected, actual) in (self.next..).zip(self.pending.keys()) {
            if expected != *actual {
                return Some(expected);
            }
        }
        None
    }

    pub(crate) fn insert(&mut self, seqno: i64, payload: &[u8], message: Message) -> Result<()> {
        if !(0..i64::MAX).contains(&seqno) || seqno - self.next > MAX_GAP {
            return Err(Error::Protocol(format!(
                "RunInference sequence {seqno} outside receive window at {}",
                self.next
            )));
        }
        if payload.len() > MAX_BYTES {
            return Err(Error::Protocol("RunInference frame too large".into()));
        }
        let digest: [u8; 32] = Sha256::digest(payload).into();
        let duplicate = if seqno < self.next {
            let distance = self.next - seqno;
            if distance > self.delivered.len() as i64 {
                return Err(Error::Protocol(format!(
                    "RunInference sequence {seqno} too old to verify"
                )));
            }
            Some(self.delivered[self.delivered.len() - distance as usize] == digest)
        } else {
            self.pending.get(&seqno).map(|frame| frame.digest == digest)
        };
        if let Some(identical) = duplicate {
            if identical {
                return Ok(());
            }
            return Err(Error::Protocol(format!(
                "RunInference sequence {seqno} has conflicting content"
            )));
        }
        if self.closed {
            return Err(Error::Protocol("RunInference stream has ended".into()));
        }
        if seqno != self.next && self.pending_bytes + payload.len() > MAX_BYTES {
            return Err(Error::Protocol(
                "RunInference pending frames too large".into(),
            ));
        }
        let permit = self
            .budget
            .clone()
            .try_acquire_many_owned(payload.len() as u32)
            .map_err(|_| Error::Capacity("RunInference pending byte budget exhausted"))?;
        self.pending_bytes += payload.len();
        self.pending.insert(
            seqno,
            Frame {
                message,
                digest,
                bytes: payload.len(),
                _permit: permit,
            },
        );
        Ok(())
    }

    pub(crate) fn pop(&mut self) -> Option<Message> {
        let frame = self.pending.remove(&self.next)?;
        self.pending_bytes -= frame.bytes;
        if self.delivered.len() == HISTORY {
            self.delivered.pop_front();
        }
        self.delivered.push_back(frame.digest);
        self.next += 1;
        Some(frame.message)
    }

    pub(crate) fn close(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
        self.closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    impl Sequence<Bytes> {
        fn push(&mut self, seqno: i64, payload: Bytes) -> Result<Vec<Bytes>> {
            self.insert(seqno, &payload, payload.clone())?;
            Ok(std::iter::from_fn(|| self.pop()).collect())
        }
    }

    #[test]
    fn duplicate_and_rejected_uploads_do_not_consume_shared_capacity() {
        let budget = Arc::new(Semaphore::new(4));
        let mut first = Sequence::with_budget(budget.clone());
        let mut other = Sequence::with_budget(budget.clone());
        first.insert(1, b"one", ()).unwrap();
        first.insert(1, b"one", ()).unwrap();
        assert!(matches!(
            other.insert(0, b"two", ()),
            Err(Error::Capacity(_))
        ));
        assert_eq!(budget.available_permits(), 1);
        first.close();
        other.insert(0, b"two", ()).unwrap();
        assert_eq!(other.pop(), Some(()));
        assert_eq!(budget.available_permits(), 4);
    }

    #[test]
    fn out_of_order_frames_are_delivered_once_in_sequence() {
        let mut sequence = Sequence::default();
        let mut delivered = Vec::new();
        for (seqno, missing) in [(0, None), (2, Some(1)), (1, None), (1, None), (3, None)] {
            let payload = Bytes::from(seqno.to_string());
            delivered.extend(sequence.push(seqno, payload).unwrap());
            assert_eq!(sequence.missing(), missing);
        }
        assert_eq!(delivered, ["0", "1", "2", "3"]);
    }

    #[test]
    fn duplicates_must_match_pending_and_delivered_frames() {
        let mut sequence = Sequence::default();
        for _ in 0..2 {
            assert!(sequence.push(2, "original".into()).unwrap().is_empty());
            assert!(matches!(
                sequence.push(2, "conflict".into()),
                Err(Error::Protocol(_))
            ));
            assert_eq!(sequence.missing(), Some(0));
        }
        assert_eq!(sequence.push(0, "begin".into()).unwrap(), ["begin"]);
        assert_eq!(sequence.missing(), Some(1));
        assert_eq!(sequence.push(1, "one".into()).unwrap(), ["one", "original"]);
        assert!(sequence.push(2, "original".into()).unwrap().is_empty());
        assert!(matches!(
            sequence.push(2, "conflict".into()),
            Err(Error::Protocol(_))
        ));
        assert_eq!(sequence.push(3, "next".into()).unwrap(), ["next"]);
    }

    #[test]
    fn a_full_window_still_accepts_the_missing_frame() {
        let mut sequence = Sequence::default();
        for seqno in [-1, i64::MIN, i64::MAX, 65] {
            assert!(matches!(
                sequence.push(seqno, Bytes::new()),
                Err(Error::Protocol(_))
            ));
            assert_eq!(sequence.missing(), None);
        }
        for seqno in (1..=64).rev() {
            assert!(sequence.push(seqno, Bytes::new()).unwrap().is_empty());
        }
        assert!(matches!(
            sequence.push(65, Bytes::new()),
            Err(Error::Protocol(_))
        ));
        assert_eq!(sequence.push(0, Bytes::new()).unwrap().len(), 65);
        assert_eq!(sequence.missing(), None);
        assert_eq!(sequence.push(65, Bytes::new()).unwrap().len(), 1);
    }

    #[test]
    fn byte_budget_is_released_as_frames_are_delivered() {
        let mut sequence = Sequence::default();
        let oversized = Bytes::from(vec![0; 16 * 1024 * 1024 + 1]);
        let maximum = oversized.slice(1..);
        assert!(matches!(
            sequence.push(0, oversized),
            Err(Error::Protocol(_))
        ));
        assert!(sequence.push(1, maximum.clone()).unwrap().is_empty());
        assert!(sequence.push(1, maximum.clone()).unwrap().is_empty());
        assert!(matches!(
            sequence.push(2, "extra".into()),
            Err(Error::Protocol(_))
        ));
        assert_eq!(sequence.push(0, "begin".into()).unwrap().len(), 2);
        assert!(sequence.push(3, maximum).unwrap().is_empty());
        assert_eq!(sequence.missing(), Some(2));
    }

    #[test]
    fn unverifiable_old_frames_are_rejected_without_changing_the_cursor() {
        let mut sequence = Sequence::default();
        for seqno in 0..=1024 {
            sequence.push(seqno, seqno.to_string().into()).unwrap();
        }
        assert!(matches!(
            sequence.push(0, "0".into()),
            Err(Error::Protocol(_))
        ));
        assert!(sequence.push(1, "1".into()).unwrap().is_empty());
        assert!(sequence.push(1024, "1024".into()).unwrap().is_empty());
        assert_eq!(sequence.push(1025, "new".into()).unwrap(), ["new"]);
    }
}
