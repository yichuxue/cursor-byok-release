use std::{
    future::Future,
    task::{Context, Waker},
};

use nsh_core::file_dialog::FileRequest;
use serde_json::Value;

use super::{launch, quit, save_model};

#[test]
fn export_calls_from_the_production_entry_uses_the_system_save_dialog_and_cleans_cancelled_work()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(super::super::provider(false));
    let mut app = launch(&directory)?;
    save_model(&mut app, &url)?;
    app.press("Test local-chat")?;
    app.press("models-send")?;
    app.wait_for("Test passed")?;
    assert_eq!(requests.try_recv(), Ok(()));
    app.press("nav-calls")?;
    app.wait_for("calls-export")?;
    app.on_pick_save_path(None)?;
    app.press("calls-export")?;
    app.wait_for("Export canceled. The destination file is unchanged.")?;
    let target = directory.path().join("calls.json");
    std::fs::write(&target, "synthetic old export").unwrap();
    app.on_pick_save_path(Some(target.clone()))?;
    app.press("calls-export")?;
    app.wait_for("Saved 1 calls and 1 attempts to calls.json.")?;
    let value: Value = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
    assert_eq!(value["calls"][0]["route"], "model_test");
    assert_eq!(value["calls"][0]["attempts"][0]["status"], "completed");
    assert!(value["calls"][0]["metadata"]["cache_write_tokens"].is_null());
    assert!(app.screen().file_requests().iter().any(|request| matches!(
        request, FileRequest::SaveDialog(dialog)
            if dialog.title.as_deref() == Some("Export call metadata")
            && dialog.file_name.as_deref() == Some("cursor-byok-calls.json")
    )));
    quit(app)?;
    assert!(requests.is_empty());
    Ok(())
}

#[tokio::test]
async fn cancelled_exports_wait_for_the_open_save_dialog_and_discard_late_choices() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = super::super::unopened_fixture(&directory);
    let target = directory.path().join("calls.json");
    let original = b"existing call export";
    std::fs::write(&target, original).unwrap();
    let reporting = runtime.start_diagnostics().unwrap();
    let exporting = runtime.start_export().unwrap();
    let (response, answer) = tokio::sync::oneshot::channel();
    let mut pending = Box::pin(exporting.save_dialog_path(async move { answer.await.unwrap() }));
    let mut context = Context::from_waker(Waker::noop());
    assert!(pending.as_mut().poll(&mut context).is_pending());

    runtime.cancel_export();
    assert!(pending.as_mut().poll(&mut context).is_pending());
    assert!(runtime.start_export().is_err());
    assert!(!reporting.cancellation.is_cancelled());
    assert_eq!(std::fs::read(&target).unwrap(), original);

    response.send(Ok(Some(target.clone()))).unwrap();
    assert!(pending.await.unwrap().is_none());
    assert_eq!(std::fs::read(&target).unwrap(), original);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    drop(runtime.start_export().unwrap());
    drop(reporting);
    runtime.shutdown().await;
}

#[tokio::test]
async fn save_dialog_answers_keep_the_selected_operation_and_sanitize_failures() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = super::super::unopened_fixture(&directory);
    let target = directory.path().join("calls.json");
    let exporting = runtime.start_export().unwrap();
    let (selected, exporting) = exporting
        .save_dialog_path(async { Ok(Some(target.clone())) })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(selected, target);
    assert!(!exporting.cancellation.is_cancelled());
    assert!(runtime.start_export().is_err());
    drop(exporting);

    let error = runtime
        .start_export()
        .unwrap()
        .save_dialog_path(async { Err("dialog failed at /private/fixture-location".into()) })
        .await
        .err();
    assert_eq!(error.as_deref(), Some("save dialog unavailable"));
    drop(runtime.start_export().unwrap());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    runtime.shutdown().await;
}
