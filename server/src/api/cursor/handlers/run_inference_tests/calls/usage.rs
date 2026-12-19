use super::*;
use crate::model::{LlmCallSummary, ProviderType, SendState};

const CHAT: &str = concat!(
    "data: {\"usage\":{\"prompt_tokens\":7,\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
);
const RESPONSES: &str = concat!(
    "data: {\"type\":\"response.in_progress\",\"response\":{\"usage\":{\"input_tokens\":7,\"input_tokens_details\":{\"cached_tokens\":2}}}}\n\n",
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
);
const MESSAGES: &str = concat!(
    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":2}}}\n\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
);

async fn recorded_call(
    protocol: ProviderType,
    data: String,
    cancelled: bool,
) -> (LlmCallSummary, Option<i32>, usize) {
    let (model_type, endpoint) = protocol.channel_endpoint().unwrap();
    let path = match protocol {
        ProviderType::Anthropic => "/v1/messages",
        _ => endpoint,
    };
    let supplier = Router::new().route(
        path,
        post(move || async move {
            let stream = async_stream::stream! {
                yield Ok::<_, std::convert::Infallible>(data);
                if cancelled { std::future::pending::<()>().await; }
            };
            Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(stream))
                .unwrap()
        }),
    );
    let gateway = Gateway::with_model(
        supplier,
        ModelConfigInput {
            model_type,
            openai_endpoint: endpoint.into(),
            ..model_input()
        },
    )
    .await;
    let mut stream = gateway.begin("usage").await;
    gateway.send("usage", 1, invoke("original")).await;
    if cancelled {
        assert_eq!(first_text(&mut stream).await, "hello");
        gateway.send("usage", 2, cancel("original")).await;
    }
    let mut reports = 0;
    let code = loop {
        match next_message(&mut stream).await.message.unwrap() {
            Server::InvocationResponse(response) => match response.response.unwrap().response {
                Some(Part::Usage(_)) => reports += 1,
                Some(Part::ExtendedUsage(_)) => {
                    panic!("{protocol} did not report every required extended usage field")
                }
                _ => {}
            },
            Server::InvocationEnd(end) => break end.error.map(|error| error.code),
            _ => panic!("unexpected response for {protocol}"),
        }
    };
    gateway
        .send(
            "usage",
            if cancelled { 3 } else { 2 },
            Client::FinishRun(Default::default()),
        )
        .await;
    assert_stream_finished(&mut stream).await;
    let mut calls = gateway.control.calls(10).await.unwrap();
    assert_eq!(calls.len(), 1);
    let call = calls.remove(0).call;
    assert_eq!(call.send_state, SendState::ResponseReceived);
    (call, code, reports)
}

fn assert_partial(call: &LlmCallSummary) {
    assert_eq!(call.input_tokens, Some(7), "{}", call.provider_type);
    assert_eq!(call.cache_read_tokens, Some(2));
    assert_eq!(call.cache_write_tokens, None);
    assert_eq!(call.output_tokens, None);
    assert_eq!(call.total_tokens, None);
    assert_eq!(call.reasoning_tokens, None);
    assert_eq!(call.estimated_cost_usd, None);
    assert_eq!(call.finish_reason, None);
}

#[tokio::test]
async fn cancelled_calls_keep_partial_usage_without_completing() {
    for (protocol, data) in [
        (ProviderType::OpenAiChat, CHAT),
        (ProviderType::OpenAiResponses, RESPONSES),
        (ProviderType::Anthropic, MESSAGES),
    ] {
        let (call, code, reports) = recorded_call(protocol, data.into(), true).await;
        assert_eq!((code, reports), (Some(1), 0), "{protocol}");
        assert_eq!(call.status, "cancelled");
        assert_partial(&call);
    }
}

#[tokio::test]
async fn partial_usage_and_item_completion_are_not_a_terminal_frame() {
    for (protocol, data, item) in [
        (
            ProviderType::OpenAiChat,
            CHAT,
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        ),
        (
            ProviderType::OpenAiResponses,
            RESPONSES,
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\"}}\n\n",
        ),
        (
            ProviderType::Anthropic,
            MESSAGES,
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        ),
    ] {
        let (call, code, reports) = recorded_call(protocol, [data, item].concat(), false).await;
        assert_eq!((code, reports), (Some(13), 0), "{protocol}");
        assert_eq!(call.status, "error");
        assert_partial(&call);
    }
}

#[tokio::test]
async fn failure_frames_keep_usage_from_the_same_frame() {
    for (protocol, data) in [
        (ProviderType::OpenAiChat, "data: {\"error\":{},\"usage\":{\"prompt_tokens\":7,\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\n"),
        (ProviderType::OpenAiResponses, "data: {\"type\":\"response.failed\",\"response\":{\"usage\":{\"input_tokens\":7,\"input_tokens_details\":{\"cached_tokens\":2}}}}\n\n"),
        (ProviderType::Anthropic, "data: {\"type\":\"error\",\"error\":{},\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":2}}\n\n"),
    ] {
        let (call, code, reports) = recorded_call(protocol, data.into(), false).await;
        assert_eq!((code, reports), (Some(13), 0), "{protocol}");
        assert_eq!(call.status, "error");
        assert_partial(&call);
    }
}

#[tokio::test]
async fn upstream_errors_take_precedence_over_success_markers() {
    for (protocol, data, failure) in [
        (
            ProviderType::OpenAiChat,
            CHAT,
            "event: error\ndata: [DONE]\n\n",
        ),
        (
            ProviderType::OpenAiResponses,
            RESPONSES,
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"failed\"}}\n\n",
        ),
        (
            ProviderType::Anthropic,
            MESSAGES,
            "event: error\ndata: {\"type\":\"message_stop\"}\n\n",
        ),
    ] {
        let (call, code, reports) = recorded_call(protocol, [data, failure].concat(), false).await;
        assert_eq!((code, reports), (Some(13), 0), "{protocol}");
        assert_eq!(call.status, "error");
        assert_partial(&call);
    }
}

#[tokio::test]
async fn refused_filtered_and_paused_outputs_never_become_successful_completions() {
    let chat_end = "data: {\"usage\":{\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
    let messages_end = "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3}}\n\ndata: {\"type\":\"message_stop\"}\n\n";
    let response_end = "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"output_tokens\":3}}}\n\n";
    for (protocol, start, refusal, end) in [
        (ProviderType::OpenAiChat, CHAT, "data: {\"choices\":[{\"finish_reason\":\"error\"}]}\n\n", chat_end),
        (ProviderType::OpenAiChat, CHAT, "data: {\"choices\":[{\"finish_reason\":\"stop\",\"error\":{\"message\":\"private reason\"}}]}\n\n", chat_end),
        (ProviderType::OpenAiChat, CHAT, "data: {\"choices\":[{\"finish_reason\":\"content_filter\"}]}\n\n", chat_end),
        (ProviderType::OpenAiChat, CHAT, "data: {\"choices\":[{\"delta\":{\"refusal\":\"private reason\"},\"finish_reason\":\"stop\"}]}\n\n", chat_end),
        (ProviderType::Anthropic, MESSAGES, "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"}}\n\n", messages_end),
        (ProviderType::Anthropic, MESSAGES, "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"pause_turn\"}}\n\n", messages_end),
        (ProviderType::OpenAiResponses, RESPONSES, "data: {\"type\":\"response.refusal.delta\",\"delta\":\"private reason\"}\n\n", response_end),
        (ProviderType::OpenAiResponses, RESPONSES, "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"refusal\"}]}}\n\n", response_end),
        (ProviderType::OpenAiResponses, RESPONSES, "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"output_tokens\":3},\"output\":[{\"content\":[{\"type\":\"refusal\"}]}]}}\n\n", ""),
        (ProviderType::OpenAiResponses, RESPONSES, "data: {\"type\":\"response.incomplete\",\"response\":{\"usage\":{\"output_tokens\":3},\"incomplete_details\":{\"reason\":\"content_filter\"}}}\n\n", ""),
    ] {
        let data = [start, refusal, end].concat();
        let (call, code, reports) = recorded_call(protocol, data, false).await;
        assert_eq!((code, reports), (Some(13), 0), "{refusal}");
        assert_eq!(call.status, "error");
        assert_eq!(call.finish_reason, None);
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.output_tokens, Some(3));
        assert!(!call.error_message.unwrap().contains("private reason"));
    }
}

#[tokio::test]
async fn completed_partial_usage_stays_in_history_without_fabricated_cursor_counts() {
    for (protocol, data, total) in [
        (
            ProviderType::OpenAiChat,
            format!("{CHAT}data: {{\"usage\":{{\"total_tokens\":12}}}}\n\ndata: [DONE]\n\n"),
            Some(12),
        ),
        (
            ProviderType::OpenAiResponses,
            format!("{RESPONSES}data: {{\"type\":\"response.completed\"}}\n\n"),
            None,
        ),
        (
            ProviderType::Anthropic,
            format!("{MESSAGES}data: {{\"type\":\"message_stop\"}}\n\n"),
            None,
        ),
    ] {
        let (call, code, reports) = recorded_call(protocol, data, false).await;
        assert_eq!((code, reports), (None, 0), "{protocol}");
        assert_eq!(call.status, "completed");
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.output_tokens, None);
        assert_eq!(call.total_tokens, total);
        assert_eq!(call.estimated_cost_usd, None);
    }
}

#[tokio::test]
async fn completed_streams_merge_usage_once_and_preserve_reported_zero() {
    for (protocol, data, terminal, reason, total) in [
        (ProviderType::OpenAiChat, CHAT, "data: {\"usage\":{\"completion_tokens\":0}}\n\ndata: [DONE]\n\n", "stop", 7),
        (ProviderType::OpenAiResponses, RESPONSES, "data: {\"type\":\"response.incomplete\",\"response\":{\"usage\":{\"output_tokens\":0}}}\n\n", "length", 7),
        (ProviderType::Anthropic, MESSAGES, "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":0}}\n\ndata: {\"type\":\"message_stop\"}\n\n", "stop", 9),
    ] {
        let (call, code, reports) = recorded_call(protocol, [data, terminal].concat(), false).await;
        assert_eq!((code, reports), (None, 1), "{protocol}");
        assert_eq!(call.status, "completed");
        assert_eq!(call.finish_reason.as_deref(), Some(reason));
        assert_eq!(call.input_tokens, Some(7));
        assert_eq!(call.cache_read_tokens, Some(2));
        assert_eq!(call.output_tokens, Some(0));
        assert_eq!(call.total_tokens, Some(total));
        assert!(call.estimated_cost_usd.is_some());
    }
}

#[tokio::test]
async fn empty_usage_objects_do_not_create_reports() {
    for (protocol, data) in [
        (ProviderType::OpenAiChat, "data: {\"usage\":{}}\n\ndata: [DONE]\n\n"),
        (ProviderType::OpenAiResponses, "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{}}}\n\n"),
        (ProviderType::Anthropic, "data: {\"type\":\"message_start\",\"message\":{\"usage\":{}}}\n\ndata: {\"type\":\"message_stop\"}\n\n"),
    ] {
        let (call, code, reports) = recorded_call(protocol, data.into(), false).await;
        assert_eq!((code, reports), (None, 0), "{protocol}");
        assert!(call.usage.is_none());
        assert!(call.estimated_cost_usd.is_none());
    }
}
