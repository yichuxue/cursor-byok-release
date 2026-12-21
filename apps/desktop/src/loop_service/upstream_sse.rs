//! Rewrites upstream `RunInferenceSSE` Connect frames for BYOK subagent
//! injection, official catalog harvesting, and `LocalLoopEnrollmentLatch`
//! 403 / `permission_denied` sanitization.

use std::io::Write;

use axum::{
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, HeaderValue, Response, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use flate2::{Compression, write::GzEncoder};
use futures_util::StreamExt;
use prost::Message as _;
use serde_json::json;
use tracing::{info, warn};

use super::{
    connect_frames::{
        COMPRESSION_FLAG, ConnectCode, ConnectErrorDetail, ConnectStreamError, END_STREAM_FLAG,
        EndStream, FrameDecoder, decode_end_stream, decode_gzip_limited, encode_connect_frame,
        encode_error_end_stream, static_error_end_stream,
    },
    inference::LegacyStreamHandle,
    subagent_models::short_identity_hex,
    upstream_wire::{ServerPatch, contains_run_ready_field, patch_run_inference_server_message},
};
use crate::{
    Error, Result,
    backend::catalog::{OfficialCatalog, TokenKey},
    calls::CallRecorder,
    harness,
    model::CUSTOM_MODEL_ID_PREFIX,
    protocol::proto::{agent::v1 as agent, inference::v1 as pb},
    provider::FinishReason,
};

const MAX_FORBIDDEN_INSPECT_BYTES: usize = 64 * 1024;
const MAX_FORBIDDEN_INFLATED_BYTES: usize = 256 * 1024;

/// How upstream `RunInference` account-enrollment denials (`HTTP 403` /
/// Connect `permission_denied` containing `"InferenceService.RunInference is
/// not enabled for this account"`) are handled for a given client request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnrollmentDenialPolicy {
    /// The calling `agent-host-daemon` carries our per-model
    /// `LocalLoopEnrollmentLatch` isolation hook, so passing upstream denials
    /// through lets Cursor automatically fall back to `AgentService/RunSSE`
    /// for official models without latching BYOK models.
    PassThroughForFallback,
    /// Unpatched `agent-host-daemon` uses a process-wide
    /// `LocalLoopEnrollmentLatch`: rewrite the denial to a non-retryable
    /// `unavailable` error so BYOK models keep running on `RunInferenceSSE`.
    SanitizeToProtectByok,
}

impl EnrollmentDenialPolicy {
    pub(crate) fn from_headers(headers: &HeaderMap) -> Self {
        let supported = headers
            .get(harness::PER_MODEL_LATCH_HEADER)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.trim() == "1");
        if supported {
            Self::PassThroughForFallback
        } else {
            Self::SanitizeToProtectByok
        }
    }
}

/// Replacement error message emitted when an unpatched client daemon hits an
/// upstream `RunInference` account-enrollment denial. Must NEVER include the
/// `"not enabled"` trigger phrase or `permission_denied` / HTTP 403 status
/// that trips Cursor's process-wide `LocalLoopEnrollmentLatch`.
const SANITIZED_ENROLLMENT_MESSAGE: &str = "Cursor rejected RunInference for this official model on an unpatched daemon. Enable the Agents window (daemon.cjs) hook in Cursor BYOK settings so official models automatically fall back to Cursor's backend loop alongside BYOK models.";

const ENROLLMENT_DENIAL_TITLE: &str = "Enable daemon hook for official models";

/// Attaches a non-retryable `aiserver.v1.ErrorDetails` payload so Cursor shows
/// the guidance immediately instead of retrying Connect `unavailable` 4 times
/// and replacing the detail with a generic "The server failed 4 times" message.
fn enrollment_denial_detail() -> ConnectErrorDetail {
    let details = agent::ErrorDetails {
        error: agent::error_details::Error::CustomMessage.into(),
        details: Some(agent::CustomErrorDetails {
            title: ENROLLMENT_DENIAL_TITLE.into(),
            detail: SANITIZED_ENROLLMENT_MESSAGE.into(),
            is_retryable: Some(false),
            should_show_immediate_error: Some(true),
            ..Default::default()
        }),
        is_expected: Some(true),
    };
    ConnectErrorDetail {
        type_name: "aiserver.v1.ErrorDetails".into(),
        value: STANDARD_NO_PAD.encode(details.encode_to_vec()),
    }
}

fn sanitized_enrollment_end_stream() -> Bytes {
    encode_error_end_stream(&ConnectStreamError {
        code: ConnectCode::Unavailable,
        message: SANITIZED_ENROLLMENT_MESSAGE.to_owned(),
        details: vec![enrollment_denial_detail()],
    })
    .expect("sanitized enrollment Connect end-stream error always serializes")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EndStreamOutcome {
    Completed,
    Failed(String),
}

/// Incremental Connect frame rewriter for upstream `RunInferenceSSE` streams.
#[derive(Debug)]
pub(crate) struct UpstreamRewrite {
    decoder: FrameDecoder,
    byok: Vec<pb::RunInferenceSubagentModelPolicy>,
    catalog: OfficialCatalog,
    token: TokenKey,
    enrollment_policy: EnrollmentDenialPolicy,
    ready_processed: bool,
    ended: bool,
    end_outcome: Option<EndStreamOutcome>,
}

impl UpstreamRewrite {
    pub(crate) fn new(
        byok: Vec<pb::RunInferenceSubagentModelPolicy>,
        catalog: OfficialCatalog,
        token: TokenKey,
        enrollment_policy: EnrollmentDenialPolicy,
    ) -> Self {
        Self {
            decoder: FrameDecoder::new(),
            byok,
            catalog,
            token,
            enrollment_policy,
            ready_processed: false,
            ended: false,
            end_outcome: None,
        }
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.ended
    }

    fn take_end_outcome(&mut self) -> Option<EndStreamOutcome> {
        self.end_outcome.take()
    }

    fn handle_end_stream(&mut self, raw: &[u8], envelope: Bytes) -> Result<Bytes> {
        self.decoder.finish()?;
        let end_stream = decode_end_stream(raw)?;
        self.ended = true;
        match end_stream {
            EndStream::Success => {
                self.end_outcome = Some(EndStreamOutcome::Completed);
                Ok(envelope)
            }
            EndStream::Error { code, message }
                if code.eq_ignore_ascii_case("permission_denied")
                    && is_enrollment_denial_message(&message) =>
            {
                match self.enrollment_policy {
                    EnrollmentDenialPolicy::PassThroughForFallback => {
                        info!(
                            original_code = %code,
                            "upstream_sse: forwarding Connect permission_denied enrollment denial for per-model backend fallback"
                        );
                        self.end_outcome =
                            Some(EndStreamOutcome::Failed(format!("[{code}] {message}")));
                        Ok(envelope)
                    }
                    EnrollmentDenialPolicy::SanitizeToProtectByok => {
                        warn!(
                            original_code = %code,
                            original_message = %message,
                            "upstream_sse: sanitized Connect permission_denied enrollment denial"
                        );
                        self.end_outcome = Some(EndStreamOutcome::Failed(format!(
                            "[unavailable] {SANITIZED_ENROLLMENT_MESSAGE}"
                        )));
                        Ok(sanitized_enrollment_end_stream())
                    }
                }
            }
            EndStream::Error { code, message } => {
                self.end_outcome = Some(EndStreamOutcome::Failed(format!("[{code}] {message}")));
                Ok(envelope)
            }
        }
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
                out.push(self.handle_end_stream(&raw, envelope)?);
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

/// Cancels an unfinished [`CallRecorder`] when dropped unless ownership was
/// transferred or the recorder already reached a terminal state.
#[derive(Debug)]
pub(crate) struct RecorderCancelGuard {
    recorder: Option<CallRecorder>,
}

impl RecorderCancelGuard {
    pub(crate) fn new(recorder: CallRecorder) -> Self {
        Self {
            recorder: Some(recorder),
        }
    }
}

impl Drop for RecorderCancelGuard {
    fn drop(&mut self) {
        if let Some(recorder) = self.recorder.take() {
            drop(recorder.cancel_on_drop());
        }
    }
}

/// Whether an upstream HTTP 403 enrollment denial was rewritten to HTTP 503.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnrollmentSanitization {
    Unchanged,
    SanitizedToUnavailable,
}

/// Outcome of [`sanitize_enrollment_http_response_detailed`], exposing the
/// final HTTP status, optional error detail, and sanitization state for
/// call-log recording.
pub(crate) struct SanitizedHttpResponse {
    pub(crate) response: Response<Body>,
    pub(crate) status: u16,
    pub(crate) error_detail: Option<String>,
    pub(crate) sanitization: EnrollmentSanitization,
}

impl SanitizedHttpResponse {
    pub(crate) fn is_non_retryable_auth_denial(&self) -> bool {
        matches!(self.status, 401 | 403)
            || self.sanitization == EnrollmentSanitization::SanitizedToUnavailable
    }
}

fn extract_http_error_summary(body_text: &str, status: u16) -> String {
    let trimmed = body_text.trim();
    if trimmed.is_empty() {
        return format!("Cursor upstream returned HTTP {status}");
    }
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let code = parsed.get("code").and_then(serde_json::Value::as_str);
        let message = parsed
            .get("message")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                parsed
                    .get("error")
                    .and_then(|value| value.get("message"))
                    .and_then(serde_json::Value::as_str)
            });
        if let Some(message) = message
            && !message.trim().is_empty()
        {
            return match code.filter(|value| !value.trim().is_empty()) {
                Some(code) => format!("[{code}] {}", message.trim()),
                None => message.trim().to_owned(),
            };
        }
    }
    let truncated: String = trimmed.chars().take(280).collect();
    format!("HTTP {status}: {truncated}")
}

/// Sanitizes HTTP 403 responses from upstream `BidiAppend` or `RunInferenceSSE`
/// when `policy` is [`EnrollmentDenialPolicy::SanitizeToProtectByok`] and the
/// body carries an account-enrollment denial, converting them to HTTP 503
/// Connect `unavailable` so an unpatched Cursor daemon never trips its
/// process-wide `LocalLoopEnrollmentLatch`. When `policy` is
/// [`EnrollmentDenialPolicy::PassThroughForFallback`], non-403 responses, and
/// unrelated 403s pass through untouched.
#[cfg(test)]
pub(crate) async fn sanitize_enrollment_http_response(
    response: Response<Body>,
    policy: EnrollmentDenialPolicy,
) -> Response<Body> {
    sanitize_enrollment_http_response_detailed(response, policy)
        .await
        .response
}

fn build_sanitized_enrollment_response() -> SanitizedHttpResponse {
    let sanitized_body = serde_json::to_vec(&json!({
        "code": ConnectCode::Unavailable.as_str(),
        "message": SANITIZED_ENROLLMENT_MESSAGE,
        "details": [enrollment_denial_detail()],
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
    SanitizedHttpResponse {
        response: out,
        status: StatusCode::SERVICE_UNAVAILABLE.as_u16(),
        error_detail: Some(SANITIZED_ENROLLMENT_MESSAGE.to_owned()),
        sanitization: EnrollmentSanitization::SanitizedToUnavailable,
    }
}

/// Same as [`sanitize_enrollment_http_response`], returning final HTTP status
/// and extracted error detail for call-store recording.
pub(crate) async fn sanitize_enrollment_http_response_detailed(
    response: Response<Body>,
    policy: EnrollmentDenialPolicy,
) -> SanitizedHttpResponse {
    let status = response.status();
    if status != StatusCode::FORBIDDEN {
        let code = status.as_u16();
        let error_detail =
            (!status.is_success()).then(|| format!("Cursor upstream returned HTTP {code}"));
        return SanitizedHttpResponse {
            response,
            status: code,
            error_detail,
            sanitization: EnrollmentSanitization::Unchanged,
        };
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_FORBIDDEN_INSPECT_BYTES).await else {
        if policy == EnrollmentDenialPolicy::PassThroughForFallback {
            parts.headers.remove(header::CONTENT_LENGTH);
            parts.headers.remove(header::CONTENT_ENCODING);
            parts.headers.remove(header::TRANSFER_ENCODING);
            let mut fallback = Response::from_parts(parts, Body::empty());
            *fallback.status_mut() = StatusCode::FORBIDDEN;
            return SanitizedHttpResponse {
                response: fallback,
                status: StatusCode::FORBIDDEN.as_u16(),
                error_detail: Some("Cursor upstream returned HTTP 403".into()),
                sanitization: EnrollmentSanitization::Unchanged,
            };
        }
        let mut fallback = Response::new(Body::empty());
        *fallback.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        return SanitizedHttpResponse {
            response: fallback,
            status: StatusCode::SERVICE_UNAVAILABLE.as_u16(),
            error_detail: Some("Cursor upstream returned HTTP 403 (body unreadable)".into()),
            sanitization: EnrollmentSanitization::SanitizedToUnavailable,
        };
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
    if policy == EnrollmentDenialPolicy::PassThroughForFallback {
        info!("forwarding upstream HTTP 403 for per-model backend fallback");
        return SanitizedHttpResponse {
            response: Response::from_parts(parts, Body::from(bytes)),
            status: StatusCode::FORBIDDEN.as_u16(),
            error_detail: Some(extract_http_error_summary(&text, 403)),
            sanitization: EnrollmentSanitization::Unchanged,
        };
    }
    if !is_enrollment_denial_message(&text) {
        return SanitizedHttpResponse {
            response: Response::from_parts(parts, Body::from(bytes)),
            status: StatusCode::FORBIDDEN.as_u16(),
            error_detail: Some(extract_http_error_summary(&text, 403)),
            sanitization: EnrollmentSanitization::Unchanged,
        };
    }
    warn!(
        original_body = %text.trim(),
        "sanitized upstream HTTP 403 RunInference enrollment denial to 503 unavailable"
    );
    build_sanitized_enrollment_response()
}

/// Wraps an upstream `RunInferenceSSE` HTTP response with:
/// - HTTP 403 enrollment-latch handling according to `rewrite.enrollment_policy`,
/// - streaming Connect frame rewrite (gzip decompression, BYOK subagent policy
///   injection into `RunReady`, official slug harvesting, and Connect `EndStream`
///   `permission_denied` enrollment handling).
#[cfg(test)]
pub(crate) async fn rewrite_upstream_sse_response(
    upstream: Response<Body>,
    rewrite: UpstreamRewrite,
) -> Response<Body> {
    rewrite_upstream_sse_response_recorded(upstream, rewrite, None, None).await
}

async fn record_end_stream_outcome(recorder: &CallRecorder, outcome: EndStreamOutcome) {
    match outcome {
        EndStreamOutcome::Completed => recorder.completed(FinishReason::Stop).await,
        EndStreamOutcome::Failed(message) => recorder.failed(&Error::Provider(message)).await,
    }
}

async fn record_http_failure(
    recorder: Option<CallRecorder>,
    status: u16,
    error_detail: Option<&str>,
) {
    if let Some(recorder) = recorder {
        recorder.response_headers(status).await;
        let detail = error_detail.map_or_else(
            || format!("Cursor upstream returned HTTP {status}"),
            str::to_owned,
        );
        recorder.failed(&Error::Provider(detail)).await;
    }
}

/// Same as [`rewrite_upstream_sse_response`], additionally recording HTTP status
/// and stream completion/failure/cancellation onto `recorder`.
///
/// Ownership of `cancel` is moved into the response stream closure before the
/// first poll so dropping an unpolled response still cancels the call record.
pub(crate) async fn rewrite_upstream_sse_response_recorded(
    upstream: Response<Body>,
    mut rewrite: UpstreamRewrite,
    recorder: Option<CallRecorder>,
    cancel: Option<RecorderCancelGuard>,
) -> Response<Body> {
    if !upstream.status().is_success() {
        let _cancel = cancel;
        let sanitized =
            sanitize_enrollment_http_response_detailed(upstream, rewrite.enrollment_policy).await;
        record_http_failure(
            recorder,
            sanitized.status,
            sanitized.error_detail.as_deref(),
        )
        .await;
        return sanitized.response;
    }
    if let Some(recorder) = &recorder {
        recorder.response_headers(upstream.status().as_u16()).await;
    }
    let (mut parts, body) = upstream.into_parts();
    // Rewriting `RunReady` or EndStream frames changes the byte length.
    parts.headers.remove(header::CONTENT_LENGTH);
    let stream = async_stream::stream! {
        let _cancel = cancel;
        let mut upstream_stream = body.into_data_stream();
        while let Some(chunk) = upstream_stream.next().await {
            match chunk {
                Ok(bytes) => match rewrite.ingest(bytes) {
                    Ok(frames) => {
                        if let Some(outcome) = rewrite.take_end_outcome()
                            && let Some(recorder) = &recorder
                        {
                            record_end_stream_outcome(recorder, outcome).await;
                        }
                        for frame in frames {
                            yield Ok::<Bytes, std::convert::Infallible>(frame);
                        }
                    }
                    Err(error) => {
                        warn!(%error, "upstream_sse: Connect stream rewrite failed");
                        if let Some(recorder) = &recorder {
                            recorder
                                .failed(&Error::Provider(format!(
                                    "Upstream RunInference stream framing failed: {error}"
                                )))
                                .await;
                        }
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
                    if let Some(recorder) = &recorder {
                        recorder
                            .failed(&Error::Provider(format!(
                                "Upstream RunInference stream disconnected: {error}"
                            )))
                            .await;
                    }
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
            if let Some(recorder) = &recorder {
                recorder
                    .failed(&Error::Provider(
                        "Upstream RunInference stream ended unexpectedly".into(),
                    ))
                    .await;
            }
            yield Ok(static_error_end_stream(
                ConnectCode::Unavailable,
                "Upstream RunInference stream ended unexpectedly",
            ));
        } else if let Some(recorder) = &recorder
            && !recorder.is_finished()
        {
            recorder.completed(FinishReason::Stop).await;
        }
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

enum LegacyFrameStatus {
    Observing,
    EndStreamRecorded,
    DecodeError(String),
}

async fn observe_legacy_chunk(
    decoder: &mut FrameDecoder,
    bytes: Bytes,
    stream: &LegacyStreamHandle,
    framing: &mut LegacyFrameStatus,
) {
    if !matches!(framing, LegacyFrameStatus::Observing) || stream.is_finished() {
        return;
    }
    match decoder.push(bytes) {
        Ok(frames) => {
            for (flags, payload, _) in frames {
                if flags & END_STREAM_FLAG == 0 {
                    continue;
                }
                match decoder
                    .decode_payload(flags, payload)
                    .and_then(|raw| decode_end_stream(&raw))
                {
                    Ok(EndStream::Success) => {
                        stream.completed(FinishReason::Stop).await;
                        *framing = LegacyFrameStatus::EndStreamRecorded;
                    }
                    Ok(EndStream::Error { code, message }) => {
                        stream
                            .failed(&Error::Provider(format!("[{code}] {message}")))
                            .await;
                        *framing = LegacyFrameStatus::EndStreamRecorded;
                    }
                    Err(error) => {
                        *framing = LegacyFrameStatus::DecodeError(format!(
                            "Upstream Agent RunSSE end-stream decode failed: {error}"
                        ));
                    }
                }
                break;
            }
        }
        Err(error) => {
            *framing = LegacyFrameStatus::DecodeError(format!(
                "Upstream Agent RunSSE stream framing failed: {error}"
            ));
        }
    }
}

/// Passively observes a legacy `AgentService/RunSSE` upstream response for call
/// logging without modifying a single byte forwarded to Cursor.
pub(crate) async fn wrap_legacy_upstream_sse_recorded(
    upstream: Response<Body>,
    legacy_stream: LegacyStreamHandle,
) -> Response<Body> {
    let status = upstream.status();
    legacy_stream.response_headers(status.as_u16()).await;
    if !status.is_success() {
        legacy_stream
            .failed(&Error::Provider(format!(
                "Cursor upstream returned HTTP {}",
                status.as_u16()
            )))
            .await;
        return upstream;
    }
    let (parts, body) = upstream.into_parts();
    let output = async_stream::stream! {
        let stream = legacy_stream;
        let mut decoder = FrameDecoder::new();
        let mut framing = LegacyFrameStatus::Observing;
        let mut upstream_stream = body.into_data_stream();
        while let Some(chunk) = upstream_stream.next().await {
            match chunk {
                Ok(bytes) => {
                    observe_legacy_chunk(&mut decoder, bytes.clone(), &stream, &mut framing).await;
                    yield Ok::<Bytes, axum::Error>(bytes);
                }
                Err(error) => {
                    stream
                        .failed(&Error::Provider(format!(
                            "Upstream Agent RunSSE stream disconnected: {error}"
                        )))
                        .await;
                    yield Err(error);
                    return;
                }
            }
        }
        if !stream.is_finished() {
            match framing {
                LegacyFrameStatus::EndStreamRecorded => {}
                LegacyFrameStatus::DecodeError(message) => {
                    stream.failed(&Error::Provider(message)).await;
                }
                LegacyFrameStatus::Observing => match decoder.finish() {
                    Ok(()) => stream.completed(FinishReason::Stop).await,
                    Err(error) => {
                        stream
                            .failed(&Error::Provider(format!(
                                "Upstream Agent RunSSE stream ended with truncated frame: {error}"
                            )))
                            .await;
                    }
                },
            }
        }
    };
    Response::from_parts(parts, Body::from_stream(output))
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
            let mut rewrite = UpstreamRewrite::new(
                byok,
                catalog.clone(),
                token,
                EnrollmentDenialPolicy::SanitizeToProtectByok,
            );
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
    fn enrollment_policy_from_headers_requires_exact_capability_value() {
        let mut headers = HeaderMap::new();
        assert_eq!(
            EnrollmentDenialPolicy::from_headers(&headers),
            EnrollmentDenialPolicy::SanitizeToProtectByok
        );
        headers.insert(
            harness::PER_MODEL_LATCH_HEADER,
            HeaderValue::from_static("0"),
        );
        assert_eq!(
            EnrollmentDenialPolicy::from_headers(&headers),
            EnrollmentDenialPolicy::SanitizeToProtectByok
        );
        headers.insert(
            harness::PER_MODEL_LATCH_HEADER,
            HeaderValue::from_static("1"),
        );
        assert_eq!(
            EnrollmentDenialPolicy::from_headers(&headers),
            EnrollmentDenialPolicy::PassThroughForFallback
        );
    }

    #[test]
    fn sanitizes_connect_end_stream_permission_denied_enrollment_denial() {
        let enrollment_end = encode_connect_frame(
            END_STREAM_FLAG,
            br#"{"error":{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}}"#,
        )
        .unwrap();
        let mut rewrite = UpstreamRewrite::new(
            Vec::new(),
            OfficialCatalog::new(),
            [0u8; 32],
            EnrollmentDenialPolicy::SanitizeToProtectByok,
        );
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
        let raw_json: serde_json::Value = serde_json::from_slice(&out[0][5..]).unwrap();
        let detail_entry = &raw_json["error"]["details"][0];
        assert_eq!(detail_entry["type"], "aiserver.v1.ErrorDetails");
        let detail_bytes = STANDARD_NO_PAD
            .decode(detail_entry["value"].as_str().unwrap())
            .unwrap();
        let decoded = agent::ErrorDetails::decode(detail_bytes.as_slice()).unwrap();
        assert_eq!(
            decoded.error,
            i32::from(agent::error_details::Error::CustomMessage)
        );
        let custom = decoded.details.expect("custom error details attached");
        assert_eq!(custom.is_retryable, Some(false));
        assert_eq!(custom.should_show_immediate_error, Some(true));
        rewrite.finish().unwrap();
    }

    #[test]
    fn passes_through_connect_end_stream_enrollment_denial_when_per_model_latch_enabled() {
        let enrollment_end = encode_connect_frame(
            END_STREAM_FLAG,
            br#"{"error":{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}}"#,
        )
        .unwrap();
        let mut rewrite = UpstreamRewrite::new(
            Vec::new(),
            OfficialCatalog::new(),
            [0u8; 32],
            EnrollmentDenialPolicy::PassThroughForFallback,
        );
        let out = rewrite.ingest(enrollment_end.clone()).unwrap();
        assert_eq!(out, vec![enrollment_end]);
        rewrite.finish().unwrap();
    }

    #[test]
    fn preserves_unrelated_connect_end_stream_errors() {
        let other_end = encode_connect_frame(
            END_STREAM_FLAG,
            br#"{"error":{"code":"permission_denied","message":"Team policy forbids model"}}"#,
        )
        .unwrap();
        let mut rewrite = UpstreamRewrite::new(
            Vec::new(),
            OfficialCatalog::new(),
            [0u8; 32],
            EnrollmentDenialPolicy::SanitizeToProtectByok,
        );
        let out = rewrite.ingest(other_end.clone()).unwrap();
        assert_eq!(out, vec![other_end]);
    }

    #[tokio::test]
    async fn sanitizes_http_403_enrollment_denial_while_preserving_other_403s() {
        let mut denial = Response::new(Body::from(
            r#"{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}"#,
        ));
        *denial.status_mut() = StatusCode::FORBIDDEN;
        let sanitized = sanitize_enrollment_http_response(
            denial,
            EnrollmentDenialPolicy::SanitizeToProtectByok,
        )
        .await;
        assert_eq!(sanitized.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(sanitized.into_body(), 4096).await.unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["code"], "unavailable");
        assert!(!is_enrollment_denial_message(
            parsed["message"].as_str().unwrap()
        ));
        let detail_entry = &parsed["details"][0];
        assert_eq!(detail_entry["type"], "aiserver.v1.ErrorDetails");
        let detail_bytes = STANDARD_NO_PAD
            .decode(detail_entry["value"].as_str().unwrap())
            .unwrap();
        let decoded = agent::ErrorDetails::decode(detail_bytes.as_slice()).unwrap();
        assert_eq!(
            decoded.details.as_ref().and_then(|d| d.is_retryable),
            Some(false)
        );

        // PassThroughForFallback preserves HTTP 403 enrollment denials verbatim.
        let mut passthrough_denial = Response::new(Body::from(
            r#"{"code":"permission_denied","message":"InferenceService.RunInference is not enabled for this account"}"#,
        ));
        *passthrough_denial.status_mut() = StatusCode::FORBIDDEN;
        let passthrough = sanitize_enrollment_http_response(
            passthrough_denial,
            EnrollmentDenialPolicy::PassThroughForFallback,
        )
        .await;
        assert_eq!(passthrough.status(), StatusCode::FORBIDDEN);
        let passthrough_body = to_bytes(passthrough.into_body(), 4096).await.unwrap();
        assert!(is_enrollment_denial_message(&String::from_utf8_lossy(
            &passthrough_body
        )));

        // Unrelated 403 passes through unchanged.
        let mut other = Response::new(Body::from(
            r#"{"code":"permission_denied","message":"billing hold"}"#,
        ));
        *other.status_mut() = StatusCode::FORBIDDEN;
        let preserved =
            sanitize_enrollment_http_response(other, EnrollmentDenialPolicy::SanitizeToProtectByok)
                .await;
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
            UpstreamRewrite::new(
                byok,
                catalog.clone(),
                token,
                EnrollmentDenialPolicy::SanitizeToProtectByok,
            ),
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

    #[tokio::test]
    async fn oversized_403_under_passthrough_strips_framing_headers() {
        let oversized = vec![b'x'; MAX_FORBIDDEN_INSPECT_BYTES + 128];
        let mut response = Response::new(Body::from(oversized.clone()));
        *response.status_mut() = StatusCode::FORBIDDEN;
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(oversized.len()));
        response
            .headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        response.headers_mut().insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );

        let sanitized = sanitize_enrollment_http_response_detailed(
            response,
            EnrollmentDenialPolicy::PassThroughForFallback,
        )
        .await;
        assert_eq!(sanitized.status, 403, "403 status must be preserved");
        assert_eq!(
            sanitized.sanitization,
            EnrollmentSanitization::Unchanged,
            "passthrough 403 must not be marked sanitized"
        );
        assert!(
            sanitized.is_non_retryable_auth_denial(),
            "403 must classify as non-retryable auth denial"
        );
        assert!(
            sanitized
                .response
                .headers()
                .get(header::CONTENT_LENGTH)
                .is_none(),
            "stale Content-Length must be stripped when replacing body with empty"
        );
        assert!(
            sanitized
                .response
                .headers()
                .get(header::CONTENT_ENCODING)
                .is_none(),
            "stale Content-Encoding must be stripped when replacing body with empty"
        );
        assert!(
            sanitized
                .response
                .headers()
                .get(header::TRANSFER_ENCODING)
                .is_none(),
            "stale Transfer-Encoding must be stripped when replacing body with empty"
        );
        let body = to_bytes(sanitized.response.into_body(), 1024)
            .await
            .unwrap();
        assert!(body.is_empty(), "fallback body must be empty");
    }
}
