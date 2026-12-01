//! `Modal.module.scss`: full-window mask, 620px dialog (wide 1080 / compact 560),
//! 14px radius, header/banner/body/footer layout.
use std::{rc::Rc, time::Duration};

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, App, ClickEvent, ElementId, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, anchored,
    base::animation::ease_out_cubic, deferred, div, point, prelude::FluentBuilder as _, px,
};

use crate::{
    theme::{FONT_BASE, HEADER_HEIGHT, RADIUS_CARD, current},
    ui::icon,
};

type CloseHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(Clone, Copy)]
pub enum ModalWidth {
    Default,
    Wide,
    Compact,
}

#[derive(IntoElement)]
pub struct Modal {
    id: ElementId,
    title: SharedString,
    width: ModalWidth,
    full_height: bool,
    banner: Option<AnyElement>,
    body: Option<AnyElement>,
    footer: Vec<AnyElement>,
    body_padding: bool,
    body_scroll: bool,
    on_close: Option<CloseHandler>,
}

impl Modal {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            width: ModalWidth::Default,
            full_height: false,
            banner: None,
            body: None,
            footer: Vec::new(),
            body_padding: true,
            body_scroll: true,
            on_close: None,
        }
    }

    pub fn fixed_body(mut self) -> Self {
        self.body_padding = false;
        self.body_scroll = false;
        self
    }

    pub fn wide(mut self) -> Self {
        self.width = ModalWidth::Wide;
        self
    }

    pub fn compact(mut self) -> Self {
        self.width = ModalWidth::Compact;
        self
    }

    pub fn full_height(mut self) -> Self {
        self.full_height = true;
        self
    }

    pub fn banner(mut self, banner: impl IntoElement) -> Self {
        self.banner = Some(banner.into_any_element());
        self
    }

    pub fn body(mut self, body: impl IntoElement) -> Self {
        self.body = Some(body.into_any_element());
        self
    }

    pub fn footer(mut self, button: impl IntoElement) -> Self {
        self.footer.push(button.into_any_element());
        self
    }

    pub fn on_close(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Modal {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let viewport = window.viewport_size();
        let max_width = match self.width {
            ModalWidth::Default => px(620.0),
            ModalWidth::Wide => px(1080.0),
            ModalWidth::Compact => px(560.0),
        };
        let width = max_width.min(viewport.width - px(48.0));
        let max_height = viewport.height - HEADER_HEIGHT - px(24.0);
        let id = self.id;
        let header_close = self.on_close.clone();

        let dialog = div()
            .id(ElementId::NamedChild(
                std::sync::Arc::new(id.clone()),
                "dialog".into(),
            ))
            .relative()
            .w(width)
            .max_h(max_height)
            .when(self.full_height, |el| el.h(max_height))
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(p.fg_primary)
            .bg(p.bg_surface)
            .border_1()
            .border_color(p.border_strong)
            .rounded(RADIUS_CARD)
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation()
            })
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_none()
                    .px(px(20.0))
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_size(FONT_BASE)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title),
                    )
                    .when_some(header_close, |el, close_fn| {
                        el.child(
                            div()
                                .id(ElementId::NamedChild(
                                    std::sync::Arc::new(id.clone()),
                                    "close-btn".into(),
                                ))
                                .size(px(28.0))
                                .flex_none()
                                .rounded(px(7.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(p.list_hover))
                                .on_click(move |ev, window, cx| close_fn(ev, window, cx))
                                .child(icon("close", px(15.0), p.fg_muted)),
                        )
                    }),
            )
            .when_some(self.banner, |el, banner| {
                el.child(
                    div()
                        .flex_none()
                        .px(px(20.0))
                        .py(px(12.0))
                        .border_b_1()
                        .border_color(p.border_hairline)
                        .child(banner),
                )
            })
            .child(
                div()
                    .id(ElementId::NamedChild(
                        std::sync::Arc::new(id.clone()),
                        "body".into(),
                    ))
                    .flex_1()
                    .min_h_0()
                    .when(self.body_scroll, |el| el.overflow_y_scroll())
                    .when(!self.body_scroll, |el| {
                        el.flex().flex_col().overflow_hidden()
                    })
                    .when(self.body_padding, |el| el.p(px(20.0)))
                    .children(self.body),
            )
            .when(!self.footer.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .flex()
                        .justify_end()
                        .gap(px(8.0))
                        .px(px(20.0))
                        .py(px(12.0))
                        .border_t_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_surface_subtle)
                        .children(self.footer),
                )
            })
            .with_animation(
                ElementId::NamedChild(std::sync::Arc::new(id.clone()), "dialog-enter".into()),
                Animation::new(Duration::from_millis(170)).with_easing(ease_out_cubic),
                move |el, delta| {
                    el.top(px(-8.0 * (1.0 - delta))).opacity(delta).shadow(vec![
                        gpui_kit::BoxShadow {
                            color: gpui_kit::black().opacity(0.48 * delta.powi(3)),
                            offset: point(px(0.0), px(24.0)),
                            blur_radius: px(64.0),
                            spread_radius: px(0.0),
                            inset: false,
                        },
                    ])
                },
            );

        modal_overlay(id, window, dialog, p.mask, self.on_close)
    }
}

/// Covers the whole window with an animated modal mask and centers `content`.
pub fn modal_overlay(
    id: ElementId,
    window: &mut Window,
    content: impl IntoElement,
    mask: gpui_kit::Hsla,
    on_close: Option<CloseHandler>,
) -> impl IntoElement {
    let viewport = window.viewport_size();
    let mask_anim_id = ElementId::NamedChild(std::sync::Arc::new(id.clone()), "mask-enter".into());
    deferred(
        anchored().position(point(px(0.0), px(0.0))).child(
            div()
                .id(id)
                .occlude()
                .w(viewport.width)
                .h(viewport.height)
                .flex()
                .items_center()
                .justify_center()
                .pt(HEADER_HEIGHT)
                .px(px(24.0))
                .pb(px(24.0))
                .when_some(on_close, |el, handler| {
                    el.on_click(move |ev, window, cx| handler(ev, window, cx))
                })
                .child(content)
                .with_animation(
                    mask_anim_id,
                    Animation::new(Duration::from_millis(160)).with_easing(ease_out_cubic),
                    move |el, delta| el.bg(mask.opacity(mask.a * delta)),
                ),
        ),
    )
    .with_priority(10)
}
