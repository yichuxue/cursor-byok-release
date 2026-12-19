use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::Range,
};

use axum::Json;
use serde_json::{json, Value};

use crate::{
    calls::Execution,
    model::{gemini, Usage},
    provider::{FinishReason, ModelEvent},
    Result,
};

use super::protocol::Protocol;

mod json;
mod stream;
pub(super) use stream::streamed;

#[cfg(test)]
mod tests;

const MAX_BLOCKS: usize = 4096;
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

struct ToolOutput {
    chat_index: usize,
    id: String,
    name: String,
    input: Value,
}

impl ToolOutput {
    fn chat(&self, arguments: &str, output: &Output) -> Value {
        let mut call = json!({"id":self.id,"type":"function",
            "function":{"name":self.name,"arguments":arguments}});
        if let Some(signature) = output.gemini_signatures.get(&self.id) {
            call["extra_content"] = json!({"google":{"thought_signature":signature}});
        }
        call
    }
}

#[derive(Default)]
struct Block {
    tool: Option<ToolOutput>,
    data: String,
    closed: bool,
    truncated: bool,
}

impl Block {
    fn item_id(&self, id: &str, index: usize) -> String {
        match &self.tool {
            Some(tool) => format!("fc_{}", tool.id),
            None if index == 0 => format!("msg_{id}"),
            None => format!("msg_{id}_{index}"),
        }
    }

    fn response_item(&self, id: &str, index: usize, complete: bool) -> Value {
        let item_id = self.item_id(id, index);
        let status = if !complete {
            "in_progress"
        } else if self.truncated {
            "incomplete"
        } else {
            "completed"
        };
        if let Some(tool) = &self.tool {
            let arguments = if complete { self.data.as_str() } else { "" };
            return json!({"type":"function_call","id":item_id,"call_id":tool.id,
                "name":tool.name,"arguments":arguments,"status":status});
        }
        let content = if complete {
            json!([{"type":"output_text","text":self.data,"annotations":[]}])
        } else {
            json!([])
        };
        json!({"type":"message","id":item_id,"status":status,"role":"assistant","content":content})
    }

    fn message_block(&self, complete: bool) -> Value {
        if let Some(tool) = &self.tool {
            let mut block = json!({"type":"tool_use","id":tool.id,"name":tool.name,"input":{}});
            if complete {
                block["input"] = tool.input.clone();
            }
            block
        } else {
            let text = if complete { self.data.as_str() } else { "" };
            json!({"type":"text","text":text})
        }
    }
}

#[derive(Default)]
pub(super) struct Output {
    json_object: bool,
    blocks: Vec<Block>,
    open_text: Option<usize>,
    tools: HashMap<usize, usize>,
    call_ids: HashSet<String>,
    bytes: usize,
    gemini_signatures: serde_json::Map<String, Value>,
    usage: Option<Usage>,
}

impl Output {
    pub(super) fn for_request(model: &crate::model::ModelSpec) -> Self {
        Self {
            json_object: gemini::json_object(model),
            ..Self::default()
        }
    }

    fn reserve(&mut self, bytes: usize) -> Result<(), &'static str> {
        if bytes > MAX_OUTPUT_BYTES - self.bytes {
            return Err("projected output exceeds 16 MiB");
        }
        self.bytes += bytes;
        Ok(())
    }

    fn start(&mut self, tool: Option<ToolOutput>) -> Result<usize, &'static str> {
        let index = self.blocks.len();
        if index >= MAX_BLOCKS {
            return Err("projected output exceeds 4096 blocks");
        }
        if tool.is_none() {
            if self.open_text.is_some() {
                return Err("overlapping provider text blocks");
            }
            self.open_text = Some(index);
        }
        self.blocks.push(Block {
            tool,
            ..Block::default()
        });
        Ok(index)
    }

    fn open_tool(&self, source: usize) -> Result<usize, &'static str> {
        self.tools
            .get(&source)
            .copied()
            .filter(|index| !self.blocks[*index].closed)
            .ok_or("provider tool call is not open")
    }

    fn update(
        &mut self,
        protocol: Protocol,
        event: ModelEvent,
    ) -> Result<Range<usize>, &'static str> {
        let changed = match event {
            ModelEvent::TextStart => self.start(None)?,
            ModelEvent::TextDelta(delta) => {
                let index = match self.open_text {
                    Some(index) => index,
                    None => self.start(None)?,
                };
                self.reserve(delta.len())?;
                self.blocks[index].data.push_str(&delta);
                index
            }
            ModelEvent::TextEnd => {
                let Some(index) = self.open_text.take() else {
                    return Ok(0..0);
                };
                if self.json_object {
                    return Ok(0..0);
                }
                self.blocks[index].closed = true;
                index
            }
            ModelEvent::ToolCallStart {
                index,
                call_id,
                name,
            } => {
                if self.json_object {
                    return Err("unexpected tool in JSON object response");
                }
                self.reserve(call_id.len() + name.len())?;
                if self.tools.contains_key(&index) || !self.call_ids.insert(call_id.clone()) {
                    return Err("duplicate provider tool call");
                }
                let preceding_text = self.open_text.take();
                if let Some(text) = preceding_text {
                    self.blocks[text].closed = true;
                }
                let position = self.start(Some(ToolOutput {
                    chat_index: self.tools.len(),
                    id: call_id,
                    name,
                    input: Value::Null,
                }))?;
                self.tools.insert(index, position);
                return Ok(preceding_text.unwrap_or(position)..position + 1);
            }
            ModelEvent::ToolCallArgumentsDelta { index, delta } => {
                let position = self.open_tool(index)?;
                self.reserve(delta.len())?;
                self.blocks[position].data.push_str(&delta);
                position
            }
            ModelEvent::ToolCallEnd { index } => {
                let position = self.open_tool(index)?;
                self.blocks[position].closed = true;
                position
            }
            ModelEvent::ProviderReplayState(state) => {
                if let Some(signatures) = gemini::tools::signatures(&state) {
                    if signatures.len() > MAX_BLOCKS {
                        return Err("too many provider tool signatures");
                    }
                    for (id, signature) in signatures {
                        let value = signature
                            .as_str()
                            .ok_or("invalid provider tool signature")?;
                        self.reserve(id.len() + value.len())?;
                    }
                    self.gemini_signatures = signatures.clone();
                }
                return Ok(0..0);
            }
            ModelEvent::Usage(usage) if usage != Usage::default() => {
                crate::calls::usage::merge_report(self.usage.get_or_insert_default(), usage);
                return Ok(0..0);
            }
            ModelEvent::Done(reason) => {
                if self.json_object {
                    if reason == FinishReason::Length {
                        if let Some(last) = self.blocks.last_mut() {
                            last.truncated = true;
                        }
                    } else if reason != FinishReason::Stop || !json::valid_object(&self.text()) {
                        return Err("provider did not return a complete JSON object");
                    }
                }
                for block in &mut self.blocks {
                    block.closed = true;
                    if let (Protocol::Messages, Some(tool)) = (protocol, &mut block.tool) {
                        tool.input = serde_json::from_str::<Value>(&block.data)
                            .ok()
                            .filter(Value::is_object)
                            .ok_or("Messages tool input must be a JSON object")?;
                    }
                }
                return Ok(0..self.blocks.len());
            }
            _ => return Ok(0..0),
        };
        Ok(changed..changed + 1)
    }

    fn text(&self) -> Cow<'_, str> {
        let mut blocks = self.blocks.iter().filter(|block| block.tool.is_none());
        let Some(first) = blocks.next() else {
            return Cow::Borrowed("");
        };
        let Some(second) = blocks.next() else {
            return Cow::Borrowed(&first.data);
        };
        let mut text = String::with_capacity(self.bytes);
        text.push_str(&first.data);
        text.push_str(&second.data);
        text.extend(blocks.map(|block| block.data.as_str()));
        Cow::Owned(text)
    }

    fn json(&self, protocol: Protocol, id: &str, model: &str, reason: FinishReason) -> Value {
        let usage = self.usage_json(protocol);
        match protocol {
            Protocol::Chat => {
                let calls = self
                    .blocks
                    .iter()
                    .filter_map(|block| {
                        block.tool.as_ref().map(|tool| tool.chat(&block.data, self))
                    })
                    .collect::<Vec<_>>();
                json!({"id":id,"object":"chat.completion","created":0,"model":model,
                    "choices":[{"index":0,"message":{"role":"assistant","content":self.text(),
                        "tool_calls":calls},"finish_reason":chat_finish_reason(reason)}],
                    "usage":usage})
            }
            Protocol::Responses => {
                let items = self
                    .blocks
                    .iter()
                    .enumerate()
                    .map(|(index, block)| block.response_item(id, index, true))
                    .collect::<Vec<_>>();
                let mut response = json!({"id":id,"object":"response","created_at":0,"status":"completed","model":model,
                    "output":items,"output_text":self.text(),
                    "usage":usage});
                if reason == FinishReason::Length {
                    response["status"] = json!("incomplete");
                    response["incomplete_details"] = json!({"reason":"max_output_tokens"});
                }
                response
            }
            Protocol::Messages => {
                let content = self
                    .blocks
                    .iter()
                    .map(|block| block.message_block(true))
                    .collect::<Vec<_>>();
                json!({"id":id,"type":"message","role":"assistant","model":model,"content":content,
                    "stop_reason":messages_stop_reason(reason),
                    "stop_sequence":null,"usage":usage})
            }
        }
    }

    fn usage_json(&self, protocol: Protocol) -> Value {
        let Some(usage) = self.usage else {
            return Value::Null;
        };
        let input = match (usage.cache_read_tokens, usage.cache_write_tokens) {
            (None, None) => usage.context_input_tokens.or(usage.input_tokens),
            _ => usage.context_input_tokens,
        };
        let output = usage.output_tokens;
        let total = usage.total_tokens;
        match protocol {
            Protocol::Chat => {
                let mut value = json!({"prompt_tokens":input,"completion_tokens":output,
                    "total_tokens":total});
                if let Some(cached) = usage.cache_read_tokens {
                    value["prompt_tokens_details"] = json!({"cached_tokens":cached});
                }
                if let Some(reasoning) = usage.reasoning_tokens {
                    value["completion_tokens_details"] = json!({"reasoning_tokens":reasoning});
                }
                value
            }
            Protocol::Responses => {
                let mut value = json!({"input_tokens":input,"output_tokens":output,
                    "total_tokens":total});
                if let Some(cached) = usage.cache_read_tokens {
                    value["input_tokens_details"] = json!({"cached_tokens":cached});
                }
                if let Some(reasoning) = usage.reasoning_tokens {
                    value["output_tokens_details"] = json!({"reasoning_tokens":reasoning});
                }
                value
            }
            Protocol::Messages => {
                let uncached = usage
                    .context_input_tokens
                    .map_or(usage.input_tokens, |total| {
                        total
                            .checked_sub(usage.cache_read_tokens.unwrap_or_default())?
                            .checked_sub(usage.cache_write_tokens.unwrap_or_default())
                    });
                let mut value = json!({"input_tokens":uncached,"output_tokens":output});
                if let Some(cached) = usage.cache_read_tokens {
                    value["cache_read_input_tokens"] = json!(cached);
                }
                if let Some(written) = usage.cache_write_tokens {
                    value["cache_creation_input_tokens"] = json!(written);
                }
                value
            }
        }
    }
}

pub(super) async fn complete(
    protocol: Protocol,
    call: Execution,
    id: &str,
    model: &str,
    mut output: Output,
) -> Result<Json<Value>> {
    let completion = call
        .run(|event| output.update(protocol, event).map(|_| ()))
        .await?;
    output.usage = completion.usage.or(output.usage);
    Ok(Json(output.json(protocol, id, model, completion.reason)))
}

fn chat_finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolUse => "tool_calls",
    }
}

fn messages_stop_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "end_turn",
        FinishReason::Length => "max_tokens",
        FinishReason::ToolUse => "tool_use",
    }
}
