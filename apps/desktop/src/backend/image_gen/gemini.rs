//! Gemini native `:generateContent` (`responseModalities: ["TEXT", "IMAGE"]`)
//! upstream client.

use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{Map, Value, json};
use url::Url;

use crate::{calls::CallRecorder, model::Usage, providers::ProviderStore};

use super::{
    GeneratedImage, ImageGenFailure, MAX_ERROR_BODY_BYTES, MAX_IMAGE_RESPONSE_BYTES,
    ResolvedImageTarget, RunGenerateImageRequest, extract_json_error_message,
    is_content_safety_message, mime_from_base64_prefix, normalize_mime_type, read_bounded_bytes,
    redact_headers, strip_data_uri, strip_known_chat_suffix, truncate_chars,
};

pub(super) const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub(super) const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash-image";

const GEMINI_IMAGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(175);
const GOOGLE_GEMINI_HOST: &str = "generativelanguage.googleapis.com";

pub(super) fn resolve_gemini_endpoint(
    base_url: &str,
    model: &str,
) -> std::result::Result<String, String> {
    let stripped = strip_known_chat_suffix(base_url);
    let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    if clean_model.is_empty() {
        return Err("Gemini image model name must not be empty".to_owned());
    }
    if stripped.ends_with(":generateContent") {
        return Ok(stripped.to_owned());
    }
    let parsed =
        Url::parse(stripped).map_err(|error| format!("invalid Gemini base URL: {error}"))?;
    let path = parsed.path().trim_end_matches('/');
    if path.ends_with("/v1beta") || path.ends_with("/v1") || path.ends_with("/v1alpha") {
        Ok(format!("{stripped}/models/{clean_model}:generateContent"))
    } else if path.ends_with("/models") {
        Ok(format!("{stripped}/{clean_model}:generateContent"))
    } else {
        Ok(format!(
            "{stripped}/v1beta/models/{clean_model}:generateContent"
        ))
    }
}

pub(super) async fn generate(
    providers: &ProviderStore,
    target: &ResolvedImageTarget,
    request: &RunGenerateImageRequest,
    recorder: &CallRecorder,
) -> std::result::Result<GeneratedImage, ImageGenFailure> {
    let endpoint =
        resolve_gemini_endpoint(&target.base_url, &target.model).map_err(ImageGenFailure::plain)?;
    let url = Url::parse(&endpoint)
        .map_err(|error| ImageGenFailure::plain(format!("invalid endpoint URL: {error}")))?;
    let client = providers
        .http_client_for(&url)
        .map_err(|error| ImageGenFailure::plain(error.to_string()))?;

    let (body, logged_body) = build_request_body(request);
    let body_bytes = serde_json::to_vec(&body).map_err(|error| {
        ImageGenFailure::plain(format!("serialize Gemini request failed: {error}"))
    })?;

    let is_official_google = url
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case(GOOGLE_GEMINI_HOST));

    let mut headers_log = vec![
        ("accept".to_owned(), "application/json".to_owned()),
        ("content-type".to_owned(), "application/json".to_owned()),
    ];
    let mut http_req = client
        .post(url)
        .timeout(GEMINI_IMAGE_REQUEST_TIMEOUT)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json");

    if !target.api_key.is_empty() {
        headers_log.push(("x-goog-api-key".to_owned(), target.api_key.clone()));
        http_req = http_req.header("x-goog-api-key", &target.api_key);
        // Google AI Studio rejects Bearer tokens when passed an API key, whereas
        // third-party Gemini proxies frequently inspect `Authorization`.
        if !is_official_google {
            let bearer = format!("Bearer {}", target.api_key);
            headers_log.push(("authorization".to_owned(), bearer.clone()));
            http_req = http_req.header(AUTHORIZATION, bearer);
        }
    }

    recorder
        .request(redact_headers(&headers_log), &logged_body)
        .await;

    let mut response =
        http_req.body(body_bytes).send().await.map_err(|error| {
            ImageGenFailure::plain(format!("Gemini image request failed: {error}"))
        })?;

    let status = response.status().as_u16();
    recorder.response_headers(status).await;

    if !(200..300).contains(&status) {
        let err_bytes = read_bounded_bytes(&mut response, MAX_ERROR_BODY_BYTES, "Gemini error")
            .await
            .map_err(ImageGenFailure::plain)?;
        recorder.response_chunk(&err_bytes).await;
        return Err(parse_error_response(status, &err_bytes));
    }

    let resp_bytes = read_bounded_bytes(&mut response, MAX_IMAGE_RESPONSE_BYTES, "Gemini image")
        .await
        .map_err(ImageGenFailure::plain)?;
    parse_success_response(&resp_bytes)
}

fn build_request_body(request: &RunGenerateImageRequest) -> (Value, Value) {
    let mut parts = Vec::with_capacity(1 + request.reference_images.len());
    let mut logged_parts = Vec::with_capacity(1 + request.reference_images.len());

    let text_part = json!({ "text": request.description.trim() });
    parts.push(text_part.clone());
    logged_parts.push(text_part);

    for image in &request.reference_images {
        let (uri_mime, payload) = strip_data_uri(&image.data);
        let cleaned_b64: String = payload
            .chars()
            .filter(|ch| !ch.is_ascii_whitespace())
            .collect();
        let mime = uri_mime
            .and_then(normalize_mime_type)
            .or_else(|| normalize_mime_type(&image.mime_type))
            .unwrap_or_else(|| mime_from_base64_prefix(&cleaned_b64));
        parts.push(json!({
            "inlineData": {
                "mimeType": mime,
                "data": cleaned_b64,
            }
        }));
        logged_parts.push(json!({
            "inlineData": {
                "mimeType": mime,
                "base64Length": cleaned_b64.len(),
            }
        }));
    }

    let mut gen_config = Map::new();
    gen_config.insert("responseModalities".into(), json!(["TEXT", "IMAGE"]));
    if let Some(ratio) = request
        .aspect_ratio
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        gen_config.insert("imageConfig".into(), json!({ "aspectRatio": ratio }));
    }

    let body = json!({
        "contents": [{
            "role": "user",
            "parts": parts,
        }],
        "generationConfig": Value::Object(gen_config.clone()),
    });
    let logged = json!({
        "contents": [{
            "role": "user",
            "parts": logged_parts,
        }],
        "generationConfig": Value::Object(gen_config),
    });
    (body, logged)
}

fn parse_error_response(status: u16, bytes: &[u8]) -> ImageGenFailure {
    let detail = extract_json_error_message(bytes).unwrap_or_else(|| {
        let raw = String::from_utf8_lossy(bytes);
        truncate_chars(raw.trim(), 300)
    });
    let message = if detail.is_empty() {
        format!("Gemini image request failed with HTTP {status}")
    } else {
        detail
    };
    let raw_lower = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    let content_safety_blocked =
        is_content_safety_message(&message) || is_content_safety_message(&raw_lower);
    ImageGenFailure {
        message,
        provider_status_code: Some(i32::from(status)),
        content_safety_blocked,
    }
}

fn parse_success_response(bytes: &[u8]) -> std::result::Result<GeneratedImage, ImageGenFailure> {
    let root: Value = serde_json::from_slice(bytes).map_err(|error| {
        ImageGenFailure::plain(format!("invalid Gemini JSON response: {error}"))
    })?;
    let usage = parse_gemini_usage(root.get("usageMetadata"));

    if let Some(block_reason) = root
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        return Err(ImageGenFailure {
            message: format!("Gemini blocked image prompt: {block_reason}"),
            provider_status_code: None,
            content_safety_blocked: true,
        });
    }

    let candidates = root
        .get("candidates")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);

    let mut text_notes = Vec::new();
    let mut safety_reason: Option<String> = None;

    for candidate in candidates {
        if let Some(finish_reason) = candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            && is_safety_finish_reason(finish_reason)
        {
            safety_reason = Some(finish_reason.to_owned());
        }

        let Some(parts) = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
        else {
            continue;
        };

        for part in parts {
            if let Some(text) = part
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                text_notes.push(text.to_owned());
            }
            if let Some((payload, mime_type)) = extract_inline_image(part) {
                let summary = json!({
                    "source": "gemini_inline_data",
                    "mimeType": mime_type,
                    "base64Length": payload.len(),
                    "text": (!text_notes.is_empty()).then(|| text_notes.join("\n")),
                });
                return Ok(GeneratedImage {
                    image_data: payload.to_owned(),
                    mime_type: mime_type.to_owned(),
                    usage,
                    summary,
                });
            }
        }
    }

    if let Some(reason) = safety_reason {
        return Err(ImageGenFailure {
            message: format!("Gemini blocked image generation ({reason})"),
            provider_status_code: None,
            content_safety_blocked: true,
        });
    }

    if !text_notes.is_empty() {
        return Err(ImageGenFailure::plain(format!(
            "Gemini returned text without an image: {}",
            truncate_chars(&text_notes.join(" "), 300)
        )));
    }

    Err(ImageGenFailure::plain(
        "Gemini response contained no generated image",
    ))
}

fn extract_inline_image(part: &Value) -> Option<(&str, &'static str)> {
    ["inlineData", "inline_data"].into_iter().find_map(|key| {
        let inline = part.get(key)?;
        let (uri_mime, payload) = strip_data_uri(inline.get("data").and_then(Value::as_str)?);
        if payload.is_empty() {
            return None;
        }
        let declared_mime = ["mimeType", "mime_type"].into_iter().find_map(|mime_key| {
            inline
                .get(mime_key)
                .and_then(Value::as_str)
                .and_then(normalize_mime_type)
        });
        let mime_type = uri_mime
            .and_then(normalize_mime_type)
            .or(declared_mime)
            .unwrap_or_else(|| mime_from_base64_prefix(payload));
        Some((payload, mime_type))
    })
}

fn is_safety_finish_reason(reason: &str) -> bool {
    matches!(
        reason.to_ascii_uppercase().as_str(),
        "SAFETY"
            | "IMAGE_SAFETY"
            | "PROHIBITED_CONTENT"
            | "IMAGE_PROHIBITED_CONTENT"
            | "RECITATION"
            | "BLOCKLIST"
            | "SPII"
    )
}

#[cfg(test)]
#[test]
fn parse_success_response_handles_inline_aliases_and_priority() {
    let png = "iVBORw0KGgoAAAAN";
    let ok = |body: Value| {
        parse_success_response(&serde_json::to_vec(&body).expect("json"))
            .unwrap_or_else(|err| panic!("expected image: {}", err.message))
    };
    for (bad_inline, bad_mime) in [
        (Value::Null, Value::Null),
        (json!({}), json!("")),
        (json!({ "data": "   " }), json!("application/octet-stream")),
        (json!({ "data": "data:image/png;base64,   " }), json!(42)),
    ] {
        let img = ok(json!({
            "candidates": [{ "content": { "parts": [
                { "text": "Draft note", "inlineData": { "data": "data:image/png;base64," } },
                { "inlineData": bad_inline, "inline_data": { "mimeType": bad_mime, "mime_type": "image/webp", "data": png } }
            ]}}],
            "usageMetadata": { "promptTokenCount": 7, "candidatesTokenCount": 11, "totalTokenCount": 18 }
        }));
        assert_eq!(img.image_data, png);
        assert_eq!(img.mime_type, "image/webp");
        assert_eq!(img.summary["text"], "Draft note");
        assert_eq!(img.usage, Some(Usage::new(Some(7), Some(11), Some(18))));
    }
    for (part, expected_mime) in [
        (
            json!({ "inlineData": { "mimeType": "image/jpeg", "mime_type": "image/webp", "data": png }, "inline_data": { "mime_type": "image/gif", "data": "R0lGODlhAQABAAAA" } }),
            "image/jpeg",
        ),
        (
            json!({ "inlineData": { "mimeType": "image/jpeg", "mime_type": "image/webp", "data": format!("data:image/gif;base64,{png}") } }),
            "image/gif",
        ),
    ] {
        let img = ok(json!({ "candidates": [{ "content": { "parts": [part] } }] }));
        assert_eq!(img.image_data, png);
        assert_eq!(img.mime_type, expected_mime);
    }
    let safety = json!({ "candidates": [{ "finishReason": "IMAGE_SAFETY", "content": { "parts": [{ "inlineData": { "data": "data:image/png;base64," } }] } }] });
    let Err(err) = parse_success_response(&serde_json::to_vec(&safety).expect("json")) else {
        panic!("expected safety error");
    };
    assert!(
        err.content_safety_blocked && err.message.contains("IMAGE_SAFETY"),
        "missing safety"
    );
}

fn parse_gemini_usage(value: Option<&Value>) -> Option<Usage> {
    let obj = value?.as_object()?;
    let input = obj.get("promptTokenCount").and_then(Value::as_u64);
    let output = obj.get("candidatesTokenCount").and_then(Value::as_u64);
    let total = obj.get("totalTokenCount").and_then(Value::as_u64);
    let cache_read = obj.get("cachedContentTokenCount").and_then(Value::as_u64);
    if input.is_none() && output.is_none() && total.is_none() && cache_read.is_none() {
        return None;
    }
    let mut usage = Usage::new(input, output, total);
    usage.cache_read_tokens = cache_read;
    Some(usage)
}
