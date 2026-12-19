use super::*;
use crate::model::LlmCallSummary;

const LIMIT: usize = 64 * 1024;

fn text_frame(text: &str) -> String {
    let chunk = serde_json::json!({"choices":[{"delta":{"content":text}}]});
    format!("data: {chunk}\n\n")
}

async fn gateway(frames: String, hold: bool) -> Gateway {
    Gateway::new(Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            let stream = async_stream::stream! {
                yield Ok::<_, std::convert::Infallible>(frames);
                if hold { std::future::pending::<()>().await; }
            };
            Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(stream))
                .unwrap()
        }),
    ))
    .await
}

async fn recorded_call(gateway: &Gateway) -> LlmCallSummary {
    let mut calls = gateway.control.calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    let row = calls.pop().unwrap();
    assert_eq!(row.route, "model_test");
    let call = row.call;
    let attempts = gateway.control.call_attempts(&call.call_id).await.unwrap();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.status, call.status);
    assert_eq!(attempt.error_kind, call.error_kind);
    assert_eq!(attempt.finish_reason, call.finish_reason);
    assert_eq!(attempt.input_tokens, call.input_tokens);
    assert_eq!(attempt.output_tokens, call.output_tokens);
    assert_eq!(attempt.estimated_cost_usd, call.estimated_cost_usd);
    assert!(call.duration_ms.is_some());
    call
}

#[tokio::test]
async fn the_byte_limit_accepts_a_complete_multibyte_character_but_rejects_one_byte_more() {
    let suffix = "界";
    for extra in [0, 1] {
        let prefix = "a".repeat(LIMIT - suffix.len() + extra);
        let frames = [text_frame(&prefix), text_frame(suffix), END.into()].concat();
        let gateway = gateway(frames, false).await;
        let result = gateway
            .control
            .test_model_with_cancel(&gateway.model, CancellationToken::new())
            .await;
        let call = recorded_call(&gateway).await;
        assert_eq!(call.input_tokens, Some(3));
        assert_eq!(call.output_tokens, Some(1));
        assert_eq!(call.finish_reason.as_deref(), Some("stop"));
        if extra == 0 {
            assert_eq!(result.unwrap().output, prefix + suffix);
            assert_eq!(call.status, "completed");
        } else {
            assert!(matches!(result, Err(crate::Error::Provider(_))));
            assert_eq!(call.status, "error");
            assert_eq!(call.error_kind.as_deref(), Some("provider"));
        }
    }
}

#[tokio::test]
async fn thinking_whitespace_and_tool_calls_without_visible_text_fail_at_done() {
    for (delta, reason) in [
        (serde_json::json!({"content":" \t\n　"}), "stop"),
        (serde_json::json!({"reasoning_content":"thinking"}), "stop"),
        (
            serde_json::json!({"tool_calls":[{"id":"call-1","index":0,
                "function":{"name":"lookup","arguments":"{}"}}]}),
            "tool_use",
        ),
    ] {
        let frame = serde_json::json!({"choices":[{"delta":delta}]});
        let gateway = gateway(format!("data: {frame}\n\n{END}"), false).await;
        let result = gateway
            .control
            .test_model_with_cancel(&gateway.model, CancellationToken::new())
            .await;
        assert!(matches!(result, Err(crate::Error::Provider(_))), "{frame}");
        let call = recorded_call(&gateway).await;
        assert_eq!(call.status, "error");
        assert_eq!(call.error_kind.as_deref(), Some("provider"));
        assert_eq!(call.finish_reason.as_deref(), Some(reason));
        assert_eq!(call.output_tokens, Some(1));
        assert!(call.ttfr_ms.is_some());
        assert_eq!(call.ttft_ms, None);
    }
}

#[tokio::test]
async fn text_tests_reject_unrequested_tools_or_truncation_but_keep_reported_usage() {
    let tool = serde_json::json!({"choices":[{"delta":{"tool_calls":[{"id":"call-1","index":0,
        "function":{"name":"lookup","arguments":"{}"}}]}}]});
    for (frames, reason) in [
        (format!("{TEXT}data: {tool}\n\n{END}"), "tool_use"),
        (
            format!("{TEXT}{}", END.replace("stop", "tool_calls")),
            "tool_use",
        ),
        (format!("{TEXT}{}", END.replace("stop", "length")), "length"),
    ] {
        let gateway = gateway(frames, false).await;
        let result = gateway
            .control
            .test_model_with_cancel(&gateway.model, CancellationToken::new())
            .await;
        assert!(matches!(result, Err(crate::Error::Provider(_))), "{reason}");
        let call = recorded_call(&gateway).await;
        assert_eq!(call.status, "error");
        assert_eq!(call.error_kind.as_deref(), Some("provider"));
        assert_eq!(call.finish_reason.as_deref(), Some(reason));
        assert_eq!(call.input_tokens, Some(3));
        assert_eq!(call.output_tokens, Some(1));
        assert!(call.ttft_ms.is_some());
    }
}

#[tokio::test]
async fn only_unreported_output_tokens_are_estimated_and_never_written_to_the_call() {
    for reported in [Some(0), Some(2), None] {
        let mut frames = text_frame(" one t");
        if let Some(tokens) = reported {
            frames.push_str("data: {\"usage\":{\"completion_tokens\":9}}\n\n");
            let update = serde_json::json!({"usage":{"completion_tokens":tokens}});
            frames.push_str(&format!("data: {update}\n\n"));
        }
        frames.push_str(&text_frame("wo 三  "));
        frames.push_str(concat!(
            "data: {\"usage\":{\"prompt_tokens\":5}}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ));
        let gateway = gateway(frames, false).await;
        let result = gateway
            .control
            .test_model_with_cancel(&gateway.model, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result.output, "one two 三");
        assert_eq!(result.output_tokens, reported.unwrap_or(3) as u64);
        assert_eq!(result.tokens_estimated, reported.is_none());
        if reported == Some(0) {
            assert_eq!(result.tokens_per_second, 0.0);
        }
        let call = recorded_call(&gateway).await;
        assert_eq!(call.status, "completed");
        assert_eq!(call.input_tokens, Some(5));
        assert_eq!(call.output_tokens, reported);
        if reported.is_none() {
            assert_eq!(call.estimated_cost_usd, None);
        }
    }
}

#[tokio::test]
async fn cancellation_after_oversize_text_still_wins_before_done() {
    let frames = format!(
        "{}data: {{\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":2}}}}\n\n{TEXT}",
        text_frame(&" ".repeat(LIMIT + 1))
    );
    let gateway = gateway(frames, true).await;
    let cancellation = CancellationToken::new();
    let test = gateway
        .control
        .test_model_with_cancel(&gateway.model, cancellation.clone());
    let (result, ()) = tokio::join!(test, async {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if let Some(row) = gateway.control.calls(1).await.unwrap().first() {
                    assert_eq!(row.call.status, "running");
                    if row.call.ttft_ms.is_some() {
                        break;
                    }
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        cancellation.cancel();
    });
    assert!(matches!(result, Err(crate::Error::Cancelled)));
    let call = recorded_call(&gateway).await;
    assert_eq!(call.status, "cancelled");
    assert_eq!(call.error_kind, None);
    assert_eq!(call.finish_reason, None);
    assert_eq!(call.input_tokens, Some(3));
    assert_eq!(call.output_tokens, Some(2));
}
