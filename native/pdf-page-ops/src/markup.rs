use super::*;
use std::cell::OnceCell;

#[derive(Clone)]
pub(crate) struct TextMarkupQuad {
    pub(crate) bottom: f64,
    pub(crate) left: f64,
    pub(crate) right: f64,
    pub(crate) top: f64,
}

pub(crate) fn to_text_markup_quads(values: &[f64]) -> Option<Vec<TextMarkupQuad>> {
    let mut quads = Vec::new();
    for chunk in values.chunks_exact(8) {
        let xs = [chunk[0], chunk[2], chunk[4], chunk[6]];
        let ys = [chunk[1], chunk[3], chunk[5], chunk[7]];
        if xs.iter().chain(ys.iter()).any(|value| !value.is_finite()) {
            return None;
        }
        let left = xs.iter().copied().fold(f64::INFINITY, f64::min);
        let right = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let bottom = ys.iter().copied().fold(f64::INFINITY, f64::min);
        let top = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if right <= left || top <= bottom {
            return None;
        }
        quads.push(TextMarkupQuad {
            bottom,
            left,
            right,
            top,
        });
    }
    Some(quads)
}

pub(crate) fn ensure_markup_quad_points(
    candidate: &MarkupAnnotationCandidate,
) -> Option<(Vec<f64>, bool)> {
    if let Some(values) = &candidate.quad_points {
        to_text_markup_quads(values)?;
        return Some((values.clone(), false));
    }
    let rect = candidate.rect?;
    Some((rect_to_fallback_quad_points(rect), true))
}

pub(crate) fn number_to_content(value: f64) -> String {
    let rounded = value.round();
    if (value - rounded).abs() < 0.000_001 {
        return format!("{rounded:.0}");
    }
    let formatted = format!("{value:.4}");
    formatted
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

const MAX_SQUIGGLY_SEGMENTS: usize = 4_096;

/// Normalizes one finite convex 8-coordinate quad to `[TL, TR, BL, BR]` in its
/// text-relative axes. Adobe Z order stays `[0, 1, 2, 3]`; ISO perimeter order
/// `[BL, BR, TR, TL]` (baseline along edge `0 -> 1`) maps to `[3, 2, 0, 1]`.
pub(crate) fn normalize_markup_quad(quad: &[f64]) -> Option<[(f64, f64); 4]> {
    if quad.len() != 8 || quad.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let pts = [
        (quad[0], quad[1]),
        (quad[2], quad[3]),
        (quad[4], quad[5]),
        (quad[6], quad[7]),
    ];
    let convex_area = |order: [usize; 4]| -> Option<f64> {
        let mut area2 = 0.0;
        for i in 0..4 {
            let a = pts[order[i]];
            let b = pts[order[(i + 1) % 4]];
            area2 += a.0 * b.1 - b.0 * a.1;
        }
        if !area2.is_finite() || area2.abs() <= 1e-6 {
            return None;
        }
        let eps = 1e-9 * area2.abs();
        let mut all_pos = true;
        let mut all_neg = true;
        for i in 0..4 {
            let a = pts[order[i]];
            let b = pts[order[(i + 1) % 4]];
            let c = pts[order[(i + 2) % 4]];
            let cross = (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0);
            if !cross.is_finite() {
                return None;
            }
            all_pos &= cross > eps;
            all_neg &= cross < -eps;
        }
        (all_pos || all_neg).then_some(area2.abs())
    };
    let iso_area = convex_area([0, 1, 2, 3]);
    let adobe_area = convex_area([0, 1, 3, 2]);
    match (adobe_area, iso_area) {
        (Some(adobe), Some(iso)) if adobe >= iso => Some([pts[0], pts[1], pts[2], pts[3]]),
        (Some(_), None) => Some([pts[0], pts[1], pts[2], pts[3]]),
        (_, Some(_)) => Some([pts[3], pts[2], pts[0], pts[1]]),
        (None, None) => None,
    }
}

pub(crate) fn build_text_markup_appearance_stream(
    subtype: &str,
    values: &[f64],
    rect: PdfRect,
    color: RgbColor,
    opacity: f64,
) -> Option<Stream> {
    let rgb = [
        f64::from(color.r) / 255.0,
        f64::from(color.g) / 255.0,
        f64::from(color.b) / 255.0,
    ];
    build_text_markup_appearance_stream_with_color(subtype, values, rect, Some(&rgb), opacity, None)
}

/// Builds a text-markup Form XObject appearance stream in PDF space for any
/// DeviceGray, DeviceRGB or DeviceCMYK color (or `None` for transparent `/C []`),
/// carrying `/CA` once in `/GS0` and retaining `Multiply` for highlights unless
/// an explicit valid `blend_mode` overrides it.
pub(crate) fn build_text_markup_appearance_stream_with_color(
    subtype: &str,
    values: &[f64],
    rect: PdfRect,
    color: Option<&[f64]>,
    opacity: f64,
    blend_mode: Option<&Object>,
) -> Option<Stream> {
    if !opacity.is_finite()
        || !rect.x1.is_finite()
        || !rect.y1.is_finite()
        || !rect.x2.is_finite()
        || !rect.y2.is_finite()
        || rect.width() <= 0.0
        || rect.height() <= 0.0
        || values.len() < 8
        || !values.len().is_multiple_of(8)
    {
        return None;
    }
    if !matches!(
        subtype,
        "Highlight" | "Underline" | "StrikeOut" | "Squiggly"
    ) {
        return None;
    }
    let normalized_quads: Vec<[(f64, f64); 4]> = values
        .chunks_exact(8)
        .filter_map(normalize_markup_quad)
        .collect();
    if normalized_quads.is_empty() {
        return None;
    }

    let make_form = |resources: Dictionary, content: Vec<u8>| {
        let mut dict = Dictionary::new();
        dict.set("Type", Object::Name(b"XObject".to_vec()));
        dict.set("Subtype", Object::Name(b"Form".to_vec()));
        dict.set("BBox", rect_object(rect));
        dict.set(
            "Matrix",
            Object::Array(vec![
                Object::Integer(1),
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(1),
                Object::Integer(0),
                Object::Integer(0),
            ]),
        );
        dict.set("Resources", Object::Dictionary(resources));
        Stream::new(dict, content)
    };

    // An empty `/C []` denotes a transparent annotation: valid empty Form.
    let Some(color) = color else {
        return Some(make_form(Dictionary::new(), Vec::new()));
    };
    if !matches!(color.len(), 1 | 3 | 4) || color.iter().any(|value| !(0.0..=1.0).contains(value)) {
        return None;
    }

    let stroke_color = synthesized_appearance::colour_operands(color, false);
    let mut content = format!("q\n/GS0 gs\n{stroke_color}\n");
    let mut has_path = false;
    match subtype {
        "Highlight" => {
            let fill_color = synthesized_appearance::colour_operands(color, true);
            content.push_str(&format!("{fill_color}\n"));
            for [tl, tr, bl, br] in normalized_quads {
                let [p0, p1, p2, p3] = [tl, tr, br, bl]
                    .map(|(x, y)| format!("{} {}", number_to_content(x), number_to_content(y)));
                content.push_str(&format!("{p0} m\n{p1} l\n{p2} l\n{p3} l\nh\n"));
                has_path = true;
            }
            content.push_str("f\n");
        }
        "Underline" | "StrikeOut" => {
            content.push_str(&format!("{} w\n1 J\n", number_to_content(1.0)));
            for [tl, tr, bl, br] in normalized_quads {
                let (start, end) = if subtype == "Underline" {
                    (bl, br)
                } else {
                    (
                        ((tl.0 + bl.0) / 2.0, (tl.1 + bl.1) / 2.0),
                        ((tr.0 + br.0) / 2.0, (tr.1 + br.1) / 2.0),
                    )
                };
                content.push_str(&format!(
                    "{} {} m\n{} {} l\n",
                    number_to_content(start.0),
                    number_to_content(start.1),
                    number_to_content(end.0),
                    number_to_content(end.1),
                ));
                has_path = true;
            }
            content.push_str("S\n");
        }
        // Quartz/Preview does not synthesize Squiggly appearances from
        // QuadPoints, so keep its existing path in this shared form builder,
        // mapped along each quad's writing baseline and normal for slanted text.
        "Squiggly" => {
            content.push_str(&format!(
                "{} w\n1 J\n",
                number_to_content(SQUIGGLY_APPEARANCE_STROKE_WIDTH)
            ));
            for [tl, tr, bl, br] in normalized_quads {
                let dx = br.0 - bl.0;
                let dy = br.1 - bl.1;
                let base_len = dx.hypot(dy);
                if !base_len.is_finite() || base_len <= 1e-6 {
                    continue;
                }
                let ux = dx / base_len;
                let uy = dy / base_len;
                let hx = (tl.0 + tr.0 - bl.0 - br.0) / 2.0;
                let hy = (tl.1 + tr.1 - bl.1 - br.1) / 2.0;
                let (nx, ny) = if -uy * hx + ux * hy >= 0.0 {
                    (-uy, ux)
                } else {
                    (uy, -ux)
                };
                let height = (hx * nx + hy * ny).abs();
                if !height.is_finite() || height <= 1e-6 {
                    continue;
                }
                let amplitude = SQUIGGLY_APPEARANCE_MAX_AMPLITUDE.min(
                    SQUIGGLY_APPEARANCE_MIN_AMPLITUDE
                        .max(height * SQUIGGLY_APPEARANCE_AMPLITUDE_RATIO),
                );
                let raw_half_step = 1.5_f64.max(amplitude * 1.5);
                let half_step = raw_half_step.max(base_len / MAX_SQUIGGLY_SEGMENTS as f64);
                if !half_step.is_finite() || half_step <= 0.0 {
                    return None;
                }
                content.push_str(&format!(
                    "{} {} m\n",
                    number_to_content(bl.0),
                    number_to_content(bl.1),
                ));
                let mut t = 0.0;
                let mut up = true;
                let mut segments = 0usize;
                while t < base_len {
                    let next_t = base_len.min(t + half_step);
                    if next_t <= t || segments >= MAX_SQUIGGLY_SEGMENTS {
                        return None;
                    }
                    t = next_t;
                    segments += 1;
                    let offset = if up { 2.0 * amplitude } else { 0.0 };
                    let px = bl.0 + t * ux + offset * nx;
                    let py = bl.1 + t * uy + offset * ny;
                    content.push_str(&format!(
                        "{} {} l\n",
                        number_to_content(px),
                        number_to_content(py),
                    ));
                    up = !up;
                }
                has_path = true;
            }
            content.push_str("S\n");
        }
        _ => return None,
    }
    if !has_path {
        return None;
    }
    content.push_str("Q\n");

    let mut graphics_state = Dictionary::new();
    graphics_state.set("Type", Object::Name(b"ExtGState".to_vec()));
    graphics_state.set("CA", number_object(opacity.clamp(0.0, 1.0)));
    graphics_state.set("ca", number_object(opacity.clamp(0.0, 1.0)));
    if let Some(bm) = blend_mode {
        graphics_state.set("BM", bm.clone());
    } else if subtype == "Highlight" {
        graphics_state.set("BM", Object::Name(b"Multiply".to_vec()));
    }
    let mut graphics_states = Dictionary::new();
    graphics_states.set("GS0", Object::Dictionary(graphics_state));
    let mut resources = Dictionary::new();
    resources.set("ExtGState", Object::Dictionary(graphics_states));

    Some(make_form(resources, content.into_bytes()))
}

pub(crate) fn quad_points_object(values: &[f64]) -> Object {
    Object::Array(values.iter().map(|value| number_object(*value)).collect())
}

/// Return the stable PDF name used for a newly authored markup annotation.
///
/// PDF.js editor ids are not indirect object references, so they cannot be
/// used to find an annotation after a native append. Keeping the editor id in
/// `/NM` gives the next save a bounded page-local upsert key.
pub(crate) fn markup_annotation_name(hint: &MarkupSubtypeHint) -> Option<String> {
    let identity = (if hint.source.as_deref() == Some("pdf") {
        // Imported PDF annotations carry the PDF object reference in `id` and
        // the editor's canonical identity in `app_annotation_id`. Newly
        // authored editor annotations use `id` as their intended PDF name.
        hint.app_annotation_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                hint.id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            })
    } else {
        hint.id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                hint.app_annotation_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            })
    })
    .or_else(|| {
        hint.annotation_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty() && parse_pdfjs_annotation_object_id(value).is_none())
    })?;
    Some(identity.to_string())
}

fn candidate_markup_name(
    document: &impl PdfObjectSource,
    candidate: &MarkupAnnotationCandidate,
) -> Option<String> {
    document
        .dictionary(candidate.object_id)
        .ok()
        .and_then(read_annotation_name)
}

struct NamedMarkupHintIndex {
    by_name: HashMap<String, (Vec<usize>, usize)>,
    has_legacy_prefix: bool,
}

impl NamedMarkupHintIndex {
    fn new(page_hints: &[MarkupHintState]) -> Self {
        let mut by_name: HashMap<String, (Vec<usize>, usize)> = HashMap::new();
        let mut has_legacy_prefix = false;
        for (index, state) in page_hints.iter().enumerate() {
            if state.consumed {
                continue;
            }
            if let Some(hint_name) = markup_annotation_name(&state.hint) {
                if hint_name.starts_with("evb-markup:") {
                    has_legacy_prefix = true;
                }
                by_name
                    .entry(hint_name)
                    .or_insert_with(|| (Vec::new(), 0))
                    .0
                    .push(index);
            }
        }
        Self {
            by_name,
            has_legacy_prefix,
        }
    }

    fn find_for_candidate(
        &mut self,
        document: &impl PdfObjectSource,
        candidate: &MarkupAnnotationCandidate,
        page_hints: &[MarkupHintState],
    ) -> Option<usize> {
        if self.by_name.is_empty() {
            return None;
        }
        let candidate_name = candidate_markup_name(document, candidate)?;
        let mut best: Option<usize> = None;
        let mut check_key = |key: &str| {
            if let Some((indices, cursor)) = self.by_name.get_mut(key) {
                while let Some(&index) = indices.get(*cursor) {
                    if !page_hints[index].consumed {
                        best = Some(best.map_or(index, |current| current.min(index)));
                        break;
                    }
                    *cursor += 1;
                }
            }
        };
        check_key(&candidate_name);
        if let Some(stripped) = candidate_name.strip_prefix("evb-markup:") {
            check_key(stripped);
        }
        if self.has_legacy_prefix {
            let prefixed = format!("evb-markup:{candidate_name}");
            check_key(&prefixed);
        }
        best
    }
}

pub(crate) fn is_new_markup_hint(state: &MarkupHintState) -> bool {
    !state.consumed && is_new_markup_hint_data(&state.hint)
}

pub(crate) fn is_new_markup_hint_data(hint: &MarkupSubtypeHint) -> bool {
    if markup_annotation_name(hint).is_none() {
        return false;
    }
    if hint
        .annotation_id
        .as_deref()
        .and_then(parse_pdfjs_annotation_object_id)
        .is_some()
    {
        return false;
    }
    matches!(hint.source.as_deref(), Some("editor") | Some("editor-live"))
}

pub(crate) fn markup_hint_pdf_quads(
    hint: &MarkupSubtypeHint,
    page_view: PdfRect,
    page_rotation: i64,
) -> Result<(Vec<f64>, PdfRect)> {
    let geometry = hint
        .markup_geometry
        .as_deref()
        .filter(|rects| !rects.is_empty());
    if geometry.is_some_and(|rects| rects.len() > MAX_MARKUP_GEOMETRY_ITEMS) {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Too many text-markup geometry rectangles",
        ));
    }

    let mut values = Vec::new();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut append_rect = |marker_rect: MarkerRect| -> Result<()> {
        validate_marker_rect(marker_rect)?;
        let marker_right = marker_rect.left + marker_rect.width;
        let marker_bottom = marker_rect.top + marker_rect.height;
        let points = [
            pdf_point_from_marker_point(
                marker_rect.left,
                marker_rect.top,
                page_view,
                page_rotation,
            ),
            pdf_point_from_marker_point(marker_right, marker_rect.top, page_view, page_rotation),
            pdf_point_from_marker_point(marker_rect.left, marker_bottom, page_view, page_rotation),
            pdf_point_from_marker_point(marker_right, marker_bottom, page_view, page_rotation),
        ];
        for (x, y) in points {
            if !x.is_finite() || !y.is_finite() {
                return Err("Text-markup geometry produced a non-finite point".into());
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        values.extend([
            points[0].0,
            points[0].1,
            points[1].0,
            points[1].1,
            points[2].0,
            points[2].1,
            points[3].0,
            points[3].1,
        ]);
        Ok(())
    };
    if let Some(rects) = geometry {
        for marker_rect in rects {
            append_rect(*marker_rect)?;
        }
    } else {
        append_rect(hint.marker_rect)?;
    }
    if values.is_empty() || max_x <= min_x || max_y <= min_y {
        return Err("Text-markup hint has no usable geometry".into());
    }
    Ok((
        values,
        PdfRect {
            x1: min_x,
            y1: min_y,
            x2: max_x,
            y2: max_y,
        },
    ))
}

fn create_markup_annotation(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    page_view: PdfRect,
    page_rotation: i64,
    hint: &MarkupSubtypeHint,
    modified_at: &str,
) -> Result<ObjectId> {
    let name = markup_annotation_name(hint)
        .ok_or("New text-markup annotation is missing a stable identity")?;
    let subtype_name = markup_subtype_pdf_name(&hint.subtype)
        .ok_or("Invalid text-markup subtype for native creation")?;
    let (quad_points, rect) = markup_hint_pdf_quads(hint, page_view, page_rotation)?;
    let target_color = resolve_hint_target_color(&hint.subtype, hint.color.as_deref());
    let appearance_color = target_color.unwrap_or_else(|| default_markup_color(&hint.subtype));
    let appearance = build_text_markup_appearance_stream(
        &hint.subtype,
        &quad_points,
        rect,
        appearance_color,
        hint.opacity.unwrap_or(1.0),
    )
    .ok_or("Text-markup geometry could not produce an appearance")?;
    let appearance_ref = document.add_object(appearance);

    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"Annot".to_vec()));
    dict.set("Subtype", Object::Name(subtype_name.as_bytes().to_vec()));
    dict.set("F", Object::Integer(4));
    dict.set("P", Object::Reference(page_id));
    dict.set("Rect", rect_object(rect));
    dict.set("QuadPoints", quad_points_object(&quad_points));
    dict.set(
        "NM",
        Object::String(encode_pdf_text_string(&name), StringFormat::Hexadecimal),
    );
    if let Some(color) = target_color {
        write_markup_color(&mut dict, color);
    }
    if let Some(author) = hint.author.as_deref() {
        dict.set(
            "T",
            Object::String(encode_pdf_text_string(author), StringFormat::Hexadecimal),
        );
    }
    if let Some(contents) = hint.contents.as_deref() {
        dict.set(
            "Contents",
            Object::String(encode_pdf_text_string(contents), StringFormat::Hexadecimal),
        );
    }
    if let Some(opacity) = hint.opacity {
        dict.set("CA", number_object(opacity));
    } else {
        dict.set("CA", Object::Integer(1));
    }
    let creation_date = hint
        .created_at
        .or(hint.modified_at)
        .map(timestamp_millis_to_pdf_date_utc)
        .unwrap_or_else(|| modified_at.to_string());
    let modification_date = hint
        .modified_at
        .map(timestamp_millis_to_pdf_date_utc)
        .unwrap_or_else(|| modified_at.to_string());
    dict.set(
        "CreationDate",
        Object::string_literal(creation_date.into_bytes()),
    );
    dict.set("M", Object::string_literal(modification_date.into_bytes()));
    attach_markup_appearance(&mut dict, appearance_ref);

    let object_id = document.new_object_id();
    document.put_object(object_id, Object::Dictionary(dict));
    Ok(object_id)
}

fn default_markup_color(subtype: &str) -> RgbColor {
    if subtype == "Highlight" {
        RgbColor {
            r: 255,
            g: 255,
            b: 0,
        }
    } else {
        RgbColor { r: 0, g: 0, b: 0 }
    }
}

fn attach_markup_appearance(dict: &mut Dictionary, appearance_ref: ObjectId) {
    let mut appearance = Dictionary::new();
    appearance.set("N", Object::Reference(appearance_ref));
    dict.set("AP", Object::Dictionary(appearance));
}

struct MarkupRewrite<'a> {
    target_subtype: &'a str,
    color: Option<&'a str>,
    opacity: Option<f64>,
    contents: Option<&'a str>,
    author: Option<&'a str>,
    identity_name: Option<&'a str>,
    modified_at: &'a str,
    geometry: Option<(&'a MarkupSubtypeHint, PdfRect, i64)>,
}

fn apply_markup_rewrite_to_object_with_options(
    document: &mut impl PdfObjectStore,
    candidate: &MarkupAnnotationCandidate,
    rewrite: MarkupRewrite<'_>,
    listing: &OnceCell<AnnotationListing>,
) -> Result<bool> {
    let MarkupRewrite {
        target_subtype,
        color,
        opacity,
        contents,
        author,
        identity_name,
        modified_at,
        geometry,
    } = rewrite;
    let target_color = resolve_hint_target_color(target_subtype, color);
    let mut modified = false;
    let mut appearance_rect = candidate.rect;
    let authoritative_geometry = geometry
        .filter(|(hint, _, _)| {
            hint.markup_geometry
                .as_ref()
                .is_some_and(|rects| !rects.is_empty())
        })
        .map(|(hint, page_view, page_rotation)| {
            markup_hint_pdf_quads(hint, page_view, page_rotation)
        })
        .transpose()?
        .filter(|(values, _)| {
            // The reader exposes bounds, not source corners. Equal bounds are
            // the same geometry, even when the source quad is skewed.
            !candidate
                .quad_points
                .as_deref()
                .and_then(to_text_markup_quads)
                .zip(to_text_markup_quads(values))
                .is_some_and(|(existing, requested)| {
                    existing.len() == requested.len()
                        && existing.iter().zip(&requested).all(|(left, right)| {
                            [
                                (left.left, right.left),
                                (left.right, right.right),
                                (left.bottom, right.bottom),
                                (left.top, right.top),
                            ]
                            .into_iter()
                            .all(|(left, right)| (left - right).abs() <= 0.000_001)
                        })
                })
        });
    let (quad_points, quad_points_changed) =
        if let Some((values, rect)) = authoritative_geometry.as_ref() {
            appearance_rect = Some(*rect);
            let changed = candidate.quad_points.as_ref().is_none_or(|existing| {
                existing.len() != values.len()
                    || existing
                        .iter()
                        .zip(values.iter())
                        .any(|(left, right)| (left - right).abs() > 0.000_001)
            });
            let rect_changed = candidate.rect.is_none_or(|existing| {
                [
                    (existing.x1, rect.x1),
                    (existing.y1, rect.y1),
                    (existing.x2, rect.x2),
                    (existing.y2, rect.y2),
                ]
                .into_iter()
                .any(|(left, right)| (left - right).abs() > 0.000_001)
            });
            modified |= changed || rect_changed;
            (Some(values.clone()), changed || rect_changed)
        } else if let Some((values, changed)) = ensure_markup_quad_points(candidate) {
            (Some(values), changed)
        } else {
            (None, false)
        };
    // An absent /CA is the PDF default, fully opaque.
    let opacity_changed =
        opacity.is_some_and(|target| (candidate.opacity.unwrap_or(1.0) - target).abs() > 0.000_001);
    modified |= candidate.subtype != target_subtype;
    modified |= target_color.is_some_and(|target| Some(target) != candidate.color);
    modified |= opacity_changed;
    modified |= contents.is_some() || author.is_some();
    // A matched explicit style hint is a valid upsert even when its scalar
    // values already match (the append writer still records the revision).
    modified |= color.is_some() || opacity.is_some();
    let identity_name = identity_name
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let identity_name_needs_write = identity_name.is_some()
        && document
            .dictionary(candidate.object_id)
            .ok()
            .and_then(read_annotation_name)
            .is_none();
    modified |= identity_name_needs_write;
    let appearance_changed = quad_points_changed
        || candidate.subtype != target_subtype
        || target_color.is_some_and(|target| Some(target) != candidate.color)
        || opacity_changed
        || !candidate.has_appearance;
    let appearance_ref = if appearance_changed {
        let values = quad_points
            .as_deref()
            .ok_or("Text-markup annotation has no usable QuadPoints")?;
        let rect = appearance_rect.ok_or("Text-markup annotation has no appearance bounds")?;
        let appearance_color = target_color
            .or(candidate.color)
            .unwrap_or_else(|| default_markup_color(target_subtype));
        let appearance_opacity = opacity.or(candidate.opacity).unwrap_or(1.0);
        Some(
            document.add_object(
                build_text_markup_appearance_stream(
                    target_subtype,
                    values,
                    rect,
                    appearance_color,
                    appearance_opacity,
                )
                .ok_or("Text-markup geometry could not produce an appearance")?,
            ),
        )
    } else {
        None
    };
    modified |= appearance_ref.is_some();
    if !modified {
        return Ok(false);
    }

    let dict = document.dictionary_mut(candidate.object_id)?;
    if let Some(author) = author {
        dict.set(
            "T",
            Object::String(encode_pdf_text_string(author), StringFormat::Hexadecimal),
        );
    }
    if identity_name_needs_write {
        write_annotation_name(
            dict,
            identity_name.expect("identity name was checked before mutation"),
        );
    }
    if let Some(color) = target_color {
        if Some(color) != candidate.color {
            write_markup_color(dict, color);
        }
    }
    if let Some(opacity) = opacity {
        if candidate
            .opacity
            .is_none_or(|actual| (actual - opacity).abs() > 0.000_001)
        {
            dict.set("CA", number_object(opacity));
        }
    } else if candidate.opacity.is_none() {
        // Appearance streams are rendered under the annotation opacity. Make
        // that source explicit even for a full-opacity imported annotation.
        dict.set("CA", Object::Integer(1));
    }
    if let Some((_, rect)) = authoritative_geometry.as_ref() {
        dict.set("Rect", rect_object(*rect));
    }
    if let Some(values) = quad_points {
        if authoritative_geometry.is_some() || candidate.quad_points.is_none() {
            dict.set("QuadPoints", quad_points_object(&values));
        }
    }
    if candidate.subtype != target_subtype {
        let pdf_name =
            markup_subtype_pdf_name(target_subtype).ok_or("Invalid text-markup subtype")?;
        dict.set("Subtype", Object::Name(pdf_name.as_bytes().to_vec()));
    }
    if let Some(ap_ref) = appearance_ref {
        attach_markup_appearance(dict, ap_ref);
    }
    if let Some(contents) = contents {
        let listing = listing.get_or_init(|| AnnotationListing::new(document));
        update_annotation_text_by_ref_with_listing(
            document,
            listing,
            candidate.object_id,
            contents,
            modified_at,
        )?;
    }
    Ok(true)
}

pub(crate) fn create_markup_candidate(
    document: &impl PdfObjectSource,
    page_view: PdfRect,
    page_rotation: i64,
    object_id: ObjectId,
    page_markup_index: u32,
) -> Option<MarkupAnnotationCandidate> {
    let dict = document.dictionary(object_id).ok()?;
    let subtype = canonical_markup_subtype(dict)?;
    let rect = read_pdf_rect_from_dict(document, dict);
    Some(MarkupAnnotationCandidate {
        color: read_markup_color(document, dict),
        opacity: dict
            .get(b"CA")
            .ok()
            .and_then(|object| document.resolved(object).ok())
            .and_then(|object| object_to_f64(object).ok())
            .filter(|value| value.is_finite()),
        has_appearance: dict.get(b"AP").is_ok(),
        marker_rect: rect
            .and_then(|rect| marker_rect_from_pdf_rect(rect, page_view, page_rotation)),
        object_id,
        page_markup_index,
        quad_points: read_markup_quad_points(document, dict),
        rect,
        ref_tag: format_pdfjs_annotation_ref(object_id),
        subtype,
    })
}

fn markup_hints_by_page(markup: &MarkupMutation) -> Result<HashMap<u32, Vec<MarkupHintState>>> {
    let mut hints_by_page: HashMap<u32, Vec<MarkupHintState>> = HashMap::new();
    for hint_state in dedupe_markup_subtype_hints(&markup.hints)? {
        hints_by_page
            .entry(hint_state.hint.page_index)
            .or_default()
            .push(hint_state);
    }
    Ok(hints_by_page)
}

/// Resolve only the pages that a markup mutation can touch.
///
/// Geometry-only hints identify a page by number. Explicit hint references can
/// identify their owner through the annotation's `/P` back reference, which
/// also lets a stale page hint reach the correct page. The returned map is
/// keyed by page object so an owner page and a numbered page are processed at
/// most once.
fn resolve_markup_page_targets(
    document: &impl PdfObjectSource,
    page_resolver: &PageLookup<'_>,
    hints_by_page: HashMap<u32, Vec<MarkupHintState>>,
) -> Result<BTreeMap<ObjectId, Vec<MarkupHintState>>> {
    let mut targets: BTreeMap<ObjectId, Vec<MarkupHintState>> = BTreeMap::new();

    for (page_index, hints) in hints_by_page {
        let mut numbered_page_id = None;
        for hint in hints {
            let owner_page_id = hint
                .annotation_ref
                .as_deref()
                .and_then(parse_pdfjs_annotation_object_id)
                .and_then(|annotation_id| annotation_page_id(document, annotation_id));
            let page_id = if let Some(owner_page_id) = owner_page_id {
                owner_page_id
            } else {
                match numbered_page_id {
                    Some(page_id) => page_id,
                    None => {
                        let page_number = page_index
                            .checked_add(1)
                            .ok_or("Invalid text-markup hint page index")?;
                        let page_id = page_resolver.page_id(document, page_number)?;
                        numbered_page_id = Some(page_id);
                        page_id
                    }
                }
            };
            targets.entry(page_id).or_default().push(hint);
        }
    }

    Ok(targets)
}

#[cfg(test)]
pub(crate) fn rewrite_page_markup_subtypes(
    document: &mut impl PdfObjectStore,
    candidates: &[MarkupAnnotationCandidate],
    page_hints: &mut [MarkupHintState],
    page_view: PdfRect,
    page_rotation: i64,
    modified_at: &str,
) -> Result<bool> {
    let listing = OnceCell::new();
    rewrite_page_markup_subtypes_with_listing(
        document,
        candidates,
        page_hints,
        page_view,
        page_rotation,
        modified_at,
        &listing,
    )
}

fn rewrite_page_markup_subtypes_with_listing(
    document: &mut impl PdfObjectStore,
    candidates: &[MarkupAnnotationCandidate],
    page_hints: &mut [MarkupHintState],
    page_view: PdfRect,
    page_rotation: i64,
    modified_at: &str,
    listing: &OnceCell<AnnotationListing>,
) -> Result<bool> {
    let mut rewritten = false;
    let mut unmatched_candidates = Vec::new();
    let hints_by_ref = index_markup_hints_by_ref(page_hints);
    let mut hints_by_name = NamedMarkupHintIndex::new(page_hints);

    for candidate in candidates {
        if let Some(hint_index) = hints_by_name.find_for_candidate(document, candidate, page_hints)
        {
            page_hints[hint_index].consumed = true;
            let hint = page_hints[hint_index].hint.clone();
            rewritten = apply_markup_rewrite_to_object_with_options(
                document,
                candidate,
                MarkupRewrite {
                    target_subtype: &hint.subtype,
                    color: hint.color.as_deref(),
                    opacity: hint.opacity,
                    contents: hint.contents.as_deref(),
                    author: hint.author.as_deref(),
                    identity_name: markup_annotation_name(&hint).as_deref(),
                    modified_at,
                    geometry: Some((&hint, page_view, page_rotation)),
                },
                listing,
            )? || rewritten;
            continue;
        }

        if let Some(hint_index) =
            find_exact_ref_highlight_preservation_hint(page_hints, candidate, &hints_by_ref)
        {
            let hint = page_hints[hint_index].hint.clone();
            consume_exact_ref_hints(page_hints, candidate, &hints_by_ref);
            rewritten = apply_markup_rewrite_to_object_with_options(
                document,
                candidate,
                MarkupRewrite {
                    target_subtype: &hint.subtype,
                    color: hint.color.as_deref(),
                    opacity: hint.opacity,
                    contents: hint.contents.as_deref(),
                    author: hint.author.as_deref(),
                    identity_name: markup_annotation_name(&hint).as_deref(),
                    modified_at,
                    geometry: Some((&hint, page_view, page_rotation)),
                },
                listing,
            )? || rewritten;
            continue;
        }

        if let Some(hint_index) =
            find_best_exact_ref_hint_for_candidate(page_hints, candidate, &hints_by_ref)
        {
            page_hints[hint_index].consumed = true;
            let hint = page_hints[hint_index].hint.clone();
            rewritten = apply_markup_rewrite_to_object_with_options(
                document,
                candidate,
                MarkupRewrite {
                    target_subtype: &hint.subtype,
                    color: hint.color.as_deref(),
                    opacity: hint.opacity,
                    contents: hint.contents.as_deref(),
                    author: hint.author.as_deref(),
                    identity_name: markup_annotation_name(&hint).as_deref(),
                    modified_at,
                    geometry: Some((&hint, page_view, page_rotation)),
                },
                listing,
            )? || rewritten;
            continue;
        }

        unmatched_candidates.push(candidate.clone());
    }

    if page_hints.is_empty() || unmatched_candidates.is_empty() {
        return Ok(rewritten);
    }

    for (candidate_index, hint_index) in
        assign_subtype_hints_to_candidates(page_hints, &unmatched_candidates)?
    {
        page_hints[hint_index].consumed = true;
        let hint = page_hints[hint_index].hint.clone();
        let candidate = &unmatched_candidates[candidate_index];
        rewritten = apply_markup_rewrite_to_object_with_options(
            document,
            candidate,
            MarkupRewrite {
                target_subtype: &hint.subtype,
                color: hint.color.as_deref(),
                opacity: hint.opacity,
                contents: hint.contents.as_deref(),
                author: hint.author.as_deref(),
                identity_name: markup_annotation_name(&hint).as_deref(),
                modified_at,
                geometry: Some((&hint, page_view, page_rotation)),
            },
            listing,
        )? || rewritten;
    }
    Ok(rewritten)
}

fn create_new_markup_annotations(
    document: &mut impl PdfObjectStore,
    page_id: ObjectId,
    page_view: PdfRect,
    page_rotation: i64,
    page_hints: &mut [MarkupHintState],
    modified_at: &str,
    mut identity_bindings: Option<&mut Vec<AnnotationIdentityBinding>>,
) -> Result<bool> {
    let mut created = Vec::new();
    for state in page_hints.iter_mut() {
        if !is_new_markup_hint(state) {
            continue;
        }
        let app_annotation_id = identity_bindings.as_ref().map(|_| {
            state
                .hint
                .app_annotation_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or("New text-markup annotation is missing canonical annotation identity")
        });
        let app_annotation_id = match app_annotation_id {
            Some(result) => Some(result?),
            None => None,
        };
        let object_id = create_markup_annotation(
            document,
            page_id,
            page_view,
            page_rotation,
            &state.hint,
            modified_at,
        )?;
        state.consumed = true;
        created.push(object_id);
        if let Some(bindings) = identity_bindings.as_mut() {
            bindings.push(AnnotationIdentityBinding {
                annotation_id: app_annotation_id
                    .expect("binding mode validates canonical annotation identity")
                    .to_string(),
                pdf_ref: format!("{} {} R", object_id.0, object_id.1),
            });
        }
    }
    if created.is_empty() {
        return Ok(false);
    }
    append_annots_to_page(document, page_id, &created)?;
    Ok(true)
}

pub(crate) fn apply_markup_mutations(
    document: &mut impl PdfObjectStore,
    markup: &MarkupMutation,
    modified_at: &str,
) -> Result<()> {
    apply_markup_mutations_internal(document, markup, modified_at, None)
}

pub(crate) fn apply_markup_mutations_with_bindings(
    document: &mut impl PdfObjectStore,
    markup: &MarkupMutation,
    modified_at: &str,
    identity_bindings: &mut Vec<AnnotationIdentityBinding>,
) -> Result<()> {
    apply_markup_mutations_internal(document, markup, modified_at, Some(identity_bindings))
}

pub(crate) fn apply_markup_mutations_internal(
    document: &mut impl PdfObjectStore,
    markup: &MarkupMutation,
    modified_at: &str,
    mut identity_bindings: Option<&mut Vec<AnnotationIdentityBinding>>,
) -> Result<()> {
    let hints_by_page = markup_hints_by_page(markup)?;
    let page_resolver = PageLookup::new(document, document.located_pages())?;
    let page_targets = resolve_markup_page_targets(document, &page_resolver, hints_by_page)?;
    let listing = OnceCell::new();
    let mut modified = false;

    for (page_id, mut page_hints) in page_targets {
        let page_view = resolve_page_view(document, page_id)?;
        let page_rotation = resolve_page_rotation(document, page_id)?;
        let annots = get_page_annots(document, page_id)?;
        let mut candidates = Vec::new();
        let mut page_markup_index = 0_u32;
        for object_id in annots
            .iter()
            .filter_map(|object| object.as_reference().ok())
        {
            if let Some(candidate) = create_markup_candidate(
                document,
                page_view,
                page_rotation,
                object_id,
                page_markup_index,
            ) {
                candidates.push(candidate);
                page_markup_index += 1;
            }
        }
        modified = rewrite_page_markup_subtypes_with_listing(
            document,
            &candidates,
            &mut page_hints,
            page_view,
            page_rotation,
            modified_at,
            &listing,
        )? || modified;
        modified = create_new_markup_annotations(
            document,
            page_id,
            page_view,
            page_rotation,
            &mut page_hints,
            modified_at,
            identity_bindings.as_deref_mut(),
        )? || modified;
    }

    if !modified {
        return Err("Text-markup mutation did not modify the document".into());
    }
    Ok(())
}
