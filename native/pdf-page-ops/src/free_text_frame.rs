//! The frame a FreeText draws around its text, and the DA it draws with. Save,
//! print and the editor's reader take both from the same dictionary entries,
//! so a label keeps the border and background its producer gave it wherever
//! it is drawn.

use super::*;
pub(crate) use crate::text_box_appearance::default_appearance;
use crate::text_box_font::Geometry;

/// A colour's fill or stroke operator, by its component count.
pub(crate) fn colour(components: &[f64], fill: bool) -> String {
    let operator = ["G", "RG", "K", "g", "rg", "k"][components.len() / 2 + 3 * usize::from(fill)];
    format!("{} {operator}", format_operands(components))
}

/// A dictionary entry, resolved.
pub(crate) fn entry<'a>(
    document: &'a impl PdfObjectSource,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Object> {
    document.resolved(dict.get(key).ok()?).ok()
}

/// The editor draws a solid border: one in another style, dashed or cloudy
/// keeps the appearance its producer drew.
pub(crate) fn border_is_editable(document: &impl PdfObjectSource, dict: &Dictionary) -> bool {
    let name = |dict, key| Some(entry(document, dict, key)?.as_name().ok()?.to_vec());
    let style = entry(document, dict, b"BS").and_then(|style| style.as_dict().ok());
    let border = entry(document, dict, b"Border").and_then(|border| border.as_array().ok());
    let dash = border.and_then(|border| document.resolved(border.get(3)?).ok());
    let effect = entry(document, dict, b"BE").and_then(|effect| effect.as_dict().ok());
    let intensity = effect.and_then(|effect| object_to_f64(entry(document, effect, b"I")?).ok());
    let cloudy = effect.is_some_and(|effect| name(effect, b"S").as_deref() == Some(b"C"));
    style.is_none_or(|style| name(style, b"S").is_none_or(|style| style == b"S"))
        && (style.is_some() || dash.is_none_or(|dash| dash.as_array().is_ok_and(Vec::is_empty)))
        && !(cloudy && intensity.unwrap_or(0.0) > 0.0)
}

/// The frame as the editor draws it: /RD's top, right, bottom and left insets
/// on the box's own sides, the solid border inside them and the background
/// under it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TextBoxFrame {
    pub(crate) insets: [f64; 4],
    pub(crate) border_width: f64,
    pub(crate) border_color: Option<String>,
    pub(crate) background: Option<String>,
}

/// What a FreeText draws around its text at `rect`, in page space. /C fills
/// the box less /RD. A declared /BS or /Border width strokes that box with
/// mitred corners, as PDF joins lines by default, in the DA's stroking colour
/// or else its text colour; a FreeText that declares no border draws none.
/// The text fits inside the stroke, on whichever sides the box is turned to.
pub(crate) struct FreeTextFrame {
    pub(crate) content: String,
    pub(crate) callout_content: String,
    callout_bounds: Option<PdfRect>,
    pub(crate) border: Option<Vec<f64>>,
    /// /C is no fill: the text colour EVB once wrote on a box it saved, or a
    /// colour its producer's own appearance does not paint. Save drops it.
    pub(crate) stale_fill: bool,
    /// /RD's left, bottom, right and top in page space, and the border width.
    rd: [f64; 4],
    pub(crate) width: f64,
    pub(crate) background: Option<Vec<f64>>,
}

/// Page-space left, bottom, right and top values on the sides of a box turned
/// counterclockwise by `turn` degrees, in the same order.
fn box_sides(sides: [f64; 4], turn: i64) -> [f64; 4] {
    let quarter = turn.rem_euclid(360) as usize / 90;
    [0, 1, 2, 3].map(|side| sides[(side + quarter) % 4])
}

impl FreeTextFrame {
    /// Keeps the frame through an edit. The border keeps its colour when the
    /// text changes colour: a DA without a stroking colour gains the one the
    /// border is drawn in. A stale /C goes.
    pub(crate) fn keep_in(&self, annotation: &mut Dictionary, da: &mut Vec<u8>) {
        let stroked = crate::text_box_appearance::parse_default_appearance_bytes(da)
            .is_some_and(|parsed| parsed.da.stroke.is_some());
        if let Some(border) = self.border.as_ref().filter(|_| !stroked) {
            crate::text_box_appearance::append_da_instruction(da, &colour(border, false));
        }
        if self.stale_fill {
            annotation.remove(b"C");
        }
    }

    /// The box the text fits: `geometry`'s box less /RD and the border.
    pub(crate) fn fit(frame: Option<&Self>, geometry: Geometry) -> Geometry {
        let Some(frame) = frame else {
            return geometry;
        };
        let [a, b, c, d, e, f] = geometry.matrix;
        let turn = (b.atan2(a).to_degrees().round() as i64).rem_euclid(360);
        let [left, bottom, right, top] = box_sides(frame.rd.map(|rd| rd + frame.width), turn);
        let (width, height) = (
            geometry.width - left - right,
            geometry.height - bottom - top,
        );
        if width <= 0.0 || height <= 0.0 {
            return geometry;
        }
        let matrix = [
            a,
            b,
            c,
            d,
            e + a * left + c * bottom,
            f + b * left + d * bottom,
        ];
        let (x1, y1, x2, y2) = (0.0, 0.0, width, height);
        let bounds =
            crate::split_pages::PdfMatrix::from_values(matrix).bounds(PdfRect { x1, y1, x2, y2 });
        Geometry {
            bounds,
            width,
            height,
            matrix,
        }
    }

    /// The frame as the editor draws it on a box turned by `turn` degrees.
    pub(crate) fn editor(&self, turn: i64) -> Option<TextBoxFrame> {
        let [left, bottom, right, top] = box_sides(self.rd, turn);
        let hex = |colour: &Vec<f64>| pdf_color_to_hex(Some(colour), "#000000");
        (!self.content.is_empty() || self.rd.iter().any(|rd| *rd > 0.0)).then(|| TextBoxFrame {
            insets: [top, right, bottom, left],
            border_width: self.width,
            border_color: self.border.as_ref().map(hex),
            background: self.background.as_ref().map(hex),
        })
    }

    /// The union of `rect` and any painted callout bounds (including stroke and
    /// line endings) in page coordinates, for print appearance BBox/Rect sizing.
    pub(crate) fn print_bounds(&self, rect: PdfRect) -> PdfRect {
        match self.callout_bounds {
            Some(callout) => PdfRect {
                x1: rect.x1.min(callout.x1),
                y1: rect.y1.min(callout.y1),
                x2: rect.x2.max(callout.x2),
                y2: rect.y2.max(callout.y2),
            },
            None => rect,
        }
    }
}

/// Whether a label's normal appearance can paint a fill: a filled path, a
/// shading, an image or a form. One absent or unread is unknown, so it can.
fn appearance_fills(document: &impl PdfObjectSource, annotation: &Dictionary) -> bool {
    let ap = entry(document, annotation, b"AP").and_then(|ap| ap.as_dict().ok());
    let normal = ap
        .and_then(|ap| entry(document, ap, b"N")?.as_stream().ok())
        .filter(|stream| !is_unread_base_stream(document, stream));
    let limit = MAX_STAMP_APPEARANCE_STREAM_BYTES;
    let bytes = normal.and_then(|n| plain_stream_with_limit(n, limit).ok());
    let content = bytes.and_then(|bytes| parse_content(&bytes).ok()?.ok());
    let fills = |o: &lopdf::content::Operation| {
        ["f", "F", "f*", "B", "B*", "b", "b*", "sh", "Do", "BI"].contains(&o.operator.as_str())
    };
    content.is_none_or(|c| c.operations.iter().any(fills))
}

/// The object of a label's normal appearance, when it is one stream.
fn normal_appearance(document: &impl PdfObjectSource, annotation: &Dictionary) -> Option<ObjectId> {
    let ap = entry(document, annotation, b"AP")?.as_dict().ok()?;
    ap.get(b"N").ok()?.as_reference().ok()
}

/// Reads, from `source`, the normal appearances of the FreeText labels on the
/// pages `mutations` edit text boxes on, and of each label they address by
/// object, by text box or geometry update, wherever it is listed now, as one
/// a geometry update moves from another page: `appearance_fills` decides from them whether a label's /C is
/// its fill. One that cannot be read stays unknown.
pub(crate) fn materialize_free_text_appearances(
    incremental: &mut IncrementalDocument,
    source: StructuralSource<'_>,
    mutations: &NativeMutationsFile,
) -> Result<()> {
    let text_boxes = &mutations.text_boxes;
    if text_boxes.is_empty() && mutations.geometry_updates.is_empty() {
        return Ok(());
    }
    let mut appearances = Vec::new();
    {
        let document = &*incremental;
        let addressed = text_boxes
            .iter()
            .filter_map(|editor| parse_pdfjs_annotation_object_id(editor.annotation_id.as_deref()?))
            .chain(
                mutations
                    .geometry_updates
                    .iter()
                    .map(|update| (update.object_number, update.generation_number)),
            );
        for id in addressed {
            if let Ok(dict) = document.dictionary(id) {
                if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"FreeText") {
                    appearances.extend(normal_appearance(document, dict));
                }
            }
        }
        let pages = PageLookup::new(document, document.located_pages())?;
        let page_numbers = text_boxes
            .iter()
            .filter_map(|editor| mutation_page_number(editor.page_index).ok())
            .collect::<std::collections::BTreeSet<_>>();
        for page_number in page_numbers {
            let Ok(page_id) = pages.page_id(document, page_number) else {
                continue;
            };
            for annotation in get_page_annots(document, page_id)? {
                let Some(dict) = document
                    .resolved(&annotation)
                    .ok()
                    .and_then(|object| object.as_dict().ok())
                else {
                    continue;
                };
                if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"FreeText") {
                    appearances.extend(normal_appearance(document, dict));
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let mut remaining = MAX_PLACED_IMAGE_AGGREGATE_BYTES as usize;
    for id in appearances {
        if !seen.insert(id) {
            continue;
        }
        if remaining == 0 {
            break;
        }
        let limit = remaining.min(MAX_STAMP_APPEARANCE_STREAM_BYTES);
        if incremental
            .materialize_base_stream(source, id, limit)
            .is_ok()
        {
            if let Ok(stream) = incremental
                .get_prev_documents()
                .get_object(id)
                .and_then(Object::as_stream)
            {
                remaining = remaining.saturating_sub(stream.content.len());
            }
        }
    }
    Ok(())
}

fn free_text_callout(
    document: &impl PdfObjectSource,
    annotation: &Dictionary,
    stroke_colour: &[f64],
) -> Option<(String, PdfRect)> {
    let cl_object = annotation.get(b"CL").ok()?;
    let coords = annotation_numbers(document, cl_object)?;
    if !matches!(coords.len(), 4 | 6) || !coords.iter().all(|v| v.is_finite()) {
        return None;
    }
    let width = shape_stroke_width(document, annotation)
        .filter(|w| w.is_finite() && *w >= 0.0)
        .unwrap_or(1.0);
    if width <= 0.0 {
        return None;
    }
    let ending = entry(document, annotation, b"LE")
        .and_then(|value| value.as_name().ok())
        .unwrap_or(b"None");
    let mut callout = annotation.clone();
    callout.set(
        "Vertices",
        coords.iter().map(|v| number_object(*v)).collect::<Vec<_>>(),
    );
    callout.set(
        "LE",
        vec![
            Object::Name(ending.to_vec()),
            Object::Name(b"None".to_vec()),
        ],
    );
    callout.set(
        "C",
        stroke_colour
            .iter()
            .map(|c| number_object(*c))
            .collect::<Vec<_>>(),
    );
    callout.remove(b"IC");
    let content = synthesized_shape_content(document, &callout, b"PolyLine")?;
    let points: Vec<(f64, f64)> = coords
        .chunks_exact(2)
        .map(|pair| (pair[0], pair[1]))
        .collect();
    let bounds = crate::synthesized_appearance::callout_bounds(&points, width, Some(ending))?;
    Some((content, bounds))
}

pub(crate) fn free_text_frame(
    document: &impl PdfObjectSource,
    annotation: &Dictionary,
    rect: PdfRect,
) -> FreeTextFrame {
    let mut frame = annotation.clone();
    frame.set("Rect", rect_object(rect));
    let inner = annotation_inner_rect(document, &frame).unwrap_or(rect);
    let da = default_appearance(document, annotation).unwrap_or_default();
    let number = |value| object_to_f64(document.resolved(value).ok()?).ok();
    let values = entry(document, annotation, b"C").and_then(|c| c.as_array().ok());
    let background: Option<Vec<f64>> = values.and_then(|c| c.iter().map(number).collect());
    let background = background
        .filter(|v| matches!(v.len(), 1 | 3 | 4) && v.iter().all(|n| (0.0..=1.0).contains(n)));
    let hex = |colour: &Vec<f64>| pdf_color_to_hex(Some(colour), "#000000");
    // A box EVB saved, which carries its private geometry, may hold /C in the
    // text colour EVB once wrote there. For another producer's box, drop /C
    // when its own normal appearance parses and draws no fill (keeping /C when
    // the appearance paints a fill, or is absent/unread).
    let stale_fill = background.is_some()
        && match crate::text_box_font::editor_geometry(annotation) {
            Some(_) => background.as_ref().map(hex) == da.fill.as_ref().map(hex),
            None => !appearance_fills(document, annotation),
        };
    let background = background.filter(|_| !stale_fill);
    let (x, y, w, h) = (inner.x1, inner.y1, inner.width(), inner.height());
    let area = format_operands(&[x, y, w, h]);
    let fill = |background: &Vec<f64>| format!("q {} {area} re f Q\n", colour(background, true));
    let mut content = background.as_ref().map(fill).unwrap_or_default();
    let stroke_colour = da.stroke.or(da.fill).unwrap_or_else(|| vec![0.0]);
    let width = shape_stroke_width(document, annotation).filter(|w| w.is_finite() && *w > 0.0);
    let border = width.map(|_| stroke_colour.clone());
    if let Some(colour) = &border {
        let components: Vec<_> = colour.iter().map(|c| number_object(*c)).collect();
        frame.set("C", components);
        frame.remove(b"IC");
        content.extend(synthesized_shape_content(document, &frame, b"Square"));
    }
    let (callout_content, callout_bounds) =
        match free_text_callout(document, annotation, &stroke_colour) {
            Some((callout_content, bounds)) => (callout_content, Some(bounds)),
            None => (String::new(), None),
        };
    FreeTextFrame {
        content,
        callout_content,
        callout_bounds,
        border,
        stale_fill,
        rd: [
            inner.x1 - rect.x1,
            inner.y1 - rect.y1,
            rect.x2 - inner.x2,
            rect.y2 - inner.y2,
        ],
        width: width.unwrap_or(0.0),
        background,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_non_finite_and_wrong_length_callout_coordinates() {
        let doc = Document::with_version("1.7");
        let rect = PdfRect {
            x1: 40.0,
            y1: 60.0,
            x2: 200.0,
            y2: 105.0,
        };
        for cl in [
            vec![Object::Real(f32::NAN), 35.into(), 40.into(), 60.into()],
            vec![Object::Real(f32::INFINITY), 35.into(), 40.into(), 60.into()],
            vec![27.into(), 35.into()],
            vec![27.into(), 35.into(), 40.into(), 60.into(), 70.into()],
        ] {
            let annot = dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => rect_object(rect),
                "DA" => Object::string_literal("/Helv 16 Tf 0 g"),
                "CL" => cl,
                "LE" => "OpenArrow",
            };
            let frame = free_text_frame(&doc, &annot, rect);
            assert!(frame.callout_content.is_empty());
            let bounds = frame.print_bounds(rect);
            assert_eq!(
                (bounds.x1, bounds.y1, bounds.x2, bounds.y2),
                (rect.x1, rect.y1, rect.x2, rect.y2)
            );
        }
    }
}
