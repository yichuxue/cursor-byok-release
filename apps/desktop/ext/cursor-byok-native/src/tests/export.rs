use cursor_server::store::{CallExportLimits, CallExportSummary, Store};
use serde_json::Value;

use super::{
    call_query,
    calls::{cancelled_test, completed_test},
    credentials, desktop, draft, provider, recorded_calls,
};
use crate::{CallExportResult, CallQuery, ModelPricing, calls::CallScope};

fn temporary_exports(directory: &std::path::Path) -> usize {
    std::fs::read_dir(directory)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".cursor-byok-export-")
        })
        .count()
}

#[test]
fn export_result_keeps_only_known_reasons_in_server_order() {
    let project = |truncation_reasons| {
        CallExportResult::saved(
            CallExportSummary {
                total_calls: 3,
                exported_calls: 2,
                omitted_calls: 1,
                exported_attempts: 100,
                omitted_attempts_in_exported_calls: 4,
                truncated: true,
                truncation_reasons,
                limits: CallExportLimits::default(),
            },
            "calls.json".into(),
        )
    };
    for reason in ["record_bytes", "bytes", "calls"] {
        let result = project(vec![reason, "PRIVATE_REASON", reason, "attempts_per_call"]);
        assert!(result.truncated);
        assert_eq!(result.truncation_reasons, [reason, "attempts_per_call"]);
        assert_eq!(result.omitted_attempts, 4);
    }
    let unknown = project(vec!["PRIVATE_REASON", "CALLS", "bytes "]);
    assert!(unknown.truncated && unknown.truncation_reasons.is_empty());
}

#[tokio::test]
async fn oversized_first_record_keeps_the_file_and_desktop_in_sync() -> cursor_server::Result<()> {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("cursor-byok.db");
    let store = Store::connect_with_credentials(
        &format!("sqlite://{}", database.display()),
        credentials(directory.path())?,
    )
    .await?;
    store.set_detailed_logging(true).await?;
    let oversized = "x".repeat(CallExportLimits::default().record_bytes + 1);
    assert!(
        store
            .start_cursor_trace_if_detailed("large", None, "cursor_official", Some(&oversized))
            .await?
    );
    store.close().await;
    let runtime = desktop(&directory).await;
    let target = directory.path().join("calls.json");
    let result = runtime
        .export_calls_to(
            call_query(),
            target.clone(),
            runtime.start_export().unwrap(),
        )
        .await
        .unwrap();
    assert!(!result.cancelled && result.truncated);
    assert_eq!((result.total_calls, result.exported_calls), (1, 0));
    assert_eq!((result.exported_attempts, result.omitted_attempts), (0, 0));
    assert_eq!(result.truncation_reasons, ["record_bytes"]);
    let document: Value = serde_json::from_slice(&std::fs::read(target)?)?;
    assert_eq!(document["calls"], serde_json::json!([]));
    assert_eq!(document["summary"]["omitted_calls"], 1);
    assert_eq!(
        document["summary"]["truncation_reasons"],
        serde_json::json!(result.truncation_reasons)
    );
    assert_eq!(temporary_exports(directory.path()), 0);
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn export_calls_uses_the_current_filter_across_all_pages_and_preserves_nulls() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["local-chat".into()])
        .await
        .unwrap();
    let model = runtime.snapshot().await.unwrap().models.remove(0);
    let call_id = completed_test(runtime.test_model(&model, false).await.unwrap());
    assert_eq!(requests.try_recv(), Ok(()));
    let target = directory.path().join("calls.json");
    std::fs::write(&target, "synthetic existing file").unwrap();
    let mut query = call_query();
    query.page = 999;
    query.page_size = 1;
    query.source = Some("model_test".into());
    let result = runtime
        .export_calls_to(query, target.clone(), runtime.start_export().unwrap())
        .await
        .unwrap();
    assert!(!result.cancelled);
    assert!(!result.truncated);
    assert!(result.truncation_reasons.is_empty());
    assert_eq!(
        (
            result.total_calls,
            result.exported_calls,
            result.exported_attempts
        ),
        (1, 1, 1)
    );
    assert_eq!(result.file_name, "calls.json");
    let bytes = std::fs::read(&target).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let row = &value["calls"][0];
    assert!(row["call_id"] == call_id);
    assert_eq!(row["route"], "model_test");
    assert_eq!(row["attempts"][0]["status"], "completed");
    assert_eq!(row["metadata"]["cache_read_tokens"], 4);
    assert!(row["metadata"]["cache_write_tokens"].is_null());
    assert!(row.get("error_message").is_none());
    assert!(row.get("request_url").is_none());
    assert_eq!(temporary_exports(directory.path()), 0);
    let mut other_source = call_query();
    other_source.source = Some("external_api".into());
    let excluded = runtime
        .export_calls_to(
            other_source,
            target.clone(),
            runtime.start_export().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!((excluded.total_calls, excluded.exported_calls), (0, 0));
    assert!(!excluded.truncated && excluded.truncation_reasons.is_empty());
    let mut filter = call_query();
    filter.status = "error".into();
    let filtered = runtime
        .export_calls_to(filter, target.clone(), runtime.start_export().unwrap())
        .await
        .unwrap();
    assert_eq!((filtered.total_calls, filtered.exported_calls), (0, 0));
    let value: Value = serde_json::from_slice(&std::fs::read(target).unwrap()).unwrap();
    assert_eq!(value["calls"].as_array().unwrap().len(), 0);
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn model_only_scope_matches_the_same_calls_in_history_and_export() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["alpha".into(), "beta".into()])
        .await
        .unwrap();
    let models = runtime.snapshot().await.unwrap().models;
    let mut call_ids = Vec::new();
    for model in &models {
        let receipt = runtime.test_model(model, false).await.unwrap();
        call_ids.push(completed_test(receipt));
        assert_eq!(requests.try_recv(), Ok(()));
    }
    assert_eq!(runtime.call_page(call_query()).await.unwrap().total, 2);
    let target = directory.path().join("calls.json");
    for (model, call_id) in models.iter().zip(call_ids) {
        let query = || CallQuery {
            scope: Some(CallScope {
                start_ms: None,
                end_ms: None,
                model_ids: vec![model.id.clone()],
            }),
            ..call_query()
        };
        assert!(query().filter().unwrap().range.is_none());
        let page = runtime.call_page(query()).await.unwrap();
        assert_eq!(page.total, 1);
        assert!(page.calls[0].id == call_id);
        assert_eq!(page.calls[0].model, model.model);
        let exported = runtime
            .export_calls_to(query(), target.clone(), runtime.start_export().unwrap())
            .await
            .unwrap();
        assert_eq!((exported.total_calls, exported.exported_attempts), (1, 1));
        let content: Value = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(content["calls"][0]["call_id"], page.calls[0].id);
    }
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn metric_filters_match_call_ids_in_history_and_export() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut completed) = provider(false).await;
    let (stalled_url, mut stalled) = provider(true).await;
    runtime
        .save_channel(
            draft(&url, "Fast"),
            vec!["priced".into(), "unpriced".into()],
        )
        .await?;
    runtime
        .save_channel(draft(&stalled_url, "Slow"), vec!["slow".into()])
        .await?;
    let models = runtime.snapshot().await?.models;
    let model = |name: &str| models.iter().find(|model| model.model == name).unwrap();
    let priced = model("priced");
    let unpriced = model("unpriced");
    runtime
        .set_model_pricing(
            &unpriced.id,
            ModelPricing {
                mode: "unknown".into(),
                ..Default::default()
            },
        )
        .await?;
    let paid_id = completed_test(runtime.test_model(priced, false).await?);
    let unknown_id = completed_test(runtime.test_model(unpriced, false).await?);
    assert_eq!(completed.try_recv(), Ok(()));
    assert_eq!(completed.try_recv(), Ok(()));
    let (result, ()) = tokio::join!(runtime.test_model(model("slow"), false), async {
        tokio::time::timeout(std::time::Duration::from_secs(5), stalled.recv())
            .await
            .unwrap()
            .unwrap();
        runtime.cancel_test();
    });
    let cancelled_id = cancelled_test(result?);
    assert_eq!(runtime.call_page(call_query()).await?.total, 3);
    let target = directory.path().join("calls.json");
    for (metric, status, mut expected) in [
        ("tokens", "all", vec![&paid_id, &unknown_id]),
        ("cache_hit", "all", vec![&paid_id, &unknown_id]),
        ("cost", "all", vec![&paid_id]),
        ("tokens_missing", "all", vec![&cancelled_id]),
        ("cache_hit_missing", "all", vec![&cancelled_id]),
        ("cost_missing", "all", vec![&unknown_id, &cancelled_id]),
        ("cost_missing", "completed", vec![&unknown_id]),
        ("cost", "cancelled", Vec::new()),
    ] {
        let query = || CallQuery {
            metric: Some(metric.into()),
            status: status.into(),
            ..call_query()
        };
        expected.sort_unstable();
        let page = runtime.call_page(query()).await?;
        let mut ids: Vec<_> = page.calls.iter().map(|row| &row.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, expected, "{metric} {status}");
        assert_eq!(page.total, ids.len() as i64);
        let exported = runtime
            .export_calls_to(query(), target.clone(), runtime.start_export()?)
            .await?;
        assert_eq!(exported.total_calls, page.total);
        assert_eq!(exported.exported_calls, page.total);
        assert_eq!(exported.exported_attempts, page.total);
        let content: Value = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        let rows = content["calls"].as_array().unwrap();
        assert_eq!(rows.len(), page.calls.len());
        for (row, call) in rows.iter().zip(&page.calls) {
            assert_eq!(row["call_id"], call.id, "{metric} {status}");
        }
    }
    assert!(completed.is_empty() && stalled.is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn export_calls_cancellation_and_invalid_queries_leave_an_existing_file_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let target = directory.path().join("calls.json");
    let original = b"synthetic existing file";
    std::fs::write(&target, original).unwrap();
    let exporting = runtime.start_export().unwrap();
    assert_eq!(
        runtime.start_export().err().as_deref(),
        Some("an export is already running")
    );
    runtime.cancel_export();
    let result = runtime
        .export_calls_to(call_query(), target.clone(), exporting)
        .await
        .unwrap();
    assert!(result.cancelled);
    assert!(!result.truncated && result.truncation_reasons.is_empty());
    assert_eq!(std::fs::read(&target).unwrap(), original);
    for (mode, search, routes) in [
        ("unknown", "exact", vec![]),
        ("session_id", "  ", vec![]),
        ("session_id", "\u{85}\u{feff}", vec![]),
        ("call_id", "\u{feff}", vec![]),
        ("call_id", "exact", vec!["model_test".into()]),
    ] {
        let invalid = CallQuery {
            search_mode: Some(mode.into()),
            search: search.into(),
            routes,
            ..call_query()
        };
        let result = runtime
            .export_calls_to(invalid, target.clone(), runtime.start_export().unwrap())
            .await;
        assert_eq!(result.err().as_deref(), Some("invalid call search"));
        assert_eq!(std::fs::read(&target).unwrap(), original);
    }
    for metric in [
        "",
        "all",
        "Tokens",
        "token",
        "cache-hit",
        "cost_missing ",
        "unknown",
    ] {
        let invalid = || CallQuery {
            metric: Some(metric.into()),
            ..call_query()
        };
        let read = runtime.call_page(invalid()).await;
        assert_eq!(read.err().as_deref(), Some("invalid call metric"));
        let write = runtime
            .export_calls_to(invalid(), target.clone(), runtime.start_export().unwrap())
            .await;
        assert_eq!(write.err().as_deref(), Some("invalid call metric"));
        assert_eq!(std::fs::read(&target).unwrap(), original);
    }
    for (start_ms, end_ms, model_ids) in [
        (Some(3), Some(2), Vec::new()),
        (Some(1), None, vec!["alpha".into()]),
        (None, Some(2), vec!["alpha".into()]),
        (None, None, Vec::new()),
    ] {
        let mut invalid = call_query();
        invalid.scope = Some(CallScope {
            start_ms,
            end_ms,
            model_ids,
        });
        assert!(
            runtime
                .export_calls_to(invalid, target.clone(), runtime.start_export().unwrap())
                .await
                .is_err()
        );
    }
    assert_eq!(std::fs::read(target).unwrap(), original);
    assert_eq!(temporary_exports(directory.path()), 0);
    assert!(runtime.start_export().is_ok());
    runtime.shutdown().await;
}

#[tokio::test]
async fn export_calls_commit_failure_cleans_the_temporary_file_and_allows_retry() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let target = directory.path().join("occupied");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("untouched"), "synthetic marker").unwrap();
    let result = runtime
        .export_calls_to(
            call_query(),
            target.clone(),
            runtime.start_export().unwrap(),
        )
        .await;
    assert_eq!(result.err().as_deref(), Some("export file unavailable"));
    assert_eq!(
        std::fs::read_to_string(target.join("untouched")).unwrap(),
        "synthetic marker"
    );
    assert_eq!(temporary_exports(directory.path()), 0);
    let retry = runtime
        .export_calls_to(
            call_query(),
            directory.path().join("retry.json"),
            runtime.start_export().unwrap(),
        )
        .await
        .unwrap();
    assert!(!retry.cancelled);
    runtime.shutdown().await;
}

#[tokio::test]
async fn export_calls_cancel_does_not_cancel_a_model_test_and_shutdown_rejects_new_exports() {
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
        let exporting = runtime.start_export().unwrap();
        runtime.cancel_export();
        assert!(
            runtime
                .export_calls_to(
                    call_query(),
                    directory.path().join("cancelled.json"),
                    exporting
                )
                .await
                .unwrap()
                .cancelled
        );
        let active = recorded_calls(&runtime).await.remove(0);
        assert_eq!(active.status, "running");
        runtime.cancel_test();
        active.id
    });
    assert!(cancelled_test(result.unwrap()) == active_id);
    let exporting = runtime.start_export().unwrap();
    runtime.shutdown().await;
    assert!(runtime.start_export().is_err());
    assert!(
        runtime
            .export_calls_to(
                call_query(),
                directory.path().join("shutdown.json"),
                exporting
            )
            .await
            .unwrap()
            .cancelled
    );
    assert!(!directory.path().join("shutdown.json").exists());
}
