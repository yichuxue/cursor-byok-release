//! Rewrites upstream `RunInferenceSSE` Connect frames for BYOK subagent
//! injection, official catalog harvesting, and `LocalLoopEnrollmentLatch`
//! 403 / `permission_denied` sanitization.

use std::io::Write;

use axum::{
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, HeaderValue, Response, StatusCode, header},
};
use flate2::{Compression, write::GzEncoder};
use futures_util::StreamExt;
use serde_json::json;
use tracing::{info, warn};

use super::{
    connect_frames::{
        COMPRESSION_FLAG, ConnectCode, END_STREAM_FLAG, EndStream, FrameDecoder, decode_end_stream,
        decode_gzip_limited, encode_connect_frame, static_error_end_stream,
    },
    subagent_models::short_identity_hex,
    upstream_wire::{ServerPatch, contains_run_ready_field, patch_run_inference_server_message},
};
use crate::{
    Error, Result,
    backend::catalog::{OfficialCatalog, TokenKey},
    model::CUSTOM_MODEL_ID_PREFIX,
    protocol::proto::inference::v1 as pb,
};

const MAX_FORBIDDEN_INSPECT_BYTES: usize = 64 * 1024;
const MAX_FORBIDDEN_INFLATED_BYTES: usize = 256 * 1024;

/// Replacement error message emitted when upstream rejects `RunInference` with
/// an account-enrollment denial. Must NEVER include the `"not enabled"` trigger
/// phrase or `permission_denied` / HTTP 403 status that trips Cursor's
/// process-wide `LocalLoopEnrollmentLatch`.
const SANITIZED_ENROLLMENT_MESSAGE: &str =
    "Upstream inference rejected this account; retry or switch to a configured local model.";

/// Incremental Connect frame rewriter for upstream `RunInferenceSSE` streams.
#[derive(Debug)]
pub(crate) struct UpstreamRewrite {
    decoder: FrameDecoder,
    byok: Vec<pb::RunInferenceSubagentModelPolicy>,
    catalog: OfficialCatalog,
    token: TokenKey,
    ready_processed: bool,
    ended: bool,
}

impl UpstreamRewrite {
    pub(crate) fn new(
        byok: Vec<pb::RunInferenceSubagentModelPolicy>,
        catalog: OfficialCatalog,
        token: TokenKey,
    ) -> Self {
        Self {
            decoder: FrameDecoder::new(),
            byok,
            catalog,
            token,
            ready_processed: false,
            ended: false,
        }
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.ended
    }

    pub(crate) fn ingest(&mut self, chunk: Bytes) -> Result<Vec<Bytes>> {
        let mut out = Vec::new();
        for (flags, payload, envelope) in self.decoder.push(chunk)? {
            if self.ended {
                return Err(Error::Protocol(
                    "unexpected frame after Connect end stream".into(),
                ));
            }
            let raw = self.decoder.decode_payload(flags, payload)?;
            if flags & END_STREAM_FLAG != 0 {
                self.decoder.finish()?;
                let end_stream = decode_end_stream(&raw)?;
                self.ended = true;
                if let EndStream::Error { code, message } = end_stream
                    && code.eq_ignore_ascii_case("permission_denied")
                    && is_enrollment_denial_message(&message)
                {
                    warn!(
                        original_code = %code,
                        original_message = %message,
                        "upstream_sse: sanitized Connect permission_denied enrollment denial"
                    );
                    out.push(static_error_end_stream(
                        ConnectCode::Unavailable,
                        SANITIZED_ENROLLMENT_MESSAGE,
                    ));
                } else {
                    out.push(envelope);
                }
                continue;
            }
            if self.ready_processed {
                out.push(envelope);
                continue;
            }
            match patch_run_inference_server_message(raw.as_ref(), &self.byok) {
                Ok(ServerPatch::Unchanged) => {
                    out.push(envelope);
                }
                Ok(ServerPatch::CatalogOnly(config)) => {
                    self.harvest_from_config(&config);
                    self.ready_processed = true;
                    out.push(envelope);
                }
                Ok(ServerPatch::Patched(patched)) => {
                    self.harvest_from_config(&patched.raw_config);
                    self.ready_processed = true;
                    info!(
                        appended_byok = patched.appended_byok,
                        harvested_official = patched.raw_config.models.len(),
                        config_fingerprint = %patched.fingerprint,
                        "upstream_sse: patched RunReady with BYOK subagent models"
                    );
                    match compress_if_needed(flags, &patched.body) {
                        Ok(body) => match encode_connect_frame(flags, &body) {
                            Ok(frame) => out.push(frame),
                            Err(error) => {
                                warn!(
                                    %error,
                                    "upstream_sse: RunReady frame encode failed, forwarding frame unchanged"
                                );
                                out.push(envelope);
                            }
                        },
                        Err(error) => {
                            warn!(
                                %error,
                                "upstream_sse: RunReady recompress failed, forwarding frame unchanged"
                            );
                            out.push(envelope);
                        }
                    }
                }
                Err(error) => {
                    if contains_run_ready_field(raw.as_ref()) {
                        warn!(
                            %error,
                            "upstream_sse: RunReady wire patch failed, forwarding frame unchanged"
                        );
                        out.push(envelope);
                        self.ready_processed = true;
                    } else {
                        warn!(
                            %error,
                            "upstream_sse: protobuf wire scan failed on non-RunReady frame, forwarding unchanged"
                        );
                        out.push(envelope);
                    }
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn finish(&self) -> Result<()> {
        self.decoder.finish()?;
        if !self.ended {
            return Err(Error::Protocol("missing Connect end stream".into()));
        }
        Ok(())
    }

    fn harvest_from_config(&self, config: &pb::RunInferenceSubagentModelConfig) {
        let mut harvested = config.clone();
        harvested
            .models
            .retain(|model| !is_known_byok_identity(&self.byok, &model.slug));
        let ready = pb::RunInferenceRunReady {
            prompt_model_metadata: Some(pb::RunInferencePromptModelMetadata {
                subagent_model_config: Some(harvested),
                ..Default::default()
            }),
            ..Default::default()
        };
        self.catalog.harvest_run_ready(self.token, &ready);
    }
}

fn is_known_byok_identity(byok: &[pb::RunInferenceSubagentModelPolicy], slug: &str) -> bool {
    if slug.starts_with(CUSTOM_MODEL_ID_PREFIX) {
        return true;
    }
    byok.iter().any(|policy| {
        policy.slug == slug
            || policy.legacy_aliases.iter().any(|alias| alias == slug)
            || is_hash6_suffix_of(slug, &policy.slug)
    })
}

fn is_hash6_suffix_of(slug: &str, hash: &str) -> bool {
    let expected = short_identity_hex(hash);
    slug.rsplit_once('-')
        .is_some_and(|(_, suffix)| suffix == expected)
}

/// Checks whether an error message matches Cursor's `RunInference` enrollment
/// denial (e.g. `"InferenceService.RunInference is not enabled for this account"`),
/// which would otherwise permanently trip Cursor's `LocalLoopEnrollmentLatch`.
pub(crate) fn is_enrollment_denial_message(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("runinference is not enabled")
        || (lower.contains("runinference") && lower.contains("not enabled for this account"))
        || (lower.contains("inferenceservice") && lower.contains("not enabled for this account"))
}

/// Forces uncompressed wire framing on upstream `RunInferenceSSE` requests when
/// supported so the local proxy does not pay redundant gzip recompression.
pub(crate) fn prepare_upstream_headers(headers: &mut HeaderMap) {
    headers.insert(
        "connect-accept-encoding",
        HeaderValue::from_static("identity"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
}

/// Sanitizes HTTP 403 responses from upstream `BidiAppend` or `RunInferenceSSE`
/// when their body carries an account-enrollment denial, converting them to
/// HTTP 503 Connect `unavailable` so Cursor never trips its process-wide
/// `LocalLoopEnrollmentLatch`. Non-403 responses and unrelated 403s pass through
/// untouched.
pub(crate) async fn sanitize_enrollment_http_response(response: Response<Body>) -> Response<Body> {
    if response.status() != StatusCode::FORBIDDEN {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_FORBIDDEN_INSPECT_BYTES).await else {
        let mut fallback = Response::new(Body::empty());
        *fallback.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        return fallback;
    };
    let is_gzip = parts
        .headers
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("gzip"));
    let inspected = if is_gzip {
        decode_gzip_limited(&bytes, MAX_FORBIDDEN_INFLATED_BYTES).unwrap_or_else(|_| bytes.clone())
    } else {
        bytes.clone()
    };
    let text = String::from_utf8_lossy(&inspected);
    if !is_enrollment_denial_message(&text) {
        return Response::from_parts(parts, Body::from(bytes));
    }
    warn!(
        original_body = %text.trim(),
        "sanitized upstream HTTP 403 RunInference enrollment denial to 503 unavailable"
    );
    let sanitized_body = serde_json::to_vec(&json!({
        "code": ConnectCode::Unavailable.as_str(),
        "message": SANITIZED_ENROLLMENT_MESSAGE,
    }))
    .expect("sanitized Connect error JSON always serializes");
    let length = sanitized_body.len();
    let mut out = Response::new(Body::from(sanitized_body));
    *out.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    out.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    out.headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    out.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out
}

/// Wraps an upstream `RunInferenceSSE` HTTP response with:
/// - HTTP 403 enrollment-latch sanitization,
/// - streaming Connect frame rewrite (gzip decompression, BYOK subagent policy
///   injection into `RunReady`, official slug harvesting, and Connect `EndStream`
///   `permission_denied` enrollment sanitization).
pub(crate) async fn rewrite_upstream_sse_response(
    upstream: Response<Body>,
    mut rewrite: UpstreamRewrite,
) -> Response<Body> {
    if upstream.status() == StatusCode::FORBIDDEN {
        return sanitize_enrollment_http_response(upstream).await;
    }
    if !upstream.status().is_success() {
        return upstream;
    }
    let (mut parts, body) = upstream.into_parts();
    // Rewriting `RunReady` or EndStream frames changes the byte length.
    parts.headers.remove(header::CONTENT_LENGTH);
    let stream = async_stream::stream! {
        let mut upstream_stream = body.into_data_stream();
        while let Some(chunk) = upstream_stream.next().await {
            match chunk {
                Ok(bytes) => match rewrite.ingest(bytes) {
                    Ok(frames) => {
                        for frame in frames {
                            yield Ok::<Bytes, std::convert::Infallible>(frame);
                        }
                    }
                    Err(error) => {
                        warn!(%error, "upstream_sse: Connect stream rewrite failed");
                        if !rewrite.has_ended() {
                            yield Ok(static_error_end_stream(
                                ConnectCode::Unavailable,
                                "Upstream RunInference stream framing failed",
                            ));
                        }
                        return;
                    }
                },
                Err(error) => {
                    warn!(%error, "upstream_sse: upstream body read failed");
                    if !rewrite.has_ended() {
                        yield Ok(static_error_end_stream(
                            ConnectCode::Unavailable,
                            "Upstream RunInference stream disconnected",
                        ));
                    }
                    return;
                }
            }
        }
        if let Err(error) = rewrite.finish() {
            warn!(%error, "upstream_sse: upstream stream ended without Connect end stream");
            yield Ok(static_error_end_stream(
                ConnectCode::Unavailable,
                "Upstream RunInference stream ended unexpectedly",
            ));
        }
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

fn compress_if_needed(flags: u8, body: &[u8]) -> Result<Bytes> {
    if flags & COMPRESSION_FLAG == 0 {
        return Ok(Bytes::copy_from_slice(body));
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(body)
        .map_err(|error| Error::Protocol(format!("gzip compress failed: {error}")))?;
    Ok(Bytes::from(encoder.finish().map_err(|error| {
        Error::Protocol(format!("gzip compress finish failed: {error}"))
    })?))
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;
    use crate::loop_service::{
        connect_frames::decompress_payload_limited,
        upstream_wire::{
            PROMPT_METADATA_TAG_SUBAGENT_CONFIG, RUN_READY_TAG_CONFIG_FINGERPRINT,
            RUN_READY_TAG_PROMPT_METADATA, SERVER_TAG_RUN_READY, scan_fields,
        },
    };

    fn ready_message() -> pb::RunInferenceServerMessage {
        pb::RunInferenceServerMessage {
            message: Some(pb::run_inference_server_message::Message::RunReady(
                pb::RunInferenceRunReady {
                    prompt_model_metadata: Some(pb::RunInferencePromptModelMetadata {
                        subagent_model_config: Some(pb::RunInferenceSubagentModelConfig {
                            force_policy: "none".into(),
                            models: vec![pb::RunInferenceSubagentModelPolicy {
                                slug: "claude-4.5-sonnet".into(),
                                advertised: true,
                                valid: true,
                                ..Default::default()
                            }],
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    config_fingerprint: b"upstream-fp".to_vec(),
                    ..Default::default()
                },
            )),
        }
    }

    #[derive(Clone, Copy)]
    enum FrameCompression {
        Plain,
        Gzip,
    }

    fn encode_msg_frame(
        message: &pb::RunInferenceServerMessage,
        compression: FrameCompression,
    ) -> Bytes {
        let raw = message.encode_to_vec();
        match compression {
            FrameCompression::Plain => encode_connect_frame(0, &raw).unwrap(),
            FrameCompression::Gzip => {
                let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(&raw).unwrap();
                let compressed = encoder.finish().unwrap();
                encode_connect_frame(COMPRESSION_FLAG, &compressed).unwrap()
            }
        }
    }

    fn slugs_from_frame(frame: &Bytes) -> Vec<String> {
        let payload =
            decompress_payload_limited(frame[0], frame.slice(5..), 8 * 1024 * 1024).unwrap();
        let outer = scan_fields(&payload).unwrap();
        let run_ready = outer
            .iter()
            .find(|field| field.number == SERVER_TAG_RUN_READY)
            .unwrap()
            .value;
        let metadata = scan_fields(run_ready)
            .unwrap()
            .into_iter()
            .find(|field| field.number == RUN_READY_TAG_PROMPT_METADATA)
            .unwrap()
            .value;
        let config = scan_fields(metadata)
            .unwrap()
            .into_iter()
            .find(|field| field.number == PROMPT_METADATA_TAG_SUBAGENT_CONFIG)
            .unwrap()
            .value;
        pb::RunInferenceSubagentModelConfig::decode(config)
            .unwrap()
            .models
            .into_iter()
            .map(|model| model.slug)
            .collect()
    }

    fn fingerprint_from_frame(frame: &Bytes) -> Vec<u8> {
        let payload =
            decompress_payload_limited(frame[0], frame.slice(5..), 8 * 1024 * 1024).unwrap();
        let run_ready = scan_fields(&payload)
            .unwrap()
            .into_iter()
            .find(|field| field.number == SERVER_TAG_RUN_READY)
            .unwrap();
        scan_fields(run_ready.value)
            .unwrap()
            .into_iter()
            .find(|field| field.number == RUN_READY_TAG_CONFIG_FINGERPRINT)
            .map(|field| field.value.to_vec())
            .unwrap_or_default()
    }

    #[test]
    fn injects_byok_subagents_into_plain_and_gzip_run_ready_and_harvests_official_slugs() {
        for compression in [FrameCompression::Plain, FrameCompression::Gzip] {
            let frame = encode_msg_frame(&ready_message(), compression);
            let byok = vec![pb::RunInferenceSubagentModelPolicy {
                slug: "my-local-model".into(),
                advertised: true,
                valid: true,
                ..Default::default()
            }];
            let catalog = OfficialCatalog::new();
            let token = [7u8; 32];
            let mut rewrite = UpstreamRewrite::new(byok, catalog.clone(), token);
            let out = rewrite.ingest(frame).unwrap();
            assert_eq!(out.len(), 1);
            assert_eq!(
                slugs_from_frame(&out[0]),
                vec!["claude-4.5-sonnet", "my-local-model"]
            );
            assert!(fingerprint_from_frame(&out[0]).starts_with(b"upstream-fp+byok:"));
            assert!(catalog.is_official_slug(token, "claude-4.5-sonnet"));
            assert!(!catalog.is_official_slug(token, "my-local-model"));
        }
    }

    #[test]
    fn sanitizes_connect_end_stream_permission_denied_enrollment_denial() {
        let enrollment_end = encode_connect_frame(
            END_STREAM_FLAG,
            br#"{"error":{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}}"#,
        )
        .unwrap();
        let mut rewrite = UpstreamRewrite::new(Vec::new(), OfficialCatalog::new(), [0u8; 32]);
        let out = rewrite.ingest(enrollment_end).unwrap();
        assert_eq!(out.len(), 1);
        let parsed = decode_end_stream(&out[0][5..]).unwrap();
        match parsed {
            EndStream::Error { code, message } => {
                assert_eq!(code, "unavailable");
                assert!(!is_enrollment_denial_message(&message));
                assert!(!message.contains("not enabled"));
            }
            EndStream::Success => panic!("expected sanitized unavailable error"),
        }
        rewrite.finish().unwrap();
    }

    #[test]
    fn preserves_unrelated_connect_end_stream_errors() {
        let other_end = encode_connect_frame(
            END_STREAM_FLAG,
            br#"{"error":{"code":"permission_denied","message":"Team policy forbids model"}}"#,
        )
        .unwrap();
        let mut rewrite = UpstreamRewrite::new(Vec::new(), OfficialCatalog::new(), [0u8; 32]);
        let out = rewrite.ingest(other_end.clone()).unwrap();
        assert_eq!(out, vec![other_end]);
    }

    #[tokio::test]
    async fn sanitizes_http_403_enrollment_denial_while_preserving_other_403s() {
        let mut denial = Response::new(Body::from(
            r#"{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}"#,
        ));
        *denial.status_mut() = StatusCode::FORBIDDEN;
        let sanitized = sanitize_enrollment_http_response(denial).await;
        assert_eq!(sanitized.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(sanitized.into_body(), 4096).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["code"], "unavailable");
        assert!(!is_enrollment_denial_message(
            parsed["message"].as_str().unwrap()
        ));

        // Unrelated 403 passes through unchanged.
        let mut other = Response::new(Body::from(
            r#"{"code":"permission_denied","message":"billing hold"}"#,
        ));
        *other.status_mut() = StatusCode::FORBIDDEN;
        let preserved = sanitize_enrollment_http_response(other).await;
        assert_eq!(preserved.status(), StatusCode::FORBIDDEN);
        let body = to_bytes(preserved.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("billing hold"));
    }

    #[tokio::test]
    async fn rewrite_upstream_sse_response_streams_rewritten_frames_and_strips_content_length() {
        let ready = encode_msg_frame(&ready_message(), FrameCompression::Plain);
        let end = encode_connect_frame(END_STREAM_FLAG, b"{}").unwrap();
        let mut wire = Vec::new();
        wire.extend_from_slice(&ready);
        wire.extend_from_slice(&end);

        let mut upstream = Response::new(Body::from(wire.clone()));
        upstream
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(wire.len()));

        let byok = vec![pb::RunInferenceSubagentModelPolicy {
            slug: "local-subagent".into(),
            advertised: true,
            valid: true,
            ..Default::default()
        }];
        let catalog = OfficialCatalog::new();
        let token = [9u8; 32];
        let rewritten = rewrite_upstream_sse_response(
            upstream,
            UpstreamRewrite::new(byok, catalog.clone(), token),
        )
        .await;
        assert_eq!(rewritten.status(), StatusCode::OK);
        assert!(rewritten.headers().get(header::CONTENT_LENGTH).is_none());

        let bytes = to_bytes(rewritten.into_body(), 1024 * 1024).await.unwrap();
        let mut decoder = FrameDecoder::new();
        let frames = decoder.push(bytes).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(
            slugs_from_frame(&frames[0].2),
            vec!["claude-4.5-sonnet", "local-subagent"]
        );
        assert!(catalog.is_official_slug(token, "claude-4.5-sonnet"));
    }
}
