use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection, SqlitePool};

use super::upgrade_tests::{backups, old_database};
use crate::store::{BlobId, Store};

const HISTORY: [&[u8]; 4] = [b"trace\0\xff", b"shared", b"child", b"unreferenced"];

async fn historical_blobs(path: &Path) -> SqlitePool {
    let pool = old_database(path, 1018).await;
    for (index, data) in HISTORY.iter().enumerate() {
        sqlx::query("INSERT INTO blobs(blob_id, data, created_at_ms) VALUES (?, ?, ?)")
            .bind(BlobId::digest(data).as_bytes().as_slice())
            .bind(*data)
            .bind(index as i64)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::raw_sql(
        "INSERT INTO cursor_run_traces(request_id, route, status, received_at_ms)
             VALUES ('trace', 'cursor_official', 'completed', 1);
         INSERT INTO cursor_run_trace_artifacts(request_id, seq, artifact_type, source, blob_id, created_at_ms)
             SELECT 'trace', created_at_ms, 'response', 'cursor_official', blob_id, created_at_ms
             FROM blobs WHERE created_at_ms IN (0, 1);
         INSERT INTO blob_edges(parent_blob_id, child_blob_id, field_name)
             SELECT parent.blob_id, child.blob_id, 'document' FROM blobs AS parent, blobs AS child
             WHERE parent.created_at_ms = 1 AND child.created_at_ms = 2;",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

#[tokio::test]
async fn upgrade_protects_every_historical_blob_including_trace_attachments() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.db");
    historical_blobs(&path).await.close().await;
    let url = format!("sqlite://{}", path.display());
    for _restart in 0..2 {
        let store = Store::connect(&url).await.unwrap();
        let retained: Vec<i64> = sqlx::query_scalar(
            "SELECT created_at_ms FROM blobs WHERE trace_only = 0 ORDER BY created_at_ms",
        )
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert_eq!(retained, [0, 1, 2, 3]);
        for data in HISTORY {
            let bytes = store.get_blob(&BlobId::digest(data)).await.unwrap();
            assert_eq!(bytes.as_deref(), Some(data));
        }
        let artifacts = store.cursor_trace_artifacts("trace").await.unwrap();
        assert_eq!(artifacts.len(), 2);
        assert_eq!(artifacts[0].data, HISTORY[0]);
        assert_eq!(artifacts[1].data, HISTORY[1]);
        let graph = store
            .blob_closure(&[BlobId::digest(HISTORY[1])])
            .await
            .unwrap();
        assert_eq!(graph.len(), 2);
        assert!(graph.contains(&BlobId::digest(HISTORY[2])));
        assert_eq!(backups(&path).len(), 1);
        store.close().await;
    }
}

#[tokio::test]
async fn incorrectly_claiming_an_existing_attachment_rolls_back_the_upgrade() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollback.db");
    let original = historical_blobs(&path).await;
    sqlx::query(
        "CREATE TRIGGER corrupt_ownership AFTER INSERT ON _sqlx_migrations
         WHEN NEW.version = 1019 BEGIN UPDATE blobs SET trace_only = 1 WHERE created_at_ms = 0; END",
    )
    .execute(&original)
    .await
    .unwrap();
    original.close().await;
    let error = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("rolled back") && error.contains("blobs"),
        "{error}"
    );
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    for file in [&path, &saved[0]] {
        let mut connection = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(file)
                .read_only(true)
                .immutable(file != &path),
        )
        .await
        .unwrap();
        let unchanged: bool = sqlx::query_scalar(
            "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1018
             AND NOT EXISTS(SELECT 1 FROM pragma_table_info('blobs') WHERE name = 'trace_only')
             AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'cursor_trace_artifacts_blob')
             AND (SELECT COUNT(*) FROM blobs) = 4
             AND (SELECT COUNT(*) FROM blob_edges) = 1
             AND (SELECT COUNT(*) FROM cursor_run_trace_artifacts) = 2
             AND EXISTS(SELECT 1 FROM blobs WHERE created_at_ms = 0 AND data = ?)",
        )
        .bind(HISTORY[0])
        .fetch_one(&mut connection)
        .await
        .unwrap();
        assert!(unchanged);
        super::verify::integrity(&mut connection).await.unwrap();
        connection.close().await.unwrap();
    }
}

#[tokio::test]
async fn new_blobs_require_explicit_trace_ownership_and_reject_invalid_flags() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fresh.db");
    let store = Store::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_index_info('cursor_trace_artifacts_blob') ORDER BY seqno",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(columns, ["blob_id", "request_id"]);
    let default: i64 = sqlx::query_scalar(
        "INSERT INTO blobs(blob_id, data, created_at_ms) VALUES (zeroblob(32), x'ff', 1)
         RETURNING trace_only",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(default, 0);
    for invalid in [None, Some(-1_i64), Some(2)] {
        assert!(sqlx::query("UPDATE blobs SET trace_only = ?")
            .bind(invalid)
            .execute(store.pool())
            .await
            .is_err());
    }
    let marked: i64 = sqlx::query_scalar("UPDATE blobs SET trace_only = 1 RETURNING trace_only")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(marked, 1);
    store.close().await;
}
