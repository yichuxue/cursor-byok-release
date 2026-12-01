//! `AppStatusBar.tsx` + `AppStatusBar.module.scss`: 34px bottom bar showing takeover pill,
//! default model, ports, CA trust link, tutorial button, theme switcher, and app version.
use gpui_kit::{
    AnyElement, App, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, component::h_flex, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    i18n::{ThemeChoice, t},
    state::{ActiveRoute, AppState},
    theme::{CODE_FONT, FONT_2XS, FOOTER_HEIGHT, palette},
    ui::icon,
};

pub const TUTORIAL_URL: &str = "https://agent.yichuxue.com/cursor-byok/docs/";

pub fn render_status_bar(
    app_state: &Entity<AppState>,
    on_request_tutorial: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let state = app_state.read(cx);
    let pal = palette(state.theme);
    let show_ports = window.viewport_size().width >= px(880.0) && state.ports.proxy_port > 0;
    let taken_over = state
        .cursor_harness
        .as_ref()
        .is_some_and(|h| h.settings_applied);
    let ca_ready = state
        .cursor_harness
        .as_ref()
        .is_some_and(|h| matches!(h.ca, cursor_server::local_app::CaState::Ready));
    let default_name = state
        .default_model_display_name()
        .unwrap_or_else(|| t("未设置"));
    let proxy_port = state.ports.proxy_port;
    let service_port = state.ports.service_port;
    let tutorial_unread = !state.tutorial_read;
    let is_dark = state.theme == ThemeChoice::Dark;

    let nav_models_left = app_state.clone();
    let nav_models_right = app_state.clone();
    let theme_handle = app_state.clone();

    let pill_fg = if taken_over {
        pal.success
    } else {
        pal.fg_muted
    };

    h_flex()
        .w_full()
        .h(FOOTER_HEIGHT)
        .flex_none()
        .px(px(18.0))
        .bg(pal.bg_statusbar)
        .border_t_1()
        .border_color(pal.border_hairline)
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .text_size(FONT_2XS)
        .text_color(pal.fg_muted)
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap(px(12.0))
                .child(
                    h_flex()
                        .id("status-takeover-pill")
                        .h(px(22.0))
                        .flex_none()
                        .cursor_pointer()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(9.0))
                        .rounded_full()
                        .bg(if taken_over {
                            pal.success_soft
                        } else {
                            pal.bg_surface_elevated
                        })
                        .border_1()
                        .border_color(if taken_over {
                            pal.success_border
                        } else {
                            pal.border_hairline
                        })
                        .text_color(pill_fg)
                        .font_weight(FontWeight::MEDIUM)
                        .hover(move |s| {
                            if taken_over {
                                s.border_color(pal.success)
                            } else {
                                s.border_color(pal.border_strong).text_color(pal.fg_primary)
                            }
                        })
                        .on_click(move |_, _, cx| {
                            nav_models_left.update(cx, |s, cx| s.navigate(ActiveRoute::Models, cx));
                        })
                        .child(div().size(px(6.0)).rounded_full().bg(pill_fg))
                        .child(SharedString::from(if taken_over {
                            t("Cursor 已接管")
                        } else {
                            t("Cursor 未接管")
                        })),
                )
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(5.0))
                        .child(SharedString::from(t("默认")))
                        .child(
                            div()
                                .max_w(px(220.0))
                                .truncate()
                                .text_color(pal.fg_primary)
                                .font_weight(FontWeight::MEDIUM)
                                .child(SharedString::from(default_name)),
                        ),
                )
                .when(show_ports, |el| {
                    el.child(
                        h_flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(SharedString::from(t("代理")))
                            .child(
                                div()
                                    .font_family(CODE_FONT)
                                    .text_color(pal.fg_primary)
                                    .child(SharedString::from(format!(":{proxy_port}"))),
                            )
                            .child(div().opacity(0.45).child("·"))
                            .child(SharedString::from(t("服务")))
                            .child(
                                div()
                                    .font_family(CODE_FONT)
                                    .text_color(pal.fg_primary)
                                    .child(SharedString::from(format!(":{service_port}"))),
                            ),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_none()
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .id("status-ca-link")
                        .px(px(4.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .text_color(if ca_ready { pal.success } else { pal.warning })
                        .hover(move |s| s.bg(pal.list_hover))
                        .on_click(move |_, _, cx| {
                            nav_models_right
                                .update(cx, |s, cx| s.navigate(ActiveRoute::Models, cx));
                        })
                        .child(SharedString::from(if ca_ready {
                            t("CA 已信任")
                        } else {
                            t("CA 待配置")
                        })),
                )
                .child(div().w(px(1.0)).h(px(12.0)).bg(pal.border_hairline))
                .child(
                    h_flex()
                        .id("status-tutorial-btn")
                        .h(px(22.0))
                        .px(px(6.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .items_center()
                        .gap(px(5.0))
                        .text_color(pal.fg_muted)
                        .hover(move |s| s.text_color(pal.fg_primary).bg(pal.list_hover))
                        .on_click(move |_, window, cx| {
                            on_request_tutorial(window, cx);
                        })
                        .child(icon("book-open", px(13.0), pal.fg_muted))
                        .child(SharedString::from(t("使用教程")))
                        .when(tutorial_unread, |el| {
                            el.child(div().size(px(6.0)).rounded_full().bg(pal.accent))
                        }),
                )
                .child(div().w(px(1.0)).h(px(12.0)).bg(pal.border_hairline))
                .child(
                    h_flex()
                        .id("status-theme-btn")
                        .h(px(22.0))
                        .px(px(6.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .items_center()
                        .gap(px(5.0))
                        .text_color(pal.fg_muted)
                        .hover(move |s| s.text_color(pal.fg_primary).bg(pal.list_hover))
                        .on_click(move |_, _, cx| {
                            theme_handle.update(cx, |s, cx| s.toggle_theme(cx));
                        })
                        .child(icon(
                            if is_dark { "moon" } else { "sun" },
                            px(13.0),
                            pal.fg_muted,
                        ))
                        .child(SharedString::from(if is_dark {
                            t("暗色主题")
                        } else {
                            t("亮色主题")
                        })),
                )
                .child(div().w(px(1.0)).h(px(12.0)).bg(pal.border_hairline))
                .child(div().font_family(CODE_FONT).text_color(pal.fg_muted).child(
                    SharedString::from(format!("v{}", env!("CARGO_PKG_VERSION"))),
                )),
        )
        .into_any_element()
}
