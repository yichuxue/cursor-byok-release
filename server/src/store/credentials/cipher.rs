use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM},
    rand::{SecureRandom, SystemRandom},
};
use uuid::{Uuid, Variant, Version};
use zeroize::Zeroizing;

use super::validate;
use crate::{Error, Result};

pub(super) const KEY_LEN: usize = 32;
const FORMAT_VERSION: u8 = 0x01;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
pub(super) const MIN_CIPHERTEXT_LEN: usize = 1 + NONCE_LEN + 1 + TAG_LEN;

pub(super) struct Cipher {
    key: LessSafeKey,
    rng: SystemRandom,
}

impl Cipher {
    pub(super) fn new(raw_key: Zeroizing<[u8; KEY_LEN]>) -> Result<Self> {
        let unbound = UnboundKey::new(&AES_256_GCM, raw_key.as_ref())
            .map_err(|_| Error::CredentialsUnavailable)?;
        Ok(Self {
            key: LessSafeKey::new(unbound),
            rng: SystemRandom::new(),
        })
    }

    pub(super) fn ephemeral() -> Result<Self> {
        Self::new(generate_key()?)
    }

    pub(super) fn encrypt(&self, id: &str, plaintext: &str) -> Result<Vec<u8>> {
        validate_id(id)?;
        validate(plaintext)?;

        let mut nonce_bytes = [0u8; NONCE_LEN];
        self.rng
            .fill(&mut nonce_bytes)
            .map_err(|_| Error::CredentialsUnavailable)?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let aad = aad_for(id);

        let mut in_out = Zeroizing::new(Vec::with_capacity(plaintext.len() + TAG_LEN));
        in_out.extend_from_slice(plaintext.as_bytes());
        self.key
            .seal_in_place_append_tag(nonce, Aad::from(aad.as_bytes()), &mut *in_out)
            .map_err(|_| Error::CredentialsUnavailable)?;

        let mut blob = Vec::with_capacity(1 + NONCE_LEN + in_out.len());
        blob.push(FORMAT_VERSION);
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&in_out);
        Ok(blob)
    }

    pub(super) fn decrypt(&self, id: &str, blob: &[u8]) -> Result<Zeroizing<String>> {
        validate_id(id)?;
        if blob.len() < MIN_CIPHERTEXT_LEN || blob[0] != FORMAT_VERSION {
            return Err(Error::CredentialsUnavailable);
        }

        let nonce_bytes: [u8; NONCE_LEN] = blob[1..1 + NONCE_LEN]
            .try_into()
            .map_err(|_| Error::CredentialsUnavailable)?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let aad = aad_for(id);

        let mut buffer = Zeroizing::new(blob[1 + NONCE_LEN..].to_vec());
        let plaintext_bytes = self
            .key
            .open_in_place(nonce, Aad::from(aad.as_bytes()), &mut buffer)
            .map_err(|_| Error::CredentialsUnavailable)?;
        let plaintext =
            std::str::from_utf8(plaintext_bytes).map_err(|_| Error::CredentialsUnavailable)?;
        validate(plaintext)?;
        Ok(Zeroizing::new(plaintext.to_owned()))
    }
}

pub(super) fn generate_key() -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let rng = SystemRandom::new();
    let mut raw = Zeroizing::new([0u8; KEY_LEN]);
    rng.fill(raw.as_mut())
        .map_err(|_| Error::CredentialsUnavailable)?;
    Ok(raw)
}

pub(super) fn validate_id(id: &str) -> Result<()> {
    if id.len() != 36
        || !Uuid::parse_str(id).is_ok_and(|uuid| {
            uuid.get_variant() == Variant::RFC4122
                && uuid.get_version() == Some(Version::Random)
                && uuid.to_string() == id
        })
    {
        return Err(Error::CredentialsUnavailable);
    }
    Ok(())
}

fn aad_for(id: &str) -> String {
    format!("cursor-byok:credential:v1:{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST_ID: &str = "06537487-901c-45f3-9bed-491c33ed2e31";
    const SECOND_ID: &str = "5d8e476a-adf8-43dd-a3be-3c170a357820";

    #[test]
    fn round_trips_with_fresh_random_nonces_and_hides_plaintext() {
        let cipher = Cipher::ephemeral().unwrap();
        let secret = "sk-test-secret-credential-测试";

        let first = cipher.encrypt(FIRST_ID, secret).unwrap();
        let second = cipher.encrypt(FIRST_ID, secret).unwrap();

        assert_eq!(first[0], FORMAT_VERSION);
        assert_eq!(first.len(), 1 + NONCE_LEN + secret.len() + TAG_LEN);
        assert_ne!(first, second);
        assert_ne!(&first[1..1 + NONCE_LEN], &second[1..1 + NONCE_LEN]);
        assert!(!first
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()));
        assert_eq!(cipher.decrypt(FIRST_ID, &first).unwrap().as_str(), secret);
        assert_eq!(cipher.decrypt(FIRST_ID, &second).unwrap().as_str(), secret);
    }

    #[test]
    fn rejects_bit_flips_swapped_ids_wrong_key_and_invalid_formats() {
        let cipher = Cipher::ephemeral().unwrap();
        let other_key = Cipher::ephemeral().unwrap();
        let secret = "sk-auth-protected-value";
        let blob = cipher.encrypt(FIRST_ID, secret).unwrap();

        // Flipping every single byte position must fail authentication.
        for index in 0..blob.len() {
            let mut tampered = blob.clone();
            tampered[index] ^= 0x01;
            assert!(
                matches!(
                    cipher.decrypt(FIRST_ID, &tampered),
                    Err(Error::CredentialsUnavailable)
                ),
                "byte flip at index {index} must fail"
            );
        }

        // Swapping credential_ref breaks AAD binding.
        assert!(matches!(
            cipher.decrypt(SECOND_ID, &blob),
            Err(Error::CredentialsUnavailable)
        ));

        // Wrong key fails authentication.
        assert!(matches!(
            other_key.decrypt(FIRST_ID, &blob),
            Err(Error::CredentialsUnavailable)
        ));

        // Short or malformed blobs fail cleanly.
        assert!(matches!(
            cipher.decrypt(FIRST_ID, &blob[..MIN_CIPHERTEXT_LEN - 1]),
            Err(Error::CredentialsUnavailable)
        ));
        assert!(matches!(
            cipher.decrypt(FIRST_ID, &[0x02; MIN_CIPHERTEXT_LEN]),
            Err(Error::CredentialsUnavailable)
        ));
    }

    #[test]
    fn enforces_canonical_uuid_v4_and_plaintext_validation() {
        let cipher = Cipher::ephemeral().unwrap();
        for invalid_id in [
            "",
            &FIRST_ID.to_uppercase(),
            &FIRST_ID.replace('-', ""),
            "00000000-0000-0000-0000-000000000000", // nil UUID (not v4)
            "06537487-901c-15f3-9bed-491c33ed2e31", // v1 UUID (not v4)
        ] {
            assert!(matches!(
                cipher.encrypt(invalid_id, "valid-secret"),
                Err(Error::CredentialsUnavailable)
            ));
        }

        for invalid_secret in ["", " leading", "trailing ", "line\nbreak", "nul\0byte"] {
            assert!(matches!(
                cipher.encrypt(FIRST_ID, invalid_secret),
                Err(Error::CredentialsUnavailable)
            ));
        }
    }
}
