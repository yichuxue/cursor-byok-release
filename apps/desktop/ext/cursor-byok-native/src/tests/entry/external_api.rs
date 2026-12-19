use std::{
    net::{Ipv4Addr, SocketAddr, TcpStream},
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    http::header::CONTENT_TYPE,
    routing::{get, post},
};
use nsh_core::{EventKind, PasteEvent, Points, ROOT_ID};
use nsh_testing::Headless;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    net::TcpListener,
    sync::mpsc,
    time::timeout,
};
use tokio_util::io::ReaderStream;

use super::{EngineContext, expect_editor_status, launch_in, menu_event, quit, save_model, tray};
use crate::{
    runtime::Runtime,
    tests::{call_query, desktop, provider, recorded_calls, unopened_fixture},
};

const LIMIT: Duration = Duration::from_secs(5);

fn open(directory: &TempDir) -> Result<(Headless, Arc<Runtime>), String> {
    let (_observe, updates) = crate::cursor_app::observations::<u32>();
    let context = EngineContext::default()
        .with(OnceLock::<Arc<Runtime>>::new())
        .with(updates);
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(directory, context)?;
    expect_editor_status(&mut app, "Off")?;
    Ok((app, slot.get().unwrap().clone()))
}

fn settings(app: &mut Headless) -> Result<(), String> {
    app.press("nav-settings")?;
    app.wait_for("settings-scroll")?;
    app.scroll("settings-scroll", Points(4000.0))?;
    app.wait_for("external-card")
}

fn start(app: &mut Headless, key: Option<&str>, port: Option<u16>) -> Result<(), String> {
    app.wait_until("external API available", LIMIT, |screen| {
        screen.enabled("external-open") == Ok(true)
    })?;
    app.press("external-open")?;
    app.wait_for("external-key")?;
    if let Some(port) = port {
        app.clear("external-port")?;
        app.type_text("external-port", &port.to_string())?;
    }
    if let Some(key) = key {
        app.paste("external-key", &PasteEvent::new(key))?;
    }
    app.wait_until("external API start enabled", LIMIT, |screen| {
        screen.enabled("external-start") == Ok(true)
    })?;
    app.press("external-start")?;
    app.wait_for("external-address")?;
    app.wait_for_gone("external-key", LIMIT)?;
    if let Some(key) = key {
        assert!(!app.shows(key));
    }
    Ok(())
}

fn rotate_key(app: &mut Headless, key: &str, port: u16) -> Result<(), String> {
    app.wait_until("external API configure enabled", LIMIT, |screen| {
        screen.enabled("external-configure") == Ok(true)
    })?;
    app.press("external-configure")?;
    app.wait_for("external-key")?;
    assert_eq!(
        app.screen().input_text("external-port")?,
        Some(port.to_string().as_str())
    );
    app.paste("external-key", &PasteEvent::new(key))?;
    app.press("external-start")?;
    app.wait_for_gone("external-key", LIMIT)?;
    app.wait_for("external-address")?;
    assert!(!app.shows(key));
    Ok(())
}

fn stop(app: &mut Headless) -> Result<(), String> {
    app.wait_until("external API can stop", LIMIT, |screen| {
        screen.enabled("external-stop") == Ok(true)
    })?;
    app.press("external-stop")?;
    app.wait_for("external-open")
}

async fn listener(runtime: &Runtime) -> Result<SocketAddr, String> {
    let state = runtime.snapshot().await?.external_api;
    assert!(state.enabled && state.running && !state.stopping && state.has_api_key);
    assert!(state.error.is_none());
    let port = u16::try_from(state.listening_port.unwrap()).unwrap();
    assert!(port >= 1024);
    Ok((Ipv4Addr::LOCALHOST, port).into())
}

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .timeout(LIMIT)
        .build()
        .unwrap()
}

async fn catalog(client: &Client, address: SocketAddr, key: &str) {
    let response = client
        .get(format!("http://{address}/byok/v1/models"))
        .bearer_auth(key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.remote_addr(), Some(address));
    assert_eq!(response.status(), StatusCode::OK);
    let catalog: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(catalog["data"].as_array().unwrap().len(), 1);
    assert!(catalog["data"][0]["id"] == "Local/local-chat");
}

async fn chat(client: &Client, address: SocketAddr, key: &str) -> reqwest::Response {
    client
        .post(format!("http://{address}/byok/v1/chat/completions"))
        .bearer_auth(key)
        .header("content-type", "application/json")
        .body(
            json!({
                "model": "Local/local-chat", "stream": true,
                "messages": [{"role": "user", "content": "fixture"}]
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap()
}

#[test]
fn external_api_persists_across_window_close_and_restarts_automatically_until_stopped()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(provider(false));
    let fixed_port = server.block_on(async {
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        probe.local_addr().unwrap().port()
    });
    let (mut app, runtime) = open(&directory)?;
    let initial = server.block_on(runtime.snapshot())?.external_api;
    assert!(!initial.enabled && !initial.running && initial.listening_port.is_none());

    save_model(&mut app, &url)?;
    settings(&mut app)?;
    let prefix = "fixture-".repeat(4);
    let first = format!("{prefix}1");
    let second = format!("{prefix}2");
    start(&mut app, Some(&first), Some(fixed_port))?;
    let address = server.block_on(listener(&runtime))?;
    assert_eq!(address.port(), fixed_port);
    let base = format!("http://{address}/byok/v1");
    assert!(app.shows(&base));
    let client = client();
    server.block_on(async {
        let response = client.get(format!("{base}/models")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        catalog(&client, address, &first).await;
        let management = client
            .get(format!(
                "http://{address}/__byok-api__/api/settings/external-api"
            ))
            .bearer_auth(&first)
            .send()
            .await
            .unwrap();
        assert_eq!(management.status(), StatusCode::NOT_FOUND);
    });
    assert!(requests.is_empty());

    // Closing the window leaves the external API running in the background.
    let click = menu_event(tray(&app).click);
    app.press_window_close("main")?;
    assert!(!app.quit() && app.window_ids()?.is_empty());
    server.block_on(async {
        let response = chat(&client, address, &first).await;
        assert_eq!(response.status(), StatusCode::OK);
        let stream = response.text().await.unwrap();
        assert!(stream.contains(r#""content":"1 2 3""#));
        assert!(stream.contains("data: [DONE]"));
    });
    assert_eq!(requests.try_recv(), Ok(()));
    assert!(requests.is_empty());

    app.engine()
        .control()
        .dispatch_event(ROOT_ID, EventKind::Menu, click);
    expect_editor_status(&mut app, "Off")?;
    assert_eq!(app.window_ids()?, ["main"]);
    settings(&mut app)?;
    app.wait_for("external-address")?;
    assert!(app.shows(&base));
    assert_eq!(server.block_on(listener(&runtime))?, address);
    let calls = server.block_on(recorded_calls(&runtime));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].route, "external_api");
    assert_eq!(calls[0].status, "completed");
    assert_eq!(calls[0].total_tokens, Some(23));
    let attempts = server.block_on(runtime.call_attempts(calls[0].id.clone()))?;
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].send_state, "response_received");
    assert_eq!(attempts[0].total_tokens, Some(23));

    // Rotating the key in-place invalidates the previous key immediately.
    rotate_key(&mut app, &second, fixed_port)?;
    server.block_on(async {
        let stale = chat(&client, address, &first).await;
        assert_eq!(stale.status(), StatusCode::UNAUTHORIZED);
        catalog(&client, address, &second).await;
    });
    quit(app)?;
    assert!(TcpStream::connect_timeout(&address, LIMIT).is_err());

    // Relaunching auto-starts the enabled external API on the saved port with the saved key.
    let (mut reopened, next) = open(&directory)?;
    assert_eq!(server.block_on(listener(&next))?, address);
    server.block_on(catalog(&client, address, &second));
    settings(&mut reopened)?;
    reopened.wait_for("external-address")?;
    assert!(reopened.shows(&base));

    // Stopping disables auto-start while keeping the saved port and credential key.
    stop(&mut reopened)?;
    let stopped = server.block_on(next.snapshot())?.external_api;
    assert!(!stopped.enabled && !stopped.running && stopped.has_api_key);
    assert_eq!(stopped.configured_port, i64::from(fixed_port));
    assert!(TcpStream::connect_timeout(&address, LIMIT).is_err());

    // Re-enabling without entering a new key reuses the saved credential key.
    start(&mut reopened, None, None)?;
    assert_eq!(server.block_on(listener(&next))?, address);
    server.block_on(catalog(&client, address, &second));

    // Stopping before quit keeps the listener off on the next launch.
    stop(&mut reopened)?;
    quit(reopened)?;
    let (mut idle_app, idle_runtime) = open(&directory)?;
    let idle = server.block_on(idle_runtime.snapshot())?.external_api;
    assert!(!idle.enabled && !idle.running && idle.has_api_key);
    settings(&mut idle_app)?;
    idle_app.wait_for("external-open")?;
    assert!(TcpStream::connect_timeout(&address, LIMIT).is_err());
    assert_eq!(server.block_on(recorded_calls(&idle_runtime)).len(), 1);
    quit(idle_app)?;
    assert!(requests.is_empty());
    Ok(())
}

const PARTIAL: &[u8] = concat!(
    "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}],",
    "\"usage\":{\"prompt_tokens\":7,\"total_tokens\":11}}\n\n",
)
.as_bytes();

async fn partial_provider() -> (String, mpsc::UnboundedReceiver<DuplexStream>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (received, requests) = mpsc::unbounded_channel();
    let router = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data": [{"id": "local-chat"}]})) }),
        )
        .route(
            "/v1/chat/completions",
            post(move || async move {
                let (reader, mut writer) = duplex(PARTIAL.len());
                writer.write_all(PARTIAL).await.unwrap();
                received.send(writer).unwrap();
                let body = Body::from_stream(ReaderStream::new(reader));
                ([(CONTENT_TYPE, "text/event-stream")], body)
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, requests)
}

async fn check_cancelled_usage(runtime: &Runtime, call_id: &str) -> Result<String, String> {
    let mut query = call_query();
    query.source = Some("external_api".into());
    query.status = "cancelled".into();
    let page = runtime.call_page(query).await?;
    assert_eq!((page.total, page.calls.len()), (1, 1));
    let call = &page.calls[0];
    assert_eq!(call.id, call_id);
    assert_eq!(call.route, "external_api");
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.send_state, "response_received");
    assert_eq!(call.http_status, Some(200));
    assert!(call.ttft_ms.is_some());
    assert_eq!((call.input_tokens, call.output_tokens), (7, -1));
    assert_eq!(call.total_tokens, Some(11));
    assert!(call.input_per_million.is_some() && call.output_per_million.is_some());
    assert_eq!(call.estimated_cost_usd, -1.0);

    let attempts = runtime.call_attempts(call.id.clone()).await?;
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.number, 1);
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.send_state, call.send_state);
    assert_eq!(attempt.http_status, call.http_status);
    assert!(attempt.finished_at_ms.is_some());
    assert!(attempt.error_kind.is_none() && attempt.finish_reason.is_none());
    assert_eq!(attempt.input_tokens, Some(call.input_tokens));
    assert_eq!(attempt.output_tokens, None);
    assert_eq!(attempt.total_tokens, call.total_tokens);
    assert_eq!(attempt.input_per_million, call.input_per_million);
    assert_eq!(attempt.output_per_million, call.output_per_million);
    assert_eq!(attempt.estimated_cost_usd, None);

    let usage = runtime
        .overview(call.created_ms, call.created_ms + 1, vec![])
        .await?;
    assert_eq!((usage.requests, usage.cancelled, usage.failed), (1, 1, 0));
    assert_eq!(
        (usage.running, usage.interrupted, usage.successful),
        (0, 0, 0)
    );
    assert_eq!((usage.measured_calls, usage.unknown_total_calls), (1, 0));
    assert_eq!((usage.total_tokens, usage.input_tokens), (11, 7));
    assert_eq!((usage.input_calls, usage.output_calls), (1, 0));
    assert_eq!(
        (usage.unknown_usage_calls, usage.unknown_cost_calls),
        (1, 1)
    );
    Ok(attempt.id.clone())
}

#[test]
fn stopping_external_api_preserves_partial_usage_across_restart() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(partial_provider());
    let (mut app, runtime) = open(&directory)?;
    save_model(&mut app, &url)?;
    settings(&mut app)?;
    let key = "fixture-".repeat(4);
    start(&mut app, Some(&key), None)?;
    let address = server.block_on(listener(&runtime))?;
    let response = server.block_on(async {
        let mut response = chat(&client(), address, &key).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut prefix = Vec::new();
        while prefix.len() < PARTIAL.len() {
            prefix.extend_from_slice(&response.chunk().await.unwrap().unwrap());
        }
        assert_eq!(prefix, PARTIAL);
        response
    });
    let mut upstream = requests.try_recv().unwrap();
    let active = server.block_on(recorded_calls(&runtime));
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].status, "running");
    let call_id = &active[0].id;
    stop(&mut app)?;
    server.block_on(async {
        let closed = timeout(LIMIT, upstream.read(&mut [0])).await.unwrap();
        assert_eq!(closed.unwrap(), 0);
        assert!(response.bytes().await.unwrap().is_empty());
    });
    let attempt_id = server.block_on(check_cancelled_usage(&runtime, call_id))?;
    quit(app)?;

    let (reopened, next) = open(&directory)?;
    assert!(!server.block_on(next.snapshot())?.external_api.running);
    assert_eq!(server.block_on(recorded_calls(&next)).len(), 1);
    assert_eq!(
        server.block_on(check_cancelled_usage(&next, call_id))?,
        attempt_id
    );
    quit(reopened)?;
    assert!(requests.is_empty());
    Ok(())
}

#[tokio::test]
async fn external_api_rejects_invalid_settings_and_reports_auto_start_port_conflicts()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = unopened_fixture(&directory);
    let valid = "fixture-".repeat(4);
    assert!(
        runtime
            .configure_external_api(true, 0, valid.clone())
            .await
            .is_err()
    );
    assert!(
        runtime
            .configure_external_api(false, 0, String::new())
            .await
            .is_err()
    );
    runtime.start().await?;
    for (port, key) in [
        (-1, valid.clone()),
        (1023, valid.clone()),
        (65536, valid.clone()),
        (0, String::new()),
        (0, "   ".into()),
        (0, valid[..31].to_owned()),
        (0, format!("{valid} ")),
        (0, "x".repeat(129)),
    ] {
        let error = runtime.configure_external_api(true, port, key).await;
        assert_eq!(error.err().as_deref(), Some("invalid external settings"));
    }
    let occupied = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = i64::from(occupied.local_addr().unwrap().port());
    let error = runtime
        .configure_external_api(true, port, valid.clone())
        .await;
    assert_eq!(error.err().as_deref(), Some("external port unavailable"));
    assert!(!runtime.snapshot().await?.external_api.running);
    assert!(recorded_calls(&runtime).await.is_empty());

    drop(occupied);
    runtime.configure_external_api(true, port, valid).await?;
    assert_eq!(
        runtime.snapshot().await?.external_api.listening_port,
        Some(port)
    );
    runtime.shutdown().await;

    let blocker = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port as u16))
        .await
        .unwrap();
    let conflicted = desktop(&directory).await;
    let state = conflicted.snapshot().await?.external_api;
    assert!(state.enabled && !state.running && state.listening_port.is_none());
    assert_eq!(state.error.as_deref(), Some("external port unavailable"));
    conflicted.shutdown().await;
    drop(blocker);
    Ok(())
}
