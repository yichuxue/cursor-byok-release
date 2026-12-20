mod background;
mod client;
mod credentials;
mod export;
mod external_api;
mod gemini;
mod limits;
mod model_test;
mod pricing;

use std::{
    path::Path,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use nsh_core::{
    Command, EventKind, EventPayload, PayloadValue, ROOT_ID,
    desktop::{DesktopCommand, Tray},
    element::EngineContext,
    platform::{Idiom, Locale, Os},
    single_instance::SecondInstance,
};
use nsh_engine::{EngineConfig, Environment};
use nsh_testing::{DirectoryAssets, Headless, Screen};
use tempfile::TempDir;

use crate::{DataDirectory, DesktopBuild, Runtime};

#[test]
fn only_a_known_release_build_selects_the_installed_database() {
    let temporary = tempfile::tempdir().unwrap();
    let home = || Some(temporary.path().to_path_buf());
    let installed = temporary
        .path()
        .join("Library/Application Support/dev.cursorbyok.desktop");
    let host = || Some(installed.clone());
    let mut build = DesktopBuild {
        id: Some("dev.cursorbyok.desktop".into()),
        version: Some("2.0.3".into()),
        build: Some(1),
        development: Some(false),
    };
    let rejected = DataDirectory::Unavailable;
    assert_eq!(
        build.data_directory(host(), home()),
        DataDirectory::Installed
    );
    assert_eq!(build.data_directory(None, home()), rejected);
    build.development = Some(true);
    assert_eq!(
        build.data_directory(host(), home()),
        DataDirectory::Local(installed.join("gateway"))
    );
    assert_eq!(build.data_directory(None, home()), rejected);
    build.development = None;
    assert_eq!(build.data_directory(host(), home()), rejected);
    build.development = Some(false);
    build.build = None;
    assert_eq!(build.data_directory(host(), home()), rejected);
    build.build = Some(1);
    build.id = Some("unknown".into());
    assert_eq!(build.data_directory(host(), home()), rejected);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn preview_requires_matching_metadata_and_owns_only_its_local_database() {
    let temporary = tempfile::tempdir().unwrap();
    let home = || Some(temporary.path().to_path_buf());
    let support = temporary.path().join("Library/Application Support");
    let installed = support.join("dev.cursorbyok.desktop");
    let preview = support.join("dev.cursorbyok.desktop.preview");
    let host = || Some(preview.clone());
    let mut build = DesktopBuild {
        id: Some("dev.cursorbyok.desktop".into()),
        version: Some("2.0.3".into()),
        build: Some(1),
        development: Some(false),
    };
    let rejected = DataDirectory::Unavailable;
    assert_eq!(build.data_directory(host(), home()), rejected);
    build.id = Some("dev.cursorbyok.desktop.preview".into());
    assert_eq!(
        build.data_directory(Some(installed.clone()), home()),
        rejected
    );
    assert_eq!(build.data_directory(host(), None), rejected);
    assert_eq!(build.data_directory(host(), Some(support)), rejected);
    build.build = Some(0);
    assert_eq!(build.data_directory(host(), home()), rejected);
    build.build = Some(1);
    build.version = Some(" ".into());
    assert_eq!(build.data_directory(host(), home()), rejected);
    build.version = Some("2.0.3".into());
    let gateway = preview.join("gateway");
    assert_eq!(
        build.data_directory(host(), home()),
        DataDirectory::Local(gateway.clone())
    );
    let runtime = || crate::Runtime::new(build.data_directory(host(), home()), "2.0.3".into());
    let first = runtime();
    let second = runtime();
    assert!(!first.start().await.unwrap());
    assert!(gateway.join("cursor-byok.db").is_file());
    assert!(second.start().await.is_err());
    first.shutdown().await;
    assert!(!second.start().await.unwrap());
    second.shutdown().await;
    assert!(!installed.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn symlinked_home_accepts_canonical_support_dirs_while_rejecting_symlinked_host_leaf() {
    use std::os::unix::fs::symlink;

    let temporary = tempfile::tempdir().unwrap();
    let real_home = temporary.path().join("real-home");
    std::fs::create_dir(&real_home).unwrap();
    let link_home = temporary.path().join("link-home");
    symlink(&real_home, &link_home).unwrap();

    let canonical_home = real_home.canonicalize().unwrap();
    let canonical_support = canonical_home.join("Library/Application Support");
    let installed_host = canonical_support.join("dev.cursorbyok.desktop");
    let preview_host = canonical_support.join("dev.cursorbyok.desktop.preview");

    let installed_build = DesktopBuild {
        id: Some("dev.cursorbyok.desktop".into()),
        version: Some("2.0.3".into()),
        build: Some(1),
        development: Some(false),
    };
    assert_eq!(
        installed_build.data_directory(Some(installed_host), Some(link_home.clone())),
        DataDirectory::Installed
    );

    let preview_build = DesktopBuild {
        id: Some("dev.cursorbyok.desktop.preview".into()),
        version: Some("2.0.3".into()),
        build: Some(1),
        development: Some(false),
    };
    assert_eq!(
        preview_build.data_directory(Some(preview_host.clone()), Some(link_home.clone())),
        DataDirectory::Local(preview_host.join("gateway"))
    );

    // A symlink at the host leaf itself must still be rejected.
    std::fs::create_dir_all(&canonical_support).unwrap();
    let target = temporary.path().join("outside");
    std::fs::create_dir(&target).unwrap();
    symlink(&target, &preview_host).unwrap();
    assert_eq!(
        preview_build.data_directory(Some(preview_host), Some(link_home)),
        DataDirectory::Unavailable
    );
}

#[cfg(unix)]
#[test]
fn local_gateway_rejects_redirected_or_invalid_directories() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let base = directory.path();
    let target = base.join("target");
    std::fs::create_dir(&target).unwrap();
    let redirected = base.join("redirected");
    symlink(&target, &redirected).unwrap();
    let invalid = base.join("invalid");
    std::fs::write(&invalid, []).unwrap();
    symlink(&target, base.join("gateway")).unwrap();
    for host in [redirected, invalid, base.into(), "relative".into()] {
        assert_eq!(DataDirectory::local(host), DataDirectory::Unavailable);
    }
    assert!(target.read_dir().unwrap().next().is_none());
}

fn launch(directory: &TempDir) -> Result<Headless, String> {
    launch_in(directory, EngineContext::default())
}

fn launch_desktop(directory: &TempDir) -> Result<(Headless, Arc<Runtime>), String> {
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(directory, context)?;
    app.wait_for("cursor-toggle")?;
    Ok((app, slot.get().unwrap().clone()))
}

fn launch_in(directory: &TempDir, context: EngineContext) -> Result<Headless, String> {
    Headless::start(entry_config(directory, context)?).map_err(|error| error.to_string())
}

fn entry_config(directory: &TempDir, context: EngineContext) -> Result<EngineConfig, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let ui_sets = vec![nsh_base::registry(), crate::registry()];
    let bundle = nsh_testing::compile_tsx(root.join("App.tsx"), &ui_sets)?;
    Ok(EngineConfig {
        environment: Environment {
            os: Os::MacOs,
            idiom: Idiom::Desktop,
            locale: Locale::EN_US,
            ..Default::default()
        },
        viewport: bundle
            .main_window
            .as_ref()
            .and_then(|window| window.default_size)
            .ok_or("missing window.defaultSize in nsh.json")?,
        assets: Some(Arc::new(DirectoryAssets::new(root, Vec::new()))),
        data_dir: Some(directory.path().to_path_buf()),
        context,
        ui_sets,
        ..EngineConfig::new(bundle)
    })
}

fn quit(mut app: Headless) -> Result<(), String> {
    app.quit_request()?;
    wait_for_quit(&mut app)
}

fn wait_for_quit(app: &mut Headless) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.quit() {
        if Instant::now() >= deadline {
            return Err("desktop did not shut down".into());
        }
        app.wait(Duration::from_millis(10))?;
    }
    Ok(())
}

fn save_model(app: &mut Headless, url: &str) -> Result<(), String> {
    save_models(app, url, &["local-chat"])?;
    app.wait_for("Default model")
}

fn save_models(app: &mut Headless, url: &str, models: &[&str]) -> Result<(), String> {
    app.wait_for("overview-add-model")?;
    app.press("overview-add-model")?;
    app.press("models-add")?;
    app.type_text("channels-name", "Local")?;
    app.type_text("models-url", url)?;
    app.type_text("models-api-key", "fixture-only")?;
    app.press("channels-fetch")?;
    for model in models {
        let selector = format!("channels-model-{model}");
        app.wait_for(&selector)?;
        app.press(&selector)?;
    }
    app.press("models-save")
}

fn is_passed_badge(text: &str) -> bool {
    text == "Passed"
        || text
            .strip_suffix("ms")
            .map(str::trim)
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        || text
            .strip_suffix('s')
            .map(str::trim)
            .and_then(|n| n.parse::<f64>().ok())
            .is_some_and(|v| v.is_finite() && v > 0.0)
}

fn badge_shows_text(screen: &Screen, model_id: &str, expected: &str) -> bool {
    let status = format!("models-test-status-{model_id}");
    screen.matches(&format!("id:{status} >> text:{expected}")) == Ok(true)
        || screen
            .accessibility(Some(&status))
            .ok()
            .flatten()
            .is_some_and(|node| node.name == expected)
}

fn badge_shows_passed(screen: &Screen, model_id: &str) -> bool {
    let status = format!("models-test-status-{model_id}");
    screen.matches(&format!(
        "id:{status} >> text:/^(\\d+(\\.\\d+)?\\s*(ms|s)|Passed)$/"
    )) == Ok(true)
        || screen
            .accessibility(Some(&status))
            .ok()
            .flatten()
            .is_some_and(|node| is_passed_badge(&node.name))
}

fn wait_for_test_passed(app: &mut Headless, model_id: &str) -> Result<(), String> {
    let status = format!("models-test-status-{model_id}");
    let button = format!("models-test-{model_id}");
    app.wait_until(
        &format!("model test passed for {model_id}"),
        Duration::from_secs(5),
        |screen| {
            screen.enabled(&button) == Ok(true)
                && screen.press_target(&status).ok().flatten().is_some()
                && badge_shows_passed(screen, model_id)
        },
    )
}

fn wait_for_test_failed(app: &mut Headless, model_id: &str) -> Result<(), String> {
    let button = format!("models-test-{model_id}");
    app.wait_until(
        &format!("model test failed for {model_id}"),
        Duration::from_secs(5),
        |screen| {
            screen.enabled(&button) == Ok(true) && badge_shows_text(screen, model_id, "Failed")
        },
    )
}

fn wait_for_test_cancelled(app: &mut Headless, model_id: &str) -> Result<(), String> {
    let status = format!("models-test-status-{model_id}");
    let button = format!("models-test-{model_id}");
    app.wait_until(
        &format!("model test canceled for {model_id}"),
        Duration::from_secs(5),
        |screen| {
            screen.enabled(&button) == Ok(true)
                && screen.press_target(&status).ok().flatten().is_some()
                && badge_shows_text(screen, model_id, "Canceled")
        },
    )
}

#[test]
fn an_unreadable_database_blocks_startup_without_substituting_an_empty_one() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let gateway = directory.path().join("gateway");
    std::fs::create_dir(&gateway).unwrap();
    let database = gateway.join("cursor-byok.db");
    let unreadable = b"not a sqlite database";
    std::fs::write(&database, unreadable).unwrap();
    let mut app = launch(&directory)?;
    app.wait_for("desktop-error")?;
    assert!(!app.screen().matches("overview-add-model")?);
    assert!(!app.screen().matches("cursor-toggle")?);
    app.press("nav-models")?;
    app.wait_for("role:tabpanel >> text:Models")?;
    assert!(!app.screen().matches("models-add")?);
    quit(app)?;
    assert_eq!(std::fs::read(database).unwrap(), unreadable);
    Ok(())
}

#[test]
fn row_test_sends_once_and_auto_selects_default() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(super::provider(false));
    let (mut app, runtime) = launch_desktop(&directory)?;
    save_model(&mut app, &url)?;
    let model = server.block_on(runtime.snapshot())?.models.remove(0);
    assert!(model.is_default);
    assert!(requests.is_empty());
    app.press("Test local-chat")?;
    wait_for_test_passed(&mut app, &model.id)?;
    assert_eq!(requests.try_recv(), Ok(()));
    app.press(&format!("models-test-status-{}", model.id))?;
    app.wait_for("model-test-dialog")?;
    app.wait_for("request-call-history")?;
    app.press("request-call-history")?;
    app.wait_for_gone("model-test-dialog", Duration::from_secs(5))?;
    app.wait_for("calls-list")?;
    assert!(app.shows("local-chat"));
    assert!(app.shows("Model test"));
    assert!(app.shows("Completed"));
    assert!(!app.screen().matches("call-attempts-list")?);
    assert!(requests.is_empty());
    quit(app)?;
    assert!(requests.is_empty());
    Ok(())
}

fn expect_editor_status(app: &mut Headless, status: &str) -> Result<(), String> {
    app.wait_until(
        &format!("Cursor editor showing {status}"),
        Duration::from_secs(5),
        |screen| {
            screen.enabled("cursor-toggle") == Ok(true)
                && screen
                    .accessibility(Some("cursor-editor-status"))
                    .ok()
                    .flatten()
                    .is_some_and(|node| node.name == status)
                && screen.matches("id:cursor-agents-status") == Ok(false)
                && !screen.shows("Verified")
        },
    )
}

fn tray(app: &Headless) -> &Tray {
    app.screen()
        .commands()
        .iter()
        .rev()
        .find_map(|(_, command)| match command {
            Command::Desktop(command) => match command.as_ref() {
                DesktopCommand::SetTray(tray) => Some(tray.as_ref()),
                _ => None,
            },
            _ => None,
        })
        .flatten()
        .expect("the desktop registered a tray icon")
}

fn menu_event(id: u32) -> EventPayload {
    EventPayload::Map(vec![("id", PayloadValue::Number(f64::from(id)))])
}

#[test]
fn a_second_instance_and_tray_click_reopen_only_one_window() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut app = launch(&directory)?;
    expect_editor_status(&mut app, "Off")?;
    let click = menu_event(tray(&app).click);
    let launch = SecondInstance::new(vec!["--ignored".into()], "/tmp").to_payload();
    let control = app.engine().control();
    for (event, payload) in [
        (EventKind::SecondInstance, launch),
        (EventKind::Menu, click),
    ] {
        app.press_window_close("main")?;
        assert!(app.window_ids()?.is_empty());
        control.dispatch_event(ROOT_ID, event, payload.clone());
        app.wait_for("overview-add-model")?;
        expect_editor_status(&mut app, "Off")?;
        app.press("nav-settings")?;
        control.dispatch_event(ROOT_ID, event, payload);
        assert!(app.settle());
        app.wait_for("cursor-proxy-card")?;
        assert_eq!(app.window_ids()?, ["main"]);
    }
    quit(app)
}

#[test]
fn cursor_takeover_requires_ca_trust_and_persists_initialized_ca_across_restart()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut app = launch(&directory)?;
    expect_editor_status(&mut app, "Off")?;

    // Pressing cursor-toggle before CA initialization navigates to Settings and gates takeover.
    app.press("cursor-toggle")?;
    app.wait_for("cursor-ca-required")?;
    app.wait_for("cursor-ca-init")?;
    expect_editor_status(&mut app, "Off")?;
    assert!(!app.screen().matches("id:cursor-ca-command")?);
    assert_eq!(
        app.screen()
            .accessibility(Some("cursor-ca-state"))?
            .unwrap()
            .name,
        "CA missing"
    );

    // Initializing the CA generates ca.crt / ca.key and reveals the trust command.
    app.press("cursor-ca-init")?;
    app.wait_for("cursor-ca-command")?;
    assert!(!app.screen().matches("id:cursor-ca-init")?);
    assert_eq!(
        app.screen()
            .accessibility(Some("cursor-ca-state"))?
            .unwrap()
            .name,
        "CA untrusted"
    );
    let command = app
        .screen()
        .accessibility(Some("cursor-ca-command"))?
        .unwrap()
        .name;
    assert!(command.contains("ca.crt"));
    assert!(directory.path().join("gateway/ca/ca.crt").is_file());
    assert!(directory.path().join("gateway/ca/ca.key").is_file());

    app.press_window_close("main")?;
    assert!(!app.quit());
    app.reopen()?;
    app.wait_for("overview-add-model")?;
    quit(app)?;

    let mut restarted = launch(&directory)?;
    expect_editor_status(&mut restarted, "Off")?;
    restarted.press("nav-settings")?;
    restarted.wait_for("cursor-ca-command")?;
    assert_eq!(
        restarted
            .screen()
            .accessibility(Some("cursor-ca-state"))?
            .unwrap()
            .name,
        "CA untrusted"
    );
    assert!(!restarted.screen().matches("id:cursor-app-status")?);
    quit(restarted)
}

#[test]
fn desktop_entry_saves_tests_and_reopens_the_same_database() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(super::provider(false));
    let (mut app, runtime) = launch_desktop(&directory)?;
    save_model(&mut app, &url)?;
    let model_id = server.block_on(runtime.snapshot())?.models.remove(0).id;
    assert!(requests.is_empty());
    app.press("Test local-chat")?;
    wait_for_test_passed(&mut app, &model_id)?;
    assert_eq!(requests.try_recv(), Ok(()));
    quit(app)?;
    drop(runtime);

    assert!(directory.path().join("gateway/cursor-byok.db").is_file());
    let mut reopened = launch(&directory)?;
    reopened.wait_for("overview-view-calls")?;
    reopened.press("overview-view-calls")?;
    reopened.wait_for("role:tabpanel >> text:local-chat")?;
    assert!(reopened.shows("18"));
    assert!(reopened.shows("5"));
    reopened.press(&format!(
        "label:local-chat · {} · Completed. View call details",
        url.strip_prefix("http://").unwrap()
    ))?;
    reopened.wait_for("call-tab-attempts")?;
    reopened.press("call-tab-attempts")?;
    reopened.wait_for("call-attempt-1")?;
    reopened.wait_for("text:Attempt 1")?;
    reopened.wait_for("text:200")?;
    assert!(!reopened.screen().matches("id:call-attempts-empty")?);
    assert!(requests.is_empty());
    reopened.press("call-tab-details")?;
    reopened.wait_for("call-reported")?;
    reopened.wait_for("text:Model specified for the test")?;
    reopened.press("call-details-close")?;
    reopened.wait_for_gone("call-details-dialog", Duration::from_secs(5))?;
    reopened.press("nav-models")?;
    reopened.wait_for("Default model")?;
    quit(reopened)?;
    assert!(requests.is_empty());
    Ok(())
}

#[test]
fn cancellation_from_a_reopened_window_survives_restart() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(super::provider(true));
    let (mut app, runtime) = launch_desktop(&directory)?;
    save_model(&mut app, &url)?;
    let model_id = server.block_on(runtime.snapshot())?.models.remove(0).id;
    assert!(requests.is_empty());
    app.press("Test local-chat")?;
    server.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), requests.recv())
            .await
            .expect("the local provider did not receive the model test")
            .expect("the local provider stopped");
    });

    app.press_window_close("main")?;
    assert!(!app.quit());
    app.reopen()?;
    app.wait_for("overview-view-calls")?;
    app.press("overview-view-calls")?;
    app.wait_for("In progress")?;
    app.press("nav-models")?;
    let stop = format!("models-stop-{model_id}");
    app.wait_for(&stop)?;
    app.press(&stop)?;
    wait_for_test_cancelled(&mut app, &model_id)?;
    assert!(!app.screen().matches(&format!("id:{stop}"))?);
    quit(app)?;
    drop(runtime);

    let mut reopened = launch(&directory)?;
    reopened.wait_for("overview-view-calls")?;
    reopened.press("overview-view-calls")?;
    reopened.wait_for("Canceled")?;
    reopened.press("calls-filter-cancelled")?;
    reopened.wait_for("role:tabpanel >> text:local-chat")?;
    quit(reopened)?;
    assert!(requests.is_empty());
    Ok(())
}
