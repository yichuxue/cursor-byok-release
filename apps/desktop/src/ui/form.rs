//! `FormControls`: labeled field with optional hint icon, and the 34px text input.
use gpui_kit::component::{
    Sizable as _,
    input::{Input, InputState},
};
use gpui_kit::{
    Div, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
    px,
};

use crate::{
    theme::{FONT_XS, Palette, RADIUS_CONTROL},
    ui::icon::icon,
};

/// `FormField`: 20px label row (muted, 13px, medium) above the control.
pub fn form_field(
    p: &Palette,
    label: impl Into<SharedString>,
    hint: Option<SharedString>,
    control: impl IntoElement,
) -> Div {
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .text_size(FONT_XS)
        .text_color(p.fg_muted)
        .child(
            div()
                .min_h(px(20.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .font_weight(FontWeight::MEDIUM)
                .child(label.into())
                .when_some(hint, |el, hint| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("hint-{hint}")))
                            .child(icon("information-outline", px(14.0), p.fg_muted))
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(hint.clone())
                                    .build(window, cx)
                            }),
                    )
                }),
        )
        .child(control)
}

/// `TextInput` / `SecretTextInput`: 34px input with 8px radius.
pub fn text_input(state: &Entity<InputState>) -> Input {
    Input::new(state)
        .with_size(gpui_kit::component::Size::Medium)
        .h(px(34.0))
        .rounded(RADIUS_CONTROL)
        .text_size(FONT_XS)
}
