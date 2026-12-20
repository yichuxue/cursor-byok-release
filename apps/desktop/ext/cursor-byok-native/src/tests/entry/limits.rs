use std::time::Duration;

use axum::{
    Json, Router,
    http::header::CONTENT_TYPE,
    routing::{get, post},
};
use nsh_testing::Headless;
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc};

use super::{launch_desktop, quit, save_model, wait_for_test_passed};
use crate::{
    ModelLimits, Runtime,
    tests::{RESPONSE, recorded_calls},
};

async fn supplier() -> (String, mpsc::Receiver<Option<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (sent, requests) = mpsc::channel(2);
    let router = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data": [{"id": "local-chat"}]})) }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| async move {
                assert_eq!(body["model"], "local-chat");
                assert!(body.get("max_tokens").is_none());
                sent.try_send(body.get("max_completion_tokens").cloned())
                    .unwrap();
                ([(CONTENT_TYPE, "text/event-stream")], RESPONSE)
            }),
        );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{address}"), requests)
}

fn open_limits(app: &mut Headless, action: &str, expected: &ModelLimits) -> Result<(), String> {
    app.wait_until(action, Duration::from_secs(5), |screen| {
        screen.enabled(action) == Ok(true)
    })?;
    app.press(action)?;
    app.wait_for("limits-context")?;
    for (field, value) in [
        ("limits-context", &expected.context_window_tokens),
        ("limits-output", &expected.max_output_tokens),
    ] {
        assert_eq!(app.screen().input_text(field)?, Some(value.as_str()));
    }
    Ok(())
}

fn run_model_test(
    app: &mut Headless,
    model_id: &str,
    requests: &mut mpsc::Receiver<Option<Value>>,
    expected: Option<u64>,
) -> Result<(), String> {
    app.wait_until("Test local-chat", Duration::from_secs(5), |screen| {
        screen.enabled("Test local-chat") == Ok(true)
    })?;
    app.press("Test local-chat")?;
    wait_for_test_passed(app, model_id)?;
    assert_eq!(requests.try_recv(), Ok(expected.map(Value::from)));
    assert!(requests.is_empty());
    Ok(())
}

async fn recorded_limits(
    runtime: &Runtime,
    context: i32,
    output: Option<i32>,
) -> Result<String, String> {
    let mut calls = recorded_calls(runtime).await;
    assert_eq!(calls.len(), 1);
    let call = calls.pop().unwrap();
    assert_eq!(call.route, "model_test");
    assert_eq!(call.context_window_tokens, Some(context));
    let attempts = runtime.call_attempts(call.id.clone()).await?;
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].send_state, "response_received");
    assert_eq!(attempts[0].max_output_tokens, output);
    assert_eq!(attempts[0].output_tokens, Some(5));
    Ok(call.id)
}

fn check_context_label(app: &mut Headless, call_id: &str, expected: &str) -> Result<(), String> {
    app.press("nav-calls")?;
    let status = format!("call-status-{call_id}");
    app.wait_for(&status)?;
    app.press(&status)?;
    app.wait_for("call-context-window")?;
    let label = app.screen().accessibility(Some("call-context-window"))?;
    assert_eq!(label.map(|field| field.name).as_deref(), Some(expected));
    Ok(())
}

fn check_attempt_label(app: &mut Headless, model_id: &str, expected: &str) -> Result<(), String> {
    let status = format!("models-test-status-{model_id}");
    app.wait_for(&status)?;
    app.press(&status)?;
    app.wait_for("attempt-1-details")?;
    app.press("attempt-1-details")?;
    app.wait_for("attempt-1-output-limit")?;
    let label = app.screen().accessibility(Some("attempt-1-output-limit"))?;
    assert_eq!(label.map(|field| field.name).as_deref(), Some(expected));
    app.press("model-test-close")?;
    app.wait_for_gone("model-test-dialog", Duration::from_secs(5))
}

#[test]
fn context_window_alone_leaves_the_chat_output_limit_unset() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(supplier());
    let (mut app, runtime) = launch_desktop(&directory)?;
    save_model(&mut app, &url)?;
    let initial = server.block_on(runtime.snapshot())?.models.remove(0);
    let action = format!("models-settings-{}", initial.id);
    open_limits(&mut app, &action, &ModelLimits::default())?;
    app.type_text("limits-context", "8192")?;
    app.press("limits-save")?;
    app.wait_for_gone("limits-save", Duration::from_secs(5))?;
    let saved = server.block_on(runtime.snapshot())?.models.remove(0);
    assert_eq!(saved.id, initial.id);
    assert_ne!(saved.test_version, initial.test_version);
    assert_eq!(
        server.block_on(runtime.model_limits(&saved.id, &saved.test_version))?,
        ModelLimits {
            context_window_tokens: "8192".into(),
            max_output_tokens: String::new(),
        }
    );
    assert!(server.block_on(runtime.test_model(&initial)).is_err());
    assert!(requests.is_empty());
    run_model_test(&mut app, &saved.id, &mut requests, None)?;
    assert_eq!(server.block_on(runtime.snapshot())?.call_count, 1);
    let call_id = server.block_on(recorded_limits(&runtime, 8192, None))?;
    check_attempt_label(&mut app, &saved.id, "—")?;
    check_context_label(&mut app, &call_id, "8,192")?;
    assert!(requests.is_empty());
    quit(app)
}

#[test]
fn model_limits_persist_apply_to_model_tests_and_clear_from_the_row() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(supplier());
    let (mut app, runtime) = launch_desktop(&directory)?;
    save_model(&mut app, &url)?;
    let initial = server.block_on(runtime.snapshot())?.models.remove(0);
    let id = &initial.id;
    let action = format!("models-settings-{id}");
    let empty = ModelLimits::default();
    let limits = ModelLimits {
        context_window_tokens: "131072".into(),
        max_output_tokens: "8192".into(),
    };
    open_limits(&mut app, &action, &empty)?;
    app.type_text("limits-context", "512")?;
    app.type_text("limits-output", "513")?;
    app.press("limits-save")?;
    app.wait_for("limits-invalid")?;
    app.press("limits-cancel")?;
    app.wait_for_gone("limits-save", Duration::from_secs(5))?;
    assert_eq!(
        server.block_on(runtime.model_limits(id, &initial.test_version))?,
        empty
    );

    open_limits(&mut app, &action, &empty)?;
    app.type_text("limits-context", &limits.context_window_tokens)?;
    app.type_text("limits-output", &limits.max_output_tokens)?;
    app.press("limits-save")?;
    app.wait_for_gone("limits-save", Duration::from_secs(5))?;
    let saved = server.block_on(runtime.snapshot())?.models.remove(0);
    assert_eq!(saved.id, initial.id);
    assert_ne!(saved.test_version, initial.test_version);
    assert_eq!(
        server.block_on(runtime.model_limits(id, &saved.test_version))?,
        limits
    );
    assert!(server.block_on(runtime.test_model(&initial)).is_err());
    assert!(requests.is_empty());
    quit(app)?;

    let (mut app, runtime) = launch_desktop(&directory)?;
    app.press("nav-models")?;
    open_limits(&mut app, &action, &limits)?;
    app.press("limits-cancel")?;
    app.wait_for_gone("limits-save", Duration::from_secs(5))?;
    let restored = server.block_on(runtime.snapshot())?.models.remove(0);
    assert_eq!(restored.test_version, saved.test_version);
    run_model_test(&mut app, id, &mut requests, Some(8192))?;
    let call_id = server.block_on(recorded_limits(&runtime, 131_072, Some(8192)))?;
    check_attempt_label(&mut app, id, "8,192")?;

    open_limits(&mut app, &action, &limits)?;
    app.clear("limits-context")?;
    app.clear("limits-output")?;
    app.press("limits-save")?;
    app.wait_for_gone("limits-save", Duration::from_secs(5))?;
    let snapshot = server.block_on(runtime.snapshot())?;
    assert_eq!(snapshot.call_count, 1);
    let cleared = &snapshot.models[0];
    assert_eq!(cleared.id, initial.id);
    assert_ne!(cleared.test_version, saved.test_version);
    assert_eq!(
        server.block_on(runtime.model_limits(id, &cleared.test_version))?,
        empty
    );
    assert_eq!(
        server.block_on(recorded_limits(&runtime, 131_072, Some(8192)))?,
        call_id
    );
    open_limits(&mut app, &action, &empty)?;
    app.press("limits-cancel")?;
    app.wait_for_gone("limits-save", Duration::from_secs(5))?;
    check_context_label(&mut app, &call_id, "131,072")?;
    assert!(requests.is_empty());
    quit(app)
}

#[test]
fn global_default_context_persists_and_discovery_fills_declared_context_on_save()
-> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let url = server.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "data": [{
                        "id": "ctx-model",
                        "context_length": 131072,
                        "top_provider": {"max_completion_tokens": 8192}
                    }]
                }))
            }),
        );
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    });

    let (mut app, runtime) = launch_desktop(&directory)?;
    assert_eq!(
        server.block_on(runtime.snapshot())?.default_context_window,
        "200k"
    );
    app.press("nav-settings")?;
    app.wait_for("settings-context-500k")?;
    app.press("settings-context-500k")?;
    app.wait_until("settings-context-500k", Duration::from_secs(5), |screen| {
        screen
            .accessibility(Some("settings-context-500k"))
            .ok()
            .flatten()
            .and_then(|node| node.checked)
            == Some(nsh_core::Checked::True)
    })?;
    assert_eq!(
        server.block_on(runtime.snapshot())?.default_context_window,
        "500k"
    );

    // Fetch and save a model with declared context_length = 131072.
    app.press("nav-models")?;
    app.press("models-add")?;
    app.type_text("models-url", &url)?;
    app.type_text("models-api-key", "fixture-only")?;
    app.press("channels-fetch")?;
    app.wait_for("channels-model-ctx-model")?;
    app.press("channels-specs-ctx-model")?;
    app.wait_for("channels-specs-window")?;
    for (field, expected) in [
        ("channels-specs-window", "Context window: 131,072 tokens"),
        ("channels-specs-output", "Maximum output: 8,192 tokens"),
    ] {
        let node = app.screen().accessibility(Some(field))?.unwrap();
        assert_eq!(node.name, expected);
    }
    app.press("channels-specs-close")?;
    app.press("channels-model-ctx-model")?;
    app.press("models-save")?;
    app.wait_for("Test ctx-model")?;

    let snapshot = server.block_on(runtime.snapshot())?;
    assert_eq!(snapshot.default_context_window, "500k");
    assert_eq!(snapshot.models.len(), 1);
    assert_eq!(snapshot.models[0].context_window_tokens, Some(131_072));
    assert_eq!(
        server.block_on(
            runtime.model_limits(&snapshot.models[0].id, &snapshot.models[0].test_version)
        )?,
        ModelLimits {
            context_window_tokens: "131072".into(),
            max_output_tokens: String::new(),
        }
    );
    quit(app)?;

    // Global default context persists across restarts.
    let (app, runtime) = launch_desktop(&directory)?;
    assert_eq!(
        server.block_on(runtime.snapshot())?.default_context_window,
        "500k"
    );
    quit(app)
}
