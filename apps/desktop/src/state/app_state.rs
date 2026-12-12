//! Foreground GPUI `Entity<AppState>` holding business snapshots and dispatching
//! in-process calls to `ControlService` via `DesktopRuntime`.
use std::{collections::BTreeMap, time::Duration};

use chrono::{Datelike as _, Local, TimeZone as _, Utc};
use cursor_server::{
    control::{CallSummary, ModelConnectivityResult, ObservabilitySettings},
    local_app::CursorHarnessStatus,
    model::{ModelConfig, Overview},
    plugin::{PluginDescriptor, PluginRuntimeState, PluginRuntimeStatus},
    store::{
        CommitSettings, DesktopSettings, ExternalApiSettings, PortSettings, ProxySettings,
        StatisticsStorage, TabSettings, TokenPricingSettings,
    },
};
use gpui_kit::Context;

use crate::{
    i18n::{LocalePreference, ThemeChoice, t},
    runtime::DesktopRuntime,
    ui::{Toast, ToastKind},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActiveRoute {
    #[default]
    Overview,
    Calls,
    Models,
    Plugins,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickRangePreset {
    FourHours,
    TwentyFourHours,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimeRangePreset {
    Hour,
    Today,
    TenMinutes,
    Week,
    #[default]
    Month,
    Custom,
}

impl TimeRangePreset {
    pub const BAR_PRESETS: [Self; 5] = [
        Self::Hour,
        Self::Today,
        Self::TenMinutes,
        Self::Week,
        Self::Month,
    ];

    pub fn label(self) -> String {
        match self {
            Self::Hour => t("近1小时"),
            Self::Today => t("近1自然日"),
            Self::TenMinutes => t("近10分钟"),
            Self::Week => t("近一周"),
            Self::Month => t("近一个月"),
            Self::Custom => t("自定义"),
        }
    }

    pub fn window_ms(self, now_ms: i64, custom: Option<(i64, i64)>) -> (Option<i64>, Option<i64>) {
        match self {
            Self::TenMinutes => (Some(now_ms - 10 * 60_000), Some(now_ms)),
            Self::Hour => (Some(now_ms - 60 * 60_000), Some(now_ms)),
            Self::Today => {
                let local_now = Local::now();
                let start = Local
                    .with_ymd_and_hms(
                        local_now.year(),
                        local_now.month(),
                        local_now.day(),
                        0,
                        0,
                        0,
                    )
                    .single()
                    .map(|dt| dt.timestamp_millis())
                    .unwrap_or(now_ms - 24 * 3_600_000);
                (Some(start), Some(now_ms))
            }
            Self::Week => (Some(now_ms - 7 * 86_400_000), Some(now_ms)),
            Self::Month => {
                let local_now = Local::now();
                let (year, month) = if local_now.month() == 1 {
                    (local_now.year() - 1, 12)
                } else {
                    (local_now.year(), local_now.month() - 1)
                };
                let day = local_now.day().min(28);
                let start = Local
                    .with_ymd_and_hms(year, month, day, 0, 0, 0)
                    .single()
                    .map(|dt| dt.timestamp_millis())
                    .unwrap_or(now_ms - 30 * 86_400_000);
                (Some(start), Some(now_ms))
            }
            Self::Custom => match custom {
                Some((s, e)) => (Some(s), Some(e)),
                None => (Some(now_ms - 30 * 86_400_000), Some(now_ms)),
            },
        }
    }
}

pub struct AppState {
    pub route: ActiveRoute,
    pub busy: bool,
    pub toast: Option<Toast>,
    toast_seq: u64,
    pub theme: ThemeChoice,
    pub locale_pref: LocalePreference,
    pub tutorial_read: bool,

    pub models: Vec<ModelConfig>,
    pub default_model_id: Option<String>,
    pub model_test_running: BTreeMap<String, String>,
    pub model_test_results: BTreeMap<String, Result<ModelConnectivityResult, String>>,

    pub cursor_harness: Option<CursorHarnessStatus>,
    pub plugins: Vec<PluginDescriptor>,
    pub plugin_runtime: Option<PluginRuntimeStatus>,

    pub time_range: TimeRangePreset,
    pub custom_range: Option<(i64, i64)>,
    pub quick_preset: Option<QuickRangePreset>,
    pub selected_overview_models: Vec<String>,
    pub overview: Option<Overview>,
    pub overview_calendar: Option<Overview>,
    pub calls: Vec<CallSummary>,
    pub calls_revision: u64,

    pub ports: PortSettings,
    pub observability: ObservabilitySettings,
    pub external_api: ExternalApiSettings,
    pub storage: Option<StatisticsStorage>,
    pub proxy: ProxySettings,
    pub tab: TabSettings,
    pub desktop_settings: DesktopSettings,
    pub commit: CommitSettings,
    pub pricing: TokenPricingSettings,

    poll_started: bool,
}

struct FullSnapshot {
    models: Vec<ModelConfig>,
    default_model_id: Option<String>,
    cursor_harness: Option<CursorHarnessStatus>,
    plugins: Vec<PluginDescriptor>,
    plugin_runtime: PluginRuntimeStatus,
    overview: Option<Overview>,
    overview_calendar: Option<Overview>,
    calls: Vec<CallSummary>,
    ports: PortSettings,
    observability: ObservabilitySettings,
    external_api: ExternalApiSettings,
    storage: Option<StatisticsStorage>,
    proxy: ProxySettings,
    tab: TabSettings,
    desktop_settings: DesktopSettings,
    commit: CommitSettings,
    pricing: TokenPricingSettings,
}

const CALLS_FETCH_LIMIT: i64 = 2_000;

fn encode_model_filter(selected: &[String]) -> Option<String> {
    if selected.is_empty() {
        None
    } else {
        serde_json::to_string(selected).ok()
    }
}

impl AppState {
    pub fn new(desktop_settings: DesktopSettings) -> Self {
        let prefs = crate::i18n::preferences();
        Self {
            route: ActiveRoute::Overview,
            busy: false,
            toast: None,
            toast_seq: 0,
            theme: prefs.theme,
            locale_pref: prefs.locale,
            tutorial_read: prefs.tutorial_read,
            models: Vec::new(),
            default_model_id: None,
            model_test_running: BTreeMap::new(),
            model_test_results: BTreeMap::new(),
            cursor_harness: None,
            plugins: Vec::new(),
            plugin_runtime: None,
            time_range: TimeRangePreset::Month,
            custom_range: None,
            quick_preset: None,
            selected_overview_models: Vec::new(),
            overview: None,
            overview_calendar: None,
            calls: Vec::new(),
            calls_revision: 0,
            ports: PortSettings::default(),
            observability: ObservabilitySettings { detailed: false },
            external_api: ExternalApiSettings::default(),
            storage: None,
            proxy: ProxySettings::default(),
            tab: TabSettings::default(),
            desktop_settings,
            commit: CommitSettings::default(),
            pricing: TokenPricingSettings::default(),
            poll_started: false,
        }
    }

    pub fn navigate(&mut self, route: ActiveRoute, cx: &mut Context<Self>) {
        if self.route != route {
            self.route = route;
            if matches!(route, ActiveRoute::Calls | ActiveRoute::Overview) {
                self.refresh_all(cx);
            }
            cx.notify();
        }
    }

    pub fn show_toast(
        &mut self,
        kind: ToastKind,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        let toast = Toast::new(kind, message);
        let dur_ms = toast.duration_ms();
        self.toast = Some(toast);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(dur_ms))
                .await;
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| {
                    if state.toast_seq == seq {
                        state.toast = None;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn toast_success(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.show_toast(ToastKind::Success, message, cx);
    }

    pub fn toast_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.show_toast(ToastKind::Error, message, cx);
    }

    pub fn toast_warning(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.show_toast(ToastKind::Warning, message, cx);
    }

    pub fn toast_info(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.show_toast(ToastKind::Info, message, cx);
    }

    pub fn clear_toast(&mut self, cx: &mut Context<Self>) {
        self.toast = None;
        cx.notify();
    }

    pub fn set_theme(&mut self, choice: ThemeChoice, cx: &mut Context<Self>) {
        if self.theme != choice {
            self.theme = choice;
            crate::i18n::set_theme_choice(choice);
            crate::theme::apply_theme(choice, None, cx);
            cx.notify();
        }
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let next = match self.theme {
            ThemeChoice::Dark => ThemeChoice::Light,
            ThemeChoice::Light => ThemeChoice::Dark,
        };
        self.set_theme(next, cx);
    }

    pub fn set_locale(&mut self, pref: LocalePreference, cx: &mut Context<Self>) {
        self.locale_pref = pref;
        crate::i18n::set_locale_preference(pref);
        gpui_kit::component::set_locale(crate::i18n::current_locale().code());
        cx.notify();
    }

    pub fn set_tutorial_read(&mut self, cx: &mut Context<Self>) {
        self.tutorial_read = true;
        crate::i18n::mark_tutorial_read();
        cx.notify();
    }

    pub fn default_model_display_name(&self) -> Option<String> {
        let id = self.default_model_id.as_deref()?;
        if let Some(m) = self.models.iter().find(|m| m.model_hash == id) {
            return Some(m.display_name.clone());
        }
        for plugin in &self.plugins {
            for provider in &plugin.providers {
                if let Some(pm) = provider.models.iter().find(|pm| pm.id == id) {
                    return Some(pm.display_name.clone());
                }
            }
        }
        Some(id.to_owned())
    }

    pub fn set_time_range(&mut self, preset: TimeRangePreset, cx: &mut Context<Self>) {
        self.time_range = preset;
        if preset != TimeRangePreset::Custom {
            self.quick_preset = None;
        }
        self.refresh_overview(cx);
        cx.notify();
    }

    pub fn apply_custom_overview(
        &mut self,
        start_ms: i64,
        end_ms: i64,
        quick: Option<QuickRangePreset>,
        models: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.time_range = TimeRangePreset::Custom;
        self.custom_range = Some((start_ms, end_ms));
        self.quick_preset = quick;
        self.selected_overview_models = models;
        self.refresh_overview(cx);
        cx.notify();
    }

    pub fn refresh_overview(&mut self, cx: &mut Context<Self>) {
        let runtime = cx.global::<DesktopRuntime>().clone();
        let preset = self.time_range;
        let custom = self.custom_range;
        let filter_json = encode_model_filter(&self.selected_overview_models);
        let rx = runtime.call(move |control| async move {
            let now_ms = Utc::now().timestamp_millis();
            let (start_ms, end_ms) = preset.window_ms(now_ms, custom);
            let main_ov = control
                .overview(start_ms, end_ms, filter_json.as_deref(), None)
                .await
                .ok();
            let cal_ov = control
                .overview(None, None, filter_json.as_deref(), None)
                .await
                .ok();
            (main_ov, cal_ov)
        });
        cx.spawn(async move |this, cx| {
            let Ok((main_ov, cal_ov)) = rx.await else {
                return;
            };
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| {
                    state.overview = main_ov;
                    state.overview_calendar = cal_ov;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn refresh_calls(&mut self, cx: &mut Context<Self>) {
        let runtime = cx.global::<DesktopRuntime>().clone();
        let rx = runtime.call(|control| async move {
            control.calls(CALLS_FETCH_LIMIT).await.unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let Ok(calls) = rx.await else {
                return;
            };
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| {
                    state.calls = calls;
                    state.calls_revision = state.calls_revision.wrapping_add(1);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn set_default_model(&mut self, model_id: Option<String>, cx: &mut Context<Self>) {
        let runtime = cx.global::<DesktopRuntime>().clone();
        let rx = runtime.call(move |control| async move {
            control
                .set_default_model_id(model_id.as_deref())
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| match res {
                    Ok(saved) => {
                        state.default_model_id = saved;
                        state.toast_success(t("已设为默认"), cx);
                    }
                    Err(err) => state.toast_error(err, cx),
                });
            }
        })
        .detach();
    }

    pub fn test_model(&mut self, model_hash: String, cx: &mut Context<Self>) {
        if self.model_test_running.contains_key(&model_hash) {
            return;
        }
        let test_id = format!("test-{}", uuid::Uuid::new_v4());
        self.model_test_running
            .insert(model_hash.clone(), test_id.clone());
        cx.notify();

        let runtime = cx.global::<DesktopRuntime>().clone();
        let hash_for_call = model_hash.clone();
        let rx = runtime.call(move |control| async move {
            control
                .test_model(&hash_for_call, &test_id)
                .await
                .map_err(|e| e.to_string())
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| {
                    if state.model_test_running.remove(&model_hash).is_some() {
                        match &result {
                            Ok(_) => state.toast_success(t("测试通过"), cx),
                            Err(err) => state.toast_error(err.clone(), cx),
                        }
                        state.model_test_results.insert(model_hash, result);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn cancel_model_test(&mut self, model_hash: &str, cx: &mut Context<Self>) {
        let Some(test_id) = self.model_test_running.remove(model_hash) else {
            return;
        };
        cx.notify();
        let runtime = cx.global::<DesktopRuntime>().clone();
        drop(runtime.call(move |control| async move {
            control.cancel_model_test(&test_id);
        }));
    }

    pub fn on_window_opened(&mut self, cx: &mut Context<Self>) {
        self.refresh_all(cx);
        if !self.poll_started {
            self.poll_started = true;
            cx.spawn(async move |this, cx| {
                let mut tick = 0u64;
                loop {
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    tick = tick.wrapping_add(1);
                    let window_open = cx.update(|cx| {
                        cx.try_global::<crate::platform::window::MainWindowRegistry>()
                            .and_then(|reg| reg.handle)
                            .is_some()
                    });
                    if !window_open {
                        continue;
                    }
                    let Some(entity) = this.upgrade() else {
                        break;
                    };
                    entity.update(cx, |state, cx| {
                        let has_running_calls = state.route == ActiveRoute::Calls
                            && state.calls.iter().any(|c| c.call.status == "running");
                        let runtime_initializing = state
                            .plugin_runtime
                            .as_ref()
                            .is_some_and(|r| r.state == PluginRuntimeState::Initializing);
                        if has_running_calls || runtime_initializing || tick.is_multiple_of(5) {
                            state.refresh_lightweight(cx);
                        }
                    });
                }
            })
            .detach();
        }
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let runtime = cx.global::<DesktopRuntime>().clone();
        let preset = self.time_range;
        let custom = self.custom_range;
        let filter_json = encode_model_filter(&self.selected_overview_models);

        let rx = runtime.call(move |control| async move {
            let now_ms = Utc::now().timestamp_millis();
            let (start_ms, end_ms) = preset.window_ms(now_ms, custom);

            let models = control.models().await.unwrap_or_default();
            let default_model_id = control.default_model_id().await.ok().flatten();
            let cursor_harness = control.cursor_harness().status().await.ok();
            let plugins = control.plugins().await;
            let plugin_runtime = control.plugin_runtime_status();
            let overview = control
                .overview(start_ms, end_ms, filter_json.as_deref(), None)
                .await
                .ok();
            let overview_calendar = control
                .overview(None, None, filter_json.as_deref(), None)
                .await
                .ok();
            let calls = control.calls(CALLS_FETCH_LIMIT).await.unwrap_or_default();
            let ports = control.ports().await.unwrap_or_default();
            let observability = control
                .observability()
                .await
                .unwrap_or(ObservabilitySettings { detailed: false });
            let external_api = control.external_api_settings().await.unwrap_or_default();
            let storage = control.statistics_storage().await.ok();
            let proxy = control.proxy_settings().await.unwrap_or_default();
            let tab = control.tab_settings().await.unwrap_or_default();
            let desktop_settings = control.desktop_settings().await.unwrap_or_default();
            let commit = control.commit_settings().await.unwrap_or_default();
            let pricing = control.pricing_settings().await.unwrap_or_default();

            FullSnapshot {
                models,
                default_model_id,
                cursor_harness,
                plugins,
                plugin_runtime,
                overview,
                overview_calendar,
                calls,
                ports,
                observability,
                external_api,
                storage,
                proxy,
                tab,
                desktop_settings,
                commit,
                pricing,
            }
        });

        cx.spawn(async move |this, cx| {
            let Ok(snap) = rx.await else {
                return;
            };
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| {
                    state.busy = false;
                    state.models = snap.models;
                    state.default_model_id = snap.default_model_id;
                    state.cursor_harness = snap.cursor_harness;
                    state.plugins = snap.plugins;
                    state.plugin_runtime = Some(snap.plugin_runtime);
                    state.overview = snap.overview;
                    state.overview_calendar = snap.overview_calendar;
                    state.calls = snap.calls;
                    state.calls_revision = state.calls_revision.wrapping_add(1);
                    state.ports = snap.ports;
                    state.observability = snap.observability;
                    state.external_api = snap.external_api;
                    state.storage = snap.storage;
                    state.proxy = snap.proxy;
                    state.tab = snap.tab;
                    state.desktop_settings = snap.desktop_settings;
                    state.commit = snap.commit;
                    state.pricing = snap.pricing;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn refresh_lightweight(&mut self, cx: &mut Context<Self>) {
        let runtime = cx.global::<DesktopRuntime>().clone();
        let include_calls = self.route == ActiveRoute::Calls;
        let include_overview = self.route == ActiveRoute::Overview;
        let was_initializing = self
            .plugin_runtime
            .as_ref()
            .is_some_and(|r| r.state == PluginRuntimeState::Initializing);
        let preset = self.time_range;
        let custom = self.custom_range;
        let filter_json = encode_model_filter(&self.selected_overview_models);

        let rx = runtime.call(move |control| async move {
            let harness = control.cursor_harness().status().await.ok();
            let plugin_runtime = control.plugin_runtime_status();
            let plugins = if was_initializing && plugin_runtime.state == PluginRuntimeState::Ready {
                Some(control.plugins().await)
            } else {
                None
            };
            let calls = if include_calls {
                Some(control.calls(CALLS_FETCH_LIMIT).await.unwrap_or_default())
            } else {
                None
            };
            let overview = if include_overview {
                let now_ms = Utc::now().timestamp_millis();
                let (start_ms, end_ms) = preset.window_ms(now_ms, custom);
                control
                    .overview(start_ms, end_ms, filter_json.as_deref(), None)
                    .await
                    .ok()
            } else {
                None
            };
            (harness, plugin_runtime, plugins, calls, overview)
        });

        cx.spawn(async move |this, cx| {
            let Ok((harness, plugin_runtime, plugins, calls, overview)) = rx.await else {
                return;
            };
            if let Some(this) = this.upgrade() {
                this.update(cx, |state, cx| {
                    if let Some(h) = harness {
                        state.cursor_harness = Some(h);
                    }
                    state.plugin_runtime = Some(plugin_runtime);
                    if let Some(p) = plugins {
                        state.plugins = p;
                    }
                    if let Some(c) = calls {
                        state.calls = c;
                        state.calls_revision = state.calls_revision.wrapping_add(1);
                    }
                    if let Some(o) = overview {
                        state.overview = Some(o);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }
}
