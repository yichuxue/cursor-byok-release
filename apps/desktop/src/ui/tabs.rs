//! `Tabs.module.scss`: underline tab list with a spring-animated 2px emerald indicator.
use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui_kit::{
    App, Bounds, ElementId, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    base::{Transition, spring, transition},
    component::ActiveTheme as _,
    div,
    prelude::FluentBuilder as _,
    px,
};

use crate::theme::{FONT_XS, blend_hsla, current};

type SelectHandler = Box<dyn Fn(usize, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct Tabs {
    id: ElementId,
    labels: Vec<SharedString>,
    selected: usize,
    on_select: Option<SelectHandler>,
}

impl Tabs {
    pub fn new(id: impl Into<ElementId>, labels: Vec<SharedString>, selected: usize) -> Self {
        Self {
            id: id.into(),
            labels,
            selected,
            on_select: None,
        }
    }

    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Tabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let handler = self.on_select.map(Rc::new);
        let id = self.id;
        let tab_count = self.labels.len();
        let selected_ix = self.selected;

        let bounds_rc: Rc<RefCell<Vec<Bounds<Pixels>>>> = window
            .use_keyed_state((id.clone(), "tab-bounds"), cx, |_, _| {
                Rc::new(RefCell::new(Vec::new()))
            })
            .read(cx)
            .clone();

        let measured_target = {
            let b = bounds_rc.borrow();
            match (b.first(), b.get(selected_ix)) {
                (Some(first), Some(target)) if target.size.width > px(0.0) => {
                    let inset = px(10.0);
                    let left = (target.origin.x - first.origin.x) + inset;
                    let width = (target.size.width - inset * 2.0).max(px(8.0));
                    Some((left, width))
                }
                _ => None,
            }
        };

        let indicator_ready = measured_target.is_some();
        let sliding_underline = measured_target.map(|(to_left, to_width)| {
            let spring_cfg = cx.theme().motion_tokens().spring_move;
            let left = spring((id.clone(), "line-left"), to_left, spring_cfg, window, cx);
            let width = spring((id.clone(), "line-width"), to_width, spring_cfg, window, cx);
            div()
                .absolute()
                .left(left)
                .bottom(px(-1.0))
                .w(width)
                .h(px(2.0))
                .rounded_t(px(2.0))
                .bg(p.accent)
        });

        let rendered_tabs: Vec<_> = self
            .labels
            .into_iter()
            .enumerate()
            .map(|(idx, label)| {
                let selected = idx == selected_ix;
                let handler = handler.clone();
                let tab_id =
                    ElementId::NamedChild(std::sync::Arc::new(id.clone()), idx.to_string().into());
                let fg_t = transition(
                    (tab_id.clone(), "fg"),
                    if selected { 1.0_f32 } else { 0.0_f32 },
                    Transition::new(Duration::from_millis(150)),
                    window,
                    cx,
                );
                let fg = blend_hsla(p.fg_muted, p.fg_primary, fg_t);

                div()
                    .id(tab_id)
                    .relative()
                    .h(px(36.0))
                    .flex()
                    .items_center()
                    .px(px(12.0))
                    .rounded_t(px(7.0))
                    .text_size(FONT_XS)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .text_color(fg)
                    .hover(move |s| s.text_color(p.fg_primary).bg(p.list_hover))
                    .child(label)
                    .when(selected && !indicator_ready, |el| {
                        el.child(
                            div()
                                .absolute()
                                .left(px(10.0))
                                .right(px(10.0))
                                .bottom(px(-1.0))
                                .h(px(2.0))
                                .rounded_t(px(2.0))
                                .bg(p.accent),
                        )
                    })
                    .when_some(handler, |el, handler| {
                        el.on_click(move |_, window, cx| handler(idx, window, cx))
                    })
            })
            .collect();

        let prepaint_rc = bounds_rc;
        div()
            .id(id)
            .relative()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(p.border_hairline)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .on_children_prepainted(move |children_bounds, window, _cx| {
                        let mut slot = prepaint_rc.borrow_mut();
                        let was_empty = slot.len() != tab_count;
                        *slot = children_bounds;
                        if was_empty && tab_count > 0 {
                            window.request_animation_frame();
                        }
                    })
                    .children(rendered_tabs),
            )
            .when_some(sliding_underline, |el, line| el.child(line))
    }
}
