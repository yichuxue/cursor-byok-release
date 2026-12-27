//! Grok web search backend supporting both xAI Responses (`web_search` /
//! optional `x_search`) and OpenAI-compatible Chat Completions (`grok2api`,
//! custom proxies, etc.).

use std::{collections::HashSet, time::Duration};

use serde_json::{Value, json};
use url::Url;

use super::{
    SearchOutput, WebSearchDocument, config::GrokSearchProtocol, extract_markdown_links,
    html::truncate_chars, json_post,
};

const DEFAULT_GROK_BASE_URL: &str = "https://api.x.ai";
pub(crate) const DEFAULT_GROK_MODEL: &str = "grok-4-1-fast";
const GROK_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
const GROK_SEARCH_SYSTEM_PROMPT: &str = "\
You are a web search assistant. Search the web for the user's query and return a concise, factual summary with source URLs.";

pub(crate) struct GrokSearchParams<'a> {
    pub api_key: &'a str,
    pub base_url: Option<&'a str>,
    pub model: Option<&'a str>,
    pub protocol: GrokSearchProtocol,
    pub include_x_search: bool,
    pub max_results: usize,
    pub explanation: Option<&'a str>,
}

/// Resolves the final request URL for a Grok search call, matching the
/// provider client's `/v1` + suffix convention.
pub(crate) fn resolve_grok_endpoint(
    base_url: Option<&str>,
    protocol: GrokSearchProtocol,
) -> std::result::Result<String, String> {
    let suffix = match protocol {
        GrokSearchProtocol::Responses => "/responses",
        GrokSearchProtocol::ChatCompletions => "/chat/completions",
    };
    let trimmed = base_url
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(DEFAULT_GROK_BASE_URL)
        .trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|error| format!("invalid Grok base URL: {error}"))?;
    if trimmed.ends_with(suffix) {
        return Ok(trimmed.to_owned());
    }
    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() {
        Ok(format!("{trimmed}/v1{suffix}"))
    } else {
        Ok(format!("{trimmed}{suffix}"))
    }
}

pub(crate) async fn search_grok(
    client: &reqwest::Client,
    params: &GrokSearchParams<'_>,
    search_term: &str,
) -> std::result::Result<SearchOutput, String> {
    let has_custom_base = params.base_url.is_some_and(|text| !text.trim().is_empty());
    let api_key = params.api_key.trim();
    if !has_custom_base && api_key.is_empty() {
        return Err(
            "Grok search requires an API key when using the default xAI endpoint".to_owned(),
        );
    }

    let endpoint = resolve_grok_endpoint(params.base_url, params.protocol)?;
    let model = params
        .model
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(DEFAULT_GROK_MODEL);

    let mut prompt_text = format!("Search query: {search_term}");
    if let Some(reason) = params
        .explanation
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        prompt_text.push_str("\nContext: ");
        prompt_text.push_str(reason);
    }

    let body = build_request_body(params, model, &prompt_text);
    let mut request = json_post(client, &endpoint, GROK_SEARCH_TIMEOUT, &body)
        .header(reqwest::header::ACCEPT, "application/json");
    if !api_key.is_empty() {
        request = request.header(reqwest::header::AUTHORIZATION, format!("Bearer {api_key}"));
    }

    let response = request
        .send()
        .await
        .map_err(|error| format!("Grok search failed: {error}"))?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("Grok read failed: {error}"))?;
    let raw = String::from_utf8_lossy(&bytes);

    if !status.is_success() {
        let detail = truncate_chars(raw.trim(), 200);
        return Err(if detail.is_empty() {
            format!("Grok search failed: {status}")
        } else {
            format!("Grok search failed: {status} ({detail})")
        });
    }

    parse_response_payload(
        params.protocol,
        &content_type,
        &raw,
        params.max_results.max(1),
    )
}

fn build_request_body(params: &GrokSearchParams<'_>, model: &str, prompt_text: &str) -> Value {
    match params.protocol {
        GrokSearchProtocol::Responses => {
            let mut tools = vec![json!({ "type": "web_search" })];
            if params.include_x_search {
                tools.push(json!({ "type": "x_search" }));
            }
            json!({
                "model": model,
                "instructions": GROK_SEARCH_SYSTEM_PROMPT,
                "input": [{ "role": "user", "content": prompt_text }],
                "tools": tools,
            })
        }
        GrokSearchProtocol::ChatCompletions => json!({
            "model": model,
            "messages": [
                { "role": "system", "content": GROK_SEARCH_SYSTEM_PROMPT },
                { "role": "user", "content": prompt_text },
            ],
            "stream": false,
        }),
    }
}

struct DocCollector {
    docs: Vec<WebSearchDocument>,
    seen: HashSet<String>,
    max_results: usize,
}

impl DocCollector {
    fn new(max_results: usize) -> Self {
        Self {
            docs: Vec::new(),
            seen: HashSet::new(),
            max_results,
        }
    }

    fn push(&mut self, url: &str, title: &str, text: &str) {
        if self.docs.len() >= self.max_results {
            return;
        }
        let trimmed_url = url.trim();
        if trimmed_url.is_empty() {
            return;
        }
        let key = Url::parse(trimmed_url).map_or_else(
            |_| trimmed_url.to_owned(),
            |parsed| {
                let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
                format!("{host}{}", parsed.path())
            },
        );
        if !self.seen.insert(key) {
            return;
        }
        let clean_title = title.trim();
        let clean_text = truncate_chars(text.trim(), 1000).to_owned();
        self.docs.push(WebSearchDocument {
            url: trimmed_url.to_owned(),
            title: if clean_title.is_empty() {
                trimmed_url.to_owned()
            } else {
                clean_title.to_owned()
            },
            text: clean_text,
        });
    }

    fn merge(&mut self, other: Self) {
        for doc in other.docs {
            self.push(&doc.url, &doc.title, &doc.text);
        }
    }

    fn into_search_output(mut self, answer: &str) -> std::result::Result<SearchOutput, String> {
        let trimmed_answer = answer.trim().to_owned();
        if self.docs.is_empty() && !trimmed_answer.is_empty() {
            for doc in extract_markdown_links(&trimmed_answer) {
                self.push(&doc.url, &doc.title, &doc.text);
            }
        }
        if trimmed_answer.is_empty() && self.docs.is_empty() {
            return Err("Grok search returned no content".to_owned());
        }
        Ok(SearchOutput {
            answer: (!trimmed_answer.is_empty()).then_some(trimmed_answer),
            documents: self.docs,
        })
    }
}

fn parse_response_payload(
    protocol: GrokSearchProtocol,
    content_type: &str,
    raw: &str,
    max_results: usize,
) -> std::result::Result<SearchOutput, String> {
    let trimmed = raw.trim();
    let is_sse = content_type.contains("text/event-stream")
        || trimmed.starts_with("data:")
        || trimmed.starts_with("event:");

    let (answer, collector) = if is_sse {
        match protocol {
            GrokSearchProtocol::Responses => parse_responses_sse(trimmed, max_results)?,
            GrokSearchProtocol::ChatCompletions => parse_chat_sse(trimmed, max_results)?,
        }
    } else {
        let value: Value = serde_json::from_str(trimmed)
            .map_err(|error| format!("Grok response parse failed: {error}"))?;
        if let Some(message) = extract_error_message(&value) {
            return Err(format!("Grok search error: {message}"));
        }
        match protocol {
            GrokSearchProtocol::Responses => extract_responses_json(&value, max_results),
            GrokSearchProtocol::ChatCompletions => extract_chat_json(&value, max_results),
        }
    };

    collector.into_search_output(&answer)
}

fn extract_responses_json(value: &Value, max_results: usize) -> (String, DocCollector) {
    let mut answer_parts = Vec::new();
    let mut collector = DocCollector::new(max_results);

    if let Some(output) = value.get("output").and_then(Value::as_array) {
        for item in output {
            let Some(item_obj) = item.as_object() else {
                continue;
            };
            if item_obj.get("type").and_then(Value::as_str) != Some("message") {
                continue;
            }
            if let Some(text) = collect_responses_item_text(item_obj) {
                answer_parts.push(text);
            }
            collect_responses_item_citations(item_obj, &mut collector);
        }
    }

    let answer = if answer_parts.is_empty() {
        value
            .get("output_text")
            .and_then(Value::as_str)
            .map_or("", str::trim)
            .to_owned()
    } else {
        answer_parts.join("\n\n")
    };

    collect_root_citations(value, &mut collector);
    (answer, collector)
}

fn parse_responses_sse(
    raw: &str,
    max_results: usize,
) -> std::result::Result<(String, DocCollector), String> {
    let mut streamed = String::new();
    let mut collector = DocCollector::new(max_results);

    for payload in iter_sse_data(raw) {
        let value: Value = serde_json::from_str(&payload)
            .map_err(|error| format!("Grok SSE parse failed: {error}"))?;
        let event_type = value.get("type").and_then(Value::as_str);
        match event_type {
            Some("response.output_text.delta") => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    streamed.push_str(delta);
                }
            }
            Some("response.output_text.done") => {
                if let Some(text) = value.get("text").and_then(Value::as_str) {
                    reconcile_stream_text(&mut streamed, text);
                }
            }
            Some("response.output_item.done") => {
                if let Some(item_obj) = value.get("item").and_then(Value::as_object)
                    && item_obj.get("type").and_then(Value::as_str) == Some("message")
                {
                    if let Some(text) = collect_responses_item_text(item_obj) {
                        reconcile_stream_text(&mut streamed, &text);
                    }
                    collect_responses_item_citations(item_obj, &mut collector);
                }
            }
            Some("response.completed") => {
                if let Some(response) = value.get("response") {
                    let (final_text, completed_docs) =
                        extract_responses_json(response, max_results);
                    if streamed.trim().is_empty() && !final_text.is_empty() {
                        streamed = final_text;
                    }
                    collector.merge(completed_docs);
                }
            }
            Some("response.failed" | "error") => {
                let detail = extract_error_message(&value).unwrap_or_else(|| payload.clone());
                return Err(format!("Grok search error: {detail}"));
            }
            _ => {}
        }
    }

    Ok((streamed, collector))
}

fn extract_chat_json(value: &Value, max_results: usize) -> (String, DocCollector) {
    let mut collector = DocCollector::new(max_results);
    collect_root_citations(value, &mut collector);

    let mut answer = String::new();
    if let Some(choice) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(Value::as_object)
        && let Some(message) = choice.get("message").and_then(Value::as_object)
    {
        if let Some(content) = extract_chat_content(message) {
            answer = content;
        }
        collect_annotations(message, &mut collector);
    }

    (answer, collector)
}

fn parse_chat_sse(
    raw: &str,
    max_results: usize,
) -> std::result::Result<(String, DocCollector), String> {
    let mut answer = String::new();
    let mut collector = DocCollector::new(max_results);

    for payload in iter_sse_data(raw) {
        let value: Value = serde_json::from_str(&payload)
            .map_err(|error| format!("Grok SSE parse failed: {error}"))?;
        if let Some(message) = extract_error_message(&value) {
            return Err(format!("Grok search error: {message}"));
        }
        collect_root_citations(&value, &mut collector);

        let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(Value::as_object)
        else {
            continue;
        };

        for container_key in ["delta", "message"] {
            let Some(container) = choice.get(container_key).and_then(Value::as_object) else {
                continue;
            };
            if let Some(text) = extract_chat_content(container) {
                answer.push_str(&text);
            }
            collect_annotations(container, &mut collector);
        }
    }

    Ok((answer, collector))
}

fn iter_sse_data(raw: &str) -> Vec<String> {
    let normalized = raw.replace("\r\n", "\n");
    let mut payloads = Vec::new();
    for block in normalized.split("\n\n") {
        let mut data_lines = Vec::new();
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim_start());
            }
        }
        if data_lines.is_empty() {
            continue;
        }
        let joined = data_lines.join("\n");
        let trimmed = joined.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            continue;
        }
        payloads.push(trimmed.to_owned());
    }
    payloads
}

fn reconcile_stream_text(streamed: &mut String, final_text: &str) {
    if streamed.is_empty()
        || (final_text.starts_with(streamed.as_str()) && final_text.len() > streamed.len())
    {
        final_text.clone_into(streamed);
    }
}

fn collect_responses_item_text(item: &serde_json::Map<String, Value>) -> Option<String> {
    let parts = item.get("content").and_then(Value::as_array)?;
    let mut joined = String::new();
    for part in parts {
        let Some(part_obj) = part.as_object() else {
            continue;
        };
        let kind = part_obj.get("type").and_then(Value::as_str);
        if matches!(kind, Some("output_text" | "text") | None)
            && let Some(text) = part_obj.get("text").and_then(Value::as_str)
        {
            joined.push_str(text);
        }
    }
    (!joined.trim().is_empty()).then_some(joined)
}

fn collect_responses_item_citations(
    item: &serde_json::Map<String, Value>,
    collector: &mut DocCollector,
) {
    let Some(parts) = item.get("content").and_then(Value::as_array) else {
        return;
    };
    for part in parts {
        let Some(part_obj) = part.as_object() else {
            continue;
        };
        collect_annotations(part_obj, collector);
    }
}

fn collect_annotations(container: &serde_json::Map<String, Value>, collector: &mut DocCollector) {
    let Some(annotations) = container.get("annotations").and_then(Value::as_array) else {
        return;
    };
    for annotation in annotations.iter().filter_map(Value::as_object) {
        let citation = annotation
            .get("url_citation")
            .and_then(Value::as_object)
            .unwrap_or(annotation);
        let Some(url) = obj_str(citation, "url") else {
            continue;
        };
        let title = obj_str(citation, "title")
            .or_else(|| obj_str(citation, "text"))
            .unwrap_or("");
        let text = obj_str(citation, "content")
            .or_else(|| obj_str(citation, "snippet"))
            .unwrap_or("");
        collector.push(url, title, text);
    }
}

fn collect_root_citations(value: &Value, collector: &mut DocCollector) {
    let Some(citations) = value.get("citations").and_then(Value::as_array) else {
        return;
    };
    for entry in citations {
        if let Some(url) = entry.as_str() {
            collector.push(url, "", "");
        } else if let Some(obj) = entry.as_object()
            && let Some(url) = obj_str(obj, "url")
        {
            let title = obj_str(obj, "title").unwrap_or("");
            let text = obj_str(obj, "text")
                .or_else(|| obj_str(obj, "snippet"))
                .unwrap_or("");
            collector.push(url, title, text);
        }
    }
}

fn extract_chat_content(container: &serde_json::Map<String, Value>) -> Option<String> {
    let content = container.get("content")?;
    if let Some(text) = content.as_str() {
        return (!text.is_empty()).then(|| text.to_owned());
    }
    let parts = content.as_array()?;
    let mut joined = String::new();
    for part in parts {
        if let Some(text) = part.as_str() {
            joined.push_str(text);
        } else if let Some(part_obj) = part.as_object()
            && let Some(text) = part_obj.get("text").and_then(Value::as_str)
        {
            joined.push_str(text);
        }
    }
    (!joined.is_empty()).then_some(joined)
}

fn extract_error_message(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    if error.is_null() {
        return None;
    }
    if let Some(text) = error.as_str() {
        return Some(text.to_owned());
    }
    if let Some(message) = error.get("message").and_then(Value::as_str) {
        return Some(message.to_owned());
    }
    Some(error.to_string())
}

fn obj_str<'a>(map: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{GrokSearchProtocol, parse_response_payload, reconcile_stream_text};

    #[test]
    fn responses_sse_matches_full_json_on_deltas_and_citation_dedup() {
        let full_json = r#"{"output":[{"type":"web_search_call"},{"type":"message","content":[{"type":"output_text","text":"Hello world!","annotations":[{"type":"url_citation","url":"https://x.ai/news","title":"xAI News","snippet":"Note"}]}]}],"citations":["https://X.AI/news?src=1",{"url":"https://rust-lang.org/learn","title":"Rust"},{"url":"https://extra.example/"}]}"#;
        let sse = concat!(
            "event: response.output_text.delta\r\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello \"}\r\n\r\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"world\"}\n\n",
            "data: {\"type\":\"response.output_text.done\",\"text\":\"Hello world!\"}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"web_search_call\"}}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello world!\",\"annotations\":[{\"type\":\"url_citation\",\"url\":\"https://x.ai/news\",\"title\":\"xAI News\",\"snippet\":\"Note\"}]}]}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello world!\",\"annotations\":[{\"url\":\"https://X.AI/news?src=dup\",\"title\":\"Dup\"}]}]}],\"citations\":[\"https://x.ai/news\",{\"url\":\"https://rust-lang.org/learn\",\"title\":\"Rust\"},{\"url\":\"https://extra.example/\"}]}}\n\n",
            "data: [DONE]\n\n",
        );
        let proto = GrokSearchProtocol::Responses;
        let full = parse_response_payload(proto, "application/json", full_json, 2).unwrap();
        let streamed = parse_response_payload(proto, "text/event-stream", sse, 2).unwrap();
        assert_eq!(streamed.answer, full.answer);
        assert_eq!(streamed.answer.as_deref(), Some("Hello world!"));
        assert_eq!(streamed.documents, full.documents);
        assert_eq!(streamed.documents.len(), 2);
        assert_eq!(streamed.documents[0].title, "xAI News");
        assert_eq!(streamed.documents[0].text, "Note");
        assert_eq!(streamed.documents[1].url, "https://rust-lang.org/learn");
    }

    #[test]
    fn chat_sse_matches_full_json_on_deltas_and_citation_dedup() {
        let full_json = r#"{"choices":[{"message":{"content":[{"text":"Alpha "},{"text":"beta"}],"annotations":[{"url_citation":{"url":"https://docs.rs/tokio#top","title":"Dup"}},{"url_citation":{"url":"https://rust-lang.org/","title":"Rust"}}]}}],"citations":[{"url":"https://docs.rs/tokio","title":"Tokio","snippet":"Async"},"https://DOCS.RS/tokio?v=1"]}"#;
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Alpha \"}}],\"citations\":[{\"url\":\"https://docs.rs/tokio\",\"title\":\"Tokio\",\"snippet\":\"Async\"}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":[{\"text\":\"beta\"}],\"annotations\":[{\"url_citation\":{\"url\":\"https://DOCS.RS/tokio?v=1\",\"title\":\"Dup\"}},{\"url_citation\":{\"url\":\"https://rust-lang.org/\",\"title\":\"Rust\"}}]}}],\"citations\":[\"https://docs.rs/tokio#dup\"]}\n\n",
            "data: {\"choices\":[],\"citations\":[\"https://RUST-LANG.ORG/?q=1\"]}\n\n",
            "data: [DONE]\n\n",
        );
        let proto = GrokSearchProtocol::ChatCompletions;
        let full = parse_response_payload(proto, "application/json", full_json, 5).unwrap();
        let streamed = parse_response_payload(proto, "application/json", sse, 5).unwrap();
        assert_eq!(streamed.answer, full.answer);
        assert_eq!(streamed.answer.as_deref(), Some("Alpha beta"));
        assert_eq!(streamed.documents, full.documents);
        assert_eq!(streamed.documents.len(), 2);
        assert_eq!(streamed.documents[0].title, "Tokio");
        assert_eq!(streamed.documents[0].text, "Async");
    }

    #[test]
    fn stream_reconciliation_fallback_and_negative_cases() {
        let mut text = String::new();
        reconcile_stream_text(&mut text, "Hello");
        reconcile_stream_text(&mut text, "Hello world");
        reconcile_stream_text(&mut text, "Hello");
        reconcile_stream_text(&mut text, "Other");
        assert_eq!(text, "Hello world");

        let resp = GrokSearchProtocol::Responses;
        let chat = GrokSearchProtocol::ChatCompletions;
        let only = r#"data: {"type":"response.completed","response":{"output_text":"Done","citations":["https://x.ai/a"]}}"#;
        let fallback = parse_response_payload(resp, "text/event-stream", only, 2).unwrap();
        assert_eq!(fallback.answer.as_deref(), Some("Done"));
        assert_eq!(fallback.documents.len(), 1);

        let cases = [
            (
                resp,
                r#"data: {"type":"response.failed","error":{"message":"quota"}}"#,
                "error: quota",
            ),
            (
                chat,
                r#"data: {"error":"limit"}"#,
                "Grok search error: limit",
            ),
            (resp, "data: {bad", "Grok SSE parse failed"),
            (resp, "data: [DONE]", "Grok search returned no content"),
        ];
        for (proto, raw, expected) in cases {
            let err = parse_response_payload(proto, "text/event-stream", raw, 2)
                .err()
                .unwrap();
            assert!(err.contains(expected), "err={err}");
        }
    }
}
