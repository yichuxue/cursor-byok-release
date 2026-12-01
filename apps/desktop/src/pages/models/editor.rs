//! `CursorModelEditor.tsx` + `CursorPresetChips.tsx` ported 1:1 to GPUI.
use cursor_server::{
    control::ModelDiscoveryInput,
    model::{
        ModelConfig, ModelConfigInput, ModelType, OPENAI_CHAT_ENDPOINT, OPENAI_RESPONSES_ENDPOINT,
    },
};
use gpui_kit::{
    AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    component::{
        checkbox::Checkbox,
        h_flex,
        input::{InputState, Textarea, TextareaState},
        tooltip::Tooltip,
        v_flex,
    },
    div, img,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    i18n::t,
    pages::models::{
        ModelsPage,
        presets::{DEFAULT_CLAUDE_HEADERS_JSON, MODEL_PRESETS, ModelPreset, ModelPresetEntry},
    },
    runtime::DesktopRuntime,
    state::AppState,
    theme::{FONT_2XS, FONT_XS, Palette, RADIUS_CONTROL},
    ui::{Btn, Modal, Select, SelectOption, Toggle, form_field, text_input},
};

pub struct ModelEditorModal {
    pub editing_hash: Option<String>,
    pub sort_order: i64,
    pub selected_preset_key: Option<&'static str>,
    pub model_type: ModelType,
    pub openai_endpoint: String,
    pub use_full_url: bool,
    pub reasoning_effort: Option<String>,
    pub anthropic_thinking_effort: Option<String>,
    pub custom_headers_enabled: bool,
    pub extra_params_enabled: bool,

    pub group_name_input: Entity<InputState>,
    pub base_url_input: Entity<InputState>,
    pub api_key_input: Entity<InputState>,
    pub model_id_input: Entity<InputState>,
    pub display_name_input: Entity<InputState>,
    pub tooltip_input: Entity<InputState>,
    pub context_window_input: Entity<InputState>,
    pub max_tokens_input: Entity<InputState>,
    pub thinking_budget_input: Entity<InputState>,
    pub custom_headers_input: Entity<TextareaState>,
    pub extra_params_input: Entity<TextareaState>,

    pub discovering: bool,
    pub discovered_models: Vec<String>,
    pub saving: bool,
    pub form_error: Option<String>,
}

impl ModelEditorModal {
    pub fn new_blank(sort_order: i64, window: &mut Window, cx: &mut gpui_kit::App) -> Self {
        Self {
            editing_hash: None,
            sort_order,
            selected_preset_key: None,
            model_type: ModelType::OpenAi,
            openai_endpoint: OPENAI_RESPONSES_ENDPOINT.to_owned(),
            use_full_url: false,
            reasoning_effort: None,
            anthropic_thinking_effort: Some("xhigh".to_owned()),
            custom_headers_enabled: false,
            extra_params_enabled: false,
            group_name_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("例如：主力中转 / OpenAI 个人账号（可下拉选择已有渠道）"))
            }),
            base_url_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("https://api.openai.com")),
            api_key_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("sk-xxxxxx")
                    .masked(true)
            }),
            model_id_input: cx.new(|cx| InputState::new(window, cx).placeholder("gpt-5")),
            display_name_input: cx
                .new(|cx| InputState::new(window, cx).placeholder(t("例如：主力模型"))),
            tooltip_input: cx
                .new(|cx| InputState::new(window, cx).placeholder(t("请输入模型备注"))),
            context_window_input: cx
                .new(|cx| InputState::new(window, cx).placeholder(t("留空使用默认值"))),
            max_tokens_input: cx
                .new(|cx| InputState::new(window, cx).placeholder(t("留空使用默认值"))),
            thinking_budget_input: cx
                .new(|cx| InputState::new(window, cx).placeholder(t("留空使用 adaptive thinking"))),
            custom_headers_input: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(4)
                    .default_value(DEFAULT_CLAUDE_HEADERS_JSON)
            }),
            extra_params_input: cx
                .new(|cx| TextareaState::new(window, cx).rows(4).default_value("{\n}")),
            discovering: false,
            discovered_models: Vec::new(),
            saving: false,
            form_error: None,
        }
    }

    pub fn new_in_channel(
        template: &ModelConfig,
        channel_label: &str,
        next_sort_order: i64,
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) -> Self {
        let mut m = Self::new_blank(next_sort_order, window, cx);
        m.model_type = template.model_type;
        m.use_full_url = template.use_full_url;
        m.openai_endpoint = if template.openai_endpoint.is_empty() {
            OPENAI_RESPONSES_ENDPOINT.to_owned()
        } else {
            template.openai_endpoint.clone()
        };
        m.custom_headers_enabled = template.custom_headers_enabled;
        let grp = template
            .group_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(channel_label)
            .to_owned();
        let tip = if template.tooltip_data.trim().is_empty() {
            channel_label.to_owned()
        } else {
            template.tooltip_data.clone()
        };
        let hdrs = serde_json::to_string_pretty(&template.custom_headers)
            .unwrap_or_else(|_| DEFAULT_CLAUDE_HEADERS_JSON.to_owned());
        m.group_name_input
            .update(cx, |s, cx| s.set_value(grp, window, cx));
        m.base_url_input.update(cx, |s, cx| {
            s.set_value(template.base_url.clone(), window, cx)
        });
        m.api_key_input.update(cx, |s, cx| {
            s.set_value(template.api_key.clone(), window, cx)
        });
        m.tooltip_input
            .update(cx, |s, cx| s.set_value(tip, window, cx));
        m.custom_headers_input
            .update(cx, |s, cx| s.set_value(hdrs, window, cx));
        m
    }

    pub fn from_existing(
        model: &ModelConfig,
        duplicate: bool,
        next_sort_order: i64,
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) -> Self {
        let max_out = match model.model_type {
            ModelType::OpenAi => model.max_completion_tokens,
            ModelType::Anthropic => model.anthropic_max_tokens.or(model.max_completion_tokens),
        };
        let extra_enabled = match model.model_type {
            ModelType::OpenAi => model.openai_extra_params_enabled,
            ModelType::Anthropic => model.anthropic_extra_params_enabled,
        };
        let extra_val = match model.model_type {
            ModelType::OpenAi => &model.openai_extra_params,
            ModelType::Anthropic => &model.anthropic_extra_params,
        };
        let headers_str = if model
            .custom_headers
            .as_object()
            .is_some_and(|o| !o.is_empty())
        {
            serde_json::to_string_pretty(&model.custom_headers)
                .unwrap_or_else(|_| DEFAULT_CLAUDE_HEADERS_JSON.to_owned())
        } else {
            DEFAULT_CLAUDE_HEADERS_JSON.to_owned()
        };
        let extra_str = serde_json::to_string_pretty(extra_val).unwrap_or_else(|_| "{}".into());
        let display = if duplicate {
            format!("{} {}", model.display_name, t("副本"))
        } else {
            model.display_name.clone()
        };

        Self {
            editing_hash: if duplicate {
                None
            } else {
                Some(model.model_hash.clone())
            },
            sort_order: if duplicate {
                next_sort_order
            } else {
                model.sort_order
            },
            selected_preset_key: None,
            model_type: model.model_type,
            openai_endpoint: if model.openai_endpoint.is_empty() {
                OPENAI_RESPONSES_ENDPOINT.to_owned()
            } else {
                model.openai_endpoint.clone()
            },
            use_full_url: model.use_full_url,
            reasoning_effort: model.reasoning_effort.clone(),
            anthropic_thinking_effort: model
                .anthropic_thinking_effort
                .clone()
                .or_else(|| Some("xhigh".into())),
            custom_headers_enabled: model.custom_headers_enabled,
            extra_params_enabled: extra_enabled,
            group_name_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("例如：主力中转 / OpenAI 个人账号（可下拉选择已有渠道）"))
                    .default_value(model.group_name.clone().unwrap_or_default())
            }),
            base_url_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("https://api.openai.com")
                    .default_value(model.base_url.clone())
            }),
            api_key_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("sk-xxxxxx")
                    .masked(true)
                    .default_value(model.api_key.clone())
            }),
            model_id_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("gpt-5")
                    .default_value(model.model_id.clone())
            }),
            display_name_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("例如：主力模型"))
                    .default_value(display)
            }),
            tooltip_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("请输入模型备注"))
                    .default_value(model.tooltip_data.clone())
            }),
            context_window_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("留空使用默认值"))
                    .default_value(
                        model
                            .context_window_tokens
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                    )
            }),
            max_tokens_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("留空使用默认值"))
                    .default_value(max_out.map(|v| v.to_string()).unwrap_or_default())
            }),
            thinking_budget_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t("留空使用 adaptive thinking"))
                    .default_value(
                        model
                            .thinking_budget_tokens
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                    )
            }),
            custom_headers_input: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(4)
                    .default_value(headers_str)
            }),
            extra_params_input: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(4)
                    .default_value(extra_str)
            }),
            discovering: false,
            discovered_models: Vec::new(),
            saving: false,
            form_error: None,
        }
    }

    pub fn apply_preset(
        &mut self,
        preset: &'static ModelPreset,
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) {
        let current_base = self
            .base_url_input
            .read(cx)
            .value()
            .trim()
            .trim_end_matches('/')
            .to_owned();
        let same_provider = [preset.anthropic.base_url, preset.openai.base_url]
            .iter()
            .any(|u| u.trim_end_matches('/') == current_base);

        self.selected_preset_key = Some(preset.key);
        let ep = preset.endpoint_for(self.model_type);
        self.use_full_url = ep.use_full_url;
        if !ep.openai_endpoint.is_empty() {
            self.openai_endpoint = ep.openai_endpoint.to_owned();
        }
        self.custom_headers_enabled = ep.enable_claude_headers;
        if ep.enable_claude_headers {
            self.custom_headers_input.update(cx, |s, cx| {
                s.set_value(DEFAULT_CLAUDE_HEADERS_JSON, window, cx);
            });
        }
        self.group_name_input
            .update(cx, |s, cx| s.set_value(preset.name, window, cx));
        self.base_url_input
            .update(cx, |s, cx| s.set_value(ep.base_url, window, cx));
        if !same_provider {
            self.api_key_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }
        if self.tooltip_input.read(cx).value().trim().is_empty() {
            self.tooltip_input
                .update(cx, |s, cx| s.set_value(preset.name, window, cx));
        }
        if let Some(first) = preset.models.first() {
            self.apply_preset_entry(first, window, cx);
        }
    }

    pub fn apply_preset_entry(
        &mut self,
        entry: &ModelPresetEntry,
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) {
        self.model_id_input
            .update(cx, |s, cx| s.set_value(entry.model_id, window, cx));
        self.display_name_input
            .update(cx, |s, cx| s.set_value(entry.display_name, window, cx));
        self.context_window_input.update(cx, |s, cx| {
            s.set_value(
                entry
                    .context_window_tokens
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                window,
                cx,
            );
        });
        self.max_tokens_input.update(cx, |s, cx| {
            s.set_value(
                entry
                    .max_output_tokens
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                window,
                cx,
            );
        });
    }

    pub fn switch_protocol(
        &mut self,
        next: ModelType,
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) {
        if self.model_type == next {
            return;
        }
        let other = self.model_type;
        self.model_type = next;
        let current_base = self
            .base_url_input
            .read(cx)
            .value()
            .trim()
            .trim_end_matches('/')
            .to_owned();
        if let Some(preset) = MODEL_PRESETS
            .iter()
            .find(|p| p.endpoint_for(other).base_url.trim_end_matches('/') == current_base)
        {
            let ep = preset.endpoint_for(next);
            self.use_full_url = ep.use_full_url;
            if !ep.openai_endpoint.is_empty() {
                self.openai_endpoint = ep.openai_endpoint.to_owned();
            }
            self.custom_headers_enabled = ep.enable_claude_headers;
            if ep.enable_claude_headers {
                self.custom_headers_input.update(cx, |s, cx| {
                    s.set_value(DEFAULT_CLAUDE_HEADERS_JSON, window, cx)
                });
            }
            self.base_url_input
                .update(cx, |s, cx| s.set_value(ep.base_url, window, cx));
        }
    }

    pub fn build_input(&self, cx: &gpui_kit::App) -> Result<ModelConfigInput, String> {
        let model_id = self.model_id_input.read(cx).value().trim().to_owned();
        if model_id.is_empty() {
            return Err(t("请填写模型名称"));
        }
        let mut display_name = self.display_name_input.read(cx).value().trim().to_owned();
        if display_name.is_empty() {
            display_name = model_id.clone();
        }
        let base_url = self.base_url_input.read(cx).value().trim().to_owned();
        if base_url.is_empty() {
            return Err(t("请填写服务器地址"));
        }
        let api_key = self.api_key_input.read(cx).unmask_value().trim().to_owned();
        if api_key.is_empty() {
            return Err(t("请填写 API Key"));
        }
        let group_raw = self.group_name_input.read(cx).value().trim().to_owned();
        let group_name = (!group_raw.is_empty()).then_some(group_raw);
        let mut tooltip_data = self.tooltip_input.read(cx).value().trim().to_owned();
        if tooltip_data.is_empty() {
            tooltip_data = display_name.clone();
        }

        let parse_opt_u64 = |raw: &str, field_name: &str| -> Result<Option<u64>, String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed
                .replace(['_', ','], "")
                .parse::<u64>()
                .ok()
                .filter(|&n| n > 0)
                .map(Some)
                .ok_or_else(|| format!("{field_name}: {}", t("请输入有效的正整数")))
        };

        let context_window_tokens = parse_opt_u64(
            self.context_window_input.read(cx).value().as_ref(),
            &t("上下文窗口 Token"),
        )?;
        let max_out = parse_opt_u64(
            self.max_tokens_input.read(cx).value().as_ref(),
            &t("最大输出 Token"),
        )?;
        let thinking_budget_tokens = parse_opt_u64(
            self.thinking_budget_input.read(cx).value().as_ref(),
            &t("思考预算 Token"),
        )?;

        let parse_json_obj = |raw: &str, label: &str| -> Result<serde_json::Value, String> {
            let val: serde_json::Value = serde_json::from_str(if raw.trim().is_empty() {
                "{}"
            } else {
                raw.trim()
            })
            .map_err(|e| format!("{label} JSON: {e}"))?;
            if !val.is_object() {
                return Err(format!("{label}: {}", t("必须是 JSON 对象")));
            }
            Ok(val)
        };

        let custom_headers = if self.custom_headers_enabled {
            parse_json_obj(
                self.custom_headers_input.read(cx).value().as_ref(),
                &t("自定义 Headers"),
            )?
        } else {
            serde_json::json!({})
        };

        let extra_obj = if self.extra_params_enabled {
            parse_json_obj(
                self.extra_params_input.read(cx).value().as_ref(),
                &t("额外请求参数"),
            )?
        } else {
            serde_json::json!({})
        };

        Ok(ModelConfigInput {
            sort_order: self.sort_order,
            display_name,
            group_name,
            model_type: self.model_type,
            base_url,
            use_full_url: self.use_full_url,
            api_key,
            tooltip_data,
            model_id,
            reasoning_effort: if self.model_type == ModelType::OpenAi {
                self.reasoning_effort.clone()
            } else {
                None
            },
            openai_endpoint: self.openai_endpoint.clone(),
            openai_extra_params_enabled: self.model_type == ModelType::OpenAi
                && self.extra_params_enabled,
            openai_extra_params: if self.model_type == ModelType::OpenAi {
                extra_obj.clone()
            } else {
                serde_json::json!({})
            },
            custom_headers_enabled: self.custom_headers_enabled,
            custom_headers,
            anthropic_extra_params_enabled: self.model_type == ModelType::Anthropic
                && self.extra_params_enabled,
            anthropic_extra_params: if self.model_type == ModelType::Anthropic {
                extra_obj
            } else {
                serde_json::json!({})
            },
            context_window_tokens,
            max_completion_tokens: if self.model_type == ModelType::OpenAi {
                max_out
            } else {
                None
            },
            anthropic_max_tokens: if self.model_type == ModelType::Anthropic {
                max_out
            } else {
                None
            },
            anthropic_thinking_effort: if self.model_type == ModelType::Anthropic {
                self.anthropic_thinking_effort.clone()
            } else {
                None
            },
            thinking_budget_tokens: if self.model_type == ModelType::Anthropic {
                thinking_budget_tokens
            } else {
                None
            },
        })
    }

    pub fn build_discovery_input(&self, cx: &gpui_kit::App) -> Result<ModelDiscoveryInput, String> {
        let base_url = self.base_url_input.read(cx).value().trim().to_owned();
        if base_url.is_empty() {
            return Err(t("请先填写服务器地址"));
        }
        let api_key = self.api_key_input.read(cx).unmask_value().trim().to_owned();
        let custom_headers = if self.custom_headers_enabled {
            serde_json::from_str(self.custom_headers_input.read(cx).value().trim())
                .unwrap_or_else(|_| serde_json::json!({}))
        } else {
            serde_json::json!({})
        };
        Ok(ModelDiscoveryInput {
            model_type: self.model_type,
            base_url,
            api_key,
            custom_headers_enabled: self.custom_headers_enabled,
            custom_headers,
        })
    }
}

pub fn render_editor_modal(
    ed: &ModelEditorModal,
    page: Entity<ModelsPage>,
    app_state: Entity<AppState>,
    pal: Palette,
    cx: &mut Context<ModelsPage>,
) -> impl IntoElement + use<> {
    let is_editing = ed.editing_hash.is_some();
    let editing_hash = ed.editing_hash.clone();
    let model_type = ed.model_type;
    let openai_ep = ed.openai_endpoint.clone();
    let use_full_url = ed.use_full_url;
    let reasoning_effort = ed.reasoning_effort.clone().unwrap_or_default();
    let anthropic_effort = ed
        .anthropic_thinking_effort
        .clone()
        .unwrap_or_else(|| "xhigh".into());
    let custom_hdr_on = ed.custom_headers_enabled;
    let extra_on = ed.extra_params_enabled;
    let discovering = ed.discovering;
    let discovered = ed.discovered_models.clone();
    let saving = ed.saving;
    let form_error = ed.form_error.clone();
    let cur_base = ed
        .base_url_input
        .read(cx)
        .value()
        .trim()
        .trim_end_matches('/')
        .to_owned();
    let cur_model_id = ed.model_id_input.read(cx).value().to_string();

    let grp_inp = ed.group_name_input.clone();
    let url_inp = ed.base_url_input.clone();
    let key_inp = ed.api_key_input.clone();
    let mid_inp = ed.model_id_input.clone();
    let name_inp = ed.display_name_input.clone();
    let tip_inp = ed.tooltip_input.clone();
    let ctx_inp = ed.context_window_input.clone();
    let max_inp = ed.max_tokens_input.clone();
    let bud_inp = ed.thinking_budget_input.clone();
    let hdr_inp = ed.custom_headers_input.clone();
    let ext_inp = ed.extra_params_input.clone();

    // Test banner when editing an existing model that is testing or has a result
    let test_banner = editing_hash.as_ref().and_then(|hash| {
        let st = app_state.read(cx);
        if st.model_test_running.contains_key(hash) {
            Some(
                div()
                    .text_size(FONT_XS)
                    .text_color(pal.accent_text)
                    .child(SharedString::from(t("正在测试模型连通性…")))
                    .into_any_element(),
            )
        } else {
            st.model_test_results.get(hash).map(|res| match res {
                Ok(ok) => div()
                    .text_size(FONT_XS)
                    .text_color(pal.success)
                    .child(SharedString::from(format!(
                        "✓ {} ms · {:.1} tok/s · {}",
                        ok.duration_ms,
                        ok.tokens_per_second,
                        ok.output.trim()
                    )))
                    .into_any_element(),
                Err(err) => div()
                    .text_size(FONT_XS)
                    .text_color(pal.danger)
                    .child(SharedString::from(err.clone()))
                    .into_any_element(),
            })
        }
    });

    // Preset chips row (`CursorPresetChips.tsx`)
    let preset_chips =
        v_flex()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(FONT_2XS)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(pal.fg_muted)
                    .child(SharedString::from(t("常用预设"))),
            )
            .child(h_flex().flex_wrap().gap(px(6.0)).children(
                MODEL_PRESETS.iter().enumerate().map(|(p_idx, preset)| {
                    let is_active = preset
                        .endpoint_for(model_type)
                        .base_url
                        .trim_end_matches('/')
                        == cur_base;
                    let p_pick = page.clone();
                    let hint = SharedString::from(preset.key_hint);
                    h_flex()
                        .id(("preset-chip", p_idx))
                        .h(px(30.0))
                        .px(px(10.0))
                        .gap(px(6.0))
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .text_size(FONT_2XS)
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .map(|el| {
                            if is_active {
                                el.bg(pal.accent_soft)
                                    .border_color(pal.accent_border)
                                    .text_color(pal.accent_text)
                            } else {
                                el.bg(pal.bg_surface_elevated)
                                    .border_color(pal.border_hairline)
                                    .text_color(pal.fg_primary)
                                    .hover(move |s| {
                                        s.bg(pal.list_hover).border_color(pal.border_strong)
                                    })
                            }
                        })
                        .on_click(move |_, window, cx| {
                            p_pick.update(cx, |pg, cx| {
                                if let Some(ed) = pg.editor.as_mut() {
                                    ed.apply_preset(preset, window, cx);
                                    cx.notify();
                                }
                            });
                        })
                        .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
                        .child(img(preset.icon_asset).size(px(15.0)).flex_none())
                        .child(SharedString::from(preset.name))
                }),
            ));

    // Preset model sub-chips if a preset matches current base_url
    let matched_preset = MODEL_PRESETS
        .iter()
        .find(|p| p.endpoint_for(model_type).base_url.trim_end_matches('/') == cur_base);
    let mut quick_model_opts: Vec<SelectOption> = Vec::new();
    if let Some(preset) = matched_preset {
        for entry in preset.models {
            quick_model_opts.push(
                SelectOption::new(entry.model_id, entry.display_name).sublabel(entry.model_id),
            );
        }
    }
    for m_id in &discovered {
        if !quick_model_opts.iter().any(|o| &o.value == m_id) {
            quick_model_opts.push(SelectOption::new(m_id.clone(), m_id.clone()));
        }
    }

    let provider_opts = vec![
        SelectOption::new("openai", "OpenAI").brand_icon("open-ai"),
        SelectOption::new("anthropic", "Anthropic").brand_icon("claude"),
    ];
    let p_proto = page.clone();

    let protocol_opts = vec![
        SelectOption::new(OPENAI_RESPONSES_ENDPOINT, "Responses API"),
        SelectOption::new(OPENAI_CHAT_ENDPOINT, "Chat Completions API"),
    ];
    let p_ep = page.clone();

    let p_full_url = page.clone();
    let p_disc = page.clone();
    let app_disc = app_state.clone();
    let p_quick_mid = page.clone();
    let p_effort = page.clone();
    let p_hdr_sw = page.clone();
    let p_ext_sw = page.clone();

    let effort_opts = {
        let mut v = Vec::new();
        if model_type == ModelType::OpenAi {
            v.push(SelectOption::new("", t("不设置")));
        }
        for (val, lbl) in [
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("xhigh", "Extra High"),
            ("max", "Max"),
        ] {
            v.push(SelectOption::new(val, lbl));
        }
        v
    };

    let body = v_flex()
        .gap(px(14.0))
        .child(preset_chips)
        .when_some(form_error, |el, err| {
            el.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(RADIUS_CONTROL)
                    .bg(pal.danger_soft)
                    .border_1()
                    .border_color(pal.danger_border)
                    .text_size(FONT_XS)
                    .text_color(pal.danger)
                    .child(SharedString::from(err)),
            )
        })
        .child(form_field(
            &pal,
            t("渠道名称"),
            Some(SharedString::from(t(
                "用于将同一账号或中转站的模型归入同一渠道，同一地址使用不同 API Key 时请填写不同渠道名称。",
            ))),
            text_input(&grp_inp),
        ))
        .child(
            h_flex()
                .gap(px(12.0))
                .items_start()
                .child(
                    div().flex_1().child(form_field(
                        &pal,
                        t("模型类型"),
                        None,
                        Select::new(
                            "ed-model-type",
                            match model_type {
                                ModelType::OpenAi => "openai",
                                ModelType::Anthropic => "anthropic",
                            },
                            provider_opts,
                        )
                        .on_change(move |val, window, cx| {
                            p_proto.update(cx, |pg, cx| {
                                if let Some(ed) = pg.editor.as_mut() {
                                    let next = if val == "anthropic" {
                                        ModelType::Anthropic
                                    } else {
                                        ModelType::OpenAi
                                    };
                                    ed.switch_protocol(next, window, cx);
                                    cx.notify();
                                }
                            });
                        }),
                    )),
                )
                .when(model_type == ModelType::OpenAi, |el| {
                    el.child(
                        div().flex_1().child(form_field(
                            &pal,
                            t("请求协议"),
                            Some(SharedString::from(t(
                                "只决定请求与响应的格式，不会改变请求地址。",
                            ))),
                            Select::new("ed-openai-endpoint", openai_ep, protocol_opts).on_change(
                                move |val, _, cx| {
                                    p_ep.update(cx, |pg, cx| {
                                        if let Some(ed) = pg.editor.as_mut() {
                                            ed.openai_endpoint = val;
                                            cx.notify();
                                        }
                                    });
                                },
                            ),
                        )),
                    )
                }),
        )
        .child(
            h_flex()
                .gap(px(12.0))
                .items_start()
                .child(
                    v_flex()
                        .flex_1()
                        .gap(px(6.0))
                        .child(form_field(
                            &pal,
                            if use_full_url {
                                t("完整请求 URL")
                            } else {
                                t("服务器地址")
                            },
                            Some(SharedString::from(if use_full_url {
                                t("系统会原样使用此地址，不追加或修改请求路径。")
                            } else {
                                t("系统会根据请求协议自动追加标准端点路径。")
                            })),
                            text_input(&url_inp),
                        ))
                        .child(
                            Checkbox::new("ed-use-full-url")
                                .checked(use_full_url)
                                .label(t("使用完整请求地址"))
                                .on_click(move |checked, _, cx| {
                                    let next = *checked;
                                    p_full_url.update(cx, |pg, cx| {
                                        if let Some(ed) = pg.editor.as_mut() {
                                            ed.use_full_url = next;
                                            cx.notify();
                                        }
                                    });
                                }),
                        ),
                )
                .child(
                    div().flex_1().child(form_field(
                        &pal,
                        "API Key",
                        Some(SharedString::from(t("访问模型服务所需的密钥。"))),
                        text_input(&key_inp).mask_toggle(),
                    )),
                ),
        )
        .child(
            h_flex()
                .gap(px(12.0))
                .items_start()
                .child(
                    v_flex()
                        .flex_1()
                        .gap(px(6.0))
                        .child(form_field(
                            &pal,
                            t("模型名称"),
                            Some(SharedString::from(t(
                                "可以直接输入模型标识，也可以读取接口返回的模型列表。",
                            ))),
                            h_flex()
                                .gap(px(6.0))
                                .child(div().flex_1().child(text_input(&mid_inp)))
                                .child(
                                    Btn::secondary(
                                        "ed-discover-btn",
                                        if discovering {
                                            t("获取中…")
                                        } else {
                                            t("获取模型")
                                        },
                                    )
                                    .disabled(discovering)
                                    .on_click(move |_, _, cx| {
                                        discover_models_action(&p_disc, &app_disc, cx);
                                    }),
                                ),
                        ))
                        .when(!quick_model_opts.is_empty(), |el| {
                            el.child(
                                Select::new("ed-discovered-pick", cur_model_id, quick_model_opts)
                                    .compact()
                                    .placeholder(t("从预设或已发现模型中选择…"))
                                    .on_change(move |picked, window, cx| {
                                        p_quick_mid.update(cx, |pg, cx| {
                                            if let Some(ed) = pg.editor.as_mut() {
                                                if let Some(preset) = matched_preset
                                                    && let Some(entry) = preset
                                                        .models
                                                        .iter()
                                                        .find(|e| e.model_id == picked)
                                                {
                                                    ed.apply_preset_entry(entry, window, cx);
                                                } else {
                                                    ed.model_id_input.update(cx, |s, cx| {
                                                        s.set_value(picked.clone(), window, cx)
                                                    });
                                                    if ed
                                                        .display_name_input
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .is_empty()
                                                    {
                                                        ed.display_name_input.update(cx, |s, cx| {
                                                            s.set_value(picked, window, cx)
                                                        });
                                                    }
                                                }
                                                cx.notify();
                                            }
                                        });
                                    }),
                            )
                        }),
                )
                .child(
                    div().flex_1().child(form_field(
                        &pal,
                        t("显示名称"),
                        Some(SharedString::from(t(
                            "仅用于界面展示，不会改变发送给模型服务的模型名称。",
                        ))),
                        text_input(&name_inp),
                    )),
                ),
        )
        .child(form_field(
            &pal,
            t("备注"),
            Some(SharedString::from(t("显示在 Cursor 模型说明中。"))),
            text_input(&tip_inp),
        ))
        .child(
            h_flex()
                .gap(px(12.0))
                .items_start()
                .child(div().flex_1().child(form_field(
                    &pal,
                    t("上下文窗口 Token"),
                    Some(SharedString::from(t("留空时使用默认值。"))),
                    text_input(&ctx_inp),
                )))
                .child(div().flex_1().child(form_field(
                    &pal,
                    t("最大输出 Token"),
                    Some(SharedString::from(t("留空时使用默认值。"))),
                    text_input(&max_inp),
                ))),
        )
        .child(
            h_flex()
                .gap(px(12.0))
                .items_start()
                .child(
                    div().flex_1().child(form_field(
                        &pal,
                        if model_type == ModelType::OpenAi {
                            t("推理强度")
                        } else {
                            t("思考强度")
                        },
                        None,
                        Select::new(
                            "ed-effort-select",
                            if model_type == ModelType::OpenAi {
                                reasoning_effort
                            } else {
                                anthropic_effort
                            },
                            effort_opts,
                        )
                        .on_change(move |val, _, cx| {
                            p_effort.update(cx, |pg, cx| {
                                if let Some(ed) = pg.editor.as_mut() {
                                    if ed.model_type == ModelType::OpenAi {
                                        ed.reasoning_effort = (!val.is_empty()).then_some(val);
                                    } else {
                                        ed.anthropic_thinking_effort = Some(val);
                                    }
                                    cx.notify();
                                }
                            });
                        }),
                    )),
                )
                .when(model_type == ModelType::Anthropic, |el| {
                    el.child(div().flex_1().child(form_field(
                        &pal,
                        t("思考预算 Token"),
                        Some(SharedString::from(t("留空时使用 adaptive thinking。"))),
                        text_input(&bud_inp),
                    )))
                }),
        )
        .child(toggle_json_box(
            &pal,
            "ed-hdr-toggle",
            t("自定义 Headers"),
            custom_hdr_on,
            &hdr_inp,
            move |next, _, cx| {
                p_hdr_sw.update(cx, |pg, cx| {
                    if let Some(ed) = pg.editor.as_mut() {
                        ed.custom_headers_enabled = next;
                        cx.notify();
                    }
                });
            },
        ))
        .child(toggle_json_box(
            &pal,
            "ed-ext-toggle",
            if model_type == ModelType::OpenAi {
                t("OpenAI 额外参数")
            } else {
                t("Anthropic 额外参数")
            },
            extra_on,
            &ext_inp,
            move |next, _, cx| {
                p_ext_sw.update(cx, |pg, cx| {
                    if let Some(ed) = pg.editor.as_mut() {
                        ed.extra_params_enabled = next;
                        cx.notify();
                    }
                });
            },
        ));

    let p_close_mask = page.clone();
    let p_cancel = page.clone();
    let p_save_test = page.clone();
    let app_save_test = app_state.clone();
    let p_save = page;
    let app_save = app_state;

    let mut modal = Modal::new(
        "cursor-model-editor-modal",
        if is_editing {
            t("编辑模型")
        } else {
            t("添加模型")
        },
    )
    .full_height()
    .body(body)
    .on_close(move |_, _, cx| {
        p_close_mask.update(cx, |pg, cx| {
            pg.editor = None;
            cx.notify();
        });
    });

    if let Some(b) = test_banner {
        modal = modal.banner(b);
    }

    modal
        .footer(
            Btn::secondary("ed-cancel-btn", t("取消"))
                .disabled(saving)
                .on_click(move |_, _, cx| {
                    p_cancel.update(cx, |pg, cx| {
                        pg.editor = None;
                        cx.notify();
                    });
                }),
        )
        .footer(
            Btn::secondary(
                "ed-save-and-test-btn",
                if saving {
                    t("处理中…")
                } else {
                    t("保存并测试")
                },
            )
            .disabled(saving)
            .on_click(move |_, _, cx| {
                save_editor_action(&p_save_test, &app_save_test, true, cx);
            }),
        )
        .footer(
            Btn::primary(
                "ed-save-btn",
                if saving {
                    t("处理中…")
                } else {
                    t("保存")
                },
            )
            .disabled(saving)
            .on_click(move |_, _, cx| {
                save_editor_action(&p_save, &app_save, false, cx);
            }),
        )
}

fn toggle_json_box(
    pal: &Palette,
    id: &'static str,
    label: String,
    enabled: bool,
    textarea: &Entity<TextareaState>,
    on_toggle: impl Fn(bool, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    v_flex()
        .p(px(12.0))
        .gap(px(10.0))
        .rounded(RADIUS_CONTROL)
        .bg(pal.bg_surface_subtle)
        .border_1()
        .border_color(pal.border_hairline)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(FONT_XS)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.fg_primary)
                        .child(SharedString::from(label)),
                )
                .child(Toggle::new(id, enabled).on_change(on_toggle)),
        )
        .when(enabled, |el| el.child(Textarea::new(textarea).h(px(110.0))))
}

fn discover_models_action(
    page: &Entity<ModelsPage>,
    app_state: &Entity<AppState>,
    cx: &mut gpui_kit::App,
) {
    let input = {
        let Some(ed) = page.read(cx).editor.as_ref() else {
            return;
        };
        match ed.build_discovery_input(cx) {
            Ok(inp) => inp,
            Err(err) => {
                page.update(cx, |pg, cx| {
                    if let Some(ed) = pg.editor.as_mut() {
                        ed.form_error = Some(err.clone());
                        cx.notify();
                    }
                });
                app_state.update(cx, |s, cx| s.toast_warning(err, cx));
                return;
            }
        }
    };
    page.update(cx, |pg, cx| {
        if let Some(ed) = pg.editor.as_mut() {
            ed.discovering = true;
            ed.form_error = None;
            cx.notify();
        }
    });
    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        control
            .discover_models(&input)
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
                if let Some(ed) = pg.editor.as_mut() {
                    ed.discovering = false;
                    match &res {
                        Ok(out) => ed.discovered_models = out.models.clone(),
                        Err(err) => ed.form_error = Some(err.clone()),
                    }
                    cx.notify();
                }
            });
        }
        if let Some(app) = app_weak.upgrade() {
            app.update(cx, |s, cx| match res {
                Ok(_) => s.toast_success(t("已获取模型"), cx),
                Err(err) => s.toast_error(err, cx),
            });
        }
    })
    .detach();
}

fn save_editor_action(
    page: &Entity<ModelsPage>,
    app_state: &Entity<AppState>,
    and_test: bool,
    cx: &mut gpui_kit::App,
) {
    let (editing_hash, input) = {
        let Some(ed) = page.read(cx).editor.as_ref() else {
            return;
        };
        match ed.build_input(cx) {
            Ok(inp) => (ed.editing_hash.clone(), inp),
            Err(err) => {
                page.update(cx, |pg, cx| {
                    if let Some(ed) = pg.editor.as_mut() {
                        ed.form_error = Some(err.clone());
                        cx.notify();
                    }
                });
                app_state.update(cx, |s, cx| s.toast_warning(err, cx));
                return;
            }
        }
    };

    page.update(cx, |pg, cx| {
        if let Some(ed) = pg.editor.as_mut() {
            ed.saving = true;
            ed.form_error = None;
            cx.notify();
        }
    });

    let runtime = cx.global::<DesktopRuntime>().clone();
    let rx = runtime.call(move |control| async move {
        let saved = if let Some(hash) = editing_hash {
            control
                .update_model(&hash, &input)
                .await
                .map_err(|e| e.to_string())?
        } else {
            control
                .create_models(std::slice::from_ref(&input))
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .next()
                .ok_or_else(|| "create_models returned empty".to_owned())?
        };
        let models = control.models().await.unwrap_or_default();
        let default_id = control.default_model_id().await.ok().flatten();
        let harness = control.cursor_harness().status().await.ok();
        Ok::<_, String>((saved, models, default_id, harness))
    });

    let p_weak = page.downgrade();
    let app_weak = app_state.downgrade();
    cx.spawn(async move |cx| {
        let Ok(res) = rx.await else {
            return;
        };
        match res {
            Ok((saved, models, default_id, harness)) => {
                let saved_hash = saved.model_hash.clone();
                if let Some(p) = p_weak.upgrade() {
                    p.update(cx, |pg, cx| {
                        if and_test {
                            if let Some(ed) = pg.editor.as_mut() {
                                ed.saving = false;
                                ed.editing_hash = Some(saved_hash.clone());
                            }
                        } else {
                            pg.editor = None;
                        }
                        cx.notify();
                    });
                }
                if let Some(app) = app_weak.upgrade() {
                    app.update(cx, |s, cx| {
                        s.models = models;
                        s.default_model_id = default_id;
                        if let Some(h) = harness {
                            s.cursor_harness = Some(h);
                        }
                        if and_test {
                            s.test_model(saved_hash, cx);
                        } else {
                            s.toast_success(t("已保存"), cx);
                        }
                    });
                }
            }
            Err(err) => {
                if let Some(p) = p_weak.upgrade() {
                    p.update(cx, |pg, cx| {
                        if let Some(ed) = pg.editor.as_mut() {
                            ed.saving = false;
                            ed.form_error = Some(err.clone());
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
