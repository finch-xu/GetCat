//! Streaming, panic-free XML and HTML indentation pretty-printer.
//!
//! Performs a single-pass lexical scan with one-token lookahead so inline leaf elements such as
//! `<title>Hello</title>` and empty pairs `<empty></empty>` remain compact on one line, while
//! nested markup is formatted with 2-space indentation. Preserves CDATA, comments, processing
//! instructions, DOCTYPE declarations, HTML void elements, and raw text blocks (`<script>`,
//! `<style>`, `<pre>`, `<textarea>`) verbatim without building a DOM.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::body::pretty::{CHECK_INTERVAL, MAX_INDENT_DEPTH};
use crate::body::text::TextDoc;

const INLINE_TEXT_MAX_BYTES: usize = 200;

const INDENT_SPACES: &str = "                                                                                                                                ";

/// Pretty-prints XML or HTML bytes into a 2-space indented UTF-8 `String`.
pub fn pretty_xml(input: &[u8]) -> String {
    pretty_xml_cancellable(input, || false).unwrap_or_default()
}

/// Cancellable variant of [`pretty_xml`]. Checks `should_cancel` at startup and at least once
/// every [`CHECK_INTERVAL`] input bytes, returning `None` if cancelled.
pub fn pretty_xml_cancellable(
    input: &[u8],
    mut should_cancel: impl FnMut() -> bool,
) -> Option<String> {
    if should_cancel() {
        return None;
    }
    let text = match std::str::from_utf8(input) {
        Ok(s) => std::borrow::Cow::Borrowed(s),
        Err(_) => String::from_utf8_lossy(input),
    };
    format_markup(&text, &mut should_cancel)
}

/// Formats XML or HTML bytes and constructs a [`TextDoc`] with its line index.
pub fn pretty_xml_to_text_doc(input: &[u8]) -> TextDoc {
    pretty_xml_to_text_doc_with(input, || false).unwrap_or_else(|| TextDoc::new(String::new()))
}

/// Cancellable variant of [`pretty_xml_to_text_doc`] taking an `AtomicBool` cancel flag.
pub fn pretty_xml_to_text_doc_cancellable(input: &[u8], cancel: &AtomicBool) -> Option<TextDoc> {
    pretty_xml_to_text_doc_with(input, || cancel.load(Ordering::Relaxed))
}

/// Cancellable variant of [`pretty_xml_to_text_doc`].
pub fn pretty_xml_to_text_doc_with(
    input: &[u8],
    mut should_cancel: impl FnMut() -> bool,
) -> Option<TextDoc> {
    let formatted = pretty_xml_cancellable(input, &mut should_cancel)?;
    TextDoc::new_cancellable(formatted, should_cancel)
}

#[derive(Debug, Clone, Copy)]
enum Token<'a> {
    StartTag { name: &'a str, raw: &'a str },
    SelfClosing { raw: &'a str },
    EndTag { name: &'a str, raw: &'a str },
    RawElement { raw: &'a str },
    Comment { raw: &'a str },
    Cdata { raw: &'a str },
    ProcessingInstruction { raw: &'a str },
    Declaration { raw: &'a str },
    Text { raw: &'a str },
}

struct Tokenizer<'a> {
    src: &'a str,
    pos: usize,
    last_check: usize,
    peeked: Option<Token<'a>>,
}

impl<'a> Tokenizer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            last_check: 0,
            peeked: None,
        }
    }

    fn check_cancel(&mut self, should_cancel: &mut impl FnMut() -> bool) -> bool {
        if self.pos.saturating_sub(self.last_check) >= CHECK_INTERVAL {
            self.last_check = self.pos;
            return should_cancel();
        }
        false
    }

    fn peek(&mut self, should_cancel: &mut impl FnMut() -> bool) -> Result<Option<Token<'a>>, ()> {
        if self.peeked.is_none() {
            self.peeked = self.scan_next(should_cancel)?;
        }
        Ok(self.peeked)
    }

    fn next_token(
        &mut self,
        should_cancel: &mut impl FnMut() -> bool,
    ) -> Result<Option<Token<'a>>, ()> {
        if let Some(tok) = self.peeked.take() {
            return Ok(Some(tok));
        }
        self.scan_next(should_cancel)
    }

    fn scan_next(
        &mut self,
        should_cancel: &mut impl FnMut() -> bool,
    ) -> Result<Option<Token<'a>>, ()> {
        if self.check_cancel(should_cancel) {
            return Err(());
        }
        if self.pos >= self.src.len() {
            return Ok(None);
        }
        let rest = &self.src[self.pos..];
        if !rest.starts_with('<') {
            let end = rest.find('<').unwrap_or(rest.len());
            let raw = &rest[..end];
            self.pos += end;
            return Ok(Some(Token::Text { raw }));
        }

        // Comment: <!-- ... -->
        if let Some(after) = rest.strip_prefix("<!--") {
            let end = after
                .find("-->")
                .map(|rel| 4 + rel + 3)
                .unwrap_or(rest.len());
            let raw = &rest[..end];
            self.pos += end;
            return Ok(Some(Token::Comment { raw }));
        }

        // CDATA: <![CDATA[ ... ]]>
        if let Some(after) = rest.strip_prefix("<![CDATA[") {
            let end = after
                .find("]]>")
                .map(|rel| 9 + rel + 3)
                .unwrap_or(rest.len());
            let raw = &rest[..end];
            self.pos += end;
            return Ok(Some(Token::Cdata { raw }));
        }

        // Processing instruction: <? ... ?>
        if let Some(after) = rest.strip_prefix("<?") {
            let end = after
                .find("?>")
                .map(|rel| 2 + rel + 2)
                .unwrap_or(rest.len());
            let raw = &rest[..end];
            self.pos += end;
            return Ok(Some(Token::ProcessingInstruction { raw }));
        }

        // DOCTYPE or other declaration: <! ... >
        if rest.starts_with("<!") {
            let end = find_tag_end(rest);
            let raw = &rest[..end];
            self.pos += end;
            return Ok(Some(Token::Declaration { raw }));
        }

        // End tag: </name ...>
        if rest.starts_with("</") {
            let end = find_tag_end(rest);
            let raw = &rest[..end];
            self.pos += end;
            let name = extract_tag_name(&raw[2..]);
            return Ok(Some(Token::EndTag { name, raw }));
        }

        // Start or self-closing tag: <name ...>
        // Per XML/HTML grammar, a start tag name must immediately follow `<` with a letter,
        // `_`, or non-ASCII character (never whitespace such as `a < b`).
        let starts_tag_name = rest[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || !c.is_ascii());
        if !starts_tag_name {
            // Stray '<' that is not a valid tag; treat as plain text up to the next '<'.
            let next_lt = rest[1..].find('<').map(|rel| rel + 1).unwrap_or(rest.len());
            let text_raw = &rest[..next_lt];
            self.pos += next_lt;
            return Ok(Some(Token::Text { raw: text_raw }));
        }
        let end = find_tag_end(rest);
        let raw = &rest[..end];
        let name = extract_tag_name(&raw[1..]);

        let is_self_closing = raw.ends_with("/>");
        if is_self_closing {
            self.pos += end;
            return Ok(Some(Token::SelfClosing { raw }));
        }

        // Preserve verbatim content for raw/preformatted HTML elements.
        if is_raw_preserve_tag(name) {
            if let Some(close_end) = find_closing_tag_end(&rest[end..], name) {
                let total = end + close_end;
                let whole = &rest[..total];
                self.pos += total;
                return Ok(Some(Token::RawElement { raw: whole }));
            }
            // Unclosed raw element: consume the remainder verbatim without breaking indentation.
            let whole = rest;
            self.pos += whole.len();
            return Ok(Some(Token::RawElement { raw: whole }));
        }

        self.pos += end;
        Ok(Some(Token::StartTag { name, raw }))
    }
}

/// Finds the byte index immediately after the closing `>` of a tag, respecting quoted attributes.
fn find_tag_end(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut i = 1usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return i + 1,
                _ => {}
            },
        }
        i += 1;
    }
    bytes.len()
}

/// Extracts the leading XML/HTML tag name slice right after `<` or `</`.
fn extract_tag_name(after_lt: &str) -> &str {
    let trimmed = after_lt.trim_start();
    let end = trimmed
        .find(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/'))
        .unwrap_or(trimmed.len());
    &trimmed[..end]
}

fn is_html_void_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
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

fn is_raw_preserve_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "script" | "style" | "pre" | "textarea"
    )
}

/// Scans `tail` (immediately after `<tag ...>`) for the matching `</tag>` end tag
/// (case-insensitive) and returns the byte offset right after its closing `>`.
fn find_closing_tag_end(tail: &str, name: &str) -> Option<usize> {
    let bytes = tail.as_bytes();
    let name_len = name.len();
    let mut i = 0usize;
    while i + 2 + name_len < bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && tail.is_char_boundary(i + 2 + name_len)
            && tail[i + 2..i + 2 + name_len].eq_ignore_ascii_case(name)
        {
            let mut j = i + 2 + name_len;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'>' {
                return Some(j + 1);
            }
        }
        i += 1;
    }
    None
}

fn push_indent(out: &mut String, depth: usize) {
    if !out.is_empty() {
        out.push('\n');
    }
    let spaces = depth.min(MAX_INDENT_DEPTH) * 2;
    out.push_str(&INDENT_SPACES[..spaces]);
}

fn contains_lt_cancellable(src: &str, should_cancel: &mut impl FnMut() -> bool) -> Option<bool> {
    let bytes = src.as_bytes();
    let mut offset = 0usize;
    while offset < bytes.len() {
        if offset > 0 && should_cancel() {
            return None;
        }
        let end = (offset + CHECK_INTERVAL).min(bytes.len());
        if memchr::memchr(b'<', &bytes[offset..end]).is_some() {
            return Some(true);
        }
        offset = end;
    }
    Some(false)
}

fn format_markup(src: &str, should_cancel: &mut impl FnMut() -> bool) -> Option<String> {
    if !contains_lt_cancellable(src, should_cancel)? {
        return Some(src.to_string());
    }

    let mut out = String::with_capacity(src.len().saturating_add(src.len() / 4));
    let mut tok = Tokenizer::new(src);
    let mut depth: usize = 0;
    let mut saw_markup = false;

    while let Some(token) = tok.next_token(should_cancel).ok()? {
        match token {
            Token::StartTag { name, raw } => {
                saw_markup = true;
                push_indent(&mut out, depth);
                out.push_str(raw);
                if is_html_void_tag(name) {
                    continue;
                }
                // Check if this element is empty (`<a></a>`) or an inline leaf (`<a>text</a>`).
                match tok.peek(should_cancel).ok()? {
                    Some(Token::EndTag {
                        name: close_name,
                        raw: close_raw,
                    }) if close_name.eq_ignore_ascii_case(name) => {
                        let _ = tok.next_token(should_cancel).ok()?;
                        out.push_str(close_raw);
                    }
                    Some(Token::Text { raw: text_raw }) => {
                        let _ = tok.next_token(should_cancel).ok()?;
                        let trimmed = text_raw.trim();
                        if trimmed.is_empty() {
                            // Whitespace-only between open and close tag -> keep compact pair.
                            if let Some(Token::EndTag {
                                name: close_name,
                                raw: close_raw,
                            }) = tok.peek(should_cancel).ok()?
                                && close_name.eq_ignore_ascii_case(name)
                            {
                                let _ = tok.next_token(should_cancel).ok()?;
                                out.push_str(close_raw);
                            } else {
                                depth += 1;
                            }
                        } else if !trimmed.contains('\n') && trimmed.len() <= INLINE_TEXT_MAX_BYTES
                        {
                            if let Some(Token::EndTag {
                                name: close_name,
                                raw: close_raw,
                            }) = tok.peek(should_cancel).ok()?
                                && close_name.eq_ignore_ascii_case(name)
                            {
                                let _ = tok.next_token(should_cancel).ok()?;
                                out.push_str(trimmed);
                                out.push_str(close_raw);
                            } else {
                                depth += 1;
                                push_indent(&mut out, depth);
                                out.push_str(trimmed);
                            }
                        } else {
                            depth += 1;
                            emit_multiline_text(&mut out, trimmed, depth);
                        }
                    }
                    _ => {
                        depth += 1;
                    }
                }
            }
            Token::EndTag { raw, .. } => {
                saw_markup = true;
                depth = depth.saturating_sub(1);
                push_indent(&mut out, depth);
                out.push_str(raw);
            }
            Token::SelfClosing { raw }
            | Token::Comment { raw }
            | Token::Cdata { raw }
            | Token::ProcessingInstruction { raw }
            | Token::Declaration { raw }
            | Token::RawElement { raw } => {
                saw_markup = true;
                push_indent(&mut out, depth);
                out.push_str(raw);
            }
            Token::Text { raw } => {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    emit_multiline_text(&mut out, trimmed, depth);
                }
            }
        }
    }

    if !saw_markup {
        return Some(src.to_string());
    }

    Some(out)
}

fn emit_multiline_text(out: &mut String, trimmed: &str, depth: usize) {
    for line in trimmed.lines() {
        let piece = line.trim();
        if !piece.is_empty() {
            push_indent(out, depth);
            out.push_str(piece);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_nested_xml_with_prolog_comment_and_cdata() {
        let input = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<root><item id="1"><name>Alice</name><empty/></item>"#,
            r#"<!-- note --><![CDATA[<raw>&</raw>]]></root>"#,
        );
        let expected = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<root>\n",
            "  <item id=\"1\">\n",
            "    <name>Alice</name>\n",
            "    <empty/>\n",
            "  </item>\n",
            "  <!-- note -->\n",
            "  <![CDATA[<raw>&</raw>]]>\n",
            "</root>",
        );
        assert_eq!(pretty_xml(input.as_bytes()), expected);
    }

    #[test]
    fn formats_html_void_elements_and_preserves_script_and_pre() {
        let input = concat!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Demo</title></head>",
            "<body><p>Hello<br>World</p><pre>  line 1\n    line 2</pre>",
            "<script>if (a < b && c > d) { alert('>'); }</script></body></html>",
        );
        let expected = concat!(
            "<!DOCTYPE html>\n",
            "<html>\n",
            "  <head>\n",
            "    <meta charset=\"utf-8\">\n",
            "    <title>Demo</title>\n",
            "  </head>\n",
            "  <body>\n",
            "    <p>\n",
            "      Hello\n",
            "      <br>\n",
            "      World\n",
            "    </p>\n",
            "    <pre>  line 1\n    line 2</pre>\n",
            "    <script>if (a < b && c > d) { alert('>'); }</script>\n",
            "  </body>\n",
            "</html>",
        );
        assert_eq!(pretty_xml(input.as_bytes()), expected);
    }

    #[test]
    fn preserves_empty_pairs_and_quoted_attribute_angles() {
        let input = r#"<root data-expr="a > b && c < d"><empty>   </empty></root>"#;
        let expected = "<root data-expr=\"a > b && c < d\">\n  <empty></empty>\n</root>";
        assert_eq!(pretty_xml(input.as_bytes()), expected);
    }

    #[test]
    fn is_idempotent_on_formatted_xml() {
        let input = r#"<?xml version="1.0"?><a x="1"><b>text</b><c/></a>"#;
        let once = pretty_xml(input.as_bytes());
        assert_eq!(pretty_xml(once.as_bytes()), once);
    }

    #[test]
    fn handles_malformed_and_invalid_utf8_without_panicking() {
        let _ = pretty_xml(b"<<<>>>");
        let _ = pretty_xml(b"<unclosed attr=\"abc");
        let _ = pretty_xml(b"</extra></close>");
        let _ = pretty_xml(b"<!-- unterminated comment");
        let _ = pretty_xml(b"<![CDATA[ unterminated");
        let _ = pretty_xml(b"<script>unclosed script");
        let invalid = [0xFF, 0xFE, b'<', b'a', b'>', b'x', b'<', b'/', b'a', b'>'];
        let formatted = pretty_xml(&invalid);
        assert!(formatted.contains("<a>x</a>"));
    }

    #[test]
    fn caps_indentation_depth_and_supports_cancellation() {
        let deep = format!(
            "{}x{}",
            "<a>".repeat(MAX_INDENT_DEPTH * 2),
            "</a>".repeat(MAX_INDENT_DEPTH * 2)
        );
        let formatted = pretty_xml(deep.as_bytes());
        let max_indent = formatted
            .lines()
            .map(|l| l.len() - l.trim_start().len())
            .max()
            .unwrap_or(0);
        assert_eq!(max_indent, MAX_INDENT_DEPTH * 2);

        assert_eq!(pretty_xml_cancellable(b"<a><b/></a>", || true), None);
        let doc = pretty_xml_to_text_doc(b"<a><b>1</b></a>");
        assert_eq!(doc.line_count(), 3);
        assert_eq!(doc.line(1), "  <b>1</b>");
    }

    #[test]
    fn preserves_tagless_text_and_stray_angle_indentation_verbatim() {
        let indented_json = "{\n    \"code\":\"1\",\n    \"data\":[\n        {\"date\":\"\",\n        \"temperature\":\" ~ \"\n        }\n    ]\n}";
        assert_eq!(pretty_xml(indented_json.as_bytes()), indented_json);

        let stray_angle_code = "if a < b:\n    return 1\n  else:\n    return 0";
        assert_eq!(pretty_xml(stray_angle_code.as_bytes()), stray_angle_code);
    }
}
