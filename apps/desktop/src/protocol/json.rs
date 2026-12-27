//! Converts protobuf Value/Struct to JSON.
//!
//! Protobuf numbers are f64. JSON schema constraints such as `minItems` must
//! be integers, so exact integer-valued floats are emitted as JSON integers
//! when they fit in `u64` / `i64` without saturating.

use prost_types::{Struct, Value as ProtoValue, value::Kind};
use serde_json::Value;

pub(crate) fn prost_json(value: &ProtoValue) -> Value {
    match value.kind.as_ref() {
        None | Some(Kind::NullValue(_)) => Value::Null,
        Some(Kind::NumberValue(value)) => json_number(*value),
        Some(Kind::StringValue(value)) => Value::String(value.clone()),
        Some(Kind::BoolValue(value)) => Value::Bool(*value),
        Some(Kind::StructValue(value)) => prost_struct(value),
        Some(Kind::ListValue(value)) => Value::Array(value.values.iter().map(prost_json).collect()),
    }
}

pub(crate) fn prost_struct(value: &Struct) -> Value {
    Value::Object(
        value
            .fields
            .iter()
            .map(|(key, value)| (key.clone(), prost_json(value)))
            .collect(),
    )
}

/// JSON object text → `google.protobuf.Struct`, returning `None` when the text
/// is not a JSON object or any raw number token cannot survive an `f64`
/// round-trip (such as integers past 2^53 or > `u64::MAX` that `serde_json`
/// without `arbitrary_precision` would round before `Value` inspection).
pub(crate) fn try_json_struct_from_str(raw: &str) -> Option<Struct> {
    let value = serde_json::from_str::<Value>(raw).ok()?;
    if !value.is_object() || !all_raw_numbers_lossless(raw) {
        return None;
    }
    try_json_struct(&value)
}

fn try_json_struct(value: &Value) -> Option<Struct> {
    let Value::Object(object) = value else {
        return None;
    };
    let mut fields = std::collections::BTreeMap::new();
    for (key, value) in object {
        fields.insert(key.clone(), try_json_value(value)?);
    }
    Some(Struct { fields })
}

fn all_raw_numbers_lossless(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                index += 1;
                while index < bytes.len() {
                    match bytes[index] {
                        b'\\' => index += 2,
                        b'"' => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && matches!(bytes[index], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                {
                    index += 1;
                }
                if !raw_number_is_lossless(&raw[start..index]) {
                    return false;
                }
            }
            _ => index += 1,
        }
    }
    true
}

/// 2^53: largest integer magnitude guaranteed to stay exact in IEEE-754 `f64`.
const MAX_SAFE_STRUCT_INT: i64 = 1 << 53;

fn raw_number_is_lossless(token: &str) -> bool {
    if token.contains(['.', 'e', 'E']) {
        token.parse::<f64>().is_ok_and(f64::is_finite)
    } else {
        token
            .parse::<i64>()
            .is_ok_and(|int| (-MAX_SAFE_STRUCT_INT..=MAX_SAFE_STRUCT_INT).contains(&int))
    }
}

fn try_json_value(value: &Value) -> Option<ProtoValue> {
    let kind = match value {
        Value::Null => Kind::NullValue(0),
        Value::Bool(value) => Kind::BoolValue(*value),
        Value::Number(number) => Kind::NumberValue(lossless_f64(number)?),
        Value::String(value) => Kind::StringValue(value.clone()),
        Value::Array(values) => Kind::ListValue(prost_types::ListValue {
            values: values
                .iter()
                .map(try_json_value)
                .collect::<Option<Vec<_>>>()?,
        }),
        Value::Object(_) => Kind::StructValue(try_json_struct(value)?),
    };
    Some(ProtoValue { kind: Some(kind) })
}

fn lossless_f64(number: &serde_json::Number) -> Option<f64> {
    let float = number.as_f64().filter(|float| float.is_finite())?;
    if let Some(int) = number.as_u64() {
        return (crate::saturating::integral_u64(float) == Some(int)).then_some(float);
    }
    if let Some(int) = number.as_i64() {
        return (integral_i64(float) == Some(int)).then_some(float);
    }
    Some(float)
}

fn json_number(value: f64) -> Value {
    if let Some(int_value) = crate::saturating::integral_u64(value) {
        return Value::from(int_value);
    }
    if let Some(int_value) = integral_i64(value) {
        return Value::from(int_value);
    }
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// -2^63 and 2^63: `i64`'s range. Exactly representable.
const I64_MIN_LIMIT: f64 = -9_223_372_036_854_775_808.0;
const I64_MAX_LIMIT: f64 = 9_223_372_036_854_775_808.0;

/// Whether `value` is finite with no fractional part. Compares bit patterns
/// instead of the value so the check is exact and `-0.0` counts as integral.
fn is_integral(value: f64) -> bool {
    value.is_finite() && value.trunc().to_bits() == value.to_bits()
}

/// Integral `f64` inside `i64`'s range is exactly representable as `i64`.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "range-checked to [-2^63, 2^63) and integral, so the cast is exact"
)]
fn integral_i64(value: f64) -> Option<i64> {
    if is_integral(value) && (I64_MIN_LIMIT..I64_MAX_LIMIT).contains(&value) {
        Some(value as i64)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_protobuf_integers_serialize_as_json_integers() {
        let value = prost_json(&ProtoValue {
            kind: Some(Kind::NumberValue(2.0)),
        });
        assert_eq!(value, serde_json::json!(2));
        assert_eq!(serde_json::to_string(&value).unwrap(), "2");
    }

    #[test]
    fn non_integer_protobuf_numbers_remain_json_floats() {
        let value = prost_json(&ProtoValue {
            kind: Some(Kind::NumberValue(2.5)),
        });
        assert_eq!(value, serde_json::json!(2.5));
        assert_eq!(serde_json::to_string(&value).unwrap(), "2.5");
    }

    #[test]
    fn try_json_struct_rejects_lossy_nested_integers_and_accepts_exact_values() {
        let exact = serde_json::json!({
            "id": 42,
            "ratio": 0.5,
            "label": "18446744073709551617",
            "nested": { "items": [-9_007_199_254_740_992_i64, 9_007_199_254_740_992_u64] }
        });
        let structured = try_json_struct_from_str(&exact.to_string())
            .expect("safe numbers and digit strings must convert");
        assert_eq!(prost_struct(&structured), exact);

        assert!(
            try_json_struct_from_str(r#"{"nested":{"items":[9007199254740993]}}"#).is_none(),
            "nested u64 past 2^53 must be rejected"
        );
        assert!(
            try_json_struct_from_str(r#"{"id":-9007199254740993}"#).is_none(),
            "negative integer past -2^53 must be rejected"
        );
        assert!(
            try_json_struct_from_str(r#"{"id":18446744073709551617}"#).is_none(),
            "integer past u64::MAX must be rejected before Value rounds to f64"
        );
    }

    #[test]
    fn try_json_struct_skips_escaped_strings_and_keys_and_round_trips_safe_numbers() {
        let raw = concat!(
            "{",
            r#""key\"18446744073709551617\\":"prefix \\\"9007199254740993\\\" \\\\","#,
            r#""tail\\":"\"-9223372036854775809\"","#,
            r#""bounds":[0,-9007199254740992,9007199254740992],"#,
            r#""decimals":{"neg":-12.75,"sci":2.5E-1,"pos_exp":1.5e+0}"#,
            "}",
        );
        let expected = serde_json::json!({
            "key\"18446744073709551617\\": "prefix \\\"9007199254740993\\\" \\\\",
            "tail\\": "\"-9223372036854775809\"",
            "bounds": [0, -9_007_199_254_740_992_i64, 9_007_199_254_740_992_u64],
            "decimals": { "neg": -12.75, "sci": 0.25, "pos_exp": 1.5 }
        });
        let structured = try_json_struct_from_str(raw)
            .expect("escaped digit strings, keys, safe integers, and finite decimals must convert");
        assert_eq!(
            prost_struct(&structured),
            expected,
            "safe numbers and escaped strings must round-trip without loss"
        );
    }

    #[test]
    fn try_json_struct_rejects_lossy_numbers_after_escaped_strings_and_non_objects() {
        let rejected = [
            (
                "nested u64 past 2^53 after escaped backslash and quote",
                r#"{"k\\":"v \\\"18446744073709551617\\\" \\","nested":{"big":9007199254740993}}"#,
            ),
            (
                "nested u64 overflow after escaped key",
                r#"{"k\"9007199254740993\"\\":"ok\\","nested":{"items":[18446744073709551617]}}"#,
            ),
            (
                "nested negative past -2^53 after escaped string",
                r#"{"tail\\":"\"-9007199254740993\"","nested":{"neg":-9007199254740993}}"#,
            ),
            (
                "nested negative below i64::MIN after escaped key",
                r#"{"tail\\":"ok","nested":{"underflow":-9223372036854775809}}"#,
            ),
            ("non-finite float overflow", r#"{"inf":1e309}"#),
            ("json array", "[1,2]"),
            ("json string", r#""hello""#),
            ("json number", "42"),
            ("json bool", "true"),
            ("json null", "null"),
            ("empty input", ""),
        ];

        for (label, payload) in rejected {
            assert!(
                try_json_struct_from_str(payload).is_none(),
                "{label} must be rejected: {payload}"
            );
        }
    }
}
