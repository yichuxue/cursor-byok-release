use std::{sync::Arc, time::Duration};

use cursor_server::store::StatisticsStorageScope;
use nsh_core::prelude::Instance;

use super::{
    call_query,
    calls::{cancelled_test, completed_test},
    desktop, draft, provider, recorded_calls, unopened_fixture,
};
use crate::{Gateway, StoragePreview, StoragePreviewQuery, runtime::Runtime};

fn query(scope: &str, before_ms: Option<i64>) -> StoragePreviewQuery {
    StoragePreviewQuery {
        scope: scope.into(),
        before_ms,
    }
}

async fn preview(runtime: &Runtime, input: StoragePreviewQuery) -> StoragePreview {
    runtime
        .preview_storage(input, runtime.start_storage_preview().unwrap())
        .await
        .unwrap()
        .unwrap()
}

async fn recorded_cutoff(runtime: &Arc<Runtime>) -> i64 {
    let (url, mut requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["local-chat".into()])
        .await
        .unwrap();
    let model = runtime.snapshot().await.unwrap().models.remove(0);
    let call_id = completed_test(runtime.test_model(&model, false).await.unwrap());
    assert_eq!(requests.try_recv(), Ok(()));
    let call = recorded_calls(runtime).await.remove(0);
    assert!(call.id == call_id);
    let before = call.created_ms + 1;
    tokio::time::sleep(Duration::from_millis(20)).await;
    before
}

async fn confirmation(runtime: &Runtime, before: i64) -> String {
    preview(runtime, query("all", Some(before)))
        .await
        .cleanup_id
        .unwrap()
}

#[tokio::test]
async fn storage_preview_never_initializes_an_unopened_gateway() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = unopened_fixture(&directory);
    assert_eq!(
        runtime.start_storage_preview().err().as_deref(),
        Some("storage preview unavailable")
    );
    assert_eq!(
        runtime.clear_statistics("fixture".into()).await,
        Err("storage cleanup unavailable".into())
    );
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    runtime.shutdown().await;
}

#[tokio::test]
async fn storage_preview_invalidates_previous_confirmation_before_dispatch_or_cancellation() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let before = recorded_cutoff(&runtime).await;
    let gateway = Instance::new(Gateway {
        runtime: runtime.clone(),
    });

    let previous = confirmation(&runtime, before).await;
    let pending = Gateway::storage_preview(gateway.clone(), query("details", None)).unwrap();
    assert_eq!(runtime.clear_statistics(previous).await, Ok(false));
    drop(pending);

    let previous = confirmation(&runtime, before).await;
    drop(Gateway::storage_preview(gateway.clone(), query("all", Some(before))).unwrap());
    assert_eq!(runtime.clear_statistics(previous).await, Ok(false));

    let previous = confirmation(&runtime, before).await;
    let reading = runtime.start_storage_preview().unwrap();
    let cancelled = gateway.with(Gateway::cancel_storage_preview);
    assert!(reading.active.cancellation.is_cancelled());
    assert_eq!(runtime.clear_statistics(previous).await, Ok(false));
    assert!(
        runtime
            .preview_storage(query("all", Some(before)), reading)
            .await
            .unwrap()
            .is_none()
    );
    drop(cancelled);
    assert_eq!(recorded_calls(&runtime).await.len(), 1);
    runtime.shutdown().await;
}

#[tokio::test]
async fn storage_preview_rejects_invalid_input_without_leaving_previous_confirmation_active() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let before = recorded_cutoff(&runtime).await;
    for (input, expected) in [
        (query("unknown", None), "invalid storage preview scope"),
        (query("all", Some(-1)), "invalid storage preview time"),
        (
            query("all", Some(8_640_000_000_000_001)),
            "invalid storage preview time",
        ),
    ] {
        let previous = confirmation(&runtime, before).await;
        let error = runtime
            .preview_storage(input, runtime.start_storage_preview().unwrap())
            .await
            .err();
        assert_eq!(error.as_deref(), Some(expected));
        assert_eq!(runtime.clear_statistics(previous).await, Ok(false));
    }
    assert_eq!(recorded_calls(&runtime).await.len(), 1);
    runtime.shutdown().await;
}

#[tokio::test]
async fn storage_preview_cannot_restore_confirmation_after_rejection_or_supersede_newer_results() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let before = recorded_cutoff(&runtime).await;
    let previous = confirmation(&runtime, before).await;
    let reading = runtime.start_storage_preview().unwrap();
    assert_eq!(
        runtime.start_storage_preview().err().as_deref(),
        Some("storage preview already running")
    );
    let current = runtime
        .preview_storage(query("all", Some(before)), reading)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.affected.calls, 1);
    assert!(current.cleanup_id.is_some());
    assert_eq!(runtime.clear_statistics(previous).await, Ok(false));

    let delayed = runtime.start_storage_preview().unwrap();
    let latest = runtime
        .gateway()
        .await
        .unwrap()
        .control()
        .begin_statistics_cleanup_preview()
        .confirmation(StatisticsStorageScope::All, Some(before))
        .await
        .unwrap()
        .1
        .unwrap();
    let stale = runtime
        .preview_storage(query("all", Some(before)), delayed)
        .await
        .unwrap()
        .unwrap();
    assert!(stale.cleanup_id.is_none());
    assert_eq!(runtime.clear_statistics(latest).await, Ok(true));
    assert!(recorded_calls(&runtime).await.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn storage_preview_returns_zero_counts_without_writing_or_starting_model_calls() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    for scope in ["details", "all"] {
        let empty = preview(&runtime, query(scope, Some(1))).await;
        assert!(empty.cleanup_id.is_none());
        let preview = preview(&runtime, query(scope, None)).await;
        assert_eq!(preview.scope, scope);
        assert!(preview.preview_only);
        assert!(preview.before_ms.is_none());
        assert!(preview.cleanup_id.is_none());
        assert_eq!((preview.matched_calls, preview.matched_traces), (0, 0));
        assert_eq!(
            (
                preview.active_calls,
                preview.active_attempts,
                preview.active_traces
            ),
            (0, 0, 0)
        );
        assert_eq!(
            (preview.logical_content_bytes, preview.retained_shared_blobs),
            (0, 0)
        );
        assert_eq!(
            (
                preview.affected.calls,
                preview.affected.attempts,
                preview.affected.traces
            ),
            (0, 0, 0)
        );
    }
    assert!(
        runtime
            .call_page(call_query())
            .await
            .unwrap()
            .calls
            .is_empty()
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn storage_preview_uses_strict_parent_time_and_preserves_calls_attempts_and_models() {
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
    let call = recorded_calls(&runtime).await.remove(0);
    assert!(call.id == call_id);
    let boundary = preview(&runtime, query("all", Some(call.created_ms))).await;
    assert_eq!(boundary.matched_calls, 0);
    assert!(boundary.cleanup_id.is_none());
    let included = preview(&runtime, query("all", Some(call.created_ms + 1))).await;
    assert_eq!(included.before_ms, Some(call.created_ms + 1));
    assert_eq!(
        (
            included.matched_calls,
            included.affected.calls,
            included.affected.attempts
        ),
        (1, 1, 1)
    );
    let details = preview(&runtime, query("details", None)).await;
    assert_eq!(details.matched_calls, 1);
    assert!(details.cleanup_id.is_none());
    assert_eq!((details.affected.calls, details.affected.attempts), (0, 0));
    assert_eq!(recorded_calls(&runtime).await[0].id, call.id);
    assert_eq!(runtime.call_attempts(call.id).await.unwrap().len(), 1);
    assert_eq!(runtime.snapshot().await.unwrap().models[0].id, model.id);
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn storage_cleanup_uses_the_previewed_cutoff_once_and_preserves_newer_calls() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let (url, mut requests) = provider(false).await;
    runtime
        .save_channel(draft(&url, "Local"), vec!["local-chat".into()])
        .await
        .unwrap();
    let model = runtime.snapshot().await.unwrap().models.remove(0);
    let older_id = completed_test(runtime.test_model(&model, false).await.unwrap());
    assert_eq!(requests.try_recv(), Ok(()));
    let older = recorded_calls(&runtime).await.remove(0);
    assert!(older.id == older_id);
    let before = older.created_ms + 1;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let newer_id = completed_test(runtime.test_model(&model, false).await.unwrap());
    assert_eq!(requests.try_recv(), Ok(()));

    let entire = preview(&runtime, query("all", None)).await;
    assert_eq!(entire.affected.calls, 2);
    assert!(entire.cleanup_id.is_none());
    assert_eq!(runtime.clear_statistics("invalid".into()).await, Ok(false));
    let preview = preview(&runtime, query("all", Some(before))).await;
    assert!(preview.preview_only);
    assert_eq!(preview.before_ms, Some(before));
    assert_eq!((preview.affected.calls, preview.affected.attempts), (1, 1));
    assert_eq!(recorded_calls(&runtime).await.len(), 2);
    let id = preview.cleanup_id.unwrap();
    assert!(!id.is_empty());
    assert_eq!(runtime.clear_statistics(id.clone()).await, Ok(true));
    assert_eq!(runtime.clear_statistics(id).await, Ok(false));

    let calls = recorded_calls(&runtime).await;
    assert_eq!(calls.len(), 1);
    assert!(calls[0].id == newer_id);
    assert_ne!(calls[0].id, older.id);
    assert!(calls[0].created_ms >= before);
    assert!(runtime.call_attempts(older.id).await.unwrap().is_empty());
    let retained = runtime.call_attempts(calls[0].id.clone()).await.unwrap();
    assert_eq!(retained.len(), 1);
    let snapshot = runtime.snapshot().await.unwrap();
    assert_eq!(snapshot.call_count, 1);
    assert_eq!(snapshot.models[0].id, model.id);
    assert!(requests.is_empty());
    runtime.shutdown().await;
}

#[tokio::test]
async fn storage_preview_cancellation_is_independent_and_shutdown_rejects_new_work() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = desktop(&directory).await;
    let exporting = runtime.start_export().unwrap();
    let reporting = runtime.start_diagnostics().unwrap();
    let reading = runtime.start_storage_preview().unwrap();
    assert!(runtime.start_storage_preview().is_err());
    runtime.cancel_storage_preview();
    assert!(!exporting.cancellation.is_cancelled());
    assert!(!reporting.cancellation.is_cancelled());
    assert!(
        runtime
            .preview_storage(query("details", None), reading)
            .await
            .unwrap()
            .is_none()
    );
    let reading = runtime.start_storage_preview().unwrap();
    runtime.cancel_export();
    runtime.cancel_diagnostics();
    assert!(!reading.active.cancellation.is_cancelled());
    runtime.shutdown().await;
    assert!(runtime.start_storage_preview().is_err());
    assert_eq!(
        runtime.clear_statistics("fixture".into()).await,
        Err("gateway closed".into())
    );
    assert!(
        runtime
            .preview_storage(query("all", None), reading)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn storage_preview_counts_inflight_calls_and_cancellation_preserves_the_model_request() {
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
        let call = recorded_calls(&runtime).await.remove(0);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let preview = preview(&runtime, query("all", Some(call.created_ms + 1))).await;
        assert_eq!(
            (
                preview.matched_calls,
                preview.active_calls,
                preview.active_attempts
            ),
            (1, 1, 1)
        );
        assert_eq!(preview.affected.attempts, 1);
        assert!(preview.cleanup_id.is_none());
        let reading = runtime.start_storage_preview().unwrap();
        runtime.cancel_storage_preview();
        assert!(
            runtime
                .preview_storage(query("all", None), reading)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(recorded_calls(&runtime).await[0].status, "running");
        runtime.cancel_test();
        call.id
    });
    assert!(cancelled_test(result.unwrap()) == active_id);
    assert_eq!(recorded_calls(&runtime).await[0].status, "cancelled");
    assert!(requests.is_empty());
    runtime.shutdown().await;
}
