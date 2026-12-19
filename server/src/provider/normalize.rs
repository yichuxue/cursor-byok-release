use std::collections::HashMap;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

#[derive(Default)]
pub(super) struct OpenAiToolIds<'history> {
    originals: HashMap<String, &'history str>,
}

impl<'history> OpenAiToolIds<'history> {
    pub(super) fn encode(&mut self, original: &'history str) -> Result<String> {
        const PREFIX: &str = "call_byok_";
        let encoded = if original.chars().nth(64).is_some() {
            let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(original.as_bytes()));
            format!("{PREFIX}{digest}")
        } else if original.starts_with(PREFIX) {
            original.to_owned()
        } else {
            return Ok(original.to_owned());
        };
        if *self.originals.entry(encoded.clone()).or_insert(original) != original {
            return Err(Error::Protocol("ambiguous OpenAI tool call ID".into()));
        }
        Ok(encoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_are_stable_and_cannot_shadow_an_original_in_either_order() {
        let long = "界".repeat(65);
        let mut first = OpenAiToolIds::default();
        let alias = first.encode(&long).unwrap();
        assert!(alias.is_ascii() && alias.len() <= 64);
        assert_eq!(first.encode(&long).unwrap(), alias);
        assert!(first.encode(&alias).is_err());
        let mut second = OpenAiToolIds::default();
        assert_eq!(second.encode(&alias).unwrap(), alias);
        assert!(second.encode(&long).is_err());
    }
}
