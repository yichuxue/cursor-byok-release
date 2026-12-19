use std::{
    future::Future,
    task::{Context, Waker},
};

use nsh_core::file_dialog::FileRequest;
use serde_json::Value;

use super::{launch, quit};

#[test]
fn diagnostics_from_the_production_entry_use_a_local_save_dialog_without_sending_model_requests()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let mut app = launch(&directory)?;
    app.wait_for("overview-add-model")?;
    app.press("nav-settings")?;
    app.wait_for("diagnostics-save")?;
    app.on_pick_save_path(None)?;
    app.press("diagnostics-save")?;
    app.wait_for("Diagnostics canceled. The destination file is unchanged.")?;
    let target = directory.path().join("report.json");
    std::fs::write(&target, "synthetic old report").unwrap();
    app.on_pick_save_path(Some(target.clone()))?;
    app.press("diagnostics-save")?;
    app.wait_for(
        "Saved the diagnostic report to report.json. Review its contents before sharing.",
    )?;
    let report: Value = serde_json::from_slice(&std::fs::read(target).unwrap()).unwrap();
    assert_eq!(report["data"]["calls"]["custom"]["total"], 0);
    assert_eq!(report["data"]["attempts"]["total"], 0);
    assert_eq!(report["runtime"]["cursor_enabled"], false);
    assert!(app.screen().file_requests().iter().any(|request| matches!(
        request, FileRequest::SaveDialog(dialog)
            if dialog.title.as_deref() == Some("Save local diagnostic report")
            && dialog.file_name.as_deref() == Some("cursor-byok-diagnostics.json")
    )));
    quit(app)?;
    Ok(())
}

#[tokio::test]
async fn cancelled_diagnostics_wait_for_the_open_save_dialog_and_discard_late_answers() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = super::super::unopened_fixture(&directory);
    let target = directory.path().join("report.json");
    let original = b"existing diagnostic report";
    std::fs::write(&target, original).unwrap();
    let exporting = runtime.start_export().unwrap();

    for outcome in [
        Ok(Some(target.clone())),
        Ok(None),
        Err("save dialog failed at /private/fixture-location".to_owned()),
    ] {
        let reporting = runtime.start_diagnostics().unwrap();
        let (response, answer) = tokio::sync::oneshot::channel();
        let mut pending =
            Box::pin(reporting.save_dialog_path(async move { answer.await.unwrap() }));
        let mut context = Context::from_waker(Waker::noop());
        assert!(pending.as_mut().poll(&mut context).is_pending());

        runtime.cancel_diagnostics();
        assert!(pending.as_mut().poll(&mut context).is_pending());
        assert!(runtime.start_diagnostics().is_err());
        assert!(!exporting.cancellation.is_cancelled());
        assert_eq!(std::fs::read(&target).unwrap(), original);

        response.send(outcome).unwrap();
        assert!(pending.await.unwrap().is_none());
        assert_eq!(std::fs::read(&target).unwrap(), original);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        drop(runtime.start_diagnostics().unwrap());
    }

    drop(exporting);
    runtime.shutdown().await;
}
