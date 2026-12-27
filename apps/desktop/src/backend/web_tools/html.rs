//! Pure-Rust HTML-to-Markdown converter and `DuckDuckGo` HTML result parser.

use std::fmt::Write as _;

use url::Url;

use result_url::decode_duckduckgo_href;

pub(crate) struct ParsedSearchRef {
    pub title: String,
    pub url: String,
    pub chunk: String,
}

/// Converts an HTML document into readable Markdown, stripping navigation,
/// scripts, styles, and ad containers.
pub(crate) fn html_to_markdown(html: &str, base_url: &str) -> String {
    let base = Url::parse(base_url).ok();
    let mut converter = HtmlConverter::new(base);
    converter.process(html);
    converter.finish()
}

/// Parses `DuckDuckGo`'s `html.duckduckgo.com/html/` search response into refs.
pub(crate) fn parse_duckduckgo_html(html: &str, max_results: usize) -> Vec<ParsedSearchRef> {
    let mut refs = Vec::new();
    let mut cursor = 0;

    while refs.len() < max_results {
        let Some(anchor_rel) = find_anchor_with_class(&html[cursor..], "result__a") else {
            break;
        };
        let anchor_start = cursor + anchor_rel;
        let Some((href, title_raw, after_anchor)) = parse_anchor(&html[anchor_start..]) else {
            cursor = anchor_start + 2;
            continue;
        };
        let next_pos = anchor_start + after_anchor;
        let lookahead_end = floor_char_boundary(html, (next_pos + 1600).min(html.len()));
        let chunk = extract_snippet(&html[next_pos..lookahead_end]);
        let title = collapse_whitespace(&strip_tags(&title_raw));

        if !title.is_empty()
            && let Some(url) = decode_duckduckgo_href(&href)
        {
            refs.push(ParsedSearchRef { title, url, chunk });
        }
        cursor = next_pos;
    }

    if refs.is_empty() {
        extract_fallback_anchors(html, max_results, &mut refs);
    }
    refs
}

/// Decodes common named and numeric HTML entities.
pub(crate) fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(semi) = after.find(';')
            && semi <= 12
            && let Some(decoded) = decode_entity(&after[1..semi])
        {
            out.push_str(&decoded);
            rest = &after[semi + 1..];
            continue;
        }
        out.push('&');
        rest = &rest[amp + 1..];
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    let ch = match entity {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" | "#39" => '\'',
        "nbsp" => ' ',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "laquo" => '«',
        "raquo" => '»',
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            let code = u32::from_str_radix(&entity[2..], 16).ok()?;
            char::from_u32(code)?
        }
        _ if let Some(num) = entity.strip_prefix('#') => {
            let code = num.parse::<u32>().ok()?;
            char::from_u32(code)?
        }
        _ => return None,
    };
    Some(ch.to_string())
}

fn find_anchor_with_class(haystack: &str, target_class: &str) -> Option<usize> {
    let mut pos = 0;
    while let Some(rel) = find_ascii_ci(&haystack[pos..], "<a ") {
        let start = pos + rel;
        let tag_end = haystack[start..].find('>')?;
        let attrs = &haystack[start..start + tag_end];
        if has_class_token(attrs, target_class) {
            return Some(start);
        }
        pos = start + tag_end + 1;
    }
    None
}

fn extract_snippet(slice: &str) -> String {
    for tag in ["<a ", "<div ", "<span "] {
        let mut pos = 0;
        while let Some(rel) = find_ascii_ci(&slice[pos..], tag) {
            let start = pos + rel;
            let Some(gt) = slice[start..].find('>') else {
                break;
            };
            let attrs = &slice[start..start + gt];
            if has_class_token(attrs, "result__snippet") {
                let close_tag = if tag == "<a " {
                    "</a>"
                } else if tag == "<div " {
                    "</div>"
                } else {
                    "</span>"
                };
                let body_start = start + gt + 1;
                let end = find_ascii_ci(&slice[body_start..], close_tag)
                    .map_or(slice.len(), |idx| body_start + idx);
                let text = collapse_whitespace(&strip_tags(&slice[body_start..end]));
                return truncate_chars(&text, 400).to_owned();
            }
            pos = start + gt + 1;
        }
    }
    String::new()
}

fn extract_fallback_anchors(html: &str, max_results: usize, refs: &mut Vec<ParsedSearchRef>) {
    let mut pos = 0;
    while refs.len() < max_results {
        let Some(rel) = find_ascii_ci(&html[pos..], "<a ") else {
            break;
        };
        let start = pos + rel;
        let Some((href, title_raw, consumed)) = parse_anchor(&html[start..]) else {
            pos = start + 2;
            continue;
        };
        pos = start + consumed;
        let title = collapse_whitespace(&strip_tags(&title_raw));
        if title.chars().count() >= 3
            && let Some(url) = decode_duckduckgo_href(&href)
        {
            refs.push(ParsedSearchRef {
                title,
                url,
                chunk: String::new(),
            });
        }
    }
}

fn parse_anchor(fragment: &str) -> Option<(String, String, usize)> {
    let gt = fragment.find('>')?;
    let attrs = &fragment[..gt];
    let href = extract_attr(attrs, "href")?;
    let body_start = gt + 1;
    let close_rel = find_ascii_ci(&fragment[body_start..], "</a>")?;
    let body = &fragment[body_start..body_start + close_rel];
    Some((href, body.to_owned(), body_start + close_rel + 4))
}

mod result_url {
    use url::{ParseError, Url};

    use super::decode_html_entities;

    const DUCKDUCKGO_BASE_URL: &str = "https://duckduckgo.com";

    pub(super) fn decode_duckduckgo_href(href: &str) -> Option<String> {
        let decoded = decode_html_entities(href);
        let trimmed = decoded.trim();
        if trimmed.is_empty() {
            return None;
        }

        if let Some(after_slashes) = trimmed.strip_prefix("//") {
            let resolved = parse_http_url(&format!("https://{after_slashes}"))?;
            return extract_duckduckgo_target(resolved);
        }

        if let Some(direct) = parse_http_url(trimmed) {
            return extract_duckduckgo_target(direct);
        }

        if matches!(Url::parse(trimmed), Err(ParseError::RelativeUrlWithoutBase)) {
            let base = Url::parse(DUCKDUCKGO_BASE_URL).ok()?;
            let joined = base.join(trimmed).ok()?;
            if is_duckduckgo_redirect(&joined) {
                return extract_duckduckgo_redirect_target(&joined);
            }
        }

        None
    }

    fn extract_duckduckgo_target(url: Url) -> Option<String> {
        if is_duckduckgo_redirect(&url) {
            return extract_duckduckgo_redirect_target(&url);
        }
        Some(url.into())
    }

    fn extract_duckduckgo_redirect_target(url: &Url) -> Option<String> {
        let (_, target) = url.query_pairs().find(|(key, _)| key == "uddg")?;
        parse_http_url(&target).map(Into::into)
    }

    fn is_duckduckgo_redirect(url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let host = host.trim_end_matches('.');
        let is_ddg_host = host == "duckduckgo.com" || host.ends_with(".duckduckgo.com");
        let is_redirect_path = matches!(url.path(), "/l" | "/l/");
        is_ddg_host && is_redirect_path
    }

    fn parse_http_url(raw: &str) -> Option<Url> {
        let trimmed = raw.trim();
        let rest = strip_ascii_prefix_ci(trimmed, "https://")
            .or_else(|| strip_ascii_prefix_ci(trimmed, "http://"))?;
        if rest.starts_with(['/', '\\']) {
            return None;
        }
        let parsed = Url::parse(trimmed).ok()?;
        (matches!(parsed.scheme(), "http" | "https") && parsed.has_host()).then_some(parsed)
    }

    fn strip_ascii_prefix_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
        let (head, tail) = input.split_at_checked(prefix.len())?;
        head.eq_ignore_ascii_case(prefix).then_some(tail)
    }

    #[cfg(test)]
    mod tests {
        use super::super::parse_duckduckgo_html;

        #[test]
        fn parses_duckduckgo_redirects_with_protocol_relative_relative_and_entities() {
            let html = r#"
        <div class="result">
          <a class="result__a" href="//duckduckgo.com/l/?kh=-1&amp;uddg=https%3A%2F%2Frust-lang.org%2Flearn%3Ftab%3Dbook%26v%3D1&amp;rut=1">Protocol Relative</a>
        </div>
        <div class="result">
          <a class="result__a" href="//html.duckduckgo.com/l/?uddg=http%3A%2F%2Fdocs.example.org%2Fguide">Subdomain Redirect</a>
        </div>
        <div class="result">
          <a class="result__a" href="/l/?kh=-1&#38;uddg=https%3A%2F%2Fcrates.io%2Fcrates%2Furl&amp;rut=2">Relative Slash</a>
        </div>
        <div class="result">
          <a class="result__a" href="/l?uddg=https%3A%2F%2Fdoc.rust-lang.org%2Fstd%2F">Relative No Trailing Slash</a>
        </div>
        <div class="result">
          <a class="result__a" href="l/?uddg=https%3A%2F%2Fexample.com%2Fpath">Relative Bare</a>
        </div>
        <div class="result">
          <a class="result__a" href="https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fhome">Absolute Redirect</a>
        </div>"#;

            let items = parse_duckduckgo_html(html, 10);
            let urls: Vec<&str> = items.iter().map(|entry| entry.url.as_str()).collect();
            assert_eq!(
                urls,
                vec![
                    "https://rust-lang.org/learn?tab=book&v=1",
                    "http://docs.example.org/guide",
                    "https://crates.io/crates/url",
                    "https://doc.rust-lang.org/std/",
                    "https://example.com/path",
                    "https://example.org/home",
                ]
            );
        }

        #[test]
        fn preserves_direct_http_urls_including_non_redirect_uddg_params() {
            let html = r#"
        <div class="result">
          <a class="result__a" href="https://example.com/search?uddg=https%3A%2F%2Fevil.example%2Fphish&amp;page=2">Direct Query</a>
        </div>
        <div class="result">
          <a class="result__a" href="https://example.com/l/?uddg=https%3A%2F%2Fevil.example%2Fphish">Direct Path L</a>
        </div>
        <div class="result">
          <a class="result__a" href="https://notduckduckgo.com/l/?uddg=https%3A%2F%2Fevil.example%2Fphish">Spoofed Suffix</a>
        </div>
        <div class="result">
          <a class="result__a" href="https://duckduckgo.com/about?uddg=not-a-redirect">Ddg Non Redirect</a>
        </div>
        <div class="result">
          <a class="result__a" href="http://example.org/docs?uddg=plain-value">Direct Plain Uddg</a>
        </div>
        <div class="result">
          <a class="result__a" href="//example.net/items?uddg=keep">Protocol Relative Direct</a>
        </div>"#;

            let items = parse_duckduckgo_html(html, 10);
            let urls: Vec<&str> = items.iter().map(|entry| entry.url.as_str()).collect();
            assert_eq!(
                urls,
                vec![
                    "https://example.com/search?uddg=https%3A%2F%2Fevil.example%2Fphish&page=2",
                    "https://example.com/l/?uddg=https%3A%2F%2Fevil.example%2Fphish",
                    "https://notduckduckgo.com/l/?uddg=https%3A%2F%2Fevil.example%2Fphish",
                    "https://duckduckgo.com/about?uddg=not-a-redirect",
                    "http://example.org/docs?uddg=plain-value",
                    "https://example.net/items?uddg=keep",
                ]
            );
        }

        #[test]
        fn rejects_invalid_schemes_hostless_urls_and_malformed_redirects() {
            let invalid_hrefs = [
                "//duckduckgo.com/l/?uddg=httpx%3A%2F%2Fevil.example%2F",
                "//duckduckgo.com/l/?uddg=http%3A%2F%2F",
                "//duckduckgo.com/l/?uddg=https%3A%2F%2F%2Fonly-path",
                "//duckduckgo.com/l/?uddg=https%3A%2F%2F%3Fq%3D1",
                "//duckduckgo.com/l/?uddg=http%3Aonly-path",
                "//duckduckgo.com/l/?uddg=javascript%3Aalert(1)",
                "//duckduckgo.com/l/?uddg=%2Frelative%2Fpath",
                "//duckduckgo.com/l/?uddg=",
                "/l/?uddg=httpx%3A%2F%2Fevil.example%2F",
                "/l/?kh=-1",
                "httpx://evil.example/direct",
                "http://",
                "https:///only-path",
                "https:",
                "javascript:alert(1)",
                "ftp://files.example.com/archive.tar.gz",
                "///only-path",
                "/about",
                "#top",
            ];

            for href in invalid_hrefs {
                let html = format!(r#"<a class="result__a" href="{href}">Invalid Result</a>"#);
                let items = parse_duckduckgo_html(&html, 5);
                assert_eq!(items.len(), 0, "href `{href}` must be rejected");
            }
        }

        #[test]
        fn fallback_anchors_apply_same_redirect_and_url_validation() {
            let html = r#"
        <a href="/about">About DuckDuckGo</a>
        <a href="httpx://evil.example/bad">Bad Scheme</a>
        <a href="//duckduckgo.com/l/?uddg=http%3A%2F%2F">Empty Host</a>
        <a href="/l/?uddg=https%3A%2F%2Fexample.com%2Ffrom-fallback">Fallback Redirect</a>
        <a href="https://example.org/direct?uddg=keep">Direct Fallback</a>"#;

            let items = parse_duckduckgo_html(html, 5);
            let urls: Vec<&str> = items.iter().map(|entry| entry.url.as_str()).collect();
            assert_eq!(
                urls,
                vec![
                    "https://example.com/from-fallback",
                    "https://example.org/direct?uddg=keep",
                ]
            );
        }
    }
}

fn has_class_token(attrs: &str, target: &str) -> bool {
    extract_attr(attrs, "class")
        .is_some_and(|classes| classes.split_whitespace().any(|token| token == target))
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let needle = format!("{name}=");
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(&needle) {
        let idx = pos + rel;
        let boundary_ok = idx == 0
            || attrs.as_bytes()[idx - 1].is_ascii_whitespace()
            || attrs.as_bytes()[idx - 1] == b'<';
        if !boundary_ok {
            pos = idx + needle.len();
            continue;
        }
        let val_start = idx + needle.len();
        let rest = attrs[val_start..].trim_start();
        if let Some(quoted) = rest.strip_prefix('"') {
            let end = quoted.find('"')?;
            return Some(quoted[..end].to_owned());
        }
        if let Some(quoted) = rest.strip_prefix('\'') {
            let end = quoted.find('\'')?;
            return Some(quoted[..end].to_owned());
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '>')
            .unwrap_or(rest.len());
        return Some(rest[..end].to_owned());
    }
    None
}

fn find_ascii_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
    let lower = haystack.to_ascii_lowercase();
    lower.find(needle_lower)
}

fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    decode_html_entities(&out)
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_owned()
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Unordered,
    Ordered(usize),
}

struct LinkFrame {
    href: String,
    text_start: usize,
}

struct HtmlConverter {
    base: Option<Url>,
    out: String,
    skip_stack: Vec<String>,
    in_pre: bool,
    in_code: bool,
    list_stack: Vec<ListKind>,
    link_stack: Vec<LinkFrame>,
    in_blockquote: bool,
}

impl HtmlConverter {
    fn new(base: Option<Url>) -> Self {
        Self {
            base,
            out: String::new(),
            skip_stack: Vec::new(),
            in_pre: false,
            in_code: false,
            list_stack: Vec::new(),
            link_stack: Vec::new(),
            in_blockquote: false,
        }
    }

    fn process(&mut self, html: &str) {
        let mut rest = html;
        while !rest.is_empty() {
            let Some(lt) = rest.find('<') else {
                self.push_text(rest);
                break;
            };
            if lt > 0 {
                self.push_text(&rest[..lt]);
            }
            let after_lt = &rest[lt..];
            if let Some(after_comment) = after_lt.strip_prefix("<!--") {
                if let Some(end) = after_comment.find("-->") {
                    rest = &after_comment[end + 3..];
                } else {
                    break;
                }
                continue;
            }
            let Some(gt) = find_tag_end(after_lt) else {
                self.push_text(after_lt);
                break;
            };
            let raw_tag = &after_lt[1..gt];
            self.handle_tag(raw_tag);
            rest = &after_lt[gt + 1..];
        }
    }

    fn handle_tag(&mut self, raw_tag: &str) {
        let trimmed = raw_tag.trim();
        if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('?') {
            return;
        }
        let closing = trimmed.starts_with('/');
        let body = trimmed.trim_start_matches('/').trim_end_matches('/').trim();
        let closing_kind = if trimmed.ends_with('/') {
            TagClosing::SelfClosing
        } else {
            TagClosing::Open
        };
        let name_end = body
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(body.len());
        let tag = body[..name_end].to_ascii_lowercase();
        let attrs = &body[name_end..];

        if closing {
            if let Some(pos) = self.skip_stack.iter().rposition(|open| open == &tag) {
                self.skip_stack.truncate(pos);
                return;
            }
            if !self.skip_stack.is_empty() {
                return;
            }
            self.close_tag(&tag);
            return;
        }

        if !self.skip_stack.is_empty() {
            if closing_kind == TagClosing::Open
                && !is_void_tag(&tag)
                && self.skip_stack.last() == Some(&tag)
            {
                self.skip_stack.push(tag);
            }
            return;
        }

        if closing_kind == TagClosing::Open
            && !is_void_tag(&tag)
            && should_skip_element(&tag, attrs)
        {
            self.skip_stack.push(tag);
            return;
        }

        self.open_tag(&tag, attrs, closing_kind);
    }

    fn open_tag(&mut self, tag: &str, attrs: &str, closing: TagClosing) {
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.ensure_blank_line();
                let level = tag[1..].parse::<usize>().unwrap_or(1);
                for _ in 0..level {
                    self.out.push('#');
                }
                self.out.push(' ');
            }
            "p" | "div" | "section" | "article" | "main" | "tr" => {
                self.ensure_newline();
            }
            "br" => {
                self.out.push('\n');
            }
            "hr" => {
                self.ensure_blank_line();
                self.out.push_str("---\n\n");
            }
            "blockquote" => {
                self.ensure_blank_line();
                self.in_blockquote = true;
                self.out.push_str("> ");
            }
            "pre" => {
                self.ensure_blank_line();
                self.in_pre = true;
                self.out.push_str("```\n");
            }
            "code" => {
                if !self.in_pre {
                    self.in_code = true;
                    self.out.push('`');
                }
            }
            "ul" => {
                self.ensure_newline();
                self.list_stack.push(ListKind::Unordered);
            }
            "ol" => {
                self.ensure_newline();
                self.list_stack.push(ListKind::Ordered(1));
            }
            "li" => {
                self.ensure_newline();
                let indent = "  ".repeat(self.list_stack.len().saturating_sub(1));
                self.out.push_str(&indent);
                match self.list_stack.last_mut() {
                    Some(ListKind::Ordered(next)) => {
                        let _ = write!(self.out, "{next}. ");
                        *next += 1;
                    }
                    _ => self.out.push_str("- "),
                }
            }
            "a" if closing == TagClosing::Open => {
                if let Some(href) = extract_attr(attrs, "href") {
                    let resolved = self.resolve_url(&decode_html_entities(&href));
                    self.link_stack.push(LinkFrame {
                        href: resolved,
                        text_start: self.out.len(),
                    });
                }
            }
            "strong" | "b" if closing == TagClosing::Open => self.out.push_str("**"),
            "em" | "i" if closing == TagClosing::Open => self.out.push('*'),
            "td" | "th" => {
                if !self.out.ends_with('\n') && !self.out.ends_with("| ") && !self.out.is_empty() {
                    self.out.push_str(" | ");
                }
            }
            "img" => {
                if let Some(alt) = extract_attr(attrs, "alt")
                    && !alt.trim().is_empty()
                {
                    let _ = write!(self.out, "[{}]", decode_html_entities(alt.trim()));
                }
            }
            _ => {}
        }
    }

    fn close_tag(&mut self, tag: &str) {
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" => {
                self.ensure_blank_line();
            }
            "div" | "section" | "article" | "main" | "tr" | "li" => {
                self.ensure_newline();
            }
            "blockquote" => {
                self.in_blockquote = false;
                self.ensure_blank_line();
            }
            "pre" => {
                if !self.out.ends_with('\n') {
                    self.out.push('\n');
                }
                self.out.push_str("```\n\n");
                self.in_pre = false;
            }
            "code" => {
                if !self.in_pre && self.in_code {
                    self.out.push('`');
                    self.in_code = false;
                }
            }
            "ul" | "ol" => {
                self.list_stack.pop();
                self.ensure_blank_line();
            }
            "a" => {
                if let Some(frame) = self.link_stack.pop() {
                    let link_text = self.out[frame.text_start..].trim().to_owned();
                    if link_text.is_empty() || frame.href.is_empty() || frame.href.starts_with('#')
                    {
                        return;
                    }
                    self.out.truncate(frame.text_start);
                    let _ = write!(self.out, "[{link_text}]({})", frame.href);
                }
            }
            "strong" | "b" => self.out.push_str("**"),
            "em" | "i" => self.out.push('*'),
            _ => {}
        }
    }

    fn push_text(&mut self, raw: &str) {
        if !self.skip_stack.is_empty() {
            return;
        }
        let decoded = decode_html_entities(raw);
        if self.in_pre {
            self.out.push_str(&decoded);
            return;
        }
        let mut saw_space = self.out.ends_with([' ', '\n', '\t']);
        for ch in decoded.chars() {
            if ch.is_whitespace() {
                if !saw_space && !self.out.is_empty() {
                    self.out.push(' ');
                    saw_space = true;
                }
            } else {
                if self.in_blockquote && self.out.ends_with('\n') {
                    self.out.push_str("> ");
                }
                self.out.push(ch);
                saw_space = false;
            }
        }
    }

    fn resolve_url(&self, href: &str) -> String {
        let trimmed = href.trim();
        if trimmed.is_empty() || trimmed.starts_with("javascript:") || trimmed.starts_with("data:")
        {
            return String::new();
        }
        if let Some(base) = &self.base
            && let Ok(joined) = base.join(trimmed)
        {
            return joined.to_string();
        }
        trimmed.to_owned()
    }

    fn ensure_newline(&mut self) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn ensure_blank_line(&mut self) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        if self.out.is_empty() {
            return;
        }
        if !self.out.ends_with('\n') {
            self.out.push_str("\n\n");
        } else if !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    fn finish(self) -> String {
        let mut cleaned = String::with_capacity(self.out.len());
        let mut blank_run = 0_usize;
        for line in self.out.lines() {
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                blank_run += 1;
                if blank_run <= 1 && !cleaned.is_empty() {
                    cleaned.push('\n');
                }
            } else {
                blank_run = 0;
                cleaned.push_str(trimmed);
                cleaned.push('\n');
            }
        }
        cleaned.trim().to_owned()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagClosing {
    Open,
    SelfClosing,
}

fn find_tag_end(slice: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, byte) in slice.bytes().enumerate() {
        match quote {
            Some(q) if byte == q => quote = None,
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(idx),
            Some(_) | None => {}
        }
    }
    None
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn should_skip_element(tag: &str, attrs: &str) -> bool {
    if matches!(
        tag,
        "script" | "style" | "noscript" | "iframe" | "svg" | "nav" | "header" | "footer" | "aside"
    ) {
        return true;
    }
    if let Some(role) = extract_attr(attrs, "role")
        && matches!(
            role.to_ascii_lowercase().as_str(),
            "navigation" | "banner" | "contentinfo"
        )
    {
        return true;
    }
    for attr_name in ["class", "id"] {
        if let Some(value) = extract_attr(attrs, attr_name) {
            let lower = value.to_ascii_lowercase();
            if lower.split_whitespace().any(|tok| {
                matches!(
                    tok,
                    "sidebar"
                        | "navigation"
                        | "nav"
                        | "menu"
                        | "advertisement"
                        | "ads"
                        | "ad-container"
                        | "related-posts"
                        | "comments"
                        | "social-share"
                )
            }) {
                return true;
            }
        }
    }
    false
}
