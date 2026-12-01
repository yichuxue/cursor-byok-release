//! Page frame (`AppLayout` + `PageContent`): a 36px title band 14px below the header with
//! the 18px page title on the left and page actions on the right, then the content area.
use gpui_kit::{
    AnyElement, Div, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _, px,
};

use crate::theme::{FONT_XL, PAGE_MAX_WIDTH, PAGE_PADDING, Palette, TOOLBAR_HEIGHT};

/// Builds a page. `scroll` makes the content area a vertical scroll viewport; otherwise
/// the content fills the remaining height (`PageContent fixed`).
pub fn page_frame(
    p: &Palette,
    id: impl Into<ElementId>,
    title: Option<SharedString>,
    actions: Option<AnyElement>,
    body: impl IntoElement,
    scroll: bool,
) -> Div {
    let id: ElementId = id.into();
    let band = div()
        .flex_none()
        .w_full()
        .max_w(PAGE_MAX_WIDTH)
        .mx_auto()
        .mt(px(14.0))
        .h(TOOLBAR_HEIGHT)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .text_size(FONT_XL)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.fg_primary)
                .children(title),
        )
        .children(actions.map(|actions| div().flex().items_center().gap(px(8.0)).child(actions)));

    let content = div()
        .w_full()
        .max_w(PAGE_MAX_WIDTH)
        .mx_auto()
        .pt(px(14.0))
        .when(!scroll, |el| {
            el.flex_1().min_h_0().pb(px(14.0)).flex().flex_col()
        })
        .when(scroll, |el| el.pb(px(24.0)))
        .child(body);

    div()
        .size_full()
        .min_h_0()
        .flex()
        .flex_col()
        .px(PAGE_PADDING)
        .child(band)
        .map(|el| {
            if scroll {
                el.child(
                    div()
                        .id(id)
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(content),
                )
            } else {
                el.child(content)
            }
        })
}
