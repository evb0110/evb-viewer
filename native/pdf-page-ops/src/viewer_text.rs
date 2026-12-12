//! Bounded, PDF.js-free text extraction for a single PDF page from `SourcePdf<S>`.
//!
//! Emits JSON matching EVB Viewer's `IPdfTextContent` TypeScript contract
//! (`app/types/pdfDocument.ts`) bounded to 1 MiB via `BoundedPdfWriter`, or
//! `b"null"` on unsupported, malformed or over-budget pages. Only an explicit
//! viewer request may skip measurable, unmapped glyphs and reports that omission.

mod annotations;
mod cjk_cmap;
mod cmap;
mod fonts;
mod interpreter;
mod intersector;
#[cfg(test)]
mod metric_alias_tests;
mod metric_aliases;
mod pdf_helpers;
#[cfg(test)]
mod tests;
mod text_run;
mod vertical;

use std::collections::{BTreeMap, HashSet};

use lopdf::{content::Operation, Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};

use crate::page_tree_ops::BoundedPdfWriter;
use crate::{ByteSource, Result, SourcePdf};

use annotations::collect_visible_annotation_appearances;
pub(crate) use annotations::has_visible_rect;
pub(crate) use fonts::DocumentFontCache;
use interpreter::{extract_text, ExtractionContext};
use intersector::LinkTextIntersector;
pub(crate) use intersector::{LinkTextTarget, MAX_LINK_TARGETS};
use pdf_helpers::{parse_content_strict, read_and_decode_stream, resolve_object, LoadedResources};

/// Maximum serialized JSON payload emitted by [`read_page_text`] (1 MiB).
pub(crate) const MAX_OUTPUT_JSON_BYTES: usize = 1024 * 1024;
/// Maximum cumulative decompressed content-stream bytes across page + Forms (4 MiB).
const MAX_TOTAL_CONTENT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum total content-stream operations executed across page + Forms.
const MAX_OPERATIONS: usize = 250_000;
/// Maximum total glyphs decoded or measured across page + Forms.
const MAX_GLYPHS: usize = 200_000;
/// Maximum distinct resolved fonts cached on one page.
const MAX_FONTS: usize = 128;
/// Maximum decompressed bytes for a single `/ToUnicode` CMap stream (1 MiB).
const MAX_CMAP_BYTES: usize = 1024 * 1024;
/// Maximum cumulative decompressed bytes across all `/ToUnicode` CMaps on one page (2 MiB).
const MAX_TOTAL_CMAP_BYTES: usize = 2 * 1024 * 1024;
/// Maximum lexer tokens parsed from a single `/ToUnicode` CMap stream.
const MAX_CMAP_TOKENS: usize = 200_000;
/// Maximum explicit entries (`bfchar`, `bfrange` descriptors, or array items) per CMap.
const MAX_CMAP_ENTRIES: usize = 65_536;
/// Maximum linear `bfrange` directives per CMap (disjoint segments bounded to `2 * MAX_CMAP_RANGES`).
const MAX_CMAP_RANGES: usize = 4_096;
/// Maximum `q` / `Q` graphics-state stack nesting depth.
const MAX_GRAPHICS_STATE_DEPTH: usize = 256;
/// Maximum `BMC` / `BDC` / `EMC` marked-content nesting depth.
const MAX_MARKED_CONTENT_DEPTH: usize = 256;
/// Maximum `BX` / `EX` compatibility section nesting depth.
const MAX_COMPAT_DEPTH: usize = 64;
/// Maximum nested Form XObject recursion depth.
const MAX_FORM_DEPTH: usize = 12;
/// Maximum total Form XObject invocations per page.
const MAX_VISITED_FORMS: usize = 256;
/// Maximum operands inside a single `TJ` array.
const MAX_TJ_ARRAY_LEN: usize = 65_536;
/// Maximum emitted entries in `IPdfTextContent.items`.
const MAX_OUTPUT_ITEMS: usize = 100_000;
/// Maximum cumulative UTF-8 bytes across emitted text items (pre-JSON guard).
const MAX_OUTPUT_TEXT_BYTES: usize = MAX_OUTPUT_JSON_BYTES;
/// Maximum indirect-reference dereference chain depth.
const MAX_REF_DEPTH: usize = 64;
/// Maximum entries in a simple font `/Differences` array.
const MAX_DIFFERENCES_LEN: usize = 512;
/// Maximum entries in a single `/Resources` subdictionary.
pub(crate) const MAX_RESOURCE_ENTRIES: usize = 4_096;
/// Maximum `/Contents` array nesting depth.
const MAX_CONTENTS_NESTING: usize = 4;
/// Maximum stream references inside `/Contents`.
const MAX_CONTENTS_STREAMS: usize = 1_024;
/// Maximum visited nodes while walking `/Contents`.
const MAX_CONTENTS_NODES: usize = 4_096;
/// Maximum `/Annots` entries inspected per page when `include_annotation_text` is enabled.
pub(crate) const MAX_PAGE_ANNOTATIONS: usize = 4_096;
/// Maximum visible annotation `/AP /N` appearance streams evaluated per page.
pub(crate) const MAX_ANNOTATION_APPEARANCES: usize = 1_024;

/// Clipping box selector matching `TPdfTextBox` in `app/types/pdfDocument.ts`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TextBox {
    /// Intersected `CropBox ∩ MediaBox` (falling back to `MediaBox`).
    #[default]
    View,
    /// Uncropped page `MediaBox`.
    Media,
}

/// Extraction options matching `IPdfTextContentOptions` in `app/types/pdfDocument.ts`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct TextOptions {
    pub(crate) include_marked_content: bool,
    pub(crate) disable_normalization: bool,
    pub(crate) text_box: TextBox,
    pub(crate) apply_actual_text: bool,
    pub(crate) include_annotation_text: bool,
    /// When `true`, reliably measurable glyphs without a Unicode mapping are
    /// omitted instead of declining the whole page, while setting
    /// `hasUnmappedText: true` on the returned `PdfTextContent`.
    pub(crate) omit_unmapped_text: bool,
}

/// Hard execution ceilings for one page extraction.
#[derive(Clone, Copy, Debug)]
struct Limits {
    max_output_json_bytes: usize,
    max_total_content_bytes: usize,
    max_operations: usize,
    max_glyphs: usize,
    max_total_cmap_bytes: usize,
    max_graphics_state_depth: usize,
    max_marked_content_depth: usize,
    max_compat_depth: usize,
    max_form_depth: usize,
    max_visited_forms: usize,
    max_tj_array_len: usize,
    max_output_items: usize,
    max_output_text_bytes: usize,
    max_annotations: usize,
    max_annotation_appearances: usize,
}

impl Limits {
    const PRODUCTION: Self = Self {
        max_output_json_bytes: MAX_OUTPUT_JSON_BYTES,
        max_total_content_bytes: MAX_TOTAL_CONTENT_BYTES,
        max_operations: MAX_OPERATIONS,
        max_glyphs: MAX_GLYPHS,
        max_total_cmap_bytes: MAX_TOTAL_CMAP_BYTES,
        max_graphics_state_depth: MAX_GRAPHICS_STATE_DEPTH,
        max_marked_content_depth: MAX_MARKED_CONTENT_DEPTH,
        max_compat_depth: MAX_COMPAT_DEPTH,
        max_form_depth: MAX_FORM_DEPTH,
        max_visited_forms: MAX_VISITED_FORMS,
        max_tj_array_len: MAX_TJ_ARRAY_LEN,
        max_output_items: MAX_OUTPUT_ITEMS,
        max_output_text_bytes: MAX_OUTPUT_TEXT_BYTES,
        max_annotations: MAX_PAGE_ANNOTATIONS,
        max_annotation_appearances: MAX_ANNOTATION_APPEARANCES,
    };
}

/// Internal fail-closed decline/overbudget classification. Every variant maps
/// to `b"null"` at the public [`read_page_text`] boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decline {
    AnnotationTextUnsupported,
    MalformedPageStructure,
    StreamReadOrBudget,
    IncompleteContentStream,
    MalformedOperator,
    UnsupportedFont,
    UnsupportedEncoding,
    UnmappedCharacterCode,
    MalformedToUnicodeCMap,
    UnsupportedFontMetrics,
    UnsupportedXObject,
    MalformedExtGState,
    UnsupportedMarkedContent,
    InvalidNesting,
    SingularOrNonFiniteTransform,
    ShowWithoutFont,
    BudgetExceeded,
}

/// Output structure matching `IPdfTextContent` in `app/types/pdfDocument.ts`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct PdfTextContent {
    items: Vec<PdfTextContentEntry>,
    styles: BTreeMap<String, PdfTextStyle>,
    lang: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    has_unsupported_actual_text: bool,
    #[serde(skip_serializing_if = "is_false")]
    has_unmapped_text: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
enum PdfTextContentEntry {
    Item(PdfTextItem),
    MarkedContent(PdfMarkedContent),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct PdfTextItem {
    str: String,
    dir: &'static str,
    transform: [f64; 6],
    width: f64,
    height: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    font_name: Option<String>,
    #[serde(rename = "hasEOL")]
    has_eol: bool,
    #[serde(skip_serializing_if = "is_false")]
    actual_text: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct PdfMarkedContent {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct PdfTextStyle {
    font_family: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ascent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    descent: Option<f64>,
    vertical: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Extracts bounded `IPdfTextContent` JSON bytes for `page_id` from a
/// range-backed [`SourcePdf`].
///
/// Returns `Ok(b"null".to_vec())` whenever the page or any active visible
/// annotation appearance stream is unsupported, malformed, incomplete, or
/// exceeds work/output ceilings (1 MiB JSON, 4 MiB total decompressed content
/// streams).
#[cfg(test)]
pub(crate) fn read_page_text<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
    options: &TextOptions,
) -> Result<Vec<u8>> {
    read_page_text_with_limits(pdf, page_id, options, Limits::PRODUCTION)
}

/// Emits `{"kind":"text","content":<IPdfTextContent>}` (or `{"kind":"unsupported"}`)
/// directly into a single buffer preceded by `prefix_len` zero bytes so callers
/// frame the response in place without `.concat()` or `encode_bytes` copies.
pub(crate) fn read_page_text_framed<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
    options: &TextOptions,
    prefix_len: usize,
    doc_font_cache: Option<&mut DocumentFontCache>,
) -> Result<Vec<u8>> {
    const UNSUPPORTED: &[u8] = br#"{"kind":"unsupported"}"#;
    const HEAD: &[u8] = br#"{"kind":"text","content":"#;
    let limits = Limits::PRODUCTION;
    let content =
        match extract_page_content_inner(pdf, page_id, options, limits, None, doc_font_cache) {
            Ok(content) => content,
            Err(_) => {
                let mut out = Vec::with_capacity(prefix_len + UNSUPPORTED.len());
                out.resize(prefix_len, 0);
                out.extend_from_slice(UNSUPPORTED);
                return Ok(out);
            }
        };
    let mut output = BoundedPdfWriter::with_prefix_and_capacity(
        limits.max_output_json_bytes + HEAD.len() + 1,
        prefix_len,
        HEAD.len() + 256,
    );
    let _ = std::io::Write::write_all(&mut output, HEAD);
    let result = serde_json::to_writer(&mut output, &content);
    if !output.limit_exceeded && result.is_ok() {
        let _ = std::io::Write::write_all(&mut output, b"}");
    }
    if output.limit_exceeded {
        let mut out = Vec::with_capacity(prefix_len + UNSUPPORTED.len());
        out.resize(prefix_len, 0);
        out.extend_from_slice(UNSUPPORTED);
        return Ok(out);
    }
    result?;
    Ok(output.bytes)
}

/// Extracts bounded overlaid text captions for link annotation targets on
/// `page_id` by reusing the page text interpreter with `TextBox::View`
/// (`CropBox ∩ MediaBox`) clipping and no annotation appearance evaluation.
///
/// Returns `Ok(None)` when the page's text/fonts are unsupported, malformed,
/// incomplete, or over budget so callers can preserve non-fatal annotation
/// extraction with no captions.
#[cfg(test)]
pub(crate) fn extract_link_captions<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
    targets: &[LinkTextTarget],
) -> Option<Vec<Option<intersector::LinkCaption>>> {
    extract_link_captions_with_font_cache(pdf, page_id, targets, None)
}

pub(crate) fn extract_link_captions_with_font_cache<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
    targets: &[LinkTextTarget],
    doc_font_cache: Option<&mut DocumentFontCache>,
) -> Option<Vec<Option<intersector::LinkCaption>>> {
    if targets.is_empty() {
        return Some(Vec::new());
    }
    let mut intersector = LinkTextIntersector::new(targets).ok()?;
    if intersector.is_empty() {
        return Some(intersector.finish());
    }
    let options = TextOptions {
        include_marked_content: false,
        disable_normalization: false,
        text_box: TextBox::View,
        apply_actual_text: false,
        include_annotation_text: false,
        omit_unmapped_text: false,
    };
    extract_page_content_inner(
        pdf,
        page_id,
        &options,
        Limits::PRODUCTION,
        Some(&mut intersector),
        doc_font_cache,
    )
    .ok()?;
    Some(intersector.finish())
}

#[cfg(test)]
fn extract_page_content<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
    options: &TextOptions,
    limits: Limits,
) -> std::result::Result<PdfTextContent, Decline> {
    extract_page_content_inner(pdf, page_id, options, limits, None, None)
}

#[cfg(test)]
fn read_page_text_with_limits<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
    options: &TextOptions,
    limits: Limits,
) -> Result<Vec<u8>> {
    let content = match extract_page_content(pdf, page_id, options, limits) {
        Ok(content) => content,
        Err(_) => return Ok(b"null".to_vec()),
    };
    let mut output = BoundedPdfWriter::new(limits.max_output_json_bytes);
    let result = serde_json::to_writer(&mut output, &content);
    if output.limit_exceeded {
        return Ok(b"null".to_vec());
    }
    result?;
    Ok(output.bytes)
}

fn extract_page_content_inner<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_id: ObjectId,
    options: &TextOptions,
    limits: Limits,
    intersector: Option<&mut LinkTextIntersector>,
    doc_font_cache: Option<&mut DocumentFontCache>,
) -> std::result::Result<PdfTextContent, Decline> {
    let document = &pdf.document;
    let page_dict = document
        .get_dictionary(page_id)
        .map_err(|_| Decline::MalformedPageStructure)?;

    let annotation_appearances = if options.include_annotation_text && intersector.is_none() {
        collect_visible_annotation_appearances(document, page_id, page_dict, limits)?
    } else {
        Vec::new()
    };

    let box_rect = match options.text_box {
        TextBox::View => crate::page_geometry::resolve_page_view(document, page_id)
            .map_err(|_| Decline::MalformedPageStructure)?,
        TextBox::Media => {
            crate::page_geometry::resolve_inherited_box(document, page_id, b"MediaBox")
                .map_err(|_| Decline::MalformedPageStructure)?
        }
    };
    let view_box = [box_rect.x1, box_rect.y1, box_rect.x2, box_rect.y2];
    let lang = if intersector.is_none() {
        read_catalog_lang(document)
    } else {
        None
    };
    let resources = LoadedResources::for_page(document, page_id)?;

    let mut remaining_content_bytes = limits.max_total_content_bytes;
    let parts = decode_page_content_parts(
        pdf,
        page_dict,
        &mut remaining_content_bytes,
        limits.max_total_content_bytes,
    )?;
    if parts.is_empty() && annotation_appearances.is_empty() {
        return Ok(PdfTextContent {
            items: Vec::new(),
            styles: BTreeMap::new(),
            lang,
            has_unsupported_actual_text: false,
            has_unmapped_text: false,
        });
    }

    let operations = if parts.is_empty() {
        Vec::new()
    } else {
        parse_page_content_parts(&parts)?
    };
    let page_id_prefix = if options.include_marked_content && intersector.is_none() {
        format!(
            "p{}",
            crate::annotation_identity::format_pdfjs_annotation_ref(page_id)
        )
    } else {
        String::new()
    };
    let context = ExtractionContext {
        options,
        view_box,
        lang,
        page_id_prefix,
        limits,
        remaining_content_bytes,
    };
    extract_text(
        pdf,
        &operations,
        &resources,
        &annotation_appearances,
        context,
        intersector,
        doc_font_cache,
    )
}

fn read_catalog_lang(document: &Document) -> Option<String> {
    let root = document.trailer.get(b"Root").ok()?;
    let (_, catalog) = resolve_object(document, root)?;
    let catalog = catalog.as_dict().ok()?;
    let raw_lang = catalog.get(b"Lang").ok()?;
    let (_, resolved) = resolve_object(document, raw_lang)?;
    crate::annotations::pdf_string_to_text(resolved)
}

enum ContentStreamRef<'a> {
    Indirect(ObjectId, &'a Stream),
    Inline(&'a Stream),
}

fn collect_contents<'a>(
    document: &'a Document,
    object: &'a Object,
    items: &mut Vec<ContentStreamRef<'a>>,
    active: &mut HashSet<ObjectId>,
    visited: &mut usize,
    depth: usize,
) -> std::result::Result<(), Decline> {
    if depth > MAX_CONTENTS_NESTING {
        return Err(Decline::MalformedPageStructure);
    }
    *visited += 1;
    if *visited > MAX_CONTENTS_NODES {
        return Err(Decline::BudgetExceeded);
    }
    match object {
        Object::Null => Ok(()),
        Object::Stream(stream) => {
            if items.len() >= MAX_CONTENTS_STREAMS {
                return Err(Decline::BudgetExceeded);
            }
            items.push(ContentStreamRef::Inline(stream));
            Ok(())
        }
        Object::Array(children) => {
            for child in children {
                collect_contents(document, child, items, active, visited, depth + 1)?;
            }
            Ok(())
        }
        Object::Reference(root_id) => {
            if !active.insert(*root_id) {
                return Err(Decline::MalformedPageStructure);
            }
            let (resolved_id, resolved) =
                resolve_object(document, object).ok_or(Decline::IncompleteContentStream)?;
            let final_id = resolved_id.unwrap_or(*root_id);
            let inserted_final = final_id != *root_id && active.insert(final_id);
            if final_id != *root_id && !inserted_final {
                active.remove(root_id);
                return Err(Decline::MalformedPageStructure);
            }
            let res = match resolved {
                Object::Null => Ok(()),
                Object::Stream(stream) => {
                    if items.len() >= MAX_CONTENTS_STREAMS {
                        Err(Decline::BudgetExceeded)
                    } else {
                        items.push(ContentStreamRef::Indirect(final_id, stream));
                        Ok(())
                    }
                }
                Object::Array(children) => {
                    for child in children {
                        collect_contents(document, child, items, active, visited, depth + 1)?;
                    }
                    Ok(())
                }
                _ => Err(Decline::MalformedPageStructure),
            };
            if inserted_final {
                active.remove(&final_id);
            }
            active.remove(root_id);
            res
        }
        _ => Err(Decline::MalformedPageStructure),
    }
}

fn decode_page_content_parts<S: ByteSource>(
    pdf: &SourcePdf<S>,
    page_dict: &Dictionary,
    remaining_bytes: &mut usize,
    total_limit: usize,
) -> std::result::Result<Vec<Vec<u8>>, Decline> {
    let Ok(contents) = page_dict.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let mut streams = Vec::new();
    let mut active = HashSet::new();
    let mut visited = 0usize;
    collect_contents(
        &pdf.document,
        contents,
        &mut streams,
        &mut active,
        &mut visited,
        0,
    )?;
    if streams.is_empty() {
        return Ok(Vec::new());
    }
    let mut parts = Vec::with_capacity(streams.len());
    for item in streams {
        let (stream_id, stream) = match item {
            ContentStreamRef::Indirect(id, stream) => (Some(id), stream),
            ContentStreamRef::Inline(stream) => (None, stream),
        };
        let decoded =
            read_and_decode_stream(pdf, stream_id, stream, total_limit, *remaining_bytes)?;
        let needed = decoded.len().saturating_add(1);
        *remaining_bytes = remaining_bytes
            .checked_sub(needed)
            .ok_or(Decline::BudgetExceeded)?;
        parts.push(decoded);
    }
    Ok(parts)
}

fn join_content_parts(parts: &[Vec<u8>], sep: u8) -> Vec<u8> {
    let cap = parts
        .iter()
        .map(Vec::len)
        .sum::<usize>()
        .saturating_add(parts.len());
    let mut out = Vec::with_capacity(cap);
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            out.push(sep);
        }
        out.extend_from_slice(part);
    }
    out
}

fn parse_page_content_parts(parts: &[Vec<u8>]) -> std::result::Result<Vec<Operation>, Decline> {
    if parts.len() == 1 {
        return parse_content_strict(&parts[0]);
    }
    let newline_joined = join_content_parts(parts, b'\n');
    let newline_ops = parse_content_strict(&newline_joined)?;
    // If any non-final stream has a `%` comment after its last line break,
    // `\n` terminates it while PDF.js's `' '` separator swallows the next
    // stream's first line. Only run the second parse when a trailing `%`
    // exists on the last line of a non-final part.
    let needs_boundary_check = parts[..parts.len() - 1].iter().any(|part| {
        let last_line = match part.iter().rposition(|&b| b == b'\n' || b == b'\r') {
            Some(pos) => &part[pos + 1..],
            None => part.as_slice(),
        };
        last_line.contains(&b'%')
    });
    if needs_boundary_check {
        let space_joined = join_content_parts(parts, b' ');
        let space_ops = parse_content_strict(&space_joined)?;
        if !operations_equal(&space_ops, &newline_ops) {
            return Err(Decline::IncompleteContentStream);
        }
    }
    Ok(newline_ops)
}

fn operations_equal(a: &[Operation], b: &[Operation]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| x.operator == y.operator && x.operands == y.operands)
}
