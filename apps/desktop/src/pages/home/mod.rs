//! Overview page (`数据概览`) ported 1:1 from `features/home/`:
//! - Right `PageActions`: `Capsule::presets` (`近1小时`, `近1自然日`, `近10分钟`, `近一周`,
//!   `近一个月`, `自定义` popover) + spinning `refresh` icon button.
//! - Hero `Card`: 4-column hairline-divided `HomeMetrics` strip (`HFKos` display numbers +
//!   `information-outline` tooltips), smooth dual-area spline chart (`DailyTokenUsageChart`
//!   via `gpui_kit::component::chart::AreaChart`), and proportional composition bar + legend.
//! - Bottom `Card`: responsive 53-column × 7-row `365 天活跃热力图` with month axis & tooltips.
use std::time::Duration;

use chrono::{
    Datelike as _, Duration as ChronoDuration, Local, NaiveDate, TimeZone as _, Utc, Weekday,
};
use cursor_server::model::{Overview, OverviewMetrics, TokenUsageGranularity};
use gpui_kit::{
    Anchor, App, AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Window,
    base::{Transition, transition},
    component::{
        Selectable, chart::AreaChart, h_flex, input::InputState, popover::Popover,
        tooltip::Tooltip, v_flex,
    },
    div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    format::{
        format_compact_number, format_int_with_commas, format_metric_pair, format_time_input,
        format_usd, parse_time_input,
    },
    i18n::{Locale, current_locale, t, tf},
    state::{AppState, QuickRangePreset, TimeRangePreset},
    theme::{
        FONT_2XS, FONT_XS, NUMBER_FONT, PAGE_MAX_WIDTH, PAGE_PADDING, Palette, RADIUS_OVERLAY,
        palette,
    },
    ui::{
        Btn, Capsule, CapsuleItem, MultiSelect, build_model_select_options, card, icon, page_frame,
        text_input,
    },
};

#[derive(Clone, PartialEq, Eq)]
struct BucketTick {
    index: usize,
    label: SharedString,
}

impl From<BucketTick> for SharedString {
    fn from(tick: BucketTick) -> Self {
        tick.label
    }
}

#[derive(Clone)]
struct ChartBucket {
    index: usize,
    bucket_start_ms: i64,
    axis_label: SharedString,
    granularity: TokenUsageGranularity,
    input_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    output_tokens: i64,
}

impl ChartBucket {
    fn total(&self) -> f64 {
        (self.input_tokens + self.cache_read_tokens + self.cache_write_tokens + self.output_tokens)
            as f64
    }
}

pub struct OverviewPage {
    app_state: Entity<AppState>,
    custom_start_input: Entity<InputState>,
    custom_end_input: Entity<InputState>,
    draft_models: Vec<String>,
    inputs_initialized: bool,
}

impl OverviewPage {
    pub fn new(app_state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&app_state, |_, _, cx| cx.notify()).detach();
        let custom_start_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t("如：2026-08-23 09:00、1小时前")));
        let custom_end_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("如：现在、2026-08-23 18:00")));
        cx.observe(&custom_start_input, |_, _, cx| cx.notify())
            .detach();
        cx.observe(&custom_end_input, |_, _, cx| cx.notify())
            .detach();

        Self {
            app_state,
            custom_start_input,
            custom_end_input,
            draft_models: Vec::new(),
            inputs_initialized: false,
        }
    }

    fn ensure_default_custom_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inputs_initialized {
            return;
        }
        self.inputs_initialized = true;
        let now_ms = Utc::now().timestamp_millis();
        let start_str = format_time_input(now_ms - 3_600_000);
        let end_str = format_time_input(now_ms);
        self.custom_start_input
            .update(cx, |s, cx| s.set_value(start_str, window, cx));
        self.custom_end_input
            .update(cx, |s, cx| s.set_value(end_str, window, cx));
    }
}

#[derive(IntoElement)]
struct CustomCapsuleTrigger {
    active: bool,
    open: bool,
}

impl Selectable for CustomCapsuleTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl gpui_kit::RenderOnce for CustomCapsuleTrigger {
    fn render(self, _window: &mut Window, cx: &mut gpui_kit::App) -> impl IntoElement {
        let p = crate::theme::current(cx);
        let active = self.active || self.open;
        div()
            .id("ov-custom-preset-btn")
            .h(px(24.0))
            .flex()
            .items_center()
            .px(px(9.0))
            .rounded(px(7.0))
            .border_1()
            .text_size(FONT_2XS)
            .whitespace_nowrap()
            .cursor_pointer()
            .map(|el| {
                if active {
                    el.bg(p.bg_capsule_active)
                        .border_color(p.capsule_active_border)
                        .text_color(p.capsule_active_fg)
                        .font_weight(FontWeight::SEMIBOLD)
                } else {
                    el.border_color(gpui_kit::transparent_black())
                        .text_color(p.fg_muted)
                        .font_weight(FontWeight::MEDIUM)
                        .hover(move |s| s.text_color(p.fg_primary))
                }
            })
            .child(SharedString::from(t("自定义")))
    }
}

impl Render for OverviewPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_default_custom_inputs(window, cx);
        let state = self.app_state.read(cx);
        let pal = palette(state.theme);
        let busy = state.busy;
        let active_preset = state.time_range;
        let active_quick = state.quick_preset;
        let pricing = state.pricing;
        let model_options = build_model_select_options(&state.models, &state.plugins);

        let ov = state.overview.clone();
        let cal_ov = state.overview_calendar.clone().or_else(|| ov.clone());
        let metrics = ov
            .as_ref()
            .map(|o| o.metrics.clone())
            .unwrap_or(OverviewMetrics {
                llm_calls: 0,
                successful_calls: 0,
                failed_calls: 0,
                token_usage: 0,
                prompt_tokens: 0,
                input_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 0,
            });

        let actions =
            self.render_actions(&pal, active_preset, active_quick, busy, model_options, cx);

        let hero_card = card(&pal)
            .flex_1()
            .min_h(px(224.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(render_metrics_strip(&pal, &metrics, &pricing))
            .child(
                div()
                    .flex_1()
                    .min_h(px(108.0))
                    .px(px(8.0))
                    .pt(px(4.0))
                    .pb(px(2.0))
                    .overflow_hidden()
                    .child(render_daily_area_chart(&pal, ov.as_ref())),
            )
            .child(render_composition_footer(&pal, &metrics, window, cx));

        let heatmap_card = render_contribution_heatmap(&pal, cal_ov.as_ref(), window);

        let body = v_flex()
            .size_full()
            .min_h_0()
            .gap(px(10.0))
            .child(hero_card)
            .child(heatmap_card);

        page_frame(
            &pal,
            "overview-page",
            Some(SharedString::from(t("数据概览"))),
            Some(actions),
            body,
            false,
        )
    }
}

impl OverviewPage {
    fn render_actions(
        &self,
        pal: &Palette,
        active_preset: TimeRangePreset,
        active_quick: Option<QuickRangePreset>,
        busy: bool,
        model_options: Vec<crate::ui::SelectOption>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let items: Vec<CapsuleItem> = TimeRangePreset::BAR_PRESETS
            .into_iter()
            .map(|preset| {
                let app = self.app_state.clone();
                CapsuleItem::new(preset.label(), active_preset == preset, move |_, _, cx| {
                    app.update(cx, |s, cx| s.set_time_range(preset, cx));
                })
            })
            .collect();

        let custom_popover =
            self.render_custom_popover(pal, active_preset, active_quick, model_options, cx);

        let app_refresh = self.app_state.clone();
        h_flex()
            .items_center()
            .gap(px(6.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(2.0))
                    .p(px(2.0))
                    .bg(pal.bg_capsule)
                    .border_1()
                    .border_color(pal.border_capsule)
                    .rounded(px(9.0))
                    .child(
                        // Render the 5 direct presets seamlessly next to the Popover-backed `自定义` button.
                        h_flex().items_center().gap(px(2.0)).children(
                            items.into_iter().enumerate().map(|(idx, item)| {
                                let is_active = item.active;
                                let p = *pal;
                                div()
                                    .id(("ov-preset", idx))
                                    .h(px(24.0))
                                    .flex()
                                    .items_center()
                                    .px(px(9.0))
                                    .rounded(px(7.0))
                                    .border_1()
                                    .text_size(FONT_2XS)
                                    .whitespace_nowrap()
                                    .cursor_pointer()
                                    .map(|el| {
                                        if is_active {
                                            el.bg(p.bg_capsule_active)
                                                .border_color(p.capsule_active_border)
                                                .text_color(p.capsule_active_fg)
                                                .font_weight(FontWeight::SEMIBOLD)
                                        } else {
                                            el.border_color(gpui_kit::transparent_black())
                                                .text_color(p.fg_muted)
                                                .font_weight(FontWeight::MEDIUM)
                                                .hover(move |s| s.text_color(p.fg_primary))
                                        }
                                    })
                                    .on_click(item.on_click)
                                    .child(item.label)
                            }),
                        ),
                    )
                    .child(custom_popover),
            )
            .child(
                Btn::icon("ov-refresh-btn", "refresh")
                    .spinning(busy)
                    .disabled(busy)
                    .tooltip(t("刷新"))
                    .on_click(move |_, _, cx| {
                        app_refresh.update(cx, |s, cx| s.refresh_all(cx));
                    }),
            )
            .into_any_element()
    }

    fn render_custom_popover(
        &self,
        pal: &Palette,
        active_preset: TimeRangePreset,
        active_quick: Option<QuickRangePreset>,
        model_options: Vec<crate::ui::SelectOption>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = *pal;
        let start_input = self.custom_start_input.clone();
        let end_input = self.custom_end_input.clone();
        let draft_models = self.draft_models.clone();
        let page_entity = cx.entity();
        let app_state = self.app_state.clone();

        let start_val = self.custom_start_input.read(cx).value().to_string();
        let end_val = self.custom_end_input.read(cx).value().to_string();
        let parsed_range = parse_time_input(&start_val)
            .zip(parse_time_input(&end_val))
            .filter(|(s, e)| s < e);

        Popover::new("ov-custom-popover")
            .anchor(Anchor::TopRight)
            .offset(px(5.0))
            .trigger_style(StyleRefinement::default())
            .trigger(CustomCapsuleTrigger {
                active: active_preset == TimeRangePreset::Custom,
                open: false,
            })
            .p(px(14.0))
            .w(px(300.0))
            .bg(p.dropdown_bg)
            .border_1()
            .border_color(p.dropdown_border)
            .rounded(RADIUS_OVERLAY)
            .content(move |_, _, cx| {
                let p = crate::theme::current(cx);
                let pop = cx.entity();
                let pop_for_4h = pop.clone();
                let pop_for_24h = pop.clone();
                let pop_for_cancel = pop.clone();
                let pop_for_apply = pop.clone();

                let app_4h = app_state.clone();
                let app_24h = app_state.clone();
                let app_apply = app_state.clone();

                let start_4h = start_input.clone();
                let end_4h = end_input.clone();
                let start_24h = start_input.clone();
                let end_24h = end_input.clone();

                let models_4h = draft_models.clone();
                let models_24h = draft_models.clone();
                let models_apply = draft_models.clone();
                let page_for_multi = page_entity.clone();

                let quick_items = vec![
                    CapsuleItem::new(
                        t("近4小时"),
                        active_quick == Some(QuickRangePreset::FourHours),
                        move |_, window, cx| {
                            let end = Utc::now().timestamp_millis();
                            let start = end - 4 * 3_600_000;
                            start_4h.update(cx, |i, cx| {
                                i.set_value(format_time_input(start), window, cx)
                            });
                            end_4h.update(cx, |i, cx| {
                                i.set_value(format_time_input(end), window, cx)
                            });
                            app_4h.update(cx, |s, cx| {
                                s.apply_custom_overview(
                                    start,
                                    end,
                                    Some(QuickRangePreset::FourHours),
                                    models_4h.clone(),
                                    cx,
                                );
                            });
                            pop_for_4h.update(cx, |st, cx| st.dismiss(window, cx));
                        },
                    ),
                    CapsuleItem::new(
                        t("近24小时"),
                        active_quick == Some(QuickRangePreset::TwentyFourHours),
                        move |_, window, cx| {
                            let end = Utc::now().timestamp_millis();
                            let start = end - 24 * 3_600_000;
                            start_24h.update(cx, |i, cx| {
                                i.set_value(format_time_input(start), window, cx)
                            });
                            end_24h.update(cx, |i, cx| {
                                i.set_value(format_time_input(end), window, cx)
                            });
                            app_24h.update(cx, |s, cx| {
                                s.apply_custom_overview(
                                    start,
                                    end,
                                    Some(QuickRangePreset::TwentyFourHours),
                                    models_24h.clone(),
                                    cx,
                                );
                            });
                            pop_for_24h.update(cx, |st, cx| st.dismiss(window, cx));
                        },
                    ),
                ];

                v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(Capsule::presets("ov-quick-presets", quick_items))
                    .child(
                        v_flex()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(FONT_2XS)
                                    .text_color(p.fg_muted)
                                    .child(SharedString::from(t("开始时间"))),
                            )
                            .child(text_input(&start_input)),
                    )
                    .child(
                        v_flex()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(FONT_2XS)
                                    .text_color(p.fg_muted)
                                    .child(SharedString::from(t("结束时间"))),
                            )
                            .child(text_input(&end_input)),
                    )
                    .child(
                        v_flex()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(FONT_2XS)
                                    .text_color(p.fg_muted)
                                    .child(SharedString::from(t("模型"))),
                            )
                            .child(
                                MultiSelect::new(
                                    "ov-model-multiselect",
                                    draft_models.clone(),
                                    model_options.clone(),
                                )
                                .on_change(move |next, _, cx| {
                                    page_for_multi.update(cx, |pg, cx| {
                                        pg.draft_models = next;
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .child(
                        h_flex()
                            .justify_end()
                            .gap(px(8.0))
                            .pt(px(4.0))
                            .child(
                                Btn::secondary("ov-custom-cancel", t("取消"))
                                    .small()
                                    .on_click(move |_, window, cx| {
                                        pop_for_cancel.update(cx, |st, cx| st.dismiss(window, cx));
                                    }),
                            )
                            .child(
                                Btn::primary("ov-custom-apply", t("应用"))
                                    .small()
                                    .disabled(parsed_range.is_none())
                                    .on_click(move |_, window, cx| {
                                        if let Some((s, e)) = parsed_range {
                                            app_apply.update(cx, |st, cx| {
                                                st.apply_custom_overview(
                                                    s,
                                                    e,
                                                    None,
                                                    models_apply.clone(),
                                                    cx,
                                                );
                                            });
                                            pop_for_apply
                                                .update(cx, |st, cx| st.dismiss(window, cx));
                                        }
                                    }),
                            ),
                    )
            })
    }
}

fn rate_text(rate: Option<f64>) -> String {
    match rate {
        Some(r) => format!("{:.1}%", r.clamp(0.0, 1.0) * 100.0),
        None => t("暂无数据"),
    }
}

fn calc_rate(num: i64, den: i64) -> Option<f64> {
    (den > 0).then(|| num as f64 / den as f64)
}

fn price_tokens(tokens: i64, per_million: f64) -> f64 {
    (tokens.max(0) as f64 / 1_000_000.0) * per_million
}

fn render_metrics_strip(
    pal: &Palette,
    m: &OverviewMetrics,
    pricing: &cursor_server::store::TokenPricingSettings,
) -> impl IntoElement {
    let input_tokens = m
        .prompt_tokens
        .saturating_sub(m.cache_read_tokens)
        .saturating_sub(m.cache_write_tokens);
    let output_tokens = m.token_usage.saturating_sub(m.prompt_tokens);

    let default_hit_rate = calc_rate(m.cache_read_tokens, m.cache_read_tokens + input_tokens);
    let reuse_rate = calc_rate(
        m.cache_read_tokens,
        m.cache_read_tokens + m.cache_write_tokens + input_tokens,
    );
    let success_rate = calc_rate(m.successful_calls, m.llm_calls);

    let cost_in = price_tokens(input_tokens, pricing.input_per_million);
    let cost_out = price_tokens(output_tokens, pricing.output_per_million);
    let cost_cr = price_tokens(m.cache_read_tokens, pricing.cache_read_per_million);
    let cost_cw = price_tokens(m.cache_write_tokens, pricing.cache_write_per_million);
    let total_cost = cost_in + cost_out + cost_cr + cost_cw;
    let cache_cost = cost_cr + cost_cw;
    let saved_cost = price_tokens(
        m.cache_read_tokens,
        (pricing.input_per_million - pricing.cache_read_per_million).max(0.0),
    );

    let tokens_tip = [
        t("总请求 Token 包含提示词和模型输出。"),
        String::new(),
        tf(
            "总请求：{tokens}",
            &[("tokens", &format_metric_pair(m.token_usage))],
        ),
        tf(
            "提示词：{tokens}",
            &[("tokens", &format_metric_pair(m.prompt_tokens))],
        ),
        tf(
            "输出推算：{tokens}",
            &[("tokens", &format_metric_pair(output_tokens))],
        ),
        tf(
            "非缓存输入：{tokens}",
            &[("tokens", &format_metric_pair(input_tokens))],
        ),
        tf(
            "缓存读取：{tokens}",
            &[("tokens", &format_metric_pair(m.cache_read_tokens))],
        ),
        tf(
            "缓存写入：{tokens}",
            &[("tokens", &format_metric_pair(m.cache_write_tokens))],
        ),
    ]
    .join("\n");

    let cache_tip = [
        tf("当前：{rate}", &[("rate", &rate_text(default_hit_rate))]),
        t("公式：缓存读取 /（缓存读取 + 非缓存输入）"),
        tf(
            "默认 {defaultRate} / 计入创建 {reuseRate}",
            &[
                ("defaultRate", &rate_text(default_hit_rate)),
                ("reuseRate", &rate_text(reuse_rate)),
            ],
        ),
    ]
    .join("\n");

    let calls_tip = [
        t("按历史 LLM 调用记录汇总，进行中的调用不计入。"),
        String::new(),
        tf(
            "总调用：{count}",
            &[("count", &format_metric_pair(m.llm_calls))],
        ),
        tf(
            "成功调用：{count}",
            &[("count", &format_metric_pair(m.successful_calls))],
        ),
        tf(
            "异常调用：{count}",
            &[("count", &format_metric_pair(m.failed_calls))],
        ),
        tf("成功占比：{rate}", &[("rate", &rate_text(success_rate))]),
    ]
    .join("\n");

    let cost_tip = [
        t("按配置的 Token 价格估算。"),
        tf("合计：{cost}", &[("cost", &format_usd(total_cost))]),
    ]
    .join("\n");

    h_flex()
        .w_full()
        .flex_none()
        .border_b_1()
        .border_color(pal.border_hairline)
        .child(metric_cell(
            pal,
            false,
            "ov-info-tokens",
            t("Token 消耗"),
            tokens_tip,
            Some((
                tf(
                    "输出 {tokens}",
                    &[("tokens", &format_compact_number(output_tokens))],
                ),
                pal.accent_text,
            )),
            format_compact_number(m.token_usage),
            pal.fg_primary,
            tf(
                "提示词 {tokens}",
                &[("tokens", &format_compact_number(m.prompt_tokens))],
            ),
        ))
        .child(metric_cell(
            pal,
            true,
            "ov-info-cache",
            t("缓存命中率"),
            cache_tip,
            default_hit_rate.map(|r| (if r >= 0.5 { t("高效") } else { t("一般") }, pal.success)),
            match default_hit_rate {
                Some(r) => format!("{:.1}%", r * 100.0),
                None => "--".into(),
            },
            pal.success,
            tf(
                "缓存读取 {tokens}",
                &[("tokens", &format_compact_number(m.cache_read_tokens))],
            ),
        ))
        .child(metric_cell(
            pal,
            true,
            "ov-info-calls",
            t("LLM 调用"),
            calls_tip,
            success_rate.map(|r| {
                (
                    tf("成功率 {rate}", &[("rate", &format!("{:.1}%", r * 100.0))]),
                    pal.fg_muted,
                )
            }),
            format_compact_number(m.llm_calls),
            pal.fg_primary,
            tf(
                "成功 {successful} / 异常 {failed}",
                &[
                    ("successful", &format_compact_number(m.successful_calls)),
                    ("failed", &format_compact_number(m.failed_calls)),
                ],
            ),
        ))
        .child(metric_cell(
            pal,
            true,
            "ov-info-cost",
            t("价值估算"),
            cost_tip,
            Some((
                tf("缓存读写 {cost}", &[("cost", &format_usd(cache_cost))]),
                pal.fg_muted,
            )),
            format_usd(total_cost),
            pal.fg_primary,
            if saved_cost > 0.0 {
                tf("缓存节省约 {cost}", &[("cost", &format_usd(saved_cost))])
            } else {
                t("按本地价格表估算")
            },
        ))
}

#[allow(clippy::too_many_arguments)]
fn metric_cell(
    pal: &Palette,
    left_divider: bool,
    tip_id: &'static str,
    label: String,
    tooltip_text: String,
    badge: Option<(String, Hsla)>,
    value: String,
    value_color: Hsla,
    secondary: String,
) -> impl IntoElement {
    let tip = SharedString::from(tooltip_text);
    v_flex()
        .flex_1()
        .min_w_0()
        .px(px(16.0))
        .py(px(12.0))
        .gap(px(4.0))
        .when(left_divider, |el| {
            el.border_l_1().border_color(pal.border_hairline)
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(FONT_2XS)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.fg_muted)
                        .whitespace_nowrap()
                        .child(SharedString::from(label))
                        .child(
                            div()
                                .id(tip_id)
                                .size(px(15.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity(0.58)
                                .hover(|s| s.opacity(1.0))
                                .child(icon("information-outline", px(13.0), pal.fg_muted))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tip.clone()).build(window, cx)
                                }),
                        ),
                )
                .when_some(badge, |el, (text, color)| {
                    el.child(
                        div()
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(color)
                            .child(SharedString::from(text)),
                    )
                }),
        )
        .child(
            div()
                .truncate()
                .font_family(NUMBER_FONT)
                .text_size(px(24.0))
                .line_height(px(27.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(value_color)
                .child(SharedString::from(value)),
        )
        .child(
            div()
                .truncate()
                .text_size(FONT_2XS)
                .text_color(pal.fg_muted)
                .child(SharedString::from(secondary)),
        )
}

fn format_axis_label(bucket_start_ms: i64, granularity: TokenUsageGranularity) -> String {
    match granularity {
        TokenUsageGranularity::Minute => Local
            .timestamp_millis_opt(bucket_start_ms)
            .single()
            .map(|dt| dt.format("%H:%M").to_string())
            .unwrap_or_default(),
        TokenUsageGranularity::Hour => Local
            .timestamp_millis_opt(bucket_start_ms)
            .single()
            .map(|dt| dt.format("%H:00").to_string())
            .unwrap_or_default(),
        TokenUsageGranularity::Day => Utc
            .timestamp_millis_opt(bucket_start_ms)
            .single()
            .map(|dt| match dt.weekday() {
                Weekday::Sat => t("周六"),
                Weekday::Sun => t("周日"),
                _ => format!("{}/{}", dt.month(), dt.day()),
            })
            .unwrap_or_default(),
    }
}

fn format_tooltip_time(bucket_start_ms: i64, granularity: TokenUsageGranularity) -> String {
    match granularity {
        TokenUsageGranularity::Day => Utc
            .timestamp_millis_opt(bucket_start_ms)
            .single()
            .map(|dt| format!("{}/{}", dt.month(), dt.day()))
            .unwrap_or_default(),
        _ => Local
            .timestamp_millis_opt(bucket_start_ms)
            .single()
            .map(|dt| format!("{}/{} {}", dt.month(), dt.day(), dt.format("%H:%M")))
            .unwrap_or_default(),
    }
}

fn render_daily_area_chart(pal: &Palette, overview: Option<&Overview>) -> impl IntoElement {
    let granularity = overview
        .map(|o| o.token_usage_granularity)
        .unwrap_or(TokenUsageGranularity::Day);

    let buckets: Vec<ChartBucket> = match overview {
        Some(ov) if !ov.token_usage_series.is_empty() => ov
            .token_usage_series
            .iter()
            .enumerate()
            .map(|(index, b)| ChartBucket {
                index,
                bucket_start_ms: b.bucket_start_ms,
                axis_label: SharedString::from(format_axis_label(b.bucket_start_ms, granularity)),
                granularity,
                input_tokens: b.input_tokens,
                cache_read_tokens: b.cache_read_tokens,
                cache_write_tokens: b.cache_write_tokens,
                output_tokens: b.output_tokens,
            })
            .collect(),
        _ => {
            let now_ms = Utc::now().timestamp_millis();
            let day_ms = 86_400_000_i64;
            let today_start = (now_ms / day_ms) * day_ms;
            (0..30)
                .map(|idx| {
                    let ms = today_start - (29 - idx as i64) * day_ms;
                    ChartBucket {
                        index: idx,
                        bucket_start_ms: ms,
                        axis_label: SharedString::from(format_axis_label(
                            ms,
                            TokenUsageGranularity::Day,
                        )),
                        granularity: TokenUsageGranularity::Day,
                        input_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        output_tokens: 0,
                    }
                })
                .collect()
        }
    };

    let max_total = buckets
        .iter()
        .map(ChartBucket::total)
        .fold(0.0_f64, f64::max)
        .max(10.0);
    let tick_count = buckets.len().clamp(2, 15);

    let total_fill = linear_gradient(
        180.0,
        linear_color_stop(pal.chart_total_fill_top, 0.0),
        linear_color_stop(pal.chart_total_fill_bottom, 1.0),
    );
    let cache_fill = linear_gradient(
        180.0,
        linear_color_stop(pal.chart_cache_fill_top, 0.0),
        linear_color_stop(pal.chart_cache_fill_bottom, 1.0),
    );
    let p = *pal;

    let total_zero_step = buckets.windows(2).any(|w| {
        (w[0].total() == 0.0 && w[1].total() > 0.0) || (w[0].total() > 0.0 && w[1].total() == 0.0)
    });
    let cache_zero_step = buckets.windows(2).any(|w| {
        (w[0].cache_read_tokens == 0 && w[1].cache_read_tokens > 0)
            || (w[0].cache_read_tokens > 0 && w[1].cache_read_tokens == 0)
    });

    let chart = AreaChart::new(buckets)
        .id("daily-token-usage-chart")
        .x(|b| BucketTick {
            index: b.index,
            label: b.axis_label.clone(),
        })
        .y(ChartBucket::total)
        .stroke(pal.chart_input)
        .fill(total_fill);
    let chart = if total_zero_step {
        chart.linear()
    } else {
        chart.natural()
    };
    let chart = chart
        .name(t("总请求"))
        .y(|b| b.cache_read_tokens as f64)
        .stroke(pal.chart_cache_read)
        .fill(cache_fill);
    let chart = if cache_zero_step {
        chart.linear()
    } else {
        chart.natural()
    };
    chart
        .name(t("缓存输入"))
        .y_domain(0.0, max_total)
        .y_tick_count(4)
        .x_tick_count(tick_count)
        .grid(true)
        .grid_dashed(true)
        .x_axis(true)
        .y_axis(false)
        .tooltip_content(move |day, _, _| {
            let total = day.total() as i64;
            v_flex()
                .gap(px(3.0))
                .text_size(FONT_2XS)
                .text_color(p.fg_primary)
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(format_tooltip_time(
                            day.bucket_start_ms,
                            day.granularity,
                        ))),
                )
                .child(SharedString::from(format!(
                    "{}：{}",
                    t("总请求"),
                    format_compact_number(total)
                )))
                .child(tooltip_dot_row(
                    p.chart_input,
                    t("输入（非缓存）"),
                    format_compact_number(day.input_tokens),
                ))
                .child(tooltip_dot_row(
                    p.chart_cache_read,
                    t("缓存输入"),
                    format_compact_number(day.cache_read_tokens),
                ))
                .child(tooltip_dot_row(
                    p.chart_cache_write,
                    t("缓存写入"),
                    format_compact_number(day.cache_write_tokens),
                ))
                .child(tooltip_dot_row(
                    p.chart_output,
                    t("模型输出"),
                    format_compact_number(day.output_tokens),
                ))
        })
}

fn tooltip_dot_row(color: Hsla, label: String, val: String) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap(px(6.0))
        .child(div().size(px(8.0)).rounded_full().bg(color))
        .child(SharedString::from(format!("{label}：{val}")))
}

fn render_composition_footer(
    pal: &Palette,
    m: &OverviewMetrics,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let input_tokens = m
        .prompt_tokens
        .saturating_sub(m.cache_read_tokens)
        .saturating_sub(m.cache_write_tokens);
    let output_tokens = m.token_usage.saturating_sub(m.prompt_tokens);
    let total = input_tokens + m.cache_read_tokens + m.cache_write_tokens + output_tokens;

    let segs = [
        (input_tokens, pal.chart_input),
        (m.cache_read_tokens, pal.chart_cache_read),
        (m.cache_write_tokens, pal.chart_cache_write),
        (output_tokens, pal.chart_output),
    ];
    let animated_segs: Vec<(f32, Hsla)> = segs
        .into_iter()
        .enumerate()
        .filter_map(|(idx, (v, color))| {
            let target_pct = if total > 0 && v > 0 {
                (v as f32 / total as f32).clamp(0.008, 1.0)
            } else {
                0.0
            };
            let pct = transition(
                (idx, "comp-bar-seg"),
                target_pct,
                Transition::new(Duration::from_millis(240)),
                window,
                cx,
            );
            (pct > 0.001).then_some((pct, color))
        })
        .collect();

    let bar = if !animated_segs.is_empty() {
        h_flex()
            .w_full()
            .h(px(5.0))
            .gap(px(2.0))
            .rounded_full()
            .bg(pal.bg_surface_elevated)
            .overflow_hidden()
            .children(animated_segs.into_iter().map(|(pct, color)| {
                div()
                    .h_full()
                    .w(gpui_kit::relative(pct))
                    .rounded_full()
                    .bg(color)
            }))
    } else {
        h_flex()
            .w_full()
            .h(px(5.0))
            .rounded_full()
            .bg(pal.border_hairline)
    };

    let legend_items = [
        (pal.chart_input, t("输入（非缓存）"), input_tokens),
        (pal.chart_cache_read, t("缓存输入"), m.cache_read_tokens),
        (pal.chart_cache_write, t("缓存写入"), m.cache_write_tokens),
        (pal.chart_output, t("模型输出"), output_tokens),
    ];

    v_flex()
        .flex_none()
        .px(px(14.0))
        .pb(px(10.0))
        .gap(px(5.0))
        .child(bar)
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(16.0))
                .gap_y(px(4.0))
                .text_size(FONT_2XS)
                .text_color(pal.fg_muted)
                .children(legend_items.into_iter().map(|(color, label, count)| {
                    h_flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(div().size(px(7.0)).rounded_full().bg(color))
                        .child(SharedString::from(label))
                        .child(
                            div()
                                .text_color(pal.fg_primary)
                                .font_weight(FontWeight::MEDIUM)
                                .child(SharedString::from(format_compact_number(count))),
                        )
                })),
        )
}

fn month_short_label(month: u32) -> String {
    match current_locale() {
        Locale::ZhCn => format!("{month}月"),
        Locale::EnUs => match month {
            1 => "Jan",
            2 => "Feb",
            3 => "Mar",
            4 => "Apr",
            5 => "May",
            6 => "Jun",
            7 => "Jul",
            8 => "Aug",
            9 => "Sep",
            10 => "Oct",
            11 => "Nov",
            _ => "Dec",
        }
        .to_owned(),
        Locale::PtBr => match month {
            1 => "jan.",
            2 => "fev.",
            3 => "mar.",
            4 => "abr.",
            5 => "mai.",
            6 => "jun.",
            7 => "jul.",
            8 => "ago.",
            9 => "set.",
            10 => "out.",
            11 => "nov.",
            _ => "dez.",
        }
        .to_owned(),
    }
}

fn render_contribution_heatmap(
    pal: &Palette,
    overview: Option<&Overview>,
    window: &Window,
) -> impl IntoElement {
    let mut by_date = std::collections::HashMap::<NaiveDate, i64>::new();
    if let Some(ov) = overview {
        for b in &ov.token_usage_series {
            if let Some(dt) = Utc.timestamp_millis_opt(b.bucket_start_ms).single() {
                let d = dt.date_naive();
                let sum =
                    b.input_tokens + b.cache_read_tokens + b.cache_write_tokens + b.output_tokens;
                *by_date.entry(d).or_insert(0) += sum;
            }
        }
    }

    let last_day = Utc::now().date_naive();
    let first_day = last_day - ChronoDuration::days(364);
    let monday_offset = first_day.weekday().num_days_from_monday() as i64;
    let calendar_start = first_day - ChronoDuration::days(monday_offset);

    let max_tokens = (0..365)
        .filter_map(|off| {
            by_date
                .get(&(first_day + ChronoDuration::days(off)))
                .copied()
        })
        .max()
        .unwrap_or(1)
        .max(1);

    #[derive(Clone)]
    struct CellSlot {
        date: NaiveDate,
        tokens: i64,
        level: usize,
    }

    let last_offset = (last_day - calendar_start).num_days();
    let col_count = (last_offset / 7 + 1) as usize;

    let mut columns: Vec<[Option<CellSlot>; 7]> = vec![std::array::from_fn(|_| None); col_count];
    let mut month_ticks: Vec<(u32, i32, usize)> = Vec::new();

    for off in 0..365 {
        let d = first_day + ChronoDuration::days(off);
        let from_start = (d - calendar_start).num_days();
        let col = (from_start / 7) as usize;
        let row = (from_start % 7) as usize;
        let tokens = by_date.get(&d).copied().unwrap_or(0);
        let level = if tokens == 0 {
            0
        } else {
            (((tokens as f64 / max_tokens as f64) * 4.0).ceil() as usize).clamp(1, 4)
        };
        if month_ticks
            .last()
            .is_none_or(|&(m, y, _)| m != d.month() || y != d.year())
        {
            month_ticks.push((d.month(), d.year(), col));
        }
        columns[col][row] = Some(CellSlot {
            date: d,
            tokens,
            level,
        });
    }

    let content_w = (window.viewport_size().width - PAGE_PADDING * 2.0)
        .min(PAGE_MAX_WIDTH)
        .as_f32()
        - 28.0;
    let gap = 2.0_f32;
    let cell_w =
        ((content_w - (col_count.saturating_sub(1) as f32) * gap) / col_count as f32).max(4.0);
    let cell_h = (cell_w / 1.1).clamp(5.0, 9.5);
    let cell_r = (cell_w.min(cell_h) / 4.0).min(3.0);

    let mut placed_labels: Vec<(f32, String)> = Vec::new();
    let mut last_end = -100.0_f32;
    for (month, _year, col) in month_ticks {
        let left = (col as f32 * (cell_w + gap)).min((content_w - 28.0).max(0.0));
        if left >= last_end + 8.0 {
            last_end = left + 28.0;
            placed_labels.push((left, month_short_label(month)));
        }
    }

    card(pal)
        .w_full()
        .flex_none()
        .px(px(14.0))
        .pt(px(10.0))
        .pb(px(8.0))
        .flex()
        .flex_col()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .mb(px(8.0))
                .child(
                    div()
                        .text_size(FONT_XS)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.fg_primary)
                        .child(SharedString::from(t("365 天活跃热力图"))),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(FONT_2XS)
                        .text_color(pal.fg_muted)
                        .child(SharedString::from(t("少")))
                        .children(
                            pal.heatmap_levels
                                .into_iter()
                                .map(|c| div().size(px(9.0)).rounded(px(2.0)).bg(c)),
                        )
                        .child(SharedString::from(t("多"))),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .gap(px(gap))
                .children(columns.into_iter().enumerate().map(|(c_idx, col)| {
                    v_flex()
                        .flex_1()
                        .gap(px(gap))
                        .children(col.into_iter().enumerate().map(|(r_idx, slot)| match slot {
                            Some(cell) => {
                                let color = pal.heatmap_levels[cell.level];
                                let tip = SharedString::from(format!(
                                    "{}\n{}",
                                    cell.date.format("%Y-%m-%d"),
                                    tf(
                                        "Token 用量：{tokens}",
                                        &[("tokens", &format_int_with_commas(cell.tokens))],
                                    )
                                ));
                                div()
                                    .id(("hm-cell", c_idx * 7 + r_idx))
                                    .w_full()
                                    .h(px(cell_h))
                                    .rounded(px(cell_r))
                                    .bg(color)
                                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                    .into_any_element()
                            }
                            None => div().w_full().h(px(cell_h)).into_any_element(),
                        }))
                })),
        )
        .child(
            div()
                .relative()
                .w_full()
                .h(px(14.0))
                .mt(px(4.0))
                .text_size(FONT_2XS)
                .text_color(pal.fg_muted)
                .children(placed_labels.into_iter().map(|(left, text)| {
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(left))
                        .whitespace_nowrap()
                        .child(SharedString::from(text))
                })),
        )
}
