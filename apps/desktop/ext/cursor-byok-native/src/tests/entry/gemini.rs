use super::{launch, quit};

#[test]
fn gemini_from_the_production_entry_discovers_and_tests_text_with_explicit_confirmation()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(crate::tests::gemini::provider());
    let mut app = launch(&directory)?;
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
    app.press("Test gemini-text")?;
    app.wait_for("Confirm and send")?;
    assert!(requests.is_empty());
    app.press("models-send")?;
    app.wait_for("Test passed")?;
    assert_eq!(requests.try_recv(), Ok("model"));
    super::expect_editor_status(&mut app, "Off")?;
    assert!(!app.screen().matches("id:setup-next")?);
    assert!(requests.is_empty());
    quit(app)?;
    Ok(())
}
