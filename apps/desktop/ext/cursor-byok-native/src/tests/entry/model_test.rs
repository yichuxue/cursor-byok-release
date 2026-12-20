use std::time::Duration;

use axum::{
    Json, Router,
    http::{StatusCode, header::CONTENT_TYPE},
    routing::{MethodRouter, get, post},
};
use nsh_testing::{Headless, Screen};
use serde_json::json;
use tokio::{net::TcpListener, sync::mpsc, time::timeout};

use super::{
    badge_shows_passed, badge_shows_text, launch_desktop, quit, save_model,
    wait_for_test_cancelled, wait_for_test_failed, wait_for_test_passed,
};
use crate::tests::{provider, recorded_calls};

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

fn check_history(app: &mut Headless, call_id: &str, status: &str) -> Result<(), String> {
    let row = format!("id:call-row-{}", json!(["model_test", call_id]));
    app.wait_for(&format!(
        "{row} >> id:call-status-{call_id} >> text:{status}"
    ))?;
    let screen = app.screen();
    for (selector, expected) in [
        ("calls-search-mode", "Exact call ID"),
        ("calls-source", "Model test"),
    ] {
        let field = screen.accessibility(Some(selector))?.unwrap();
        assert_eq!(field.value.as_deref(), Some(expected), "{selector}");
    }
    assert_eq!(screen.input_text("calls-search")?, Some(call_id));
    assert!(!screen.matches("calls-scope")?);
    assert!(!screen.matches("call-attempts-list")?);
    assert!(screen.shows("1–1 of 1"));
    Ok(())
}

fn check_receipt(reply: Reply) -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, mut requests) = server.block_on(supplier(reply));
    let (mut app, runtime) = launch_desktop(&directory)?;
    save_model(&mut app, &url)?;
    let model = server.block_on(runtime.snapshot())?.models.remove(0);
    let status_badge = format!("models-test-status-{}", model.id);
    let stop_button = format!("models-stop-{}", model.id);
    assert!(!app.screen().matches(&format!("id:{status_badge}"))?);
    assert!(requests.is_empty());
    app.press("Test local-chat")?;
    if reply == Reply::Stalled {
        app.wait_for(&stop_button)?;
        assert!(badge_shows_text(app.screen(), &model.id, "Testing…"));
        assert_eq!(app.screen().press_target(&status_badge)?, None);
        server.block_on(async {
            timeout(Duration::from_secs(5), requests.recv())
                .await
                .expect("model test never reached the supplier")
                .unwrap();
        });
        assert_eq!(app.screen().press_target(&status_badge)?, None);
        app.press(&stop_button)?;
    }
    let (status, dialog_statuses, attempt_label, http) = match reply {
        Reply::Reported | Reply::Estimated => (
            "completed",
            &["Test passed", "Passed"][..],
            "Completed",
            "200",
        ),
        Reply::UnexpectedTool => ("error", &["Test failed", "Failed"][..], "Failed", "200"),
        Reply::Failed => ("error", &["Test failed", "Failed"][..], "Failed", "502"),
        Reply::Stalled => (
            "cancelled",
            &["Test canceled", "Canceled"][..],
            "Canceled",
            "—",
        ),
    };
    match reply {
        Reply::Reported | Reply::Estimated => wait_for_test_passed(&mut app, &model.id)?,
        Reply::UnexpectedTool | Reply::Failed => {
            wait_for_test_failed(&mut app, &model.id)?;
            assert!(app.screen().press_target(&status_badge)?.is_some());
            if reply == Reply::UnexpectedTool {
                assert!(!badge_shows_passed(app.screen(), &model.id));
            }
        }
        Reply::Stalled => wait_for_test_cancelled(&mut app, &model.id)?,
    }
    if reply != Reply::Stalled {
        assert_eq!(requests.try_recv(), Ok(()));
    }
    assert!(requests.is_empty());
    let calls = server.block_on(recorded_calls(&runtime));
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
    app.press(&status_badge)?;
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
    let actual_status = label(screen, "model-test-status")?;
    assert!(
        dialog_statuses.contains(&actual_status.as_str()),
        "unexpected model-test-status: {actual_status}"
    );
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
    app.press(&status_badge)?;
    app.wait_for("request-call-history")?;
    app.press("request-call-history")?;
    app.wait_for_gone("model-test-dialog", Duration::from_secs(5))?;
    check_history(&mut app, &call.id, attempt_label)?;
    assert!(requests.is_empty());
    app.press("nav-models")?;
    app.wait_for(&status_badge)?;
    if reply == Reply::Reported {
        let reserved = runtime.test_model(&model);
        app.press("Test local-chat")?;
        wait_for_test_failed(&mut app, &model.id)?;
        assert_eq!(app.screen().press_target(&status_badge)?, None);
        assert!(!app.screen().matches("model-test-dialog")?);
        assert!(!app.screen().matches("model-test-id")?);
        assert!(!app.screen().matches("request-call-history")?);
        drop(reserved);
    }
    assert!(requests.is_empty());
    let after = server.block_on(recorded_calls(&runtime));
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
