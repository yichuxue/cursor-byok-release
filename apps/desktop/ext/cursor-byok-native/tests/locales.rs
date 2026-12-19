use std::collections::BTreeMap;

use serde_json::{Map, Value};

fn validate_message(key: &str, text: &str) -> Result<(), String> {
    let text = text.trim();
    if (key.contains('.') && text == key)
        || text.split_once('.').is_some_and(|(locale, reference)| {
            reference == key && matches!(locale, "en" | "en-US" | "zh" | "zh-CN" | "pt" | "pt-BR")
        })
    {
        return Err(format!("unresolved translation reference at {key}"));
    }

    let mut rest = text;
    while let Some(index) = rest.find(['{', '}']) {
        let invalid = || format!("invalid translation placeholder at {key}");
        if !rest[..index].ends_with('%') {
            return Err(invalid());
        }
        let (name, suffix) = rest[index..]
            .strip_prefix('{')
            .and_then(|tail| tail.split_once('}'))
            .ok_or_else(invalid)?;
        if name == "locale"
            || name.is_empty()
            || name.starts_with(|character: char| character.is_ascii_digit())
            || !name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
        {
            return Err(invalid());
        }
        rest = suffix;
    }
    Ok(())
}

fn flatten(
    prefix: &str,
    entries: Map<String, Value>,
    messages: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    if entries.is_empty() {
        return Err(format!("empty translation group at {prefix:?}"));
    }
    for (name, value) in entries {
        if name.trim().is_empty() {
            return Err(format!("empty key under {prefix:?}"));
        }
        let key = format!("{prefix}{name}");
        match value {
            Value::Object(children) => flatten(&format!("{key}."), children, messages)?,
            Value::String(text) if !text.trim().is_empty() => {
                validate_message(&key, &text)?;
                if messages.insert(key.clone(), text).is_some() {
                    return Err(format!("duplicate translation key {key}"));
                }
            }
            _ => return Err(format!("{key} must be a non-empty translation string")),
        }
    }
    Ok(())
}

fn check(files: &[(&str, &str)]) -> Result<(), String> {
    let mut translations = BTreeMap::new();
    for &(locale, source) in files {
        let entries = serde_saphyr::from_str(source)
            .map_err(|error| format!("locales/{locale}.yml: {error}"))?;
        let mut messages = BTreeMap::new();
        flatten("", entries, &mut messages)
            .map_err(|error| format!("locales/{locale}.yml: {error}"))?;
        translations.insert(locale.to_owned(), messages);
    }
    let warnings = nsh_bundler::translation_warnings(&translations);
    if warnings.is_empty() {
        Ok(())
    } else {
        Err(warnings.join("\n"))
    }
}

#[test]
fn desktop_catalogs_have_the_same_keys_and_parameters() -> Result<(), String> {
    check(&[
        ("zh", include_str!("../../../locales/zh.yml")),
        ("en", include_str!("../../../locales/en.yml")),
        ("pt", include_str!("../../../locales/pt.yml")),
    ])
}

#[test]
fn allows_reordered_parameters_and_multiline_translations() -> Result<(), String> {
    check(&[
        ("en", "usage:\n  calls: |\n    %{status}: %{count}\n"),
        ("pt", "usage: {calls: '%{count} chamadas: %{status}'}"),
    ])
}

#[test]
fn accepts_literal_percent_and_repeated_placeholders() -> Result<(), String> {
    validate_message("usage.calls", "完成 50% · %{count}/%{total} (%{count})")
}

#[test]
fn rejects_identical_malformed_placeholders_in_every_catalog() {
    for invalid in [
        "%{}",
        "%{count",
        "%{count}}",
        "%{{count}}",
        "%{ count }",
        "%{1count}",
        "%{locale}",
        "{count}",
        "{{count}}",
        "${count}",
        "%{count} %{other",
    ] {
        let source = format!("usage: {{calls: '{invalid}'}}");
        let error = check(&[("zh", &source), ("en", &source), ("pt", &source)]).unwrap_err();
        assert!(error.contains("placeholder at usage.calls"), "{error}");
    }
}

#[test]
fn rejects_untranslated_keys_and_locale_fallback_text() {
    for value in ["usage.calls", "zh.usage.calls", "pt-BR.usage.calls"] {
        let source = format!("usage: {{calls: ' {value} '}}");
        let error = check(&[("pt", &source)]).unwrap_err();
        assert!(error.contains("reference at usage.calls"), "{error}");
    }
}

#[test]
fn rejects_missing_extra_or_misparameterized_keys() {
    let reference = ("en", "usage: {calls: 'Calls: %{count}'}");
    for (source, key) in [
        ("usage: {tokens: Tokens}", "usage.calls"),
        ("usage: {calls: '%{count}', tokens: Tokens}", "usage.tokens"),
        ("usage: {calls: Chamadas}", "usage.calls"),
        ("usage: {calls: '%{total}'}", "usage.calls"),
    ] {
        let error = check(&[reference, ("pt", source)]).unwrap_err();
        assert!(error.contains(key), "{error}");
    }
}

#[test]
fn rejects_empty_or_duplicate_translations_before_comparison() {
    for source in [
        "usage: {}",
        "usage:\n  calls:",
        "usage: {calls: '   '}",
        "usage: {calls: First, 'calls': Second}",
        "usage.calls: First\nusage: {calls: Second}",
    ] {
        let error = check(&[("en", source)]).unwrap_err();
        assert!(error.contains("locales/en.yml"), "{error}");
    }
}
