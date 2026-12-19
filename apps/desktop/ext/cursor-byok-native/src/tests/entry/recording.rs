use std::sync::{Arc, OnceLock};

use cursor_server::control::ObservabilitySettings;
use nsh_core::element::EngineContext;

use super::{launch, launch_in, quit};
use crate::Runtime;

#[test]
fn desktop_confirms_logging_changes_and_verifies_on_reopen() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    app.wait_for("overview-add-model")?;
    let runtime = slot.get().unwrap();
    assert!(!server.block_on(runtime.detailed_logging())?);
    server.block_on(async {
        runtime
            .gateway()
            .await?
            .control()
            .set_observability(ObservabilitySettings { detailed: true })
            .await
            .map_err(|error| error.to_string())
    })?;
    app.press("nav-settings")?;
    app.wait_for("recording-disable")?;
    app.press("recording-disable")?;
    app.press("recording-cancel")?;
    assert!(server.block_on(runtime.detailed_logging())?);
    app.press("recording-disable")?;
    app.press("recording-confirm")?;
    let disabled = concat!(
        "Detailed logging is off. The gateway still records status and known usage ",
        "for local model calls. It creates no new official Cursor traces."
    );
    app.wait_for(disabled)?;
    assert!(!app.screen().matches("recording-disable")?);
    assert!(!server.block_on(runtime.detailed_logging())?);
    server.block_on(runtime.disable_detailed_logging())?;
    assert_eq!(server.block_on(runtime.snapshot())?.call_count, 0);
    quit(app)?;

    let mut app = launch(&directory)?;
    app.wait_for("overview-add-model")?;
    app.press("nav-settings")?;
    app.wait_for(disabled)?;
    assert!(!app.screen().matches("recording-disable")?);
    quit(app)
}
