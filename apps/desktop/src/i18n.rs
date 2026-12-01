//! Embedded trilingual localization (zh-CN source strings, en-US, pt-BR) and UI preferences.
use std::{collections::HashMap, fs, path::PathBuf, sync::LazyLock};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

const ZH_CN_JSON: &str = include_str!("../locales/zh-CN.json");
const EN_US_JSON: &str = include_str!("../locales/en-US.json");
const PT_BR_JSON: &str = include_str!("../locales/pt-BR.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Locale {
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
    #[serde(rename = "pt-BR")]
    PtBr,
}

impl Locale {
    pub fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
            Self::PtBr => "pt-BR",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalePreference {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
    #[serde(rename = "pt-BR")]
    PtBr,
}

impl LocalePreference {
    pub fn resolve(self) -> Locale {
        match self {
            Self::System => detect_system_locale(),
            Self::ZhCn => Locale::ZhCn,
            Self::EnUs => Locale::EnUs,
            Self::PtBr => Locale::PtBr,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    #[default]
    #[serde(rename = "default-dark")]
    Dark,
    #[serde(rename = "default-light")]
    Light,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UiPreferences {
    #[serde(default)]
    pub locale: LocalePreference,
    #[serde(default)]
    pub theme: ThemeChoice,
    #[serde(default)]
    pub tutorial_read: bool,
}

struct Catalog {
    en_us: HashMap<String, String>,
    pt_br: HashMap<String, String>,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let zh: HashMap<String, String> = serde_json::from_str(ZH_CN_JSON).expect("valid zh-CN.json");
    let en_raw: HashMap<String, String> =
        serde_json::from_str(EN_US_JSON).expect("valid en-US.json");
    let pt_raw: HashMap<String, String> =
        serde_json::from_str(PT_BR_JSON).expect("valid pt-BR.json");

    let mut en_us = HashMap::with_capacity(zh.len());
    let mut pt_br = HashMap::with_capacity(zh.len());
    for (id, source) in zh {
        if let Some(val) = en_raw.get(&id) {
            en_us.insert(source.clone(), val.clone());
        }
        if let Some(val) = pt_raw.get(&id) {
            pt_br.insert(source, val.clone());
        }
    }
    Catalog { en_us, pt_br }
});

static STATE: LazyLock<RwLock<(UiPreferences, Locale)>> = LazyLock::new(|| {
    let prefs = load_preferences();
    let locale = prefs.locale.resolve();
    RwLock::new((prefs, locale))
});

fn preferences_path() -> Option<PathBuf> {
    cursor_server::config::managed_data_dir()
        .ok()
        .map(|dir| dir.join("ui-preferences.json"))
}

fn load_preferences() -> UiPreferences {
    let Some(path) = preferences_path() else {
        return UiPreferences::default();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_preferences(prefs: &UiPreferences) {
    let Some(path) = preferences_path() else {
        return;
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(prefs) {
        let _ = fs::write(path, bytes);
    }
}

pub fn detect_system_locale() -> Locale {
    let candidate = sys_locale::get_locales()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if candidate.starts_with("zh") {
        Locale::ZhCn
    } else if candidate.starts_with("pt") {
        Locale::PtBr
    } else {
        Locale::EnUs
    }
}

pub fn preferences() -> UiPreferences {
    STATE.read().0.clone()
}

pub fn current_locale() -> Locale {
    STATE.read().1
}

pub fn set_locale_preference(preference: LocalePreference) -> Locale {
    let locale = preference.resolve();
    let mut guard = STATE.write();
    guard.0.locale = preference;
    guard.1 = locale;
    save_preferences(&guard.0);
    gpui_kit::component::set_locale(locale.code());
    locale
}

pub fn set_theme_choice(theme: ThemeChoice) {
    let mut guard = STATE.write();
    guard.0.theme = theme;
    save_preferences(&guard.0);
}

pub fn mark_tutorial_read() {
    let mut guard = STATE.write();
    if !guard.0.tutorial_read {
        guard.0.tutorial_read = true;
        save_preferences(&guard.0);
    }
}

pub fn t(source: &str) -> String {
    let locale = STATE.read().1;
    match locale {
        Locale::ZhCn => source.to_owned(),
        Locale::EnUs => CATALOG
            .en_us
            .get(source)
            .cloned()
            .unwrap_or_else(|| source.to_owned()),
        Locale::PtBr => CATALOG
            .pt_br
            .get(source)
            .cloned()
            .unwrap_or_else(|| source.to_owned()),
    }
}

pub fn tf(source: &str, params: &[(&str, &str)]) -> String {
    let mut rendered = t(source);
    for (key, value) in params {
        let token = format!("{{{key}}}");
        rendered = rendered.replace(&token, value);
    }
    rendered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_translates_chinese_source_strings() {
        assert!(!CATALOG.en_us.is_empty());
        assert!(!CATALOG.pt_br.is_empty());
        assert!(CATALOG.en_us.contains_key("新增"));
        assert!(CATALOG.pt_br.contains_key("新增"));
    }

    #[test]
    fn template_formatting_replaces_named_placeholders() {
        let out = tf("已下载 {downloaded}", &[("downloaded", "12.4 MB")]);
        assert!(out.contains("12.4 MB"));
    }
}
