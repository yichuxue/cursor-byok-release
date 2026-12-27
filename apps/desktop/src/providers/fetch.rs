//! Fetches upstream model catalogs from `/models` for custom providers.

use std::{borrow::Cow, collections::HashSet, time::Duration};

use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::{Error, Result};

use super::{
    ModelPrice, ModelPriceTier, ProviderImageModelSnapshot,
    adapters::ProtocolKind,
    client::{auth_headers, resolve_models_url},
};

const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a detection waits for the model list it probes with: a list is
/// one request in front of the probes, and Magpie's own list fetch waits 8s.
const PROBE_LIST_TIMEOUT: Duration = Duration::from_secs(8);
const MAGPIE_FETCH_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_MODELS_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_SNIPPET_BYTES: usize = 512;
const MAX_DISCOVERY_PAGES: usize = 100;
const MAX_PAGE_TOKEN_BYTES: usize = 4096;

/// The reasoning depths the picker offers, in its canonical order. Levels a
/// provider names outside this set (`none`, `ultra`) are dropped: Cursor's
/// effort picker only knows these five.
const CANONICAL_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// One model entry discovered from a provider's `/models` endpoint, with every
/// capability the response advertises so the form can pre-fill the model.
#[derive(Clone, Debug, PartialEq)]
pub struct FetchedModel {
    pub id: String,
    pub display_name: String,
    /// The model's own input window (`context_window`, else `context_length`).
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
    /// Whether the model accepts image or PDF input.
    pub images: bool,
    /// The reasoning depths it offers, `None` for every depth.
    pub efforts: Option<Vec<String>>,
    /// Whether it advertises a paid `Fast` service tier.
    pub fast: bool,
    /// Its per-million-token prices, when the response carries them.
    pub price: Option<ModelPrice>,
    /// The one protocol it speaks, when the response names exactly one of the
    /// three this app adapts. `None` leaves the provider's default in charge.
    pub protocol: Option<ProtocolKind>,
}

/// Chat/decision models plus image-generation models returned by a Magpie gateway.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct MagpieCatalog {
    pub models: Vec<FetchedModel>,
    pub image_models: Vec<ProviderImageModelSnapshot>,
}

#[derive(Debug, Deserialize)]
struct ModelsEnvelope {
    #[serde(default)]
    data: Vec<RawModelEntry>,
    #[serde(default)]
    models: Vec<RawModelEntry>,
    #[serde(default)]
    drawers: Vec<RawModelEntry>,
    #[serde(default)]
    has_more: Option<bool>,
    #[serde(default)]
    last_id: Option<String>,
    #[serde(default, rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawModelEntry {
    #[serde(default)]
    id: String,
    /// Gemini's resource name (`models/gemini-...`); other catalogs use `id`.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    magpie_label: Option<String>,
    #[serde(default, alias = "displayName")]
    display_name: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    output_modalities: Vec<String>,
    #[serde(default, alias = "inputTokenLimit")]
    context_window: Option<u64>,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default, alias = "outputTokenLimit", alias = "maxOutputTokens")]
    max_output_tokens: Option<u64>,
    #[serde(default, alias = "supportedGenerationMethods")]
    supported_generation_methods: Vec<String>,
    #[serde(default)]
    modalities: Option<Modalities>,
    #[serde(default)]
    architecture: Option<RawArchitecture>,
    #[serde(default)]
    pricing: Option<RawPricing>,
    #[serde(default)]
    reasoning_levels: Option<Vec<String>>,
    /// Empty or absent means the model advertises no `Fast` tier.
    #[serde(default)]
    service_tiers: Vec<Value>,
    /// The upstream paths the model answers on, e.g. `/v1/chat/completions`.
    #[serde(default, alias = "nativeEndpoints")]
    native_endpoints: Vec<String>,
    /// Magpie's preferred upstream path when relaying from another Magpie.
    #[serde(default)]
    magpie_prefers: Option<String>,
    /// Magpie's per-million-token pricing (already in USD / 1M tokens).
    #[serde(default)]
    magpie_price: Option<RawMagpiePrice>,
}

/// Per-million-token price shape used in Magpie's `providers-state.json` and `magpie_price`.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct RawMagpiePrice {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default, alias = "cacheRead")]
    pub cache_read: f64,
    #[serde(default, alias = "cacheWrite")]
    pub cache_write: f64,
    #[serde(default, alias = "cacheWrite1h")]
    pub cache_write_1h: Option<f64>,
    #[serde(default)]
    pub tiers: Vec<RawMagpiePriceTier>,
}

/// Long-context price tier in Magpie's price objects.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct RawMagpiePriceTier {
    #[serde(default)]
    pub above: u64,
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default, alias = "cacheRead")]
    pub cache_read: f64,
    #[serde(default, alias = "cacheWrite")]
    pub cache_write: f64,
}

#[derive(Debug, Deserialize)]
struct Modalities {
    #[serde(default)]
    input: Vec<String>,
    #[serde(default)]
    output: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawArchitecture {
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    output_modalities: Vec<String>,
}

/// Prices as OpenRouter-style per-token numbers, string or JSON number.
#[derive(Debug, Deserialize)]
struct RawPricing {
    #[serde(default)]
    prompt: Option<Value>,
    #[serde(default)]
    completion: Option<Value>,
    #[serde(default)]
    input_cache_read: Option<Value>,
    #[serde(default)]
    input_cache_write: Option<Value>,
}

#[derive(Clone, Copy)]
enum ModelOrder {
    Sorted,
    #[cfg(test)]
    Preserve,
}

pub(super) async fn fetch_models(
    client: &reqwest::Client,
    base_url: &str,
    protocol: ProtocolKind,
    secret: &str,
) -> Result<Vec<FetchedModel>> {
    fetch_models_within(
        client,
        base_url,
        protocol,
        secret,
        FETCH_TIMEOUT,
        &[],
        ModelOrder::Sorted,
    )
    .await
}

/// The models a detection probes with, asked with a bound that keeps the
/// list from holding the probes up (`PROBE_LIST_TIMEOUT`).
pub(super) async fn probe_models(
    client: &reqwest::Client,
    base_url: &str,
    protocol: ProtocolKind,
    secret: &str,
) -> Result<Vec<FetchedModel>> {
    fetch_models_within(
        client,
        base_url,
        protocol,
        secret,
        PROBE_LIST_TIMEOUT,
        &[],
        ModelOrder::Sorted,
    )
    .await
}

/// Fallback fetch against a local Magpie gateway `/v1/models` with pricing
/// and drawer metadata, preserving Magpie's routing-group-first order.
pub(super) async fn fetch_magpie_models(
    client: &reqwest::Client,
    base_url: &str,
    secret: &str,
) -> Result<MagpieCatalog> {
    let url = resolve_fetch_models_url(base_url, ProtocolKind::OpenAiChat)?;
    let bytes = fetch_page_bytes(
        client,
        &url,
        ProtocolKind::OpenAiChat,
        secret,
        MAGPIE_FETCH_TIMEOUT,
        &[("x-magpie-prices", "1"), ("x-magpie-drawers", "1")],
    )
    .await?;
    parse_magpie_models_payload(&bytes)
}

fn resolve_fetch_models_url(base_url: &str, protocol: ProtocolKind) -> Result<Url> {
    let endpoint = resolve_models_url(base_url, protocol)?;
    let mut url = Url::parse(&endpoint)
        .map_err(|error| Error::Config(format!("invalid models endpoint URL: {error}")))?;
    if protocol == ProtocolKind::SystemOne
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("openrouter.ai"))
        && url.query().is_none()
    {
        url.query_pairs_mut()
            .append_pair("output_modalities", "decisions");
    }
    Ok(url)
}

fn resolve_fetch_models_urls(base_url: &str, protocol: ProtocolKind) -> Result<(Url, Option<Url>)> {
    let primary = resolve_fetch_models_url(base_url, protocol)?;
    if protocol == ProtocolKind::Gemini {
        return Ok((primary, None));
    }
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/models") {
        return Ok((primary, None));
    }
    let path = primary.path().to_owned();
    let fallback = if let Some(prefix) = path.strip_suffix("/v1/models") {
        let mut alt = primary.clone();
        alt.set_path(&format!("{prefix}/models"));
        Some(alt)
    } else if let Some(prefix) = path.strip_suffix("/models") {
        let mut alt = primary.clone();
        alt.set_path(&format!("{prefix}/v1/models"));
        Some(alt)
    } else {
        None
    };
    Ok((primary, fallback))
}

async fn fetch_models_within(
    client: &reqwest::Client,
    base_url: &str,
    protocol: ProtocolKind,
    secret: &str,
    timeout: Duration,
    extra_headers: &[(&str, &str)],
    order: ModelOrder,
) -> Result<Vec<FetchedModel>> {
    let (mut endpoint, mut fallback) = resolve_fetch_models_urls(base_url, protocol)?;
    let mut page_token: Option<String> = None;
    let mut seen_tokens: HashSet<String> = HashSet::new();
    let mut seen_models: HashSet<String> = HashSet::new();
    let mut models: Vec<FetchedModel> = Vec::new();
    let mut pages_fetched = 0_usize;

    loop {
        let mut url = endpoint.clone();
        match protocol {
            ProtocolKind::Gemini => {
                url.query_pairs_mut().append_pair("pageSize", "1000");
                if let Some(ref token) = page_token {
                    url.query_pairs_mut().append_pair("pageToken", token);
                }
            }
            ProtocolKind::Anthropic => {
                if let Some(ref token) = page_token {
                    url.query_pairs_mut()
                        .append_pair("limit", "100")
                        .append_pair("after_id", token);
                }
            }
            ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses | ProtocolKind::SystemOne => {}
        }

        let bytes =
            match fetch_page_bytes(client, &url, protocol, secret, timeout, extra_headers).await {
                Ok(bytes) => bytes,
                Err(Error::HttpStatus { status: 404, .. }) if page_token.is_none() => {
                    if let Some(alt) = fallback.take() {
                        endpoint = alt;
                        continue;
                    }
                    return Err(Error::HttpStatus {
                        status: 404,
                        body: String::new(),
                    });
                }
                Err(error) => return Err(error),
            };

        let page = parse_models_page(&bytes, protocol)?;
        for entry in &page.entries {
            append_model_entry(entry, &mut seen_models, &mut models);
        }
        pages_fetched += 1;

        let Some(next) = page.next_token else {
            break;
        };
        if next.trim().is_empty()
            || next.len() > MAX_PAGE_TOKEN_BYTES
            || next.chars().any(char::is_control)
            || !seen_tokens.insert(next.clone())
        {
            return Err(Error::Provider(
                "models endpoint returned an invalid or repeated pagination cursor".into(),
            ));
        }
        if pages_fetched >= MAX_DISCOVERY_PAGES {
            break;
        }
        page_token = Some(next);
    }

    if matches!(order, ModelOrder::Sorted) {
        models.sort_by(|left, right| left.id.cmp(&right.id));
    }
    Ok(models)
}

async fn fetch_page_bytes(
    client: &reqwest::Client,
    url: &Url,
    protocol: ProtocolKind,
    secret: &str,
    timeout: Duration,
    extra_headers: &[(&str, &str)],
) -> Result<Vec<u8>> {
    let mut request = client
        .get(url.clone())
        .timeout(timeout)
        .header("accept", "application/json");
    for (name, value) in auth_headers(protocol, secret, url) {
        request = request.header(name, value);
    }
    for (name, value) in extra_headers {
        request = request.header(*name, *value);
    }
    if protocol == ProtocolKind::Anthropic {
        request = request.header("anthropic-version", "2023-06-01");
    }
    let response = request
        .send()
        .await
        .map_err(|error| Error::context("failed to fetch models from provider".into(), error))?;
    let status = response.status().as_u16();
    let bytes = read_bounded(response).await?;
    if !(200..300).contains(&status) {
        let snippet = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_ERROR_SNIPPET_BYTES)]);
        return Err(Error::HttpStatus {
            status,
            body: snippet.trim().to_owned(),
        });
    }
    Ok(bytes)
}

struct ParsedModelsPage {
    entries: Vec<RawModelEntry>,
    next_token: Option<String>,
}

fn parse_models_page(bytes: &[u8], protocol: ProtocolKind) -> Result<ParsedModelsPage> {
    if let Ok(envelope) = serde_json::from_slice::<ModelsEnvelope>(bytes) {
        let entries = if envelope.data.is_empty() {
            envelope.models
        } else {
            envelope.data
        };
        let next_token = match protocol {
            ProtocolKind::Anthropic => {
                if envelope.has_more == Some(true) {
                    let cursor = envelope.last_id.unwrap_or_default();
                    Some(cursor)
                } else {
                    None
                }
            }
            ProtocolKind::Gemini => envelope
                .next_page_token
                .filter(|token| !token.trim().is_empty()),
            ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses | ProtocolKind::SystemOne => {
                None
            }
        };
        return Ok(ParsedModelsPage {
            entries,
            next_token,
        });
    }
    if let Ok(list) = serde_json::from_slice::<Vec<RawModelEntry>>(bytes) {
        return Ok(ParsedModelsPage {
            entries: list,
            next_token: None,
        });
    }
    Err(Error::Provider(
        "models endpoint did not return a recognized model list".into(),
    ))
}

fn append_model_entry(
    entry: &RawModelEntry,
    seen: &mut HashSet<String>,
    models: &mut Vec<FetchedModel>,
) {
    if is_non_chat_kind(entry.kind.as_deref()) {
        return;
    }
    if !entry.supported_generation_methods.is_empty()
        && !entry
            .supported_generation_methods
            .iter()
            .any(|method| method == "generateContent")
    {
        return;
    }
    let id = raw_model_id(entry);
    if id.is_empty() || !seen.insert(id.clone()) {
        return;
    }
    models.push(fetched_model(entry, id));
}

async fn read_bounded(mut response: reqwest::Response) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| Error::context("failed to read models response".into(), error))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_MODELS_RESPONSE_BYTES {
            return Err(Error::Provider(
                "models response exceeds 4 MiB limit".into(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
fn parse_models_payload(bytes: &[u8]) -> Result<Vec<FetchedModel>> {
    parse_models_payload_with_order(bytes, ModelOrder::Sorted)
}

#[cfg(test)]
fn parse_models_payload_with_order(bytes: &[u8], order: ModelOrder) -> Result<Vec<FetchedModel>> {
    let page = parse_models_page(bytes, ProtocolKind::OpenAiChat)?;
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for entry in &page.entries {
        append_model_entry(entry, &mut seen, &mut models);
    }
    if matches!(order, ModelOrder::Sorted) {
        models.sort_by(|left, right| left.id.cmp(&right.id));
    }
    Ok(models)
}

fn raw_model_id(entry: &RawModelEntry) -> String {
    let id = if entry.id.trim().is_empty() {
        entry.name.as_deref().unwrap_or_default()
    } else {
        &entry.id
    };
    id.trim()
        .strip_prefix("models/")
        .unwrap_or(id.trim())
        .to_owned()
}

fn parse_magpie_models_payload(bytes: &[u8]) -> Result<MagpieCatalog> {
    let (entries, drawers) = if let Ok(envelope) = serde_json::from_slice::<ModelsEnvelope>(bytes) {
        let entries = if envelope.data.is_empty() {
            envelope.models
        } else {
            envelope.data
        };
        (entries, envelope.drawers)
    } else if let Ok(list) = serde_json::from_slice::<Vec<RawModelEntry>>(bytes) {
        (list, Vec::new())
    } else {
        return Err(Error::Provider(
            "models endpoint did not return a recognized model list".into(),
        ));
    };

    let mut seen_models = HashSet::new();
    let mut seen_images = HashSet::new();
    let mut catalog = MagpieCatalog::default();

    for entry in entries {
        let id = raw_model_id(&entry);
        if id.is_empty() {
            continue;
        }
        if is_image_model_entry(&entry) {
            if seen_images.insert(id.clone()) {
                let display_name = entry_display_name(&entry, &id);
                catalog
                    .image_models
                    .push(ProviderImageModelSnapshot { id, display_name });
            }
            continue;
        }
        if is_non_chat_kind(entry.kind.as_deref()) {
            continue;
        }
        if seen_models.insert(id.clone()) {
            catalog.models.push(fetched_model(&entry, id));
        }
    }

    for entry in drawers {
        let id = raw_model_id(&entry);
        if id.is_empty() || !seen_images.insert(id.clone()) {
            continue;
        }
        let display_name = entry_display_name(&entry, &id);
        catalog
            .image_models
            .push(ProviderImageModelSnapshot { id, display_name });
    }

    Ok(catalog)
}

fn endpoint_path(endpoint: &str) -> Cow<'_, str> {
    let trimmed = endpoint.trim();
    if let Ok(url) = Url::parse(trimmed)
        && !url.cannot_be_a_base()
    {
        return Cow::Owned(url.path().trim_end_matches('/').to_owned());
    }
    let path = trimmed
        .split_once(['?', '#'])
        .map_or(trimmed, |(head, _)| head);
    Cow::Borrowed(path.trim_end_matches('/'))
}

fn has_path_suffix(path: &str, suffix: &str) -> bool {
    path.strip_suffix(suffix)
        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
}

fn is_image_endpoint(endpoint: &str) -> bool {
    let path = endpoint_path(endpoint);
    has_path_suffix(&path, "images/generations") || has_path_suffix(&path, "images/edits")
}

fn is_only_image_modalities(modalities: &[String]) -> bool {
    !modalities.is_empty()
        && modalities
            .iter()
            .all(|value| value.trim().eq_ignore_ascii_case("image"))
}

fn is_image_model_entry(entry: &RawModelEntry) -> bool {
    if entry
        .kind
        .as_deref()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("image"))
    {
        return true;
    }
    if !entry.native_endpoints.is_empty()
        && entry
            .native_endpoints
            .iter()
            .all(|endpoint| is_image_endpoint(endpoint))
    {
        return true;
    }
    let kind_allows_image = entry
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|kind| !kind.is_empty())
        .is_none_or(|kind| kind.eq_ignore_ascii_case("image"));
    if !kind_allows_image {
        return false;
    }
    is_only_image_modalities(&entry.output_modalities)
        || entry
            .modalities
            .as_ref()
            .is_some_and(|mod_| is_only_image_modalities(&mod_.output))
        || entry
            .architecture
            .as_ref()
            .is_some_and(|arch| is_only_image_modalities(&arch.output_modalities))
}

fn entry_display_name(entry: &RawModelEntry, id: &str) -> String {
    entry
        .magpie_label
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            entry
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .or_else(|| {
            entry
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty() && !name.starts_with("models/"))
        })
        .unwrap_or(id)
        .to_owned()
}

fn is_non_chat_kind(kind: Option<&str>) -> bool {
    let Some(kind) = kind else {
        return false;
    };
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "image" | "video" | "embedding" | "rerank"
    )
}

fn is_decision_modality(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "decision" | "decisions"
    )
}

fn is_decision_model(entry: &RawModelEntry) -> bool {
    if entry
        .kind
        .as_deref()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("decision"))
    {
        return true;
    }
    entry.architecture.as_ref().is_some_and(|arch| {
        arch.output_modalities
            .iter()
            .any(|m| is_decision_modality(m))
    }) || entry
        .modalities
        .as_ref()
        .is_some_and(|mod_| mod_.output.iter().any(|m| is_decision_modality(m)))
}

fn fetched_model(entry: &RawModelEntry, id: String) -> FetchedModel {
    let display_name = entry_display_name(entry, &id);
    FetchedModel {
        context_window: entry
            .context_window
            .or(entry.context_length)
            .filter(|tokens| *tokens > 0),
        max_output_tokens: entry.max_output_tokens.filter(|tokens| *tokens > 0),
        images: accepts_images(entry.modalities.as_ref(), entry.architecture.as_ref()),
        efforts: entry
            .reasoning_levels
            .as_deref()
            .and_then(canonical_efforts),
        fast: !entry.service_tiers.is_empty(),
        price: entry
            .magpie_price
            .as_ref()
            .and_then(|raw| parse_magpie_price(raw, 1.0))
            .or_else(|| price_from(entry.pricing.as_ref())),
        protocol: entry
            .magpie_prefers
            .as_deref()
            .and_then(endpoint_protocol)
            .or_else(|| protocol_from_endpoints(&entry.native_endpoints))
            .or_else(|| is_decision_model(entry).then_some(ProtocolKind::SystemOne)),
        id,
        display_name,
    }
}

fn round_micro_usd(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

fn valid_rate(value: f64) -> Option<f64> {
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// Converts a Magpie per-million-token price object into [`ModelPrice`],
/// optionally multiplying by the provider's `priceRate`.
pub(super) fn parse_magpie_price(raw: &RawMagpiePrice, multiplier: f64) -> Option<ModelPrice> {
    let factor = if multiplier.is_finite() && multiplier > 0.0 {
        multiplier
    } else {
        1.0
    };
    let input = round_micro_usd(valid_rate(raw.input)? * factor);
    let output = round_micro_usd(valid_rate(raw.output)? * factor);
    let cache_read = round_micro_usd(valid_rate(raw.cache_read)? * factor);
    let cache_write = round_micro_usd(valid_rate(raw.cache_write)? * factor);
    let cache_write_1h = raw
        .cache_write_1h
        .and_then(valid_rate)
        .filter(|value| *value > 0.0)
        .map(|value| round_micro_usd(value * factor));
    let mut tiers = Vec::new();
    for tier in &raw.tiers {
        if tier.above == 0 {
            continue;
        }
        let (Some(t_in), Some(t_out), Some(t_read), Some(t_write)) = (
            valid_rate(tier.input),
            valid_rate(tier.output),
            valid_rate(tier.cache_read),
            valid_rate(tier.cache_write),
        ) else {
            continue;
        };
        if tiers
            .iter()
            .any(|existing: &ModelPriceTier| existing.above == tier.above)
        {
            continue;
        }
        tiers.push(ModelPriceTier {
            above: tier.above,
            input: round_micro_usd(t_in * factor),
            output: round_micro_usd(t_out * factor),
            cache_read: round_micro_usd(t_read * factor),
            cache_write: round_micro_usd(t_write * factor),
        });
    }
    tiers.sort_by_key(|tier| tier.above);
    Some(ModelPrice {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h,
        tiers,
    })
}

fn accepts_images(modalities: Option<&Modalities>, architecture: Option<&RawArchitecture>) -> bool {
    let matches_media = |values: &[String]| {
        values.iter().any(|input| {
            let input = input.to_ascii_lowercase();
            input == "image" || input == "pdf"
        })
    };
    modalities.is_some_and(|m| matches_media(&m.input))
        || architecture.is_some_and(|a| matches_media(&a.input_modalities))
}

pub(super) fn canonical_efforts(levels: &[String]) -> Option<Vec<String>> {
    let chosen: Vec<String> = CANONICAL_EFFORTS
        .iter()
        .filter(|effort| {
            levels
                .iter()
                .any(|level| level.eq_ignore_ascii_case(effort))
        })
        .map(|effort| (*effort).to_owned())
        .collect();
    if chosen.is_empty() || chosen.len() == CANONICAL_EFFORTS.len() {
        None
    } else {
        Some(chosen)
    }
}

fn value_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// A per-token price as the store keeps it: US dollars per million tokens,
/// rounded to a millionth so `0.00001 * 1e6` reads as `10` and not `10.000000001`.
fn per_million(per_token: f64) -> f64 {
    let dollars = per_token * 1_000_000.0;
    (dollars * 1_000_000.0).round() / 1_000_000.0
}

fn price_from(pricing: Option<&RawPricing>) -> Option<ModelPrice> {
    let pricing = pricing?;
    let input = per_million(value_f64(pricing.prompt.as_ref()?)?);
    let output = pricing
        .completion
        .as_ref()
        .and_then(value_f64)
        .map_or(0.0, per_million);
    if !input.is_finite() || !output.is_finite() {
        return None;
    }
    let cache_read = pricing
        .input_cache_read
        .as_ref()
        .and_then(value_f64)
        .map_or(0.0, per_million);
    let cache_write = pricing
        .input_cache_write
        .as_ref()
        .and_then(value_f64)
        .map_or(0.0, per_million);
    Some(ModelPrice {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h: None,
        tiers: Vec::new(),
    })
}

fn endpoint_protocol(endpoint: &str) -> Option<ProtocolKind> {
    let path = endpoint_path(endpoint);
    if path.ends_with(":streamGenerateContent") || path.ends_with(":generateContent") {
        Some(ProtocolKind::Gemini)
    } else if has_path_suffix(&path, "messages") {
        Some(ProtocolKind::Anthropic)
    } else if has_path_suffix(&path, "responses") {
        Some(ProtocolKind::OpenAiResponses)
    } else if has_path_suffix(&path, "chat/completions") {
        Some(ProtocolKind::OpenAiChat)
    } else if has_path_suffix(&path, "systemone") || has_path_suffix(&path, "decisions") {
        Some(ProtocolKind::SystemOne)
    } else {
        None
    }
}

fn protocol_from_endpoints(endpoints: &[String]) -> Option<ProtocolKind> {
    let mut kinds: Vec<ProtocolKind> = Vec::new();
    for endpoint in endpoints {
        if let Some(kind) = endpoint_protocol(endpoint)
            && !kinds.contains(&kind)
        {
            kinds.push(kind);
        }
    }
    match kinds.as_slice() {
        [only] => Some(*only),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn parses_openai_and_anthropic_model_lists_deduped_and_sorted() {
        let openai = br#"{"data":[{"id":"gpt-5"},{"id":"claude-3.7","display_name":"Claude 3.7"},{"id":"gpt-5"},{"id":""}]}"#;
        let parsed = parse_models_payload(openai).unwrap();
        let listed: Vec<(&str, &str)> = parsed
            .iter()
            .map(|model| (model.id.as_str(), model.display_name.as_str()))
            .collect();
        assert_eq!(
            listed,
            vec![("claude-3.7", "Claude 3.7"), ("gpt-5", "gpt-5")]
        );
    }

    #[test]
    fn reads_the_capabilities_a_model_list_advertises() {
        let payload = br#"{"data":[{
            "id":"acme-openai/gpt-6-astra",
            "display_name":"GPT-6 Astra",
            "context_window":922000,
            "max_output_tokens":128000,
            "modalities":{"input":["text","image","pdf"]},
            "pricing":{"prompt":"0.00001","completion":"0.00005","input_cache_read":"0.000001","input_cache_write":"0.0000125"},
            "reasoning_levels":["low","medium","high","xhigh","max","ultra"],
            "service_tiers":[{"id":"priority","name":"Fast"}],
            "native_endpoints":["/v1/responses"]
        }]}"#;
        let model = parse_models_payload(payload).unwrap().remove(0);
        assert_eq!(model.context_window, Some(922_000));
        assert_eq!(model.max_output_tokens, Some(128_000));
        assert!(model.images);
        assert!(model.fast);
        assert_eq!(model.protocol, Some(ProtocolKind::OpenAiResponses));
        // `ultra` is dropped; the five canonical depths keep all -> None.
        assert_eq!(model.efforts, None);
        let price = model.price.expect("price");
        assert!((price.input - 10.0).abs() < 1e-9);
        assert!((price.output - 50.0).abs() < 1e-9);
        assert!((price.cache_read - 1.0).abs() < 1e-9);
        assert!((price.cache_write - 12.5).abs() < 1e-9);
    }

    #[test]
    fn keeps_only_the_effort_depths_the_picker_knows_and_single_protocols() {
        let payload = br#"{"data":[
            {"id":"grok/grok-4.7","modalities":{"input":["text","image"]},"reasoning_levels":["low","medium","high","xhigh"],"native_endpoints":["/v1/responses"]},
            {"id":"plain","reasoning_levels":["none"],"native_endpoints":["/v1/chat/completions","/v1/responses"]}
        ]}"#;
        let models = parse_models_payload(payload).unwrap();
        let grok = models
            .iter()
            .find(|model| model.id == "grok/grok-4.7")
            .unwrap();
        assert_eq!(
            grok.efforts,
            Some(vec![
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into()
            ])
        );
        assert!(!grok.fast);
        assert_eq!(grok.protocol, Some(ProtocolKind::OpenAiResponses));
        let plain = models.iter().find(|model| model.id == "plain").unwrap();
        assert_eq!(
            plain.efforts, None,
            "a model with no canonical depth offers none"
        );
        assert_eq!(
            plain.protocol, None,
            "two protocols leave the provider default"
        );
    }

    #[tokio::test]
    async fn fetches_models_from_http_server_and_reports_errors() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for idx in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0_u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                let (status, body) = if idx == 0 {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"m2","display_name":"Model Two"},{"id":"m1"}]}"#,
                    )
                } else {
                    ("401 Unauthorized", "invalid api key")
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::new();
        let ok = fetch_models(
            &client,
            &format!("http://{addr}"),
            ProtocolKind::OpenAiChat,
            "sk-test",
        )
        .await
        .unwrap();
        assert_eq!(ok.len(), 2);
        assert_eq!(ok[0].id, "m1");
        assert_eq!(ok[1].display_name, "Model Two");

        let err = fetch_models(
            &client,
            &format!("http://{addr}"),
            ProtocolKind::Anthropic,
            "sk-test",
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::HttpStatus { status: 401, .. }));
    }

    #[test]
    fn matches_endpoint_protocol_and_image_routes_by_path_suffix() {
        use ProtocolKind as P;
        for (endpoint, expected) in [
            ("/messages", Some(P::Anthropic)),
            ("https://a.test/v1/messages/?v=1#top", Some(P::Anthropic)),
            ("https://g.test/m:generateContent/?a=1", Some(P::Gemini)),
            ("gemini:streamGenerateContent?alt=sse", Some(P::Gemini)),
            ("https://o.test/responses/?v=1#a", Some(P::OpenAiResponses)),
            ("chat/completions?v=1", Some(P::OpenAiChat)),
            ("decisions/", Some(P::SystemOne)),
            ("/v1/my-messages", None),
            ("/v1/my-chat/completions", None),
            ("/v1/messages/count_tokens", None),
            ("https://a.test/v1/models?next=/v1/responses", None),
            ("/v1/models#:generateContent", None),
            ("https://messages", None),
        ] {
            assert_eq!(endpoint_protocol(endpoint), expected, "{endpoint}");
        }
        for (endpoint, expected) in [
            ("/v1/images/generations/", true),
            ("https://o.test/v1/images/edits?v=2#frag", true),
            ("images/generations?v=1", true),
            ("/v1/my-images/generations", false),
            ("/v1/images/edits/status", false),
            ("/v1/models?next=/v1/images/generations", false),
            ("https://images/generations", false),
        ] {
            assert_eq!(is_image_endpoint(endpoint), expected, "{endpoint}");
        }
        let catalog = parse_magpie_models_payload(br#"{"data":[
            {"id":"img","native_endpoints":["https://o.test/v1/images/generations?v=1"]},
            {"id":"chat","native_endpoints":["https://o.test/v1/chat/completions?next=/v1/images/generations"]},
            {"id":"mixed","native_endpoints":["https://o.test/v1/chat/completions?v=1","v1/responses/#top"]},
            {"id":"trap","native_endpoints":["/v1/models?next=/v1/images/generations"]}
        ]}"#).unwrap();
        assert_eq!(catalog.image_models.len(), 1);
        assert_eq!(catalog.image_models[0].id, "img");
        assert_eq!(catalog.models.len(), 3);
        assert_eq!(catalog.models[0].protocol, Some(P::OpenAiChat));
        assert_eq!(catalog.models[1].protocol, None);
        assert_eq!(catalog.models[2].protocol, None);
    }

    #[test]
    fn parses_native_gemini_models() {
        let models = parse_models_payload(br#"{"models":[
            {"name":"models/gemini-3-pro","displayName":"Gemini 3 Pro","inputTokenLimit":1048576,"outputTokenLimit":65536,"supportedGenerationMethods":["generateContent"]},
            {"name":"models/embedding-001","displayName":"Embedding","supportedGenerationMethods":["embedContent"]}
        ]}"#).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gemini-3-pro");
        assert_eq!(models[0].display_name, "Gemini 3 Pro");
        assert_eq!(models[0].context_window, Some(1_048_576));
        assert_eq!(models[0].max_output_tokens, Some(65_536));
    }

    #[test]
    fn parses_magpie_models_envelope_filters_media_and_prefers_magpie_label() {
        let payload = br#"{"models":[
            {"id":"flux-pro","kind":"image","magpie_label":"Flux"},
            {"id":"veo-3","kind":"VIDEO"},
            {"id":"m-chat","kind":"chat","magpie_label":"Magpie Label","displayName":"Fallback","maxOutputTokens":8192,"nativeEndpoints":["/v1/messages"]},
            {"id":"m-camel","displayName":"Camel Name","maxOutputTokens":4096}
        ]}"#;
        let models = parse_models_payload(payload).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "m-camel");
        assert_eq!(models[0].display_name, "Camel Name");
        assert_eq!(models[0].max_output_tokens, Some(4096));
        assert_eq!(models[1].id, "m-chat");
        assert_eq!(models[1].display_name, "Magpie Label");
        assert_eq!(models[1].max_output_tokens, Some(8192));
        assert_eq!(models[1].protocol, Some(ProtocolKind::Anthropic));
    }

    #[test]
    fn parses_openrouter_and_magpie_decision_models_and_appends_openrouter_filter() {
        let openrouter_payload = br#"{"data":[
            {
                "id":"perplexity/pplx-decider-flash-v1.3:free",
                "name":"Perplexity: Decider Flash v1.3 (free)",
                "context_length":262144,
                "architecture":{"input_modalities":["text","image"],"output_modalities":["decisions"]},
                "pricing":{"prompt":"0.00000001"}
            },
            {
                "id":"local-decider",
                "kind":"decision",
                "native_endpoints":["/v1/systemone"]
            }
        ]}"#;
        let included = parse_models_payload(openrouter_payload).unwrap();
        assert_eq!(included.len(), 2);
        let local = &included[0];
        assert_eq!(local.id, "local-decider");
        assert_eq!(local.protocol, Some(ProtocolKind::SystemOne));
        let pplx = &included[1];
        assert_eq!(pplx.id, "perplexity/pplx-decider-flash-v1.3:free");
        assert_eq!(pplx.context_window, Some(262_144));
        assert_eq!(pplx.display_name, "Perplexity: Decider Flash v1.3 (free)");
        assert!(pplx.images);
        assert_eq!(pplx.protocol, Some(ProtocolKind::SystemOne));
        let price = pplx.price.as_ref().expect("prompt-only price");
        assert!((price.input - 0.01).abs() < 1e-9);
        assert!((price.output - 0.0).abs() < 1e-9);

        let preserved =
            parse_models_payload_with_order(openrouter_payload, ModelOrder::Preserve).unwrap();
        assert_eq!(preserved.len(), 2);
        assert_eq!(preserved[0].id, "perplexity/pplx-decider-flash-v1.3:free");
        assert_eq!(preserved[0].protocol, Some(ProtocolKind::SystemOne));
        assert_eq!(preserved[1].id, "local-decider");
        assert_eq!(preserved[1].protocol, Some(ProtocolKind::SystemOne));

        let openrouter_url =
            resolve_fetch_models_url("https://openrouter.ai/api/v1", ProtocolKind::SystemOne)
                .unwrap();
        assert_eq!(
            openrouter_url.as_str(),
            "https://openrouter.ai/api/v1/models?output_modalities=decisions"
        );
    }

    #[test]
    fn parses_magpie_models_separating_image_models_and_drawers_from_chat_models() {
        let payload = r#"{
            "data": [
                {"id":"openai/gpt-5","magpie_label":"GPT-5 · OpenAI","kind":"chat"},
                {"id":"xai/grok-imagine-image","magpie_label":"Grok Imagine · Grok","kind":"image"},
                {"id":"google/imagen-4","display_name":"Imagen 4","output_modalities":["image"]},
                {"id":"custom/drawer-endpoint","native_endpoints":["/v1/images/generations"]},
                {"id":"veo-3","kind":"video"}
            ],
            "drawers": [
                {"id":"xai/grok-imagine-image","magpie_label":"Duplicate Ignored"},
                {"id":"openai/gpt-image-1","magpie_label":"GPT Image 1 · OpenAI"}
            ]
        }"#
        .as_bytes();
        let catalog = parse_magpie_models_payload(payload).unwrap();
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].id, "openai/gpt-5");
        let images: Vec<(&str, &str)> = catalog
            .image_models
            .iter()
            .map(|m| (m.id.as_str(), m.display_name.as_str()))
            .collect();
        assert_eq!(
            images,
            vec![
                ("xai/grok-imagine-image", "Grok Imagine · Grok"),
                ("google/imagen-4", "Imagen 4"),
                ("custom/drawer-endpoint", "custom/drawer-endpoint"),
                ("openai/gpt-image-1", "GPT Image 1 · OpenAI"),
            ]
        );
        // Standard custom-provider parser continues to filter out image models.
        let standard = parse_models_payload(payload).unwrap();
        assert_eq!(
            standard.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["custom/drawer-endpoint", "google/imagen-4", "openai/gpt-5"]
        );
    }

    #[tokio::test]
    async fn falls_back_from_v1_models_to_unversioned_models_on_404() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0_u8; 4096];
                let read = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..read]).into_owned();
                let target = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_owned();
                paths.push(target.clone());
                let (status, body) = if target == "/v1/models" {
                    ("404 Not Found", r#"{"error":"not found"}"#)
                } else {
                    ("200 OK", r#"{"data":[{"id":"fallback-model"}]}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
            paths
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let models = fetch_models(
            &client,
            &format!("http://{addr}"),
            ProtocolKind::OpenAiChat,
            "sk-test",
        )
        .await
        .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "fallback-model");
        assert_eq!(server.await.unwrap(), vec!["/v1/models", "/models"]);
    }

    #[tokio::test]
    async fn paginates_anthropic_after_id_and_rejects_repeated_cursor() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ant_server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for page in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0_u8; 4096];
                let read = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..read]).into_owned();
                let target = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_owned();
                paths.push(target);
                let body = if page == 0 {
                    r#"{"data":[{"id":"claude-b"}],"has_more":true,"last_id":"cursor-1"}"#
                } else {
                    r#"{"data":[{"id":"claude-a"}],"has_more":false,"last_id":"cursor-2"}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
            paths
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let ant_models = fetch_models(
            &client,
            &format!("http://{addr}"),
            ProtocolKind::Anthropic,
            "sk-ant",
        )
        .await
        .unwrap();
        assert_eq!(
            ant_models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["claude-a", "claude-b"]
        );
        let ant_paths = ant_server.await.unwrap();
        assert_eq!(ant_paths[0], "/v1/models");
        assert!(
            ant_paths[1].contains("after_id=cursor-1"),
            "expected after_id cursor in {}",
            ant_paths[1]
        );

        // Repeated cursor must error instead of looping forever.
        let loop_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let loop_addr = loop_listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = loop_listener.accept().await.unwrap();
                let mut buf = [0_u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                let body = r#"{"data":[{"id":"m1"}],"has_more":true,"last_id":"same-cursor"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let loop_err = fetch_models(
            &client,
            &format!("http://{loop_addr}"),
            ProtocolKind::Anthropic,
            "sk-ant",
        )
        .await
        .unwrap_err();
        assert!(
            loop_err.to_string().contains("pagination cursor"),
            "expected repeated cursor error, got {loop_err}"
        );
    }

    #[tokio::test]
    async fn paginates_gemini_page_token() {
        let g_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let g_addr = g_listener.local_addr().unwrap();
        let gem_server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for page in 0..2 {
                let (mut socket, _) = g_listener.accept().await.unwrap();
                let mut buf = [0_u8; 4096];
                let read = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..read]).into_owned();
                let target = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or_default()
                    .to_owned();
                paths.push(target);
                let body = if page == 0 {
                    r#"{"models":[{"name":"models/gemini-2.5-pro","supportedGenerationMethods":["generateContent"]}],"nextPageToken":"tok-2"}"#
                } else {
                    r#"{"models":[{"name":"models/gemini-2.5-flash","supportedGenerationMethods":["generateContent"]}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
            paths
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let gem_models = fetch_models(
            &client,
            &format!("http://{g_addr}"),
            ProtocolKind::Gemini,
            "sk-gem",
        )
        .await
        .unwrap();
        assert_eq!(
            gem_models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["gemini-2.5-flash", "gemini-2.5-pro"]
        );
        let gem_paths = gem_server.await.unwrap();
        assert!(
            gem_paths[0].contains("pageSize=1000"),
            "expected pageSize in {}",
            gem_paths[0]
        );
        assert!(
            gem_paths[1].contains("pageToken=tok-2"),
            "expected pageToken in {}",
            gem_paths[1]
        );
    }
}
