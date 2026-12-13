use crate::pdf_source::viewer::appearances::read_viewer_slice;
use crate::{content_parse::parse_content, page_sizes::tests::create_test_document};
use evb_image_codecs::bilevel::encode_ccitt_g4;
use evb_native_support::{NativeError, NativeErrorCode};
use lopdf::{dictionary, Dictionary, Document, Object, Stream};

type Sliced = crate::types::Result<(Document, Stream)>;
const PAINT: &[u8] = b"q 200 0 0 100 0 0 cm /Im1 Do Q";

/// `[width, height, black_y0, black_y1, edge_y0, edge_y1]` synthetic scan spec.
fn encode_bands([w, h, black_start, black_end, edge_start, edge_end]: [u32; 6]) -> Vec<u8> {
    let (s, tail) = ((w as usize).div_ceil(8), !0u8 << ((8 - w as usize % 8) % 8));
    let mut buf = vec![0u8; s * h as usize];
    (black_start..black_end).for_each(|y| {
        buf[y as usize * s..(y as usize + 1) * s].fill(0xFF);
        buf[y as usize * s + s - 1] = tail;
    });
    (edge_start..edge_end)
        .for_each(|y| buf[y as usize * s + s - 1] = 0x80 >> ((w as usize - 1) % 8));
    encode_ccitt_g4(&buf, w, h).unwrap()
}

fn jbig2_mmr(w: u32, h: u32, mmr: &[u8], intermediates: usize) -> Vec<u8> {
    let (mut out, mut pi, mut rd) = (Vec::new(), [0u8; 19], vec![0u8; 18 + mmr.len()]);
    let mut seg = |n: u32, ty: u8, d: &[u8]| {
        out.extend(n.to_be_bytes().into_iter().chain([ty, 0, 1]));
        out.extend((d.len() as u32).to_be_bytes());
        out.extend(d);
    };
    let wh = [w.to_be_bytes(), h.to_be_bytes()].concat();
    pi[..8].copy_from_slice(&wh);
    rd[..8].copy_from_slice(&wh);
    (pi[16], rd[17]) = (1, 1);
    rd[18..].copy_from_slice(mmr);
    seg(0, 48, &pi);
    (0..intermediates).for_each(|i| seg(1 + i as u32, 36, &rd));
    seg(1 + intermediates as u32, 39, &rd);
    seg(2 + intermediates as u32, 49, &[]);
    out
}

fn image_dict(w: u32, h: u32, jb2: bool) -> Dictionary {
    let mut d = dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "ColorSpace" => "DeviceGray", "BitsPerComponent" => 1_i64,
        "Width" => i64::from(w), "Height" => i64::from(h), "Filter" => if jb2 { "JBIG2Decode" } else { "CCITTFaxDecode" },
    };
    let p = dictionary! { "K" => -1_i64, "Columns" => i64::from(w), "Rows" => i64::from(h) };
    if !jb2 {
        d.set("DecodeParms", p);
    }
    d
}

fn dictionary_at<'a>(doc: &'a Document, d: &'a Dictionary, k: &[u8]) -> &'a Dictionary {
    d.get_deref(k, doc).unwrap().as_dict().unwrap()
}
fn name<'a>(d: &'a Dictionary, k: &[u8]) -> &'a [u8] {
    d.get(k).unwrap().as_name().unwrap()
}
fn axis_aligned(a: &[Object]) -> [f64; 4] {
    let f = |o: &Object| f64::from(o.as_float().unwrap());
    assert!(f(&a[1]).abs() < 1e-6 && f(&a[2]).abs() < 1e-6);
    [f(&a[0]), f(&a[3]), f(&a[4]), f(&a[5])]
}
fn pixel(v: f64) -> u32 {
    // The test parser stores cm operands as f32. Account for that single
    // rounding when converting the normalized coordinates back to pixels.
    let tolerance = v.abs().max(1.0) * f64::from(f32::EPSILON);
    assert!(
        v >= 0. && (v - v.round()).abs() <= tolerance,
        "nonintegral coordinate {v}"
    );
    v.round() as u32
}

fn slice(
    d: Dictionary,
    data: Vec<u8>,
    res: Option<Dictionary>,
    ops: &[u8],
    annotated: bool,
) -> Sliced {
    let (mut doc, pid) = create_test_document();
    let iid = doc.add_object(Stream::new(d, data));
    let cid = doc.add_object(Stream::new(Dictionary::new(), ops.to_vec()));
    let mut res = res.unwrap_or_default();
    res.set("XObject", dictionary! { "Im1" => iid });
    let stamp = annotated.then(|| {
        let ap = doc.add_object(Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()] }, b"1 0 0 rg 0 0 20 20 re f".to_vec()));
        doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Stamp", "F" => 4_i64, "Rect" => vec![5.into(), 5.into(), 25.into(), 25.into()], "AP" => dictionary! { "N" => ap } })
    });
    let page = doc.get_dictionary_mut(pid).unwrap();
    page.set("Resources", res);
    page.set("Contents", cid);
    if let Some(a) = stamp {
        page.set("Annots", vec![a.into()]);
    }
    let mut pdf = Vec::new();
    doc.save_to(&mut pdf).unwrap();
    let opts = if annotated {
        r#"{"intent":"display"}"#
    } else {
        r#"{"intent":"none"}"#
    };
    let raw = read_viewer_slice(pdf.as_slice(), pdf.len() as u64, 1, opts.as_bytes())?;
    let sdoc = Document::load_mem(&raw).unwrap();
    let r = dictionary_at(&sdoc, sdoc.get_dictionary((3, 0)).unwrap(), b"Resources");
    let im1 = dictionary_at(&sdoc, r, b"XObject")
        .get_deref(b"Im1", &sdoc)
        .unwrap();
    let stream = im1.as_stream().unwrap().clone();
    Ok((sdoc, stream))
}

fn assert_tiled(
    doc: &Document,
    form: &Stream,
    [w, h, black_start, black_end, edge_start, edge_end]: [u32; 6],
    calgray: bool,
) {
    assert_eq!(name(&form.dict, b"Subtype"), b"Form");
    let xobjs = dictionary_at(
        doc,
        dictionary_at(doc, &form.dict, b"Resources"),
        b"XObject",
    );
    let (mut stack, mut rects, mut ctm) = (Vec::new(), Vec::new(), [1., 1., 0., 0.]);
    if let Ok(Object::Array(a)) = form.dict.get_deref(b"Matrix", doc) {
        ctm = axis_aligned(a);
    }
    let (white, wf, hf) = (if calgray { 0 } else { 0xFF }, f64::from(w), f64::from(h));
    let u = |d: &Dictionary, k| d.get(k).unwrap().as_i64().unwrap() as u32;
    for op in parse_content(&form.content).unwrap().unwrap().operations {
        match op.operator.as_str() {
            "q" => stack.push(ctm),
            "Q" => ctm = stack.pop().unwrap(),
            "cm" => {
                let (m, [a, d, e, f]) = (axis_aligned(&op.operands), ctm);
                ctm = [a * m[0], d * m[1], a * m[2] + e, d * m[3] + f];
            }
            _ => {}
        }
        if op.operator != "Do" {
            continue;
        }
        let sym = op.operands[0].as_name().unwrap();
        let sub = xobjs.get_deref(sym, doc).unwrap().as_stream().unwrap();
        let d = &sub.dict;
        assert!(name(d, b"Subtype") == b"Image" && u(d, b"BitsPerComponent") == 1);
        if calgray {
            let cs = d.get(b"ColorSpace").unwrap().as_array().unwrap();
            assert!(cs[0].as_name().unwrap() == b"CalGray");
            assert!(*d.get(b"Decode").unwrap().as_array().unwrap() == [1.into(), 0.into()]);
            assert!(d.get(b"Interpolate").unwrap().as_bool().unwrap());
        } else {
            assert!(name(d, b"ColorSpace") == b"DeviceGray" && !d.has(b"Decode"));
            assert!(!d.has(b"Interpolate"));
        }
        let (sw, sh) = (u(d, b"Width"), u(d, b"Height"));
        let [tw, th, tx, py] = [ctm[0] * wf, ctm[1] * hf, ctm[2] * wf, ctm[3] * hf].map(pixel);
        let (ty, x1, y1) = (h - py - th, tx + tw, h - py);
        assert!(sw.min(sh).min(tw).min(th) > 0 && sw.max(sh) <= 2048 && x1 <= w && y1 <= h);
        let hit = |&[x, y, a, b]: &[u32; 4]| x1 > x && x + a > tx && y1 > y && y + b > ty;
        assert!(!rects.iter().any(hit));
        rects.push([tx, ty, tw, th]);
        let stride = (tw as usize).div_ceil(8);
        let tail_mask = !0u8 << ((8 - tw as usize % 8) % 8);
        let solid =
            (sw == 1 && sh == 1).then(|| vec![0u8.wrapping_sub(sub.content[0] >> 7); stride]);
        let full = sw == tw && sh == th && sub.content.len() == stride * th as usize;
        assert!((solid.is_some() && sub.content.len() == 1) || full);
        let rows = [vec![white; stride], vec![!white; stride]];
        let ebit = u8::from(x1 == w) * (0x80 >> ((tw as usize - 1) % 8));
        for dy in 0..th {
            let (y, o) = (ty + dy, dy as usize * stride);
            let i = usize::from((black_start..black_end).contains(&y));
            let got = solid
                .as_deref()
                .unwrap_or_else(|| &sub.content[o..o + stride]);
            let last = ([white, !white][i] & tail_mask)
                ^ (u8::from(i == 0 && (edge_start..edge_end).contains(&y)) * ebit);
            assert!(
                (&got[..stride - 1], got[stride - 1] & tail_mask) == (&rows[i][..stride - 1], last)
            );
        }
    }
    let cov: u64 = rects
        .iter()
        .map(|r| u64::from(r[2]) * u64::from(r[3]))
        .sum();
    assert!(rects.len() > 1 && cov == u64::from(w) * u64::from(h));
}

#[test]
fn tiles_80mp_ccitt_and_jbig2_odd_width_with_text_clip_and_annot() {
    let s = [8003, 10000, 512, 2560, 3500, 3564];
    let mmr = encode_bands(s);
    let res = dictionary! { "Font" => dictionary! { "F1" => dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" } } };
    let ops = b"q 10 10 180 80 re W n 200 0 0 100 0 0 cm /Im1 Do Q BT /F1 12 Tf 0 Tr (Vis) Tj 3 Tr (OCR) Tj ET";
    for (jb2, data) in [(false, mmr.clone()), (true, jbig2_mmr(s[0], s[1], &mmr, 0))] {
        let (doc, form) = slice(
            image_dict(s[0], s[1], jb2),
            data,
            Some(res.clone()),
            ops,
            true,
        )
        .unwrap();
        assert_tiled(&doc, &form, s, false);
        let p = doc.get_page_content((3, 0));
        assert!(p.windows(6).any(|x| x == b"re W n") && p.windows(5).any(|x| x == b"(Vis)"));
        assert!(p.windows(5).any(|x| x == b"(OCR)"));
        let r = dictionary_at(&doc, doc.get_dictionary((3, 0)).unwrap(), b"Resources");
        assert!(
            dictionary_at(&doc, r, b"Font").has(b"F1")
                && dictionary_at(&doc, r, b"XObject").len() >= 2
        );
    }
}

#[test]
fn tiles_120mp_ccitt_calgray_decode_blackis1_and_jbig2_odd_width() {
    let s = [15_625, 7_680, 512, 2560, 3000, 3064];
    let mmr = encode_bands(s);
    let mut d = image_dict(s[0], s[1], false);
    let wp = dictionary! { "WhitePoint" => vec![1.into(), 1.into(), 1.into()] };
    let cs = vec![Object::Name(b"CalGray".to_vec()), wp.into()];
    d.set("ColorSpace", cs);
    d.set("Decode", vec![1.into(), 0.into()]);
    d.set("Interpolate", true);
    let p = dictionary! { "K" => -1_i64, "Columns" => i64::from(s[0]), "Rows" => i64::from(s[1]), "BlackIs1" => true };
    d.set("DecodeParms", p);
    let (doc, form) = slice(d, mmr.clone(), None, PAINT, false).unwrap();
    assert_tiled(&doc, &form, s, true);
    let jb2 = jbig2_mmr(s[0], s[1], &mmr, 0);
    let (jd, jf) = slice(image_dict(s[0], s[1], true), jb2, None, PAINT, false).unwrap();
    assert_tiled(&jd, &jf, s, false);
}

#[test]
fn leaves_ineligible_scans_untouched_and_rejects_jbig2_memory_bomb() {
    // Group 4 encodes each successive white row with one V(0) bit.
    let white = vec![0xff; 1_001];
    let gs = dictionary! { "ExtGState" => dictionary! { "G" => dictionary! { "ca" => 0.5_f32 } } };
    let g_ops = b"q /G gs 200 0 0 100 0 0 cm /Im1 Do Q".as_slice();
    for (w, h, data, res, ops) in [
        (8000, 8000, vec![0, 16, 1], None, PAINT),
        (10000, 12001, vec![0, 16, 1], None, PAINT),
        (8000, 8001, white.clone(), Some(gs), g_ops),
        (8000, 8001, white.clone(), None, b"q Q"),
        (8000, 8001, white.clone(), None, b"/Other Do"),
        (8000, 8001, white, None, b"/Im1 Do /Im1 Do"),
        (8000, 8001, vec![0xff; 1_000], None, PAINT),
    ] {
        let (_, im1) = slice(image_dict(w, h, false), data, res, ops, false).unwrap();
        assert_eq!(name(&im1.dict, b"Subtype"), b"Image");
    }
    let bomb = jbig2_mmr(10000, 12000, &[0xff; 1_500], 5);
    let err = slice(image_dict(10000, 12000, true), bomb, None, PAINT, false).unwrap_err();
    assert!(err.downcast_ref::<NativeError>().unwrap().code == NativeErrorCode::TooLarge);
}

#[test]
fn subdivides_a_scan_wider_than_the_rasterizer_axis_limit() {
    let (doc, form) = slice(
        image_dict(80_000, 1_500, false),
        vec![0xff; 188],
        None,
        PAINT,
        false,
    )
    .unwrap();
    assert_tiled(&doc, &form, [80_000, 1_500, 0, 0, 0, 0], false);
}

#[test]
fn fill_black_runs_matches_scalar_reference_across_edge_widths_and_boundaries() {
    fn scalar_fill_black_runs(row: &mut [u8], changes: &[u32], width: u32) {
        let width_usize = width as usize;
        for run in changes.chunks(2) {
            let start = (run[0] as usize).min(width_usize);
            let end = run
                .get(1)
                .map_or(width_usize, |&end| (end as usize).min(width_usize));
            for x in start..end {
                row[x / 8] |= 0x80 >> (x % 8);
            }
        }
    }

    for width in [0u32, 1, 7, 8, 9, 15, 16, 17, 37, 64, 65] {
        let stride = (width as usize).div_ceil(8);
        let cases: &[&[u32]] = &[
            &[],
            &[0],
            &[0, width],
            &[0, width.saturating_add(10)],
            &[width],
            &[width.saturating_add(3), width.saturating_add(9)],
            &[0, 1],
            &[3, 7],
            &[0, 8],
            &[8, 16],
            &[8, 24],
            &[0, 64],
            &[7, 17],
            &[1, 36],
            &[2, 5, 8, 24, 31],
            &[5, 5, 7, 3, 9, 10],
            &[width.saturating_sub(1)],
            &[width.saturating_sub(1), width],
        ];
        for &changes in cases {
            let mut fast = vec![0u8; stride];
            let mut scalar = vec![0u8; stride];
            super::fill_black_runs(&mut fast, changes, width);
            scalar_fill_black_runs(&mut scalar, changes, width);
            assert_eq!(fast, scalar, "width={width} changes={changes:?}");
        }
    }
}
