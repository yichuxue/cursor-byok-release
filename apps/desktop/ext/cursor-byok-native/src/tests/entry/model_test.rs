use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    Json, Router,
    http::{StatusCode, header::CONTENT_TYPE},
    routing::{MethodRouter, get, post},
};
use nsh_testing::{Headless, Screen};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};

use super::{EngineContext, launch_in, quit, save_model};
use crate::{
    Runtime,
    tests::{RESPONSE, provider, recorded_calls},
};

#[derive(Clone, Copy, PartialEq)]
enum Reply {
    Reported,
    Estimated,
    UnexpectedTool,
    Failed,
    Stalled,
}

async fn supplier(reply: Reply) -> (String, mpsc::UnboundedReceiver<()>) {
    let (status, response) = match reply {
        Reply::Reported => return provider(false).await,
        Reply::Stalled => return provider(true).await,
        Reply::Failed => (StatusCode::BAD_GATEWAY, ""),
        Reply::UnexpectedTool => (
            StatusCode::OK,
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"one two\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"type\":\"function\",",
                "\"function\":{\"name\":\"lookup\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":18,\"completion_tokens\":5,\"total_tokens\":23}}\n\n",
                "data: [DONE]\n\n",
            ),
        ),
        Reply::Estimated => (
            StatusCode::OK,
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"one two three\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":18}}\n\n",
                "data: [DONE]\n\n",
            ),
        ),
    };
    let (received, requests) = mpsc::unbounded_channel();
    let chat = post(move || async move {
        received.send(()).unwrap();
        (status, [(CONTENT_TYPE, "text/event-stream")], response)
    });
    (serve(chat).await, requests)
}

async fn serve(chat: MethodRouter) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data": [{"id": "local-chat"}]})) }),
        )
        .route("/v1/chat/completions", chat);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

async fn tool_supplier(value: i64) -> (String, mpsc::UnboundedReceiver<Value>) {
    let (received, requests) = mpsc::unbounded_channel();
    let chat = post(move |Json(request): Json<Value>| async move {
        received.send(request).unwrap();
        let tool = json!({"choices":[{"delta":{"tool_calls":[{
            "index":0, "type":"function", "id":"probe-1",
            "function":{"name":"byok_probe", "arguments":json!({"value":value}).to_string()}
        }]}, "finish_reason":"tool_calls"}]});
        let usage = json!({"choices":[], "usage":{
            "prompt_tokens":18, "completion_tokens":5, "total_tokens":23
        }});
        (
            [(CONTENT_TYPE, "text/event-stream")],
            format!("data: {tool}\n\ndata: {usage}\n\ndata: [DONE]\n\n"),
        )
    });
    (serve(chat).await, requests)
}

async fn image_supplier() -> (String, mpsc::UnboundedReceiver<Value>) {
    let (received, requests) = mpsc::unbounded_channel();
    let chat = post(move |Json(request): Json<Value>| async move {
        received.send(request).unwrap();
        ([(CONTENT_TYPE, "text/event-stream")], RESPONSE)
    });
    (serve(chat).await, requests)
}

fn label(screen: &Screen, selector: &str) -> Result<String, String> {
    screen
        .accessibility(Some(selector))?
        .map(|field| field.name)
        .ok_or_else(|| format!("missing {selector}"))
}

fn check_metrics(screen: &Screen, reply: Reply) -> Result<(), String> {
    let (output, suffix) = match reply {
        Reply::Reported => ("5 tokens", " tokens/s"),
        Reply::Estimated => ("3 tokens (estimated)", " tokens/s (estimated)"),
        Reply::Failed | Reply::UnexpectedTool | Reply::Stalled => {
            for selector in [
                "test-first-event",
                "test-duration",
                "test-output",
                "test-throughput",
                "test-metrics-hint",
            ] {
                assert!(!screen.matches(selector)?, "unexpected {selector}");
            }
            return Ok(());
        }
    };
    let millis = |selector| -> Result<u64, String> {
        let value = label(screen, selector)?;
        value
            .strip_suffix(" ms")
            .and_then(|number| number.parse().ok())
            .ok_or_else(|| format!("invalid {selector}: {value}"))
    };
    let duration = millis("test-duration")?;
    assert!(millis("test-first-event")? <= duration);
    assert_eq!(label(screen, "test-output")?, output);
    let rate = label(screen, "test-throughput")?;
    if duration == 0 {
        assert_eq!(rate, "—");
    } else {
        assert!(
            rate.strip_suffix(suffix)
                .and_then(|value| value.parse::<f64>().ok())
                .is_some_and(|value| value.is_finite() && value > 0.0),
            "unexpected throughput: {rate}"
        );
    }
    Ok(())
}

fn check_history(
    app: &mut Headless,
    call_id: &str,
    status: &str,
    exact: bool,
) -> Result<(), String> {
    let row = format!("id:call-row-{}", json!(["model_test", call_id]));
    app.wait_for(&format!(
        "{row} >> id:call-status-{call_id} >> text:{status}"
    ))?;
    let screen = app.screen();
    let (mode, search) = if exact {
        ("Exact call ID", call_id)
    } else {
        ("All fields", "")
    };
    for (selector, expected) in [("calls-search-mode", mode), ("calls-source", "Model test")] {
        let field = screen.accessibility(Some(selector))?.unwrap();
        assert_eq!(field.value.as_deref(), Some(expected), "{selector}");
    }
    assert_eq!(screen.input_text("calls-search")?, Some(search));
    assert_eq!(screen.matches("calls-scope")?, !exact);
    assert!(!screen.matches("call-attempts-list")?);
    assert!(screen.shows("1–1 of 1"));
    Ok(())
}

fn check_receipt(reply: Reply) -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(supplier(reply));
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    save_model(&mut app, &url)?;
    let runtime = slot.get().unwrap();
    let model = server.block_on(runtime.snapshot())?.models.remove(0);
    let details = format!("models-test-details-{}", model.id);
    app.press("Test local-chat")?;
    assert!(!app.screen().matches(&details)?);
    assert!(requests.is_empty());
    app.press("models-send")?;
    if reply == Reply::Stalled {
        app.wait_for("models-stop")?;
        server.block_on(async {
            timeout(Duration::from_secs(5), requests.recv())
                .await
                .expect("model test never reached the supplier")
                .unwrap();
        });
        assert!(!app.screen().matches(&details)?);
        app.press("models-stop")?;
    }
    let (status, result, attempt_label, http) = match reply {
        Reply::Reported | Reply::Estimated => ("completed", "Test passed", "Completed", "200"),
        Reply::UnexpectedTool => ("error", "Test failed", "Failed", "200"),
        Reply::Failed => ("error", "Test failed", "Failed", "502"),
        Reply::Stalled => ("cancelled", "Test canceled", "Canceled", "—"),
    };
    app.wait_for(&details)?;
    if reply == Reply::UnexpectedTool {
        assert!(!app.screen().shows("Test passed"));
    }
    app.wait_for(result)?;
    if reply != Reply::Stalled {
        assert_eq!(requests.try_recv(), Ok(()));
    }
    assert!(requests.is_empty());
    let calls = server.block_on(recorded_calls(runtime));
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert!(!call.id.is_empty());
    assert_eq!(call.route, "model_test");
    assert_eq!(call.status, status);
    let attempts = server.block_on(runtime.call_attempts(call.id.clone()))?;
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.status, status);
    assert_eq!(attempt.number, 1);
    let phase = if reply == Reply::Stalled {
        "send_started"
    } else {
        "response_received"
    };
    assert_eq!(attempt.send_state, phase);
    assert_eq!(call.send_state, phase);
    let reported = matches!(reply, Reply::Reported | Reply::UnexpectedTool).then_some(5);
    assert_eq!(attempt.output_tokens, reported);
    assert_eq!(call.output_tokens, reported.unwrap_or(-1));
    assert!(!app.screen().matches("call-attempts-list")?);
    app.press(&details)?;
    app.wait_for("model-test-dialog")?;
    let window = app.window_state("main")?.unwrap();
    let overlay = app.screen().layout("model-test-dialog")?.unwrap();
    assert_eq!(overlay.bounds.size, window.content_bounds.size);
    for selector in [
        "model-test-id",
        "call-attempts-list",
        "attempt-1-status",
        "model-test-close",
    ] {
        app.wait_for(selector)?;
    }
    let screen = app.screen();
    assert_eq!(label(screen, "model-test-id")?, call.id);
    assert_eq!(label(screen, "model-test-status")?, result);
    assert_eq!(label(screen, "attempt-1-status")?, attempt_label);
    assert_eq!(label(screen, "attempt-1-http")?, http);
    assert!(!screen.matches("call-attempt-2")?);
    check_metrics(screen, reply)?;
    if reply == Reply::UnexpectedTool {
        assert_eq!(attempt.error_kind.as_deref(), Some("provider"));
        assert_eq!(attempt.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!((call.input_tokens, call.total_tokens), (18, Some(23)));
        assert_eq!(attempt.input_tokens, Some(18));
        assert_eq!(attempt.total_tokens, Some(23));
        app.press("attempt-1-usage")?;
        app.wait_for("attempt-1-output")?;
        assert_eq!(label(app.screen(), "attempt-1-input")?, "18");
        assert_eq!(label(app.screen(), "attempt-1-output")?, "5");
        assert_eq!(label(app.screen(), "attempt-1-total")?, "23");
    }
    app.press("model-test-close")?;
    app.wait_for_gone("model-test-dialog", Duration::from_secs(5))?;
    app.press(&details)?;
    app.wait_for("request-call-history")?;
    app.press("request-call-history")?;
    app.wait_for_gone("model-test-dialog", Duration::from_secs(5))?;
    check_history(&mut app, &call.id, attempt_label, true)?;
    assert!(requests.is_empty());
    app.press("nav-models")?;
    app.wait_for(&details)?;
    if reply == Reply::Reported {
        let reserved = runtime.test_model(&model, false);
        app.press("Test local-chat")?;
        app.press("models-send")?;
        app.wait_for("Test failed")?;
        assert!(!app.screen().matches(&details)?);
        assert!(!app.screen().matches("model-test-id")?);
        assert!(!app.screen().matches("request-call-history")?);
        drop(reserved);
    }
    app.press("Model test history")?;
    check_history(&mut app, &call.id, attempt_label, false)?;
    assert!(requests.is_empty());
    let after = server.block_on(recorded_calls(runtime));
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, call.id);
    let attempts_after = server.block_on(runtime.call_attempts(call.id.clone()))?;
    assert_eq!(attempts_after.len(), 1);
    assert_eq!(attempts_after[0].id, attempt.id);
    quit(app)?;
    assert!(requests.is_empty());
    Ok(())
}

#[test]
fn a_refused_test_cannot_reuse_reported_metrics_or_a_call_id() -> Result<(), String> {
    check_receipt(Reply::Reported)
}

#[test]
fn estimated_output_is_labeled_and_stays_unknown_in_history() -> Result<(), String> {
    check_receipt(Reply::Estimated)
}

#[test]
fn a_provider_error_has_an_attempt_without_success_metrics() -> Result<(), String> {
    check_receipt(Reply::Failed)
}

#[test]
fn text_with_an_undeclared_tool_fails_but_preserves_reported_usage() -> Result<(), String> {
    check_receipt(Reply::UnexpectedTool)
}

#[test]
fn cancel_after_send_keeps_the_canceled_attempt_without_success_metrics() -> Result<(), String> {
    check_receipt(Reply::Stalled)
}

fn check_tool_request(request: &Value) {
    let tools = request["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["type"], "function");
    let function = &tools[0]["function"];
    assert_eq!(function["name"], "byok_probe");
    let schema = &function["parameters"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["value"]["type"], "integer");
    assert_eq!(schema["required"], json!(["value"]));
}

fn check_image_request(request: &Value) {
    assert!(request.get("tools").is_none());
    assert!(request.get("tool_choice").is_none());
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], "user");
    let parts = messages[0]["content"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["type"], "text");
    let prompt = parts[0]["text"].as_str().unwrap();
    assert!(prompt.contains("four vertical stripes"));
    assert_eq!(parts[1]["type"], "image_url");
    let url = parts[1]["image_url"]["url"].as_str().unwrap();
    assert!(url.starts_with("data:image/png;base64,iVBORw0KGgo"));
}

enum Probe {
    Tool(i64),
    Image,
}

fn check_probe(probe: Probe, status: &str) -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (kind, confirmation, (url, mut requests)) = match probe {
        Probe::Tool(value) => ("tool", "byok_probe", server.block_on(tool_supplier(value))),
        Probe::Image => (
            "image",
            "locally generated PNG",
            server.block_on(image_supplier()),
        ),
    };
    let (_observe, updates) = crate::cursor_app::observations::<u32>();
    let context = EngineContext::default()
        .with(OnceLock::<Arc<Runtime>>::new())
        .with(updates);
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    app.wait_for("overview-add-model")?;
    save_model(&mut app, &url)?;
    let runtime = slot.get().unwrap();
    let model = server.block_on(runtime.snapshot())?.models.remove(0);
    app.press(&format!("models-test-{}", model.id))?;
    app.press(&format!("test-kind-{kind}"))?;
    assert!(label(app.screen(), "test-confirmation")?.contains(confirmation));
    assert!(server.block_on(recorded_calls(runtime)).is_empty());
    assert!(requests.is_empty());
    app.press("models-send")?;
    let details = format!("models-test-details-{}", model.id);
    app.wait_for(&details)?;
    let request = requests.try_recv().unwrap();
    assert!(requests.is_empty());
    assert_eq!(request["model"], "local-chat");
    assert_eq!(request["stream"], true);
    match probe {
        Probe::Tool(_) => check_tool_request(&request),
        Probe::Image => check_image_request(&request),
    }

    let snapshot = server.block_on(runtime.snapshot())?;
    assert!(!snapshot.cursor_enabled && !snapshot.editor_inference_observed);
    let calls = server.block_on(recorded_calls(runtime));
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert!(call.id.starts_with(&format!("model-test-{kind}-")));
    assert_eq!(call.route, "model_test");
    assert_eq!(call.status, status);
    assert_eq!((call.input_tokens, call.output_tokens), (18, 5));
    assert_eq!(call.total_tokens, Some(23));
    let attempts = server.block_on(runtime.call_attempts(call.id.clone()))?;
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.status, status);
    assert_eq!(attempt.send_state, "response_received");
    assert_eq!(attempt.http_status, Some(200));
    assert_eq!(attempt.input_tokens, Some(call.input_tokens));
    assert_eq!(attempt.output_tokens, Some(call.output_tokens));
    assert_eq!(attempt.total_tokens, Some(23));

    app.press(&details)?;
    app.wait_for("attempt-1-status")?;
    assert_eq!(label(app.screen(), "model-test-id")?, call.id);
    if matches!(probe, Probe::Image) {
        assert_eq!(
            label(app.screen(), "model-test-status")?,
            "Image test failed"
        );
        assert_eq!(label(app.screen(), "attempt-1-status")?, "Failed");
        assert_eq!(attempt.error_kind.as_deref(), Some("provider"));
        assert_eq!(call.cache_read_tokens, Some(4));
        assert_eq!(attempt.cache_read_tokens, call.cache_read_tokens);
        assert!(!app.screen().shows("Image test passed"));
    }
    for field in [
        "test-first-event",
        "test-duration",
        "test-output",
        "test-throughput",
    ] {
        assert_eq!(app.screen().matches(field)?, status == "completed");
    }
    app.press("attempt-1-usage")?;
    app.wait_for("attempt-1-output")?;
    assert_eq!(label(app.screen(), "attempt-1-input")?, "18");
    assert_eq!(label(app.screen(), "attempt-1-output")?, "5");
    assert_eq!(label(app.screen(), "attempt-1-total")?, "23");
    app.press("request-call-history")?;
    app.wait_for(&format!("id:call-row-{}", json!(["model_test", call.id])))?;
    assert_eq!(
        app.screen().input_text("calls-search")?,
        Some(call.id.as_str())
    );
    quit(app)?;
    assert!(requests.is_empty());
    Ok(())
}

#[test]
fn tool_test_accepts_the_expected_argument_without_verifying_the_editor() -> Result<(), String> {
    check_probe(Probe::Tool(42), "completed")
}

#[test]
fn tool_test_rejects_the_wrong_argument_and_preserves_usage() -> Result<(), String> {
    check_probe(Probe::Tool(43), "error")
}

#[test]
fn image_test_rejects_a_numeric_reply_and_preserves_usage() -> Result<(), String> {
    check_probe(Probe::Image, "error")
}
