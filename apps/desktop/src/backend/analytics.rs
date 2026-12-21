//! Configures Cursor feature gates so agent-host chooses the local loop.

use axum::{
    body::Body,
    extract::Extension,
    http::{Request, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use prost::Message;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Error, Result,
    backend::proxy,
    loop_service::connect_frames::{encode_connect_frame, unwrap_unary_payload},
};

pub const BOOTSTRAP_STATSIG_PATH: &str = "/aiserver.v1.AnalyticsService/BootstrapStatsig";

const MAX_STATSIG_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateState {
    Enabled,
    Disabled,
}

impl GateState {
    const fn as_bool(self) -> bool {
        matches!(self, Self::Enabled)
    }

    const fn rule_id(self) -> &'static str {
        match self {
            Self::Enabled => "local_enabled",
            Self::Disabled => "local_disabled",
        }
    }
}

/// The gates Cursor and agent-host read to run turns on the local loop.
/// Each pair names a gate and the state forced for it.
const AGENT_GATES: [(&str, GateState); 5] = [
    ("nal_agent_retries", GateState::Enabled),
    ("agent_host_local_loop", GateState::Enabled),
    ("cursor_agent_host", GateState::Enabled),
    ("subagent_support_interrupt", GateState::Enabled),
    // Prevent Cursor 3.34+ from upgrading AgentService/Run to wss://api2.cursor.sh/agent/v1/run,
    // which would bypass HTTP-level routing when HTTP/2 is disabled.
    ("nal_websocket_client", GateState::Disabled),
];

#[derive(Clone, PartialEq, Message)]
struct BootstrapStatsigResponse {
    #[prost(string, tag = "1")]
    config: String,
    #[prost(uint64, tag = "2")]
    generated_at_ms: u64,
}

/// Patches Cursor's Statsig bootstrap so the agent-host gates choose the local loop,
/// falling back to a local bootstrap.
pub async fn bootstrap_statsig(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let format = super::ConnectFormat::from_headers(request.headers());
    match proxy::forward_buffered(&upstream, request).await {
        Ok(response) if response.status.is_success() => {
            let patched = match format {
                super::ConnectFormat::Json => patch_upstream_json(response),
                super::ConnectFormat::Proto => patch_upstream(response),
            };
            match patched {
                Ok(response) => Ok(response),
                Err(error) => {
                    tracing::warn!(%error, "Cursor Statsig bootstrap was invalid; using local bootstrap");
                    local_response(format)
                }
            }
        }
        Ok(response) => {
            tracing::warn!(status = %response.status, "Cursor Statsig bootstrap was rejected; using local bootstrap");
            local_response(format)
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor Statsig bootstrap was unavailable; using local bootstrap");
            local_response(format)
        }
    }
}

fn patch_upstream(mut response: proxy::BufferedResponse) -> Result<Response<Body>> {
    let (framed, payload) = unwrap_unary_payload(&response.body, MAX_STATSIG_DECOMPRESSED_BYTES)?;
    let mut message = BootstrapStatsigResponse::decode(payload.as_ref())?;
    let mut config = serde_json::from_str::<Value>(&message.config)?;
    configure_agent_gates(&mut config)?;
    message.config = serde_json::to_string(&config)?;
    let encoded = message.encode_to_vec();
    let body = if framed {
        response.headers.remove("connect-content-encoding");
        encode_connect_frame(0, &encoded)?
    } else {
        encoded.into()
    };
    Ok(response.with_body(body))
}

fn patch_upstream_json(response: proxy::BufferedResponse) -> Result<Response<Body>> {
    let body = patch_statsig_json_bytes(&response.body)?;
    Ok(response.with_body(body.into()))
}

fn patch_statsig_json_bytes(body: &[u8]) -> Result<Vec<u8>> {
    let mut envelope: Value = serde_json::from_slice(body)?;
    let raw_config = envelope
        .get("config")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Protocol("Statsig JSON bootstrap is missing config string".into()))?;
    let mut config = serde_json::from_str::<Value>(raw_config)?;
    configure_agent_gates(&mut config)?;
    if let Some(root) = envelope.as_object_mut() {
        root.insert(
            "config".into(),
            Value::String(serde_json::to_string(&config)?),
        );
    }
    Ok(serde_json::to_vec(&envelope)?)
}

fn local_response(format: super::ConnectFormat) -> Result<Response<Body>> {
    let generated_at_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default();
    let mut config = json!({
        "feature_gates": {},
        "dynamic_configs": {},
        "layer_configs": {},
        "user": {
            "userID": "local_ultra",
            "customIDs": { "localUserID": "local_ultra" }
        },
        "has_updates": true,
        // Cursor names this hash "djb2" and computes `hash * 31 + charCode`
        // in decimal. Declaring it keeps hashed lookups working on the local
        // bootstrap path while canonical plaintext names remain published too.
        "hash_used": "djb2",
        "sdkParams": {
            "stableID": "local_ultra",
            "disableDiagnosticsLogging": true
        },
        "time": generated_at_ms
    });
    configure_agent_gates(&mut config)?;
    let config_str = serde_json::to_string(&config)?;
    match format {
        super::ConnectFormat::Json => super::json_response(&json!({
            "config": config_str,
            "generatedAtMs": generated_at_ms.to_string(),
        })),
        super::ConnectFormat::Proto => {
            let message = BootstrapStatsigResponse {
                config: config_str,
                generated_at_ms,
            };
            Ok(super::proto_response(&message))
        }
    }
}

fn configure_agent_gates(config: &mut Value) -> Result<()> {
    let overrides = AGENT_GATES.map(|(name, enabled)| {
        let hashed = statsig_key(config, name);
        let keys = if hashed == name {
            vec![name.to_owned()]
        } else {
            vec![name.to_owned(), hashed]
        };
        (keys, enabled)
    });
    let root = config
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig bootstrap config must be an object".into()))?;
    let gates = root
        .entry("feature_gates")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig feature_gates must be an object".into()))?;
    for (keys, enabled) in overrides {
        for key in keys {
            gates.insert(key.clone(), feature_gate(&key, enabled));
        }
    }
    Ok(())
}

fn statsig_key(config: &Value, name: &str) -> String {
    match config.get("hash_used").and_then(Value::as_str) {
        Some("djb2") => djb2(name),
        // Statsig initialize payloads default to sha256 when `hash_used` is omitted.
        Some("sha256") | None => STANDARD.encode(Sha256::digest(name.as_bytes())),
        // `Some("none")` or any unrecognized hash mode falls back to plaintext.
        _ => name.to_owned(),
    }
}

fn djb2(value: &str) -> String {
    value
        .encode_utf16()
        .fold(0_u32, |hash, character| {
            hash.wrapping_mul(31).wrapping_add(u32::from(character))
        })
        .to_string()
}

fn feature_gate(name: &str, state: GateState) -> Value {
    let rule = state.rule_id();
    json!({
        "name": name,
        "value": state.as_bool(),
        "rule_id": rule,
        "ruleID": rule,
        "group_name": rule,
        "groupName": rule,
        "secondary_exposures": [],
        "secondaryExposures": [],
        "undelegated_secondary_exposures": [],
        "undelegatedSecondaryExposures": [],
        "is_device_based": false,
        "isDeviceBased": false,
        "id_type": "userID",
        "idType": "userID"
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use axum::http::{HeaderMap, HeaderValue, StatusCode};
    use flate2::{Compression, write::GzEncoder};

    use super::*;
    use crate::loop_service::connect_frames::COMPRESSION_FLAG;

    #[test]
    fn configure_agent_gates_sets_all_five_gates_across_hash_modes() {
        let mut plain = json!({ "feature_gates": {}, "hash_used": "none" });
        configure_agent_gates(&mut plain).unwrap();
        assert_eq!(plain["feature_gates"]["nal_agent_retries"]["value"], true);
        assert_eq!(
            plain["feature_gates"]["agent_host_local_loop"]["value"],
            true
        );
        assert_eq!(plain["feature_gates"]["cursor_agent_host"]["value"], true);
        assert_eq!(
            plain["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
        assert_eq!(
            plain["feature_gates"]["nal_websocket_client"]["value"],
            false
        );
        assert_eq!(
            plain["feature_gates"]["nal_websocket_client"]["rule_id"],
            "local_disabled"
        );

        let mut hashed = json!({ "feature_gates": {}, "hash_used": "djb2" });
        configure_agent_gates(&mut hashed).unwrap();
        for (name, expected) in AGENT_GATES {
            let key = djb2(name);
            assert_eq!(hashed["feature_gates"][name]["value"], expected.as_bool());
            assert_eq!(hashed["feature_gates"][&key]["value"], expected.as_bool());
        }

        // Omitted `hash_used` defaults to sha256 per Statsig spec and still emits plaintext.
        let mut omitted = json!({ "feature_gates": {} });
        configure_agent_gates(&mut omitted).unwrap();
        for (name, expected) in AGENT_GATES {
            let sha_key = STANDARD.encode(Sha256::digest(name.as_bytes()));
            assert_eq!(omitted["feature_gates"][name]["value"], expected.as_bool());
            assert_eq!(
                omitted["feature_gates"][&sha_key]["value"],
                expected.as_bool()
            );
        }
    }

    #[test]
    fn djb2_matches_cursor_statsig_keys() {
        assert_eq!(djb2("nal_agent_retries"), "101914982");
        assert_eq!(djb2("agent_host_local_loop"), "1967931573");
    }

    #[test]
    fn json_bootstrap_patches_config_and_keeps_envelope_fields() {
        let raw = serde_json::to_vec(&json!({
            "config": serde_json::to_string(&json!({
                "feature_gates": {},
                "hash_used": "none"
            })).unwrap(),
            "generatedAtMs": "123456"
        }))
        .unwrap();
        let patched = patch_statsig_json_bytes(&raw).unwrap();
        let envelope: Value = serde_json::from_slice(&patched).unwrap();
        assert_eq!(envelope["generatedAtMs"], "123456");
        let inner: Value = serde_json::from_str(envelope["config"].as_str().unwrap()).unwrap();
        assert_eq!(
            inner["feature_gates"]["agent_host_local_loop"]["value"],
            true
        );
        assert_eq!(
            inner["feature_gates"]["nal_websocket_client"]["value"],
            false
        );
        assert_eq!(
            inner["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
    }

    #[tokio::test]
    async fn patch_upstream_handles_gzip_framed_proto_and_clears_encoding_header() {
        let message = BootstrapStatsigResponse {
            config: serde_json::to_string(&json!({
                "feature_gates": {}
            }))
            .unwrap(),
            generated_at_ms: 42,
        };
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&message.encode_to_vec()).unwrap();
        let compressed = encoder.finish().unwrap();
        let framed = encode_connect_frame(COMPRESSION_FLAG, &compressed).unwrap();

        let mut headers = HeaderMap::new();
        headers.insert("connect-content-encoding", HeaderValue::from_static("gzip"));
        let upstream = proxy::BufferedResponse {
            status: StatusCode::OK,
            headers,
            body: framed,
        };
        let response = patch_upstream(upstream).unwrap();
        assert!(response.headers().get("connect-content-encoding").is_none());
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let (is_framed, payload) = unwrap_unary_payload(&body, 1024 * 1024).unwrap();
        assert!(is_framed);
        let decoded = BootstrapStatsigResponse::decode(payload.as_ref()).unwrap();
        let inner: Value = serde_json::from_str(&decoded.config).unwrap();
        let sha_ws = STANDARD.encode(Sha256::digest(b"nal_websocket_client"));
        assert_eq!(inner["feature_gates"][&sha_ws]["value"], false);
        assert_eq!(
            inner["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
    }
}
