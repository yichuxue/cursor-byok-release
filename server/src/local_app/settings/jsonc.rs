use std::{collections::BTreeSet, sync::LazyLock};

use regex::{Match, Regex};

use super::Settings;
use crate::{Error, Result};

fn tokens(text: &str) -> impl Iterator<Item = Match<'_>> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|//[^\r\n\u{2028}\u{2029}]*|/\*.*?\*/|[{}\[\],:]|[^\s{}\[\],:'"/\u{feff}]+"#).unwrap()
    });
    TOKEN
        .find_iter(text)
        .filter(|token| !token.as_str().starts_with('/'))
}

fn invalid() -> Error {
    Error::Config("cannot safely edit Cursor settings JSONC".into())
}

pub(super) fn parse(text: &str) -> Result<Settings> {
    if text.trim().is_empty() {
        return Ok(Settings::new());
    }
    json5::from_str(text).map_err(|_| invalid())
}

pub(super) fn patch(text: &str, target: &Settings, managed: &Settings) -> Result<String> {
    let current = parse(text)?;
    if &current == target {
        return Ok(text.into());
    }
    let source = if text.trim().is_empty() { "{}\n" } else { text };
    let mut stream = tokens(source).peekable();
    let open = stream.next().ok_or_else(invalid)?;
    let mut seen = BTreeSet::new();
    let mut edits = Vec::new();
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let indent = format!("{newline}  ");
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
        let comma = stream.next_if(|token| token.as_str() == ",");
        if !managed.contains_key(&key) {
            continue;
        }
        if !seen.insert(key.clone()) {
            return Err(invalid());
        }
        if current.get(&key) == target.get(&key) {
            continue;
        }
        if let Some(value) = target.get(&key) {
            edits.push((start..end, serde_json::to_string(value)?));
        } else {
            let from = source[..name.start()]
                .strip_suffix(&indent)
                .map_or(name.start(), str::len);
            edits.push((from..end, String::new()));
            if let Some(comma) = comma {
                edits.push((comma.range(), String::new()));
            }
        }
    }
    let mut result = source.to_owned();
    for (range, value) in edits.into_iter().rev() {
        result.replace_range(range, &value);
    }
    let mut additions = Vec::new();
    for key in managed.keys().filter(|key| !seen.contains(*key)) {
        if let Some(value) = target.get(key) {
            additions.push(format!(
                "{indent}\"{key}\": {}",
                serde_json::to_string(value)?
            ));
        }
    }
    if !additions.is_empty() {
        let mut prefix = additions.join(",");
        if additions.len() < target.len() {
            prefix.push(',');
        }
        result.insert_str(open.end(), &prefix);
    }
    if parse(&result)? != *target {
        return Err(invalid());
    }
    Ok(result)
}
