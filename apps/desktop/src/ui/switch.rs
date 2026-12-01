//! `Switch.module.scss`: 40×22 track with a spring-animated 16px white thumb and smooth
//! 160ms track color transition.
use std::time::Duration;

use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    StatefulInteractiveElement as _, Styled as _, Window,
    base::{Transition, spring, transition},
    component::ActiveTheme as _,
    div,
    prelude::FluentBuilder as _,
    px, white,
};

use crate::theme::{blend_hsla, current};

type ChangeHandler = Box<dyn Fn(bool, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    checked: bool,
    disabled: bool,
    on_change: Option<ChangeHandler>,
}

impl Toggle {
    pub fn new(id: impl Into<ElementId>, checked: bool) -> Self {
        Self {
            id: id.into(),
            checked,
            disabled: false,
            on_change: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let checked = self.checked;
        let disabled = self.disabled;

        let thumb_x = spring(
            (self.id.clone(), "thumb"),
            if checked { px(20.0) } else { px(2.0) },
            cx.theme().motion_tokens().spring_move,
            window,
            cx,
        );
        let color_t = transition(
            (self.id.clone(), "track"),
            if checked { 1.0_f32 } else { 0.0_f32 },
            Transition::new(Duration::from_millis(160)),
            window,
            cx,
        );
        let track_bg = blend_hsla(p.bg_track, p.success, color_t);
        let track_border = blend_hsla(p.border_hairline, gpui_kit::transparent_black(), color_t);

        div()
            .id(self.id)
            .relative()
            .flex_none()
            .w(px(40.0))
            .h(px(22.0))
            .rounded_full()
            .border_1()
            .bg(track_bg)
            .border_color(track_border)
            .when(disabled, |el| el.opacity(0.45))
            .when(!disabled, |el| {
                el.cursor_pointer().active(|s| s.opacity(0.88))
            })
            .child(
                div()
                    .absolute()
                    .top(px(2.0))
                    .left(thumb_x)
                    .size(px(16.0))
                    .rounded_full()
                    .bg(white())
                    .shadow(vec![gpui_kit::BoxShadow {
                        color: gpui_kit::black().opacity(0.28),
                        offset: gpui_kit::point(px(0.0), px(1.0)),
                        blur_radius: px(3.0),
                        spread_radius: px(0.0),
                        inset: false,
                    }]),
            )
            .when_some(self.on_change.filter(|_| !disabled), |el, handler| {
                el.on_click(move |_, window, cx| handler(!checked, window, cx))
            })
    }
}
