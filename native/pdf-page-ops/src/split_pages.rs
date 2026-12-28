use super::*;
use lopdf::dictionary;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SplitInTwoDirection {
    LeftRight,
    TopBottom,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SplitPagesInTwoPayload {
    #[serde(deserialize_with = "deserialize_collection")]
    pub(crate) pages: Vec<u32>,
    #[serde(default, deserialize_with = "deserialize_collection")]
    pub(crate) kept_pages: Vec<u32>,
    pub(crate) direction: SplitInTwoDirection,
    #[serde(default)]
    pub(crate) right_first: bool,
    pub(crate) cut_percent: f64,
}

pub(crate) fn plan_split_pages_in_two(
    document: &impl PdfObjectSource,
    pages: &BTreeMap<u32, ObjectId>,
    payload: &SplitPagesInTwoPayload,
) -> Result<SplitPagesFile> {
    let invalid = |message| domain_error(NativeErrorCode::InvalidRequest, message);
    if payload.pages.is_empty() || !(10.0..=90.0).contains(&payload.cut_percent) {
        return Err(invalid("split in two requires selected pages and a cut from 10 to 90 percent"));
    }
    let selected: HashSet<_> = payload.pages.iter().copied().collect();
    let kept: HashSet<_> = payload.kept_pages.iter().copied().collect();
    if selected.union(&kept).any(|index| {
        index.checked_add(1).is_none_or(|number| !pages.contains_key(&number))
    }) {
        return Err(invalid("split in two names a page outside the document"));
    }
    let count = pages.len().saturating_add(selected.difference(&kept).count());
    if count > MAX_COLLECTION_ITEMS {
        return Err(domain_error(NativeErrorCode::TooLarge, "split in two exceeds the output page ceiling"));
    }
    let mut instructions = Vec::with_capacity(pages.len());
    for (&number, &page_id) in pages {
        let index = number - 1;
        let view = resolve_page_view(document, page_id)?;
        let whole_page = !selected.contains(&index) || kept.contains(&index);
        let rectangles = if whole_page {
            vec![view]
        } else {
            let rotation = resolve_page_rotation(document, page_id)?;
            // Which source axis the shown cut crosses, and whether the first
            // shown half occupies its high end. /UserUnit scales both axes
            // equally and therefore cancels in a percentage cut.
            let (x_axis, first_high) = match (payload.direction, rotation) {
                (SplitInTwoDirection::LeftRight, 0) | (SplitInTwoDirection::TopBottom, 90) => (true, false),
                (SplitInTwoDirection::LeftRight, 180) | (SplitInTwoDirection::TopBottom, 270) => (true, true),
                (SplitInTwoDirection::LeftRight, 90) | (SplitInTwoDirection::TopBottom, 180) => (false, false),
                (SplitInTwoDirection::LeftRight, 270) | (SplitInTwoDirection::TopBottom, 0) => (false, true),
                _ => return Err(invalid("split in two requires a quarter-turn page rotation")),
            };
            let fraction = payload.cut_percent / 100.0;
            let fraction = if first_high { 1.0 - fraction } else { fraction };
            let mut low = view;
            let mut high = view;
            if x_axis {
                let cut = view.x1 + view.width() * fraction;
                low.x2 = cut;
                high.x1 = cut;
            } else {
                let cut = view.y1 + view.height() * fraction;
                low.y2 = cut;
                high.y1 = cut;
            }
            let right_first = matches!(payload.direction, SplitInTwoDirection::LeftRight) && payload.right_first;
            if first_high ^ right_first { vec![high, low] } else { vec![low, high] }
        };
        let mut outputs = Vec::with_capacity(rectangles.len());
        for rectangle in rectangles {
            let crop_rect = SplitCropRect { x: rectangle.x1, y: rectangle.y1, width: rectangle.width(), height: rectangle.height() };
            validate_crop_rect(crop_rect)?;
            outputs.push(SplitPageOutput { crop_rect, content_transform: None, source_clip_rect: (!whole_page).then_some(crop_rect) });
        }
        instructions.push(SplitPageInstruction { source_page_index: index as usize, rotation_quarter_turns: 0, whole_page, kept_region: None, outputs });
    }
    Ok(SplitPagesFile { page_operation: true, from_scan_inspection: false, pages: instructions, provenance_stamp_hex: None, catalog: SplitCatalog::Source })
}

#[cfg(test)]
mod split_in_two_plan_tests {
    use super::*;

    #[test]
    fn cuts_follow_the_shown_axes_and_preserve_source_page_order() {
        let mut doc = Document::with_version("1.7");
        let root = doc.new_object_id();
        let page_ids: Vec<_> = [0, 90, 180, 270, 0, 0]
            .into_iter()
            .map(|rotation| {
                doc.add_object(dictionary! {
                    "Type" => "Page", "Parent" => root,
                    "MediaBox" => vec![(-80).into(), (-40).into(), 200.into(), 100.into()],
                    "CropBox" => vec![(-40).into(), (-20).into(), 160.into(), 60.into()],
                    "TrimBox" => vec![(-35).into(), (-15).into(), 155.into(), 55.into()],
                    "Rotate" => rotation, "UserUnit" => 2,
                    "Resources" => dictionary! {},
                })
            })
            .collect();
        doc.set_object(root, dictionary! {
            "Type" => "Pages", "Count" => 6,
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
        });
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
        doc.trailer.set("Root", catalog);
        let pages = doc.get_pages();
        let rect = |r: SplitCropRect| [r.x, r.y, r.x + r.width, r.y + r.height];
        for (direction, expected) in [
            ("leftRight", [
                [-40., -20., 10., 60.], [-40., -20., 160., 0.],
                [110., -20., 160., 60.], [-40., 40., 160., 60.],
            ]),
            ("topBottom", [
                [-40., 40., 160., 60.], [-40., -20., 10., 60.],
                [-40., -20., 160., 0.], [110., -20., 160., 60.],
            ]),
        ] {
            let payload = |right_first| serde_json::from_value::<SplitPagesInTwoPayload>(serde_json::json!({
                "pages":[0,1,2,3,4],"keptPages":[4],"direction":direction,
                "rightFirst": right_first,"cutPercent":25
            })).unwrap();
            let plan = plan_split_pages_in_two(&doc, &pages, &payload(false)).unwrap();
            let reversed = plan_split_pages_in_two(&doc, &pages, &payload(true)).unwrap();
            assert!(plan.page_operation);
            assert_eq!(plan.pages.len(), 6);
            for (i, page) in plan.pages.iter().enumerate() {
                assert_eq!(page.source_page_index, i);
                assert_eq!(page.rotation_quarter_turns, 0);
                assert_eq!(resolve_page_user_unit(&doc, page_ids[i]).unwrap(), 2.0);
                if i >= 4 {
                    assert!(page.whole_page);
                    assert_eq!(page.outputs.len(), 1);
                    assert!(page.outputs[0].source_clip_rect.is_none());
                    assert_eq!(rect(page.outputs[0].crop_rect), [-40., -20., 160., 60.]);
                    continue;
                }
                assert!(!page.whole_page);
                assert_eq!(page.outputs.len(), 2);
                assert_eq!(rect(page.outputs[0].crop_rect), expected[i]);
                for (j, output) in page.outputs.iter().enumerate() {
                    assert_eq!(rect(output.source_clip_rect.unwrap()), rect(output.crop_rect));
                    assert!(output.content_transform.is_none());
                    let other = if direction == "leftRight" { 1 - j } else { j };
                    assert_eq!(rect(reversed.pages[i].outputs[other].crop_rect), rect(output.crop_rect));
                }
                let a = rect(page.outputs[0].crop_rect);
                let b = rect(page.outputs[1].crop_rect);
                assert_eq!([a[0].min(b[0]),a[1].min(b[1]),a[2].max(b[2]),a[3].max(b[3])], [-40.,-20.,160.,60.]);
                assert_eq!((a[2]-a[0])*(a[3]-a[1]) + (b[2]-b[0])*(b[3]-b[1]), 200. * 80.);
            }
        }
        for bad in [
            serde_json::json!({"pages":[0],"direction":"leftRight","cutPercent":9}),
            serde_json::json!({"pages":[0],"direction":"leftRight","cutPercent":91}),
            serde_json::json!({"pages":[6],"direction":"leftRight","cutPercent":50}),
            serde_json::json!({"pages":[0],"keptPages":[6],"direction":"leftRight","cutPercent":50}),
        ] {
            let payload = serde_json::from_value::<SplitPagesInTwoPayload>(bad).unwrap();
            assert!(plan_split_pages_in_two(&doc, &pages, &payload).is_err());
        }
    }
}

pub(crate) fn parse_split_pages(bytes: &[u8]) -> Result<SplitPagesFile> {
    let instructions: SplitPagesFile = parse_json_sidecar_bytes(bytes, "split-pages instructions")?;
    if instructions.pages.is_empty() {
        return Err("split-pages requires at least one source-page instruction".into());
    }
    if let Some(stamp) = instructions.provenance_stamp_hex.as_deref() {
        validate_provenance_stamp_hex(stamp)?;
    }
    let output_count = instructions
        .pages
        .iter()
        .try_fold(0usize, |total, page| total.checked_add(page.outputs.len()));
    if output_count.is_none_or(|count| count > MAX_COLLECTION_ITEMS) {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!("split-pages outputs exceed the {MAX_COLLECTION_ITEMS}-item admission ceiling"),
        ));
    }
    Ok(instructions)
}

pub(crate) fn validate_provenance_stamp_hex(stamp: &str) -> Result<()> {
    if stamp.is_empty()
        || !stamp.len().is_multiple_of(2)
        || stamp
            .bytes()
            .any(|byte| !matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("provenanceStampHex must be a non-empty lowercase hexadecimal string".into());
    }
    Ok(())
}

/// The largest magnitude an instruction coordinate, scale, translation or
/// raster size may have. Page geometry stays far below it, and products of a
/// few such values stay within the f32 range of the PDF reals the writers
/// emit, so untrusted instructions fail validation instead of the writer.
const MAX_INSTRUCTION_MAGNITUDE: f64 = 1.0e9;

pub(crate) fn is_instruction_number(value: f64) -> bool {
    value.is_finite() && value.abs() <= MAX_INSTRUCTION_MAGNITUDE
}

pub(crate) fn validate_split_rect(rect: SplitCropRect, field: &str) -> Result<PdfRect> {
    if ![rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(is_instruction_number)
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return Err(format!(
            "split-pages {field} must contain finite, in-range positive dimensions"
        )
        .into());
    }
    Ok(PdfRect {
        x1: rect.x,
        y1: rect.y,
        x2: rect.x + rect.width,
        y2: rect.y + rect.height,
    })
}

pub(crate) fn validate_crop_rect(rect: SplitCropRect) -> Result<PdfRect> {
    validate_split_rect(rect, "cropRect")
}

pub(crate) fn materialized_page_dictionary(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Result<Dictionary> {
    let mut page = document.dictionary(page_id)?.clone();
    materialize_inherited_page_properties(document, page_id, &mut page, None)?;
    page.remove(b"Parent");
    page.set("Type", "Page");
    Ok(page)
}

pub(crate) fn validate_content_transform(
    transform: SplitContentTransform,
) -> Result<SplitContentTransform> {
    if ![
        transform.scale,
        transform.translate_x,
        transform.translate_y,
    ]
    .into_iter()
    .all(is_instruction_number)
        || transform.scale <= 0.0
    {
        return Err(
            "split-pages contentTransform must be a finite, in-range positive scale and translation"
                .into(),
        );
    }
    Ok(transform)
}

/// The annotation entries that are page coordinates: every one of them is a
/// flat list of (x, y) pairs in the same user space as the content.
///
/// `Rect`, appearance placement, and point arrays share the same transform.
/// Moving only the rectangle leaves a rotated appearance or an ink stroke
/// in its old orientation.
/// Whether an array of this length is the shape PDF defines for its key.
type AnnotationArrayShape = fn(usize) -> bool;

const ANNOTATION_POINT_KEYS: [(&[u8], AnnotationArrayShape); 4] = [
    (b"QuadPoints", |len| len % 8 == 0),
    // Line endpoints, and the leader line of a callout: four numbers, or six
    // when the callout bends once.
    (b"L", |len| len == 4),
    (b"CL", |len| len == 4 || len == 6),
    (b"Vertices", |len| len % 2 == 0),
];

/// One coordinate array, scaled and translated as (x, y) pairs. An array whose
/// shape is not the one PDF defines for its key — an odd length, a non-numeric
/// entry — is refused rather than half-transformed: the annotation is left
/// exactly as it was instead of being corrupted into a shape no reader accepts.
fn transformed_point_array(
    document: &impl PdfObjectSource,
    values: &[Object],
    matrix: [f64; 6],
    shape_is_valid: impl Fn(usize) -> bool,
) -> Option<Vec<Object>> {
    if values.is_empty() || !values.len().is_multiple_of(2) || !shape_is_valid(values.len()) {
        return None;
    }
    values
        .chunks_exact(2)
        .flat_map(|pair| {
            let point = (|| {
                let x = object_to_f64(document.resolved(&pair[0]).ok()?).ok()?;
                let y = object_to_f64(document.resolved(&pair[1]).ok()?).ok()?;
                let tx = matrix[0] * x + matrix[2] * y + matrix[4];
                let ty = matrix[1] * x + matrix[3] * y + matrix[5];
                (tx.is_finite() && ty.is_finite()).then_some([number_object(tx), number_object(ty)])
            })();
            match point {
                Some(point) => point.map(Some),
                None => [None, None],
            }
        })
        .collect()
}

/// `InkList` is a list of strokes, each its own flat list of points, so it is
/// transformed one stroke at a time. A stroke this tool cannot read leaves the
/// whole list alone: a half-moved drawing is worse than one that did not move.
fn transformed_ink_list(
    document: &impl PdfObjectSource,
    strokes: &[Object],
    matrix: [f64; 6],
) -> Option<Vec<Object>> {
    if strokes.is_empty() {
        return None;
    }
    strokes
        .iter()
        .map(|stroke| {
            let stroke = document.resolved(stroke).ok()?;
            let points =
                transformed_point_array(document, stroke.as_array().ok()?, matrix, |_| true)?;
            Some(Object::Array(points))
        })
        .collect()
}

/// One coordinate entry of an annotation, read through however many references
/// the writer put between the annotation and its numbers. qpdf and the app both
/// write indirect arrays, and reading only the direct form leaves those
/// coordinates where the untransformed content used to be.
pub(crate) fn annotation_array(
    document: &impl PdfObjectSource,
    annotation: &Dictionary,
    key: &[u8],
) -> Option<Vec<Object>> {
    let resolved = document.resolved(annotation.get(key).ok()?).ok()?;
    resolved.as_array().ok().cloned()
}

/// Share the page-ops coordinate writer with raster cleanup's affine overlay.
/// Rectangles are bounds of all four transformed corners; markup retains its
/// point order, including rotations and shear.
pub(crate) fn transform_annotation_geometry(
    document: &mut Document,
    annotation: &mut Dictionary,
    matrix: [f64; 6],
    base: Option<&Document>,
    page_rotation: i64,
) -> Result<()> {
    transform_annotation_geometry_inner(document, annotation, matrix, base, page_rotation, false)
}

/// Same as `transform_annotation_geometry`, but keeps untransformable `/AP`
/// entries (such as invisible signature widgets with empty/missing BBox or
/// `/AP << /N null >>`) untouched instead of failing the whole job.
pub(crate) fn transform_annotation_geometry_preserving_invalid_appearances(
    document: &mut Document,
    annotation: &mut Dictionary,
    matrix: [f64; 6],
    base: Option<&Document>,
    page_rotation: i64,
) -> Result<()> {
    transform_annotation_geometry_inner(document, annotation, matrix, base, page_rotation, true)
}

fn transform_annotation_geometry_inner(
    document: &mut Document,
    annotation: &mut Dictionary,
    matrix: [f64; 6],
    base: Option<&Document>,
    page_rotation: i64,
    preserve_invalid_ap: bool,
) -> Result<()> {
    let source = AppendedRevision::from_documents(base.unwrap_or(document), document);
    let old_rect = read_annotation_rect(&source, annotation).ok();
    let matrix = if let Some(rect) = old_rect {
        let matrix = crate::text_box_font::transform_editor_geometry(
            &source,
            annotation,
            rect,
            matrix,
            page_rotation,
        )?;
        annotation.set(
            "Rect",
            rect_object(PdfMatrix::from_values(matrix).bounds(rect)),
        );
        matrix
    } else {
        matrix
    };
    for (key, shape_is_valid) in ANNOTATION_POINT_KEYS {
        if let Some(values) = annotation_array(&source, annotation, key) {
            if let Some(points) = transformed_point_array(&source, &values, matrix, shape_is_valid)
            {
                annotation.set(key.to_vec(), Object::Array(points));
            }
        }
    }
    if let Some(strokes) = annotation_array(&source, annotation, b"InkList") {
        if let Some(ink) = transformed_ink_list(&source, &strokes, matrix) {
            annotation.set("InkList", ink);
        }
    }
    if let (Some(rect), Ok(appearance)) = (old_rect, annotation.get(b"AP")) {
        let appearance = appearance.clone();
        annotation.set(
            "AP",
            transform_appearance(
                document,
                base,
                &appearance,
                rect,
                PdfMatrix::from_values(matrix),
                0,
                preserve_invalid_ap,
            )?,
        );
    }
    Ok(())
}

/// The page's annotation list, whether the page holds the array itself or
/// points at one. qpdf writes the indirect form, and reading only the direct
/// one leaves every coordinate array on such a page unscaled — the annotations
/// stay where the untransformed content used to be.
pub(crate) fn page_annotation_array<'a>(
    document: &'a impl PdfObjectSource,
    page: &'a Dictionary,
) -> Result<&'a [Object]> {
    Ok(
        read_page_annots_with(page, |id| document.object(id), false)?
            .map_or(&[][..], |(_, items)| items),
    )
}

/// Shared optional `/Annots` reader for print materialization, flattening, and
/// Auto font discovery. Missing key, explicit/resolved `null`, and missing
/// indirect objects (`ObjectNotFound`) return `Ok(None)`; wrong types, cycles,
/// depth limits, and real read/I/O errors propagate.
pub(crate) fn read_optional_page_annots<'a>(
    document: &'a Document,
    page: &'a Dictionary,
) -> Result<Option<(Option<ObjectId>, &'a [Object])>> {
    read_optional_page_annots_with(page, |id| document.get_object(id).map_err(Into::into))
}

pub(crate) fn read_optional_page_annots_with<'a, F>(
    page: &'a Dictionary,
    resolve_object: F,
) -> Result<Option<(Option<ObjectId>, &'a [Object])>>
where
    F: FnMut(ObjectId) -> Result<&'a Object>,
{
    read_page_annots_with(page, resolve_object, true)
}

fn read_page_annots_with<'a, F>(
    page: &'a Dictionary,
    mut resolve_object: F,
    allow_missing_object: bool,
) -> Result<Option<(Option<ObjectId>, &'a [Object])>>
where
    F: FnMut(ObjectId) -> Result<&'a Object>,
{
    let Ok(mut current) = page.get(b"Annots") else {
        return Ok(None);
    };
    let mut array_id = None;
    let mut seen = HashSet::new();
    for _ in 0..=PDF_REFERENCE_LIMIT {
        match current {
            Object::Null => return Ok(None),
            Object::Array(items) => return Ok(Some((array_id, items.as_slice()))),
            Object::Reference(id) => {
                if !seen.insert(*id) {
                    return Err("PDF page /Annots reference contains a cycle".into());
                }
                match resolve_object(*id) {
                    Ok(next) => {
                        array_id = Some(*id);
                        current = next;
                    }
                    Err(error)
                        if allow_missing_object
                            && matches!(
                                error.downcast_ref::<lopdf::Error>(),
                                Some(lopdf::Error::ObjectNotFound(_))
                            ) =>
                    {
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
            }
            _ => return Err("PDF page /Annots must be an array or null".into()),
        }
    }
    Err("PDF page /Annots reference chain exceeded the dereference limit".into())
}

/// The browser's `splitPages`: the rewrite `write_split_pages_path` writes for
/// a document below the byte budget. The CLI announces dropped structure tags
/// on stdout; the browser reads the same fact from the report.
#[cfg(test)]
pub(crate) fn split_pages_bytes(data: &[u8], instructions: &[u8]) -> Result<ReportedBytes> {
    let instructions = parse_split_pages(instructions)?;
    if data.len() > MAX_ENCODED_PDF_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "PDF input exceeds the admission ceiling",
        ));
    }
    let source = SourcePdf::open_plaintext(data, u64::try_from(data.len())?)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let ((page_count, accessibility_tags_removed), data) = write_bounded_pdf_bytes(|writer| {
        let (pages, tags_removed, writer) =
            crate::split_output::write_split_pages_full(source, &instructions, writer)?;
        Ok(((pages, tags_removed), writer))
    })?;
    Ok(ReportedBytes {
        page_count,
        data,
        report: scan_cleanup_page_ops_report(accessibility_tags_removed, &[], None)?,
    })
}

/// Large inputs normally append a revision. A published form subset needs a
/// full rewrite so that omitted answers cannot survive in the original bytes.
pub(crate) fn split_pages_to_sink<S: ByteSource, W: Write>(
    source: S,
    len: u64,
    instructions: &SplitPagesFile,
    sink: &mut W,
    append: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, Vec<u8>)> {
    let pdf = open_split_source(source, len)?;
    let (pages, report, incremental) =
        split_opened_pages(pdf, len, instructions, sink, &mut |_,_| Ok(()), append)?;
    let report = if incremental {
        serde_json::to_vec(&serde_json::json!({ "incrementalRevision": true }))?
    } else {
        scan_cleanup_page_ops_report(report.accessibility_tags_removed, &[], None)?
    };
    Ok((pages, report))
}

fn open_split_source<S: ByteSource>(source: S, len: u64) -> Result<SourcePdf<S>> {
    if len > MAX_ENCODED_PDF_BYTES as u64 {
        SourcePdf::open_append_base(source, len)
    } else {
        SourcePdf::open_plaintext(source, len)
    }
    .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))
}

pub(crate) fn split_pages_in_two_to_sink<S: ByteSource, W: Write>(
    source: S,
    len: u64,
    tail: &[u8],
    sink: &mut W,
    mut progress: impl FnMut(u32,u32) -> Result<()>,
    append: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, Vec<u8>)> {
    let payload: SplitPagesInTwoPayload = parse_json_sidecar_bytes(tail, "split-pages-in-two instructions")?;
    let pdf = open_split_source(source, len)?;
    let tree = PageTreeResolver::validated(&pdf.document)?;
    let all = tree.validated_pages().ok_or("Missing page tree")?;
    let pages = all.iter().enumerate().map(|(i,&id)| Ok((u32::try_from(i+1)?,id)))
        .collect::<Result<BTreeMap<_,_>>>()?;
    let view = DocumentWithSpellings::new(&pdf.document, Some(pdf.reals()));
    let plan = plan_split_pages_in_two(&view, &pages, &payload)?;
    let mut result_pages = Vec::new();
    for page in &plan.pages {
        let halves: &[&str] = if page.whole_page {
            &["whole"]
        } else {
            match payload.direction {
                SplitInTwoDirection::LeftRight if payload.right_first => &["right","left"],
                SplitInTwoDirection::LeftRight => &["left","right"],
                SplitInTwoDirection::TopBottom => &["top","bottom"],
            }
        };
        for half in halves {
            result_pages.push(serde_json::json!({"sourcePageIndex":page.source_page_index,"half":half}));
        }
    }
    let (pages, report, incremental) = split_opened_pages(pdf, len, &plan, sink, &mut progress, append)?;
    Ok((pages, serde_json::to_vec(&serde_json::json!({
        "resultPages":result_pages,
        "accessibilityTagsRemoved":report.accessibility_tags_removed,
        "signaturesDetached":report.signatures_detached,
        "xfaDropped":report.xfa_dropped,
        "droppedLinks":report.dropped_links,
        "incrementalRevision":incremental
    }))?))
}

fn split_opened_pages<S: ByteSource, W: Write>(
    mut pdf: SourcePdf<S>,
    len: u64,
    instructions: &SplitPagesFile,
    sink: &mut W,
    progress: &mut dyn FnMut(u32,u32) -> Result<()>,
    append: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, crate::split_output::SplitGraphReport, bool)> {
    let parse_err = |error| classify_pdf_load_error(error, "Failed to parse PDF structure");
    let rewrite = |pdf, progress: &mut dyn FnMut(u32,u32) -> Result<()>| {
        let (pages, report, sink) =
            crate::split_output::write_split_pages_full_report(pdf, instructions, sink, progress)?;
        sink.flush().map_err(io_domain_error)?;
        Ok((pages, report, false))
    };
    if len <= MAX_ENCODED_PDF_BYTES as u64 {
        return rewrite(pdf, progress);
    }
    // Keep the source spellings available if clipping forces a full rewrite.
    crate::pdf_source::validate_append_tree(&pdf.document).map_err(parse_err)?;
    let mut incremental = pdf.take_append_base_unchecked().map_err(parse_err)?;
    let Some(report) = split_pages_incremental_report(
        &mut incremental,
        Some(&pdf as StructuralSource),
        instructions,
        progress,
    )? else {
        pdf.document = incremental.previous_document;
        drop(incremental.new_document);
        return rewrite(pdf, progress);
    };
    let revision = build_incremental_revision(&mut incremental)?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);
    validate_incremental_append_bytes(
        &revision,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;
    let total = u32::try_from(instructions.pages.len())?;
    if instructions.page_operation { progress(total,total)?; }
    validate_incremental_append_bytes(
        &append(&revision)?,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;
    if instructions.page_operation { progress(total,total)?; }
    let output_page_count: usize = instructions.pages.iter().map(|page| page.outputs.len()).sum();
    Ok((u32::try_from(output_page_count)?, report, true))
}

/// What `split-pages` and `overlay-text` report: whether the tag tree was
/// dropped, and the one-based source pages whose text some output page left off.
pub(crate) fn scan_cleanup_page_ops_report(
    accessibility_tags_removed: bool,
    text_omitted_source_pages: &[usize],
    omitted: Option<Vec<String>>,
) -> Result<Vec<u8>> {
    let mut report = serde_json::Map::new();
    if let Some(names) = omitted {
        report.insert("omittedAttachments".into(), names.into());
    }
    if accessibility_tags_removed {
        report.insert("accessibilityTagsRemoved".into(), true.into());
    }
    if !text_omitted_source_pages.is_empty() {
        report.insert(
            "textOmittedSourcePages".into(),
            text_omitted_source_pages.into(),
        );
    }
    Ok(serde_json::to_vec(&report)?)
}

/// False means the prepared revision would retain an omitted answer in its base.
#[cfg(test)]
pub(crate) fn split_pages_incremental(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    instructions: &SplitPagesFile,
) -> Result<bool> {
    Ok(split_pages_incremental_report(incremental, structural, instructions, &mut |_,_| Ok(()))?.is_some())
}
pub(crate) fn split_pages_incremental_report(
    incremental: &mut IncrementalDocument,
    structural: Option<StructuralSource<'_>>,
    instructions: &SplitPagesFile,
    progress: &mut dyn FnMut(u32,u32) -> Result<()>,
) -> Result<Option<crate::split_output::SplitGraphReport>> {
    incremental.preserve_trailer_id = matches!(instructions.catalog, SplitCatalog::Assembly);
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    let (origins, fields, report) = crate::split_output::build_split_output(
        &incremental.previous_document,
        Some(&incremental.base_reals),
        &mut incremental.new_document,
        &mut incremental.pending_reals,
        instructions,
        structural,
        Some(&incremental.unavailable_base_streams),
        progress,
    )?;
    if instructions.page_operation && report.signatures_detached {
        // The conformance reader also visits orphan xref entries. Retire the
        // old active signature dictionaries and values in this latest revision.
        let source = &incremental.previous_document;
        for (&id, object) in &source.objects {
            let dict = match object { Object::Dictionary(dict) => dict, Object::Stream(stream) => &stream.dict, _ => continue };
            if crate::page_structure_edit::has_signature_value(source, dict) {
                let mut field = incremental.new_document.get_dictionary(id).cloned().unwrap_or_else(|_| dict.clone());
                field.remove(b"V");
                incremental.new_document.set_object(id, field);
            } else if crate::conformance::dictionary_is_signature(source, dict) {
                incremental.new_document.set_object(id, Object::Null);
            }
        }
    }
    if matches!(instructions.catalog, SplitCatalog::Source) {
        if fields.dropped > 0 {
            return Ok(None);
        }
        let source = &incremental.previous_document;
        if crate::conformance::catalog_xfa_form(source).is_some()
            && origins.values().collect::<HashSet<_>>().len() < source.get_pages().len()
        {
            fields.original_answers(source)?;
        }
    }
    Ok(Some(report))
}

pub(crate) use crate::types::PdfMatrix;

/// Copy appearance containers per annotation so a shared form cannot be moved
/// twice. Stream resources retain their existing identity in the same revision.
fn transform_appearance(
    target: &mut Document,
    base: Option<&Document>,
    object: &Object,
    rect: PdfRect,
    matrix: PdfMatrix,
    depth: usize,
    preserve_invalid: bool,
) -> Result<Object> {
    if depth > 3 {
        if preserve_invalid {
            return Ok(object.clone());
        }
        return Err("Annotation appearance is nested beyond its supported shape".into());
    }
    let source = AppendedRevision::from_documents(base.unwrap_or(target), target);
    let base_stream_id = base.and_then(|base_doc| {
        crate::internal_destinations::deref_local_with_id(base_doc, object)
            .and_then(|(id, obj)| matches!(obj, Object::Stream(_)).then_some(id).flatten())
    });
    let resolved = match source.resolved(object) {
        Ok(value) => value.clone(),
        Err(_) if preserve_invalid => return Ok(object.clone()),
        Err(error) => return Err(error),
    };
    match resolved {
        Object::Stream(mut stream) => {
            if preserve_invalid && (rect.width() <= 0.0 || rect.height() <= 0.0) {
                return Ok(object.clone());
            }
            let bbox = match (|| -> Result<PdfRect> {
                parse_rect(source.resolved(stream.dict.get(b"BBox")?)?)
            })() {
                Ok(rect) => rect,
                Err(_) if preserve_invalid => return Ok(object.clone()),
                Err(error) => return Err(error),
            };
            let appearance_matrix = match stream.dict.get(b"Matrix") {
                Ok(value) => match (|| -> Result<PdfMatrix> {
                    Ok(PdfMatrix::from_values(
                        source
                            .resolved(value)?
                            .as_array()?
                            .iter()
                            .map(object_to_f64)
                            .collect::<Result<Vec<_>>>()?
                            .try_into()
                            .map_err(|_| "Appearance Matrix must contain six numbers")?,
                    ))
                })() {
                    Ok(m) => m,
                    Err(_) if preserve_invalid => return Ok(object.clone()),
                    Err(error) => return Err(error),
                },
                Err(_) => PdfMatrix::IDENTITY,
            };
            let bounds = appearance_matrix.bounds(bbox);
            if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
                if preserve_invalid {
                    return Ok(object.clone());
                }
                return Err("Invalid annotation appearance bounds".into());
            }
            let sx = rect.width() / bounds.width();
            let sy = rect.height() / bounds.height();
            let placement = PdfMatrix::from_values([
                sx,
                0.0,
                0.0,
                sy,
                rect.x1 - sx * bounds.x1,
                rect.y1 - sy * bounds.y1,
            ]);
            let composed = matrix.concat(placement);
            if ![
                composed.a, composed.b, composed.c, composed.d, composed.e, composed.f,
            ]
            .iter()
            .all(|value| value.is_finite())
            {
                if preserve_invalid {
                    return Ok(object.clone());
                }
                return Err("Invalid transformed annotation appearance".into());
            }
            // A transformed form's bounding box need not fill the transformed
            // annotation rectangle (for example a rotated form under shear).
            // Clip in the new rectangle, so PDF's appearance-to-Rect fitting
            // does not apply another scale to the transformed source form.
            // A blank appearance draws nothing; keep its wrapper blank too.
            let blank = stream.content.is_empty() && !is_unread_base_stream(&source, &stream);
            let source_form = match base_stream_id {
                Some(base_id) => base_id,
                None => {
                    stream.start_position = None;
                    target.add_object(stream)
                }
            };
            let content = format!(
                "q {} {} {} {} {} {} cm /EVBSourceAppearance Do Q",
                number_to_content(composed.a),
                number_to_content(composed.b),
                number_to_content(composed.c),
                number_to_content(composed.d),
                number_to_content(composed.e),
                number_to_content(composed.f)
            );
            Ok(Object::Reference(target.add_object(Stream::new(dictionary! {
                "Type" => "XObject", "Subtype" => "Form", "BBox" => rect_object(matrix.bounds(rect)),
                "Resources" => dictionary! {"XObject" => dictionary! {"EVBSourceAppearance" => source_form}},
            }, if blank { Vec::new() } else { content.into_bytes() }))))
        }
        Object::Dictionary(mut dict) => {
            for (key, value) in dict.clone().iter() {
                dict.set(
                    key.clone(),
                    transform_appearance(
                        target,
                        base,
                        value,
                        rect,
                        matrix,
                        depth + 1,
                        preserve_invalid,
                    )?,
                );
            }
            Ok(Object::Dictionary(dict))
        }
        _ if preserve_invalid => Ok(object.clone()),
        _ => Err("Unsupported annotation appearance shape".into()),
    }
}
