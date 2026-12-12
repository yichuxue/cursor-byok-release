//! `Controls.module.scss` buttons: `.primary`, `.secondary`, `.small`, `.iconButton`, `.danger`.
use gpui_kit::{
    AnyView, App, ClickEvent, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    theme::{FONT_2XS, FONT_XS, RADIUS_CONTROL, current},
    ui::icon::{icon, spinning_icon},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Primary,
    Secondary,
    Icon,
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
type TooltipBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>;

#[derive(IntoElement)]
pub struct Btn {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<&'static str>,
    kind: Kind,
    small: bool,
    disabled: bool,
    spinning: bool,
    danger: bool,
    on_click: Option<ClickHandler>,
    tooltip: Option<TooltipBuilder>,
}

impl Btn {
    fn new(id: impl Into<ElementId>, kind: Kind) -> Self {
        Self {
            id: id.into(),
            label: None,
            icon: None,
            kind,
            small: false,
            disabled: false,
            spinning: false,
            danger: false,
            on_click: None,
            tooltip: None,
        }
    }

    pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self::new(id, Kind::Primary).label(label)
    }

    pub fn secondary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self::new(id, Kind::Secondary).label(label)
    }

    /// 30×30 transparent icon button (`.iconButton`).
    pub fn icon(id: impl Into<ElementId>, icon_name: &'static str) -> Self {
        let mut btn = Self::new(id, Kind::Icon);
        btn.icon = Some(icon_name);
        btn
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn leading_icon(mut self, icon_name: &'static str) -> Self {
        self.icon = Some(icon_name);
        self
    }

    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn spinning(mut self, spinning: bool) -> Self {
        self.spinning = spinning;
        self
    }

    /// Hover turns red (`.danger`).
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        let text: SharedString = text.into();
        self.tooltip = Some(Box::new(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
        }));
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Btn {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let disabled = self.disabled;
        let (height, pad_x, radius, text_size) = match (self.kind, self.small) {
            (Kind::Icon, false) => (px(30.0), px(0.0), RADIUS_CONTROL, FONT_XS),
            (Kind::Icon, true) => (px(26.0), px(0.0), px(7.0), FONT_2XS),
            (Kind::Primary, false) => (px(32.0), px(13.0), RADIUS_CONTROL, FONT_XS),
            (Kind::Secondary, false) => (px(32.0), px(11.0), RADIUS_CONTROL, FONT_XS),
            (_, true) => (px(26.0), px(9.0), px(7.0), FONT_2XS),
        };
        let fg = match self.kind {
            Kind::Primary => p.on_accent,
            Kind::Secondary => p.fg_primary,
            Kind::Icon => p.fg_muted,
        };
        let icon_size = if self.kind == Kind::Icon {
            px(15.5)
        } else {
            px(14.0)
        };
        let danger = self.danger;
        let kind = self.kind;
        let id = self.id.clone();

        div()
            .id(self.id)
            .occlude()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .h(height)
            .when(kind == Kind::Icon, |el| el.w(height))
            .px(pad_x)
            .rounded(radius)
            .border_1()
            .text_size(text_size)
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .whitespace_nowrap()
            .map(|el| match kind {
                Kind::Primary => el.bg(p.accent).border_color(gpui_kit::transparent_black()),
                Kind::Secondary => el.bg(p.bg_surface_elevated).border_color(p.border_hairline),
                Kind::Icon => el.border_color(gpui_kit::transparent_black()),
            })
            .when(disabled, |el| el.opacity(0.48).cursor_not_allowed())
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        window.prevent_default();
                    })
                    .hover(move |style| {
                        let style = match kind {
                            Kind::Primary => style.bg(p.accent_hover),
                            Kind::Secondary => style.bg(p.list_hover).border_color(p.border_strong),
                            Kind::Icon => style
                                .bg(p.list_hover)
                                .border_color(p.border_hairline)
                                .text_color(p.fg_primary),
                        };
                        if danger {
                            style
                                .text_color(p.danger)
                                .border_color(p.danger_border)
                                .bg(p.danger_soft)
                        } else {
                            style
                        }
                    })
                    .active(|style| style.opacity(0.84))
            })
            .when_some(self.icon, |el, name| {
                if self.spinning {
                    el.child(spinning_icon(
                        ElementId::NamedChild(std::sync::Arc::new(id.clone()), "spin".into()),
                        name,
                        icon_size,
                        fg,
                    ))
                } else {
                    el.child(icon(name, icon_size, fg))
                }
            })
            .when_some(self.label, |el, label| el.child(label))
            .when_some(self.tooltip, |el, tooltip| el.tooltip(tooltip))
            .when_some(self.on_click.filter(|_| !disabled), |el, handler| {
                el.on_click(handler)
            })
    }
}
