//! `Select.tsx` and `ModelSelect.tsx` ported to GPUI using `Popover`:
//! - `Select`: single-value 34px dropdown with optional brand/MDI icon and group header.
//! - `MultiSelect`: multi-value 34px dropdown with checkboxes and clear button.
//! - `build_model_select_options` / `resolve_model_label`: unified built-in + plugin catalog.
use std::{collections::BTreeMap, rc::Rc, time::Duration};

use cursor_server::{
    model::{ModelConfig, ModelType},
    plugin::PluginDescriptor,
};
use gpui_kit::{
    Anchor, App, ElementId, FontWeight, InteractiveElement as _, IntoElement, Length,
    ParentElement as _, Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Transformation, Window,
    base::{Transition, transition},
    component::{Selectable, popover::Popover},
    div, percentage,
    prelude::FluentBuilder as _,
    px,
};

use crate::{
    format::{provider_group_name, resolve_plugin_text},
    i18n::{t, tf},
    theme::{FONT_2XS, FONT_XS, RADIUS_CONTROL, RADIUS_OVERLAY, blend_hsla, current},
    ui::icon::{brand_icon, icon},
};

#[derive(Clone, Debug)]
pub enum OptionIcon {
    Brand(&'static str),
}

#[derive(Clone, Debug)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    pub sublabel: Option<String>,
    pub group: Option<String>,
    pub icon: Option<OptionIcon>,
}

impl SelectOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            sublabel: None,
            group: None,
            icon: None,
        }
    }

    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    pub fn sublabel(mut self, sublabel: impl Into<String>) -> Self {
        self.sublabel = Some(sublabel.into());
        self
    }

    pub fn brand_icon(mut self, name: &'static str) -> Self {
        self.icon = Some(OptionIcon::Brand(name));
        self
    }
}

fn render_option_icon(opt_icon: &OptionIcon, mono_color: gpui_kit::Hsla) -> gpui_kit::AnyElement {
    match opt_icon {
        OptionIcon::Brand(name) => brand_icon(name, px(15.0), mono_color),
    }
}

#[derive(IntoElement)]
struct SelectTrigger {
    id: ElementId,
    label: SharedString,
    placeholder: bool,
    leading_icon: Option<OptionIcon>,
    height: Pixels,
    width: Option<Length>,
    disabled: bool,
    open: bool,
}

impl Selectable for SelectTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl RenderOnce for SelectTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let open = self.open;
        let disabled = self.disabled;
        let chevron_turns = transition(
            (self.id.clone(), "chevron"),
            if open { 0.5_f32 } else { 0.0_f32 },
            Transition::new(Duration::from_millis(160)),
            window,
            cx,
        );
        let border_t = transition(
            (self.id.clone(), "border"),
            if open { 1.0_f32 } else { 0.0_f32 },
            Transition::new(Duration::from_millis(140)),
            window,
            cx,
        );
        let border_color = blend_hsla(p.input_border, p.accent, border_t);
        let chevron = icon("chevron-down", px(15.0), p.fg_muted)
            .with_transformation(Transformation::rotate(percentage(chevron_turns)));

        div()
            .id(self.id)
            .h(self.height)
            .map(|el| match self.width {
                Some(w) => el.w(w),
                None => el.w_full(),
            })
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(10.0))
            .rounded(RADIUS_CONTROL)
            .bg(p.input_bg)
            .border_1()
            .border_color(border_color)
            .text_size(FONT_XS)
            .text_color(if self.placeholder {
                p.fg_muted
            } else {
                p.input_fg
            })
            .when(disabled, |el| el.opacity(0.55).cursor_not_allowed())
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.border_color(if open { p.accent } else { p.border_strong }))
            })
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .overflow_hidden()
                    .when_some(self.leading_icon.as_ref(), |el, ic| {
                        el.child(render_option_icon(ic, p.fg_muted))
                    })
                    .child(div().min_w_0().truncate().child(self.label)),
            )
            .child(chevron)
    }
}

type ChangeHandler = Rc<dyn Fn(String, &mut Window, &mut App) + 'static>;

#[derive(IntoElement)]
pub struct Select {
    id: ElementId,
    value: String,
    placeholder: Option<SharedString>,
    options: Vec<SelectOption>,
    height: Pixels,
    width: Option<Length>,
    menu_width: Pixels,
    disabled: bool,
    anchor: Anchor,
    on_change: Option<ChangeHandler>,
}

impl Select {
    pub fn new(
        id: impl Into<ElementId>,
        value: impl Into<String>,
        options: Vec<SelectOption>,
    ) -> Self {
        Self {
            id: id.into(),
            value: value.into(),
            placeholder: None,
            options,
            height: px(34.0),
            width: None,
            menu_width: px(260.0),
            disabled: false,
            anchor: Anchor::TopLeft,
            on_change: None,
        }
    }

    pub fn compact(mut self) -> Self {
        self.height = px(30.0);
        self
    }

    pub fn height(mut self, height: Pixels) -> Self {
        self.height = height;
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = Some(width.into());
        self
    }

    pub fn menu_width(mut self, width: Pixels) -> Self {
        self.menu_width = width;
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn anchor_right(mut self) -> Self {
        self.anchor = Anchor::TopRight;
        self
    }

    pub fn open_upward(mut self) -> Self {
        self.anchor = Anchor::BottomLeft;
        self
    }

    pub fn on_change(mut self, handler: impl Fn(String, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Select {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let selected = self.options.iter().find(|opt| opt.value == self.value);
        let (label, is_placeholder, leading_icon) = match selected {
            Some(opt) => (
                SharedString::from(opt.label.clone()),
                false,
                opt.icon.clone(),
            ),
            None if !self.value.is_empty() => (SharedString::from(self.value.clone()), false, None),
            None => (
                self.placeholder
                    .clone()
                    .unwrap_or_else(|| SharedString::from(t("请选择"))),
                true,
                None,
            ),
        };

        let trigger = SelectTrigger {
            id: ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "trigger".into()),
            label,
            placeholder: is_placeholder,
            leading_icon,
            height: self.height,
            width: self.width,
            disabled: self.disabled,
            open: false,
        };

        if self.disabled {
            return trigger.into_any_element();
        }

        let options = Rc::new(self.options);
        let current_value = self.value;
        let on_change = self.on_change;
        let menu_width = self.menu_width;
        let id = self.id;

        let mut trigger_style = StyleRefinement::default();
        if self.width.is_none() {
            trigger_style = trigger_style.w_full();
        }

        Popover::new(id.clone())
            .anchor(self.anchor)
            .offset(px(5.0))
            .trigger_style(trigger_style)
            .trigger(trigger)
            .p(px(5.0))
            .w(menu_width)
            .bg(p.dropdown_bg)
            .border_1()
            .border_color(p.dropdown_border)
            .rounded(RADIUS_OVERLAY)
            .content(move |popover_state, _window, cx| {
                let p = current(cx);
                let pop_entity = cx.entity();
                let mut rows: Vec<gpui_kit::AnyElement> = Vec::new();
                let mut last_group: Option<&str> = None;

                for (idx, opt) in options.iter().enumerate() {
                    if let Some(group) = opt.group.as_deref()
                        && last_group != Some(group)
                    {
                        last_group = Some(group);
                        rows.push(
                            div()
                                .px(px(9.0))
                                .pt(if idx == 0 { px(3.0) } else { px(8.0) })
                                .pb(px(3.0))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.fg_muted)
                                .child(SharedString::from(group.to_owned()))
                                .into_any_element(),
                        );
                    }
                    let is_active = opt.value == current_value;
                    let val = opt.value.clone();
                    let handler = on_change.clone();
                    let pop_close = pop_entity.clone();
                    rows.push(
                        div()
                            .id(("sel-opt", idx))
                            .min_h(px(30.0))
                            .w_full()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .text_size(FONT_XS)
                            .text_color(p.fg_primary)
                            .when(is_active, |el| {
                                el.bg(p.list_active_bg).font_weight(FontWeight::MEDIUM)
                            })
                            .when(!is_active, |el| el.hover(move |s| s.bg(p.list_hover)))
                            .on_click(move |_, window, cx| {
                                pop_close.update(cx, |st, cx| st.dismiss(window, cx));
                                if let Some(h) = &handler {
                                    h(val.clone(), window, cx);
                                }
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .overflow_hidden()
                                    .when_some(opt.icon.as_ref(), |el, ic| {
                                        el.child(render_option_icon(ic, p.fg_muted))
                                    })
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .child(SharedString::from(opt.label.clone())),
                                    ),
                            )
                            .when_some(opt.sublabel.as_ref(), |el, sub| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .text_size(FONT_2XS)
                                        .text_color(p.fg_muted)
                                        .child(SharedString::from(sub.clone())),
                                )
                            })
                            .into_any_element(),
                    );
                }

                let _ = popover_state;
                div()
                    .id("sel-scroll")
                    .w_full()
                    .max_h(px(280.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .children(rows)
            })
            .into_any_element()
    }
}

type MultiChangeHandler = Rc<dyn Fn(Vec<String>, &mut Window, &mut App) + 'static>;

/// Multi-select dropdown (`ModelSelect mode="multiple"`).
#[derive(IntoElement)]
pub struct MultiSelect {
    id: ElementId,
    selected: Vec<String>,
    empty_label: SharedString,
    options: Vec<SelectOption>,
    menu_width: Pixels,
    on_change: Option<MultiChangeHandler>,
}

impl MultiSelect {
    pub fn new(
        id: impl Into<ElementId>,
        selected: Vec<String>,
        options: Vec<SelectOption>,
    ) -> Self {
        Self {
            id: id.into(),
            selected,
            empty_label: SharedString::from(t("全部模型")),
            options,
            menu_width: px(270.0),
            on_change: None,
        }
    }

    pub fn on_change(
        mut self,
        handler: impl Fn(Vec<String>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for MultiSelect {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = current(cx);
        let summary = if self.selected.is_empty() {
            self.empty_label.clone()
        } else if self.selected.len() == 1 {
            let v = &self.selected[0];
            self.options
                .iter()
                .find(|o| &o.value == v)
                .map(|o| SharedString::from(o.label.clone()))
                .unwrap_or_else(|| SharedString::from(v.clone()))
        } else {
            SharedString::from(tf(
                "已选 {count} 个模型",
                &[("count", &self.selected.len().to_string())],
            ))
        };

        let trigger = SelectTrigger {
            id: ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "trigger".into()),
            label: summary,
            placeholder: self.selected.is_empty(),
            leading_icon: None,
            height: px(34.0),
            width: None,
            disabled: false,
            open: false,
        };

        let options = Rc::new(self.options);
        let selected = Rc::new(self.selected);
        let on_change = self.on_change;

        Popover::new(self.id)
            .anchor(Anchor::TopLeft)
            .offset(px(5.0))
            .trigger_style(StyleRefinement::default().w_full())
            .trigger(trigger)
            .p(px(5.0))
            .w(self.menu_width)
            .bg(p.dropdown_bg)
            .border_1()
            .border_color(p.dropdown_border)
            .rounded(RADIUS_OVERLAY)
            .content(move |_, _, cx| {
                let p = current(cx);
                let mut rows: Vec<gpui_kit::AnyElement> = Vec::new();
                if !selected.is_empty() {
                    let handler = on_change.clone();
                    rows.push(
                        div()
                            .id("multi-clear-all")
                            .min_h(px(28.0))
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .text_size(FONT_2XS)
                            .text_color(p.accent_text)
                            .hover(move |s| s.bg(p.list_hover))
                            .on_click(move |_, window, cx| {
                                if let Some(h) = &handler {
                                    h(Vec::new(), window, cx);
                                }
                            })
                            .child(SharedString::from(t("清空筛选")))
                            .into_any_element(),
                    );
                }
                let mut last_group: Option<&str> = None;
                for (idx, opt) in options.iter().enumerate() {
                    if let Some(group) = opt.group.as_deref()
                        && last_group != Some(group)
                    {
                        last_group = Some(group);
                        rows.push(
                            div()
                                .px(px(9.0))
                                .pt(px(6.0))
                                .pb(px(2.0))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.fg_muted)
                                .child(SharedString::from(group.to_owned()))
                                .into_any_element(),
                        );
                    }
                    let checked = selected.iter().any(|v| v == &opt.value);
                    let val = opt.value.clone();
                    let cur = selected.clone();
                    let handler = on_change.clone();
                    rows.push(
                        div()
                            .id(("multi-opt", idx))
                            .min_h(px(30.0))
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .cursor_pointer()
                            .text_size(FONT_XS)
                            .text_color(p.fg_primary)
                            .when(checked, |el| el.bg(p.list_active_bg))
                            .hover(move |s| s.bg(p.list_hover))
                            .on_click(move |_, window, cx| {
                                let mut next = (*cur).clone();
                                if let Some(pos) = next.iter().position(|v| v == &val) {
                                    next.remove(pos);
                                } else {
                                    next.push(val.clone());
                                }
                                if let Some(h) = &handler {
                                    h(next, window, cx);
                                }
                            })
                            .child(
                                div()
                                    .size(px(15.0))
                                    .flex_none()
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(if checked {
                                        p.accent
                                    } else {
                                        p.checkbox_border
                                    })
                                    .bg(if checked { p.accent } else { p.checkbox_bg })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(checked, |el| {
                                        el.child(icon("check", px(11.0), p.on_accent))
                                    }),
                            )
                            .when_some(opt.icon.as_ref(), |el, ic| {
                                el.child(render_option_icon(ic, p.fg_muted))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .child(SharedString::from(opt.label.clone())),
                            )
                            .into_any_element(),
                    );
                }
                div()
                    .id("multi-scroll")
                    .w_full()
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .children(rows)
            })
    }
}

/// Builds grouped `SelectOption`s across built-in BYOK models and enabled plugin models,
/// preserving brand icons (`claude.svg` / `open-ai.svg` / `flat-color-organization.svg`).
pub fn build_model_select_options(
    models: &[ModelConfig],
    plugins: &[PluginDescriptor],
) -> Vec<SelectOption> {
    let mut by_group: BTreeMap<String, Vec<SelectOption>> = BTreeMap::new();
    for m in models {
        let group = provider_group_name(m);
        let brand = match m.model_type {
            ModelType::Anthropic => "claude",
            ModelType::OpenAi => "open-ai",
        };
        by_group.entry(group.clone()).or_default().push(
            SelectOption::new(m.model_hash.clone(), m.display_name.clone())
                .group(group)
                .sublabel(m.model_id.clone())
                .brand_icon(brand),
        );
    }

    let mut out: Vec<SelectOption> = by_group.into_values().flatten().collect();

    for plugin in plugins {
        for provider in &plugin.providers {
            if !provider.configured {
                continue;
            }
            let prov_name = resolve_plugin_text(&provider.display_name);
            let group_label = if prov_name.is_empty() {
                plugin.name.clone()
            } else {
                prov_name
            };
            for pm in provider.models.iter().filter(|pm| pm.enabled) {
                out.push(
                    SelectOption::new(pm.id.clone(), pm.display_name.clone())
                        .group(group_label.clone())
                        .sublabel(pm.model_id.clone())
                        .brand_icon("flat-color-organization"),
                );
            }
        }
    }
    out
}

pub fn resolve_model_label(
    id: &str,
    models: &[ModelConfig],
    plugins: &[PluginDescriptor],
) -> String {
    if let Some(m) = models.iter().find(|m| m.model_hash == id) {
        return m.display_name.clone();
    }
    for plugin in plugins {
        for provider in &plugin.providers {
            if let Some(m) = provider.models.iter().find(|m| m.id == id) {
                return m.display_name.clone();
            }
        }
    }
    id.to_owned()
}
