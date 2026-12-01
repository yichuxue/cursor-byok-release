//! Original MDI monochrome icons, colored brand icons, and the spinning refresh icon.
use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Hsla, IntoElement, Pixels, Styled as _, Svg,
    Transformation, img, percentage, svg,
};

use crate::assets::mdi;

/// A monochrome MDI icon tinted with `color` (`<Icon icon={...} />`).
pub fn icon(name: &str, size: Pixels, color: Hsla) -> Svg {
    svg()
        .path(mdi(name))
        .size(size)
        .flex_none()
        .text_color(color)
}

/// A brand or provider icon: tints monochrome `currentColor` icons (`open-ai`) with
/// `mono_color` and renders colored SVGs (`claude`, `flat-color-organization`) with their own fills.
pub fn brand_icon(name: &str, size: Pixels, mono_color: Hsla) -> AnyElement {
    if name == "open-ai" {
        icon(name, size, mono_color).into_any_element()
    } else {
        img(mdi(name)).size(size).flex_none().into_any_element()
    }
}

/// The refresh icon rotating while busy (`controls.spin`).
pub fn spinning_icon(
    id: impl Into<gpui_kit::ElementId>,
    name: &str,
    size: Pixels,
    color: Hsla,
) -> impl IntoElement {
    icon(name, size, color).with_animation(
        id,
        Animation::new(Duration::from_millis(800)).repeat(),
        |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
    )
}
