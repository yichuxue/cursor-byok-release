//! Compact protobuf `$()` schema and `enumType` / `QT` value parsing.

use std::collections::HashMap;

use crate::error::Error;
use crate::types::{
    Diagnostics, Enum, EnumValue, Field, FieldKind, FieldNumber, Message, TypeToken, ValueKind,
    google_well_known, is_field_name, is_scalar_id, looks_like_full_type_name,
    looks_like_package_name,
};

/// A compact-schema class, whose `$p` declares the package of its messages.
#[derive(Debug, Clone)]
pub struct CompactClass {
    pub name: String,
    pub extends: String,
    pub start: u32,
    pub end: u32,
    pub package_ref: String,
}

/// A package-name constant the compact schema refers to by identifier.
#[derive(Debug, Clone)]
pub struct CompactPrefix {
    pub name: String,
    pub package: String,
    pub pos: u32,
}

/// A compact-schema message awaiting its type references.
#[derive(Debug, Clone)]
pub struct CompactPendingMessage {
    pub msg: Message,
    pub type_refs: Vec<String>,
}

/// One `$(…)` schema entry: the message name, its fields, and the indices that
/// the `#n` type references point into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactSchema {
    pub short_name: String,
    pub fields: Vec<Field>,
    pub type_refs: Vec<String>,
}

/// Compact-declaration lookups for `#n` references, keyed by construction site.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactIndex {
    pub by_var: HashMap<String, String>,
    pub by_short: HashMap<String, String>,
}

/// The package declared by the innermost compact class around `pos`.
#[must_use]
pub fn package_for_compact_pos(
    pos: u32,
    classes: &[CompactClass],
    prefixes: &[CompactPrefix],
) -> Option<String> {
    let mut current = innermost_compact_class(pos, classes);
    let mut seen = Vec::new();
    while let Some(class) = current {
        if seen.iter().any(|name| name == &class.name) {
            break;
        }
        seen.push(class.name.clone());
        if let Some(pkg) = resolve_compact_package_expr(&class.package_ref, class.start, prefixes) {
            return Some(pkg);
        }
        current = compact_class_by_name(&class.extends, class.start, classes);
    }
    None
}

pub fn innermost_compact_class(pos: u32, classes: &[CompactClass]) -> Option<&CompactClass> {
    classes
        .iter()
        .filter(|class| class.start <= pos && pos < class.end)
        .max_by_key(|class| class.start)
}

pub fn compact_class_by_name<'a>(
    name: &str,
    pos: u32,
    classes: &'a [CompactClass],
) -> Option<&'a CompactClass> {
    let name = crate::ast::last_segment(name.trim());
    if name.is_empty() {
        return None;
    }
    classes
        .iter()
        .filter(|class| class.name == name)
        .min_by_key(|class| (class.start.abs_diff(pos), class.start))
}

pub fn compact_class_name_at(pos: u32, classes: &[CompactClass]) -> Option<String> {
    innermost_compact_class(pos, classes).map(|class| class.name.clone())
}

/// Resolves a compact package expression to a dotted package name, or `None`
/// when the expression names no known prefix and is not itself a package name.
#[must_use]
pub fn resolve_compact_package_expr(
    expr: &str,
    pos: u32,
    prefixes: &[CompactPrefix],
) -> Option<String> {
    let expr = expr
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_end_matches('.');
    if expr.is_empty() {
        return None;
    }
    if looks_like_package_name(expr) {
        return Some(expr.to_owned());
    }
    prefixes
        .iter()
        .filter(|prefix| prefix.name == expr)
        .min_by_key(|prefix| (prefix.pos.abs_diff(pos), prefix.pos))
        .map(|prefix| prefix.package.clone())
}

/// Parses one `$(…)` schema array into its message name, fields and type refs.
#[must_use]
pub fn parse_compact_schema_array(
    array_text: &str,
    diag: &mut Diagnostics,
) -> Option<CompactSchema> {
    let body = array_text
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    if body.is_empty() {
        return None;
    }
    let (schema, rest) = split_compact_first_string(body)?;
    let schema = schema.replace("\\\n", "").replace("\\\r\n", "");
    let mut parts = schema.split('|');
    let short_name = parts.next()?.trim();
    if short_name.is_empty() {
        return None;
    }
    let type_refs = parse_compact_type_refs(rest.trim());
    let mut fields = Vec::new();
    for part in parts {
        match parse_compact_field(part.trim()) {
            Ok(field) => {
                diag.add_parsed_field();
                fields.push(field);
            }
            Err(err) => diag.add_skipped_field(part, &err),
        }
    }
    Some(CompactSchema {
        short_name: short_name.to_owned(),
        fields,
        type_refs,
    })
}

pub fn split_compact_first_string(body: &str) -> Option<(String, &str)> {
    let body = body.trim();
    let mut chars = body.chars();
    let quote = chars.next()?;
    let quote_byte = match quote {
        '"' => b'"',
        '\'' => b'\'',
        _ => return None,
    };
    let bytes = body.as_bytes();
    let mut escaped = false;
    for i in 1..bytes.len() {
        let ch = bytes[i];
        if escaped {
            escaped = false;
            continue;
        }
        if ch == b'\\' {
            escaped = true;
            continue;
        }
        if ch == quote_byte {
            let rest = body[i + 1..].trim();
            let rest = rest.strip_prefix(',').unwrap_or(rest).trim();
            return Some((body[1..i].to_string(), rest));
        }
    }
    None
}

pub fn parse_compact_type_refs(rest: &str) -> Vec<String> {
    if rest.is_empty() {
        return Vec::new();
    }
    let mut refs = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let bytes = rest.as_bytes();
    for i in 0..=bytes.len() {
        if i < bytes.len() {
            match bytes[i] {
                b'[' | b'(' => {
                    depth += 1;
                    continue;
                }
                b']' | b')' => {
                    depth -= 1;
                    continue;
                }
                b',' if depth == 0 => {}
                _ => continue,
            }
        }
        let type_ref = rest[start..i].trim();
        if !type_ref.is_empty() {
            refs.push(type_ref.to_string());
        }
        start = i + 1;
    }
    refs
}

/// Parses one `no name type` entry of a compact schema string.
///
/// # Errors
///
/// Returns [`Error::Field`] when the entry is not `no name type`, when `no` is
/// not a proto field number, or when `name` is not a valid field name.
pub fn parse_compact_field(spec: &str) -> Result<Field, Error> {
    let invalid = || Error::Field(format!("invalid compact field: {spec}"));
    let mut parts = spec.splitn(3, char::is_whitespace);
    let no = parts.next().ok_or_else(invalid)?;
    let Ok(no) = no.parse::<i32>() else {
        return Err(Error::Field(format!(
            "compact field number is not an integer: {no}"
        )));
    };
    let number = FieldNumber::try_from(no).map_err(|err| Error::Field(err.to_string()))?;
    let name = parts.next().ok_or_else(invalid)?;
    if !is_field_name(name) {
        return Err(invalid());
    }
    let type_spec = parts.next().unwrap_or("").trim();
    let (type_part, oneof) = split_compact_type_and_oneof(type_spec);
    let (raw, flag) = split_compact_flag(type_part);
    let mut field = Field::new(number, name, FieldKind::Scalar);
    field.repeated = flag == Some('*');
    field.optional = flag == Some('?');
    field.oneof = oneof;

    if let Some((key, value)) = raw.split_once(',') {
        field.kind = FieldKind::Map;
        let scalar = compact_scalar(key).ok_or_else(invalid)?;
        field.map_key = Some(scalar);
        // A map value may name another declaration (`#n` here, resolved once
        // the schema's type refs are known), so a non-scalar token is not drift.
        let (kind, token) = compact_value_token(value);
        field.map_value_kind = kind;
        field.map_value_t = Some(token);
        return Ok(field);
    }
    let (value_kind, token) = compact_value_token(raw);
    field.kind = FieldKind::of_value(value_kind);
    field.type_token = Some(token);
    Ok(field)
}

fn split_compact_type_and_oneof(spec: &str) -> (&str, Option<String>) {
    match spec.split_once(char::is_whitespace) {
        Some((ty, oneof)) if is_field_name(oneof) => (ty, Some(oneof.to_string())),
        _ => (spec, None),
    }
}

fn split_compact_flag(spec: &str) -> (&str, Option<char>) {
    match spec.chars().next_back() {
        Some(flag @ ('*' | '?')) => (&spec[..spec.len() - flag.len_utf8()], Some(flag)),
        _ => (spec, None),
    }
}

fn compact_scalar(token: &str) -> Option<i32> {
    let value = token.parse::<i32>().ok()?;
    is_scalar_id(value).then_some(value)
}

fn compact_value_token(token: &str) -> (ValueKind, TypeToken) {
    if let Some(scalar) = compact_scalar(token) {
        (ValueKind::Scalar, TypeToken::Scalar(scalar))
    } else {
        (ValueKind::Message, TypeToken::Named(token.to_owned()))
    }
}

/// Indexes compact and enum declarations by variable name and by short name.
#[must_use]
pub fn compact_type_index(pending: &[CompactPendingMessage], enums: &[Enum]) -> CompactIndex {
    let mut index = CompactIndex::default();
    let mut add = |var_name: &str, short_name: &str, type_name: &str| {
        if type_name.is_empty() {
            return;
        }
        if !var_name.is_empty() {
            index
                .by_var
                .insert(var_name.to_owned(), type_name.to_owned());
        }
        if !short_name.is_empty() {
            index
                .by_short
                .insert(short_name.to_owned(), type_name.to_owned());
            if let Some((_, last)) = short_name.rsplit_once('.') {
                index.by_short.insert(last.to_owned(), type_name.to_owned());
            }
        }
    };
    for item in pending {
        add(
            &item.msg.var_name,
            &item.msg.short_name,
            &item.msg.type_name,
        );
    }
    for enum_item in enums {
        add(
            &enum_item.var_name,
            &enum_item.short_name,
            &enum_item.type_name,
        );
    }
    index
}

/// Replaces every `#n` type reference in `fields` with the type it names.
///
/// A map value may be a declaration reference (`#n`), so it is expanded exactly
/// like a singular field's type. An index that no `type_refs` entry covers is
/// recorded on `diag`: that is bundle drift, not a type this schema declares.
pub fn qualify_compact_fields(
    fields: &mut [Field],
    type_refs: &[String],
    pkg: &str,
    index: &CompactIndex,
    diag: &mut Diagnostics,
) {
    for field in fields {
        let token = if field.kind == FieldKind::Map {
            field.map_value_t.take()
        } else {
            field.type_token.take()
        };
        match expand_compact_token(token, type_refs, pkg, index) {
            Ok(expanded) => {
                if field.kind == FieldKind::Map {
                    field.map_value_t = expanded;
                } else {
                    field.type_token = expanded;
                }
            }
            Err(unresolved) => {
                diag.add_unrecognized_input(&format!(
                    "compact type ref `{unresolved}` on `{}` has no schema entry",
                    field.name
                ));
            }
        }
    }
}

/// Expands one `#n` token; returns the token itself when the index is missing.
fn expand_compact_token(
    token: Option<TypeToken>,
    type_refs: &[String],
    pkg: &str,
    index: &CompactIndex,
) -> Result<Option<TypeToken>, String> {
    let Some(TypeToken::Named(type_ref)) = token else {
        return Ok(token);
    };
    if !type_ref.starts_with('#') {
        return Ok(Some(TypeToken::Named(type_ref)));
    }
    let Some(resolved) = type_ref
        .trim_start_matches('#')
        .parse::<usize>()
        .ok()
        .and_then(|i| type_refs.get(i))
    else {
        return Err(type_ref);
    };
    Ok(Some(TypeToken::Named(qualify_compact_type_ref(
        resolved, pkg, index,
    ))))
}

#[must_use]
pub fn qualify_compact_type_ref(type_ref: &str, pkg: &str, index: &CompactIndex) -> String {
    let type_ref = type_ref.trim();
    if type_ref.is_empty() {
        return type_ref.to_owned();
    }
    if let Some(type_name) = index.by_var.get(type_ref) {
        return type_name.clone();
    }
    let last = crate::ast::last_segment(type_ref);
    if let Some(type_name) = index.by_var.get(last) {
        return type_name.clone();
    }
    if let Some(type_name) = google_well_known(last) {
        return type_name.to_owned();
    }
    if looks_like_full_type_name(type_ref) {
        return type_ref.to_owned();
    }
    if let Some(type_name) = index.by_short.get(last) {
        return type_name.clone();
    }
    if pkg.is_empty() {
        last.to_owned()
    } else {
        format!("{pkg}.{last}")
    }
}

pub fn extract_compact_enum_values(array_text: &str, short_name: &str) -> Vec<EnumValue> {
    let prefix = compact_enum_prefix(short_name);
    let mut values = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let bytes = array_text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some((no, name, next)) = parse_enum_pair(array_text, i)
        {
            if seen.insert(no) {
                let name = if !prefix.is_empty() && !name.starts_with(&prefix) {
                    format!("{prefix}{name}")
                } else {
                    name
                };
                values.push(EnumValue { number: no, name });
            }
            i = next;
            continue;
        }
        i += 1;
    }
    values
}

fn parse_enum_pair(text: &str, start: usize) -> Option<(i32, String, usize)> {
    let rest = &text[start..];
    let end = rest.find(']')?;
    let inner = rest[1..end].trim();
    let (no, name) = inner.split_once(',')?;
    let no = no.trim().parse::<i32>().ok()?;
    // The pair is read from the bundle's source text, where a long value name
    // may be split with a JS line continuation (`\<newline>`) inside its
    // string literal. That continuation is not part of the name.
    let name = name.trim().trim_matches(|c| c == '"' || c == '\'');
    let name = name.replace("\\\r\n", "").replace("\\\n", "");
    Some((no, name, start + end + 1))
}

/// The prefix a compact enum's short value names carry: the enum's own name in
/// screaming snake case. A new word starts at an uppercase letter that follows
/// a lowercase letter or a digit, or that follows an uppercase letter and is
/// itself followed by a lowercase one — so acronyms (`CC`, `MCP`) stay whole.
#[must_use]
pub fn compact_enum_prefix(short_name: &str) -> String {
    let name = crate::ast::last_segment(short_name);
    if name.is_empty() {
        return String::new();
    }
    let mut prefix = String::with_capacity(name.len() + 4);
    let mut chars = name.chars().peekable();
    let mut previous: Option<char> = None;
    while let Some(ch) = chars.next() {
        if ch.is_ascii_uppercase() {
            let after_lower_or_digit =
                previous.is_some_and(|prev| prev.is_ascii_lowercase() || prev.is_ascii_digit());
            let after_acronym = previous.is_some_and(|prev| prev.is_ascii_uppercase())
                && chars.peek().is_some_and(char::is_ascii_lowercase);
            if after_lower_or_digit || after_acronym {
                prefix.push('_');
            }
        }
        prefix.push(ch);
        previous = Some(ch);
    }
    prefix.push('_');
    prefix.make_ascii_uppercase();
    prefix
}

pub fn finish_compact_messages(
    mut pending: Vec<CompactPendingMessage>,
    enums: &[Enum],
    diag: &mut Diagnostics,
) -> Vec<Message> {
    let index = compact_type_index(&pending, enums);
    for item in &mut pending {
        let CompactPendingMessage { msg, type_refs } = item;
        qualify_compact_fields(&mut msg.fields, type_refs, &msg.package, &index, diag);
    }
    pending.into_iter().map(|item| item.msg).collect()
}
