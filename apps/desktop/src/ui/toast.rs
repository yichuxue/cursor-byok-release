//! Globally unified capsule-rounded Toast notification (`ToastKind` + `Toast` + overlay renderer):
//! - Concentric circular status icon badge (`Success` / `Error` / `Warning` / `Info`).
//! - Concise single-line status text (auto-distilling verbose raw errors while keeping full
//!   diagnostic detail in an optional hover tooltip).
//! - Pill-rounded (`rounded_full`) surface with `Presence` 200ms slide + fade enter/exit motion.
use gpui_kit::{
    App, ClickEvent, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, anchored,
    component::{h_flex, tooltip::Tooltip},
    deferred, div, point,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    i18n::t,
    theme::{FONT_XS, HEADER_HEIGHT, Palette, blend_hsla},
    ui::icon,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    Error,
    Warning,
    Info,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    pub kind: ToastKind,
    pub text: String,
    pub detail: Option<String>,
}

impl Toast {
    pub fn new(kind: ToastKind, raw: impl Into<String>) -> Self {
        let raw = raw.into();
        let trimmed = raw.trim();
        let (text, detail) = concise_status_text(kind, trimmed);
        Self { kind, text, detail }
    }

    pub fn duration_ms(&self) -> u64 {
        match self.kind {
            ToastKind::Error | ToastKind::Warning => 3000,
            ToastKind::Success | ToastKind::Info => 2400,
        }
    }
}

/// Normalizes any status or raw backend error into a crisp, concise status label (`<= 20` chars),
/// returning `(concise_label, optional_full_detail)`.
pub fn concise_status_text(kind: ToastKind, raw: &str) -> (String, Option<String>) {
    let clean = raw.trim().trim_end_matches('。').trim_end_matches('.');
    if clean.is_empty() {
        let fallback = match kind {
            ToastKind::Success => t("成功"),
            ToastKind::Error => t("操作失败"),
            ToastKind::Warning | ToastKind::Info => t("提示"),
        };
        return (fallback, None);
    }

    if kind == ToastKind::Error {
        let lower = clean.to_ascii_lowercase();
        let mapped = if lower.contains("401")
            || lower.contains("unauthorized")
            || lower.contains("invalid api key")
        {
            Some(format!("{} (401)", t("认证失败")))
        } else if lower.contains("403") || lower.contains("forbidden") {
            Some(format!("{} (403)", t("无权访问")))
        } else if lower.contains("404") || lower.contains("not found") {
            Some(format!("{} (404)", t("模型不存在")))
        } else if lower.contains("429")
            || lower.contains("rate limit")
            || lower.contains("too many")
        {
            Some(format!("{} (429)", t("请求过多")))
        } else if lower.contains("timeout") || lower.contains("timed out") || clean.contains("超时")
        {
            Some(t("请求超时"))
        } else if lower.contains("connection refused")
            || lower.contains("dns error")
            || lower.contains("connect error")
            || lower.contains("error sending request")
        {
            Some(t("连接失败"))
        } else if lower.contains("500")
            || lower.contains("502")
            || lower.contains("503")
            || lower.contains("504")
            || lower.contains("bad gateway")
        {
            Some(t("服务异常"))
        } else {
            None
        };

        if let Some(short) = mapped {
            let detail = (short != clean).then(|| raw.to_owned());
            return (short, detail);
        }
    }

    let first_line = clean.lines().next().unwrap_or(clean).trim();
    let char_count = first_line.chars().count();
    if char_count <= 20 && !clean.contains('\n') && !first_line.contains('{') {
        (first_line.to_owned(), None)
    } else if kind == ToastKind::Error {
        (t("操作失败"), Some(raw.to_owned()))
    } else {
        let truncated: String = first_line.chars().take(18).collect();
        (format!("{truncated}…"), Some(raw.to_owned()))
    }
}

fn status_tokens(pal: &Palette, kind: ToastKind) -> (&'static str, Hsla, Hsla, Hsla) {
    match kind {
        ToastKind::Success => ("check", pal.success, pal.success_soft, pal.success_border),
        ToastKind::Error => ("close", pal.danger, pal.danger_soft, pal.danger_border),
        ToastKind::Warning => (
            "exclamation",
            pal.warning,
            pal.warning_soft,
            pal.warning.opacity(0.36),
        ),
        ToastKind::Info => (
            "information-symbol",
            pal.accent_text,
            pal.accent_soft,
            pal.accent_border,
        ),
    }
}

/// Renders the centered floating pill toast at animation `progress` (`0.0..=1.0`).
pub fn render_toast_overlay(
    pal: &Palette,
    toast: &Toast,
    progress: f32,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    window: &Window,
) -> impl IntoElement {
    let viewport_width = window.viewport_size().width;
    let (icon_name, tone_fg, tone_soft, tone_border) = status_tokens(pal, toast.kind);
    let border_color = match toast.kind {
        ToastKind::Error => blend_hsla(pal.notifications_border, pal.danger_border, 0.65),
        ToastKind::Warning => blend_hsla(pal.notifications_border, tone_border, 0.55),
        ToastKind::Success | ToastKind::Info => pal.notifications_border,
    };
    let slide_y = -8.0 * (1.0 - progress);
    let detail_tip = toast.detail.as_ref().map(|d| SharedString::from(d.clone()));
    let icon_px = px(13.0);

    deferred(
        anchored()
            .position(point(px(0.0), HEADER_HEIGHT + px(12.0 + slide_y)))
            .child(
                div()
                    .w(viewport_width)
                    .px(px(16.0))
                    .flex()
                    .justify_center()
                    .child(
                        h_flex()
                            .id("floating-toast")
                            .occlude()
                            .h(px(36.0))
                            .max_w(px(380.0))
                            .pl(px(7.0))
                            .pr(px(14.0))
                            .gap(px(8.0))
                            .items_center()
                            .rounded_full()
                            .bg(pal.notifications_bg)
                            .border_1()
                            .border_color(border_color)
                            .opacity(progress)
                            .shadow(vec![gpui_kit::BoxShadow {
                                color: gpui_kit::black().opacity(0.34 * progress.powi(3)),
                                offset: point(px(0.0), px(8.0)),
                                blur_radius: px(24.0),
                                spread_radius: px(0.0),
                                inset: false,
                            }])
                            .cursor_pointer()
                            .on_click(on_dismiss)
                            .when_some(detail_tip, |el, tip| {
                                el.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            })
                            .child(
                                div()
                                    .size(px(22.0))
                                    .flex_none()
                                    .rounded_full()
                                    .bg(tone_soft)
                                    .border_1()
                                    .border_color(tone_border)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(icon_name, icon_px, tone_fg)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(FONT_XS)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.fg_primary)
                                    .child(SharedString::from(toast.text.clone())),
                            ),
                    ),
            ),
    )
    .with_priority(30)
}

#[cfg(test)]
mod tests {
    use gpui_kit::AssetSource as _;

    use super::*;
    use crate::assets::{AppAssets, mdi};

    #[test]
    fn distills_verbose_errors_into_concise_status_labels() {
        let t1 = Toast::new(
            ToastKind::Error,
            "provider error: OpenAI Chat 403 Forbidden: {\"error\":{\"message\":\"denied\"}}",
        );
        assert!(t1.text.contains("403"));
        assert!(t1.detail.is_some());

        let t2 = Toast::new(ToastKind::Success, "已保存。");
        assert_eq!(t2.text, "已保存");
        assert!(t2.detail.is_none());
    }

    #[test]
    fn all_toast_status_icons_exist_in_bundled_assets() {
        let pal = crate::theme::palette(crate::i18n::ThemeChoice::Dark);
        for kind in [
            ToastKind::Success,
            ToastKind::Error,
            ToastKind::Warning,
            ToastKind::Info,
        ] {
            let (name, _, _, _) = status_tokens(&pal, kind);
            let loaded = AppAssets.load(mdi(name).as_ref()).expect("asset lookup");
            assert!(loaded.is_some(), "missing bundled toast icon: {name}");
        }
    }
}
