#[cfg(test)]
use evb_native_support::output::AtomicOutput;
use lopdf::{
    content::{Content, Operation},
    DecompressError, Dictionary, Document, Error as LopdfError, Object, ObjectId, Stream,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    path::Path,
};

use crate::annotation_index::JsonlChunk;
use crate::page_geometry::{
    AncestorResourceSource, PageGeometryCache, PageTreeInheritanceStack, PageTreeInheritedState,
};
use crate::text_layer::decode_stream_strict;
use crate::{
    classify_pdf_load_error, domain_error, intersect_rect, reclassify_domain_error,
    resolve_inherited_box, resolve_page_user_unit, ByteSource, NativeErrorCode, PageTreeResolver,
    PdfObjectSource, PdfRect, Result, SourcePdf, MAX_DECOMPRESSED_PDF_STREAM_BYTES,
};
#[cfg(test)]
use crate::{
    resolve_page_rotation_with_ancestors, resolve_page_view, resolve_poppler_page_rotation,
};

pub(crate) const PAGE_SIZES_SIDECAR_FORMAT: &str = "evb-pdf-page-sizes";
pub(crate) const PAGE_SIZES_SIDECAR_SCHEMA_VERSION: u64 = 1;
pub(crate) const PAGE_SIZES_SIDECAR_CHUNK_BYTES: usize = 4 * 1024 * 1024;
const PAGE_COUNT_FIELD_WIDTH: usize = 20;

#[derive(Clone, Copy)]
enum DominantImageAnalysis {
    Performed,
    Unavailable,
    #[cfg(test)]
    Skipped,
}

impl DominantImageAnalysis {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Performed => "performed",
            Self::Unavailable => "unavailable",
            #[cfg(test)]
            Self::Skipped => "skipped",
        }
    }
}

#[cfg(test)]
pub(crate) struct PageSizesOutput {
    pub(crate) pages: Vec<PageSizeEntry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageSizeEntry {
    page_number: u32,
    x_points: f64,
    y_points: f64,
    width_points: f64,
    height_points: f64,
    width_inches: f64,
    height_inches: f64,
    rotation: i64,
    poppler_rotation: Option<i64>,
    user_unit: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_x_points: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_y_points: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_width_points: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_height_points: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    crop_x_points: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    crop_y_points: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    crop_width_points: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    crop_height_points: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_viewport: Option<bool>,
    #[serde(flatten)]
    dominant_image: Option<FullPageImage>,
}

#[derive(Clone, Copy)]
pub(crate) struct Matrix {
    pub(crate) a: f64,
    pub(crate) b: f64,
    pub(crate) c: f64,
    pub(crate) d: f64,
    pub(crate) e: f64,
    pub(crate) f: f64,
}

impl Matrix {
    pub(crate) const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn concat(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    /// This matrix applied inside `outer`: the CTM after `outer` concatenates it.
    pub(crate) fn concat_onto(self, outer: Self) -> Self {
        outer.concat(self)
    }

    pub(crate) fn transform(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) struct FullPageImage {
    #[serde(rename = "dominantImageWidthPx")]
    width_px: i64,
    #[serde(rename = "dominantImageHeightPx")]
    height_px: i64,
    #[serde(rename = "dominantImageWidthPoints")]
    width_points: f64,
    #[serde(rename = "dominantImageHeightPoints")]
    height_points: f64,
    #[serde(rename = "allImagesPageAligned")]
    all_images_page_aligned: bool,
}

pub(crate) fn resolved_dictionary<'a>(
    document: &'a Document,
    object: &'a Object,
) -> Option<&'a Dictionary> {
    document.resolved(object).ok()?.as_dict().ok()
}

#[derive(Clone, Copy)]
enum PageXObject {
    Image(i64, i64),
    Form(ObjectId),
}

const MAX_FORM_XOBJECT_DEPTH: usize = 8;

fn collect_xobjects(
    document: &Document,
    resources: &Dictionary,
    xobjects_out: &mut HashMap<Vec<u8>, PageXObject>,
) {
    let Some(xobjects) = resources
        .get(b"XObject")
        .ok()
        .and_then(|object| resolved_dictionary(document, object))
    else {
        return;
    };
    for (name, object) in xobjects {
        xobjects_out.remove(name);
        let Some(stream) = document
            .resolved(object)
            .ok()
            .and_then(|value| value.as_stream().ok())
        else {
            continue;
        };
        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|value| document.resolved(value).ok())
            .and_then(|value| value.as_name().ok());
        match subtype {
            Some(b"Image") => {
                let width = stream.dict.get(b"Width").and_then(Object::as_i64).ok();
                let height = stream.dict.get(b"Height").and_then(Object::as_i64).ok();
                if let (Some(width), Some(height)) = (width, height) {
                    if width > 0 && height > 0 {
                        xobjects_out.insert(name.clone(), PageXObject::Image(width, height));
                    }
                }
            }
            Some(b"Form") => {
                if let Ok(form_id) = object.as_reference() {
                    xobjects_out.insert(name.clone(), PageXObject::Form(form_id));
                }
            }
            _ => {}
        }
    }
}

fn page_xobjects(document: &Document, page_id: ObjectId) -> Result<HashMap<Vec<u8>, PageXObject>> {
    let resources = crate::collect_page_resources(document, page_id)?;
    let mut xobjects = HashMap::new();
    // Inherited resources are the fallback; a nearer page resource with the
    // same name overrides them.
    for resource_dict in resources.into_iter().rev() {
        collect_xobjects(document, resource_dict, &mut xobjects);
    }
    Ok(xobjects)
}

/// Caches the active parent's `/XObject` map (bounded to one parent at a time)
/// so top-down DFS sidecar scans avoid per-page `/Parent` walks via
/// [`crate::collect_page_resources`].
#[derive(Default)]
struct PageXObjectCache {
    empty: HashMap<Vec<u8>, PageXObject>,
    last_ancestors: Option<(ObjectId, HashMap<Vec<u8>, PageXObject>)>,
}

impl PageXObjectCache {
    fn ancestors(
        &mut self,
        doc: &Document,
        parent_id: Option<ObjectId>,
        anc_resources: &[AncestorResourceSource],
    ) -> &HashMap<Vec<u8>, PageXObject> {
        let Some(parent_id) = parent_id.filter(|_| !anc_resources.is_empty()) else {
            return &self.empty;
        };
        let hit = self
            .last_ancestors
            .as_ref()
            .is_some_and(|(id, _)| *id == parent_id);
        if !hit {
            let mut map = HashMap::new();
            for &source in anc_resources {
                if let Some(res) = source.dictionary(doc) {
                    collect_xobjects(doc, res, &mut map);
                }
            }
            self.last_ancestors = Some((parent_id, map));
        }
        &self.last_ancestors.as_ref().expect("populated above").1
    }

    fn resolve<'c>(
        &'c mut self,
        doc: &Document,
        page_id: ObjectId,
        ancestors: &[ObjectId],
        state: PageTreeInheritedState,
        anc_resources: &[AncestorResourceSource],
    ) -> Result<std::borrow::Cow<'c, HashMap<Vec<u8>, PageXObject>>> {
        if !state.parent_matches_ancestors || ancestors.len() >= crate::PAGE_TREE_DEPTH_LIMIT {
            return page_xobjects(doc, page_id).map(std::borrow::Cow::Owned);
        }
        let Ok(page) = doc.get_dictionary(page_id) else {
            return Ok(std::borrow::Cow::Borrowed(&self.empty));
        };
        let parent_id = ancestors.last().copied();
        let page_resources = match page.get(b"Resources") {
            Ok(Object::Reference(id)) => doc.get_dictionary(*id).ok(),
            Ok(Object::Dictionary(res)) => Some(res),
            _ => None,
        };
        let inherited = self.ancestors(doc, parent_id, anc_resources);
        match page_resources {
            Some(res) => {
                let mut map = inherited.clone();
                collect_xobjects(doc, res, &mut map);
                Ok(std::borrow::Cow::Owned(map))
            }
            None => Ok(std::borrow::Cow::Borrowed(inherited)),
        }
    }
}

pub(crate) fn object_number(object: &Object) -> Option<f64> {
    object.as_float().ok().map(f64::from)
}

pub(crate) const FULL_PAGE_EDGE_FRACTION: f64 = 0.98;

fn covers_page(matrix: Matrix, page_view: PdfRect) -> bool {
    let min_x = matrix.e + matrix.a.min(0.0) + matrix.c.min(0.0);
    let min_y = matrix.f + matrix.b.min(0.0) + matrix.d.min(0.0);
    let max_x = matrix.e + matrix.a.max(0.0) + matrix.c.max(0.0);
    let max_y = matrix.f + matrix.b.max(0.0) + matrix.d.max(0.0);
    max_x.min(page_view.x2) - min_x.max(page_view.x1) >= page_view.width() * FULL_PAGE_EDGE_FRACTION
        && max_y.min(page_view.y2) - min_y.max(page_view.y1)
            >= page_view.height() * FULL_PAGE_EDGE_FRACTION
}

/// A stream whose document holds its bytes.
#[cfg(test)]
fn borrowed_stream(
    _: ObjectId,
    stream: &Stream,
    _: usize,
) -> lopdf::Result<std::borrow::Cow<'_, Stream>> {
    Ok(std::borrow::Cow::Borrowed(stream))
}

fn decode_page_content_read<'d>(
    document: &'d Document,
    page_id: ObjectId,
    max_decompressed_bytes: usize,
    read: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> Result<(
    Content<Vec<Operation>>,
    Vec<crate::content_parse::TInlineImageFacts>,
)> {
    let bytes =
        crate::page_content_read_with_limit(document, page_id, max_decompressed_bytes, read)
            .map_err(|error| {
            if matches!(
                error,
                LopdfError::Decompress(DecompressError::MemoryLimitExceeded { .. })
            ) {
                domain_error(
                    NativeErrorCode::TooLarge,
                    format!(
                        "PDF page content exceeds the {max_decompressed_bytes}-byte decompression ceiling"
                    ),
                )
            } else {
                domain_error(
                    NativeErrorCode::CorruptXref,
                    format!("Failed to decode PDF page content: {error}"),
                )
            }
        })?;
    let (content, inline_images) = crate::content_parse::parse_content_with_inline_images(&bytes)?;
    let content = content.map_err(|error| {
        domain_error(
            NativeErrorCode::CorruptXref,
            format!("Failed to parse PDF page content: {error}"),
        )
    })?;
    Ok((content, inline_images))
}

fn form_xobject_matrix(document: &Document, form_dict: &Dictionary) -> Matrix {
    let Ok(matrix_obj) = form_dict.get(b"Matrix") else {
        return Matrix::IDENTITY;
    };
    let Some(values) = document
        .resolved(matrix_obj)
        .ok()
        .and_then(|obj| obj.as_array().ok())
    else {
        return Matrix::IDENTITY;
    };
    if values.len() != 6 {
        return Matrix::IDENTITY;
    }
    let Some(nums) = values
        .iter()
        .map(|entry| document.resolved(entry).ok().and_then(object_number))
        .collect::<Option<Vec<_>>>()
    else {
        return Matrix::IDENTITY;
    };
    Matrix {
        a: nums[0],
        b: nums[1],
        c: nums[2],
        d: nums[3],
        e: nums[4],
        f: nums[5],
    }
}

fn form_bbox_covers_page(
    document: &Document,
    form_dict: &Dictionary,
    form_ctm: Matrix,
    page_view: PdfRect,
) -> bool {
    let Ok(bbox_obj) = form_dict.get(b"BBox") else {
        return true;
    };
    let Some(values) = document
        .resolved(bbox_obj)
        .ok()
        .and_then(|obj| obj.as_array().ok())
    else {
        return true;
    };
    if values.len() != 4 {
        return true;
    }
    let Some(nums) = values
        .iter()
        .map(|entry| document.resolved(entry).ok().and_then(object_number))
        .collect::<Option<Vec<_>>>()
    else {
        return true;
    };
    let (x0, x1) = (nums[0].min(nums[2]), nums[0].max(nums[2]));
    let (y0, y1) = (nums[1].min(nums[3]), nums[1].max(nums[3]));
    let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| {
        (
            form_ctm.a * x + form_ctm.c * y + form_ctm.e,
            form_ctm.b * x + form_ctm.d * y + form_ctm.f,
        )
    });
    let min_x = corners.iter().map(|c| c.0).fold(f64::INFINITY, f64::min);
    let max_x = corners
        .iter()
        .map(|c| c.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let min_y = corners.iter().map(|c| c.1).fold(f64::INFINITY, f64::min);
    let max_y = corners
        .iter()
        .map(|c| c.1)
        .fold(f64::NEG_INFINITY, f64::max);
    max_x.min(page_view.x2) - min_x.max(page_view.x1) >= page_view.width() * FULL_PAGE_EDGE_FRACTION
        && max_y.min(page_view.y2) - min_y.max(page_view.y1)
            >= page_view.height() * FULL_PAGE_EDGE_FRACTION
}

#[allow(clippy::too_many_arguments)]
fn scan_operations_for_dominant_image<'d>(
    document: &'d Document,
    operations: &[Operation],
    xobjects: &HashMap<Vec<u8>, PageXObject>,
    page_xobjects_fallback: &HashMap<Vec<u8>, PageXObject>,
    page_view: PdfRect,
    initial_matrix: Matrix,
    max_decompressed_bytes: usize,
    remaining_bytes: &mut usize,
    read: &impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
    depth: usize,
    visited_forms: &mut HashSet<ObjectId>,
    dominant: &mut Option<FullPageImage>,
    aligned: &mut bool,
) -> Result<()> {
    let mut matrix = initial_matrix;
    let mut stack = Vec::new();
    for operation in operations {
        match operation.operator.as_str() {
            "q" if operation.operands.is_empty() => stack.push(matrix),
            "Q" if operation.operands.is_empty() => match stack.pop() {
                Some(saved) => matrix = saved,
                None => *aligned = false,
            },
            "cm" if operation.operands.len() == 6 => {
                let values = operation
                    .operands
                    .iter()
                    .map(object_number)
                    .collect::<Option<Vec<_>>>();
                if let Some(values) = values {
                    matrix = matrix.concat(Matrix {
                        a: values[0],
                        b: values[1],
                        c: values[2],
                        d: values[3],
                        e: values[4],
                        f: values[5],
                    });
                } else {
                    *aligned = false;
                }
            }
            "cm" => *aligned = false,
            "Do" => {
                let Ok(name) = operation
                    .operands
                    .first()
                    .filter(|_| operation.operands.len() == 1)
                    .ok_or(())
                    .and_then(|operand| operand.as_name().map_err(|_| ()))
                else {
                    *aligned = false;
                    continue;
                };
                match xobjects.get(name).copied() {
                    Some(PageXObject::Image(width_px, height_px)) => {
                        let same = |a: f64, b: f64| (a - b).abs() <= 0.001;
                        *aligned &= depth == 0
                            && matrix.a > 0.0
                            && matrix.d > 0.0
                            && same(matrix.b, 0.0)
                            && same(matrix.c, 0.0)
                            && same(matrix.a, page_view.width())
                            && same(matrix.d, page_view.height())
                            && same(matrix.e, page_view.x1)
                            && same(matrix.f, page_view.y1);
                        if !covers_page(matrix, page_view) {
                            continue;
                        }
                        let candidate = FullPageImage {
                            width_px,
                            height_px,
                            width_points: matrix.a.hypot(matrix.b),
                            height_points: matrix.c.hypot(matrix.d),
                            all_images_page_aligned: false,
                        };
                        let candidate_area = candidate.width_px.saturating_mul(candidate.height_px);
                        if candidate_area
                            > dominant
                                .map_or(0, |image| image.width_px.saturating_mul(image.height_px))
                        {
                            *dominant = Some(candidate);
                        }
                    }
                    Some(PageXObject::Form(form_id)) => {
                        // Form-wrapped scans can still carry an exact dominant
                        // raster DPI, while staying conservatively non-aligned
                        // for direct lossless/MRC layer reuse.
                        *aligned = false;
                        if depth >= MAX_FORM_XOBJECT_DEPTH || !visited_forms.insert(form_id) {
                            continue;
                        }
                        let scan_result = (|| -> Result<()> {
                            let Ok(stream) =
                                document.get_object(form_id).and_then(Object::as_stream)
                            else {
                                return Ok(());
                            };
                            let form_matrix = form_xobject_matrix(document, &stream.dict);
                            let form_ctm = matrix.concat(form_matrix);
                            if !form_bbox_covers_page(document, &stream.dict, form_ctm, page_view) {
                                return Ok(());
                            }
                            let limit = *remaining_bytes;
                            if limit == 0 {
                                return Ok(());
                            }
                            let Ok(loaded) = read(form_id, stream, max_decompressed_bytes) else {
                                return Ok(());
                            };
                            let form_bytes =
                                match crate::load_policy::decompressed_stream_with_limit(
                                    &loaded, limit,
                                ) {
                                    Ok(data) => data,
                                    Err(LopdfError::Decompress(
                                        DecompressError::MemoryLimitExceeded { .. },
                                    )) => return Ok(()),
                                    Err(_) => {
                                        if loaded.content.len() > limit {
                                            return Ok(());
                                        }
                                        loaded.content.clone()
                                    }
                                };
                            *remaining_bytes = remaining_bytes.saturating_sub(form_bytes.len());
                            let Ok((Ok(form_content), _)) =
                                crate::content_parse::parse_content_with_inline_images(&form_bytes)
                            else {
                                return Ok(());
                            };
                            let form_xobjects = stream
                                .dict
                                .get(b"Resources")
                                .ok()
                                .and_then(|res| resolved_dictionary(document, res))
                                .map(|resources| {
                                    let mut map = HashMap::new();
                                    collect_xobjects(document, resources, &mut map);
                                    map
                                });
                            let child_xobjects =
                                form_xobjects.as_ref().unwrap_or(page_xobjects_fallback);
                            scan_operations_for_dominant_image(
                                document,
                                &form_content.operations,
                                child_xobjects,
                                page_xobjects_fallback,
                                page_view,
                                form_ctm,
                                max_decompressed_bytes,
                                remaining_bytes,
                                read,
                                depth + 1,
                                visited_forms,
                                dominant,
                                aligned,
                            )
                        })();
                        visited_forms.remove(&form_id);
                        scan_result?;
                    }
                    None => {
                        *aligned = false;
                    }
                }
            }
            "w" | "J" | "j" | "M" | "d" | "ri" | "i" | "g" | "G" | "rg" | "RG" | "k" | "K"
            | "cs" | "CS" | "sc" | "SC" | "scn" | "SCN" | "BMC" | "BDC" | "EMC" => {}
            _ => *aligned = false,
        }
    }
    if !stack.is_empty() {
        *aligned = false;
    }
    Ok(())
}

fn dominant_full_page_image_with_xobjects<'d>(
    document: &'d Document,
    page_id: ObjectId,
    page_view: PdfRect,
    xobjects: &HashMap<Vec<u8>, PageXObject>,
    max_decompressed_bytes: usize,
    read: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> Result<Option<FullPageImage>> {
    if xobjects.is_empty() {
        return Ok(None);
    }
    let (content, inline_images) =
        decode_page_content_read(document, page_id, max_decompressed_bytes, &read)?;
    let mut aligned = inline_images.is_empty();
    let mut dominant: Option<FullPageImage> = None;
    let mut visited_forms = HashSet::new();
    let mut remaining_bytes = max_decompressed_bytes;
    scan_operations_for_dominant_image(
        document,
        &content.operations,
        xobjects,
        xobjects,
        page_view,
        Matrix::IDENTITY,
        max_decompressed_bytes,
        &mut remaining_bytes,
        &read,
        0,
        &mut visited_forms,
        &mut dominant,
        &mut aligned,
    )?;
    if let Some(image) = &mut dominant {
        image.all_images_page_aligned = aligned;
    }
    Ok(dominant)
}

pub(crate) fn dominant_full_page_image_with_limit<'d>(
    document: &'d Document,
    page_id: ObjectId,
    page_view: PdfRect,
    max_decompressed_bytes: usize,
    read: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<std::borrow::Cow<'d, Stream>>,
) -> Result<Option<FullPageImage>> {
    let xobjects = page_xobjects(document, page_id)
        .map_err(|error| reclassify_domain_error(error, NativeErrorCode::CorruptXref))?;
    dominant_full_page_image_with_xobjects(
        document,
        page_id,
        page_view,
        &xobjects,
        max_decompressed_bytes,
        read,
    )
}
#[cfg(test)]
pub(crate) fn dominant_full_page_image(
    document: &Document,
    page_id: ObjectId,
    page_view: PdfRect,
) -> Result<Option<FullPageImage>> {
    dominant_full_page_image_with_limit(
        document,
        page_id,
        page_view,
        MAX_DECOMPRESSED_PDF_STREAM_BYTES,
        borrowed_stream,
    )
}

#[cfg(test)]
pub(crate) fn collect_page_sizes(document: &Document) -> Result<PageSizesOutput> {
    let page_resolver = PageTreeResolver::new(document)?;
    let mut pages = Vec::new();
    let mut inheritance = PageTreeInheritanceStack::default();
    let mut geometry_cache = PageGeometryCache::default();
    let mut xobject_cache = PageXObjectCache::default();
    page_resolver.for_each_page_id_with_ancestors_and_count(document, |page_id, ancestors| {
        let page_number = u32::try_from(pages.len())
            .ok()
            .and_then(|number| number.checked_add(1))
            .ok_or("Page-size page number overflow")?;
        let state = inheritance.page_state(document, page_id, ancestors);
        let (media_box, crop_box, page_view) =
            geometry_cache.resolve_page_boxes(document, page_id, state)?;
        let rotation = geometry_cache.resolve_rotation(document, page_id, state, true)?;
        let poppler_rotation = state.poppler_rotation();
        let xobjects = xobject_cache
            .resolve(
                document,
                page_id,
                ancestors,
                state,
                inheritance.ancestor_resources(),
            )
            .map_err(|error| reclassify_domain_error(error, NativeErrorCode::CorruptXref))?;
        let dominant_image = dominant_full_page_image_with_xobjects(
            document,
            page_id,
            page_view,
            &xobjects,
            MAX_DECOMPRESSED_PDF_STREAM_BYTES,
            borrowed_stream,
        )?;
        pages.push(page_size_entry_with_boxes(
            document,
            page_number,
            page_id,
            rotation,
            poppler_rotation,
            media_box,
            crop_box,
            page_view,
            dominant_image,
        )?);
        Ok(())
    })?;

    Ok(PageSizesOutput { pages })
}

#[allow(clippy::too_many_arguments)]
fn page_size_entry_with_boxes(
    document: &impl PdfObjectSource,
    page_number: u32,
    page_id: ObjectId,
    rotation: i64,
    poppler_rotation: Option<i64>,
    media_box: PdfRect,
    crop_box: Option<PdfRect>,
    page_view: PdfRect,
    dominant_image: Option<FullPageImage>,
) -> Result<PageSizeEntry> {
    Ok(PageSizeEntry {
        page_number,
        x_points: page_view.x1,
        y_points: page_view.y1,
        width_points: page_view.width(),
        height_points: page_view.height(),
        width_inches: page_view.width() / 72.0,
        height_inches: page_view.height() / 72.0,
        rotation,
        poppler_rotation,
        user_unit: resolve_page_user_unit(document, page_id)?,
        media_x_points: Some(media_box.x1),
        media_y_points: Some(media_box.y1),
        media_width_points: Some(media_box.width()),
        media_height_points: Some(media_box.height()),
        crop_x_points: crop_box.map(|rect| rect.x1),
        crop_y_points: crop_box.map(|rect| rect.y1),
        crop_width_points: crop_box.map(PdfRect::width),
        crop_height_points: crop_box.map(PdfRect::height),
        has_viewport: page_has_measurement_viewport(document, page_id),
        dominant_image,
    })
}

pub(crate) fn page_size_entry(
    document: &impl PdfObjectSource,
    page_number: u32,
    page_id: ObjectId,
    rotation: i64,
    poppler_rotation: Option<i64>,
    page_view: PdfRect,
    dominant_image: Option<FullPageImage>,
) -> Result<PageSizeEntry> {
    let media_box = resolve_inherited_box(document, page_id, b"MediaBox")?;
    let crop_box = resolve_inherited_box(document, page_id, b"CropBox")
        .ok()
        .and_then(|crop_box| intersect_rect(crop_box, media_box));
    page_size_entry_with_boxes(
        document,
        page_number,
        page_id,
        rotation,
        poppler_rotation,
        media_box,
        crop_box,
        page_view,
        dominant_image,
    )
}

/// Reports whether `page_id` carries a non-empty `/VP` measurement viewport
/// entry (ISO 32000-1 §12.9). Conservatively returns `Some(true)` if `/VP` is
/// an unloaded indirect reference in targeted mode so callers never silently
/// ignore a measurement scale.
fn page_has_measurement_viewport(
    document: &impl PdfObjectSource,
    page_id: ObjectId,
) -> Option<bool> {
    let dict = document.dictionary(page_id).ok()?;
    let raw = dict.get(b"VP").ok()?;
    match document.resolved(raw) {
        Ok(Object::Null) => None,
        Ok(Object::Array(items)) if items.is_empty() => None,
        Ok(_) => Some(true),
        Err(_) => (!matches!(raw, Object::Null)).then_some(true),
    }
}

/// Write page geometry as a bounded JSONL sidecar. The header is one line and
/// every following line is one bounded page chunk. Only the current chunk is
/// held in memory, so sidecar size and page count do not turn into one JSON
/// allocation.
#[cfg(test)]
pub(crate) fn write_page_sizes_sidecar(
    document: &impl PdfObjectSource,
    output_path: &Path,
) -> Result<()> {
    let page_resolver = PageTreeResolver::new(document)?;
    write_page_sizes_from_resolver(
        document,
        &page_resolver,
        output_path,
        PAGE_SIZES_SIDECAR_CHUNK_BYTES,
        DominantImageAnalysis::Unavailable,
        |page_number, page_id, ancestors| {
            let page_view = resolve_page_view(document, page_id)?;
            let rotation =
                resolve_page_rotation_with_ancestors(document, page_id, Some(ancestors))?;
            let poppler_rotation =
                resolve_poppler_page_rotation(document, page_id, Some(ancestors));
            page_size_entry(
                document,
                page_number,
                page_id,
                rotation,
                poppler_rotation,
                page_view,
                None,
            )
        },
    )
}

/// Page sizes with the dominant image of each page, whose content streams
/// `source` reads by range one page at a time.
#[cfg(test)]
fn write_page_sizes_sidecar_source<S: ByteSource>(
    source: &SourcePdf<S>,
    output_path: &Path,
) -> Result<()> {
    let document = &source.document;
    let page_resolver = PageTreeResolver::new(source)?;
    write_page_sizes_from_resolver(
        source,
        &page_resolver,
        output_path,
        PAGE_SIZES_SIDECAR_CHUNK_BYTES,
        DominantImageAnalysis::Performed,
        |page_number, page_id, ancestors| {
            let page_view = resolve_page_view(source, page_id)?;
            let rotation = resolve_page_rotation_with_ancestors(source, page_id, Some(ancestors))?;
            let poppler_rotation = resolve_poppler_page_rotation(source, page_id, Some(ancestors));
            let dominant_image = dominant_full_page_image_with_limit(
                document,
                page_id,
                page_view,
                MAX_DECOMPRESSED_PDF_STREAM_BYTES,
                |id, stream, max_bytes| source.with_bytes(id, stream, max_bytes),
            )?;
            page_size_entry(
                source,
                page_number,
                page_id,
                rotation,
                poppler_rotation,
                page_view,
                dominant_image,
            )
        },
    )
}

#[cfg(test)]
fn write_page_sizes_sidecar_with_chunk_limit(
    document: &impl PdfObjectSource,
    output_path: &Path,
    chunk_limit: usize,
) -> Result<()> {
    let page_resolver = PageTreeResolver::new(document)?;
    write_page_sizes_from_resolver(
        document,
        &page_resolver,
        output_path,
        chunk_limit,
        DominantImageAnalysis::Skipped,
        |page_number, page_id, ancestors| {
            let page_view = resolve_page_view(document, page_id)?;
            let rotation =
                resolve_page_rotation_with_ancestors(document, page_id, Some(ancestors))?;
            let poppler_rotation =
                resolve_poppler_page_rotation(document, page_id, Some(ancestors));
            page_size_entry(
                document,
                page_number,
                page_id,
                rotation,
                poppler_rotation,
                page_view,
                None,
            )
        },
    )
}

#[cfg(test)]
fn write_page_sizes_from_resolver<F>(
    document: &impl PdfObjectSource,
    page_resolver: &PageTreeResolver,
    output_path: &Path,
    chunk_limit: usize,
    dominant_image_analysis: DominantImageAnalysis,
    mut make_entry: F,
) -> Result<()>
where
    F: FnMut(u32, ObjectId, &[ObjectId]) -> Result<PageSizeEntry>,
{
    let declared_page_count = u64::from(page_resolver.page_count());
    if declared_page_count == 0 {
        return Err(domain_error(
            NativeErrorCode::CorruptXref,
            "PDF contains no pages",
        ));
    }

    let mut writer = PageSizesSidecarWriter::new(
        output_path,
        declared_page_count,
        chunk_limit,
        dominant_image_analysis,
    )?;
    let mut page_number = 0_u32;
    let reachable_page_count = page_resolver.for_each_page_id_with_ancestors_and_count(
        document,
        |page_id, ancestors| {
            page_number = page_number
                .checked_add(1)
                .ok_or("Page-size page number overflow")?;
            let entry = make_entry(page_number, page_id, ancestors)?;
            writer.push(page_number, entry)
        },
    )?;
    writer.finish(reachable_page_count)
}

/// Hashes what is written to it.
struct HashWriter(Sha256);

impl std::io::Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const MAX_PAINTED_DEPTH: usize = 64;

type PaintedDigest = [u8; 32];

/// What the marks of one document's pages are made of.
struct PageMarks<'a, S: ByteSource> {
    source: &'a SourcePdf<S>,
    /// What the document says of its layers, which decides what of a page shows; `None` where it cannot
    /// be read.
    layers: Option<PaintedDigest>,
    objects: HashMap<ObjectId, Option<PaintedDigest>>,
    /// Those of the resources a page or a node above it holds, as many pages can share a direct dictionary.
    resources: HashMap<ObjectId, Option<PaintedDigest>>,
}

/// The digest of `object` and of all it refers to, with the stored bytes of streams but without object
/// numbers. `None` where a part cannot be read or refers back to itself; a missing one is null, as PDF says. `digests` keeps
/// those of indirect objects; one that is still being read has `None`.
fn painted_digest<S: ByteSource>(
    source: &SourcePdf<S>,
    object: &Object,
    digests: &mut HashMap<ObjectId, Option<PaintedDigest>>,
    depth: usize,
) -> Option<PaintedDigest> {
    let depth = depth.checked_sub(1)?;
    let mut hash = HashWriter(Sha256::new());
    let dictionary = |hash: &mut HashWriter,
                      entries: &Dictionary,
                      digests: &mut HashMap<ObjectId, Option<PaintedDigest>>| {
        let mut entries: Vec<_> = entries.iter().collect();
        entries.sort_unstable_by_key(|(key, _)| *key);
        for (key, value) in entries {
            hash.0.update((key.len() as u64).to_le_bytes());
            hash.0.update(key);
            hash.0
                .update(painted_digest(source, value, digests, depth)?);
        }
        Some(())
    };
    match object {
        Object::Reference(id) => {
            if let Some(digest) = digests.get(id) {
                return *digest;
            }
            digests.insert(*id, None);
            let digest = match source.document.get_object(*id).ok()? {
                Object::Stream(stream) => {
                    hash.0.update(b"stream");
                    dictionary(&mut hash, &stream.dict, digests)?;
                    hash.0.update(b"data");
                    source.copy_stream_range(*id, &mut hash).ok()?;
                    hash.0.finalize().into()
                }
                object => painted_digest(source, object, digests, depth)?,
            };
            digests.insert(*id, Some(digest));
            return Some(digest);
        }
        // A stream is always an object of its own.
        Object::Stream(_) => return None,
        Object::Null => hash.0.update(b"null"),
        Object::Boolean(value) => hash.0.update([b'b', u8::from(*value)]),
        Object::Integer(value) => {
            hash.0.update(b"i");
            hash.0.update(value.to_le_bytes());
        }
        Object::Real(value) => {
            hash.0.update(b"r");
            hash.0.update(value.to_le_bytes());
        }
        Object::Name(value) => {
            hash.0.update(b"/");
            hash.0.update(value);
        }
        Object::String(value, _) => {
            hash.0.update(b"(");
            hash.0.update(value);
        }
        Object::Array(values) => {
            hash.0.update(b"[");
            for value in values {
                hash.0
                    .update(painted_digest(source, value, digests, depth)?);
            }
        }
        Object::Dictionary(entries) => {
            hash.0.update(b"<");
            dictionary(&mut hash, entries, digests)?;
        }
    }
    Some(hash.0.finalize().into())
}

/// Whether the content stream `id` paints nothing because nothing is in it. One that cannot be decoded has
/// something in it.
fn has_only_white_space<S: ByteSource>(
    source: &SourcePdf<S>,
    id: ObjectId,
    stream: &Stream,
) -> bool {
    source
        .with_bytes(id, stream, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
        .ok()
        .and_then(|stream| {
            decode_stream_strict(&source.document, &stream, MAX_DECOMPRESSED_PDF_STREAM_BYTES)
        })
        .is_some_and(|content| {
            content
                .iter()
                .all(|byte| matches!(byte, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        })
}

impl<'a, S: ByteSource> PageMarks<'a, S> {
    fn new(source: &'a SourcePdf<S>) -> Self {
        let mut objects = HashMap::new();
        let layers = source.document.catalog().ok().and_then(|catalog| {
            let layers = catalog.get(b"OCProperties").unwrap_or(&Object::Null);
            painted_digest(source, layers, &mut objects, MAX_PAINTED_DEPTH)
        });
        Self {
            source,
            layers,
            objects,
            resources: HashMap::new(),
        }
    }

    fn digest(&mut self, object: &Object) -> Option<PaintedDigest> {
        painted_digest(self.source, object, &mut self.objects, MAX_PAINTED_DEPTH)
    }

    /// Names what a page paints: its content streams in their order, all its resources, its own or
    /// inherited, and the layers of the document, whatever their object numbers. This tells the pages of a
    /// scanned book apart, also where the scans begin alike, and knows a page again at another place. Pages
    /// that share one resource dictionary all get other marks when anything in it changes, and so do all
    /// pages when the layers change. `None` where the page has no content but white space, or not all it
    /// paints from is known. Annotations and the colour profile of the document have no part in it.
    fn mark(&mut self, page_id: ObjectId, state: PageTreeInheritedState) -> Option<String> {
        let source = self.source;
        let page = source.document.get_dictionary(page_id).ok()?;
        let contents = page.get(b"Contents").ok()?;
        let parts = match source.document.resolved(contents).ok()? {
            Object::Array(parts) => parts.as_slice(),
            _ => std::slice::from_ref(contents),
        };
        if parts.is_empty() {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(self.layers?);
        let mut is_empty = true;
        for part in parts {
            let id = part.as_reference().ok()?;
            let stream = source.document.get_object(id).ok()?.as_stream().ok()?;
            is_empty = is_empty && has_only_white_space(source, id, stream);
            hash.update(self.digest(part)?);
        }
        if is_empty {
            return None;
        }
        if let Some(owner) = state
            .inherited_owner_for(source, page_id, b"Resources", false)
            .ok()?
        {
            let digest = match self.resources.get(&owner) {
                Some(digest) => *digest,
                None => {
                    let holder = source.document.get_dictionary(owner).ok()?;
                    let digest = self.digest(holder.get(b"Resources").ok()?);
                    self.resources.insert(owner, digest);
                    digest
                }
            };
            hash.update(b"resources");
            hash.update(digest?);
        }
        if let Ok(group) = page.get(b"Group") {
            hash.update(b"group");
            hash.update(self.digest(group)?);
        }
        let digest = hash.finalize();
        Some(
            digest[..6]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        )
    }
}

/// An open reads this table first and repairs a file refused as `CorruptXref`,
/// so a damaged page tree is that here. An edit keeps refusing it as an
/// `InvalidRequest`, which nothing repairs.
fn damage_to_repair(error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
    match error.downcast::<crate::NativeError>() {
        Ok(error) if error.code == NativeErrorCode::InvalidRequest => {
            domain_error(NativeErrorCode::CorruptXref, error.message)
        }
        Ok(error) => error,
        Err(error) => error,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExactPageGeometryEntry {
    page_number: u32,
    x_points: f64,
    y_points: f64,
    width_points: f64,
    height_points: f64,
    rotation: i64,
    user_unit: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_viewport: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mark: Option<String>,
}

/// Reads the complete metadata-only page geometry table (effective crop box,
/// rotation, and direct `/UserUnit` per page) by range from `bytes`, touching
/// only the cross-reference index and page-tree objects. With `marks` it also
/// reads all the streams each page can paint from, for its `mark`.
pub(crate) fn read_page_geometry_table<S: ByteSource>(
    bytes: S,
    len: u64,
    marks: bool,
) -> Result<Vec<u8>> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ExactPageGeometryTable {
        page_count: u32,
        pages: Vec<ExactPageGeometryEntry>,
    }

    let document = if marks {
        SourcePdf::open_plaintext(bytes, len)
    } else {
        crate::load_page_geometry_source(bytes, len)
    }
    .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))
    .map_err(damage_to_repair)?;
    let page_resolver = PageTreeResolver::new(&document).map_err(damage_to_repair)?;
    let declared_page_count = page_resolver.page_count();
    if declared_page_count == 0 {
        return Err(domain_error(
            NativeErrorCode::CorruptXref,
            "PDF contains no pages",
        ));
    }
    let mut pages = Vec::new();
    pages
        .try_reserve_exact(declared_page_count as usize)
        .map_err(|_| "Page-geometry table exceeds available memory")?;
    let mut page_number = 0_u32;
    let mut page_marks = marks.then(|| PageMarks::new(&document));
    let mut inheritance = PageTreeInheritanceStack::default();
    let mut geometry_cache = PageGeometryCache::default();
    page_resolver
        .for_each_page_id_with_ancestors_and_count(&document, |page_id, ancestors| {
            page_number = page_number
                .checked_add(1)
                .ok_or("Page-size page number overflow")?;
            if page_number > declared_page_count || pages.len() >= declared_page_count as usize {
                return Err(domain_error(
                    NativeErrorCode::CorruptXref,
                    format!(
                        "PDF page tree declared {declared_page_count} pages but contains more than {declared_page_count}"
                    ),
                ));
            }
            let state = inheritance.page_state(&document, page_id, ancestors);
            let (_, _, page_view) =
                geometry_cache.resolve_page_boxes(&document, page_id, state)?;
            let rotation = geometry_cache.resolve_rotation(&document, page_id, state, false)?;
            let user_unit = resolve_page_user_unit(&document, page_id)?;
            pages.push(ExactPageGeometryEntry {
                page_number,
                x_points: page_view.x1,
                y_points: page_view.y1,
                width_points: page_view.width(),
                height_points: page_view.height(),
                rotation,
                user_unit,
                has_viewport: page_has_measurement_viewport(&document, page_id),
                mark: page_marks
                    .as_mut()
                    .and_then(|marks| marks.mark(page_id, state)),
            });
            Ok(())
        })
        .map_err(|error| {
            if error.is::<crate::NativeError>() {
                error
            } else {
                domain_error(NativeErrorCode::CorruptXref, error.to_string())
            }
        })?;
    Ok(serde_json::to_vec(&ExactPageGeometryTable {
        page_count: declared_page_count,
        pages,
    })?)
}

const OPENING_CACHE_BLOCK_BYTES: usize = 16 * 1024;
const OPENING_CACHE_MAX_BLOCKS: usize = 16;

struct BlockCacheSlot {
    block_index: u64,
    last_used: u64,
    data: Vec<u8>,
}

struct BlockCacheState {
    clock: u64,
    slots: Vec<BlockCacheSlot>,
}

/// Fixed-block LRU cache over `ByteSource` bounded to 256 KiB (16 x 16 KiB).
/// Avoids the quadratic span-merging copies and tiny tail reads of `RangeCacheSource`
/// when walking thousands of nearby page dictionaries in a single metadata pass.
struct AlignedBlockCache<S> {
    inner: S,
    len: u64,
    state: std::cell::RefCell<BlockCacheState>,
}

impl<S: ByteSource> AlignedBlockCache<S> {
    fn new(inner: S, len: u64) -> Self {
        Self {
            inner,
            len,
            state: std::cell::RefCell::new(BlockCacheState {
                clock: 0,
                slots: Vec::with_capacity(OPENING_CACHE_MAX_BLOCKS),
            }),
        }
    }

    fn read_block(&self, block_start: u64, buf: &mut Vec<u8>) -> Result<()> {
        let want = (self.len - block_start).min(OPENING_CACHE_BLOCK_BYTES as u64) as usize;
        buf.resize(want, 0);
        let mut filled = 0usize;
        while filled < want {
            let n = self
                .inner
                .read_at(block_start + filled as u64, &mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(())
    }
}

impl<S: ByteSource> ByteSource for AlignedBlockCache<S> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if offset >= self.len {
            return self.inner.read_at(offset, buf);
        }
        let max_copy = (self.len - offset).min(buf.len() as u64) as usize;
        let mut copied = 0usize;
        let mut state = self.state.borrow_mut();
        while copied < max_copy {
            let pos = offset + copied as u64;
            let block_index = pos / OPENING_CACHE_BLOCK_BYTES as u64;
            let in_block = (pos % OPENING_CACHE_BLOCK_BYTES as u64) as usize;
            state.clock = state.clock.wrapping_add(1);
            let tick = state.clock;
            let slot_idx = if let Some(idx) = state
                .slots
                .iter()
                .position(|slot| slot.block_index == block_index)
            {
                state.slots[idx].last_used = tick;
                idx
            } else {
                let block_start = block_index * OPENING_CACHE_BLOCK_BYTES as u64;
                let idx = if state.slots.len() < OPENING_CACHE_MAX_BLOCKS {
                    state.slots.push(BlockCacheSlot {
                        block_index,
                        last_used: tick,
                        data: Vec::new(),
                    });
                    state.slots.len() - 1
                } else {
                    let victim = state
                        .slots
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, slot)| slot.last_used)
                        .map(|(idx, _)| idx)
                        .unwrap_or(0);
                    state.slots[victim].block_index = block_index;
                    state.slots[victim].last_used = tick;
                    victim
                };
                if let Err(error) = self.read_block(block_start, &mut state.slots[idx].data) {
                    state.slots.swap_remove(idx);
                    return Err(error);
                }
                idx
            };
            let data = &state.slots[slot_idx].data;
            if in_block >= data.len() {
                break;
            }
            let take = (max_copy - copied).min(data.len() - in_block);
            buf[copied..copied + take].copy_from_slice(&data[in_block..in_block + take]);
            copied += take;
            if in_block + take == data.len() && data.len() < OPENING_CACHE_BLOCK_BYTES {
                break;
            }
        }
        Ok(copied)
    }
}

/// Lazily tracks only the page-object lookup state needed by `/OpenAction`.
enum OpenActionPageLookup {
    /// No `/OpenAction`, or one that cannot resolve to a page object reference.
    None,
    /// Inline destination array `[page_id 0 R ...]` (direct or inside inline `/GoTo`).
    DirectTarget {
        wanted: ObjectId,
        found: Option<u32>,
    },
    /// Indirect `/OpenAction`, bare page reference, or named destination: keep walk-order IDs.
    Table(Vec<ObjectId>),
}

impl OpenActionPageLookup {
    fn for_catalog(catalog: Option<&Dictionary>, declared_page_count: u32) -> Result<Self> {
        let Some(open_action) = catalog.and_then(|c| c.get(b"OpenAction").ok()) else {
            return Ok(Self::None);
        };
        match open_action {
            Object::Null => return Ok(Self::None),
            Object::Array(items) => {
                return Ok(match items.first() {
                    Some(Object::Reference(wanted)) => Self::DirectTarget {
                        wanted: *wanted,
                        found: None,
                    },
                    _ => Self::None,
                });
            }
            Object::Dictionary(action) => {
                if let Ok(Object::Name(subtype)) = action.get(b"S") {
                    if subtype.as_slice() != b"GoTo" {
                        return Ok(Self::None);
                    }
                    match action.get(b"D") {
                        Err(_) => return Ok(Self::None),
                        Ok(Object::Array(items)) => {
                            return Ok(match items.first() {
                                Some(Object::Reference(wanted)) => Self::DirectTarget {
                                    wanted: *wanted,
                                    found: None,
                                },
                                _ => Self::None,
                            });
                        }
                        Ok(_) => {}
                    }
                }
            }
            _ => {}
        }
        let mut ids = Vec::new();
        ids.try_reserve_exact(declared_page_count as usize)
            .map_err(|_| "Page-geometry table exceeds available memory")?;
        Ok(Self::Table(ids))
    }

    #[inline]
    fn record(&mut self, page_id: ObjectId, page_index: u32) {
        match self {
            Self::None => {}
            Self::DirectTarget { wanted, found } => {
                if page_id == *wanted && found.is_none() {
                    *found = Some(page_index);
                }
            }
            Self::Table(ids) => ids.push(page_id),
        }
    }

    fn lookup(&self, page_id: ObjectId) -> Option<u32> {
        match self {
            Self::None => None,
            Self::DirectTarget { wanted, found } => {
                (*wanted == page_id).then_some(*found).flatten()
            }
            Self::Table(ids) => ids
                .iter()
                .position(|&candidate| candidate == page_id)
                .and_then(|idx| u32::try_from(idx).ok()),
        }
    }
}

/// Reads exact opening page geometry and opening catalog fields in one indexed
/// pass and one page-tree walk, reusing a single bounded block cache over `bytes`.
/// Catalog subgraphs remain fallible so a damaged optional catalog entry never
/// prevents an otherwise readable PDF from opening.
pub(crate) fn read_opening_metadata<S: ByteSource>(bytes: S, len: u64) -> Result<Vec<u8>> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct OpeningMetadata {
        page_count: u32,
        pages: Vec<ExactPageGeometryEntry>,
        #[serde(skip_serializing_if = "Option::is_none")]
        catalog: Option<serde_json::Value>,
    }

    let map_open_error = |error| {
        damage_to_repair(classify_pdf_load_error(
            error,
            "Failed to parse PDF structure",
        ))
    };
    let cached = AlignedBlockCache::new(&bytes, len);
    let reader = crate::pdf_source::Reader::new(&cached, len).map_err(map_open_error)?;
    let index = reader.index().map_err(map_open_error)?;
    let mut target = crate::pdf_source::TargetedLoader::new(&reader, &index);
    if target
        .document
        .trailer
        .get(b"Encrypt")
        .is_ok_and(|value| !matches!(value, Object::Null))
    {
        return Err(domain_error(
            NativeErrorCode::Encrypted,
            "Encrypted PDFs are not supported by native page ops",
        ));
    }
    target.load_page_tree_all(true).map_err(map_open_error)?;
    let has_indexed_pages = target
        .document
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"Pages").ok())
        .is_some_and(|pages| match pages {
            Object::Reference(id) => crate::pdf_source::index_has_object(&index, *id),
            // A non-reference /Pages value inside a readable catalog is page-tree damage.
            _ => true,
        });
    let page_resolver = PageTreeResolver::with_both_ends(&target.document)
        .map_err(|error| {
            if error.downcast_ref::<crate::NativeError>().is_some() {
                error
            } else if has_indexed_pages {
                crate::types::page_tree_damaged(error)
            } else {
                crate::pdf_source::corrupt(format!("PDF has no pages: {error}"))
            }
        })
        .map_err(map_open_error)?;
    crate::pdf_source::check_page_count_ceiling(page_resolver.page_count() as usize)
        .map_err(map_open_error)?;
    let declared_page_count = page_resolver.page_count();
    if declared_page_count == 0 {
        return Err(domain_error(
            NativeErrorCode::CorruptXref,
            "PDF contains no pages",
        ));
    }

    let mut pages = Vec::new();
    pages
        .try_reserve_exact(declared_page_count as usize)
        .map_err(|_| "Page-geometry table exceeds available memory")?;
    let mut open_action_lookup =
        OpenActionPageLookup::for_catalog(target.document.catalog().ok(), declared_page_count)?;
    let mut page_number = 0_u32;
    let mut inheritance = PageTreeInheritanceStack::default();
    let mut geometry_cache = PageGeometryCache::default();
    page_resolver
        .for_each_page_id_with_ancestors_and_count(&target.document, |page_id, ancestors| {
            page_number = page_number
                .checked_add(1)
                .ok_or("Page-size page number overflow")?;
            if page_number > declared_page_count || pages.len() >= declared_page_count as usize {
                return Err(domain_error(
                    NativeErrorCode::CorruptXref,
                    format!(
                        "PDF page tree declared {declared_page_count} pages but contains more than {declared_page_count}"
                    ),
                ));
            }
            open_action_lookup.record(page_id, page_number - 1);
            let state = inheritance.page_state(&target.document, page_id, ancestors);
            let (_, _, page_view) =
                geometry_cache.resolve_page_boxes(&target.document, page_id, state)?;
            let rotation =
                geometry_cache.resolve_rotation(&target.document, page_id, state, false)?;
            let user_unit = resolve_page_user_unit(&target.document, page_id)?;
            pages.push(ExactPageGeometryEntry {
                page_number,
                x_points: page_view.x1,
                y_points: page_view.y1,
                width_points: page_view.width(),
                height_points: page_view.height(),
                rotation,
                user_unit,
                has_viewport: page_has_measurement_viewport(&target.document, page_id),
                mark: None,
            });
            Ok(())
        })
        .map_err(|error| {
            if error.is::<crate::NativeError>() {
                error
            } else {
                domain_error(NativeErrorCode::CorruptXref, error.to_string())
            }
        })?;

    let catalog = crate::pdf_source::load_opening_catalog_into_target(&mut target)
        .ok()
        .map(|()| {
            let mut map = serde_json::Map::new();
            let page_labels = match target
                .document
                .catalog()
                .and_then(|catalog| catalog.get(b"PageLabels"))
            {
                Ok(page_labels_object) => crate::catalog::read_page_label_ranges(
                    &target.document,
                    page_labels_object,
                    declared_page_count,
                ),
                Err(_) => Ok(Vec::new()),
            };
            match page_labels {
                Ok(ranges) => {
                    map.insert("pageLabels".to_string(), serde_json::json!(ranges));
                }
                Err(error) => {
                    map.insert("pageLabelsError".to_string(), error.to_string().into());
                }
            }
            match crate::catalog::read_pdf_opening_page_index_with_lookup(
                &target.document,
                declared_page_count,
                |id| Ok(open_action_lookup.lookup(id)),
            ) {
                Ok(page_index) => {
                    map.insert(
                        "openingPageIndex".to_string(),
                        serde_json::json!(page_index),
                    );
                }
                Err(error) => {
                    map.insert(
                        "openingPageIndexError".to_string(),
                        error.to_string().into(),
                    );
                }
            }
            if let Some(kind) = crate::conformance::catalog_xfa_form(&target.document) {
                map.insert("xfaForm".to_string(), kind.into());
            }
            match crate::file_request::catalog_extras(&target.document) {
                Ok((files, metadata)) => {
                    if files {
                        map.insert("hasAttachments".to_string(), true.into());
                    }
                    if metadata {
                        map.insert("hasMetadata".to_string(), true.into());
                    }
                }
                Err(_) => {
                    map.insert("extrasUnknown".to_string(), true.into());
                }
            }
            serde_json::Value::Object(map)
        });

    Ok(serde_json::to_vec(&OpeningMetadata {
        page_count: declared_page_count,
        pages,
        catalog,
    })?)
}

/// Streams the exact JSONL page-sizes sidecar (with or without dominant-image
/// raster analysis) from `bytes` into `write_chunk`. When `metadata_only` is
/// set, reads only the cross-reference index and page-tree geometry objects;
/// otherwise opens the full indexed graph and reads one page's content stream
/// at a time.
pub(crate) fn write_page_sizes_sidecar_to_sink<S: ByteSource>(
    bytes: S,
    len: u64,
    metadata_only: bool,
    mut write_chunk: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u32> {
    let source = if metadata_only {
        crate::load_page_geometry_source(bytes, len)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?
    } else {
        let source = SourcePdf::open_plaintext(bytes, len)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
        PageTreeResolver::with_both_ends(&source).map_err(crate::page_tree_damaged)?;
        source
    };
    let page_resolver = PageTreeResolver::new(&source)?;
    let declared_page_count = u64::from(page_resolver.page_count());
    if declared_page_count == 0 {
        return Err(domain_error(
            NativeErrorCode::CorruptXref,
            "PDF contains no pages",
        ));
    }
    let chunk_limit = PAGE_SIZES_SIDECAR_CHUNK_BYTES;
    let dominant_image_analysis = if metadata_only {
        DominantImageAnalysis::Unavailable
    } else {
        DominantImageAnalysis::Performed
    };
    let encoded_reachable = format!(
        "{declared_page_count:>width$}",
        width = PAGE_COUNT_FIELD_WIDTH
    );
    let header = format!(
        "{{\"format\":\"{PAGE_SIZES_SIDECAR_FORMAT}\",\"schemaVersion\":{PAGE_SIZES_SIDECAR_SCHEMA_VERSION},\"pageCount\":{declared_page_count},\"declaredPageCount\":{declared_page_count},\"reachablePageCount\":{encoded_reachable},\"chunkBytes\":{chunk_limit},\"dominantImageAnalysis\":\"{}\"}}\n",
        dominant_image_analysis.as_str(),
    );
    write_chunk(header.as_bytes())?;
    let mut chunk: Option<JsonlChunk> = None;
    let mut next_chunk_index = 0_u64;
    let mut page_number = 0_u32;
    let mut inheritance = PageTreeInheritanceStack::default();
    let mut geometry_cache = PageGeometryCache::default();
    let mut xobject_cache = PageXObjectCache::default();
    let reachable_page_count = page_resolver
        .for_each_page_id_with_ancestors_and_count(&source, |page_id, ancestors| {
            page_number = page_number
                .checked_add(1)
                .ok_or("Page-size page number overflow")?;
            if u64::from(page_number) > declared_page_count {
                return Err(domain_error(
                    NativeErrorCode::CorruptXref,
                    format!(
                        "PDF page tree declared {declared_page_count} pages but contains more than {declared_page_count}"
                    ),
                ));
            }
            let state = inheritance.page_state(&source, page_id, ancestors);
            let (media_box, crop_box, page_view) =
                geometry_cache.resolve_page_boxes(&source, page_id, state)?;
            let rotation = geometry_cache.resolve_rotation(&source, page_id, state, true)?;
            let poppler_rotation = state.poppler_rotation();
            let dominant_image = if metadata_only {
                None
            } else {
                let xobjects = xobject_cache
                    .resolve(
                        &source.document,
                        page_id,
                        ancestors,
                        state,
                        inheritance.ancestor_resources(),
                    )
                    .map_err(|error| reclassify_domain_error(error, NativeErrorCode::CorruptXref))?;
                dominant_full_page_image_with_xobjects(
                    &source.document,
                    page_id,
                    page_view,
                    &xobjects,
                    MAX_DECOMPRESSED_PDF_STREAM_BYTES,
                    |id, stream, max_bytes| source.with_bytes(id, stream, max_bytes),
                )?
            };
            let entry = page_size_entry_with_boxes(
                &source,
                page_number,
                page_id,
                rotation,
                poppler_rotation,
                media_box,
                crop_box,
                page_view,
                dominant_image,
            )?;
            let encoded_entry = serde_json::to_vec(&entry)?;
            if chunk.is_none() {
                chunk = Some(page_sizes_chunk(next_chunk_index, page_number));
            }
            if !chunk
                .as_mut()
                .unwrap()
                .try_push(&encoded_entry, chunk_limit)
            {
                if chunk.as_ref().is_some_and(|c| c.entry_count == 0) {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "Page-size entry exceeds the 4 MiB sidecar chunk limit",
                    ));
                }
                let finished = chunk.take().unwrap().finish();
                write_chunk(&finished)?;
                next_chunk_index = next_chunk_index
                    .checked_add(1)
                    .ok_or("Page-size sidecar chunk number overflow")?;
                chunk = Some(page_sizes_chunk(next_chunk_index, page_number));
                if !chunk
                    .as_mut()
                    .unwrap()
                    .try_push(&encoded_entry, chunk_limit)
                {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "Page-size entry exceeds the 4 MiB sidecar chunk limit",
                    ));
                }
            }
            Ok(())
        })
        .map_err(|error| {
            if error.is::<crate::NativeError>() {
                error
            } else {
                domain_error(NativeErrorCode::CorruptXref, error.to_string())
            }
        })?;
    if reachable_page_count != declared_page_count {
        return Err(domain_error(
            NativeErrorCode::CorruptXref,
            format!(
                "PDF page tree declared {declared_page_count} pages but contains {reachable_page_count}"
            ),
        ));
    }
    if let Some(last) = chunk.take() {
        if last.entry_count > 0 {
            write_chunk(&last.finish())?;
        }
    }
    Ok(u32::try_from(declared_page_count)?)
}

#[cfg(test)]
struct PageSizesSidecarWriter {
    output: AtomicOutput,
    chunk_limit: usize,
    chunk: Option<JsonlChunk>,
    next_chunk_index: u64,
    total_bytes: u64,
    declared_page_count: u64,
    reachable_page_count_offset: u64,
}

#[cfg(test)]
impl PageSizesSidecarWriter {
    #[cfg(test)]
    fn new(
        output_path: &Path,
        page_count: u64,
        chunk_limit: usize,
        dominant_image_analysis: DominantImageAnalysis,
    ) -> Result<Self> {
        if !(64..=PAGE_SIZES_SIDECAR_CHUNK_BYTES).contains(&chunk_limit) {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Page-size sidecar chunk limit must fit its JSON envelope and stay within 4 MiB",
            ));
        }
        let output = AtomicOutput::create(output_path)?;
        #[cfg(unix)]
        output
            .file()?
            .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        let mut writer = Self {
            output,
            chunk_limit,
            chunk: None,
            next_chunk_index: 0,
            total_bytes: 0,
            declared_page_count: page_count,
            reachable_page_count_offset: 0,
        };
        let header_prefix = format!(
            "{{\"format\":\"{PAGE_SIZES_SIDECAR_FORMAT}\",\"schemaVersion\":{PAGE_SIZES_SIDECAR_SCHEMA_VERSION},\"pageCount\":{page_count},\"declaredPageCount\":{page_count},\"reachablePageCount\":"
        );
        writer.reachable_page_count_offset = u64::try_from(header_prefix.len())?;
        let reachable_page_count_placeholder =
            format!("{:>width$}", 0, width = PAGE_COUNT_FIELD_WIDTH);
        let header_suffix = format!(
            ",\"chunkBytes\":{chunk_limit},\"dominantImageAnalysis\":\"{}\"}}\n",
            dominant_image_analysis.as_str(),
        );
        let mut header = header_prefix.into_bytes();
        header.extend_from_slice(reachable_page_count_placeholder.as_bytes());
        header.extend_from_slice(header_suffix.as_bytes());
        writer.write_bounded(&header)?;
        Ok(writer)
    }

    #[cfg(test)]
    fn push(&mut self, page_number: u32, entry: PageSizeEntry) -> Result<()> {
        let encoded_entry = serde_json::to_vec(&entry)?;
        if self.chunk.is_none() {
            self.chunk = Some(page_sizes_chunk(self.next_chunk_index, page_number));
        }
        if !self
            .chunk
            .as_mut()
            .expect("page-size sidecar chunk exists")
            .try_push(&encoded_entry, self.chunk_limit)
        {
            if self
                .chunk
                .as_ref()
                .is_some_and(|chunk| chunk.entry_count == 0)
            {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Page-size entry exceeds the 4 MiB sidecar chunk limit",
                ));
            }
            self.flush_chunk()?;
            self.chunk = Some(page_sizes_chunk(self.next_chunk_index, page_number));
            if !self
                .chunk
                .as_mut()
                .expect("page-size sidecar chunk exists")
                .try_push(&encoded_entry, self.chunk_limit)
            {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Page-size entry exceeds the 4 MiB sidecar chunk limit",
                ));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn flush_chunk(&mut self) -> Result<()> {
        let Some(chunk) = self.chunk.take() else {
            return Ok(());
        };
        if chunk.entry_count == 0 {
            return Ok(());
        }
        self.write_bounded(&chunk.finish())?;
        self.next_chunk_index = self
            .next_chunk_index
            .checked_add(1)
            .ok_or("Page-size sidecar chunk number overflow")?;
        Ok(())
    }

    #[cfg(test)]
    fn write_bounded(&mut self, bytes: &[u8]) -> Result<()> {
        let byte_count = u64::try_from(bytes.len())?;
        let next_total = self
            .total_bytes
            .checked_add(byte_count)
            .ok_or("Page-size sidecar byte count overflow")?;
        self.output.file_mut()?.write_all(bytes)?;
        self.total_bytes = next_total;
        Ok(())
    }

    #[cfg(test)]
    fn finish(mut self, reachable_page_count: u64) -> Result<()> {
        if reachable_page_count != self.declared_page_count {
            return Err(domain_error(
                NativeErrorCode::CorruptXref,
                format!(
                    "PDF page tree declared {} pages but contains {reachable_page_count}",
                    self.declared_page_count
                ),
            ));
        }
        self.flush_chunk()?;
        let encoded_reachable_page_count = format!(
            "{:>width$}",
            reachable_page_count,
            width = PAGE_COUNT_FIELD_WIDTH
        );
        if encoded_reachable_page_count.len() > PAGE_COUNT_FIELD_WIDTH {
            return Err("Page-size reachable page count exceeds the sidecar header width".into());
        }
        let output_offset = self.output.file()?.stream_position()?;
        self.output
            .file_mut()?
            .seek(SeekFrom::Start(self.reachable_page_count_offset))?;
        self.output
            .file_mut()?
            .write_all(encoded_reachable_page_count.as_bytes())?;
        self.output
            .file_mut()?
            .seek(SeekFrom::Start(output_offset))?;
        self.output.publish()?;
        Ok(())
    }
}

fn page_sizes_chunk(index: u64, first_page_number: u32) -> JsonlChunk {
    JsonlChunk::new(format!(
        "{{\"chunkIndex\":{index},\"firstPageNumber\":{first_page_number},\"pages\":["
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{page_tree_node_read_count, reset_page_tree_node_read_count};
    use lopdf::{dictionary, Stream};

    pub(crate) fn create_test_document() -> (Document, ObjectId) {
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        (document, page_id)
    }

    pub(crate) fn create_test_document_with_pages(page_count: usize) -> Document {
        assert!(page_count > 0);
        let mut document = Document::with_version("1.4");
        let pages_id = document.new_object_id();
        let page_ids = (0..page_count)
            .map(|_| {
                document.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                })
            })
            .collect::<Vec<_>>();
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => i64::try_from(page_count).unwrap(),
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        document
    }

    fn create_repeated_page_tree(page_count: usize) -> Document {
        assert!(page_count > 0);
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => Object::Array(vec![Object::Reference(page_id); page_count]),
                "Count" => i64::try_from(page_count).unwrap(),
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        document
    }

    struct NoDensePageIds<'a>(&'a Document);

    impl PdfObjectSource for NoDensePageIds<'_> {
        fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
            self.0.objects.get(&object_id)
        }

        fn page_ids(&self) -> std::collections::BTreeMap<u32, ObjectId> {
            panic!("page-size sidecar must not request a dense page map")
        }

        fn root_id(&self) -> Result<ObjectId> {
            Ok(self.0.trailer.get(b"Root")?.as_reference()?)
        }
    }

    #[test]
    fn collects_page_sizes_from_inherited_boxes() {
        let (mut document, page_id) = create_test_document();
        document.get_dictionary_mut(page_id).unwrap().set(
            "CropBox",
            vec![10.into(), 20.into(), 190.into(), 100.into()],
        );
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Rotate", 90);

        let output = collect_page_sizes(&document).unwrap();

        assert_eq!(output.pages.len(), 1);
        assert_eq!(output.pages[0].page_number, 1);
        assert_eq!(output.pages[0].x_points, 10.0);
        assert_eq!(output.pages[0].y_points, 20.0);
        assert_eq!(output.pages[0].width_points, 180.0);
        assert_eq!(output.pages[0].height_points, 80.0);
        assert_eq!(output.pages[0].width_inches, 2.5);
        assert!((output.pages[0].height_inches - (80.0 / 72.0)).abs() < 0.000_001);
        assert_eq!(output.pages[0].rotation, 90);
    }

    #[test]
    fn collects_structural_page_sizes_without_decoding_page_streams() {
        let (mut document, page_id) = create_test_document();
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Rotate", 270);

        let page_view = resolve_page_view(&document, page_id).unwrap();
        let rotation = resolve_page_rotation_with_ancestors(&document, page_id, None).unwrap();
        let poppler_rotation = resolve_poppler_page_rotation(&document, page_id, None);
        let output = page_size_entry(
            &document,
            1,
            page_id,
            rotation,
            poppler_rotation,
            page_view,
            None,
        )
        .unwrap();

        assert_eq!(output.width_points, 200.0);
        assert_eq!(output.height_points, 100.0);
        assert_eq!(output.rotation, 270);
        assert_eq!(output.poppler_rotation, Some(270));
        assert_eq!(output.dominant_image.map(|image| image.width_px), None);
    }

    #[test]
    fn reports_a_raster_that_covers_the_page() {
        let (mut document, page_id) = create_test_document();
        let image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1000,
                "Height" => 500,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            Vec::new(),
        ));
        let content_id = document.add_object(Stream::new(
            Dictionary::new(),
            b"q 200 0 0 100 0 0 cm /Scan Do Q".to_vec(),
        ));
        document.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            dictionary! {
                "XObject" => dictionary! {
                    "Scan" => image_id,
                },
            },
        );
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Contents", content_id);

        let output = collect_page_sizes(&document).unwrap();
        let page = &output.pages[0];

        assert_eq!(page.dominant_image.map(|image| image.width_px), Some(1000));
        assert_eq!(page.dominant_image.map(|image| image.height_px), Some(500));
        assert_eq!(
            page.dominant_image.map(|image| image.width_points),
            Some(200.0)
        );
        assert_eq!(
            page.dominant_image.map(|image| image.height_points),
            Some(100.0)
        );
    }

    #[test]
    fn ignores_a_raster_that_does_not_cover_the_page() {
        let (mut document, page_id) = create_test_document();
        let image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1000,
                "Height" => 500,
            },
            Vec::new(),
        ));
        let content_id = document.add_object(Stream::new(
            Dictionary::new(),
            b"q 100 0 0 50 0 0 cm /Thumbnail Do Q".to_vec(),
        ));
        document.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            dictionary! {
                "XObject" => dictionary! {
                    "Thumbnail" => image_id,
                },
            },
        );
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Contents", content_id);

        let output = collect_page_sizes(&document).unwrap();
        let page = &output.pages[0];

        assert_eq!(page.dominant_image.map(|image| image.width_px), None);
        assert_eq!(page.dominant_image.map(|image| image.height_px), None);
    }

    #[test]
    fn rejects_expanding_page_content_during_page_size_inspection() {
        let (mut document, page_id) = create_test_document();
        let image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
            },
            Vec::new(),
        ));
        let mut content = Stream::new(Dictionary::new(), vec![b' '; 1_024]);
        content.compress().unwrap();
        let content_id = document.add_object(content);
        document.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            dictionary! {
                "XObject" => dictionary! {
                    "Scan" => image_id,
                },
            },
        );
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Contents", content_id);
        let page_view = resolve_page_view(&document, page_id).unwrap();

        let error =
            dominant_full_page_image_with_limit(&document, page_id, page_view, 32, borrowed_stream)
                .unwrap_err();
        let native_error = error.downcast_ref::<crate::NativeError>().unwrap();
        assert_eq!(native_error.code, NativeErrorCode::TooLarge);
        assert!(native_error
            .message
            .contains("32-byte decompression ceiling"));
    }

    #[test]
    fn writes_high_page_count_geometry_in_bounded_chunks() {
        let document = create_test_document_with_pages(513);
        let output_path = std::env::temp_dir().join(format!(
            "evb-page-sizes-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        write_page_sizes_sidecar_with_chunk_limit(&document, &output_path, 1_024).unwrap();
        let output = fs::read_to_string(&output_path).unwrap();
        fs::remove_file(&output_path).unwrap();

        let mut lines = output.lines();
        let header: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(header["format"], PAGE_SIZES_SIDECAR_FORMAT);
        assert_eq!(header["schemaVersion"], PAGE_SIZES_SIDECAR_SCHEMA_VERSION);
        assert_eq!(header["pageCount"], 513);
        assert_eq!(header["declaredPageCount"], 513);
        assert_eq!(header["reachablePageCount"], 513);
        assert_eq!(header["chunkBytes"], 1_024);
        assert_eq!(header["dominantImageAnalysis"], "skipped");

        let mut expected_page = 1_u64;
        let mut chunk_count = 0;
        for (expected_chunk, line) in lines.enumerate() {
            assert!(line.len() <= 1_024);
            let chunk: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(chunk["chunkIndex"], u64::try_from(expected_chunk).unwrap());
            assert_eq!(chunk["firstPageNumber"], expected_page);
            let pages = chunk["pages"].as_array().unwrap();
            assert!(!pages.is_empty());
            for page in pages {
                assert_eq!(page["pageNumber"], expected_page);
                expected_page += 1;
            }
            chunk_count += 1;
        }
        assert!(chunk_count > 1);
        assert_eq!(expected_page, 514);
    }

    /// zlib's stored (uncompressed) form of `data`, which is larger than it.
    pub(crate) fn stored_zlib(data: &[u8]) -> Vec<u8> {
        let (mut a, mut b) = (1_u32, 0_u32);
        for byte in data {
            a = (a + u32::from(*byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        let len = data.len() as u16;
        let mut zlib = vec![0x78, 0x01, 0x01];
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(data);
        zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
        zlib
    }

    /// A 200 x 100 page that draws a 40 x 20 image over itself through
    /// `contents`, saved and read back through the indexed reader.
    fn image_page_source(contents: Vec<Stream>) -> (Vec<u8>, ObjectId) {
        let (mut document, page_id) = create_test_document();
        let image = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Width" => 40, "Height" => 20,
                "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
            },
            vec![0; 800],
        ));
        let contents = contents
            .into_iter()
            .map(|stream| Object::Reference(document.add_object(stream)))
            .collect::<Vec<_>>();
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "Im0" => image } },
        );
        page.set("Contents", contents);
        let bytes = crate::save_document_to_bytes(&mut document).unwrap();
        (bytes, page_id)
    }

    #[test]
    fn sidecar_header_reports_performed_dominant_image_analysis() {
        let (bytes, _) = image_page_source(vec![Stream::new(
            Dictionary::new(),
            b"q 200 0 0 100 0 0 cm /Im0 Do Q".to_vec(),
        )]);
        let output_path = std::env::temp_dir().join(format!(
            "evb-page-sizes-analysis-performed-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        let source = SourcePdf::open(&bytes[..], bytes.len() as u64).unwrap();
        write_page_sizes_sidecar_source(&source, &output_path).unwrap();
        let output = fs::read_to_string(&output_path).unwrap();
        fs::remove_file(&output_path).unwrap();
        let mut lines = output.lines();
        let header: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        let chunk: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();

        assert_eq!(header["declaredPageCount"], 1);
        assert_eq!(header["reachablePageCount"], 1);
        assert_eq!(header["dominantImageAnalysis"], "performed");
        // The page's content, which the source left unread, was read by range.
        let page = &chunk["pages"][0];
        assert_eq!(page["dominantImageWidthPx"], 40, "{output}");
        assert_eq!(page["dominantImageHeightPx"], 20, "{output}");
    }

    #[test]
    fn a_content_stream_larger_encoded_than_the_budget_it_decodes_within_is_read() {
        // 22 of 34 budget bytes go to the first stream and its newline; the
        // second decodes to 9 of the 12 left from 20 encoded bytes.
        let tail = b"/Im0 Do Q";
        let encoded = stored_zlib(tail);
        assert!(encoded.len() > 12);
        let (bytes, page_id) = image_page_source(vec![
            Stream::new(Dictionary::new(), b"q 200 0 0 100 0 0 cm\n".to_vec()),
            Stream::new(dictionary! { "Filter" => "FlateDecode" }, encoded),
        ]);
        let source = SourcePdf::open(&bytes[..], bytes.len() as u64).unwrap();
        let view = resolve_page_view(&source.document, page_id).unwrap();
        let image = dominant_full_page_image_with_limit(
            &source.document,
            page_id,
            view,
            34,
            |id, stream, max_bytes| source.with_bytes(id, stream, max_bytes),
        )
        .unwrap()
        .unwrap();
        assert_eq!((image.width_px, image.height_px), (40, 20));
    }

    #[test]
    fn sidecar_header_reports_unavailable_dominant_image_analysis_for_structural_input() {
        let (document, _) = create_test_document();
        let source = NoDensePageIds(&document);
        let output_path = std::env::temp_dir().join(format!(
            "evb-page-sizes-analysis-unavailable-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        write_page_sizes_sidecar(&source, &output_path).unwrap();
        let output = fs::read_to_string(&output_path).unwrap();
        fs::remove_file(&output_path).unwrap();
        let header: serde_json::Value =
            serde_json::from_str(output.lines().next().unwrap()).unwrap();

        assert_eq!(header["declaredPageCount"], 1);
        assert_eq!(header["reachablePageCount"], 1);
        assert_eq!(header["dominantImageAnalysis"], "unavailable");
    }

    #[test]
    fn rejects_a_page_size_sidecar_when_declared_count_differs_from_reachable_pages() {
        let (mut document, _) = create_test_document();
        let pages_id = document
            .root_id()
            .and_then(|root_id| document.get_dictionary(root_id).map_err(Into::into))
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_dictionary_mut(pages_id)
            .unwrap()
            .set("Count", 2);
        let output_path = std::env::temp_dir().join(format!(
            "evb-page-sizes-count-mismatch-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        let error = write_page_sizes_sidecar_with_chunk_limit(&document, &output_path, 1_024)
            .expect_err("mismatched page-tree counts must not publish a sidecar");

        assert!(error
            .to_string()
            .contains("PDF page tree declared 2 pages but contains 1"));
        assert!(!output_path.exists());
    }

    #[test]
    fn starts_streaming_a_million_page_sidecar_without_a_dense_page_map() {
        let document = create_repeated_page_tree(1_000_000);
        let source = NoDensePageIds(&document);
        let resolver = PageTreeResolver::new(&source).unwrap();
        let output_path = std::env::temp_dir().join(format!(
            "evb-page-sizes-million-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut entries = 0;

        reset_page_tree_node_read_count();
        let error = write_page_sizes_from_resolver(
            &source,
            &resolver,
            &output_path,
            1_024,
            DominantImageAnalysis::Skipped,
            |_, _, _| {
                entries += 1;
                Err::<PageSizeEntry, _>("stop after the first streamed page".into())
            },
        )
        .unwrap_err();

        assert_eq!(entries, 1);
        assert!(error.to_string().contains("first streamed page"));
        assert!(
            page_tree_node_read_count() < 100,
            "page-size sidecar resolved too many page-tree nodes before streaming: {}",
            page_tree_node_read_count()
        );
        let _ = fs::remove_file(output_path);
    }

    #[test]
    fn resolves_the_last_page_of_a_flat_million_page_tree_without_scanning_prior_pages() {
        let document = create_repeated_page_tree(1_000_000);
        let source = NoDensePageIds(&document);
        let resolver = PageTreeResolver::new(&source).unwrap();
        let catalog_id = document.root_id().unwrap();
        let root_pages_id = document
            .get_dictionary(catalog_id)
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        let expected_page_id = document
            .get_dictionary(root_pages_id)
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();

        reset_page_tree_node_read_count();
        assert_eq!(
            resolver.page_id(&source, 1_000_000).unwrap(),
            expected_page_id
        );
        assert!(
            page_tree_node_read_count() < 100,
            "last-page resolution scanned too many page-tree nodes: {}",
            page_tree_node_read_count()
        );
    }

    #[test]
    fn metadata_only_sidecar_to_sink_uses_page_geometry_source_and_matches_full_contract() {
        use std::cell::RefCell;

        struct GuardedSlice<'a> {
            bytes: &'a [u8],
            forbidden: (u64, u64),
            read_bytes: RefCell<u64>,
        }

        impl ByteSource for &GuardedSlice<'_> {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                let end = offset + buffer.len() as u64;
                assert!(
                    end <= self.forbidden.0 || offset >= self.forbidden.1,
                    "metadata-only sidecar read forbidden non-geometry payload [{offset}..{end})"
                );
                *self.read_bytes.borrow_mut() += buffer.len() as u64;
                buffer.copy_from_slice(&self.bytes[offset as usize..end as usize]);
                Ok(())
            }

            fn copy_range(
                &self,
                _offset: u64,
                _len: u64,
                _output: &mut impl Write,
            ) -> std::io::Result<()> {
                Err(std::io::Error::other(
                    "metadata-only sidecar must not copy stream ranges",
                ))
            }
        }

        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let marker = b"EVB_FORBIDDEN_METADATA_ONLY_CONTENT_STREAM_MARKER";
        let mut payload = Vec::with_capacity(2 * 1024 * 1024);
        payload.extend_from_slice(marker);
        payload.resize(2 * 1024 * 1024, b'Z');
        let image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 800,
                "Height" => 600,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            payload,
        ));
        let content_id = document.add_object(Stream::new(
            Dictionary::new(),
            b"q 500 0 0 700 0 0 cm /Scan Do Q".to_vec(),
        ));
        let page1_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 500.into(), 700.into()],
            "CropBox" => vec![10.into(), 20.into(), 410.into(), 620.into()],
            "Rotate" => 90,
            "UserUnit" => 2.0,
            "Resources" => dictionary! { "XObject" => dictionary! { "Scan" => image_id } },
            "Contents" => content_id,
        });
        let page2_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page1_id.into(), page2_id.into()],
                "Count" => 2,
            }),
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();

        let marker_pos = bytes
            .windows(marker.len())
            .position(|window| window == marker)
            .expect("stream payload must appear verbatim");
        let guarded = GuardedSlice {
            bytes: &bytes,
            forbidden: (
                (marker_pos + 128 * 1024) as u64,
                (marker_pos + 900 * 1024) as u64,
            ),
            read_bytes: RefCell::new(0),
        };
        let len = bytes.len() as u64;

        crate::pdf_source::reset_source_pdf_open_count();
        let mut metadata_out = Vec::new();
        let page_count = write_page_sizes_sidecar_to_sink(&guarded, len, true, |chunk| {
            metadata_out.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        assert_eq!(page_count, 2);
        assert_eq!(
            crate::pdf_source::source_pdf_open_count(),
            0,
            "metadata_only sidecar must use load_page_geometry_source rather than SourcePdf::open_plaintext"
        );
        assert!(*guarded.read_bytes.borrow() < len / 4);

        let lines: Vec<serde_json::Value> = std::str::from_utf8(&metadata_out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["format"], PAGE_SIZES_SIDECAR_FORMAT);
        assert_eq!(lines[0]["schemaVersion"], PAGE_SIZES_SIDECAR_SCHEMA_VERSION);
        assert_eq!(lines[0]["pageCount"], 2);
        assert_eq!(lines[0]["declaredPageCount"], 2);
        assert_eq!(lines[0]["reachablePageCount"], 2);
        assert_eq!(lines[0]["dominantImageAnalysis"], "unavailable");
        assert_eq!(lines[1]["chunkIndex"], 0);
        assert_eq!(lines[1]["firstPageNumber"], 1);
        assert_eq!(lines[1]["pages"][0]["xPoints"], 10.0);
        assert_eq!(lines[1]["pages"][0]["yPoints"], 20.0);
        assert_eq!(lines[1]["pages"][0]["widthPoints"], 400.0);
        assert_eq!(lines[1]["pages"][0]["heightPoints"], 600.0);
        assert_eq!(lines[1]["pages"][0]["rotation"], 90);
        assert_eq!(lines[1]["pages"][0]["userUnit"], 2.0);
        assert_eq!(lines[1]["pages"][0]["mediaWidthPoints"], 500.0);
        assert_eq!(lines[1]["pages"][0]["mediaHeightPoints"], 700.0);
        assert_eq!(lines[1]["pages"][0]["cropWidthPoints"], 400.0);
        assert_eq!(lines[1]["pages"][0]["cropHeightPoints"], 600.0);
        assert!(lines[1]["pages"][0].get("dominantImageWidthPx").is_none());
        assert_eq!(lines[1]["pages"][1]["widthPoints"], 612.0);
        assert_eq!(lines[1]["pages"][1]["heightPoints"], 792.0);

        // Non-metadata-only still opens full source and performs dominant image analysis.
        let mut full_out = Vec::new();
        let full_count = write_page_sizes_sidecar_to_sink(bytes.as_slice(), len, false, |chunk| {
            full_out.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        assert_eq!(full_count, 2);
        let full_lines: Vec<serde_json::Value> = std::str::from_utf8(&full_out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(full_lines[0]["dominantImageAnalysis"], "performed");
        assert_eq!(full_lines[1]["pages"][0]["dominantImageWidthPx"], 800);
        assert_eq!(full_lines[1]["pages"][0]["dominantImageHeightPx"], 600);
    }

    #[test]
    fn metadata_only_sidecar_to_sink_refuses_corrupt_xref_and_malformed_page_trees_equivalently() {
        let assert_same_code = |pdf_bytes: &[u8], expected: NativeErrorCode, label: &str| {
            let meta_err =
                write_page_sizes_sidecar_to_sink(pdf_bytes, pdf_bytes.len() as u64, true, |_| {
                    Ok(())
                })
                .expect_err(&format!("{label} must fail for metadata_only=true"));
            let full_err =
                write_page_sizes_sidecar_to_sink(pdf_bytes, pdf_bytes.len() as u64, false, |_| {
                    Ok(())
                })
                .expect_err(&format!("{label} must fail for metadata_only=false"));
            let meta_code = meta_err
                .downcast_ref::<crate::NativeError>()
                .unwrap_or_else(|| panic!("{label} metadata_only missing NativeError: {meta_err}"))
                .code;
            let full_code = full_err
                .downcast_ref::<crate::NativeError>()
                .unwrap_or_else(|| panic!("{label} full missing NativeError: {full_err}"))
                .code;
            assert_eq!(meta_code, expected, "{label} metadata_only code mismatch");
            assert_eq!(full_code, expected, "{label} full code mismatch");
        };

        // 1. Corrupt xref / invalid PDF bytes -> CorruptXref.
        assert_same_code(
            b"%PDF-1.7\ngarbage\n",
            NativeErrorCode::CorruptXref,
            "corrupt xref",
        );

        // 1b. Corrupt xref entry pointing a page-tree geometry object to the wrong object ID -> CorruptXref.
        let mut wrong_id_doc = Document::with_version("1.7");
        wrong_id_doc.reference_table.cross_reference_type =
            lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = wrong_id_doc.new_object_id();
        let media_box_id = wrong_id_doc.add_object(Object::Array(vec![
            0.into(),
            0.into(),
            200.into(),
            300.into(),
        ]));
        let page_id = wrong_id_doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => media_box_id,
        });
        wrong_id_doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = wrong_id_doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        wrong_id_doc.trailer.set("Root", catalog_id);
        let mut wrong_id_bytes = Vec::new();
        wrong_id_doc.save_to(&mut wrong_id_bytes).unwrap();
        let header = format!("{} 0 obj", media_box_id.0);
        let replacement = format!("{} 0 obj", media_box_id.0 + 7);
        assert_eq!(header.len(), replacement.len());
        let header_pos = wrong_id_bytes
            .windows(header.len())
            .position(|window| window == header.as_bytes())
            .expect("indirect MediaBox object header must exist");
        wrong_id_bytes[header_pos..header_pos + header.len()]
            .copy_from_slice(replacement.as_bytes());
        assert_same_code(
            &wrong_id_bytes,
            NativeErrorCode::CorruptXref,
            "xref entry pointing to mismatched geometry object ID",
        );

        // 2. Encrypted PDF -> Encrypted (refused from index).
        let mut encrypted_doc = create_test_document().0;
        let encrypt_id = encrypted_doc.add_object(dictionary! {
            "Filter" => "Standard",
            "V" => 2,
            "R" => 3,
            "Length" => 128,
            "P" => -4,
            "O" => Object::string_literal("01234567890123456789012345678901"),
            "U" => Object::string_literal("01234567890123456789012345678901"),
        });
        encrypted_doc.trailer.set("Encrypt", encrypt_id);
        let mut encrypted_bytes = Vec::new();
        encrypted_doc.save_to(&mut encrypted_bytes).unwrap();
        assert_same_code(
            &encrypted_bytes,
            NativeErrorCode::Encrypted,
            "encrypted PDF",
        );

        // 3. Empty page tree (/Pages exists with /Count 0) -> InvalidRequest (page_tree_damaged).
        let mut empty_tree = Document::with_version("1.7");
        let pages_id = empty_tree.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let catalog_id = empty_tree.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        empty_tree.trailer.set("Root", catalog_id);
        let mut empty_bytes = Vec::new();
        empty_tree.save_to(&mut empty_bytes).unwrap();
        assert_same_code(
            &empty_bytes,
            NativeErrorCode::InvalidRequest,
            "empty page tree",
        );

        // 4. Dangling /Pages reference (missing from xref) -> CorruptXref.
        let mut dangling = Document::with_version("1.7");
        let catalog_id = dangling.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference((999, 0)),
        });
        dangling.trailer.set("Root", catalog_id);
        let mut dangling_bytes = Vec::new();
        dangling.save_to(&mut dangling_bytes).unwrap();
        assert_same_code(
            &dangling_bytes,
            NativeErrorCode::CorruptXref,
            "dangling /Pages",
        );

        // 4b. Indexed /Pages object of the wrong type (integer instead of dict) -> InvalidRequest.
        let mut wrong_type_pages = Document::with_version("1.7");
        let not_a_dict_id = wrong_type_pages.add_object(Object::Integer(42));
        let catalog_id = wrong_type_pages.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => not_a_dict_id,
        });
        wrong_type_pages.trailer.set("Root", catalog_id);
        let mut wrong_type_bytes = Vec::new();
        wrong_type_pages.save_to(&mut wrong_type_bytes).unwrap();
        let wrong_type_err = write_page_sizes_sidecar_to_sink(
            wrong_type_bytes.as_slice(),
            wrong_type_bytes.len() as u64,
            true,
            |_| Ok(()),
        )
        .expect_err("wrong-type indexed /Pages must fail");
        assert_eq!(
            wrong_type_err
                .downcast_ref::<crate::NativeError>()
                .map(|error| error.code),
            Some(NativeErrorCode::InvalidRequest)
        );

        // 5. Shared /Kids DAG exceeding /Count -> CorruptXref immediately.
        let mut dag = Document::with_version("1.7");
        let leaf_id = dag.add_object(dictionary! {
            "Type" => "Page",
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
        });
        let mut child_id = leaf_id;
        for _ in 0..25 {
            let node_id = dag.new_object_id();
            dag.objects.insert(
                node_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![child_id.into(), child_id.into()],
                    "Count" => 1,
                }),
            );
            child_id = node_id;
        }
        let catalog_id = dag.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => child_id,
        });
        dag.trailer.set("Root", catalog_id);
        let mut dag_bytes = Vec::new();
        dag.save_to(&mut dag_bytes).unwrap();
        assert_same_code(&dag_bytes, NativeErrorCode::CorruptXref, "shared-kids DAG");

        // 6. Fewer reachable leaves than declared /Count (both ends valid, middle branch empty) -> CorruptXref.
        let mut short_doc = Document::with_version("1.7");
        let root_pages = short_doc.new_object_id();
        let left_page = short_doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
        });
        let empty_middle = short_doc.add_object(dictionary! {
            "Type" => "Pages",
            "Parent" => root_pages,
            "Kids" => Vec::<Object>::new(),
            "Count" => 1,
        });
        let right_page = short_doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
        });
        short_doc.objects.insert(
            root_pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![left_page.into(), empty_middle.into(), right_page.into()],
                "Count" => 3,
            }),
        );
        let catalog_id = short_doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages,
        });
        short_doc.trailer.set("Root", catalog_id);
        let mut short_bytes = Vec::new();
        short_doc.save_to(&mut short_bytes).unwrap();
        assert_same_code(
            &short_bytes,
            NativeErrorCode::CorruptXref,
            "declared count exceeds reachable pages",
        );
    }

    #[test]
    fn nested_form_xobject_full_page_image_reports_dominant_dimensions() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1262,
                "Height" => 1036,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 16],
        ));
        let inner_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 1262.into(), 1036.into()],
                "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Im0" => image_id },
                },
            },
            b"q 1262 0 0 1036 0 0 cm /Im0 Do Q".to_vec(),
        ));
        let empty_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            },
            Vec::new(),
        ));
        let outer_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 1262.into(), 1036.into()],
                "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! {
                        "Fx0" => inner_form_id,
                        "Fx1" => empty_form_id,
                    },
                },
            },
            b"q 1 0 0 1 0 0 cm /Fx0 Do Q q 1 0 0 1 630.5 517.5 cm /Fx1 Do Q".to_vec(),
        ));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 1 0 0 1 0 0 cm /Fx0 Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 1262.into(), 1036.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Fx0" => outer_form_id },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let output = collect_page_sizes(&doc).unwrap();
        let entry = &output.pages[0];
        let json = serde_json::to_value(entry).unwrap();
        assert_eq!(json["dominantImageWidthPx"], 1262);
        assert_eq!(json["dominantImageHeightPx"], 1036);
        assert_eq!(json["dominantImageWidthPoints"], 1262.0);
        assert_eq!(json["dominantImageHeightPoints"], 1036.0);
        assert_eq!(json["allImagesPageAligned"], false);
    }

    #[test]
    fn clipped_small_form_xobject_does_not_win_dominant_dpi() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let full_scan_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1200,
                "Height" => 1600,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 16],
        ));
        let clipped_hires_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 4000,
                "Height" => 5000,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 16],
        ));
        let small_clipped_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 60.into(), 80.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImHi" => clipped_hires_id },
                },
            },
            b"q 600 0 0 800 0 0 cm /ImHi Do Q".to_vec(),
        ));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 600 0 0 800 0 0 cm /ImScan Do Q q 1 0 0 1 0 0 cm /SmallForm Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! {
                    "ImScan" => full_scan_id,
                    "SmallForm" => small_clipped_form_id,
                },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let output = collect_page_sizes(&doc).unwrap();
        let json = serde_json::to_value(&output.pages[0]).unwrap();
        assert_eq!(json["dominantImageWidthPx"], 1200);
        assert_eq!(json["dominantImageHeightPx"], 1600);
    }

    #[test]
    fn nested_form_without_resources_inherits_page_xobjects() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let image_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1000,
                "Height" => 1400,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 16],
        ));
        let inner_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            },
            b"q 600 0 0 800 0 0 cm /Im Do Q".to_vec(),
        ));
        let outer_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Inner" => inner_form_id },
                },
            },
            b"q 1 0 0 1 0 0 cm /Inner Do Q".to_vec(),
        ));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 1 0 0 1 0 0 cm /Outer Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! {
                    "Im" => image_id,
                    "Outer" => outer_form_id,
                },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let output = collect_page_sizes(&doc).unwrap();
        let json = serde_json::to_value(&output.pages[0]).unwrap();
        assert_eq!(json["dominantImageWidthPx"], 1000);
        assert_eq!(json["dominantImageHeightPx"], 1400);
    }

    fn assert_single_pass_matches_oracle(doc: &Document, label: &str) {
        let resolver = PageTreeResolver::new(doc).unwrap();
        let mut stack = PageTreeInheritanceStack::default();
        let mut geom_cache = PageGeometryCache::default();
        let mut xobj_cache = PageXObjectCache::default();
        let map = crate::page_geometry::PageTreeInheritedMap::build(doc).unwrap();
        let mut mat_cache = PageGeometryCache::default();

        resolver
            .for_each_page_id_with_ancestors_and_count(doc, |page_id, ancestors| {
                let state = stack.page_state(doc, page_id, ancestors);

                let got_boxes = geom_cache.resolve_page_boxes(doc, page_id, state);
                let exp_media = resolve_inherited_box(doc, page_id, b"MediaBox");
                match (got_boxes, exp_media) {
                    (Ok((m, c, v)), Ok(em)) => {
                        let ec = resolve_inherited_box(doc, page_id, b"CropBox")
                            .ok()
                            .and_then(|crop| intersect_rect(crop, em));
                        let ev = ec.unwrap_or(em);
                        assert!(
                            crate::pdf_rects_equal(m, em)
                                && crate::pdf_rects_equal(v, ev)
                                && c.is_some() == ec.is_some()
                                && c.zip(ec).is_none_or(|(a, b)| crate::pdf_rects_equal(a, b)),
                            "{label}: box mismatch on {page_id:?}"
                        );
                    }
                    (Err(_), Err(_)) => {}
                    (g, e) => panic!(
                        "{label}: box err mismatch on {page_id:?}: {} vs {}",
                        g.is_ok(),
                        e.is_ok()
                    ),
                }

                for use_anc in [false, true] {
                    let got_rot = geom_cache.resolve_rotation(doc, page_id, state, use_anc);
                    let exp_rot = resolve_page_rotation_with_ancestors(
                        doc,
                        page_id,
                        use_anc.then_some(ancestors),
                    );
                    assert_eq!(
                        got_rot.ok(),
                        exp_rot.ok(),
                        "{label}: rot(anc={use_anc}) mismatch on {page_id:?}"
                    );
                }

                assert_eq!(
                    state.poppler_rotation(),
                    resolve_poppler_page_rotation(doc, page_id, Some(ancestors)),
                    "{label}: poppler rotation mismatch on {page_id:?}"
                );

                assert_eq!(
                    state
                        .inherited_owner_for(doc, page_id, b"Resources", false)
                        .ok(),
                    crate::page_geometry::inherited_owner(doc, page_id, b"Resources", None).ok(),
                    "{label}: resources owner mismatch on {page_id:?}"
                );

                if state.parent_matches_ancestors && ancestors.len() < crate::PAGE_TREE_DEPTH_LIMIT
                {
                    let mut single_pass_resources: Vec<&Dictionary> = stack
                        .ancestor_resources()
                        .iter()
                        .filter_map(|source| source.dictionary(doc))
                        .collect();
                    if let Ok(page_dict) = doc.get_dictionary(page_id) {
                        match page_dict.get(b"Resources") {
                            Ok(Object::Reference(id)) => {
                                if let Ok(dict) = doc.get_dictionary(*id) {
                                    single_pass_resources.push(dict);
                                }
                            }
                            Ok(Object::Dictionary(dict)) => single_pass_resources.push(dict),
                            _ => {}
                        }
                    }
                    single_pass_resources.reverse();
                    let collected =
                        crate::collect_page_resources(doc, page_id).unwrap_or_else(|err| {
                            panic!("{label}: collect_page_resources failed: {err}")
                        });
                    assert_eq!(
                        single_pass_resources, collected,
                        "{label}: resource chain mismatch on {page_id:?}"
                    );
                }

                let got_xobj =
                    xobj_cache.resolve(doc, page_id, ancestors, state, stack.ancestor_resources());
                let exp_xobj = page_xobjects(doc, page_id);
                match (got_xobj, exp_xobj) {
                    (Ok(g), Ok(e)) => {
                        assert_eq!(
                            g.len(),
                            e.len(),
                            "{label}: xobj len mismatch on {page_id:?}"
                        );
                        for (k, ev) in &e {
                            match (g.get(k), ev) {
                                (Some(PageXObject::Image(w1, h1)), PageXObject::Image(w2, h2)) => {
                                    assert_eq!((w1, h1), (w2, h2), "{label}: image xobj mismatch");
                                }
                                (Some(PageXObject::Form(f1)), PageXObject::Form(f2)) => {
                                    assert_eq!(f1, f2, "{label}: form xobj mismatch");
                                }
                                _ => panic!("{label}: xobj variant mismatch for {k:?}"),
                            }
                        }
                    }
                    (Err(_), Err(_)) => {}
                    (g, e) => panic!(
                        "{label}: xobj err mismatch on {page_id:?}: {} vs {}",
                        g.is_ok(),
                        e.is_ok()
                    ),
                }

                let mut got_page = doc.get_dictionary(page_id)?.clone();
                let mut exp_page = got_page.clone();
                let gr =
                    map.materialize_page_properties(doc, page_id, &mut got_page, &mut mat_cache);
                let er =
                    crate::materialize_inherited_page_properties(doc, page_id, &mut exp_page, None);
                assert_eq!(gr.is_ok(), er.is_ok(), "{label}: materialize err mismatch");
                if gr.is_ok() {
                    assert_eq!(
                        got_page, exp_page,
                        "{label}: materialized dict mismatch on {page_id:?}"
                    );
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn single_pass_inheritance_matches_oracle_on_deep_overrides_nulls_and_broken_parent() {
        let mut doc = Document::with_version("1.7");
        let img_a = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => 100, "Height" => 200 },
            vec![0; 4],
        ));
        let img_b = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => 300, "Height" => 400 },
            vec![0; 4],
        ));
        let res_root = doc.add_object(dictionary! { "XObject" => dictionary! { "Im0" => img_a } });
        let res_mid = doc.add_object(dictionary! { "XObject" => dictionary! { "Im0" => img_b } });

        let root_id = doc.new_object_id();
        let mut chain = vec![root_id];
        for _ in 1..95 {
            chain.push(doc.new_object_id());
        }
        let leaf_a = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => *chain.last().unwrap(),
            "CropBox" => Object::Null,
            "Resources" => Object::Reference((99999, 0)),
        });
        let leaf_b = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_id, // intentionally disagrees with its immediate /Kids parent
            "Rotate" => Object::Real(270.0),
        });
        let leaf_c = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => *chain.last().unwrap(),
            "MediaBox" => vec![0.into(), 0.into(), 0.into(), 0.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "ImDirect" => img_a } },
        });
        for i in 0..chain.len() {
            let mut d = dictionary! { "Type" => "Pages", "Count" => 3 };
            if i == 0 {
                d.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
                d.set(
                    "CropBox",
                    vec![10.into(), 20.into(), 600.into(), 780.into()],
                );
                d.set("Rotate", 90);
                d.set("Resources", res_root);
            } else {
                d.set("Parent", chain[i - 1]);
            }
            if i == 30 {
                d.set("Rotate", Object::Real(180.0)); // Poppler ignores Real, EVB honors 180
                d.set(
                    "Resources",
                    dictionary! { "XObject" => dictionary! { "ImMid" => img_a } },
                );
            }
            if i == 60 {
                d.set("Resources", res_mid); // overrides earlier direct and indirect levels nearest-first
            }
            if i + 1 < chain.len() {
                d.set("Kids", vec![chain[i + 1].into()]);
            } else {
                d.set("Kids", vec![leaf_a.into(), leaf_b.into(), leaf_c.into()]);
            }
            doc.objects.insert(chain[i], Object::Dictionary(d));
        }
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_id });
        doc.trailer.set("Root", catalog_id);

        assert_single_pass_matches_oracle(&doc, "synthetic-deep-overrides");

        // Verify linear O(pages + depth) dictionary reads on a 100-deep, 100-page tree.
        struct CountingSource<'a>(&'a Document, std::cell::Cell<usize>);
        impl PdfObjectSource for CountingSource<'_> {
            fn root_id(&self) -> Result<ObjectId> {
                self.0.root_id()
            }
            fn stored_object(&self, id: ObjectId) -> Option<&Object> {
                self.1.set(self.1.get() + 1);
                self.0.stored_object(id)
            }
            fn dictionary(&self, id: ObjectId) -> Result<&Dictionary> {
                self.1.set(self.1.get() + 1);
                self.0.dictionary(id)
            }
            fn page_ids(&self) -> std::collections::BTreeMap<u32, ObjectId> {
                self.0.page_ids()
            }
        }
        let mut deep = Document::with_version("1.7");
        let root_id = deep.new_object_id();
        let mut nodes = vec![root_id];
        for _ in 1..100 {
            nodes.push(deep.new_object_id());
        }
        let leaf_parent = *nodes.last().unwrap();
        let mut kids = Vec::new();
        for _ in 0..100 {
            let p = deep.add_object(dictionary! { "Type" => "Page", "Parent" => leaf_parent });
            kids.push(p.into());
        }
        for i in 0..nodes.len() {
            let mut d = dictionary! { "Type" => "Pages", "Count" => 100 };
            if i == 0 {
                d.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
                d.set("Rotate", 90);
            } else {
                d.set("Parent", nodes[i - 1]);
            }
            d.set(
                "Kids",
                if i + 1 < nodes.len() {
                    vec![nodes[i + 1].into()]
                } else {
                    kids.clone()
                },
            );
            deep.objects.insert(nodes[i], Object::Dictionary(d));
        }
        let catalog_id = deep.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_id });
        deep.trailer.set("Root", catalog_id);

        let counted = CountingSource(&deep, std::cell::Cell::new(0));
        let resolver = PageTreeResolver::new(&counted).unwrap();
        let mut stack = PageTreeInheritanceStack::default();
        let mut cache = PageGeometryCache::default();
        let mut seen = 0usize;
        resolver
            .for_each_page_id_with_ancestors_and_count(&counted, |page_id, ancestors| {
                let state = stack.page_state(&counted, page_id, ancestors);
                let (media, _, _) = cache.resolve_page_boxes(&counted, page_id, state)?;
                let rot = cache.resolve_rotation(&counted, page_id, state, true)?;
                assert_eq!(media.width(), 612.0);
                assert_eq!(rot, 90);
                assert_eq!(state.poppler_rotation(), Some(90));
                seen += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, 100);
        // O(pages * depth) previously needed >30,000 reads; single-pass needs ~600.
        assert!(
            counted.1.get() < 2_000,
            "single-pass inheritance read too many page-tree objects: {}",
            counted.1.get()
        );
    }

    #[test]
    fn single_pass_inheritance_matches_oracle_across_all_public_fixtures() {
        fn collect_pdfs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect_pdfs(&path, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("pdf") {
                    out.push(path);
                }
            }
        }
        let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let mut pdfs = Vec::new();
        collect_pdfs(&fixtures_dir, &mut pdfs);
        pdfs.sort();
        assert!(
            pdfs.len() >= 60,
            "expected at least 60 public PDF fixtures, found {}",
            pdfs.len()
        );

        let mut verified = 0usize;
        for path in &pdfs {
            let Ok(doc) = Document::load(path) else {
                continue;
            };
            if doc.is_encrypted() {
                continue;
            }
            let Ok(resolver) = PageTreeResolver::new(&doc) else {
                continue;
            };
            if crate::page_geometry::PageTreeInheritedMap::build(&doc).is_err() {
                assert!(
                    resolver
                        .for_each_page_id_with_ancestors_and_count(&doc, |_, _| Ok(()))
                        .is_err(),
                    "{}: inherited map failed on a walkable page tree",
                    path.display()
                );
                continue;
            }
            assert_single_pass_matches_oracle(&doc, &path.display().to_string());
            verified += 1;
        }
        assert!(
            verified >= 50,
            "expected at least 50 readable public PDF fixtures verified, got {verified}/{}",
            pdfs.len()
        );
    }

    #[test]
    fn single_pass_resources_match_collect_page_resources_across_mixed_levels() {
        let mut doc = Document::with_version("1.7");
        let add_image = |doc: &mut Document, side: i64| {
            doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => side,
                    "Height" => side,
                    "ColorSpace" => "DeviceGray",
                    "BitsPerComponent" => 8,
                },
                vec![128u8; (side * side) as usize],
            ))
        };
        let img_root = add_image(&mut doc, 10);
        let img_l1 = add_image(&mut doc, 20);
        let img_l2 = add_image(&mut doc, 30);
        let img_l3 = add_image(&mut doc, 40);
        let img_page_d = add_image(&mut doc, 50);
        let img_page_i = add_image(&mut doc, 60);
        let img_sub_b = add_image(&mut doc, 70);
        let img_branch_c = add_image(&mut doc, 80);

        let draw = |doc: &mut Document, name: &str| {
            doc.add_object(Stream::new(
                Dictionary::new(),
                format!("q 612 0 0 792 0 0 cm /{name} Do Q").into_bytes(),
            ))
        };
        let draw_shared = draw(&mut doc, "ImShared");
        let draw_l1 = draw(&mut doc, "ImL1");
        let draw_l2 = draw(&mut doc, "ImL2");

        // Alternating indirect -> direct -> indirect -> direct ancestor levels,
        // plus sibling branches to verify stack truncation and cache invalidation.
        let res_root = doc.add_object(dictionary! {
            "XObject" => dictionary! { "ImShared" => img_root, "ImRoot" => img_root },
        });
        let res_l2 = doc.add_object(dictionary! {
            "XObject" => dictionary! { "ImShared" => img_l2, "ImL2" => img_l2 },
        });
        let res_page_i = doc.add_object(dictionary! {
            "XObject" => dictionary! { "ImShared" => img_page_i, "ImPageI" => img_page_i },
        });
        let res_branch_c = doc.add_object(dictionary! {
            "XObject" => dictionary! { "ImC" => img_branch_c },
        });

        let root_id = doc.new_object_id();
        let branch_a = doc.new_object_id();
        let sub_a = doc.new_object_id();
        let sub_a2 = doc.new_object_id();
        let sub_b = doc.new_object_id();
        let branch_c = doc.new_object_id();

        let p_inherit_shared = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_a2,
            "Contents" => draw_shared,
        });
        let p_inherit_l1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_a2,
            "Contents" => draw_l1,
        });
        let p_direct = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_a2,
            "Contents" => draw_shared,
            "Resources" => dictionary! {
                "XObject" => dictionary! { "ImShared" => img_page_d, "ImPageD" => img_page_d },
            },
        });
        let p_indirect = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_a2,
            "Contents" => draw_shared,
            "Resources" => res_page_i,
        });
        let p_dangling = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_a2,
            "Contents" => draw_l2,
            "Resources" => Object::Reference((99999, 0)),
        });
        let p_sub_b_1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_b,
            "Contents" => draw_shared,
        });
        let p_sub_b_2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_b,
            "Contents" => draw_l1,
        });
        let p_branch_c = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => branch_c,
            "Contents" => draw_shared,
        });

        doc.objects.insert(
            sub_a2,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => sub_a,
                "Count" => 5,
                "Kids" => vec![
                    p_inherit_shared.into(),
                    p_inherit_l1.into(),
                    p_direct.into(),
                    p_indirect.into(),
                    p_dangling.into(),
                ],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImL3" => img_l3 },
                },
            }),
        );
        doc.objects.insert(
            sub_a,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => branch_a,
                "Count" => 5,
                "Kids" => vec![sub_a2.into()],
                "Resources" => res_l2,
            }),
        );
        doc.objects.insert(
            sub_b,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => branch_a,
                "Count" => 2,
                "Kids" => vec![p_sub_b_1.into(), p_sub_b_2.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImShared" => img_sub_b, "ImSubB" => img_sub_b },
                },
            }),
        );
        doc.objects.insert(
            branch_a,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Count" => 7,
                "Kids" => vec![sub_a.into(), sub_b.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImShared" => img_l1, "ImL1" => img_l1 },
                },
            }),
        );
        doc.objects.insert(
            branch_c,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Parent" => root_id,
                "Count" => 1,
                "Kids" => vec![p_branch_c.into()],
                "Resources" => res_branch_c,
            }),
        );
        doc.objects.insert(
            root_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Count" => 8,
                "Kids" => vec![branch_a.into(), branch_c.into()],
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => res_root,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_id });
        doc.trailer.set("Root", catalog_id);

        assert_single_pass_matches_oracle(&doc, "mixed-direct-indirect-levels");

        // Confirm observable dominant image sizes reflect nearest-first mixed
        // inheritance without losing earlier direct ancestor resources.
        let sizes = collect_page_sizes(&doc).unwrap();
        let widths: Vec<u64> = sizes
            .pages
            .iter()
            .map(|entry| {
                serde_json::to_value(entry).unwrap()["dominantImageWidthPx"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        assert_eq!(widths, vec![30, 20, 50, 60, 30, 70, 20, 10]);

        // Deep mixed direct + indirect trees past the legacy 99-level boundary
        // (160 and 255) stay on the single-pass fast path and match the oracle,
        // while depth 256 rejects identically at PAGE_TREE_DEPTH_LIMIT.
        for depth in [160usize, 255] {
            let mut deep = Document::with_version("1.7");
            let im0 = add_image(&mut deep, 12);
            let im1 = add_image(&mut deep, 24);
            let im2 = add_image(&mut deep, 36);
            let im3 = add_image(&mut deep, 48);
            let res0 = deep.add_object(dictionary! {
                "XObject" => dictionary! { "ImShared" => im0, "Im0" => im0 },
            });
            let res2 = deep.add_object(dictionary! {
                "XObject" => dictionary! { "ImShared" => im2, "Im2" => im2 },
            });
            let res_leaf = deep.add_object(dictionary! {
                "XObject" => dictionary! { "ImLeaf" => im3 },
            });
            let draw_l1 = draw(&mut deep, "Im1");
            let draw_shared = draw(&mut deep, "ImShared");

            let nodes: Vec<ObjectId> = (0..depth).map(|_| deep.new_object_id()).collect();
            let leaf_parent = *nodes.last().unwrap();
            let p1 = deep.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => leaf_parent,
                "Contents" => draw_l1,
            });
            let p2 = deep.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => leaf_parent,
                "Contents" => draw_shared,
                "Resources" => res_leaf,
            });
            let p3 = deep.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => leaf_parent,
                "Contents" => draw_shared,
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImShared" => im3 },
                },
            });
            for i in 0..depth {
                let mut dict = dictionary! {
                    "Type" => "Pages",
                    "Count" => 3,
                    "Kids" => if i + 1 < depth {
                        vec![nodes[i + 1].into()]
                    } else {
                        vec![p1.into(), p2.into(), p3.into()]
                    },
                };
                if i == 0 {
                    dict.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
                    dict.set("Resources", res0);
                } else {
                    dict.set("Parent", nodes[i - 1]);
                }
                if i == 40 {
                    dict.set(
                        "Resources",
                        dictionary! { "XObject" => dictionary! { "ImShared" => im1, "Im1" => im1 } },
                    );
                } else if i == 100 {
                    dict.set("Resources", res2);
                } else if i == 140 {
                    dict.set(
                        "Resources",
                        dictionary! { "XObject" => dictionary! { "ImDirectDeep" => im3 } },
                    );
                }
                deep.objects.insert(nodes[i], Object::Dictionary(dict));
            }
            let cat = deep.add_object(dictionary! { "Type" => "Catalog", "Pages" => nodes[0] });
            deep.trailer.set("Root", cat);

            assert_single_pass_matches_oracle(&deep, &format!("mixed-deep-{depth}"));
            let deep_sizes = collect_page_sizes(&deep).unwrap();
            let deep_widths: Vec<u64> = deep_sizes
                .pages
                .iter()
                .map(|entry| {
                    serde_json::to_value(entry).unwrap()["dominantImageWidthPx"]
                        .as_u64()
                        .unwrap()
                })
                .collect();
            assert_eq!(deep_widths, vec![24, 36, 48], "depth {depth}");
        }

        // Depth 256 (256 ancestor /Pages nodes + leaf = 257 > PAGE_TREE_DEPTH_LIMIT)
        // must fail identically in single-pass resolve and page_xobjects.
        let mut too_deep = Document::with_version("1.7");
        let nodes: Vec<ObjectId> = (0..crate::PAGE_TREE_DEPTH_LIMIT)
            .map(|_| too_deep.new_object_id())
            .collect();
        let leaf_parent = *nodes.last().unwrap();
        let leaf = too_deep.add_object(dictionary! { "Type" => "Page", "Parent" => leaf_parent });
        for i in 0..nodes.len() {
            let mut dict = dictionary! {
                "Type" => "Pages",
                "Count" => 1,
                "Kids" => if i + 1 < nodes.len() {
                    vec![nodes[i + 1].into()]
                } else {
                    vec![leaf.into()]
                },
            };
            if i > 0 {
                dict.set("Parent", nodes[i - 1]);
            }
            too_deep.objects.insert(nodes[i], Object::Dictionary(dict));
        }
        let mut stack = PageTreeInheritanceStack::default();
        let mut xobj_cache = PageXObjectCache::default();
        let state = stack.page_state(&too_deep, leaf, &nodes);
        assert!(xobj_cache
            .resolve(&too_deep, leaf, &nodes, state, stack.ancestor_resources())
            .is_err());
        assert!(page_xobjects(&too_deep, leaf).is_err());
    }
}
