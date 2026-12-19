use std::convert::Infallible;

use axum::response::{
    sse::{Event, KeepAlive, Sse},
    IntoResponse, Response,
};
use serde_json::{json, Value};

use super::{
    chat_finish_reason, messages_stop_reason, Block, Execution, FinishReason, Output, Protocol,
};

pub(in crate::api::byok) fn streamed(
    protocol: Protocol,
    mut call: Execution,
    id: String,
    model: String,
    mut output: Output,
    redact_errors: bool,
) -> Response {
    let events = async_stream::stream! {
        let mut progress = Vec::new();
        let mut next_message = 0;
        for event in start(protocol, &id, &model) {
            yield Ok::<Event, Infallible>(event);
        }
        loop {
            let (changed, finish) = match call.next(|event| output.update(protocol, event)).await {
                Ok(result) => result,
                Err(crate::Error::Cancelled) => return,
                Err(error) => {
                    let message = if redact_errors { "model request failed".into() } else { error.to_string() };
                    yield Ok(Event::default().event("error").data(json!({"error":{"message":message,"type":"upstream_error"}}).to_string()));
                    return;
                }
            };
            if changed.is_empty() && finish.is_none() {
                continue;
            }
            progress.resize_with(output.blocks.len(), Progress::default);
            let pending = match protocol {
                Protocol::Messages => next_message..output.blocks.len(),
                Protocol::Chat | Protocol::Responses => changed,
            };
            for index in pending {
                for event in progress[index].emit(protocol, &output, index, &id, &model) {
                    yield Ok(event);
                }
                if matches!(protocol, Protocol::Messages) {
                    if !output.blocks[index].closed {
                        break;
                    }
                    next_message += 1;
                }
            }
            if let Some(completion) = finish {
                output.usage = completion.usage.or(output.usage);
                for event in end(protocol, &output, &id, &model, completion.reason) {
                    yield Ok(event);
                }
                return;
            }
        }
    };
    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn typed(kind: &'static str, mut data: Value) -> Event {
    data["type"] = Value::from(kind);
    Event::default().event(kind).data(data.to_string())
}

fn chat_chunk(id: &str, model: &str, delta: Value, finish: Value) -> Value {
    json!({"id":id,"object":"chat.completion.chunk","created":0,"model":model,
        "choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
}

fn start(protocol: Protocol, id: &str, model: &str) -> Vec<Event> {
    match protocol {
        Protocol::Chat => vec![Event::default()
            .data(chat_chunk(id, model, json!({"role":"assistant"}), Value::Null).to_string())],
        Protocol::Responses => ["response.created", "response.in_progress"]
            .map(|kind| {
                typed(
                    kind,
                    json!({"response":{"id":id,"status":"in_progress","model":model}}),
                )
            })
            .into(),
        Protocol::Messages => vec![typed(
            "message_start",
            json!({"message":{
            "id":id,"type":"message","role":"assistant","model":model,"content":[],"usage":null}}),
        )],
    }
}

#[derive(Default)]
struct Progress {
    emitted: Option<usize>,
    closed: bool,
}

impl Progress {
    fn emit(
        &mut self,
        protocol: Protocol,
        output: &Output,
        index: usize,
        id: &str,
        model: &str,
    ) -> Vec<Event> {
        if self.closed {
            return Vec::new();
        }
        let block = &output.blocks[index];
        let opening = self.emitted.is_none();
        let delta = &block.data[self.emitted.unwrap_or_default()..];
        self.emitted = Some(block.data.len());
        self.closed = block.closed;
        match protocol {
            Protocol::Chat => {
                let mut events = Vec::new();
                let chunk = |value| {
                    Event::default()
                        .event("message")
                        .data(chat_chunk(id, model, value, Value::Null).to_string())
                };
                if let Some(tool) = &block.tool {
                    if opening {
                        let mut call = tool.chat("", output);
                        call["index"] = json!(tool.chat_index);
                        events.push(chunk(json!({"tool_calls":[call]})));
                    }
                    if !delta.is_empty() {
                        events.push(chunk(json!({"tool_calls":[{"index":tool.chat_index,"function":{"arguments":delta}}]})));
                    }
                } else if !delta.is_empty() {
                    events.push(chunk(json!({"content":delta})));
                }
                events
            }
            Protocol::Responses => response_events(block, opening, delta, id, index),
            Protocol::Messages => message_events(block, opening, delta, index),
        }
    }
}

fn response_events(
    block: &Block,
    opening: bool,
    delta: &str,
    id: &str,
    index: usize,
) -> Vec<Event> {
    let mut events = Vec::new();
    let item_id = block.item_id(id, index);
    if opening {
        events.push(typed(
            "response.output_item.added",
            json!({"output_index":index,"item":block.response_item(id, index, false)}),
        ));
        if block.tool.is_none() {
            events.push(typed(
                "response.content_part.added",
                json!({"output_index":index,"item_id":item_id,
                    "content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}),
            ));
        }
    }
    if !delta.is_empty() {
        let mut payload = json!({"output_index":index,"item_id":item_id,"delta":delta});
        let kind = if block.tool.is_some() {
            "response.function_call_arguments.delta"
        } else {
            payload["content_index"] = json!(0);
            "response.output_text.delta"
        };
        events.push(typed(kind, payload));
    }
    if block.closed {
        if block.tool.is_some() {
            events.push(typed(
                "response.function_call_arguments.done",
                json!({"output_index":index,"item_id":item_id,"arguments":block.data}),
            ));
        } else {
            events.push(typed(
                "response.output_text.done",
                json!({"output_index":index,"item_id":item_id,"content_index":0,"text":block.data}),
            ));
            events.push(typed(
                "response.content_part.done",
                json!({"output_index":index,"item_id":item_id,
                    "content_index":0,"part":{"type":"output_text","text":block.data,"annotations":[]}}),
            ));
        }
        events.push(typed(
            "response.output_item.done",
            json!({"output_index":index,"item":block.response_item(id, index, true)}),
        ));
    }
    events
}

fn message_events(block: &Block, opening: bool, delta: &str, index: usize) -> Vec<Event> {
    let mut events = Vec::new();
    if opening {
        events.push(typed(
            "content_block_start",
            json!({"index":index,"content_block":block.message_block(false)}),
        ));
    }
    if !delta.is_empty() {
        let data = if block.tool.is_some() {
            json!({"type":"input_json_delta","partial_json":delta})
        } else {
            json!({"type":"text_delta","text":delta})
        };
        events.push(typed(
            "content_block_delta",
            json!({"index":index,"delta":data}),
        ));
    }
    if block.closed {
        events.push(typed("content_block_stop", json!({"index":index})));
    }
    events
}

fn end(
    protocol: Protocol,
    output: &Output,
    id: &str,
    model: &str,
    reason: FinishReason,
) -> Vec<Event> {
    match protocol {
        Protocol::Chat => {
            let finish = chat_chunk(id, model, json!({}), json!(chat_finish_reason(reason)));
            let mut events = vec![Event::default().event("message").data(finish.to_string())];
            if output.usage.is_some() {
                let usage = json!({"id":id,"object":"chat.completion.chunk","created":0,"model":model,
                    "choices":[],"usage":output.usage_json(protocol)});
                events.push(Event::default().event("message").data(usage.to_string()));
            }
            events.push(Event::default().data("[DONE]"));
            events
        }
        Protocol::Responses => {
            let kind = if reason == FinishReason::Length {
                "response.incomplete"
            } else {
                "response.completed"
            };
            vec![typed(
                kind,
                json!({"response":output.json(protocol,id,model,reason)}),
            )]
        }
        Protocol::Messages => vec![
            typed(
                "message_delta",
                json!({"delta":{"stop_reason":messages_stop_reason(reason),
                    "stop_sequence":null},"usage":output.usage_json(protocol)}),
            ),
            typed("message_stop", json!({})),
        ],
    }
}
