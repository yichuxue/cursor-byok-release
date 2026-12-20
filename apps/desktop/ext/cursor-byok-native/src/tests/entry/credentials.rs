use std::{
    fs,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use cursor_server::store::Credentials;
use nsh_core::{PasteEvent, Points, element::EngineContext};
use nsh_testing::Headless;
use tempfile::TempDir;

use super::{launch, launch_desktop, launch_in, quit, save_model, wait_for_test_failed};
use crate::{Runtime, tests::provider};

fn keyfile(directory: &TempDir) -> PathBuf {
    directory.path().join("gateway").join("credential.key")
}

fn expect_unavailable(app: &mut Headless, selector: &str) -> Result<(), String> {
    app.wait_for(selector)?;
    assert!(app.shows("Credentials unavailable. Re-enter your key."));
    assert!(!app.shows("credentials unavailable"));
    Ok(())
}

#[test]
fn a_blocked_credential_store_requires_an_explicit_startup_retry() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let gateway = directory.path().join("gateway");
    fs::create_dir(&gateway).unwrap();
    let key = keyfile(&directory);
    fs::write(&key, b"corrupt").unwrap();
    let mut app = launch(&directory)?;
    expect_unavailable(&mut app, "desktop-error")?;
    assert!(!app.screen().matches("overview-add-model")?);
    assert!(!gateway.join("cursor-byok.db").exists());
    fs::remove_file(&key).unwrap();
    app.press("refresh")?;
    app.wait_for("overview-add-model")?;
    assert!(!app.screen().matches("desktop-error")?);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(fs::read(&key).unwrap().len(), 32);
        let mode = fs::metadata(&key).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600);
    }
    #[cfg(windows)]
    assert!(!fs::read(&key).unwrap().is_empty());
    quit(app)
}

#[test]
fn channel_fetch_save_and_model_test_explain_unavailable_credentials() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, requests) = server.block_on(provider(false));
    let model_id = {
        let (mut app, runtime) = launch_desktop(&directory)?;
        save_model(&mut app, &url)?;
        let id = server.block_on(runtime.snapshot())?.models.remove(0).id;
        quit(app)?;
        id
    };
    let db = directory.path().join("gateway").join("cursor-byok.db");
    let db_bytes = fs::read(&db).unwrap();
    assert!(
        !db_bytes
            .windows(b"fixture-only".len())
            .any(|w| w == b"fixture-only"),
        "saved API key must be encrypted in SQLite"
    );

    let context = EngineContext::default()
        .with(OnceLock::<Arc<Runtime>>::new())
        .with(Credentials::unavailable());
    let mut app = launch_in(&directory, context)?;
    app.wait_for("nav-models")?;
    app.press("nav-models")?;
    app.wait_for("Edit Local")?;
    app.press("Edit Local")?;
    app.press("channels-fetch")?;
    expect_unavailable(&mut app, "channels-fetch-error")?;
    app.type_text("models-api-key", "fixture-rotation")?;
    app.press("models-save")?;
    expect_unavailable(&mut app, "channels-save-error")?;
    app.press("models-cancel")?;
    app.press("Test local-chat")?;
    wait_for_test_failed(&mut app, &model_id)?;
    expect_unavailable(&mut app, "desktop-error")?;
    assert!(requests.is_empty());
    quit(app)
}

#[test]
fn losing_credentials_blocks_external_api_key_save() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let context = EngineContext::default().with(Credentials::unavailable());
    let mut app = launch_in(&directory, context)?;
    app.wait_for("overview-add-model")?;
    app.press("nav-settings")?;
    app.wait_for("settings-scroll")?;
    app.scroll("settings-scroll", Points(4000.0))?;
    app.wait_for("external-open")?;
    app.press("external-open")?;
    app.wait_for("external-key")?;
    app.paste("external-key", &PasteEvent::new("fixture-".repeat(4)))?;
    app.press("external-start")?;
    expect_unavailable(&mut app, "external-error")?;
    assert!(!app.screen().matches("id:external-address")?);
    quit(app)
}
