//! `Card`, `TitledCard`, and compact pill badges.
use gpui_kit::{
    AnyElement, Div, FontWeight, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _,
    div, prelude::FluentBuilder as _, px,
};

use crate::theme::{FONT_2XS, FONT_BASE, Palette, RADIUS_CARD};

/// `.root` of `Card.module.scss`: surface, hairline border, 14px radius.
pub fn card(p: &Palette) -> Div {
    div()
        .bg(p.bg_surface)
        .border_1()
        .border_color(p.border_hairline)
        .rounded(RADIUS_CARD)
        .shadow(vec![gpui_kit::BoxShadow {
            color: gpui_kit::black().opacity(if p.is_dark { 0.28 } else { 0.04 }),
            offset: gpui_kit::point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
            inset: false,
        }])
}

/// `TitledCard`: 44px subtle header with title and an optional action.
pub fn titled_card(
    p: &Palette,
    title: impl Into<SharedString>,
    action: Option<AnyElement>,
    body: impl IntoElement,
) -> Div {
    card(p)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .min_h(px(44.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(18.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .bg(p.bg_surface_subtle)
                .rounded_t(RADIUS_CARD)
                .child(
                    div()
                        .text_size(FONT_BASE)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.fg_primary)
                        .child(title.into()),
                )
                .when_some(action, |el, action| el.child(action)),
        )
        .child(body)
}

/// Compact rounded pill badge (`默认`, `● 成功`, `BYOK`, etc.).
pub fn pill_badge(
    text: impl Into<SharedString>,
    fg: Hsla,
    bg: Hsla,
    border: Hsla,
    dot: Option<Hsla>,
) -> Div {
    div()
        .h(px(20.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.0))
        .px(px(7.0))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(FONT_2XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .when_some(dot, |el, dot_color| {
            el.child(div().size(px(6.0)).flex_none().rounded_full().bg(dot_color))
        })
        .child(text.into())
}
