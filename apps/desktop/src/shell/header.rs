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

use crate::{
    i18n::t,
    state::{ActiveRoute, AppState, UpdateState},
    theme::{FONT_2XS, FONT_XS, HEADER_HEIGHT, palette},
    ui::{Capsule, CapsuleItem},
};

pub fn render_header(
    app_state: &Entity<AppState>,
    update_state: &Entity<UpdateState>,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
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
        .bg(pal.bg_header)
        .border_b_1()
        .border_color(pal.border_header)
        .on_close_window(move |_, window, cx| {
            window.remove_window();
            crate::platform::window::notify_main_window_closed(cx);
        })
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
                        .when(cfg!(not(target_os = "macos")), |el| {
                            el.child(
                                div()
                                    .text_size(FONT_XS)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.fg_primary)
                                    .child("Cursor BYOK"),
                            )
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
