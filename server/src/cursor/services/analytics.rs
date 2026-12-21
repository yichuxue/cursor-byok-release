//! Configures Cursor feature gates for the backend Agent protocol.
use axum::{
    body::{Body, Bytes},
    extract::Extension,
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::{BufMut, BytesMut};
use prost::Message;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{api::cursor::proxy, Error, Result};

pub const BOOTSTRAP_STATSIG_PATH: &str = "/aiserver.v1.AnalyticsService/BootstrapStatsig";
const AGENT_GATES: [(&str, bool); 4] = [
    ("nal_agent_retries", true),
    ("agent_host_local_loop", true),
    ("subagent_support_interrupt", true),
    // Prevent Cursor 3.34+ from upgrading AgentService/Run to wss://api2.cursor.sh/agent/v1/run,
    // which would bypass HTTP-level routing when HTTP/2 is disabled.
    ("nal_websocket_client", false),
];

#[derive(Clone, PartialEq, Message)]
struct BootstrapStatsigResponse {
    #[prost(string, tag = "1")]
    config: String,
    #[prost(uint64, tag = "2")]
    generated_at_ms: u64,
}

pub async fn bootstrap_statsig(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    match proxy::forward_buffered(&upstream, request).await {
        Ok(response) if response.status.is_success() => match patch_upstream(response) {
            Ok(response) => Ok(response),
            Err(error) => {
                tracing::warn!(%error, "Cursor Statsig bootstrap was invalid; using local bootstrap");
                local_response()
            }
        },
        Ok(response) => {
            tracing::warn!(status = %response.status, "Cursor Statsig bootstrap was rejected; using local bootstrap");
            local_response()
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor Statsig bootstrap was unavailable; using local bootstrap");
            local_response()
        }
    }
}

fn patch_upstream(response: proxy::BufferedResponse) -> Result<Response<Body>> {
    let (framed, payload) = unary_payload(&response.body)?;
    let mut message = BootstrapStatsigResponse::decode(payload)?;
    let mut config = serde_json::from_str::<Value>(&message.config)?;
    configure_agent_gates(&mut config)?;
    message.config = serde_json::to_string(&config)?;
    Ok(response.with_body(encode_unary(&message, framed)))
}

fn local_response() -> Result<Response<Body>> {
    let generated_at_ms =
        u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
            .unwrap_or(0);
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
        // in decimal. Declaring it keeps Molten's hashed lookups working on
        // the local bootstrap path while canonical names remain published too.
        "hash_used": "djb2",
        "sdkParams": {
            "stableID": "local_ultra",
            "disableDiagnosticsLogging": true
        },
        "time": generated_at_ms
    });
    configure_agent_gates(&mut config)?;
    let message = BootstrapStatsigResponse {
        config: serde_json::to_string(&config)?,
        generated_at_ms,
    };
    let body = message.encode_to_vec();
    let length = body.len();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        length
            .to_string()
            .parse()
            .expect("body length is a valid header value"),
    );
    Ok(response)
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
        Some("none") => name.to_owned(),
        // Statsig initialize payloads default to sha256 when `hash_used` is omitted.
        Some("sha256") | None => STANDARD.encode(Sha256::digest(name.as_bytes())),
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

fn feature_gate(name: &str, enabled: bool) -> Value {
    let rule = if enabled {
        "local_enabled"
    } else {
        "local_disabled"
    };
    json!({
        "name": name,
        "value": enabled,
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

fn unary_payload(body: &Bytes) -> Result<(bool, &[u8])> {
    if body.len() < 5 {
        return Ok((false, body));
    }
    let flags = body[0];
    let length = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
    if length != body.len() - 5 {
        return Ok((false, body));
    }
    if flags != 0 {
        return Err(Error::Protocol(format!(
            "cannot patch compressed or terminal Statsig frame: flags={flags}"
        )));
    }
    Ok((true, &body[5..]))
}

fn encode_unary(message: &impl Message, framed: bool) -> Bytes {
    let payload = message.encode_to_vec();
    if !framed {
        return Bytes::from(payload);
    }
    let mut output = BytesMut::with_capacity(5 + payload.len());
    output.put_u8(0);
    output.put_u32(payload.len() as u32);
    output.extend_from_slice(&payload);
    output.freeze()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configure_agent_gates_enables_local_loop_retries_and_subagent_interrupt() {
        let mut plain = json!({
            "hash_used": "none",
            "feature_gates": {}
        });
        configure_agent_gates(&mut plain).unwrap();
        assert_eq!(plain["feature_gates"]["nal_agent_retries"]["value"], true);
        assert_eq!(
            plain["feature_gates"]["agent_host_local_loop"]["value"],
            true
        );
        assert_eq!(
            plain["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
        assert_eq!(
            plain["feature_gates"]["nal_websocket_client"]["value"],
            false
        );

        let mut hashed = json!({
            "hash_used": "djb2",
            "feature_gates": {}
        });
        configure_agent_gates(&mut hashed).unwrap();
        let interrupt_key = djb2("subagent_support_interrupt");
        assert_eq!(hashed["feature_gates"][&interrupt_key]["value"], true);
        assert_eq!(
            hashed["feature_gates"]["subagent_support_interrupt"]["value"],
            true
        );
        assert_eq!(
            hashed["feature_gates"][&djb2("nal_agent_retries")]["value"],
            true
        );
        assert_eq!(
            hashed["feature_gates"][&djb2("agent_host_local_loop")]["value"],
            true
        );
        assert_eq!(
            hashed["feature_gates"][&djb2("nal_websocket_client")]["value"],
            false
        );
        assert_eq!(
            hashed["feature_gates"]["nal_websocket_client"]["value"],
            false
        );

        let mut default_sha256 = json!({
            "feature_gates": {}
        });
        configure_agent_gates(&mut default_sha256).unwrap();
        let sha256_ws_key = STANDARD.encode(Sha256::digest(b"nal_websocket_client"));
        assert_eq!(
            default_sha256["feature_gates"][&sha256_ws_key]["value"],
            false
        );
        assert_eq!(
            default_sha256["feature_gates"]["nal_websocket_client"]["value"],
            false
        );
    }

    #[test]
    fn djb2_matches_cursor_statsig_keys() {
        assert_eq!(djb2("nal_agent_retries"), "101914982");
        assert_eq!(djb2("agent_host_local_loop"), "1967931573");
    }
}
