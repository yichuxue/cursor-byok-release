//! Optional password-based encryption for configuration backup envelopes.
//!
//! Uses `PBKDF2-HMAC-SHA256` (600,000 iterations, 16-byte random salt) to
//! derive a 256-bit key and `AES-256-GCM` (12-byte random nonce) with
//! envelope-header AAD to authenticate and encrypt the serialized backup
//! payload.

use std::num::NonZeroU32;

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    pbkdf2::{self, PBKDF2_HMAC_SHA256},
    rand::{SecureRandom, SystemRandom},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{Error, Result};

pub(crate) const ENCRYPTION_ALGORITHM: &str = "aes-256-gcm";
pub(crate) const KDF_ALGORITHM: &str = "pbkdf2-hmac-sha256";
pub(crate) const DEFAULT_KDF_ITERATIONS: u32 = 600_000;
const MIN_KDF_ITERATIONS: u32 = 100_000;
const MAX_KDF_ITERATIONS: u32 = 5_000_000;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

/// Encrypted payload block stored inside [`super::BackupEnvelope`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EncryptedPayload {
    pub algorithm: String,
    pub kdf: String,
    pub iterations: u32,
    pub salt: String,
    pub nonce: String,
    pub ciphertext: String,
}

/// Distinguishes a wrong password from structural envelope corruption so the
/// UI can re-prompt for a password without discarding the selected file.
#[derive(Debug)]
pub(crate) enum DecryptError {
    WrongPassword,
    InvalidEnvelope(String),
}

/// Whether cleartext envelope metadata advertises secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnvelopeSecrets {
    Included,
    Omitted,
}

/// Canonical AAD binding cleartext envelope metadata into the GCM tag so
/// tampering with the format, version, or `includesSecrets` flag fails auth.
pub(crate) fn envelope_aad(format: &str, version: u32, secrets: EnvelopeSecrets) -> Vec<u8> {
    let flag = match secrets {
        EnvelopeSecrets::Included => 1,
        EnvelopeSecrets::Omitted => 0,
    };
    format!("{format}:v{version}:secrets={flag}").into_bytes()
}

pub(crate) fn encrypt_payload(
    plaintext: &[u8],
    password: &str,
    aad: &[u8],
) -> Result<EncryptedPayload> {
    encrypt_payload_with_iterations(plaintext, password, aad, DEFAULT_KDF_ITERATIONS)
}

fn encrypt_payload_with_iterations(
    plaintext: &[u8],
    password: &str,
    aad: &[u8],
    iterations: u32,
) -> Result<EncryptedPayload> {
    if password.is_empty() {
        return Err(Error::Config("backup password must not be empty".into()));
    }
    let iter_count = validated_iterations(iterations).map_err(Error::Config)?;
    let rng = SystemRandom::new();
    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rng.fill(&mut salt)
        .map_err(|_| Error::Runtime("failed to generate backup salt".into()))?;
    rng.fill(&mut nonce_bytes)
        .map_err(|_| Error::Runtime("failed to generate backup nonce".into()))?;

    let mut key_bytes = Zeroizing::new([0u8; KEY_LEN]);
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        iter_count,
        &salt,
        password.as_bytes(),
        &mut *key_bytes,
    );

    let unbound = UnboundKey::new(&AES_256_GCM, &*key_bytes)
        .map_err(|_| Error::Runtime("failed to initialize AES-256-GCM key".into()))?;
    let key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let mut buffer = plaintext.to_vec();
    key.seal_in_place_append_tag(nonce, Aad::from(aad), &mut buffer)
        .map_err(|_| Error::Runtime("failed to encrypt backup payload".into()))?;

    Ok(EncryptedPayload {
        algorithm: ENCRYPTION_ALGORITHM.to_owned(),
        kdf: KDF_ALGORITHM.to_owned(),
        iterations,
        salt: BASE64_STANDARD.encode(salt),
        nonce: BASE64_STANDARD.encode(nonce_bytes),
        ciphertext: BASE64_STANDARD.encode(buffer),
    })
}

pub(crate) fn decrypt_payload(
    encrypted: &EncryptedPayload,
    password: &str,
    aad: &[u8],
) -> std::result::Result<Zeroizing<Vec<u8>>, DecryptError> {
    if encrypted.algorithm != ENCRYPTION_ALGORITHM {
        return Err(DecryptError::InvalidEnvelope(format!(
            "unsupported backup encryption algorithm '{}'",
            encrypted.algorithm
        )));
    }
    if encrypted.kdf != KDF_ALGORITHM {
        return Err(DecryptError::InvalidEnvelope(format!(
            "unsupported backup KDF '{}'",
            encrypted.kdf
        )));
    }
    let iter_count =
        validated_iterations(encrypted.iterations).map_err(DecryptError::InvalidEnvelope)?;
    let salt = BASE64_STANDARD
        .decode(encrypted.salt.trim())
        .map_err(|error| DecryptError::InvalidEnvelope(format!("invalid backup salt: {error}")))?;
    if salt.len() != SALT_LEN {
        return Err(DecryptError::InvalidEnvelope(format!(
            "unexpected backup salt length: {}",
            salt.len()
        )));
    }
    let nonce_vec = BASE64_STANDARD
        .decode(encrypted.nonce.trim())
        .map_err(|error| DecryptError::InvalidEnvelope(format!("invalid backup nonce: {error}")))?;
    let nonce_bytes: [u8; NONCE_LEN] = nonce_vec.try_into().map_err(|bytes: Vec<u8>| {
        DecryptError::InvalidEnvelope(format!("unexpected backup nonce length: {}", bytes.len()))
    })?;
    let mut ciphertext = BASE64_STANDARD
        .decode(encrypted.ciphertext.trim())
        .map_err(|error| {
            DecryptError::InvalidEnvelope(format!("invalid backup ciphertext: {error}"))
        })?;
    if ciphertext.len() < AES_256_GCM.tag_len() {
        return Err(DecryptError::InvalidEnvelope(
            "backup ciphertext is truncated".into(),
        ));
    }

    let mut key_bytes = Zeroizing::new([0u8; KEY_LEN]);
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        iter_count,
        &salt,
        password.as_bytes(),
        &mut *key_bytes,
    );
    let unbound = UnboundKey::new(&AES_256_GCM, &*key_bytes).map_err(|_| {
        DecryptError::InvalidEnvelope("failed to initialize AES-256-GCM key".into())
    })?;
    let key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let plaintext = key
        .open_in_place(nonce, Aad::from(aad), &mut ciphertext)
        .map_err(|_| DecryptError::WrongPassword)?;
    Ok(Zeroizing::new(plaintext.to_vec()))
}

fn validated_iterations(iterations: u32) -> std::result::Result<NonZeroU32, String> {
    if !(MIN_KDF_ITERATIONS..=MAX_KDF_ITERATIONS).contains(&iterations) {
        return Err(format!(
            "backup KDF iterations {iterations} must be between {MIN_KDF_ITERATIONS} and {MAX_KDF_ITERATIONS}"
        ));
    }
    NonZeroU32::new(iterations).ok_or_else(|| "backup KDF iterations must be positive".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_ITERATIONS: u32 = MIN_KDF_ITERATIONS;

    #[test]
    fn encrypt_and_decrypt_round_trip() {
        let aad = envelope_aad("cursor-byok-backup", 1, EnvelopeSecrets::Included);
        let plaintext = br#"{"providers":[{"id":"demo"}]}"#;
        let encrypted =
            encrypt_payload_with_iterations(plaintext, "s3cr3t-pass", &aad, TEST_ITERATIONS)
                .unwrap();

        assert_eq!(encrypted.algorithm, ENCRYPTION_ALGORITHM);
        assert_eq!(encrypted.kdf, KDF_ALGORITHM);
        assert_eq!(encrypted.iterations, TEST_ITERATIONS);

        let decrypted = decrypt_payload(&encrypted, "s3cr3t-pass", &aad).unwrap();
        assert_eq!(decrypted.as_slice(), plaintext);
    }

    #[test]
    fn wrong_password_returns_wrong_password_error() {
        let aad = envelope_aad("cursor-byok-backup", 1, EnvelopeSecrets::Included);
        let encrypted =
            encrypt_payload_with_iterations(b"hello", "right-pass", &aad, TEST_ITERATIONS).unwrap();

        let err = decrypt_payload(&encrypted, "wrong-pass", &aad).unwrap_err();
        assert!(
            matches!(err, DecryptError::WrongPassword),
            "expected WrongPassword, got {err:?}"
        );
    }

    #[test]
    fn tampered_aad_header_fails_authentication() {
        let aad = envelope_aad("cursor-byok-backup", 1, EnvelopeSecrets::Included);
        let encrypted =
            encrypt_payload_with_iterations(b"hello", "pass", &aad, TEST_ITERATIONS).unwrap();

        let tampered_aad = envelope_aad("cursor-byok-backup", 1, EnvelopeSecrets::Omitted);
        let err = decrypt_payload(&encrypted, "pass", &tampered_aad).unwrap_err();
        assert!(
            matches!(err, DecryptError::WrongPassword),
            "expected auth failure on tampered AAD, got {err:?}"
        );
    }

    #[test]
    fn out_of_range_kdf_iterations_are_rejected() {
        let aad = envelope_aad("cursor-byok-backup", 1, EnvelopeSecrets::Omitted);
        let mut encrypted =
            encrypt_payload_with_iterations(b"hello", "pass", &aad, TEST_ITERATIONS).unwrap();

        encrypted.iterations = 1_000;
        let low_err = decrypt_payload(&encrypted, "pass", &aad).unwrap_err();
        assert!(
            matches!(low_err, DecryptError::InvalidEnvelope(_)),
            "expected InvalidEnvelope for low iterations, got {low_err:?}"
        );

        encrypted.iterations = MAX_KDF_ITERATIONS + 1;
        let high_err = decrypt_payload(&encrypted, "pass", &aad).unwrap_err();
        assert!(
            matches!(high_err, DecryptError::InvalidEnvelope(_)),
            "expected InvalidEnvelope for excessive iterations, got {high_err:?}"
        );
    }
}
