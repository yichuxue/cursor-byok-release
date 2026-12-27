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
            if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data"))
                && let Some(raw_data) = inline
                    .get("data")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
            {
                let (uri_mime, payload) = strip_data_uri(raw_data);
                let declared_mime = inline
                    .get("mimeType")
                    .or_else(|| inline.get("mime_type"))
                    .and_then(Value::as_str)
                    .and_then(normalize_mime_type);
                let mime_type = uri_mime
                    .and_then(normalize_mime_type)
                    .or(declared_mime)
                    .unwrap_or_else(|| mime_from_base64_prefix(payload))
                    .to_owned();
                let summary = json!({
                    "source": "gemini_inline_data",
                    "mimeType": mime_type,
                    "base64Length": payload.len(),
                    "text": (!text_notes.is_empty()).then(|| text_notes.join("\n")),
                });
                return Ok(GeneratedImage {
                    image_data: payload.to_owned(),
                    mime_type,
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{parse_gemini_usage, parse_success_response};
    use crate::model::Usage;

    #[test]
    fn parse_gemini_usage_preserves_totals_and_optional_cache_detail() {
        let full = json!({
            "promptTokenCount": 33, "candidatesTokenCount": 1290, "totalTokenCount": 1400,
            "cachedContentTokenCount": 12, "thoughtsTokenCount": 77,
        });
        assert_eq!(
            parse_gemini_usage(Some(&full)),
            Some(Usage {
                input_tokens: Some(33),
                context_input_tokens: Some(33),
                output_tokens: Some(1290),
                total_tokens: Some(1400),
                cache_read_tokens: Some(12),
                cache_write_tokens: None,
                reasoning_tokens: None,
            })
        );
        for (metadata, expected) in [
            (
                json!({ "totalTokenCount": 512 }),
                Usage::new(None, None, Some(512)),
            ),
            (
                json!({ "cachedContentTokenCount": 0 }),
                Usage::new(None, None, None).with_cache_read(Some(0)),
            ),
            (
                json!({
                    "promptTokenCount": 40, "candidatesTokenCount": 120,
                    "totalTokenCount": null, "cachedContentTokenCount": -5,
                }),
                Usage::new(Some(40), Some(120), None),
            ),
        ] {
            assert_eq!(parse_gemini_usage(Some(&metadata)), Some(expected));
        }
    }

    #[test]
    fn parse_gemini_usage_rejects_missing_and_non_u64_metadata() {
        assert_eq!(parse_gemini_usage(None), None);
        for metadata in [
            json!(null),
            json!([]),
            json!("42"),
            json!({}),
            json!({ "thoughtsTokenCount": 99 }),
            json!({
                "promptTokenCount": -1, "candidatesTokenCount": "5",
                "totalTokenCount": 3.5, "cachedContentTokenCount": null,
            }),
        ] {
            assert_eq!(parse_gemini_usage(Some(&metadata)), None);
        }
    }

    #[test]
    fn parse_success_response_propagates_present_and_missing_usage() {
        for (payload, expected) in [
            (
                json!({
                    "candidates": [{ "content": { "parts": [{ "inlineData": { "mimeType": "image/png", "data": "iVBORw0KGgo=" } }] } }],
                    "usageMetadata": { "promptTokenCount": 18, "totalTokenCount": 25, "cachedContentTokenCount": 6 }
                }),
                Some(Usage::new(Some(18), None, Some(25)).with_cache_read(Some(6))),
            ),
            (
                json!({
                    "candidates": [{ "content": { "parts": [{ "inline_data": { "mime_type": "image/png", "data": "iVBORw0KGgo=" } }] } }]
                }),
                None,
            ),
        ] {
            let bytes = serde_json::to_vec(&payload).expect("response fixture serializes");
            let parsed = parse_success_response(&bytes)
                .unwrap_or_else(|err| panic!("response fixture should parse: {}", err.message));
            assert_eq!(parsed.usage, expected);
        }
    }
}
