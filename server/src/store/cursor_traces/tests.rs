use std::sync::Arc;

use tokio::{sync::Barrier, task::JoinSet};

use super::*;
use crate::store::BlobEdge;

async fn database() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("traces.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    store.set_detailed_logging(true).await.unwrap();
    assert!(store
        .start_cursor_trace_if_detailed("trace", None, "local_byok", None)
        .await
        .unwrap());
    (directory, store)
}

async fn assert_no_artifacts_or_blobs(store: &Store) {
    assert!(store
        .cursor_trace_artifacts("trace")
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM blobs")
            .fetch_one(store.pool())
            .await
            .unwrap(),
        0
    );
    assert!(sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(store.pool())
        .await
        .unwrap()
        .is_empty());
}

async fn trace_only(store: &Store, id: &BlobId) -> bool {
    sqlx::query_scalar("SELECT trace_only FROM blobs WHERE blob_id = ?")
        .bind(id.as_bytes().as_slice())
        .fetch_one(store.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn trace_payloads_are_visible_to_the_trace_but_never_a_conversation_cache_hit() {
    let (_directory, store) = database().await;
    let metadata = serde_json::json!({});
    assert!(store
        .append_cursor_trace_request(
            "trace",
            "bidi_request",
            "cursor_client",
            b"request",
            &metadata,
        )
        .await
        .unwrap());
    assert!(store
        .append_cursor_trace_artifact(
            "trace",
            "history_projection",
            "byok_server",
            b"projection",
            &metadata,
        )
        .await
        .unwrap());
    assert!(store
        .add_cursor_trace_response_chunk("trace", "cursor_official", b"response")
        .await
        .unwrap());
    let artifacts = store.cursor_trace_artifacts("trace").await.unwrap();
    assert_eq!(artifacts.len(), 3);
    let payloads = [b"request".as_slice(), b"projection", b"response"];
    for (artifact, data) in artifacts.iter().zip(payloads) {
        let id = BlobId::digest(data);
        assert_eq!(artifact.data, data);
        assert!(store.get_blob(&id).await.unwrap().is_none());
        assert!(trace_only(&store, &id).await);
    }
    store.close().await;
}

#[tokio::test]
async fn ordinary_blob_ownership_survives_both_write_orders_and_cleanup_after_restart() {
    let (directory, store) = database().await;
    let metadata = serde_json::json!({});
    let image = store.put_blob(b"tool-image", &[]).await.unwrap();
    assert!(store
        .link_cursor_trace_artifact("trace", "blob_get", "byok_server", &image, &metadata)
        .await
        .unwrap());
    for data in [b"checkpoint-root".as_slice(), b"tool-image"] {
        assert!(store
            .add_cursor_trace_response_chunk("trace", "byok_server", data)
            .await
            .unwrap());
    }
    let root = BlobId::digest(b"checkpoint-root");
    assert!(trace_only(&store, &root).await);
    assert_eq!(store.put_blob(b"checkpoint-root", &[]).await.unwrap(), root);
    assert!(store
        .add_cursor_trace_response_chunk("trace", "byok_server", b"checkpoint-root")
        .await
        .unwrap());
    assert!(store
        .finish_cursor_trace_recording("trace", None, None)
        .await
        .unwrap());
    assert!(!trace_only(&store, &image).await);
    assert!(!trace_only(&store, &root).await);
    assert_eq!(
        store.cursor_trace_artifacts("trace").await.unwrap().len(),
        4
    );
    store.close().await;

    let path = directory.path().join("traces.db");
    let reopened = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    reopened.clear_all_statistics_storage().await.unwrap();
    assert_eq!(
        reopened.get_blob(&root).await.unwrap().unwrap(),
        b"checkpoint-root"
    );
    assert_eq!(
        reopened.get_blob(&image).await.unwrap().unwrap(),
        b"tool-image"
    );
    reopened.close().await;
}

#[tokio::test]
async fn checkpoint_edges_protect_both_endpoints_only_on_successful_commit() {
    let (_directory, store) = database().await;
    for data in [b"parent".as_slice(), b"child"] {
        assert!(store
            .add_cursor_trace_response_chunk("trace", "byok_server", data)
            .await
            .unwrap());
    }
    let parent = BlobId::digest(b"parent");
    let child = BlobId::digest(b"child");
    let edges = [
        BlobEdge {
            child: child.clone(),
            field_name: "turns[0]".into(),
        },
        BlobEdge {
            child: BlobId::digest(b"missing"),
            field_name: "turns[1]".into(),
        },
    ];
    assert!(store.put_blob(b"parent", &edges).await.is_err());
    for id in [&parent, &child] {
        assert!(trace_only(&store, id).await);
        assert!(store.get_blob(id).await.unwrap().is_none());
    }
    assert_eq!(
        store.put_blob(b"parent", &edges[..1]).await.unwrap(),
        parent
    );
    for id in [&parent, &child] {
        assert!(!trace_only(&store, id).await);
    }
    assert!(store
        .finish_cursor_trace_recording("trace", None, None)
        .await
        .unwrap());
    store.clear_statistics_storage().await.unwrap();
    assert_eq!(store.get_blob(&parent).await.unwrap().unwrap(), b"parent");
    assert_eq!(store.get_blob(&child).await.unwrap().unwrap(), b"child");
    assert_eq!(store.blob_closure(&[parent]).await.unwrap().len(), 2);
    store.close().await;
}

#[tokio::test]
async fn writes_after_all_cleanup_report_missing_trace_without_orphan_blobs() {
    let (_directory, store) = database().await;
    store.clear_all_statistics_storage().await.unwrap();

    assert!(!store
        .append_cursor_trace_request(
            "trace",
            "bidi_request",
            "cursor_client",
            b"late request",
            &serde_json::json!({}),
        )
        .await
        .unwrap());
    assert!(!store
        .append_cursor_trace_artifact(
            "trace",
            "late-artifact",
            "byok_server",
            b"late artifact",
            &serde_json::json!({}),
        )
        .await
        .unwrap());
    assert!(!store
        .link_cursor_trace_artifact(
            "trace",
            "late-blob",
            "byok_server",
            &BlobId::digest(b"missing blob"),
            &serde_json::json!({}),
        )
        .await
        .unwrap());
    assert!(!store
        .add_cursor_trace_response_chunks(
            "trace",
            &[
                BufferedCursorTraceChunk::new("byok_server", b"late chunk one"),
                BufferedCursorTraceChunk::new("byok_server", b"late chunk two"),
            ],
        )
        .await
        .unwrap());
    assert!(!store
        .add_cursor_trace_response_chunks("trace", &[])
        .await
        .unwrap());
    assert!(!store
        .start_cursor_trace_response("trace", 200)
        .await
        .unwrap());
    assert!(!store.finish_cursor_trace("trace", None).await.unwrap());
    assert!(!store.cursor_trace_exists("trace").await.unwrap());
    assert_no_artifacts_or_blobs(&store).await;
    store.close().await;
}

#[tokio::test]
async fn missing_blob_for_existing_trace_remains_a_database_error() {
    let (_directory, store) = database().await;

    assert!(store
        .link_cursor_trace_artifact(
            "trace",
            "invalid-blob",
            "byok_server",
            &BlobId::digest(b"missing blob"),
            &serde_json::json!({}),
        )
        .await
        .is_err());
    assert!(store.cursor_trace_exists("trace").await.unwrap());
    assert_no_artifacts_or_blobs(&store).await;
    store.close().await;
}

#[tokio::test]
async fn concurrent_cleanup_and_artifact_writes_never_recreate_the_trace() {
    let (_directory, store) = database().await;
    let barrier = Arc::new(Barrier::new(17));
    let mut writers = JoinSet::new();
    for index in 0..16 {
        let store = store.clone();
        let barrier = barrier.clone();
        writers.spawn(async move {
            barrier.wait().await;
            store
                .append_cursor_trace_artifact(
                    "trace",
                    "concurrent-artifact",
                    "byok_server",
                    format!("artifact-{index}").as_bytes(),
                    &serde_json::json!({}),
                )
                .await
                .unwrap()
        });
    }
    let cleanup = tokio::spawn({
        let store = store.clone();
        async move {
            barrier.wait().await;
            store.clear_all_statistics_storage().await.unwrap()
        }
    });
    while let Some(result) = writers.join_next().await {
        result.unwrap();
    }
    assert_eq!(cleanup.await.unwrap().trace_count, 0);
    assert!(!store.cursor_trace_exists("trace").await.unwrap());
    assert_no_artifacts_or_blobs(&store).await;
    store.close().await;
}

#[tokio::test]
async fn trace_completeness_preserves_the_first_loss_and_the_actual_model_result() {
    let (_directory, store) = database().await;
    let trace = store.cursor_trace("trace").await.unwrap().unwrap();
    assert_eq!(trace.detail_status, "recording");
    assert_eq!(trace.detail_error, None);
    assert!(store
        .mark_cursor_trace_details_incomplete("trace", "queue_capacity")
        .await
        .unwrap());
    assert!(store
        .mark_cursor_trace_details_incomplete("trace", "write_timeout")
        .await
        .unwrap());
    assert!(store
        .finish_cursor_trace_recording("trace", Some("model refused the request"), None)
        .await
        .unwrap());
    let trace = store.cursor_trace("trace").await.unwrap().unwrap();
    assert_eq!(trace.detail_status, "incomplete");
    assert_eq!(trace.detail_error.as_deref(), Some("queue_capacity"));
    assert_eq!(trace.status, "error");
    assert_eq!(
        trace.error_message.as_deref(),
        Some("model refused the request")
    );
    store.close().await;
}

#[tokio::test]
async fn trace_finalization_is_atomic_and_loss_reasons_are_constrained() {
    let (_directory, store) = database().await;
    assert!(store
        .finish_cursor_trace_recording("trace", None, Some("untrusted-detail-error"))
        .await
        .is_err());
    let trace = store.cursor_trace("trace").await.unwrap().unwrap();
    assert_eq!(trace.status, "running");
    assert_eq!(trace.detail_status, "recording");
    assert_eq!(trace.finished_at_ms, None);
    assert!(sqlx::query(
        "UPDATE cursor_run_traces SET detail_status = 'unsupported' WHERE request_id = 'trace'"
    )
    .execute(store.pool())
    .await
    .is_err());
    assert!(store
        .finish_cursor_trace_recording("trace", None, Some("trace_buffer_limit"))
        .await
        .unwrap());
    let trace = store.cursor_trace("trace").await.unwrap().unwrap();
    assert_eq!(trace.status, "completed");
    assert_eq!(trace.detail_status, "incomplete");
    assert_eq!(trace.detail_error.as_deref(), Some("trace_buffer_limit"));
    store.close().await;
}

#[tokio::test]
async fn unknown_historical_details_are_never_promoted_to_complete() {
    let (_directory, store) = database().await;
    sqlx::query(
        "UPDATE cursor_run_traces SET detail_status = 'unknown' WHERE request_id = 'trace'",
    )
    .execute(store.pool())
    .await
    .unwrap();
    assert!(store
        .finish_cursor_trace_recording("trace", None, None)
        .await
        .unwrap());
    let trace = store.cursor_trace("trace").await.unwrap().unwrap();
    assert_eq!(trace.detail_status, "unknown");
    assert_eq!(trace.detail_error, None);
    assert_eq!(trace.status, "completed");
    store.clear_all_statistics_storage().await.unwrap();
    assert!(!store
        .mark_cursor_trace_details_incomplete("trace", "queue_capacity")
        .await
        .unwrap());
    assert!(!store
        .finish_cursor_trace_recording("trace", None, None)
        .await
        .unwrap());
    assert!(!store.cursor_trace_exists("trace").await.unwrap());
    store.close().await;
}

#[tokio::test]
async fn recorded_request_identity_checks_payload_and_metadata() {
    let (_directory, store) = database().await;
    let metadata =
        serde_json::json!({"append_seqno": 0, "accepted": true, "route_outcome": "local"});
    assert_eq!(
        store
            .cursor_trace_request_matches("trace", 0, b"request", &metadata)
            .await
            .unwrap(),
        None
    );
    store
        .append_cursor_trace_request(
            "trace",
            "bidi_request",
            "cursor_client",
            b"request",
            &metadata,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .cursor_trace_request_matches("trace", 0, b"request", &metadata)
            .await
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        store
            .cursor_trace_request_matches("trace", 0, b"changed", &metadata)
            .await
            .unwrap(),
        Some(false)
    );
    let changed = serde_json::json!({"append_seqno": 0, "accepted": true, "route_outcome": "local", "other": true});
    assert_eq!(
        store
            .cursor_trace_request_matches("trace", 0, b"request", &changed)
            .await
            .unwrap(),
        Some(false)
    );
    store.close().await;
}
