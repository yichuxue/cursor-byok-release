//! `Pagination.tsx` + `Pagination.module.scss` ported 1:1 to GPUI:
//! right-aligned footer bar with total count, upward-opening page-size `Select`,
//! current page indicator, and 4 `26×26` navigation icon buttons.
use std::{ops::Range, rc::Rc};

use gpui_kit::{
    App, ElementId, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _, Window,
    component::h_flex, div, px,
};

use crate::{
    i18n::{t, tf},
    theme::{FONT_XS, NUMBER_FONT, current},
    ui::{Btn, Select, SelectOption},
};

pub const DEFAULT_PAGE_SIZES: [usize; 3] = [20, 50, 100];

type PageHandler = Rc<dyn Fn(usize, &mut Window, &mut App) + 'static>;

/// Computes `(clamped_page, page_count, slice_range)` for a table of `total` rows.
pub fn paginate_bounds(
    total: usize,
    page: usize,
    page_size: usize,
) -> (usize, usize, Range<usize>) {
    let safe_size = page_size.max(1);
    let page_count = total.div_ceil(safe_size).max(1);
    let clamped_page = page.clamp(1, page_count);
    let start = ((clamped_page - 1) * safe_size).min(total);
    let end = (start + safe_size).min(total);
    (clamped_page, page_count, start..end)
}

#[derive(IntoElement)]
pub struct Pagination {
    id: ElementId,
    page: usize,
    page_count: usize,
    page_size: usize,
    total: usize,
    page_sizes: &'static [usize],
    on_page_change: Option<PageHandler>,
    on_page_size_change: Option<PageHandler>,
}

impl Pagination {
    pub fn new(
        id: impl Into<ElementId>,
        page: usize,
        page_count: usize,
        page_size: usize,
        total: usize,
    ) -> Self {
        Self {
            id: id.into(),
            page,
            page_count: page_count.max(1),
            page_size,
            total,
            page_sizes: &DEFAULT_PAGE_SIZES,
            on_page_change: None,
            on_page_size_change: None,
        }
    }

    pub fn on_page_change(
        mut self,
        handler: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_page_change = Some(Rc::new(handler));
        self
    }

    pub fn on_page_size_change(
        mut self,
        handler: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_page_size_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Pagination {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let page_count = self.page_count.max(1);
        let page = self.page.clamp(1, page_count);
        let disable_prev = page <= 1;
        let disable_next = page >= page_count;

        let size_options: Vec<SelectOption> = self
            .page_sizes
            .iter()
            .map(|&sz| {
                let s = sz.to_string();
                SelectOption::new(s.clone(), tf("{count} 条/页", &[("count", &s)]))
            })
            .collect();

        let id_arc = std::sync::Arc::new(self.id);
        let child_id =
            |name: &'static str| ElementId::NamedChild(id_arc.clone(), SharedString::from(name));

        let on_size = self.on_page_size_change;
        let on_first = self.on_page_change.clone();
        let on_prev = self.on_page_change.clone();
        let on_next = self.on_page_change.clone();
        let on_last = self.on_page_change;

        h_flex()
            .flex_none()
            .w_full()
            .min_h(px(30.0))
            .items_center()
            .justify_end()
            .gap(px(12.0))
            .text_size(FONT_XS)
            .text_color(p.fg_muted)
            .child(div().font_family(NUMBER_FONT).child(SharedString::from(tf(
                "共 {count} 条",
                &[("count", &self.total.to_string())],
            ))))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div().mr(px(4.0)).child(
                            Select::new(
                                child_id("page-size"),
                                self.page_size.to_string(),
                                size_options,
                            )
                            .height(px(26.0))
                            .width(px(116.0))
                            .menu_width(px(136.0))
                            .open_upward()
                            .on_change(move |val, window, cx| {
                                if let Ok(parsed) = val.parse::<usize>()
                                    && let Some(h) = &on_size
                                {
                                    h(parsed, window, cx);
                                }
                            }),
                        ),
                    )
                    .child(
                        div()
                            .px(px(4.0))
                            .font_family(NUMBER_FONT)
                            .child(SharedString::from(tf(
                                "第 {page} / {count} 页",
                                &[
                                    ("page", &page.to_string()),
                                    ("count", &page_count.to_string()),
                                ],
                            ))),
                    )
                    .child(
                        Btn::icon(child_id("first"), "chevron-double-left")
                            .small()
                            .disabled(disable_prev)
                            .tooltip(t("第一页"))
                            .on_click(move |_, window, cx| {
                                if let Some(h) = &on_first {
                                    h(1, window, cx);
                                }
                            }),
                    )
                    .child(
                        Btn::icon(child_id("prev"), "chevron-left")
                            .small()
                            .disabled(disable_prev)
                            .tooltip(t("上一页"))
                            .on_click(move |_, window, cx| {
                                if let Some(h) = &on_prev {
                                    h(page.saturating_sub(1).max(1), window, cx);
                                }
                            }),
                    )
                    .child(
                        Btn::icon(child_id("next"), "chevron-right")
                            .small()
                            .disabled(disable_next)
                            .tooltip(t("下一页"))
                            .on_click(move |_, window, cx| {
                                if let Some(h) = &on_next {
                                    h((page + 1).min(page_count), window, cx);
                                }
                            }),
                    )
                    .child(
                        Btn::icon(child_id("last"), "chevron-double-right")
                            .small()
                            .disabled(disable_next)
                            .tooltip(t("最后一页"))
                            .on_click(move |_, window, cx| {
                                if let Some(h) = &on_last {
                                    h(page_count, window, cx);
                                }
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paginate_bounds_clamps_empty_and_out_of_range_pages() {
        assert_eq!(paginate_bounds(0, 1, 20), (1, 1, 0..0));
        assert_eq!(paginate_bounds(0, 5, 20), (1, 1, 0..0));
        assert_eq!(paginate_bounds(45, 1, 20), (1, 3, 0..20));
        assert_eq!(paginate_bounds(45, 2, 20), (2, 3, 20..40));
        assert_eq!(paginate_bounds(45, 3, 20), (3, 3, 40..45));
        assert_eq!(paginate_bounds(45, 9, 20), (3, 3, 40..45));
    }
}
