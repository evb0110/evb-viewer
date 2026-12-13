use crate::load_policy::decompressed_stream_with_limit;
use crate::page_geometry::object_to_f64;
use crate::standard_type1_metrics::parse_simple_font_widths;
pub use crate::standard_type1_metrics::{
    standard_font_advances, SimpleFontWidths, COURIER_FONTS, DINGBATS_ENCODING, MAC_ROMAN_ENCODING,
    STANDARD_ENCODING, SYMBOL_ENCODING, WIN_ANSI_ENCODING,
};
use crate::types::{resolved_dictionary, PdfObjectSource, Result};
use lopdf::{Dictionary, Document, Error as LopdfError, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};

const MAX_CONTENTS_NESTING: usize = 4;
const MAX_CONTENTS_STREAMS: usize = 10_000;
const MAX_CONTENTS_NODES: usize = 65_536;

/// One ordered leaf entry discovered while traversing a page's `/Contents`.
pub enum PageContentItem<'a> {
    Indirect(ObjectId),
    Inline(&'a Stream),
    Unresolved(ObjectId),
}

/// Traverses a page's `/Contents` entry in display order with bounded nesting,
/// cycle detection across indirect arrays, and bounded total visits.
pub fn collect_page_contents<'a>(
    document: &'a Document,
    page: &'a Dictionary,
) -> Result<Vec<PageContentItem<'a>>> {
    let Ok(contents) = page.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let mut items = Vec::new();
    let mut active = HashSet::new();
    let mut visited = 0usize;
    collect_page_content_object(document, contents, &mut items, &mut active, &mut visited, 0)?;
    Ok(items)
}

fn collect_page_content_object<'a>(
    document: &'a Document,
    object: &'a Object,
    items: &mut Vec<PageContentItem<'a>>,
    active: &mut HashSet<ObjectId>,
    visited: &mut usize,
    depth: usize,
) -> Result<()> {
    if depth > MAX_CONTENTS_NESTING {
        return Err("PDF page Contents entry is nested past any legal shape".into());
    }
    *visited += 1;
    if *visited > MAX_CONTENTS_NODES {
        return Err("PDF page Contents entry exceeds the traversal limit".into());
    }
    let object_id = match object {
        Object::Null => return Ok(()),
        Object::Stream(stream) => {
            if items.len() >= MAX_CONTENTS_STREAMS {
                return Err("PDF page Contents entry exceeds the stream count limit".into());
            }
            items.push(PageContentItem::Inline(stream));
            return Ok(());
        }
        Object::Array(children) => {
            for child in children {
                collect_page_content_object(document, child, items, active, visited, depth + 1)?;
            }
            return Ok(());
        }
        Object::Reference(object_id) => *object_id,
        _ => return Err("PDF page Contents entry has an unsupported type".into()),
    };
    if active.contains(&object_id) {
        return Err("PDF page Contents entry contains a cycle".into());
    }
    match document.dereference(object) {
        Ok((_, Object::Null)) => {}
        Ok((resolved_id, Object::Stream(_))) => {
            if items.len() >= MAX_CONTENTS_STREAMS {
                return Err("PDF page Contents entry exceeds the stream count limit".into());
            }
            items.push(PageContentItem::Indirect(resolved_id.unwrap_or(object_id)));
        }
        Ok((resolved_id, Object::Array(children))) => {
            if let Some(resolved_id) = resolved_id {
                if resolved_id != object_id && active.contains(&resolved_id) {
                    return Err("PDF page Contents entry contains a cycle".into());
                }
            }
            active.insert(object_id);
            let inserted_resolved = resolved_id
                .filter(|&id| id != object_id)
                .map(|id| (id, active.insert(id)));
            let result: Result<()> = (|| {
                for child in children {
                    collect_page_content_object(
                        document,
                        child,
                        items,
                        active,
                        visited,
                        depth + 1,
                    )?;
                }
                Ok(())
            })();
            if let Some((id, true)) = inserted_resolved {
                active.remove(&id);
            }
            active.remove(&object_id);
            result?;
        }
        Err(LopdfError::ObjectNotFound(_)) => {
            if items.len() >= MAX_CONTENTS_STREAMS {
                return Err("PDF page Contents entry exceeds the stream count limit".into());
            }
            items.push(PageContentItem::Unresolved(object_id));
        }
        Err(error) => return Err(error.into()),
        Ok(_) => return Err("PDF page Contents entry has an unsupported type".into()),
    }
    Ok(())
}

pub fn decode_stream_strict(
    document: &Document,
    stream: &Stream,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    match stream.dict.get(b"Filter") {
        Err(_) => (stream.content.len() <= max_bytes).then(|| stream.content.clone()),
        Ok(filter) => {
            let resolved_filter = document.resolved(filter).ok()?;
            match resolved_filter {
                Object::Null => (stream.content.len() <= max_bytes).then(|| stream.content.clone()),
                Object::Array(items) if items.is_empty() => {
                    (stream.content.len() <= max_bytes).then(|| stream.content.clone())
                }
                Object::Name(_) | Object::Array(_) => {
                    let has_indirect_filter = matches!(filter, Object::Reference(_))
                        || matches!(
                            resolved_filter,
                            Object::Array(items)
                                if items.iter().any(|item| matches!(item, Object::Reference(_)))
                        )
                        || matches!(stream.dict.get(b"DecodeParms"), Ok(Object::Reference(_)));
                    if has_indirect_filter {
                        let mut transient = stream.clone();
                        let resolved = match resolved_filter {
                            Object::Name(name) => Object::Name(name.clone()),
                            Object::Array(items) => Object::Array(
                                items
                                    .iter()
                                    .map(|item| {
                                        document
                                            .resolved(item)
                                            .ok()
                                            .and_then(|value| value.as_name().ok())
                                            .map(|name| Object::Name(name.to_vec()))
                                    })
                                    .collect::<Option<Vec<_>>>()?,
                            ),
                            _ => return None,
                        };
                        transient.dict.set("Filter", resolved);
                        if let Ok(parms) = stream.dict.get(b"DecodeParms") {
                            if matches!(parms, Object::Reference(_)) {
                                transient
                                    .dict
                                    .set("DecodeParms", document.resolved(parms).ok()?.clone());
                            }
                        }
                        decompressed_stream_with_limit(&transient, max_bytes).ok()
                    } else {
                        decompressed_stream_with_limit(stream, max_bytes).ok()
                    }
                }
                _ => None,
            }
        }
    }
}

/// Decodes an ordered list of page content streams within `max_bytes`, failing
/// closed (`None`) on unresolved references or declared-filter decode errors.
pub fn decode_page_contents_strict(
    document: &Document,
    items: &[PageContentItem<'_>],
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let mut content = Vec::new();
    for item in items {
        let stream = match item {
            PageContentItem::Indirect(id) => document.get_object(*id).ok()?.as_stream().ok()?,
            PageContentItem::Inline(stream) => stream,
            PageContentItem::Unresolved(_) => return None,
        };
        let remaining = max_bytes.saturating_sub(content.len());
        let decoded = decode_stream_strict(document, stream, remaining)?;
        content.extend_from_slice(&decoded);
        content.push(b'\n');
    }
    Some(content)
}

pub enum FontMetrics {
    Simple(SimpleFontWidths),
    IdentityH {
        default_width: f64,
        widths: HashMap<u16, f64>,
    },
}

impl FontMetrics {
    pub fn glyphs<'a>(&self, bytes: &'a [u8]) -> Result<Vec<(u16, &'a [u8])>> {
        match self {
            Self::Simple(_) => Ok(bytes
                .iter()
                .enumerate()
                .map(|(index, code)| (u16::from(*code), &bytes[index..index + 1]))
                .collect()),
            Self::IdentityH { .. } => {
                if !bytes.len().is_multiple_of(2) {
                    return Err("overlay-text Identity-H string has an odd byte count".into());
                }
                Ok(bytes
                    .chunks_exact(2)
                    .map(|glyph| (u16::from_be_bytes([glyph[0], glyph[1]]), glyph))
                    .collect())
            }
        }
    }

    pub fn width(&self, code: u16) -> Result<f64> {
        let width = match self {
            Self::Simple(widths) => widths.width(code)?,
            Self::IdentityH {
                default_width,
                widths,
            } => widths.get(&code).copied().unwrap_or(*default_width),
        };
        if !width.is_finite() {
            return Err("overlay-text font contains a non-finite width".into());
        }
        Ok(width)
    }

    pub fn word_spacing_applies(&self, code: u16) -> bool {
        matches!(self, Self::Simple(_)) && code == 32
    }
}

pub fn resolved_array<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Vec<Object>> {
    document.resolved(object).ok()?.as_array().ok()
}

pub fn resolved_name<'a>(document: &'a Document, object: &'a Object) -> Option<&'a [u8]> {
    document.resolved(object).ok()?.as_name().ok()
}

pub fn resolved_number(document: &Document, object: &Object) -> Option<f64> {
    document
        .dereference(object)
        .ok()
        .and_then(|(_, object)| object_to_f64(object).ok())
}

pub fn dictionary_number(document: &Document, dictionary: &Dictionary, key: &[u8]) -> Option<f64> {
    dictionary
        .get(key)
        .ok()
        .and_then(|value| resolved_number(document, value))
}

pub fn parse_font_metrics(document: &Document, font: &Object) -> Result<FontMetrics> {
    let dictionary = resolved_dictionary(document, font)
        .ok_or("overlay-text source font is not a dictionary")?;
    let subtype = dictionary
        .get(b"Subtype")
        .ok()
        .and_then(|value| resolved_name(document, value))
        .ok_or("overlay-text source font has no valid Subtype")?;
    if subtype == b"Type0" {
        let encoding = dictionary
            .get(b"Encoding")
            .ok()
            .and_then(|value| resolved_name(document, value))
            .ok_or("overlay-text Type0 font has no named Encoding")?;
        if encoding != b"Identity-H" {
            return Err(format!(
                "overlay-text cannot safely measure Type0 encoding /{}",
                String::from_utf8_lossy(encoding)
            )
            .into());
        }
        let descendants = dictionary
            .get(b"DescendantFonts")
            .ok()
            .and_then(|value| resolved_array(document, value))
            .ok_or("overlay-text Type0 DescendantFonts is not an array")?;
        if descendants.len() != 1 {
            return Err("overlay-text Type0 font must have one descendant".into());
        }
        let descendant = resolved_dictionary(document, &descendants[0])
            .ok_or("overlay-text Type0 descendant is not a dictionary")?;
        let default_width = dictionary_number(document, descendant, b"DW").unwrap_or(1_000.0);
        let mut widths = HashMap::new();
        // A CID has one width. Bound expansion even for repeated or overlapping
        // ranges, whose compact representation need not reflect their cost.
        let mut remaining = usize::from(u16::MAX) + 1;
        if let Some(entries) = descendant
            .get(b"W")
            .ok()
            .and_then(|value| resolved_array(document, value))
        {
            let mut index = 0;
            while index < entries.len() {
                let first = entries[index]
                    .as_i64()
                    .map_err(|_| "overlay-text CID width range has an invalid first code")?;
                let first = u16::try_from(first)
                    .map_err(|_| "overlay-text CID width code is out of range")?;
                index += 1;
                let Some(next) = entries.get(index) else {
                    return Err("overlay-text CID width range is truncated".into());
                };
                if let Some(array) = resolved_array(document, next) {
                    remaining = remaining
                        .checked_sub(array.len())
                        .ok_or("too many CID widths")?;
                    for (offset, value) in array.iter().enumerate() {
                        let code = u16::try_from(u32::from(first) + offset as u32)
                            .map_err(|_| "overlay-text CID width code is out of range")?;
                        widths.insert(
                            code,
                            resolved_number(document, value)
                                .ok_or("overlay-text CID width is not numeric")?,
                        );
                    }
                    index += 1;
                } else {
                    let last = next
                        .as_i64()
                        .map_err(|_| "overlay-text CID width range has an invalid last code")?;
                    let last = u16::try_from(last)
                        .map_err(|_| "overlay-text CID width code is out of range")?;
                    let width = resolved_number(
                        document,
                        entries
                            .get(index + 1)
                            .ok_or("overlay-text CID width range is truncated")?,
                    )
                    .ok_or("overlay-text CID width is not numeric")?;
                    if last < first {
                        return Err("overlay-text CID width range is reversed".into());
                    }
                    remaining = remaining
                        .checked_sub(usize::from(last - first) + 1)
                        .ok_or("too many CID widths")?;
                    for code in first..=last {
                        widths.insert(code, width);
                    }
                    index += 2;
                }
            }
        }
        if !default_width.is_finite() || widths.values().any(|width| !width.is_finite()) {
            return Err("overlay-text Type0 font contains a non-finite width".into());
        }
        return Ok(FontMetrics::IdentityH {
            default_width,
            widths,
        });
    }

    parse_simple_font_widths(document, dictionary).map(FontMetrics::Simple)
}
