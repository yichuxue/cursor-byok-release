use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use nsh_core::element::EngineContext;

use super::{launch_in, quit, save_models};
use crate::{Runtime, tests::provider};

#[test]
fn desktop_batch_restores_models_with_their_original_ids_without_sending() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, requests) = server.block_on(provider(false));
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    save_models(&mut app, &url, &["local-chat", "unselected"])?;
    app.wait_for("Test unselected")?;
    let runtime = slot.get().unwrap();
    let before = server.block_on(runtime.snapshot())?;
    assert_eq!(before.models.len(), 2);
    app.press("models-batch")?;
    app.wait_for("batch-select")?;
    app.press("batch-select")?;
    app.press("batch-save")?;
    app.wait_for_gone("batch-save", Duration::from_secs(5))?;
    app.wait_for_gone("Test unselected", Duration::from_secs(5))?;
    let disabled = server.block_on(runtime.snapshot())?;
    assert!(disabled.models.is_empty());
    assert_eq!(disabled.channels[0].models.len(), 2);
    assert!(disabled.channels[0].models.iter().all(|row| !row.selected));
    quit(app)?;

    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    app.wait_for("overview-add-model")?;
    app.press("nav-models")?;
    app.wait_for("models-batch")?;
    app.press("models-batch")?;
    for model in before.models {
        let selector = format!("batch-model-{}", model.id);
        app.wait_for(&selector)?;
        app.press(&selector)?;
    }
    app.press("batch-save")?;
    app.wait_for("Test unselected")?;
    let after = server.block_on(slot.get().unwrap().snapshot())?;
    assert_eq!(after.channels[0].models, before.channels[0].models);
    assert_eq!(after.models.len(), 2);
    assert!(after.models.iter().all(|row| !row.is_default));
    assert_eq!(after.call_count, 0);
    assert!(requests.is_empty());
    quit(app)
}

#[test]
fn desktop_reorders_models_and_clears_the_default_without_sending() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, requests) = server.block_on(provider(false));
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    save_models(&mut app, &url, &["local-chat", "unselected"])?;
    app.wait_for("Test unselected")?;
    let runtime = slot.get().unwrap();
    let initial = server.block_on(runtime.snapshot())?.models;
    assert_eq!(initial.len(), 2);
    let selected = &initial[0].id;
    let clear = format!("models-clear-default-{selected}");
    app.press(&format!("models-set-default-{selected}"))?;
    app.wait_for(&clear)?;
    app.press("models-reorder")?;
    let move_down = format!("order-down-{selected}");
    app.wait_for(&move_down)?;
    app.press(&move_down)?;
    app.press("order-save")?;
    app.wait_for_gone("order-save", Duration::from_secs(5))?;
    let ordered = server.block_on(runtime.snapshot())?.models;
    assert_eq!(ordered[0].id, initial[1].id);
    assert_eq!(&ordered[1].id, selected);
    assert!(ordered[1].is_default);
    app.press(&clear)?;
    app.wait_for("models-no-default")?;
    let cleared = server.block_on(runtime.snapshot())?;
    assert!(cleared.models.iter().all(|row| !row.is_default));
    assert_eq!(&cleared.models[1].id, selected);
    assert_eq!(cleared.call_count, 0);
    assert!(requests.is_empty());
    quit(app)
}
