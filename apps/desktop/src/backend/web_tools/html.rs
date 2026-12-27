//! Pure-Rust HTML-to-Markdown converter and `DuckDuckGo` HTML result parser.

use std::fmt::Write as _;

use url::Url;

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
        let url = decode_duckduckgo_href(&decode_html_entities(&href));
        let title = collapse_whitespace(&strip_tags(&title_raw));

        if !title.is_empty() && url.starts_with("http") {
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
        let url = decode_duckduckgo_href(&decode_html_entities(&href));
        let title = collapse_whitespace(&strip_tags(&title_raw));
        if url.starts_with("http") && title.chars().count() >= 3 {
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

fn decode_duckduckgo_href(href: &str) -> String {
    let base = Url::parse("https://duckduckgo.com").ok();
    let parsed = Url::parse(href)
        .ok()
        .or_else(|| base.as_ref().and_then(|b| b.join(href).ok()));
    if let Some(url) = parsed {
        if let Some((_, uddg)) = url.query_pairs().find(|(key, _)| key == "uddg") {
            return uddg.into_owned();
        }
        return url.to_string();
    }
    href.to_owned()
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

#[cfg(test)]
mod tests {
    use super::{decode_html_entities, html_to_markdown, parse_duckduckgo_html};

    #[test]
    fn decode_html_entities_handles_named_numeric_and_invalid_forms() {
        let valid = decode_html_entities(
            "A&amp;B &lt;x&gt; &quot;q&quot; &apos;s&#39; &mdash;&hellip; &#20013;&#x20AC;&#X41;&nbsp;end",
        );
        assert_eq!(valid, "A&B <x> \"q\" 's' —… 中€A end");
        assert_eq!(
            decode_html_entities(
                "&amp;lt; &unknown; &amp &lt; &#xD800; &#x110000; &#000000000065;"
            ),
            "&lt; &unknown; &amp < &#xD800; &#x110000; &#000000000065;"
        );
    }

    #[test]
    fn html_to_markdown_handles_nested_lists_links_and_unsafe_hrefs() {
        let html = r#"<article>
          <p><a href="/docs?a=1&amp;b=2" title="1 > 0"><strong>API</strong> <code>v2</code></a></p>
          <p><a href="javascript:alert(1)">Run</a> <a href="data:text/plain,x">Blob</a> <a href="/empty">   </a></p>
          <p><img src="/a.png" alt="Logo &amp; Mark"><img src="/b.png" alt="   "></p>
          <ol><li>Step <strong>one</strong><ul><li>Sub <em>alpha</em></li><li>Sub <code>beta</code></li></ul></li><li>Step two</li></ol>
        </article>"#;
        assert_eq!(
            html_to_markdown(html, "https://example.com/guide/intro"),
            "[**API** `v2`](https://example.com/docs?a=1&b=2)\n\nRun Blob\n\n[Logo & Mark]\n\n\
             1. Step **one**\n  - Sub *alpha*\n  - Sub `beta`\n\n2. Step two"
        );
        assert_eq!(html_to_markdown("<a href='#sec'>Jump</a>", ""), "Jump");
    }

    #[test]
    fn html_to_markdown_skips_nested_non_content_and_keeps_near_matches() {
        let html = r#"<?xml version="1.0"?><!-- top comment -->
        <div role="BANNER">Banner</div><aside>Promo</aside><svg><text>Icon</text></svg><noscript>NoJS</noscript>
        <div class="box sidebar"><div>nested ad</div>still hidden<br>tail</div>
        <section id="related-posts">More links</section><div class="ads" />
        <div class="article-comments"><p>Keep discussion</p></div>
        <div id="my-sidebar"><p>Keep near-match</p></div><!-- unclosed tail"#;
        assert_eq!(
            html_to_markdown(html, "https://example.com"),
            "Keep discussion\n\nKeep near-match"
        );
    }

    #[test]
    fn html_to_markdown_normalizes_whitespace_and_preserves_pre_indent() {
        let html = "<article><p>  Alpha   &nbsp;&nbsp;   Beta\n\t  Gamma  </p><br><br><br>\
            <blockquote>Line one<br>Line two</blockquote>\
            <pre><code>  fn main() {\n      let x = 1;   \n\n\n  }</code></pre></article>";
        assert_eq!(
            html_to_markdown(html, "https://example.com"),
            "Alpha Beta Gamma\n\n> Line one\n> Line two\n\n\
             ```\n  fn main() {\n      let x = 1;\n\n  }\n```"
        );
    }

    #[test]
    fn parse_duckduckgo_html_cleans_nested_tags_and_filters_invalid_links() {
        let html = r#"<a class="result__a" href="javascript:void(0)">Bad Link</a>
        <a class="result__a" href="https://example.com/empty"><span>   </span></a>
        <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.rs%2F&amp;rut=1"><b>Rust</b>   <span>Docs &amp; API</span></a>
        <div class="result__snippet">  Fast &amp;&nbsp;&nbsp;safe <b>code&#39;s</b>   guide.  </div>"#;
        let refs = parse_duckduckgo_html(html, 5);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].title, "Rust Docs & API");
        assert_eq!(refs[0].url, "https://docs.rs/");
        assert_eq!(refs[0].chunk, "Fast & safe code's guide.");

        let fallback = r#"<a href="javascript:void(0)">Skip JS</a><a href="https://a.test">Go</a><a href="https://b.test/p">  <b>Rust</b>&nbsp;Book  </a>"#;
        let fb = parse_duckduckgo_html(fallback, 5);
        assert_eq!(fb.len(), 1);
        assert_eq!(fb[0].title, "Rust Book");
        assert_eq!(fb[0].url, "https://b.test/p");
    }
}
