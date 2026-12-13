//! Read-only page-local appearance flattening for `evb-pdf-reader` slices.
//!
//! Flattens existing `/AP /N` appearance streams (direct stream or widget `/AS`
//! state dictionary), respects `/F` visibility flags, `/CA` opacity, `/BM`
//! blend mode, optional content (`/OC`), and `NoRotate` counter-rotation
//! without pulling in EVB's FreeText/markup synthesis (`print_layout`,
//! `harfrust`, `subsetter`, or bundled annotation fonts).
use crate::page_geometry::{
    number_object, object_to_f64, read_normalized_rect, resolve_page_rotation, resolve_page_view,
};
use crate::types::{
    annotation_print_flags, PdfObjectSource, PdfRect, Result, ANNOTATION_FLAG_HIDDEN,
    ANNOTATION_FLAG_INVISIBLE, ANNOTATION_FLAG_NO_ROTATE, ANNOTATION_FLAG_PRINT,
    PDF_REFERENCE_LIMIT,
};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};

/// Standard ISO 32000-1 Table 169 subtypes plus ISO 32000-2 subtypes the
/// viewer recognizes. `Invisible` (bit 1) applies only to unknown subtypes.
fn is_known_annotation_subtype(subtype: &[u8]) -> bool {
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

fn resolved_subtype<'a>(
    document: &'a impl PdfObjectSource,
    annotation: &'a Dictionary,
) -> Option<&'a [u8]> {
    document
        .resolved(annotation.get(b"Subtype").ok()?)
        .ok()?
        .as_name()
        .ok()
}

fn read_optional_page_annots<'a>(
    document: &'a Document,
    page: &'a Dictionary,
) -> Result<Option<(Option<ObjectId>, &'a [Object])>> {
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
                match document.get_object(*id) {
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

fn is_printed(document: &impl PdfObjectSource, annotation: &Dictionary) -> bool {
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

fn read_annotation_rect(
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

fn read_appearance_bbox(document: &impl PdfObjectSource, stream: &Stream) -> Option<PdfRect> {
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

fn numbers(document: &impl PdfObjectSource, object: &Object, count: usize) -> Option<Vec<f64>> {
    let items = document.resolved(object).ok()?.as_array().ok()?;
    if items.len() != count {
        return None;
    }
    items
        .iter()
        .map(|item| object_to_f64(document.resolved(item).ok()?).ok())
        .collect()
}

fn normal_appearance_object<'a>(
    document: &'a impl PdfObjectSource,
    annotation: &'a Dictionary,
) -> Option<&'a Object> {
    let appearances = document
        .resolved(annotation.get(b"AP").ok()?)
        .ok()?
        .as_dict()
        .ok()?;
    let normal = appearances.get(b"N").ok()?;
    match document.resolved(normal).ok()? {
        Object::Stream(_) => Some(normal),
        Object::Dictionary(states) => {
            let state = document
                .resolved(annotation.get(b"AS").ok()?)
                .ok()?
                .as_name()
                .ok()?;
            states.get(state).ok()
        }
        _ => None,
    }
}

fn is_valid_appearance_stream(document: &impl PdfObjectSource, stream: &Stream) -> bool {
    if stream.content.is_empty() {
        return true;
    }
    if read_appearance_bbox(document, stream).is_none() {
        return false;
    }
    if let Ok(matrix) = stream.dict.get(b"Matrix") {
        let Some(m) = numbers(document, matrix, 6) else {
            return false;
        };
        if !m.iter().all(|v| v.is_finite()) || m[0] * m[3] - m[1] * m[2] == 0.0 {
            return false;
        }
    }
    true
}

fn annotation_normal_appearance<'a>(
    document: &'a impl PdfObjectSource,
    annotation: &'a Dictionary,
) -> Option<&'a Stream> {
    let object = normal_appearance_object(document, annotation)?;
    let stream = document.resolved(object).ok()?.as_stream().ok()?;
    is_valid_appearance_stream(document, stream).then_some(stream)
}

fn valid_blend_mode(document: &Document, object: &Object) -> Option<Object> {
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

fn annotation_graphics_state(document: &Document, annotation: &Dictionary) -> Option<Dictionary> {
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

fn format_number(value: f64) -> String {
    let rounded = if value.abs() < 1e-9 { 0.0 } else { value };
    let text = format!("{rounded:.6}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_operands(values: &[f64]) -> String {
    values
        .iter()
        .map(|value| format_number(*value))
        .collect::<Vec<_>>()
        .join(" ")
}

fn unused_resource_name(resources: &Dictionary, prefix: &str) -> String {
    for index in 1_u32.. {
        let candidate = format!("{prefix}{index}");
        if !resources.has(candidate.as_bytes()) {
            return candidate;
        }
    }
    unreachable!("u32 resource namespace exhausted")
}

fn dictionary_entry(document: &Document, parent: &Dictionary, key: &[u8]) -> Result<Dictionary> {
    match parent.get(key) {
        Ok(value) => match document.resolved(value)? {
            Object::Null => Ok(Dictionary::new()),
            value => Ok(value.as_dict()?.clone()),
        },
        Err(_) => Ok(Dictionary::new()),
    }
}

/// Flattens existing `/AP /N` annotation appearances on `page_id` into the
/// page's content stream above existing content, removing `/Annots` from the
/// page dictionary. Optional content filtering has already been applied by
/// `viewer_layers::apply_slice_layers`.
pub fn flatten_readonly_viewer_appearances(
    document: &mut Document,
    page_id: ObjectId,
    source_streams: &HashMap<ObjectId, (u64, u64)>,
) -> Result<()> {
    if !document.get_dictionary(page_id)?.has(b"Annots") {
        return Ok(());
    }
    let visible_box = resolve_page_view(document, page_id)?;
    let rotation = resolve_page_rotation(document, page_id)?;
    let annotations = {
        let page = document.get_dictionary(page_id)?;
        match read_optional_page_annots(document, page)? {
            Some((_, items)) => items.to_vec(),
            None => {
                document.get_dictionary_mut(page_id)?.remove(b"Annots");
                return Ok(());
            }
        }
    };
    let page = document.get_dictionary(page_id)?;
    let mut resources = dictionary_entry(document, page, b"Resources")?;
    let mut xobjects = dictionary_entry(document, &resources, b"XObject")?;
    let mut graphics_states = dictionary_entry(document, &resources, b"ExtGState")?;

    let mut page_annots_content = Vec::new();
    for item in &annotations {
        let Ok(annotation) = document
            .dereference(item)
            .and_then(|(_, value)| value.as_dict())
        else {
            continue;
        };
        let annotation = annotation.clone();
        if !is_printed(document, &annotation) {
            continue;
        }
        let Some(appearance) = annotation_normal_appearance(document, &annotation).cloned() else {
            continue;
        };
        let backed = normal_appearance_object(document, &annotation)
            .and_then(|obj| obj.as_reference().ok())
            .filter(|reference| {
                source_streams
                    .get(reference)
                    .is_some_and(|(_, len)| *len > 0)
            });
        if appearance.content.is_empty() && backed.is_none() {
            continue;
        }
        let Some(rect) = read_annotation_rect(document, &annotation) else {
            continue;
        };
        let Some(bbox) = read_appearance_bbox(document, &appearance) else {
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
                _ => continue,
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
            continue;
        }
        let rect_width = rect.width();
        let rect_height = rect.height();
        let scale_x = rect_width / width;
        let scale_y = rect_height / height;
        if !scale_x.is_finite() || !scale_y.is_finite() {
            continue;
        }

        let appearance_name = unused_resource_name(&xobjects, "PrintAnnot");
        let form_id = backed.unwrap_or_else(|| document.add_object(appearance));
        xobjects.set(appearance_name.clone(), form_id);
        let graphics_state = match annotation_graphics_state(document, &annotation) {
            Some(state) => {
                let name = unused_resource_name(&graphics_states, "PrintAnnot");
                graphics_states.set(name.clone(), document.add_object(state));
                format!("/{name} gs ")
            }
            None => String::new(),
        };
        let flags = annotation_print_flags(document, &annotation);
        let counter_rotate = if (flags & ANNOTATION_FLAG_NO_ROTATE) != 0 {
            no_rotate_matrix(rect, rotation)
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

    let page = document.get_dictionary_mut(page_id)?;
    page.remove(b"Annots");
    if page_annots_content.is_empty() {
        return Ok(());
    }

    let mut content = Vec::new();
    content.extend(
        format!(
            "q 1 0 0 1 0 0 cm {} re W n\n",
            format_operands(&[
                visible_box.x1,
                visible_box.y1,
                visible_box.width(),
                visible_box.height()
            ]),
        )
        .into_bytes(),
    );
    content.extend(page_annots_content);
    content.extend_from_slice(b"Q\n");

    resources.set("XObject", xobjects);
    if !graphics_states.is_empty() {
        resources.set("ExtGState", graphics_states);
    }
    page.set("Resources", resources);

    let previous = page.remove(b"Contents");
    let mut contents = Vec::new();
    if let Some(object) = previous {
        let original = match document.resolved(&object)? {
            Object::Array(items) => items.clone(),
            Object::Stream(_) => vec![object],
            _ => return Err("Invalid page content in viewer appearance composition".into()),
        };
        contents.push(Object::Reference(
            document.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec())),
        ));
        contents.extend(original);
        contents.push(Object::Reference(
            document.add_object(Stream::new(Dictionary::new(), b"\nQ\n".to_vec())),
        ));
    }
    contents.push(Object::Reference(
        document.add_object(Stream::new(Dictionary::new(), content)),
    ));
    document
        .get_dictionary_mut(page_id)?
        .set("Contents", contents);
    Ok(())
}
