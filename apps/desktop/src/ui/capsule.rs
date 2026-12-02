//! Segmented capsule (header navigation `.capsule`, overview `.presets`, and filter/view
//! `.statusSegments`) with a spring-animated sliding active pill indicator.
use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui_kit::{
    App, Bounds, ClickEvent, ElementId, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
    base::{Transition, spring, transition},
    component::ActiveTheme as _,
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::theme::{CODE_FONT, FONT_2XS, blend_hsla, current};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

pub struct CapsuleItem {
    pub label: SharedString,
    pub active: bool,
    pub count: Option<usize>,
    pub dot: Option<Hsla>,
    pub on_click: ClickHandler,
}

impl CapsuleItem {
    pub fn new(
        label: impl Into<SharedString>,
        active: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            active,
            count: None,
            dot: None,
            on_click: Box::new(on_click),
        }
    }

    pub fn count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }

    pub fn dot(mut self, color: Option<Hsla>) -> Self {
        self.dot = color;
        self
    }
}

#[derive(IntoElement)]
pub struct Capsule {
    id: ElementId,
    items: Vec<CapsuleItem>,
    item_height: f32,
    item_padding: f32,
}

impl Capsule {
    /// Header navigation capsule (`height: 24px`, `padding: 0 12px`).
    pub fn nav(id: impl Into<ElementId>, items: Vec<CapsuleItem>) -> Self {
        Self {
            id: id.into(),
            items,
            item_height: 24.0,
            item_padding: 12.0,
        }
    }

    /// Compact preset capsule (`height: 24px`, `padding: 0 9px`).
    pub fn presets(id: impl Into<ElementId>, items: Vec<CapsuleItem>) -> Self {
        Self {
            id: id.into(),
            items,
            item_height: 24.0,
            item_padding: 9.0,
        }
    }

    /// Filter / view segmented capsule (`height: 26px`, `padding: 0 10px`).
    pub fn segmented(id: impl Into<ElementId>, items: Vec<CapsuleItem>) -> Self {
        Self {
            id: id.into(),
            items,
            item_height: 26.0,
            item_padding: 10.0,
        }
    }
}

fn active_pill_shadow(is_dark: bool) -> Vec<gpui_kit::BoxShadow> {
    vec![gpui_kit::BoxShadow {
        color: gpui_kit::black().opacity(if is_dark { 0.36 } else { 0.08 }),
        offset: gpui_kit::point(px(0.0), px(1.0)),
        blur_radius: px(2.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

impl RenderOnce for Capsule {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let id = self.id;
        let item_count = self.items.len();
        let active_ix = self.items.iter().position(|it| it.active);

        let bounds_rc: Rc<RefCell<Vec<Bounds<Pixels>>>> = window
            .use_keyed_state((id.clone(), "item-bounds"), cx, |_, _| {
                Rc::new(RefCell::new(Vec::new()))
            })
            .read(cx)
            .clone();

        let measured_target = active_ix.and_then(|ix| {
            let b = bounds_rc.borrow();
            let first = b.first()?;
            let target = b.get(ix)?;
            if target.size.width <= px(0.0) {
                return None;
            }
            Some((target.origin.x - first.origin.x, target.size.width))
        });

        let indicator_ready = measured_target.is_some();
        let sliding_pill = measured_target.map(|(to_left, to_width)| {
            let spring_cfg = cx.theme().motion_tokens().spring_move;
            let left = spring((id.clone(), "pill-left"), to_left, spring_cfg, window, cx);
            let width = spring((id.clone(), "pill-width"), to_width, spring_cfg, window, cx);
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(left)
                .w(width)
                .rounded(px(7.0))
                .bg(p.bg_capsule_active)
                .border_1()
                .border_color(p.capsule_active_border)
                .shadow(active_pill_shadow(p.is_dark))
        });

        let item_height = self.item_height;
        let item_padding = self.item_padding;
        let rendered_items: Vec<_> = self
            .items
            .into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let active = item.active;
                let item_id =
                    ElementId::NamedChild(std::sync::Arc::new(id.clone()), idx.to_string().into());
                let fg_t = transition(
                    (item_id.clone(), "fg"),
                    if active { 1.0_f32 } else { 0.0_f32 },
                    Transition::new(Duration::from_millis(150)),
                    window,
                    cx,
                );
                let fg = blend_hsla(p.fg_muted, p.capsule_active_fg, fg_t);

                div()
                    .id(item_id)
                    .occlude()
                    .h(px(item_height))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .px(px(item_padding))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .text_size(FONT_2XS)
                    .text_color(fg)
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(active && !indicator_ready, |el| {
                        el.bg(p.bg_capsule_active)
                            .border_color(p.capsule_active_border)
                            .shadow(active_pill_shadow(p.is_dark))
                    })
                    .when(!active, |el| el.hover(move |s| s.text_color(p.fg_primary)))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(item.on_click)
                    .child(item.label)
                    .when_some(item.count, |el, count| {
                        el.child(
                            div()
                                .font_family(CODE_FONT)
                                .opacity(0.72)
                                .child(SharedString::from(count.to_string())),
                        )
                    })
                    .when_some(item.dot, |el, color| {
                        el.child(div().size(px(6.0)).flex_none().rounded_full().bg(color))
                    })
            })
            .collect();

        let prepaint_rc = bounds_rc;
        div()
            .id(id)
            .occlude()
            .flex()
            .flex_none()
            .items_center()
            .p(px(2.0))
            .bg(p.bg_capsule)
            .border_1()
            .border_color(p.border_capsule)
            .rounded(px(9.0))
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .when_some(sliding_pill, |el, pill| el.child(pill))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .on_children_prepainted(move |children_bounds, window, _cx| {
                                let mut slot = prepaint_rc.borrow_mut();
                                let was_empty = slot.len() != item_count;
                                *slot = children_bounds;
                                if was_empty && item_count > 0 {
                                    window.request_animation_frame();
                                }
                            })
                            .children(rendered_items),
                    ),
            )
    }
}
