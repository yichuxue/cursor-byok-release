use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use prost::Message;
use sha2::{Digest, Sha256};

use super::official_catalog::{CATALOG_TTL, TokenKey, has_official_models, has_usable_models};

pub(super) const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const AVAILABLE_DOMAIN: &[u8] = b"cursor-byok:display-catalog";
const USABLE_DOMAIN: &[u8] = b"cursor-byok:usable-catalog";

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
        Self::capture_with_domain(AVAILABLE_DOMAIN, token, payload, fetched_at)
    }

    pub(super) fn capture_usable(token: TokenKey, payload: &[u8]) -> Option<Self> {
        Self::capture_with_domain(USABLE_DOMAIN, token, payload, now()?)
    }

    fn capture_with_domain(
        domain: &[u8],
        token: TokenKey,
        payload: &[u8],
        fetched_at: u64,
    ) -> Option<Self> {
        if u64::try_from(payload.len()).ok()? > MAX_FILE_BYTES {
            return None;
        }
        let snapshot = Self {
            fetched_at,
            payload: Bytes::copy_from_slice(payload),
            digest: checksum(domain, token, fetched_at, payload),
        };
        (u64::try_from(snapshot.encoded_len()).ok()? <= MAX_FILE_BYTES).then_some(snapshot)
    }

    pub(super) fn payload_with_age_for(&self, token: TokenKey) -> Option<(Bytes, Duration)> {
        self.payload_with_age_at(AVAILABLE_DOMAIN, token, now()?, has_official_models)
    }

    pub(super) fn usable_payload_for(&self, token: TokenKey) -> Option<Bytes> {
        self.payload_with_age_at(USABLE_DOMAIN, token, now()?, has_usable_models)
            .map(|(payload, _)| payload)
    }

    pub(super) fn matches_available(&self, token: TokenKey) -> bool {
        self.digest == checksum(AVAILABLE_DOMAIN, token, self.fetched_at, &self.payload)
    }

    pub(super) fn matches_usable(&self, token: TokenKey) -> bool {
        self.digest == checksum(USABLE_DOMAIN, token, self.fetched_at, &self.payload)
    }

    fn payload_with_age_at(
        &self,
        domain: &[u8],
        token: TokenKey,
        timestamp: u64,
        validate: fn(&[u8]) -> bool,
    ) -> Option<(Bytes, Duration)> {
        let elapsed = timestamp.checked_sub(self.fetched_at)?;
        (elapsed < CATALOG_TTL.as_secs()
            && self.digest == checksum(domain, token, self.fetched_at, &self.payload)
            && validate(&self.payload))
        .then(|| (self.payload.clone(), Duration::from_secs(elapsed)))
    }
}

fn now() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

fn checksum(domain: &[u8], token: TokenKey, timestamp: u64, payload: &[u8]) -> Bytes {
    let mut digest = Sha256::new();
    digest.update(domain);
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
            snapshot
                .payload_with_age_at(AVAILABLE_DOMAIN, token, start, has_official_models)
                .unwrap(),
            (Bytes::from_static(payload), Duration::ZERO)
        );
        assert_eq!(
            snapshot
                .payload_with_age_at(AVAILABLE_DOMAIN, token, expiry - 1, has_official_models)
                .unwrap()
                .1,
            Duration::from_secs(CATALOG_TTL.as_secs() - 1)
        );
        assert!(
            snapshot
                .payload_with_age_at(AVAILABLE_DOMAIN, token, expiry, has_official_models)
                .is_none()
        );
        assert!(
            snapshot
                .payload_with_age_at(AVAILABLE_DOMAIN, token, start - 1, has_official_models)
                .is_none()
        );
        assert!(
            snapshot
                .payload_with_age_at(AVAILABLE_DOMAIN, [6; 32], start, has_official_models)
                .is_none()
        );
        // Cross-endpoint domain mismatch is rejected.
        assert!(snapshot.usable_payload_for(token).is_none());
        let invalid = DisplayCatalog::capture(token, b"bad catalog").unwrap();
        assert!(invalid.payload_with_age_for(token).is_none());
    }
}
