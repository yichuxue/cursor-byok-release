//! Canonical conversation roles, content parts, and tool payloads.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolCallContent {
    pub index: usize,
    pub call_id: String,
    pub name: String,
    pub arguments: Value,
    /// Exact JSON text preserved when `raw_tool_call_args` carries a JSON
    /// object whose numbers (e.g. integers past 2^53 or > `u64::MAX`) would
    /// lose precision if re-serialized through `serde_json::Value` (`f64`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_arguments: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolResultContent {
    pub call_id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
    /// The parts as the provider sent them, kept only while a tool result is in
    /// flight within this process. `content` is the wire form, so a tool result
    /// that goes through serialize/deserialize comes back with this field empty
    /// rather than restored; nothing outside the in-flight path reads it.
    #[serde(skip)]
    pub provider_parts: Vec<ContentPart>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProviderReplayState {
    pub provider_kind: String,
    pub value: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        #[serde(with = "base64_bytes")]
        data: Vec<u8>,
    },
    File {
        mime_type: String,
        filename: Option<String>,
        #[serde(with = "base64_bytes")]
        data: Vec<u8>,
    },
}

mod base64_bytes {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(serde::de::Error::custom)
    }
}

/// Concatenates the text parts, skipping images and files. Provider adapters
/// and the plugin wire share this projection wherever a protocol has only one
/// text field per turn.
#[must_use]
pub fn joined_text(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } | ContentPart::File { .. } => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{ContentPart, ToolResultContent, joined_text};

    #[test]
    fn content_part_json_roundtrip_and_rejects_invalid_base64() {
        let parts = vec![
            ContentPart::Text {
                text: "summary".into(),
            },
            ContentPart::Image {
                mime_type: "image/png".into(),
                data: vec![0x89, b'P', b'N', b'G'],
            },
            ContentPart::File {
                mime_type: "application/pdf".into(),
                filename: Some("报告-2026.pdf".into()),
                data: vec![0x00, 0xff, 0x10],
            },
        ];
        let raw = serde_json::to_string(&parts).expect("serialize parts");
        assert_eq!(
            serde_json::from_str::<Value>(&raw).expect("parse wire json"),
            json!([
                { "type": "text", "text": "summary" },
                { "type": "image", "mime_type": "image/png", "data": "iVBORw==" },
                { "type": "file", "mime_type": "application/pdf", "filename": "报告-2026.pdf", "data": "AP8Q" },
            ])
        );
        let roundtrip: Vec<ContentPart> = serde_json::from_str(&raw).expect("deserialize parts");
        assert_eq!(roundtrip, parts);
        assert_eq!(joined_text(&roundtrip), "summary");

        for bad in [
            json!({ "type": "image", "mime_type": "image/png", "data": "not*base64" }),
            json!({ "type": "file", "mime_type": "application/pdf", "filename": "附件.pdf", "data": "ab=" }),
        ] {
            let err = serde_json::from_value::<ContentPart>(bad).expect_err("invalid base64");
            assert!(!err.to_string().contains("missing field"), "err: {err}");
        }
    }

    #[test]
    fn tool_result_skips_provider_parts_on_wire() {
        let original = ToolResultContent {
            call_id: "call_1".into(),
            name: "read_file".into(),
            content: "permission denied".into(),
            is_error: true,
            provider_parts: vec![ContentPart::Text {
                text: "in-process-secret".into(),
            }],
        };
        let raw = serde_json::to_string(&original).expect("serialize tool result");
        assert_eq!(
            serde_json::from_str::<Value>(&raw).expect("parse tool result"),
            json!({ "call_id": "call_1", "name": "read_file", "content": "permission denied", "is_error": true })
        );
        assert!(!raw.contains("in-process-secret"), "leaked wire: {raw}");

        let restored: ToolResultContent = serde_json::from_str(&raw).expect("deserialize result");
        assert_eq!(restored.call_id, "call_1");
        assert_eq!(restored.name, "read_file");
        assert_eq!(restored.content, "permission denied");
        assert!(restored.is_error, "is_error must survive roundtrip");
        assert_eq!(restored.provider_parts.len(), 0);

        let injected: ToolResultContent = serde_json::from_value(json!({
            "call_id": "call_2", "name": "stat", "content": "ok", "is_error": false,
            "provider_parts": [{ "type": "text", "text": "untrusted" }],
        }))
        .expect("deserialize wire result");
        assert_eq!(injected.content, "ok");
        assert!(!injected.is_error, "is_error=false must survive");
        assert_eq!(injected.provider_parts.len(), 0);
    }
}
