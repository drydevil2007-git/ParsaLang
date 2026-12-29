//! Milestone 28: HTML subset parser + line layout for the browser.
//!
//! Pure logic (no network, no graphics) so the kernel browser app and
//! the host tests share the exact parser. `parse_html` walks tags and
//! text, collecting styled blocks (h1-h3, paragraphs, list items,
//! preformatted code, links, horizontal rules) and the `<title>`;
//! `layout` wraps each block into screen lines for the browser window
//! using a caller-supplied glyph-width function, so Persian RTL text
//! wraps by the same shaped metrics the compositor draws with.
//! The single loaded page lives in the module-level `PAGE` slot; the
//! shell owns loading/scrolling (IRQs masked) and the compositor
//! reads it while rendering (also IRQs masked).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    H1,
    H2,
    H3,
    Body,
    ListItem,
    Code,
    Link,
    #[allow(dead_code)]
    Muted,
    Rule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub style: Style,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub style: Style,
    pub indent: i32,
}

#[derive(Clone, Debug)]
pub struct Document {
    pub url: String,
    pub title: String,
    pub lines: Vec<Line>,
    pub scroll: usize,
}

static mut PAGE: Option<Document> = None;

fn page() -> Option<&'static mut Document> {
    unsafe { (&mut *(&raw mut PAGE)).as_mut() }
}

pub fn set_page(url: &str, title: &str, lines: Vec<Line>) {
    unsafe {
        *(&raw mut PAGE) = Some(Document {
            url: url.to_string(),
            title: title.to_string(),
            lines,
            scroll: 0,
        });
    }
}

pub fn has_page() -> bool {
    unsafe { (&*(&raw const PAGE)).is_some() }
}

pub fn line_count() -> usize {
    page().map_or(0, |d| d.lines.len())
}

pub fn line_at(i: usize) -> Option<Line> {
    page().and_then(|d| d.lines.get(i).cloned())
}

pub fn scroll_pos() -> usize {
    page().map_or(0, |d| d.scroll)
}

pub fn title() -> String {
    page().map_or_else(String::new, |d| d.title.clone())
}

pub fn url() -> String {
    page().map_or_else(String::new, |d| d.url.clone())
}

/// Scroll the loaded page by `delta` lines (clamped). Returns
/// `(offset, total_lines)` or None when no page is loaded.
pub fn scroll_by(delta: i32) -> Option<(usize, usize)> {
    let d = page()?;
    let total = d.lines.len();
    let next = d.scroll as i64 + delta as i64;
    d.scroll = next.clamp(0, total.saturating_sub(1) as i64) as usize;
    Some((d.scroll, total))
}

#[allow(dead_code)] // used by host tests; reserved for click-to-scroll
pub fn scroll_to(pos: usize) -> Option<(usize, usize)> {
    let d = page()?;
    let total = d.lines.len();
    d.scroll = pos.min(total.saturating_sub(1));
    Some((d.scroll, total))
}

// ---------------------------------------------------------------------
// HTML parsing

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi) = s[i..].find(';') {
                if semi > 0 && semi <= 10 {
                    let ent = &s[i + 1..i + semi];
                    let decoded: Option<String> = match ent {
                        "amp" => Some("&".to_string()),
                        "lt" => Some("<".to_string()),
                        "gt" => Some(">".to_string()),
                        "quot" => Some("\"".to_string()),
                        "apos" => Some("'".to_string()),
                        "nbsp" => Some(" ".to_string()),
                        "mdash" => Some("\u{2014}".to_string()),
                        "ndash" => Some("\u{2013}".to_string()),
                        "hellip" => Some("\u{2026}".to_string()),
                        "copy" => Some("\u{00A9}".to_string()),
                        "laquo" => Some("\u{00AB}".to_string()),
                        "raquo" => Some("\u{00BB}".to_string()),
                        _ => {
                            if let Some(num) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                                u32::from_str_radix(num, 16)
                                    .ok()
                                    .and_then(char::from_u32)
                                    .map(|c| c.to_string())
                            } else if let Some(num) = ent.strip_prefix('#') {
                                num.parse::<u32>()
                                    .ok()
                                    .and_then(char::from_u32)
                                    .map(|c| c.to_string())
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(d) = decoded {
                        out.push_str(&d);
                        i += semi + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn attr_value(attrs: &str, key: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(pos) = lower[search..].find(key) {
        let start = search + pos;
        let prev_ok = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let after = &attrs[start + key.len()..];
        let after_trim = after.trim_start();
        if prev_ok && after_trim.starts_with('=') {
            let val = after_trim[1..].trim_start();
            if let Some(rest) = val.strip_prefix('"') {
                if let Some(e) = rest.find('"') {
                    return Some(decode_entities(&rest[..e]));
                }
            } else if let Some(rest) = val.strip_prefix('\'') {
                if let Some(e) = rest.find('\'') {
                    return Some(decode_entities(&rest[..e]));
                }
            } else {
                let end = val.find(|c: char| c.is_whitespace()).unwrap_or(val.len());
                return Some(decode_entities(&val[..end]));
            }
        }
        search = start + key.len();
    }
    None
}

fn flush_block(blocks: &mut Vec<Block>, style: Style, text: &mut String, pre: bool) {
    let decoded = decode_entities(text);
    let t = if pre {
        decoded.trim_matches('\n').to_string()
    } else {
        collapse_ws(&decoded)
    };
    let t = t.trim().to_string();
    if !t.is_empty() {
        blocks.push(Block { style, text: t });
    }
    text.clear();
}

/// Parse the supported HTML subset into `(title, blocks)`.
pub fn parse_html(html: &str) -> (String, Vec<Block>) {
    let mut blocks: Vec<Block> = Vec::new();
    let mut title = String::new();
    let mut cur_style = Style::Body;
    let mut cur_text = String::new();
    let mut in_title = false;
    let mut pre = false;
    let mut skip_until: Option<&'static str> = None;
    let mut link_href: Option<String> = None;
    let mut link_started_empty = false;
    let bytes = html.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(endtag) = skip_until {
            if html[i..].to_ascii_lowercase().starts_with(endtag) {
                i += endtag.len();
                skip_until = None;
            } else {
                i += html[i..].chars().next().map_or(1, |c| c.len_utf8());
            }
            continue;
        }
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i = i + 4 + end + 3;
                    continue;
                }
                break;
            }
            let Some(rel) = html[i..].find('>') else { break };
            let tag_raw = &html[i + 1..i + rel];
            let tag = tag_raw.trim();
            let (closing, name_part) = if let Some(rest) = tag.strip_prefix('/') {
                (true, rest.trim_start())
            } else {
                (false, tag)
            };
            let name_end = name_part
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(name_part.len());
            let name = name_part[..name_end].to_ascii_lowercase();
            let attrs = &name_part[name_end..];
            match name.as_str() {
                "script" => {
                    if !closing {
                        skip_until = Some("</script>");
                    }
                }
                "style" => {
                    if !closing {
                        skip_until = Some("</style>");
                    }
                }
                "title" => {
                    if closing {
                        in_title = false;
                        title = collapse_ws(&decode_entities(&title)).trim().to_string();
                    } else {
                        in_title = true;
                    }
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    flush_block(&mut blocks, cur_style, &mut cur_text, pre);
                    if closing {
                        flush_block(&mut blocks, cur_style, &mut cur_text, pre);
                        cur_style = Style::Body;
                    } else {
                        cur_style = match name.as_str() {
                            "h1" => Style::H1,
                            "h2" => Style::H2,
                            _ => Style::H3,
                        };
                    }
                }
                "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "nav"
                | "aside" | "table" | "tr" | "blockquote" | "ul" | "ol" => {
                    flush_block(&mut blocks, cur_style, &mut cur_text, pre);
                    if !matches!(name.as_str(), "ul" | "ol") || closing {
                        cur_style = Style::Body;
                    }
                }
                "li" => {
                    flush_block(&mut blocks, cur_style, &mut cur_text, pre);
                    if closing {
                        flush_block(&mut blocks, Style::ListItem, &mut cur_text, pre);
                        cur_style = Style::Body;
                    } else {
                        cur_style = Style::ListItem;
                        cur_text.push_str("- ");
                    }
                }
                "pre" => {
                    flush_block(&mut blocks, cur_style, &mut cur_text, pre);
                    pre = !closing;
                    cur_style = if closing { Style::Body } else { Style::Code };
                }
                "br" => {
                    if pre {
                        cur_text.push('\n');
                    } else {
                        cur_text.push(' ');
                    }
                }
                "hr" => {
                    flush_block(&mut blocks, cur_style, &mut cur_text, pre);
                    blocks.push(Block {
                        style: Style::Rule,
                        text: String::new(),
                    });
                }
                "a" => {
                    if closing {
                        if let Some(href) = link_href.take() {
                            if !href.starts_with('#') && !href.is_empty() {
                                cur_text.push_str(" [");
                                cur_text.push_str(&href);
                                cur_text.push(']');
                            }
                        }
                        if link_started_empty {
                            flush_block(&mut blocks, Style::Link, &mut cur_text, pre);
                            cur_style = Style::Body;
                            link_started_empty = false;
                        }
                    } else if let Some(href) = attr_value(attrs, "href") {
                        link_href = Some(href);
                        if cur_text.trim().is_empty() {
                            cur_text.clear();
                            cur_style = Style::Link;
                            link_started_empty = true;
                        }
                    }
                }
                _ => {}
            }
            i = i + rel + 1;
            continue;
        }
        let ch = html[i..].chars().next().unwrap();
        if in_title {
            title.push(ch);
        } else {
            cur_text.push(ch);
        }
        i += ch.len_utf8();
    }
    flush_block(&mut blocks, cur_style, &mut cur_text, pre);
    (title, blocks)
}

// ---------------------------------------------------------------------
// Line layout

fn place_word(
    out: &mut Vec<String>,
    cur: &mut String,
    word: &str,
    max_w: i32,
    num: i32,
    den: i32,
    measure: &dyn Fn(&str, i32, i32) -> i32,
) {
    if !cur.is_empty() {
        let mut test = cur.clone();
        test.push(' ');
        test.push_str(word);
        if measure(&test, num, den) <= max_w {
            *cur = test;
            return;
        }
        out.push(core::mem::take(cur));
    }
    if measure(word, num, den) <= max_w {
        cur.push_str(word);
        return;
    }
    let mut chunk = String::new();
    for ch in word.chars() {
        let mut test = chunk.clone();
        test.push(ch);
        if !chunk.is_empty() && measure(&test, num, den) > max_w {
            out.push(core::mem::take(&mut chunk));
        }
        chunk.push(ch);
    }
    *cur = chunk;
}

/// Greedy word wrap by pixel width using the supplied measure
/// function `measure(text, scale_num, scale_den) -> width`.
pub fn wrap_text(
    text: &str,
    max_w: i32,
    num: i32,
    den: i32,
    measure: &dyn Fn(&str, i32, i32) -> i32,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        place_word(&mut out, &mut cur, word, max_w, num, den, measure);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn style_scale(style: Style) -> (i32, i32) {
    match style {
        Style::H1 => (1, 1),
        Style::H2 => (5, 6),
        Style::H3 => (2, 3),
        Style::Code => (1, 2),
        _ => (2, 3),
    }
}

/// Wrap styled blocks into screen lines for `width` pixels.
pub fn layout(
    blocks: &[Block],
    width: i32,
    measure: &dyn Fn(&str, i32, i32) -> i32,
) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for b in blocks {
        match b.style {
            Style::Rule => {
                lines.push(Line {
                    text: String::new(),
                    style: Style::Rule,
                    indent: 0,
                });
            }
            Style::Code => {
                for raw in b.text.split('\n') {
                    for l in wrap_text(raw, width - 28, 1, 2, measure) {
                        lines.push(Line {
                            text: l,
                            style: Style::Code,
                            indent: 14,
                        });
                    }
                }
            }
            Style::ListItem => {
                for (i, l) in wrap_text(&b.text, width - 20, 2, 3, measure)
                    .into_iter()
                    .enumerate()
                {
                    lines.push(Line {
                        text: if i == 0 { l } else { format!("  {}", l) },
                        style: Style::ListItem,
                        indent: 16,
                    });
                }
            }
            other => {
                let (num, den) = style_scale(other);
                for l in wrap_text(&b.text, width, num, den, measure) {
                    lines.push(Line {
                        text: l,
                        style: other,
                        indent: 0,
                    });
                }
            }
        }
        if b.style != Style::ListItem {
            lines.push(Line {
                text: String::new(),
                style: Style::Body,
                indent: 0,
            });
        }
    }
    while lines.last().is_some_and(|l| l.text.is_empty() && l.style == Style::Body) {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ascii_measure(text: &str, num: i32, den: i32) -> i32 {
        text.chars().count() as i32 * 12 * num / den
    }

    #[test]
    fn parse_blocks_title_and_entities() {
        let html = r#"<!doctype html>
<html><head><title>  ParsaOS &amp; Web  </title>
<style>body { color: red; }</style>
<script>alert("no");</script></head>
<body>
<h1>سلام ParsaOS</h1>
<p>First paragraph with <b>bold</b> &amp; entities: &lt;tag&gt; &#1587;&#1604;&#1575;&#1605; &nbsp;end.</p>
<h2>Second heading</h2>
<p>Line one<br>line two</p>
<ul><li>alpha</li><li>beta &mdash; two</li></ul>
<pre>fn main() {
    println!("hi");
}</pre>
<a href="/about.html">About</a>
<hr>
<p>Last &hellip;</p>
</body></html>"#;
        let (title, blocks) = parse_html(html);
        assert_eq!(title, "ParsaOS & Web");
        let texts: Vec<(Style, &str)> = blocks.iter().map(|b| (b.style, b.text.as_str())).collect();
        assert_eq!(
            texts,
            vec![
                (Style::H1, "سلام ParsaOS"),
                (Style::Body, "First paragraph with bold & entities: <tag> سلام end."),
                (Style::H2, "Second heading"),
                (Style::Body, "Line one line two"),
                (Style::ListItem, "- alpha"),
                (Style::ListItem, "- beta — two"),
                (Style::Code, "fn main() {\n    println!(\"hi\");\n}"),
                (Style::Link, "About [/about.html]"),
                (Style::Rule, ""),
                (Style::Body, "Last …"),
            ]
        );
    }

    #[test]
    fn parser_skips_comments_and_unknown_tags() {
        let html = "<!-- hidden --><div><span>Hello</span> <em>world</em></div>";
        let (title, blocks) = parse_html(html);
        assert!(title.is_empty());
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, "Hello world");
        // unclosed script hides the rest
        let (_, b2) = parse_html("<p>visible</p><script>var x = 1;");
        assert_eq!(b2.len(), 1);
        assert_eq!(b2[0].text, "visible");
    }

    #[test]
    fn wrap_ascii_words() {
        let measure = |t: &str, n: i32, d: i32| ascii_measure(t, n, d);
        // width 120px, 12px per char => 10 chars per line
        let lines = wrap_text("one two three four five", 120, 1, 1, &measure);
        assert_eq!(lines, vec!["one two", "three four", "five"]);
        let lines = wrap_text("abcdefghijklmno", 120, 1, 1, &measure);
        assert_eq!(lines, vec!["abcdefghij", "klmno"]);
        let lines = wrap_text("", 120, 1, 1, &measure);
        assert_eq!(lines, vec![""]);
    }

    #[test]
    fn layout_styles_and_spacers() {
        let html = "<h1>Title</h1><p>One two three four five six</p><ul><li>item one</li></ul><hr><pre>a\nb</pre>";
        let (_, blocks) = parse_html(html);
        let lines = layout(&blocks, 120, &ascii_measure);
        let styles: Vec<Style> = lines.iter().map(|l| l.style).collect();
        assert_eq!(
            styles,
            vec![
                Style::H1, Style::Body, // spacer
                Style::Body, Style::Body, // wrapped paragraph
                Style::Body, // spacer
                Style::ListItem,
                Style::Rule, Style::Body, // spacer
                Style::Code, Style::Code,
            ]
        );
        assert_eq!(lines[0].text, "Title");
        // H1 at 1/1 scale: 5 chars * 12 * 1 = 60 <= 120, single line
        // paragraph at 2/3: 12*2/3 = 8px per char => 15 chars per line
        assert_eq!(lines[2].text, "One two three");
        assert_eq!(lines[3].text, "four five six");
        assert_eq!(lines[5].text, "- item one");
        assert_eq!(lines[8].text, "a");
        assert_eq!(lines[9].text, "b");
    }

    #[test]
    fn page_scroll_state() {
        let lines: Vec<Line> = (0..10)
            .map(|i| Line {
                text: format!("line {}", i),
                style: Style::Body,
                indent: 0,
            })
            .collect();
        set_page("http://10.0.2.2/", "Test", lines);
        assert!(has_page());
        assert_eq!(line_count(), 10);
        assert_eq!(title(), "Test");
        assert_eq!(url(), "http://10.0.2.2/");
        assert_eq!(scroll_by(3), Some((3, 10)));
        assert_eq!(scroll_by(100), Some((9, 10)));
        assert_eq!(scroll_by(-100), Some((0, 10)));
        assert_eq!(scroll_to(7), Some((7, 10)));
        assert_eq!(line_at(7).unwrap().text, "line 7");
        assert!(line_at(99).is_none());
        assert_eq!(scroll_pos(), 7);
    }
}
