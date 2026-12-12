//! `AppHeader.tsx` + `AppHeader.module.scss`: 44px translucent window header with
//! centered 5-item `Capsule::nav` and optional right-side pill `更新` button.
use gpui_kit::{
    AnyElement, App, Entity, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    component::{TitleBar, h_flex},
    div,
    prelude::FluentBuilder as _,
    px,
};

#[cfg(not(target_os = "macos"))]
use crate::theme::FONT_XS;
use crate::{
    i18n::t,
    state::{ActiveRoute, AppState, UpdateState},
    theme::{FONT_2XS, HEADER_HEIGHT, palette},
    ui::{Capsule, CapsuleItem},
};
#[cfg(target_os = "macos")]
use crate::{theme::Palette, ui::icon};

pub fn render_header(
    app_state: &Entity<AppState>,
    update_state: &Entity<UpdateState>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let _ = &window;
    let state = app_state.read(cx);
    let upd = update_state.read(cx);
    let pal = palette(state.theme);
    let active = state.route;
    let taken_over = state
        .cursor_harness
        .as_ref()
        .is_some_and(|h| h.settings_applied);
    let has_update = upd.available.is_some();

    let routes = [
        (ActiveRoute::Overview, t("数据概览"), None),
        (ActiveRoute::Calls, t("调用明细"), None),
        (
            ActiveRoute::Models,
            t("Cursor 模型"),
            taken_over.then_some(pal.success),
        ),
        (ActiveRoute::Plugins, t("插件配置"), None),
        (
            ActiveRoute::Settings,
            t("系统设置"),
            has_update.then_some(pal.danger),
        ),
    ];

    let capsule_items = routes
        .into_iter()
        .map(|(route, label, dot)| {
            let handle = app_state.clone();
            CapsuleItem::new(label, route == active, move |_, _, cx| {
                handle.update(cx, |s, cx| s.navigate(route, cx));
            })
            .dot(dot)
        })
        .collect();

    TitleBar::new()
        .h(HEADER_HEIGHT)
        .when(cfg!(target_os = "macos"), |el| el.pl(px(16.0)))
        .bg(pal.bg_header)
        .border_b_1()
        .border_color(pal.border_header)
        .child(
            h_flex()
                .w_full()
                .h_full()
                .items_center()
                .justify_between()
                .pr(px(12.0))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(12.0))
                        .items_center()
                        .gap(px(7.0))
                        .map(|el| {
                            #[cfg(target_os = "macos")]
                            {
                                el.child(render_macos_traffic_lights(window, &pal, cx))
                            }
                            #[cfg(not(target_os = "macos"))]
                            {
                                el.child(
                                    div()
                                        .text_size(FONT_XS)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.fg_primary)
                                        .child("Cursor BYOK"),
                                )
                            }
                        }),
                )
                .child(Capsule::nav("header-nav-capsule", capsule_items))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(12.0))
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .when(has_update, |el| {
                            let upd_handle = update_state.clone();
                            el.child(
                                div()
                                    .id("header-update-pill")
                                    .occlude()
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .rounded_full()
                                    .bg(pal.accent)
                                    .text_color(pal.on_accent)
                                    .text_size(FONT_2XS)
                                    .font_weight(FontWeight::MEDIUM)
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(pal.accent_hover))
                                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, cx| {
                                        upd_handle.update(cx, |u, cx| u.open_dialog(cx));
                                    })
                                    .child(SharedString::from(t("更新"))),
                            )
                        }),
                ),
        )
        .into_any_element()
}

#[cfg(target_os = "macos")]
fn render_macos_traffic_lights(
    window: &mut Window,
    pal: &Palette,
    cx: &mut App,
) -> impl IntoElement {
    use gpui_kit::{ClickEvent, Hsla, rgb, rgba};

    type TrafficLightAction = fn(&ClickEvent, &mut Window, &mut App);

    let hovered_state = window.use_state(cx, |_, _| false);
    let group_hovered = *hovered_state.read(cx);
    let active = window.is_window_active();
    let fullscreen = window.is_fullscreen();
    let inactive_bg = pal.border_strong;
    let inactive_border = pal.border_hairline;

    let make_dot = |id: &'static str,
                    icon_name: &'static str,
                    fill: Hsla,
                    border: Hsla,
                    active_fill: Hsla,
                    glyph_color: Hsla,
                    enabled: bool,
                    on_click: TrafficLightAction| {
        let show_color = (active || group_hovered) && enabled;
        let base_bg = if show_color { fill } else { inactive_bg };
        let base_border = if show_color { border } else { inactive_border };

        div()
            .id(id)
            .size(px(12.0))
            .flex_none()
            .rounded_full()
            .border_1()
            .bg(base_bg)
            .border_color(base_border)
            .flex()
            .items_center()
            .justify_center()
            .when(enabled, |el| {
                el.cursor_pointer()
                    .active(move |s| s.bg(active_fill))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        on_click(event, window, cx);
                    })
                    .when(group_hovered, |el| {
                        el.child(icon(icon_name, px(8.0), glyph_color))
                    })
            })
    };

    h_flex()
        .id("macos-traffic-lights")
        .occlude()
        .items_center()
        .gap(px(8.0))
        .on_hover(move |&hovered, _, cx| {
            hovered_state.update(cx, |state, cx| {
                if *state != hovered {
                    *state = hovered;
                    cx.notify();
                }
            });
        })
        .child(make_dot(
            "macos-btn-close",
            "close",
            rgb(0xff5f57).into(),
            rgba(0xe0443e99).into(),
            rgb(0xbf4943).into(),
            rgba(0x4d0000cc).into(),
            true,
            |_, window, _| window.remove_window(),
        ))
        .child(make_dot(
            "macos-btn-minimize",
            "window-minimize",
            rgb(0xfebc2e).into(),
            rgba(0xd89e2499).into(),
            rgb(0xbf8e22).into(),
            rgba(0x5c3a00cc).into(),
            !fullscreen,
            |_, window, _| window.minimize_window(),
        ))
        .child(make_dot(
            "macos-btn-zoom",
            "add",
            rgb(0x28c840).into(),
            rgba(0x1aab2999).into(),
            rgb(0x1f9a31).into(),
            rgba(0x004d0acc).into(),
            true,
            |event, window, _| {
                if event.modifiers().alt {
                    window.zoom_window();
                } else {
                    window.toggle_fullscreen();
                }
            },
        ))
}
