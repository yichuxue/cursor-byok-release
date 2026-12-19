use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use nsh_core::element::EngineContext;

use super::{launch_in, quit, save_model};
use crate::{ModelPricing, Runtime, tests::recorded_calls};

#[test]
fn saved_pricing_applies_only_to_subsequent_confirmed_calls() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(crate::tests::provider(false));
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    save_model(&mut app, &url)?;
    let runtime = slot.get().unwrap();
    let id = server.block_on(runtime.snapshot())?.models.remove(0).id;
    let action = format!("models-pricing-{id}");
    app.press(&action)?;
    app.wait_for("pricing-custom")?;
    app.press("pricing-custom")?;
    for (field, value) in [
        ("pricing-input", "0"),
        ("pricing-output", "2.5"),
        ("pricing-cacheRead", "1.25"),
        ("pricing-cacheWrite", "3.75"),
    ] {
        app.clear(field)?;
        app.type_text(field, value)?;
    }
    app.press("pricing-save")?;
    app.wait_for_gone("pricing-save", Duration::from_secs(5))?;
    let saved = server
        .block_on(runtime.model_pricing(&id))?
        .model_override
        .unwrap();
    assert_eq!(saved.mode, "custom");
    assert_eq!(saved.cache_write_per_million, "3.75");
    app.press("Test local-chat")?;
    assert!(requests.is_empty());
    app.press("models-send")?;
    app.wait_for("Test passed")?;
    assert_eq!(requests.try_recv(), Ok(()));
    app.press("nav-settings")?;
    app.wait_for("global-pricing-open")?;
    app.press("global-pricing-open")?;
    app.wait_for("global-pricing-hint")?;
    assert!(!app.screen().matches("pricing-inherit")?);
    for (field, value) in [
        ("pricing-input", "8.25"),
        ("pricing-output", "16"),
        ("pricing-cacheRead", "0"),
        ("pricing-cacheWrite", "4.5"),
    ] {
        app.clear(field)?;
        app.type_text(field, value)?;
    }
    app.press("pricing-save")?;
    app.wait_for_gone("pricing-save", Duration::from_secs(5))?;
    assert_eq!(
        server.block_on(runtime.global_pricing())?,
        ModelPricing {
            mode: "custom".into(),
            input_per_million: "8.25".into(),
            output_per_million: "16".into(),
            cache_read_per_million: "0".into(),
            cache_write_per_million: "4.5".into(),
        }
    );
    assert_eq!(
        server.block_on(runtime.model_pricing(&id))?.model_override,
        Some(saved)
    );
    app.press("nav-models")?;
    app.wait_for(&action)?;
    app.press(&action)?;
    app.wait_for("pricing-unknown")?;
    app.type_text("pricing-cacheWrite", "9")?;
    app.press("pricing-inherit")?;
    for (field, value) in [
        ("pricing-input", "8.25"),
        ("pricing-output", "16"),
        ("pricing-cacheRead", "0"),
        ("pricing-cacheWrite", "4.5"),
    ] {
        assert_eq!(app.screen().input_text(field)?, Some(value));
    }
    app.press("pricing-custom")?;
    assert_eq!(
        app.screen().input_text("pricing-cacheWrite")?,
        Some("3.759")
    );
    app.press("pricing-unknown")?;
    app.press("pricing-save")?;
    app.wait_for_gone("pricing-save", Duration::from_secs(5))?;
    let saved = server.block_on(runtime.model_pricing(&id))?;
    assert_eq!(saved.model_override.unwrap().mode, "unknown");
    app.press(&action)?;
    app.wait_for("pricing-inherit")?;
    app.press("pricing-inherit")?;
    assert_eq!(app.screen().input_text("pricing-input")?, Some("8.25"));
    app.press("pricing-cancel")?;
    let calls = server.block_on(recorded_calls(runtime));
    assert_eq!(calls.len(), 1);
    assert!((calls[0].estimated_cost_usd - 0.0000175).abs() < 1e-12);
    app.press(&format!("models-history-{id}"))?;
    app.wait_for("calls-scope")?;
    app.wait_for(&format!("call-status-{}", calls[0].id))?;
    assert!(requests.is_empty());
    quit(app)
}
