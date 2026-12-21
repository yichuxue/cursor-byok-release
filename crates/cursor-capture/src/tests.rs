//! Behavioral coverage for capture decoding, persistence, and the debug API.

use std::convert::Infallible;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use flate2::Compression;
use flate2::write::GzEncoder;
use http_body_util::BodyExt;
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

use crate::Server;
use crate::config::{Config, validate_loopback_address};
use crate::decode::{
    ConnectFrameDecoder, decode_captured_content, decode_unary_request, snake_case,
    streaming_request_message_type, streaming_response_message_type,
};
use crate::store::ExchangeStore;
use crate::types::{Exchange, ExchangeRoute, ExchangeState, ExchangeSummary, Payload};

#[test]
fn loopback_address_is_required() {
    assert!(validate_loopback_address("127.0.0.1:9090").is_ok());
    assert!(validate_loopback_address("localhost:9090").is_ok());
    assert!(validate_loopback_address("0.0.0.0:9090").is_err());
    assert!(validate_loopback_address("192.168.1.8:9090").is_err());
}

#[test]
fn snake_case_matches_upstream() {
    assert_eq!(
        snake_case("AvailableModelsRequest"),
        "available_models_request"
    );
    assert_eq!(snake_case("BidiAppend"), "bidi_append");
}

#[test]
fn run_inference_sse_uses_reflected_stream_types() {
    assert_eq!(
        streaming_request_message_type("/aiserver.v1.InferenceService/RunInferenceSSE").as_deref(),
        Some("aiserver.v1.BidiRequestId")
    );
    assert_eq!(
        streaming_response_message_type("/aiserver.v1.InferenceService/RunInferenceSSE").as_deref(),
        Some("aiserver.v1.RunInferenceServerMessage")
    );
}

#[test]
fn connect_frames_decode_across_chunk_boundaries() {
    let json = br#"{"a":1}"#;
    let mut payload = vec![
        0x00,
        0x00,
        0x00,
        0x00,
        u8::try_from(json.len()).expect("short json"),
    ];
    payload.extend_from_slice(json);
    payload.extend_from_slice(&[0x02, 0x00, 0x00, 0x00, 0x02, b'{', b'}']);
    let frames = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let collected = std::sync::Arc::clone(&frames);
    let mut decoder = ConnectFrameDecoder::new("unknown.Message", "", 8, move |frame| {
        collected.lock().unwrap().push(frame);
    });
    decoder.write(&payload[..3]);
    decoder.write(&payload[3..8]);
    decoder.write(&payload[8..]);
    decoder.close();
    let frames = frames.lock().unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].length, 7);
    assert!(
        frames[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("未知的 protobuf"))
    );
    assert!(frames[1].end_stream);
    assert_eq!(frames[1].kind, "end_stream");
    assert!(frames[1].json.contains('{'));
}

#[test]
fn gzip_json_content_is_pretty_printed() {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(br#"{"ok":true}"#).unwrap();
    let compressed = encoder.finish().unwrap();
    let decoded = decode_captured_content(&compressed, "application/json", "gzip");
    assert!(decoded.error.is_none());
    assert_eq!(decoded.language, "json");
    assert!(decoded.text.contains("\"ok\": true"));
}

#[test]
fn bidi_append_hex_client_message_extracts_conversation_id() {
    let client = encode_run_inference_run_request("conv-1");
    let client_hex = hex::encode(&client);
    let request = encode_bidi_append(&client_hex, b"");
    let decoded = decode_unary_request("/aiserver.v1.BidiService/BidiAppend", &request);
    assert_eq!(decoded.kind, "run_request");
    assert_eq!(decoded.request_id, "req-9");
    assert_eq!(decoded.conversation_id, "conv-1");
    assert!(decoded.json.contains("run_inference_client_message"));
}

/// The frame Cursor actually appends over the local loop is a
/// `RunInferenceClientMessage`, not an `AgentClientMessage`. This is the exact
/// `data_binary` from a captured `finish_run` frame (`22 02 10 01`); decoding it
/// as the wrong message type raises "invalid wire type: Varint".
#[test]
fn bidi_append_binary_finish_run_decodes_as_run_inference_client_message() {
    let request = encode_bidi_append("", &[0x22, 0x02, 0x10, 0x01]);
    let decoded = decode_unary_request("/aiserver.v1.BidiService/BidiAppend", &request);
    assert!(
        decoded.error.is_none(),
        "unexpected error: {:?}",
        decoded.error
    );
    assert_eq!(decoded.kind, "finish_run");
    assert!(decoded.json.contains("finish_run"));
    assert!(decoded.json.contains("turn_completed"));
}

fn encode_run_inference_run_request(conversation_id: &str) -> Vec<u8> {
    // RunInferenceClientMessage.run_request { RunInferenceRunRequest.conversation_id }
    let mut run_request = Vec::new();
    run_request.push(0x0a);
    run_request.extend(encode_len(conversation_id.len()));
    run_request.extend(conversation_id.as_bytes());
    let mut message = Vec::new();
    message.push(0x0a);
    message.extend(encode_len(run_request.len()));
    message.extend(run_request);
    message
}

fn encode_bidi_append(data: &str, data_binary: &[u8]) -> Vec<u8> {
    let mut payload = Vec::new();
    if !data.is_empty() {
        payload.push(0x0a);
        payload.extend(encode_len(data.len()));
        payload.extend(data.as_bytes());
    }
    let mut request_id = Vec::new();
    request_id.push(0x0a);
    request_id.extend(encode_len("req-9".len()));
    request_id.extend(b"req-9");
    payload.push(0x12);
    payload.extend(encode_len(request_id.len()));
    payload.extend(request_id);
    if !data_binary.is_empty() {
        payload.push(0x22);
        payload.extend(encode_len(data_binary.len()));
        payload.extend(data_binary);
    }
    payload
}

fn encode_len(len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut value = u64::try_from(len).expect("protobuf lengths fit in u64");
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).expect("low 7 bits") | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("final byte is below 0x80"));
    out
}

fn sample_exchange(id: &str, conversation_id: &str, request_id: &str) -> Exchange {
    Exchange {
        summary: ExchangeSummary {
            id: id.into(),
            started_at: Utc::now(),
            method: "POST".into(),
            url: "https://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE".into(),
            host: "api2.cursor.sh".into(),
            path: "/aiserver.v1.InferenceService/RunInferenceSSE".into(),
            status: Some(200),
            state: ExchangeState::Completed,
            route: ExchangeRoute::Local,
            duration_ms: 12,
            request_bytes: 4,
            response_bytes: 8,
            request_id: request_id.into(),
            conversation_id: conversation_id.into(),
            request_kind: "run_request".into(),
            response_kind: "invocation_response".into(),
            frame_count: 1,
            error: None,
        },
        request: Payload::default(),
        response: Payload::default(),
    }
}

#[test]
fn store_associates_conversation_by_request_id() {
    let dir = TempDir::new().unwrap();
    let store = ExchangeStore::persistent(dir.path().join("capture.db"), 20).unwrap();
    let _ = store.create(sample_exchange("1", "conv-a", "req-a"));
    // Creating an exchange with an already-seen request_id associates it right away.
    let immediate = store.create(sample_exchange("2", "", "req-a"));
    assert_eq!(
        store.get("2").unwrap().unwrap().summary.conversation_id,
        "conv-a"
    );
    drop(immediate);
    let id = store.create(sample_exchange("3", "", ""));
    store.update(&id, |exchange| {
        exchange.summary.request_id = "req-a".into();
    });
    let three = store.get("3").unwrap().unwrap();
    assert_eq!(three.summary.conversation_id, "conv-a");
    let conversations = store.conversations().unwrap();
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].exchange_count, 3);
}

fn seed_timed_exchanges(store: &ExchangeStore, count: i32) {
    let base = Utc::now();
    for index in 0..count {
        let conversation = if index % 2 == 0 { "conv-a" } else { "conv-b" };
        let mut exchange = sample_exchange("", conversation, &format!("req-{index}"));
        exchange.summary.started_at = base + chrono::Duration::milliseconds(i64::from(index));
        let _ = store.create(exchange);
    }
}

fn assert_newest_page(store: &ExchangeStore) {
    let page = store.summaries_page("", 2, 0).unwrap();
    assert_eq!(page.total, 5, "{page:?}");
    assert_eq!(page.limit, 2);
    assert_eq!(page.offset, 0);
    assert_eq!(
        page.items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["5", "4"]
    );

    let next = store.summaries_page("", 2, 2).unwrap();
    assert_eq!(
        next.items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["3", "2"]
    );

    let conversation = store.summaries_page("conv-a", 10, 0).unwrap();
    assert_eq!(conversation.total, 3);
    assert_eq!(
        conversation
            .items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["5", "3", "1"]
    );

    let capped = store.summaries_page("", 50_000, 0).unwrap();
    assert_eq!(capped.limit, crate::MAX_SUMMARY_LIMIT);
    assert_eq!(capped.items.len(), 5);
}

#[test]
fn summaries_page_limits_memory_and_sqlite_the_same_way() {
    let memory = ExchangeStore::memory(20);
    seed_timed_exchanges(&memory, 5);
    assert_newest_page(&memory);

    let dir = TempDir::new().unwrap();
    let sqlite = ExchangeStore::persistent(dir.path().join("page.db"), 20).unwrap();
    seed_timed_exchanges(&sqlite, 5);
    assert_newest_page(&sqlite);
}

#[test]
fn persistent_store_replaces_conversation_index_with_covering_columns() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("legacy-index.db");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE exchanges (
                id TEXT PRIMARY KEY,
                started_at_ms INTEGER NOT NULL,
                conversation_id TEXT NOT NULL DEFAULT '',
                request_id TEXT NOT NULL DEFAULT '',
                state TEXT NOT NULL DEFAULT '',
                request_bytes INTEGER NOT NULL DEFAULT 0,
                response_bytes INTEGER NOT NULL DEFAULT 0,
                payload_json BLOB NOT NULL,
                summary_json BLOB NOT NULL DEFAULT '{}',
                updated_at_ms INTEGER NOT NULL
            );
            CREATE INDEX exchanges_conversation_started_idx
                ON exchanges(conversation_id, started_at_ms DESC);
            CREATE INDEX exchanges_request_idx ON exchanges(request_id);",
        )
        .unwrap();
        let columns: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM pragma_index_info('exchanges_conversation_started_idx')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(columns, 2);
    }

    let store = ExchangeStore::persistent(&path, 20).unwrap();
    drop(store);

    let db = rusqlite::Connection::open(&path).unwrap();
    let conversation_columns: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM pragma_index_info('exchanges_conversation_started_idx')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(conversation_columns, 4);
    let started: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'exchanges_started_idx'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(started, 1);
    let conversation_indexes: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name LIKE 'exchanges_conversation%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(conversation_indexes, 1);
}

#[test]
fn persistent_lazy_defers_opening_and_preserves_ids_across_reopen() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("lazy").join("capture.db");
    let store = ExchangeStore::persistent_lazy(&path, 20);
    assert!(!path.exists(), "lazy constructor must not touch disk");
    assert_eq!(store.status().database_path, path.display().to_string());
    assert!(!path.exists(), "status() must not open the database");

    let _ = store.create(sample_exchange("", "conv-1", "req-1"));
    assert!(
        path.exists(),
        "first write opens and initializes the database"
    );
    assert_eq!(store.summaries("").unwrap().len(), 1);

    let reopened = ExchangeStore::persistent_lazy(&path, 20);
    assert_eq!(reopened.summaries("").unwrap().len(), 1);
    assert_eq!(
        reopened.get("1").unwrap().unwrap().summary.request_id,
        "req-1"
    );
    let second = reopened.create(sample_exchange("", "conv-2", "req-2"));
    assert!(reopened.get("2").unwrap().is_some());
    drop(second);
}

#[test]
fn persistent_lazy_degrades_to_memory_when_database_cannot_open() {
    let dir = TempDir::new().unwrap();
    let blocking_file = dir.path().join("not-a-directory");
    std::fs::write(&blocking_file, b"file").unwrap();
    let path = blocking_file.join("capture.db");

    let store = ExchangeStore::persistent_lazy(&path, 20);
    let _ = store.create(sample_exchange("", "conv-mem", "req-mem"));

    assert_eq!(store.summaries("").unwrap().len(), 1);
    assert_eq!(
        store.get("1").unwrap().unwrap().summary.conversation_id,
        "conv-mem"
    );
    assert!(
        store.status().last_error.is_some(),
        "open failure should be surfaced in status().last_error"
    );
}

#[test]
fn persistent_open_hydrates_legacy_rows_lazily_on_get() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("legacy.db");
    let store = ExchangeStore::persistent(&path, 20).unwrap();
    drop(store);

    let mut legacy = sample_exchange("1", "conv-legacy", "req-legacy");
    legacy.summary.path = "/echo".into();
    legacy.request.content_type = "application/json".into();
    legacy.request.raw_hex = hex::encode(br#"{"ok":true}"#);
    legacy.request.decoded_json.clear();
    legacy.request.decoded_lang.clear();

    let payload_bytes = serde_json::to_vec(&legacy).unwrap();
    let summary_bytes = serde_json::to_vec(&legacy.summary).unwrap();
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute(
            "INSERT INTO exchanges (
                id, started_at_ms, conversation_id, request_id, state, request_bytes,
                response_bytes, payload_json, summary_json, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                legacy.summary.id,
                legacy.summary.started_at.timestamp_millis(),
                legacy.summary.conversation_id,
                legacy.summary.request_id,
                legacy.summary.state.label(),
                legacy.summary.request_bytes,
                legacy.summary.response_bytes,
                payload_bytes,
                summary_bytes,
                0_i64,
            ],
        )
        .unwrap();
    }

    let reopened = ExchangeStore::persistent(&path, 20).unwrap();
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        let raw_before: Vec<u8> = db
            .query_row(
                "SELECT payload_json FROM exchanges WHERE id = '1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let before_str = String::from_utf8(raw_before).unwrap();
        assert!(
            !before_str.contains("decodedJson"),
            "open must not hydrate rows eagerly: {before_str}"
        );
    }

    let fetched = reopened.get("1").unwrap().unwrap();
    assert!(fetched.request.decoded_json.contains("\"ok\": true"));
    assert_eq!(fetched.request.decoded_lang, "json");

    {
        let db = rusqlite::Connection::open(&path).unwrap();
        let (raw_after, summary_after): (Vec<u8>, Vec<u8>) = db
            .query_row(
                "SELECT payload_json, summary_json FROM exchanges WHERE id = '1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let hydrated: Exchange = serde_json::from_slice(&raw_after).unwrap();
        assert!(hydrated.request.decoded_json.contains("\"ok\": true"));
        let hydrated_summary: ExchangeSummary = serde_json::from_slice(&summary_after).unwrap();
        assert_eq!(hydrated_summary.id, "1");
    }
}

#[test]
fn an_update_closure_that_reaches_back_into_the_store_is_refused_not_hung() {
    let store = ExchangeStore::memory(20);
    let id = store.create(sample_exchange("1", "conv-a", "req-a"));

    let read_back = std::cell::Cell::new(None);
    // Without the guard this would block forever on the non-reentrant lock the
    // update already holds.
    store.update(&id, |exchange| {
        exchange.summary.status = Some(418);
        read_back.set(store.get("1").unwrap());
    });

    assert!(
        read_back.take().is_none(),
        "the reentrant read is refused rather than deadlocking"
    );
    let status = store.status();
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("refused")),
        "{status:?}"
    );
    assert_eq!(store.get("1").unwrap().unwrap().summary.status, Some(418));
}

#[test]
fn generation_and_queue_drops_do_not_take_the_store_lock() {
    let store = ExchangeStore::memory(20);
    let id = store.create(sample_exchange("1", "conv-a", "req-a"));
    store.note_error("抓包队列已满，正文未写入数据库");

    let mut sampled = None;
    store.update(&id, |_| {
        sampled = Some(store.generation());
        store.note_error("抓包队列已满，流式帧记录不完整");
    });

    assert_eq!(sampled, Some(0));
    let status = store.status();
    assert_eq!(status.dropped_count, 2);
    assert_eq!(
        status.last_error.as_deref(),
        Some("抓包队列已满，流式帧记录不完整")
    );

    let _ = store.create(sample_exchange("2", "conv-b", "req-b"));
    let after_write = store.status();
    assert_eq!(after_write.dropped_count, 2, "{after_write:?}");
    assert_eq!(
        after_write.last_error.as_deref(),
        Some("抓包队列已满，流式帧记录不完整"),
        "a successful persist must not hide a queue drop"
    );

    store.clear().unwrap();
    let cleared = store.status();
    assert_eq!(store.generation(), 1);
    assert_eq!(cleared.dropped_count, 0);
    assert_eq!(cleared.last_error, None);
}

#[tokio::test]
async fn debug_api_serves_original_ui_and_status() {
    let dir = TempDir::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route(
                "/echo",
                axum::routing::post(|body: String| async move { body }),
            ),
        )
        .await
        .unwrap();
    });

    let capture_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = capture_listener.local_addr().unwrap();
    let server = Arc::new(
        Server::new(Config {
            service_addr: addr.to_string(),
            upstream_url: upstream,
            database_path: dir.path().join("capture.db"),
            ..Config::default()
        })
        .unwrap(),
    );
    let app = Arc::clone(&server).router();

    let ui = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/__debuger__/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui.status(), StatusCode::OK);
    let html =
        String::from_utf8(ui.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(html.contains("Cursor 协议调试器"));

    let status = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/__debuger__/api/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let payload: Value =
        serde_json::from_slice(&status.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(payload["running"], true);
    assert_eq!(payload["debugPath"], "/__debuger__/");

    let proxied = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/echo")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"hello":"cursor"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(proxied.status(), StatusCode::OK);
    assert_eq!(
        proxied.into_body().collect().await.unwrap().to_bytes(),
        r#"{"hello":"cursor"}"#
    );
    // The finished body is written by the capture sink, not the forwarding path.
    server.flush_captures();

    let list = app
        .oneshot(
            Request::builder()
                .uri("/__debuger__/api/exchanges")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let payload: Value =
        serde_json::from_slice(&list.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let exchanges = payload["items"].as_array().expect("paged items");
    assert_eq!(exchanges.len(), 1);
    assert_eq!(payload["total"], 1);
    assert_eq!(payload["limit"], crate::DEFAULT_SUMMARY_LIMIT);
    assert_eq!(payload["offset"], 0);
    assert_eq!(exchanges[0]["path"], "/echo");
    assert_eq!(exchanges[0]["method"], "POST");
    assert_eq!(exchanges[0]["state"], "completed");
}

#[tokio::test]
async fn debug_api_pages_exchange_summaries() {
    let store = ExchangeStore::memory(20);
    seed_timed_exchanges(&store, 5);
    let app = crate::debug_router(store);
    let list = app
        .oneshot(
            Request::builder()
                .uri("/__debuger__/api/exchanges?limit=2")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let payload: Value =
        serde_json::from_slice(&list.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(payload["total"], 5);
    assert_eq!(payload["limit"], 2);
    assert_eq!(payload["offset"], 0);
    let items = payload["items"].as_array().expect("paged items");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], "5");
    assert_eq!(items[1]["id"], "4");
}

#[tokio::test]
async fn stream_completes_and_persists_both_chunks() {
    let dir = TempDir::new().unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    let server = serve_stream_fixture(&dir, std::sync::Arc::clone(&gate)).await;
    let body = first_stream_chunk(Arc::clone(&server).router()).await;
    assert_eq!(
        server.store().get("1").unwrap().unwrap().summary.state,
        ExchangeState::Streaming
    );

    gate.notify_one();
    let tail = tokio::time::timeout(Duration::from_secs(5), body.collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    assert_eq!(tail, "second");
    // The last body is written by the capture sink; wait for it before dropping.
    server.flush_captures();
    drop(server);

    let reopened = ExchangeStore::persistent(dir.path().join("stream.db"), 20).unwrap();
    let exchange = reopened.get("1").unwrap().unwrap();
    assert_eq!(exchange.summary.state, ExchangeState::Completed);
    assert_eq!(exchange.summary.response_bytes, 11);
    assert_eq!(exchange.response.raw_hex, hex::encode("firstsecond"));
}

#[tokio::test]
async fn clear_during_stream_does_not_overwrite_reused_id() {
    let dir = TempDir::new().unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    let server = serve_stream_fixture(&dir, std::sync::Arc::clone(&gate)).await;
    let app = Arc::clone(&server).router();
    let old_body = first_stream_chunk(app.clone()).await;
    assert_eq!(
        server.store().get("1").unwrap().unwrap().summary.state,
        ExchangeState::Streaming
    );

    let clear = app
        .clone()
        .oneshot(
            Request::delete("/__debuger__/api/exchanges")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(clear.status(), StatusCode::NO_CONTENT);
    assert!(server.store().get("1").unwrap().is_none());
    let response = app
        .oneshot(Request::get("/new").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        "new"
    );

    gate.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), old_body.collect())
            .await
            .unwrap()
            .unwrap()
            .to_bytes(),
        "second"
    );
    // The old body's tail and the new request are both captured off the
    // forwarding path; let the sink finish before reading the store.
    server.flush_captures();
    for exchange in [
        server.store().get("1").unwrap().unwrap(),
        ExchangeStore::persistent(dir.path().join("stream.db"), 20)
            .unwrap()
            .get("1")
            .unwrap()
            .unwrap(),
    ] {
        assert_eq!(exchange.summary.path, "/new");
        assert_eq!(exchange.summary.state, ExchangeState::Completed);
        assert_eq!(exchange.response.raw_hex, hex::encode("new"));
    }
}

#[tokio::test]
async fn dropping_partial_stream_records_an_error_but_empty_body_completes() {
    let dir = TempDir::new().unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    let server = serve_stream_fixture(&dir, gate).await;
    let app = Arc::clone(&server).router();
    drop(first_stream_chunk(app.clone()).await);
    // Capture work runs off the forwarding path; wait for it before asserting.
    server.flush_captures();

    let exchange = server.store().get("1").unwrap().unwrap();
    assert_eq!(exchange.summary.state, ExchangeState::Error);
    assert!(
        exchange
            .summary
            .error
            .as_deref()
            .is_some_and(|error| error.contains("取消"))
    );
    assert_eq!(exchange.response.raw_hex, hex::encode("first"));

    let response = app
        .oneshot(Request::get("/empty").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    drop(response);
    server.flush_captures();
    assert_eq!(
        server.store().get("2").unwrap().unwrap().summary.state,
        ExchangeState::Completed
    );
}

async fn serve_stream_fixture(dir: &TempDir, gate: Arc<tokio::sync::Notify>) -> Arc<Server> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = axum::Router::new()
        .route(
            "/stream",
            axum::routing::get(move || async move {
                Body::from_stream(async_stream::stream! {
                    yield Ok::<_, Infallible>(bytes::Bytes::from_static(b"first"));
                    gate.notified().await;
                    yield Ok::<_, Infallible>(bytes::Bytes::from_static(b"second"));
                })
            }),
        )
        .route("/new", axum::routing::get(|| async { "new" }))
        .route(
            "/empty",
            axum::routing::get(|| async { StatusCode::NO_CONTENT }),
        );
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    Arc::new(
        Server::new(Config {
            upstream_url,
            database_path: dir.path().join("stream.db"),
            ..Config::default()
        })
        .unwrap(),
    )
}

async fn first_stream_chunk(app: axum::Router) -> Body {
    tokio::time::timeout(Duration::from_secs(5), async {
        let response = app
            .oneshot(Request::get("/stream").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body();
        let frame = body.frame().await.unwrap().unwrap();
        assert_eq!(frame.into_data().unwrap(), "first");
        body
    })
    .await
    .expect("first chunk must arrive before the upstream gate opens")
}
