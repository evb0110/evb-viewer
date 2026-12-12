//! Resolution and coordinate mapping for visible annotation normal appearance
//! streams (`/AP /N` and widget `/AS` states), matching EVB's pinned PDF.js
//! `PDFPageProxy.extractTextContent({ includeAnnotationText: true })`.

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use super::pdf_helpers::{
    normalize_zero, object_to_finite_f64, resolve_object, LoadedResources, Matrix2D,
};
use super::{Decline, Limits};

const ANNOTATION_FLAG_HIDDEN: u32 = 1 << 1;
const ANNOTATION_FLAG_NOVIEW: u32 = 1 << 5;

/// One visible annotation's resolved `/AP /N` stream, appearance-to-page affine
/// transform, and optional local `/Resources` dictionary.
pub(super) struct AnnotationAppearance<'a> {
    pub(super) stream_id: Option<ObjectId>,
    pub(super) stream: &'a Stream,
    pub(super) matrix: Matrix2D,
}

/// Collects visible normal appearance streams (`/AP /N`) in `/Annots` order.
///
/// - Skips `Hidden` (bit 2) and `NoView` (bit 6) annotations before inspecting
///   `/Rect` or `/AP`.
/// - Skips annotations with missing/degenerate `/Rect`, missing `/AP` or `/N`,
///   or an `/AP /N` state subdictionary whose `/AS` is absent or unmatched.
/// - Fails closed (`Err(Decline)`) on malformed `/Annots`, unresolved indirect
///   references (for example, unread sparse annotation metadata), invalid
///   appearance `/Resources`, non-finite transforms, or work-limit overflow.
pub(super) fn collect_visible_annotation_appearances<'a>(
    document: &'a Document,
    page_id: ObjectId,
    page_dict: &'a Dictionary,
    limits: Limits,
) -> Result<Vec<AnnotationAppearance<'a>>, Decline> {
    if page_dict.has(b"Annots") && !crate::pdf_source::has_annotations(document, page_dict) {
        return Ok(Vec::new());
    }
    let raw_annots = crate::page_geometry::resolve_inherited_object(document, page_id, b"Annots")
        .map_err(|_| Decline::MalformedPageStructure)?;
    let Some(raw_annots) = raw_annots else {
        return Ok(Vec::new());
    };
    let (_, resolved_annots) =
        resolve_object(document, raw_annots).ok_or(Decline::AnnotationTextUnsupported)?;
    let annots = match resolved_annots {
        Object::Null => return Ok(Vec::new()),
        Object::Array(items) => items,
        _ => return Err(Decline::MalformedPageStructure),
    };
    if annots.len() > limits.max_annotations {
        return Err(Decline::BudgetExceeded);
    }

    let mut appearances = Vec::new();
    for raw_annot in annots {
        let (_, resolved_annot) =
            resolve_object(document, raw_annot).ok_or(Decline::AnnotationTextUnsupported)?;
        let annot_dict = match resolved_annot {
            Object::Null => continue,
            Object::Dictionary(dict) => dict,
            _ => return Err(Decline::MalformedPageStructure),
        };

        let Some(rect) = visible_rect(document, annot_dict)? else {
            continue;
        };

        let Some((stream_id, stream)) = resolve_normal_appearance_stream(document, annot_dict)?
        else {
            continue;
        };

        if appearances.len() >= limits.max_annotation_appearances {
            return Err(Decline::BudgetExceeded);
        }

        let matrix = compute_appearance_matrix(document, &stream.dict, rect)?;

        appearances.push(AnnotationAppearance {
            stream_id,
            stream,
            matrix,
        });
    }

    Ok(appearances)
}

/// The sparse loader already resolved the reference chains for /F and /Rect.
/// If either is malformed the extractor reports the error before requesting the stream.
pub(crate) fn has_visible_rect(document: &Document, dict: &Dictionary) -> bool {
    matches!(visible_rect(document, dict), Ok(Some(_)))
}

fn visible_rect(document: &Document, dict: &Dictionary) -> Result<Option<[f64; 4]>, Decline> {
    let flags = resolve_annotation_flags(document, dict)?;
    if flags & (ANNOTATION_FLAG_HIDDEN | ANNOTATION_FLAG_NOVIEW) != 0 {
        return Ok(None);
    }
    Ok(resolve_normal_rect(document, dict)?.filter(|r| r[2] > r[0] && r[3] > r[1]))
}

fn resolve_annotation_flags(document: &Document, annot_dict: &Dictionary) -> Result<u32, Decline> {
    let Ok(raw_flags) = annot_dict.get(b"F") else {
        return Ok(0);
    };
    let (_, resolved) =
        resolve_object(document, raw_flags).ok_or(Decline::AnnotationTextUnsupported)?;
    Ok(match *resolved {
        Object::Integer(v) => (v as i32) as u32,
        Object::Real(v) if v.is_finite() => ((v as i64) as i32) as u32,
        _ => 0,
    })
}

fn resolve_rect_array(document: &Document, raw: &Object) -> Result<Option<[f64; 4]>, Decline> {
    let (_, resolved) = resolve_object(document, raw).ok_or(Decline::AnnotationTextUnsupported)?;
    let Object::Array(items) = resolved else {
        return Ok(None);
    };
    if items.len() != 4 {
        return Ok(None);
    }
    let mut out = [0.0; 4];
    for (slot, item) in out.iter_mut().zip(items.iter()) {
        let (_, item_resolved) =
            resolve_object(document, item).ok_or(Decline::AnnotationTextUnsupported)?;
        let Some(num) = object_to_finite_f64(item_resolved) else {
            return Ok(None);
        };
        *slot = num;
    }
    Ok(Some(out))
}

fn resolve_normal_rect(
    document: &Document,
    annot_dict: &Dictionary,
) -> Result<Option<[f64; 4]>, Decline> {
    let Ok(raw_rect) = annot_dict.get(b"Rect") else {
        return Ok(None);
    };
    let Some([x1, y1, x2, y2]) = resolve_rect_array(document, raw_rect)? else {
        return Ok(None);
    };
    Ok(Some([x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)]))
}

fn resolve_normal_appearance_stream<'a>(
    document: &'a Document,
    annot_dict: &'a Dictionary,
) -> Result<Option<(Option<ObjectId>, &'a Stream)>, Decline> {
    let Ok(raw_ap) = annot_dict.get(b"AP") else {
        return Ok(None);
    };
    let (_, resolved_ap) =
        resolve_object(document, raw_ap).ok_or(Decline::AnnotationTextUnsupported)?;
    let Object::Dictionary(ap_dict) = resolved_ap else {
        return Ok(None);
    };

    let Ok(raw_n) = ap_dict.get(b"N") else {
        return Ok(None);
    };
    let (n_id, resolved_n) =
        resolve_object(document, raw_n).ok_or(Decline::AnnotationTextUnsupported)?;
    match resolved_n {
        Object::Stream(stream) => Ok(Some((n_id, stream))),
        Object::Dictionary(state_dict) => {
            let Ok(raw_as) = annot_dict.get(b"AS") else {
                return Ok(None);
            };
            let (_, resolved_as) =
                resolve_object(document, raw_as).ok_or(Decline::AnnotationTextUnsupported)?;
            let Object::Name(state_name) = resolved_as else {
                return Ok(None);
            };
            let Ok(raw_state) = state_dict.get(state_name) else {
                return Ok(None);
            };
            let (state_id, resolved_state) =
                resolve_object(document, raw_state).ok_or(Decline::AnnotationTextUnsupported)?;
            match resolved_state {
                Object::Stream(stream) => Ok(Some((state_id, stream))),
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

fn resolve_appearance_matrix(
    document: &Document,
    appearance_dict: &Dictionary,
) -> Result<Matrix2D, Decline> {
    let Ok(raw_matrix) = appearance_dict.get(b"Matrix") else {
        return Ok(Matrix2D::IDENTITY);
    };
    let (_, resolved) =
        resolve_object(document, raw_matrix).ok_or(Decline::AnnotationTextUnsupported)?;
    let Object::Array(items) = resolved else {
        return Ok(Matrix2D::IDENTITY);
    };
    if items.len() != 6 {
        return Ok(Matrix2D::IDENTITY);
    }
    let mut vals = [0.0; 6];
    for (slot, item) in vals.iter_mut().zip(items.iter()) {
        let (_, item_resolved) =
            resolve_object(document, item).ok_or(Decline::AnnotationTextUnsupported)?;
        let Some(num) = object_to_finite_f64(item_resolved) else {
            return Ok(Matrix2D::IDENTITY);
        };
        *slot = num;
    }
    Ok(Matrix2D {
        a: vals[0],
        b: vals[1],
        c: vals[2],
        d: vals[3],
        e: vals[4],
        f: vals[5],
    })
}

fn compute_appearance_matrix(
    document: &Document,
    appearance_dict: &Dictionary,
    rect: [f64; 4],
) -> Result<Matrix2D, Decline> {
    let fallback_bbox = [0.0, 0.0, rect[2] - rect[0], rect[3] - rect[1]];
    let bbox = match appearance_dict.get(b"BBox") {
        Ok(raw_bbox) => resolve_rect_array(document, raw_bbox)?.unwrap_or(fallback_bbox),
        Err(_) => fallback_bbox,
    };
    let matrix = resolve_appearance_matrix(document, appearance_dict)?;
    let [min_x, min_y, max_x, max_y] = axial_aligned_bounding_box(bbox, matrix)?;

    let transform = if min_x == max_x || min_y == max_y {
        Matrix2D {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: normalize_zero(rect[0]),
            f: normalize_zero(rect[1]),
        }
    } else {
        let rw = rect[2] - rect[0];
        let rh = rect[3] - rect[1];
        let bw = max_x - min_x;
        let bh = max_y - min_y;
        let sx = rw / bw;
        let sy = rh / bh;
        // Match PDF.js left-to-right IEEE-754 evaluation order:
        // `rect[0] - minX * (rect[2] - rect[0]) / (maxX - minX)`
        let tx = rect[0] - min_x * rw / bw;
        let ty = rect[1] - min_y * rh / bh;
        if !(sx.is_finite() && sy.is_finite() && tx.is_finite() && ty.is_finite()) {
            return Err(Decline::SingularOrNonFiniteTransform);
        }
        Matrix2D {
            a: normalize_zero(sx),
            b: 0.0,
            c: 0.0,
            d: normalize_zero(sy),
            e: normalize_zero(tx),
            f: normalize_zero(ty),
        }
    };

    // Matches PDF.js `Util.transform(transform, matrix)`.
    matrix.concat_onto(transform)
}

fn axial_aligned_bounding_box(rect: [f64; 4], m: Matrix2D) -> Result<[f64; 4], Decline> {
    let [r0, r1, r2, r3] = rect;
    let mut a0 = m.a * r0 + m.e;
    let mut a2 = a0;
    let mut a1 = m.a * r2 + m.e;
    let mut a3 = a1;
    let mut b0 = m.d * r1 + m.f;
    let mut b2 = b0;
    let mut b1 = m.d * r3 + m.f;
    let mut b3 = b1;
    if m.b != 0.0 || m.c != 0.0 {
        let m1r0 = m.b * r0;
        let m1r2 = m.b * r2;
        let m2r1 = m.c * r1;
        let m2r3 = m.c * r3;
        a0 += m2r1;
        a3 += m2r1;
        a1 += m2r3;
        a2 += m2r3;
        b0 += m1r0;
        b3 += m1r0;
        b1 += m1r2;
        b2 += m1r2;
    }
    let min_x = a0.min(a1).min(a2).min(a3);
    let min_y = b0.min(b1).min(b2).min(b3);
    let max_x = a0.max(a1).max(a2).max(a3);
    let max_y = b0.max(b1).max(b2).max(b3);
    if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
        return Err(Decline::SingularOrNonFiniteTransform);
    }
    Ok([min_x, min_y, max_x, max_y])
}

pub(super) fn resolve_appearance_resources(
    document: &Document,
    appearance_dict: &Dictionary,
) -> Result<Option<LoadedResources>, Decline> {
    let Ok(raw_resources) = appearance_dict.get(b"Resources") else {
        return Ok(None);
    };
    let (_, resolved) =
        resolve_object(document, raw_resources).ok_or(Decline::AnnotationTextUnsupported)?;
    match resolved {
        Object::Null => Ok(None),
        Object::Dictionary(dict) => LoadedResources::from_dictionary(document, dict).map(Some),
        _ => Err(Decline::UnsupportedXObject),
    }
}
