//! System Settings page (`系统设置`) ported 1:1 from `features/settings/`:
//! - Top horizontal `sectionTabs` capsule (`常规与外观`, `网络与服务`, `Cursor 与增强`,
//!   `观测与存储`, `计费与价格`).
//! - Stacked `TitledCard`s with read-only / edit toggles, visual theme preview cards,
//!   language selector, lifecycle switches, ports, proxy, external API, Cursor Tab,
//!   Commit model & prompt modal, legacy import, observability & storage cleanup, and pricing.
use std::time::Duration;

use cursor_server::{
    control::{LegacyModelImportPreview, ObservabilitySettings},
    store::{
        CommitPromptLocale, CommitSettings, DesktopSettings, ExternalApiSettings, PortSettings,
        ProxyMode, ProxySettingsInput, TabMode, TabSettings, TokenPricingSettings,
    },
};
use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    base::animation::{EffectTransition, ease_out_cubic},
    component::{
        checkbox::Checkbox,
        h_flex,
        input::{InputState, Textarea, TextareaState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rgb,
};

use crate::{
    i18n::{Locale, LocalePreference, ThemeChoice, current_locale, t, tf},
    platform::{autostart, macos_dock},
    runtime::DesktopRuntime,
    state::{AppState, UpdateState},
    theme::{CODE_FONT, FONT_2XS, FONT_XS, Palette, RADIUS_CONTROL, palette},
    ui::{
        Btn, Capsule, CapsuleItem, Modal, Select, SelectOption, Toggle, build_model_select_options,
        form_field, page_frame, resolve_model_label, text_input, titled_card,
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsSection {
    #[default]
    General,
    Network,
    Cursor,
    Observability,
    Pricing,
}

impl SettingsSection {
    pub const ALL: [Self; 5] = [
        Self::General,
        Self::Network,
        Self::Cursor,
        Self::Observability,
        Self::Pricing,
    ];

    pub fn label(self) -> String {
        match self {
            Self::General => t("常规与外观"),
            Self::Network => t("网络与服务"),
            Self::Cursor => t("Cursor 与增强"),
            Self::Observability => t("观测与存储"),
            Self::Pricing => t("计费与价格"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClearScope {
    Details,
    All,
}

pub struct SettingsPage {
    app_state: Entity<AppState>,
    update_state: Entity<UpdateState>,
    section: SettingsSection,
    section_epoch: usize,
    autostart_enabled: bool,
    synced_once: bool,

    editing_ports: bool,
    proxy_port_input: Entity<InputState>,
    service_port_input: Entity<InputState>,

    editing_proxy: bool,
    outbound_mode: ProxyMode,
    outbound_addr_input: Entity<InputState>,
    outbound_auth: bool,
    outbound_user_input: Entity<InputState>,
    outbound_pass_input: Entity<InputState>,

    ext_api_enabled: bool,
    ext_api_key_input: Entity<InputState>,

    editing_tab: bool,
    tab_mode: TabMode,
    tab_addr_input: Entity<InputState>,

    editing_commit: bool,
    commit_model_id: String,
    commit_prompt_open: bool,
    commit_prompt_input: Entity<TextareaState>,

    legacy_preview: Option<LegacyModelImportPreview>,
    legacy_busy: bool,

    confirm_clear: bool,
    clear_scope: ClearScope,
    clearing_storage: bool,

    editing_pricing: bool,
    price_in_input: Entity<InputState>,
    price_out_input: Entity<InputState>,
    price_cache_read_input: Entity<InputState>,
    price_cache_write_input: Entity<InputState>,
}

impl SettingsPage {
    pub fn new(
        app_state: Entity<AppState>,
        update_state: Entity<UpdateState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&app_state, |_, _, cx| cx.notify()).detach();
        cx.observe(&update_state, |_, _, cx| cx.notify()).detach();

        let proxy_port_input = cx.new(|cx| InputState::new(window, cx));
        let service_port_input = cx.new(|cx| InputState::new(window, cx));
        let outbound_addr_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:7890"));
        let outbound_user_input = cx.new(|cx| InputState::new(window, cx));
        let outbound_pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("留空表示保留当前密码"))
                .masked(true)
        });
        let ext_api_key_input = cx.new(|cx| InputState::new(window, cx).masked(true));
        cx.observe(&ext_api_key_input, |_, _, cx| cx.notify())
            .detach();
        let tab_addr_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://tab.leokun.cn"));
        let commit_prompt_input = cx.new(|cx| TextareaState::new(window, cx).rows(14));
        let price_in_input = cx.new(|cx| InputState::new(window, cx));
        let price_out_input = cx.new(|cx| InputState::new(window, cx));
        let price_cache_read_input = cx.new(|cx| InputState::new(window, cx));
        let price_cache_write_input = cx.new(|cx| InputState::new(window, cx));

        Self {
            app_state,
            update_state,
            section: SettingsSection::General,
            section_epoch: 0,
            autostart_enabled: autostart::is_enabled(),
            synced_once: false,
            editing_ports: false,
            proxy_port_input,
            service_port_input,
            editing_proxy: false,
            outbound_mode: ProxyMode::Default,
            outbound_addr_input,
            outbound_auth: false,
            outbound_user_input,
            outbound_pass_input,
            ext_api_enabled: false,
            ext_api_key_input,
            editing_tab: false,
            tab_mode: TabMode::Public,
            tab_addr_input,
            editing_commit: false,
            commit_model_id: String::new(),
            commit_prompt_open: false,
            commit_prompt_input,
            legacy_preview: None,
            legacy_busy: false,
            confirm_clear: false,
            clear_scope: ClearScope::Details,
            clearing_storage: false,
            editing_pricing: false,
            price_in_input,
            price_out_input,
            price_cache_read_input,
            price_cache_write_input,
        }
    }

    fn sync_from_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.synced_once {
            return;
        }
        let s = self.app_state.read(cx);
        if s.ports.proxy_port == 0 && s.ports.service_port == 0 {
            return;
        }
        self.synced_once = true;
        let p_port = s.ports.proxy_port.to_string();
        let s_port = s.ports.service_port.to_string();
        let proxy = s.proxy.clone();
        let ext = s.external_api.clone();
        let tab = s.tab.clone();
        let commit = s.commit.clone();
        let pricing = s.pricing;

        self.proxy_port_input
            .update(cx, |i, cx| i.set_value(p_port, window, cx));
        self.service_port_input
            .update(cx, |i, cx| i.set_value(s_port, window, cx));
        self.outbound_mode = proxy.mode;
        self.outbound_auth = proxy.auth_enabled;
        self.outbound_addr_input
            .update(cx, |i, cx| i.set_value(proxy.address, window, cx));
        self.outbound_user_input
            .update(cx, |i, cx| i.set_value(proxy.username, window, cx));
        self.ext_api_enabled = ext.enabled;
        self.ext_api_key_input
            .update(cx, |i, cx| i.set_value(ext.api_key, window, cx));
        self.tab_mode = tab.mode;
        self.tab_addr_input
            .update(cx, |i, cx| i.set_value(tab.address, window, cx));
        self.commit_model_id = commit.model_id;
        self.price_in_input.update(cx, |i, cx| {
            i.set_value(pricing.input_per_million.to_string(), window, cx)
        });
        self.price_out_input.update(cx, |i, cx| {
            i.set_value(pricing.output_per_million.to_string(), window, cx)
        });
        self.price_cache_read_input.update(cx, |i, cx| {
            i.set_value(pricing.cache_read_per_million.to_string(), window, cx)
        });
        self.price_cache_write_input.update(cx, |i, cx| {
            i.set_value(pricing.cache_write_per_million.to_string(), window, cx)
        });
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_from_state(window, cx);
        let state = self.app_state.read(cx);
        let pal = palette(state.theme);
        let has_update = self.update_state.read(cx).available.is_some();

        let tab_items: Vec<CapsuleItem> = SettingsSection::ALL
            .into_iter()
            .map(|sec| {
                let page = cx.entity();
                CapsuleItem::new(sec.label(), self.section == sec, move |_, _, cx| {
                    page.update(cx, |pg, cx| {
                        if pg.section != sec {
                            pg.section = sec;
                            pg.section_epoch = pg.section_epoch.wrapping_add(1).max(1);
                            cx.notify();
                        }
                    });
                })
                .dot((sec == SettingsSection::General && has_update).then_some(pal.danger))
            })
            .collect();

        let panel = match self.section {
            SettingsSection::General => self.render_general_section(&pal, cx).into_any_element(),
            SettingsSection::Network => self.render_network_section(&pal, cx).into_any_element(),
            SettingsSection::Cursor => self.render_cursor_section(&pal, cx).into_any_element(),
            SettingsSection::Observability => self
                .render_observability_section(&pal, cx)
                .into_any_element(),
            SettingsSection::Pricing => self.render_pricing_section(&pal, cx).into_any_element(),
        };

        let panel_stage = div().relative().w_full().child(panel);
        let animated_panel = if self.section_epoch > 0 {
            EffectTransition::new(Duration::from_millis(140))
                .ease(ease_out_cubic)
                .fade(0.45, 1.0)
                .slide_y(px(4.0), px(0.0))
                .apply(panel_stage, ("settings-section-enter", self.section_epoch))
                .into_any_element()
        } else {
            panel_stage.into_any_element()
        };

        let body = v_flex()
            .w_full()
            .gap(px(16.0))
            .items_start()
            .child(Capsule::nav("settings-section-tabs", tab_items))
            .child(animated_panel);

        page_frame(
            &pal,
            "settings-page",
            Some(SharedString::from(t("系统设置"))),
            None,
            body,
            true,
        )
        .when(self.commit_prompt_open, |el| {
            el.child(self.render_commit_prompt_modal(cx))
        })
        .when(self.confirm_clear, |el| {
            el.child(self.render_clear_storage_modal(&pal, cx))
        })
        .when_some(self.legacy_preview.clone(), |el, prev| {
            el.child(self.render_legacy_modal(&pal, prev, cx))
        })
    }
}

impl SettingsPage {
    fn render_general_section(&self, pal: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app_state.read(cx);
        let cur_theme = state.theme;
        let locale_pref = state.locale_pref;
        let desktop = state.desktop_settings;
        let upd = self.update_state.read(cx);
        let avail_ver = upd.available.as_ref().map(|u| u.version.clone());
        let checking = upd.checking;
        let installing = upd.installing;

        let app_dark = self.app_state.clone();
        let app_light = self.app_state.clone();
        let app_loc = self.app_state.clone();

        let theme_card = titled_card(
            pal,
            t("主题"),
            None,
            h_flex()
                .p(px(16.0))
                .px(px(18.0))
                .gap(px(12.0))
                .child(theme_preview_card(
                    pal,
                    "theme-card-dark",
                    true,
                    cur_theme == ThemeChoice::Dark,
                    t("默认暗色"),
                    t("墨黑翠绿工作台"),
                    move |cx| app_dark.update(cx, |s, cx| s.set_theme(ThemeChoice::Dark, cx)),
                ))
                .child(theme_preview_card(
                    pal,
                    "theme-card-light",
                    false,
                    cur_theme == ThemeChoice::Light,
                    t("默认亮色"),
                    t("素白翠绿明亮工作台"),
                    move |cx| app_light.update(cx, |s, cx| s.set_theme(ThemeChoice::Light, cx)),
                )),
        );

        let cur_lang_name = match current_locale() {
            Locale::ZhCn => "简体中文",
            Locale::EnUs => "English",
            Locale::PtBr => "Português (Brasil)",
        };
        let pref_str = match locale_pref {
            LocalePreference::System => "system",
            LocalePreference::ZhCn => "zh-CN",
            LocalePreference::EnUs => "en-US",
            LocalePreference::PtBr => "pt-BR",
        };
        let lang_opts = vec![
            SelectOption::new("system", t("跟随系统")),
            SelectOption::new("zh-CN", "简体中文"),
            SelectOption::new("en-US", "English"),
            SelectOption::new("pt-BR", "Português (Brasil)"),
        ];

        let lang_card = titled_card(
            pal,
            t("语言"),
            None,
            setting_row(
                pal,
                false,
                t("界面语言"),
                Some(tf(
                    "默认跟随操作系统；不支持的系统语言使用英文。当前：{language}",
                    &[("language", cur_lang_name)],
                )),
                Select::new("settings-lang-select", pref_str, lang_opts)
                    .width(px(196.0))
                    .menu_width(px(196.0))
                    .anchor_right()
                    .on_change(move |val, _, cx| {
                        let pref = match val.as_str() {
                            "zh-CN" => LocalePreference::ZhCn,
                            "en-US" => LocalePreference::EnUs,
                            "pt-BR" => LocalePreference::PtBr,
                            _ => LocalePreference::System,
                        };
                        app_loc.update(cx, |s, cx| s.set_locale(pref, cx));
                    }),
            ),
        );

        let p_auto = cx.entity();
        let app_auto = self.app_state.clone();
        let app_silent = self.app_state.clone();
        let app_dock = self.app_state.clone();
        let upd_btn = self.update_state.clone();
        let app_upd_toast = self.app_state.clone();

        let lifecycle_card = titled_card(
            pal,
            t("应用设置"),
            None,
            v_flex()
                .child(setting_row(
                    pal,
                    false,
                    t("开机启动"),
                    Some(t("登录系统后自动启动 Cursor BYOK。")),
                    Toggle::new("sw-autostart", self.autostart_enabled).on_change(
                        move |enabled, _, cx| match autostart::set_enabled(enabled) {
                            Ok(()) => {
                                let actual = autostart::is_enabled();
                                p_auto.update(cx, |pg, cx| {
                                    pg.autostart_enabled = actual;
                                    cx.notify();
                                });
                                app_auto.update(cx, |s, cx| {
                                    s.toast_success(
                                        if enabled {
                                            t("已开启开机启动")
                                        } else {
                                            t("已关闭开机启动")
                                        },
                                        cx,
                                    );
                                });
                            }
                            Err(err) => {
                                app_auto.update(cx, |s, cx| s.toast_error(err, cx));
                            }
                        },
                    ),
                ))
                .when(self.autostart_enabled, |el| {
                    el.child(setting_row(
                        pal,
                        true,
                        t("静默启动"),
                        Some(t("开机启动时不显示主窗口，仅保留系统托盘图标。")),
                        Toggle::new("sw-silent-start", desktop.silent_start).on_change(
                            move |enabled, _, cx| {
                                let next = DesktopSettings {
                                    silent_start: enabled,
                                    ..desktop
                                };
                                save_desktop_settings(&app_silent, next, cx);
                            },
                        ),
                    ))
                })
                .when(cfg!(target_os = "macos"), |el| {
                    el.child(setting_row(
                        pal,
                        true,
                        t("在 Dock 栏显示"),
                        Some(t("关闭后隐藏 Dock 栏图标，仍可通过菜单栏图标打开应用。")),
                        Toggle::new("sw-dock-visible", desktop.show_dock_icon).on_change(
                            move |visible, _, cx| {
                                cx.global::<DesktopRuntime>().set_show_dock_icon(visible);
                                macos_dock::set_dock_icon_visible(visible, true);
                                let next = DesktopSettings {
                                    show_dock_icon: visible,
                                    ..desktop
                                };
                                save_desktop_settings(&app_dock, next, cx);
                            },
                        ),
                    ))
                })
                .child(setting_row(
                    pal,
                    true,
                    t("软件更新"),
                    Some(match &avail_ver {
                        Some(v) => tf("版本 {version} 可以安装", &[("version", v)]),
                        None => tf(
                            "当前版本 {version}",
                            &[("version", env!("CARGO_PKG_VERSION"))],
                        ),
                    }),
                    if avail_ver.is_some() {
                        Btn::primary("settings-install-upd", t("下载并安装"))
                            .small()
                            .disabled(installing)
                            .on_click(move |_, _, cx| {
                                upd_btn.update(cx, |u, cx| u.open_dialog(cx));
                            })
                            .into_any_element()
                    } else {
                        Btn::secondary(
                            "settings-check-upd",
                            if checking {
                                t("检查中…")
                            } else {
                                t("检查更新")
                            },
                        )
                        .small()
                        .disabled(checking)
                        .on_click(move |_, _, cx| {
                            upd_btn.update(cx, |u, cx| u.check_now(true, cx));
                            let _ = &app_upd_toast;
                        })
                        .into_any_element()
                    },
                )),
        );

        v_flex()
            .gap(px(16.0))
            .child(theme_card)
            .child(lang_card)
            .child(lifecycle_card)
    }

    fn render_network_section(&self, pal: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.app_state.read(cx);
        let ports = s.ports;
        let proxy = s.proxy.clone();
        let saved_ext = s.external_api.clone();

        // 1. Ports card
        let p_edit_ports = cx.entity();
        let p_cancel_ports = cx.entity();
        let p_save_ports = cx.entity();
        let app_save_ports = self.app_state.clone();

        let ports_action =
            if self.editing_ports {
                h_flex()
                    .gap(px(8.0))
                    .child(Btn::secondary("ports-cancel", t("取消")).small().on_click(
                        move |_, window, cx| {
                            p_cancel_ports.update(cx, |pg, cx| {
                                let pts = pg.app_state.read(cx).ports;
                                pg.proxy_port_input.update(cx, |i, cx| {
                                    i.set_value(pts.proxy_port.to_string(), window, cx)
                                });
                                pg.service_port_input.update(cx, |i, cx| {
                                    i.set_value(pts.service_port.to_string(), window, cx)
                                });
                                pg.editing_ports = false;
                                cx.notify();
                            });
                        },
                    ))
                    .child(Btn::primary("ports-save", t("保存")).small().on_click(
                        move |_, _, cx| {
                            save_ports_action(&p_save_ports, &app_save_ports, cx);
                        },
                    ))
                    .into_any_element()
            } else {
                text_action_btn(pal, "ports-edit", t("编辑"), move |_, cx| {
                    p_edit_ports.update(cx, |pg, cx| {
                        pg.editing_ports = true;
                        cx.notify();
                    });
                })
                .into_any_element()
            };

        let ports_body =
            v_flex()
                .p(px(16.0))
                .px(px(18.0))
                .gap(px(14.0))
                .child(if self.editing_ports {
                    h_flex()
                        .gap(px(12.0))
                        .child(div().flex_1().child(form_field(
                            pal,
                            t("代理端口"),
                            Some(SharedString::from(t(
                                "Cursor 使用的本地代理端口；填写 0 时启动时随机选择。",
                            ))),
                            text_input(&self.proxy_port_input),
                        )))
                        .child(div().flex_1().child(form_field(
                            pal,
                            t("服务端口"),
                            Some(SharedString::from(t(
                                "桌面前端连接的本地管理服务端口；填写 0 时启动时随机选择。",
                            ))),
                            text_input(&self.service_port_input),
                        )))
                        .into_any_element()
                } else {
                    h_flex()
                        .gap(px(12.0))
                        .child(port_value_box(
                            pal,
                            t("代理端口"),
                            ports.proxy_port.to_string(),
                        ))
                        .child(port_value_box(
                            pal,
                            t("服务端口"),
                            ports.service_port.to_string(),
                        ))
                        .into_any_element()
                })
                .child(div().text_size(FONT_XS).text_color(pal.fg_muted).child(
                    SharedString::from(t(
                        "端口被占用时会自动选择新的随机端口并保存。修改后需要重启软件才会生效。",
                    )),
                ));

        let ports_card = titled_card(pal, t("端口设置"), Some(ports_action), ports_body);

        // 2. Outbound proxy card
        let p_edit_proxy = cx.entity();
        let p_cancel_proxy = cx.entity();
        let p_save_proxy = cx.entity();
        let app_save_proxy = self.app_state.clone();
        let p_mode = cx.entity();
        let p_auth = cx.entity();

        let proxy_action =
            if self.editing_proxy {
                h_flex()
                    .gap(px(8.0))
                    .child(Btn::secondary("proxy-cancel", t("取消")).small().on_click(
                        move |_, window, cx| {
                            p_cancel_proxy.update(cx, |pg, cx| {
                                let pr = pg.app_state.read(cx).proxy.clone();
                                pg.outbound_mode = pr.mode;
                                pg.outbound_auth = pr.auth_enabled;
                                pg.outbound_addr_input
                                    .update(cx, |i, cx| i.set_value(pr.address, window, cx));
                                pg.outbound_user_input
                                    .update(cx, |i, cx| i.set_value(pr.username, window, cx));
                                pg.outbound_pass_input
                                    .update(cx, |i, cx| i.set_value("", window, cx));
                                pg.editing_proxy = false;
                                cx.notify();
                            });
                        },
                    ))
                    .child(Btn::primary("proxy-save", t("保存")).small().on_click(
                        move |_, _, cx| {
                            save_proxy_action(&p_save_proxy, &app_save_proxy, cx);
                        },
                    ))
                    .into_any_element()
            } else {
                text_action_btn(pal, "proxy-edit", t("编辑"), move |_, cx| {
                    p_edit_proxy.update(cx, |pg, cx| {
                        pg.editing_proxy = true;
                        cx.notify();
                    });
                })
                .into_any_element()
            };

        let proxy_body = if self.editing_proxy {
            let mode_opts = vec![
                SelectOption::new("default", t("默认")),
                SelectOption::new("custom", t("自定义")),
            ];
            v_flex()
                .p(px(16.0))
                .px(px(18.0))
                .gap(px(12.0))
                .child(kv_control_row(
                    pal,
                    t("代理方式"),
                    Select::new(
                        "proxy-mode-select",
                        match self.outbound_mode {
                            ProxyMode::Default => "default",
                            ProxyMode::Custom => "custom",
                        },
                        mode_opts,
                    )
                    .width(px(220.0))
                    .anchor_right()
                    .on_change(move |val, _, cx| {
                        p_mode.update(cx, |pg, cx| {
                            pg.outbound_mode = if val == "custom" {
                                ProxyMode::Custom
                            } else {
                                ProxyMode::Default
                            };
                            cx.notify();
                        });
                    }),
                ))
                .when(self.outbound_mode == ProxyMode::Custom, |el| {
                    el.child(kv_control_row(
                        pal,
                        t("代理地址"),
                        div()
                            .w(px(280.0))
                            .child(text_input(&self.outbound_addr_input)),
                    ))
                    .child(kv_control_row(
                        pal,
                        t("认证"),
                        Checkbox::new("proxy-auth-chk")
                            .checked(self.outbound_auth)
                            .label(t("代理需要认证"))
                            .on_click(move |checked, _, cx| {
                                let next = *checked;
                                p_auth.update(cx, |pg, cx| {
                                    pg.outbound_auth = next;
                                    cx.notify();
                                });
                            }),
                    ))
                    .when(self.outbound_auth, |el| {
                        el.child(kv_control_row(
                            pal,
                            t("用户名"),
                            div()
                                .w(px(240.0))
                                .child(text_input(&self.outbound_user_input)),
                        ))
                        .child(kv_control_row(
                            pal,
                            t("密码"),
                            div()
                                .w(px(240.0))
                                .child(text_input(&self.outbound_pass_input).mask_toggle()),
                        ))
                    })
                })
                .into_any_element()
        } else {
            v_flex()
                .p(px(16.0))
                .px(px(18.0))
                .gap(px(10.0))
                .child(kv_text_row(
                    pal,
                    t("代理方式"),
                    match proxy.mode {
                        ProxyMode::Default => t("默认"),
                        ProxyMode::Custom => t("自定义"),
                    },
                ))
                .when(proxy.mode == ProxyMode::Custom, |el| {
                    el.child(kv_text_row(pal, t("代理地址"), proxy.address.clone()))
                        .child(kv_text_row(
                            pal,
                            t("认证"),
                            if proxy.auth_enabled {
                                t("已启用")
                            } else {
                                t("未启用")
                            },
                        ))
                })
                .into_any_element()
        };

        let proxy_card = titled_card(pal, t("代理设置"), Some(proxy_action), proxy_body);

        // 3. External API card
        let cur_ext_key = self.ext_api_key_input.read(cx).unmask_value().to_string();
        let ext_changed =
            saved_ext.enabled != self.ext_api_enabled || saved_ext.api_key != cur_ext_key.trim();
        let p_ext_sw = cx.entity();
        let p_ext_save = cx.entity();
        let app_ext_save = self.app_state.clone();
        let base_addr = format!("http://127.0.0.1:{}/byok/v1", ports.service_port);

        let ext_card = titled_card(
            pal,
            t("外部 API"),
            Some(
                Btn::primary("ext-api-save", t("保存"))
                    .small()
                    .disabled(!ext_changed)
                    .on_click(move |_, _, cx| {
                        save_external_api_action(&p_ext_save, &app_ext_save, cx);
                    })
                    .into_any_element(),
            ),
            v_flex()
                .p(px(16.0))
                .px(px(18.0))
                .gap(px(14.0))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap(px(16.0))
                        .child(
                            v_flex()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(FONT_XS)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(SharedString::from(t("开启外部 API"))),
                                )
                                .child(div().text_size(FONT_XS).text_color(pal.fg_muted).child(
                                    SharedString::from(t(
                                        "允许本机应用使用密钥调用已配置的模型，包括插件模型。",
                                    )),
                                )),
                        )
                        .child(
                            Toggle::new("ext-api-toggle", self.ext_api_enabled).on_change(
                                move |next, _, cx| {
                                    p_ext_sw.update(cx, |pg, cx| {
                                        pg.ext_api_enabled = next;
                                        cx.notify();
                                    });
                                },
                            ),
                        ),
                )
                .child(form_field(
                    pal,
                    t("API 密钥"),
                    Some(SharedString::from(t(
                        "开启后，所有外部请求都必须提供此密钥。",
                    ))),
                    text_input(&self.ext_api_key_input).mask_toggle(),
                ))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(RADIUS_CONTROL)
                        .bg(pal.bg_surface_elevated)
                        .border_1()
                        .border_color(pal.border_hairline)
                        .child(
                            div()
                                .text_size(FONT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .child(SharedString::from(t("基础地址"))),
                        )
                        .child(
                            div()
                                .font_family(CODE_FONT)
                                .text_size(FONT_2XS)
                                .text_color(pal.fg_muted)
                                .child(SharedString::from(base_addr)),
                        ),
                ),
        );

        v_flex()
            .gap(px(16.0))
            .child(ports_card)
            .child(proxy_card)
            .child(ext_card)
    }

    fn render_cursor_section(&self, pal: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.app_state.read(cx);
        let tab = s.tab.clone();
        let commit = s.commit.clone();

        // 1. TAB Settings
        let p_edit_tab = cx.entity();
        let p_cancel_tab = cx.entity();
        let p_save_tab = cx.entity();
        let app_save_tab = self.app_state.clone();
        let p_tab_mode = cx.entity();

        let tab_action = if self.editing_tab {
            h_flex()
                .gap(px(8.0))
                .child(Btn::secondary("tab-cancel", t("取消")).small().on_click(
                    move |_, window, cx| {
                        p_cancel_tab.update(cx, |pg, cx| {
                            let tb = pg.app_state.read(cx).tab.clone();
                            pg.tab_mode = tb.mode;
                            pg.tab_addr_input
                                .update(cx, |i, cx| i.set_value(tb.address, window, cx));
                            pg.editing_tab = false;
                            cx.notify();
                        });
                    },
                ))
                .child(
                    Btn::primary("tab-save", t("保存"))
                        .small()
                        .on_click(move |_, _, cx| {
                            save_tab_action(&p_save_tab, &app_save_tab, cx);
                        }),
                )
                .into_any_element()
        } else {
            text_action_btn(pal, "tab-edit", t("编辑"), move |_, cx| {
                p_edit_tab.update(cx, |pg, cx| {
                    pg.editing_tab = true;
                    cx.notify();
                });
            })
            .into_any_element()
        };

        let tab_mode_label = |m: TabMode| match m {
            TabMode::Public => t("使用公益服务"),
            TabMode::Direct => t("直连"),
            TabMode::Custom => t("自定义"),
        };

        let tab_body = if self.editing_tab {
            let opts = vec![
                SelectOption::new("public", t("使用公益服务")),
                SelectOption::new("direct", t("直连")),
                SelectOption::new("custom", t("自定义")),
            ];
            v_flex()
                .p(px(16.0))
                .px(px(18.0))
                .gap(px(12.0))
                .child(kv_control_row(
                    pal,
                    t("TAB 选择"),
                    Select::new(
                        "tab-mode-select",
                        match self.tab_mode {
                            TabMode::Public => "public",
                            TabMode::Direct => "direct",
                            TabMode::Custom => "custom",
                        },
                        opts,
                    )
                    .width(px(220.0))
                    .anchor_right()
                    .on_change(move |val, _, cx| {
                        p_tab_mode.update(cx, |pg, cx| {
                            pg.tab_mode = match val.as_str() {
                                "direct" => TabMode::Direct,
                                "custom" => TabMode::Custom,
                                _ => TabMode::Public,
                            };
                            cx.notify();
                        });
                    }),
                ))
                .when(self.tab_mode == TabMode::Custom, |el| {
                    el.child(kv_control_row(
                        pal,
                        t("TAB 服务地址"),
                        div().w(px(280.0)).child(text_input(&self.tab_addr_input)),
                    ))
                })
                .into_any_element()
        } else {
            v_flex()
                .p(px(16.0))
                .px(px(18.0))
                .gap(px(10.0))
                .child(kv_text_row(pal, t("TAB 选择"), tab_mode_label(tab.mode)))
                .when(tab.mode == TabMode::Custom, |el| {
                    el.child(kv_text_row(pal, t("TAB 服务地址"), tab.address))
                })
                .into_any_element()
        };

        let tab_card = titled_card(pal, t("TAB 设置"), Some(tab_action), tab_body);

        // 2. Commit Model Settings
        let mut commit_opts = vec![SelectOption::new("", t("直连")).group("Cursor")];
        commit_opts.extend(build_model_select_options(&s.models, &s.plugins));

        let commit_label = if commit.model_id.is_empty() {
            t("直连")
        } else {
            resolve_model_label(&commit.model_id, &s.models, &s.plugins)
        };

        let p_prompt_open = cx.entity();
        let p_edit_commit = cx.entity();
        let p_cancel_commit = cx.entity();
        let p_save_commit = cx.entity();
        let app_save_commit = self.app_state.clone();
        let p_sel_commit = cx.entity();

        let commit_action =
            if self.editing_commit {
                h_flex()
                    .gap(px(8.0))
                    .child(Btn::secondary("commit-cancel", t("取消")).small().on_click(
                        move |_, _, cx| {
                            p_cancel_commit.update(cx, |pg, cx| {
                                pg.commit_model_id = pg.app_state.read(cx).commit.model_id.clone();
                                pg.editing_commit = false;
                                cx.notify();
                            });
                        },
                    ))
                    .child(Btn::primary("commit-save", t("保存")).small().on_click(
                        move |_, _, cx| {
                            save_commit_action(&p_save_commit, &app_save_commit, false, cx);
                        },
                    ))
                    .into_any_element()
            } else {
                h_flex()
                    .gap(px(8.0))
                    .child(text_action_btn(
                        pal,
                        "commit-prompt-btn",
                        t("提示词设置"),
                        move |window, cx| {
                            p_prompt_open.update(cx, |pg, cx| {
                                let cm = pg.app_state.read(cx).commit.clone();
                                let loc = CommitPromptLocale::from_interface_language(
                                    current_locale().code(),
                                );
                                let txt = if cm.prompt.trim().is_empty() {
                                    loc.default_prompt().to_owned()
                                } else {
                                    cm.prompt
                                };
                                pg.commit_prompt_input
                                    .update(cx, |i, cx| i.set_value(txt, window, cx));
                                pg.commit_prompt_open = true;
                                cx.notify();
                            });
                        },
                    ))
                    .child(text_action_btn(
                        pal,
                        "commit-edit-btn",
                        t("编辑"),
                        move |_, cx| {
                            p_edit_commit.update(cx, |pg, cx| {
                                pg.commit_model_id = pg.app_state.read(cx).commit.model_id.clone();
                                pg.editing_commit = true;
                                cx.notify();
                            });
                        },
                    ))
                    .into_any_element()
            };

        let commit_body = v_flex()
            .p(px(16.0))
            .px(px(18.0))
            .child(if self.editing_commit {
                kv_control_row(
                    pal,
                    t("生成模型"),
                    Select::new(
                        "commit-model-sel",
                        self.commit_model_id.clone(),
                        commit_opts,
                    )
                    .width(px(260.0))
                    .menu_width(px(280.0))
                    .anchor_right()
                    .on_change(move |val, _, cx| {
                        p_sel_commit.update(cx, |pg, cx| {
                            pg.commit_model_id = val;
                            cx.notify();
                        });
                    }),
                )
                .into_any_element()
            } else {
                kv_text_row(pal, t("生成模型"), commit_label).into_any_element()
            });

        let commit_card = titled_card(
            pal,
            t("Commit 提交代码模型设置"),
            Some(commit_action),
            commit_body,
        );

        // 3. Legacy Import Card
        let p_imp = cx.entity();
        let app_imp = self.app_state.clone();
        let import_card = titled_card(
            pal,
            t("导入"),
            None,
            setting_row(
                pal,
                false,
                t("旧版配置"),
                Some(t(
                    "从本机旧版配置读取模型；确认前会显示新增和已存在的模型。",
                )),
                Btn::secondary(
                    "settings-legacy-import-btn",
                    if self.legacy_busy {
                        t("读取中…")
                    } else {
                        t("查看并导入")
                    },
                )
                .small()
                .disabled(self.legacy_busy)
                .on_click(move |_, _, cx| {
                    preview_legacy_in_settings(&p_imp, &app_imp, cx);
                }),
            ),
        );

        v_flex()
            .gap(px(16.0))
            .child(tab_card)
            .child(commit_card)
            .child(import_card)
    }

    fn render_observability_section(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let s = self.app_state.read(cx);
        let detailed = s.observability.detailed;
        let storage = s.storage;
        let app_obs = self.app_state.clone();
        let p_clear = cx.entity();

        let obs_card = titled_card(
            pal,
            t("调用观测"),
            None,
            setting_row(
                pal,
                false,
                t("详细模式"),
                Some(t("额外保存完整请求和流响应；默认只保存时间、状态与用量。")),
                Checkbox::new("obs-detailed-chk")
                    .checked(detailed)
                    .on_click(move |checked, _, cx| {
                        set_observability_action(&app_obs, *checked, cx);
                    }),
            ),
        );

        let storage_sub = match storage {
            Some(st) => tf(
                "调用记录 {calls} 条 · 追踪记录 {traces} 条",
                &[
                    ("calls", &st.call_count.to_string()),
                    ("traces", &st.trace_count.to_string()),
                ],
            ),
            None => t("计算中…"),
        };

        let storage_card = titled_card(
            pal,
            t("存储管理"),
            None,
            setting_row(
                pal,
                false,
                t("统计数据"),
                Some(storage_sub),
                text_action_btn(
                    pal,
                    "open-clear-storage",
                    t("清理存储空间"),
                    move |_, cx| {
                        p_clear.update(cx, |pg, cx| {
                            pg.clear_scope = ClearScope::Details;
                            pg.confirm_clear = true;
                            cx.notify();
                        });
                    },
                ),
            ),
        );

        v_flex().gap(px(16.0)).child(obs_card).child(storage_card)
    }

    fn render_pricing_section(&self, pal: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let pricing = self.app_state.read(cx).pricing;
        let p_edit = cx.entity();
        let p_reset = cx.entity();
        let p_cancel = cx.entity();
        let p_save = cx.entity();
        let app_save = self.app_state.clone();

        let action = if self.editing_pricing {
            h_flex()
                .gap(px(8.0))
                .child(
                    Btn::secondary("pricing-reset", t("恢复默认"))
                        .small()
                        .on_click(move |_, window, cx| {
                            p_reset.update(cx, |pg, cx| {
                                let def = TokenPricingSettings::default();
                                pg.price_in_input.update(cx, |i, cx| {
                                    i.set_value(def.input_per_million.to_string(), window, cx)
                                });
                                pg.price_out_input.update(cx, |i, cx| {
                                    i.set_value(def.output_per_million.to_string(), window, cx)
                                });
                                pg.price_cache_read_input.update(cx, |i, cx| {
                                    i.set_value(def.cache_read_per_million.to_string(), window, cx)
                                });
                                pg.price_cache_write_input.update(cx, |i, cx| {
                                    i.set_value(def.cache_write_per_million.to_string(), window, cx)
                                });
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Btn::secondary("pricing-cancel", t("取消"))
                        .small()
                        .on_click(move |_, window, cx| {
                            p_cancel.update(cx, |pg, cx| {
                                let pr = pg.app_state.read(cx).pricing;
                                pg.price_in_input.update(cx, |i, cx| {
                                    i.set_value(pr.input_per_million.to_string(), window, cx)
                                });
                                pg.price_out_input.update(cx, |i, cx| {
                                    i.set_value(pr.output_per_million.to_string(), window, cx)
                                });
                                pg.price_cache_read_input.update(cx, |i, cx| {
                                    i.set_value(pr.cache_read_per_million.to_string(), window, cx)
                                });
                                pg.price_cache_write_input.update(cx, |i, cx| {
                                    i.set_value(pr.cache_write_per_million.to_string(), window, cx)
                                });
                                pg.editing_pricing = false;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Btn::primary("pricing-save", t("保存"))
                        .small()
                        .on_click(move |_, _, cx| {
                            save_pricing_action(&p_save, &app_save, cx);
                        }),
                )
                .into_any_element()
        } else {
            text_action_btn(pal, "pricing-edit", t("编辑"), move |_, cx| {
                p_edit.update(cx, |pg, cx| {
                    pg.editing_pricing = true;
                    cx.notify();
                });
            })
            .into_any_element()
        };

        let body = v_flex()
            .p(px(16.0))
            .px(px(18.0))
            .gap(px(12.0))
            .child(
                div()
                    .text_size(FONT_XS)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(t(
                        "用于首页价值估算的 Token 单价，单位：美元 / 百万 Token。",
                    ))),
            )
            .child(if self.editing_pricing {
                v_flex()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .gap(px(12.0))
                            .child(div().flex_1().child(form_field(
                                pal,
                                t("输入价格（$/1M）"),
                                None,
                                text_input(&self.price_in_input),
                            )))
                            .child(div().flex_1().child(form_field(
                                pal,
                                t("输出价格（$/1M）"),
                                None,
                                text_input(&self.price_out_input),
                            ))),
                    )
                    .child(
                        h_flex()
                            .gap(px(12.0))
                            .child(div().flex_1().child(form_field(
                                pal,
                                t("缓存读取价格（$/1M）"),
                                None,
                                text_input(&self.price_cache_read_input),
                            )))
                            .child(div().flex_1().child(form_field(
                                pal,
                                t("缓存写入价格（$/1M）"),
                                None,
                                text_input(&self.price_cache_write_input),
                            ))),
                    )
                    .into_any_element()
            } else {
                v_flex()
                    .gap(px(10.0))
                    .child(kv_text_row(
                        pal,
                        t("输入价格（$/1M）"),
                        format!("${}", pricing.input_per_million),
                    ))
                    .child(kv_text_row(
                        pal,
                        t("输出价格（$/1M）"),
                        format!("${}", pricing.output_per_million),
                    ))
                    .child(kv_text_row(
                        pal,
                        t("缓存读取价格（$/1M）"),
                        format!("${}", pricing.cache_read_per_million),
                    ))
                    .child(kv_text_row(
                        pal,
                        t("缓存写入价格（$/1M）"),
                        format!("${}", pricing.cache_write_per_million),
                    ))
                    .into_any_element()
            });

        titled_card(pal, t("Token 定价"), Some(action), body)
    }

    fn render_commit_prompt_modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p_close = cx.entity();
        let p_reset = cx.entity();
        let p_save = cx.entity();
        let app_save = self.app_state.clone();

        Modal::new("commit-prompt-modal", t("提示词设置"))
            .wide()
            .full_height()
            .body(Textarea::new(&self.commit_prompt_input).h(px(420.0)))
            .footer(
                Btn::secondary("cp-cancel", t("取消")).on_click(move |_, _, cx| {
                    p_close.update(cx, |pg, cx| {
                        pg.commit_prompt_open = false;
                        cx.notify();
                    });
                }),
            )
            .footer(
                Btn::secondary("cp-reset", t("恢复默认")).on_click(move |_, window, cx| {
                    p_reset.update(cx, |pg, cx| {
                        let loc =
                            CommitPromptLocale::from_interface_language(current_locale().code());
                        pg.commit_prompt_input.update(cx, |i, cx| {
                            i.set_value(loc.default_prompt().to_owned(), window, cx)
                        });
                    });
                }),
            )
            .footer(
                Btn::primary("cp-save", t("保存")).on_click(move |_, _, cx| {
                    save_commit_action(&p_save, &app_save, true, cx);
                }),
            )
    }

    fn render_clear_storage_modal(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_all = self.clear_scope == ClearScope::All;
        let title = if is_all {
            t("确定要清理全部统计数据吗？")
        } else {
            t("确定要清理详细记录吗？")
        };
        let desc = if is_all {
            t(
                "所有调用汇总、详细内容和追踪记录都会被删除。模型配置、CA 和应用设置不会受到影响，此操作无法撤销。",
            )
        } else {
            t("仅删除请求、响应和追踪附件等详细内容，保留调用汇总、统计指标和配置。")
        };
        let scope_opts = vec![
            SelectOption::new("details", t("仅清理详细记录")),
            SelectOption::new("all", t("清理全部统计数据")),
        ];
        let p_scope = cx.entity();
        let p_cancel = cx.entity();
        let p_ok = cx.entity();
        let app_ok = self.app_state.clone();
        let busy = self.clearing_storage;

        Modal::new("clear-storage-modal", title)
            .compact()
            .body(
                v_flex()
                    .gap(px(10.0))
                    .child(
                        Select::new(
                            "clear-scope-select",
                            if is_all { "all" } else { "details" },
                            scope_opts,
                        )
                        .on_change(move |val, _, cx| {
                            p_scope.update(cx, |pg, cx| {
                                pg.clear_scope = if val == "all" {
                                    ClearScope::All
                                } else {
                                    ClearScope::Details
                                };
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        div()
                            .text_size(FONT_XS)
                            .text_color(pal.fg_muted)
                            .child(SharedString::from(desc)),
                    ),
            )
            .footer(
                Btn::secondary("clear-st-cancel", t("取消"))
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        p_cancel.update(cx, |pg, cx| {
                            pg.confirm_clear = false;
                            cx.notify();
                        });
                    }),
            )
            .footer(
                Btn::primary("clear-st-ok", t("确认清理"))
                    .danger()
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        p_ok.update(cx, |pg, cx| {
                            pg.clearing_storage = true;
                            cx.notify();
                        });
                        clear_storage_action(&p_ok, &app_ok, is_all, cx);
                    }),
            )
    }

    fn render_legacy_modal(
        &self,
        pal: &Palette,
        prev: LegacyModelImportPreview,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p_close = cx.entity();
        let p_ok = cx.entity();
        let app_ok = self.app_state.clone();
        let busy = self.legacy_busy;
        Modal::new("settings-legacy-modal", t("导入旧版配置"))
            .compact()
            .body(
                v_flex()
                    .gap(px(8.0))
                    .child(div().text_size(FONT_XS).text_color(pal.fg_muted).child(
                        SharedString::from(format!(
                            "共发现 {} 个模型（新增 {} 个，已存在 {} 个）",
                            prev.total, prev.new_models, prev.existing_models
                        )),
                    ))
                    .children(prev.models.into_iter().take(10).map(|item| {
                        h_flex()
                            .justify_between()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(pal.bg_surface_elevated)
                            .text_size(FONT_2XS)
                            .child(SharedString::from(item.display_name))
                            .child(
                                div()
                                    .font_family(CODE_FONT)
                                    .text_color(pal.fg_muted)
                                    .child(SharedString::from(item.model_id)),
                            )
                    })),
            )
            .footer(
                Btn::secondary("set-leg-cancel", t("取消")).on_click(move |_, _, cx| {
                    p_close.update(cx, |pg, cx| {
                        pg.legacy_preview = None;
                        cx.notify();
                    });
                }),
            )
            .footer(
                Btn::primary("set-leg-ok", t("导入"))
                    .disabled(busy || prev.new_models == 0)
                    .on_click(move |_, _, cx| {
                        execute_legacy_in_settings(&p_ok, &app_ok, cx);
                    }),
            )
    }
}

fn theme_preview_card(
    pal: &Palette,
    id: &'static str,
    dark_preview: bool,
    selected: bool,
    title: String,
    subtitle: String,
    on_click: impl Fn(&mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let p = *pal;
    let (canvas_bg, bar_bg, panel_bg, panel_bd) = if dark_preview {
        (rgb(0x09090b), rgb(0x23262d), rgb(0x111215), rgb(0x23262c))
    } else {
        (rgb(0xf4f4f5), rgb(0x18181b), rgb(0xffffff), rgb(0xd4d4d8))
    };

    h_flex()
        .id(id)
        .flex_1()
        .min_w_0()
        .p(px(12.0))
        .gap(px(14.0))
        .items_center()
        .rounded(px(10.0))
        .border_1()
        .cursor_pointer()
        .map(|el| {
            if selected {
                el.bg(p.accent_soft).border_color(p.accent)
            } else {
                el.bg(p.bg_surface_elevated)
                    .border_color(p.border_hairline)
                    .hover(move |s| s.border_color(p.border_strong))
            }
        })
        .on_click(move |_, _, cx| on_click(cx))
        .child(
            v_flex()
                .w(px(56.0))
                .h(px(38.0))
                .flex_none()
                .p(px(5.0))
                .gap(px(4.0))
                .rounded(px(7.0))
                .bg(canvas_bg)
                .border_1()
                .border_color(p.border_hairline)
                .child(
                    div()
                        .w(px(26.0))
                        .h(px(6.0))
                        .mx_auto()
                        .rounded_full()
                        .bg(bar_bg),
                )
                .child(
                    div()
                        .flex_1()
                        .rounded(px(4.0))
                        .bg(panel_bg)
                        .border_1()
                        .border_color(panel_bd),
                ),
        )
        .child(
            v_flex()
                .min_w_0()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(FONT_XS)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.fg_primary)
                        .child(SharedString::from(title)),
                )
                .child(
                    div()
                        .text_size(FONT_2XS)
                        .text_color(p.fg_muted)
                        .child(SharedString::from(subtitle)),
                ),
        )
}

fn setting_row(
    pal: &Palette,
    top_border: bool,
    title: String,
    subtitle: Option<String>,
    control: impl IntoElement,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .px(px(18.0))
        .py(px(14.0))
        .gap(px(20.0))
        .items_center()
        .justify_between()
        .when(top_border, |el| {
            el.border_t_1().border_color(pal.border_hairline)
        })
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(FONT_XS)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.fg_primary)
                        .child(SharedString::from(title)),
                )
                .when_some(subtitle, |el, sub| {
                    el.child(
                        div()
                            .text_size(FONT_XS)
                            .text_color(pal.fg_muted)
                            .child(SharedString::from(sub)),
                    )
                }),
        )
        .child(control)
}

fn kv_text_row(pal: &Palette, label: String, value: String) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .text_size(FONT_XS)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.fg_primary)
                .child(SharedString::from(label)),
        )
        .child(
            div()
                .font_family(CODE_FONT)
                .text_size(FONT_XS)
                .text_color(pal.fg_muted)
                .child(SharedString::from(value)),
        )
}

fn kv_control_row(pal: &Palette, label: String, control: impl IntoElement) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .text_size(FONT_XS)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.fg_primary)
                .child(SharedString::from(label)),
        )
        .child(control)
}

fn port_value_box(pal: &Palette, label: String, value: String) -> impl IntoElement {
    h_flex()
        .flex_1()
        .min_h(px(36.0))
        .px(px(12.0))
        .rounded(RADIUS_CONTROL)
        .bg(pal.bg_surface_elevated)
        .border_1()
        .border_color(pal.border_hairline)
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(FONT_XS)
                .font_weight(FontWeight::SEMIBOLD)
                .child(SharedString::from(label)),
        )
        .child(
            div()
                .font_family(CODE_FONT)
                .text_size(FONT_XS)
                .child(SharedString::from(value)),
        )
}

fn text_action_btn(
    pal: &Palette,
    id: &'static str,
    label: String,
    on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let p = *pal;
    div()
        .id(id)
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .text_size(FONT_XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.accent_text)
        .cursor_pointer()
        .hover(move |s| s.bg(p.accent_soft))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(SharedString::from(label))
}

fn save_desktop_settings(
    app_state: &Entity<AppState>,
    settings: DesktopSettings,
    cx: &mut gpui_kit::App,
) {
    app_state.update(cx, |s, cx| {
        s.desktop_settings = settings;
        cx.notify();
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .set_desktop_settings(settings)
            .await
            .map_err(|e| e.to_string())
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        if let Ok(Err(err)) = rx.await
            && let Some(app) = app_weak.upgrade()
        {
            app.update(cx, |s, cx| s.toast_error(err, cx));
        }
    })
    .detach();
}

fn save_ports_action(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    let (p_str, s_str) = {
        let p = page.read(cx);
        (
            p.proxy_port_input.read(cx).value().trim().to_owned(),
            p.service_port_input.read(cx).value().trim().to_owned(),
        )
    };
    let (Ok(proxy_port), Ok(service_port)) = (p_str.parse::<u16>(), s_str.parse::<u16>()) else {
        app_state.update(cx, |s, cx| s.toast_warning(t("端口号无效"), cx));
        return;
    };
    let settings = PortSettings {
        proxy_port,
        service_port,
    };
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control.set_ports(settings).await.map_err(|e| e.to_string())
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if res.is_ok()
            && let Some(p) = p_weak.upgrade()
        {
            p.update(cx, |pg, cx| {
                pg.editing_ports = false;
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(saved) => {
                    s.ports = saved;
                    s.toast_success(t("已保存"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn save_proxy_action(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    let input = {
        let p = page.read(cx);
        let pass_raw = p
            .outbound_pass_input
            .read(cx)
            .unmask_value()
            .trim()
            .to_owned();
        ProxySettingsInput {
            mode: p.outbound_mode,
            address: p.outbound_addr_input.read(cx).value().trim().to_owned(),
            auth_enabled: p.outbound_auth,
            username: p.outbound_user_input.read(cx).value().trim().to_owned(),
            password: (!pass_raw.is_empty()).then_some(pass_raw),
        }
    };
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .set_proxy_settings(input)
            .await
            .map_err(|e| e.to_string())
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if res.is_ok()
            && let Some(p) = p_weak.upgrade()
        {
            p.update(cx, |pg, cx| {
                pg.editing_proxy = false;
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(saved) => {
                    s.proxy = saved;
                    s.toast_success(t("已保存"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn save_external_api_action(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    let settings = {
        let p = page.read(cx);
        ExternalApiSettings {
            enabled: p.ext_api_enabled,
            api_key: p
                .ext_api_key_input
                .read(cx)
                .unmask_value()
                .trim()
                .to_owned(),
        }
    };
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .set_external_api_settings(settings)
            .await
            .map_err(|e| e.to_string())
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(saved) => {
                    s.external_api = saved;
                    s.toast_success(t("已保存"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn save_tab_action(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    let settings = {
        let p = page.read(cx);
        let addr = p.tab_addr_input.read(cx).value().trim().to_owned();
        if p.tab_mode == TabMode::Custom && addr.is_empty() {
            app_state.update(cx, |s, cx| s.toast_warning(t("请填写服务地址"), cx));
            return;
        }
        TabSettings {
            mode: p.tab_mode,
            address: addr,
        }
    };
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .set_tab_settings(settings)
            .await
            .map_err(|e| e.to_string())
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if res.is_ok()
            && let Some(p) = p_weak.upgrade()
        {
            p.update(cx, |pg, cx| {
                pg.editing_tab = false;
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(saved) => {
                    s.tab = saved;
                    s.toast_success(t("已保存"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn save_commit_action(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    from_prompt_modal: bool,
    cx: &mut gpui_kit::App,
) {
    let settings = {
        let p = page.read(cx);
        let loc = CommitPromptLocale::from_interface_language(current_locale().code());
        let raw_prompt = if from_prompt_modal {
            p.commit_prompt_input.read(cx).value().trim().to_owned()
        } else {
            p.app_state.read(cx).commit.prompt.clone()
        };
        let prompt = if raw_prompt == loc.default_prompt().trim() {
            String::new()
        } else {
            raw_prompt
        };
        let model_id = if from_prompt_modal {
            p.app_state.read(cx).commit.model_id.clone()
        } else {
            p.commit_model_id.clone()
        };
        CommitSettings {
            model_id,
            prompt,
            prompt_locale: loc,
        }
    };
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .set_commit_settings(settings)
            .await
            .map_err(|e| e.to_string())
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if res.is_ok()
            && let Some(p) = p_weak.upgrade()
        {
            p.update(cx, |pg, cx| {
                if from_prompt_modal {
                    pg.commit_prompt_open = false;
                } else {
                    pg.editing_commit = false;
                }
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(saved) => {
                    s.commit = saved;
                    s.toast_success(t("已保存"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn set_observability_action(app_state: &Entity<AppState>, detailed: bool, cx: &mut gpui_kit::App) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .set_observability(ObservabilitySettings { detailed })
            .await
            .map_err(|e| e.to_string())
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(saved) => {
                    s.observability = saved;
                    cx.notify();
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn clear_storage_action(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    all: bool,
    cx: &mut gpui_kit::App,
) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        let storage = if all {
            control.clear_all_statistics_storage().await
        } else {
            control.clear_statistics_storage().await
        }
        .map_err(|e| e.to_string())?;
        Ok::<_, String>(storage)
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |pg, cx| {
                pg.clearing_storage = false;
                pg.confirm_clear = false;
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(storage) => {
                    s.storage = Some(storage);
                    if all {
                        s.calls.clear();
                        s.refresh_overview(cx);
                    }
                    s.toast_success(t("已清空"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn save_pricing_action(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    let parsed = {
        let p = page.read(cx);
        let parse_f64 = |s: &Entity<InputState>| -> Result<f64, ()> {
            let v = s.read(cx).value().trim().parse::<f64>().map_err(|_| ())?;
            if v.is_finite() && v >= 0.0 {
                Ok(v)
            } else {
                Err(())
            }
        };
        (
            parse_f64(&p.price_in_input),
            parse_f64(&p.price_out_input),
            parse_f64(&p.price_cache_read_input),
            parse_f64(&p.price_cache_write_input),
        )
    };
    let (Ok(inp), Ok(out), Ok(cr), Ok(cw)) = parsed else {
        app_state.update(cx, |s, cx| s.toast_warning(t("单价格式无效"), cx));
        return;
    };
    let settings = TokenPricingSettings {
        input_per_million: inp,
        output_per_million: out,
        cache_read_per_million: cr,
        cache_write_per_million: cw,
    };
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .set_pricing_settings(settings)
            .await
            .map_err(|e| e.to_string())
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if res.is_ok()
            && let Some(p) = p_weak.upgrade()
        {
            p.update(cx, |pg, cx| {
                pg.editing_pricing = false;
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(saved) => {
                    s.pricing = saved;
                    s.refresh_overview(cx);
                    s.toast_success(t("已保存"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn preview_legacy_in_settings(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |pg, cx| {
        pg.legacy_busy = true;
        cx.notify();
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(|control| async move {
        control
            .preview_v0049_models()
            .await
            .map_err(|e| e.to_string())
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |pg, cx| {
                pg.legacy_busy = false;
                if let Ok(prev) = &res {
                    pg.legacy_preview = Some(prev.clone());
                }
                cx.notify();
            });
        }
        if let Err(err) = res
            && let Some(app) = app_weak.upgrade()
        {
            app.update(cx, |s, cx| s.toast_error(err, cx));
        }
    })
    .detach();
}

fn execute_legacy_in_settings(
    page: &Entity<SettingsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |pg, cx| {
        pg.legacy_busy = true;
        cx.notify();
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(|control| async move {
        let outcome = control
            .import_v0049_models()
            .await
            .map_err(|e| e.to_string())?;
        let models = control.models().await.unwrap_or_default();
        let default_id = control.default_model_id().await.ok().flatten();
        Ok::<_, String>((outcome, models, default_id))
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |pg, cx| {
                pg.legacy_busy = false;
                if res.is_ok() {
                    pg.legacy_preview = None;
                }
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok((outcome, models, default_id)) => {
                    s.models = models;
                    s.default_model_id = default_id;
                    if outcome.imported > 0 {
                        s.toast_success(t("导入成功"), cx);
                    } else {
                        s.toast_info(t("未发现旧配置"), cx);
                    }
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}
