use std::path::Path;

use serde_json::Value;

use super::{
    calls::{cancelled_test, completed_test},
    desktop, draft, provider, recorded_calls, unopened_fixture,
};

fn temporary_reports(directory: &Path) -> usize {
    std::fs::read_dir(directory)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".cursor-byok-diagnostics-")
        })
        .count()
}

#[tokio::test]
async fn diagnostics_never_initialize_an_unopened_gateway_or_modify_the_destination() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = unopened_fixture(&directory);
    let target = directory.path().join("report.json");
    let original = b"synthetic existing report";
    std::fs::write(&target, original).unwrap();
    let error = runtime
        .save_diagnostics_to(target.clone(), runtime.start_diagnostics().unwrap())
        .await
        .err();
    assert_eq!(error.as_deref(), Some("diagnostic data unavailable"));
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(target).unwrap(), original);
    runtime.shutdown().await;
}

#[tokio::test]
async fn diagnostics_empty_report_preserves_unknowns_and_separates_product_versions() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let target = directory.path().join("report.json");
    let saved = runtime
        .save_diagnostics_to(target.clone(), runtime.start_diagnostics().unwrap())
        .await
        .unwrap();
    assert!(!saved.cancelled);
    assert_eq!(saved.file_name, "report.json");
    let bytes = std::fs::read(&target).unwrap();
    assert!(bytes.len() < 1024 * 1024);
    let report: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["application"]["version"], "2.0.3");
    assert_eq!(
        report["application"]["server_version"],
        cursor_server::VERSION
    );
    assert_eq!(
        report["application"]["native_extension_version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(report["application"]["data_mode"], "development");
    assert_eq!(report["application"]["os"], std::env::consts::OS);
    assert_eq!(report["runtime"]["cursor_enabled"], false);
    assert_eq!(report["runtime"]["editor_connection"], "off");
    assert_eq!(report["runtime"]["editor_inference_observed"], false);
    assert_eq!(report["runtime"]["ca_state"], "missing");
    assert_eq!(report["runtime"]["cursor_integration"], "disabled");
    assert_eq!(report["runtime"]["cursor_settings_applied"], false);
    assert_eq!(report["runtime"]["external_api_enabled"], false);
    assert_eq!(report["runtime"]["external_api_running"], false);
    assert_eq!(report["capabilities"]["client_discovery_verified"], false);
    assert_eq!(
        report["capabilities"]["model_tests"],
        serde_json::json!(["text", "tool", "image"])
    );
    assert_eq!(report["capabilities"]["soak_72_hours_measured"], false);
    assert_eq!(report["capabilities"]["gemini"]["text_only"], false);
    assert_eq!(report["capabilities"]["gemini"]["image_input"], true);
    assert_eq!(report["capabilities"]["gemini"]["image_output"], false);
    assert_eq!(
        report["capabilities"]["gemini"]["image_model_verified"],
        false
    );
    assert_eq!(report["capabilities"]["gemini"]["cursor_agent"], false);
    let gemini = &report["capabilities"]["gemini"];
    assert_eq!(gemini["tools"], true);
    assert_eq!(gemini["tools_scope"], "external_api_chat_functions");
    assert_eq!(
        gemini["json_object_scope"],
        serde_json::json!(["external_api_chat", "external_api_responses"])
    );
    assert_eq!(gemini["json_object_model_verified"], false);
    assert_eq!(gemini["custom_json_schema"], false);
    assert_eq!(gemini["signature_replay"], true);
    assert_eq!(
        gemini["signature_replay_scope"],
        "external_api_chat_functions"
    );
    assert_eq!(gemini["tool_model_verified"], false);
    assert_eq!(report["data"]["calls"]["custom"]["total"], 0);
    assert_eq!(report["data"]["trace_details"]["total"], 0);
    for group in ["statuses", "errors"] {
        let counts = report["data"]["trace_details"][group].as_array().unwrap();
        assert!(!counts.is_empty());
        assert!(counts.iter().all(|count| count["count"] == 0));
    }
    assert!(report["data"]["performance"]["duration"]["p95_ms"].is_null());
    assert!(
        !String::from_utf8(bytes)
            .unwrap()
            .contains(&directory.path().to_string_lossy().to_string())
    );
    assert_eq!(temporary_reports(directory.path()), 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(target).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn diagnostics_count_calls_and_attempts_without_exporting_targets_or_identifiers() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "PRIVATE_CHANNEL"), vec!["local-chat".into()])
        .await
        .unwrap();
    let model = runtime.snapshot().await.unwrap().models.remove(0);
    let call_id = completed_test(runtime.test_model(&model, false).await.unwrap());
    assert_eq!(requests.try_recv(), Ok(()));
    let call = recorded_calls(&runtime).await.remove(0);
    assert!(call.id == call_id);
    let target = directory.path().join("report.json");
    std::fs::write(&target, "synthetic old report").unwrap();
    runtime
        .save_diagnostics_to(target.clone(), runtime.start_diagnostics().unwrap())
        .await
        .unwrap();
    let text = std::fs::read_to_string(&target).unwrap();
    for private in [
        url,
        model.id,
        call.id,
        "PRIVATE_CHANNEL".into(),
        "local-chat".into(),
    ] {
        assert!(!text.contains(&private));
    }
    let report: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(report["data"]["calls"]["custom"]["total"], 1);
    assert_eq!(report["data"]["attempts"]["total"], 1);
    assert_eq!(report["data"]["performance"]["sampled_calls"], 1);
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn diagnostics_cancellation_is_independent_and_preserves_existing_files() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = unopened_fixture(&directory);
    let target = directory.path().join("report.json");
    let original = b"synthetic existing report";
    std::fs::write(&target, original).unwrap();
    let exporting = runtime.start_export().unwrap();
    let reporting = runtime.start_diagnostics().unwrap();
    assert_eq!(
        runtime.start_diagnostics().err().as_deref(),
        Some("diagnostics already running")
    );
    runtime.cancel_diagnostics();
    assert!(!exporting.cancellation.is_cancelled());
    assert!(
        runtime
            .save_diagnostics_to(target.clone(), reporting)
            .await
            .unwrap()
            .cancelled
    );
    assert_eq!(std::fs::read(target).unwrap(), original);
    let reporting = runtime.start_diagnostics().unwrap();
    runtime.cancel_export();
    assert!(!reporting.cancellation.is_cancelled());
    assert_eq!(temporary_reports(directory.path()), 0);
    drop(exporting);
    drop(reporting);
    runtime.shutdown().await;
}

#[tokio::test]
async fn diagnostics_commit_failure_cleans_the_temporary_file_and_allows_retry() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let target = directory.path().join("occupied");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("untouched"), "synthetic marker").unwrap();
    assert_eq!(
        runtime
            .save_diagnostics_to(target.clone(), runtime.start_diagnostics().unwrap())
            .await
            .err()
            .as_deref(),
        Some("diagnostic file unavailable")
    );
    assert_eq!(
        std::fs::read_to_string(target.join("untouched")).unwrap(),
        "synthetic marker"
    );
    assert_eq!(temporary_reports(directory.path()), 0);
    let saved = runtime
        .save_diagnostics_to(
            directory.path().join("retry.json"),
            runtime.start_diagnostics().unwrap(),
        )
        .await
        .unwrap();
    assert!(!saved.cancelled);
    runtime.shutdown().await;
}

#[tokio::test]
async fn diagnostics_cancel_does_not_stop_a_model_call_and_shutdown_rejects_new_reports() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider(true).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["local-chat".into()])
        .await
        .unwrap();
    let model = runtime.snapshot().await.unwrap().models.remove(0);
    let (result, active_id) = tokio::join!(runtime.test_model(&model, false), async {
        requests.recv().await.unwrap();
        let reporting = runtime.start_diagnostics().unwrap();
        runtime.cancel_diagnostics();
        assert!(
            runtime
                .save_diagnostics_to(directory.path().join("cancelled.json"), reporting)
                .await
                .unwrap()
                .cancelled
        );
        let call = recorded_calls(&runtime).await.remove(0);
        assert_eq!(call.status, "running");
        runtime.cancel_test();
        call.id
    });
    assert!(cancelled_test(result.unwrap()) == active_id);
    let reporting = runtime.start_diagnostics().unwrap();
    runtime.shutdown().await;
    assert!(runtime.start_diagnostics().is_err());
    assert!(
        runtime
            .save_diagnostics_to(directory.path().join("shutdown.json"), reporting)
            .await
            .unwrap()
            .cancelled
    );
    assert!(!directory.path().join("shutdown.json").exists());
}
