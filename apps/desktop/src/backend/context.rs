//! The context-size presets the model picker publishes for local models.

use nsh_core::element::PropEnum;
use serde::{Deserialize, Serialize};

/// One of the context windows the picker offers.
///
/// Cursor carries the chosen one back as the `context` parameter of the
/// requested model; the local loop parses that as a token count, so this type
/// is the picker's vocabulary, not a local-loop model type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, PropEnum)]
pub enum ContextPreset {
    /// Cursor's own default.
    #[default]
    #[prop(rename = "200k")]
    #[serde(rename = "200k")]
    K200,
    #[prop(rename = "356k")]
    #[serde(rename = "356k")]
    K356,
    #[prop(rename = "500k")]
    #[serde(rename = "500k")]
    K500,
    #[prop(rename = "800k")]
    #[serde(rename = "800k")]
    K800,
    #[prop(rename = "1m")]
    #[serde(rename = "1m")]
    M1,
}

impl ContextPreset {
    /// Every preset, in picker order.
    pub const ALL: [Self; 5] = [Self::K200, Self::K356, Self::K500, Self::K800, Self::M1];

    /// The value Cursor sends as the model's `context` parameter.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::K200 => "200k",
            Self::K356 => "356k",
            Self::K500 => "500k",
            Self::K800 => "800k",
            Self::M1 => "1m",
        }
    }

    /// The preset as the picker names it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::K200 => "200K",
            Self::K356 => "356K",
            Self::K500 => "500K",
            Self::K800 => "800K",
            Self::M1 => "1M",
        }
    }

    /// The preset as a number of tokens.
    #[must_use]
    pub const fn tokens(self) -> u64 {
        match self {
            Self::K200 => 200_000,
            Self::K356 => 356_000,
            Self::K500 => 500_000,
            Self::K800 => 800_000,
            Self::M1 => 1_000_000,
        }
    }
}

/// One row of the picker's Context menu: a preset, or the model's own window.
///
/// A model whose window is not one of the presets (a 922K model, say) still
/// needs a row for that size, or the picker cannot select the window the model
/// actually takes. That row carries the window in tokens as its value and is
/// labelled `<size> (Custom)`, the same shape upstream uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextChoice {
    tokens: u64,
    /// The row as the picker names it (`500K`, `922K (Custom)`).
    label: String,
    /// What Cursor sends back as the model's `context` parameter.
    value: String,
}

impl ContextChoice {
    /// A fixed preset.
    #[must_use]
    pub fn preset(preset: ContextPreset) -> Self {
        Self {
            tokens: preset.tokens(),
            label: preset.label().to_owned(),
            value: preset.value().to_owned(),
        }
    }

    /// The model's own window, when no preset equals it.
    #[must_use]
    pub fn window(tokens: u64) -> Self {
        Self {
            tokens,
            label: format!("{} (Custom)", format_tokens(tokens)),
            value: tokens.to_string(),
        }
    }

    /// The row as a number of tokens.
    #[must_use]
    pub const fn tokens(&self) -> u64 {
        self.tokens
    }

    /// The row as the picker names it.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The value Cursor sends as the model's `context` parameter.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }
}

/// A token count as the picker names it: `922K`, `2M`, or the raw count when
/// it is neither whole thousands nor whole millions.
fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000 && tokens.is_multiple_of(1_000) {
        format!("{}K", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_round_trips_through_its_picker_value() {
        for preset in ContextPreset::ALL {
            let saved = serde_json::to_string(&preset).unwrap();
            assert_eq!(saved, format!("\"{}\"", preset.value()));
            assert_eq!(
                serde_json::from_str::<ContextPreset>(&saved).unwrap(),
                preset
            );
        }
    }

    #[test]
    fn the_default_is_the_preset_cursor_ships_with() {
        assert_eq!(ContextPreset::default(), ContextPreset::K200);
        assert_eq!(ContextPreset::default().label(), "200K");
    }

    #[test]
    fn a_window_choice_sends_its_token_count_back() {
        let choice = ContextChoice::window(922_000);
        assert_eq!(choice.label(), "922K (Custom)");
        assert_eq!(choice.value(), "922000");
        assert_eq!(choice.tokens(), 922_000);
    }

    #[test]
    fn a_preset_choice_reuses_the_preset_vocabulary() {
        let choice = ContextChoice::preset(ContextPreset::K500);
        assert_eq!(choice.label(), "500K");
        assert_eq!(choice.value(), "500k");
        assert_eq!(choice.tokens(), 500_000);
    }

    #[test]
    fn custom_windows_are_named_the_way_the_picker_names_them() {
        assert_eq!(format_tokens(922_000), "922K");
        assert_eq!(format_tokens(2_000_000), "2M");
        assert_eq!(format_tokens(900), "900");
        assert_eq!(format_tokens(1_500_000), "1500K");
    }
}
