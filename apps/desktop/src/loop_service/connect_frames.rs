//! Connect stream/unary framing, gzip inflation, and structured error helpers
//! shared by the loop service and Cursor backend handlers.

use std::{borrow::Cow, io::Read};

use bytes::{BufMut, Bytes, BytesMut};
use flate2::read::MultiGzDecoder;
use prost::Message;
use serde::Serialize;

use crate::{Error, Result};

/// Set on a Connect frame whose payload is gzip-compressed.
pub(crate) const COMPRESSION_FLAG: u8 = 0x01;
/// Set on the Connect frame that terminates a server stream.
pub(crate) const END_STREAM_FLAG: u8 = 0x02;
const ENVELOPE_BYTES: usize = 5;
const STREAM_PAYLOAD_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectCode {
    InvalidArgument,
    Unimplemented,
    Unavailable,
}

impl ConnectCode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "invalid_argument",
            Self::Unimplemented => "unimplemented",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ConnectErrorDetail {
    #[serde(rename = "type")]
    pub(crate) type_name: String,
    pub(crate) value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectStreamError {
    pub(crate) code: ConnectCode,
    pub(crate) message: String,
    pub(crate) details: Vec<ConnectErrorDetail>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EndStream {
    Success,
    Error { code: String, message: String },
}

#[derive(Serialize)]
struct EndStreamResponse<'a> {
    error: WireError<'a>,
}

#[derive(Serialize)]
struct WireError<'a> {
    code: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    message: &'a str,
    #[serde(skip_serializing_if = "details_are_empty")]
    details: &'a [ConnectErrorDetail],
}

const fn details_are_empty(details: &&[ConnectErrorDetail]) -> bool {
    details.is_empty()
}

/// Encodes one Connect stream frame `[flags u8][len u32 BE][payload]`.
pub(crate) fn encode_connect_frame(flags: u8, payload: &[u8]) -> Result<Bytes> {
    let length = u32::try_from(payload.len())
        .map_err(|_| Error::Protocol("Connect frame payload exceeds 4 GiB".into()))?;
    let mut output = BytesMut::with_capacity(ENVELOPE_BYTES + payload.len());
    output.put_u8(flags);
    output.put_u32(length);
    output.extend_from_slice(payload);
    Ok(output.freeze())
}

/// Encodes a Connect end-stream frame carrying a structured error.
pub(crate) fn encode_error_end_stream(error: &ConnectStreamError) -> Result<Bytes> {
    let payload = serde_json::to_vec(&EndStreamResponse {
        error: WireError {
            code: error.code.as_str(),
            message: &error.message,
            details: &error.details,
        },
    })?;
    encode_connect_frame(END_STREAM_FLAG, &payload)
}

/// Encodes a static Connect end-stream error frame without failing.
pub(crate) fn static_error_end_stream(code: ConnectCode, message: &str) -> Bytes {
    encode_error_end_stream(&ConnectStreamError {
        code,
        message: message.to_owned(),
        details: Vec::new(),
    })
    .expect("Connect stream error JSON always serializes")
}

/// Validates and classifies a Connect end-stream JSON payload.
pub(crate) fn decode_end_stream(payload: &[u8]) -> Result<EndStream> {
    let invalid = || Error::Protocol("invalid Connect end stream".into());
    let fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(payload).map_err(|_| invalid())?;
    if let Some(metadata) = fields.get("metadata") {
        for values in metadata.as_object().ok_or_else(invalid)?.values() {
            if !values
                .as_array()
                .is_some_and(|items| items.iter().all(serde_json::Value::is_string))
            {
                return Err(invalid());
            }
        }
    }
    let Some(error) = fields.get("error") else {
        return Ok(EndStream::Success);
    };
    let error = error.as_object().ok_or_else(invalid)?;
    let code = error
        .get("code")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(invalid)?;
    let message = match error.get("message") {
        Some(value) => value.as_str().ok_or_else(invalid)?,
        None => "",
    };
    if error.get("details").is_some_and(|value| !value.is_array()) {
        return Err(invalid());
    }
    Ok(EndStream::Error {
        code: code.to_owned(),
        message: message.to_owned(),
    })
}

/// Bounded multi-member gzip inflation.
pub(crate) fn decode_gzip_limited(payload: &[u8], limit: usize) -> Result<Bytes> {
    let limit_u64 = u64::try_from(limit).unwrap_or(u64::MAX);
    let mut decoded = Vec::new();
    MultiGzDecoder::new(payload)
        .take(limit_u64.saturating_add(1))
        .read_to_end(&mut decoded)
        .map_err(|error| Error::Protocol(format!("gzip decompress failed: {error}")))?;
    if decoded.len() > limit {
        return Err(Error::Protocol("Connect payload exceeds size limit".into()));
    }
    Ok(Bytes::from(decoded))
}

/// Decompresses a Connect frame payload when [`COMPRESSION_FLAG`] is set.
pub(crate) fn decompress_payload_limited(flags: u8, payload: Bytes, limit: usize) -> Result<Bytes> {
    if flags & COMPRESSION_FLAG == 0 {
        if payload.len() > limit {
            return Err(Error::Protocol("Connect payload exceeds size limit".into()));
        }
        return Ok(payload);
    }
    decode_gzip_limited(&payload, limit)
}

/// Unwraps an optional 5-byte Connect unary envelope, inflating gzip frames up
/// to `limit` bytes. Returns `(was_enveloped, uncompressed_payload)`.
pub(crate) fn unwrap_unary_payload(body: &Bytes, limit: usize) -> Result<(bool, Cow<'_, [u8]>)> {
    if body.len() >= ENVELOPE_BYTES {
        let flags = body[0];
        let length = usize::try_from(u32::from_be_bytes([body[1], body[2], body[3], body[4]]))
            .map_err(|_| Error::Protocol("Connect frame length overflow".into()))?;
        if length == body.len() - ENVELOPE_BYTES {
            return match flags {
                0 => {
                    if length > limit {
                        return Err(Error::Protocol("Connect payload exceeds size limit".into()));
                    }
                    Ok((true, Cow::Borrowed(&body[ENVELOPE_BYTES..])))
                }
                COMPRESSION_FLAG => {
                    let decompressed =
                        decompress_payload_limited(flags, body.slice(ENVELOPE_BYTES..), limit)?;
                    Ok((true, Cow::Owned(decompressed.to_vec())))
                }
                _ => Err(Error::Protocol(format!(
                    "unsupported Connect unary flags: {flags:#x}"
                ))),
            };
        }
    }
    if body.len() > limit {
        return Err(Error::Protocol("Connect payload exceeds size limit".into()));
    }
    Ok((false, Cow::Borrowed(body.as_ref())))
}

/// Decodes a unary protobuf body (bare, uncompressed Connect envelope, or
/// gzip-compressed Connect envelope) with a decoded size ceiling.
pub(crate) fn decode_unary_limited<M: Message + Default>(body: &[u8], limit: usize) -> Result<M> {
    if body.len() >= ENVELOPE_BYTES {
        let flags = body[0];
        let length = usize::try_from(u32::from_be_bytes([body[1], body[2], body[3], body[4]]))
            .map_err(|_| Error::Protocol("Connect frame length overflow".into()))?;
        if flags & END_STREAM_FLAG == 0 && length == body.len() - ENVELOPE_BYTES {
            return match flags {
                0 => {
                    if length > limit {
                        return Err(Error::Protocol("Connect payload exceeds size limit".into()));
                    }
                    Ok(M::decode(&body[ENVELOPE_BYTES..])?)
                }
                COMPRESSION_FLAG => {
                    let decoded = decode_gzip_limited(&body[ENVELOPE_BYTES..], limit)?;
                    Ok(M::decode(decoded)?)
                }
                _ => Err(Error::Protocol(format!(
                    "unsupported Connect unary flags: {flags:#x}"
                ))),
            };
        }
    }
    if body.len() > limit {
        return Err(Error::Protocol("Connect payload exceeds size limit".into()));
    }
    Ok(M::decode(body)?)
}

/// Incrementally decodes Connect stream frames across arbitrary TCP read
/// boundaries. Both wire and inflated payloads are capped at 8 MiB.
#[derive(Debug)]
pub(crate) struct FrameDecoder {
    buf: BytesMut,
    limit: usize,
}

impl FrameDecoder {
    pub(crate) fn new() -> Self {
        Self {
            buf: BytesMut::new(),
            limit: STREAM_PAYLOAD_LIMIT,
        }
    }

    /// Returns `(flags, payload, original_envelope)` for each complete frame.
    pub(crate) fn push(&mut self, mut chunk: Bytes) -> Result<Vec<(u8, Bytes, Bytes)>> {
        let mut out = Vec::new();
        while !chunk.is_empty() {
            let header = if self.buf.is_empty() && chunk.len() >= ENVELOPE_BYTES {
                &chunk[..ENVELOPE_BYTES]
            } else {
                let missing = ENVELOPE_BYTES.saturating_sub(self.buf.len());
                self.buf
                    .extend_from_slice(&chunk.split_to(missing.min(chunk.len())));
                if self.buf.len() < ENVELOPE_BYTES {
                    break;
                }
                &self.buf[..ENVELOPE_BYTES]
            };
            let flags = header[0];
            if flags & !(END_STREAM_FLAG | COMPRESSION_FLAG) != 0 {
                return Err(Error::Protocol(format!(
                    "unsupported Connect stream flags: {flags:#x}"
                )));
            }
            let length = usize::try_from(u32::from_be_bytes([
                header[1], header[2], header[3], header[4],
            ]))
            .map_err(|_| Error::Protocol("Connect stream frame length overflow".into()))?;
            if length > self.limit {
                return Err(Error::Protocol(
                    "Connect stream frame exceeds size limit".into(),
                ));
            }
            let size = ENVELOPE_BYTES + length;
            let envelope = if self.buf.is_empty() && chunk.len() >= size {
                chunk.split_to(size)
            } else {
                let count = (size - self.buf.len()).min(chunk.len());
                self.buf.extend_from_slice(&chunk.split_to(count));
                if self.buf.len() < size {
                    break;
                }
                self.buf.split().freeze()
            };
            let payload = envelope.slice(ENVELOPE_BYTES..);
            out.push((flags, payload, envelope));
        }
        Ok(out)
    }

    /// Checks for trailing truncated bytes at EOF.
    pub(crate) fn finish(&self) -> Result<()> {
        match self.buf.len() {
            0 => Ok(()),
            1..=4 => Err(Error::Protocol("truncated Connect envelope".into())),
            _ => Err(Error::Protocol("truncated Connect payload".into())),
        }
    }

    /// Inflates a frame payload if compressed, enforcing the frame size cap.
    pub(crate) fn decode_payload(&self, flags: u8, payload: Bytes) -> Result<Bytes> {
        decompress_payload_limited(flags, payload, self.limit)
    }
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::{Compression, write::GzEncoder};

    use super::*;

    #[derive(Clone, PartialEq, Message)]
    struct Tiny {
        #[prost(string, tag = "1")]
        value: String,
    }

    #[test]
    fn frame_decoder_reassembles_split_and_gzipped_frames() {
        let raw = Tiny {
            value: "hello".into(),
        }
        .encode_to_vec();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw).unwrap();
        let compressed = encoder.finish().unwrap();
        let frame = encode_connect_frame(COMPRESSION_FLAG, &compressed).unwrap();

        let mid = frame.len() / 2;
        let mut decoder = FrameDecoder::new();
        assert_eq!(decoder.push(frame.slice(..mid)).unwrap().len(), 0);
        let frames = decoder.push(frame.slice(mid..)).unwrap();
        assert_eq!(frames.len(), 1);
        let inflated = decoder
            .decode_payload(frames[0].0, frames[0].1.clone())
            .unwrap();
        assert_eq!(Tiny::decode(inflated).unwrap().value, "hello");
        decoder.finish().unwrap();

        let parsed: Tiny = decode_unary_limited(&frame, 1024).unwrap();
        assert_eq!(parsed.value, "hello");
    }

    #[test]
    fn decode_end_stream_parses_success_and_structured_errors() {
        assert_eq!(decode_end_stream(b"{}").unwrap(), EndStream::Success);
        assert_eq!(
            decode_end_stream(br#"{"metadata":{"k":["v"]}}"#).unwrap(),
            EndStream::Success
        );
        assert_eq!(
            decode_end_stream(br#"{"error":{"code":"permission_denied","message":"not enabled"}}"#)
                .unwrap(),
            EndStream::Error {
                code: "permission_denied".into(),
                message: "not enabled".into(),
            }
        );
        assert!(decode_end_stream(br#"{"error":{"code":"  "}}"#).is_err());
    }

    type DecodedFrame = (u8, Bytes, Bytes);

    fn frame(flags: u8, payload: &'static [u8]) -> DecodedFrame {
        let env = encode_connect_frame(flags, payload).unwrap();
        (flags, Bytes::from_static(payload), env)
    }

    fn decode_all(chunks: impl IntoIterator<Item = Bytes>) -> (Vec<usize>, Vec<DecodedFrame>) {
        let mut decoder = FrameDecoder::new();
        let (mut counts, mut output) = (Vec::new(), Vec::new());
        for chunk in chunks {
            let frames = decoder.push(chunk).unwrap();
            counts.push(frames.len());
            output.extend(frames);
        }
        decoder.finish().unwrap();
        (counts, output)
    }

    #[test]
    fn frame_decoder_streams_multi_chunk_coalesced_and_empty_frames() {
        let expected = [
            frame(0, b"alpha-012345"),
            frame(0, b""),
            frame(0, b"beta"),
            frame(0, b""),
            frame(END_STREAM_FLAG, b"{}"),
        ];
        let mut wire = BytesMut::new();
        for (_, _, env) in &expected {
            wire.extend_from_slice(env);
        }
        let wire = wire.freeze();

        let (counts, frames) = decode_all([wire.clone()]);
        assert_eq!(counts, [5]);
        assert_eq!(frames, expected);

        let mixed = [
            wire.slice(0..2),
            Bytes::new(),
            wire.slice(2..8),
            wire.slice(8..12),
            wire.slice(12..19),
            wire.slice(19..),
        ];
        let (counts, frames) = decode_all(mixed);
        assert_eq!(counts, [0, 0, 0, 0, 1, 4]);
        assert_eq!(frames, expected);

        let (_, frames) = decode_all(wire.chunks(1).map(Bytes::copy_from_slice));
        assert_eq!(frames, expected);
    }

    #[test]
    fn frame_decoder_handles_incomplete_trailing_frames() {
        let (ok, empty, tail) = (frame(0, b"ok"), frame(0, b""), frame(0, b"tail"));
        for (cut, expected_err) in [
            (3, "truncated Connect envelope"),
            (ENVELOPE_BYTES, "truncated Connect payload"),
            (ENVELOPE_BYTES + 2, "truncated Connect payload"),
        ] {
            let mut chunk = BytesMut::new();
            chunk.extend_from_slice(&ok.2);
            chunk.extend_from_slice(&empty.2);
            chunk.extend_from_slice(&tail.2[..cut]);
            let mut decoder = FrameDecoder::new();
            let got = decoder.push(chunk.freeze()).unwrap();
            assert_eq!(got, [ok.clone(), empty.clone()]);
            assert_eq!(decoder.finish().unwrap_err().to_string(), expected_err);
            assert_eq!(
                decoder.push(tail.2.slice(cut..)).unwrap(),
                std::slice::from_ref(&tail)
            );
            decoder.finish().unwrap();
        }
    }

    #[test]
    fn frame_decoder_rejects_unsupported_flags_and_oversized_frames() {
        let bad_flags = encode_connect_frame(0x04, b"x").unwrap();
        let mut decoder = FrameDecoder::new();
        assert_eq!(decoder.push(bad_flags.slice(..2)).unwrap().len(), 0);
        let err = decoder.push(bad_flags.slice(2..)).unwrap_err();
        assert_eq!(err.to_string(), "unsupported Connect stream flags: 0x4");

        let mut oversized = BytesMut::with_capacity(ENVELOPE_BYTES);
        oversized.put_u8(0);
        oversized.put_u32(u32::try_from(STREAM_PAYLOAD_LIMIT + 1).unwrap());
        let err = FrameDecoder::new().push(oversized.freeze()).unwrap_err();
        assert_eq!(err.to_string(), "Connect stream frame exceeds size limit");
    }
}
