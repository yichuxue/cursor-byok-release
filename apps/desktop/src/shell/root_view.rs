//! Root GPUI view composing the 44px header, animated active page viewport, enter/exit
//! floating toast (`MessageProvider.module.scss`), confirm/update modals, and 34px status bar.
use std::time::Duration;

use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    base::{
        Presence, Transition,
        animation::{EffectTransition, ease_out_cubic},
        transition,
    },
    component::v_flex,
    div,
    prelude::FluentBuilder as _,
    px, relative,
};

use crate::{
    i18n::{t, tf},
    pages::{
        calls::CallsPage, home::OverviewPage, models::ModelsPage, plugins::PluginsPage,
        settings::SettingsPage,
    },
    platform::terminal::open_external_url,
    shell::{
        header::render_header,
        status_bar::{TUTORIAL_URL, render_status_bar},
    },
    state::{ActiveRoute, AppState, UpdateState},
    theme::{FONT_BASE, FONT_XS, palette},
    ui::{Btn, Modal, Toast, render_toast_overlay},
};

pub struct RootView {
    app_state: Entity<AppState>,
    update_state: Entity<UpdateState>,
    overview_page: Entity<OverviewPage>,
    calls_page: Entity<CallsPage>,
    models_page: Entity<ModelsPage>,
    plugins_page: Entity<PluginsPage>,
    settings_page: Entity<SettingsPage>,
    confirm_tutorial: bool,
    last_route: ActiveRoute,
    route_epoch: usize,
    last_toast: Option<Toast>,
}

impl RootView {
    pub fn new(
        app_state: Entity<AppState>,
        update_state: Entity<UpdateState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_route = app_state.read(cx).route;
        cx.observe(&app_state, |_, _, cx| cx.notify()).detach();
        cx.observe(&update_state, |_, _, cx| cx.notify()).detach();
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        let overview_page = cx.new(|cx| OverviewPage::new(app_state.clone(), window, cx));
        let calls_page = cx.new(|cx| CallsPage::new(app_state.clone(), window, cx));
        let models_page = cx.new(|cx| ModelsPage::new(app_state.clone(), window, cx));
        let plugins_page = cx.new(|cx| PluginsPage::new(app_state.clone(), window, cx));
        let settings_page =
            cx.new(|cx| SettingsPage::new(app_state.clone(), update_state.clone(), window, cx));
        Self {
            app_state,
            update_state,
            overview_page,
            calls_page,
            models_page,
            plugins_page,
            settings_page,
            confirm_tutorial: false,
            last_route: initial_route,
            route_epoch: 0,
            last_toast: None,
        }
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.app_state.read(cx).theme;
        let route = self.app_state.read(cx).route;
        if route != self.last_route {
            self.last_route = route;
            self.route_epoch = self.route_epoch.wrapping_add(1).max(1);
        }

        let pal = palette(theme);
        let toast = self.app_state.read(cx).toast.clone();
        if let Some(current_toast) = &toast {
            self.last_toast = Some(current_toast.clone());
        }
        let toast_presence = Presence::new("floating-toast", toast.is_some())
            .transition(Transition::new(Duration::from_millis(200)).ease(ease_out_cubic))
            .sample(window, cx);
        if !toast_presence.should_render() {
            self.last_toast = None;
        }
        let active_toast = self
            .last_toast
            .clone()
            .filter(|_| toast_presence.should_render());

        let update_dialog_open = self.update_state.read(cx).dialog_open;

        let weak_self = cx.weak_entity();
        let status_bar = render_status_bar(
            &self.app_state,
            move |_, cx| {
                if let Some(view) = weak_self.upgrade() {
                    view.update(cx, |v, cx| {
                        v.confirm_tutorial = true;
                        cx.notify();
                    });
                }
            },
            window,
            cx,
        );

        let page_element = match route {
            ActiveRoute::Overview => self.overview_page.clone().into_any_element(),
            ActiveRoute::Calls => self.calls_page.clone().into_any_element(),
            ActiveRoute::Models => self.models_page.clone().into_any_element(),
            ActiveRoute::Plugins => self.plugins_page.clone().into_any_element(),
            ActiveRoute::Settings => self.settings_page.clone().into_any_element(),
        };

        let page_stage = div()
            .relative()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(page_element);
        let animated_stage = if self.route_epoch > 0 {
            EffectTransition::new(Duration::from_millis(140))
                .ease(ease_out_cubic)
                .fade(0.45, 1.0)
                .slide_y(px(4.0), px(0.0))
                .apply(page_stage, ("route-stage", self.route_epoch))
                .into_any_element()
        } else {
            page_stage.into_any_element()
        };

        v_flex()
            .size_full()
            .bg(pal.bg_canvas)
            .text_color(pal.fg_primary)
            .text_size(FONT_BASE)
            .relative()
            .child(render_header(
                &self.app_state,
                &self.update_state,
                window,
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(animated_stage),
            )
            .child(status_bar)
            .when_some(active_toast, |el, toast_item| {
                let app_clear = self.app_state.clone();
                el.child(render_toast_overlay(
                    &pal,
                    &toast_item,
                    toast_presence.progress,
                    move |_, _, cx| {
                        app_clear.update(cx, |s, cx| s.clear_toast(cx));
                    },
                    window,
                ))
            })
            .when(self.confirm_tutorial, |el| {
                el.child(self.render_tutorial_modal(cx))
            })
            .when(update_dialog_open, |el| {
                el.child(self.render_update_modal(window, cx))
            })
    }
}

impl RootView {
    fn render_tutorial_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = palette(self.app_state.read(cx).theme);
        let close_view = cx.entity();
        let cancel_view = cx.entity();
        let confirm_view = cx.entity();
        let app_state = self.app_state.clone();

        Modal::new("open-tutorial-dialog", t("打开使用教程？"))
            .compact()
            .on_close(move |_, _, cx| {
                close_view.update(cx, |v, cx| {
                    v.confirm_tutorial = false;
                    cx.notify();
                });
            })
            .body(
                div()
                    .text_size(FONT_XS)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(t(
                        "将在系统浏览器中打开使用教程，是否继续？",
                    ))),
            )
            .footer(
                Btn::secondary("tutorial-cancel", t("取消")).on_click(move |_, _, cx| {
                    cancel_view.update(cx, |v, cx| {
                        v.confirm_tutorial = false;
                        cx.notify();
                    });
                }),
            )
            .footer(
                Btn::primary("tutorial-confirm", t("打开教程")).on_click(move |_, _, cx| {
                    confirm_view.update(cx, |v, cx| {
                        v.confirm_tutorial = false;
                        cx.notify();
                    });
                    match open_external_url(TUTORIAL_URL) {
                        Ok(()) => app_state.update(cx, |s, cx| s.set_tutorial_read(cx)),
                        Err(err) => app_state.update(cx, |s, cx| s.toast_error(err, cx)),
                    }
                }),
            )
    }

    fn render_update_modal(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = palette(self.app_state.read(cx).theme);
        let upd = self.update_state.read(cx);
        let version = upd
            .available
            .as_ref()
            .map(|u| u.version.clone())
            .unwrap_or_default();
        let notes = upd
            .available
            .as_ref()
            .and_then(|u| u.notes.clone())
            .unwrap_or_default();
        let installing = upd.installing;
        let progress = upd.progress;
        let error = upd.error.clone();

        let close_backdrop = self.update_state.clone();
        let close_handle = self.update_state.clone();
        let install_handle = self.update_state.clone();

        let pct_target = progress
            .and_then(|p| {
                p.total
                    .filter(|&tot| tot > 0)
                    .map(|tot| (p.downloaded as f32 / tot as f32).clamp(0.0, 1.0))
            })
            .unwrap_or(0.0);
        let animated_pct = transition(
            "update-download-progress",
            pct_target,
            Transition::new(Duration::from_millis(160)),
            window,
            cx,
        );

        let mut modal = Modal::new(
            "update-dialog",
            tf("发现新版本 {version}", &[("version", &version)]),
        )
        .compact()
        .body(
            v_flex()
                .gap(px(12.0))
                .when(!notes.is_empty(), |el| {
                    el.child(
                        div()
                            .id("update-release-notes")
                            .max_h(px(240.0))
                            .overflow_y_scroll()
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(pal.bg_surface_elevated)
                            .border_1()
                            .border_color(pal.border_hairline)
                            .text_size(FONT_XS)
                            .text_color(pal.fg_primary)
                            .child(SharedString::from(notes)),
                    )
                })
                .when_some(progress, |el, prog| {
                    let has_total = prog.total.is_some_and(|tot| tot > 0);
                    let text = match prog.total {
                        Some(total) if total > 0 => format!(
                            "{} ({:.0}%)",
                            tf(
                                "已下载 {downloaded}",
                                &[(
                                    "downloaded",
                                    &format!("{:.1} MB", prog.downloaded as f64 / 1_048_576.0),
                                )],
                            ),
                            (prog.downloaded as f64 / total as f32 as f64) * 100.0
                        ),
                        _ => tf(
                            "已下载 {downloaded}",
                            &[(
                                "downloaded",
                                &format!("{:.1} MB", prog.downloaded as f64 / 1_048_576.0),
                            )],
                        ),
                    };
                    el.child(
                        v_flex()
                            .gap(px(6.0))
                            .when(has_total, |box_el| {
                                box_el.child(
                                    div()
                                        .w_full()
                                        .h(px(6.0))
                                        .rounded_full()
                                        .bg(pal.bg_progress)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(animated_pct))
                                                .rounded_full()
                                                .bg(pal.accent),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .text_size(FONT_XS)
                                    .text_color(pal.accent_text)
                                    .child(SharedString::from(text)),
                            ),
                    )
                })
                .when_some(error, |el, err| {
                    el.child(
                        div()
                            .text_size(FONT_XS)
                            .text_color(pal.danger)
                            .child(SharedString::from(err)),
                    )
                }),
        )
        .footer(
            Btn::secondary("update-cancel", t("取消"))
                .disabled(installing)
                .on_click(move |_, _, cx| {
                    close_handle.update(cx, |u, cx| u.close_dialog(cx));
                }),
        )
        .footer(
            Btn::primary(
                "update-install",
                if installing {
                    t("正在安装更新")
                } else {
                    t("立即更新")
                },
            )
            .disabled(installing)
            .on_click(move |_, _, cx| {
                install_handle.update(cx, |u, cx| u.install_available(cx));
            }),
        );

        if !installing {
            modal = modal.on_close(move |_, _, cx| {
                close_backdrop.update(cx, |u, cx| u.close_dialog(cx));
            });
        }
        modal
    }
}
