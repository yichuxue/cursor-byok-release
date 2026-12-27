//! Resolves Task model selections to configured BYOK model identities while
//! guarding official Cursor slugs and control names (`auto`, `default`).

use std::collections::HashSet;

use sha2::{Digest, Sha256};

use crate::{Error, Result, model::CatalogModel, protocol::proto::inference::v1 as pb};

/// A configured BYOK model with its deterministic, collision-free Task slug.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ByokModel {
    pub(crate) hash: String,
    pub(crate) model_id: String,
    pub(crate) display_name: String,
    pub(crate) advertised_slug: String,
}

pub(crate) fn models_from_catalog(models: &[CatalogModel]) -> Vec<ByokModel> {
    models
        .iter()
        .map(|model| ByokModel {
            hash: model.id.clone(),
            model_id: model.model_id.clone(),
            display_name: model.display_name.clone(),
            advertised_slug: String::new(),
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

/// Collision form emitted by [`unique_slug`] when `base` is already reserved.
///
/// For legacy 16-char hex hashes, uses the first 6 hex chars directly; for
/// structured IDs such as `custom:<provider>/<model>`, hashes the ID with
/// SHA-256 so distinct models never share the same `"custom"` prefix.
pub(crate) fn hash6_slug(base: &str, hash: &str) -> String {
    let suffix = short_identity_hex(hash);
    format!("{base}-{suffix}")
}

pub(crate) fn short_identity_hex(hash: &str) -> String {
    if looks_like_hex_hash(hash) {
        hash[..6].to_owned()
    } else {
        let digest = Sha256::digest(hash.as_bytes());
        hex::encode(&digest[..3])
    }
}

fn looks_like_hex_hash(value: &str) -> bool {
    value.len() == 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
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
            out.push(ch);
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
        aliases.push(suffix_key);
        aliases.push(kebab_display(without_suffix(&model.display_name)));
    }
    aliases.sort();
    aliases.dedup();
    aliases.retain(|alias| alias != &model.advertised_slug);
    aliases
}

/// Builds `RunInferenceSubagentModelPolicy` entries for all configured BYOK
/// models, avoiding collisions with `reserved` official Cursor slugs.
pub(crate) fn summary_policies(
    models: &[CatalogModel],
    reserved: &HashSet<String>,
) -> Vec<pb::RunInferenceSubagentModelPolicy> {
    let mut byok = models_from_catalog(models);
    assign_slugs(&mut byok, reserved);
    let mut policies = Vec::new();
    for model in &byok {
        let aliases = legacy_aliases(model)
            .into_iter()
            .filter(|alias| {
                resolve_for_client(&byok, alias, reserved).is_ok_and(|resolved| {
                    resolved.is_some_and(|resolved| resolved.hash == model.hash)
                })
            })
            .collect();
        policies.push(policy_entry(
            &model.advertised_slug,
            PolicyVisibility::Advertised,
            aliases,
        ));
        if model.advertised_slug != model.hash {
            policies.push(policy_entry(
                &model.hash,
                PolicyVisibility::Hidden,
                Vec::new(),
            ));
        }
    }
    policies
}

#[derive(Clone, Copy)]
enum PolicyVisibility {
    Advertised,
    Hidden,
}

fn policy_entry(
    slug: &str,
    visibility: PolicyVisibility,
    legacy_aliases: Vec<String>,
) -> pb::RunInferenceSubagentModelPolicy {
    pb::RunInferenceSubagentModelPolicy {
        slug: slug.into(),
        advertised: matches!(visibility, PolicyVisibility::Advertised),
        valid: true,
        blocked: false,
        requires_max_mode: false,
        representative_cost_dollars: 0.0,
        legacy_aliases,
        turned_off_by_user: false,
    }
}

/// Resolves a client-supplied Task model selection while preserving official
/// slugs (`reserved`) and Cursor control names (`auto`, `default`).
///
/// Exact BYOK IDs (`model.hash`) and assigned `advertised_slug` win first;
/// otherwise any `reserved` official slug or control name returns `Ok(None)` so
/// BYOK aliases never hijack official Cursor models.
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

/// Resolves a Task model selection to a configured model hash.
///
/// # Errors
///
/// Returns [`Error::Protocol`] when a display name or alias matches several
/// configured models.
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
    let mut hashes = HashSet::new();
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
        if let Some(suffix_key) = &suffix_key
            && display_key(without_suffix(&model.display_name)) == *suffix_key
        {
            hashes.insert(model.hash.as_str());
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
        }
    }

    fn catalog_entry(id: &str, model_id: &str, display_name: &str) -> CatalogModel {
        CatalogModel {
            id: id.into(),
            model_id: model_id.into(),
            display_name: display_name.into(),
            description: None,
            provider_type: "openai".into(),
            max_output_tokens: None,
            images: false,
            context_window: None,
            efforts: None,
            default_context: None,
            default_effort: None,
            fast: false,
            default_fast: false,
        }
    }

    #[test]
    fn hashes_take_precedence_over_other_models_aliases() {
        let configured = [
            model("hash-a", "hash-b", "Model A"),
            model("hash-b", "other-id", "Model B"),
        ];
        assert_eq!(resolve(&configured, "hash-b").unwrap(), "hash-b");
    }

    #[test]
    fn a_display_name_without_its_suffix_still_resolves() {
        let configured = [model("hash-a", "model-a", "Model A (Thinking)")];
        assert_eq!(resolve(&configured, "Model A").unwrap(), "hash-a");
    }

    #[test]
    fn an_unknown_selection_passes_through() {
        let configured = [model("hash-a", "model-a", "Model A")];
        assert_eq!(resolve(&configured, "default").unwrap(), "default");
    }

    #[test]
    fn client_selection_preserves_official_ids_and_control_names() {
        let mut models = [
            model("custom:p1/official-id", "official-id", "Official Name"),
            model("custom:p1/auto", "auto", "Auto"),
            model("custom:p1/default", "default", "Default"),
        ];
        let reserved = HashSet::from(["official-id".to_owned(), "official-name".to_owned()]);
        assign_slugs(&mut models, &reserved);

        for protected in ["official-id", "official-name", "auto", "default"] {
            assert!(
                resolve_for_client(&models, protected, &reserved)
                    .unwrap()
                    .is_none(),
                "{protected} must stay reserved"
            );
        }
        for entry in &models {
            assert!(!reserved.contains(&entry.advertised_slug));
            assert!(!matches!(
                entry.advertised_slug.as_str(),
                "auto" | "default"
            ));
            assert_eq!(
                resolve_for_client(&models, &entry.advertised_slug, &reserved)
                    .unwrap()
                    .unwrap()
                    .hash,
                entry.hash
            );
            assert_eq!(
                resolve_for_client(&models, &entry.hash, &reserved)
                    .unwrap()
                    .unwrap()
                    .hash,
                entry.hash
            );
        }
    }

    #[test]
    fn custom_prefixed_ids_get_distinct_collision_suffixes() {
        let entries = [
            catalog_entry("custom:prov-a/gpt-5", "gpt-5", "GPT-5"),
            catalog_entry("custom:prov-b/gpt-5", "gpt-5", "GPT-5"),
        ];
        let reserved = HashSet::from(["gpt-5".to_owned()]);
        let policies = summary_policies(&entries, &reserved);
        let advertised: Vec<&str> = policies
            .iter()
            .filter(|policy| policy.advertised)
            .map(|policy| policy.slug.as_str())
            .collect();
        assert_eq!(advertised.len(), 2);
        assert_ne!(advertised[0], advertised[1]);
        assert!(!advertised.contains(&"gpt-5"));
        assert!(advertised.iter().all(|slug| slug.starts_with("gpt-5-")));
        assert!(
            advertised.iter().all(|slug| !slug.ends_with("-custom")),
            "collision suffix must hash custom: ids instead of truncating the prefix"
        );
    }

    #[test]
    fn ambiguous_display_names_error_instead_of_guessing() {
        let models = [
            model("custom:a/m", "shared", "Shared Model"),
            model("custom:b/m", "shared", "Shared Model"),
        ];
        let err = resolve(&models, "Shared Model").unwrap_err().to_string();
        assert!(err.contains("ambiguous"), "{err}");
    }

    #[test]
    fn kebab_strips_parens_but_preserves_tt_switch() {
        assert_eq!(
            kebab_display("Claude 4.5 Sonnet (Thinking)"),
            "claude-4.5-sonnet"
        );
        assert_eq!(
            kebab_display("Claude 5.5 Sonnet (TT Switch)"),
            "claude-5.5-sonnet-tt-switch"
        );
    }

    #[test]
    fn shuffled_catalog_and_occupied_short_suffixes_preserve_identities() {
        let reserved_short = hash6_slug("synth-res-b", "custom:s/b");
        let held_slug = hash6_slug("auto", "custom:s/auto");
        let peer_hash = hash6_slug("synth-peer", "custom:s/peer");
        let reserved = HashSet::from([
            "synth-res-a".to_owned(),
            "synth-res-b".to_owned(),
            reserved_short.clone(),
        ]);
        let catalog = [
            catalog_entry("custom:s/a", "synth-res-a", "Synth Res A"),
            catalog_entry("custom:s/b", "synth-res-b", "Synth Res B"),
            catalog_entry("custom:s/00", "auto-holder", &held_slug),
            catalog_entry("custom:s/auto", "auto", "Auto"),
            catalog_entry("custom:s/def", "default", "Default"),
            catalog_entry("synth-peer", "peer-origin", "Peer Origin"),
            catalog_entry("custom:s/peer", "peer-clash", "Synth Peer"),
            catalog_entry(&peer_hash, "short-owner", "Short Owner"),
        ];
        let mut permuted = catalog.clone();
        permuted.reverse();
        permuted.rotate_left(3);

        let mut baseline = models_from_catalog(&catalog);
        let mut shuffled = models_from_catalog(&permuted);
        assign_slugs(&mut baseline, &reserved);
        assign_slugs(&mut shuffled, &reserved);
        assert_eq!(baseline, shuffled);

        let policies = summary_policies(&catalog, &reserved);
        assert_eq!(policies, summary_policies(&permuted, &reserved));
        let advertised: HashSet<&str> = baseline
            .iter()
            .map(|entry| entry.advertised_slug.as_str())
            .collect();
        assert_eq!(advertised.len(), baseline.len());

        let protected = [
            "synth-res-a",
            "synth-res-b",
            reserved_short.as_str(),
            "auto",
            "default",
        ];
        for slug in protected {
            assert_eq!(
                resolve_for_client(&baseline, slug, &reserved).unwrap(),
                None
            );
            let leaked = policies
                .iter()
                .filter(|p| p.slug == slug || p.legacy_aliases.iter().any(|a| a.as_str() == slug))
                .count();
            assert_eq!(leaked, 0, "{slug} must not leak into policies");
        }
        for fallback in ["custom:s/auto", "custom:s/b", "custom:s/peer"] {
            let entry = baseline.iter().find(|item| item.hash == fallback).unwrap();
            assert_eq!(entry.advertised_slug, fallback);
            let hidden = policies
                .iter()
                .filter(|p| !p.advertised && p.slug == fallback)
                .count();
            assert_eq!(hidden, 0);
        }
        for entry in &baseline {
            assert_eq!(
                resolve_for_client(&baseline, &entry.advertised_slug, &reserved).unwrap(),
                Some(entry)
            );
            assert_eq!(
                resolve_for_client(&baseline, &entry.hash, &reserved).unwrap(),
                Some(entry)
            );
        }
    }
}
