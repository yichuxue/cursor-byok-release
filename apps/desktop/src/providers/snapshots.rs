//! Read-only snapshot views and mutation input DTOs for custom providers.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::adapters::{CallIdPolicy, ProtocolKind};

const fn default_true() -> bool {
    true
}

/// Deserializes optional `extraParams` from either a JSON object, a JSON string
/// encoding an object (or blank string -> `None`), or `null`/omitted.
pub(super) fn deserialize_extra_params<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<Value>::deserialize(deserializer)?;
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let parsed: Value = serde_json::from_str(trimmed).map_err(|error| {
                serde::de::Error::custom(format!("invalid model extraParams JSON: {error}"))
            })?;
            if parsed.is_null() {
                Ok(None)
            } else {
                Ok(Some(parsed))
            }
        }
        Some(other) => Ok(Some(other)),
    }
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, nsh_core::element::PropEnum,
)]
pub enum ProviderKind {
    #[default]
    #[prop(rename = "custom")]
    #[serde(rename = "custom")]
    Custom,
    #[prop(rename = "local-magpie")]
    #[serde(rename = "local-magpie")]
    LocalMagpie,
}

/// An image-generation model exposed by a provider (kept isolated from chat models).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderImageModelSnapshot {
    pub id: String,
    pub display_name: String,
}

/// Live sync metadata for the special `LocalMagpie` provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalMagpieStatusSnapshot {
    pub config_dir: String,
    pub cache_dir: String,
    pub gateway_url: String,
    pub synced_at_ms: Option<i64>,
    pub error: Option<String>,
    pub image_models: Vec<ProviderImageModelSnapshot>,
}

/// What one million tokens of a model cost, in US dollars.
///
/// A model with no price carries `None`: the call log then shows no estimate
/// instead of a made-up one. Tiers are the long-context prices: the highest
/// `above` at or below a call's input tokens wins over the base price.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
    #[serde(default)]
    pub cache_write_1h: Option<f64>,
    #[serde(default)]
    pub tiers: Vec<ModelPriceTier>,
}

/// The prices that start above a number of input tokens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPriceTier {
    pub above: u64,
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

impl ModelPrice {
    /// What a call with these token counts costs, in US dollars.
    ///
    /// The long-context tier whose `above` the prompt reached replaces the
    /// base rates for every kind of token in the call.
    #[must_use]
    pub fn cost_usd(
        &self,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
    ) -> f64 {
        self.cost_usd_detailed(
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            0,
        )
    }

    /// Computes USD cost from fresh input, output, cache read, 5-minute cache
    /// write, and 1-hour cache write tokens, evaluating long-context tiers
    /// against total prompt tokens (`fresh + cache_read + cache_write`).
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "token counts are far below 2^53 in practice, and an estimate does not need exact f64 representation"
    )]
    pub fn cost_usd_detailed(
        &self,
        fresh_input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        standard_cache_write_tokens: u64,
        extended_cache_write_tokens: u64,
    ) -> f64 {
        let total_prompt_tokens = fresh_input_tokens
            .saturating_add(cache_read_tokens)
            .saturating_add(standard_cache_write_tokens)
            .saturating_add(extended_cache_write_tokens);
        let tier = self
            .tiers
            .iter()
            .filter(|tier| tier.above <= total_prompt_tokens)
            .max_by_key(|tier| tier.above);
        let (input, output, cache_read, cache_write) = tier.map_or(
            (self.input, self.output, self.cache_read, self.cache_write),
            |tier| (tier.input, tier.output, tier.cache_read, tier.cache_write),
        );
        let extended_cache_write_rate = match (tier, self.cache_write_1h) {
            (None, Some(rate_1h)) => rate_1h,
            (Some(active_tier), Some(rate_1h)) => {
                if self.cache_write > 0.0 {
                    rate_1h * (active_tier.cache_write / self.cache_write)
                } else {
                    rate_1h
                }
            }
            (_, None) => cache_write,
        };
        let total = fresh_input_tokens as f64 * input
            + output_tokens as f64 * output
            + cache_read_tokens as f64 * cache_read
            + standard_cache_write_tokens as f64 * cache_write
            + extended_cache_write_tokens as f64 * extended_cache_write_rate;
        let usd = total / 1_000_000.0;
        if usd.is_finite() && usd >= 0.0 {
            usd
        } else {
            0.0
        }
    }

    /// Computes USD cost from a provider [`crate::model::Usage`], normalizing
    /// Anthropic-exclusive vs `OpenAI`-inclusive `input_tokens` and applying
    /// `cache_write_1h` when 1-hour ephemeral cache creation tokens are known.
    #[must_use]
    pub(crate) fn cost_usd_for_usage(
        &self,
        usage: &crate::model::Usage,
        request_type: &str,
        cache_write_1h_tokens: Option<u64>,
    ) -> Option<f64> {
        if usage.input_tokens.is_none()
            && usage.output_tokens.is_none()
            && usage.cache_read_tokens.is_none()
            && usage.cache_write_tokens.is_none()
        {
            return None;
        }
        let raw_input = usage.input_tokens.unwrap_or(0);
        let output = usage.output_tokens.unwrap_or(0);
        let cache_read = usage.cache_read_tokens.unwrap_or(0);
        let cache_write_total = usage.cache_write_tokens.unwrap_or(0);
        let exclusive_input = request_type == "anthropic"
            || usage
                .context_input_tokens
                .is_some_and(|context| context > raw_input)
            || raw_input < cache_read.saturating_add(cache_write_total);
        let fresh_input = if exclusive_input {
            raw_input
        } else {
            raw_input
                .saturating_sub(cache_read)
                .saturating_sub(cache_write_total)
        };
        let extended_cache_write = cache_write_1h_tokens.map_or(0, |tokens| {
            if cache_write_total > 0 {
                tokens.min(cache_write_total)
            } else {
                tokens
            }
        });
        let standard_cache_write = cache_write_total.saturating_sub(extended_cache_write);
        Some(self.cost_usd_detailed(
            fresh_input,
            output,
            cache_read,
            standard_cache_write,
            extended_cache_write,
        ))
    }
}

/// A request header configured for one model.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelHeader {
    pub name: String,
    pub value: String,
}

impl fmt::Debug for ModelHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelHeader")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// Optional update for a key's supported upstream model IDs during `sync_keys`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum KeyModelsPatch {
    /// Field omitted in JSON: preserve saved scope unless the key's secret rotated.
    #[default]
    Unchanged,
    /// Explicitly `null` in JSON: clear scope so the key is unrestricted.
    Clear,
    /// Explicitly set to a list of upstream model IDs.
    Set(Vec<String>),
}

fn deserialize_key_models_patch<'de, D>(
    deserializer: D,
) -> std::result::Result<KeyModelsPatch, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Option::<Vec<String>>::deserialize(deserializer)? {
        None => KeyModelsPatch::Clear,
        Some(models) => KeyModelsPatch::Set(models),
    })
}

/// Redacted API key summary safe for UI rendering and snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderKeySnapshot {
    pub id: String,
    pub label: String,
    pub masked_secret: String,
    pub enabled: bool,
    pub models: Option<Vec<String>>,
}

/// Decrypted API key returned only on explicit edit-form reveal requests.
#[derive(Clone, PartialEq, Eq)]
pub struct RevealedKeySnapshot {
    pub id: String,
    pub label: String,
    pub secret: String,
    pub enabled: bool,
    pub models: Option<Vec<String>>,
}

impl fmt::Debug for RevealedKeySnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevealedKeySnapshot")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("secret", &"[REDACTED]")
            .field("enabled", &self.enabled)
            .field("model_count", &self.models.as_ref().map(Vec::len))
            .finish()
    }
}

/// One API key draft sent when atomically syncing a provider's key list.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SyncKeyDraft {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "deserialize_key_models_patch")]
    pub models: KeyModelsPatch,
}

impl fmt::Debug for SyncKeyDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncKeyDraft")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("enabled", &self.enabled)
            .field(
                "has_models_patch",
                &!matches!(self.models, KeyModelsPatch::Unchanged),
            )
            .finish()
    }
}

/// One API key target sent to concurrent `/models` discovery.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FetchKeyTarget {
    pub slot_id: String,
    #[serde(default)]
    pub key_id: Option<String>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub secret: Option<String>,
}

impl fmt::Debug for FetchKeyTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FetchKeyTarget")
            .field("slot_id", &self.slot_id)
            .field("key_id", &self.key_id)
            .field("label", &self.label)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// Discovery outcome for a single API key target.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct KeyModelsResult {
    pub slot_id: String,
    pub key_id: Option<String>,
    pub label: String,
    pub models: Vec<super::FetchedModel>,
    pub error: Option<String>,
}

/// Model entry inside a custom provider snapshot.
#[derive(Clone, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors the stored model capability and preset flags directly"
)]
pub struct ProviderModelSnapshot {
    pub id: String,
    pub display_name: String,
    pub protocol: Option<ProtocolKind>,
    pub images: bool,
    pub max_output_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub price: Option<ModelPrice>,
    pub efforts: Option<Vec<String>>,
    pub default_context: Option<String>,
    pub default_effort: Option<String>,
    pub fast: bool,
    pub default_fast: bool,
    pub call_id_policy: CallIdPolicy,
    pub system_prompt: Option<String>,
    pub headers: Vec<ModelHeader>,
    pub extra_params: Option<Value>,
    pub enabled: bool,
}

/// Redacted custom provider view safe for UI rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct CustomProviderSnapshot {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub host: String,
    pub protocol: ProtocolKind,
    pub enabled: bool,
    pub keys: Vec<ProviderKeySnapshot>,
    pub models: Vec<ProviderModelSnapshot>,
    pub local_magpie: Option<LocalMagpieStatusSnapshot>,
}

/// Full redacted provider list snapshot.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ProvidersSnapshotData {
    pub providers: Vec<CustomProviderSnapshot>,
}

/// Input payload for adding one or more models to a custom provider.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddModelInput {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub protocol: Option<ProtocolKind>,
    #[serde(default)]
    pub images: bool,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub price: Option<ModelPrice>,
    #[serde(default)]
    pub efforts: Option<Vec<String>>,
    #[serde(default)]
    pub default_context: Option<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
    #[serde(default = "default_true")]
    pub fast: bool,
    #[serde(default)]
    pub default_fast: bool,
    #[serde(default)]
    pub call_id_policy: CallIdPolicy,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub headers: Vec<ModelHeader>,
}

impl Default for AddModelInput {
    fn default() -> Self {
        Self {
            id: String::new(),
            display_name: String::new(),
            protocol: None,
            images: false,
            max_output_tokens: None,
            context_window: None,
            price: None,
            efforts: None,
            default_context: None,
            default_effort: None,
            fast: true,
            default_fast: false,
            call_id_policy: CallIdPolicy::default(),
            system_prompt: None,
            headers: Vec::new(),
        }
    }
}

/// One model's full configuration, from the editor's draft.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUpdate {
    #[serde(rename = "id")]
    pub model_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub protocol: Option<ProtocolKind>,
    #[serde(default)]
    pub images: bool,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub price: Option<ModelPrice>,
    #[serde(default)]
    pub efforts: Option<Vec<String>>,
    #[serde(default)]
    pub default_context: Option<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
    #[serde(default = "default_true")]
    pub fast: bool,
    #[serde(default)]
    pub default_fast: bool,
    #[serde(default)]
    pub call_id_policy: CallIdPolicy,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub headers: Vec<ModelHeader>,
    #[serde(default, deserialize_with = "deserialize_extra_params")]
    pub extra_params: Option<Value>,
}

/// JSON-deserialized add-model payload supporting `extraParams` in addition to
/// [`AddModelInput`].
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AddModelDraft {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub protocol: Option<ProtocolKind>,
    #[serde(default)]
    pub images: bool,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub price: Option<ModelPrice>,
    #[serde(default)]
    pub efforts: Option<Vec<String>>,
    #[serde(default)]
    pub default_context: Option<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
    #[serde(default = "default_true")]
    pub fast: bool,
    #[serde(default)]
    pub default_fast: bool,
    #[serde(default)]
    pub call_id_policy: CallIdPolicy,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub headers: Vec<ModelHeader>,
    #[serde(default, deserialize_with = "deserialize_extra_params")]
    pub extra_params: Option<Value>,
}

impl From<AddModelInput> for AddModelDraft {
    fn from(item: AddModelInput) -> Self {
        Self {
            id: item.id,
            display_name: item.display_name,
            protocol: item.protocol,
            images: item.images,
            max_output_tokens: item.max_output_tokens,
            context_window: item.context_window,
            price: item.price,
            efforts: item.efforts,
            default_context: item.default_context,
            default_effort: item.default_effort,
            fast: item.fast,
            default_fast: item.default_fast,
            call_id_policy: item.call_id_policy,
            system_prompt: item.system_prompt,
            headers: item.headers,
            extra_params: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ModelPrice, ModelPriceTier};
    use crate::model::Usage;

    fn tier(above: u64, input: f64, output: f64, read: f64, write: f64) -> ModelPriceTier {
        ModelPriceTier {
            above,
            input,
            output,
            cache_read: read,
            cache_write: write,
        }
    }

    fn tiered_price() -> ModelPrice {
        ModelPrice {
            input: 2.0,
            output: 8.0,
            cache_read: 0.25,
            cache_write: 2.5,
            cache_write_1h: Some(5.0),
            tiers: vec![
                tier(500_000, 6.0, 16.0, 0.75, 7.5),
                tier(200_000, 4.0, 12.0, 0.5, 5.0),
            ],
        }
    }

    fn assert_usd(got: f64, want: f64) {
        let ok = got.is_finite() && (got - want).abs() <= f64::max(1e-9, want * 1e-12);
        assert!(ok, "{got} != {want}");
    }

    #[test]
    fn unsorted_tiers_and_boundaries_distinguish_cache_reads_and_write_ttls() {
        let p = tiered_price();
        for ([fresh, out, read, w5m, w1h], want) in [
            ([99_999, 100_000, 40_000, 40_000, 20_000], 1.209_998),
            ([100_000, 10_000, 40_000, 40_000, 20_000], 0.94),
            ([299_999, 10_000, 100_000, 60_000, 40_000], 2.069_996),
            ([300_000, 10_000, 100_000, 60_000, 40_000], 3.085),
        ] {
            assert_usd(p.cost_usd_detailed(fresh, out, read, w5m, w1h), want);
        }
    }

    #[test]
    fn cache_write_fallbacks_and_usage_split_handle_zero_none_and_clamped_1h() {
        let mut p = tiered_price();
        for (base_write, write_1h, want) in [(0.0, Some(7.0), 0.715), (2.5, None, 0.675)] {
            p.cache_write = base_write;
            p.cache_write_1h = write_1h;
            let got = p.cost_usd_detailed(100_000, 0, 50_000, 30_000, 20_000);
            assert_usd(got, want);
        }
        let p = tiered_price();
        let openai = Usage::new(Some(250_000), Some(10_000), Some(260_000))
            .with_cache_read(Some(50_000))
            .with_cache_write(Some(40_000));
        let got = p.cost_usd_for_usage(&openai, "openai", Some(90_000));
        assert_usd(got.expect("openai"), 1.185);
        let only_1h = Usage::new(Some(150_000), Some(0), Some(200_000));
        let got = p.cost_usd_for_usage(&only_1h, "anthropic", Some(50_000));
        assert_usd(got.expect("1h only"), 1.1);
    }

    #[test]
    fn huge_inputs_saturate_prompt_total_and_guard_non_finite_or_negative_rates() {
        let p = tiered_price();
        let q = 1_u64 << 62;
        let got = p.cost_usd_detailed(q, 1_u64 << 61, q, q, q);
        assert_usd(got, (2.0_f64.powi(62) * 37.25) / 1e6);
        let huge = Usage::new(Some(1_u64 << 61), Some(0), None)
            .with_cache_read(Some(1_u64 << 63))
            .with_cache_write(Some(1_u64 << 63));
        let got = p.cost_usd_for_usage(&huge, "openai", Some(q));
        assert_usd(got.expect("huge"), (2.0_f64.powi(62) * 27.0) / 1e6);
        let mut bad = ModelPrice::default();
        for rate in [f64::MAX, -1.0, f64::NAN] {
            bad.input = rate;
            assert_eq!(bad.cost_usd(2, 0, 0, 0).to_bits(), 0, "rate {rate}");
        }
    }
}
