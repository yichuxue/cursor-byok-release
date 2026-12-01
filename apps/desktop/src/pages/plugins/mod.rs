//! Plugin Management page (`插件配置`) ported 1:1 from
//! `features/plugins/{PluginManagementPage,PluginResourcePanels}.tsx`.
use std::time::Duration;

use cursor_server::plugin::{
    AddMethodDefinition, FORM_ADD_METHOD, FORM_FIELD_SECRET, OAuthBeginResponse, OAuthPollResponse,
    PluginDescriptor, PluginProviderDescriptor, PluginResourceDescriptor, PluginRuntimePhase,
    PluginRuntimeState, PluginRuntimeStatus, ResourceState, SNAPSHOT_CATALOG,
};
use gpui_kit::{
    Anchor, AppContext as _, ClipboardItem, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Window,
    component::{Selectable, h_flex, input::InputState, popover::Popover, v_flex},
    div,
    prelude::FluentBuilder as _,
    px, relative,
};

use crate::{
    format::{format_bytes, resolve_plugin_text},
    i18n::{t, tf},
    platform::terminal::open_external_url,
    runtime::DesktopRuntime,
    state::AppState,
    theme::{
        CODE_FONT, FONT_2XS, FONT_BASE, FONT_XS, Palette, RADIUS_CARD, RADIUS_CONTROL,
        RADIUS_OVERLAY, palette,
    },
    ui::{Btn, Modal, Toggle, brand_icon, card, form_field, page_frame, pill_badge, text_input},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelMode {
    Add,
    Settings,
}

struct FormMethodDraft {
    resource_type: String,
    method: AddMethodDefinition,
    fields: Vec<(String, String, bool, Entity<InputState>)>,
    saving: bool,
    error: Option<String>,
}

struct OAuthSessionState {
    method_id: String,
    loading: bool,
    session: Option<OAuthBeginResponse>,
    error: Option<String>,
}

struct ActivePluginPanel {
    plugin_id: String,
    mode: PanelMode,
    forms: Vec<FormMethodDraft>,
    oauth: Option<OAuthSessionState>,
}

pub struct ActionResultModal {
    pub title: String,
    pub description: Option<String>,
    pub body_json: String,
}

pub struct PluginsPage {
    app_state: Entity<AppState>,
    progress_open: bool,
    panel: Option<ActivePluginPanel>,
    busy_key: Option<String>,
    action_result: Option<ActionResultModal>,
    confirm_reset_plugin: Option<(String, String)>,
}

#[derive(IntoElement)]
struct MoreTrigger {
    id: gpui_kit::ElementId,
    open: bool,
}

impl Selectable for MoreTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl gpui_kit::RenderOnce for MoreTrigger {
    fn render(self, _window: &mut Window, cx: &mut gpui_kit::App) -> impl IntoElement {
        let p = crate::theme::current(cx);
        div()
            .id(self.id)
            .h(px(26.0))
            .px(px(9.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(if self.open {
                p.border_strong
            } else {
                p.border_hairline
            })
            .bg(p.bg_surface_elevated)
            .text_size(FONT_2XS)
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.fg_primary)
            .flex()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(p.list_hover).border_color(p.border_strong))
            .child(SharedString::from(t("更多")))
    }
}

impl PluginsPage {
    pub fn new(app_state: Entity<AppState>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&app_state, |_, _, cx| cx.notify()).detach();
        Self {
            app_state,
            progress_open: false,
            panel: None,
            busy_key: None,
            action_result: None,
            confirm_reset_plugin: None,
        }
    }

    fn open_panel(
        &mut self,
        plugin: &PluginDescriptor,
        mode: PanelMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut forms = Vec::new();
        if mode == PanelMode::Add {
            for res in &plugin.resources {
                for method in &res.add {
                    if method.method_type == FORM_ADD_METHOD {
                        let fields = method
                            .fields
                            .iter()
                            .map(|f| {
                                let lbl = resolve_plugin_text(&f.label);
                                let ph = resolve_plugin_text(&f.placeholder);
                                let secret = f.field_type == FORM_FIELD_SECRET;
                                let inp = cx.new(|cx| {
                                    InputState::new(window, cx).placeholder(ph).masked(secret)
                                });
                                (
                                    f.id.clone(),
                                    if lbl.is_empty() { f.id.clone() } else { lbl },
                                    secret,
                                    inp,
                                )
                            })
                            .collect();
                        forms.push(FormMethodDraft {
                            resource_type: res.resource_type.clone(),
                            method: method.clone(),
                            fields,
                            saving: false,
                            error: None,
                        });
                    }
                }
            }
        }
        self.panel = Some(ActivePluginPanel {
            plugin_id: plugin.id.clone(),
            mode,
            forms,
            oauth: None,
        });
        cx.notify();
    }
}

impl Render for PluginsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app_state.read(cx);
        let pal = palette(state.theme);
        let runtime_status = state.plugin_runtime.clone();
        let plugins = state.plugins.clone();
        let runtime_ready = runtime_status
            .as_ref()
            .is_some_and(|r| r.state == PluginRuntimeState::Ready);

        if runtime_ready && self.progress_open {
            self.progress_open = false;
        }

        let body = if runtime_ready {
            self.render_plugin_grid(&pal, &plugins, cx)
                .into_any_element()
        } else {
            self.render_runtime_gate(&pal, runtime_status.as_ref(), cx)
                .into_any_element()
        };

        page_frame(
            &pal,
            "plugins-page",
            Some(SharedString::from(t("插件配置"))),
            None,
            body,
            true,
        )
        .when(self.progress_open && !runtime_ready, |el| {
            el.child(self.render_runtime_progress_modal(&pal, runtime_status.as_ref(), cx))
        })
        .when_some(
            self.panel
                .as_ref()
                .and_then(|pnl| plugins.iter().find(|p| p.id == pnl.plugin_id).cloned()),
            |el, plugin| el.child(self.render_plugin_modal(&pal, &plugin, cx)),
        )
        .when_some(self.action_result.as_ref(), |el, res| {
            el.child(self.render_action_result_modal(&pal, res, cx))
        })
        .when_some(self.confirm_reset_plugin.clone(), |el, (pid, pname)| {
            el.child(self.render_reset_confirm_modal(&pal, pid, pname, cx))
        })
    }
}

impl PluginsPage {
    fn render_runtime_gate(
        &self,
        pal: &Palette,
        status: Option<&PluginRuntimeStatus>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let checking = status.is_none();
        let initializing = status.is_some_and(|s| s.state == PluginRuntimeState::Initializing);
        let failed = status.is_some_and(|s| s.state == PluginRuntimeState::Failed);
        let unsupported = status.is_some_and(|s| s.state == PluginRuntimeState::Unsupported);

        let title = if checking {
            t("正在检查插件运行时")
        } else if failed {
            t("插件运行时初始化失败")
        } else if unsupported {
            t("当前系统不支持插件运行时")
        } else {
            t("需要先初始化插件运行时")
        };

        let desc = if failed {
            status
                .and_then(|s| s.error.clone())
                .unwrap_or_else(|| t("请重试初始化"))
        } else if unsupported {
            status
                .and_then(|s| s.error.clone())
                .unwrap_or_else(|| t("当前操作系统或 CPU 架构暂不受支持"))
        } else {
            t("初始化将下载并安装插件运行时。")
        };

        let p_init = cx.entity();
        let app_init = self.app_state.clone();

        div()
            .w_full()
            .min_h(px(260.0))
            .p(px(28.0))
            .rounded(RADIUS_CARD)
            .bg(pal.bg_surface)
            .border_1()
            .border_color(pal.border_strong)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(FONT_BASE)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.fg_primary)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .max_w(px(460.0))
                    .text_center()
                    .text_size(FONT_XS)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(desc)),
            )
            .when(!unsupported, |el| {
                el.child(
                    div().pt(px(6.0)).child(
                        Btn::primary(
                            "plugin-runtime-init-btn",
                            if checking {
                                t("检查中…")
                            } else if initializing {
                                t("初始化中…")
                            } else if failed {
                                t("重新初始化插件")
                            } else {
                                t("初始化插件")
                            },
                        )
                        .disabled(checking || initializing)
                        .on_click(move |_, _, cx| {
                            p_init.update(cx, |pg, cx| {
                                pg.progress_open = true;
                                cx.notify();
                            });
                            init_runtime_action(&app_init, cx);
                        }),
                    ),
                )
            })
    }

    fn render_runtime_progress_modal(
        &self,
        pal: &Palette,
        status: Option<&PluginRuntimeStatus>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let phase_txt = match status.and_then(|s| s.phase.as_ref()) {
            Some(PluginRuntimePhase::Checking) => t("正在检查运行环境…"),
            Some(PluginRuntimePhase::Downloading) => t("正在下载插件运行时…"),
            Some(PluginRuntimePhase::Verifying | PluginRuntimePhase::Validating) => {
                t("正在校验文件完整性…")
            }
            Some(PluginRuntimePhase::Installing) => t("正在解压并安装…"),
            None => t("正在准备初始化…"),
        };
        let downloaded = status.map(|s| s.downloaded_bytes).unwrap_or(0) as i64;
        let total = status.and_then(|s| s.total_bytes).map(|b| b as i64);
        let pct = match total {
            Some(tot) if tot > 0 => (downloaded as f32 / tot as f32).clamp(0.0, 1.0),
            _ => 0.15,
        };
        let bytes_txt = match total {
            Some(tot) if tot > 0 => format!("{} / {}", format_bytes(downloaded), format_bytes(tot)),
            _ => format_bytes(downloaded),
        };

        let p_cancel = cx.entity();
        let app_cancel = self.app_state.clone();

        Modal::new("plugin-runtime-progress-modal", t("初始化插件运行时"))
            .compact()
            .body(
                v_flex()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .justify_between()
                            .text_size(FONT_XS)
                            .child(SharedString::from(phase_txt))
                            .child(
                                div()
                                    .font_family(CODE_FONT)
                                    .text_size(FONT_2XS)
                                    .text_color(pal.fg_muted)
                                    .child(SharedString::from(bytes_txt)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(7.0))
                            .rounded_full()
                            .bg(pal.bg_progress)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(pct))
                                    .rounded_full()
                                    .bg(pal.accent),
                            ),
                    ),
            )
            .footer(
                Btn::secondary("plugin-rt-cancel", t("取消")).on_click(move |_, _, cx| {
                    p_cancel.update(cx, |pg, cx| {
                        pg.progress_open = false;
                        cx.notify();
                    });
                    cancel_runtime_action(&app_cancel, cx);
                }),
            )
    }

    fn render_plugin_grid(
        &self,
        pal: &Palette,
        plugins: &[PluginDescriptor],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if plugins.is_empty() {
            return div()
                .w_full()
                .py(px(48.0))
                .rounded(RADIUS_CARD)
                .bg(pal.bg_surface)
                .border_1()
                .border_color(pal.border_hairline)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(FONT_BASE)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(t("还没有安装插件"))),
                )
                .child(
                    div()
                        .text_size(FONT_XS)
                        .text_color(pal.fg_muted)
                        .child(SharedString::from(t("安装插件后会显示在这里。"))),
                )
                .into_any_element();
        }

        let p_ent = cx.entity();
        let rows: Vec<_> = plugins
            .chunks(3)
            .enumerate()
            .map(|(r_idx, chunk)| {
                h_flex()
                    .w_full()
                    .gap(px(14.0))
                    .items_stretch()
                    .children(chunk.iter().enumerate().map(|(c_idx, plugin)| {
                        self.render_plugin_card(pal, plugin, r_idx * 3 + c_idx, &p_ent)
                    }))
                    .children((chunk.len()..3).map(|_| div().flex_1()))
            })
            .collect();

        v_flex()
            .w_full()
            .gap(px(14.0))
            .children(rows)
            .into_any_element()
    }

    fn render_plugin_card(
        &self,
        pal: &Palette,
        plugin: &PluginDescriptor,
        idx: usize,
        page_entity: &Entity<Self>,
    ) -> impl IntoElement + use<> {
        let configured = plugin.providers.iter().any(|p| p.configured);
        let account_count: usize = plugin.resources.iter().map(|r| r.resources.len()).sum();
        let model_count: usize = plugin.providers.iter().map(|p| p.models.len()).sum();
        let subtitle = {
            let names: Vec<String> = plugin
                .providers
                .iter()
                .map(|pr| resolve_plugin_text(&pr.display_name))
                .filter(|s| !s.is_empty())
                .collect();
            if names.is_empty() {
                plugin.id.clone()
            } else {
                names.join(" · ")
            }
        };

        let import_res = plugin
            .resources
            .iter()
            .find(|r| r.import.is_some())
            .map(|r| {
                (
                    r.resource_type.clone(),
                    r.import.as_ref().is_some_and(|i| i.multiple),
                )
            });
        let export_res = plugin
            .resources
            .iter()
            .find(|r| !r.resources.is_empty())
            .map(|r| r.resource_type.clone());

        let p_add = page_entity.clone();
        let pl_for_add = plugin.clone();
        let p_set = page_entity.clone();
        let pl_for_set = plugin.clone();

        let pid_more = plugin.id.clone();
        let pname_more = plugin.name.clone();
        let ver_more = plugin.version.clone();
        let app_more = self.app_state.clone();
        let p_reset = page_entity.clone();

        card(pal)
            .flex_1()
            .min_w_0()
            .p(px(16.0))
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(12.0))
            .child(
                v_flex()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .size(px(36.0))
                                    .flex_none()
                                    .rounded(px(9.0))
                                    .bg(pal.bg_surface_elevated)
                                    .border_1()
                                    .border_color(pal.border_hairline)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(brand_icon(
                                        "flat-color-organization",
                                        px(20.0),
                                        pal.fg_muted,
                                    )),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(FONT_BASE)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.fg_primary)
                                            .child(SharedString::from(plugin.name.clone())),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(FONT_2XS)
                                            .text_color(pal.fg_muted)
                                            .child(SharedString::from(subtitle)),
                                    ),
                            )
                            .child(if configured {
                                pill_badge(
                                    t("已配置"),
                                    pal.success,
                                    pal.success_soft,
                                    pal.success_border,
                                    None,
                                )
                            } else {
                                pill_badge(
                                    t("未配置"),
                                    pal.fg_muted,
                                    pal.bg_surface_elevated,
                                    pal.border_hairline,
                                    None,
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .text_size(FONT_2XS)
                            .text_color(pal.fg_muted)
                            .child(SharedString::from(tf(
                                "{accounts} 个账号 · {models} 个模型",
                                &[
                                    ("accounts", &account_count.to_string()),
                                    ("models", &model_count.to_string()),
                                ],
                            )))
                            .when_some(plugin.author.clone(), |el, author| {
                                el.child(SharedString::from(author))
                            }),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                Btn::primary(("pl-add", idx), t("添加账号"))
                                    .small()
                                    .on_click(move |_, window, cx| {
                                        p_add.update(cx, |pg, cx| {
                                            pg.open_panel(&pl_for_add, PanelMode::Add, window, cx);
                                        });
                                    }),
                            )
                            .when(configured, |el| {
                                el.child(
                                    Btn::secondary(("pl-settings", idx), t("账号管理"))
                                        .small()
                                        .on_click(move |_, window, cx| {
                                            p_set.update(cx, |pg, cx| {
                                                pg.open_panel(
                                                    &pl_for_set,
                                                    PanelMode::Settings,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(
                        Popover::new(("pl-more-pop", idx))
                            .anchor(Anchor::TopRight)
                            .offset(px(5.0))
                            .trigger_style(StyleRefinement::default())
                            .trigger(MoreTrigger {
                                id: ("pl-more-btn", idx).into(),
                                open: false,
                            })
                            .p(px(5.0))
                            .w(px(150.0))
                            .bg(pal.dropdown_bg)
                            .border_1()
                            .border_color(pal.dropdown_border)
                            .rounded(RADIUS_OVERLAY)
                            .content(move |_, _, cx| {
                                let p = crate::theme::current(cx);
                                let pop = cx.entity();
                                let pop_imp = pop.clone();
                                let pop_exp = pop.clone();
                                let pop_rst = pop.clone();
                                let app_imp = app_more.clone();
                                let app_exp = app_more.clone();
                                let pid_i = pid_more.clone();
                                let pid_e = pid_more.clone();
                                let pid_r = pid_more.clone();
                                let pname_r = pname_more.clone();
                                let p_rst = p_reset.clone();

                                v_flex()
                                    .gap(px(1.0))
                                    .when_some(import_res.clone(), |el, (rtype, mult)| {
                                        el.child(
                                            div()
                                                .id("pl-menu-import")
                                                .px(px(9.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .text_size(FONT_XS)
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(p.list_hover))
                                                .on_click(move |_, window, cx| {
                                                    pop_imp.update(cx, |st, cx| {
                                                        st.dismiss(window, cx)
                                                    });
                                                    import_plugin_files_action(
                                                        &app_imp,
                                                        pid_i.clone(),
                                                        rtype.clone(),
                                                        mult,
                                                        cx,
                                                    );
                                                })
                                                .child(SharedString::from(t("批量导入"))),
                                        )
                                    })
                                    .when_some(export_res.clone(), |el, rtype| {
                                        el.child(
                                            div()
                                                .id("pl-menu-export")
                                                .px(px(9.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .text_size(FONT_XS)
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(p.list_hover))
                                                .on_click(move |_, window, cx| {
                                                    pop_exp.update(cx, |st, cx| {
                                                        st.dismiss(window, cx)
                                                    });
                                                    export_plugin_resources_action(
                                                        &app_exp,
                                                        pid_e.clone(),
                                                        rtype.clone(),
                                                        cx,
                                                    );
                                                })
                                                .child(SharedString::from(t("批量导出"))),
                                        )
                                    })
                                    .when(configured, |el| {
                                        el.child(
                                            div()
                                                .id("pl-menu-reset")
                                                .px(px(9.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .text_size(FONT_XS)
                                                .text_color(p.danger)
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(p.danger_soft))
                                                .on_click(move |_, window, cx| {
                                                    pop_rst.update(cx, |st, cx| {
                                                        st.dismiss(window, cx)
                                                    });
                                                    p_rst.update(cx, |pg, cx| {
                                                        pg.confirm_reset_plugin =
                                                            Some((pid_r.clone(), pname_r.clone()));
                                                        cx.notify();
                                                    });
                                                })
                                                .child(SharedString::from(t("清空配置"))),
                                        )
                                    })
                                    .when(!ver_more.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .px(px(9.0))
                                                .py(px(4.0))
                                                .font_family(CODE_FONT)
                                                .text_size(FONT_2XS)
                                                .text_color(p.fg_muted)
                                                .child(SharedString::from(format!("v{ver_more}"))),
                                        )
                                    })
                            }),
                    ),
            )
    }

    fn render_plugin_modal(
        &self,
        pal: &Palette,
        plugin: &PluginDescriptor,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pnl = self.panel.as_ref().unwrap();
        let title = match pnl.mode {
            PanelMode::Add => tf("添加 {name} 账号", &[("name", &plugin.name)]),
            PanelMode::Settings => tf("{name} 账号管理", &[("name", &plugin.name)]),
        };
        let body = match pnl.mode {
            PanelMode::Add => self
                .render_add_panel_body(pal, plugin, pnl, cx)
                .into_any_element(),
            PanelMode::Settings => self
                .render_settings_panel_body(pal, plugin, cx)
                .into_any_element(),
        };

        let p_close_mask = cx.entity();
        let p_close_btn = cx.entity();

        Modal::new("plugin-panel-modal", title)
            .full_height()
            .body(body)
            .on_close(move |_, _, cx| {
                p_close_mask.update(cx, |pg, cx| {
                    pg.panel = None;
                    cx.notify();
                });
            })
            .footer(
                Btn::primary("pl-modal-done", t("确定")).on_click(move |_, _, cx| {
                    p_close_btn.update(cx, |pg, cx| {
                        pg.panel = None;
                        cx.notify();
                    });
                }),
            )
    }

    fn render_add_panel_body(
        &self,
        pal: &Palette,
        plugin: &PluginDescriptor,
        pnl: &ActivePluginPanel,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut cards: Vec<gpui_kit::AnyElement> = Vec::new();

        for (f_idx, fm) in pnl.forms.iter().enumerate() {
            let m_title = resolve_plugin_text(&fm.method.display_name);
            let p_sub = cx.entity();
            let app_sub = self.app_state.clone();
            let saving = fm.saving;
            let err = fm.error.clone();

            cards.push(
                card(pal)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(FONT_BASE)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(m_title)),
                    )
                    .children(fm.fields.iter().map(|(_, lbl, secret, inp)| {
                        let ctrl = if *secret {
                            text_input(inp).mask_toggle()
                        } else {
                            text_input(inp)
                        };
                        form_field(pal, lbl.clone(), None, ctrl)
                    }))
                    .when_some(err, |el, e| {
                        el.child(
                            div()
                                .text_size(FONT_XS)
                                .text_color(pal.danger)
                                .child(SharedString::from(e)),
                        )
                    })
                    .child(
                        h_flex().child(
                            Btn::primary(
                                ("pl-form-submit", f_idx),
                                if saving {
                                    t("正在保存连接…")
                                } else {
                                    t("保存连接")
                                },
                            )
                            .disabled(saving)
                            .on_click(move |_, _, cx| {
                                submit_form_method(&p_sub, &app_sub, f_idx, cx);
                            }),
                        ),
                    )
                    .into_any_element(),
            );
        }

        for res in &plugin.resources {
            for method in &res.add {
                if method.method_type == FORM_ADD_METHOD {
                    continue;
                }
                let m_title = resolve_plugin_text(&method.display_name);
                let m_desc = resolve_plugin_text(&method.description);
                let active_oauth = pnl.oauth.as_ref().filter(|o| o.method_id == method.id);
                let loading = active_oauth.is_some_and(|o| o.loading);
                let polling =
                    active_oauth.is_some_and(|o| o.session.is_some() && o.error.is_none());
                let user_code = active_oauth
                    .and_then(|o| o.session.as_ref())
                    .and_then(|s| s.user_code.clone());
                let verify_url = active_oauth.and_then(|o| o.session.as_ref()).map(|s| {
                    s.verification_url_complete
                        .clone()
                        .unwrap_or_else(|| s.verification_url.clone())
                });
                let err = active_oauth.and_then(|o| o.error.clone());

                let p_oauth = cx.entity();
                let app_oauth = self.app_state.clone();
                let pid = plugin.id.clone();
                let rtype = res.resource_type.clone();
                let mid = method.id.clone();
                let app_copy = self.app_state.clone();

                cards.push(
                    card(pal)
                        .p(px(16.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .text_size(FONT_BASE)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(SharedString::from(m_title)),
                        )
                        .when(!m_desc.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(FONT_XS)
                                    .text_color(pal.fg_muted)
                                    .child(SharedString::from(m_desc)),
                            )
                        })
                        .when_some(user_code.filter(|_| polling), |el, code| {
                            let c_copy = code.clone();
                            el.child(
                                h_flex()
                                    .p(px(10.0))
                                    .rounded(RADIUS_CONTROL)
                                    .bg(pal.bg_surface_elevated)
                                    .border_1()
                                    .border_color(pal.border_hairline)
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(10.0))
                                            .child(
                                                div()
                                                    .text_size(FONT_2XS)
                                                    .text_color(pal.fg_muted)
                                                    .child(SharedString::from(t("设备验证码"))),
                                            )
                                            .child(
                                                div()
                                                    .font_family(CODE_FONT)
                                                    .text_size(FONT_BASE)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(SharedString::from(code)),
                                            ),
                                    )
                                    .child(
                                        Btn::secondary("oauth-copy-code", t("复制"))
                                            .small()
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    c_copy.clone(),
                                                ));
                                                app_copy.update(cx, |s, cx| {
                                                    s.toast_success(t("已复制"), cx)
                                                });
                                            }),
                                    ),
                            )
                        })
                        .child(
                            h_flex()
                                .gap(px(8.0))
                                .child(
                                    Btn::primary(
                                        SharedString::from(format!("oauth-start-{}", method.id)),
                                        if loading {
                                            t("正在申请授权码…")
                                        } else if polling {
                                            t("等待网页端确认授权中…")
                                        } else {
                                            t("开始登录")
                                        },
                                    )
                                    .disabled(loading || polling)
                                    .on_click(
                                        move |_, _, cx| {
                                            begin_oauth_flow(
                                                &p_oauth,
                                                &app_oauth,
                                                pid.clone(),
                                                rtype.clone(),
                                                mid.clone(),
                                                cx,
                                            );
                                        },
                                    ),
                                )
                                .when_some(verify_url.filter(|_| polling), |el, url| {
                                    el.child(
                                        Btn::secondary("oauth-open-web", t("打开授权网页"))
                                            .on_click(move |_, _, _| {
                                                let _ = open_external_url(&url);
                                            }),
                                    )
                                }),
                        )
                        .when_some(err, |el, e| {
                            el.child(
                                div()
                                    .text_size(FONT_XS)
                                    .text_color(pal.danger)
                                    .child(SharedString::from(e)),
                            )
                        })
                        .into_any_element(),
                );
            }
        }

        v_flex().gap(px(12.0)).children(cards)
    }

    fn render_settings_panel_body(
        &self,
        pal: &Palette,
        plugin: &PluginDescriptor,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut sections: Vec<gpui_kit::AnyElement> = Vec::new();

        for res_desc in &plugin.resources {
            sections.push(
                self.render_resource_group(pal, &plugin.id, res_desc, cx)
                    .into_any_element(),
            );
        }
        for prov in &plugin.providers {
            sections.push(
                self.render_provider_models(pal, &plugin.id, prov, cx)
                    .into_any_element(),
            );
        }

        v_flex().gap(px(14.0)).children(sections)
    }

    fn render_resource_group(
        &self,
        pal: &Palette,
        plugin_id: &str,
        res_desc: &PluginResourceDescriptor,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let group_title = resolve_plugin_text(&res_desc.display_name);
        let page_ent = cx.entity();
        v_flex()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(FONT_XS)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(group_title)),
            )
            .children(res_desc.resources.iter().enumerate().map(|(idx, item)| {
                let (is_ok, state_msg) = match &item.state {
                    ResourceState::Ready => (true, t("正常")),
                    ResourceState::Cooling { message, .. } => {
                        (false, message.clone().unwrap_or_else(|| t("冷却中")))
                    }
                    ResourceState::Invalid { message } => {
                        (false, message.clone().unwrap_or_else(|| t("异常")))
                    }
                };
                let sub = resolve_plugin_text(&item.description);

                let pid_ref = plugin_id.to_owned();
                let rtype_ref = res_desc.resource_type.clone();
                let rid_ref = item.id.clone();
                let bkey_ref = format!("ref:{pid_ref}:{rid_ref}");
                let ref_busy = self.busy_key.as_deref() == Some(bkey_ref.as_str());
                let p_ref = page_ent.clone();
                let app_ref = self.app_state.clone();

                let pid_del = plugin_id.to_owned();
                let rtype_del = res_desc.resource_type.clone();
                let rid_del = item.id.clone();
                let app_del = self.app_state.clone();
                let p_for_act = page_ent.clone();

                card(pal)
                    .p(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .gap(px(2.0))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(FONT_XS)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(SharedString::from(
                                                        item.display_name.clone(),
                                                    )),
                                            )
                                            .child(if is_ok {
                                                pill_badge(
                                                    state_msg,
                                                    pal.success,
                                                    pal.success_soft,
                                                    pal.success_border,
                                                    Some(pal.success),
                                                )
                                            } else {
                                                pill_badge(
                                                    state_msg,
                                                    pal.warning,
                                                    pal.warning_soft,
                                                    pal.border_hairline,
                                                    Some(pal.warning),
                                                )
                                            }),
                                    )
                                    .when(!sub.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .truncate()
                                                .text_size(FONT_2XS)
                                                .text_color(pal.fg_muted)
                                                .child(SharedString::from(sub)),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when(res_desc.can_refresh, |el| {
                                        el.child(
                                            Btn::secondary(("res-ref", idx), t("刷新"))
                                                .small()
                                                .disabled(ref_busy)
                                                .on_click(move |_, _, cx| {
                                                    refresh_resource_action(
                                                        &p_ref,
                                                        &app_ref,
                                                        bkey_ref.clone(),
                                                        pid_ref.clone(),
                                                        rtype_ref.clone(),
                                                        rid_ref.clone(),
                                                        cx,
                                                    );
                                                }),
                                        )
                                    })
                                    .children(res_desc.actions.iter().enumerate().map(
                                        |(a_idx, act)| {
                                            let act_lbl = resolve_plugin_text(&act.display_name);
                                            let pid_a = plugin_id.to_owned();
                                            let rtype_a = res_desc.resource_type.clone();
                                            let rid_a = item.id.clone();
                                            let aid = act.id.clone();
                                            let bkey_a = format!("act:{pid_a}:{rid_a}:{aid}");
                                            let a_busy =
                                                self.busy_key.as_deref() == Some(bkey_a.as_str());
                                            let p_a = p_for_act.clone();
                                            let app_a = self.app_state.clone();
                                            Btn::secondary(("res-act", idx * 50 + a_idx), act_lbl)
                                                .small()
                                                .disabled(a_busy)
                                                .on_click(move |_, _, cx| {
                                                    run_resource_action(
                                                        &p_a,
                                                        &app_a,
                                                        bkey_a.clone(),
                                                        pid_a.clone(),
                                                        rtype_a.clone(),
                                                        rid_a.clone(),
                                                        aid.clone(),
                                                        cx,
                                                    );
                                                })
                                        },
                                    ))
                                    .when(res_desc.can_remove, |el| {
                                        el.child(
                                            Btn::secondary(("res-del", idx), t("移除"))
                                                .small()
                                                .danger()
                                                .on_click(move |_, _, cx| {
                                                    delete_resource_action(
                                                        &app_del,
                                                        pid_del.clone(),
                                                        rtype_del.clone(),
                                                        rid_del.clone(),
                                                        cx,
                                                    );
                                                }),
                                        )
                                    }),
                            ),
                    )
                    .when(!item.metrics.is_empty(), |el| {
                        el.child(
                            v_flex()
                                .gap(px(6.0))
                                .children(item.metrics.iter().map(|met| {
                                    let lbl = resolve_plugin_text(&met.label);
                                    let is_pct = met.unit == "percent";
                                    let val = if is_pct {
                                        format!("{:.1}%", met.value)
                                    } else if met.unit.is_empty() {
                                        format!("{}", met.value)
                                    } else {
                                        format!("{} {}", met.value, met.unit)
                                    };
                                    let pct =
                                        is_pct.then(|| (met.value as f32 / 100.0).clamp(0.0, 1.0));
                                    v_flex()
                                        .gap(px(3.0))
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .text_size(FONT_2XS)
                                                .child(
                                                    div()
                                                        .text_color(pal.fg_muted)
                                                        .child(SharedString::from(lbl)),
                                                )
                                                .child(
                                                    div()
                                                        .font_family(CODE_FONT)
                                                        .text_color(pal.fg_primary)
                                                        .child(SharedString::from(val)),
                                                ),
                                        )
                                        .when_some(pct, |m, p| {
                                            m.child(
                                                div()
                                                    .w_full()
                                                    .h(px(5.0))
                                                    .rounded_full()
                                                    .bg(pal.bg_progress)
                                                    .overflow_hidden()
                                                    .child(
                                                        div()
                                                            .h_full()
                                                            .w(relative(p))
                                                            .rounded_full()
                                                            .bg(pal.accent),
                                                    ),
                                            )
                                        })
                                })),
                        )
                    })
            }))
    }

    fn render_provider_models(
        &self,
        pal: &Palette,
        plugin_id: &str,
        prov: &PluginProviderDescriptor,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let prov_title = resolve_plugin_text(&prov.display_name);
        let can_sync = prov.catalog == SNAPSHOT_CATALOG && prov.configured;
        let bkey_sync = format!("sync:{plugin_id}:{}", prov.id);
        let sync_busy = self.busy_key.as_deref() == Some(bkey_sync.as_str());
        let p_sync = cx.entity();
        let app_sync = self.app_state.clone();
        let pid_sync = plugin_id.to_owned();
        let prid_sync = prov.id.clone();

        card(pal)
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(FONT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(format!(
                                "{} · {} ({})",
                                prov_title,
                                t("模型列表"),
                                prov.models.len()
                            ))),
                    )
                    .when(can_sync, |el| {
                        el.child(
                            Btn::secondary(
                                SharedString::from(format!("sync-prov-{}", prov.id)),
                                if sync_busy {
                                    t("同步中…")
                                } else {
                                    t("同步模型")
                                },
                            )
                            .small()
                            .disabled(sync_busy)
                            .on_click(move |_, _, cx| {
                                sync_provider_models_action(
                                    &p_sync,
                                    &app_sync,
                                    bkey_sync.clone(),
                                    pid_sync.clone(),
                                    prid_sync.clone(),
                                    cx,
                                );
                            }),
                        )
                    }),
            )
            .children(prov.models.iter().enumerate().map(|(m_idx, pm)| {
                let pid = plugin_id.to_owned();
                let prid = prov.id.clone();
                let mid = pm.model_id.clone();
                let app_sw = self.app_state.clone();
                h_flex()
                    .h(px(34.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .items_center()
                    .justify_between()
                    .hover(move |s| s.bg(pal.list_hover))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(8.0))
                            .items_center()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(FONT_XS)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(SharedString::from(pm.display_name.clone())),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(CODE_FONT)
                                    .text_size(FONT_2XS)
                                    .text_color(pal.fg_muted)
                                    .child(SharedString::from(pm.model_id.clone())),
                            ),
                    )
                    .child(Toggle::new(("pm-en-sw", m_idx), pm.enabled).on_change(
                        move |next, _, cx| {
                            set_plugin_model_enabled_action(
                                &app_sw,
                                pid.clone(),
                                prid.clone(),
                                mid.clone(),
                                next,
                                cx,
                            );
                        },
                    ))
            }))
    }

    fn render_action_result_modal(
        &self,
        pal: &Palette,
        res: &ActionResultModal,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p_close = cx.entity();
        Modal::new("plugin-action-result-modal", res.title.clone())
            .compact()
            .body(
                v_flex()
                    .gap(px(8.0))
                    .when_some(res.description.clone(), |el, d| {
                        el.child(
                            div()
                                .text_size(FONT_XS)
                                .text_color(pal.fg_muted)
                                .child(SharedString::from(d)),
                        )
                    })
                    .child(
                        div()
                            .id("pl-act-res-json")
                            .max_h(px(260.0))
                            .overflow_y_scroll()
                            .p(px(10.0))
                            .rounded(RADIUS_CONTROL)
                            .bg(pal.bg_pre)
                            .font_family(CODE_FONT)
                            .text_size(FONT_2XS)
                            .child(SharedString::from(res.body_json.clone())),
                    ),
            )
            .footer(
                Btn::primary("pl-act-res-ok", t("关闭")).on_click(move |_, _, cx| {
                    p_close.update(cx, |pg, cx| {
                        pg.action_result = None;
                        cx.notify();
                    });
                }),
            )
    }

    fn render_reset_confirm_modal(
        &self,
        pal: &Palette,
        pid: String,
        pname: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p_cancel = cx.entity();
        let p_ok = cx.entity();
        let app_ok = self.app_state.clone();
        Modal::new("plugin-reset-modal", t("清空插件配置"))
            .compact()
            .body(
                div()
                    .text_size(FONT_XS)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(format!(
                        "确定清空「{pname}」的全部账号与本地配置吗？"
                    ))),
            )
            .footer(
                Btn::secondary("pl-rst-cancel", t("取消")).on_click(move |_, _, cx| {
                    p_cancel.update(cx, |pg, cx| {
                        pg.confirm_reset_plugin = None;
                        cx.notify();
                    });
                }),
            )
            .footer(
                Btn::primary("pl-rst-ok", t("确认清空"))
                    .danger()
                    .on_click(move |_, _, cx| {
                        p_ok.update(cx, |pg, cx| {
                            pg.confirm_reset_plugin = None;
                            cx.notify();
                        });
                        reset_plugin_action(&app_ok, pid.clone(), cx);
                    }),
            )
    }
}

fn init_runtime_action(app_state: &Entity<AppState>, cx: &mut gpui_kit::App) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(|control| async move { control.initialize_plugin_runtime() });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(st) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| {
                s.plugin_runtime = Some(st);
                cx.notify();
            });
        }
    })
    .detach();
}

fn cancel_runtime_action(app_state: &Entity<AppState>, cx: &mut gpui_kit::App) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(|control| async move { control.cancel_plugin_runtime_initialization() });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(st) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| {
                s.plugin_runtime = Some(st);
                cx.notify();
            });
        }
    })
    .detach();
}

fn submit_form_method(
    page: &Entity<PluginsPage>,
    app_state: &Entity<AppState>,
    form_idx: usize,
    cx: &mut gpui_kit::App,
) {
    let payload = {
        let p = page.read(cx);
        let Some(pnl) = p.panel.as_ref() else {
            return;
        };
        let Some(fm) = pnl.forms.get(form_idx) else {
            return;
        };
        let mut map = serde_json::Map::new();
        for (fid, _, is_secret, inp) in &fm.fields {
            let val = if *is_secret {
                inp.read(cx).unmask_value().trim().to_owned()
            } else {
                inp.read(cx).value().trim().to_owned()
            };
            map.insert(fid.clone(), serde_json::Value::String(val));
        }
        (
            pnl.plugin_id.clone(),
            fm.resource_type.clone(),
            fm.method.id.clone(),
            serde_json::Value::Object(map),
        )
    };
    let (pid, rtype, mid, values) = payload;

    page.update(cx, |pg, cx| {
        if let Some(pnl) = pg.panel.as_mut()
            && let Some(fm) = pnl.forms.get_mut(form_idx)
        {
            fm.saving = true;
            fm.error = None;
            cx.notify();
        }
    });

    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        let outcome = control
            .plugin_form_submit(&pid, &rtype, &mid, values)
            .await
            .map_err(|e| e.to_string())?;
        let plugins = control.plugins().await;
        Ok::<_, String>((outcome, plugins))
    });

    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        match res {
            Ok((_outcome, plugins)) => {
                if let Some(p) = p_weak.upgrade() {
                    p.update(cx, |pg, cx| {
                        pg.panel = None;
                        cx.notify();
                    });
                }
                if let Some(app) = app_weak.upgrade() {
                    app.update(cx, |s, cx| {
                        s.plugins = plugins;
                        s.toast_success(t("连接成功"), cx);
                    });
                }
            }
            Err(err) => {
                if let Some(p) = p_weak.upgrade() {
                    p.update(cx, |pg, cx| {
                        if let Some(pnl) = pg.panel.as_mut()
                            && let Some(fm) = pnl.forms.get_mut(form_idx)
                        {
                            fm.saving = false;
                            fm.error = Some(err.clone());
                            cx.notify();
                        }
                    });
                }
                if let Some(app) = app_weak.upgrade() {
                    app.update(cx, |s, cx| s.toast_error(err, cx));
                }
            }
        }
    })
    .detach();
}

fn begin_oauth_flow(
    page: &Entity<PluginsPage>,
    app_state: &Entity<AppState>,
    plugin_id: String,
    resource_type: String,
    method_id: String,
    cx: &mut gpui_kit::App,
) {
    let mid_for_state = method_id.clone();
    page.update(cx, |pg, cx| {
        if let Some(pnl) = pg.panel.as_mut() {
            pnl.oauth = Some(OAuthSessionState {
                method_id: mid_for_state,
                loading: true,
                session: None,
                error: None,
            });
            cx.notify();
        }
    });

    let runtime = cx.global::<DesktopRuntime>().clone();
    let rt_poll = runtime.clone();
    let rx = runtime.call(move |control| async move {
        control
            .plugin_oauth_begin(&plugin_id, &resource_type, &method_id)
            .await
            .map_err(|e| e.to_string())
    });

    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        let sess = match res {
            Ok(s) => s,
            Err(err) => {
                if let Some(p) = p_weak.upgrade() {
                    p.update(cx, |pg, cx| {
                        if let Some(pnl) = pg.panel.as_mut()
                            && let Some(oa) = pnl.oauth.as_mut()
                        {
                            oa.loading = false;
                            oa.error = Some(err.clone());
                            cx.notify();
                        }
                    });
                }
                if let Some(app) = app_weak.upgrade() {
                    app.update(cx, |s, cx| s.toast_error(err, cx));
                }
                return;
            }
        };

        if let Some(code) = &sess.user_code {
            let c = code.clone();
            cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(c)));
        }
        let url = sess
            .verification_url_complete
            .clone()
            .unwrap_or_else(|| sess.verification_url.clone());
        let _ = open_external_url(&url);

        let session_id = sess.session_id.clone();
        let mut interval_ms = sess.poll_interval_ms.clamp(1_000, 10_000) as u64;

        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |pg, cx| {
                if let Some(pnl) = pg.panel.as_mut()
                    && let Some(oa) = pnl.oauth.as_mut()
                {
                    oa.loading = false;
                    oa.session = Some(sess);
                    cx.notify();
                }
            });
        }

        loop {
            cx.background_executor()
                .timer(Duration::from_millis(interval_ms))
                .await;
            let still_open = cx.update(|cx| {
                p_weak
                    .upgrade()
                    .and_then(|p| {
                        p.read(cx)
                            .panel
                            .as_ref()
                            .and_then(|pnl| pnl.oauth.as_ref())
                            .and_then(|oa| oa.session.as_ref())
                            .map(|s| s.session_id == session_id)
                    })
                    .unwrap_or(false)
            });
            if !still_open {
                break;
            }
            let sid = session_id.clone();
            let poll_rx = rt_poll.call(move |control| async move {
                let st = control
                    .plugin_oauth_poll(&sid)
                    .await
                    .map_err(|e| e.to_string())?;
                let plugins = if matches!(st, OAuthPollResponse::Completed { .. }) {
                    Some(control.plugins().await)
                } else {
                    None
                };
                Ok::<_, String>((st, plugins))
            });
            let Ok(poll_res) = poll_rx.await else {
                break;
            };
            match poll_res {
                Ok((OAuthPollResponse::Pending { poll_interval_ms }, _)) => {
                    interval_ms = poll_interval_ms.clamp(1_000, 10_000) as u64;
                }
                Ok((OAuthPollResponse::Completed { .. }, plugins)) => {
                    if let Some(p) = p_weak.upgrade() {
                        p.update(cx, |pg, cx| {
                            pg.panel = None;
                            cx.notify();
                        });
                    }
                    if let Some(app) = app_weak.upgrade() {
                        app.update(cx, |s, cx| {
                            if let Some(pl) = plugins {
                                s.plugins = pl;
                            }
                            s.toast_success(t("连接成功"), cx);
                        });
                    }
                    break;
                }
                Ok((OAuthPollResponse::Denied { message }, _)) => {
                    let msg = message.unwrap_or_else(|| t("认证失败"));
                    if let Some(p) = p_weak.upgrade() {
                        p.update(cx, |pg, cx| {
                            if let Some(pnl) = pg.panel.as_mut()
                                && let Some(oa) = pnl.oauth.as_mut()
                            {
                                oa.error = Some(msg.clone());
                                cx.notify();
                            }
                        });
                    }
                    if let Some(app) = app_weak.upgrade() {
                        app.update(cx, |s, cx| s.toast_error(msg, cx));
                    }
                    break;
                }
                Ok((OAuthPollResponse::Failed { message }, _)) | Err(message) => {
                    if let Some(p) = p_weak.upgrade() {
                        p.update(cx, |pg, cx| {
                            if let Some(pnl) = pg.panel.as_mut()
                                && let Some(oa) = pnl.oauth.as_mut()
                            {
                                oa.error = Some(message.clone());
                                cx.notify();
                            }
                        });
                    }
                    if let Some(app) = app_weak.upgrade() {
                        app.update(cx, |s, cx| s.toast_error(message, cx));
                    }
                    break;
                }
            }
        }
    })
    .detach();
}

fn import_plugin_files_action(
    app_state: &Entity<AppState>,
    plugin_id: String,
    resource_type: String,
    multiple: bool,
    cx: &mut gpui_kit::App,
) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        let dialog = rfd::AsyncFileDialog::new();
        let handles = if multiple {
            dialog.pick_files().await.unwrap_or_default()
        } else {
            dialog.pick_file().await.into_iter().collect::<Vec<_>>()
        };
        if handles.is_empty() {
            return Ok(None);
        }
        let mut files_json = Vec::with_capacity(handles.len());
        for fh in handles {
            let name = fh.file_name();
            let bytes = fh.read().await;
            let content = String::from_utf8(bytes)
                .map_err(|_| format!("{name}: {}", t("文件不是有效的 UTF-8 文本")))?;
            files_json.push(serde_json::json!({
                "name": name,
                "content": content,
            }));
        }
        let outcome = control
            .plugin_import(
                &plugin_id,
                &resource_type,
                serde_json::Value::Array(files_json),
            )
            .await
            .map_err(|e| e.to_string())?;
        let plugins = control.plugins().await;
        Ok::<_, String>(Some((outcome, plugins)))
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(Some((_outcome, plugins))) => {
                    s.plugins = plugins;
                    s.toast_success(t("导入成功"), cx);
                }
                Ok(None) => {}
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn export_plugin_resources_action(
    app_state: &Entity<AppState>,
    plugin_id: String,
    resource_type: String,
    cx: &mut gpui_kit::App,
) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        let exported = control
            .plugin_export_resources(&plugin_id, &resource_type)
            .await
            .map_err(|e| e.to_string())?;
        let pretty = serde_json::to_string_pretty(&exported).map_err(|e| e.to_string())?;
        let default_name = format!("{plugin_id}-{resource_type}-export.json");
        let Some(target) = rfd::AsyncFileDialog::new()
            .set_file_name(&default_name)
            .save_file()
            .await
        else {
            return Ok(false);
        };
        target
            .write(pretty.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(true)
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(true) => s.toast_success(t("导出成功"), cx),
                Ok(false) => {}
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

#[allow(clippy::too_many_arguments)]
fn run_resource_action(
    page: &Entity<PluginsPage>,
    app_state: &Entity<AppState>,
    busy_key: String,
    plugin_id: String,
    resource_type: String,
    resource_id: String,
    action_id: String,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |this, cx| {
        this.busy_key = Some(busy_key);
        cx.notify();
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        let out = control
            .plugin_resource_action(
                &plugin_id,
                &resource_type,
                &resource_id,
                &action_id,
                serde_json::json!({}),
            )
            .await
            .map_err(|e| e.to_string())?;
        let plugins = control.plugins().await;
        Ok::<_, String>((out, plugins))
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        match res {
            Ok((val, plugins)) => {
                if let Some(p) = p_weak.upgrade() {
                    p.update(cx, |this, cx| {
                        this.busy_key = None;
                        let title = val
                            .get("title")
                            .map(resolve_plugin_text)
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| t("操作结果"));
                        let description = val
                            .get("description")
                            .map(resolve_plugin_text)
                            .filter(|s| !s.is_empty());
                        let body_json =
                            serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into());
                        this.action_result = Some(ActionResultModal {
                            title,
                            description,
                            body_json,
                        });
                        cx.notify();
                    });
                }
                if let Some(app) = app_weak.upgrade() {
                    app.update(cx, |s, cx| {
                        s.plugins = plugins;
                        cx.notify();
                    });
                }
            }
            Err(err) => {
                if let Some(p) = p_weak.upgrade() {
                    p.update(cx, |this, cx| {
                        this.busy_key = None;
                        cx.notify();
                    });
                }
                if let Some(app) = app_weak.upgrade() {
                    app.update(cx, |s, cx| s.toast_error(err, cx));
                }
            }
        }
    })
    .detach();
}

fn refresh_resource_action(
    page: &Entity<PluginsPage>,
    app_state: &Entity<AppState>,
    busy_key: String,
    plugin_id: String,
    resource_type: String,
    resource_id: String,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |this, cx| {
        this.busy_key = Some(busy_key);
        cx.notify();
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .plugin_refresh_resource(&plugin_id, &resource_type, &resource_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(control.plugins().await)
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |this, cx| {
                this.busy_key = None;
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(plugins) => {
                    s.plugins = plugins;
                    s.toast_success(t("已刷新"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn delete_resource_action(
    app_state: &Entity<AppState>,
    plugin_id: String,
    resource_type: String,
    resource_id: String,
    cx: &mut gpui_kit::App,
) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .plugin_delete_resource(&plugin_id, &resource_type, &resource_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(control.plugins().await)
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(plugins) => {
                    s.plugins = plugins;
                    s.toast_success(t("已移除"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn sync_provider_models_action(
    page: &Entity<PluginsPage>,
    app_state: &Entity<AppState>,
    busy_key: String,
    plugin_id: String,
    provider_id: String,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |this, cx| {
        this.busy_key = Some(busy_key);
        cx.notify();
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        let count = control
            .plugin_sync_models(&plugin_id, &provider_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((count, control.plugins().await))
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |this, cx| {
                this.busy_key = None;
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok((_count, plugins)) => {
                    s.plugins = plugins;
                    s.toast_success(t("同步成功"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn set_plugin_model_enabled_action(
    app_state: &Entity<AppState>,
    plugin_id: String,
    provider_id: String,
    model_id: String,
    enabled: bool,
    cx: &mut gpui_kit::App,
) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .plugin_set_model_enabled(&plugin_id, &provider_id, &model_id, enabled)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(control.plugins().await)
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(plugins) => {
                    s.plugins = plugins;
                    cx.notify();
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn reset_plugin_action(app_state: &Entity<AppState>, plugin_id: String, cx: &mut gpui_kit::App) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .remove_plugin_configuration(&plugin_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(control.plugins().await)
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(plugins) => {
                    s.plugins = plugins;
                    s.toast_success(t("已清空"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}
