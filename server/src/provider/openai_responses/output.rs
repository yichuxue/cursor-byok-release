use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{json, Map, Value};

use super::{FinishReason, ModelEvent};
use crate::{model::ProviderReplayState, Error, Result};

#[cfg(test)]
mod tests;

const MAX_ITEMS: usize = 4096;
const MAX_BYTES: usize = 16 * 1024 * 1024;

fn conflict() -> Error {
    Error::Provider("OpenAI Responses returned invalid or conflicting output".into())
}

fn reserve(bytes: &mut usize, additional: usize) -> Result<()> {
    if additional > MAX_BYTES - *bytes {
        return Err(Error::Provider(
            "OpenAI Responses output exceeds 16 MiB".into(),
        ));
    }
    *bytes += additional;
    Ok(())
}

fn index(field: &Value) -> Result<usize> {
    field
        .as_u64()
        .filter(|number| *number < MAX_ITEMS as u64)
        .map(|number| number as usize)
        .ok_or_else(conflict)
}

fn non_empty_str(value: &Value) -> Result<Option<&str>> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(Some)
        .ok_or_else(conflict)
}

fn normalize_reasoning_summary(value: &Value) -> Value {
    let Some(entries) = value.as_array() else {
        return value.clone();
    };
    let normalized = entries
        .iter()
        .map(|entry| {
            let Some(object) = entry.as_object() else {
                return entry.clone();
            };
            if object.contains_key("text") && !object.contains_key("type") {
                let mut canonical = object.clone();
                canonical.insert("type".into(), json!("summary_text"));
                Value::Object(canonical)
            } else {
                entry.clone()
            }
        })
        .collect();
    Value::Array(normalized)
}

fn bind(slot: &mut Option<String>, value: &Value, bytes: &mut usize) -> Result<bool> {
    let Some(text) = non_empty_str(value)? else {
        return Ok(false);
    };
    if let Some(previous) = slot {
        if previous != text {
            return Err(conflict());
        }
        return Ok(false);
    }
    reserve(bytes, text.len())?;
    *slot = Some(text.into());
    Ok(true)
}

enum Fragment<'a> {
    Delta(&'a str),
    Snapshot(&'a str),
}

impl<'a> Fragment<'a> {
    fn suffix(self, previous: &str) -> Result<&'a str> {
        match self {
            Self::Delta(delta) => Ok(delta),
            Self::Snapshot(snapshot) => snapshot.strip_prefix(previous).ok_or_else(conflict),
        }
    }
}

#[derive(Default)]
struct Tool {
    call_id: Option<String>,
    name: Option<String>,
    arguments: String,
    sealed: bool,
}

impl Tool {
    fn emit(
        self,
        index: usize,
        declared: &HashSet<String>,
        events: &mut Vec<ModelEvent>,
    ) -> Result<()> {
        if !serde_json::from_str::<Value>(&self.arguments).is_ok_and(|value| value.is_object()) {
            return Err(conflict());
        }
        events.push(ModelEvent::ToolCallStart {
            index,
            call_id: self.call_id.ok_or_else(conflict)?,
            name: self
                .name
                .filter(|name| declared.contains(name))
                .ok_or_else(conflict)?,
        });
        events.push(ModelEvent::ToolCallArgumentsDelta {
            index,
            delta: self.arguments,
        });
        events.push(ModelEvent::ToolCallEnd { index });
        Ok(())
    }
}

type Part = (usize, usize);

#[derive(Default)]
pub(super) struct ResponseOutput {
    response_id: Option<String>,
    declared: HashSet<String>,
    items: HashMap<usize, (&'static str, Option<String>)>,
    item_ids: HashMap<String, usize>,
    done_items: HashSet<usize>,
    parts: BTreeMap<Part, String>,
    open_text: Option<Part>,
    closed_text: Option<Part>,
    tools: BTreeMap<usize, Tool>,
    call_ids: HashSet<String>,
    thinking: bool,
    truncated: bool,
    reasoning: BTreeMap<usize, Value>,
    bytes: usize,
    events: Vec<ModelEvent>,
}

impl ResponseOutput {
    pub(super) fn new(body: &Value) -> Self {
        let declared = body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|tool| tool["type"] == "function")
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect();
        Self {
            declared,
            ..Self::default()
        }
    }

    pub(super) fn check_envelope(&mut self, frame: &Value, terminal: bool) -> Result<()> {
        let response = &frame["response"];
        if terminal
            && [frame, response].into_iter().any(|value| {
                !value["status"].is_null()
                    && !matches!(value["status"].as_str(), Some("completed" | "incomplete"))
            })
        {
            return Err(conflict());
        }
        let payload = if terminal && frame.get("response").is_none() {
            frame
        } else {
            response
        };
        bind(&mut self.response_id, &payload["id"], &mut self.bytes)?;
        Ok(())
    }

    fn identify(&mut self, index: usize, kind: &'static str, id: &Value) -> Result<()> {
        self.identify_with(index, kind, id, None)
    }

    fn identify_with(
        &mut self,
        index: usize,
        kind: &'static str,
        id: &Value,
        terminal_ids: Option<&mut HashSet<String>>,
    ) -> Result<()> {
        let (previous, known_id) = self.items.entry(index).or_insert((kind, None));
        if *previous != kind {
            return Err(conflict());
        }
        if let Some(terminal_ids) = terminal_ids {
            if let Some(text) = non_empty_str(id)? {
                if !terminal_ids.insert(text.to_owned()) {
                    return Err(conflict());
                }
            }
            // Relays translating Chat Completions -> Responses (e.g. sub2api) may
            // mint fresh synthetic item IDs in the final response.completed snapshot
            // after output_item.done already completed this output_index.
            if self.done_items.contains(&index) && known_id.is_some() {
                return Ok(());
            }
        }
        if bind(known_id, id, &mut self.bytes)? {
            let key = known_id.as_ref().ok_or_else(conflict)?;
            if self.item_ids.insert(key.clone(), index).is_some() {
                return Err(conflict());
            }
        }
        Ok(())
    }

    fn end_text(&mut self) {
        if let Some(key) = self.open_text.take() {
            self.closed_text = Some(key);
            self.events.push(ModelEvent::TextEnd);
        }
    }

    fn end_thinking(&mut self) {
        if std::mem::take(&mut self.thinking) {
            self.events.push(ModelEvent::ThinkingEnd);
        }
    }

    fn text(&mut self, key: Part, fragment: Fragment<'_>, done: bool) -> Result<()> {
        let delta = matches!(fragment, Fragment::Delta(_));
        if self.parts.len() == MAX_ITEMS && !self.parts.contains_key(&key) {
            return Err(conflict());
        }
        let previous = self.parts.entry(key).or_default();
        let suffix = fragment.suffix(previous)?;
        if delta || !suffix.is_empty() {
            if self.closed_text.is_some_and(|closed| closed >= key)
                || self.open_text.is_some_and(|open| open > key)
            {
                return Err(conflict());
            }
            reserve(&mut self.bytes, suffix.len())?;
            previous.push_str(suffix);
            self.end_thinking();
            if self.open_text != Some(key) {
                self.end_text();
                self.open_text = Some(key);
                self.events.push(ModelEvent::TextStart);
            }
            self.events.push(ModelEvent::TextDelta(suffix.into()));
        }
        if done && self.open_text == Some(key) {
            self.end_text();
        }
        Ok(())
    }

    fn tool(
        &mut self,
        index: usize,
        item: &Value,
        fragment: Option<Fragment<'_>>,
        done: bool,
    ) -> Result<()> {
        if item.get("call_id").is_some_and(Value::is_null)
            || item.get("name").is_some_and(Value::is_null)
        {
            return Err(conflict());
        }
        let tool = self.tools.entry(index).or_default();
        if bind(&mut tool.call_id, &item["call_id"], &mut self.bytes)?
            && !self
                .call_ids
                .insert(tool.call_id.clone().ok_or_else(conflict)?)
        {
            return Err(conflict());
        }
        bind(&mut tool.name, &item["name"], &mut self.bytes)?;
        if let Some(fragment) = fragment {
            let suffix = fragment.suffix(&tool.arguments)?;
            if tool.sealed && !suffix.is_empty() {
                return Err(conflict());
            }
            reserve(&mut self.bytes, suffix.len())?;
            tool.arguments.push_str(suffix);
        }
        tool.sealed |= done;
        Ok(())
    }

    fn reasoning(&mut self, index: usize, item: &Value, from_terminal: bool) -> Result<()> {
        self.end_thinking();
        let completed_item = from_terminal && self.done_items.contains(&index);
        let saved = self
            .reasoning
            .entry(index)
            .or_insert_with(|| json!({"type":"reasoning"}));
        for field in ["id", "summary", "content", "encrypted_content"] {
            if item[field].is_null() {
                continue;
            }
            if field == "id" && completed_item && !saved[field].is_null() {
                continue;
            }
            let incoming = if field == "summary" {
                normalize_reasoning_summary(&item[field])
            } else {
                item[field].clone()
            };
            let empty_summary =
                field == "summary" && incoming.as_array().is_some_and(Vec::is_empty);
            let saved_empty_summary =
                field == "summary" && saved[field].as_array().is_some_and(Vec::is_empty);
            if saved[field].is_null() || (saved_empty_summary && !empty_summary) {
                reserve(&mut self.bytes, incoming.to_string().len())?;
                saved[field] = incoming;
            } else if empty_summary {
                continue;
            } else if saved[field] != incoming {
                return Err(conflict());
            }
        }
        Ok(())
    }

    fn item(
        &mut self,
        index: usize,
        item: &Value,
        done: bool,
        incomplete: bool,
        terminal_ids: Option<&mut HashSet<String>>,
    ) -> Result<()> {
        if !item["error"].is_null()
            || (done
                && !item["status"].is_null()
                && item["status"] != "completed"
                && !(incomplete && item["status"] == "incomplete"))
        {
            return Err(conflict());
        }
        let from_terminal = terminal_ids.is_some();
        match item["type"].as_str() {
            Some("reasoning") => {
                self.identify_with(index, "reasoning", &item["id"], terminal_ids)?;
                if done {
                    self.reasoning(index, item, from_terminal)?;
                }
            }
            Some("message") => {
                self.identify_with(index, "message", &item["id"], terminal_ids)?;
                if let Some(content) = item.get("content") {
                    let parts = content
                        .as_array()
                        .filter(|parts| parts.len() <= MAX_ITEMS)
                        .ok_or_else(conflict)?;
                    if done
                        && self
                            .parts
                            .range((index, parts.len())..=(index, MAX_ITEMS))
                            .next()
                            .is_some()
                    {
                        return Err(conflict());
                    }
                    for (position, part) in parts.iter().enumerate() {
                        self.part((index, position), part, done)?;
                    }
                }
                if done && self.open_text.is_some_and(|key| key.0 == index) {
                    self.end_text();
                }
            }
            Some("function_call") => {
                self.identify_with(index, "function_call", &item["id"], terminal_ids)?;
                let arguments = match item.get("arguments") {
                    None => None,
                    Some(Value::String(text)) if !done && text.is_empty() => None,
                    Some(Value::String(text)) => Some(Fragment::Snapshot(text)),
                    _ => return Err(conflict()),
                };
                self.tool(index, item, arguments, done)?;
            }
            _ => return Err(conflict()),
        }
        Ok(())
    }

    fn part(&mut self, key: Part, part: &Value, done: bool) -> Result<()> {
        if part["type"] != "output_text" {
            return Err(conflict());
        }
        let text = part["text"].as_str().ok_or_else(conflict)?;
        self.text(key, Fragment::Snapshot(text), done)
    }

    fn position(&self, value: &Value, require_index: bool) -> Result<usize> {
        if let Some(field) = value.get("output_index") {
            return index(field);
        }
        let id = value.get("item_id").unwrap_or(&value["item"]["id"]);
        if let Some(known) = id.as_str().and_then(|name| self.item_ids.get(name)) {
            return Ok(*known);
        }
        if require_index {
            return Err(conflict());
        }
        Ok(0)
    }

    pub(super) fn observe(&mut self, kind: &str, value: &Value) -> Result<Vec<ModelEvent>> {
        let done = kind.ends_with(".done");
        self.truncated |=
            kind == "response.output_item.done" && value["item"]["status"] == "incomplete";
        if self.truncated {
            return Ok(Vec::new());
        }
        match kind {
            "response.output_text.delta" | "response.output_text.done" => {
                let position = self.position(value, false)?;
                self.identify(position, "message", &value["item_id"])?;
                let key = (
                    position,
                    value
                        .get("content_index")
                        .map(index)
                        .transpose()?
                        .unwrap_or(0),
                );
                match kind {
                    "response.output_text.delta" => self.text(
                        key,
                        Fragment::Delta(value["delta"].as_str().ok_or_else(conflict)?),
                        false,
                    )?,
                    "response.output_text.done" => self.text(
                        key,
                        Fragment::Snapshot(value["text"].as_str().ok_or_else(conflict)?),
                        true,
                    )?,
                    _ => unreachable!(),
                }
            }
            "response.content_part.added" | "response.content_part.done" => {
                let position = self.position(value, false)?;
                let part = &value["part"];
                if matches!(
                    part["type"].as_str(),
                    Some("reasoning_text" | "summary_text")
                ) {
                    self.identify(position, "reasoning", &value["item_id"])?;
                    if done {
                        self.end_thinking();
                    }
                } else {
                    self.identify(position, "message", &value["item_id"])?;
                    let key = (
                        position,
                        value
                            .get("content_index")
                            .map(index)
                            .transpose()?
                            .unwrap_or(0),
                    );
                    self.part(key, part, done)?;
                }
            }
            "response.output_item.added" | "response.output_item.done" => {
                let item = &value["item"];
                let position = self.position(value, item["type"] == "function_call")?;
                self.item(position, item, done, false, None)?;
                if done {
                    self.done_items.insert(position);
                }
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                let position = self.position(value, true)?;
                self.identify(position, "function_call", &value["item_id"])?;
                let fragment = match (done, value.get("arguments")) {
                    (false, _) => Some(Fragment::Delta(
                        value["delta"].as_str().ok_or_else(conflict)?,
                    )),
                    (true, None) => None,
                    (true, Some(Value::String(text))) if text.is_empty() => None,
                    (true, Some(Value::String(text))) => Some(Fragment::Snapshot(text)),
                    _ => return Err(conflict()),
                };
                self.tool(position, value, fragment, done && value["arguments"] != "")?;
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                self.end_text();
                if !self.thinking {
                    self.thinking = true;
                    self.events.push(ModelEvent::ThinkingStart);
                }
                if let Some(delta) = value["delta"].as_str() {
                    self.events.push(ModelEvent::ThinkingDelta(delta.into()));
                }
            }
            "response.reasoning_summary_text.done" | "response.reasoning_text.done" => {
                self.end_thinking()
            }
            _ => {}
        }
        Ok(std::mem::take(&mut self.events))
    }

    fn snapshot(&mut self, response: &Value, incomplete: bool) -> Result<()> {
        if (self.truncated && !incomplete) || !response.is_object() {
            return Err(conflict());
        }
        let mut structured = false;
        if let Some(output) = response.get("output") {
            let items = output
                .as_array()
                .filter(|items| items.len() <= MAX_ITEMS)
                .ok_or_else(conflict)?;
            if !incomplete && self.items.keys().any(|index| *index >= items.len()) {
                return Err(conflict());
            }
            let mut terminal_ids = HashSet::new();
            for (position, item) in items.iter().enumerate() {
                if incomplete && item["type"] != "message" {
                    continue;
                }
                self.item(position, item, true, incomplete, Some(&mut terminal_ids))?;
                structured |= item["type"] == "message"
                    && item["content"]
                        .as_array()
                        .is_some_and(|parts| !parts.is_empty());
            }
        }
        if incomplete {
            return Ok(());
        }
        if let Some(aggregate) = response.get("output_text").filter(|value| !value.is_null()) {
            let mut suffix = aggregate.as_str().ok_or_else(conflict)?;
            for previous in self.parts.values() {
                suffix = suffix.strip_prefix(previous).ok_or_else(conflict)?;
            }
            if !suffix.is_empty() {
                if structured {
                    return Err(conflict());
                }
                let key = self.parts.last_key_value().map_or((0, 0), |(key, _)| *key);
                self.text(key, Fragment::Delta(suffix), true)?;
            }
        }
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        response: &Value,
        incomplete: bool,
    ) -> Result<(Vec<ModelEvent>, FinishReason)> {
        self.snapshot(response, incomplete)?;
        self.end_thinking();
        self.end_text();
        if incomplete {
            return Ok((self.events, FinishReason::Length));
        }
        let reason = if self.tools.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolUse
        };
        for (index, tool) in self.tools {
            tool.emit(index, &self.declared, &mut self.events)?;
        }
        if !self.reasoning.is_empty() {
            let items = Value::Array(self.reasoning.into_values().collect());
            self.events
                .push(ModelEvent::ProviderReplayState(ProviderReplayState {
                    provider_kind: "openai_responses".into(),
                    value: Value::Object(Map::from_iter([("items".into(), items)])),
                }));
        }
        Ok((self.events, reason))
    }
}
