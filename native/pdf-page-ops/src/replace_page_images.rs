//! Replaces the images of scanned pages in place with smaller re-encodings.
//!
//! Each instruction pairs a page of the input with a page of a replacement PDF
//! that holds the same page rendered in display orientation and encoded more
//! compactly. A page qualifies when everything it paints comes from images:
//! text on it must be hidden OCR text, and it must not draw Form XObjects. A
//! qualifying page keeps its dictionary, so bookmarks, links, page labels and
//! annotations that name it stay valid; only its content and resources change
//! to the replacement drawn over the page view plus the page's own hidden text.
//! A page keeps its content when the replacement does not save enough bytes.

use super::*;
use crate::split_pages::PdfMatrix;
use lopdf::content::{Content, Operation as ContentOperation};
use lopdf::dictionary;
use serde::Serialize;
use std::path::PathBuf;

const REPLACEMENT_XOBJECT_NAME: &str = "EvbOptimizedPage";
const MAX_REPLACEMENT_CONTENT_BYTES: usize = 64 * 1024 * 1024;
const MAX_STREAM_GRAPH_DEPTH: usize = 64;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReplacePageImagesFile<R = PathBuf> {
    #[serde(
        deserialize_with = "deserialize_collection",
        bound(deserialize = "R: Deserialize<'de>")
    )]
    pub(crate) pages: Vec<ReplacePageImagesPage<R>>,
    /// A replacement is used only when its bytes are at most this fraction of
    /// the bytes the page's own content and images take.
    pub(crate) max_byte_ratio: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ReplacePageImagesPage<R> {
    /// One-based page number in the input.
    pub(crate) page_number: u32,
    /// The replacement PDF: its path on desktop, its index among the
    /// request's attached PDFs in the browser.
    pub(crate) replacement: R,
    /// One-based page number in `replacement`.
    pub(crate) replacement_page_number: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ReplacePageOutcome {
    Replaced,
    NotSmaller,
    NoImages,
    VisibleText,
    VisibleDrawing,
    FormXobject,
    UnsupportedText,
    TaggedContent,
    OptionalContent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ClassifyPageOutcome {
    Eligible,
    NoImages,
    VisibleText,
    VisibleDrawing,
    FormXobject,
    UnsupportedText,
    TaggedContent,
    OptionalContent,
}

impl ClassifyPageOutcome {
    fn from_source_outcome(outcome: Option<ReplacePageOutcome>) -> Result<Self> {
        Ok(match outcome {
            None => Self::Eligible,
            Some(ReplacePageOutcome::NoImages) => Self::NoImages,
            Some(ReplacePageOutcome::VisibleText) => Self::VisibleText,
            Some(ReplacePageOutcome::VisibleDrawing) => Self::VisibleDrawing,
            Some(ReplacePageOutcome::FormXobject) => Self::FormXobject,
            Some(ReplacePageOutcome::UnsupportedText) => Self::UnsupportedText,
            Some(ReplacePageOutcome::TaggedContent) => Self::TaggedContent,
            Some(ReplacePageOutcome::OptionalContent) => Self::OptionalContent,
            Some(ReplacePageOutcome::Replaced | ReplacePageOutcome::NotSmaller) => {
                return Err(
                    "source-only page classification cannot return a replacement outcome".into(),
                );
            }
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClassifyPageEntry {
    page_number: u32,
    outcome: ClassifyPageOutcome,
    /// For an eligible page, the lowest physical resolution (pixels per inch
    /// on the image's sparser axis, after the painted CTM and `/UserUnit`)
    /// of the images it paints; null when unknown or not eligible.
    source_dpi: Option<f64>,
    /// Whether the eligible page paints exactly one image XObject, unclipped,
    /// unmasked and in its plain graphics state, that `recompress-images`
    /// admits and that nothing on the page pins.
    direct_recompress_eligible: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClassifyPageImagesReport {
    format: &'static str,
    page_count: u32,
    pages: Vec<ClassifyPageEntry>,
}

const CLASSIFY_PAGE_IMAGES_FORMAT: &str = "evb-pdf-classify-page-images";

pub(crate) fn read_replace_page_images_file(path: &Path) -> Result<ReplacePageImagesFile> {
    validate_replace_page_images(read_json_sidecar(path, "replace-page-images instructions")?)
}

fn validate_replace_page_images<R>(
    instructions: ReplacePageImagesFile<R>,
) -> Result<ReplacePageImagesFile<R>> {
    if !(instructions.max_byte_ratio > 0.0 && instructions.max_byte_ratio <= 1.0) {
        return Err("replace-page-images maxByteRatio must be in (0, 1]".into());
    }
    let mut seen = HashSet::new();
    for page in &instructions.pages {
        if page.page_number == 0 || page.replacement_page_number == 0 {
            return Err("replace-page-images page numbers are one-based".into());
        }
        if !seen.insert(page.page_number) {
            return Err("replace-page-images names a page more than once".into());
        }
    }
    Ok(instructions)
}

struct LoadedReplacement<R> {
    key: R,
    document: Document,
    resolver: PageTreeResolver,
    copied: HashMap<ObjectId, ObjectId>,
}

pub(crate) fn write_classify_page_images_path(
    input_path: &Path,
    page_numbers: Option<&[u32]>,
    output: &mut impl Write,
) -> Result<()> {
    let (file, len) = open_source_file(input_path)?;
    let bytes = classify_page_images_from_source(file, len, page_numbers.unwrap_or(&[]))?;
    output.write_all(&bytes)?;
    Ok(())
}

/// Source-only preflight for `replace-page-images`: classifies each requested
/// page (or every page `1..=page_count` when `page_numbers` is empty) using the
/// exact source-only checks that `replace_page_images` runs before reading any
/// replacement raster.
pub(crate) fn classify_page_images_from_source<S: ByteSource>(
    source: S,
    len: u64,
    page_numbers: &[u32],
) -> Result<Vec<u8>> {
    validate_classify_page_numbers(page_numbers)?;
    let (source, mut incremental) = if page_numbers.is_empty() {
        let mut pdf = SourcePdf::open_append_base(source, len)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
        let base = pdf
            .take_append_base()
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
        (pdf, base)
    } else {
        SourcePdf::open_page_content_append_base(source, len, page_numbers)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?
    };
    let report = classify_page_images_in(
        &mut incremental,
        Some(&source as StructuralSource),
        page_numbers,
    )?;
    Ok(serde_json::to_vec(&report)?)
}

/// The source resolution and direct-recompression eligibility of an
/// eligible page from the images it paints. Both come from the page's own
/// `recompress-images` walk, at a target of one DPI so that each image's
/// needed scale is the reciprocal of its lowest physical axis resolution.
/// `recompress-images` still walks the whole document and leaves an image
/// that another page pins untouched.
pub(crate) fn painted_image_facts(
    incremental: &IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_number: u32,
    page_id: ObjectId,
    painted: &PaintedImages,
) -> Result<(Option<f64>, bool)> {
    if painted.images.is_empty() {
        return Ok((None, false));
    }
    let mut walk = ImageWalk::new(incremental, structural, 1.0, MAX_PIN_TRAVERSAL_NODES);
    walk.walk_page(page_number, page_id)?;
    let mut source_dpi = (!painted.inline_image).then_some(f64::INFINITY);
    for image in &painted.images {
        let dpi = image
            .id
            .and_then(|id| walk.uses.get(&id))
            .map(|usage| 1.0 / usage.needed_scale)
            .filter(|dpi| dpi.is_finite() && *dpi > 0.0);
        source_dpi = match (source_dpi, dpi) {
            (Some(lowest), Some(dpi)) => Some(lowest.min(dpi)),
            _ => None,
        };
    }
    let source_dpi = source_dpi
        .filter(|dpi| dpi.is_finite())
        .map(|dpi| (dpi * 100.0).round() / 100.0);
    let document = &incremental.previous_document;
    let direct = match painted.images.as_slice() {
        [image] if !painted.inline_image && !image.obscured => image.id.is_some_and(|id| {
            walk.is_rewritable(id)
                && document
                    .get_object(id)
                    .and_then(Object::as_stream)
                    .is_ok_and(|stream| recompress_admits_image(document, &stream.dict))
        }),
        _ => false,
    };
    Ok((source_dpi, direct))
}

fn validate_classify_page_numbers(page_numbers: &[u32]) -> Result<()> {
    let mut seen = HashSet::with_capacity(page_numbers.len());
    for &page_number in page_numbers {
        if page_number == 0 {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "classify-page-images page numbers are one-based",
            ));
        }
        if !seen.insert(page_number) {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "classify-page-images names a page more than once",
            ));
        }
    }
    Ok(())
}

fn classify_page_images_in(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    requested_pages: &[u32],
) -> Result<ClassifyPageImagesReport> {
    assert_plaintext_base(
        incremental.get_prev_documents(),
        "Encrypted PDFs are not supported by native page ops",
    )?;
    let resolver = PageTreeResolver::new(&incremental.previous_document)?;
    let total_pages = resolver.page_count();
    let page_numbers: Vec<u32> = if requested_pages.is_empty() {
        (1..=total_pages).collect()
    } else {
        requested_pages.to_vec()
    };
    let mut pages = Vec::with_capacity(page_numbers.len());
    for page_number in page_numbers {
        let page_id = resolver.page_id(&incremental.previous_document, page_number)?;
        let classification =
            inspect_source_page_for_replacement(incremental, structural, page_id, false, true)?;
        let (source_dpi, direct_recompress_eligible) = if classification.outcome.is_none() {
            painted_image_facts(
                incremental,
                structural,
                page_number,
                page_id,
                &classification.painted,
            )?
        } else {
            (None, false)
        };
        pages.push(ClassifyPageEntry {
            page_number,
            outcome: ClassifyPageOutcome::from_source_outcome(classification.outcome)?,
            source_dpi,
            direct_recompress_eligible,
        });
    }
    Ok(ClassifyPageImagesReport {
        format: CLASSIFY_PAGE_IMAGES_FORMAT,
        page_count: total_pages,
        pages,
    })
}

pub(crate) fn write_replace_page_images_path(
    input_path: &Path,
    output_path: &Path,
    instructions: &ReplacePageImagesFile,
) -> Result<()> {
    let page_numbers: Vec<u32> = instructions
        .pages
        .iter()
        .map(|page| page.page_number)
        .collect();
    let (source, mut incremental) =
        SourcePdf::open_page_content_append_base_path(input_path, &page_numbers)?;
    let structural = Some(&source as StructuralSource);
    let report = replace_page_images_in(&mut incremental, structural, instructions, |path| {
        load_pdf_path(path)
    })?;
    if report.changed {
        let revision_bytes = build_incremental_revision(&mut incremental)?;
        let expected_object_ids = collect_incremental_append_object_ids(&incremental);
        with_staged_incremental_output(input_path, output_path, |staged_output_path| {
            write_incremental_revision(
                staged_output_path,
                &incremental,
                &revision_bytes,
                &expected_object_ids,
            )
        })?;
    }
    serde_json::to_writer(std::io::stdout().lock(), &report.json)?;
    Ok(())
}

/// The browser's `replacePageImages`: the revision
/// `write_replace_page_images_path` appends, empty when no page was replaced,
/// and the report it prints. Instructions name replacement PDFs by their index
/// in `replacements`.
#[cfg(any(test, all(target_family = "wasm", target_os = "unknown")))]
pub(crate) fn replace_page_images_bytes(
    data: &[u8],
    instructions: &[u8],
    replacements: &[&[u8]],
) -> Result<ReportedBytes> {
    let instructions: ReplacePageImagesFile<usize> = validate_replace_page_images(
        parse_json_sidecar_bytes(instructions, "replace-page-images instructions")?,
    )?;
    if instructions
        .pages
        .iter()
        .any(|page| page.replacement >= replacements.len())
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "replace-page-images names a replacement PDF the request does not carry",
        ));
    }
    if data.len() > PAGE_OP_WASM_MAX_BUFFER_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Page-op WASM input exceeds the input admission ceiling",
        ));
    }
    let page_numbers: Vec<u32> = instructions
        .pages
        .iter()
        .map(|page| page.page_number)
        .collect();
    let (source, mut incremental) =
        SourcePdf::open_page_content_append_base(data, u64::try_from(data.len())?, &page_numbers)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let structural = Some(&source as StructuralSource);
    let report = replace_page_images_in(&mut incremental, structural, &instructions, |&index| {
        load_pdf_bytes(replacements[index])
    })?;
    Ok(ReportedBytes {
        page_count: page_count(&incremental.previous_document),
        data: if report.changed {
            appended_revision_bytes(&mut incremental)?
        } else {
            Vec::new()
        },
        report: serde_json::to_vec(&report.json)?,
    })
}

/// Streaming host-file `replace-page-images`: opens `source` by range, reads
/// replacement PDFs on demand via `load_replacement`, appends the revision via
/// `write` when any page was replaced, and returns `(page_count, report_json)`.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub(crate) fn replace_page_images_to_source<S: ByteSource>(
    source: S,
    len: u64,
    instructions: &[u8],
    mut load_replacement_bytes: impl FnMut(usize) -> Result<Vec<u8>>,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, Vec<u8>)> {
    let instructions: ReplacePageImagesFile<usize> = validate_replace_page_images(
        parse_json_sidecar_bytes(instructions, "replace-page-images instructions")?,
    )?;
    let page_numbers: Vec<u32> = instructions
        .pages
        .iter()
        .map(|page| page.page_number)
        .collect();
    let (pdf, mut incremental) =
        SourcePdf::open_page_content_append_base(source, len, &page_numbers)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let report = replace_page_images_in(
        &mut incremental,
        Some(&pdf as StructuralSource),
        &instructions,
        |&index| load_pdf_bytes(&load_replacement_bytes(index)?),
    )?;
    let pages = page_count(&incremental.previous_document);
    if report.changed {
        let revision = build_incremental_revision(&mut incremental)?;
        let expected_object_ids = collect_incremental_append_object_ids(&incremental);
        validate_incremental_append_bytes(
            &revision,
            len,
            incremental.previous_xref_start(),
            &expected_object_ids,
        )?;
        validate_incremental_append_bytes(
            &write(&revision)?,
            len,
            incremental.previous_xref_start(),
            &expected_object_ids,
        )?;
    }
    Ok((pages, serde_json::to_vec(&report.json)?))
}

fn replace_page_images_in<R: Clone + PartialEq>(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    instructions: &ReplacePageImagesFile<R>,
    mut load_replacement: impl FnMut(&R) -> Result<Document>,
) -> Result<PassReport> {
    assert_plaintext_base(
        incremental.get_prev_documents(),
        "Encrypted PDFs are not supported by native page ops",
    )?;
    let resolver = PageTreeResolver::new(&incremental.previous_document)?;
    let mut replacement: Option<LoadedReplacement<R>> = None;
    let mut reports = Vec::with_capacity(instructions.pages.len());
    let mut replaced = false;
    for page in &instructions.pages {
        if replacement
            .as_ref()
            .is_none_or(|loaded| loaded.key != page.replacement)
        {
            let document = load_replacement(&page.replacement).map_err(|error| {
                classify_pdf_load_error(error, "Failed to parse replacement PDF")
            })?;
            replacement = Some(LoadedReplacement {
                key: page.replacement.clone(),
                resolver: PageTreeResolver::new(&document)?,
                document,
                copied: HashMap::new(),
            });
        }
        let loaded = replacement
            .as_mut()
            .ok_or("replace-page-images replacement is not loaded")?;
        let page_id = resolver.page_id(&incremental.previous_document, page.page_number)?;
        let replacement_page_id = loaded
            .resolver
            .page_id(&loaded.document, page.replacement_page_number)?;
        let (outcome, source_bytes, replacement_bytes) = replace_page_images(
            incremental,
            structural,
            page_id,
            loaded,
            replacement_page_id,
            instructions.max_byte_ratio,
        )?;
        replaced |= outcome == ReplacePageOutcome::Replaced;
        reports.push(serde_json::json!({
            "pageNumber": page.page_number, "outcome": outcome,
            "sourceBytes": source_bytes, "replacementBytes": replacement_bytes,
        }));
    }

    if replaced {
        incremental.new_document.version = incremental.get_prev_documents().version.clone();
    }
    Ok(PassReport {
        json: serde_json::json!({
            "format": "evb-pdf-replace-page-images",
            "pages": reports,
        }),
        changed: replaced,
    })
}

/// Encoded bytes of a stream as stored in the file. A structural load keeps
/// only the dictionary of an unread stream, so its declared length stands in.
fn encoded_stream_len(document: &Document, stream: &Stream) -> u64 {
    if !is_unread_base_stream(document, stream) {
        return stream.content.len() as u64;
    }
    stream
        .dict
        .get(b"Length")
        .ok()
        .and_then(|length| document.dereference(length).ok())
        .and_then(|(_, length)| length.as_i64().ok())
        .map_or(0, |length| length.max(0) as u64)
}

/// Sums the encoded bytes of every stream reachable from `roots`, counting a
/// shared stream once. Page and page-tree dictionaries are not followed.
fn reachable_stream_bytes(document: &Document, roots: &[&Object]) -> Result<u64> {
    fn visit(
        document: &Document,
        object: &Object,
        seen: &mut HashSet<ObjectId>,
        total: &mut u64,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_STREAM_GRAPH_DEPTH {
            return Err("replace-page-images resource graph is too deep".into());
        }
        match object {
            Object::Reference(id) => {
                if !seen.insert(*id) {
                    return Ok(());
                }
                if let Ok(target) = document.get_object(*id) {
                    visit(document, target, seen, total, depth + 1)?;
                }
            }
            Object::Array(items) => {
                for item in items {
                    visit(document, item, seen, total, depth + 1)?;
                }
            }
            Object::Dictionary(dictionary) => {
                if matches!(
                    dictionary.get(b"Type").and_then(Object::as_name),
                    Ok(b"Page" | b"Pages")
                ) {
                    return Ok(());
                }
                for (_, value) in dictionary.iter() {
                    visit(document, value, seen, total, depth + 1)?;
                }
            }
            Object::Stream(stream) => {
                *total += encoded_stream_len(document, stream);
                for (key, value) in stream.dict.iter() {
                    if key.as_slice() != b"Length" {
                        visit(document, value, seen, total, depth + 1)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut seen = HashSet::new();
    let mut total = 0;
    for root in roots {
        visit(document, root, &mut seen, &mut total, 0)?;
    }
    Ok(total)
}

fn release_materialized_base_streams(
    incremental: &mut IncrementalDocument,
    stream_ids: &[ObjectId],
) {
    for &id in stream_ids {
        if let Some(Object::Stream(stream)) = incremental.previous_document.objects.get_mut(&id) {
            stream.content.clear();
            stream.content.shrink_to_fit();
            incremental.unavailable_base_streams.insert(id);
        }
    }
}

/// Reads the page's content streams that a structural load left unread,
/// returning the stream IDs newly materialized by this call, or `None` when
/// the `/Contents` tree is unreadable or exceeds the content ceiling.
fn materialize_page_contents(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_id: ObjectId,
) -> Result<Option<Vec<ObjectId>>> {
    let Ok(page) = incremental.previous_document.get_dictionary(page_id) else {
        return Ok(None);
    };
    let Ok(items) = collect_page_contents(&incremental.previous_document, page) else {
        return Ok(None);
    };
    let mut content_ids = Vec::with_capacity(items.len());
    for item in items {
        match item {
            PageContentItem::Indirect(id) => content_ids.push(id),
            PageContentItem::Inline(_) => {}
            PageContentItem::Unresolved(_) => return Ok(None),
        }
    }
    let Some(source) = structural else {
        return Ok(Some(Vec::new()));
    };
    let mut materialized = Vec::new();
    for content_id in content_ids {
        let was_unavailable = incremental.unavailable_base_streams.contains(&content_id);
        match incremental.materialize_base_stream(source, content_id, MAX_REPLACEMENT_CONTENT_BYTES)
        {
            Ok(()) => {
                if was_unavailable {
                    materialized.push(content_id);
                }
            }
            Err(error)
                if error.downcast_ref::<NativeError>().map(|error| error.code)
                    == Some(NativeErrorCode::TooLarge) =>
            {
                release_materialized_base_streams(incremental, &materialized);
                return Ok(None);
            }
            Err(error) => {
                release_materialized_base_streams(incremental, &materialized);
                return Err(error);
            }
        }
    }
    Ok(Some(materialized))
}

/// Whether an image draws over the whole page view with nothing showing
/// through it, which hides anything painted before it.
fn has_mask(image: &Dictionary) -> bool {
    image.has(b"SMask")
        || image.has(b"Mask")
        || image.has(b"SMaskInData")
        || image
            .get(b"ImageMask")
            .and_then(Object::as_bool)
            .unwrap_or(false)
}

fn is_opaque_cover(image: &Dictionary, placement: PdfMatrix, view: PdfRect) -> bool {
    let transparent = has_mask(image);
    let drawn = placement.bounds(PdfRect {
        x1: 0.0,
        y1: 0.0,
        x2: 1.0,
        y2: 1.0,
    });
    let tolerance = (view.width().min(view.height()) * 0.005).max(1.0);
    !transparent
        && drawn.x1 <= view.x1 + tolerance
        && drawn.y1 <= view.y1 + tolerance
        && drawn.x2 >= view.x2 - tolerance
        && drawn.y2 >= view.y2 - tolerance
}

/// An image XObject a page paints directly.
pub(crate) struct PaintedImage {
    /// The image object, when the page names it by reference.
    pub(crate) id: Option<ObjectId>,
    /// Painted under a clip or an extended graphics state, or carrying a
    /// mask, so what it shows depends on more than its own samples.
    pub(crate) obscured: bool,
}

/// The images a page paints, as `classify_page` finds them.
#[derive(Default)]
pub(crate) struct PaintedImages {
    pub(crate) images: Vec<PaintedImage>,
    /// The page also paints an inline image.
    pub(crate) inline_image: bool,
}

/// Whether everything the page shows comes from images. Text and drawings
/// may be hidden by an opaque image drawn over the whole page after them, as
/// searchable-image scans from Acrobat do; text also by rendering mode 3.
/// `drawn` receives the XObjects the page draws: a shared or inherited
/// /XObject dictionary can also name other pages' images.
fn classify_page(
    document: &Document,
    page_id: ObjectId,
    content_items: &[PageContentItem<'_>],
    operations: &[ContentOperation],
    drawn: &mut Vec<Object>,
    painted: &mut PaintedImages,
) -> Result<Option<ReplacePageOutcome>> {
    let page = document.get_dictionary(page_id)?;
    if page.has(b"StructParents") || page.has(b"StructParent") {
        return Ok(Some(ReplacePageOutcome::TaggedContent));
    }
    for item in content_items {
        let stream = match item {
            PageContentItem::Indirect(id) => document.get_object(*id)?.as_stream()?,
            PageContentItem::Inline(stream) => stream,
            PageContentItem::Unresolved(_) => {
                return Ok(Some(ReplacePageOutcome::UnsupportedText));
            }
        };
        if stream.dict.has(b"StructParents") || stream.dict.has(b"StructParent") {
            return Ok(Some(ReplacePageOutcome::TaggedContent));
        }
        if stream.dict.has(b"OC") {
            return Ok(Some(ReplacePageOutcome::OptionalContent));
        }
    }
    let xobjects = page_xobjects(document, page_id)?;
    let view = resolve_page_view(document, page_id)?;
    let mut placement = PdfMatrix::IDENTITY;
    let mut mode = 0;
    // A clip or an extended graphics state (opacity, blending) can let what
    // was painted earlier show through an image placed over the whole page.
    let mut clipped = false;
    let mut styled = false;
    let mut saved = Vec::new();
    let mut draws_image = false;
    let mut shows_text = false;
    let mut shows_drawing = false;
    for operation in operations {
        match operation.operator.as_str() {
            "BDC" | "BMC"
                if operation
                    .operands
                    .first()
                    .and_then(|value| value.as_name().ok())
                    == Some(b"OC") =>
            {
                return Ok(Some(ReplacePageOutcome::OptionalContent));
            }
            // A replacement cannot preserve arbitrary property-list semantics,
            // including direct/named MCID, ActualText and Alt bindings.
            "BDC" => return Ok(Some(ReplacePageOutcome::TaggedContent)),
            "q" => saved.push((placement, mode, clipped, styled)),
            "Q" => {
                (placement, mode, clipped, styled) =
                    saved.pop().unwrap_or((placement, mode, clipped, styled));
            }
            "W" | "W*" => clipped = true,
            "gs" => styled = true,
            "cm" => match PdfMatrix::from_operation(operation) {
                Some(matrix) => placement = placement.concat(matrix),
                None => return Ok(Some(ReplacePageOutcome::UnsupportedText)),
            },
            "Tr" => match operation
                .operands
                .first()
                .and_then(|value| object_to_f64(value).ok())
            {
                Some(value) if value.fract() == 0.0 && (0.0..=7.0).contains(&value) => {
                    mode = value as i64;
                }
                _ => return Ok(Some(ReplacePageOutcome::UnsupportedText)),
            },
            "Tj" | "TJ" | "'" | "\"" => {
                // Clipping text shapes what is painted after it.
                if mode >= 4 {
                    return Ok(Some(ReplacePageOutcome::UnsupportedText));
                }
                shows_text |= mode != 3;
            }
            // Paths and shadings would be flattened into the page image.
            "f" | "F" | "f*" | "S" | "s" | "B" | "B*" | "b" | "b*" | "sh" => {
                shows_drawing = true;
            }
            "BI" => {
                draws_image = true;
                painted.inline_image = true;
            }
            "Do" => {
                let entry = operation
                    .operands
                    .first()
                    .and_then(|name| name.as_name().ok());
                let entry = entry.and_then(|name| xobjects.as_ref()?.get(name).ok());
                let xobject = entry
                    .and_then(|xobject| document.dereference(xobject).ok())
                    .and_then(|(_, xobject)| xobject.as_stream().ok());
                let (Some(entry), Some(xobject)) = (entry, xobject) else {
                    return Ok(Some(ReplacePageOutcome::FormXobject));
                };
                drawn.push(entry.clone());
                // A Form XObject may paint text or vectors this page cannot keep.
                if xobject.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Image") {
                    return Ok(Some(ReplacePageOutcome::FormXobject));
                }
                if xobject.dict.has(b"OC") {
                    return Ok(Some(ReplacePageOutcome::OptionalContent));
                }
                if xobject.dict.has(b"StructParent") || xobject.dict.has(b"StructParents") {
                    return Ok(Some(ReplacePageOutcome::TaggedContent));
                }
                draws_image = true;
                painted.images.push(PaintedImage {
                    id: entry.as_reference().ok(),
                    obscured: clipped || styled || has_mask(&xobject.dict),
                });
                if !clipped && !styled && is_opaque_cover(&xobject.dict, placement, view) {
                    shows_text = false;
                    shows_drawing = false;
                }
            }
            _ => {}
        }
    }
    if shows_text {
        return Ok(Some(ReplacePageOutcome::VisibleText));
    }
    if shows_drawing {
        return Ok(Some(ReplacePageOutcome::VisibleDrawing));
    }
    Ok((!draws_image).then_some(ReplacePageOutcome::NoImages))
}

pub(crate) struct SourcePageClassification {
    pub(crate) outcome: Option<ReplacePageOutcome>,
    source_bytes: u64,
    hidden_text: Option<(Vec<ContentOperation>, Dictionary)>,
    pub(crate) painted: PaintedImages,
}

/// Evaluates every replacement eligibility check that depends only on the
/// source page. Shared by `classify-page-images` and `replace-page-images` so
/// preflight skipping and the authoritative writer check cannot drift.
pub(crate) fn inspect_source_page_for_replacement(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_id: ObjectId,
    compute_source_bytes: bool,
    release_contents: bool,
) -> Result<SourcePageClassification> {
    let Some(materialized) = materialize_page_contents(incremental, structural, page_id)? else {
        return Ok(SourcePageClassification {
            outcome: Some(ReplacePageOutcome::UnsupportedText),
            source_bytes: 0,
            hidden_text: None,
            painted: PaintedImages::default(),
        });
    };
    let result = inspect_materialized_source_page(
        &incremental.previous_document,
        page_id,
        compute_source_bytes,
    );
    if release_contents {
        release_materialized_base_streams(incremental, &materialized);
    }
    result
}

fn inspect_materialized_source_page(
    document: &Document,
    page_id: ObjectId,
    compute_source_bytes: bool,
) -> Result<SourcePageClassification> {
    let page = document.get_dictionary(page_id)?;
    let Ok(content_items) = collect_page_contents(document, page) else {
        return Ok(SourcePageClassification {
            outcome: Some(ReplacePageOutcome::UnsupportedText),
            source_bytes: 0,
            hidden_text: None,
            painted: PaintedImages::default(),
        });
    };
    let Some(content_bytes) =
        decode_page_contents_strict(document, &content_items, MAX_REPLACEMENT_CONTENT_BYTES)
    else {
        return Ok(SourcePageClassification {
            outcome: Some(ReplacePageOutcome::UnsupportedText),
            source_bytes: 0,
            hidden_text: None,
            painted: PaintedImages::default(),
        });
    };
    let Some(content) = parse_content(&content_bytes)?.ok() else {
        return Ok(SourcePageClassification {
            outcome: Some(ReplacePageOutcome::UnsupportedText),
            source_bytes: 0,
            hidden_text: None,
            painted: PaintedImages::default(),
        });
    };
    let mut drawn = Vec::new();
    let mut painted = PaintedImages::default();
    let outcome = classify_page(
        document,
        page_id,
        &content_items,
        &content.operations,
        &mut drawn,
        &mut painted,
    )?;
    let source_bytes = if compute_source_bytes {
        let content_roots: Vec<Object> = content_items
            .iter()
            .filter_map(|item| match item {
                PageContentItem::Indirect(id) => Some(Object::Reference(*id)),
                PageContentItem::Inline(stream) => Some(Object::Stream((*stream).clone())),
                PageContentItem::Unresolved(_) => None,
            })
            .collect();
        reachable_stream_bytes(
            document,
            &[&Object::Array(content_roots), &Object::Array(drawn)],
        )?
    } else {
        0
    };
    if let Some(outcome) = outcome {
        return Ok(SourcePageClassification {
            outcome: Some(outcome),
            source_bytes,
            hidden_text: None,
            painted,
        });
    }

    // The page's hidden text, kept in its own coordinates. Its fonts are the
    // page's own objects (including fonts selected via ExtGState /Font), so
    // the new resources only name them again with explicit `Tf` operators.
    let Ok(extracted) = text_operations_from_content(document, page_id, content, None) else {
        return Ok(SourcePageClassification {
            outcome: Some(ReplacePageOutcome::UnsupportedText),
            source_bytes,
            hidden_text: None,
            painted: PaintedImages::default(),
        });
    };
    let has_text = extracted
        .operations
        .iter()
        .any(|operation| operation.operator == "BT");
    let mut fonts = Dictionary::new();
    if has_text {
        if extracted.unpreservable_font
            || extracted.show_without_font
            || !extracted.missing_fonts.is_empty()
        {
            return Ok(SourcePageClassification {
                outcome: Some(ReplacePageOutcome::UnsupportedText),
                source_bytes,
                hidden_text: None,
                painted: PaintedImages::default(),
            });
        }
        for (name, font) in extracted.fonts {
            if document
                .resolved(&font)
                .ok()
                .and_then(|object| object.as_dict().ok())
                .is_none()
            {
                return Ok(SourcePageClassification {
                    outcome: Some(ReplacePageOutcome::UnsupportedText),
                    source_bytes,
                    hidden_text: None,
                    painted: PaintedImages::default(),
                });
            }
            fonts.set(name, font);
        }
    }

    Ok(SourcePageClassification {
        outcome: None,
        source_bytes,
        hidden_text: has_text.then_some((extracted.operations, fonts)),
        painted,
    })
}

fn replace_page_images(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    page_id: ObjectId,
    replacement: &mut LoadedReplacement<impl Sized>,
    replacement_page_id: ObjectId,
    max_byte_ratio: f64,
) -> Result<(ReplacePageOutcome, u64, u64)> {
    let classification =
        inspect_source_page_for_replacement(incremental, structural, page_id, true, false)?;
    let source_bytes = classification.source_bytes;
    if let Some(outcome) = classification.outcome {
        return Ok((outcome, source_bytes, 0));
    }
    let document = &incremental.previous_document;
    let view = resolve_page_view(document, page_id)?;
    let rotation = resolve_page_rotation(document, page_id)?;
    let replacement_view = resolve_page_view(&replacement.document, replacement_page_id)?;
    let matrix = ocr_layer_matrix(view, rotation, replacement_view, None)?;

    let mut operations = vec![
        ContentOperation::new("q", vec![]),
        placement_cm(matrix)?,
        ContentOperation::new("Do", vec![Object::Name(REPLACEMENT_XOBJECT_NAME.into())]),
        ContentOperation::new("Q", vec![]),
    ];
    let fonts = if let Some((hidden_ops, fonts)) = classification.hidden_text {
        operations.push(ContentOperation::new("q", vec![]));
        operations.extend(hidden_ops);
        operations.push(ContentOperation::new("Q", vec![]));
        fonts
    } else {
        Dictionary::new()
    };
    let mut page_stream = Stream::new(Dictionary::new(), Content { operations }.encode()?);
    page_stream.compress()?;

    let replacement_resources =
        match resolve_inherited_object(&replacement.document, replacement_page_id, b"Resources")? {
            Some(resources) => {
                replacement.document.resolved(resources)?.as_dict()?;
                resources.clone()
            }
            None => Object::Dictionary(Dictionary::new()),
        };
    let replacement_page = replacement.document.get_dictionary(replacement_page_id)?;
    let Ok(replacement_items) = collect_page_contents(&replacement.document, replacement_page)
    else {
        return Ok((ReplacePageOutcome::UnsupportedText, source_bytes, 0));
    };
    let Some(replacement_content) = decode_page_contents_strict(
        &replacement.document,
        &replacement_items,
        MAX_REPLACEMENT_CONTENT_BYTES,
    ) else {
        return Ok((ReplacePageOutcome::UnsupportedText, source_bytes, 0));
    };
    let mut form = Stream::new(Dictionary::new(), replacement_content);
    form.compress()?;
    let replacement_bytes =
        reachable_stream_bytes(&replacement.document, &[&replacement_resources])?
            + form.content.len() as u64
            + page_stream.content.len() as u64;
    if source_bytes == 0 || replacement_bytes as f64 > source_bytes as f64 * max_byte_ratio {
        return Ok((
            ReplacePageOutcome::NotSmaller,
            source_bytes,
            replacement_bytes,
        ));
    }

    let resources = clone_object_graph(
        &replacement.document,
        &mut incremental.new_document,
        &replacement_resources,
        &mut replacement.copied,
        (&[], &|_| Ok(None)),
        &|_, _| Ok(()),
    )?;
    form.dict.set("Type", "XObject");
    form.dict.set("Subtype", "Form");
    form.dict.set(
        "BBox",
        vec![
            replacement_view.x1.into(),
            replacement_view.y1.into(),
            replacement_view.x2.into(),
            replacement_view.y2.into(),
        ],
    );
    form.dict.set("Resources", resources);
    let form_id = incremental.new_document.add_object(form);
    let content_id = incremental.new_document.add_object(page_stream);

    if !incremental.new_document.has_object(page_id) {
        prepare_incremental_overlay_page(incremental, page_id)?;
    }
    let mut page_resources = dictionary! {
        "XObject" => dictionary! { REPLACEMENT_XOBJECT_NAME => form_id },
    };
    if !fonts.is_empty() {
        page_resources.set("Font", fonts);
    }
    let page = incremental.new_document.get_dictionary_mut(page_id)?;
    page.set("Contents", Object::Reference(content_id));
    page.set("Resources", page_resources);
    Ok((
        ReplacePageOutcome::Replaced,
        source_bytes,
        replacement_bytes,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source whose reads fail with `code`.
    struct Refusing(NativeErrorCode);

    impl RawStreamSource for Refusing {
        fn raw_stream(&self, _: ObjectId, _: usize) -> Result<Vec<u8>> {
            Err(domain_error(self.0, "refused"))
        }
    }

    #[test]
    fn a_page_whose_content_exceeds_its_ceiling_is_unsupported_not_fatal() {
        let mut document = Document::with_version("1.7");
        let content = document.add_object(Stream::with_position(dictionary! { "Length" => 10 }, 0));
        let page = document.add_object(dictionary! { "Type" => "Page", "Contents" => content });
        let mut incremental = IncrementalDocument::from_document(document, 0, None);
        incremental.unavailable_base_streams.insert(content);
        let too_large = Refusing(NativeErrorCode::TooLarge);
        assert!(
            materialize_page_contents(&mut incremental, Some(&too_large), page)
                .unwrap()
                .is_none()
        );
        // Any other failure to read still stops the operation.
        let broken = Refusing(NativeErrorCode::Io);
        assert!(materialize_page_contents(&mut incremental, Some(&broken), page).is_err());
    }

    fn gray_jpeg_stream(width: u32, height: u32) -> Stream {
        let mut data = Vec::new();
        jpeg_encoder::Encoder::new(&mut data, 80)
            .encode(
                &vec![128u8; (width * height) as usize],
                width as u16,
                height as u16,
                jpeg_encoder::ColorType::Luma,
            )
            .unwrap();
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(width),
                "Height" => i64::from(height),
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
                "ColorSpace" => "DeviceGray",
            },
            data,
        );
        stream.allows_compression = false;
        stream
    }

    /// One page of `media` points per side with `user_unit`, painting each
    /// image of `images` by `content`.
    fn page_pdf(
        media: (f64, f64),
        user_unit: Option<f64>,
        images: Vec<Stream>,
        content: &str,
    ) -> Vec<u8> {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let mut xobjects = Dictionary::new();
        for (index, image) in images.into_iter().enumerate() {
            let id = document.add_object(image);
            xobjects.set(format!("Im{index}"), id);
        }
        let contents =
            document.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), media.0.into(), media.1.into()],
            "Resources" => dictionary! { "XObject" => xobjects },
            "Contents" => contents,
        };
        if let Some(unit) = user_unit {
            page.set("UserUnit", unit);
        }
        let page = document.add_object(page);
        document.set_object(
            pages,
            dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)] },
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    fn classify(bytes: &[u8]) -> serde_json::Value {
        let report = classify_page_images_from_source(bytes, bytes.len() as u64, &[]).unwrap();
        serde_json::from_slice(&report).unwrap()
    }

    #[test]
    fn source_dpi_uses_the_painted_ctm_user_unit_and_the_sparser_axis() {
        // 100 by 400 pixels over 72 by 144 points: 100 DPI across, 200 up.
        let content = "q 72 0 0 144 0 0 cm /Im0 Do Q";
        let plain = classify(&page_pdf(
            (72.0, 144.0),
            None,
            vec![gray_jpeg_stream(100, 400)],
            content,
        ));
        assert_eq!(plain["pages"][0]["outcome"], "eligible");
        assert_eq!(plain["pages"][0]["sourceDpi"], 100.0);
        assert_eq!(plain["pages"][0]["directRecompressEligible"], true);
        // UserUnit 2 doubles the physical size and halves the resolution.
        let scaled = classify(&page_pdf(
            (72.0, 144.0),
            Some(2.0),
            vec![gray_jpeg_stream(100, 400)],
            content,
        ));
        assert_eq!(scaled["pages"][0]["sourceDpi"], 50.0);
        // A rotated placement swaps which page axis each image axis spans.
        let rotated = classify(&page_pdf(
            (144.0, 72.0),
            None,
            vec![gray_jpeg_stream(100, 400)],
            "q 0 72 -144 0 144 0 cm /Im0 Do Q",
        ));
        assert_eq!(rotated["pages"][0]["sourceDpi"], 100.0);
        // The existing wire fields are unchanged.
        assert_eq!(plain["format"], "evb-pdf-classify-page-images");
        assert_eq!(plain["pageCount"], 1);
        assert_eq!(plain["pages"][0]["pageNumber"], 1);
    }

    #[test]
    fn direct_recompression_needs_one_unclipped_unmasked_admitted_image() {
        let full = "q 72 0 0 72 0 0 cm /Im0 Do Q";
        let clipped = classify(&page_pdf(
            (72.0, 72.0),
            None,
            vec![gray_jpeg_stream(50, 50)],
            &format!("q 0 0 72 72 re W n {full} Q"),
        ));
        assert_eq!(clipped["pages"][0]["outcome"], "eligible");
        assert_eq!(clipped["pages"][0]["directRecompressEligible"], false);

        let mut masked_image = gray_jpeg_stream(50, 50);
        masked_image.dict.set("SMask", Object::Reference((999, 0)));
        let masked = classify(&page_pdf((72.0, 72.0), None, vec![masked_image], full));
        assert_eq!(masked["pages"][0]["outcome"], "eligible");
        assert_eq!(masked["pages"][0]["directRecompressEligible"], false);

        let two = classify(&page_pdf(
            (72.0, 72.0),
            None,
            vec![gray_jpeg_stream(50, 50), gray_jpeg_stream(30, 60)],
            "q 72 0 0 36 0 0 cm /Im0 Do Q q 72 0 0 36 0 36 cm /Im1 Do Q",
        ));
        assert_eq!(two["pages"][0]["outcome"], "eligible");
        assert_eq!(two["pages"][0]["directRecompressEligible"], false);
        // The page's resolution is its lowest: 30 pixels over one inch.
        assert_eq!(two["pages"][0]["sourceDpi"], 30.0);

        // A CMYK JPEG is not one recompress-images admits.
        let mut cmyk = gray_jpeg_stream(50, 50);
        cmyk.dict
            .set("ColorSpace", Object::Name(b"DeviceCMYK".to_vec()));
        let cmyk = classify(&page_pdf((72.0, 72.0), None, vec![cmyk], full));
        assert_eq!(cmyk["pages"][0]["directRecompressEligible"], false);

        // A page that is not eligible reports neither fact.
        let drawing = classify(&page_pdf((72.0, 72.0), None, vec![], "0 0 10 10 re f"));
        assert_eq!(drawing["pages"][0]["outcome"], "visible-drawing");
        assert!(drawing["pages"][0]["sourceDpi"].is_null());
        assert_eq!(drawing["pages"][0]["directRecompressEligible"], false);
        let text = classify(&page_pdf((72.0, 72.0), None, vec![], "q Q"));
        assert_eq!(text["pages"][0]["outcome"], "no-images");
        assert!(text["pages"][0]["sourceDpi"].is_null());
        assert_eq!(text["pages"][0]["directRecompressEligible"], false);
    }
}
