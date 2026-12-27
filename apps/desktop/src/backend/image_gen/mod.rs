//! Local BYOK handler for `/aiserver.v1.AiService/RunGenerateImage`.
//!
//! When `mode` is [`ImageGenMode::Upstream`] (the default), requests are
//! transparently forwarded to Cursor upstream. When switched to
//! [`ImageGenMode::Local`], requests are dispatched to either an `OpenAI` Images
//! (`/images/generations`, `/images/edits`) or Gemini (`:generateContent`)
//! endpoint using either an existing BYOK provider or a custom endpoint.

pub mod config;
mod gemini;
mod openai;
#[cfg(test)]
mod tests;

use std::{sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::Extension,
    http::{Request, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use prost::Message;
use serde_json::{Map, Value};

use crate::{
    Result,
    backend::proxy::{self, CursorProxy},
    calls::{CallRecorder, CallStore, NewLlmCall, is_sensitive_header},
    model::Usage,
    protocol,
    provider::FinishReason,
    providers::ProviderStore,
};

pub use config::{
    ImageGenCredentialSource, ImageGenMode, ImageGenPatch, ImageGenProtocol, ImageGenSettings,
    ImageGenState, shared_settings,
};

use self::config::ImageGenConfig;

/// RPC path owned by the Image Generation module.
pub(crate) const IMAGE_GEN_PATHS: [&str; 1] = ["/aiserver.v1.AiService/RunGenerateImage"];

const IMAGE_GEN_TIMEOUT: Duration = Duration::from_secs(180);
pub(super) const MAX_IMAGE_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(super) const MAX_IMAGE_DOWNLOAD_REDIRECTS: usize = 5;

#[derive(Clone, PartialEq, Message)]
pub(crate) struct GenerateImageReferenceImage {
    #[prost(string, tag = "1")]
    pub data: String,
    #[prost(string, tag = "2")]
    pub mime_type: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunGenerateImageRequest {
    #[prost(string, tag = "1")]
    pub description: String,
    #[prost(message, repeated, tag = "2")]
    pub reference_images: Vec<GenerateImageReferenceImage>,
    #[prost(string, tag = "3")]
    pub model_id: String,
    #[prost(bool, tag = "4")]
    pub max_mode: bool,
    #[prost(string, optional, tag = "5")]
    pub aspect_ratio: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunGenerateImageSuccess {
    #[prost(string, tag = "1")]
    pub image_data: String,
    #[prost(string, tag = "2")]
    pub mime_type: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunGenerateImageError {
    #[prost(string, tag = "1")]
    pub error: String,
    #[prost(bool, tag = "2")]
    pub model_restricted: bool,
    #[prost(int32, optional, tag = "3")]
    pub provider_status_code: Option<i32>,
    #[prost(bool, tag = "4")]
    pub content_safety_blocked: bool,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RunGenerateImageResponse {
    #[prost(oneof = "run_generate_image_response::Result", tags = "1, 2")]
    pub result: Option<run_generate_image_response::Result>,
}

pub(crate) mod run_generate_image_response {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Result {
        #[prost(message, tag = "1")]
        Success(super::RunGenerateImageSuccess),
        #[prost(message, tag = "2")]
        Error(super::RunGenerateImageError),
    }
}

pub(super) struct GeneratedImage {
    pub image_data: String,
    pub mime_type: String,
    pub usage: Option<Usage>,
    pub summary: Value,
}

pub(super) struct ImageGenFailure {
    pub message: String,
    pub provider_status_code: Option<i32>,
    pub content_safety_blocked: bool,
}

impl ImageGenFailure {
    pub(super) fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            provider_status_code: None,
            content_safety_blocked: false,
        }
    }
}

pub(super) struct ResolvedImageTarget {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub call_provider_type: String,
    pub call_provider_url: String,
    pub call_model_hash: String,
    pub display_name: String,
}

struct CancelOnDrop {
    recorder: Option<CallRecorder>,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let Some(recorder) = self.recorder.take() else {
            return;
        };
        if recorder.is_finished() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            recorder.cancelled().await;
        });
    }
}

/// Handles `/aiserver.v1.AiService/RunGenerateImage`.
pub(super) async fn run_generate_image(
    Extension(settings): Extension<Arc<ImageGenSettings>>,
    Extension(providers): Extension<ProviderStore>,
    Extension(calls): Extension<CallStore>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let config = settings.config();
    if config.mode == ImageGenMode::Upstream {
        return proxy::forward_request(&proxy, request).await;
    }

    let (_parts, body) = super::buffered(request).await?;
    let decoded: RunGenerateImageRequest = protocol::decode_unary(&body)?;
    if decoded.description.trim().is_empty() {
        return Ok(error_response(ImageGenFailure::plain(
            "Image generation prompt must not be empty.",
        )));
    }

    let target = match resolve_target(&config, &providers) {
        Ok(target) => target,
        Err(failure) => return Ok(error_response(failure)),
    };

    let recorder = start_recorder(&calls, &target).await;
    let mut cancel_guard = CancelOnDrop {
        recorder: Some(recorder.clone()),
    };

    let generation = match config.protocol {
        ImageGenProtocol::OpenAiImages => {
            tokio::time::timeout(
                IMAGE_GEN_TIMEOUT,
                openai::generate(&providers, &target, &decoded, &recorder),
            )
            .await
        }
        ImageGenProtocol::Gemini => {
            tokio::time::timeout(
                IMAGE_GEN_TIMEOUT,
                gemini::generate(&providers, &target, &decoded, &recorder),
            )
            .await
        }
    };

    match generation {
        Ok(Ok(image)) => {
            if let Some(usage) = image.usage {
                recorder.usage(usage).await;
            }
            if let Ok(bytes) = serde_json::to_vec(&image.summary) {
                recorder.response_chunk(&bytes).await;
            }
            recorder.completed(FinishReason::Stop).await;
            cancel_guard.recorder = None;
            Ok(super::proto_response(&RunGenerateImageResponse {
                result: Some(run_generate_image_response::Result::Success(
                    RunGenerateImageSuccess {
                        image_data: image.image_data,
                        mime_type: image.mime_type,
                    },
                )),
            }))
        }
        Ok(Err(failure)) => {
            let err = crate::Error::Provider(failure.message.clone());
            recorder.failed(&err).await;
            cancel_guard.recorder = None;
            Ok(error_response(failure))
        }
        Err(_elapsed) => {
            recorder.cancelled().await;
            cancel_guard.recorder = None;
            Ok(error_response(ImageGenFailure {
                message: format!(
                    "Image generation timed out after {}s",
                    IMAGE_GEN_TIMEOUT.as_secs()
                ),
                provider_status_code: Some(504),
                content_safety_blocked: false,
            }))
        }
    }
}

fn error_response(failure: ImageGenFailure) -> Response<Body> {
    super::proto_response(&RunGenerateImageResponse {
        result: Some(run_generate_image_response::Result::Error(
            RunGenerateImageError {
                error: failure.message,
                model_restricted: false,
                provider_status_code: failure.provider_status_code,
                content_safety_blocked: failure.content_safety_blocked,
            },
        )),
    })
}

async fn start_recorder(calls: &CallStore, target: &ResolvedImageTarget) -> CallRecorder {
    let call_id = format!("generate-image-{}", uuid::Uuid::new_v4());
    CallRecorder::start(
        calls.clone(),
        NewLlmCall {
            call_id,
            run_id: "generate-image".to_owned(),
            conversation_id: "generate-image".to_owned(),
            provider_call_index: 0,
            model_hash: target.call_model_hash.clone(),
            provider_type: target.call_provider_type.clone(),
            provider_url: target.call_provider_url.clone(),
            request_type: target.call_provider_type.clone(),
            request_url: target.call_provider_url.clone(),
            model_id: target.model.clone(),
            display_name: target.display_name.clone(),
            reasoning_effort: None,
            fast: false,
            message_count: 1,
            tool_count: 0,
            detailed: false,
        },
    )
    .await
}

pub(super) fn resolve_target(
    config: &ImageGenConfig,
    providers: &ProviderStore,
) -> std::result::Result<ResolvedImageTarget, ImageGenFailure> {
    let (default_model, default_base_url, protocol_slug) = match config.protocol {
        ImageGenProtocol::OpenAiImages => (
            openai::DEFAULT_OPENAI_MODEL,
            openai::DEFAULT_OPENAI_BASE_URL,
            "openai-images",
        ),
        ImageGenProtocol::Gemini => (
            gemini::DEFAULT_GEMINI_MODEL,
            gemini::DEFAULT_GEMINI_BASE_URL,
            "gemini",
        ),
    };
    let model = config
        .model
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(default_model)
        .to_owned();

    match config.credential_source {
        ImageGenCredentialSource::Provider => {
            let Some(provider_id) = config
                .provider_id
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            else {
                return Err(ImageGenFailure::plain(
                    "No BYOK provider selected for image generation. Configure one in System Settings.",
                ));
            };
            let endpoint = providers
                .resolve_provider_endpoint(provider_id)
                .map_err(|error| ImageGenFailure::plain(error.to_string()))?;
            Ok(ResolvedImageTarget {
                base_url: endpoint.base_url,
                api_key: endpoint.secret,
                call_model_hash: format!("custom:{provider_id}/{model}"),
                call_provider_type: "custom".to_owned(),
                call_provider_url: format!("custom://{provider_id}"),
                display_name: format!("{model} ({})", endpoint.provider_name),
                model,
            })
        }
        ImageGenCredentialSource::Custom => {
            let custom_base = config
                .base_url
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty());
            let api_key = config.api_key.trim().to_owned();
            if custom_base.is_none() && api_key.is_empty() {
                return Err(ImageGenFailure::plain(
                    "Image generation requires an API key when using the default upstream endpoint.",
                ));
            }
            let base_url = custom_base.unwrap_or(default_base_url).to_owned();
            Ok(ResolvedImageTarget {
                call_provider_type: "image-gen".to_owned(),
                call_provider_url: base_url.clone(),
                call_model_hash: format!("image-gen:{protocol_slug}/{model}"),
                display_name: model.clone(),
                base_url,
                api_key,
                model,
            })
        }
    }
}

pub(super) fn strip_known_chat_suffix(base: &str) -> &str {
    let trimmed = base.trim().trim_end_matches('/');
    for suffix in [
        "/chat/completions",
        "/responses",
        "/messages",
        "/systemone",
        "/decisions",
    ] {
        if let Some(prefix) = trimmed.strip_suffix(suffix) {
            return prefix.trim_end_matches('/');
        }
    }
    trimmed
}

pub(super) fn strip_data_uri(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim();
    let Some(after_scheme) = trimmed.strip_prefix("data:") else {
        return (None, trimmed);
    };
    let Some((header, payload)) = after_scheme.split_once(',') else {
        return (None, trimmed);
    };
    let mime = header
        .split(';')
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    (mime, payload.trim())
}

pub(super) fn normalize_mime_type(raw: &str) -> Option<&'static str> {
    let media = raw.split(';').next()?.trim().to_ascii_lowercase();
    match media.as_str() {
        "image/png" | "png" => Some("image/png"),
        "image/jpeg" | "image/jpg" | "jpeg" | "jpg" => Some("image/jpeg"),
        "image/webp" | "webp" => Some("image/webp"),
        "image/gif" | "gif" => Some("image/gif"),
        _ => None,
    }
}

pub(super) fn extension_for_mime(mime: &str) -> &'static str {
    match normalize_mime_type(mime) {
        Some("image/jpeg") => "jpg",
        Some("image/webp") => "webp",
        Some("image/gif") => "gif",
        _ => "png",
    }
}

pub(super) fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    "image/png"
}

/// Sniffs image magic bytes from the leading 12 bytes encoded in base64 without
/// decoding the whole image payload.
pub(super) fn mime_from_base64_prefix(b64: &str) -> &'static str {
    let prefix: String = b64
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .take(16)
        .collect();
    // Base64 decoding requires a multiple of 4 characters unless padded, so trim
    // down to the largest 4-char boundary (16 chars decode to 12 bytes).
    let usable_len = (prefix.len() / 4) * 4;
    if usable_len == 0 {
        return "image/png";
    }
    BASE64_STANDARD
        .decode(&prefix[..usable_len])
        .map_or("image/png", |bytes| sniff_image_mime(&bytes))
}

pub(super) async fn read_bounded_bytes(
    response: &mut reqwest::Response,
    limit: usize,
    label: &str,
) -> std::result::Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("{label} read failed: {error}"))?
    {
        if out.len().saturating_add(chunk.len()) > limit {
            return Err(format!("{label} response exceeds {limit} byte limit"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub(super) fn redact_headers(headers: &[(String, String)]) -> Value {
    let mut map = Map::new();
    for (name, value) in headers {
        if !is_sensitive_header(name) {
            map.insert(name.clone(), Value::String(value.clone()));
        }
    }
    Value::Object(map)
}

pub(super) fn is_content_safety_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("moderation_blocked")
        || lower.contains("content_policy_violation")
        || lower.contains("safety_system")
        || lower.contains("content policy")
        || lower.contains("safety filter")
        || lower.contains("image_safety")
        || lower.contains("prohibited_content")
}

pub(super) fn extract_json_error_message(bytes: &[u8]) -> Option<String> {
    let parsed: Value = serde_json::from_slice(bytes).ok()?;
    for pointer in ["/error/message", "/error", "/message", "/detail"] {
        if let Some(text) = parsed
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(text.to_owned());
        }
    }
    None
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

#[cfg(test)]
mod image_type_tests {
    use base64::Engine as _;

    use super::{
        BASE64_STANDARD, GenerateImageReferenceImage, extension_for_mime, mime_from_base64_prefix,
        normalize_mime_type, openai::build_multipart_body, sniff_image_mime, strip_data_uri,
    };

    #[test]
    fn strip_data_uri_and_mime_extension_mapping() {
        for (raw, expected) in [
            (" data: image/webp ;base64,AA\n", (Some("image/webp"), "AA")),
            ("data:image/png,a,b", (Some("image/png"), "a,b")),
            ("data:;base64,AA", (None, "AA")),
            ("data:image/png;base64", (None, "data:image/png;base64")),
            ("DATA:image/png,AA", (None, "DATA:image/png,AA")),
        ] {
            assert_eq!(strip_data_uri(raw), expected, "raw={raw:?}");
        }
        for (raw, mime, ext) in [
            (" IMAGE/JPG ; q=0.9 ", Some("image/jpeg"), "jpg"),
            ("image/webp; charset=binary", Some("image/webp"), "webp"),
            ("GIF", Some("image/gif"), "gif"),
            ("", None, "png"),
            (";base64", None, "png"),
            ("image/svg+xml", None, "png"),
        ] {
            assert_eq!(normalize_mime_type(raw), mime, "raw={raw:?}");
            assert_eq!(extension_for_mime(raw), ext, "raw={raw:?}");
        }
    }

    #[test]
    fn sniff_mime_and_base64_prefix_boundaries() {
        let cases: [(&[u8], &str); 5] = [
            (b"GIF87a\x01\x00", "image/gif"),
            (b"", "image/png"),
            (b"\xFF\xD8", "image/png"),
            (b"RIFF\x00\x00\x00\x00WEB", "image/png"),
            (b"RIFF\x00\x00\x00\x00WAVE", "image/png"),
        ];
        for (bytes, expected) in cases {
            assert_eq!(sniff_image_mime(bytes), expected);
        }
        for (b64, expected) in [
            (" UklG\nRgAA\r\nAABX RUJQ==== ", "image/webp"),
            ("/9j/4A", "image/jpeg"),
            ("  /9j ", "image/png"),
            ("data:image/jpeg;base64,/9j/4A==", "image/png"),
        ] {
            assert_eq!(mime_from_base64_prefix(b64), expected, "b64={b64:?}");
        }
    }

    #[test]
    fn multipart_mime_precedence_on_mismatch_and_missing() {
        let mk = |data: String, mime: &str| GenerateImageReferenceImage {
            data,
            mime_type: mime.into(),
        };
        let raw: [(&str, &[u8], &str); 4] = [
            ("data:image/webp;base64,", b"\x89PNG\r\n\x1a\n", "image/gif"),
            ("data:image/svg+xml;base64,", b"GIF87a\x01\x00", "image/jpg"),
            ("data:;base64,", b"RIFF\x00\x00\x00\x00WEBP", "text/plain"),
            ("", b"not-an-image", ""),
        ];
        let refs = raw.map(|(pre, buf, m)| mk(format!("{pre}{}", BASE64_STANDARD.encode(buf)), m));
        let (_, body, sum) = build_multipart_body("gpt-image-1", "e", None, None, &refs).unwrap();
        let text = String::from_utf8_lossy(&body);
        let expected = [
            ("webp", "image/webp"),
            ("jpg", "image/jpeg"),
            ("webp", "image/webp"),
            ("png", "image/png"),
        ];
        for (idx, (ext, mime)) in expected.into_iter().enumerate() {
            assert_eq!(sum["referenceImages"][idx]["mimeType"], mime);
            let hdr = format!("filename=\"reference_{idx}.{ext}\"\r\nContent-Type: {mime}");
            assert!(text.contains(&hdr), "missing {hdr:?}");
        }
        let err = |s: &str| {
            build_multipart_body("gpt-image-1", "e", None, None, &[mk(s.into(), "")]).unwrap_err()
        };
        assert!(err("data:image/png;base64,").contains("is empty"));
        assert!(err("data:image/png;base64,!!!").contains("invalid reference image #0 base64"));
    }
}
