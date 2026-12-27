//! Comment- and format-preserving JSONC parser and surgical patcher for
//! Cursor's `settings.json`.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::LazyLock,
};

use regex::{Match, Regex};
use serde_json::Value;

use super::{Error, Result};

pub(super) type SettingsMap = BTreeMap<String, Value>;

fn tokens(text: &str) -> impl Iterator<Item = Match<'_>> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?s)"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|//[^\r\n\u{2028}\u{2029}]*|/\*.*?\*/|[{}\[\],:]|[^\s{}\[\],:'"/\u{feff}]+"#,
        )
        .expect("JSONC tokenizer regex literal is always valid")
    });
    TOKEN
        .find_iter(text)
        .filter(|token| !token.as_str().starts_with('/'))
}

fn invalid() -> Error {
    Error::Config("cannot safely edit Cursor settings JSONC".into())
}

/// Parses a JSONC settings document into a top-level key/value map.
/// Empty or whitespace-only files parse as an empty object.
pub(super) fn parse(text: &str) -> Result<SettingsMap> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(SettingsMap::new());
    }
    json5::from_str(trimmed)
        .map_err(|error| Error::Config(format!("parse Cursor settings JSONC: {error}")))
}

struct TopLevelScan {
    seen: BTreeSet<String>,
    edits: Vec<(Range<usize>, String)>,
    last_kept_comma: Option<Range<usize>>,
    removed_trailing_without_comma: bool,
}

fn scan_top_level_edits<'a>(
    source: &str,
    stream: &mut std::iter::Peekable<impl Iterator<Item = Match<'a>>>,
    current: &SettingsMap,
    target: &SettingsMap,
    managed: &BTreeSet<String>,
    newline: &str,
) -> Result<TopLevelScan> {
    let mut scan = TopLevelScan {
        seen: BTreeSet::new(),
        edits: Vec::new(),
        last_kept_comma: None,
        removed_trailing_without_comma: false,
    };
    while let Some(name) = stream.next() {
        if name.as_str() == "}" {
            break;
        }
        let key: String = if name.as_str().starts_with(['"', '\'']) {
            json5::from_str(name.as_str()).map_err(|_| invalid())?
        } else {
            name.as_str().to_owned()
        };
        if stream.next().is_none_or(|colon| colon.as_str() != ":") {
            return Err(invalid());
        }
        let start = stream.peek().ok_or_else(invalid)?.start();
        let end = consume_value_end(stream, start)?;
        let comma = stream.next_if(|token| token.as_str() == ",");
        if !managed.contains(&key) {
            scan.last_kept_comma = comma.map(|token| token.range());
            scan.removed_trailing_without_comma = false;
            continue;
        }
        if !scan.seen.insert(key.clone()) {
            return Err(invalid());
        }
        if current.get(&key) == target.get(&key) {
            scan.last_kept_comma = comma.map(|token| token.range());
            scan.removed_trailing_without_comma = false;
            continue;
        }
        if let Some(value) = target.get(&key) {
            scan.edits.push((start..end, serde_json::to_string(value)?));
            scan.last_kept_comma = comma.map(|token| token.range());
            scan.removed_trailing_without_comma = false;
        } else {
            let from = leading_line_indent_start(source, name.start(), newline);
            scan.edits.push((from..end, String::new()));
            if let Some(comma) = comma {
                scan.edits.push((comma.range(), String::new()));
                scan.removed_trailing_without_comma = false;
            } else {
                scan.removed_trailing_without_comma = true;
            }
        }
    }
    Ok(scan)
}

fn consume_value_end<'a>(
    stream: &mut std::iter::Peekable<impl Iterator<Item = Match<'a>>>,
    start: usize,
) -> Result<usize> {
    let mut end = start;
    let mut depth = 0usize;
    while let Some(token) = stream.peek() {
        match token.as_str() {
            "," | "}" if depth == 0 => break,
            "[" | "{" => depth += 1,
            "]" | "}" => depth = depth.checked_sub(1).ok_or_else(invalid)?,
            _ => {}
        }
        end = token.end();
        stream.next();
    }
    Ok(end)
}

/// Surgically updates `text` so every key in `managed` matches `target`, while
/// preserving unrelated keys, comments, key order, and formatting.
///
/// Refuses duplicate managed keys and verifies that the patched result parses
/// back equal to `target`.
pub(super) fn patch(
    text: &str,
    target: &SettingsMap,
    managed: &BTreeSet<String>,
) -> Result<String> {
    let current = parse(text)?;
    if &current == target {
        return Ok(text.to_owned());
    }
    let source = if text.trim_start_matches('\u{feff}').trim().is_empty() {
        "{}\n"
    } else {
        text
    };
    let mut stream = tokens(source).peekable();
    let open = stream.next().ok_or_else(invalid)?;
    if open.as_str() != "{" {
        return Err(invalid());
    }
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let indent = format!("{newline}  ");

    let mut scan = scan_top_level_edits(source, &mut stream, &current, target, managed, newline)?;

    let mut additions = Vec::new();
    for key in managed.iter().filter(|key| !scan.seen.contains(*key)) {
        if let Some(value) = target.get(key) {
            additions.push(format!(
                "{indent}{}: {}",
                serde_json::to_string(key)?,
                serde_json::to_string(value)?
            ));
        }
    }

    // If removing the final property left a trailing comma on a preceding kept
    // property that previously was not trailing, remove that comma so files
    // without trailing commas stay valid strict JSON as well as JSONC.
    if scan.removed_trailing_without_comma
        && additions.is_empty()
        && let Some(comma_range) = scan.last_kept_comma
    {
        scan.edits.push((comma_range, String::new()));
    }

    scan.edits.sort_by_key(|(range, _)| range.start);
    let mut result = source.to_owned();
    for (range, value) in scan.edits.into_iter().rev() {
        result.replace_range(range, &value);
    }

    if !additions.is_empty() {
        let mut prefix = additions.join(",");
        if additions.len() < target.len() {
            prefix.push(',');
        } else if !source[open.end()..].starts_with(newline)
            && source[open.end()..].trim_start().starts_with('}')
        {
            prefix.push_str(newline);
        }
        result.insert_str(open.end(), &prefix);
    }

    if parse(&result)? != *target {
        return Err(invalid());
    }
    Ok(result)
}

/// If `name_start` is preceded immediately by `<newline>` plus horizontal
/// whitespace only, returns the byte offset of that `<newline>` so deleting the
/// property also deletes its line. Otherwise returns `name_start`.
fn leading_line_indent_start(source: &str, name_start: usize, newline: &str) -> usize {
    let before = &source[..name_start];
    let without_spaces = before.trim_end_matches([' ', '\t']);
    without_spaces
        .strip_suffix(newline)
        .map_or(name_start, str::len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn managed_set(keys: &[&str]) -> BTreeSet<String> {
        keys.iter().map(|key| (*key).to_owned()).collect()
    }

    #[test]
    fn preserves_comments_order_and_formatting_across_patch_and_restore() {
        let original = r#"{
  // untouched comment
  "editor": {"rules": ["}, //", {"http.proxy": "unmanaged"}]},
  "http.noProxy": ["localhost", /* preserve */ "example.com"],
  "http.proxy": /* before */ "http://user:p@ss@corp:8080/x?a=1#frag",
  "cursor.general.disableHttp2": false,
  "http.proxySupport": null,
}"#;
        let mut target = parse(original).unwrap();
        target.insert("http.proxy".into(), json!("http://127.0.0.1:41000"));
        target.insert("cursor.general.disableHttp2".into(), json!(true));
        target.insert("http.proxySupport".into(), json!("on"));
        target.insert(
            "cursor.experimental.startupConnectTransport".into(),
            json!(false),
        );
        let managed = managed_set(&[
            "http.proxy",
            "cursor.general.disableHttp2",
            "http.proxySupport",
            "cursor.experimental.startupConnectTransport",
        ]);

        let patched = patch(original, &target, &managed).unwrap();
        assert!(patched.contains("// untouched comment"), "{patched}");
        assert!(patched.contains("/* preserve */"), "{patched}");
        assert!(patched.contains("/* before */"), "{patched}");
        assert_eq!(parse(&patched).unwrap(), target);

        let restored = patch(&patched, &parse(original).unwrap(), &managed).unwrap();
        assert_eq!(restored, original);
    }

    #[test]
    fn rejects_duplicate_managed_keys() {
        let dup = r#"{"http.proxy": "one", "http.proxy": "two"}"#;
        let mut target = parse(dup).unwrap();
        target.insert("http.proxy".into(), json!("http://127.0.0.1:41000"));
        let managed = managed_set(&["http.proxy"]);
        assert!(patch(dup, &target, &managed).is_err());
    }

    #[test]
    fn removes_trailing_comma_when_deleting_final_key_from_strict_json() {
        let text =
            "{\n  \"editor.fontSize\": 14,\n  \"http.proxy\": \"http://127.0.0.1:41000\"\n}\n";
        let mut target = parse(text).unwrap();
        target.remove("http.proxy");
        let managed = managed_set(&["http.proxy"]);

        let patched = patch(text, &target, &managed).unwrap();
        let strict: Value = serde_json::from_str(&patched).unwrap();
        assert_eq!(strict, json!({ "editor.fontSize": 14 }));
    }

    #[test]
    fn patches_empty_document_and_handles_crlf_and_bom() {
        let mut target = SettingsMap::new();
        target.insert("http.proxy".into(), json!("http://127.0.0.1:41000"));
        let managed = managed_set(&["http.proxy"]);

        let from_empty = patch("", &target, &managed).unwrap();
        assert_eq!(parse(&from_empty).unwrap(), target);
        assert!(serde_json::from_str::<Value>(&from_empty).is_ok());

        let bom_crlf = "\u{feff}{\r\n  \"editor.fontSize\": 14\r\n}\r\n";
        let mut crlf_target = parse(bom_crlf).unwrap();
        crlf_target.insert("http.proxy".into(), json!("http://127.0.0.1:41000"));
        let patched = patch(bom_crlf, &crlf_target, &managed).unwrap();
        assert!(patched.contains("\r\n"), "{patched:?}");
        let restored = patch(&patched, &parse(bom_crlf).unwrap(), &managed).unwrap();
        assert_eq!(restored, bom_crlf);
    }

    #[test]
    fn parses_empty_documents_as_empty_objects() {
        for text in ["", " \n\t", "\u{feff}\r\n"] {
            let items = parse(text).unwrap();
            assert_eq!(items.len(), 0, "{text:?}");
        }
    }

    #[test]
    fn patches_nested_object_without_consuming_following_properties() {
        let text = r#"{
  "editor": {
    "formatOnSave": true,
    "language": {"rust": {"format": "on"},},
  },
  "http.proxy": "old"
}"#;
        let mut target = parse(text).unwrap();
        target.insert(
            "editor".into(),
            json!({
                "formatOnSave": false,
                "language": {"rust": {"format": "off"}},
            }),
        );
        let patched = patch(text, &target, &managed_set(&["editor"])).unwrap();

        assert_eq!(parse(&patched).unwrap(), target);
        assert!(patched.contains("\"http.proxy\": \"old\""), "{patched}");
    }

    #[test]
    fn treats_comment_markers_inside_strings_as_string_content() {
        let text = r#"{
  "http.proxy": "http://user:pa//ss@example.test/*literal*/?q=//",
  "label": "text /* not comment */ // still text"
}"#;
        let parsed = parse(text).unwrap();
        assert_eq!(
            parsed.get("http.proxy"),
            Some(&json!("http://user:pa//ss@example.test/*literal*/?q=//"))
        );
        assert_eq!(
            parsed.get("label"),
            Some(&json!("text /* not comment */ // still text"))
        );

        let mut target = parsed;
        target.insert("http.proxy".into(), json!("http://127.0.0.1:41000"));
        let patched = patch(text, &target, &managed_set(&["http.proxy"])).unwrap();
        assert_eq!(parse(&patched).unwrap(), target);
    }

    #[test]
    fn preserves_trailing_commas_in_unmanaged_nested_values() {
        let text = r#"{
  "nested": {"items": [1, {"enabled": true,},],},
  "http.proxy": "old",
}"#;
        let mut target = parse(text).unwrap();
        target.insert("http.proxy".into(), json!("new"));

        let patched = patch(text, &target, &managed_set(&["http.proxy"])).unwrap();

        assert_eq!(parse(&patched).unwrap(), target);
        assert!(
            patched.contains("\"items\": [1, {\"enabled\": true,},],"),
            "{patched}"
        );
    }

    #[test]
    fn reports_parse_error_line_and_column() {
        let error = parse("{\n  \"http.proxy\":,\n}").expect_err("invalid value should fail");
        let message = error.to_string();

        assert!(message.contains("line 2 column 16"), "{message}");
    }
}
