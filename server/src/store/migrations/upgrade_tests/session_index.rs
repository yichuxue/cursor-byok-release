use std::path::Path;

use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};

use super::{backups, old_database, table_snapshot};
use crate::store::{CallFilter, CallSearchMode, Store};

async fn historical_sessions(path: &Path) -> SqlitePool {
    let pool = old_database(path, 1020).await;
    sqlx::raw_sql(
        "WITH samples(id, session, stamp) AS (VALUES
            ('cursor-editor-first', ' Thread-A ', 1),
            ('cursor-editor-last', ' Thread-A ', 3),
            ('cursor-editor-other', 'Thread-A', 4),
            ('model-test-hidden', ' Thread-A ', 5)
         ) INSERT INTO llm_calls (
            call_id, run_id, conversation_id, provider_call_index, provider_type, provider_url,
            request_type, request_url, model_id, display_name, status, created_at_ms,
            message_count, tool_count, detailed
         ) SELECT id, id, session, 0, 'plugin', '', 'plugin', '', 'shared', 'shared',
                  'completed', stamp, 1, 0, 0 FROM samples;
         INSERT INTO cursor_run_traces(request_id, route, conversation_id, status, received_at_ms)
         VALUES ('middle', 'cursor_official', ' Thread-A ', 'completed', 2),
                ('other', 'cursor_official', ' thread-a ', 'completed', 6),
                ('unrecorded', 'cursor_official', NULL, 'completed', 7),
                ('ignored', 'local_byok', ' Thread-A ', 'completed', 8);",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

async fn history(pool: &SqlitePool) -> [String; 2] {
    [
        table_snapshot(pool, "llm_calls").await,
        table_snapshot(pool, "cursor_run_traces").await,
    ]
}

async fn assert_original(path: &Path, expected: &[String; 2]) {
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
        .await
        .unwrap();
    let unchanged: bool = sqlx::query_scalar(
        "SELECT (SELECT MAX(version) FROM _sqlx_migrations) = 1020
            AND NOT EXISTS(SELECT 1 FROM sqlite_schema
                WHERE name IN ('llm_calls_session_created', 'cursor_official_session_received'))",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    assert_eq!(&history(&pool).await, expected);
    pool.close().await;
}

async fn assert_indexes(pool: &SqlitePool) {
    let applied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1021 AND success)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(applied);
    for (table, index, timestamp, partial) in [
        (
            "llm_calls",
            "llm_calls_session_created",
            "created_at_ms",
            false,
        ),
        (
            "cursor_run_traces",
            "cursor_official_session_received",
            "received_at_ms",
            true,
        ),
    ] {
        let is_partial: bool =
            sqlx::query_scalar("SELECT partial FROM pragma_index_list(?) WHERE name = ?")
                .bind(table)
                .bind(index)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(is_partial, partial, "{index}");
        let columns: Vec<(String, bool)> = sqlx::query_as(
            "SELECT name, \"desc\" FROM pragma_index_xinfo(?) WHERE \"key\" = 1 ORDER BY seqno",
        )
        .bind(index)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(
            columns,
            [
                ("conversation_id".to_owned(), false),
                (timestamp.to_owned(), true)
            ],
            "{index}"
        );
    }
    let official: Vec<String> = sqlx::query_scalar(
        "SELECT request_id FROM cursor_run_traces INDEXED BY cursor_official_session_received
         WHERE route = 'cursor_official' AND conversation_id = ? ORDER BY received_at_ms DESC",
    )
    .bind(" Thread-A ")
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(official, ["middle"]);
}

#[tokio::test]
async fn upgrade_preserves_session_ids_and_merged_page_order_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.db");
    let original = historical_sessions(&path).await;
    let before = history(&original).await;
    original.close().await;
    let database = format!("sqlite://{}", path.display());
    for _restart in 0..2 {
        let store = Store::connect(&database).await.unwrap();
        assert_indexes(store.pool()).await;
        assert_eq!(history(store.pool()).await, before);
        let filter = CallFilter {
            search_mode: CallSearchMode::SessionId,
            search: " Thread-A ",
            ..Default::default()
        };
        for (number, id) in [
            (1, "cursor-editor-last"),
            (2, "cursor:middle"),
            (3, "cursor-editor-first"),
        ] {
            let page = store.call_page(number, 1, filter.clone()).await.unwrap();
            assert_eq!((page.page, page.total, page.calls.len()), (number, 3, 1));
            assert_eq!(page.calls[0].call_id, id);
            assert_eq!(page.calls[0].conversation_id, filter.search);
        }
        store.close().await;
    }
    let saved = backups(&path);
    assert_eq!(saved.len(), 1);
    assert_original(&saved[0], &before).await;
}

#[tokio::test]
async fn changing_either_session_history_rolls_back_both_indexes() {
    for (table, update) in [
        (
            "llm_calls",
            "UPDATE llm_calls SET conversation_id = trim(conversation_id) WHERE call_id = 'cursor-editor-first'",
        ),
        (
            "cursor_run_traces",
            "UPDATE cursor_run_traces SET conversation_id = request_id WHERE conversation_id IS NULL",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rollback.db");
        let original = historical_sessions(&path).await;
        let before = history(&original).await;
        sqlx::query(&format!(
            "CREATE TRIGGER change_history AFTER INSERT ON _sqlx_migrations
             WHEN NEW.version = 1021 BEGIN {update}; END"
        ))
        .execute(&original)
        .await
        .unwrap();
        original.close().await;
        let error = Store::connect(&format!("sqlite://{}", path.display()))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("rolled back") && error.contains(table), "{error}");
        let saved = backups(&path);
        assert_eq!(saved.len(), 1);
        assert_original(&path, &before).await;
        assert_original(&saved[0], &before).await;
    }
}
