//! Folds a plugin model into the model-identity labels Cursor's client accepts.
//!
//! Everything here is derived from stable model configuration (display name,
//! plugin model id, provider type), never from a request, so the values stay
//! identical across turns and the client's prompt prefix keeps its cache.

/// The plugin model a run is pinned to, as the run itself needs it.
#[derive(Debug)]
pub(super) struct LocalModel {
    pub display_name: String,
    /// The id the plugin gave the model, which often carries the family
    /// (`gemini-3-pro`, `glm-5.3`, `claude-sonnet-4.5`).
    pub model_id: String,
    /// The provider declaration's `providerType`, which plugins mostly set to
    /// their own brand (`magpie` / `plugin`).
    pub provider_type: String,
}

/// One vendor family and the words that identify it, split by how far each
/// source can be trusted.
struct Family {
    vendor: &'static str,
    /// Whole words accepted from `providerType`. That field is a product
    /// identity (`magpie`, `plugin`, `z.ai`), so it only counts when it *is* a
    /// vendor name, matched as one token or after removing separators.
    providers: &'static [&'static str],
    /// Substrings accepted from the model id and the display name, where a
    /// family legitimately appears inside a longer name (`claude-sonnet-4.5`,
    /// `Gemini 3 Pro`).
    names: &'static [&'static str],
}

/// Ordered most-specific first, which only breaks ties inside one source: a
/// name that mentions two families resolves to the earlier entry.
const FAMILIES: [Family; 4] = [
    Family {
        vendor: "anthropic",
        providers: &["anthropic", "claude"],
        names: &["anthropic", "claude", "sonnet", "opus", "haiku"],
    },
    Family {
        vendor: "google",
        providers: &["google", "gemini"],
        names: &["google", "gemini", "gemma"],
    },
    Family {
        vendor: "xai",
        providers: &["xai", "grok"],
        names: &["grok"],
    },
    Family {
        vendor: "zai",
        providers: &["zai", "zhipu", "glm"],
        names: &["zhipu", "glm"],
    },
];

fn provider_declares(provider_type: &str, candidates: &[&str]) -> bool {
    let words: Vec<&str> = provider_type
        .split(['-', '_', '.', '/'])
        .filter(|word| !word.is_empty())
        .collect();
    // `z.ai` and `zai` name the same vendor; only a separator differs.
    let squashed = words.concat();
    candidates
        .iter()
        .any(|word| words.contains(word) || squashed == *word)
}

/// The family an explicit model name mentions, if any.
///
/// The model id and the display name legitimately embed a family inside a
/// longer name (`claude-sonnet-4.5`, `Gemini 3 Pro`), so this is a substring
/// match on purpose. An explicit `OpenAI` name (`gpt-5-codex`, `o3`) identifies
/// its family just as directly.
fn named_family(text: &str) -> Option<&'static str> {
    if composer_family(text) {
        return Some("openai"); // Generic tool shape, not Cursor's DSV3 harness.
    }
    FAMILIES
        .iter()
        .find(|family| family.names.iter().any(|word| text.contains(word)))
        .map(|family| family.vendor)
        .or(has_openai_name(text).then_some("openai"))
}

fn composer_family(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| matches!(word, "composer" | "matterhorn" | "vega"))
}

/// Discard conflicting display names before deriving any prompt or generation bits.
/// An opaque id still uses the display name, and a matching family can fill a missing version.
fn identity_names(model: Option<&LocalModel>) -> (String, String) {
    let Some(model) = model else {
        return (String::new(), String::new());
    };
    let id = model.model_id.to_ascii_lowercase();
    let name = model.display_name.to_ascii_lowercase();
    let compatible = named_family(&id).is_none_or(|vendor| {
        named_family(&name) == Some(vendor)
            && composer_family(&id) == composer_family(&name)
            && [
                "opus", "sonnet", "haiku", "gemini", "gemma", "gpt", "o1", "o3", "o4",
            ]
            .iter()
            .all(|family| !contains_tokens(&id, &[family]) || contains_tokens(&name, &[family]))
    });
    (id, if compatible { name } else { String::new() })
}

/// The family a `providerType` literally names, if any.
fn provider_family(provider_type: &str) -> Option<&'static str> {
    FAMILIES
        .iter()
        .find(|family| provider_declares(provider_type, family.providers))
        .map(|family| family.vendor)
        .or_else(|| provider_declares(provider_type, &["openai"]).then_some("openai"))
}

/// The `vendor` label the client's allowlist accepts for this model.
///
/// Sources are consulted in order of how directly they identify the model:
/// the plugin model id, then the display name, and only then the provider
/// declaration. A provider is a gateway and can serve any model behind any
/// brand, so `providerType = "anthropic"` must not relabel a `gemini-3-pro`
/// or a `gpt-5-codex` request; the id is what the plugin routes on.
///
/// Everything the allowlist does not recognise — `DeepSeek`, `Qwen`, `Kimi`,
/// `Mistral`, a numeric id — folds to `openai` rather than `unknown`: both pass
/// the allowlist, but `unknown` selects a tool set for no family in particular,
/// while `openai` names the generic `StrReplace` + `Write` shape those models
/// are served with.
///
/// Wire-protocol words are deliberately not family words: `messages`, `chat`
/// and `responses` say how a model is called, not who trained it. Many
/// gateways serve non-Claude models over an Anthropic-compatible
/// `POST /v1/messages`, so matching `messages` would relabel them `anthropic`
/// and hand them Anthropic's tool shape (MCP tuple schemas, computer-use gate,
/// semantic-search parameters).
fn prompt_vendor(model: Option<&LocalModel>, id: &str, name: &str) -> &'static str {
    named_family(id)
        .or_else(|| named_family(name))
        .or_else(|| provider_family(&model?.provider_type.to_ascii_lowercase()))
        .unwrap_or("openai")
}

fn has_openai_name(text: &str) -> bool {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .any(|token| {
            token == "openai"
                || token == "codex"
                || token == "chatgpt"
                || token.starts_with("gpt")
                || matches!(token, "o1" | "o3" | "o4")
        })
}

/// The `self_summary_flavor` label the client's allowlist accepts for this
/// model (`KNOWN_SELF_SUMMARY_FLAVORS`: `generic`, `anthropic-explicit`,
/// `openai-compact`, `xai-compact`).
///
/// All four compaction handlers run entirely inside Cursor's client (including
/// `xai-compact`'s local `compaction/segment_NNN.md` persistence). Models that
/// only fell back to `vendor = "openai"` for tool-set selection (`DeepSeek`,
/// `Qwen`, `Kimi`, `Matterhorn`, unknown) stay on `generic` alongside Google
/// and Z.ai rather than taking `OpenAI`'s handoff framing.
pub(super) fn self_summary_flavor(model: Option<&LocalModel>) -> &'static str {
    let Some(model) = model else {
        return "generic";
    };
    let (id, name) = identity_names(Some(model));
    match prompt_vendor(Some(model), &id, &name) {
        "anthropic" => "anthropic-explicit",
        "xai" => "xai-compact",
        "openai"
            if provider_declares(&model.provider_type.to_ascii_lowercase(), &["openai"])
                || has_openai_name(&id)
                || has_openai_name(&name) =>
        {
            "openai-compact"
        }
        _ => "generic",
    }
}

/// The Composer/Grok product generations, as token sequences. Comparing
/// tokens (not substrings) keeps `grok-4.50` out of the `4.5` family.
const GROK_PRODUCT_VERSIONS: [&[&str]; 3] = [&["4", "5"], &["4", "6"], &["4", "7"]];

/// The `prompt_version` label the client accepts, chosen from the model family.
///
/// The client allowlist is `dsv3-1018`, `dsv3-1205`, `cursor-0226`, `latest`,
/// `gpt5-codex`, `codex-cloud`, `haiku`; any other value fails the whole run
/// with `unrecognized-model-family`. Only two of them are reachable from a
/// plugin model:
///
/// - `haiku` for Claude Haiku, because that is the family whose read tool
///   schema is `{path, line_range}`; telling the client `latest` would make it
///   advertise `{target_file, offset, limit}` instead.
/// - `cursor-0226` for Cursor's Composer / Matterhorn slug family and the Grok
///   product prompts, which the client itself maps to that version.
/// - everything else stays `latest`, the neutral family that keeps this loop's
///   own prompt and the generic `StrReplace` + `Write` tool shape.
///
/// The Composer family bits (`is_composer_matterhorn`, `use_dsv3_harness`) stay
/// off: with `vendor` not `cursor` the client keeps its unified local agent
/// config and this loop's prompt. See
/// `docs/protocol/cursor-prompt-model-metadata.md` §9.
fn prompt_version(model_id: &str, display_name: &str) -> &'static str {
    let mentions = |family: &str| {
        contains_tokens(model_id, &[family]) || contains_tokens(display_name, &[family])
    };
    if mentions("haiku") {
        return "haiku";
    }
    // Whole tokens only: `decomposer-7b` merely contains the letters of
    // `composer` and must keep this loop's own prompt.
    if composer_family(model_id) || composer_family(display_name) {
        return "cursor-0226";
    }
    // The id wins over the display name, matching `identity()`: a stale name
    // must not move the prompt family of a renamed model.
    let grok = generation(model_id, display_name, "grok");
    if let Some(grok) = grok.as_deref()
        && GROK_PRODUCT_VERSIONS
            .iter()
            .any(|version| grok.starts_with(version))
    {
        return "cursor-0226";
    }
    "latest"
}

/// The model-identity labels and family bits the client reads next to each
/// other in `RunInferencePromptModelMetadata`.
///
/// Coarse family bits decide read-tool schema wording and tool-set shape;
/// generation bits (`is_opus55`, `is_sonnet45`, `is_gemini3`, `is_gpt51`, …)
/// switch per-model prompt paragraphs. The client copies them from the wire
/// and never reverse-engineers the model name, so they have to be set here
/// from stable configuration. The Composer bits are deliberately not here:
/// they switch the client to Cursor's DSV3 harness (see §9), which would
/// replace this loop's prompt and tool names.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent proto identity bits that can be on together (opus5+opus55); an enum would drop valid combinations"
)]
pub(super) struct Identity {
    pub vendor: &'static str,
    pub prompt_version: &'static str,
    pub claude: bool,
    pub sonnet: bool,
    pub sonnet45: bool,
    pub opus45: bool,
    pub opus46: bool,
    pub opus48: bool,
    pub opus5: bool,
    pub opus55: bool,
    pub gemini3: bool,
    pub gpt5: bool,
    pub gpt51: bool,
    pub gpt52: bool,
    pub gpt56: bool,
}

/// True when `haystack` contains `needle` as consecutive alphanumeric tokens.
/// `"opus-5.5"`, `"opus-5-5"` and `"Opus 5.5"` all become `["opus", "5", "5"]`,
/// so a later generation (`opus 5.5`) does not light an earlier one (`opus 4.5`)
/// and `"gpt-5-codex"` does not light `"gpt 5.1"`.
fn contains_tokens(haystack: &str, needle: &[&str]) -> bool {
    if needle.is_empty() {
        return false;
    }
    let tokens: Vec<&str> = haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    tokens.windows(needle.len()).any(|window| window == needle)
}

/// The numeric version that directly follows `family`, as tokens.
///
/// `claude-opus-4-6` → `["4", "6"]`, `grok-4.6-fast` → `["4", "6"]`,
/// `grok-4.50` → `["4", "50"]`, `decomposer-7b` → `None`. Tokens, unlike
/// substrings, keep `grok-4.50` out of the `4.5` family.
fn version_after<'a>(text: &'a str, family: &str) -> Option<Vec<&'a str>> {
    let tokens: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let start = tokens
        .windows(2)
        .position(|pair| pair[0] == family && pair[1].bytes().all(|b| b.is_ascii_digit()))?;
    let version: Vec<&str> = tokens[start + 1..]
        .iter()
        .take_while(|token| token.chars().all(|c| c.is_ascii_digit()))
        .copied()
        .collect();
    (!version.is_empty()).then_some(version)
}

/// The generation of `family`, read from the model id first.
///
/// A display name can lag behind a renamed model (`id = claude-opus-4-6`,
/// `name = Opus 4.5`), and mixing the two sources would light both mutually
/// exclusive generations. The name only fills a version in when the id
/// carries none at all, which is the case for plugins whose id is numeric.
fn generation<'a>(id: &'a str, name: &'a str, family: &str) -> Option<Vec<&'a str>> {
    version_after(id, family).or_else(|| version_after(name, family))
}

fn generation_is(version: Option<&[&str]>, prefix: &[&str]) -> bool {
    version.is_some_and(|version| version.starts_with(prefix))
}

/// Derives every model-identity label from stable model configuration.
pub(super) fn identity(model: Option<&LocalModel>) -> Identity {
    let (id, name) = identity_names(model);
    let vendor = prompt_vendor(model, &id, &name);
    let mentions = |tokens: &[&str]| contains_tokens(&name, tokens) || contains_tokens(&id, tokens);
    let claude = vendor == "anthropic"
        && (mentions(&["claude"])
            || mentions(&["sonnet"])
            || mentions(&["opus"])
            || mentions(&["haiku"]));
    let sonnet = generation(&id, &name, "sonnet");
    let opus = generation(&id, &name, "opus");
    let gemini = generation(&id, &name, "gemini");
    let gpt = generation(&id, &name, "gpt");
    let (sonnet, opus, gemini, gpt) = (
        sonnet.as_deref(),
        opus.as_deref(),
        gemini.as_deref(),
        gpt.as_deref(),
    );
    let gpt5 = vendor == "openai" && generation_is(gpt, &["5"]);
    Identity {
        vendor,
        prompt_version: prompt_version(&id, &name),
        claude,
        sonnet: claude && mentions(&["sonnet"]),
        sonnet45: claude && generation_is(sonnet, &["4", "5"]),
        opus45: claude && generation_is(opus, &["4", "5"]),
        opus46: claude && generation_is(opus, &["4", "6"]),
        opus48: claude && generation_is(opus, &["4", "8"]),
        opus5: claude && generation_is(opus, &["5"]),
        opus55: claude && generation_is(opus, &["5", "5"]),
        gemini3: vendor == "google" && generation_is(gemini, &["3"]),
        gpt5,
        gpt51: gpt5 && generation_is(gpt, &["5", "1"]),
        gpt52: gpt5 && generation_is(gpt, &["5", "2"]),
        gpt56: gpt5 && generation_is(gpt, &["5", "6"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider_type: &str, model_id: &str, display_name: &str) -> LocalModel {
        LocalModel {
            display_name: display_name.into(),
            model_id: model_id.into(),
            provider_type: provider_type.into(),
        }
    }

    /// The client fails the whole run when `vendor` is not one it knows, so
    /// every plugin model must fold into an allowlisted label. The family is
    /// read from the provider type, the plugin's model id and the display name;
    /// anything unrecognised lands on `openai`, never `unknown`.
    #[test]
    fn recognises_model_families_from_any_of_the_three_names() {
        let cases = [
            // providerType names the vendor directly
            (
                "anthropic",
                "claude-opus-5-5",
                "Claude Opus 5.5",
                "anthropic",
            ),
            ("ANTHROPIC", "claude-opus-5-5", "Opus", "anthropic"),
            ("openai", "gpt-6-astra", "GPT-6 Astra", "openai"),
            ("google", "gemini-3-pro", "Gemini 3 Pro", "google"),
            ("xai", "grok-4.6", "Grok 4.6", "xai"),
            ("zai", "glm-5.3", "GLM-5.3", "zai"),
            ("Z.AI", "some-model", "Some Model", "zai"),
            // A provider type is only read as a whole token: a brand that
            // merely contains a family word does not name that vendor.
            ("notanthropic", "some-model", "Some Model", "openai"),
            // Protocol names are not vendor names: a gateway can forward a
            // non-Claude model over an Anthropic-compatible `/v1/messages`.
            ("messages", "some-model", "Some Model", "openai"),
            (
                "anthropic",
                "minimax-m2",
                "MiniMax M2 (Anthropic API)",
                "anthropic",
            ),
            ("magpie", "deepseek-v4.1-flash", "messages", "openai"),
            // family only in the plugin model id
            ("magpie", "gemini-3-pro", "Gemini 3 Pro", "google"),
            ("magpie", "grok-4.6-fast", "Grok 4.6", "xai"),
            ("magpie", "glm-5.3", "GLM-5.3", "zai"),
            ("magpie", "claude-sonnet-5.5", "Sonnet 5.5", "anthropic"),
            // family only in the display name
            ("plugin", "some-model", "Claude Sonnet 5.5", "anthropic"),
            ("magpie", "some-model", "Gemini 3 Pro", "google"),
            ("magpie", "some-model", "Grok 4.7", "xai"),
            ("magpie", "some-model", "Zhipu GLM-5.3", "zai"),
            // brand-only provider types and families with no branch fold to openai
            ("magpie", "deepseek-v4.1-flash", "DeepSeek V4.1", "openai"),
            ("plugin", "kimi-k3.1-pro", "Kimi K3.1 Pro", "openai"),
            ("plugin", "qwen-4-max", "Qwen 4 Max", "openai"),
            ("magpie", "matterhorn", "Matterhorn", "openai"),
            ("", "", "", "openai"),
            // The model id outranks the provider declaration: a gateway
            // branded as one vendor can serve another vendor's model.
            ("anthropic", "gemini-3-pro", "Gemini 3 Pro", "google"),
            ("anthropic", "gpt-5-codex", "GPT-5 Codex", "openai"),
            ("openai", "gemini-3-pro", "Gemini 3 Pro", "google"),
            // …and so does the display name when the id carries no family.
            ("anthropic", "some-model", "Gemini 3 Pro", "google"),
            ("xai", "some-model", "Claude Sonnet 5.5", "anthropic"),
        ];
        for (provider_type, model_id, display_name, expected) in cases {
            let local = model(provider_type, model_id, display_name);
            assert_eq!(
                identity(Some(&local)).vendor,
                expected,
                "{provider_type} / {model_id} / {display_name}"
            );
        }
    }

    /// A gateway's brand is not the model's family. When the id or display
    /// name names another vendor, every derived label must follow the model,
    /// not the provider: `vendor`, compaction flavor and generation bits are
    /// read by three different client branches.
    #[test]
    fn a_precise_model_name_outranks_the_gateway_brand() {
        let local = model("anthropic", "gemini-3-pro", "Gemini 3 Pro");
        let got = identity(Some(&local));
        assert_eq!(got.vendor, "google");
        assert_eq!(got.prompt_version, "latest");
        assert_eq!(self_summary_flavor(Some(&local)), "generic");
        assert_eq!(lit_bits(&got).as_slice(), ["gemini3"]);

        let local = model("anthropic", "gpt-5-codex", "GPT-5 Codex");
        let got = identity(Some(&local));
        assert_eq!(got.vendor, "openai");
        assert_eq!(self_summary_flavor(Some(&local)), "openai-compact");
        assert_eq!(lit_bits(&got).as_slice(), ["gpt5"]);
    }

    #[test]
    fn a_run_with_no_configured_model_uses_openai() {
        assert_eq!(identity(None).vendor, "openai");
        assert_eq!(identity(None).prompt_version, "latest");
        assert_eq!(self_summary_flavor(None), "generic");
    }

    #[test]
    fn self_summary_flavors_follow_the_client_compaction_handlers() {
        let cases = [
            // Anthropic / Claude -> anthropic-explicit (even when served via an openai-labeled gateway)
            (
                "anthropic",
                "claude-opus-4-6",
                "Claude Opus 4.6",
                "anthropic-explicit",
            ),
            (
                "magpie",
                "claude-sonnet-4.5",
                "Sonnet 4.5",
                "anthropic-explicit",
            ),
            (
                "openai",
                "claude-haiku-4.5",
                "Claude Haiku 4.5",
                "anthropic-explicit",
            ),
            // xAI / Grok -> xai-compact
            ("xai", "grok-4.5", "Grok 4.5", "xai-compact"),
            ("magpie", "grok-4.6-fast", "Grok 4.6", "xai-compact"),
            // Explicit OpenAI / GPT / o-series / Codex -> openai-compact
            ("openai", "some-model", "Some Model", "openai-compact"),
            ("magpie", "gpt-5.4", "GPT-5.4", "openai-compact"),
            ("magpie", "gpt-4o", "GPT 4o", "openai-compact"),
            ("magpie", "gpt-5-codex", "GPT-5 Codex", "openai-compact"),
            ("magpie", "o3-pro", "o3 Pro", "openai-compact"),
            ("magpie", "o4-mini-high", "o4 Mini", "openai-compact"),
            ("magpie", "o1", "OpenAI o1", "openai-compact"),
            // Non-OpenAI models that fall back to vendor=openai, plus Google / Z.ai -> generic
            ("magpie", "deepseek-v4.1-flash", "DeepSeek V4.1", "generic"),
            ("plugin", "kimi-k3.1-pro", "Kimi K3.1 Pro", "generic"),
            ("plugin", "qwen-4-max", "Qwen 4 Max", "generic"),
            ("magpie", "gemini-3-pro", "Gemini 3 Pro", "generic"),
            ("magpie", "glm-5.3", "GLM-5.3", "generic"),
            ("magpie", "matterhorn", "Matterhorn", "generic"),
            // The gateway brand does not pick the handler when the model id
            // names another vendor.
            ("anthropic", "gemini-3-pro", "Gemini 3 Pro", "generic"),
            ("anthropic", "gpt-5-codex", "GPT-5 Codex", "openai-compact"),
            // Wire protocol words and partial brand names do not trigger vendor flavors
            ("messages", "some-model", "Some Model", "generic"),
            ("responses", "some-model", "Some Model", "generic"),
            ("notopenai", "some-model", "Some Model", "generic"),
            ("", "", "", "generic"),
        ];
        for (provider_type, model_id, display_name, expected) in cases {
            let local = model(provider_type, model_id, display_name);
            assert_eq!(
                self_summary_flavor(Some(&local)),
                expected,
                "{provider_type} / {model_id} / {display_name}"
            );
        }
    }

    /// Only the two prompt families the client maps itself are derived:
    /// Haiku's read schema is its own, and Cursor's Composer/Grok slugs are
    /// `cursor-0226`. Everything else keeps this loop's neutral `latest`.
    #[test]
    fn prompt_versions_follow_the_family_the_client_maps() {
        let cases = [
            // Haiku has its own `{path, line_range}` read schema.
            ("claude-haiku-4.5", "Claude Haiku 4.5", "haiku"),
            ("anthropic", "Haiku 5.5", "haiku"),
            ("magpie", "claude-haiku-4.5", "haiku"),
            // Cursor's Composer / Matterhorn slugs and the Grok product prompts.
            ("composer-2.5", "Composer 2.5 Fast", "cursor-0226"),
            ("composer-2-6", "Composer 2.6", "cursor-0226"),
            ("vega", "Vega", "cursor-0226"),
            ("vega-fast", "Vega Fast", "cursor-0226"),
            ("matterhorn", "Matterhorn", "cursor-0226"),
            ("grok-4.5", "Grok 4.5", "cursor-0226"),
            ("grok-4.5-fast", "Grok 4.5 Fast", "cursor-0226"),
            ("grok-4.6-fast", "Grok 4.6", "cursor-0226"),
            ("grok-4.7", "Grok 4.7", "cursor-0226"),
            // Token, not substring, matching: `decomposer-7b` is not Composer
            // and `4.50` is not the `4.5` product generation.
            ("decomposer-7b", "Decomposer 7B", "latest"),
            ("grok-4.50", "Grok 4.50", "latest"),
            // No client-mapped family: this loop keeps its own prompt.
            ("claude-sonnet-4.5", "Claude Sonnet 4.5", "latest"),
            ("claude-opus-5-5", "Claude Opus 5.5", "latest"),
            ("gpt-5-codex", "GPT-5 Codex", "latest"),
            ("gemini-3-pro", "Gemini 3 Pro", "latest"),
            ("glm-5.3", "GLM-5.3", "latest"),
            ("deepseek-v4.1-flash", "DeepSeek V4.1 Flash", "latest"),
            ("qwen-4-max", "Qwen 4 Max", "latest"),
            ("", "", "latest"),
        ];
        for (model_id, display_name, expected) in cases {
            let local = model("magpie", model_id, display_name);
            assert_eq!(
                identity(Some(&local)).prompt_version,
                expected,
                "{model_id} / {display_name}"
            );
        }
    }

    /// Generation bits are copied onto the wire with no client-side name
    /// fallback, so a stable model name must light the matching pair (Opus 5.5
    /// → `opus5` + `opus55`) and must not light a neighbouring generation.
    #[test]
    fn generation_bits_follow_the_stable_model_name() {
        let cases: &[(&str, &str, &str, &str, &[&str])] = &[
            (
                "magpie",
                "claude-sonnet-4.5",
                "Sonnet 4.5",
                "anthropic",
                &["claude", "sonnet", "sonnet45"],
            ),
            (
                "plugin",
                "some-model",
                "Claude Sonnet 4.5",
                "anthropic",
                &["claude", "sonnet", "sonnet45"],
            ),
            (
                "magpie",
                "claude-sonnet-5.5",
                "Sonnet 5.5",
                "anthropic",
                &["claude", "sonnet"],
            ),
            (
                "anthropic",
                "claude-opus-4-5",
                "Opus 4.5",
                "anthropic",
                &["claude", "opus45"],
            ),
            (
                "magpie",
                "claude-opus-4.6",
                "Claude Opus 4.6",
                "anthropic",
                &["claude", "opus46"],
            ),
            (
                "magpie",
                "claude-opus-4-8",
                "Opus 4.8",
                "anthropic",
                &["claude", "opus48"],
            ),
            (
                "openai",
                "claude-opus-5-5",
                "Opus 5.5",
                "anthropic",
                &["claude", "opus5", "opus55"],
            ),
            (
                "plugin",
                "some-model",
                "Claude Opus 5.5",
                "anthropic",
                &["claude", "opus5", "opus55"],
            ),
            (
                "magpie",
                "claude-opus-5",
                "Opus 5",
                "anthropic",
                &["claude", "opus5"],
            ),
            (
                "google",
                "gemini-3-pro",
                "Gemini 3 Pro",
                "google",
                &["gemini3"],
            ),
            ("magpie", "gemini-2.5-pro", "Gemini 2.5 Pro", "google", &[]),
            ("magpie", "gpt-5-codex", "GPT-5 Codex", "openai", &["gpt5"]),
            ("magpie", "gpt-5.1", "GPT-5.1", "openai", &["gpt5", "gpt51"]),
            ("openai", "gpt-5-2", "GPT 5.2", "openai", &["gpt5", "gpt52"]),
            ("magpie", "gpt-5.6", "GPT-5.6", "openai", &["gpt5", "gpt56"]),
            ("xai", "grok-4.6", "Grok 4.6", "xai", &[]),
            (
                "magpie",
                "deepseek-v4.1-flash",
                "DeepSeek V4.1",
                "openai",
                &[],
            ),
        ];
        assert_identity_cases(cases);
    }

    /// A model id carries the generation the plugin routes on; a display name
    /// can lag behind a rename. Reading each source independently would light
    /// two mutually exclusive bits (`opus45` + `opus46`) and send both on the
    /// wire.
    #[test]
    fn generations_come_from_the_id_before_the_display_name() {
        let cases: &[(&str, &str, &str, &str, &[&str])] = &[
            (
                "magpie",
                "claude-opus-4-6",
                "Opus 4.5",
                "anthropic",
                &["claude", "opus46"],
            ),
            ("magpie", "gpt-5.2", "GPT-5.1", "openai", &["gpt5", "gpt52"]),
            // A numeric id carries no generation, so the name supplies it.
            (
                "plugin",
                "some-model",
                "Claude Opus 5.5",
                "anthropic",
                &["claude", "opus5", "opus55"],
            ),
        ];
        assert_identity_cases(cases);
    }

    /// The provider declaration is the fallback, not an override: a gateway
    /// branded as one vendor must not add another vendor's generation bits to
    /// a model whose own name is explicit.
    #[test]
    fn explicit_model_names_outrank_the_gateway_brand_for_bits() {
        let cases: &[(&str, &str, &str, &str, &[&str])] = &[
            (
                "anthropic",
                "gemini-3-pro",
                "Gemini 3 Pro",
                "google",
                &["gemini3"],
            ),
            (
                "anthropic",
                "gpt-5-codex",
                "GPT-5 Codex",
                "openai",
                &["gpt5"],
            ),
        ];
        assert_identity_cases(cases);
    }

    #[test]
    fn identity_ignores_stale_names_but_accepts_missing_versions() {
        let cases: &[(&str, &str, &str, &str, &[&str])] = &[
            (
                "gemini-3-pro",
                "Claude Haiku 4.5",
                "google",
                "latest",
                &["gemini3"],
            ),
            (
                "claude-opus-4-6",
                "Sonnet 4.5",
                "anthropic",
                "latest",
                &["claude", "opus46"],
            ),
            ("grok/grok-4.6-fast", "Fast", "xai", "cursor-0226", &[]),
            (
                "claude-opus",
                "Opus 4.6",
                "anthropic",
                "latest",
                &["claude", "opus46"],
            ),
            ("composer-2.5", "Haiku", "openai", "cursor-0226", &[]),
        ];
        for &(id, name, vendor, prompt, bits) in cases {
            let local = model("magpie", id, name);
            let got = identity(Some(&local));
            assert_eq!((got.vendor, got.prompt_version), (vendor, prompt), "{id}");
            assert_eq!(lit_bits(&got), bits, "{id}");
        }
    }

    fn assert_identity_cases(cases: &[(&str, &str, &str, &str, &[&str])]) {
        for &(provider_type, model_id, display_name, vendor, on) in cases {
            let local = model(provider_type, model_id, display_name);
            let got = identity(Some(&local));
            assert_eq!(got.vendor, vendor, "{display_name}");
            assert_eq!(
                lit_bits(&got).as_slice(),
                on,
                "{provider_type} / {model_id} / {display_name}"
            );
        }
    }

    fn lit_bits(identity: &Identity) -> Vec<&'static str> {
        [
            (identity.claude, "claude"),
            (identity.sonnet, "sonnet"),
            (identity.sonnet45, "sonnet45"),
            (identity.opus45, "opus45"),
            (identity.opus46, "opus46"),
            (identity.opus48, "opus48"),
            (identity.opus5, "opus5"),
            (identity.opus55, "opus55"),
            (identity.gemini3, "gemini3"),
            (identity.gpt5, "gpt5"),
            (identity.gpt51, "gpt51"),
            (identity.gpt52, "gpt52"),
            (identity.gpt56, "gpt56"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect()
    }
}
