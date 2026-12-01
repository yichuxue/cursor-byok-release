//! Cursor Takeover & BYOK Model Management page (`Cursor 模型`) ported 1:1 from
//! `features/models/{CursorSettingsPage,CursorModelCards,CursorGates}.tsx`.
pub mod editor;
pub mod presets;

use std::{collections::BTreeSet, time::Duration};

use cursor_server::{
    control::LegacyModelImportPreview,
    local_app::CaState,
    model::{ModelConfig, ModelConfigInput, ModelType},
    plugin::PluginDescriptor,
};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Transformation, Window,
    base::{
        Collapsible, Presence, Transition,
        animation::{EffectTransition, ease_out_cubic},
        transition,
    },
    component::{
        Sizable as _, h_flex,
        input::{Input, InputState},
        tooltip::Tooltip,
        v_flex,
    },
    div, percentage,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    format::extract_host_label,
    i18n::{t, tf},
    platform::terminal::open_terminal_with_command,
    runtime::DesktopRuntime,
    state::{ActiveRoute, AppState},
    theme::{
        CODE_FONT, FONT_2XS, FONT_BASE, FONT_XS, Palette, RADIUS_CARD, RADIUS_CONTROL, palette,
    },
    ui::{
        Btn, Capsule, CapsuleItem, Modal, Select, SelectOption, Toggle, brand_icon, card,
        form_field, icon, page_frame, text_input,
    },
};

use self::editor::{ModelEditorModal, render_editor_modal};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelViewTab {
    #[default]
    Models,
    Channels,
}

#[derive(Clone)]
pub struct ModelChannel {
    pub key: String,
    pub label: String,
    pub has_custom_name: bool,
    pub domain: String,
    pub api_key_summary: String,
    pub protocols: Vec<&'static str>,
    pub models: Vec<ModelConfig>,
    pub has_default: bool,
}

#[derive(Clone)]
struct FlatPluginModel {
    id: String,
    plugin_id: String,
    plugin_name: String,
    display_name: String,
    model_id: String,
}

pub struct ChannelSettingsModal {
    pub channel_key: String,
    pub model_hashes: Vec<String>,
    pub name_input: Entity<InputState>,
    pub base_url_input: Entity<InputState>,
    pub api_key_input: Entity<InputState>,
    pub saving: bool,
}

pub struct ModelsPage {
    app_state: Entity<AppState>,
    search_input: Entity<InputState>,
    active_tab: ModelViewTab,
    tab_epoch: usize,
    channel_filter: String,
    collapsed_channels: BTreeSet<String>,
    ca_waiting_refresh: bool,
    ca_command_modal: Option<String>,
    harness_busy: bool,
    confirm_disable_takeover: bool,
    confirm_delete: Option<(String, String)>,
    legacy_preview: Option<LegacyModelImportPreview>,
    legacy_busy: bool,
    channel_settings: Option<ChannelSettingsModal>,
    pub editor: Option<ModelEditorModal>,
}

fn mask_api_key(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        let head: String = chars.iter().take(2).collect();
        let tail: String = chars.iter().skip(chars.len().saturating_sub(2)).collect();
        format!("{head}…{tail}")
    } else {
        let head: String = chars.iter().take(4).collect();
        let tail: String = chars.iter().skip(chars.len() - 4).collect();
        format!("{head}…{tail}")
    }
}

fn channel_key_for(model: &ModelConfig) -> String {
    if let Some(custom) = model
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format!("group:{}", custom.to_lowercase())
    } else {
        let norm_url = model.base_url.trim().trim_end_matches('/').to_lowercase();
        format!("cred:{norm_url}\0{}", model.api_key.trim())
    }
}

fn channel_badge_label(model: &ModelConfig) -> String {
    if let Some(custom) = model
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return custom.to_owned();
    }
    let domain = extract_host_label(&model.base_url);
    let masked = mask_api_key(&model.api_key);
    if masked.is_empty() {
        domain
    } else {
        format!("{domain} · {masked}")
    }
}

fn build_channels(models: &[ModelConfig], default_id: Option<&str>) -> Vec<ModelChannel> {
    let mut list: Vec<ModelChannel> = Vec::new();
    for m in models {
        let key = channel_key_for(m);
        let domain = extract_host_label(&m.base_url);
        let custom = m
            .group_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let proto = match m.model_type {
            ModelType::Anthropic => "Anthropic",
            ModelType::OpenAi => "OpenAI",
        };
        let is_def = default_id == Some(m.model_hash.as_str());
        if let Some(ch) = list.iter_mut().find(|c| c.key == key) {
            if !ch.protocols.contains(&proto) {
                ch.protocols.push(proto);
            }
            if is_def {
                ch.has_default = true;
            }
            ch.models.push(m.clone());
        } else {
            list.push(ModelChannel {
                key,
                label: custom.unwrap_or(&domain).to_owned(),
                has_custom_name: custom.is_some(),
                domain,
                api_key_summary: mask_api_key(&m.api_key),
                protocols: vec![proto],
                models: vec![m.clone()],
                has_default: is_def,
            });
        }
    }
    list
}

fn collect_plugin_models(plugins: &[PluginDescriptor]) -> Vec<FlatPluginModel> {
    let mut out = Vec::new();
    for plugin in plugins {
        for provider in &plugin.providers {
            if !provider.configured {
                continue;
            }
            for pm in provider.models.iter().filter(|m| m.enabled) {
                out.push(FlatPluginModel {
                    id: pm.id.clone(),
                    plugin_id: plugin.id.clone(),
                    plugin_name: plugin.name.clone(),
                    display_name: pm.display_name.clone(),
                    model_id: pm.model_id.clone(),
                });
            }
        }
    }
    out
}

impl ModelsPage {
    pub fn new(app_state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&app_state, |_, _, cx| cx.notify()).detach();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("搜索模型 / 渠道…"))
                .clean_on_escape()
        });
        cx.observe(&search_input, |_, _, cx| cx.notify()).detach();
        Self {
            app_state,
            search_input,
            active_tab: ModelViewTab::Models,
            tab_epoch: 0,
            channel_filter: "all".into(),
            collapsed_channels: BTreeSet::new(),
            ca_waiting_refresh: false,
            ca_command_modal: None,
            harness_busy: false,
            confirm_disable_takeover: false,
            confirm_delete: None,
            legacy_preview: None,
            legacy_busy: false,
            channel_settings: None,
            editor: None,
        }
    }
}

impl Render for ModelsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app_state.read(cx);
        let pal = palette(state.theme);
        let models = state.models.clone();
        let default_model_id = state.default_model_id.clone();
        let default_model_name = state.default_model_display_name();
        let harness = state.cursor_harness.clone();
        let proxy_port = state.ports.proxy_port;
        let plugin_models = collect_plugin_models(&state.plugins);
        let running_tests = state.model_test_running.clone();
        let test_results = state.model_test_results.clone();

        let channels = build_channels(&models, default_model_id.as_deref());
        let mut plugin_channel_ids: Vec<(String, String, usize)> = Vec::new();
        for pm in &plugin_models {
            let key = format!("plugin:{}", pm.plugin_id);
            if let Some(entry) = plugin_channel_ids.iter_mut().find(|(k, _, _)| k == &key) {
                entry.2 += 1;
            } else {
                plugin_channel_ids.push((key, pm.plugin_name.clone(), 1));
            }
        }

        let total_targets = models.len() + plugin_models.len();
        let total_channels = channels.len() + plugin_channel_ids.len();
        let ca_ready = harness
            .as_ref()
            .is_some_and(|h| matches!(h.ca, CaState::Ready));
        let taken_over = harness.as_ref().is_some_and(|h| h.settings_applied);
        let can_add = ca_ready || total_targets > 0;

        if self.channel_filter != "all"
            && !channels.iter().any(|c| c.key == self.channel_filter)
            && !plugin_channel_ids
                .iter()
                .any(|(k, _, _)| k == &self.channel_filter)
        {
            self.channel_filter = "all".into();
        }

        let query = self.search_input.read(cx).value().trim().to_lowercase();

        // Top PageActions (`搜索模型 / 渠道…` + `一键测试` + `+ 添加模型`)
        let p_add = cx.entity();
        let next_order = (models.len() + 1) as i64;
        let app_batch = self.app_state.clone();
        let all_hashes: Vec<String> = models
            .iter()
            .map(|m| m.model_hash.clone())
            .chain(plugin_models.iter().map(|pm| pm.id.clone()))
            .collect();
        let any_testing = !running_tests.is_empty();

        let actions = h_flex()
            .items_center()
            .gap(px(8.0))
            .when(total_targets > 0, |el| {
                el.child(
                    Input::new(&self.search_input)
                        .with_size(gpui_kit::component::Size::Medium)
                        .w(px(188.0))
                        .h(px(32.0))
                        .rounded(RADIUS_CONTROL)
                        .text_size(FONT_XS)
                        .prefix(icon("search", px(14.0), pal.fg_muted)),
                )
                .child(
                    Btn::secondary(
                        "models-test-all-btn",
                        if any_testing {
                            t("取消全部测试")
                        } else {
                            t("一键测试")
                        },
                    )
                    .disabled(self.harness_busy)
                    .on_click(move |_, _, cx| {
                        app_batch.update(cx, |s, cx| {
                            if !s.model_test_running.is_empty() {
                                let keys: Vec<String> =
                                    s.model_test_running.keys().cloned().collect();
                                for k in keys {
                                    s.cancel_model_test(&k, cx);
                                }
                            } else {
                                for h in &all_hashes {
                                    s.test_model(h.clone(), cx);
                                }
                            }
                        });
                    }),
                )
            })
            .child(
                Btn::primary("models-add-btn", t("添加模型"))
                    .leading_icon("add")
                    .disabled(!can_add || self.harness_busy)
                    .on_click(move |_, window, cx| {
                        p_add.update(cx, |pg, cx| {
                            pg.editor = Some(ModelEditorModal::new_blank(next_order, window, cx));
                            cx.notify();
                        });
                    }),
            )
            .into_any_element();

        let takeover_banner = self.render_takeover_banner(
            &pal,
            harness.as_ref(),
            taken_over,
            ca_ready,
            default_model_name.as_deref(),
            proxy_port,
            total_targets,
            total_channels,
            cx,
        );

        let main_area = if total_targets == 0 {
            self.render_gate_card(&pal, harness.as_ref(), ca_ready, next_order, cx)
                .into_any_element()
        } else {
            let pane = match self.active_tab {
                ModelViewTab::Models => self
                    .render_models_tab(
                        &pal,
                        &models,
                        &plugin_models,
                        &channels,
                        &plugin_channel_ids,
                        default_model_id.as_deref(),
                        &running_tests,
                        &test_results,
                        &query,
                        can_add,
                        cx,
                    )
                    .into_any_element(),
                ModelViewTab::Channels => self
                    .render_channels_tab(
                        &pal,
                        &models,
                        &plugin_models,
                        &channels,
                        default_model_id.as_deref(),
                        &running_tests,
                        &test_results,
                        &query,
                        can_add,
                        window,
                        cx,
                    )
                    .into_any_element(),
            };
            let stage = div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .child(pane);
            if self.tab_epoch > 0 {
                EffectTransition::new(Duration::from_millis(140))
                    .ease(ease_out_cubic)
                    .fade(0.45, 1.0)
                    .slide_y(px(4.0), px(0.0))
                    .apply(stage, ("models-tab-stage", self.tab_epoch))
                    .into_any_element()
            } else {
                stage.into_any_element()
            }
        };

        let body = v_flex()
            .size_full()
            .min_h_0()
            .gap(px(10.0))
            .child(takeover_banner)
            .child(main_area);

        let page_entity = cx.entity();

        page_frame(
            &pal,
            "cursor-models-page",
            Some(SharedString::from(t("Cursor 模型"))),
            Some(actions),
            body,
            false,
        )
        .when(self.confirm_disable_takeover, |el| {
            el.child(self.render_disable_takeover_modal(&pal, cx))
        })
        .when_some(self.confirm_delete.clone(), |el, (hash, name)| {
            el.child(self.render_delete_modal(&pal, hash, name, cx))
        })
        .when_some(self.ca_command_modal.clone(), |el, cmd| {
            el.child(self.render_ca_command_modal(&pal, cmd, cx))
        })
        .when_some(self.legacy_preview.clone(), |el, prev| {
            el.child(self.render_legacy_modal(&pal, prev, cx))
        })
        .when(self.channel_settings.is_some(), |el| {
            el.child(self.render_channel_settings_modal(&pal, cx))
        })
        .when_some(self.editor.as_ref(), |el, ed| {
            el.child(render_editor_modal(
                ed,
                page_entity,
                self.app_state.clone(),
                pal,
                cx,
            ))
        })
    }
}

impl ModelsPage {
    #[allow(clippy::too_many_arguments)]
    fn render_takeover_banner(
        &self,
        pal: &Palette,
        harness: Option<&cursor_server::local_app::CursorHarnessStatus>,
        taken_over: bool,
        ca_ready: bool,
        default_model_name: Option<&str>,
        proxy_port: u16,
        total_targets: usize,
        total_channels: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut meta_parts = Vec::new();
        meta_parts.push(match default_model_name {
            Some(name) => tf("默认路由至 {model}", &[("model", name)]),
            None => t("尚未指定默认模型"),
        });
        if proxy_port > 0 {
            meta_parts.push(tf("本地代理 :{port}", &[("port", &proxy_port.to_string())]));
        }
        if harness.is_some() {
            meta_parts.push(if ca_ready {
                t("CA 证书已信任")
            } else {
                t("CA 待初始化")
            });
        }
        let meta_line = meta_parts.join(" · ");

        let p_toggle = cx.entity();
        let app_toggle = self.app_state.clone();
        let p_ca = cx.entity();
        let app_ca = self.app_state.clone();
        let waiting = self.ca_waiting_refresh;
        let untrusted = harness.is_some_and(|h| matches!(h.ca, CaState::Untrusted));

        let p_tab_m = cx.entity();
        let p_tab_c = cx.entity();
        let is_models = self.active_tab == ModelViewTab::Models;

        card(pal)
            .flex_none()
            .px(px(14.0))
            .py(px(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(14.0))
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        Toggle::new("cursor-takeover-switch", taken_over)
                            .disabled(self.harness_busy || (!taken_over && !ca_ready))
                            .on_change(move |enabled, _, cx| {
                                if enabled {
                                    set_harness_enabled(&p_toggle, &app_toggle, true, cx);
                                } else {
                                    p_toggle.update(cx, |pg, cx| {
                                        pg.confirm_disable_takeover = true;
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(FONT_XS)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.fg_primary)
                                    .child(SharedString::from(if taken_over {
                                        t("Cursor 接管已开启")
                                    } else {
                                        t("Cursor 接管未开启")
                                    })),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(FONT_2XS)
                                    .text_color(pal.fg_muted)
                                    .child(SharedString::from(meta_line)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .when(harness.is_some() && !ca_ready && total_targets > 0, |el| {
                        el.child(
                            Btn::secondary(
                                "banner-ca-btn",
                                if self.harness_busy {
                                    t("刷新中…")
                                } else if waiting {
                                    t("我已初始化，刷新")
                                } else if untrusted {
                                    t("打开终端安装 CA")
                                } else {
                                    t("初始化 CA")
                                },
                            )
                            .small()
                            .disabled(self.harness_busy)
                            .on_click(move |_, _, cx| {
                                if waiting {
                                    app_ca.update(cx, |s, cx| s.refresh_all(cx));
                                } else {
                                    initialize_ca_action(&p_ca, &app_ca, cx);
                                }
                            }),
                        )
                    })
                    .when(total_targets > 0, |el| {
                        el.child(Capsule::segmented(
                            "models-view-capsule",
                            vec![
                                CapsuleItem::new(t("模型列表"), is_models, move |_, _, cx| {
                                    p_tab_m.update(cx, |pg, cx| {
                                        if pg.active_tab != ModelViewTab::Models {
                                            pg.active_tab = ModelViewTab::Models;
                                            pg.tab_epoch = pg.tab_epoch.wrapping_add(1).max(1);
                                            cx.notify();
                                        }
                                    });
                                })
                                .count(total_targets),
                                CapsuleItem::new(t("渠道管理"), !is_models, move |_, _, cx| {
                                    p_tab_c.update(cx, |pg, cx| {
                                        if pg.active_tab != ModelViewTab::Channels {
                                            pg.active_tab = ModelViewTab::Channels;
                                            pg.tab_epoch = pg.tab_epoch.wrapping_add(1).max(1);
                                            cx.notify();
                                        }
                                    });
                                })
                                .count(total_channels),
                            ],
                        ))
                    }),
            )
    }

    fn render_gate_card(
        &self,
        pal: &Palette,
        harness: Option<&cursor_server::local_app::CursorHarnessStatus>,
        ca_ready: bool,
        next_order: i64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        if !ca_ready {
            let untrusted = harness.is_some_and(|h| matches!(h.ca, CaState::Untrusted));
            let waiting = self.ca_waiting_refresh;
            let p_ca = cx.entity();
            let app_ca = self.app_state.clone();

            return div()
                .flex_1()
                .min_h(px(220.0))
                .p(px(24.0))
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
                        .child(SharedString::from(if untrusted {
                            t("需要在系统中信任本地 CA")
                        } else {
                            t("需要先初始化本地 CA")
                        })),
                )
                .child(
                    div()
                        .max_w(px(440.0))
                        .text_center()
                        .text_size(FONT_XS)
                        .text_color(pal.fg_muted)
                        .child(SharedString::from(if untrusted {
                            t("请在终端中粘贴授权命令并输入密码，完成后点击下方按钮")
                        } else {
                            t("CA 仅保存在本机，用于安全解析 Cursor 的 HTTPS 请求。")
                        })),
                )
                .child(
                    div().pt(px(6.0)).child(
                        Btn::primary(
                            "gate-ca-init-btn",
                            if self.harness_busy {
                                t("刷新中…")
                            } else if waiting {
                                t("我已初始化，刷新")
                            } else if untrusted {
                                t("打开终端安装 CA")
                            } else {
                                t("初始化 CA")
                            },
                        )
                        .disabled(self.harness_busy)
                        .on_click(move |_, _, cx| {
                            if waiting {
                                app_ca.update(cx, |s, cx| s.refresh_all(cx));
                            } else {
                                initialize_ca_action(&p_ca, &app_ca, cx);
                            }
                        }),
                    ),
                );
        }

        let p_add = cx.entity();
        let p_imp = cx.entity();
        let app_imp = self.app_state.clone();

        div()
            .flex_1()
            .min_h(px(220.0))
            .p(px(24.0))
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
                    .child(SharedString::from(t("还没有可供 Cursor 使用的模型"))),
            )
            .child(
                div()
                    .max_w(px(440.0))
                    .text_center()
                    .text_size(FONT_XS)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(t(
                        "Cursor 接管已生效；添加模型配置后即可使用 BYOK 模型。",
                    ))),
            )
            .child(
                h_flex()
                    .pt(px(6.0))
                    .gap(px(8.0))
                    .child(Btn::primary("gate-add-model-btn", t("添加模型")).on_click(
                        move |_, window, cx| {
                            p_add.update(cx, |pg, cx| {
                                pg.editor =
                                    Some(ModelEditorModal::new_blank(next_order, window, cx));
                                cx.notify();
                            });
                        },
                    ))
                    .child(
                        Btn::secondary(
                            "gate-import-legacy-btn",
                            if self.legacy_busy {
                                t("读取中…")
                            } else {
                                t("导入旧版配置")
                            },
                        )
                        .disabled(self.legacy_busy)
                        .on_click(move |_, _, cx| {
                            preview_legacy_models(&p_imp, &app_imp, cx);
                        }),
                    ),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_models_tab(
        &self,
        pal: &Palette,
        models: &[ModelConfig],
        plugin_models: &[FlatPluginModel],
        channels: &[ModelChannel],
        plugin_channel_ids: &[(String, String, usize)],
        default_model_id: Option<&str>,
        running_tests: &std::collections::BTreeMap<String, String>,
        test_results: &std::collections::BTreeMap<
            String,
            Result<cursor_server::control::ModelConnectivityResult, String>,
        >,
        query: &str,
        can_add: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let total_targets = models.len() + plugin_models.len();
        let active_ch = channels.iter().find(|c| c.key == self.channel_filter);
        let active_plugin_ch = plugin_channel_ids
            .iter()
            .find(|(k, _, _)| k == &self.channel_filter);
        let is_all = active_ch.is_none() && active_plugin_ch.is_none();

        let mut ch_opts = vec![SelectOption::new(
            "all",
            tf(
                "全部渠道（{count}）",
                &[("count", &total_targets.to_string())],
            ),
        )];
        for ch in channels {
            let lbl = if ch.has_custom_name || ch.api_key_summary.is_empty() {
                format!("{} ({})", ch.label, ch.models.len())
            } else {
                format!(
                    "{} · {} ({})",
                    ch.label,
                    ch.api_key_summary,
                    ch.models.len()
                )
            };
            ch_opts.push(SelectOption::new(ch.key.clone(), lbl));
        }
        for (key, name, count) in plugin_channel_ids {
            ch_opts.push(SelectOption::new(key.clone(), format!("{name} ({count})")));
        }

        let show_toolbar = channels.len() + plugin_channel_ids.len() > 1 || active_ch.is_some();
        let p_flt = cx.entity();

        let toolbar = show_toolbar.then(|| {
            let right_actions = active_ch.cloned().map(|ch| {
                let hashes: Vec<String> = ch.models.iter().map(|m| m.model_hash.clone()).collect();
                let ch_testing = hashes.iter().any(|h| running_tests.contains_key(h));
                let app_test = self.app_state.clone();
                let p_set = cx.entity();
                let ch_for_set = ch.clone();
                let p_add_ch = cx.entity();
                let ch_for_add = ch.clone();
                let next_ord = (models.len() + 1) as i64;

                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Btn::secondary(
                            "toolbar-test-ch",
                            if ch_testing {
                                t("取消测试")
                            } else {
                                t("测试渠道")
                            },
                        )
                        .small()
                        .on_click(move |_, _, cx| {
                            app_test.update(cx, |s, cx| {
                                if ch_testing {
                                    for h in &hashes {
                                        s.cancel_model_test(h, cx);
                                    }
                                } else {
                                    for h in &hashes {
                                        s.test_model(h.clone(), cx);
                                    }
                                }
                            });
                        }),
                    )
                    .child(
                        Btn::secondary("toolbar-ch-settings", t("渠道设置"))
                            .small()
                            .leading_icon("edit")
                            .on_click(move |_, window, cx| {
                                open_channel_settings(&p_set, &ch_for_set, window, cx);
                            }),
                    )
                    .child(
                        Btn::primary("toolbar-add-in-ch", t("此渠道加模型"))
                            .small()
                            .leading_icon("add")
                            .disabled(!can_add)
                            .on_click(move |_, window, cx| {
                                p_add_ch.update(cx, |pg, cx| {
                                    if let Some(tpl) = ch_for_add.models.first() {
                                        pg.editor = Some(ModelEditorModal::new_in_channel(
                                            tpl,
                                            &ch_for_add.label,
                                            next_ord,
                                            window,
                                            cx,
                                        ));
                                        cx.notify();
                                    }
                                });
                            }),
                    )
            });

            h_flex()
                .flex_none()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            Select::new(
                                "models-channel-select",
                                self.channel_filter.clone(),
                                ch_opts,
                            )
                            .width(px(224.0))
                            .menu_width(px(280.0))
                            .on_change(move |next, _, cx| {
                                p_flt.update(cx, |pg, cx| {
                                    pg.channel_filter = next;
                                    cx.notify();
                                });
                            }),
                        )
                        .when(query.is_empty() && models.len() > 1 && is_all, |el| {
                            el.child(div().text_size(FONT_2XS).text_color(pal.fg_muted).child(
                                SharedString::from(t("拖动左侧手柄可调整 Cursor 中的显示顺序")),
                            ))
                        }),
                )
                .children(right_actions)
        });

        let source_models: &[ModelConfig] = match active_ch {
            Some(ch) => &ch.models,
            None if is_all => models,
            None => &[],
        };
        let visible_models: Vec<ModelConfig> = source_models
            .iter()
            .filter(|m| {
                if query.is_empty() {
                    return true;
                }
                let domain = extract_host_label(&m.base_url);
                [
                    m.display_name.as_str(),
                    m.model_id.as_str(),
                    m.group_name.as_deref().unwrap_or(""),
                    domain.as_str(),
                ]
                .iter()
                .any(|s| s.to_lowercase().contains(query))
            })
            .cloned()
            .collect();

        let visible_plugin_models: Vec<FlatPluginModel> = plugin_models
            .iter()
            .filter(|pm| {
                if let Some((k, _, _)) = active_plugin_ch
                    && format!("plugin:{}", pm.plugin_id) != *k
                {
                    return false;
                }
                if active_ch.is_some() {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                pm.display_name.to_lowercase().contains(query)
                    || pm.model_id.to_lowercase().contains(query)
                    || pm.plugin_name.to_lowercase().contains(query)
            })
            .cloned()
            .collect();

        let can_reorder =
            query.is_empty() && active_plugin_ch.is_none() && visible_models.len() > 1;
        let next_sort = (models.len() + 1) as i64;

        let list_card = card(pal)
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("models-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(10.0))
                    .pt(px(6.0))
                    .pb(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .map(|el| {
                        if visible_models.is_empty() && visible_plugin_models.is_empty() {
                            el.child(
                                div()
                                    .py(px(36.0))
                                    .text_center()
                                    .text_size(FONT_XS)
                                    .text_color(pal.fg_muted)
                                    .child(SharedString::from(if !query.is_empty() {
                                        t("没有找到匹配的模型")
                                    } else {
                                        t("当前筛选下暂无模型")
                                    })),
                            )
                        } else {
                            let page_ent = cx.entity();
                            el.children(visible_models.iter().enumerate().map(|(idx, m)| {
                                self.render_model_row(
                                    pal,
                                    m,
                                    idx,
                                    can_reorder,
                                    is_all,
                                    default_model_id == Some(m.model_hash.as_str()),
                                    running_tests.contains_key(&m.model_hash),
                                    test_results.get(&m.model_hash),
                                    next_sort,
                                    &page_ent,
                                )
                            }))
                            .when(
                                !visible_plugin_models.is_empty(),
                                |el| {
                                    el.when(is_all && !visible_models.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .mt(px(4.0))
                                                .pt(px(8.0))
                                                .pb(px(4.0))
                                                .px(px(6.0))
                                                .border_t_1()
                                                .border_color(pal.border_hairline)
                                                .text_size(FONT_2XS)
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(pal.fg_muted)
                                                .child(SharedString::from(t("插件模型"))),
                                        )
                                    })
                                    .children(
                                        visible_plugin_models.iter().enumerate().map(
                                            |(idx, pm)| {
                                                self.render_plugin_model_row(
                                                    pal,
                                                    pm,
                                                    idx,
                                                    is_all,
                                                    default_model_id == Some(pm.id.as_str()),
                                                    running_tests.contains_key(&pm.id),
                                                    test_results.get(&pm.id),
                                                )
                                            },
                                        ),
                                    )
                                },
                            )
                        }
                    }),
            );

        v_flex()
            .flex_1()
            .min_h_0()
            .gap(px(10.0))
            .children(toolbar)
            .child(list_card)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_channels_tab(
        &self,
        pal: &Palette,
        models: &[ModelConfig],
        plugin_models: &[FlatPluginModel],
        channels: &[ModelChannel],
        default_model_id: Option<&str>,
        running_tests: &std::collections::BTreeMap<String, String>,
        test_results: &std::collections::BTreeMap<
            String,
            Result<cursor_server::control::ModelConnectivityResult, String>,
        >,
        query: &str,
        can_add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let next_sort = (models.len() + 1) as i64;
        let filtered_channels: Vec<ModelChannel> = channels
            .iter()
            .filter_map(|ch| {
                if query.is_empty()
                    || ch.label.to_lowercase().contains(query)
                    || ch.domain.to_lowercase().contains(query)
                {
                    return Some(ch.clone());
                }
                let matched: Vec<ModelConfig> = ch
                    .models
                    .iter()
                    .filter(|m| {
                        m.display_name.to_lowercase().contains(query)
                            || m.model_id.to_lowercase().contains(query)
                    })
                    .cloned()
                    .collect();
                (!matched.is_empty()).then(|| {
                    let mut c = ch.clone();
                    c.models = matched;
                    c
                })
            })
            .collect();

        let _ = plugin_models;

        let mut channel_cards = Vec::with_capacity(filtered_channels.len());
        for (c_idx, ch) in filtered_channels.into_iter().enumerate() {
            let open = !self.collapsed_channels.contains(&ch.key);
            let ch_key_toggle = ch.key.clone();
            let p_toggle = cx.entity();
            let brand = if ch.protocols == ["Anthropic"] {
                "claude"
            } else if ch.protocols == ["OpenAI"] {
                "open-ai"
            } else {
                "flat-color-organization"
            };
            let mut sub_parts = vec![ch.domain.clone()];
            if !ch.api_key_summary.is_empty() {
                sub_parts.push(format!("Key: {}", ch.api_key_summary));
            }
            sub_parts.push(ch.protocols.join(" / "));
            let subtitle = sub_parts.join(" · ");

            let hashes: Vec<String> = ch.models.iter().map(|m| m.model_hash.clone()).collect();
            let ch_testing = hashes.iter().any(|h| running_tests.contains_key(h));
            let app_test = self.app_state.clone();
            let p_set = cx.entity();
            let ch_for_set = ch.clone();
            let p_add = cx.entity();
            let p_row = cx.entity();
            let ch_for_add = ch.clone();

            let chevron_turns = transition(
                (ch.key.clone(), "ch-chevron"),
                if open { 0.0_f32 } else { -0.25_f32 },
                Transition::new(Duration::from_millis(180)),
                window,
                cx,
            );
            let body_presence = Presence::new((ch.key.clone(), "ch-body"), open)
                .transition(Transition::new(Duration::from_millis(180)).ease(ease_out_cubic))
                .sample(window, cx);

            let card_el = card(pal)
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    h_flex()
                        .px(px(12.0))
                        .py(px(8.0))
                        .gap(px(10.0))
                        .items_center()
                        .justify_between()
                        .bg(pal.bg_surface_subtle)
                        .child(
                            h_flex()
                                .id(("ch-card-toggle", c_idx))
                                .min_w_0()
                                .flex_1()
                                .items_center()
                                .gap(px(7.0))
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    p_toggle.update(cx, |pg, cx| {
                                        if !pg.collapsed_channels.remove(&ch_key_toggle) {
                                            pg.collapsed_channels.insert(ch_key_toggle.clone());
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(
                                    icon("chevron-down", px(14.0), pal.fg_muted)
                                        .with_transformation(Transformation::rotate(percentage(
                                            chevron_turns,
                                        ))),
                                )
                                .child(
                                    div()
                                        .size(px(22.0))
                                        .flex_none()
                                        .rounded(px(6.0))
                                        .bg(pal.bg_surface_elevated)
                                        .border_1()
                                        .border_color(pal.border_hairline)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(brand_icon(brand, px(13.0), pal.fg_muted)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(FONT_XS)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.fg_primary)
                                        .child(SharedString::from(ch.label.clone())),
                                )
                                .child(
                                    div()
                                        .h(px(18.0))
                                        .px(px(6.0))
                                        .rounded_full()
                                        .bg(pal.bg_surface_elevated)
                                        .border_1()
                                        .border_color(pal.border_hairline)
                                        .font_family(CODE_FONT)
                                        .text_size(FONT_2XS)
                                        .text_color(pal.fg_muted)
                                        .flex()
                                        .items_center()
                                        .child(SharedString::from(ch.models.len().to_string())),
                                )
                                .when(ch.has_default, |el| {
                                    el.child(div().size(px(6.0)).rounded_full().bg(pal.accent))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(CODE_FONT)
                                        .text_size(FONT_2XS)
                                        .text_color(pal.fg_muted)
                                        .child(SharedString::from(subtitle)),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    Btn::secondary(
                                        ("ch-test", c_idx),
                                        if ch_testing {
                                            t("取消测试")
                                        } else {
                                            t("测试渠道")
                                        },
                                    )
                                    .small()
                                    .on_click(
                                        move |_, _, cx| {
                                            app_test.update(cx, |s, cx| {
                                                if ch_testing {
                                                    for h in &hashes {
                                                        s.cancel_model_test(h, cx);
                                                    }
                                                } else {
                                                    for h in &hashes {
                                                        s.test_model(h.clone(), cx);
                                                    }
                                                }
                                            });
                                        },
                                    ),
                                )
                                .child(
                                    Btn::secondary(("ch-edit", c_idx), t("渠道设置"))
                                        .small()
                                        .leading_icon("edit")
                                        .on_click(move |_, window, cx| {
                                            open_channel_settings(&p_set, &ch_for_set, window, cx);
                                        }),
                                )
                                .child(
                                    Btn::primary(("ch-add", c_idx), t("添加模型"))
                                        .small()
                                        .leading_icon("add")
                                        .disabled(!can_add)
                                        .on_click(move |_, window, cx| {
                                            p_add.update(cx, |pg, cx| {
                                                if let Some(tpl) = ch_for_add.models.first() {
                                                    pg.editor =
                                                        Some(ModelEditorModal::new_in_channel(
                                                            tpl,
                                                            &ch_for_add.label,
                                                            next_sort,
                                                            window,
                                                            cx,
                                                        ));
                                                    cx.notify();
                                                }
                                            });
                                        }),
                                ),
                        ),
                )
                .when(body_presence.should_render(), |el| {
                    let body = v_flex()
                        .px(px(10.0))
                        .pt(px(6.0))
                        .pb(px(8.0))
                        .gap(px(2.0))
                        .border_t_1()
                        .border_color(pal.border_hairline)
                        .opacity(body_presence.progress)
                        .children(ch.models.iter().enumerate().map(|(m_idx, m)| {
                            self.render_model_row(
                                pal,
                                m,
                                c_idx * 1000 + m_idx,
                                false,
                                false,
                                default_model_id == Some(m.model_hash.as_str()),
                                running_tests.contains_key(&m.model_hash),
                                test_results.get(&m.model_hash),
                                next_sort,
                                &p_row,
                            )
                        }));
                    el.child(
                        Collapsible::new()
                            .open(open)
                            .reveal(("ch-reveal", c_idx), body_presence.progress)
                            .content(body),
                    )
                });
            channel_cards.push(card_el);
        }

        div()
            .id("channels-list-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(v_flex().gap(px(12.0)).pb(px(4.0)).children(channel_cards))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_model_row(
        &self,
        pal: &Palette,
        m: &ModelConfig,
        row_idx: usize,
        sortable: bool,
        show_channel_chip: bool,
        is_default: bool,
        testing: bool,
        result: Option<&Result<cursor_server::control::ModelConnectivityResult, String>>,
        next_sort: i64,
        page_entity: &Entity<Self>,
    ) -> impl IntoElement + use<> {
        let brand = match m.model_type {
            ModelType::Anthropic => "claude",
            ModelType::OpenAi => "open-ai",
        };
        let show_model_id = !m.model_id.is_empty() && m.model_id != m.display_name;
        let ch_label = channel_badge_label(m);
        let ch_key = channel_key_for(m);

        let hash_reorder = m.model_hash.clone();
        let app_reorder = self.app_state.clone();
        let p_ch_click = page_entity.clone();

        let app_def = self.app_state.clone();
        let hash_def = m.model_hash.clone();
        let app_test = self.app_state.clone();
        let hash_test = m.model_hash.clone();
        let p_edit = page_entity.clone();
        let m_edit = m.clone();
        let app_dup = self.app_state.clone();
        let m_dup = m.clone();
        let p_del = page_entity.clone();
        let hash_del = m.model_hash.clone();
        let name_del = m.display_name.clone();

        h_flex()
            .id(("model-row", row_idx))
            .w_full()
            .h(px(38.0))
            .px(px(8.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(7.0))
            .border_1()
            .map(|el| {
                if is_default {
                    el.bg(pal.row_default_bg).border_color(pal.accent_border)
                } else {
                    el.border_color(gpui_kit::transparent_black())
                        .hover(move |s| s.bg(pal.list_hover))
                }
            })
            .when(sortable, |el| {
                let tip = SharedString::from(t("点击上移 / Shift+点击下移"));
                el.child(
                    div()
                        .id(("row-drag-handle", row_idx))
                        .size(px(20.0))
                        .flex_none()
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.45)
                        .cursor_pointer()
                        .hover(move |s| s.opacity(0.95).bg(pal.bg_surface_elevated))
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .on_click(move |ev, _, cx| {
                            let delta = if ev.modifiers().shift { 1 } else { -1 };
                            reorder_model_step(&app_reorder, &hash_reorder, delta, cx);
                        })
                        .child(icon("drag", px(14.0), pal.fg_muted)),
                )
            })
            .child(
                div()
                    .size(px(16.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(brand_icon(brand, px(15.0), pal.fg_muted)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(7.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .truncate()
                            .text_size(FONT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.fg_primary)
                            .child(SharedString::from(m.display_name.clone())),
                    )
                    .when(is_default, |el| {
                        el.child(
                            div()
                                .h(px(18.0))
                                .flex_none()
                                .px(px(6.0))
                                .rounded_full()
                                .bg(pal.accent)
                                .text_color(pal.on_accent)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .flex()
                                .items_center()
                                .child(SharedString::from(t("默认"))),
                        )
                    })
                    .when(testing, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded_full()
                                .bg(pal.accent_soft)
                                .text_size(px(11.0))
                                .text_color(pal.accent_text)
                                .child(SharedString::from(t("测试中…"))),
                        )
                    })
                    .when_some(result.filter(|_| !testing), |el, res| match res {
                        Ok(ok) => el.child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded_full()
                                .bg(pal.success_soft)
                                .font_family(CODE_FONT)
                                .text_size(px(11.0))
                                .text_color(pal.success)
                                .child(SharedString::from(format!("✓ {}ms", ok.duration_ms))),
                        ),
                        Err(err) => {
                            let err_tip = SharedString::from(err.clone());
                            el.child(
                                div()
                                    .id(("test-err-chip", row_idx))
                                    .flex_none()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(pal.danger_soft)
                                    .text_size(px(11.0))
                                    .text_color(pal.danger)
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(err_tip.clone()).build(w, cx)
                                    })
                                    .child(SharedString::from(t("失败"))),
                            )
                        }
                    })
                    .when(show_model_id, |el| {
                        el.child(
                            div()
                                .max_w(px(200.0))
                                .truncate()
                                .font_family(CODE_FONT)
                                .text_size(FONT_2XS)
                                .text_color(pal.fg_muted)
                                .child(SharedString::from(m.model_id.clone())),
                        )
                    })
                    .when(show_channel_chip, |el| {
                        el.child(
                            div()
                                .id(("row-ch-chip", row_idx))
                                .max_w(px(176.0))
                                .truncate()
                                .px(px(7.0))
                                .py(px(1.5))
                                .rounded(px(6.0))
                                .bg(pal.bg_surface_elevated)
                                .border_1()
                                .border_color(pal.border_hairline)
                                .font_family(CODE_FONT)
                                .text_size(px(11.0))
                                .text_color(pal.fg_muted)
                                .cursor_pointer()
                                .hover(move |s| {
                                    s.border_color(pal.border_strong).text_color(pal.fg_primary)
                                })
                                .on_click(move |_, _, cx| {
                                    p_ch_click.update(cx, |pg, cx| {
                                        pg.channel_filter = ch_key.clone();
                                        cx.notify();
                                    });
                                })
                                .child(SharedString::from(ch_label)),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.0))
                    .when(!is_default, |el| {
                        el.child(
                            Btn::secondary(("row-set-def", row_idx), t("设为默认"))
                                .small()
                                .on_click(move |_, _, cx| {
                                    app_def.update(cx, |s, cx| {
                                        s.set_default_model(Some(hash_def.clone()), cx);
                                    });
                                }),
                        )
                    })
                    .child(
                        Btn::secondary(
                            ("row-test", row_idx),
                            if testing { t("取消") } else { t("测试") },
                        )
                        .small()
                        .on_click(move |_, _, cx| {
                            app_test.update(cx, |s, cx| {
                                if testing {
                                    s.cancel_model_test(&hash_test, cx);
                                } else {
                                    s.test_model(hash_test.clone(), cx);
                                }
                            });
                        }),
                    )
                    .child(
                        Btn::secondary(("row-edit", row_idx), t("编辑"))
                            .small()
                            .on_click(move |_, window, cx| {
                                p_edit.update(cx, |pg, cx| {
                                    pg.editor = Some(ModelEditorModal::from_existing(
                                        &m_edit, false, next_sort, window, cx,
                                    ));
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Btn::secondary(("row-dup", row_idx), t("复制"))
                            .small()
                            .on_click(move |_, _, cx| {
                                duplicate_model_direct(&app_dup, &m_dup, cx);
                            }),
                    )
                    .child(
                        Btn::secondary(("row-del", row_idx), t("删除"))
                            .small()
                            .danger()
                            .on_click(move |_, _, cx| {
                                p_del.update(cx, |pg, cx| {
                                    pg.confirm_delete = Some((hash_del.clone(), name_del.clone()));
                                    cx.notify();
                                });
                            }),
                    ),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_plugin_model_row(
        &self,
        pal: &Palette,
        pm: &FlatPluginModel,
        idx: usize,
        show_chip: bool,
        is_default: bool,
        testing: bool,
        result: Option<&Result<cursor_server::control::ModelConnectivityResult, String>>,
    ) -> impl IntoElement {
        let app_def = self.app_state.clone();
        let id_def = pm.id.clone();
        let app_test = self.app_state.clone();
        let id_test = pm.id.clone();
        let app_nav = self.app_state.clone();

        h_flex()
            .id(("plugin-model-row", idx))
            .w_full()
            .h(px(38.0))
            .px(px(8.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(7.0))
            .border_1()
            .map(|el| {
                if is_default {
                    el.bg(pal.row_default_bg).border_color(pal.accent_border)
                } else {
                    el.border_color(gpui_kit::transparent_black())
                        .hover(move |s| s.bg(pal.list_hover))
                }
            })
            .child(brand_icon(
                "flat-color-organization",
                px(15.0),
                pal.fg_muted,
            ))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(7.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .truncate()
                            .text_size(FONT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.fg_primary)
                            .child(SharedString::from(pm.display_name.clone())),
                    )
                    .when(is_default, |el| {
                        el.child(
                            div()
                                .h(px(18.0))
                                .flex_none()
                                .px(px(6.0))
                                .rounded_full()
                                .bg(pal.accent)
                                .text_color(pal.on_accent)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .flex()
                                .items_center()
                                .child(SharedString::from(t("默认"))),
                        )
                    })
                    .when_some(result.filter(|_| !testing), |el, res| match res {
                        Ok(ok) => el.child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded_full()
                                .bg(pal.success_soft)
                                .font_family(CODE_FONT)
                                .text_size(px(11.0))
                                .text_color(pal.success)
                                .child(SharedString::from(format!("✓ {}ms", ok.duration_ms))),
                        ),
                        Err(_) => el.child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded_full()
                                .bg(pal.danger_soft)
                                .text_size(px(11.0))
                                .text_color(pal.danger)
                                .child(SharedString::from(t("失败"))),
                        ),
                    })
                    .child(
                        div()
                            .max_w(px(180.0))
                            .truncate()
                            .font_family(CODE_FONT)
                            .text_size(FONT_2XS)
                            .text_color(pal.fg_muted)
                            .child(SharedString::from(pm.model_id.clone())),
                    )
                    .when(show_chip, |el| {
                        el.child(
                            div()
                                .px(px(7.0))
                                .py(px(1.5))
                                .rounded(px(6.0))
                                .bg(pal.bg_surface_elevated)
                                .border_1()
                                .border_color(pal.border_hairline)
                                .text_size(px(11.0))
                                .text_color(pal.fg_muted)
                                .child(SharedString::from(pm.plugin_name.clone())),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.0))
                    .when(!is_default, |el| {
                        el.child(
                            Btn::secondary(("pm-def", idx), t("设为默认"))
                                .small()
                                .on_click(move |_, _, cx| {
                                    app_def.update(cx, |s, cx| {
                                        s.set_default_model(Some(id_def.clone()), cx);
                                    });
                                }),
                        )
                    })
                    .child(
                        Btn::secondary(
                            ("pm-test", idx),
                            if testing { t("取消") } else { t("测试") },
                        )
                        .small()
                        .on_click(move |_, _, cx| {
                            app_test.update(cx, |s, cx| {
                                if testing {
                                    s.cancel_model_test(&id_test, cx);
                                } else {
                                    s.test_model(id_test.clone(), cx);
                                }
                            });
                        }),
                    )
                    .child(
                        Btn::secondary(("pm-cfg", idx), t("插件设置"))
                            .small()
                            .on_click(move |_, _, cx| {
                                app_nav.update(cx, |s, cx| s.navigate(ActiveRoute::Plugins, cx));
                            }),
                    ),
            )
    }

    fn render_disable_takeover_modal(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p_cancel = cx.entity();
        let p_ok = cx.entity();
        let app_ok = self.app_state.clone();
        Modal::new("disable-takeover-modal", t("关闭接管Cursor？"))
            .compact()
            .body(
                div()
                    .text_size(FONT_XS)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(t(
                        "关闭后将移除 Cursor 本地代理配置。如果你需要登陆官方账号，通常不需要关闭操作，推荐直接登陆你的账号即可(byok模型与官方账号的模型已支持无缝衔接)，是否继续关闭并清理代理？",
                    ))),
            )
            .footer(Btn::secondary("disable-tk-cancel", t("取消")).on_click(move |_, _, cx| {
                p_cancel.update(cx, |pg, cx| {
                    pg.confirm_disable_takeover = false;
                    cx.notify();
                });
            }))
            .footer(Btn::primary("disable-tk-confirm", t("关闭接管")).on_click(
                move |_, _, cx| {
                    p_ok.update(cx, |pg, cx| {
                        pg.confirm_disable_takeover = false;
                        cx.notify();
                    });
                    set_harness_enabled(&p_ok, &app_ok, false, cx);
                },
            ))
    }

    fn render_delete_modal(
        &self,
        pal: &Palette,
        hash: String,
        name: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p_cancel = cx.entity();
        let p_ok = cx.entity();
        let app_ok = self.app_state.clone();
        Modal::new("delete-model-modal", t("删除模型"))
            .compact()
            .body(
                div()
                    .text_size(FONT_XS)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(format!(
                        "{} ({name})",
                        t("确定删除这个模型吗？")
                    ))),
            )
            .footer(
                Btn::secondary("del-model-cancel", t("取消")).on_click(move |_, _, cx| {
                    p_cancel.update(cx, |pg, cx| {
                        pg.confirm_delete = None;
                        cx.notify();
                    });
                }),
            )
            .footer(
                Btn::primary("del-model-ok", t("删除"))
                    .danger()
                    .on_click(move |_, _, cx| {
                        p_ok.update(cx, |pg, cx| {
                            pg.confirm_delete = None;
                            cx.notify();
                        });
                        delete_model_action(&app_ok, hash.clone(), cx);
                    }),
            )
    }

    fn render_ca_command_modal(
        &self,
        pal: &Palette,
        cmd: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p_close = cx.entity();
        let p_term = cx.entity();
        let app_term = self.app_state.clone();
        let cmd_for_term = cmd.clone();
        Modal::new("install-ca-modal", t("安装本地 CA"))
            .compact()
            .body(
                v_flex()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(FONT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.fg_primary)
                            .child(SharedString::from(t("需要授权安装证书"))),
                    )
                    .child(
                        div()
                            .text_size(FONT_XS)
                            .text_color(pal.fg_muted)
                            .child(SharedString::from(t(
                                "安装命令已自动复制。点击“打开终端”，将命令粘贴到终端中执行，并按提示输入密码。",
                            ))),
                    )
                    .child(
                        div()
                            .p(px(10.0))
                            .rounded(RADIUS_CONTROL)
                            .bg(pal.bg_pre)
                            .border_1()
                            .border_color(pal.border_hairline)
                            .font_family(CODE_FONT)
                            .text_size(FONT_2XS)
                            .text_color(pal.fg_primary)
                            .child(SharedString::from(cmd)),
                    ),
            )
            .footer(Btn::secondary("ca-cmd-close", t("关闭")).on_click(move |_, _, cx| {
                p_close.update(cx, |pg, cx| {
                    pg.ca_command_modal = None;
                    cx.notify();
                });
            }))
            .footer(Btn::primary("ca-cmd-open-term", t("打开终端")).on_click(move |_, _, cx| {
                p_term.update(cx, |pg, cx| {
                    pg.ca_command_modal = None;
                    pg.ca_waiting_refresh = true;
                    cx.notify();
                });
                if let Err(err) = open_terminal_with_command(&cmd_for_term) {
                    app_term.update(cx, |s, cx| s.toast_error(err, cx));
                }
            }))
    }

    fn render_legacy_modal(
        &self,
        pal: &Palette,
        prev: LegacyModelImportPreview,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p_close = cx.entity();
        let p_ok = cx.entity();
        let app_ok = self.app_state.clone();
        let busy = self.legacy_busy;
        Modal::new("legacy-import-modal", t("导入旧版配置"))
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
                    .children(prev.models.into_iter().take(12).map(|item| {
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
                Btn::secondary("legacy-cancel", t("取消")).on_click(move |_, _, cx| {
                    p_close.update(cx, |pg, cx| {
                        pg.legacy_preview = None;
                        cx.notify();
                    });
                }),
            )
            .footer(
                Btn::primary("legacy-confirm", t("导入"))
                    .disabled(busy || prev.new_models == 0)
                    .on_click(move |_, _, cx| {
                        execute_legacy_import(&p_ok, &app_ok, cx);
                    }),
            )
    }

    fn render_channel_settings_modal(
        &self,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let cs = self.channel_settings.as_ref().unwrap();
        let name_inp = cs.name_input.clone();
        let url_inp = cs.base_url_input.clone();
        let key_inp = cs.api_key_input.clone();
        let saving = cs.saving;
        let p_close = cx.entity();
        let p_save = cx.entity();
        let app_save = self.app_state.clone();

        Modal::new("channel-settings-modal", t("渠道设置"))
            .compact()
            .body(
                v_flex()
                    .gap(px(12.0))
                    .child(form_field(
                        pal,
                        t("渠道名称"),
                        Some(SharedString::from(t(
                            "应用于该渠道下的全部模型，并作为 Cursor 模型选择器中的徽章标签；清空则恢复显示服务器域名。",
                        ))),
                        text_input(&name_inp),
                    ))
                    .child(form_field(
                        pal,
                        t("服务器地址"),
                        Some(SharedString::from(t(
                            "修改后应用于该渠道下的全部模型；留空保持各模型现有配置不变。",
                        ))),
                        text_input(&url_inp),
                    ))
                    .child(form_field(
                        pal,
                        "API Key",
                        Some(SharedString::from(t(
                            "修改后应用于该渠道下的全部模型；留空保持各模型现有配置不变。",
                        ))),
                        text_input(&key_inp).mask_toggle(),
                    )),
            )
            .footer(
                Btn::secondary("ch-set-cancel", t("取消"))
                    .disabled(saving)
                    .on_click(move |_, _, cx| {
                        p_close.update(cx, |pg, cx| {
                            pg.channel_settings = None;
                            cx.notify();
                        });
                    }),
            )
            .footer(
                Btn::primary("ch-set-save", t("保存"))
                    .disabled(saving)
                    .on_click(move |_, _, cx| {
                        save_channel_settings(&p_save, &app_save, cx);
                    }),
            )
    }
}

fn open_channel_settings(
    page: &Entity<ModelsPage>,
    ch: &ModelChannel,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    let custom_name = ch
        .models
        .iter()
        .find_map(|m| {
            m.group_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
        .to_owned();
    let first_url = ch
        .models
        .first()
        .map(|m| m.base_url.clone())
        .unwrap_or_default();
    let shared_url = if ch.models.iter().all(|m| m.base_url == first_url) {
        first_url
    } else {
        String::new()
    };
    let hashes: Vec<String> = ch.models.iter().map(|m| m.model_hash.clone()).collect();
    let domain = ch.domain.clone();
    let key = ch.key.clone();

    page.update(cx, |pg, cx| {
        pg.channel_settings = Some(ChannelSettingsModal {
            channel_key: key,
            model_hashes: hashes,
            name_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(domain)
                    .default_value(custom_name)
            }),
            base_url_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("留空保持不变"))
                    .default_value(shared_url)
            }),
            api_key_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("留空保持不变"))
                    .masked(true)
            }),
            saving: false,
        });
        cx.notify();
    });
}

fn initialize_ca_action(
    page: &Entity<ModelsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |this, cx| {
        this.harness_busy = true;
        cx.notify();
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(|control| async move {
        control
            .cursor_harness()
            .initialize_ca()
            .await
            .map_err(|e| e.to_string())
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        let cmd_opt = res.as_ref().ok().and_then(|st| {
            matches!(st.ca, CaState::Untrusted)
                .then(|| st.ca_install_command.clone())
                .flatten()
        });
        if let Some(cmd) = &cmd_opt {
            let cmd_copy = cmd.clone();
            cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(cmd_copy)));
        }
        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |this, cx| {
                this.harness_busy = false;
                if let Some(cmd) = cmd_opt {
                    this.ca_command_modal = Some(cmd);
                }
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |state, cx| match res {
                Ok(status) => {
                    state.cursor_harness = Some(status);
                    cx.notify();
                }
                Err(err) => state.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn set_harness_enabled(
    page: &Entity<ModelsPage>,
    app_state: &Entity<AppState>,
    enabled: bool,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |this, cx| {
        this.harness_busy = true;
        cx.notify();
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .cursor_harness()
            .set_enabled(enabled)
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
            p.update(cx, |this, cx| {
                this.harness_busy = false;
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |state, cx| match res {
                Ok(status) => {
                    state.cursor_harness = Some(status);
                    state.toast_success(
                        if enabled {
                            t("已开启接管")
                        } else {
                            t("已关闭接管")
                        },
                        cx,
                    );
                }
                Err(err) => state.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn duplicate_model_direct(
    app_state: &Entity<AppState>,
    model: &ModelConfig,
    cx: &mut gpui_kit::App,
) {
    let existing_names: BTreeSet<String> = app_state
        .read(cx)
        .models
        .iter()
        .map(|m| m.display_name.clone())
        .collect();
    let base = tf("{name} 副本", &[("name", &model.display_name)]);
    let mut display_name = base.clone();
    let mut n = 2usize;
    while existing_names.contains(&display_name) {
        display_name = format!("{base} {n}");
        n += 1;
    }
    let sort_order = (app_state.read(cx).models.len() + 1) as i64;
    let input = ModelConfigInput {
        sort_order,
        display_name,
        group_name: model.group_name.clone(),
        model_type: model.model_type,
        base_url: model.base_url.clone(),
        use_full_url: model.use_full_url,
        api_key: model.api_key.clone(),
        tooltip_data: model.tooltip_data.clone(),
        model_id: model.model_id.clone(),
        reasoning_effort: model.reasoning_effort.clone(),
        openai_endpoint: model.openai_endpoint.clone(),
        openai_extra_params_enabled: model.openai_extra_params_enabled,
        openai_extra_params: model.openai_extra_params.clone(),
        custom_headers_enabled: model.custom_headers_enabled,
        custom_headers: model.custom_headers.clone(),
        anthropic_extra_params_enabled: model.anthropic_extra_params_enabled,
        anthropic_extra_params: model.anthropic_extra_params.clone(),
        context_window_tokens: model.context_window_tokens,
        max_completion_tokens: model.max_completion_tokens,
        anthropic_max_tokens: model.anthropic_max_tokens,
        anthropic_thinking_effort: model.anthropic_thinking_effort.clone(),
        thinking_budget_tokens: model.thinking_budget_tokens,
    };

    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .create_models(std::slice::from_ref(&input))
            .await
            .map_err(|e| e.to_string())?;
        let models = control.models().await.unwrap_or_default();
        Ok::<_, String>(models)
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(models) => {
                    s.models = models;
                    s.toast_success(t("模型已复制"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn reorder_model_step(
    app_state: &Entity<AppState>,
    model_hash: &str,
    delta: isize,
    cx: &mut gpui_kit::App,
) {
    let mut hashes: Vec<String> = app_state
        .read(cx)
        .models
        .iter()
        .map(|m| m.model_hash.clone())
        .collect();
    let Some(pos) = hashes.iter().position(|h| h == model_hash) else {
        return;
    };
    let next = pos as isize + delta;
    if next < 0 || next as usize >= hashes.len() {
        return;
    };
    hashes.swap(pos, next as usize);

    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .reorder_models(&hashes)
            .await
            .map_err(|e| e.to_string())
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |state, cx| match res {
                Ok(models) => {
                    state.models = models;
                    cx.notify();
                }
                Err(err) => state.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn delete_model_action(app_state: &Entity<AppState>, hash: String, cx: &mut gpui_kit::App) {
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .delete_model(&hash)
            .await
            .map_err(|e| e.to_string())?;
        let models = control.models().await.unwrap_or_default();
        let default_id = control.default_model_id().await.ok().flatten();
        let harness = control.cursor_harness().status().await.ok();
        Ok::<_, String>((models, default_id, harness))
    });
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |state, cx| match res {
                Ok((models, default_id, harness)) => {
                    state.models = models;
                    state.default_model_id = default_id;
                    if let Some(h) = harness {
                        state.cursor_harness = Some(h);
                    }
                    state.toast_success(t("已删除"), cx);
                }
                Err(err) => state.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn preview_legacy_models(
    page: &Entity<ModelsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |this, cx| {
        this.legacy_busy = true;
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
            p.update(cx, |this, cx| {
                this.legacy_busy = false;
                if let Ok(prev) = &res {
                    this.legacy_preview = Some(prev.clone());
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

fn execute_legacy_import(
    page: &Entity<ModelsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    page.update(cx, |this, cx| {
        this.legacy_busy = true;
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
        let harness = control.cursor_harness().status().await.ok();
        Ok::<_, String>((outcome, models, default_id, harness))
    });
    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |this, cx| {
                this.legacy_busy = false;
                if res.is_ok() {
                    this.legacy_preview = None;
                }
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok((outcome, models, default_id, harness)) => {
                    s.models = models;
                    s.default_model_id = default_id;
                    if let Some(h) = harness {
                        s.cursor_harness = Some(h);
                    }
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

fn save_channel_settings(
    page: &Entity<ModelsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    let params = {
        let p = page.read(cx);
        let Some(cs) = p.channel_settings.as_ref() else {
            return;
        };
        let group = cs.name_input.read(cx).value().trim().to_owned();
        let base_url = cs.base_url_input.read(cx).value().trim().to_owned();
        let api_key = cs.api_key_input.read(cx).unmask_value().trim().to_owned();
        (
            cs.channel_key.clone(),
            cs.model_hashes.clone(),
            group,
            base_url,
            api_key,
        )
    };
    let (_orig_key, hashes, new_group, new_url, new_key) = params;
    let existing_models: Vec<ModelConfig> = app_state
        .read(cx)
        .models
        .iter()
        .filter(|m| hashes.contains(&m.model_hash))
        .cloned()
        .collect();

    page.update(cx, |pg, cx| {
        if let Some(cs) = pg.channel_settings.as_mut() {
            cs.saving = true;
            cx.notify();
        }
    });

    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        for m in existing_models {
            let input = ModelConfigInput {
                sort_order: m.sort_order,
                display_name: m.display_name,
                group_name: (!new_group.is_empty()).then(|| new_group.clone()),
                model_type: m.model_type,
                base_url: if new_url.is_empty() {
                    m.base_url
                } else {
                    new_url.clone()
                },
                use_full_url: m.use_full_url,
                api_key: if new_key.is_empty() {
                    m.api_key
                } else {
                    new_key.clone()
                },
                tooltip_data: m.tooltip_data,
                model_id: m.model_id,
                reasoning_effort: m.reasoning_effort,
                openai_endpoint: m.openai_endpoint,
                openai_extra_params_enabled: m.openai_extra_params_enabled,
                openai_extra_params: m.openai_extra_params,
                custom_headers_enabled: m.custom_headers_enabled,
                custom_headers: m.custom_headers,
                anthropic_extra_params_enabled: m.anthropic_extra_params_enabled,
                anthropic_extra_params: m.anthropic_extra_params,
                context_window_tokens: m.context_window_tokens,
                max_completion_tokens: m.max_completion_tokens,
                anthropic_max_tokens: m.anthropic_max_tokens,
                anthropic_thinking_effort: m.anthropic_thinking_effort,
                thinking_budget_tokens: m.thinking_budget_tokens,
            };
            control
                .update_model(&m.model_hash, &input)
                .await
                .map_err(|e| e.to_string())?;
        }
        let models = control.models().await.unwrap_or_default();
        Ok::<_, String>(models)
    });

    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        if let Some(p) = p_weak.upgrade() {
            p.update(cx, |pg, cx| {
                if res.is_ok() {
                    pg.channel_settings = None;
                } else if let Some(cs) = pg.channel_settings.as_mut() {
                    cs.saving = false;
                }
                cx.notify();
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(models) => {
                    s.models = models;
                    s.toast_success(t("已保存"), cx);
                }
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}
