//! `OpenAI` Images (`/images/generations` and `/images/edits`) upstream client.

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, LOCATION};
use serde_json::{Map, Value, json};
use url::Url;

use crate::{calls::CallRecorder, model::Usage, providers::ProviderStore};

use super::{
    GenerateImageReferenceImage, GeneratedImage, ImageGenFailure, MAX_ERROR_BODY_BYTES,
    MAX_IMAGE_DOWNLOAD_REDIRECTS, MAX_IMAGE_RESPONSE_BYTES, ResolvedImageTarget,
    RunGenerateImageRequest, extension_for_mime, extract_json_error_message,
    is_content_safety_message, mime_from_base64_prefix, normalize_mime_type, read_bounded_bytes,
    redact_headers, sniff_image_mime, strip_data_uri, strip_known_chat_suffix, truncate_chars,
};

pub(super) const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com";
pub(super) const DEFAULT_OPENAI_MODEL: &str = "gpt-image-1";

const OPENAI_IMAGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(175);
const IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OpenAiImageEndpoint {
    Generations,
    Edits,
}

impl OpenAiImageEndpoint {
    const fn suffix(self) -> &'static str {
        match self {
            Self::Generations => "/images/generations",
            Self::Edits => "/images/edits",
        }
    }
}

pub(super) fn resolve_openai_endpoint(
    base_url: &str,
    endpoint: OpenAiImageEndpoint,
) -> std::result::Result<String, String> {
    let stripped = strip_known_chat_suffix(base_url);
    let suffix = endpoint.suffix();
    for known in ["/images/generations", "/images/edits"] {
        if let Some(prefix) = stripped.strip_suffix(known) {
            return Ok(format!("{prefix}{suffix}"));
        }
    }
    let parsed = Url::parse(stripped).map_err(|error| format!("invalid base URL: {error}"))?;
    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() {
        Ok(format!("{stripped}/v1{suffix}"))
    } else {
        Ok(format!("{stripped}{suffix}"))
    }
}

fn model_tail(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model).trim()
}

pub(super) fn is_gpt_image_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("gpt-image") || lower.contains("chatgpt-image")
}

fn is_grok_image_model(model: &str) -> bool {
    model_tail(model).to_ascii_lowercase().starts_with("grok")
}

fn is_dalle3_model(model: &str) -> bool {
    model.to_ascii_lowercase().contains("dall-e-3")
}

fn is_dalle2_model(model: &str) -> bool {
    model.to_ascii_lowercase().contains("dall-e-2")
}

/// Maps Cursor's `aspect_ratio` (`"1:1"`, `"4:3"`, `"3:4"`, `"16:9"`, `"9:16"`)
/// into `(size, aspect_ratio)` parameters tailored to the upstream model family.
pub(super) fn map_aspect_ratio<'a>(
    model: &str,
    aspect_ratio: Option<&'a str>,
) -> (Option<&'static str>, Option<&'a str>) {
    let Some(ratio) = aspect_ratio.map(str::trim).filter(|text| !text.is_empty()) else {
        return (None, None);
    };
    if is_grok_image_model(model) {
        return (None, Some(ratio));
    }
    if is_dalle2_model(model) {
        return (Some("1024x1024"), None);
    }
    if is_dalle3_model(model) {
        let size = match ratio {
            "16:9" | "4:3" => "1792x1024",
            "9:16" | "3:4" => "1024x1792",
            _ => "1024x1024",
        };
        return (Some(size), None);
    }
    let size = match ratio {
        "16:9" | "4:3" => "1536x1024",
        "9:16" | "3:4" => "1024x1536",
        _ => "1024x1024",
    };
    (Some(size), None)
}

pub(super) async fn generate(
    providers: &ProviderStore,
    target: &ResolvedImageTarget,
    request: &RunGenerateImageRequest,
    recorder: &CallRecorder,
) -> std::result::Result<GeneratedImage, ImageGenFailure> {
    let endpoint_kind = if request.reference_images.is_empty() {
        OpenAiImageEndpoint::Generations
    } else {
        OpenAiImageEndpoint::Edits
    };
    let endpoint =
        resolve_openai_endpoint(&target.base_url, endpoint_kind).map_err(ImageGenFailure::plain)?;
    let url = Url::parse(&endpoint)
        .map_err(|error| ImageGenFailure::plain(format!("invalid endpoint URL: {error}")))?;
    let client = providers
        .http_client_for(&url)
        .map_err(|error| ImageGenFailure::plain(error.to_string()))?;

    let prompt = request.description.trim();
    let (size, ratio_param) = map_aspect_ratio(&target.model, request.aspect_ratio.as_deref());

    let (content_type, body_bytes, logged_body) = if request.reference_images.is_empty() {
        let body = build_generation_json(&target.model, prompt, size, ratio_param);
        let bytes = serde_json::to_vec(&body).map_err(|error| {
            ImageGenFailure::plain(format!("serialize request failed: {error}"))
        })?;
        ("application/json".to_owned(), bytes, body)
    } else {
        let (boundary, bytes, summary) = build_multipart_body(
            &target.model,
            prompt,
            size,
            ratio_param,
            &request.reference_images,
        )
        .map_err(ImageGenFailure::plain)?;
        (
            format!("multipart/form-data; boundary={boundary}"),
            bytes,
            summary,
        )
    };

    let mut headers_log = vec![
        ("accept".to_owned(), "application/json".to_owned()),
        ("content-type".to_owned(), content_type.clone()),
    ];
    let mut http_req = client
        .post(url)
        .timeout(OPENAI_IMAGE_REQUEST_TIMEOUT)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, &content_type);
    if !target.api_key.is_empty() {
        let bearer = format!("Bearer {}", target.api_key);
        headers_log.push(("authorization".to_owned(), bearer.clone()));
        http_req = http_req.header(AUTHORIZATION, bearer);
    }

    recorder
        .request(redact_headers(&headers_log), &logged_body)
        .await;

    let mut response =
        http_req.body(body_bytes).send().await.map_err(|error| {
            ImageGenFailure::plain(format!("OpenAI image request failed: {error}"))
        })?;

    let status = response.status().as_u16();
    recorder.response_headers(status).await;

    if !(200..300).contains(&status) {
        let err_bytes = read_bounded_bytes(&mut response, MAX_ERROR_BODY_BYTES, "OpenAI error")
            .await
            .map_err(ImageGenFailure::plain)?;
        recorder.response_chunk(&err_bytes).await;
        return Err(parse_error_response(status, &err_bytes));
    }

    let resp_bytes = read_bounded_bytes(&mut response, MAX_IMAGE_RESPONSE_BYTES, "OpenAI image")
        .await
        .map_err(ImageGenFailure::plain)?;
    parse_success_response(providers, &resp_bytes).await
}

fn build_generation_json(
    model: &str,
    prompt: &str,
    size: Option<&str>,
    aspect_ratio: Option<&str>,
) -> Value {
    let mut map = Map::new();
    map.insert("model".into(), Value::String(model.to_owned()));
    map.insert("prompt".into(), Value::String(prompt.to_owned()));
    map.insert("n".into(), json!(1));
    if let Some(size) = size {
        map.insert("size".into(), Value::String(size.to_owned()));
    }
    if let Some(aspect_ratio) = aspect_ratio {
        map.insert(
            "aspect_ratio".into(),
            Value::String(aspect_ratio.to_owned()),
        );
    }
    if !is_gpt_image_model(model) {
        map.insert("response_format".into(), Value::String("b64_json".into()));
    }
    Value::Object(map)
}

pub(super) fn build_multipart_body(
    model: &str,
    prompt: &str,
    size: Option<&str>,
    aspect_ratio: Option<&str>,
    reference_images: &[GenerateImageReferenceImage],
) -> std::result::Result<(String, Vec<u8>, Value), String> {
    let boundary = format!("----CursorByokImage{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::new();

    push_text_part(&mut body, &boundary, "model", model);
    push_text_part(&mut body, &boundary, "prompt", prompt);
    push_text_part(&mut body, &boundary, "n", "1");
    if let Some(size) = size {
        push_text_part(&mut body, &boundary, "size", size);
    }
    if let Some(aspect_ratio) = aspect_ratio {
        push_text_part(&mut body, &boundary, "aspect_ratio", aspect_ratio);
    }
    if !is_gpt_image_model(model) {
        push_text_part(&mut body, &boundary, "response_format", "b64_json");
    }

    let field_name = if reference_images.len() > 1 {
        "image[]"
    } else {
        "image"
    };
    let mut image_summaries = Vec::with_capacity(reference_images.len());
    for (idx, image) in reference_images.iter().enumerate() {
        let (uri_mime, payload) = strip_data_uri(&image.data);
        let cleaned_b64: String = payload
            .chars()
            .filter(|ch| !ch.is_ascii_whitespace())
            .collect();
        let bytes = BASE64_STANDARD
            .decode(&cleaned_b64)
            .map_err(|error| format!("invalid reference image #{idx} base64: {error}"))?;
        if bytes.is_empty() {
            return Err(format!("reference image #{idx} is empty"));
        }
        let mime = uri_mime
            .and_then(normalize_mime_type)
            .or_else(|| normalize_mime_type(&image.mime_type))
            .unwrap_or_else(|| sniff_image_mime(&bytes));
        let ext = extension_for_mime(mime);
        let filename = format!("reference_{idx}.{ext}");
        push_file_part(&mut body, &boundary, field_name, &filename, mime, &bytes);
        image_summaries.push(json!({
            "mimeType": mime,
            "byteLength": bytes.len(),
        }));
    }

    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    let mut summary = build_generation_json(model, prompt, size, aspect_ratio);
    if let Some(obj) = summary.as_object_mut() {
        obj.insert("endpoint".into(), Value::String("images/edits".into()));
        obj.insert("referenceImages".into(), Value::Array(image_summaries));
    }
    Ok((boundary, body, summary))
}

fn push_text_part(buf: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    buf.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
            .as_bytes(),
    );
    buf.extend_from_slice(value.as_bytes());
    buf.extend_from_slice(b"\r\n");
}

fn push_file_part(
    buf: &mut Vec<u8>,
    boundary: &str,
    name: &str,
    filename: &str,
    content_type: &str,
    bytes: &[u8],
) {
    buf.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    buf.extend_from_slice(bytes);
    buf.extend_from_slice(b"\r\n");
}

fn parse_error_response(status: u16, bytes: &[u8]) -> ImageGenFailure {
    let detail = extract_json_error_message(bytes).unwrap_or_else(|| {
        let raw = String::from_utf8_lossy(bytes);
        truncate_chars(raw.trim(), 300)
    });
    let message = if detail.is_empty() {
        format!("OpenAI image request failed with HTTP {status}")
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

async fn parse_success_response(
    providers: &ProviderStore,
    bytes: &[u8],
) -> std::result::Result<GeneratedImage, ImageGenFailure> {
    let root: Value = serde_json::from_slice(bytes).map_err(|error| {
        ImageGenFailure::plain(format!("invalid OpenAI image JSON response: {error}"))
    })?;
    let usage = parse_openai_usage(root.get("usage"));
    let output_format = root
        .get("output_format")
        .and_then(Value::as_str)
        .and_then(normalize_mime_type);
    let item = root
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or_else(|| ImageGenFailure::plain("OpenAI image response contained no images"))?;

    if let Some(b64_raw) = item
        .get("b64_json")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        let (uri_mime, payload) = strip_data_uri(b64_raw);
        let mime_type = uri_mime
            .and_then(normalize_mime_type)
            .or(output_format)
            .unwrap_or_else(|| mime_from_base64_prefix(payload))
            .to_owned();
        let summary = json!({
            "source": "b64_json",
            "mimeType": mime_type,
            "base64Length": payload.len(),
        });
        return Ok(GeneratedImage {
            image_data: payload.to_owned(),
            mime_type,
            usage,
            summary,
        });
    }

    if let Some(image_url) = item
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        if let (Some(uri_mime), payload) = strip_data_uri(image_url) {
            let mime_type = normalize_mime_type(uri_mime)
                .or(output_format)
                .unwrap_or_else(|| mime_from_base64_prefix(payload))
                .to_owned();
            let summary = json!({
                "source": "data_uri",
                "mimeType": mime_type,
                "base64Length": payload.len(),
            });
            return Ok(GeneratedImage {
                image_data: payload.to_owned(),
                mime_type,
                usage,
                summary,
            });
        }
        let (downloaded, header_mime) = download_image_url(providers, image_url)
            .await
            .map_err(ImageGenFailure::plain)?;
        let mime_type = header_mime
            .or(output_format)
            .unwrap_or_else(|| sniff_image_mime(&downloaded))
            .to_owned();
        let encoded = BASE64_STANDARD.encode(&downloaded);
        let summary = json!({
            "source": "url",
            "url": image_url,
            "mimeType": mime_type,
            "byteLength": downloaded.len(),
        });
        return Ok(GeneratedImage {
            image_data: encoded,
            mime_type,
            usage,
            summary,
        });
    }

    Err(ImageGenFailure::plain(
        "OpenAI image response contained neither b64_json nor url",
    ))
}

fn parse_openai_usage(value: Option<&Value>) -> Option<Usage> {
    let val = value?;
    let obj = val.as_object()?;
    let input = obj.get("input_tokens").and_then(Value::as_u64);
    let output = obj.get("output_tokens").and_then(Value::as_u64);
    let total = obj.get("total_tokens").and_then(Value::as_u64);
    let cache_read = val
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64);
    if input.is_none() && output.is_none() && total.is_none() && cache_read.is_none() {
        return None;
    }
    let mut usage = Usage::new(input, output, total);
    usage.cache_read_tokens = cache_read;
    Some(usage)
}

async fn download_image_url(
    providers: &ProviderStore,
    initial_url: &str,
) -> std::result::Result<(Vec<u8>, Option<&'static str>), String> {
    let mut current =
        Url::parse(initial_url).map_err(|error| format!("invalid generated image URL: {error}"))?;

    for _hop in 0..=MAX_IMAGE_DOWNLOAD_REDIRECTS {
        if !matches!(current.scheme(), "http" | "https") {
            return Err(format!(
                "refusing non-HTTP generated image URL scheme '{}'",
                current.scheme()
            ));
        }
        let client = providers
            .http_client_for(&current)
            .map_err(|error| error.to_string())?;
        let mut response = client
            .get(current.clone())
            .timeout(IMAGE_DOWNLOAD_TIMEOUT)
            .send()
            .await
            .map_err(|error| format!("failed to download generated image: {error}"))?;
        let status = response.status();
        if status.is_redirection() {
            let next = resolve_redirect(&current, response.headers())?;
            current = next;
            continue;
        }
        if !status.is_success() {
            return Err(format!(
                "generated image download failed with HTTP {status}"
            ));
        }
        let header_mime = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(normalize_mime_type);
        let bytes = read_bounded_bytes(
            &mut response,
            MAX_IMAGE_RESPONSE_BYTES,
            "generated image download",
        )
        .await?;
        if bytes.is_empty() {
            return Err("downloaded generated image is empty".to_owned());
        }
        return Ok((bytes, header_mime));
    }

    Err("too many redirects while downloading generated image".to_owned())
}

fn resolve_redirect(base: &Url, headers: &HeaderMap) -> std::result::Result<Url, String> {
    let location = headers
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "image download redirect missing Location header".to_owned())?;
    base.join(location)
        .map_err(|error| format!("invalid image download redirect URL: {error}"))
}

#[cfg(test)]
mod tests {
    use super::parse_openai_usage;
    use crate::model::Usage;
    use serde_json::Value;

    fn parse_json(raw: &str) -> Option<Usage> {
        let value: Value = serde_json::from_str(raw).expect("valid test JSON");
        parse_openai_usage(Some(&value))
    }

    #[test]
    fn parse_openai_usage_returns_none_without_usable_counts() {
        assert_eq!(parse_openai_usage(None), None, "missing usage field");
        for raw in ["null", "[]", r#""123""#, "42", "true", "{}"] {
            assert_eq!(parse_json(raw), None, "{raw}");
        }
        for raw in [
            r#"{"cached_tokens":8,"input_tokens_details":{"text_tokens":10,"image_tokens":5},"output_tokens_details":{"reasoning_tokens":9}}"#,
            r#"{"input_tokens":null,"output_tokens":false,"total_tokens":[],"input_tokens_details":"bad"}"#,
            r#"{"input_tokens":-1,"output_tokens":12.0,"total_tokens":18446744073709551616,"input_tokens_details":{"cached_tokens":"5"}}"#,
        ] {
            assert_eq!(parse_json(raw), None, "{raw}");
        }
    }

    #[test]
    fn parse_openai_usage_distinguishes_fields_partial_counts_cache_miss_and_zeros() {
        assert_eq!(
            parse_json(
                r#"{"input_tokens":120,"output_tokens":250,"total_tokens":370,"input_tokens_details":{"text_tokens":40,"image_tokens":80,"cached_tokens":30},"output_tokens_details":{"reasoning_tokens":9}}"#,
            ),
            Some(Usage {
                input_tokens: Some(120),
                context_input_tokens: Some(120),
                output_tokens: Some(250),
                total_tokens: Some(370),
                cache_read_tokens: Some(30),
                cache_write_tokens: None,
                reasoning_tokens: None,
            }),
            "full usage maps cached_tokens and leaves unmapped fields None"
        );
        for (raw, expected) in [
            (
                r#"{"input_tokens":12,"input_tokens_details":{"text_tokens":12}}"#,
                Usage::new(Some(12), None, None),
            ),
            (
                r#"{"input_tokens":12,"input_tokens_details":{"cached_tokens":0}}"#,
                Usage::new(Some(12), None, None).with_cache_read(Some(0)),
            ),
            (r#"{"output_tokens":40}"#, Usage::new(None, Some(40), None)),
            (r#"{"total_tokens":55}"#, Usage::new(None, None, Some(55))),
            (
                r#"{"input_tokens_details":{"cached_tokens":0}}"#,
                Usage::default().with_cache_read(Some(0)),
            ),
            (
                r#"{"input_tokens":0,"output_tokens":0,"total_tokens":0,"input_tokens_details":{"cached_tokens":0}}"#,
                Usage::new(Some(0), Some(0), Some(0)).with_cache_read(Some(0)),
            ),
        ] {
            assert_eq!(parse_json(raw), Some(expected), "{raw}");
        }
    }

    #[test]
    fn parse_openai_usage_accepts_u64_max_and_drops_invalid_or_overflowing_fields() {
        for (raw, expected) in [
            (
                r#"{"input_tokens":18446744073709551615,"output_tokens":0,"input_tokens_details":{"cached_tokens":18446744073709551615}}"#,
                Usage::new(Some(u64::MAX), Some(0), None).with_cache_read(Some(u64::MAX)),
            ),
            (
                r#"{"input_tokens":18446744073709551616,"output_tokens":42,"total_tokens":"99","input_tokens_details":{"cached_tokens":1.5}}"#,
                Usage::new(None, Some(42), None),
            ),
            (
                r#"{"input_tokens":10,"output_tokens":-3,"total_tokens":true,"input_tokens_details":[7]}"#,
                Usage::new(Some(10), None, None),
            ),
        ] {
            assert_eq!(parse_json(raw), Some(expected), "{raw}");
        }
    }
}
