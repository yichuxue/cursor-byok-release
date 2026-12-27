//! Protobuf wire-level scan/patch helpers for upstream `RunReady`,
//! `ServerConfigResponse`, and fault-tolerant `BidiAppend` sniffing.

use std::borrow::Cow;

use bytes::Bytes;
use prost::Message;
use sha2::{Digest, Sha256};

use super::connect_frames::{COMPRESSION_FLAG, END_STREAM_FLAG, decompress_payload_limited};
use crate::{Error, Result, protocol::proto::inference::v1 as pb};

pub(crate) const SERVER_TAG_RUN_READY: u32 = 2;
pub(crate) const RUN_READY_TAG_PROMPT_METADATA: u32 = 4;
pub(crate) const RUN_READY_TAG_CONFIG_FINGERPRINT: u32 = 17;
pub(crate) const PROMPT_METADATA_TAG_SUBAGENT_CONFIG: u32 = 49;

const SERVER_CONFIG_TAG_CHAT_CONFIG: u32 = 5;
const SERVER_CONFIG_TAG_HTTP2_CONFIG: u32 = 7;
const CHAT_CONFIG_TAG_STATSIG_POLL_INTERVAL_MS: u32 = 13;

const WIRE_VARINT: u8 = 0;
const WIRE_64: u8 = 1;
pub(crate) const WIRE_LEN: u8 = 2;
const WIRE_32: u8 = 5;
const MAX_FIELD_NUMBER: u32 = (1 << 29) - 1;

#[derive(Debug, Clone, Copy)]
pub(crate) struct WireField<'a> {
    pub(crate) number: u32,
    pub(crate) wire_type: u8,
    pub(crate) raw: &'a [u8],
    pub(crate) value: &'a [u8],
}

pub(crate) fn decode_varint(buf: &[u8], mut pos: usize) -> Result<(u64, usize)> {
    let mut value = 0_u64;
    let mut shift = 0_u32;
    while pos < buf.len() {
        let byte = buf[pos];
        pos += 1;
        if shift == 63 && byte > 1 {
            return Err(Error::Protocol("protobuf varint overflow".into()));
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok((value, pos));
        }
        shift += 7;
    }
    Err(Error::Protocol("truncated protobuf varint".into()))
}

pub(crate) fn encode_varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let low = u8::try_from(value & 0x7f).expect("7-bit mask fits in u8");
        value >>= 7;
        let byte = if value != 0 { low | 0x80 } else { low };
        out.push(byte);
        if value == 0 {
            break;
        }
    }
    out
}

fn field_number_and_wire(tag: u64) -> Result<(u32, u8)> {
    let number = u32::try_from(tag >> 3)
        .ok()
        .filter(|num| (1..=MAX_FIELD_NUMBER).contains(num))
        .ok_or_else(|| Error::Protocol("protobuf field number out of range".into()))?;
    let wire_type = u8::try_from(tag & 7).expect("3-bit mask fits in u8");
    Ok((number, wire_type))
}

pub(crate) fn scan_fields(data: &[u8]) -> Result<Vec<WireField<'_>>> {
    let mut fields = Vec::new();
    let mut pos = 0_usize;
    while pos < data.len() {
        let field_start = pos;
        let (tag, next) = decode_varint(data, pos)?;
        pos = next;
        let (number, wire_type) = field_number_and_wire(tag)?;
        if wire_type > WIRE_32 || wire_type == 3 || wire_type == 4 {
            return Err(Error::Protocol(format!(
                "unsupported protobuf wire type {wire_type}"
            )));
        }
        let value_start = pos;
        let value_range;
        pos = match wire_type {
            WIRE_VARINT => {
                let (_, end) = decode_varint(data, pos)?;
                value_range = value_start..end;
                end
            }
            WIRE_64 => {
                let end = pos
                    .checked_add(8)
                    .ok_or_else(|| Error::Protocol("protobuf field overflow".into()))?;
                value_range = value_start..end;
                end
            }
            WIRE_LEN => {
                let (len, after_len) = decode_varint(data, pos)?;
                let len = usize::try_from(len)
                    .map_err(|_| Error::Protocol("protobuf length overflow".into()))?;
                let end = after_len
                    .checked_add(len)
                    .ok_or_else(|| Error::Protocol("protobuf length overflow".into()))?;
                value_range = after_len..end;
                end
            }
            WIRE_32 => {
                let end = pos
                    .checked_add(4)
                    .ok_or_else(|| Error::Protocol("protobuf field overflow".into()))?;
                value_range = value_start..end;
                end
            }
            _ => unreachable!("wire type validated above"),
        };
        if pos > data.len() {
            return Err(Error::Protocol("truncated protobuf field".into()));
        }
        fields.push(WireField {
            number,
            wire_type,
            raw: &data[field_start..pos],
            value: &data[value_range],
        });
    }
    Ok(fields)
}

pub(crate) fn encode_length_delimited_field(number: u32, value: &[u8]) -> Vec<u8> {
    let tag = (u64::from(number) << 3) | u64::from(WIRE_LEN);
    let len = u64::try_from(value.len()).expect("slice length fits in u64");
    let mut out = encode_varint(tag);
    out.extend(encode_varint(len));
    out.extend_from_slice(value);
    out
}

pub(crate) fn encode_bytes_field(number: u32, value: &[u8]) -> Vec<u8> {
    encode_length_delimited_field(number, value)
}

pub(crate) fn encode_varint_field(number: u32, value: u64) -> Vec<u8> {
    let tag = (u64::from(number) << 3) | u64::from(WIRE_VARINT);
    let mut out = encode_varint(tag);
    out.extend(encode_varint(value));
    out
}

/// Patches tag 7 (`http2_config`) and nested tag 5 -> tag 13
/// (`chat_config.client_statsig_poll_interval_ms`) of an upstream
/// `GetServerConfigResponse` protobuf message while preserving every other
/// field (Bugbot, Tab, Sync, remaining `chat_config` fields, etc.) byte-for-byte.
pub(crate) fn patch_server_config(
    payload: &[u8],
    http2_config: i32,
    statsig_poll_interval_ms: i32,
) -> Result<Vec<u8>> {
    let fields = scan_fields(payload)?;
    let mut out = Vec::with_capacity(payload.len() + 16);
    let mut chat_config_bytes = Vec::new();
    for field in fields {
        if field.number == SERVER_CONFIG_TAG_HTTP2_CONFIG {
            continue;
        }
        if field.number == SERVER_CONFIG_TAG_CHAT_CONFIG && field.wire_type == WIRE_LEN {
            chat_config_bytes.extend_from_slice(field.value);
            continue;
        }
        out.extend_from_slice(field.raw);
    }

    let mut patched_chat = Vec::with_capacity(chat_config_bytes.len() + 8);
    if !chat_config_bytes.is_empty() {
        for field in scan_fields(&chat_config_bytes)? {
            if field.number == CHAT_CONFIG_TAG_STATSIG_POLL_INTERVAL_MS {
                continue;
            }
            patched_chat.extend_from_slice(field.raw);
        }
    }
    patched_chat.extend(encode_varint_field(
        CHAT_CONFIG_TAG_STATSIG_POLL_INTERVAL_MS,
        u64::from(statsig_poll_interval_ms.cast_unsigned()),
    ));
    out.extend(encode_length_delimited_field(
        SERVER_CONFIG_TAG_CHAT_CONFIG,
        &patched_chat,
    ));

    let raw_varint = u64::from(http2_config.cast_unsigned());
    out.extend(encode_varint_field(
        SERVER_CONFIG_TAG_HTTP2_CONFIG,
        raw_varint,
    ));
    Ok(out)
}

pub(crate) fn merge_subagent_model_config_bytes(
    chunks: &[&[u8]],
) -> Result<pb::RunInferenceSubagentModelConfig> {
    let mut merged = pb::RunInferenceSubagentModelConfig::default();
    for chunk in chunks {
        merged
            .merge(*chunk)
            .map_err(|error| Error::Protocol(format!("subagent_model_config merge: {error}")))?;
    }
    Ok(merged)
}

pub(crate) fn byok_digest(byok: &[pb::RunInferenceSubagentModelPolicy]) -> String {
    if byok.is_empty() {
        return String::new();
    }
    let mut slugs = byok
        .iter()
        .map(|policy| policy.slug.as_str())
        .collect::<Vec<_>>();
    slugs.sort_unstable();
    let mut hasher = Sha256::new();
    for slug in slugs {
        hasher.update(slug.as_bytes());
        hasher.update([0]);
    }
    hex::encode(&hasher.finalize()[..8])
}

pub(crate) fn salt_config_fingerprint(
    original: Option<&[u8]>,
    byok: &[pb::RunInferenceSubagentModelPolicy],
) -> Option<Vec<u8>> {
    let digest = byok_digest(byok);
    if digest.is_empty() {
        return original.map(<[u8]>::to_vec);
    }
    let suffix = format!("+byok:{digest}");
    Some(match original {
        Some(value) if !value.is_empty() => {
            let mut text = String::from_utf8_lossy(value).into_owned();
            text.push_str(&suffix);
            text.into_bytes()
        }
        _ => format!("byok:{digest}").into_bytes(),
    })
}

fn fingerprint_label(value: Option<&[u8]>) -> String {
    value
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_default()
}

pub(crate) struct PatchedRunReady {
    pub(crate) body: Vec<u8>,
    pub(crate) raw_config: pb::RunInferenceSubagentModelConfig,
    pub(crate) fingerprint: String,
    pub(crate) appended_byok: usize,
}

pub(crate) fn patch_prompt_model_metadata(
    metadata: &[u8],
    byok: &[pb::RunInferenceSubagentModelPolicy],
) -> Result<(Vec<u8>, pb::RunInferenceSubagentModelConfig, usize)> {
    let fields = scan_fields(metadata)?;
    let mut tag49_chunks = Vec::new();
    let mut out = Vec::new();
    for field in &fields {
        if field.number == PROMPT_METADATA_TAG_SUBAGENT_CONFIG && field.wire_type == WIRE_LEN {
            tag49_chunks.push(field.value);
            continue;
        }
        out.extend_from_slice(field.raw);
    }
    let mut config = if tag49_chunks.is_empty() {
        pb::RunInferenceSubagentModelConfig::default()
    } else {
        merge_subagent_model_config_bytes(&tag49_chunks)?
    };
    let raw_config = config.clone();
    let before = config.models.len();
    merge_byok_subagent_config_into(&mut config, byok);
    let appended = config.models.len().saturating_sub(before);
    let encoded = config.encode_to_vec();
    if !encoded.is_empty() || !tag49_chunks.is_empty() || !byok.is_empty() {
        out.extend(encode_length_delimited_field(
            PROMPT_METADATA_TAG_SUBAGENT_CONFIG,
            &encoded,
        ));
    }
    Ok((out, raw_config, appended))
}

pub(crate) fn patch_run_ready_body(
    run_ready: &[u8],
    byok: &[pb::RunInferenceSubagentModelPolicy],
) -> Result<PatchedRunReady> {
    let fields = scan_fields(run_ready)?;
    let mut out = Vec::new();
    let mut raw_config = pb::RunInferenceSubagentModelConfig::default();
    let mut appended_byok = 0_usize;
    let mut original_fingerprint: Option<&[u8]> = None;
    let mut saw_metadata = false;

    for field in &fields {
        if field.number == RUN_READY_TAG_PROMPT_METADATA && field.wire_type == WIRE_LEN {
            saw_metadata = true;
            let (patched, raw, appended) = patch_prompt_model_metadata(field.value, byok)?;
            raw_config = raw;
            appended_byok = appended;
            out.extend(encode_length_delimited_field(
                RUN_READY_TAG_PROMPT_METADATA,
                &patched,
            ));
            continue;
        }
        if field.number == RUN_READY_TAG_CONFIG_FINGERPRINT && field.wire_type == WIRE_LEN {
            original_fingerprint = Some(field.value);
            continue;
        }
        out.extend_from_slice(field.raw);
    }

    if !saw_metadata && !byok.is_empty() {
        let mut config = pb::RunInferenceSubagentModelConfig::default();
        let before = config.models.len();
        merge_byok_subagent_config_into(&mut config, byok);
        appended_byok = config.models.len().saturating_sub(before);
        let metadata_body = encode_length_delimited_field(
            PROMPT_METADATA_TAG_SUBAGENT_CONFIG,
            &config.encode_to_vec(),
        );
        out.extend(encode_length_delimited_field(
            RUN_READY_TAG_PROMPT_METADATA,
            &metadata_body,
        ));
    }

    let salted = salt_config_fingerprint(original_fingerprint, byok);
    if let Some(value) = salted.as_deref() {
        out.extend(encode_bytes_field(RUN_READY_TAG_CONFIG_FINGERPRINT, value));
    }

    let fingerprint = fingerprint_label(salted.as_deref());
    Ok(PatchedRunReady {
        body: out,
        raw_config,
        fingerprint,
        appended_byok,
    })
}

pub(crate) enum ServerPatch {
    Unchanged,
    CatalogOnly(pb::RunInferenceSubagentModelConfig),
    Patched(PatchedRunReady),
}

fn message_fields(body: &[u8], tag: u32) -> Result<impl Iterator<Item = &[u8]>> {
    Ok(scan_fields(body)?
        .into_iter()
        .filter(move |field| field.number == tag && field.wire_type == WIRE_LEN)
        .map(|field| field.value))
}

fn read_run_ready_catalog(body: &[u8]) -> Result<ServerPatch> {
    let mut chunks = Vec::new();
    for ready in message_fields(body, SERVER_TAG_RUN_READY)? {
        for metadata in message_fields(ready, RUN_READY_TAG_PROMPT_METADATA)? {
            chunks.extend(message_fields(
                metadata,
                PROMPT_METADATA_TAG_SUBAGENT_CONFIG,
            )?);
        }
    }
    if chunks.is_empty() {
        return Ok(ServerPatch::Unchanged);
    }
    Ok(ServerPatch::CatalogOnly(merge_subagent_model_config_bytes(
        &chunks,
    )?))
}

pub(crate) fn merge_byok_subagent_config_into(
    config: &mut pb::RunInferenceSubagentModelConfig,
    byok: &[pb::RunInferenceSubagentModelPolicy],
) {
    if byok.is_empty() {
        return;
    }
    if config.force_policy.is_empty() {
        config.force_policy = "none".into();
    }
    let existing = config
        .models
        .iter()
        .map(|model| model.slug.clone())
        .collect::<std::collections::HashSet<_>>();
    for policy in byok {
        if existing.contains(&policy.slug) {
            continue;
        }
        config.models.push(policy.clone());
    }
}

pub(crate) fn patch_run_inference_server_message(
    body: &[u8],
    byok: &[pb::RunInferenceSubagentModelPolicy],
) -> Result<ServerPatch> {
    if byok.is_empty() {
        return read_run_ready_catalog(body);
    }
    let fields = scan_fields(body)?;
    let has_run_ready = fields
        .iter()
        .any(|field| field.number == SERVER_TAG_RUN_READY && field.wire_type == WIRE_LEN);
    if !has_run_ready {
        return Ok(ServerPatch::Unchanged);
    }

    let mut out = Vec::new();
    let mut patched_ready: Option<PatchedRunReady> = None;
    for field in fields {
        if field.number == SERVER_TAG_RUN_READY && field.wire_type == WIRE_LEN {
            let patched = patch_run_ready_body(field.value, byok)?;
            out.extend(encode_length_delimited_field(
                SERVER_TAG_RUN_READY,
                &patched.body,
            ));
            patched_ready = Some(patched);
        } else {
            out.extend_from_slice(field.raw);
        }
    }
    let Some(mut ready) = patched_ready else {
        return Ok(ServerPatch::Unchanged);
    };
    ready.body = out;
    Ok(ServerPatch::Patched(ready))
}

pub(crate) fn contains_run_ready_field(body: &[u8]) -> bool {
    scan_fields(body).is_ok_and(|fields| {
        fields
            .iter()
            .any(|field| field.number == SERVER_TAG_RUN_READY && field.wire_type == WIRE_LEN)
    })
}

const CLIENT_TAG_RUN_REQUEST: u32 = 1;
const BIDI_REQUEST_TAG_DATA_HEX: u32 = 1;
const BIDI_REQUEST_TAG_REQUEST_ID: u32 = 2;
const BIDI_REQUEST_TAG_APPEND_SEQNO: u32 = 3;
const BIDI_REQUEST_TAG_DATA_BINARY: u32 = 4;
const BIDI_REQUEST_ID_TAG_ID: u32 = 1;
const RUN_REQUEST_TAG_CONVERSATION_ID_INFERENCE: u32 = 1;
const RUN_REQUEST_TAG_MODEL_PRIMARY: u32 = 3;
const RUN_REQUEST_TAG_CONVERSATION_ID_AGENT: u32 = 5;
const RUN_REQUEST_TAG_MODEL_OVERRIDE: u32 = 9;
const MODEL_TAG_MODEL_ID: u32 = 1;
const MAX_SNIFF_SSE_BYTES: usize = 64 * 1024;
const MAX_SNIFF_BIDI_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SniffedBidiEnvelope {
    pub(crate) request_id: String,
    pub(crate) append_seqno: i64,
    pub(crate) payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SniffedClientStart {
    pub(crate) model_id: String,
    pub(crate) conversation_id: Option<String>,
}

fn unwrap_unary_wire(body: &[u8], limit: usize) -> Option<Cow<'_, [u8]>> {
    if body.len() >= 5 {
        let flags = body[0];
        let length =
            usize::try_from(u32::from_be_bytes([body[1], body[2], body[3], body[4]])).ok()?;
        if flags & END_STREAM_FLAG == 0 && length == body.len() - 5 {
            return match flags {
                0 => (length <= limit).then_some(Cow::Borrowed(&body[5..])),
                COMPRESSION_FLAG => {
                    decompress_payload_limited(flags, Bytes::copy_from_slice(&body[5..]), limit)
                        .ok()
                        .map(|bytes| Cow::Owned(bytes.to_vec()))
                }
                _ => None,
            };
        }
    }
    (body.len() <= limit).then_some(Cow::Borrowed(body))
}

fn non_empty_utf8(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    (!text.is_empty() && !text.chars().any(char::is_control)).then(|| text.to_owned())
}

/// Extracts `BidiRequestId.request_id` via raw TLV scan when full prost decode fails.
pub(crate) fn sniff_bidi_request_id(body: &[u8]) -> Option<String> {
    let raw = unwrap_unary_wire(body, MAX_SNIFF_SSE_BYTES)?;
    let fields = scan_fields(&raw).ok()?;
    fields
        .into_iter()
        .rev()
        .find(|field| field.number == BIDI_REQUEST_ID_TAG_ID && field.wire_type == WIRE_LEN)
        .and_then(|field| non_empty_utf8(field.value))
}

/// Extracts `(request_id, append_seqno, payload)` from `BidiAppendRequest` via raw TLV scan.
pub(crate) fn sniff_bidi_append_envelope(body: &[u8]) -> Option<SniffedBidiEnvelope> {
    let raw = unwrap_unary_wire(body, MAX_SNIFF_BIDI_BYTES)?;
    let fields = scan_fields(&raw).ok()?;
    let request_id = fields
        .iter()
        .rev()
        .find(|field| field.number == BIDI_REQUEST_TAG_REQUEST_ID && field.wire_type == WIRE_LEN)
        .and_then(|outer| {
            scan_fields(outer.value)
                .ok()?
                .into_iter()
                .rev()
                .find_map(|inner| {
                    (inner.number == BIDI_REQUEST_ID_TAG_ID && inner.wire_type == WIRE_LEN)
                        .then(|| non_empty_utf8(inner.value))
                        .flatten()
                })
        })?;
    let append_seqno = fields
        .iter()
        .rev()
        .find(|field| {
            field.number == BIDI_REQUEST_TAG_APPEND_SEQNO && field.wire_type == WIRE_VARINT
        })
        .and_then(|field| {
            decode_varint(field.value, 0)
                .ok()
                .map(|(value, _)| value.cast_signed())
        })
        .unwrap_or(0);
    let binary = fields
        .iter()
        .rev()
        .find(|field| field.number == BIDI_REQUEST_TAG_DATA_BINARY && field.wire_type == WIRE_LEN)
        .map(|field| field.value)
        .filter(|value| !value.is_empty());
    let payload = if let Some(binary) = binary {
        binary.to_vec()
    } else {
        let hex_str = fields
            .iter()
            .rev()
            .find(|field| field.number == BIDI_REQUEST_TAG_DATA_HEX && field.wire_type == WIRE_LEN)
            .and_then(|field| std::str::from_utf8(field.value).ok())
            .filter(|value| !value.is_empty())?;
        hex::decode(hex_str).ok()?
    };
    (!payload.is_empty()).then_some(SniffedBidiEnvelope {
        request_id,
        append_seqno,
        payload,
    })
}

/// Extracts `model_id` (and optional `conversation_id`) from either `RunInferenceClientMessage`
/// or `AgentClientMessage` `run_request` (tag 1) without decoding sibling fields.
pub(crate) fn sniff_client_run_start(payload: &[u8]) -> Option<SniffedClientStart> {
    let outer = scan_fields(payload).ok()?;
    let run_request = outer
        .into_iter()
        .rev()
        .find(|field| field.number == CLIENT_TAG_RUN_REQUEST && field.wire_type == WIRE_LEN)?;
    let inner = scan_fields(run_request.value).ok()?;
    let extract_model = |tag: u32| -> Option<String> {
        inner
            .iter()
            .rev()
            .filter(|field| field.number == tag && field.wire_type == WIRE_LEN)
            .find_map(|field| {
                scan_fields(field.value)
                    .ok()?
                    .into_iter()
                    .rev()
                    .find(|sub| sub.number == MODEL_TAG_MODEL_ID && sub.wire_type == WIRE_LEN)
                    .and_then(|sub| non_empty_utf8(sub.value))
            })
    };
    let model_id = extract_model(RUN_REQUEST_TAG_MODEL_OVERRIDE)
        .or_else(|| extract_model(RUN_REQUEST_TAG_MODEL_PRIMARY))?;
    let conversation_id = inner
        .iter()
        .rev()
        .find(|field| {
            field.number == RUN_REQUEST_TAG_CONVERSATION_ID_AGENT && field.wire_type == WIRE_LEN
        })
        .and_then(|field| non_empty_utf8(field.value))
        .or_else(|| {
            inner
                .iter()
                .rev()
                .find(|field| {
                    field.number == RUN_REQUEST_TAG_CONVERSATION_ID_INFERENCE
                        && field.wire_type == WIRE_LEN
                })
                .and_then(|field| non_empty_utf8(field.value))
        });
    Some(SniffedClientStart {
        model_id,
        conversation_id,
    })
}

#[cfg(test)]
pub(crate) fn append_length_delimited_field(buf: &mut Vec<u8>, number: u32, value: &[u8]) {
    buf.extend(encode_length_delimited_field(number, value));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        self,
        proto::{agent::v1 as agent, aiserver::v1 as ai, inference::v1 as pb},
    };

    fn poison_with_wire_conflict(mut encoded: Vec<u8>) -> Vec<u8> {
        append_length_delimited_field(&mut encoded, 3, b"wire-type-conflict");
        encoded
    }

    #[test]
    fn patch_server_config_preserves_unknown_fields_and_rewrites_http2_and_statsig_poll() {
        let mut raw_chat = Vec::new();
        raw_chat.extend(encode_varint_field(2, 128_000)); // full_context_token_limit
        raw_chat.extend(encode_varint_field(13, 300_000)); // original client_statsig_poll_interval_ms
        raw_chat.extend(encode_length_delimited_field(7, b"summary-prompt"));

        let mut raw = Vec::new();
        raw.extend(encode_length_delimited_field(5, &raw_chat));
        raw.extend(encode_length_delimited_field(6, b"upstream-v2"));
        raw.extend(encode_varint_field(7, 2)); // original http2_config = 2
        raw.extend(encode_length_delimited_field(19, b"bugbot-config"));
        raw.extend(encode_varint_field(28, 1));
        raw.extend(encode_length_delimited_field(99, b"tab-sync-payload"));

        let patched = patch_server_config(&raw, 1, 30_000).unwrap();
        let fields = scan_fields(&patched).unwrap();
        assert!(
            fields
                .iter()
                .any(|f| f.number == 6 && f.value == b"upstream-v2")
        );
        assert!(
            fields
                .iter()
                .any(|f| f.number == 19 && f.value == b"bugbot-config")
        );
        assert!(
            fields
                .iter()
                .any(|f| f.number == 99 && f.value == b"tab-sync-payload")
        );
        let tag7: Vec<_> = fields.iter().filter(|f| f.number == 7).collect();
        assert_eq!(tag7.len(), 1);
        assert_eq!(decode_varint(tag7[0].value, 0).unwrap().0, 1);

        let tag5: Vec<_> = fields.iter().filter(|f| f.number == 5).collect();
        assert_eq!(tag5.len(), 1);
        let chat_fields = scan_fields(tag5[0].value).unwrap();
        assert!(
            chat_fields
                .iter()
                .any(|f| f.number == 2 && decode_varint(f.value, 0).unwrap().0 == 128_000)
        );
        assert!(
            chat_fields
                .iter()
                .any(|f| f.number == 7 && f.value == b"summary-prompt")
        );
        let tag13: Vec<_> = chat_fields.iter().filter(|f| f.number == 13).collect();
        assert_eq!(tag13.len(), 1);
        assert_eq!(decode_varint(tag13[0].value, 0).unwrap().0, 30_000);
    }

    #[test]
    fn sniff_bidi_request_id_after_prost_decode_failure() {
        let mut inner = agent::BidiRequestId {
            request_id: "req-sniff-sse".into(),
        }
        .encode_to_vec();
        inner.extend(encode_varint_field(1, 1));
        let len = u32::try_from(inner.len()).unwrap();
        let mut frame = vec![0_u8];
        frame.extend_from_slice(&len.to_be_bytes());
        frame.extend_from_slice(&inner);
        let poisoned = Bytes::from(frame);
        assert!(protocol::decode_unary::<agent::BidiRequestId>(&poisoned).is_err());
        assert_eq!(
            sniff_bidi_request_id(&poisoned).as_deref(),
            Some("req-sniff-sse")
        );
    }

    #[test]
    fn sniff_bidi_append_envelope_after_prost_decode_failure() {
        let run = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-append".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: "composer-2".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        };
        let payload = poison_with_wire_conflict(run.encode_to_vec());
        assert!(pb::RunInferenceClientMessage::decode(payload.as_slice()).is_err());
        let append = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: "req-append-sniff".into(),
            }),
            data_binary: payload.clone(),
            append_seqno: 7,
            ..Default::default()
        };
        let mut body = append.encode_to_vec();
        body.extend(encode_varint_field(2, 1));
        assert!(ai::BidiAppendRequest::decode(body.as_slice()).is_err());
        let sniffed = sniff_bidi_append_envelope(body.as_slice()).expect("sniffed envelope");
        assert_eq!(sniffed.request_id, "req-append-sniff");
        assert_eq!(sniffed.append_seqno, 7);
        assert_eq!(sniffed.payload, payload);
    }

    #[test]
    fn sniff_client_run_start_after_prost_decode_failure() {
        let message = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-run-start".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: "custom:p/gpt-5".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        };
        let payload = poison_with_wire_conflict(message.encode_to_vec());
        assert!(pb::RunInferenceClientMessage::decode(payload.as_slice()).is_err());
        let sniffed = sniff_client_run_start(&payload).expect("run start");
        assert_eq!(sniffed.model_id, "custom:p/gpt-5");
        assert_eq!(sniffed.conversation_id.as_deref(), Some("conv-run-start"));
    }

    #[test]
    fn decode_varint_bounds_and_offsets() {
        let max = encode_varint(u64::MAX);
        assert_eq!(decode_varint(&max, 0).unwrap(), (u64::MAX, 10));
        let mut padded = vec![0xaa_u8, 0xbb];
        padded.extend_from_slice(&max);
        padded.push(0xcc);
        assert_eq!(decode_varint(&padded, 2).unwrap(), (u64::MAX, 12));

        let mut over = [0xff_u8; 11];
        over[0] = 0xaa;
        for tail in [0x02_u8, 0x7f, 0x80] {
            over[10] = tail;
            assert!(decode_varint(&over[1..], 0).is_err());
            assert!(decode_varint(&over, 1).is_err());
        }
        let truncated: [(&[u8], usize); 3] = [(&[], 0), (&[0xaa, 0x80], 1), (&[0xff; 9], 0)];
        for (buf, off) in truncated {
            assert!(decode_varint(buf, off).is_err());
        }
    }

    #[test]
    fn scan_fields_bounds_and_unknown_raw_bytes() {
        assert_eq!(scan_fields(&[]).unwrap().len(), 0);
        let max_tag = (u64::from(MAX_FIELD_NUMBER) << 3) | u64::from(WIRE_LEN);
        assert_eq!(
            field_number_and_wire(max_tag).unwrap(),
            (MAX_FIELD_NUMBER, WIRE_LEN)
        );
        let over_num = u64::from(MAX_FIELD_NUMBER) + 1;
        for tag in [
            0,
            u64::from(WIRE_LEN),
            over_num << 3,
            u64::from(u32::MAX) << 3,
            u64::MAX,
        ] {
            assert!(field_number_and_wire(tag).is_err());
        }

        let max_varint = encode_varint_field(MAX_FIELD_NUMBER, u64::MAX);
        let raw_len = encode_length_delimited_field(42, b"keep-raw");
        let mut raw_fixed = encode_varint((100_u64 << 3) | u64::from(WIRE_32));
        raw_fixed.extend_from_slice(&[1, 2, 3, 4]);
        let parts: [&[u8]; 3] = [&max_varint, &raw_len, &raw_fixed];
        let encoded = parts.concat();
        let fields = scan_fields(&encoded).unwrap();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].number, MAX_FIELD_NUMBER);
        assert_eq!(decode_varint(fields[0].value, 0).unwrap().0, u64::MAX);
        assert_eq!([fields[0].raw, fields[1].raw, fields[2].raw], parts);
        assert_eq!(fields[1].value, b"keep-raw");
        assert_eq!(fields[2].value, [1_u8, 2, 3, 4].as_slice());

        let huge_field = encode_varint_field(MAX_FIELD_NUMBER + 1, 1);
        let mut overflow_val = [0xff_u8; 11];
        overflow_val[0] = 0x08;
        overflow_val[10] = 0x02;
        let bad_wires: [&[u8]; 4] = [&[0, 1], &huge_field, &overflow_val, &[0x12, 4, 1, 2]];
        for bad in bad_wires {
            assert!(scan_fields(bad).is_err());
        }
    }
}
