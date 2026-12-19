use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, SystemTime},
};

use nsh_core::{Checked, Points, element::EngineContext, host_channel::ModuleFake};
use nsh_engine::{Clock, HostCall};
use nsh_testing::{Headless, MemoryStorage};
use tempfile::TempDir;

use super::{EventKind, ROOT_ID, SecondInstance, entry_config, quit, window_opens};
use crate::runtime::Runtime;

const STARTUP: &str = "settings.startup";

struct PendingStartup {
    read: HostCall,
    app: Headless,
    runtime: Arc<Runtime>,
    storage: Arc<MemoryStorage>,
    reads: Arc<AtomicUsize>,
}

fn launch(directory: &TempDir) -> Result<PendingStartup, String> {
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut config = entry_config(directory, context)?;
    let storage = MemoryStorage::new([(STARTUP.into(), "background".into())]);
    config.storage = Some(storage.clone());
    config.clock = Clock::manual(SystemTime::now());
    let (sender, receiver) = mpsc::channel();
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let values = storage.clone();
    config.host.handle_module_fake(STARTUP, move |call| {
        let key = call.data()[0].as_str().unwrap_or_default();
        if key == STARTUP && count.fetch_add(1, Ordering::Relaxed) == 0 {
            let _ = sender.send(call);
        } else {
            let value = values.entries().get(key).cloned();
            call.resolve(value.into());
        }
    });
    config
        .host
        .fake_module_export("nsh", "Storage.getItem", ModuleFake::Call(STARTUP.into()));
    let mut app = Headless::start(config).map_err(|error| error.to_string())?;
    let read = receiver
        .recv_timeout(Duration::from_secs(5))
        .map_err(|error| format!("waiting for startup preference: {error}"))?;
    let runtime = slot.get().expect("the entry created a gateway").clone();
    assert!(!runtime.is_started());
    assert!(app.window_ids()?.is_empty());
    Ok(PendingStartup {
        read,
        app,
        runtime,
        storage,
        reads,
    })
}

fn second_instance(app: &mut Headless) {
    app.engine().control().dispatch_event(
        ROOT_ID,
        EventKind::SecondInstance,
        SecondInstance::new(Vec::new(), "").to_payload(),
    );
    assert!(app.settle());
}

fn wake_during_read(wake: impl FnOnce(&mut Headless) -> Result<(), String>) -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut startup = launch(&directory)?;
    let app = &mut startup.app;
    wake(app)?;
    assert_eq!(window_opens(app), 0);
    assert!(!startup.runtime.is_started());
    startup.read.resolve("background".into());
    app.wait_for("overview-add-model")?;
    app.wait(Duration::from_secs(1))?;
    assert!(startup.runtime.is_started());
    assert_eq!(app.window_ids()?, ["main"]);
    assert!(app.window_state("main")?.unwrap().visible);
    assert_eq!(window_opens(app), 1);
    assert_eq!(startup.reads.load(Ordering::Relaxed), 1);
    quit(startup.app)
}

#[test]
fn repeated_wake_during_preference_read_opens_one_window() -> Result<(), String> {
    wake_during_read(|app| {
        app.reopen()?;
        app.reopen()
    })
}

#[test]
fn second_instance_alone_during_preference_read_opens_one_window() -> Result<(), String> {
    wake_during_read(|app| {
        second_instance(app);
        Ok(())
    })
}

#[test]
fn quit_during_preference_read_discards_the_wake_without_starting() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut startup = launch(&directory)?;
    let app = &mut startup.app;
    app.reopen()?;
    second_instance(app);
    app.quit_request()?;
    assert!(app.quit());
    startup.read.resolve("background".into());
    app.wait(Duration::from_secs(1))?;
    assert!(app.quit());
    assert!(app.window_ids()?.is_empty());
    assert_eq!(window_opens(app), 0);
    assert_eq!(startup.reads.load(Ordering::Relaxed), 1);
    assert!(!startup.runtime.is_started());
    assert!(!directory.path().join("gateway/cursor-byok.db").exists());
    Ok(())
}

fn expect_choice(app: &Headless, selected: &str) -> Result<(), String> {
    for choice in ["window", "background"] {
        let id = format!("settings-startup-{choice}");
        let node = app.screen().accessibility(Some(&id))?.unwrap();
        let checked = if selected == choice {
            Checked::True
        } else {
            Checked::False
        };
        assert_eq!(node.checked, Some(checked), "{id}");
    }
    Ok(())
}

#[test]
fn stalled_read_opens_after_one_second_and_respects_a_new_choice() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut startup = launch(&directory)?;
    let app = &mut startup.app;
    app.wait(Duration::from_millis(999))?;
    assert_eq!(window_opens(app), 0);
    assert!(!startup.runtime.is_started());
    app.wait(Duration::from_millis(1))?;
    assert_eq!(window_opens(app), 1);
    app.wait_for("overview-add-model")?;
    app.press("nav-settings")?;
    let scroll = app.screen().layout("settings-scroll")?.unwrap();
    let setting = app.screen().layout("settings-startup-window")?.unwrap();
    let offset = setting.bounds.origin.y - scroll.bounds.origin.y;
    if offset > Points(1.0) {
        app.scroll("settings-scroll", offset)?;
    }
    expect_choice(app, "window")?;
    assert!(app.screen().matches("settings-startup-error")?);
    assert!(app.screen().enabled("settings-startup-retry")?);
    assert_eq!(startup.reads.load(Ordering::Relaxed), 1);
    app.press("settings-startup-retry")?;
    app.wait_for_gone("settings-startup-error", Duration::from_secs(1))?;
    expect_choice(app, "background")?;
    app.press("settings-startup-window")?;
    assert_eq!(startup.storage.entries()[STARTUP], "window");
    startup.read.resolve("background".into());
    app.wait(Duration::from_secs(1))?;
    expect_choice(app, "window")?;
    assert!(!app.screen().matches("settings-startup-error")?);
    assert_eq!(startup.storage.entries()[STARTUP], "window");
    assert_eq!(startup.reads.load(Ordering::Relaxed), 2);
    assert_eq!(window_opens(app), 1);
    assert!(app.window_state("main")?.unwrap().visible);
    quit(startup.app)
}
