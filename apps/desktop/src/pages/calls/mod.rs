//! Calls Observability page (`调用明细`) ported 1:1 from `features/calls/`:
//! - Right `PageActions`: `230px` search box (`搜索模型 / Call ID / 错误…`) + refresh button.
//! - Filter row: status segmented capsule (`全部`, `成功`, `失败`, `进行中` with counts) +
//!   `196px` model `Select` + `精简列` / `完整列` toggle button.
//! - Table card: `38px` header + `42px` virtualized rows (`v_virtual_list`) with inline-sized
//!   status & route pills.
//! - Wide `fullHeight` `Modal` (`CallDetails`): compact status/route banner + 3 summary metric
//!   cards + pinned underline `Tabs` (`调用信息`, `请求`, `响应流`, `Cursor 追踪`) + read-only
//!   JSON/SSE syntax-highlighted code panels.
use std::{ops::Range, rc::Rc, time::Duration};

use cursor_server::{
    control::{CallDetail, CallSummary},
    model::LlmCallSummary,
};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, FontWeight, HighlightStyle, Hsla,
    InteractiveElement as _, IntoElement, ListSizingBehavior, ParentElement as _, Render,
    ScrollHandle, SharedString, Size, StatefulInteractiveElement as _, Styled as _, StyledText,
    Window,
    base::animation::{EffectTransition, ease_out_cubic},
    component::{
        Sizable as _, VirtualListScrollHandle, h_flex,
        input::{Input, InputState},
        scroll::{ScrollableElement as _, Scrollbar},
        tooltip::Tooltip,
        v_flex, v_virtual_list,
    },
    div, point,
    prelude::FluentBuilder as _,
    px, size,
};

use crate::{
    format::{
        format_compact_number, format_duration_ms, format_int_with_commas, format_timestamp_full,
        format_timestamp_short,
    },
    i18n::t,
    runtime::DesktopRuntime,
    state::AppState,
    theme::{
        CODE_FONT, FONT_2XS, FONT_BASE, FONT_XS, NUMBER_FONT, Palette, RADIUS_CONTROL, palette,
    },
    ui::{
        Btn, Capsule, CapsuleItem, Modal, Pagination, Select, SelectOption, Tabs, card, icon,
        page_frame, paginate_bounds, pill_badge,
    },
};

const MAX_RENDERED_CODE_LINES: usize = 600;
const AUTO_FORMAT_MAX_BYTES: usize = 512 * 1024;
const TOKENIZE_LINE_MAX_BYTES: usize = 4096;
const DEFAULT_CALLS_PAGE_SIZE: usize = 20;
const FULL_TABLE_MIN_WIDTH: f32 = 940.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallStatusFilter {
    #[default]
    All,
    Completed,
    Failed,
    Running,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableDensity {
    #[default]
    Compact,
    Full,
}

pub struct ActiveCallModal {
    pub call_id: String,
    pub loading: bool,
    pub error: Option<String>,
    pub detail: Option<CallDetail>,
    pub tab_index: usize,
    pub formatted_req_headers: String,
    pub formatted_req_body: String,
    pub formatted_resp: String,
    pub formatted_trace: String,
}

pub struct CallsPage {
    app_state: Entity<AppState>,
    search_input: Entity<InputState>,
    status_filter: CallStatusFilter,
    model_filter: String,
    density: TableDensity,
    scroll_handle: VirtualListScrollHandle,
    h_scroll_handle: ScrollHandle,
    page: usize,
    page_size: usize,
    last_calls_revision: u64,
    last_filter_key: (CallStatusFilter, String, String),
    last_page_slice: (usize, usize),
    filtered_cache: Vec<CallSummary>,
    page_rows: Vec<CallSummary>,
    active_modal: Option<ActiveCallModal>,
    pending_detail: Option<(String, Result<CallDetail, String>)>,
}

fn matches_status(call: &LlmCallSummary, filter: CallStatusFilter) -> bool {
    match filter {
        CallStatusFilter::All => true,
        CallStatusFilter::Completed => matches!(call.status.as_str(), "completed" | "succeeded"),
        CallStatusFilter::Failed => matches!(call.status.as_str(), "failed" | "error"),
        CallStatusFilter::Running => !matches!(
            call.status.as_str(),
            "completed" | "succeeded" | "failed" | "error"
        ),
    }
}

fn status_visuals(pal: &Palette, status: &str) -> (String, Hsla, Hsla, Hsla) {
    match status {
        "completed" | "succeeded" => (t("成功"), pal.success, pal.success_soft, pal.success_border),
        "failed" | "error" => (t("失败"), pal.danger, pal.danger_soft, pal.danger_border),
        "running" | "pending" => (
            t("进行中"),
            pal.accent_text,
            pal.accent_soft,
            pal.accent_border,
        ),
        other => (
            other.to_owned(),
            pal.fg_muted,
            pal.bg_surface_elevated,
            pal.border_hairline,
        ),
    }
}

fn route_label(route: &str) -> String {
    match route {
        "cursor_official" => t("Cursor 官方"),
        "external_api" => t("外部 API"),
        _ => "BYOK".into(),
    }
}

/// Pretty-formats JSON or SSE `data: {...}` streams like `formatStructuredText` in `JsonEditor.tsx`.
fn format_structured_text(raw: &str) -> String {
    if raw.is_empty() || raw.len() > AUTO_FORMAT_MAX_BYTES {
        return raw.to_owned();
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw)
        && let Ok(pretty) = serde_json::to_string_pretty(&val)
    {
        return pretty;
    }

    let mut changed = false;
    let mut out_lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("data:") {
            let leading_len = line.len() - trimmed.len();
            let indent = &line[..leading_len];
            let payload = rest.trim();
            if payload != "[DONE]"
                && !payload.is_empty()
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(payload)
                && let Ok(pretty) = serde_json::to_string_pretty(&val)
            {
                changed = true;
                out_lines.push(format!("{indent}data: {pretty}"));
                continue;
            }
        }
        out_lines.push(line.to_owned());
    }
    if changed {
        out_lines.join("\n")
    } else {
        raw.to_owned()
    }
}

impl CallsPage {
    pub fn new(app_state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&app_state, |_, _, cx| cx.notify()).detach();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("搜索模型 / Call ID / 错误…"))
                .clean_on_escape()
        });
        cx.observe(&search_input, |_, _, cx| cx.notify()).detach();
        Self {
            app_state,
            search_input,
            status_filter: CallStatusFilter::All,
            model_filter: "all".into(),
            density: TableDensity::Compact,
            scroll_handle: VirtualListScrollHandle::new(),
            h_scroll_handle: ScrollHandle::new(),
            page: 1,
            page_size: DEFAULT_CALLS_PAGE_SIZE,
            last_calls_revision: u64::MAX,
            last_filter_key: (CallStatusFilter::All, "all".into(), String::new()),
            last_page_slice: (0, 0),
            filtered_cache: Vec::new(),
            page_rows: Vec::new(),
            active_modal: None,
            pending_detail: None,
        }
    }

    fn reset_table_scroll(&self) {
        self.scroll_handle.set_offset(point(px(0.0), px(0.0)));
    }

    fn open_call(&mut self, call_id: String, cx: &mut Context<Self>) {
        self.active_modal = Some(ActiveCallModal {
            call_id: call_id.clone(),
            loading: true,
            error: None,
            detail: None,
            tab_index: 0,
            formatted_req_headers: String::new(),
            formatted_req_body: String::new(),
            formatted_resp: String::new(),
            formatted_trace: String::new(),
        });
        cx.notify();

        let runtime = cx.global::<DesktopRuntime>().clone();
        let cid = call_id.clone();
        let rx = runtime.call(move |control| async move {
            control.call(&cid).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            if let Some(this) = this.upgrade() {
                this.update(cx, |page, cx| {
                    page.pending_detail = Some((call_id, res));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn apply_pending_detail(&mut self) {
        let Some((cid, res)) = self.pending_detail.take() else {
            return;
        };
        let Some(modal) = self.active_modal.as_mut() else {
            return;
        };
        if modal.call_id != cid {
            return;
        }
        modal.loading = false;
        match res {
            Ok(detail) => {
                if let Some(req) = &detail.request {
                    modal.formatted_req_headers =
                        serde_json::to_string_pretty(&req.headers).unwrap_or_else(|_| "{}".into());
                    modal.formatted_req_body =
                        serde_json::to_string_pretty(&req.body).unwrap_or_else(|_| "{}".into());
                }
                if !detail.response_chunks.is_empty() {
                    let combined: String = detail
                        .response_chunks
                        .iter()
                        .map(|c| c.data.as_str())
                        .collect();
                    modal.formatted_resp = format_structured_text(&combined);
                }
                if let Some(trace) = &detail.cursor_trace {
                    modal.formatted_trace = serde_json::to_string_pretty(&serde_json::json!({
                        "trace": trace.trace,
                        "artifacts": trace.artifacts,
                    }))
                    .unwrap_or_else(|_| "{}".into());
                }
                modal.detail = Some(detail);
            }
            Err(err) => {
                modal.error = Some(err);
            }
        }
    }
}

impl Render for CallsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_pending_detail();
        let state = self.app_state.read(cx);
        let pal = palette(state.theme);
        let busy = state.busy;
        let query = self
            .search_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();

        let mut count_completed = 0usize;
        let mut count_failed = 0usize;
        let mut count_running = 0usize;
        let mut distinct_models: Vec<String> = Vec::new();

        for item in &state.calls {
            let c = &item.call;
            if matches_status(c, CallStatusFilter::Completed) {
                count_completed += 1;
            } else if matches_status(c, CallStatusFilter::Failed) {
                count_failed += 1;
            } else {
                count_running += 1;
            }
            let key = if c.display_name.is_empty() {
                c.model_id.clone()
            } else {
                c.display_name.clone()
            };
            if !key.is_empty() && !distinct_models.contains(&key) {
                distinct_models.push(key);
            }
        }
        let count_all = state.calls.len();

        let mut model_opts = vec![SelectOption::new("all", t("全部模型"))];
        for name in distinct_models {
            model_opts.push(SelectOption::new(name.clone(), name));
        }

        let filter_key = (self.status_filter, self.model_filter.clone(), query.clone());
        let filter_changed = filter_key != self.last_filter_key;
        if filter_changed {
            self.last_filter_key = filter_key;
            self.page = 1;
            self.reset_table_scroll();
        }
        let calls_revision = state.calls_revision;
        let filtered_dirty = filter_changed || calls_revision != self.last_calls_revision;
        if filtered_dirty {
            self.last_calls_revision = calls_revision;
            self.filtered_cache = state
                .calls
                .iter()
                .filter(|item| {
                    let c = &item.call;
                    if !matches_status(c, self.status_filter) {
                        return false;
                    }
                    if self.model_filter != "all" {
                        let key = if c.display_name.is_empty() {
                            &c.model_id
                        } else {
                            &c.display_name
                        };
                        if key != &self.model_filter {
                            return false;
                        }
                    }
                    if query.is_empty() {
                        return true;
                    }
                    [
                        c.display_name.as_str(),
                        c.model_id.as_str(),
                        c.call_id.as_str(),
                        c.provider_type.as_str(),
                        c.error_message.as_deref().unwrap_or(""),
                    ]
                    .iter()
                    .any(|f| f.to_ascii_lowercase().contains(&query))
                })
                .cloned()
                .collect();
        }

        let total_filtered = self.filtered_cache.len();
        let (clamped_page, page_count, slice_range) =
            paginate_bounds(total_filtered, self.page, self.page_size);
        if clamped_page != self.page {
            self.page = clamped_page;
            self.reset_table_scroll();
        }
        let page_slice = (self.page, self.page_size);
        if filtered_dirty || page_slice != self.last_page_slice {
            self.last_page_slice = page_slice;
            self.page_rows = self.filtered_cache[slice_range].to_vec();
        }

        let selected_id = self.active_modal.as_ref().map(|m| m.call_id.clone());

        let app_refresh = self.app_state.clone();
        let actions = h_flex()
            .items_center()
            .gap(px(8.0))
            .child(
                Input::new(&self.search_input)
                    .with_size(gpui_kit::component::Size::Medium)
                    .w(px(230.0))
                    .h(px(32.0))
                    .rounded(RADIUS_CONTROL)
                    .text_size(FONT_XS)
                    .prefix(icon("search", px(14.0), pal.fg_muted)),
            )
            .child(
                Btn::icon("calls-refresh-btn", "refresh")
                    .spinning(busy)
                    .disabled(busy)
                    .tooltip(t("刷新"))
                    .on_click(move |_, _, cx| {
                        app_refresh.update(cx, |s, cx| s.refresh_calls(cx));
                    }),
            )
            .into_any_element();

        let mut status_tabs = vec![
            (CallStatusFilter::All, t("全部"), count_all),
            (CallStatusFilter::Completed, t("成功"), count_completed),
            (CallStatusFilter::Failed, t("失败"), count_failed),
        ];
        if count_running > 0 {
            status_tabs.push((CallStatusFilter::Running, t("进行中"), count_running));
        }

        let page_for_model = cx.entity();
        let page_for_density = cx.entity();
        let is_full = self.density == TableDensity::Full;

        let status_capsule_items: Vec<CapsuleItem> = status_tabs
            .into_iter()
            .map(|(flt, label, count)| {
                let page = cx.entity();
                CapsuleItem::new(label, self.status_filter == flt, move |_, _, cx| {
                    page.update(cx, |pg, cx| {
                        pg.status_filter = flt;
                        cx.notify();
                    });
                })
                .count(count)
            })
            .collect();

        let filter_bar = h_flex()
            .flex_none()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(Capsule::segmented(
                "calls-status-capsule",
                status_capsule_items,
            ))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Select::new("calls-model-filter", self.model_filter.clone(), model_opts)
                            .width(px(196.0))
                            .menu_width(px(220.0))
                            .anchor_right()
                            .on_change(move |next, _, cx| {
                                page_for_model.update(cx, |pg, cx| {
                                    pg.model_filter = next;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        div()
                            .id("calls-density-toggle")
                            .h(px(32.0))
                            .px(px(11.0))
                            .rounded(RADIUS_CONTROL)
                            .border_1()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(FONT_XS)
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .map(|el| {
                                if is_full {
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
                            .on_click(move |_, _, cx| {
                                page_for_density.update(cx, |pg, cx| {
                                    pg.density = match pg.density {
                                        TableDensity::Compact => TableDensity::Full,
                                        TableDensity::Full => {
                                            pg.h_scroll_handle.set_offset(point(px(0.0), px(0.0)));
                                            TableDensity::Compact
                                        }
                                    };
                                    cx.notify();
                                });
                            })
                            .child(icon(
                                "columns",
                                px(14.0),
                                if is_full {
                                    pal.accent_text
                                } else {
                                    pal.fg_muted
                                },
                            ))
                            .child(SharedString::from(if is_full {
                                t("完整列")
                            } else {
                                t("精简列")
                            })),
                    ),
            );

        let table_card = self.render_table_card(&pal, selected_id.as_deref(), cx);
        let page_for_change = cx.entity();
        let page_for_size = cx.entity();
        let pagination = Pagination::new(
            "calls-pagination",
            self.page,
            page_count,
            self.page_size,
            total_filtered,
        )
        .on_page_change(move |next_page, _, cx| {
            page_for_change.update(cx, |pg, cx| {
                if pg.page != next_page {
                    pg.page = next_page;
                    pg.reset_table_scroll();
                    cx.notify();
                }
            });
        })
        .on_page_size_change(move |next_size, _, cx| {
            page_for_size.update(cx, |pg, cx| {
                if pg.page_size != next_size {
                    pg.page_size = next_size;
                    pg.page = 1;
                    pg.reset_table_scroll();
                    cx.notify();
                }
            });
        });

        let body = v_flex()
            .size_full()
            .min_h_0()
            .gap(px(10.0))
            .child(filter_bar)
            .child(table_card)
            .child(pagination);

        page_frame(
            &pal,
            "calls-page",
            Some(SharedString::from(t("调用明细"))),
            Some(actions),
            body,
            false,
        )
        .when(self.active_modal.is_some(), |el| {
            el.child(self.render_detail_modal(&pal, cx))
        })
    }
}

impl CallsPage {
    fn render_table_card(
        &self,
        pal: &Palette,
        selected_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_full = self.density == TableDensity::Full;
        let row_count = self.page_rows.len();
        let item_width = if is_full { FULL_TABLE_MIN_WIDTH } else { 800.0 };
        let item_sizes: Rc<Vec<Size<gpui_kit::Pixels>>> =
            Rc::new(vec![size(px(item_width), px(42.0)); row_count]);

        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(38.0))
            .px(px(14.0))
            .gap(px(12.0))
            .items_center()
            .bg(pal.bg_surface_elevated)
            .border_b_1()
            .border_color(pal.border_hairline)
            .text_size(FONT_2XS)
            .font_weight(FontWeight::MEDIUM)
            .text_color(pal.fg_muted)
            .child(
                div()
                    .w(px(108.0))
                    .flex_none()
                    .child(SharedString::from(t("时间"))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.0))
                    .child(SharedString::from(t("模型"))),
            )
            .child(
                div()
                    .w(px(88.0))
                    .flex_none()
                    .child(SharedString::from(t("状态"))),
            )
            .child(
                div()
                    .w(px(94.0))
                    .flex_none()
                    .child(SharedString::from(t("路由"))),
            )
            .when(is_full, |el| {
                el.child(div().w(px(56.0)).flex_none().child("HTTP"))
                    .child(div().w(px(74.0)).flex_none().child("TTFT"))
                    .child(
                        div()
                            .w(px(82.0))
                            .flex_none()
                            .child(SharedString::from(t("缓存读取"))),
                    )
            })
            .child(
                div()
                    .w(px(78.0))
                    .flex_none()
                    .child(SharedString::from(t("耗时"))),
            )
            .child(div().w(px(76.0)).flex_none().child("Tokens"));

        let sel_owned = selected_id.map(str::to_owned);
        let p = *pal;
        let entity = cx.entity();
        let v_handle = self.scroll_handle.clone();
        let h_handle = self.h_scroll_handle.clone();

        let table_column = v_flex()
            .flex_1()
            .min_h_0()
            .h_full()
            .w_full()
            .when(is_full, |el| el.min_w(px(FULL_TABLE_MIN_WIDTH)))
            .child(header)
            .map(|el| {
                if row_count == 0 {
                    el.child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(FONT_BASE)
                            .text_color(p.fg_muted)
                            .child(SharedString::from(t("暂无数据"))),
                    )
                } else {
                    el.child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(
                                v_virtual_list(
                                    entity,
                                    "calls-virtual-table",
                                    item_sizes,
                                    move |page, range, _, cx| {
                                        let p = palette(page.app_state.read(cx).theme);
                                        let is_full = page.density == TableDensity::Full;
                                        range
                                            .filter_map(|idx| {
                                                page.page_rows.get(idx).map(|c| (idx, c))
                                            })
                                            .map(|(idx, summary)| {
                                                let c = &summary.call;
                                                let cid = c.call_id.clone();
                                                let is_sel =
                                                    sel_owned.as_deref() == Some(cid.as_str());
                                                let (st_txt, st_fg, st_bg, st_bd) =
                                                    status_visuals(&p, &c.status);
                                                let page_click = cx.entity();

                                                let primary_model = if c.display_name.is_empty() {
                                                    c.model_id.clone()
                                                } else {
                                                    c.display_name.clone()
                                                };
                                                let secondary_model = (!c.display_name.is_empty()
                                                    && c.display_name != c.model_id)
                                                    .then(|| c.model_id.clone());

                                                h_flex()
                                                    .id(("call-row", idx))
                                                    .w_full()
                                                    .h(px(42.0))
                                                    .px(px(14.0))
                                                    .gap(px(12.0))
                                                    .items_center()
                                                    .border_b_1()
                                                    .border_color(p.border_hairline)
                                                    .text_size(FONT_XS)
                                                    .cursor_pointer()
                                                    .when(is_sel, |r| r.bg(p.accent_soft))
                                                    .when(!is_sel, |r| {
                                                        r.hover(move |s| s.bg(p.list_hover))
                                                    })
                                                    .on_click(move |_, _, cx| {
                                                        page_click.update(cx, |pg, cx| {
                                                            pg.open_call(cid.clone(), cx);
                                                        });
                                                    })
                                                    .child(
                                                        div()
                                                            .w(px(108.0))
                                                            .flex_none()
                                                            .font_family(CODE_FONT)
                                                            .text_size(FONT_2XS)
                                                            .text_color(p.fg_muted)
                                                            .child(SharedString::from(
                                                                format_timestamp_short(
                                                                    c.created_at_ms,
                                                                ),
                                                            )),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .flex_1()
                                                            .min_w(px(140.0))
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .overflow_hidden()
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(p.fg_primary)
                                                                    .child(SharedString::from(
                                                                        primary_model,
                                                                    )),
                                                            )
                                                            .when_some(
                                                                secondary_model,
                                                                |m, sub| {
                                                                    m.child(
                                                                        div()
                                                                            .truncate()
                                                                            .font_family(CODE_FONT)
                                                                            .text_size(FONT_2XS)
                                                                            .text_color(p.fg_muted)
                                                                            .child(
                                                                                SharedString::from(
                                                                                    sub,
                                                                                ),
                                                                            ),
                                                                    )
                                                                },
                                                            ),
                                                    )
                                                    .child(h_flex().w(px(88.0)).flex_none().child(
                                                        pill_badge(
                                                            st_txt,
                                                            st_fg,
                                                            st_bg,
                                                            st_bd,
                                                            Some(st_fg),
                                                        ),
                                                    ))
                                                    .child(h_flex().w(px(94.0)).flex_none().child(
                                                        pill_badge(
                                                            route_label(summary.route),
                                                            p.fg_muted,
                                                            p.bg_surface_elevated,
                                                            p.border_hairline,
                                                            None,
                                                        ),
                                                    ))
                                                    .when(is_full, |r| {
                                                        r.child(
                                                            div()
                                                                .w(px(56.0))
                                                                .flex_none()
                                                                .font_family(CODE_FONT)
                                                                .text_size(FONT_2XS)
                                                                .text_color(p.fg_muted)
                                                                .child(SharedString::from(
                                                                    c.http_status
                                                                        .map(|s| s.to_string())
                                                                        .unwrap_or_else(|| {
                                                                            "-".into()
                                                                        }),
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(px(74.0))
                                                                .flex_none()
                                                                .font_family(CODE_FONT)
                                                                .text_size(FONT_2XS)
                                                                .text_color(p.fg_muted)
                                                                .child(SharedString::from(
                                                                    c.ttft_ms
                                                                        .map(format_duration_ms)
                                                                        .unwrap_or_else(|| {
                                                                            "-".into()
                                                                        }),
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(px(82.0))
                                                                .flex_none()
                                                                .font_family(CODE_FONT)
                                                                .text_size(FONT_2XS)
                                                                .text_color(p.success)
                                                                .child(SharedString::from(
                                                                    c.cache_read_tokens
                                                                        .map(format_compact_number)
                                                                        .unwrap_or_else(|| {
                                                                            "-".into()
                                                                        }),
                                                                )),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .w(px(78.0))
                                                            .flex_none()
                                                            .font_family(CODE_FONT)
                                                            .text_size(FONT_2XS)
                                                            .text_color(p.fg_primary)
                                                            .child(SharedString::from(
                                                                c.duration_ms
                                                                    .map(format_duration_ms)
                                                                    .unwrap_or_else(|| "-".into()),
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(px(76.0))
                                                            .flex_none()
                                                            .font_family(CODE_FONT)
                                                            .text_size(FONT_2XS)
                                                            .text_color(p.fg_primary)
                                                            .child(SharedString::from(
                                                                c.total_tokens
                                                                    .map(format_compact_number)
                                                                    .unwrap_or_else(|| "-".into()),
                                                            )),
                                                    )
                                            })
                                            .collect::<Vec<_>>()
                                    },
                                )
                                .with_sizing_behavior(ListSizingBehavior::Auto)
                                .track_scroll(&v_handle),
                            ),
                    )
                }
            });

        card(pal)
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("calls-table-hscroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .overflow_x_scroll()
                    .track_scroll(&h_handle)
                    .child(table_column),
            )
            .when(row_count > 0, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(38.0))
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .child(Scrollbar::vertical(&self.scroll_handle).viewport_from_layout()),
                )
            })
            .when(is_full, |el| {
                el.child(Scrollbar::horizontal(&self.h_scroll_handle).viewport_from_layout())
            })
    }

    fn render_detail_modal(&self, pal: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let modal = self.active_modal.as_ref().unwrap();
        let summary_item = self
            .app_state
            .read(cx)
            .calls
            .iter()
            .find(|s| s.call.call_id == modal.call_id)
            .cloned()
            .or_else(|| modal.detail.as_ref().map(|d| d.call.clone()));

        let title = summary_item
            .as_ref()
            .map(|s| {
                if !s.call.display_name.is_empty() {
                    s.call.display_name.clone()
                } else {
                    s.call.model_id.clone()
                }
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| t("调用详情"));

        let cid_full = SharedString::from(modal.call_id.clone());
        let cid_copy = modal.call_id.clone();
        let cid_tip = cid_full.clone();
        let app_cid_toast = self.app_state.clone();
        let p_hover = *pal;

        let banner = v_flex()
            .gap(px(10.0))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.0))
                    .overflow_hidden()
                    .when_some(summary_item.as_ref(), |el, s| {
                        let (st_txt, st_fg, st_bg, st_bd) = status_visuals(pal, &s.call.status);
                        el.child(pill_badge(st_txt, st_fg, st_bg, st_bd, Some(st_fg)))
                    })
                    .child(
                        div()
                            .id("call-detail-banner-id")
                            .min_w_0()
                            .max_w(px(380.0))
                            .truncate()
                            .px(px(5.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .font_family(CODE_FONT)
                            .text_size(FONT_2XS)
                            .text_color(pal.fg_muted)
                            .cursor_pointer()
                            .hover(move |s| s.bg(p_hover.list_hover).text_color(p_hover.fg_primary))
                            .tooltip(move |w, cx| Tooltip::new(cid_tip.clone()).build(w, cx))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(cid_copy.clone()));
                                app_cid_toast.update(cx, |s, cx| s.toast_success(t("已复制"), cx));
                            })
                            .child(cid_full),
                    )
                    .when_some(summary_item.as_ref(), |el, s| {
                        el.child(box_pill(pal, s.call.provider_type.clone()))
                            .child(box_pill(pal, route_label(s.route)))
                    }),
            )
            .when_some(summary_item.as_ref(), |el, s| {
                let c = &s.call;
                let dur_str = match (c.duration_ms, c.ttft_ms) {
                    (Some(d), Some(ttft)) => {
                        format!("{} / {}", format_duration_ms(d), format_duration_ms(ttft))
                    }
                    (Some(d), None) => format_duration_ms(d),
                    _ => "-".into(),
                };
                let cr_str = c
                    .cache_read_tokens
                    .map(format_compact_number)
                    .unwrap_or_else(|| "-".into());
                let tot_str = c
                    .total_tokens
                    .map(format_compact_number)
                    .unwrap_or_else(|| "-".into());

                el.child(
                    h_flex()
                        .w_full()
                        .gap(px(10.0))
                        .child(banner_metric_box(
                            pal,
                            t("耗时 / TTFT"),
                            dur_str,
                            pal.fg_primary,
                        ))
                        .child(banner_metric_box(pal, t("缓存读取"), cr_str, pal.success))
                        .child(banner_metric_box(
                            pal,
                            t("总 Token"),
                            tot_str,
                            pal.fg_primary,
                        )),
                )
            });

        let body = if let Some(err) = &modal.error {
            div()
                .p(px(36.0))
                .text_center()
                .text_size(FONT_XS)
                .text_color(pal.danger)
                .child(SharedString::from(err.clone()))
                .into_any_element()
        } else if modal.loading || modal.detail.is_none() {
            div()
                .p(px(36.0))
                .text_center()
                .text_size(FONT_XS)
                .text_color(pal.fg_muted)
                .child(SharedString::from(t("正在加载调用详情…")))
                .into_any_element()
        } else {
            self.render_detail_tabs(pal, modal, cx).into_any_element()
        };

        let close_modal = cx.entity();

        Modal::new("call-detail-modal", title)
            .wide()
            .full_height()
            .fixed_body()
            .banner(banner)
            .body(body)
            .on_close(move |_, _, cx| {
                close_modal.update(cx, |pg, cx| {
                    pg.active_modal = None;
                    cx.notify();
                });
            })
    }

    fn render_detail_tabs(
        &self,
        pal: &Palette,
        modal: &ActiveCallModal,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let detail = modal.detail.as_ref().unwrap();
        let has_trace = detail.cursor_trace.is_some();
        let mut tab_labels = vec![
            SharedString::from(t("调用信息")),
            SharedString::from(t("请求")),
            SharedString::from(t("响应流")),
        ];
        if has_trace {
            tab_labels.push(SharedString::from(t("Cursor 追踪")));
        }

        let page_tab = cx.entity();
        let tab_idx = modal.tab_index.min(tab_labels.len() - 1);

        let content = match tab_idx {
            0 => render_summary_dl(pal, &detail.call, &self.app_state).into_any_element(),
            1 => match &detail.request {
                Some(req) => v_flex()
                    .w_full()
                    .gap(px(12.0))
                    .child(render_code_panel(
                        pal,
                        "req-headers-panel",
                        t("请求头"),
                        None,
                        &modal.formatted_req_headers,
                        &self.app_state,
                    ))
                    .child(render_code_panel(
                        pal,
                        "req-body-panel",
                        t("请求体"),
                        Some(format!(
                            "{}：{} B",
                            t("字节数"),
                            format_int_with_commas(req.byte_count)
                        )),
                        &modal.formatted_req_body,
                        &self.app_state,
                    ))
                    .into_any_element(),
                None => empty_dashed_box(pal, t("未记录请求内容，请开启详细记录后重试。"))
                    .into_any_element(),
            },
            2 => {
                if detail.response_chunks.is_empty() {
                    empty_dashed_box(pal, t("未记录响应内容，请开启详细记录后重试。"))
                        .into_any_element()
                } else {
                    let bytes: i64 = detail.response_chunks.iter().map(|c| c.byte_count).sum();
                    render_code_panel(
                        pal,
                        "resp-stream-panel",
                        t("响应流"),
                        Some(format!(
                            "{}：{} · {}：{} B",
                            t("分块数"),
                            detail.response_chunks.len(),
                            t("字节数"),
                            format_int_with_commas(bytes),
                        )),
                        &modal.formatted_resp,
                        &self.app_state,
                    )
                    .into_any_element()
                }
            }
            _ => {
                let trace = detail.cursor_trace.as_ref().unwrap();
                render_code_panel(
                    pal,
                    "cursor-trace-panel",
                    t("Cursor 追踪"),
                    Some(format!(
                        "Request ID：{} · {}：{}",
                        trace.trace.request_id,
                        t("工件数"),
                        trace.artifacts.len()
                    )),
                    &modal.formatted_trace,
                    &self.app_state,
                )
                .into_any_element()
            }
        };

        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(div().flex_none().px(px(20.0)).pt(px(6.0)).child(
                Tabs::new("call-detail-tabs", tab_labels, tab_idx).on_select(move |idx, _, cx| {
                    page_tab.update(cx, |pg, cx| {
                        if let Some(m) = pg.active_modal.as_mut() {
                            m.tab_index = idx;
                            cx.notify();
                        }
                    });
                }),
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(px(20.0))
                    .pt(px(14.0))
                    .pb(px(18.0))
                    .child(
                        EffectTransition::new(Duration::from_millis(130))
                            .ease(ease_out_cubic)
                            .fade(0.45, 1.0)
                            .slide_y(px(3.0), px(0.0))
                            .apply(
                                div().relative().w_full().child(content),
                                ("call-detail-tab-enter", tab_idx),
                            ),
                    )
                    .overflow_y_scrollbar()
                    .id(("call-detail-tab-scroll", tab_idx)),
            )
    }
}

fn box_pill(pal: &Palette, text: String) -> impl IntoElement {
    div()
        .flex_none()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(6.0))
        .bg(pal.bg_surface_elevated)
        .border_1()
        .border_color(pal.border_hairline)
        .text_size(FONT_2XS)
        .text_color(pal.fg_muted)
        .whitespace_nowrap()
        .child(SharedString::from(text))
}

fn banner_metric_box(
    pal: &Palette,
    label: String,
    value: String,
    value_color: Hsla,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .px(px(12.0))
        .py(px(8.0))
        .gap(px(3.0))
        .rounded(px(8.0))
        .bg(pal.bg_surface_elevated)
        .border_1()
        .border_color(pal.border_hairline)
        .child(
            div()
                .text_size(FONT_2XS)
                .text_color(pal.fg_muted)
                .child(SharedString::from(label)),
        )
        .child(
            div()
                .truncate()
                .font_family(NUMBER_FONT)
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(value_color)
                .child(SharedString::from(value)),
        )
}

fn empty_dashed_box(pal: &Palette, text: String) -> impl IntoElement {
    div()
        .w_full()
        .py(px(24.0))
        .px(px(14.0))
        .rounded(RADIUS_CONTROL)
        .border_1()
        .border_color(pal.border_hairline)
        .bg(pal.bg_surface_subtle)
        .text_center()
        .text_size(FONT_XS)
        .text_color(pal.fg_muted)
        .child(SharedString::from(text))
}

fn opt_str<T: ToString>(v: Option<T>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "-".into())
}

fn timing_ms(v: Option<i64>) -> String {
    v.map(|ms| format!("{ms} ms")).unwrap_or_else(|| "-".into())
}

fn kv_cell(
    pal: &Palette,
    id_idx: usize,
    label: String,
    value: String,
    app_state: &Entity<AppState>,
) -> impl IntoElement {
    let is_empty = value == "-";
    let copy_val = value.clone();
    let show_tooltip = !is_empty && value.chars().count() > 26;
    let tip_val = SharedString::from(value.clone());
    let app_toast = app_state.clone();
    let p = *pal;

    h_flex()
        .id(("call-kv-cell", id_idx))
        .flex_1()
        .min_w_0()
        .h(px(34.0))
        .px(px(12.0))
        .gap(px(10.0))
        .items_center()
        .when(!is_empty, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(p.list_hover))
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_val.clone()));
                    app_toast.update(cx, |s, cx| s.toast_success(t("已复制"), cx));
                })
        })
        .when(show_tooltip, |el| {
            el.tooltip(move |w, cx| Tooltip::new(tip_val.clone()).build(w, cx))
        })
        .child(
            div()
                .w(px(110.0))
                .flex_none()
                .truncate()
                .text_size(FONT_2XS)
                .text_color(pal.fg_muted)
                .child(SharedString::from(label)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(CODE_FONT)
                .text_size(FONT_2XS)
                .text_color(if is_empty {
                    pal.fg_muted
                } else {
                    pal.fg_primary
                })
                .child(SharedString::from(value)),
        )
}

fn render_summary_dl(
    pal: &Palette,
    summary: &CallSummary,
    app_state: &Entity<AppState>,
) -> impl IntoElement {
    let c = &summary.call;

    let error_banner = if c.error_kind.is_some() || c.error_message.is_some() {
        let kind = c.error_kind.clone().unwrap_or_else(|| "error".into());
        let msg = c.error_message.clone().unwrap_or_else(|| kind.clone());
        let copy_err = msg.clone();
        let app_toast = app_state.clone();
        Some(
            v_flex()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .gap(px(6.0))
                .rounded(RADIUS_CONTROL)
                .bg(pal.danger_soft)
                .border_1()
                .border_color(pal.danger_border)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().size(px(6.0)).rounded_full().bg(pal.danger))
                                .child(
                                    div()
                                        .font_family(CODE_FONT)
                                        .text_size(FONT_2XS)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(pal.danger)
                                        .child(SharedString::from(kind)),
                                ),
                        )
                        .child(
                            Btn::secondary("copy-call-error", t("复制"))
                                .small()
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_err.clone(),
                                    ));
                                    app_toast.update(cx, |s, cx| s.toast_success(t("已复制"), cx));
                                }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .font_family(CODE_FONT)
                        .text_size(FONT_2XS)
                        .text_color(pal.fg_primary)
                        .child(SharedString::from(msg)),
                ),
        )
    } else {
        None
    };

    let scalar_fields: Vec<(String, String)> = vec![
        (t("状态"), c.status.clone()),
        ("HTTP Status".into(), opt_str(c.http_status)),
        (
            t("调用类型"),
            if summary.call_kind == "cursor_official" {
                t("Cursor 官方")
            } else {
                "LLM".into()
            },
        ),
        (t("路由"), route_label(summary.route)),
        (
            t("显示名称"),
            if c.display_name.is_empty() {
                "-".into()
            } else {
                c.display_name.clone()
            },
        ),
        ("Model ID".into(), c.model_id.clone()),
        (t("上游类型"), c.provider_type.clone()),
        (t("最终请求类型"), c.request_type.clone()),
        (t("思考强度"), opt_str(c.reasoning_effort.clone())),
        (
            "Fast".into(),
            match c.fast {
                Some(true) => t("是"),
                Some(false) => t("否"),
                None => "-".into(),
            },
        ),
        ("Finish Reason".into(), opt_str(c.finish_reason.clone())),
        (t("详细记录"), if c.detailed { t("是") } else { t("否") }),
        (t("时间"), format_timestamp_full(c.created_at_ms)),
        (t("耗时"), timing_ms(c.duration_ms)),
        ("TTFB".into(), timing_ms(c.ttfb_ms)),
        ("TTFT".into(), timing_ms(c.ttft_ms)),
        ("TTFR".into(), timing_ms(c.ttfr_ms)),
        (t("上游调用序号"), c.provider_call_index.to_string()),
        ("Input Token".into(), opt_str(c.input_tokens)),
        ("Output Token".into(), opt_str(c.output_tokens)),
        ("Cache Read Token".into(), opt_str(c.cache_read_tokens)),
        ("Cache Write Token".into(), opt_str(c.cache_write_tokens)),
        ("Reasoning Token".into(), opt_str(c.reasoning_tokens)),
        ("Total Token".into(), opt_str(c.total_tokens)),
        (t("消息数"), c.message_count.to_string()),
        (t("工具数"), c.tool_count.to_string()),
    ];

    let wide_fields: Vec<(String, String)> = vec![
        (t("上游地址"), c.provider_url.clone()),
        (t("最终请求地址"), c.request_url.clone()),
        ("Call ID".into(), c.call_id.clone()),
        ("Run ID".into(), c.run_id.clone()),
        ("Conversation ID".into(), c.conversation_id.clone()),
        ("Model Hash".into(), opt_str(c.model_hash.clone())),
    ];

    let pair_count = scalar_fields.chunks(2).len();
    let scalar_rows = scalar_fields
        .chunks(2)
        .enumerate()
        .map(|(row_idx, pair)| {
            let is_last = row_idx + 1 == pair_count;
            div()
                .w_full()
                .flex()
                .flex_row()
                .when(!is_last, |r| {
                    r.border_b_1().border_color(pal.border_hairline)
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .border_r_1()
                        .border_color(pal.border_hairline)
                        .child(kv_cell(
                            pal,
                            row_idx * 2,
                            pair[0].0.clone(),
                            pair[0].1.clone(),
                            app_state,
                        )),
                )
                .child(div().flex_1().min_w_0().child(if pair.len() > 1 {
                    kv_cell(
                        pal,
                        row_idx * 2 + 1,
                        pair[1].0.clone(),
                        pair[1].1.clone(),
                        app_state,
                    )
                    .into_any_element()
                } else {
                    div().h(px(34.0)).into_any_element()
                }))
        })
        .collect::<Vec<_>>();

    let wide_count = wide_fields.len();
    let wide_rows = wide_fields
        .into_iter()
        .enumerate()
        .map(|(idx, (k, v))| {
            let is_last = idx + 1 == wide_count;
            div()
                .w_full()
                .flex()
                .flex_row()
                .when(!is_last, |r| {
                    r.border_b_1().border_color(pal.border_hairline)
                })
                .child(kv_cell(pal, 100 + idx, k, v, app_state))
        })
        .collect::<Vec<_>>();

    v_flex()
        .w_full()
        .gap(px(10.0))
        .when_some(error_banner, |el, banner| el.child(banner))
        .child(
            div()
                .w_full()
                .rounded(RADIUS_CONTROL)
                .border_1()
                .border_color(pal.border_hairline)
                .bg(pal.bg_surface)
                .overflow_hidden()
                .children(scalar_rows),
        )
        .child(
            div()
                .w_full()
                .rounded(RADIUS_CONTROL)
                .border_1()
                .border_color(pal.border_hairline)
                .bg(pal.bg_surface)
                .overflow_hidden()
                .children(wide_rows),
        )
}

fn hl(color: Hsla) -> HighlightStyle {
    HighlightStyle {
        color: Some(color),
        ..Default::default()
    }
}

/// Tokenizes one JSON or SSE line into sorted, non-overlapping UTF-8 byte ranges
/// matching `renderHighlightedLine` in `JsonEditor.tsx`.
fn json_line_highlights(line: &str, pal: &Palette) -> Vec<(Range<usize>, HighlightStyle)> {
    if line.is_empty() || line.len() > TOKENIZE_LINE_MAX_BYTES {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start_from = 0usize;

    let trimmed = line.trim_start();
    if trimmed.starts_with("data:") {
        let ws_len = line.len() - trimmed.len();
        let after_colon = ws_len + "data:".len();
        let rest_trimmed = line[after_colon..].trim_start();
        let prefix_end = line.len() - rest_trimmed.len();
        out.push((0..prefix_end, hl(pal.fg_muted)));
        start_from = prefix_end;
    }

    let bytes = line.as_bytes();
    let mut i = start_from;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'"' {
            let str_start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i < bytes.len() {
                        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
                        i += ch_len;
                    }
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
                    i += ch_len;
                }
            }
            let str_end = i;
            let mut look = i;
            while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            if look < bytes.len() && bytes[look] == b':' {
                out.push((str_start..str_end, hl(pal.accent_text)));
                out.push((look..look + 1, hl(pal.fg_muted)));
                i = look + 1;
            } else {
                out.push((str_start..str_end, hl(pal.chart_output)));
            }
        } else if matches!(b, b'{' | b'}' | b'[' | b']' | b',' | b':') {
            out.push((i..i + 1, hl(pal.fg_muted)));
            i += 1;
        } else if b == b'-' || b.is_ascii_digit() {
            let num_start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || matches!(bytes[i], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                i += 1;
            }
            out.push((num_start..i, hl(pal.chart_cache_write)));
        } else if b.is_ascii_alphabetic() {
            let word_start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[word_start..i];
            if word == "true" || word == "false" {
                out.push((word_start..i, hl(pal.success)));
            } else if word == "null" {
                out.push((word_start..i, hl(pal.fg_muted)));
            }
        } else {
            let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
    }
    out
}

fn render_code_panel(
    pal: &Palette,
    id: &'static str,
    title: String,
    meta: Option<String>,
    text: &str,
    app_state: &Entity<AppState>,
) -> impl IntoElement {
    let all_lines: Vec<&str> = if text.is_empty() {
        vec![""]
    } else {
        text.lines().collect()
    };
    let total_lines = all_lines.len();
    let truncated_count = total_lines.saturating_sub(MAX_RENDERED_CODE_LINES);
    let shown_lines = &all_lines[..total_lines.min(MAX_RENDERED_CODE_LINES)];

    let gutter_digits = total_lines.to_string().len().max(3);
    let gutter_w = px((gutter_digits as f32 * 8.0) + 18.0);
    let gutter_fg = pal.fg_muted.opacity(0.65);

    let copy_str = text.to_owned();
    let app_toast = app_state.clone();

    div()
        .w_full()
        .rounded(RADIUS_CONTROL)
        .border_1()
        .border_color(pal.border_hairline)
        .bg(pal.input_bg)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            h_flex()
                .w_full()
                .h(px(32.0))
                .px(px(12.0))
                .bg(pal.bg_surface_elevated)
                .border_b_1()
                .border_color(pal.border_hairline)
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(FONT_2XS)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pal.fg_primary)
                                .child(SharedString::from(title)),
                        )
                        .when_some(meta, |el, m| {
                            el.child(
                                div()
                                    .font_family(CODE_FONT)
                                    .text_size(FONT_2XS)
                                    .text_color(pal.fg_muted)
                                    .child(SharedString::from(m)),
                            )
                        }),
                )
                .child(Btn::secondary((id, 0usize), t("复制")).small().on_click(
                    move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_str.clone()));
                        app_toast.update(cx, |s, cx| s.toast_success(t("已复制"), cx));
                    },
                )),
        )
        .child(
            v_flex()
                .w_full()
                .py(px(6.0))
                .font_family(CODE_FONT)
                .text_size(FONT_2XS)
                .text_color(pal.input_fg)
                .children(shown_lines.iter().enumerate().map(|(idx, line)| {
                    let display_line = if line.is_empty() { " " } else { *line };
                    let highlights = json_line_highlights(display_line, pal);
                    let styled = StyledText::new(SharedString::from(display_line.to_owned()))
                        .with_highlights(highlights);
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .min_h(px(19.0))
                        .child(
                            div()
                                .w(gutter_w)
                                .flex_none()
                                .pr(px(10.0))
                                .pl(px(6.0))
                                .py(px(1.5))
                                .border_r_1()
                                .border_color(pal.border_hairline)
                                .text_right()
                                .text_color(gutter_fg)
                                .child(SharedString::from((idx + 1).to_string())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(10.0))
                                .py(px(1.5))
                                .child(styled),
                        )
                }))
                .when(truncated_count > 0, |el| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(8.0))
                            .border_t_1()
                            .border_color(pal.border_hairline)
                            .text_color(pal.fg_muted)
                            .child(SharedString::from(format!("… (+{truncated_count} lines)"))),
                    )
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::ThemeChoice;

    #[test]
    fn formats_sse_json_lines_and_keeps_utf8_highlight_boundaries() {
        let raw = "data: {\"code\":\"1220\",\"msg\":\"您无权访问glm-5.4。\",\"ok\":false,\"n\":403}\n\ndata: [DONE]";
        let formatted = format_structured_text(raw);
        assert!(formatted.contains("data: {\n  \"code\": \"1220\""));
        assert!(formatted.contains("data: [DONE]"));

        let pal = palette(ThemeChoice::Dark);
        for line in formatted.lines() {
            let spans = json_line_highlights(line, &pal);
            let mut prev_end = 0;
            for (range, _) in spans {
                assert!(range.start >= prev_end);
                assert!(line.is_char_boundary(range.start));
                assert!(line.is_char_boundary(range.end));
                prev_end = range.end;
            }
        }
    }
}
