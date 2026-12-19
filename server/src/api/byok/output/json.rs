use std::fmt;

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

pub(super) fn valid_object(text: &str) -> bool {
    let mut parser = serde_json::Deserializer::from_str(text);
    parser.deserialize_map(CheckedValue).is_ok() && parser.end().is_ok()
}

struct CheckedValue;

impl<'de> Deserialize<'de> for CheckedValue {
    fn deserialize<Decoder: Deserializer<'de>>(decoder: Decoder) -> Result<Self, Decoder::Error> {
        decoder.deserialize_any(Self)
    }
}

impl<'de> Visitor<'de> for CheckedValue {
    type Value = Self;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_map<Map: MapAccess<'de>>(self, mut map: Map) -> Result<Self, Map::Error> {
        while map.next_entry::<Self, Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_seq<Seq: SeqAccess<'de>>(self, mut seq: Seq) -> Result<Self, Seq::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_unit<Error>(self) -> Result<Self, Error> {
        Ok(self)
    }

    fn visit_bool<Error>(self, _: bool) -> Result<Self, Error> {
        Ok(self)
    }

    fn visit_i64<Error>(self, _: i64) -> Result<Self, Error> {
        Ok(self)
    }

    fn visit_u64<Error>(self, _: u64) -> Result<Self, Error> {
        Ok(self)
    }

    fn visit_f64<Error>(self, _: f64) -> Result<Self, Error> {
        Ok(self)
    }

    fn visit_str<Error>(self, _: &str) -> Result<Self, Error> {
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::valid_object;

    fn check(text: &str) {
        let expected =
            serde_json::from_str::<serde_json::Value>(text).is_ok_and(|value| value.is_object());
        assert_eq!(valid_object(text), expected, "{text:?}");
    }

    #[test]
    fn requires_one_complete_object_with_valid_keys_and_values() {
        for text in [
            " \t{}\r\n",
            r#"{"城市":[null,false,42,-1,2.5e-6,{"\uD834\uDD1E":"\uD83D\uDE00"}]}"#,
            r#"{"n":18446744073709551616,"n":-0}"#,
            r#"{"key":[{"\uD800":0}]}"#,
            r#"{"key":["\uDC00"]}"#,
            r#"{"key":"\uD800\u0041"}"#,
            r#"{"key":[1e400]}"#,
            r#"{"key":01}"#,
            r#"{"key":[1,]}"#,
            r#"{"key":"#,
            "\u{a0}{}",
            "{} {}",
            "{} trailing",
            "[{}]",
            "null",
            "",
        ] {
            check(text);
        }
    }

    #[test]
    fn nested_arrays_and_objects_follow_the_parser_depth_limit() {
        for depth in [125, 126, 127, 128] {
            check(&format!(
                r#"{{"a":{}0{}}}"#,
                "[".repeat(depth),
                "]".repeat(depth)
            ));
            check(&format!(
                "{}0{}",
                r#"{"a":"#.repeat(depth),
                "}".repeat(depth)
            ));
        }
    }
}
