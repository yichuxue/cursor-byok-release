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

    #[test]
    fn isolates_domains_tokens_and_rejects_empty_catalogs() {
        let token = [7; 32];
        let other = [8; 32];
        // Valid for both AvailableModelsView (tag 2) and UsableModelsView (tag 1).
        let dual: &[u8] = b"\x0a\x03\x0a\x01a\x12\x03\x0a\x01a";
        assert!(has_official_models(dual));
        assert!(has_usable_models(dual));

        let avail = DisplayCatalog::capture(token, dual).unwrap();
        assert_eq!(avail.payload_with_age_for(token).unwrap().0.as_ref(), dual);
        assert!(avail.usable_payload_for(token).is_none());
        assert!(avail.matches_available(token));
        assert!(!avail.matches_available(other));
        assert!(!avail.matches_usable(token));

        let usable = DisplayCatalog::capture_usable(token, dual).unwrap();
        assert_eq!(usable.usable_payload_for(token).unwrap().as_ref(), dual);
        assert!(usable.payload_with_age_for(token).is_none());
        assert!(usable.usable_payload_for(other).is_none());
        assert!(usable.matches_usable(token));
        assert!(!usable.matches_usable(other));
        assert!(!usable.matches_available(token));

        // Expired snapshots cannot be replayed, but still match their owner for eviction.
        let expired = DisplayCatalog::capture_at(token, dual, 0).unwrap();
        assert!(expired.payload_with_age_for(token).is_none());
        assert!(expired.matches_available(token));
        assert!(!expired.matches_available(other));

        // Valid protobuf payloads without usable model metadata must not restore.
        for empty in [b"".as_slice(), b"\x0a\x01a".as_slice()] {
            let snapshot = DisplayCatalog::capture(token, empty).unwrap();
            assert!(snapshot.payload_with_age_for(token).is_none());
        }
        for empty in [b"".as_slice(), b"\x0a\x00".as_slice()] {
            let snapshot = DisplayCatalog::capture_usable(token, empty).unwrap();
            assert!(snapshot.usable_payload_for(token).is_none());
        }
    }

    #[test]
    fn round_trips_encoded_snapshots_and_rejects_tampering() {
        let token = [9; 32];
        let avail_raw: &[u8] = b"\x12\x03\x0a\x01a";
        let usable_raw: &[u8] = b"\x0a\x03\x0a\x01a";

        let avail = DisplayCatalog::capture(token, avail_raw).unwrap();
        let decoded = DisplayCatalog::decode(avail.encode_to_vec().as_slice()).unwrap();
        assert_eq!(
            decoded.payload_with_age_for(token).unwrap().0.as_ref(),
            avail_raw
        );

        let usable = DisplayCatalog::capture_usable(token, usable_raw).unwrap();
        let decoded_usable = DisplayCatalog::decode(usable.encode_to_vec().as_slice()).unwrap();
        assert_eq!(
            decoded_usable.usable_payload_for(token).unwrap().as_ref(),
            usable_raw
        );

        let mut bad_payload = avail.clone();
        bad_payload.payload = Bytes::from_static(b"\x12\x03\x0a\x01b");
        assert!(has_official_models(&bad_payload.payload));
        assert!(bad_payload.payload_with_age_for(token).is_none());
        assert!(!bad_payload.matches_available(token));

        let mut bad_time = DisplayCatalog::capture_at(token, avail_raw, 0).unwrap();
        bad_time.fetched_at = avail.fetched_at;
        assert!(bad_time.payload_with_age_for(token).is_none());
        assert!(!bad_time.matches_available(token));

        let mut bad_digest = avail;
        let mut digest = bad_digest.digest.to_vec();
        digest[0] ^= 0xff;
        bad_digest.digest = Bytes::from(digest);
        assert!(bad_digest.payload_with_age_for(token).is_none());
        assert!(!bad_digest.matches_available(token));
    }

    #[test]
    fn capture_enforces_encoded_max_file_bytes_limit() {
        let token = [10; 32];
        let max_bytes = usize::try_from(MAX_FILE_BYTES).unwrap();
        let mut payload = vec![0_u8; max_bytes - 64];
        let probe = DisplayCatalog::capture_at(token, &payload, 1).unwrap();
        let exact_len = max_bytes - (probe.encoded_len() - payload.len());
        payload.resize(exact_len, 0);

        let exact = DisplayCatalog::capture_at(token, &payload, 1).unwrap();
        assert_eq!(exact.encoded_len(), max_bytes);

        payload.push(0);
        assert!(DisplayCatalog::capture_at(token, &payload, 1).is_none());
        payload.resize(max_bytes + 1, 0);
        assert!(DisplayCatalog::capture_at(token, &payload, 1).is_none());
    }
}
