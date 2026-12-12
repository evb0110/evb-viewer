//! The crate's one way into lopdf's content-stream parser. lopdf 0.47 fixes
//! the unchecked `usize` overflow in its inline-image sizing (`BI ... ID ...
//! EI`), but callers such as `page_sizes` and `scan_cleanup_pdf` still rely on
//! [`parse_content_with_inline_images`] to extract declared inline-image facts
//! (even where lopdf skips or cannot decode an inline image) and to refuse
//! overflowing or invalid inline-image dimensions up front.

use super::*;
use lopdf::{content::Content, DecompressError, Error as LopdfError};
use std::ops::Range;

/// lopdf nests arrays and dictionaries 100 deep; reading deeper only reads
/// candidates lopdf would reject.
const MAX_NESTING: usize = 128;
/// The token walk is linear: each step advances, and a number's reference
/// lookahead (`obj gen R`) reads at most two more tokens, so a byte is charged
/// a few times. This bound covers that with margin and still stops a stream
/// that would cost more.
const STEPS_PER_BYTE: usize = 16;
const STEP_FLOOR: usize = 1 << 16;

/// A top-level PDF content-stream token with its exact raw byte span
/// (excluding trailing whitespace and `%` comments).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ContentTokenKind {
    Name(Vec<u8>),
    Number(f64),
    OtherObject,
    Operator(Vec<u8>),
    StrayDelimiter,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContentToken {
    pub(crate) kind: ContentTokenKind,
    pub(crate) span: Range<usize>,
}

/// Walks a bounded PDF content stream (such as a FreeText `/DA` string) into
/// span-bearing top-level tokens using [`CandidateReader`]'s lexical rules,
/// skipping whitespace and `%` comments and keeping nested strings, arrays
/// and dictionaries opaque.
pub(crate) fn scan_content_tokens(bytes: &[u8], max_bytes: usize) -> Result<Vec<ContentToken>> {
    if bytes.len() > max_bytes {
        return Err(budget_refusal(
            "exceeds the content token scan byte ceiling",
        ));
    }
    let mut reader = CandidateReader {
        bytes,
        steps: bytes
            .len()
            .saturating_mul(STEPS_PER_BYTE)
            .saturating_add(STEP_FLOOR),
        inline_images: Vec::new(),
    };
    reader.scan_tokens()
}

fn parse_pdf_number(raw: &[u8]) -> Option<f64> {
    let mut index = usize::from(matches!(raw.first(), Some(b'+' | b'-')));
    let mut whole = 0usize;
    while raw.get(index).is_some_and(u8::is_ascii_digit) {
        whole += 1;
        index += 1;
    }
    let mut fraction = 0usize;
    if raw.get(index) == Some(&b'.') {
        index += 1;
        while raw.get(index).is_some_and(u8::is_ascii_digit) {
            fraction += 1;
            index += 1;
        }
    }
    if index != raw.len() || (whole == 0 && fraction == 0) {
        return None;
    }
    std::str::from_utf8(raw)
        .ok()?
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

/// Parses a content stream. The outer error refuses an inline image whose
/// size lopdf cannot compute; the inner result is lopdf's own.
pub(crate) fn parse_content(bytes: &[u8]) -> Result<lopdf::Result<Content>> {
    Ok(parse_content_with_inline_images(bytes)?.0)
}

/// An inline image as its dictionary declares it, even where lopdf cannot
/// decode it: width, height, bits per component and whether it is a stencil.
pub(crate) type TInlineImageFacts = Option<(u32, u32, u32, bool)>;

/// Parses a content stream using the existing inline-image size preflight and
/// reports whether `lopdf::Content::decode_strict` consumed the entire stream
/// through EOF without stopping early on an unrecognized token.
pub(crate) fn parse_content_with_completeness(
    bytes: &[u8],
) -> Result<lopdf::Result<(Content, bool)>> {
    match parse_complete_content_with_inline_images(bytes)?.0 {
        Ok(content) => Ok(Ok((content, true))),
        Err(_) => {
            // SAFETY(bounds): `walk_inline_images` validated inline-image bounds above;
            // permissive fallback returns `complete = false` so rewriters refuse truncation.
            #[allow(clippy::disallowed_methods)]
            Ok(Content::decode(bytes).map(|content| (content, false)))
        }
    }
}

/// A renderer cannot treat a parsed prefix as the whole page. Keep the inline
/// image preflight and its findings even when strict decoding fails.
pub(crate) fn parse_complete_content_with_inline_images(
    bytes: &[u8],
) -> Result<(lopdf::Result<Content>, Vec<TInlineImageFacts>)> {
    let inline_images = walk_inline_images(bytes)?;
    Ok((Content::decode_strict(bytes), inline_images))
}

/// [`parse_content`], with each read inline image's declared facts in order.
pub(crate) fn parse_content_with_inline_images(
    bytes: &[u8],
) -> Result<(lopdf::Result<Content>, Vec<TInlineImageFacts>)> {
    let inline_images = walk_inline_images(bytes)?;
    // SAFETY(bounds): `walk_inline_images` validated inline-image dimensions and step
    // budget above before invoking lopdf's permissive content-stream decoder.
    #[allow(clippy::disallowed_methods)]
    Ok((Content::decode(bytes), inline_images))
}

fn walk_inline_images(bytes: &[u8]) -> Result<Vec<TInlineImageFacts>> {
    let mut reader = CandidateReader {
        bytes,
        steps: bytes
            .len()
            .saturating_mul(STEPS_PER_BYTE)
            .saturating_add(STEP_FLOOR),
        inline_images: Vec::new(),
    };
    // Walk the stream token by token, as lopdf does, so a `BI` inside a
    // string, a comment or an image's data is never read as an image.
    let mut position = reader.space(0)?;
    while position < bytes.len() {
        let rest = reader.rest(position);
        position = if rest.starts_with(b"BI") && !rest.get(2).is_some_and(|byte| is_regular(*byte))
        {
            match reader.check_inline_image(position + 2)? {
                Some(after_data) => after_data,
                None => position + 2,
            }
        } else if let Some((_, end)) = reader.value(position, 0)? {
            end
        } else {
            // An operator, or a token lopdf will reject on its own.
            let operator = rest
                .iter()
                .take_while(|byte| is_regular(**byte))
                .count()
                .max(1);
            reader.charge(operator)?;
            position + operator
        };
        position = reader.space(position)?;
    }
    Ok(reader.inline_images)
}

fn refusal(detail: &str) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::CorruptXref,
        format!("PDF content stream declares an inline image {detail}"),
    )
}

fn content_refusal(detail: &str) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::CorruptXref,
        format!("PDF content stream {detail}"),
    )
}

fn budget_refusal(detail: &str) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::TooLarge,
        format!("PDF content stream {detail}"),
    )
}

/// Scans a decoded logical PDF content stream with strict lexical validation
/// through EOF and returns `(underflow, open_depth)`:
/// - `underflow` (`k`): maximum graphics-state stack underflow below depth 0;
/// - `open_depth` (`d`): final open `q` depth after neutralizing those
///   underflows.
///
/// Invokes `on_unmatched_q` with the exact byte span of each `Q` operator that
/// would underflow depth 0.
pub(crate) fn scan_graphics_state(
    bytes: &[u8],
    on_unmatched_q: impl FnMut(Range<usize>),
) -> Result<(usize, usize)> {
    match scan_graphics_state_internal(bytes, &[], on_unmatched_q) {
        Ok(outcome) => Ok((outcome.underflow, outcome.open_depth)),
        Err(ScanFailure::UnknownOperator { message, .. }) => Err(content_refusal(&message)),
        Err(ScanFailure::Error(error)) => Err(error),
    }
}

/// Collect the existing page content references without copying their stream
/// bodies into the incremental revision. The indexed reader represents those
/// bodies as unavailable streams, but the original PDF already contains them
/// and the appended page can keep referring to their object numbers.
pub(crate) fn content_stream_ids_from_base(
    base: &Document,
    target: &mut Document,
    page: &Dictionary,
) -> Result<Vec<ObjectId>> {
    collect_page_contents(base, page)?
        .into_iter()
        .map(|item| match item {
            PageContentItem::Indirect(id) | PageContentItem::Unresolved(id) => Ok(id),
            PageContentItem::Inline(stream) => {
                Ok(target.add_object(Object::Stream(stream.clone())))
            }
        })
        .collect()
}

/// Scans a page's logical `/Contents` for guarded split isolation. Reads
/// unavailable structural base streams transiently through `structural` and
/// drops decoded bytes before returning. Refuses unread streams without a
/// reader, missing streams, decode/size-limit failures, malformed content
/// syntax, unsupported/ambiguous inline images, and multi-stream boundaries
/// whose reader-dependent interpretation could alter `q`/`Q` balance.
pub(crate) fn scan_page_graphics_state(
    document: &Document,
    page: &Dictionary,
    structural: Option<StructuralSource<'_>>,
    unavailable_base_streams: Option<&HashSet<ObjectId>>,
) -> Result<(usize, usize)> {
    let parts = decode_page_content_parts(
        document,
        page,
        structural,
        unavailable_base_streams,
        || {
            domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "PDF page content exceeds the {MAX_DECOMPRESSED_PDF_STREAM_BYTES}-byte split isolation ceiling"
                ),
            )
        },
    )?;
    if parts.is_empty() {
        return Ok((0, 0));
    }
    if parts.len() == 1 {
        return scan_graphics_state(&parts[0], |_| {});
    }

    let (raw, raw_boundaries) = join_parts(&parts, &vec![false; parts.len() - 1]);
    let (separated, _) = join_parts(&parts, &vec![true; parts.len() - 1]);
    let raw_result = scan_graphics_state_internal(&raw, &raw_boundaries, |_| {});
    let sep_result = scan_graphics_state_internal(&separated, &[], |_| {});

    match (raw_result, sep_result) {
        (Ok(raw_out), Ok(sep_out)) => {
            if raw_out.boundary_in_inline_image
                || (raw_out.underflow, raw_out.open_depth)
                    != (sep_out.underflow, sep_out.open_depth)
            {
                return Err(content_refusal(
                    "has ambiguous graphics-state balance across content stream boundaries",
                ));
            }
            Ok((raw_out.underflow, raw_out.open_depth))
        }
        (Ok(raw_out), Err(_)) => {
            if raw_out.boundary_in_inline_image || raw_out.comment_boundary.is_some() {
                return Err(content_refusal(
                    "has ambiguous graphics-state balance across content stream boundaries",
                ));
            }
            Ok((raw_out.underflow, raw_out.open_depth))
        }
        (Err(_), sep_res) => {
            let mut separators = vec![false; parts.len() - 1];
            for _ in 0..=parts.len() {
                let (buf, bounds) = join_parts(&parts, &separators);
                match scan_graphics_state_internal(&buf, &bounds, |_| {}) {
                    Ok(out) => {
                        if out.boundary_in_inline_image || out.comment_boundary.is_some() {
                            return Err(content_refusal(
                                "has ambiguous graphics-state balance across content stream boundaries",
                            ));
                        }
                        for (index, separated_here) in separators.iter().copied().enumerate() {
                            if separated_here
                                && boundary_touches_state_or_image_token(
                                    &parts[index],
                                    &parts[index + 1],
                                )
                            {
                                return Err(content_refusal(
                                    "has ambiguous graphics-state balance across content stream boundaries",
                                ));
                            }
                        }
                        if let Ok(sep_out) = &sep_res {
                            if (out.underflow, out.open_depth)
                                != (sep_out.underflow, sep_out.open_depth)
                            {
                                return Err(content_refusal(
                                    "has ambiguous graphics-state balance across content stream boundaries",
                                ));
                            }
                        }
                        return Ok((out.underflow, out.open_depth));
                    }
                    Err(ScanFailure::UnknownOperator { span, message }) => {
                        if let Some(boundary_index) =
                            first_crossed_boundary(&bounds, &separators, &span)
                        {
                            separators[boundary_index] = true;
                            continue;
                        }
                        return Err(content_refusal(&message));
                    }
                    Err(ScanFailure::Error(error)) => return Err(error),
                }
            }
            Err(content_refusal(
                "has ambiguous graphics-state balance across content stream boundaries",
            ))
        }
    }
}

/// Decodes a page's `/Contents` in declared order, strips unmatched `Q` tokens
/// by replacing them with spaces, preserves valid operators and split tokens,
/// terminates any trailing comment, and emits `d` closing `Q` restores so
/// unclosed `q` state cannot leak into flattened print annotations.
pub(crate) fn append_isolated_page_content_for_print(
    document: &Document,
    page: &Dictionary,
    page_number: u32,
    content: &mut Vec<u8>,
) -> Result<()> {
    let ceiling_error = || {
        domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "PDF page {page_number} content exceeds the \
                 {MAX_DECOMPRESSED_PDF_STREAM_BYTES}-byte print layout ceiling"
            ),
        )
    };
    let parts = decode_page_content_parts(document, page, None, None, ceiling_error)?;
    if parts.is_empty() {
        return Ok(());
    }
    let mut separators = vec![false; parts.len().saturating_sub(1)];
    let mut unmatched = Vec::new();
    for _ in 0..=parts.len() {
        unmatched.clear();
        let (mut buf, bounds) = join_parts(&parts, &separators);
        match scan_graphics_state_internal(&buf, &bounds, |span| unmatched.push(span)) {
            Ok(out) => {
                if let Some(boundary_index) =
                    out.comment_boundary.filter(|&index| !separators[index])
                {
                    separators[boundary_index] = true;
                    continue;
                }
                if out.open_depth > 0 {
                    let closing_bytes = out.open_depth.checked_mul(2).ok_or_else(ceiling_error)?;
                    let needed = buf
                        .len()
                        .checked_add(closing_bytes)
                        .ok_or_else(ceiling_error)?;
                    if needed > MAX_DECOMPRESSED_PDF_STREAM_BYTES {
                        return Err(ceiling_error());
                    }
                }
                for span in &unmatched {
                    for byte in &mut buf[span.clone()] {
                        *byte = b' ';
                    }
                }
                content.extend_from_slice(&buf);
                if !buf.ends_with(b"\n") {
                    content.push(b'\n');
                }
                for _ in 0..out.open_depth {
                    content.extend_from_slice(b"Q\n");
                }
                return Ok(());
            }
            Err(ScanFailure::UnknownOperator { span, message }) => {
                if let Some(boundary_index) = first_crossed_boundary(&bounds, &separators, &span) {
                    separators[boundary_index] = true;
                    continue;
                }
                return Err(content_refusal(&message));
            }
            Err(ScanFailure::Error(error)) => return Err(error),
        }
    }
    Err(content_refusal(
        "could not resolve stream-boundary tokens within bounds",
    ))
}

fn decode_page_content_parts(
    document: &Document,
    page: &Dictionary,
    structural: Option<StructuralSource<'_>>,
    unavailable_base_streams: Option<&HashSet<ObjectId>>,
    ceiling_error: impl Fn() -> Box<dyn Error>,
) -> Result<Vec<Vec<u8>>> {
    let items = collect_page_contents(document, page)?;
    let mut parts = Vec::with_capacity(items.len());
    let mut total_bytes = 0usize;
    for item in items {
        let remaining = MAX_DECOMPRESSED_PDF_STREAM_BYTES.saturating_sub(total_bytes);
        let decoded = match item {
            PageContentItem::Indirect(id) => {
                let stream = document.get_object(id)?.as_stream()?;
                let unread = unavailable_base_streams.is_some_and(|set| set.contains(&id))
                    || is_unread_base_stream(document, stream);
                if unread {
                    let Some(source) = structural else {
                        return Err(content_refusal(&format!(
                            "cannot inspect unread base content stream {} {}",
                            id.0, id.1
                        )));
                    };
                    let raw = source.raw_stream(id, MAX_DECOMPRESSED_PDF_STREAM_BYTES)?;
                    let mut transient = stream.clone();
                    transient.set_content(raw);
                    decode_content_stream_strict(document, &transient, remaining, &ceiling_error)?
                } else {
                    decode_content_stream_strict(document, stream, remaining, &ceiling_error)?
                }
            }
            PageContentItem::Inline(stream) => {
                if is_unread_base_stream(document, stream) {
                    return Err(content_refusal(
                        "cannot inspect unread inline base content stream",
                    ));
                }
                decode_content_stream_strict(document, stream, remaining, &ceiling_error)?
            }
            PageContentItem::Unresolved(id) => {
                return Err(content_refusal(&format!(
                    "references missing content stream {} {}",
                    id.0, id.1
                )));
            }
        };
        total_bytes = total_bytes
            .checked_add(decoded.len())
            .ok_or_else(&ceiling_error)?;
        if total_bytes > MAX_DECOMPRESSED_PDF_STREAM_BYTES {
            return Err(ceiling_error());
        }
        parts.push(decoded);
    }
    Ok(parts)
}

fn decode_content_stream_strict(
    document: &Document,
    stream: &Stream,
    max_bytes: usize,
    ceiling_error: &impl Fn() -> Box<dyn Error>,
) -> Result<Vec<u8>> {
    match stream.dict.get(b"Filter") {
        Err(_) => {
            if stream.content.len() > max_bytes {
                return Err(ceiling_error());
            }
            Ok(stream.content.clone())
        }
        Ok(filter) => {
            let resolved_filter = document.resolved(filter)?;
            match resolved_filter {
                Object::Null => {
                    if stream.content.len() > max_bytes {
                        return Err(ceiling_error());
                    }
                    Ok(stream.content.clone())
                }
                Object::Array(items) if items.is_empty() => {
                    if stream.content.len() > max_bytes {
                        return Err(ceiling_error());
                    }
                    Ok(stream.content.clone())
                }
                Object::Name(_) | Object::Array(_) => {
                    let has_indirect_filter = matches!(filter, Object::Reference(_))
                        || matches!(
                            resolved_filter,
                            Object::Array(items)
                                if items.iter().any(|item| matches!(item, Object::Reference(_)))
                        );
                    let decoded = if has_indirect_filter {
                        let mut transient = stream.clone();
                        let resolved = match resolved_filter {
                            Object::Name(name) => Object::Name(name.clone()),
                            Object::Array(items) => Object::Array(
                                items
                                    .iter()
                                    .map(|item| {
                                        let name = document.resolved(item)?.as_name()?;
                                        Ok(Object::Name(name.to_vec()))
                                    })
                                    .collect::<Result<Vec<_>>>()?,
                            ),
                            _ => unreachable!(),
                        };
                        transient.dict.set("Filter", resolved);
                        decompressed_stream_with_limit_in_document(document, &transient, max_bytes)
                    } else {
                        decompressed_stream_with_limit_in_document(document, stream, max_bytes)
                    };
                    match decoded {
                        Ok(bytes) => Ok(bytes),
                        Err(LopdfError::Decompress(DecompressError::MemoryLimitExceeded {
                            ..
                        })) => Err(ceiling_error()),
                        Err(error) => Err(error.into()),
                    }
                }
                _ => Err(content_refusal("has an invalid /Filter entry")),
            }
        }
    }
}

fn join_parts(parts: &[Vec<u8>], separators: &[bool]) -> (Vec<u8>, Vec<usize>) {
    let extra = separators.iter().filter(|&&sep| sep).count();
    let total = parts.iter().map(Vec::len).sum::<usize>() + extra;
    let mut joined = Vec::with_capacity(total);
    let mut boundaries = Vec::with_capacity(separators.len());
    for (index, part) in parts.iter().enumerate() {
        joined.extend_from_slice(part);
        if let Some(&sep) = separators.get(index) {
            boundaries.push(joined.len());
            if sep {
                joined.push(b'\n');
            }
        }
    }
    (joined, boundaries)
}

fn first_crossed_boundary(
    boundaries: &[usize],
    separators: &[bool],
    span: &Range<usize>,
) -> Option<usize> {
    boundaries.iter().enumerate().find_map(|(index, &offset)| {
        (!separators[index] && span.start < offset && offset < span.end).then_some(index)
    })
}

fn boundary_touches_state_or_image_token(left: &[u8], right: &[u8]) -> bool {
    let left_tail_start = left
        .iter()
        .rposition(|&byte| !is_regular(byte))
        .map_or(0, |index| index + 1);
    let left_token = &left[left_tail_start..];
    let right_head_end = right
        .iter()
        .position(|&byte| !is_regular(byte))
        .unwrap_or(right.len());
    let right_token = &right[..right_head_end];
    let sensitive = |token: &[u8]| matches!(token, b"q" | b"Q" | b"BI" | b"ID" | b"EI");
    sensitive(left_token) || sensitive(right_token)
}

enum ScanFailure {
    UnknownOperator { span: Range<usize>, message: String },
    Error(Box<dyn Error>),
}

struct ScanOutcome {
    underflow: usize,
    open_depth: usize,
    boundary_in_inline_image: bool,
    comment_boundary: Option<usize>,
}

/// A scan that invokes another program (e.g. a pattern or soft mask)
/// must retain the whole resource dictionary. The caller also verifies
/// that every Do target is an image and rules out Type 3 fonts.
pub(crate) fn collect_direct_image_names(
    bytes: &[u8],
    names: &mut HashSet<Vec<u8>>,
) -> Option<usize> {
    let mut draws = 0;
    let (content, inline) = parse_complete_content_with_inline_images(bytes).ok()?;
    if !inline.is_empty() {
        return None;
    }
    for op in content.ok()?.operations {
        match op.operator.as_bytes() {
            b"Do" => {
                let [Object::Name(name)] = op.operands.as_slice() else {
                    return None;
                };
                draws += 1;
                names.insert(name.clone());
                if names.len() > 256 {
                    return None;
                }
            }
            b"BX" | b"EX" | b"gs" | b"sh" | b"d0" | b"d1" | b"SCN" | b"scn" => return None,
            b"CS" | b"cs"
                if op
                    .operands
                    .iter()
                    .any(|v| v.as_name().ok() == Some(b"Pattern")) =>
            {
                return None
            }
            token if is_known_pdf_operator(token) => {}
            _ => return None,
        }
    }
    Some(draws)
}

fn is_known_pdf_operator(token: &[u8]) -> bool {
    matches!(
        token,
        b"b" | b"B"
            | b"b*"
            | b"B*"
            | b"BDC"
            | b"BMC"
            | b"BT"
            | b"BX"
            | b"c"
            | b"cm"
            | b"CS"
            | b"cs"
            | b"d"
            | b"d0"
            | b"d1"
            | b"Do"
            | b"DP"
            | b"EMC"
            | b"ET"
            | b"EX"
            | b"f"
            | b"F"
            | b"f*"
            | b"G"
            | b"g"
            | b"gs"
            | b"h"
            | b"i"
            | b"j"
            | b"J"
            | b"K"
            | b"k"
            | b"l"
            | b"m"
            | b"M"
            | b"MP"
            | b"n"
            | b"q"
            | b"Q"
            | b"re"
            | b"RG"
            | b"rg"
            | b"ri"
            | b"s"
            | b"S"
            | b"SC"
            | b"sc"
            | b"SCN"
            | b"scn"
            | b"sh"
            | b"T*"
            | b"Tc"
            | b"Td"
            | b"TD"
            | b"Tf"
            | b"Tj"
            | b"TJ"
            | b"TL"
            | b"Tm"
            | b"Tr"
            | b"Ts"
            | b"Tw"
            | b"Tz"
            | b"v"
            | b"w"
            | b"W"
            | b"W*"
            | b"y"
            | b"'"
            | b"\""
    )
}

fn scan_graphics_state_internal(
    bytes: &[u8],
    boundaries: &[usize],
    mut on_unmatched_q: impl FnMut(Range<usize>),
) -> std::result::Result<ScanOutcome, ScanFailure> {
    let mut reader = CandidateReader {
        bytes,
        steps: bytes
            .len()
            .saturating_mul(STEPS_PER_BYTE)
            .saturating_add(STEP_FLOOR),
        inline_images: Vec::new(),
    };
    let mut depth = 0usize;
    let mut underflow = 0usize;
    let mut operand_count = 0usize;
    let mut compat_depth = 0usize;
    let mut boundary_in_inline_image = false;
    let mut comment_boundary = None;

    let mut position = reader
        .space_strict(0, boundaries, &mut comment_boundary)
        .map_err(ScanFailure::Error)?;
    while position < bytes.len() {
        let rest = reader.rest(position);
        if rest.starts_with(b"BI") && !rest.get(2).is_some_and(|byte| is_regular(*byte)) {
            if operand_count != 0 {
                return Err(ScanFailure::Error(content_refusal(
                    "has unexpected operands before BI",
                )));
            }
            let bi_start = position;
            let after_ei = reader
                .check_inline_image_strict(position + 2)
                .map_err(ScanFailure::Error)?;
            if boundaries
                .iter()
                .any(|&offset| bi_start < offset && offset < after_ei)
            {
                boundary_in_inline_image = true;
            }
            position = reader
                .space_strict(after_ei, boundaries, &mut comment_boundary)
                .map_err(ScanFailure::Error)?;
            continue;
        }
        if let Some((_, end)) = reader
            .value_strict(position, 0, false, boundaries, &mut comment_boundary)
            .map_err(ScanFailure::Error)?
        {
            operand_count = operand_count.saturating_add(1);
            position = end;
            continue;
        }
        let token_len = rest.iter().take_while(|byte| is_regular(**byte)).count();
        if token_len == 0 {
            return Err(ScanFailure::Error(content_refusal(
                "contains an unexpected delimiter",
            )));
        }
        reader.charge(token_len).map_err(ScanFailure::Error)?;
        let token_start = position;
        let token_end = position + token_len;
        let token = &rest[..token_len];
        match token {
            b"q" => {
                if operand_count != 0 {
                    return Err(ScanFailure::Error(content_refusal(
                        "has unexpected operands before q",
                    )));
                }
                depth = depth.checked_add(1).ok_or_else(|| {
                    ScanFailure::Error(budget_refusal("graphics-state nesting depth overflow"))
                })?;
            }
            b"Q" => {
                if operand_count != 0 {
                    return Err(ScanFailure::Error(content_refusal(
                        "has unexpected operands before Q",
                    )));
                }
                if depth > 0 {
                    depth -= 1;
                } else {
                    underflow = underflow.checked_add(1).ok_or_else(|| {
                        ScanFailure::Error(budget_refusal(
                            "graphics-state underflow count overflow",
                        ))
                    })?;
                    on_unmatched_q(token_start..token_end);
                }
            }
            b"BX" => {
                if operand_count != 0 {
                    return Err(ScanFailure::Error(content_refusal(
                        "has unexpected operands before BX",
                    )));
                }
                compat_depth = compat_depth.checked_add(1).ok_or_else(|| {
                    ScanFailure::Error(budget_refusal("BX compatibility nesting overflow"))
                })?;
            }
            b"EX" => {
                if operand_count != 0 {
                    return Err(ScanFailure::Error(content_refusal(
                        "has unexpected operands before EX",
                    )));
                }
                compat_depth = compat_depth.checked_sub(1).ok_or_else(|| {
                    ScanFailure::Error(content_refusal("has unmatched EX operator"))
                })?;
            }
            _ if is_known_pdf_operator(token) => {
                operand_count = 0;
            }
            _ if compat_depth > 0 && token != b"ID" && token != b"EI" => {
                operand_count = 0;
            }
            _ => {
                let spelling = String::from_utf8_lossy(token);
                return Err(ScanFailure::UnknownOperator {
                    span: token_start..token_end,
                    message: format!("contains unrecognized operator '{spelling}'"),
                });
            }
        }
        position = reader
            .space_strict(token_end, boundaries, &mut comment_boundary)
            .map_err(ScanFailure::Error)?;
    }
    if compat_depth != 0 {
        return Err(ScanFailure::Error(content_refusal(
            "has unclosed BX compatibility section",
        )));
    }
    Ok(ScanOutcome {
        underflow,
        open_depth: depth,
        boundary_in_inline_image,
        comment_boundary,
    })
}

enum Value {
    Null,
    Integer(i64),
    Boolean(bool),
    Name(Vec<u8>),
    Array(Vec<Value>),
    Other,
}

fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\0' | b'\x0C')
}

fn is_regular(byte: u8) -> bool {
    !b" \t\n\r\0\x0C()<>[]{}/%".contains(&byte)
}

/// Reads PDF objects with lopdf's grammar (`space`, names with `#` escapes,
/// references before numbers), only as far as finding where each one ends.
struct CandidateReader<'a> {
    bytes: &'a [u8],
    steps: usize,
    inline_images: Vec<TInlineImageFacts>,
}

impl<'a> CandidateReader<'a> {
    fn charge(&mut self, steps: usize) -> Result<()> {
        self.steps = self
            .steps
            .checked_sub(steps)
            .ok_or_else(|| refusal("among more candidates than can be checked"))?;
        Ok(())
    }

    fn at(&self, position: usize) -> Option<u8> {
        self.bytes.get(position).copied()
    }

    fn rest(&self, position: usize) -> &'a [u8] {
        self.bytes.get(position..).unwrap_or_default()
    }

    fn digits(&mut self, position: usize) -> Result<usize> {
        let count = self
            .rest(position)
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        self.charge(count)?;
        Ok(count)
    }

    /// lopdf's `space`: white space, NUL, form feed and comments.
    fn space(&mut self, mut position: usize) -> Result<usize> {
        loop {
            self.charge(1)?;
            match self.at(position) {
                Some(b' ' | b'\t' | b'\n' | b'\r' | b'\0' | b'\x0C') => position += 1,
                Some(b'%') => {
                    while !matches!(self.at(position), None | Some(b'\r' | b'\n')) {
                        self.charge(1)?;
                        position += 1;
                    }
                }
                _ => return Ok(position),
            }
        }
    }

    fn content_space(&mut self, position: usize) -> Result<usize> {
        let count = self
            .rest(position)
            .iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
            .count();
        self.charge(count)?;
        Ok(position + count)
    }

    /// A name at its `/`. A `#` without two hex digits ends it, as in lopdf.
    fn name(&mut self, mut position: usize) -> Result<(Vec<u8>, usize)> {
        let mut name = Vec::new();
        position += 1;
        while let Some(byte) = self.at(position).filter(|byte| is_regular(*byte)) {
            self.charge(1)?;
            if byte != b'#' {
                name.push(byte);
                position += 1;
                continue;
            }
            let escaped = self
                .rest(position + 1)
                .get(..2)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .filter(|hex| hex.bytes().all(|digit| digit.is_ascii_hexdigit()))
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            let Some(escaped) = escaped else { break };
            name.push(escaped);
            position += 3;
        }
        Ok((name, position))
    }

    /// The end of a literal string at its `(`. Escaped parentheses do not
    /// nest; this reads any depth, lopdf at most 100.
    fn literal_string(&mut self, mut position: usize) -> Result<Option<usize>> {
        let mut depth = 0usize;
        loop {
            self.charge(1)?;
            match self.at(position) {
                None => return Ok(None),
                Some(b'\\') if self.at(position + 1).is_none() => return Ok(None),
                Some(b'\\') => position += 2,
                Some(b'(') => {
                    depth += 1;
                    position += 1;
                }
                Some(b')') => {
                    depth -= 1;
                    position += 1;
                    if depth == 0 {
                        return Ok(Some(position));
                    }
                }
                Some(_) => position += 1,
            }
        }
    }

    fn hex_string(&mut self, mut position: usize) -> Result<Option<usize>> {
        position += 1;
        loop {
            self.charge(1)?;
            match self.at(position) {
                Some(b'>') => return Ok(Some(position + 1)),
                Some(byte) if byte.is_ascii_hexdigit() || b" \t\n\r\0\x0C".contains(&byte) => {
                    position += 1;
                }
                _ => return Ok(None),
            }
        }
    }

    /// Unsigned digits at `position` that parse as `T`, and their end.
    fn unsigned<T: std::str::FromStr>(&mut self, position: usize) -> Result<Option<usize>> {
        let count = self.digits(position)?;
        let text = std::str::from_utf8(&self.rest(position)[..count]).unwrap_or_default();
        Ok((count > 0 && text.parse::<T>().is_ok()).then_some(position + count))
    }

    /// `object generation R`, which lopdf tries before a number.
    fn reference(&mut self, position: usize) -> Result<Option<usize>> {
        let Some(object_end) = self.unsigned::<u32>(position)? else {
            return Ok(None);
        };
        let generation_at = self.space(object_end)?;
        let Some(generation_end) = self.unsigned::<u16>(generation_at)? else {
            return Ok(None);
        };
        let r_at = self.space(generation_end)?;
        Ok((self.at(r_at) == Some(b'R')).then_some(r_at + 1))
    }

    /// A real (`1.`, `.5`) or an integer, signed or not.
    fn number(&mut self, position: usize) -> Result<Option<(Value, usize)>> {
        let sign = usize::from(matches!(self.at(position), Some(b'+' | b'-')));
        let whole = self.digits(position + sign)?;
        let point = position + sign + whole;
        if self.at(point) == Some(b'.') {
            let fraction = self.digits(point + 1)?;
            return Ok((whole > 0 || fraction > 0).then_some((Value::Other, point + 1 + fraction)));
        }
        let text = std::str::from_utf8(&self.rest(position)[..sign + whole]).unwrap_or_default();
        Ok((whole > 0)
            .then(|| text.parse::<i64>().ok())
            .flatten()
            .map(|value| (Value::Integer(value), point)))
    }

    /// A direct object and the `space` after it.
    fn value(&mut self, position: usize, nesting: usize) -> Result<Option<(Value, usize)>> {
        self.charge(1)?;
        let rest = self.rest(position);
        let parsed = if nesting > MAX_NESTING || rest.is_empty() {
            None
        } else if rest.starts_with(b"null") {
            Some((Value::Other, position + 4))
        } else if rest.starts_with(b"true") {
            Some((Value::Boolean(true), position + 4))
        } else if rest.starts_with(b"false") {
            Some((Value::Boolean(false), position + 5))
        } else {
            match rest[0] {
                b'/' => {
                    let (name, end) = self.name(position)?;
                    Some((Value::Name(name), end))
                }
                b'(' => self
                    .literal_string(position)?
                    .map(|end| (Value::Other, end)),
                b'<' if rest.starts_with(b"<<") => {
                    let first = self.space(position + 2)?;
                    let end = self.entries(first, nesting + 1, None)?;
                    self.rest(end)
                        .starts_with(b">>")
                        .then_some((Value::Other, end + 2))
                }
                b'<' => self.hex_string(position)?.map(|end| (Value::Other, end)),
                b'[' => {
                    let mut at = self.space(position + 1)?;
                    loop {
                        if self.at(at) == Some(b']') {
                            break Some((Value::Other, at + 1));
                        }
                        match self.value(at, nesting + 1)? {
                            Some((_, end)) => at = end,
                            None => break None,
                        }
                    }
                }
                _ => match self.reference(position)? {
                    Some(end) => Some((Value::Other, end)),
                    None => self.number(position)?,
                },
            }
        };
        match parsed {
            Some((value, end)) => Ok(Some((value, self.space(end)?))),
            None => Ok(None),
        }
    }

    /// Reads dictionary entries from `position` and returns the first
    /// position that does not continue them, as lopdf's `inner_dictionary`.
    fn entries(
        &mut self,
        mut position: usize,
        nesting: usize,
        mut read: Option<&mut Vec<(Vec<u8>, Value)>>,
    ) -> Result<usize> {
        while self.at(position) == Some(b'/') {
            let (key, after_key) = self.name(position)?;
            let value_at = self.space(after_key)?;
            let Some((value, end)) = self.value(value_at, nesting)? else {
                break;
            };
            if let Some(read) = read.as_deref_mut() {
                read.push((key, value));
            }
            position = end;
        }
        Ok(position)
    }

    /// The inline image whose dictionary starts after a `BI`, as lopdf sizes
    /// its data: /W, /H and /BPC are integers, components follow /IM or /CS,
    /// and unfiltered data spans `H * ceil(W * components * BPC / 8)` bytes.
    /// Returns where the content continues after the image's data, or `None`
    /// when this is no inline image lopdf would read.
    fn check_inline_image(&mut self, after_bi: usize) -> Result<Option<usize>> {
        let mut read = Vec::new();
        let start = self.content_space(after_bi)?;
        let end = self.entries(start, 0, Some(&mut read))?;
        if !self.rest(end).starts_with(b"ID") {
            return Ok(None);
        }
        let data = self.content_space(end + 2)?;
        // A later entry replaces an earlier one; the short key wins.
        let entry = |short: &[u8], long: &[u8]| -> Option<&Value> {
            let last = |key: &[u8]| read.iter().rev().find(|(name, _)| name == key);
            last(short).or_else(|| last(long)).map(|(_, value)| value)
        };
        let keys: [(&[u8], &[u8]); 3] = [
            (b"W", b"Width"),
            (b"H", b"Height"),
            (b"BPC", b"BitsPerComponent"),
        ];
        let mut sizes = [0u32; 3];
        for (size, (short, long)) in sizes.iter_mut().zip(keys) {
            if let Some(Value::Integer(value)) = entry(short, long) {
                *size = u32::try_from(*value)
                    .ok()
                    .filter(|value| *value > 0)
                    .ok_or_else(|| refusal("whose size is not a positive 32-bit integer"))?;
            }
        }
        let stencil = matches!(entry(b"IM", b"ImageMask"), Some(Value::Boolean(true)));
        let bits = match (stencil, sizes[2]) {
            (true, _) => 1,
            (false, 0) => 8,
            (false, bits) => bits,
        };
        self.inline_images
            .push((sizes[0] > 0 && sizes[1] > 0).then_some((sizes[0], sizes[1], bits, stencil)));
        if sizes.contains(&0) {
            // lopdf stops at a size that is absent or not an integer.
            return self.after_image_data(data);
        }
        let components = if stencil {
            1
        } else {
            match entry(b"CS", b"ColorSpace") {
                Some(Value::Name(name)) => match name.as_slice() {
                    b"DeviceGray" | b"Gray" => 1,
                    b"DeviceRGB" | b"RGB" => 3,
                    b"DeviceRGBA" | b"RGBA" | b"DeviceCMYK" | b"CMYK" => 4,
                    // lopdf refuses other colour spaces before sizing the data.
                    _ => return self.after_image_data(data),
                },
                _ => return self.after_image_data(data),
            }
        };
        let [width, height, bits] = sizes;
        let length = bits
            .checked_mul(components)
            .and_then(|bits| width.checked_mul(bits))
            .map(|bits| bits.div_ceil(8))
            .and_then(|stride| height.checked_mul(stride))
            .ok_or_else(|| refusal("whose data size overflows"))?;
        // lopdf reads unfiltered data of this length; any other image, and
        // data that runs past the stream's end, it skips to its `EI`.
        let unfiltered = entry(b"F", b"Filter").is_none();
        if unfiltered && length as usize <= self.bytes.len() - data {
            // lopdf reads `EI` after the data and may begin the next operation
            // right after it, even another image.
            let end_marker = self.content_space(data + length as usize)?;
            Ok(Some(if self.rest(end_marker).starts_with(b"EI") {
                end_marker + 2
            } else {
                data + length as usize
            }))
        } else {
            self.after_image_data(data)
        }
    }

    /// Where lopdf resumes after an image it skips: right after the first
    /// `EI` with a space, CR or LF on both sides. Without one, lopdf refuses
    /// the stream, so nothing after it is read.
    fn after_image_data(&mut self, data: usize) -> Result<Option<usize>> {
        let skipped = self.rest(data).windows(4).position(|window| {
            matches!(window[0], b' ' | b'\n' | b'\r')
                && &window[1..3] == b"EI"
                && matches!(window[3], b' ' | b'\n' | b'\r')
        });
        self.charge(skipped.unwrap_or(self.bytes.len() - data))?;
        Ok(Some(
            skipped.map_or(self.bytes.len(), |offset| data + offset + 3),
        ))
    }

    fn space_strict(
        &mut self,
        mut position: usize,
        boundaries: &[usize],
        comment_boundary: &mut Option<usize>,
    ) -> Result<usize> {
        loop {
            self.charge(1)?;
            match self.at(position) {
                Some(byte) if is_pdf_whitespace(byte) => position += 1,
                Some(b'%') => {
                    let comment_start = position;
                    while !matches!(self.at(position), None | Some(b'\r' | b'\n')) {
                        self.charge(1)?;
                        position += 1;
                    }
                    let comment_end = position;
                    if comment_boundary.is_none() {
                        *comment_boundary =
                            boundaries.iter().enumerate().find_map(|(index, &offset)| {
                                (comment_start < offset && offset < comment_end).then_some(index)
                            });
                    }
                }
                _ => return Ok(position),
            }
        }
    }

    fn pdf_whitespace_only(&mut self, mut position: usize) -> Result<usize> {
        while self.at(position).is_some_and(is_pdf_whitespace) {
            self.charge(1)?;
            position += 1;
        }
        Ok(position)
    }

    fn name_strict(&mut self, mut position: usize) -> Result<(Vec<u8>, usize)> {
        let mut name = Vec::new();
        position += 1;
        while let Some(byte) = self.at(position).filter(|byte| is_regular(*byte)) {
            self.charge(1)?;
            if byte != b'#' {
                name.push(byte);
                position += 1;
                continue;
            }
            let escaped = self
                .rest(position + 1)
                .get(..2)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .filter(|hex| hex.bytes().all(|digit| digit.is_ascii_hexdigit()))
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            let Some(escaped) = escaped else {
                return Err(content_refusal("contains a malformed # escape in a name"));
            };
            name.push(escaped);
            position += 3;
        }
        Ok((name, position))
    }

    fn number_strict(&mut self, position: usize) -> Result<Option<(Value, usize)>> {
        let sign = usize::from(matches!(self.at(position), Some(b'+' | b'-')));
        let whole = self.digits(position + sign)?;
        let point = position + sign + whole;
        if self.at(point) == Some(b'.') {
            let fraction = self.digits(point + 1)?;
            let end = point + 1 + fraction;
            if (whole > 0 || fraction > 0) && !self.at(end).is_some_and(is_regular) {
                return Ok(Some((Value::Other, end)));
            }
            return Ok(None);
        }
        if whole == 0 || self.at(point).is_some_and(is_regular) {
            return Ok(None);
        }
        let text = std::str::from_utf8(&self.rest(position)[..sign + whole]).unwrap_or_default();
        let value = text.parse::<i64>().map_or(Value::Other, Value::Integer);
        Ok(Some((value, point)))
    }

    fn value_strict(
        &mut self,
        position: usize,
        nesting: usize,
        capture_arrays: bool,
        boundaries: &[usize],
        comment_boundary: &mut Option<usize>,
    ) -> Result<Option<(Value, usize)>> {
        self.charge(1)?;
        if nesting > MAX_NESTING {
            return Err(content_refusal("exceeds the structural nesting ceiling"));
        }
        let rest = self.rest(position);
        if rest.is_empty() {
            return Ok(None);
        }
        let parsed = if rest.starts_with(b"null") && !rest.get(4).is_some_and(|b| is_regular(*b)) {
            Some((Value::Null, position + 4))
        } else if rest.starts_with(b"true") && !rest.get(4).is_some_and(|b| is_regular(*b)) {
            Some((Value::Boolean(true), position + 4))
        } else if rest.starts_with(b"false") && !rest.get(5).is_some_and(|b| is_regular(*b)) {
            Some((Value::Boolean(false), position + 5))
        } else {
            match rest[0] {
                b'/' => {
                    let (name, end) = self.name_strict(position)?;
                    Some((Value::Name(name), end))
                }
                b'(' => {
                    let end = self.literal_string(position)?.ok_or_else(|| {
                        content_refusal("contains an unterminated literal string")
                    })?;
                    Some((Value::Other, end))
                }
                b'<' if rest.starts_with(b"<<") => {
                    let first = self.space_strict(position + 2, boundaries, comment_boundary)?;
                    let end = self.entries_strict(
                        first,
                        nesting + 1,
                        None,
                        boundaries,
                        comment_boundary,
                    )?;
                    if !self.rest(end).starts_with(b">>") {
                        return Err(content_refusal(
                            "contains an unterminated or malformed dictionary",
                        ));
                    }
                    Some((Value::Other, end + 2))
                }
                b'<' => {
                    let end = self.hex_string(position)?.ok_or_else(|| {
                        content_refusal("contains an invalid or unterminated hexadecimal string")
                    })?;
                    Some((Value::Other, end))
                }
                b'[' => {
                    let mut at = self.space_strict(position + 1, boundaries, comment_boundary)?;
                    let mut items = Vec::new();
                    loop {
                        if self.at(at) == Some(b']') {
                            let val = if capture_arrays {
                                Value::Array(items)
                            } else {
                                Value::Other
                            };
                            break Some((val, at + 1));
                        }
                        if at >= self.bytes.len() {
                            return Err(content_refusal("contains an unterminated array"));
                        }
                        let Some((item, end)) = self.value_strict(
                            at,
                            nesting + 1,
                            capture_arrays,
                            boundaries,
                            comment_boundary,
                        )?
                        else {
                            return Err(content_refusal("contains an invalid array element"));
                        };
                        if capture_arrays {
                            items.push(item);
                        }
                        at = end;
                    }
                }
                b')' | b'>' | b']' | b'{' | b'}' => {
                    return Err(content_refusal("contains an unexpected delimiter"));
                }
                _ => self.number_strict(position)?,
            }
        };
        match parsed {
            Some((value, end)) => Ok(Some((
                value,
                self.space_strict(end, boundaries, comment_boundary)?,
            ))),
            None => Ok(None),
        }
    }

    fn entries_strict(
        &mut self,
        mut position: usize,
        nesting: usize,
        mut read: Option<&mut Vec<(Vec<u8>, Value)>>,
        boundaries: &[usize],
        comment_boundary: &mut Option<usize>,
    ) -> Result<usize> {
        let capture = read.is_some();
        while self.at(position) == Some(b'/') {
            let (key, after_key) = self.name_strict(position)?;
            let value_at = self.space_strict(after_key, boundaries, comment_boundary)?;
            let Some((value, end)) =
                self.value_strict(value_at, nesting, capture, boundaries, comment_boundary)?
            else {
                return Err(content_refusal(
                    "contains a dictionary key without a valid value",
                ));
            };
            if let Some(read) = read.as_deref_mut() {
                read.push((key, value));
            }
            position = end;
        }
        Ok(position)
    }

    /// Strict inline-image parser (`BI ... ID <1 delimiter> <exact payload> EI`).
    /// Never falls back to an unverified `EI` scan over arbitrary binary data.
    fn check_inline_image_strict(&mut self, after_bi: usize) -> Result<usize> {
        let mut read = Vec::new();
        let mut unused_comment = None;
        let start = self.space_strict(after_bi, &[], &mut unused_comment)?;
        let end = self.entries_strict(start, 0, Some(&mut read), &[], &mut unused_comment)?;
        if !self.rest(end).starts_with(b"ID") {
            return Err(content_refusal(
                "contains an inline image missing its ID operator",
            ));
        }
        let after_id = end + 2;
        let Some(delim) = self.at(after_id) else {
            return Err(content_refusal(
                "contains an inline image truncated right after ID",
            ));
        };
        if !is_pdf_whitespace(delim) {
            return Err(content_refusal(
                "contains an inline image ID without a whitespace delimiter",
            ));
        }
        // ISO 32000-1 §8.9.7: ID is followed by a single white-space byte;
        // CR+LF counts as one EOL delimiter.
        let data = if delim == b'\r' && self.at(after_id + 1) == Some(b'\n') {
            after_id + 2
        } else {
            after_id + 1
        };

        let entry = |short: &[u8], long: &[u8]| -> Option<&Value> {
            let last = |key: &[u8]| read.iter().rev().find(|(name, _)| name == key);
            last(short).or_else(|| last(long)).map(|(_, value)| value)
        };

        let read_positive_u32 = |short: &[u8], long: &[u8], label: &str| -> Result<u32> {
            match entry(short, long) {
                Some(Value::Integer(value)) => u32::try_from(*value)
                    .ok()
                    .filter(|v| *v > 0)
                    .ok_or_else(|| {
                        content_refusal(&format!("declares an inline image with invalid {label}"))
                    }),
                _ => Err(content_refusal(&format!(
                    "declares an inline image missing positive integer {label}"
                ))),
            }
        };
        let width = read_positive_u32(b"W", b"Width", "/Width")?;
        let height = read_positive_u32(b"H", b"Height", "/Height")?;
        let stencil = match entry(b"IM", b"ImageMask") {
            None | Some(Value::Boolean(false)) => false,
            Some(Value::Boolean(true)) => true,
            Some(_) => {
                return Err(content_refusal(
                    "declares an inline image with non-boolean /ImageMask",
                ));
            }
        };
        let bits = match entry(b"BPC", b"BitsPerComponent") {
            Some(Value::Integer(value)) => {
                let bpc = u32::try_from(*value)
                    .ok()
                    .filter(|v| matches!(v, 1 | 2 | 4 | 8 | 16));
                match bpc {
                    Some(1) => 1,
                    Some(v) if !stencil => v,
                    _ => {
                        return Err(content_refusal(
                            "declares an inline image with invalid /BitsPerComponent",
                        ));
                    }
                }
            }
            None if stencil => 1,
            _ => {
                return Err(content_refusal(
                    "declares an inline image missing /BitsPerComponent",
                ));
            }
        };

        let outer_filter: Option<&[u8]> = match entry(b"F", b"Filter") {
            None | Some(Value::Null) => None,
            Some(Value::Name(name)) => Some(name.as_slice()),
            Some(Value::Array(items)) => {
                if items.is_empty() {
                    None
                } else {
                    for item in items {
                        if !matches!(item, Value::Name(_)) {
                            return Err(content_refusal(
                                "declares an inline image with non-name /Filter entry",
                            ));
                        }
                    }
                    match &items[0] {
                        Value::Name(name) => Some(name.as_slice()),
                        _ => unreachable!(),
                    }
                }
            }
            Some(_) => {
                return Err(content_refusal(
                    "declares an inline image with invalid /Filter entry",
                ));
            }
        };

        let payload_end = match outer_filter {
            None => {
                let components: u32 = if stencil {
                    1
                } else {
                    match entry(b"CS", b"ColorSpace") {
                        Some(Value::Name(name)) => match name.as_slice() {
                            b"G" | b"DeviceGray" | b"Gray" => 1,
                            b"RGB" | b"DeviceRGB" => 3,
                            b"CMYK" | b"DeviceCMYK" | b"RGBA" | b"DeviceRGBA" => 4,
                            _ => {
                                return Err(content_refusal(
                                    "declares an unfiltered inline image with unsupported /ColorSpace",
                                ));
                            }
                        },
                        Some(Value::Array(items)) => match items.first() {
                            Some(Value::Name(name)) => match name.as_slice() {
                                b"I" | b"Indexed" | b"CalGray" | b"G" | b"DeviceGray" => 1,
                                b"CalRGB" | b"Lab" | b"RGB" | b"DeviceRGB" => 3,
                                b"CMYK" | b"DeviceCMYK" => 4,
                                _ => {
                                    return Err(content_refusal(
                                        "declares an unfiltered inline image with unsupported /ColorSpace",
                                    ));
                                }
                            },
                            _ => {
                                return Err(content_refusal(
                                    "declares an unfiltered inline image with invalid /ColorSpace array",
                                ));
                            }
                        },
                        _ => {
                            return Err(content_refusal(
                                "declares an unfiltered inline image missing /ColorSpace",
                            ));
                        }
                    }
                };
                let length = u64::from(width)
                    .checked_mul(u64::from(components))
                    .and_then(|samples| samples.checked_mul(u64::from(bits)))
                    .map(|row_bits| row_bits.div_ceil(8))
                    .and_then(|stride| u64::from(height).checked_mul(stride))
                    .and_then(|total| usize::try_from(total).ok())
                    .ok_or_else(|| {
                        content_refusal("declares an inline image whose data size overflows")
                    })?;
                if length > self.bytes.len() - data {
                    return Err(content_refusal(
                        "contains a truncated unfiltered inline image",
                    ));
                }
                self.charge(length)?;
                data + length
            }
            Some(b"AHx" | b"ASCIIHexDecode") => self.skip_ascii_hex_inline_image(data)?,
            Some(b"A85" | b"ASCII85Decode") => self.skip_ascii85_inline_image(data)?,
            Some(b"Fl" | b"FlateDecode") => self.skip_flate_inline_image(data)?,
            Some(b"RL" | b"RunLengthDecode") => self.skip_run_length_inline_image(data)?,
            Some(b"DCT" | b"DCTDecode") => self.skip_jpeg_inline_image(data)?,
            Some(other) => {
                let name = String::from_utf8_lossy(other);
                return Err(domain_error(
                    NativeErrorCode::UnsupportedFilter,
                    format!(
                        "PDF content stream declares an inline image with unsupported filter /{name}"
                    ),
                ));
            }
        };

        let ei_pos = self.pdf_whitespace_only(payload_end)?;
        if self.rest(ei_pos).starts_with(b"EI") && !self.at(ei_pos + 2).is_some_and(is_regular) {
            self.charge(2)?;
            Ok(ei_pos + 2)
        } else {
            Err(content_refusal(
                "contains an inline image missing EI at its computed end",
            ))
        }
    }

    fn skip_ascii_hex_inline_image(&mut self, mut position: usize) -> Result<usize> {
        loop {
            self.charge(1)?;
            match self.at(position) {
                Some(b'>') => return Ok(position + 1),
                Some(byte) if byte.is_ascii_hexdigit() || is_pdf_whitespace(byte) => {
                    position += 1;
                }
                _ => {
                    return Err(content_refusal(
                        "contains an invalid or unterminated ASCIIHex inline image",
                    ));
                }
            }
        }
    }

    fn skip_ascii85_inline_image(&mut self, mut position: usize) -> Result<usize> {
        loop {
            self.charge(1)?;
            match self.at(position) {
                Some(b'~') => {
                    if self.at(position + 1) == Some(b'>') {
                        return Ok(position + 2);
                    }
                    return Err(content_refusal(
                        "contains a malformed ASCII85 inline image terminator",
                    ));
                }
                Some(byte)
                    if (b'!'..=b'u').contains(&byte) || byte == b'z' || is_pdf_whitespace(byte) =>
                {
                    position += 1;
                }
                _ => {
                    return Err(content_refusal(
                        "contains an invalid or unterminated ASCII85 inline image",
                    ));
                }
            }
        }
    }

    fn skip_run_length_inline_image(&mut self, mut position: usize) -> Result<usize> {
        let mut decoded = 0usize;
        loop {
            self.charge(1)?;
            let Some(length) = self.at(position) else {
                return Err(content_refusal(
                    "contains an unterminated RunLength inline image",
                ));
            };
            position += 1;
            if length == 128 {
                return Ok(position);
            }
            if length <= 127 {
                let count = usize::from(length) + 1;
                if count > self.bytes.len() - position {
                    return Err(content_refusal(
                        "contains a truncated RunLength inline image",
                    ));
                }
                self.charge(count)?;
                position += count;
                decoded = decoded
                    .checked_add(count)
                    .ok_or_else(|| budget_refusal("RunLength inline image exceeds size ceiling"))?;
            } else {
                if position >= self.bytes.len() {
                    return Err(content_refusal(
                        "contains a truncated RunLength inline image",
                    ));
                }
                position += 1;
                let count = 257 - usize::from(length);
                decoded = decoded
                    .checked_add(count)
                    .ok_or_else(|| budget_refusal("RunLength inline image exceeds size ceiling"))?;
            }
            if decoded > MAX_DECOMPRESSED_PDF_STREAM_BYTES {
                return Err(budget_refusal(
                    "RunLength inline image exceeds the decompression ceiling",
                ));
            }
        }
    }

    fn skip_jpeg_inline_image(&mut self, data: usize) -> Result<usize> {
        if !self.rest(data).starts_with(&[0xFF, 0xD8]) {
            return Err(content_refusal(
                "contains a DCT inline image missing JPEG SOI marker",
            ));
        }
        let mut pos = data + 2;
        loop {
            self.charge(1)?;
            if self.at(pos) != Some(0xFF) {
                return Err(content_refusal(
                    "contains a malformed DCT inline image marker stream",
                ));
            }
            while self.at(pos) == Some(0xFF) {
                self.charge(1)?;
                pos += 1;
            }
            let Some(marker) = self.at(pos) else {
                return Err(content_refusal("contains a truncated DCT inline image"));
            };
            pos += 1;
            match marker {
                0xD9 => return Ok(pos),
                0x00 | 0xD8 => {
                    return Err(content_refusal(
                        "contains an unexpected JPEG marker in DCT inline image",
                    ));
                }
                0x01 | 0xD0..=0xD7 => {}
                0xDA => {
                    let seg_len = self.read_jpeg_segment_length(pos)?;
                    self.charge(seg_len)?;
                    pos += seg_len;
                    loop {
                        let Some(ff_rel) = self.rest(pos).iter().position(|&b| b == 0xFF) else {
                            return Err(content_refusal(
                                "contains an unterminated DCT inline image scan",
                            ));
                        };
                        self.charge(ff_rel + 1)?;
                        pos += ff_rel;
                        let mut next = pos;
                        while self.at(next) == Some(0xFF) {
                            self.charge(1)?;
                            next += 1;
                        }
                        let Some(code) = self.at(next) else {
                            return Err(content_refusal(
                                "contains a truncated DCT inline image scan",
                            ));
                        };
                        if code == 0x00 || (0xD0..=0xD7).contains(&code) {
                            pos = next + 1;
                            continue;
                        }
                        pos = next - 1;
                        break;
                    }
                }
                _ => {
                    let seg_len = self.read_jpeg_segment_length(pos)?;
                    self.charge(seg_len)?;
                    pos += seg_len;
                }
            }
        }
    }

    fn read_jpeg_segment_length(&self, pos: usize) -> Result<usize> {
        let Some(slice) = self.bytes.get(pos..pos + 2) else {
            return Err(content_refusal(
                "contains a truncated DCT inline image segment",
            ));
        };
        let len = usize::from(u16::from_be_bytes([slice[0], slice[1]]));
        if len < 2 || len > self.bytes.len() - pos {
            return Err(content_refusal(
                "contains a DCT inline image segment exceeding stream bounds",
            ));
        }
        Ok(len)
    }

    /// Consumes an exact RFC 1950 zlib stream (RFC 1951 deflate blocks + 4-byte
    /// Adler-32 trailer) without allocating the decoded pixels, while enforcing
    /// `MAX_DECOMPRESSED_PDF_STREAM_BYTES` on the decoded output length.
    fn skip_flate_inline_image(&mut self, data: usize) -> Result<usize> {
        let slice = self.rest(data);
        if slice.len() < 6 {
            return Err(content_refusal("contains a truncated Flate inline image"));
        }
        let cmf = slice[0];
        let flg = slice[1];
        if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 || ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0
        {
            return Err(content_refusal(
                "contains a Flate inline image with an invalid zlib header",
            ));
        }
        let start = if (flg & 0x20) != 0 { 6 } else { 2 };
        if start > slice.len() {
            return Err(content_refusal(
                "contains a truncated Flate inline image dictionary header",
            ));
        }
        let mut bits = FlateBitReader {
            bytes: slice,
            pos: start,
            bit_buf: 0,
            bit_count: 0,
        };
        let mut decoded_bytes = 0usize;
        let fixed_litlen = FlateHuffman::fixed_litlen();
        let fixed_dist = FlateHuffman::fixed_dist();
        loop {
            let bfinal = bits.read_bits(1)?;
            let btype = bits.read_bits(2)?;
            match btype {
                0 => {
                    bits.align_to_byte();
                    let header = slice
                        .get(bits.pos..bits.pos + 4)
                        .ok_or_else(|| content_refusal("has truncated Flate stored block"))?;
                    let len = u16::from_le_bytes([header[0], header[1]]);
                    let nlen = u16::from_le_bytes([header[2], header[3]]);
                    if len != !nlen {
                        return Err(content_refusal("has corrupt Flate stored block length"));
                    }
                    bits.pos += 4;
                    let count = usize::from(len);
                    if count > slice.len() - bits.pos {
                        return Err(content_refusal("has truncated Flate stored block payload"));
                    }
                    bits.pos += count;
                    decoded_bytes = decoded_bytes.checked_add(count).ok_or_else(|| {
                        budget_refusal("Flate inline image exceeds the decompression ceiling")
                    })?;
                    if decoded_bytes > MAX_DECOMPRESSED_PDF_STREAM_BYTES {
                        return Err(budget_refusal(
                            "Flate inline image exceeds the decompression ceiling",
                        ));
                    }
                }
                1 => {
                    decode_flate_huffman_block(
                        &mut bits,
                        &fixed_litlen,
                        &fixed_dist,
                        &mut decoded_bytes,
                    )?;
                }
                2 => {
                    let (litlen, dist) = read_dynamic_flate_tables(&mut bits)?;
                    decode_flate_huffman_block(&mut bits, &litlen, &dist, &mut decoded_bytes)?;
                }
                _ => {
                    return Err(content_refusal("has invalid Flate block type"));
                }
            }
            if bfinal == 1 {
                break;
            }
        }
        bits.align_to_byte();
        let end_rel = bits
            .pos
            .checked_add(4)
            .filter(|&end| end <= slice.len())
            .ok_or_else(|| content_refusal("has truncated Flate Adler-32 trailer"))?;
        self.charge(end_rel)?;
        Ok(data + end_rel)
    }

    fn scan_tokens(&mut self) -> Result<Vec<ContentToken>> {
        let mut tokens = Vec::new();
        let mut position = self.space(0)?;
        while position < self.bytes.len() {
            let start = position;
            let rest = self.rest(position);
            let (kind, end) = match rest[0] {
                b'/' => {
                    let (decoded, end) = self.name(position)?;
                    (ContentTokenKind::Name(decoded), end)
                }
                b'(' => {
                    let end = self.literal_string(position)?.unwrap_or(self.bytes.len());
                    (ContentTokenKind::OtherObject, end)
                }
                b'<' if rest.starts_with(b"<<") => {
                    let end = self.skip_dict_bounded(position, 0)?;
                    (ContentTokenKind::OtherObject, end)
                }
                b'<' => match self.hex_string(position)? {
                    Some(end) => (ContentTokenKind::OtherObject, end),
                    None => {
                        self.charge(1)?;
                        (ContentTokenKind::StrayDelimiter, position + 1)
                    }
                },
                b'[' => {
                    let end = self.skip_array_bounded(position, 0)?;
                    (ContentTokenKind::OtherObject, end)
                }
                b')' | b'>' | b']' | b'{' | b'}' => {
                    self.charge(1)?;
                    (ContentTokenKind::StrayDelimiter, position + 1)
                }
                _ => {
                    let len = rest
                        .iter()
                        .take_while(|byte| is_regular(**byte))
                        .count()
                        .max(1);
                    self.charge(len)?;
                    let raw = &rest[..len];
                    let kind = if matches!(raw, b"null" | b"true" | b"false") {
                        ContentTokenKind::OtherObject
                    } else if let Some(number) = parse_pdf_number(raw) {
                        ContentTokenKind::Number(number)
                    } else {
                        ContentTokenKind::Operator(raw.to_vec())
                    };
                    (kind, position + len)
                }
            };
            tokens.push(ContentToken {
                kind,
                span: start..end,
            });
            position = self.space(end)?;
        }
        Ok(tokens)
    }

    fn skip_array_bounded(&mut self, position: usize, nesting: usize) -> Result<usize> {
        if nesting >= MAX_NESTING {
            return Err(budget_refusal("exceeds the structural nesting ceiling"));
        }
        self.charge(1)?;
        let mut at = self.space(position + 1)?;
        while at < self.bytes.len() {
            if self.at(at) == Some(b']') {
                self.charge(1)?;
                return Ok(at + 1);
            }
            at = self.skip_nested_token(at, nesting + 1)?;
            at = self.space(at)?;
        }
        Ok(self.bytes.len())
    }

    fn skip_dict_bounded(&mut self, position: usize, nesting: usize) -> Result<usize> {
        if nesting >= MAX_NESTING {
            return Err(budget_refusal("exceeds the structural nesting ceiling"));
        }
        self.charge(2)?;
        let mut at = self.space(position + 2)?;
        while at < self.bytes.len() {
            if self.rest(at).starts_with(b">>") {
                self.charge(2)?;
                return Ok(at + 2);
            }
            at = self.skip_nested_token(at, nesting + 1)?;
            at = self.space(at)?;
        }
        Ok(self.bytes.len())
    }

    fn skip_nested_token(&mut self, position: usize, nesting: usize) -> Result<usize> {
        let rest = self.rest(position);
        match rest.first().copied() {
            None => Ok(self.bytes.len()),
            Some(b'/') => Ok(self.name(position)?.1),
            Some(b'(') => Ok(self.literal_string(position)?.unwrap_or(self.bytes.len())),
            Some(b'<') if rest.starts_with(b"<<") => self.skip_dict_bounded(position, nesting),
            Some(b'<') => Ok(self.hex_string(position)?.unwrap_or(position + 1)),
            Some(b'[') => self.skip_array_bounded(position, nesting),
            Some(b')' | b'>' | b']' | b'{' | b'}') => {
                self.charge(1)?;
                Ok(position + 1)
            }
            Some(_) => {
                let len = rest
                    .iter()
                    .take_while(|byte| is_regular(**byte))
                    .count()
                    .max(1);
                self.charge(len)?;
                Ok(position + len)
            }
        }
    }
}

struct FlateBitReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_count: u8,
}

impl FlateBitReader<'_> {
    fn read_bits(&mut self, count: u8) -> Result<u32> {
        while self.bit_count < count {
            let byte = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| content_refusal("has truncated Flate inline image data"))?;
            self.pos += 1;
            self.bit_buf |= u32::from(byte) << self.bit_count;
            self.bit_count += 8;
        }
        let mask = if count == 0 { 0 } else { (1u32 << count) - 1 };
        let value = self.bit_buf & mask;
        self.bit_buf >>= count;
        self.bit_count -= count;
        Ok(value)
    }

    fn align_to_byte(&mut self) {
        self.bit_buf = 0;
        self.bit_count = 0;
    }
}

struct FlateHuffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl FlateHuffman {
    fn build(lengths: &[u8]) -> Result<Self> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return Err(content_refusal("has invalid Flate Huffman code length"));
            }
            if len > 0 {
                counts[usize::from(len)] += 1;
            }
        }
        let mut left: i32 = 1;
        for &count in &counts[1..] {
            left = (left << 1) - i32::from(count);
            if left < 0 {
                return Err(content_refusal("has over-subscribed Flate Huffman table"));
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for len in 1..=15 {
            offsets[len] = total;
            total += usize::from(counts[len]);
        }
        let mut symbols = vec![0u16; total];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let slot = offsets[usize::from(len)];
                symbols[slot] = symbol as u16;
                offsets[usize::from(len)] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn fixed_litlen() -> Self {
        let mut lengths = [0u8; 288];
        lengths[..=143].fill(8);
        lengths[144..=255].fill(9);
        lengths[256..=279].fill(7);
        lengths[280..=287].fill(8);
        Self::build(&lengths).expect("fixed litlen Huffman table is valid")
    }

    fn fixed_dist() -> Self {
        Self::build(&[5u8; 32]).expect("fixed distance Huffman table is valid")
    }

    fn decode(&self, bits: &mut FlateBitReader<'_>) -> Result<u16> {
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0usize;
        for len in 1..=15 {
            code |= bits.read_bits(1)?;
            let count = u32::from(self.counts[len]);
            if code < first + count {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(content_refusal("has invalid Flate Huffman code"))
    }
}

fn read_dynamic_flate_tables(
    bits: &mut FlateBitReader<'_>,
) -> Result<(FlateHuffman, FlateHuffman)> {
    const CODE_LENGTH_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let hlit = bits.read_bits(5)? as usize + 257;
    let hdist = bits.read_bits(5)? as usize + 1;
    let hclen = bits.read_bits(4)? as usize + 4;
    if hlit > 286 || hdist > 32 {
        return Err(content_refusal(
            "has out-of-range dynamic Flate table counts",
        ));
    }
    let mut cl_lengths = [0u8; 19];
    for &slot in &CODE_LENGTH_ORDER[..hclen] {
        cl_lengths[slot] = bits.read_bits(3)? as u8;
    }
    let cl_table = FlateHuffman::build(&cl_lengths)?;
    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_table.decode(bits)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths
                    .last()
                    .ok_or_else(|| content_refusal("has invalid Flate repeat code"))?;
                let repeat = bits.read_bits(2)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(content_refusal("has overflowing Flate code-length repeat"));
                }
                lengths.resize(lengths.len() + repeat, prev);
            }
            17 => {
                let repeat = bits.read_bits(3)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err(content_refusal("has overflowing Flate zero repeat"));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = bits.read_bits(7)? as usize + 11;
                if lengths.len() + repeat > total {
                    return Err(content_refusal("has overflowing Flate zero repeat"));
                }
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => return Err(content_refusal("has invalid Flate code-length symbol")),
        }
    }
    if lengths[256] == 0 {
        return Err(content_refusal(
            "has dynamic Flate table without end-of-block",
        ));
    }
    Ok((
        FlateHuffman::build(&lengths[..hlit])?,
        FlateHuffman::build(&lengths[hlit..])?,
    ))
}

fn decode_flate_huffman_block(
    bits: &mut FlateBitReader<'_>,
    litlen: &FlateHuffman,
    dist: &FlateHuffman,
    decoded_bytes: &mut usize,
) -> Result<()> {
    const LENGTH_BASE: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LENGTH_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    loop {
        let sym = litlen.decode(bits)?;
        if sym < 256 {
            *decoded_bytes = decoded_bytes.checked_add(1).ok_or_else(|| {
                budget_refusal("Flate inline image exceeds the decompression ceiling")
            })?;
        } else if sym == 256 {
            return Ok(());
        } else if sym <= 285 {
            let idx = usize::from(sym - 257);
            let extra = bits.read_bits(LENGTH_EXTRA[idx])? as usize;
            let match_len = LENGTH_BASE[idx] + extra;
            let dist_sym = usize::from(dist.decode(bits)?);
            if dist_sym >= DIST_EXTRA.len() {
                return Err(content_refusal("has invalid Flate distance symbol"));
            }
            let _ = bits.read_bits(DIST_EXTRA[dist_sym])?;
            *decoded_bytes = decoded_bytes.checked_add(match_len).ok_or_else(|| {
                budget_refusal("Flate inline image exceeds the decompression ceiling")
            })?;
        } else {
            return Err(content_refusal("has invalid Flate literal/length symbol"));
        }
        if *decoded_bytes > MAX_DECOMPRESSED_PDF_STREAM_BYTES {
            return Err(budget_refusal(
                "Flate inline image exceeds the decompression ceiling",
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(content: &str) -> bool {
        parse_content(content.as_bytes()).is_err()
    }

    #[test]
    fn parses_inline_images_lopdf_can_size_and_what_only_looks_like_one() {
        assert!(matches!(
            parse_content(b"q BI /W 2 /H 1 /BPC 8 /CS /RGB ID abcdef EI Q"),
            Ok(Ok(_))
        ));
        for content in [
            // A colour space lopdf does not size, and filtered data.
            "BI /W 1 /H 9 /BPC 8 /CS /Indexed ID x EI",
            "BI /W 9 /H 9 /BPC 8 /CS /RGB /F /AHx ID 00> EI",
            // No `ID` follows, or the `BI` is inside a name.
            "BT (x BI /W -1) Tj ET",
            "/NBI /W -1 /H 1 /BPC 8 /CS /RGB ID x EI",
            // Image-like text in a string, a comment or another image's data.
            "BT /F1 9 Tf ( BI /W -1 /H 1 /BPC 8 /CS /RGB ID x EI) Tj ET",
            "% BI /W -1 /H 1 /BPC 8 /CS /RGB ID x EI\nq Q",
            "BI /W 1 /H 1 /BPC 8 /CS /G /F /AHx ID 0 BI /W -1 /H 1 /BPC 8 /CS /G ID x > EI Q",
            // Data running past the stream's end: lopdf skips the image.
            "BI /W 4 /H 4 /BPC 8 /CS /RGB ID x EI ",
        ] {
            assert!(!refused(content), "{content}");
        }
        // Nested image-like text inside one string stays within the scan budget.
        let nested = format!("BT ({}{}) Tj ET", " BI /X (".repeat(80), ")".repeat(80));
        assert!(!refused(&nested));
        // Ordinary drawing with many numeric operands stays within it too.
        let path = format!("0 0 m\n{}S\n", "0 0 0 0 0 0 c\n".repeat(10_000));
        assert!(matches!(parse_content(path.as_bytes()), Ok(Ok(_))));
    }

    #[test]
    fn refuses_inline_images_whose_data_lopdf_cannot_size() {
        for content in [
            "BI /W -1 /H 1 /BPC 8 /CS /RGB ID x EI",
            "BI /Width 2147483647 /H 1 /BPC 8 /CS /RGB ID x EI",
            "BI /W 1 /H 1 /BPC 0 /IM true ID x EI",
            "BI /W 4294967296 /H 1 /BPC 8 /CS /G ID x EI",
            // Overflows u32 even when lopdf would not read the data.
            "BI /W 65536 /H 65536 /BPC 8 /CS /CMYK /F /DCT ID x EI",
            // Read past a reference, an escaped key, a comment and nesting.
            "BI /D 1 0 R /W -1 /H 1 /BPC 8 /CS /G ID x EI",
            "BI /#57 -1 /H 1 /BPC 8 /CS /RGB ID x EI",
            "BI /DP << /K [1 (a\\)b) <0F>] >> % note\n/W -1 /H 1 /BPC 8 /CS /G ID x EI",
            // Right after the previous image's `EI`.
            "BI /W 1 /H 1 /BPC 8 /CS /Gray ID xEIBI /W -1 /H 1 /BPC 8 /CS /G ID x EI",
        ] {
            assert!(refused(content), "{content}");
        }
    }

    #[test]
    fn scan_graphics_state_computes_underflow_open_depth_and_exact_spans() {
        let scan = |bytes: &[u8]| {
            let mut spans = Vec::new();
            let balance =
                scan_graphics_state(bytes, |span| spans.push((span.start, span.end))).unwrap();
            (balance, spans)
        };

        assert_eq!(scan(b""), ((0, 0), vec![]));
        assert_eq!(scan(b"q Q"), ((0, 0), vec![]));
        assert_eq!(scan(b"q\n1 0 0 rg 0 0 10 10 re f\nQ\n"), ((0, 0), vec![]));
        assert_eq!(
            scan(b"Q\n1 0 0 rg 0 0 200 100 re f\n"),
            ((1, 0), vec![(0, 1)])
        );
        assert_eq!(scan(b"q\n1 0 0 rg 0 0 200 100 re f\n"), ((0, 1), vec![]));
        assert_eq!(scan(b"Q Q q"), ((2, 1), vec![(0, 1), (2, 3)]));
        assert_eq!(scan(b"q Q Q q"), ((1, 1), vec![(4, 5)]));
        assert_eq!(scan(b"q q Q"), ((0, 1), vec![]));
        // Delimiter-adjacent q/Q tokens with no intervening spaces.
        assert_eq!(scan(b"q(hello)Tj Q"), ((0, 0), vec![]));
        assert_eq!(scan(b"Q(hello)Tj"), ((1, 0), vec![(0, 1)]));
    }

    #[test]
    fn scan_graphics_state_ignores_literal_q_and_cap_q_in_strings_names_hex_comments_and_compat() {
        let stream = concat!(
            "% Q q Q\n",
            "q\n",
            "/Span << /ActualText (octal\\101\\(escaped Q\\) (nested q Q) \\\\) /Lang <5171> /Q /q /#51 true >> BDC\n",
            "BT /F1 12 Tf 10 20 Td (Q q \\) Q) Tj [(q) -10 <51> (Q)] TJ ET\n",
            "EMC\n",
            "BX 1 2 CustomOp Q EX\n",
            "% trailing comment with Q and no newline"
        );
        // The `q` at line 2 is closed by the `Q` inside `BX ... EX`, so net is (0, 0).
        let mut spans = Vec::new();
        let balance = scan_graphics_state(stream.as_bytes(), |span| spans.push(span)).unwrap();
        assert_eq!(balance, (0, 0));
        assert!(spans.is_empty());
    }

    #[test]
    fn scan_graphics_state_skips_unfiltered_and_filtered_inline_images_with_embedded_q_and_ei() {
        // Unfiltered 8x1 Gray with leading space pixel byte, embedded ` EI ` and `Q`, CRLF ID delimiter.
        let mut unfiltered = b"q BI /W 8 /H 1 /BPC 8 /CS /G ID\r\n".to_vec();
        unfiltered.extend_from_slice(b" Q EI Q!");
        unfiltered.extend_from_slice(b" EI Q");
        assert_eq!(scan_graphics_state(&unfiltered, |_| {}).unwrap(), (0, 0));

        // Unfiltered Indexed and ImageMask without /BPC or /CS.
        let indexed = b"q BI /W 1 /H 1 /BPC 8 /CS [/I /RGB 1 <ff000000ff00>] ID Q EI Q";
        assert_eq!(scan_graphics_state(indexed, |_| {}).unwrap(), (0, 0));
        let mask = b"q BI /W 8 /H 1 /IM true ID Q EI Q";
        assert_eq!(scan_graphics_state(mask, |_| {}).unwrap(), (0, 0));

        // ASCIIHex, ASCII85 (with literal `q` and `Q` in ASCII85 data), and filter array [/AHx /Fl].
        assert_eq!(
            scan_graphics_state(b"q BI /W 1 /H 1 /BPC 8 /CS /G /F /AHx ID 51> EI Q", |_| {})
                .unwrap(),
            (0, 0)
        );
        assert_eq!(
            scan_graphics_state(
                b"q BI /W 1 /H 1 /BPC 8 /CS /G /F /A85 ID QqQq~> EI Q",
                |_| {}
            )
            .unwrap(),
            (0, 0)
        );
        assert_eq!(
            scan_graphics_state(
                b"q BI /W 1 /H 1 /BPC 8 /CS /G /F [/AHx /Fl] /DP [null << /Predictor 1 >>] ID 789c6b000000810081> EI Q",
                |_| {}
            )
            .unwrap(),
            (0, 0)
        );

        // Flate stored block containing embedded ` EI ` and `Q`.
        let mut flate_stored = b"q BI /W 8 /H 1 /BPC 8 /CS /G /F /Fl ID ".to_vec();
        flate_stored.extend_from_slice(b"x\x01\x01\x08\x00\xf7\xff\x01Q EI Qz\x08a\x02;");
        flate_stored.extend_from_slice(b" EI Q");
        assert_eq!(scan_graphics_state(&flate_stored, |_| {}).unwrap(), (0, 0));

        // Flate Huffman-compressed stream produced by lopdf's real zlib compressor.
        let mut raw_pixels = vec![b'Q'; 128];
        raw_pixels.extend_from_slice(b" EI Q q ");
        raw_pixels.extend(std::iter::repeat_n(0x42u8, 128));
        let mut compressed_stream = Stream::new(Dictionary::new(), raw_pixels);
        compressed_stream.compress().unwrap();
        let mut flate_huffman = b"q BI /W 264 /H 1 /BPC 8 /CS /G /F /FlateDecode ID ".to_vec();
        flate_huffman.extend_from_slice(&compressed_stream.content);
        flate_huffman.extend_from_slice(b" EI Q");
        assert_eq!(scan_graphics_state(&flate_huffman, |_| {}).unwrap(), (0, 0));

        // RunLength with literal `Q` and ` EI ` bytes.
        let mut rl = b"q BI /W 6 /H 1 /BPC 8 /CS /G /F /RL ID ".to_vec();
        rl.extend_from_slice(&[5, b'Q', b' ', b'E', b'I', b' ', b'Q', 128]);
        rl.extend_from_slice(b" EI Q");
        assert_eq!(scan_graphics_state(&rl, |_| {}).unwrap(), (0, 0));

        // DCT/JPEG with embedded ` EI ` and `Q` in a COM segment.
        let mut dct = b"q BI /W 1 /H 1 /BPC 8 /CS /G /F /DCT ID ".to_vec();
        dct.extend_from_slice(&[
            0xFF, 0xD8, // SOI
            0xFF, 0xFE, 0x00, 0x09, b' ', b'E', b'I', b' ', b'Q', b' ', b'q', // COM
            0xFF, 0xDA, 0x00, 0x04, 0x01, 0x00, // SOS
            0x51, 0xFF, 0x00, 0x71, // entropy data with stuffed 0xFF00 and Q/q bytes
            0xFF, 0xD9, // EOI
        ]);
        dct.extend_from_slice(b" EI Q");
        assert_eq!(scan_graphics_state(&dct, |_| {}).unwrap(), (0, 0));
    }

    #[test]
    fn scan_graphics_state_refuses_malformed_tokens_operands_and_unsupported_inline_images() {
        for bad in [
            b"1 q".as_slice(),
            b"0 Q",
            b"1 0 0 rg (unterminated",
            b"1 0 0 rg <51",
            b"1 0 0 rg <GG>",
            b"1 0 0 rg [1 2",
            b"1 0 0 rg << /K 1",
            b"1 0 0 rg << /K >>",
            b"1 0 0 rg )",
            b"1 0 0 rg ]",
            b"1 0 0 rg }",
            b"1 0 0 rg >>",
            b"1 0 0 rg0",
            b"qQ",
            b"1 0 R",
            b"/Bad#GG 1 Tf",
            b"BX 1 0 0 rg",
            b"EX",
            b"BI /W 1 /H 1 /BPC 8 /CS /G ID x",
            b"BI /W 4 /H 1 /BPC 8 /CS /G ID x EI",
            b"BI /W 1 /H 1 /BPC 8 /CS /G /F /LZW ID \x80 EI",
            b"BI /W 1 /H 1 /BPC 8 /CS /G /F /CCF ID \x98 EI",
            b"BI /W 1 /H 1 /BPC 8 /CS /G /F /Fl ID \x00\x00\x00\x00\x00\x00 EI",
            b"BI /W 1 /H 1 /BPC 8 /CS /G /F /AHx ID 51 EI",
            b"BI /W 1 /H 1 /BPC 8 /CS /G /F /A85 ID J, EI",
        ] {
            assert!(
                scan_graphics_state(bad, |_| {}).is_err(),
                "expected refusal for {:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn multi_stream_page_scan_handles_split_tokens_legacy_adjacency_and_refuses_ambiguity() {
        let make_doc = |streams: &[&[u8]]| {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let contents = streams
                .iter()
                .map(|bytes| {
                    Object::Reference(
                        doc.add_object(Stream::new(Dictionary::new(), bytes.to_vec())),
                    )
                })
                .collect();
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                "Contents" => Object::Array(contents),
            });
            doc.objects.insert(
                pages_id,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(page_id)],
                    "Count" => 1,
                }
                .into(),
            );
            let root_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", root_id);
            (doc, page_id)
        };

        // True split string and true split operator across streams.
        let (doc, page_id) = make_doc(&[b"BT /F1 11 Tf 10 20 Td (CROSS", b"BOUNDARY) Tj ET\n"]);
        assert_eq!(
            scan_page_graphics_state(&doc, doc.get_dictionary(page_id).unwrap(), None, None)
                .unwrap(),
            (0, 0)
        );
        let (doc, page_id) = make_doc(&[b"Q\n1 0 0 r", b"g 0 0 200 100 re f"]);
        assert_eq!(
            scan_page_graphics_state(&doc, doc.get_dictionary(page_id).unwrap(), None, None)
                .unwrap(),
            (1, 0)
        );

        // Legacy delimiter-less adjacency not involving q/Q succeeds in both split and print.
        let (doc, page_id) = make_doc(&[b"0 0 1 rg", b"0 0 10 10 re f"]);
        assert_eq!(
            scan_page_graphics_state(&doc, doc.get_dictionary(page_id).unwrap(), None, None)
                .unwrap(),
            (0, 0)
        );

        // Reader-dependent q/Q boundary interpretations must be refused for split,
        // while print composition resolves them explicitly into its single Form stream.
        for ambiguous in [
            [b"1 0 0 rg".as_slice(), b"Q 0 0 10 10 re f".as_slice()],
            [b"q", b"0 0 1 rg"],
            [b"q", b"Q"],
            [b"1 0 0 rg % note", b"Q"],
        ] {
            let (doc, page_id) = make_doc(&ambiguous);
            let page = doc.get_dictionary(page_id).unwrap();
            assert!(
                scan_page_graphics_state(&doc, page, None, None).is_err(),
                "expected split refusal for ambiguous boundary {:?}",
                ambiguous
            );
            let mut composed = b"q\n".to_vec();
            append_isolated_page_content_for_print(&doc, page, 1, &mut composed).unwrap();
            composed.extend_from_slice(b"Q\n");
            assert_eq!(scan_graphics_state(&composed, |_| {}).unwrap(), (0, 0));
        }

        // Unread structural base streams must be refused without a StructuralSource,
        // and scanned transiently when a StructuralSource is provided.
        let (doc, page_id) = make_doc(&[b"Q\n1 0 0 rg 0 0 200 100 re f\n"]);
        let mut saved = Vec::new();
        let mut doc_clone = doc.clone();
        doc_clone.save_to(&mut saved).unwrap();
        let mut source = SourcePdf::open_append_base(saved.as_slice(), saved.len() as u64).unwrap();
        let mut incremental = source.take_append_base().unwrap();
        let indexed_page = incremental
            .previous_document
            .get_dictionary(page_id)
            .unwrap();
        assert!(scan_page_graphics_state(
            &incremental.previous_document,
            indexed_page,
            None,
            Some(&incremental.unavailable_base_streams),
        )
        .is_err());
        assert_eq!(
            scan_page_graphics_state(
                &incremental.previous_document,
                indexed_page,
                Some(&source as StructuralSource),
                Some(&incremental.unavailable_base_streams),
            )
            .unwrap(),
            (1, 0)
        );

        // Forced incremental split route on an indexed base with StructuralSource preserves
        // stream IDs and isolates unmatched Q.
        let instructions: SplitPagesFile = serde_json::from_str(
            r#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":200,"height":100},"sourceClipRect":{"x":0,"y":0,"width":100,"height":100}}]}]}"#,
        )
        .unwrap();
        let orig_content_id = incremental
            .previous_document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        split_pages_incremental(
            &mut incremental,
            Some(&source as StructuralSource),
            &instructions,
        )
        .unwrap();
        let new_pages = incremental.new_document.get_pages();
        let out_page = incremental
            .new_document
            .get_dictionary(*new_pages.get(&1).unwrap())
            .unwrap();
        let out_contents = out_page.get(b"Contents").unwrap().as_array().unwrap();
        assert_eq!(out_contents.len(), 3);
        assert_eq!(out_contents[1].as_reference().unwrap(), orig_content_id);
        let prefix = incremental
            .new_document
            .get_object(out_contents[0].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&prefix.content).ends_with("n\nq\n"),
            "extra q must be saved after clip: {:?}",
            String::from_utf8_lossy(&prefix.content)
        );
    }
}
