use std::{fs, path::PathBuf};

use nsh_core::{PasteEvent, Points};
use nsh_testing::Headless;
use tempfile::TempDir;

use super::{launch, quit, save_model};
use crate::tests::{CREDENTIALS_DIR, provider};

fn root(directory: &TempDir) -> PathBuf {
    directory.path().join("gateway").join(CREDENTIALS_DIR)
}

fn expect_unavailable(app: &mut Headless, selector: &str) -> Result<(), String> {
    app.wait_for(selector)?;
    assert!(app.shows("The system credential store is unavailable. Unlock it, check access permissions, and try again. Credentials will not be saved in plain text."));
    assert!(!app.shows("credentials unavailable"));
    Ok(())
}

#[test]
fn a_blocked_credential_store_requires_an_explicit_startup_retry() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let gateway = directory.path().join("gateway");
    fs::create_dir(&gateway).unwrap();
    let root = root(&directory);
    fs::write(&root, b"not a directory").unwrap();
    let mut app = launch(&directory)?;
    expect_unavailable(&mut app, "desktop-error")?;
    assert!(!app.screen().matches("overview-add-model")?);
    assert!(!gateway.join("cursor-byok.db").exists());
    fs::rename(&root, directory.path().join("obstruction")).unwrap();
    app.press("refresh")?;
    app.wait_for("overview-add-model")?;
    assert!(!app.screen().matches("desktop-error")?);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(root).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o700);
    }
    quit(app)
}

#[test]
fn channel_fetch_save_and_model_test_explain_unavailable_credentials() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, requests) = server.block_on(provider(false));
    let mut app = launch(&directory)?;
    save_model(&mut app, &url)?;
    fs::rename(root(&directory), directory.path().join("offline")).unwrap();
    app.press("Edit Local")?;
    app.press("channels-fetch")?;
    expect_unavailable(&mut app, "channels-fetch-error")?;
    app.type_text("models-api-key", "fixture-rotation")?;
    app.press("models-save")?;
    expect_unavailable(&mut app, "channels-save-error")?;
    app.press("models-cancel")?;
    app.press("Test local-chat")?;
    app.press("models-send")?;
    expect_unavailable(&mut app, "test-credential-error")?;
    assert!(requests.is_empty());
    assert!(!root(&directory).exists());
    quit(app)
}

#[test]
fn losing_credentials_blocks_external_api_key_save() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut app = launch(&directory)?;
    app.wait_for("overview-add-model")?;
    fs::rename(root(&directory), directory.path().join("offline")).unwrap();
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
    assert!(!root(&directory).exists());
    quit(app)
}
