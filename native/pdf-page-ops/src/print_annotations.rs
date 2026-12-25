//! Flatten printable annotations at sheet level above the page Form XObject.

use super::*;
use crate::split_pages::PdfMatrix;

#[path = "print_appearances.rs"]
mod appearances;
#[cfg(test)]
pub(super) use appearances::write_print_appearances_path;
pub(crate) use appearances::write_print_appearances_to_source;
use appearances::{annotation_normal_appearance, normal_appearance_object};
pub(super) use appearances::{materialize_print_appearances_for_layout, PrintFonts, WidgetMode};

/// Standard ISO 32000-1 Table 169 subtypes plus ISO 32000-2 subtypes the
/// viewer recognizes. `Invisible` (bit 1) applies only to unknown subtypes.
pub(super) fn is_known_annotation_subtype(subtype: &[u8]) -> bool {
    matches!(
        subtype,
        b"Text"
            | b"Link"
            | b"FreeText"
            | b"Line"
            | b"Square"
            | b"Circle"
            | b"Polygon"
            | b"PolyLine"
            | b"Highlight"
            | b"Underline"
            | b"Squiggly"
            | b"StrikeOut"
            | b"Stamp"
            | b"Caret"
            | b"Ink"
            | b"Popup"
            | b"FileAttachment"
            | b"Sound"
            | b"Movie"
            | b"Widget"
            | b"Screen"
            | b"PrinterMark"
            | b"TrapNet"
            | b"Watermark"
            | b"3D"
            | b"Redact"
            | b"RichMedia"
            | b"Projection"
    )
}

pub(super) fn resolved_subtype<'a>(
    document: &'a impl PdfObjectSource,
    annotation: &'a Dictionary,
) -> Option<&'a [u8]> {
    document
        .resolved(annotation.get(b"Subtype").ok()?)
        .ok()?
        .as_name()
        .ok()
}

/// Shared optional `/Annots` reader for print materialization, flattening, and
/// Auto font discovery. Missing key, explicit/resolved `null`, and missing
/// indirect objects (`ObjectNotFound`) return `Ok(None)`; wrong types, cycles,
/// depth limits, and real read/I/O errors propagate.
pub(super) fn read_optional_page_annots<'a>(
    document: &'a Document,
    page: &'a Dictionary,
) -> Result<Option<(Option<ObjectId>, &'a [Object])>> {
    read_optional_page_annots_with(page, |id| document.get_object(id))
}

pub(super) fn read_optional_page_annots_with<'a, F>(
    page: &'a Dictionary,
    mut resolve_object: F,
) -> Result<Option<(Option<ObjectId>, &'a [Object])>>
where
    F: FnMut(ObjectId) -> lopdf::Result<&'a Object>,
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
                    Err(lopdf::Error::ObjectNotFound(_)) => return Ok(None),
                    Err(error) => return Err(error.into()),
                }
            }
            _ => return Err("PDF page /Annots must be an array or null".into()),
        }
    }
    Err("PDF page /Annots reference chain exceeded the dereference limit".into())
}

/// Printable, visible and not a popup: the annotations print draws.
/// Standard subtypes ignore `Invisible` (ISO 32000-1 Table 165); `Hidden`
/// stays excluded and `NoView` with `Print` stays printable.
pub(super) fn is_printed(document: &impl PdfObjectSource, annotation: &Dictionary) -> bool {
    let subtype = resolved_subtype(document, annotation);
    if subtype == Some(b"Popup") {
        return false;
    }
    let flags = annotation_print_flags(document, annotation);
    if (flags & ANNOTATION_FLAG_PRINT) == 0 || (flags & ANNOTATION_FLAG_HIDDEN) != 0 {
        return false;
    }
    if (flags & ANNOTATION_FLAG_INVISIBLE) != 0 && !subtype.is_some_and(is_known_annotation_subtype)
    {
        return false;
    }
    true
}

/// Imported annotation `/Rect` normalized to `(x1 < x2, y1 < y2)` with finite
/// coordinates, or `None` when missing, malformed, or degenerate.
pub(super) fn read_annotation_rect(
    document: &impl PdfObjectSource,
    annotation: &Dictionary,
) -> Option<PdfRect> {
    let rect_obj = annotation.get(b"Rect").ok()?;
    read_normalized_rect(document, rect_obj)
        .ok()
        .flatten()
        .filter(|rect| {
            rect.x1.is_finite()
                && rect.y1.is_finite()
                && rect.x2.is_finite()
                && rect.y2.is_finite()
                && rect.width() > 0.0
                && rect.height() > 0.0
        })
}

/// Form appearance `/BBox` normalized with finite positive dimensions.
pub(super) fn read_appearance_bbox(
    document: &impl PdfObjectSource,
    stream: &Stream,
) -> Option<PdfRect> {
    let bbox_obj = stream.dict.get(b"BBox").ok()?;
    read_normalized_rect(document, bbox_obj)
        .ok()
        .flatten()
        .filter(|rect| {
            rect.x1.is_finite()
                && rect.y1.is_finite()
                && rect.x2.is_finite()
                && rect.y2.is_finite()
                && rect.width() > 0.0
                && rect.height() > 0.0
        })
}

pub(super) fn valid_blend_mode(document: &Document, object: &Object) -> Option<Object> {
    let value = document.dereference(object).ok()?.1.clone();
    let valid = match &value {
        Object::Name(_) => true,
        Object::Array(items) => {
            !items.is_empty()
                && items.iter().all(|item| {
                    document
                        .dereference(item)
                        .is_ok_and(|(_, item)| item.as_name().is_ok())
                })
        }
        _ => false,
    };
    valid.then_some(value)
}

/// The annotation's /CA and /BM as a graphics state for an appearance made here; an invalid one is ignored.
pub(super) fn annotation_graphics_state(
    document: &Document,
    annotation: &Dictionary,
) -> Option<Dictionary> {
    let mut state = Dictionary::new();
    if let Ok(opacity) = annotation.get(b"CA") {
        let opacity = object_to_f64(document.dereference(opacity).ok()?.1)
            .ok()
            .filter(|value| (0.0..=1.0).contains(value))?;
        state.set("ca", number_object(opacity));
        state.set("CA", number_object(opacity));
    }
    if let Ok(blend_mode) = annotation.get(b"BM") {
        let value = valid_blend_mode(document, blend_mode)?;
        state.set("BM", value);
    }
    if state.is_empty() {
        return None;
    }
    state.set("Type", Object::Name(b"ExtGState".to_vec()));
    Some(state)
}

/// Counter-rotation matrix `C = T(p) * R_ccw(page_rotation) * T(-p)` around
/// the upper-left corner `p = (rect.x1, rect.y2)` of normalized `/Rect` in
/// default page space (ISO 32000-1 Table 165, `NoRotate`).
fn no_rotate_matrix(rect: PdfRect, page_rotation: i64) -> Option<[f64; 6]> {
    let (px, py) = (rect.x1, rect.y2);
    match page_rotation.rem_euclid(360) {
        90 => Some([0.0, 1.0, -1.0, 0.0, px + py, py - px]),
        180 => Some([-1.0, 0.0, 0.0, -1.0, 2.0 * px, 2.0 * py]),
        270 => Some([0.0, -1.0, 1.0, 0.0, px - py, py + px]),
        _ => None,
    }
}

pub(super) struct AppearancePage<'a> {
    pub(super) page_id: ObjectId,
    pub(super) page_number: u32,
    pub(super) visible_box: PdfRect,
    pub(super) rotation: i64,
    pub(super) source_streams: Option<&'a HashMap<ObjectId, (u64, u64)>>,
}

/// Draws the normal appearance of every printable, visible, OC-visible
/// annotation on `placed_page` directly into the sheet content above the page
/// Form's `Do`, inside a saved graphics state clipped to the page's visible
/// box so annotations stay outside any page transparency `/Group`.
#[allow(clippy::too_many_arguments)]
pub(super) fn flatten_printable_annotations_on_sheet(
    document: &mut Document,
    placed_page: &AppearancePage<'_>,
    page_to_sheet: PdfMatrix,
    oc_context: &PrintOcContext,
    xobjects: &mut Dictionary,
    graphics_states: &mut Dictionary,
    content: &mut Vec<u8>,
    report: &mut PrintLayoutReport,
    omitted_in_pass1: &HashSet<(u32, u32)>,
    no_rotate_anchor_rects: &HashMap<(u32, u32), PdfRect>,
) -> Result<()> {
    let annotations = {
        let page = document.get_dictionary(placed_page.page_id)?;
        match read_optional_page_annots(document, page)? {
            Some((_, items)) => items.to_vec(),
            None => return Ok(()),
        }
    };
    let mut page_annots_content = Vec::new();
    for (idx, item) in annotations.iter().enumerate() {
        let annotation_index = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        if omitted_in_pass1.contains(&(placed_page.page_number, annotation_index)) {
            continue;
        }
        let Ok(annotation) = document
            .dereference(item)
            .and_then(|(_, value)| value.as_dict())
        else {
            continue;
        };
        let annotation = annotation.clone();
        if !is_printed(document, &annotation)
            || !oc_context.is_annotation_visible(document, &annotation)?
        {
            continue;
        }
        let Some(appearance) = annotation_normal_appearance(document, &annotation).cloned() else {
            report.record_omission(
                placed_page.page_number,
                annotation_index,
                PrintAnnotationOmissionReason::InvalidAppearance,
            );
            continue;
        };
        let backed = placed_page.source_streams.and_then(|streams| {
            let reference = normal_appearance_object(document, &annotation)?
                .as_reference()
                .ok()?;
            streams
                .get(&reference)
                .filter(|(_, len)| *len > 0)
                .map(|_| reference)
        });
        // In a sparse source a stream with an unread body is not an empty appearance.
        if appearance.content.is_empty() && backed.is_none() {
            continue;
        }
        let Some(rect) = read_annotation_rect(document, &annotation) else {
            report.record_omission(
                placed_page.page_number,
                annotation_index,
                PrintAnnotationOmissionReason::InvalidGeometry,
            );
            continue;
        };
        let Some(bbox) = read_appearance_bbox(document, &appearance) else {
            report.record_omission(
                placed_page.page_number,
                annotation_index,
                PrintAnnotationOmissionReason::InvalidAppearance,
            );
            continue;
        };
        let matrix = match appearance.dict.get(b"Matrix") {
            Ok(m) => match numbers(document, m, 6) {
                Some(values)
                    if values.iter().all(|v| v.is_finite())
                        && values[0] * values[3] - values[1] * values[2] != 0.0 =>
                {
                    values
                }
                _ => {
                    report.record_omission(
                        placed_page.page_number,
                        annotation_index,
                        PrintAnnotationOmissionReason::InvalidAppearance,
                    );
                    continue;
                }
            },
            Err(_) => vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        };
        let corners = [
            (bbox.x1, bbox.y1),
            (bbox.x1, bbox.y2),
            (bbox.x2, bbox.y1),
            (bbox.x2, bbox.y2),
        ]
        .map(|(x, y)| {
            (
                matrix[0] * x + matrix[2] * y + matrix[4],
                matrix[1] * x + matrix[3] * y + matrix[5],
            )
        });
        let left = corners
            .iter()
            .map(|corner| corner.0)
            .fold(f64::MAX, f64::min);
        let bottom = corners
            .iter()
            .map(|corner| corner.1)
            .fold(f64::MAX, f64::min);
        let right = corners
            .iter()
            .map(|corner| corner.0)
            .fold(f64::MIN, f64::max);
        let top = corners
            .iter()
            .map(|corner| corner.1)
            .fold(f64::MIN, f64::max);
        let (width, height) = (right - left, top - bottom);
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            report.record_omission(
                placed_page.page_number,
                annotation_index,
                PrintAnnotationOmissionReason::InvalidAppearance,
            );
            continue;
        }
        let rect_width = rect.width();
        let rect_height = rect.height();
        let scale_x = rect_width / width;
        let scale_y = rect_height / height;
        if !scale_x.is_finite() || !scale_y.is_finite() {
            report.record_omission(
                placed_page.page_number,
                annotation_index,
                PrintAnnotationOmissionReason::InvalidGeometry,
            );
            continue;
        }

        let appearance_name = unused_resource_name(xobjects, "PrintAnnot");
        let form_id = backed.unwrap_or_else(|| document.add_object(appearance));
        xobjects.set(appearance_name.clone(), form_id);
        // /CA is for viewers that draw the annotation themselves. An appearance brings its own
        // opacity (ISO 32000-1 table 170), also one that was made for this print.
        let blend_mode = annotation
            .get(b"BM")
            .ok()
            .and_then(|blend_mode| valid_blend_mode(document, blend_mode));
        let graphics_state = match blend_mode {
            Some(blend_mode) => {
                let state = Dictionary::from_iter([
                    ("Type", Object::Name(b"ExtGState".to_vec())),
                    ("BM", blend_mode),
                ]);
                let name = unused_resource_name(graphics_states, "PrintAnnot");
                graphics_states.set(name.clone(), document.add_object(state));
                format!("/{name} gs ")
            }
            None => String::new(),
        };
        let flags = annotation_print_flags(document, &annotation);
        let pivot_rect = no_rotate_anchor_rects
            .get(&(placed_page.page_number, annotation_index))
            .copied()
            .unwrap_or(rect);
        let counter_rotate = if (flags & ANNOTATION_FLAG_NO_ROTATE) != 0 {
            no_rotate_matrix(pivot_rect, placed_page.rotation)
                .map(|m| format!("{} cm ", format_operands(&m)))
                .unwrap_or_default()
        } else {
            String::new()
        };
        page_annots_content.extend(
            format!(
                "q {graphics_state}{counter_rotate}{} re W n {} cm /{appearance_name} Do Q\n",
                format_operands(&[rect.x1, rect.y1, rect_width, rect_height]),
                format_operands(&[
                    scale_x,
                    0.0,
                    0.0,
                    scale_y,
                    rect.x1 - scale_x * left,
                    rect.y1 - scale_y * bottom,
                ]),
            )
            .into_bytes(),
        );
    }
    if !page_annots_content.is_empty() {
        let vb = placed_page.visible_box;
        let pn = [
            page_to_sheet.a,
            page_to_sheet.b,
            page_to_sheet.c,
            page_to_sheet.d,
            page_to_sheet.e,
            page_to_sheet.f,
        ];
        content.extend(
            format!(
                "q {} cm {} re W n\n",
                format_operands(&pn),
                format_operands(&[vb.x1, vb.y1, vb.width(), vb.height()]),
            )
            .into_bytes(),
        );
        content.extend(page_annots_content);
        content.extend_from_slice(b"Q\n");
    }
    Ok(())
}
