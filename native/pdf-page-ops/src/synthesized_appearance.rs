//! The appearance a stock reader draws for an annotation that has no /AP.
//! Print layout synthesizes missing appearances across annotation subtypes;
//! PDF 2.0 sticky-note writes reuse `synthesized_note_icon_stream`. Saving and
//! editing shapes lives in `shapes`.

use super::*;

#[path = "synthesized_border.rs"]
mod border;
pub(crate) use border::{
    annotation_inner_rect, border_dash, border_is_underlined, ellipse_path, rectangle_appearance,
};
#[path = "synthesized_line_endings.rs"]
mod line_endings;
pub(crate) use line_endings::callout_bounds;
use line_endings::{annotation_points, line_body_path, line_ending_appearance, line_print_rect};
use lopdf::dictionary;

/// The appearance a stock reader synthesizes for an annotation that has no
/// /AP. Unrecognized subtypes use a plain rectangle as a last resort.
pub(crate) fn synthesized_appearance(
    document: &mut Document,
    annotation: &mut Dictionary,
) -> Option<ObjectId> {
    let subtype = annotation
        .get(b"Subtype")
        .and_then(Object::as_name)
        .ok()?
        .to_vec();
    if matches!(subtype.as_slice(), b"Line" | b"PolyLine") {
        annotation.set(
            "Rect",
            rect_object(line_print_rect(document, annotation, &subtype)?),
        );
    }
    let content = match subtype.as_slice() {
        b"Text" => return synthesized_note_icon(document, annotation),
        b"Square" | b"Circle" | b"Line" | b"PolyLine" | b"Polygon" | b"Ink" => {
            synthesized_shape_content(document, annotation, &subtype)?
        }
        _ => synthesized_shape_content(document, annotation, b"Square")?,
    };
    // The BBox is the annotation's own /Rect, so flattening maps the drawing 1:1.
    let rect = read_shape_annotation_rect(document, annotation)?;
    let bbox = [
        rect.x1.min(rect.x2),
        rect.y1.min(rect.y2),
        rect.x1.max(rect.x2),
        rect.y1.max(rect.y2),
    ];
    Some(document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => bbox.map(number_object).to_vec(),
            "Resources" => Dictionary::new(),
        },
        content.into_bytes(),
    )))
}

/// The Note icon Form XObject for a `/Text` annotation, using its `/C` colour
/// (or yellow when `/C` is absent) on a 20 pt square BBox with empty resources.
/// Shared by print synthesis and PDF 2.0 sticky-note writes.
pub(crate) fn synthesized_note_icon_stream(
    source: &impl PdfObjectSource,
    annotation: &Dictionary,
) -> Option<Stream> {
    let color = match annotation.get(b"C") {
        Ok(_) => colour_operands(&annotation_colour(source, annotation, b"C")??, true),
        Err(_) => "1 1 0 rg".to_string(),
    };
    let content = format!(
        "q {color} 0 G 0.8 w 1 1 m 19 1 l 19 15 l 15 19 l 1 19 l h B\n\
         15 19 m 15 15 l 19 15 l S\n\
         4 12 m 16 12 l 4 9 m 16 9 l 4 6 m 12 6 l S Q\n"
    );
    Some(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()],
            "Resources" => Dictionary::new(),
        },
        content.into_bytes(),
    ))
}

fn synthesized_note_icon(document: &mut Document, annotation: &Dictionary) -> Option<ObjectId> {
    Some(document.add_object(synthesized_note_icon_stream(document, annotation)?))
}

/// Content for an EVB-supported shape without /AP, in page space. The stroke
/// follows /C (black when absent), the fill /IC, and the width /BS or /Border.
/// Rectangles and ellipses are inset by half the width so the stroke stays
/// inside /Rect; the line-based shapes already pad /Rect by the stroke.
pub(crate) fn synthesized_shape_content(
    document: &impl PdfObjectSource,
    annotation: &Dictionary,
    subtype: &[u8],
) -> Option<String> {
    let width = shape_stroke_width(document, annotation)
        .filter(|w| w.is_finite() && *w >= 0.0)
        .unwrap_or(1.0);
    let dash = border_dash(document, annotation);
    // A zero width draws no border; PDF `0 w` would be a one-pixel hairline.
    let stroke = if width == 0.0 {
        None
    } else if annotation.has(b"C") {
        annotation_colour(document, annotation, b"C").unwrap_or_else(|| Some(vec![0.0]))
    } else {
        Some(vec![0.0])
    };
    let fill = annotation_colour(document, annotation, b"IC").flatten();
    let mut content = String::from("q\n");
    if let Some(stroke) = &stroke {
        // A dash needs butt caps: round caps would add half a width to each end
        // of every dash and fill the gaps. A rectangle keeps PDF's default
        // mitred corners, as stock readers and producers draw it.
        let cap = if dash.is_some() { 0 } else { 1 };
        let join = if subtype == b"Square" { 0 } else { 1 };
        content.push_str(&format!(
            "{} {} w {cap} J {join} j\n",
            colour_operands(stroke, false),
            format_operands(&[width])
        ));
        if let Some(dash) = &dash {
            content.push_str(&format!("[{}] 0 d\n", format_operands(dash)));
        }
    }
    if let Some(fill) = &fill {
        content.push_str(&format!("{}\n", colour_operands(fill, true)));
    }
    match subtype {
        b"Square" | b"Circle" => {
            content.push_str(&rectangle_appearance(
                document,
                annotation,
                subtype,
                width,
                stroke.is_some(),
                fill.is_some(),
            )?);
        }
        b"Ink" => {
            content.push_str("1 J 1 j\n");
            content.push_str(&synthesized_ink_paths(document, annotation)?);
            content.push_str(if stroke.is_some() { "S\n" } else { "n\n" });
        }
        _ => {
            let points = annotation_points(document, annotation, subtype)?;
            let path = if subtype == b"Polygon" {
                pdf_polyline_path(&points)
            } else {
                line_body_path(document, annotation, &points, width)
            }?;
            content.push_str(&path);
            let paint = match (subtype, stroke.is_some(), fill.is_some()) {
                (b"Polygon", true, true) => "b",
                (b"Polygon", true, false) => "s",
                (b"Polygon", false, true) => "f",
                (_, true, _) => "S",
                _ => "n",
            };
            if subtype == b"Polygon" {
                content.push_str("h\n");
            }
            content.push_str(&format!("{paint}\n"));
            if subtype != b"Polygon" {
                content.push_str(&line_ending_appearance(
                    document,
                    annotation,
                    &points,
                    width,
                    stroke.as_deref(),
                    fill.as_deref(),
                )?);
            }
        }
    }
    content.push_str("Q\n");
    Some(content)
}

/// `/C` or `/IC`: `Some(None)` when absent or transparent (an empty array),
/// `None` when the colour is not one or three or four components in range.
pub(crate) fn annotation_colour(
    document: &impl PdfObjectSource,
    annotation: &Dictionary,
    key: &[u8],
) -> Option<Option<Vec<f64>>> {
    let Ok(object) = annotation.get(key) else {
        return Some(None);
    };
    let components = annotation_numbers(document, object)?;
    if components.is_empty() {
        return Some(None);
    }
    let valid = matches!(components.len(), 1 | 3 | 4)
        && components.iter().all(|value| (0.0..=1.0).contains(value));
    valid.then_some(Some(components))
}

/// The colour operator for gray, RGB or CMYK components, stroking or filling.
pub(crate) fn colour_operands(components: &[f64], fill: bool) -> String {
    let operator = match (components.len(), fill) {
        (1, false) => "G",
        (1, true) => "g",
        (3, false) => "RG",
        (3, true) => "rg",
        (_, false) => "K",
        (_, true) => "k",
    };
    format!("{} {operator}", format_operands(components))
}
