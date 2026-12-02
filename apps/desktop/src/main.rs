//! Pure-Rust GPUI desktop entry point for Cursor BYOK.
#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

extern crate gpui_kit as gpui;

mod assets;
mod format;
mod i18n;
mod pages;
mod platform;
mod resource_limits;
mod runtime;
mod shell;
mod startup;
mod state;
mod theme;
mod ui;
mod update;

use std::{process::ExitCode, time::Duration};

use gpui_kit::AppContext as _;
use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

use crate::{
    platform::{
        autostart::AUTOSTART_ARG,
        macos_dock,
        single_instance::{self, InstanceCheck},
        tray::{SystemTray, TrayCommand, poll_tray_commands},
        window::{
            AppStateGlobal, MainWindowRegistry, UpdateStateGlobal, notify_main_window_closed,
            open_or_focus_main_window, request_quit,
        },
    },
    runtime::DesktopRuntime,
    startup::StartupDiagnostics,
    state::{AppState, UpdateState},
};

fn main() -> ExitCode {
    if let Some(exit_code) = update::run_replacement_if_requested() {
        return exit_code;
    }

    let started_by_autostart = std::env::args_os().any(|arg| arg == AUTOSTART_ARG);
    let wake_listener = match single_instance::acquire(!started_by_autostart) {
        InstanceCheck::Primary(listener) => listener,
        InstanceCheck::SignaledExisting => return ExitCode::SUCCESS,
    };

    let diagnostics = match StartupDiagnostics::initialize() {
        Ok(diagnostics) => diagnostics,
        Err(error) => {
            startup::report_logging_failure(error.as_ref());
            return ExitCode::FAILURE;
        }
    };

    #[cfg(unix)]
    {
        match resource_limits::raise_open_file_limit() {
            Ok(limit) => tracing::info!(
                requested = resource_limits::REQUESTED_OPEN_FILE_LIMIT,
                previous = limit.previous,
                effective = limit.effective,
                hard = limit.hard,
                "open file limit configured"
            ),
            Err(error) => {
                diagnostics.report_fatal(&error);
                return ExitCode::FAILURE;
            }
        }
    }

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        architecture = std::env::consts::ARCH,
        log_directory = %diagnostics.log_directory().display(),
        "GPUI desktop starting"
    );

    let (runtime, desktop_settings) = match DesktopRuntime::start() {
        Ok(started) => started,
        Err(error) => {
            diagnostics.report_fatal(&error);
            return ExitCode::FAILURE;
        }
    };

    // Keep GPUI alive when the management window closes on Windows/Linux (`QuitMode::Default`
    // quits on non-macOS when `cx.windows` becomes empty); only explicit Quit exits the process.
    let app = gpui_kit::application()
        .with_assets(assets::AppAssets)
        .with_quit_mode(gpui_kit::QuitMode::Explicit);
    app.on_reopen(|cx| {
        open_or_focus_main_window(cx);
    });

    app.run(move |cx| {
        gpui_kit::init(cx);
        assets::register_fonts(cx);
        gpui_kit::component::set_locale(i18n::current_locale().code());
        theme::apply_theme(i18n::preferences().theme, None, cx);

        cx.set_global(runtime.clone());
        cx.set_global(MainWindowRegistry::default());
        cx.on_window_closed(|cx, closed_id| {
            notify_main_window_closed(cx, closed_id);
        })
        .detach();
        cx.on_app_quit({
            let runtime = runtime.clone();
            move |_| {
                single_instance::cleanup_instance_file();
                let done_rx = runtime.begin_shutdown();
                async move {
                    if let Some(done_rx) = done_rx {
                        let _ = done_rx.await;
                    }
                }
            }
        })
        .detach();

        let silent_autostart = desktop_settings.silent_start && started_by_autostart;
        if silent_autostart {
            macos_dock::set_dock_icon_visible(desktop_settings.show_dock_icon, false);
        }

        let app_state = cx.new(|_| AppState::new(desktop_settings));
        let update_state = cx.new(|cx| {
            let mut u = UpdateState::new();
            u.start_periodic_checks(cx);
            u
        });
        cx.set_global(AppStateGlobal(app_state));
        cx.set_global(UpdateStateGlobal(update_state));

        let tray = match SystemTray::create() {
            Ok(tray) => Some(tray),
            Err(error) => {
                tracing::warn!(%error, "failed to create system tray icon");
                None
            }
        };

        if !silent_autostart {
            open_or_focus_main_window(cx);
        } else {
            tracing::info!("silent autostart enabled; running in background tray");
        }

        let _ = update::signal_ready_if_requested();

        // Poll tray menu clicks and single-instance wake signals on GPUI's foreground loop.
        cx.spawn(async move |cx| {
            let _keep_tray_alive = tray;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                if single_instance::poll_wake_signal(&wake_listener) {
                    cx.update(open_or_focus_main_window);
                }
                if let Some(cmd) = poll_tray_commands() {
                    cx.update(|cx| match cmd {
                        TrayCommand::OpenWindow => open_or_focus_main_window(cx),
                        TrayCommand::Quit => request_quit(cx),
                    });
                }
            }
        })
        .detach();
    });

    ExitCode::SUCCESS
}
