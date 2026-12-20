use super::{expect_editor_status, launch_desktop, quit, wait_for_test_passed};
use crate::{ModelLimits, tests::recorded_calls};

#[test]
fn gemini_from_the_production_entry_discovers_and_tests_text() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(crate::tests::gemini::provider());
    let (mut app, runtime) = launch_desktop(&directory)?;
    app.wait_for("overview-add-model")?;
    app.press("nav-models")?;
    app.press("models-add")?;
    app.press("models-protocol-gemini")?;
    app.type_text("models-url", &url)?;
    app.type_text("models-api-key", "fixture-only")?;
    app.press("channels-fetch")?;
    app.wait_for("channels-model-gemini-text")?;
    assert_eq!(requests.try_recv(), Ok("catalog"));
    app.press("channels-specs-gemini-text")?;
    app.wait_for("channels-specs-input")?;
    for (field, expected) in [
        ("channels-specs-input", "Maximum input: 1,048,576 tokens"),
        ("channels-specs-output", "Maximum output: 8,192 tokens"),
    ] {
        let node = app.screen().accessibility(Some(field))?.unwrap();
        assert_eq!(node.name, expected);
    }
    assert!(!app.screen().matches("id:channels-specs-window")?);
    assert!(!app.screen().matches("id:channels-specs-image")?);
    app.press("channels-specs-close")?;
    assert!(requests.is_empty());
    app.press("channels-model-gemini-text")?;
    app.press("models-save")?;
    app.wait_for("Test gemini-text")?;
    assert!(requests.is_empty());
    let saved = server.block_on(runtime.snapshot())?;
    assert_eq!(saved.models.len(), 1);
    assert_eq!(saved.models[0].context_window_tokens, Some(1_048_576));
    assert_eq!(
        server
            .block_on(runtime.model_limits(&saved.models[0].id, &saved.models[0].test_version))?,
        ModelLimits {
            context_window_tokens: "1048576".into(),
            max_output_tokens: String::new(),
        }
    );
    app.press("Test gemini-text")?;
    wait_for_test_passed(&mut app, &saved.models[0].id)?;
    assert_eq!(requests.try_recv(), Ok("model"));
    let calls = server.block_on(recorded_calls(&runtime));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].context_window_tokens, Some(1_048_576));
    expect_editor_status(&mut app, "Off")?;
    assert!(requests.is_empty());
    quit(app)?;
    Ok(())
}
