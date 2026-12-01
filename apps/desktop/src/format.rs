//! Formatting helpers ported from `shared/utils/numberFormat.ts`, `parseTimeInput.ts`,
//! and `modelProvider.ts`.
use chrono::{Datelike as _, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone as _, Utc};
use cursor_server::model::ModelConfig;

use crate::i18n::current_locale;

/// Port of `formatCompactInteger` in `shared/utils/numberFormat.ts`:
/// - `< 1,000`: comma-separated integer (`999`)
/// - `>= 1,000`: `K` / `M` / `B` / `T` with 1 decimal when `|scaled| < 100` (`.0` trimmed),
///   or 0 decimals when `|scaled| >= 100` (e.g. `395_000 -> "395K"`, `3_200_000 -> "3.2M"`).
pub fn format_compact_number(value: i64) -> String {
    const UNITS: &[(f64, &str)] = &[
        (1_000_000_000_000.0, "T"),
        (1_000_000_000.0, "B"),
        (1_000_000.0, "M"),
        (1_000.0, "K"),
    ];
    let abs = (value as f64).abs();
    let Some(&(threshold, suffix)) = UNITS.iter().find(|&&(t, _)| abs >= t) else {
        return format_int_with_commas(value);
    };
    let scaled = (value as f64) / threshold;
    let formatted = if scaled.abs() < 100.0 {
        let s = format!("{scaled:.1}");
        s.strip_suffix(".0").unwrap_or(&s).to_owned()
    } else {
        format!("{scaled:.0}")
    };
    format!("{formatted}{suffix}")
}

pub fn format_int_with_commas(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    out.push_str(sign);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn format_metric_pair(value: i64) -> String {
    let full = format_int_with_commas(value);
    let compact = format_compact_number(value);
    if full == compact {
        full
    } else {
        format!("{full} ({compact})")
    }
}

pub fn format_usd(value: f64) -> String {
    format!("${value:.2}")
}

pub fn format_bytes(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1_073_741_824.0 {
        format!("{:.2} GB", b / 1_073_741_824.0)
    } else if b >= 1_048_576.0 {
        format!("{:.1} MB", b / 1_048_576.0)
    } else if b >= 1_024.0 {
        format!("{:.1} KB", b / 1_024.0)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_duration_ms(ms: i64) -> String {
    if ms < 0 {
        return "-".into();
    }
    if ms >= 60_000 {
        format!("{:.1}m", ms as f64 / 60_000.0)
    } else if ms >= 1_000 {
        format!("{:.2}s", ms as f64 / 1_000.0)
    } else {
        format!("{ms}ms")
    }
}

pub fn format_timestamp_short(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%m-%d %H:%M:%S").to_string(),
        None => ms.to_string(),
    }
}

pub fn format_timestamp_full(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
        None => ms.to_string(),
    }
}

pub fn format_time_input(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

/// Parses `YYYY-MM-DD HH:MM[:SS]`, `YYYY-MM-DD`, `HH:MM`, or relative strings (`现在`, `now`,
/// `10m`, `4h`, `7d`, `1小时前`, `30分钟前`).
pub fn parse_time_input(raw: &str) -> Option<i64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let now_ms = Utc::now().timestamp_millis();
    let lower = text.to_ascii_lowercase();
    if matches!(lower.as_str(), "now" | "现在" | "此刻") {
        return Some(now_ms);
    }
    for (suffix, unit_ms) in [
        ("分钟前", 60_000_i64),
        ("小时前", 3_600_000),
        ("天前", 86_400_000),
        ("m", 60_000),
        ("min", 60_000),
        ("h", 3_600_000),
        ("d", 86_400_000),
    ] {
        if let Some(num_str) = lower
            .strip_suffix(suffix)
            .or_else(|| text.strip_suffix(suffix))
            && let Ok(n) = num_str.trim().parse::<f64>()
            && n >= 0.0
        {
            return Some(now_ms - (n * unit_ms as f64) as i64);
        }
    }
    let normalized = text.replace('/', "-").replace('T', " ");
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(&normalized, fmt) {
            return Local
                .from_local_datetime(&ndt)
                .single()
                .map(|dt| dt.timestamp_millis());
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(&normalized, "%Y-%m-%d")
        && let Some(ndt) = date.and_hms_opt(0, 0, 0)
    {
        return Local
            .from_local_datetime(&ndt)
            .single()
            .map(|dt| dt.timestamp_millis());
    }
    if let Ok(time) = NaiveTime::parse_from_str(&normalized, "%H:%M") {
        let today = Local::now();
        if let Some(date) = NaiveDate::from_ymd_opt(today.year(), today.month(), today.day()) {
            let ndt = NaiveDateTime::new(date, time);
            return Local
                .from_local_datetime(&ndt)
                .single()
                .map(|dt| dt.timestamp_millis());
        }
    }
    None
}

pub fn resolve_plugin_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(map) => {
            let code = current_locale().code();
            if let Some(s) = map.get(code).and_then(serde_json::Value::as_str) {
                return s.to_owned();
            }
            let short = code.split('-').next().unwrap_or(code);
            for (k, v) in map {
                if (k.eq_ignore_ascii_case(short) || k.starts_with(short))
                    && let Some(s) = v.as_str()
                {
                    return s.to_owned();
                }
            }
            for fallback in ["zh-CN", "en-US", "en", "zh"] {
                if let Some(s) = map.get(fallback).and_then(serde_json::Value::as_str) {
                    return s.to_owned();
                }
            }
            map.values()
                .find_map(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        }
        _ => String::new(),
    }
}

pub fn provider_group_name(model: &ModelConfig) -> String {
    if let Some(group) = model
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return group.to_owned();
    }
    extract_host_label(&model.base_url)
}

pub fn extract_host_label(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return "-".into();
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host_port = without_scheme.split('/').next().unwrap_or(without_scheme);
    let host = host_port.split('@').next_back().unwrap_or(host_port);
    if host.is_empty() {
        trimmed.to_owned()
    } else {
        host.to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_compact_numbers_like_original_ui() {
        assert_eq!(format_int_with_commas(1_234_567), "1,234,567");
        assert_eq!(format_compact_number(999), "999");
        assert_eq!(format_compact_number(9_999), "10K");
        assert_eq!(format_compact_number(25_400), "25.4K");
        assert_eq!(format_compact_number(395_000), "395K");
        assert_eq!(format_compact_number(3_200_000), "3.2M");
    }

    #[test]
    fn extracts_host_label_cleanly() {
        assert_eq!(
            extract_host_label("https://open.bigmodel.cn/api/anthropic"),
            "open.bigmodel.cn"
        );
        assert_eq!(
            extract_host_label("api.deepseek.com/v1"),
            "api.deepseek.com"
        );
    }
}
