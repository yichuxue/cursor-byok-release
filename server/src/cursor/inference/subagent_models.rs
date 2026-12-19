//! Resolves Task model selections to configured BYOK model identities.

use std::collections::HashSet;

use crate::{cursor::protocol::proto::inference as pb, model::ModelSummary, Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByokModel {
    pub hash: String,
    pub model_id: String,
    pub display_name: String,
    pub advertised_slug: String,
    pub supports_agent: bool,
}

pub(crate) fn models_from_summaries(models: &[ModelSummary]) -> Vec<ByokModel> {
    models
        .iter()
        .map(|model| ByokModel {
            hash: model.model_hash.clone(),
            model_id: model.model_id.clone(),
            display_name: model.display_name.clone(),
            advertised_slug: String::new(),
            supports_agent: model.provider_type.supports_agent(),
        })
        .collect()
}

pub(crate) fn assign_slugs(models: &mut [ByokModel], reserved: &HashSet<String>) {
    models.sort_by(|left, right| left.hash.cmp(&right.hash));
    let mut used = reserved.clone();
    used.extend(["auto".into(), "default".into()]);
    used.extend(models.iter().map(|model| model.hash.clone()));
    for model in models {
        let base = slug_base(model);
        model.advertised_slug = unique_slug(&base, &model.hash, &mut used);
        used.insert(model.advertised_slug.clone());
    }
}

fn unique_slug(base: &str, hash: &str, used: &mut HashSet<String>) -> String {
    if !used.contains(base) {
        return base.to_owned();
    }
    let short = hash6_slug(base, hash);
    if !used.contains(&short) {
        return short;
    }
    hash.to_owned()
}

/// Collision form emitted by `unique_slug` when `base` is already reserved.
pub(crate) fn hash6_slug(base: &str, hash: &str) -> String {
    format!("{base}-{}", &hash[..hash.len().min(6)])
}

pub(crate) fn slug_base(model: &ByokModel) -> String {
    let base = kebab_display(&model.display_name);
    if base.is_empty() {
        model.hash.clone()
    } else {
        base
    }
}

/// Readable kebab-case slug for Task `model=` arguments.
pub(crate) fn kebab_display(display_name: &str) -> String {
    let source = if has_tt_switch_suffix(display_name) {
        display_name
    } else {
        strip_trailing_parens(display_name)
    };
    kebab_raw(source)
}

fn has_tt_switch_suffix(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("tt switch") || lower.contains("tt-switch")
}

fn strip_trailing_parens(name: &str) -> &str {
    let name = name.trim_end();
    match name.strip_suffix(')').and_then(|rest| rest.rfind('(')) {
        Some(start) => name[..start].trim_end(),
        None => name,
    }
}

fn kebab_raw(value: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in value.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' {
            out.push(if ch == '.' {
                ch
            } else {
                ch.to_ascii_lowercase()
            });
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

pub(crate) fn display_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

pub(crate) fn without_suffix(name: &str) -> &str {
    strip_trailing_parens(name)
}

pub(crate) fn legacy_aliases(model: &ByokModel) -> Vec<String> {
    let mut aliases = vec![
        model.hash.clone(),
        model.model_id.clone(),
        model.display_name.clone(),
        model.display_name.to_ascii_lowercase(),
        display_key(&model.display_name),
    ];
    let suffix_key = display_key(without_suffix(&model.display_name));
    if !suffix_key.is_empty() {
        aliases.push(suffix_key.clone());
        aliases.push(kebab_display(without_suffix(&model.display_name)));
    }
    aliases.sort();
    aliases.dedup();
    aliases.retain(|alias| alias != &model.advertised_slug);
    aliases
}

pub(crate) fn summary_policies(
    models: &[ModelSummary],
    reserved: &HashSet<String>,
) -> Vec<pb::RunInferenceSubagentModelPolicy> {
    let mut byok = models_from_summaries(models);
    assign_slugs(&mut byok, reserved);
    let mut policies = Vec::new();
    for model in byok.iter().filter(|model| model.supports_agent) {
        let aliases = legacy_aliases(model)
            .into_iter()
            .filter(|alias| {
                resolve_for_client(&byok, alias, reserved).is_ok_and(|resolved| {
                    resolved.is_some_and(|resolved| resolved.hash == model.hash)
                })
            })
            .collect();
        policies.push(policy_entry(&model.advertised_slug, true, aliases));
        if model.advertised_slug != model.hash {
            policies.push(policy_entry(&model.hash, false, Vec::new()));
        }
    }
    policies
}

fn policy_entry(
    slug: &str,
    advertised: bool,
    legacy_aliases: Vec<String>,
) -> pb::RunInferenceSubagentModelPolicy {
    pb::RunInferenceSubagentModelPolicy {
        slug: slug.into(),
        advertised,
        valid: true,
        blocked: false,
        requires_max_mode: false,
        representative_cost_dollars: 0.0,
        legacy_aliases,
        turned_off_by_user: false,
    }
}

pub(crate) fn resolve_for_client<'model>(
    models: &'model [ByokModel],
    requested: &str,
    reserved: &HashSet<String>,
) -> Result<Option<&'model ByokModel>> {
    if let Some(model) = models
        .iter()
        .find(|model| model.hash == requested)
        .or_else(|| {
            models.iter().find(|model| {
                !model.advertised_slug.is_empty() && model.advertised_slug == requested
            })
        })
    {
        return Ok(Some(model));
    }
    if matches!(requested, "auto" | "default") || reserved.contains(requested) {
        return Ok(None);
    }
    let hash = resolve(models, requested)?;
    Ok(models.iter().find(|model| model.hash == hash))
}

pub(crate) fn resolve<'a>(models: &'a [ByokModel], requested: &'a str) -> Result<&'a str> {
    if let Some(model) = models.iter().find(|model| model.hash == requested) {
        return Ok(&model.hash);
    }
    let key = display_key(requested);
    if requested.contains('(') {
        let exact_display = models
            .iter()
            .filter(|model| display_key(&model.display_name) == key)
            .collect::<Vec<_>>();
        if exact_display.len() == 1 {
            return Ok(&exact_display[0].hash);
        }
    }
    let suffix_key = (requested.contains(' ') || requested.contains('('))
        .then(|| display_key(without_suffix(requested)));
    let mut hashes = std::collections::HashSet::new();
    for model in models {
        if !model.advertised_slug.is_empty() && model.advertised_slug == requested {
            hashes.insert(model.hash.as_str());
        }
        if requested == hash6_slug(&slug_base(model), &model.hash) {
            hashes.insert(model.hash.as_str());
        }
        if model.model_id == requested {
            hashes.insert(model.hash.as_str());
        }
        if display_key(&model.display_name) == key {
            hashes.insert(model.hash.as_str());
        }
        if let Some(suffix_key) = &suffix_key {
            if display_key(without_suffix(&model.display_name)) == *suffix_key {
                hashes.insert(model.hash.as_str());
            }
        }
    }
    match hashes.len() {
        0 => Ok(requested),
        1 => Ok(hashes.into_iter().next().expect("single match")),
        _ => {
            let mut ambiguous = hashes.into_iter().map(str::to_owned).collect::<Vec<_>>();
            ambiguous.sort();
            Err(Error::Protocol(format!(
                "Task model {requested:?} is ambiguous; use a configured model hash: {}",
                ambiguous.join(", ")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(hash: &str, model_id: &str, display_name: &str) -> ByokModel {
        ByokModel {
            hash: hash.into(),
            model_id: model_id.into(),
            display_name: display_name.into(),
            advertised_slug: String::new(),
            supports_agent: true,
        }
    }

    fn chat_summary(hash: &str, display_name: &str) -> ModelSummary {
        ModelSummary {
            model_hash: hash.into(),
            model_id: format!("upstream-{hash}"),
            display_name: display_name.into(),
            model_type: crate::model::ModelType::OpenAi,
            provider_type: crate::model::ProviderType::OpenAiChat,
            context_window_tokens: None,
            is_default: false,
        }
    }

    #[test]
    fn shared_name_and_hash_prefix_advertise_the_fallback_hash_once() {
        let mut summaries =
            ["byok-alpha", "byok-amber", "byok-ash"].map(|hash| chat_summary(hash, "Fixture"));
        let reserved = HashSet::new();
        let policies = summary_policies(&summaries, &reserved);
        assert_eq!(
            policies
                .iter()
                .map(|policy| (policy.slug.as_str(), policy.advertised))
                .collect::<Vec<_>>(),
            [
                ("fixture", true),
                ("byok-alpha", false),
                ("fixture-byok-a", true),
                ("byok-amber", false),
                ("byok-ash", true),
            ]
        );
        assert_eq!(policies[4].legacy_aliases, ["upstream-byok-ash"]);
        summaries.reverse();
        assert_eq!(policies, summary_policies(&summaries, &reserved));
    }

    #[test]
    fn display_name_and_short_slug_cannot_claim_another_models_id() {
        let summaries = [
            chat_summary("byok-alpha", "byok-beta"),
            chat_summary("byok-beta", "Beta"),
            chat_summary("byok-beta-byok-a", "Variant"),
        ];
        let policies = summary_policies(&summaries, &HashSet::new());
        assert_eq!(policies[0].slug, "byok-alpha");
        assert!(policies[0].advertised);
        assert_eq!(policies[0].legacy_aliases, ["upstream-byok-alpha"]);
        for model in &summaries {
            assert_eq!(
                policies
                    .iter()
                    .filter(|policy| policy.slug == model.model_hash)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn gemini_stays_in_identity_resolution_without_agent_policies() {
        let summaries = [
            ModelSummary {
                model_hash: "gemini-hash".into(),
                model_id: "gemini-text".into(),
                display_name: "Shared Model".into(),
                model_type: crate::model::ModelType::Gemini,
                provider_type: crate::model::ProviderType::Gemini,
                context_window_tokens: None,
                is_default: false,
            },
            ModelSummary {
                model_hash: "chat-hash".into(),
                model_id: "chat-model".into(),
                display_name: "Shared Model".into(),
                model_type: crate::model::ModelType::OpenAi,
                provider_type: crate::model::ProviderType::OpenAiChat,
                context_window_tokens: None,
                is_default: false,
            },
        ];
        let policies = summary_policies(&summaries, &HashSet::new());
        assert_eq!(policies.len(), 2);
        assert!(policies.iter().any(|policy| policy.slug == "chat-hash"));
        assert!(!policies.iter().any(|policy| policy.slug == "gemini-hash"));
        assert!(policies.iter().all(|policy| !policy
            .legacy_aliases
            .iter()
            .any(|alias| alias == "Shared Model")));
        let identities = models_from_summaries(&summaries);
        assert_eq!(resolve(&identities, "gemini-text").unwrap(), "gemini-hash");
        assert!(resolve(&identities, "Shared Model").is_err());
    }

    #[test]
    fn client_selection_preserves_official_ids_before_local_aliases() {
        let mut models = [model("local-hash", "official-id", "Official Name")];
        let reserved = HashSet::from([
            "official-id".to_owned(),
            "Official Name".to_owned(),
            "official-name-local-".to_owned(),
        ]);
        assign_slugs(&mut models, &reserved);
        for selected in &reserved {
            assert!(resolve_for_client(&models, selected, &reserved)
                .unwrap()
                .is_none());
        }
        for selected in ["local-hash", models[0].advertised_slug.as_str()] {
            assert_eq!(
                resolve_for_client(&models, selected, &reserved)
                    .unwrap()
                    .unwrap()
                    .hash,
                "local-hash"
            );
        }
    }

    #[test]
    fn client_control_names_remain_distinct_from_assigned_local_slugs() {
        let summaries = [
            ModelSummary {
                model_hash: "auto-local-hash".into(),
                model_id: "auto".into(),
                display_name: "Auto".into(),
                model_type: crate::model::ModelType::OpenAi,
                provider_type: crate::model::ProviderType::OpenAiChat,
                context_window_tokens: None,
                is_default: false,
            },
            ModelSummary {
                model_hash: "default-local-hash".into(),
                model_id: "default".into(),
                display_name: "Default".into(),
                model_type: crate::model::ModelType::OpenAi,
                provider_type: crate::model::ProviderType::OpenAiChat,
                context_window_tokens: None,
                is_default: false,
            },
        ];
        let reserved = HashSet::new();
        let mut models = models_from_summaries(&summaries);
        assign_slugs(&mut models, &reserved);
        for control in ["auto", "default"] {
            assert!(resolve_for_client(&models, control, &reserved)
                .unwrap()
                .is_none());
        }
        for model in &models {
            assert!(!matches!(
                model.advertised_slug.as_str(),
                "auto" | "default"
            ));
            for selected in [&model.hash, &model.advertised_slug] {
                assert_eq!(
                    resolve_for_client(&models, selected, &reserved)
                        .unwrap()
                        .unwrap()
                        .hash,
                    model.hash
                );
            }
        }
        for policy in summary_policies(&summaries, &reserved) {
            assert!(!matches!(policy.slug.as_str(), "auto" | "default"));
            assert!(policy
                .legacy_aliases
                .iter()
                .all(|alias| !matches!(alias.as_str(), "auto" | "default")));
        }
    }

    #[test]
    fn assigned_slugs_never_claim_another_local_hash() {
        let mut models = [
            model("a-hash", "model-a", "b-hash"),
            model("b-hash", "model-b", "Bee"),
            model("b-hash-a-has", "model-c", "See"),
        ];
        let reserved = HashSet::new();
        assign_slugs(&mut models, &reserved);
        for advertised in &models {
            for selected in [&advertised.hash, &advertised.advertised_slug] {
                assert_eq!(
                    resolve_for_client(&models, selected, &reserved)
                        .unwrap()
                        .unwrap()
                        .hash,
                    advertised.hash
                );
            }
        }
    }

    #[test]
    fn client_selection_rejects_ambiguous_aliases_and_preserves_hash_ownership() {
        let mut models = [
            model("local-a", "model-a", "Shared Name"),
            model("local-b", "model-b", "Shared Name"),
        ];
        let reserved = HashSet::from(["local-a".to_owned()]);
        assign_slugs(&mut models, &reserved);
        assert!(resolve_for_client(&models, "Shared Name", &reserved).is_err());
        assert_eq!(
            resolve_for_client(&models, "local-a", &reserved)
                .unwrap()
                .unwrap()
                .hash,
            "local-a"
        );
        assert!(resolve_for_client(&models, "unknown", &reserved)
            .unwrap()
            .is_none());
    }

    #[test]
    fn kebab_strips_parens_and_appends_tt_switch() {
        assert_eq!(
            kebab_display("Claude 5.5 Sonnet (TT Switch)"),
            "claude-5.5-sonnet-tt-switch"
        );
        assert_eq!(
            kebab_display("GPT 5.6 Sol Medium (TT Switch)"),
            "gpt-5.6-sol-medium-tt-switch"
        );
    }

    #[test]
    fn assign_slugs_avoids_reserved_collision() {
        let mut models = [model(
            "0b9f3dcf3d1bcef5",
            "ttsw-claude",
            "Claude 5.5 Sonnet (TT Switch)",
        )];
        let reserved = HashSet::from(["claude-5.5-sonnet-tt-switch".to_owned()]);
        assign_slugs(&mut models, &reserved);
        assert_ne!(models[0].advertised_slug, "claude-5.5-sonnet-tt-switch");
        assert!(models[0].advertised_slug.contains("0b9f3"));
    }

    #[test]
    fn hashes_take_precedence_over_other_models_aliases() {
        let models = [
            model("hash-a", "hash-b", "Model A"),
            model("hash-b", "other-id", "Model B"),
        ];
        assert_eq!(resolve(&models, "hash-b").unwrap(), "hash-b");
    }

    #[test]
    fn duplicate_ids_or_display_names_require_a_hash() {
        for (models, requested) in [
            (
                [
                    model("a", "gpt-x", "Model A"),
                    model("b", "gpt-x", "Model B"),
                ],
                "gpt-x",
            ),
            (
                [
                    model("a", "id-a", "My Model"),
                    model("b", "id-b", "my-model"),
                ],
                "my-model",
            ),
        ] {
            let error = resolve(&models, requested).unwrap_err().to_string();
            assert!(error.contains("ambiguous"));
            assert!(error.contains("a, b"));
            assert_eq!(resolve(&models, "b").unwrap(), "b");
        }
    }

    #[test]
    fn full_display_names_take_precedence_over_suffix_aliases() {
        let models = [
            model("a", "id-a", "My Model (Provider A)"),
            model("b", "id-b", "My Model (Provider B)"),
        ];
        assert_eq!(resolve(&models, "MY-MODEL (PROVIDER B)").unwrap(), "b");
    }

    #[test]
    fn kebab_slug_resolves_to_hash() {
        let mut models = [model(
            "0b9f3dcf3d1bcef5",
            "ttsw-claude",
            "Claude 5.5 Sonnet (TT Switch)",
        )];
        assign_slugs(&mut models, &HashSet::new());
        assert_eq!(
            resolve(&models, &models[0].advertised_slug).unwrap(),
            "0b9f3dcf3d1bcef5"
        );
    }

    #[test]
    fn hash6_collision_slug_resolves_when_advertised_is_clean() {
        let mut models = [model(
            "8c1030decdf858d7",
            "ttsw-codex-deepseek-v4.1-flash",
            "Deepseek V4.1 Flash (TT Switch)",
        )];
        assign_slugs(&mut models, &HashSet::new());
        assert_eq!(models[0].advertised_slug, "deepseek-v4.1-flash-tt-switch");
        assert_eq!(
            resolve(&models, "deepseek-v4.1-flash-tt-switch-8c1030").unwrap(),
            "8c1030decdf858d7"
        );
    }

    #[test]
    fn hash6_collision_slug_resolves_when_base_is_reserved() {
        let mut models = [model(
            "8c1030decdf858d7",
            "ttsw-codex-deepseek-v4.1-flash",
            "Deepseek V4.1 Flash (TT Switch)",
        )];
        let reserved = HashSet::from(["deepseek-v4.1-flash-tt-switch".to_owned()]);
        assign_slugs(&mut models, &reserved);
        assert_eq!(
            models[0].advertised_slug,
            "deepseek-v4.1-flash-tt-switch-8c1030"
        );
        assert_eq!(
            resolve(&models, "deepseek-v4.1-flash-tt-switch-8c1030").unwrap(),
            "8c1030decdf858d7"
        );
    }

    #[test]
    fn bare_kebab_does_not_match_tt_switch_display_via_suffix() {
        let models = [model(
            "4c3368f26587305a",
            "gpt-sol",
            "GPT 5.6 Sol Medium (TT Switch)",
        )];
        assert_eq!(
            resolve(&models, "gpt-5.6-sol-medium").unwrap(),
            "gpt-5.6-sol-medium"
        );
    }

    #[test]
    fn display_name_without_suffix_resolves_when_unique() {
        let models = [model(
            "0b9f3dcf3d1bcef5",
            "ttsw-claude",
            "Claude 5.5 Sonnet (TT Switch)",
        )];
        assert_eq!(
            resolve(&models, "Claude 5.5 Sonnet").unwrap(),
            "0b9f3dcf3d1bcef5"
        );
    }
}
