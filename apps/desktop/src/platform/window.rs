//! Opens, focuses, and cleans up the on-demand GPUI main management window.
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Global, WindowBounds, WindowId,
    component::TitleBar, px, size,
};

use crate::{
    platform::macos_dock,
    runtime::DesktopRuntime,
    shell::RootView,
    state::{AppState, UpdateState},
};

pub const DEFAULT_WINDOW_WIDTH: f32 = 960.0;
pub const DEFAULT_WINDOW_HEIGHT: f32 = 640.0;
pub const MIN_WINDOW_WIDTH: f32 = 820.0;
pub const MIN_WINDOW_HEIGHT: f32 = 558.0;

#[derive(Default)]
pub struct MainWindowRegistry {
    pub handle: Option<AnyWindowHandle>,
}

impl Global for MainWindowRegistry {}

pub fn open_or_focus_main_window(cx: &mut App) {
    macos_dock::set_dock_icon_visible(true, true);

    if let Some(existing) = cx
        .try_global::<MainWindowRegistry>()
        .and_then(|reg| reg.handle)
        && existing
            .update(cx, |_, window, _| {
                window.activate_window();
            })
            .is_ok()
    {
        return;
    }

    let mut options = TitleBar::window_options();
    if let Some(tb) = options.titlebar.as_mut() {
        tb.title = Some("Cursor BYOK".into());
        tb.traffic_light_position = None;
    }
    options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
        None,
        size(px(DEFAULT_WINDOW_WIDTH), px(DEFAULT_WINDOW_HEIGHT)),
        cx,
    )));
    options.window_min_size = Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT)));
    options.focus = true;
    options.show = true;
    options.app_id = Some("dev.cursorbyok.desktop".into());

    let app_state = cx.global::<AppStateGlobal>().0.clone();
    let update_state = cx.global::<UpdateStateGlobal>().0.clone();

    if let Ok((handle, _view)) = gpui_kit::open_window(options, cx, |window, cx| {
        // Hide AppKit's native traffic lights on macOS so `header.rs` renders crisp
        // 12×12 GPUI circles centered in the 44px header without macOS 26/27 1x glass flattening.
        #[cfg(target_os = "macos")]
        window.set_native_titlebar_visibility(false);
        crate::platform::window_icon::apply_window_icon(window);
        crate::theme::apply_theme(app_state.read(cx).theme, Some(window), cx);
        app_state.update(cx, |state, cx| {
            state.on_window_opened(cx);
        });
        window.activate_window();
        cx.new(|cx| RootView::new(app_state.clone(), update_state.clone(), window, cx))
    }) {
        cx.set_global(MainWindowRegistry {
            handle: Some(handle),
        });
    }
}

pub fn notify_main_window_closed(cx: &mut App, closed_id: WindowId) {
    let is_main = cx
        .try_global::<MainWindowRegistry>()
        .and_then(|reg| reg.handle)
        .is_some_and(|handle| handle.window_id() == closed_id);
    if !is_main {
        return;
    }
    cx.set_global(MainWindowRegistry { handle: None });
    let show_dock = cx.global::<DesktopRuntime>().show_dock_icon();
    macos_dock::set_dock_icon_visible(show_dock, false);
    tracing::info!("main window closed; staying resident in system tray");
}

#[derive(Clone)]
pub struct AppStateGlobal(pub gpui_kit::Entity<AppState>);
impl Global for AppStateGlobal {}

#[derive(Clone)]
pub struct UpdateStateGlobal(pub gpui_kit::Entity<UpdateState>);
impl Global for UpdateStateGlobal {}

pub fn request_quit(cx: &mut App) {
    crate::platform::single_instance::cleanup_instance_file();
    let runtime = cx.global::<DesktopRuntime>().clone();
    let Some(done_rx) = runtime.begin_shutdown() else {
        return;
    };
    cx.spawn(async move |cx| {
        let _ = done_rx.await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}
