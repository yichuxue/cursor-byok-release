//! Resolves Task model selections to configured BYOK model identities and
//! remembers parent-selected subagent model variants until the child starts.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;

use crate::{model::ModelSpec, Error, Result};

const ENTRY_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_ENTRIES: usize = 256;

#[derive(Clone, Debug, Default)]
pub struct SubagentModelRegistry {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

#[derive(Debug)]
struct Entry {
    recorded_at: Instant,
    model: ModelSpec,
}

impl SubagentModelRegistry {
    pub fn remember(&self, tool_call_id: &str, model: ModelSpec) {
        if tool_call_id.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.recorded_at) <= ENTRY_TTL);
        entries.insert(
            tool_call_id.to_string(),
            Entry {
                recorded_at: now,
                model,
            },
        );
        while entries.len() > MAX_ENTRIES {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.recorded_at)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
    }

    /// Returns the variant for every run on the child transport, including
    /// follow-up messages that reuse the parent Task call id. A successful
    /// lookup refreshes the TTL so a long-running subagent keeps its variant.
    pub fn get(&self, tool_call_id: &str) -> Option<ModelSpec> {
        let now = Instant::now();
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.recorded_at) <= ENTRY_TTL);
        let entry = entries.get_mut(tool_call_id)?;
        entry.recorded_at = now;
        Some(entry.model.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByokModel {
    pub hash: String,
    pub model_id: String,
    pub display_name: String,
}

pub(crate) fn resolve<'a>(models: &'a [ByokModel], requested: &'a str) -> Result<&'a str> {
    if let Some(model) = models.iter().find(|model| model.hash == requested) {
        return Ok(&model.hash);
    }
    let key = display_key(requested);
    let mut matches = models
        .iter()
        .filter(|model| model.model_id == requested || display_key(&model.display_name) == key)
        .collect::<Vec<_>>();
    if matches.is_empty() {
        let key = display_key(without_suffix(requested));
        matches = models
            .iter()
            .filter(|model| display_key(without_suffix(&model.display_name)) == key)
            .collect();
    }
    match matches.as_slice() {
        [] => Ok(requested),
        [model] => Ok(&model.hash),
        _ => Err(Error::Protocol(format!(
            "Task model {requested:?} is ambiguous; use a configured model hash: {}",
            matches
                .iter()
                .map(|model| model.hash.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn display_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

fn without_suffix(name: &str) -> &str {
    let name = name.trim_end();
    match name.strip_suffix(')').and_then(|rest| rest.rfind('(')) {
        Some(start) => name[..start].trim_end(),
        None => name,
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
        }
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
        for models in [
            [
                model("a", "gpt-x", "Model A"),
                model("b", "gpt-x", "Model B"),
            ],
            [
                model("a", "id-a", "My Model"),
                model("b", "id-b", "my-model"),
            ],
            [
                model("a", "id-a", "My Model (Provider A)"),
                model("b", "id-b", "My Model (Provider B)"),
            ],
        ] {
            let requested = if models[0].model_id == "gpt-x" {
                "gpt-x"
            } else {
                "my-model"
            };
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
    fn returns_a_remembered_variant_for_follow_up_runs() {
        let registry = SubagentModelRegistry::default();
        let mut spec = ModelSpec::new("model-hash");
        spec.context_window_tokens = Some(1_000_000);
        registry.remember("call-1", spec);

        let first = registry.get("call-1").expect("variant is registered");
        let second = registry.get("call-1").expect("variant stays registered");
        assert_eq!(first.context_window_tokens, Some(1_000_000));
        assert_eq!(second.context_window_tokens, Some(1_000_000));
    }

    #[test]
    fn ignores_empty_call_ids() {
        let registry = SubagentModelRegistry::default();
        let mut spec = ModelSpec::new("model-hash");
        spec.context_window_tokens = Some(1_000_000);
        registry.remember("", spec);
        assert!(registry.get("").is_none());
    }
}
