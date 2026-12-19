//! Encodes and decodes Connect protocol frames.
use bytes::{BufMut, Bytes, BytesMut};
use prost::Message;
use serde::Serialize;

use crate::{Error, Result};

pub const END_STREAM_FLAG: u8 = 0x02;
pub const COMPRESSION_FLAG: u8 = 0x01;
const STREAM_PAYLOAD_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectCode {
    Canceled,
    InvalidArgument,
    NotFound,
    Unimplemented,
    Unavailable,
    Internal,
}

impl ConnectCode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Canceled => "canceled",
            Self::InvalidArgument => "invalid_argument",
            Self::NotFound => "not_found",
            Self::Unimplemented => "unimplemented",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConnectErrorDetail {
    #[serde(rename = "type")]
    pub type_name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectStreamError {
    pub code: ConnectCode,
    pub message: String,
    pub details: Vec<ConnectErrorDetail>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndStream {
    Success,
    Error,
}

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
    if !error
        .get("code")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|code| !code.trim().is_empty())
        || error.get("message").is_some_and(|value| !value.is_string())
        || error.get("details").is_some_and(|value| !value.is_array())
    {
        return Err(invalid());
    }
    Ok(EndStream::Error)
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

fn details_are_empty(details: &&[ConnectErrorDetail]) -> bool {
    details.is_empty()
}

pub fn encode_message<M: Message>(message: &M) -> Result<Bytes> {
    let len = message.encoded_len();
    let mut output = BytesMut::with_capacity(5 + len);
    output.put_u8(0);
    output.put_u32(len as u32);
    message.encode(&mut output)?;
    Ok(output.freeze())
}

pub fn encode_end_stream() -> Bytes {
    encode_end_stream_payload(b"{}")
}

pub fn encode_error_end_stream(error: &ConnectStreamError) -> Result<Bytes> {
    let payload = serde_json::to_vec(&EndStreamResponse {
        error: WireError {
            code: error.code.as_str(),
            message: &error.message,
            details: &error.details,
        },
    })?;
    Ok(encode_end_stream_payload(&payload))
}

fn encode_end_stream_payload(payload: &[u8]) -> Bytes {
    let mut output = BytesMut::with_capacity(5 + payload.len());
    output.put_u8(END_STREAM_FLAG);
    output.put_u32(payload.len() as u32);
    output.extend_from_slice(payload);
    output.freeze()
}

pub fn decode_unary<M: Message + Default>(body: &[u8]) -> Result<M> {
    decode_unary_limited(body, usize::MAX)
}

pub(crate) fn decode_unary_limited<M: Message + Default>(
    mut body: &[u8],
    limit: usize,
) -> Result<M> {
    if body.len() >= 5 {
        let flags = body[0];
        let length = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        if flags & END_STREAM_FLAG == 0 && length == body.len() - 5 {
            match flags {
                0 => body = &body[5..],
                COMPRESSION_FLAG => return Ok(M::decode(decode_gzip(&body[5..], limit)?)?),
                _ => {
                    return Err(Error::Protocol(format!(
                        "unsupported Connect unary flags: {flags:#x}"
                    )))
                }
            }
        }
    }
    if body.len() > limit {
        return Err(Error::Protocol("Connect payload exceeds size limit".into()));
    }
    Ok(M::decode(body)?)
}

pub fn decode_frames(mut body: &[u8]) -> Result<Vec<(u8, Bytes)>> {
    let mut frames = Vec::new();
    while !body.is_empty() {
        if body.len() < 5 {
            return Err(Error::Protocol("truncated Connect envelope".into()));
        }
        let flags = body[0];
        let length = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        body = &body[5..];
        if body.len() < length {
            return Err(Error::Protocol("truncated Connect payload".into()));
        }
        frames.push((flags, Bytes::copy_from_slice(&body[..length])));
        body = &body[length..];
    }
    Ok(frames)
}

/// Incrementally decodes Connect stream frames across arbitrary read boundaries.
/// Wire and decoded payloads are individually capped at 8 MiB. Discard on error.
pub struct FrameDecoder {
    buf: BytesMut,
    limit: usize,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self {
            buf: BytesMut::new(),
            limit: STREAM_PAYLOAD_LIMIT,
        }
    }

    /// Returns `(flags, payload, original_envelope)` for each complete frame.
    pub fn push(&mut self, mut chunk: Bytes) -> Result<Vec<(u8, Bytes, Bytes)>> {
        let mut out = Vec::new();
        while !chunk.is_empty() {
            let header = if self.buf.is_empty() && chunk.len() >= 5 {
                &chunk[..5]
            } else {
                let missing = 5usize.saturating_sub(self.buf.len());
                self.buf
                    .extend_from_slice(&chunk.split_to(missing.min(chunk.len())));
                if self.buf.len() < 5 {
                    break;
                }
                &self.buf[..5]
            };
            let flags = header[0];
            if flags & !(END_STREAM_FLAG | COMPRESSION_FLAG) != 0 {
                return Err(Error::Protocol(format!(
                    "unsupported Connect stream flags: {flags:#x}"
                )));
            }
            let length = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
            if length > self.limit {
                return Err(Error::Protocol(
                    "Connect stream frame exceeds size limit".into(),
                ));
            }
            let size = 5 + length;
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
            let payload = envelope.slice(5..);
            out.push((flags, payload, envelope));
        }
        Ok(out)
    }

    /// Checks frame boundaries at EOF. The stream owner verifies terminal events.
    pub fn finish(&self) -> Result<()> {
        match self.buf.len() {
            0 => Ok(()),
            1..=4 => Err(Error::Protocol("truncated Connect envelope".into())),
            _ => Err(Error::Protocol("truncated Connect payload".into())),
        }
    }

    /// Decodes a payload returned by `push`, applying the same limit after inflation.
    pub fn decode_payload(&self, flags: u8, payload: Bytes) -> Result<Bytes> {
        if flags & COMPRESSION_FLAG == 0 {
            return Ok(payload);
        }
        decode_gzip(&payload, self.limit)
    }
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

pub fn decompress_payload(flags: u8, payload: Bytes) -> Result<Bytes> {
    decompress_payload_limited(flags, payload, usize::MAX)
}

pub(crate) fn decompress_payload_limited(flags: u8, payload: Bytes, limit: usize) -> Result<Bytes> {
    if flags & COMPRESSION_FLAG == 0 {
        return Ok(payload);
    }
    decode_gzip(&payload, limit)
}

fn decode_gzip(payload: &[u8], limit: usize) -> Result<Bytes> {
    use flate2::read::MultiGzDecoder;
    use std::io::Read;
    let mut decoded = Vec::new();
    MultiGzDecoder::new(payload)
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut decoded)
        .map_err(|error| Error::Protocol(format!("gzip decompress failed: {error}")))?;
    if decoded.len() > limit {
        return Err(Error::Protocol("Connect payload exceeds size limit".into()));
    }
    Ok(Bytes::from(decoded))
}

#[cfg(test)]
mod streaming_tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use prost::Message;
    use std::io::Write;

    #[derive(Clone, PartialEq, Message)]
    struct Tiny {
        #[prost(string, tag = "1")]
        value: String,
    }

    #[test]
    fn end_stream_accepts_metadata_and_errors_but_not_malformed_results() {
        assert_eq!(
            decode_end_stream(br#"{"metadata":{"key":["value"]}}"#).unwrap(),
            EndStream::Success
        );
        assert_eq!(
            decode_end_stream(br#"{"error":{"code":"resource_exhausted"}}"#).unwrap(),
            EndStream::Error
        );
        for invalid in [
            "[]",
            "null",
            "{}{}",
            r#"{"metadata":"private"}"#,
            r#"{"metadata":{"key":[1]}}"#,
            r#"{"error":null}"#,
            r#"{"error":{"message":"private"}}"#,
            r#"{"error":{"code":"  "}}"#,
            r#"{"error":{"code":"unknown","message":false}}"#,
            r#"{"error":{"code":"unknown","details":"private"}}"#,
        ] {
            assert_eq!(
                decode_end_stream(invalid.as_bytes())
                    .unwrap_err()
                    .to_string(),
                "protocol error: invalid Connect end stream"
            );
        }
    }

    #[test]
    fn frame_decoder_reassembles_split_frames() {
        let frame = encode_message(&Tiny {
            value: "hello".into(),
        })
        .unwrap();
        let mid = frame.len() / 2;
        let mut decoder = FrameDecoder::new();
        assert!(decoder.push(frame.slice(..mid)).unwrap().is_empty());
        let frames = decoder.push(frame.slice(mid..)).unwrap();
        assert_eq!(frames.len(), 1);
        let decoded: Tiny =
            Message::decode(decompress_payload(frames[0].0, frames[0].1.clone()).unwrap()).unwrap();
        assert_eq!(decoded.value, "hello");
    }

    #[test]
    fn rejects_oversized_stream_frames_when_the_header_arrives() {
        let mut decoder = FrameDecoder::new();
        let mut header = BytesMut::from(&[0, 0xff, 0xff, 0xff, 0xff][..]);
        assert!(decoder
            .push(header.split_to(4).freeze())
            .unwrap()
            .is_empty());
        header.extend_from_slice(&[0; 4096]);
        let error = decoder.push(header.freeze()).unwrap_err();
        assert!(error.to_string().contains("size limit"));
        assert!(decoder.buf.len() <= 5);
    }

    #[test]
    fn every_split_preserves_empty_frames_and_limits_each_payload_separately() {
        let empty = encode_message(&Tiny::default()).unwrap();
        let data = encode_message(&Tiny { value: "ok".into() }).unwrap();
        let end = encode_end_stream();
        let source = Bytes::from([&empty[..], &data, &end].concat());
        for width in 1..=source.len() {
            let mut decoder = FrameDecoder {
                limit: data.len() - 5,
                ..Default::default()
            };
            let mut frames = Vec::new();
            for chunk in source.chunks(width) {
                frames.extend(decoder.push(Bytes::copy_from_slice(chunk)).unwrap());
                assert!(decoder.push(Bytes::new()).unwrap().is_empty());
            }
            decoder.finish().unwrap();
            assert_eq!(frames.len(), 3);
            for ((flags, payload, envelope), expected) in
                frames.into_iter().zip([&empty, &data, &end])
            {
                assert_eq!(flags, expected[0]);
                assert_eq!(payload, expected.slice(5..));
                assert_eq!(&envelope, expected);
            }
        }
    }

    #[test]
    fn eof_distinguishes_partial_headers_from_partial_payloads() {
        let frame = encode_message(&Tiny {
            value: "hello".into(),
        })
        .unwrap();
        for length in 1..frame.len() {
            let mut decoder = FrameDecoder::new();
            let chunk = Bytes::from([&frame[..], &frame[..length]].concat());
            assert_eq!(decoder.push(chunk).unwrap().len(), 1);
            let error = decoder.finish().unwrap_err();
            let expected = if length < 5 {
                "truncated Connect envelope"
            } else {
                "truncated Connect payload"
            };
            assert!(error.to_string().contains(expected));
        }
        let invalid = Bytes::from_static(&[0x04, 0, 0, 0, 0]);
        assert!(FrameDecoder::new().push(invalid).is_err());
    }

    #[test]
    fn compressed_members_share_one_decoded_size_limit_and_must_be_complete() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&[42; 128]).unwrap();
        let compressed = Bytes::from(encoder.finish().unwrap());
        let decoder = FrameDecoder {
            limit: 128,
            ..Default::default()
        };
        let decode = |payload| decoder.decode_payload(COMPRESSION_FLAG, payload);
        assert_eq!(decode(compressed.clone()).unwrap().len(), 128);
        assert!(decode(compressed.slice(..compressed.len() - 1)).is_err());
        let two_members = Bytes::from([&compressed[..], &compressed].concat());
        assert!(two_members.len() < 128);
        let error = decode(two_members).unwrap_err();
        assert!(error.to_string().contains("size limit"));
    }

    #[test]
    fn decompresses_gzip_connect_payload() {
        let inner = encode_message(&Tiny { value: "gz".into() }).unwrap();
        let payload = inner.slice(5..);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&payload).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut envelope = BytesMut::with_capacity(5 + compressed.len());
        envelope.put_u8(COMPRESSION_FLAG);
        envelope.put_u32(compressed.len() as u32);
        envelope.extend_from_slice(&compressed);
        let frame = envelope.freeze();
        let flags = frame[0];
        let body = frame.slice(5..);
        let raw = decompress_payload(flags, body).unwrap();
        let decoded: Tiny = Message::decode(raw).unwrap();
        assert_eq!(decoded.value, "gz");
        let unary: Tiny = decode_unary(&frame).unwrap();
        assert_eq!(unary.value, "gz");
        for body in [&payload[..], &inner, &frame] {
            let exact: Tiny = decode_unary_limited(body, payload.len()).unwrap();
            assert_eq!(exact, unary);
            assert!(decode_unary_limited::<Tiny>(body, payload.len() - 1).is_err());
        }
    }

    #[test]
    fn decode_unary_rejects_unknown_envelope_flags_cleanly() {
        let mut envelope = BytesMut::from(&[0x04, 0, 0, 0, 2, 0x0a, 0x00][..]);
        let frame = envelope.split().freeze();
        let err = decode_unary::<Tiny>(&frame).unwrap_err();
        assert!(err.to_string().contains("unsupported Connect unary flags"));
    }
}
