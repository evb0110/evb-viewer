//! Bounded plain-text extraction for FreeText `/RC` rich text on the print path.
//!
//! No XHTML/CSS styling is interpreted and no external entities, DTDs, or
//! identifiers are ever resolved.

use super::*;

pub(crate) const MAX_RICH_TEXT_BYTES: usize = 64 * 1024;
const MAX_RICH_TEXT_DEPTH: usize = 64;

enum OptionalEntry<'a> {
    Absent,
    Present(&'a Object),
    Invalid,
}

fn resolve_optional_entry<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> OptionalEntry<'a> {
    let Ok(mut current) = dict.get(key) else {
        return OptionalEntry::Absent;
    };
    let mut seen = HashSet::new();
    for _ in 0..=PDF_REFERENCE_LIMIT {
        match current {
            Object::Null => return OptionalEntry::Absent,
            Object::Reference(id) => {
                if !seen.insert(*id) {
                    return OptionalEntry::Invalid;
                }
                match document.get_object(*id) {
                    Ok(next) => current = next,
                    Err(lopdf::Error::ObjectNotFound(_)) => return OptionalEntry::Absent,
                    Err(_) => return OptionalEntry::Invalid,
                }
            }
            other => return OptionalEntry::Present(other),
        }
    }
    OptionalEntry::Invalid
}

/// Decodes bounded stream text bytes using BOM detection first, then UTF-8,
/// then PDFDocEncoding (matching ISO 32000-1 stream text and XML `/RC`/`/RV`).
pub(crate) fn decode_stream_text_bytes(bytes: Vec<u8>) -> Option<String> {
    let has_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF])
        || bytes.starts_with(&[0xFE, 0xFF])
        || bytes.starts_with(&[0xFF, 0xFE]);
    if has_bom {
        pdf_string_to_text(&Object::string_literal(bytes))
    } else {
        match String::from_utf8(bytes) {
            Ok(text) => Some(text),
            Err(error) => pdf_string_to_text(&Object::string_literal(error.into_bytes())),
        }
    }
}

fn decode_rich_text_object(document: &Document, object: &Object) -> Option<String> {
    match object {
        Object::String(bytes, _) => {
            if bytes.len() > MAX_RICH_TEXT_BYTES {
                return None;
            }
            let decoded = pdf_string_to_text(object)?;
            (decoded.len() <= MAX_RICH_TEXT_BYTES).then_some(decoded)
        }
        Object::Stream(stream) => {
            if stream.content.is_empty() {
                return None;
            }
            let bytes = crate::decompressed_stream_with_limit_in_document(
                document,
                stream,
                MAX_RICH_TEXT_BYTES,
            )
            .ok()?;
            if bytes.len() > MAX_RICH_TEXT_BYTES {
                return None;
            }
            let decoded = decode_stream_text_bytes(bytes)?;
            (decoded.len() <= MAX_RICH_TEXT_BYTES).then_some(decoded)
        }
        _ => None,
    }
}

/// Returns the indirect stream object ID backing a FreeText's `/RC` entry when
/// `/Contents` is absent and `/RC` resolves to an indirect stream.
pub(crate) fn free_text_rc_stream_id(
    document: &Document,
    annotation: &Dictionary,
) -> Option<ObjectId> {
    if !matches!(
        resolve_optional_entry(document, annotation, b"Contents"),
        OptionalEntry::Absent
    ) {
        return None;
    }
    let Ok(mut current) = annotation.get(b"RC") else {
        return None;
    };
    let mut seen = HashSet::new();
    let mut last_id = None;
    for _ in 0..=PDF_REFERENCE_LIMIT {
        match current {
            Object::Reference(id) => {
                if !seen.insert(*id) {
                    return None;
                }
                match document.get_object(*id) {
                    Ok(next) => {
                        last_id = Some(*id);
                        current = next;
                    }
                    Err(_) => return None,
                }
            }
            Object::Stream(_) => return last_id,
            _ => return None,
        }
    }
    None
}

/// Resolves the text a FreeText print appearance should render.
///
/// Uses `/Contents` whenever it is present by PDF optional-entry semantics
/// (so an explicitly present empty `/Contents ()` is authoritative and does not
/// fall back to `/RC`). Falls back to bounded plain-text extraction from `/RC`
/// only when `/Contents` is absent, `null`, or a dangling indirect reference.
pub(crate) fn resolve_free_text_print_text(
    document: &Document,
    annotation: &Dictionary,
) -> Option<String> {
    match resolve_optional_entry(document, annotation, b"Contents") {
        OptionalEntry::Present(object) => pdf_string_to_text(object),
        OptionalEntry::Invalid => None,
        OptionalEntry::Absent => {
            let OptionalEntry::Present(rc) = resolve_optional_entry(document, annotation, b"RC")
            else {
                return None;
            };
            let decoded = decode_rich_text_object(document, rc)?;
            extract_rich_text_plain_text(&decoded)
        }
    }
}

fn is_xml_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

fn is_valid_xml_char(code: u32) -> Option<char> {
    let valid = matches!(
        code,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    );
    valid.then(|| char::from_u32(code)).flatten()
}

fn is_name_start_char(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || ch == ':' || (!ch.is_ascii() && ch.is_alphabetic())
}

fn is_name_char(ch: char) -> bool {
    is_name_start_char(ch)
        || ch.is_ascii_digit()
        || matches!(ch, '-' | '.' | '\u{00B7}')
        || (!ch.is_ascii() && ch.is_alphanumeric())
}

fn valid_qname(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    match name.split_once(':') {
        None => true,
        Some((prefix, local)) => !prefix.is_empty() && !local.is_empty() && !local.contains(':'),
    }
}

fn local_name(qname: &str) -> &str {
    qname.rsplit_once(':').map_or(qname, |(_, local)| local)
}

fn is_block_element(local: &str) -> bool {
    matches!(
        local.to_ascii_lowercase().as_str(),
        "body"
            | "p"
            | "div"
            | "li"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "pre"
            | "tr"
    )
}

fn is_suppressed_element(local: &str) -> bool {
    matches!(local.to_ascii_lowercase().as_str(), "style" | "script")
}

fn decode_xml_entity(raw: &str) -> Option<char> {
    match raw {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let num = raw.strip_prefix('#')?;
            let code = if let Some(hex) = num.strip_prefix('x') {
                if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                u32::from_str_radix(hex, 16).ok()?
            } else {
                if num.is_empty() || num.len() > 10 || !num.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                num.parse::<u32>().ok()?
            };
            is_valid_xml_char(code)
        }
    }
}

struct OpenElement<'a> {
    qname: &'a str,
    is_block: bool,
    is_suppressed: bool,
    is_void_br: bool,
}

struct RichTextExtractor<'a> {
    input: &'a str,
    pos: usize,
    stack: Vec<OpenElement<'a>>,
    suppressed_depth: usize,
    saw_element: bool,
    at_block_start: bool,
    pending_break: bool,
    last_was_cr: bool,
    output: String,
}

impl<'a> RichTextExtractor<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            stack: Vec::new(),
            suppressed_depth: 0,
            saw_element: false,
            at_block_start: true,
            pending_break: false,
            last_was_cr: false,
            output: String::new(),
        }
    }

    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn skip_whitespace(&mut self) {
        while let Some(ch) = self.rest().chars().next() {
            if is_xml_whitespace(ch) {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn read_name(&mut self) -> Option<&'a str> {
        let start = self.pos;
        let first = self.rest().chars().next()?;
        if !is_name_start_char(first) {
            return None;
        }
        self.pos += first.len_utf8();
        while let Some(ch) = self.rest().chars().next() {
            if is_name_char(ch) {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let name = &self.input[start..self.pos];
        valid_qname(name).then_some(name)
    }

    fn push_char(&mut self, ch: char) -> Option<()> {
        if self.output.len() + ch.len_utf8() > MAX_RICH_TEXT_BYTES {
            return None;
        }
        self.output.push(ch);
        Some(())
    }

    fn emit_line_break(&mut self) -> Option<()> {
        self.last_was_cr = false;
        if !self.output.is_empty() {
            self.pending_break = false;
            self.push_char('\n')?;
        }
        self.at_block_start = false;
        Some(())
    }

    fn mark_block_boundary(&mut self) {
        if !self.output.is_empty() && !self.output.ends_with('\n') {
            self.pending_break = true;
        }
        self.at_block_start = true;
        self.last_was_cr = false;
    }

    fn emit_decoded_chunk(&mut self, chunk: &str) -> Option<()> {
        if self.suppressed_depth > 0 || chunk.is_empty() {
            return Some(());
        }
        if self.at_block_start && chunk.chars().all(is_xml_whitespace) {
            return Some(());
        }
        if self.pending_break {
            self.push_char('\n')?;
            self.pending_break = false;
        }
        self.at_block_start = false;
        for ch in chunk.chars() {
            match ch {
                '\r' => {
                    self.push_char('\n')?;
                    self.last_was_cr = true;
                }
                '\n' => {
                    if self.last_was_cr {
                        self.last_was_cr = false;
                    } else {
                        self.push_char('\n')?;
                    }
                }
                _ => {
                    self.last_was_cr = false;
                    self.push_char(ch)?;
                }
            }
        }
        Some(())
    }

    fn parse_comment(&mut self) -> Option<()> {
        debug_assert!(self.rest().starts_with("<!--"));
        self.pos += 4;
        let end = self.rest().find("-->")?;
        let body = &self.rest()[..end];
        if body.contains("--") || body.ends_with('-') {
            return None;
        }
        self.pos += end + 3;
        Some(())
    }

    fn parse_pi(&mut self) -> Option<()> {
        debug_assert!(self.rest().starts_with("<?"));
        self.pos += 2;
        let _target = self.read_name()?;
        if let Some(next) = self.rest().chars().next() {
            if !is_xml_whitespace(next) && !self.rest().starts_with("?>") {
                return None;
            }
        }
        let end = self.rest().find("?>")?;
        self.pos += end + 2;
        Some(())
    }

    fn parse_cdata(&mut self) -> Option<()> {
        debug_assert!(self.rest().starts_with("<![CDATA["));
        if self.stack.is_empty() {
            return None;
        }
        self.pos += 9;
        let end = self.rest().find("]]>")?;
        let text = &self.rest()[..end];
        if !text
            .chars()
            .all(|ch| is_valid_xml_char(u32::from(ch)).is_some())
        {
            return None;
        }
        self.pos += end + 3;
        self.emit_decoded_chunk(text)
    }

    fn validate_attr_value(&self, value: &str) -> Option<()> {
        if value.contains('<') {
            return None;
        }
        let mut rest = value;
        while let Some(amp) = rest.find('&') {
            let after_amp = &rest[amp + 1..];
            let semi = after_amp.find(';')?;
            let _ = decode_xml_entity(&after_amp[..semi])?;
            rest = &after_amp[semi + 1..];
        }
        Some(())
    }

    fn pop_void_br_if_top(&mut self) {
        if self.stack.last().is_some_and(|frame| frame.is_void_br) {
            self.stack.pop();
        }
    }

    fn parse_start_tag(&mut self) -> Option<()> {
        debug_assert!(self.rest().starts_with('<'));
        self.pos += 1;
        let qname = self.read_name()?;
        loop {
            let ws_start = self.pos;
            self.skip_whitespace();
            let saw_ws = self.pos > ws_start;
            if self.rest().starts_with("/>") {
                self.pos += 2;
                return self.handle_open_element(qname, true);
            }
            if self.rest().starts_with('>') {
                self.pos += 1;
                return self.handle_open_element(qname, false);
            }
            if !saw_ws {
                return None;
            }
            let _attr_name = self.read_name()?;
            self.skip_whitespace();
            if !self.rest().starts_with('=') {
                return None;
            }
            self.pos += 1;
            self.skip_whitespace();
            let quote = match self.rest().as_bytes().first().copied() {
                Some(b'"') => '"',
                Some(b'\'') => '\'',
                _ => return None,
            };
            self.pos += 1;
            let end = self.rest().find(quote)?;
            let value = &self.rest()[..end];
            self.validate_attr_value(value)?;
            self.pos += end + 1;
        }
    }

    fn handle_open_element(&mut self, qname: &'a str, self_closing: bool) -> Option<()> {
        self.pop_void_br_if_top();
        if self.stack.len() >= MAX_RICH_TEXT_DEPTH {
            return None;
        }
        self.saw_element = true;
        let local = local_name(qname);
        let is_br = local.eq_ignore_ascii_case("br");
        let is_block = is_block_element(local);
        let is_suppressed = is_suppressed_element(local);

        if is_br {
            if self.suppressed_depth == 0 {
                self.emit_line_break()?;
            }
            if !self_closing {
                self.stack.push(OpenElement {
                    qname,
                    is_block: false,
                    is_suppressed: false,
                    is_void_br: true,
                });
            }
            return Some(());
        }

        if is_block && self.suppressed_depth == 0 {
            self.mark_block_boundary();
        }
        if !self_closing {
            if is_suppressed {
                self.suppressed_depth += 1;
            }
            self.stack.push(OpenElement {
                qname,
                is_block,
                is_suppressed,
                is_void_br: false,
            });
        }
        Some(())
    }

    fn parse_end_tag(&mut self) -> Option<()> {
        debug_assert!(self.rest().starts_with("</"));
        self.pos += 2;
        let qname = self.read_name()?;
        self.skip_whitespace();
        if !self.rest().starts_with('>') {
            return None;
        }
        self.pos += 1;

        if self
            .stack
            .last()
            .is_some_and(|top| top.is_void_br && top.qname != qname)
        {
            self.stack.pop();
        }
        let open = self.stack.pop()?;
        if open.qname != qname {
            return None;
        }
        if open.is_suppressed {
            self.suppressed_depth = self.suppressed_depth.saturating_sub(1);
        } else if open.is_block && self.suppressed_depth == 0 {
            self.mark_block_boundary();
        }
        Some(())
    }

    fn parse_text(&mut self) -> Option<()> {
        let len = self.rest().find('<').unwrap_or(self.rest().len());
        let raw = &self.rest()[..len];
        self.pos += len;
        if raw.contains("]]>") {
            return None;
        }
        if self.stack.is_empty() {
            return raw.chars().all(is_xml_whitespace).then_some(());
        }
        // Decode entities into a bounded scratch string so whitespace-only
        // checks and line-break normalization see the decoded characters.
        let mut decoded = String::with_capacity(raw.len().min(MAX_RICH_TEXT_BYTES));
        let mut rest = raw;
        while let Some(amp) = rest.find('&') {
            let prefix = &rest[..amp];
            if decoded.len() + prefix.len() > MAX_RICH_TEXT_BYTES {
                return None;
            }
            decoded.push_str(prefix);
            let after_amp = &rest[amp + 1..];
            let semi = after_amp.find(';')?;
            let ch = decode_xml_entity(&after_amp[..semi])?;
            if decoded.len() + ch.len_utf8() > MAX_RICH_TEXT_BYTES {
                return None;
            }
            decoded.push(ch);
            rest = &after_amp[semi + 1..];
        }
        if !rest.is_empty() {
            if decoded.len() + rest.len() > MAX_RICH_TEXT_BYTES {
                return None;
            }
            decoded.push_str(rest);
        }
        self.emit_decoded_chunk(&decoded)
    }

    fn parse(mut self) -> Option<String> {
        while self.pos < self.input.len() {
            let rest = self.rest();
            if rest.starts_with("<!--") {
                self.parse_comment()?;
            } else if rest.starts_with("<![CDATA[") {
                self.parse_cdata()?;
            } else if rest.starts_with("<!") {
                // Reject DOCTYPE, ENTITY, ELEMENT, ATTLIST, NOTATION declarations.
                return None;
            } else if rest.starts_with("<?") {
                self.parse_pi()?;
            } else if rest.starts_with("</") {
                self.parse_end_tag()?;
            } else if rest.starts_with('<') {
                self.parse_start_tag()?;
            } else {
                self.parse_text()?;
            }
        }
        self.pop_void_br_if_top();
        if !self.stack.is_empty() || !self.saw_element {
            return None;
        }
        Some(self.output)
    }
}

/// Extracts bounded plain text from an XHTML/XML `/RC` string without styling
/// or external resource resolution. Returns `None` on oversized, malformed, or
/// disallowed XML (DTD, entity declarations, unknown entities, excessive depth).
pub(crate) fn extract_rich_text_plain_text(input: &str) -> Option<String> {
    if input.len() > MAX_RICH_TEXT_BYTES {
        return None;
    }
    RichTextExtractor::new(input).parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rich_only_paragraphs_br_and_entities() {
        assert_eq!(
            extract_rich_text_plain_text(
                r#"<body xmlns="http://www.w3.org/1999/xhtml"><p><b>Rich only</b></p></body>"#
            )
            .as_deref(),
            Some("Rich only")
        );
        assert_eq!(
            extract_rich_text_plain_text(
                "<?xml version=\"1.0\"?><body>\n  <p>First &amp; &lt;second&gt;</p>\n  <p>&quot;Third&quot; &apos;Fourth&apos; &#65;&#x42;&#x1F600;</p>\n</body>"
            )
            .as_deref(),
            Some("First & <second>\n\"Third\" 'Fourth' AB😀")
        );
        assert_eq!(
            extract_rich_text_plain_text(
                "<body><p>Line 1<br/>Line 2<br>Line 3<br></br>Line 4</p><div>Next block</div></body>"
            )
            .as_deref(),
            Some("Line 1\nLine 2\nLine 3\nLine 4\nNext block")
        );
        assert_eq!(
            extract_rich_text_plain_text("<body><p>CRLF\r\nCR\rEntity&#13;&#10;Done</p></body>")
                .as_deref(),
            Some("CRLF\nCR\nEntity\nDone")
        );
    }

    #[test]
    fn ignores_attributes_style_and_script_content() {
        assert_eq!(
            extract_rich_text_plain_text(
                r#"<body style="color:red"><style type="text/css">p { color: blue; }</style><script>alert(1)</script><p dir="ltr" class="x">Visible <span>text</span></p></body>"#
            )
            .as_deref(),
            Some("Visible text")
        );
    }

    #[test]
    fn rejects_dtd_entity_declarations_malformed_deep_and_oversized_xml() {
        assert_eq!(
            extract_rich_text_plain_text(
                r#"<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><body><p>&xxe;</p></body>"#
            ),
            None
        );
        assert_eq!(
            extract_rich_text_plain_text(r#"<!ENTITY a "b"><body><p>hi</p></body>"#),
            None
        );
        assert_eq!(
            extract_rich_text_plain_text("<body><p>&unknown;</p></body>"),
            None
        );
        assert_eq!(
            extract_rich_text_plain_text("<body><p>&#0;</p></body>"),
            None
        );
        assert_eq!(
            extract_rich_text_plain_text("<body><p>&#xD800;</p></body>"),
            None
        );
        assert_eq!(
            extract_rich_text_plain_text("<body><p>&#x110000;</p></body>"),
            None
        );
        assert_eq!(
            extract_rich_text_plain_text("<body><p><b>mismatched</p></b></body>"),
            None
        );
        assert_eq!(extract_rich_text_plain_text("<body><p>unclosed"), None);
        assert_eq!(extract_rich_text_plain_text("plain untagged text"), None);

        // Exceeding depth limit (64) is rejected.
        let deep = format!(
            "{}ok{}",
            "<div>".repeat(MAX_RICH_TEXT_DEPTH + 1),
            "</div>".repeat(MAX_RICH_TEXT_DEPTH + 1)
        );
        assert_eq!(extract_rich_text_plain_text(&deep), None);

        // Exactly at depth limit (64) succeeds.
        let at_limit = format!(
            "{}ok{}",
            "<div>".repeat(MAX_RICH_TEXT_DEPTH),
            "</div>".repeat(MAX_RICH_TEXT_DEPTH)
        );
        assert_eq!(
            extract_rich_text_plain_text(&at_limit).as_deref(),
            Some("ok")
        );

        // Oversized (> 64 KiB) input is rejected.
        let oversized = format!("<body><p>{}</p></body>", "a".repeat(MAX_RICH_TEXT_BYTES));
        assert_eq!(extract_rich_text_plain_text(&oversized), None);
    }
}
