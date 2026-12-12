//! A knockout group paints each object against the group's initial backdrop.
//! For solid rectangle fills, exclude the later shapes from each earlier fill.
//! Hayro then composites only the last shape at each point, preserving the
//! original opacity, blend modes and shared resources.

use super::*;
use lopdf::content::{Content, Operation};

const MAX_FORM_BYTES: usize = 64 * 1024;
const MAX_FILLS: usize = 32;
const MAX_FORMS: usize = 64;

pub(super) fn clip_knockout_fills<S: ByteSource>(
    source: &S,
    doc: &mut Document,
    streams: &mut HashMap<ObjectId, (u64, u64)>,
) {
    let sole_xobject = sole_page_xobject(doc);
    let candidates: Vec<_> = doc
        .objects
        .iter()
        .filter_map(|(&id, object)| {
            let dict = &object.as_stream().ok()?.dict;
            if !dict.has(b"Group")
                || entry_name(doc, dict, b"Subtype") != Some(b"Form")
                || dict.has(b"F")
                || dict.has(b"DP")
                || dict.has(b"SMask")
            {
                return None;
            }
            let group = resolved_entry(doc, dict, b"Group")?.as_dict().ok()?;
            if entry_name(doc, group, b"S") != Some(b"Transparency")
                || entry_bool(doc, group, b"K") != Some(true)
            {
                return None;
            }
            // Isolation defaults to false. Hayro isolates every transparency
            // group, so a non-isolated one needs access to the page backdrop.
            let isolated = group.has(b"I") && entry_bool(doc, group, b"I")?;
            (isolated
                || (sole_xobject == Some(id)
                    && (!group.has(b"CS") || entry_name(doc, group, b"CS") == Some(b"DeviceRGB"))))
            .then_some((id, isolated))
        })
        .take(MAX_FORMS)
        .collect();

    for (id, isolated) in candidates {
        let Some(bytes) = decoded_stream(source, doc, streams, id, MAX_FORM_BYTES) else {
            continue;
        };
        let Some(encoded) = clip_program(doc, id, &bytes) else {
            continue;
        };
        if let Some(Object::Stream(stream)) = doc.objects.get_mut(&id) {
            if !isolated {
                stream.dict.remove(b"Group");
            }
            stream.set_plain_content(encoded);
            streams.remove(&id);
        }
    }
}

// With only this Form and no caller graphics states, masks, patterns or
// other callers, drawing the disjoint fills directly preserves group opacity
// and blending. The Form still supplies its own bounding box and transform.
fn sole_page_xobject(doc: &Document) -> Option<ObjectId> {
    let page = doc.get_dictionary(SLICE_PAGE_ID).ok()?;
    if page.has(b"Group") || page.has(b"Annots") {
        return None;
    }
    let resources = resolved_entry(doc, page, b"Resources")?.as_dict().ok()?;
    if resources
        .iter()
        .any(|(key, _)| !matches!(key.as_slice(), b"XObject" | b"ProcSet"))
    {
        return None;
    }
    let objects = resolved_entry(doc, resources, b"XObject")?.as_dict().ok()?;
    if objects.len() != 1 {
        return None;
    }
    objects.iter().next()?.1.as_reference().ok()
}

fn clip_program(doc: &Document, id: ObjectId, bytes: &[u8]) -> Option<Vec<u8>> {
    let dict = &doc.get_object(id).ok()?.as_stream().ok()?.dict;
    let [x0, y0, x1, y1] = numbers(resolved_entry(doc, dict, b"BBox")?.as_array().ok()?)?;
    let (w, h) = (x1 - x0, y1 - y0);
    if !w.is_finite() || !h.is_finite() || w == 0. || h == 0. {
        return None;
    }
    let bbox = Operation::new("re", vec![x0.into(), y0.into(), w.into(), h.into()]);
    let (content, inline) =
        crate::content_parse::parse_complete_content_with_inline_images(bytes).ok()?;
    let ops = content.ok()?.operations;
    if !inline.is_empty() || ops.len() > 512 {
        return None;
    }

    let mut rects = Vec::new();
    let mut iter = ops.iter().enumerate();
    while let Some((i, op)) = iter.next() {
        match op.operator.as_str() {
            "g" => {
                numbers::<1>(&op.operands)?;
            }
            "rg" => {
                numbers::<3>(&op.operands)?;
            }
            "k" => {
                numbers::<4>(&op.operands)?;
            }
            "gs" => {
                let [Object::Name(name)] = op.operands.as_slice() else {
                    return None;
                };
                let res = resolved_entry(doc, dict, b"Resources")?.as_dict().ok()?;
                let states = resolved_entry(doc, res, b"ExtGState")?.as_dict().ok()?;
                let state = resolved_entry(doc, states, name)?.as_dict().ok()?;
                // Alpha-as-shape, soft masks, transfer functions etc. need
                // full knockout compositing. Do not rewrite those programs.
                for (key, value) in state {
                    let value = doc.resolved(value).ok()?;
                    match key.as_slice() {
                        b"Type" if value.as_name().ok()? == b"ExtGState" => {}
                        b"BM" if value.as_name().is_ok() => {}
                        b"SMask" if value.as_name().ok()? == b"None" => {}
                        b"ca" | b"CA" if (0.0..=1.0).contains(&value.as_float().ok()?) => {}
                        _ => return None,
                    }
                }
            }
            "re" => {
                let [x, y, w, h] = numbers(&op.operands)?;
                let (_, fill) = iter.next()?;
                if !matches!(fill.operator.as_str(), "f" | "F" | "f*")
                    || !fill.operands.is_empty()
                    || !(x + w).is_finite()
                    || !(y + h).is_finite()
                    || w == 0.
                    || h == 0.
                    || rects.len() >= MAX_FILLS
                {
                    return None;
                }
                let (x_lo, x_hi) = if w >= 0. { (x, x + w) } else { (x + w, x) };
                let (y_lo, y_hi) = if h >= 0. { (y, y + h) } else { (y + h, y) };
                rects.push((i, [x_lo, y_lo, x_hi, y_hi]));
            }
            _ => return None,
        }
    }
    if rects.len() < 2 {
        return None;
    }

    // Intersect one even-odd complement per overlapping later rectangle. A
    // single combined path would expose the overlap of two later rectangles.
    // Non-overlapping later rectangles cannot affect this fill, so cull them
    // by normalized AABB before emitting complement clips.
    let plain = |name| Operation::new(name, vec![]);
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &(index, bounds)) in rects.iter().take(rects.len() - 1).enumerate() {
        out.extend_from_slice(&ops[start..index]);
        let has_overlap = rects[i + 1..]
            .iter()
            .any(|&(_, later_bounds)| aabb_overlaps(bounds, later_bounds));
        start = index + 2;
        if has_overlap {
            out.push(plain("q"));
            for &(later, later_bounds) in &rects[i + 1..] {
                if aabb_overlaps(bounds, later_bounds) {
                    out.extend([bbox.clone(), ops[later].clone(), plain("W*"), plain("n")]);
                }
            }
            out.extend_from_slice(&ops[index..start]);
            out.push(plain("Q"));
        } else {
            out.extend_from_slice(&ops[index..start]);
        }
    }
    out.extend_from_slice(&ops[start..]);
    let encoded = Content { operations: out }.encode().ok()?;
    (encoded.len() <= MAX_FORM_BYTES).then_some(encoded)
}

#[inline]
fn aabb_overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn numbers<const N: usize>(args: &[Object]) -> Option<[f32; N]> {
    let mut result = [0.; N];
    if args.len() != N {
        return None;
    }
    for (n, arg) in result.iter_mut().zip(args) {
        *n = arg.as_float().ok().filter(|v| v.is_finite())?;
    }
    Some(result)
}
