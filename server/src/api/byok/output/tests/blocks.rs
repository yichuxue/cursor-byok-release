use std::{collections::HashSet, time::Duration};

use axum::body::to_bytes;
use futures_util::{stream, StreamExt};
use serde_json::{json, Value};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{complete, projected, protocol, streamed, Error, Protocol};
use crate::{
    api::byok::output::{Output, MAX_BLOCKS, MAX_OUTPUT_BYTES},
    calls::Execution,
    model::{gemini, ModelInvocation, Usage},
    provider::{FinishReason, ModelEvent, Provider, ProviderStream},
};

struct Script(Vec<ModelEvent>);

impl Provider for Script {
    fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
        let events = stream::iter(self.0.clone().into_iter().map(Ok));
        if matches!(self.0.last(), Some(ModelEvent::Done(_))) {
            Box::pin(events)
        } else {
            Box::pin(events.chain(stream::pending()))
        }
    }
}

impl Script {
    fn call(&self) -> Execution {
        let request = protocol::parse(
            Protocol::Chat,
            &json!({"model":"local", "messages":[{"role":"user", "content":"test"}]}),
        )
        .unwrap()
        .request;
        projected(self, request, CancellationToken::new()).1
    }

    async fn sse(&self, protocol: Protocol) -> String {
        let response = streamed(
            protocol,
            self.call(),
            "fixture".into(),
            "local".into(),
            Output::default(),
            false,
        );
        let bytes = timeout(
            Duration::from_secs(2),
            to_bytes(response.into_body(), 65536),
        )
        .await
        .unwrap()
        .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }
}

fn tool(index: usize, id: &str) -> ModelEvent {
    ModelEvent::ToolCallStart {
        index,
        call_id: id.into(),
        name: "lookup".into(),
    }
}

fn arguments(index: usize, text: &str) -> ModelEvent {
    ModelEvent::ToolCallArgumentsDelta {
        index,
        delta: text.into(),
    }
}

async fn interleaved(protocol: Protocol) -> (Value, Vec<Value>) {
    let signatures = [("first".into(), json!("c2ln"))].into_iter().collect();
    let script = Script(vec![
        ModelEvent::ProviderReplayState(gemini::tools::replay(signatures)),
        tool(usize::MAX, "first"),
        arguments(usize::MAX, r#"{"key":"#),
        ModelEvent::TextStart,
        ModelEvent::TextDelta("甲".into()),
        ModelEvent::TextEnd,
        ModelEvent::TextStart,
        ModelEvent::TextDelta("乙".into()),
        tool(4, "second"),
        arguments(4, "{}"),
        ModelEvent::ToolCallEnd { index: 4 },
        arguments(usize::MAX, "1}"),
        ModelEvent::ToolCallEnd { index: usize::MAX },
        ModelEvent::TextEnd,
        ModelEvent::TextDelta("丙".into()),
        ModelEvent::Usage(Usage {
            output_tokens: Some(7),
            ..Usage::default()
        }),
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let full = complete(
        protocol,
        script.call(),
        "fixture",
        "local",
        Output::default(),
    )
    .await
    .unwrap()
    .0;
    let body = script.sse(protocol).await;
    assert!(!body.contains("event: error"));
    let events = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).unwrap())
        .collect();
    (full, events)
}

#[tokio::test]
async fn unscoped_usage_merges_partial_reports_before_emitting_json_and_sse() {
    let script = Script(vec![
        ModelEvent::Usage(Usage {
            input_tokens: Some(7),
            total_tokens: Some(9),
            ..Default::default()
        }),
        ModelEvent::Usage(Usage {
            output_tokens: Some(2),
            ..Default::default()
        }),
        ModelEvent::Usage(Usage {
            output_tokens: Some(0),
            ..Default::default()
        }),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let protocol = Protocol::Chat;
    let full = complete(
        protocol,
        script.call(),
        "fixture",
        "local",
        Output::default(),
    )
    .await
    .unwrap()
    .0;
    let expected = json!({"prompt_tokens":7,"completion_tokens":0,"total_tokens":7});
    assert_eq!(full["usage"], expected);
    let body = script.sse(protocol).await;
    let reports: Vec<_> = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str::<Value>(data).unwrap())
        .filter_map(|event| event.get("usage").cloned())
        .collect();
    assert_eq!(reports, [expected]);
}

#[tokio::test]
async fn response_deltas_and_items_keep_their_position_until_the_final_snapshot() {
    let (full, events) = interleaved(Protocol::Responses).await;
    let items = full["output"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    assert_eq!(items[0]["call_id"], "first");
    assert_eq!(items[0]["arguments"], r#"{"key":1}"#);
    assert_eq!(items[3]["call_id"], "second");
    assert_eq!(items[3]["arguments"], "{}");
    assert_eq!(full["output_text"], "甲乙丙");
    assert_eq!(full["usage"]["output_tokens"], 7);
    let mut ids = HashSet::new();
    let mut open = HashSet::new();
    let mut fragments = vec![String::new(); items.len()];
    for event in &events {
        let Some(index) = event["output_index"].as_u64() else {
            continue;
        };
        let index = index as usize;
        match event["type"].as_str().unwrap() {
            "response.output_item.added" => {
                assert_eq!(index, ids.len());
                assert!(open.insert(index));
                assert!(ids.insert(event["item"]["id"].as_str().unwrap()));
                assert_eq!(event["item"]["id"], items[index]["id"]);
            }
            "response.output_item.done" => {
                assert!(open.remove(&index));
                assert_eq!(event["item"], items[index]);
            }
            _ => {
                assert!(open.contains(&index));
                assert_eq!(event["item_id"], items[index]["id"]);
                if let Some(delta) = event["delta"].as_str() {
                    fragments[index].push_str(delta);
                }
            }
        }
    }
    assert!(open.is_empty());
    assert_eq!(fragments, [r#"{"key":1}"#, "甲", "乙", "{}", "丙"]);
    assert_eq!(events.last().unwrap()["response"], full);
}

#[tokio::test]
async fn messages_serialize_parallel_tools_and_reopen_each_text_block_once() {
    let (full, events) = interleaved(Protocol::Messages).await;
    let expected = json!([
        {"type":"tool_use","name":"lookup","id":"first","input":{"key":1}},
        {"type":"text","text":"甲"}, {"type":"text","text":"乙"},
        {"type":"tool_use","name":"lookup","id":"second","input":{}},
        {"type":"text","text":"丙"}
    ]);
    assert_eq!(full["content"], expected);
    let mut content = Vec::new();
    let mut open = None;
    let mut data = String::new();
    for event in &events {
        if let Some(index) = event["index"].as_u64() {
            assert_eq!(index as usize, content.len());
        }
        match event["type"].as_str().unwrap() {
            "content_block_start" => {
                assert!(open.replace(event["content_block"].clone()).is_none());
            }
            "content_block_delta" => {
                assert!(open.is_some());
                let delta = &event["delta"];
                data.push_str(
                    delta["text"]
                        .as_str()
                        .or_else(|| delta["partial_json"].as_str())
                        .unwrap(),
                );
            }
            "content_block_stop" => {
                let mut block = open.take().unwrap();
                if block["type"] == "text" {
                    block["text"] = json!(data);
                } else {
                    block["input"] = serde_json::from_str(&data).unwrap();
                }
                data.clear();
                content.push(block);
            }
            "message_delta" => {
                assert!(open.is_none());
                assert_eq!(event["usage"], full["usage"]);
            }
            _ => {}
        }
    }
    assert_eq!(Value::Array(content), expected);
    assert_eq!(events.last().unwrap()["type"], "message_stop");
}

#[tokio::test]
async fn chat_indexes_only_tools_in_first_seen_order_and_keeps_signatures() {
    let (full, events) = interleaved(Protocol::Chat).await;
    let message = &full["choices"][0]["message"];
    assert_eq!(message["content"], "甲乙丙");
    let mut calls = Vec::<Value>::new();
    let mut text = String::new();
    for event in &events {
        let delta = &event["choices"][0]["delta"];
        if let Some(content) = delta["content"].as_str() {
            text.push_str(content);
        }
        if let Some(call) = delta.pointer("/tool_calls/0") {
            let index = call["index"].as_u64().unwrap() as usize;
            if call["id"].is_string() {
                assert_eq!(index, calls.len());
                let mut start = call.clone();
                start.as_object_mut().unwrap().remove("index");
                calls.push(start);
            } else {
                let current = calls[index]["function"]["arguments"].as_str().unwrap();
                let delta = call["function"]["arguments"].as_str().unwrap();
                calls[index]["function"]["arguments"] = json!(format!("{current}{delta}"));
            }
        }
    }
    assert_eq!(text, "甲乙丙");
    assert_eq!(calls[0]["id"], "first");
    assert_eq!(
        calls[0]["extra_content"]["google"]["thought_signature"],
        "c2ln"
    );
    assert_eq!(calls[1]["id"], "second");
    assert_eq!(Value::Array(calls), message["tool_calls"]);
    assert_eq!(events.last().unwrap()["usage"], full["usage"]);
}

#[tokio::test]
async fn first_text_delta_is_readable_while_the_provider_is_still_open() {
    for protocol in [Protocol::Chat, Protocol::Responses, Protocol::Messages] {
        let script = Script(vec![ModelEvent::TextDelta("visible".into())]);
        let response = streamed(
            protocol,
            script.call(),
            "fixture".into(),
            "local".into(),
            Output::default(),
            false,
        );
        let mut chunks = response.into_body().into_data_stream();
        timeout(Duration::from_secs(2), async {
            loop {
                let chunk = chunks.next().await.unwrap().unwrap();
                if std::str::from_utf8(&chunk).unwrap().contains("visible") {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_provider_content_index_already_including_text_is_not_offset_twice() {
    let script = Script(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("before".into()),
        ModelEvent::TextEnd,
        tool(1, "lookup"),
        arguments(1, "{}"),
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    for (protocol, field) in [
        (Protocol::Responses, "output_index"),
        (Protocol::Messages, "index"),
    ] {
        let body = script.sse(protocol).await;
        let positions = body
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str::<Value>(data).unwrap())
            .filter_map(|event| event[field].as_u64())
            .collect::<Vec<_>>();
        assert!(positions.starts_with(&[0, 0, 0]));
        assert!(positions.ends_with(&[1, 1, 1]));
        assert!(positions.is_sorted());
    }
}

#[tokio::test]
async fn ambiguous_blocks_terminate_once_without_a_success_marker() {
    for invalid in [
        vec![ModelEvent::TextStart, ModelEvent::TextStart],
        vec![tool(2, "first"), tool(2, "second")],
        vec![tool(2, "first"), tool(7, "first")],
        vec![arguments(5, "unknown")],
        vec![
            tool(2, "first"),
            ModelEvent::ToolCallEnd { index: 2 },
            arguments(2, "late"),
        ],
    ] {
        let mut script = Script(invalid);
        script.0.push(ModelEvent::Done(FinishReason::Stop));
        for protocol in [Protocol::Chat, Protocol::Responses, Protocol::Messages] {
            let result = complete(
                protocol,
                script.call(),
                "fixture",
                "local",
                Output::default(),
            )
            .await;
            assert!(matches!(result, Err(Error::Provider(_))));
            let body = script.sse(protocol).await;
            assert_eq!(body.matches("event: error").count(), 1);
            for terminal in ["[DONE]", "response.completed", "message_stop"] {
                assert!(!body.contains(terminal));
            }
        }
    }
}

#[test]
fn projection_limits_include_the_boundary_and_do_not_depend_on_source_indexes() {
    let mut output = Output::default();
    let protocol = Protocol::Responses;
    for _ in 0..MAX_BLOCKS {
        output.update(protocol, ModelEvent::TextStart).unwrap();
        output.update(protocol, ModelEvent::TextEnd).unwrap();
    }
    assert!(output.update(protocol, ModelEvent::TextStart).is_err());
    let mut output = Output::default();
    output.update(protocol, tool(usize::MAX, "name")).unwrap();
    output.reserve(MAX_OUTPUT_BYTES - output.bytes - 2).unwrap();
    output
        .update(protocol, arguments(usize::MAX, "{}"))
        .unwrap();
    assert!(output.update(protocol, arguments(usize::MAX, "!")).is_err());
}
