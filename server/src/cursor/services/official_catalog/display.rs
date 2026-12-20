use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use prost::Message;
use sha2::{Digest, Sha256};

use super::{has_official_models, TokenKey, CATALOG_TTL};

pub(super) const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, PartialEq, Message)]
pub(super) struct DisplayCatalog {
    #[prost(uint64, tag = "1")]
    fetched_at: u64,
    #[prost(bytes = "bytes", tag = "2")]
    payload: Bytes,
    #[prost(bytes = "bytes", tag = "3")]
    digest: Bytes,
}

impl DisplayCatalog {
    pub(super) fn capture(token: TokenKey, payload: &[u8]) -> Option<Self> {
        Self::capture_at(token, payload, now()?)
    }

    pub(super) fn capture_at(token: TokenKey, payload: &[u8], fetched_at: u64) -> Option<Self> {
        if payload.len() as u64 > MAX_FILE_BYTES {
            return None;
        }
        let snapshot = Self {
            fetched_at,
            payload: Bytes::copy_from_slice(payload),
            digest: checksum(token, fetched_at, payload),
        };
        (snapshot.encoded_len() as u64 <= MAX_FILE_BYTES).then_some(snapshot)
    }

    pub(super) fn payload_with_age_for(&self, token: TokenKey) -> Option<(Bytes, Duration)> {
        self.payload_with_age_at(token, now()?)
    }

    fn payload_with_age_at(&self, token: TokenKey, timestamp: u64) -> Option<(Bytes, Duration)> {
        let elapsed = timestamp.checked_sub(self.fetched_at)?;
        (elapsed < CATALOG_TTL.as_secs()
            && self.digest == checksum(token, self.fetched_at, &self.payload)
            && has_official_models(&self.payload))
        .then(|| (self.payload.clone(), Duration::from_secs(elapsed)))
    }
}

fn now() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

fn checksum(token: TokenKey, timestamp: u64, payload: &[u8]) -> Bytes {
    let mut digest = Sha256::new();
    digest.update(b"cursor-byok:display-catalog");
    digest.update(timestamp.to_be_bytes());
    digest.update(payload);
    digest.update(token);
    Bytes::copy_from_slice(&digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_original_scope_and_lifetime_can_restore_a_complete_catalog() {
        let token = [5; 32];
        let payload = b"\x12\x03\x0a\x01a";
        let snapshot = DisplayCatalog::capture(token, payload).unwrap();
        let start = snapshot.fetched_at;
        let expiry = start + CATALOG_TTL.as_secs();
        assert_eq!(
            snapshot.payload_with_age_at(token, start).unwrap(),
            (Bytes::from_static(payload), Duration::ZERO)
        );
        assert_eq!(
            snapshot.payload_with_age_at(token, expiry - 1).unwrap().1,
            Duration::from_secs(CATALOG_TTL.as_secs() - 1)
        );
        assert!(snapshot.payload_with_age_at(token, expiry).is_none());
        assert!(snapshot.payload_with_age_at(token, start - 1).is_none());
        assert!(snapshot.payload_with_age_at([6; 32], start).is_none());
        let invalid = DisplayCatalog::capture(token, b"bad catalog").unwrap();
        assert!(invalid.payload_with_age_for(token).is_none());
    }
}
