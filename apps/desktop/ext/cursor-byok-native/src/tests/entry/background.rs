mod pending;

use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use nsh_core::{
    Command, EventKind, ROOT_ID,
    desktop::{DesktopCommand, MenuItem},
    element::EngineContext,
    single_instance::SecondInstance,
};
use nsh_testing::{Headless, MemoryStorage};
use tempfile::TempDir;

use super::{entry_config, expect_editor_status, menu_event, quit, tray, wait_for_quit};
use crate::runtime::Runtime;

fn background(directory: &TempDir) -> Result<(Headless, Arc<Runtime>), String> {
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut config = entry_config(directory, context)?;
    config.storage = Some(MemoryStorage::new([(
        "settings.startup".into(),
        "background".into(),
    )]));
    assert!(config.login_item.is_none());
    let mut app = Headless::start(config).map_err(|error| error.to_string())?;
    app.wait_until("tray registration", Duration::from_secs(5), |screen| {
        screen.commands().iter().any(|(_, command)| {
            matches!(command, Command::Desktop(action) if matches!(action.as_ref(), DesktopCommand::SetTray(Some(_))))
        })
    })?;
    let runtime = slot.get().expect("the entry created a gateway").clone();
    Ok((app, runtime))
}

fn window_opens(app: &Headless) -> usize {
    app.screen()
        .commands()
        .iter()
        .filter(|(_, command)| {
            matches!(command, Command::Desktop(action) if matches!(action.as_ref(), DesktopCommand::OpenWindow(_)))
        })
        .count()
}

fn expect_hidden(app: &mut Headless, runtime: &Runtime) -> Result<(), String> {
    assert!(app.window_ids()?.is_empty());
    assert!(app.window_state("main")?.is_none());
    assert!(!app.quit());
    assert!(runtime.is_started());
    Ok(())
}

fn ready(directory: &TempDir) -> Result<(Headless, Arc<Runtime>), String> {
    let (mut app, runtime) = background(directory)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !runtime.is_started() {
        if Instant::now() >= deadline || !app.window_ids()?.is_empty() {
            return Err("gateway did not start in the background".into());
        }
        app.wait(Duration::from_millis(10))?;
    }
    assert!(app.settle());
    expect_hidden(&mut app, &runtime)?;
    assert_eq!(window_opens(&app), 0);
    assert_ne!(tray(&app).click, 0);
    assert!(directory.path().join("gateway/cursor-byok.db").is_file());
    assert!(!directory.path().join("storage.json").exists());
    Ok((app, runtime))
}

#[test]
fn tray_second_instance_and_reopen_wake_one_background_gateway() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let (mut app, runtime) = ready(&directory)?;
    let (_, stopped) = runtime.subscribe().unwrap();
    let control = app.engine().control();
    let click = menu_event(tray(&app).click);
    let launch = SecondInstance::new(Vec::new(), "").to_payload();
    for (opens, event, payload) in [
        (1, EventKind::Menu, click),
        (2, EventKind::SecondInstance, launch),
    ] {
        control.dispatch_event(ROOT_ID, event, payload);
        expect_editor_status(&mut app, "Off")?;
        app.reopen()?;
        assert_eq!(app.window_ids()?, ["main"]);
        assert!(app.window_state("main")?.unwrap().visible);
        assert_eq!(window_opens(&app), opens);
        app.press_window_close("main")?;
        expect_hidden(&mut app, &runtime)?;
        assert!(!stopped.is_cancelled());
    }
    app.reopen()?;
    app.wait_for("overview-add-model")?;
    assert_eq!(window_opens(&app), 3);
    app.press_window_close("main")?;
    expect_hidden(&mut app, &runtime)?;
    quit(app)?;
    assert!(stopped.is_cancelled());
    assert!(!runtime.is_started());
    Ok(())
}

#[test]
fn tray_quit_before_the_first_window_releases_the_database() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let (mut app, runtime) = ready(&directory)?;
    let action = tray(&app)
        .menu
        .iter()
        .find_map(|item| match item {
            MenuItem::Action(action) if action.label == "Quit" && action.enabled => Some(action.id),
            _ => None,
        })
        .expect("the tray offers Quit before opening a window");
    app.engine()
        .control()
        .dispatch_event(ROOT_ID, EventKind::Menu, menu_event(action));
    wait_for_quit(&mut app)?;
    assert_eq!(window_opens(&app), 0);
    assert!(runtime.shutdown.is_cancelled());
    assert!(runtime.subscribe().is_none());
    let (restarted, next) = ready(&directory)?;
    assert!(!Arc::ptr_eq(&runtime, &next));
    quit(restarted)
}

#[test]
fn background_startup_failure_shows_retry_and_reopen_does_not_retry() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let (owner, _) = ready(&directory)?;
    let (mut app, runtime) = background(&directory)?;
    app.wait_for("desktop-error")?;
    assert_eq!(app.window_ids()?, ["main"]);
    assert_eq!(window_opens(&app), 1);
    assert!(!runtime.is_started());
    app.press_window_close("main")?;
    quit(owner)?;
    assert!(app.settle());
    assert!(app.window_ids()?.is_empty());
    app.reopen()?;
    app.wait_for("desktop-error")?;
    assert!(!runtime.is_started());
    app.press("refresh")?;
    app.wait_for("overview-add-model")?;
    assert!(runtime.is_started());
    assert!(!app.screen().matches("desktop-error")?);
    quit(app)
}
