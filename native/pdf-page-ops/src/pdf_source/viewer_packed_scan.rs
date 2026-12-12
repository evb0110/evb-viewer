//! In the disposable viewer slice, split a single large bilevel scan into
//! ordinary images in a unit-square Form. The renderer can skip images
//! outside the current tile before expanding any packed samples.

use super::*;
use std::fmt::Write as _;

#[cfg(test)]
#[path = "viewer_packed_scan_tests.rs"]
mod tests;

const MAX_DIRECT_IMAGE_PIXELS: u64 = 64_000_000;
const MAX_PACKED_SCAN_PIXELS: u64 = 120_000_000;
const TILE_SIZE: u32 = 1024; // Divisible by 32 for word-aligned JBIG2 rows.
const MAX_PACKED_TILES: usize = 2_048;
const MAX_JBIG2_GLOBALS_BYTES: usize = 16 * 1024 * 1024;
const MAX_JBIG2_DECODE_MEMORY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy)]
enum ScanCodec {
    Ccitt,
    Jbig2,
}

struct CandidateScan {
    img_id: ObjectId,
    name: Vec<u8>,
    width: u32,
    height: u32,
    codec: ScanCodec,
    parms: Dictionary,
    color_space: Object,
    decode: Option<Object>,
    interpolate: bool,
    intent: Option<Object>,
    oc: Option<Object>,
}

struct FormTileBuilder<'a> {
    scan: &'a CandidateScan,
    xobjects: Dictionary,
    ops: String,
    solid: [bool; 2],
    tile_idx: usize,
}

impl<'a> FormTileBuilder<'a> {
    fn new(scan: &'a CandidateScan) -> Self {
        let mut ops = String::with_capacity(512);
        let iw = 1.0 / f64::from(scan.width);
        let ih = 1.0 / f64::from(scan.height);
        let _ = writeln!(ops, "{iw:.16} 0 0 {ih:.16} 0 0 cm");
        Self {
            scan,
            xobjects: Dictionary::new(),
            ops,
            solid: [false; 2],
            tile_idx: 0,
        }
    }

    fn img_dict(&self, tw: u32, th: u32) -> Dictionary {
        let mut d = dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => i64::from(tw), "Height" => i64::from(th),
            "ColorSpace" => self.scan.color_space.clone(), "BitsPerComponent" => 1_i64,
        };
        if let Some(ref dec) = self.scan.decode {
            d.set("Decode", dec.clone());
        }
        if let Some(intent) = &self.scan.intent {
            d.set("Intent", intent.clone());
        }
        if self.scan.interpolate {
            d.set("Interpolate", true);
        }
        d
    }

    fn push(&mut self, doc: &mut Document, tx: u32, ty: u32, tw: u32, th: u32, buf: Vec<u8>) {
        let stride = (tw as usize).div_ceil(8);
        let mask = tail_mask(tw as usize);
        let solid_bit = if buf.iter().all(|&b| b == 0) {
            Some(0usize)
        } else if buf
            .chunks_exact(stride)
            .all(|r| r[..stride - 1].iter().all(|&b| b == 0xFF) && r[stride - 1] == mask)
        {
            Some(1usize)
        } else {
            None
        };
        let name = if let Some(bit) = solid_bit {
            let n = if bit == 0 { "S0" } else { "S1" };
            if !self.solid[bit] {
                let id = doc.add_object(Stream::new(
                    self.img_dict(1, 1),
                    vec![if bit == 0 { 0 } else { 0x80 }],
                ));
                self.xobjects.set(n, id);
                self.solid[bit] = true;
            }
            n.to_string()
        } else {
            let n = format!("T{}", self.tile_idx);
            self.tile_idx += 1;
            let id = doc.add_object(Stream::new(self.img_dict(tw, th), buf));
            self.xobjects.set(n.as_str(), id);
            n
        };
        let pdf_y = self.scan.height - ty - th;
        let _ = writeln!(self.ops, "q {tw} 0 0 {th} {tx} {pdf_y} cm /{name} Do Q");
    }

    fn finish(self, doc: &mut Document, streams: &mut HashMap<ObjectId, (u64, u64)>) {
        let mut dict = dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "FormType" => 1_i64,
            "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
            "Resources" => dictionary! { "XObject" => self.xobjects },
        };
        if let Some(ref oc) = self.scan.oc {
            dict.set("OC", oc.clone());
        }
        streams.remove(&self.scan.img_id);
        doc.objects.insert(
            self.scan.img_id,
            Object::Stream(Stream::new(dict, self.ops.into_bytes())),
        );
    }
}

pub(super) fn tile_oversized_bilevel_scan<S: ByteSource>(
    source: &S,
    doc: &mut Document,
    page_id: ObjectId,
    output_streams: &mut HashMap<ObjectId, (u64, u64)>,
    max_bytes: usize,
) -> Result<()> {
    let Some(scan) = find_candidate_scan(doc, page_id)? else {
        return Ok(());
    };
    let page = doc.get_dictionary(page_id)?;
    let content = match dres(doc, page, b"Contents") {
        Some(Object::Array(entries)) if entries.len() == 1 => &entries[0],
        Some(Object::Stream(_)) => page.get(b"Contents")?,
        _ => return Ok(()),
    };
    let Ok(content_id) = content.as_reference() else {
        return Ok(());
    };
    let Some(mut program) = decoded_stream(source, doc, output_streams, content_id, MAX_SCAN_BYTES)
    else {
        return Ok(());
    };
    program.push(b'\n');
    let mut names = HashSet::new();
    if crate::content_parse::collect_direct_image_names(&program, &mut names) != Some(1)
        || !names.contains(&scan.name)
    {
        return Ok(());
    }

    // Build nothing until the whole bitmap is available. A truncated fax
    // must never turn into a valid-looking page with missing rows.
    let raw = read_stream_raw(source, doc, output_streams, scan.img_id, max_bytes)?;
    let packed = match scan.codec {
        ScanCodec::Ccitt => decode_ccitt(&raw, &scan, doc),
        ScanCodec::Jbig2 => decode_jbig2(&raw, &scan, source, doc, output_streams)?,
    };
    let Some(packed) = packed else { return Ok(()) };
    let stride = scan.width.div_ceil(8) as usize;
    let mut builder = FormTileBuilder::new(&scan);
    for y in (0..scan.height).step_by(TILE_SIZE as usize) {
        let height = (scan.height - y).min(TILE_SIZE);
        let band = &packed[y as usize * stride..(y + height) as usize * stride];
        for x in (0..scan.width).step_by(TILE_SIZE as usize) {
            let width = (scan.width - x).min(TILE_SIZE);
            let start = x as usize / 8;
            let len = width.div_ceil(8) as usize;
            let mut tile = Vec::with_capacity(len * height as usize);
            for row in band.chunks_exact(stride) {
                tile.extend_from_slice(&row[start..start + len]);
                // JBIG2 leaves the unused tail bits unspecified.
                *tile.last_mut().unwrap() &= tail_mask(width as usize);
            }
            builder.push(doc, x, y, width, height, tile);
        }
    }
    builder.finish(doc, output_streams);
    Ok(())
}

fn find_candidate_scan(doc: &Document, page_id: ObjectId) -> Result<Option<CandidateScan>> {
    let page = doc.get_dictionary(page_id)?;
    let Some(Object::Dictionary(res)) = dres(doc, page, b"Resources") else {
        return Ok(None);
    };
    let has_dict = |k| matches!(dres(doc, res, k), Some(Object::Dictionary(d)) if !d.is_empty());
    let has_def_gray = matches!(dres(doc, res, b"ColorSpace"), Some(Object::Dictionary(d)) if d.has(b"DefaultGray"));
    if has_dict(b"ExtGState") || has_dict(b"Pattern") || has_def_gray {
        return Ok(None);
    }
    if let Some(Object::Dictionary(fonts)) = dres(doc, res, b"Font") {
        let bad = fonts.iter().any(|(_, f)| {
            let sub = doc
                .resolved(f)
                .ok()
                .and_then(|v| v.as_dict().ok())
                .and_then(|d| dname(doc, d, b"Subtype"));
            !matches!(sub, Some(b"Type0" | b"Type1" | b"TrueType"))
        });
        if bad {
            return Ok(None);
        }
    }
    let Some(Object::Dictionary(xobjs)) = dres(doc, res, b"XObject") else {
        return Ok(None);
    };
    if xobjs.len() != 1 {
        return Ok(None);
    }
    let Some((name, &Object::Reference(img_id))) = xobjs.iter().next() else {
        return Ok(None);
    };
    let Ok(Object::Stream(stream)) = doc.get_object(img_id) else {
        return Ok(None);
    };
    let dict = &stream.dict;
    let banned = [
        b"SMask".as_slice(),
        b"Mask",
        b"SMaskInData",
        b"IM",
        b"F",
        b"BPC",
        b"CS",
        b"D",
        b"DP",
        b"W",
        b"H",
    ];
    if dname(doc, dict, b"Subtype") != Some(b"Image")
        || di64(doc, dict, b"BitsPerComponent") != Some(1)
        || dbool(doc, dict, b"ImageMask") == Some(true)
        || banned.iter().any(|k| dict.has(k))
    {
        return Ok(None);
    }
    let (Some(width), Some(height)) = (du32(doc, dict, b"Width"), du32(doc, dict, b"Height"))
    else {
        return Ok(None);
    };
    let pixels = u64::from(width) * u64::from(height);
    let tiles =
        (width.div_ceil(TILE_SIZE) as usize).saturating_mul(height.div_ceil(TILE_SIZE) as usize);
    if width == 0
        || height == 0
        || pixels <= MAX_DIRECT_IMAGE_PIXELS
        || pixels > MAX_PACKED_SCAN_PIXELS
        || tiles > MAX_PACKED_TILES
    {
        return Ok(None);
    }
    let Ok(raw_cs) = dict.get(b"ColorSpace") else {
        return Ok(None);
    };
    let cs_ok = match doc.resolved(raw_cs) {
        Ok(Object::Name(n)) => n == b"DeviceGray",
        Ok(Object::Array(a)) if a.len() == 2 => {
            matches!(doc.resolved(&a[0]), Ok(Object::Name(n)) if n == b"CalGray")
        }
        _ => false,
    };
    if !cs_ok {
        return Ok(None);
    }
    let decode = match dict.get(b"Decode") {
        Err(_) => None,
        Ok(val) => {
            let Ok(Object::Array(a)) = doc.resolved(val) else {
                return Ok(None);
            };
            let num = |o| match doc.resolved(o) {
                Ok(Object::Integer(v)) => Some(*v as f64),
                Ok(Object::Real(v)) => Some(f64::from(*v)),
                _ => None,
            };
            if a.len() != 2
                || !matches!(
                    (num(&a[0]), num(&a[1])),
                    (Some(0.0), Some(1.0)) | (Some(1.0), Some(0.0))
                )
            {
                return Ok(None);
            }
            Some(val.clone())
        }
    };
    let Some((codec, parms)) = parse_bilevel_filter(doc, dict) else {
        return Ok(None);
    };
    Ok(Some(CandidateScan {
        img_id,
        name: name.clone(),
        width,
        height,
        codec,
        parms,
        color_space: raw_cs.clone(),
        decode,
        interpolate: dbool(doc, dict, b"Interpolate").unwrap_or(false),
        intent: dict.get(b"Intent").ok().cloned(),
        oc: dict.get(b"OC").ok().cloned(),
    }))
}

fn parse_bilevel_filter(doc: &Document, dict: &Dictionary) -> Option<(ScanCodec, Dictionary)> {
    let codec_of = |n: &[u8]| match n {
        b"CCITTFaxDecode" | b"CCF" => Some(ScanCodec::Ccitt),
        b"JBIG2Decode" => Some(ScanCodec::Jbig2),
        _ => None,
    };
    let (codec, is_arr) = match dres(doc, dict, b"Filter")? {
        Object::Name(n) => (codec_of(n)?, false),
        Object::Array(a) if a.len() == 1 => {
            (codec_of(doc.resolved(&a[0]).ok()?.as_name().ok()?)?, true)
        }
        _ => return None,
    };
    let parms = match dres(doc, dict, b"DecodeParms") {
        None | Some(Object::Null) => Dictionary::new(),
        Some(Object::Dictionary(d)) if !is_arr => d.clone(),
        Some(Object::Array(a)) if is_arr && a.len() == 1 => match doc.resolved(&a[0]).ok()? {
            Object::Null => Dictionary::new(),
            Object::Dictionary(d) => d.clone(),
            _ => return None,
        },
        _ => return None,
    };
    Some((codec, parms))
}

fn decode_ccitt(raw: &[u8], scan: &CandidateScan, doc: &Document) -> Option<Vec<u8>> {
    let p = &scan.parms;
    let k = di64(doc, p, b"K").unwrap_or(0);
    let cols = du32(doc, p, b"Columns").unwrap_or(1728);
    let rows = du32(doc, p, b"Rows").unwrap_or(0);
    if cols != scan.width
        || u64::from(cols) * u64::from(scan.height.max(rows)) > MAX_PACKED_SCAN_PIXELS
    {
        return None;
    }
    let settings = hayro_ccitt::DecodeSettings {
        columns: cols,
        rows: scan.height,
        end_of_block: dbool(doc, p, b"EndOfBlock").unwrap_or(true),
        end_of_line: dbool(doc, p, b"EndOfLine").unwrap_or(false),
        rows_are_byte_aligned: dbool(doc, p, b"EncodedByteAlign").unwrap_or(false),
        encoding: match k.cmp(&0) {
            std::cmp::Ordering::Less => hayro_ccitt::EncodingMode::Group4,
            std::cmp::Ordering::Equal => hayro_ccitt::EncodingMode::Group3_1D,
            std::cmp::Ordering::Greater => hayro_ccitt::EncodingMode::Group3_2D,
        },
        strict: false,
        cancel: None,
    };
    struct FaxRows<'a> {
        rows: std::slice::ChunksExactMut<'a, u8>,
        width: u32,
    }
    impl hayro_ccitt::Decoder for FaxRows<'_> {
        fn push_row(&mut self, changes: &[u32]) {
            if let Some(row) = self.rows.next() {
                evb_image_codecs::ccitt::fill_black_runs(row, changes, self.width);
            }
        }
    }
    let stride = cols.div_ceil(8) as usize;
    let mut data = vec![0; stride * scan.height as usize];
    let mut decoder = FaxRows {
        rows: data.chunks_exact_mut(stride),
        width: cols,
    };
    hayro_ccitt::decode(raw, &mut decoder, &settings).ok()?;
    if decoder.rows.len() != 0 {
        return None;
    }
    // The same packed black runs serve either PDF sample polarity. The
    // tile writer clears the unused bits at the right edge of every row.
    if !dbool(doc, p, b"BlackIs1").unwrap_or(false) {
        for byte in &mut data {
            *byte = !*byte;
        }
    }
    Some(data)
}

fn decode_jbig2<S: ByteSource>(
    raw: &[u8],
    scan: &CandidateScan,
    source: &S,
    doc: &Document,
    streams: &HashMap<ObjectId, (u64, u64)>,
) -> Result<Option<Vec<u8>>> {
    let settings = hayro_jbig2::DecodeSettings {
        strict: false,
        memory_limit: Some(MAX_JBIG2_DECODE_MEMORY_BYTES),
        cancel: None,
    };
    let globals = match scan.parms.get(b"JBIG2Globals") {
        Err(_) => None,
        Ok(Object::Reference(gid)) => {
            let Some(gbytes) = decoded_stream(source, doc, streams, *gid, MAX_JBIG2_GLOBALS_BYTES)
            else {
                return Ok(None);
            };
            let Some(g) = jbig2_opt(hayro_jbig2::Globals::new(&gbytes, &settings))? else {
                return Ok(None);
            };
            Some(g)
        }
        Ok(_) => return Ok(None),
    };
    let Some(page) = jbig2_opt(hayro_jbig2::Page::new_embedded(
        raw,
        globals.as_ref(),
        &settings,
    ))?
    else {
        return Ok(None);
    };
    if u64::from(page.width()) * u64::from(page.height()) > MAX_PACKED_SCAN_PIXELS {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "JBIG2 bitmap exceeds pixel budget",
        ));
    }
    if page.width() != scan.width || page.height() != scan.height {
        return Ok(None);
    }
    let Some(bitmap) = jbig2_opt(page.decode())? else {
        return Ok(None);
    };
    if bitmap.width() != scan.width || bitmap.height() != scan.height {
        return Ok(None);
    }
    let stride = scan.width.div_ceil(8) as usize;
    let mut packed = Vec::with_capacity(stride * scan.height as usize + 3);
    for row in bitmap.rows() {
        let end = packed.len() + stride;
        for word in row {
            // The codec stores black as one, PDF DeviceGray as zero.
            packed.extend_from_slice(&(!word).to_be_bytes());
        }
        packed.truncate(end);
    }
    Ok(Some(packed))
}

fn jbig2_opt<T>(res: hayro_jbig2::Result<T>) -> Result<Option<T>> {
    match res {
        Ok(v) => Ok(Some(v)),
        Err(hayro_jbig2::DecodeError::MemoryLimitExceeded) => Err(domain_error(
            NativeErrorCode::TooLarge,
            "JBIG2 decode exceeded memory limit",
        )),
        Err(_) => Ok(None),
    }
}

fn tail_mask(width: usize) -> u8 {
    !0u8 << ((8 - (width % 8)) % 8)
}

fn decoded_stream<S: ByteSource>(
    source: &S,
    doc: &Document,
    streams: &HashMap<ObjectId, (u64, u64)>,
    id: ObjectId,
    limit: usize,
) -> Option<Vec<u8>> {
    let raw = read_stream_raw(source, doc, streams, id, limit).ok()?;
    let dict = &doc.get_object(id).ok()?.as_stream().ok()?.dict;
    if !dict.has(b"Filter") {
        return Some(raw);
    }
    crate::load_policy::decompressed_stream_with_limit_in_document(
        doc,
        &Stream::new(dict.clone(), raw),
        limit,
    )
    .ok()
}

fn read_stream_raw<S: ByteSource>(
    source: &S,
    doc: &Document,
    streams: &HashMap<ObjectId, (u64, u64)>,
    id: ObjectId,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let stream = doc.get_object(id)?.as_stream()?;
    if !stream.content.is_empty() {
        return (stream.content.len() <= max_bytes)
            .then(|| stream.content.clone())
            .ok_or_else(|| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "PDF stream exceeds slice ceiling",
                )
            });
    }
    let Some(&(offset, len)) = streams.get(&id) else {
        return Ok(Vec::new());
    };
    if len > max_bytes as u64 {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "PDF stream exceeds slice ceiling",
        ));
    }
    let mut buf = vec![0u8; len as usize];
    source.read_at(offset, &mut buf)?;
    Ok(buf)
}

fn dres<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    doc.resolved(dict.get(key).ok()?).ok()
}
fn dname<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    dres(doc, dict, key)?.as_name().ok()
}
fn di64(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<i64> {
    dres(doc, dict, key)?.as_i64().ok()
}
fn du32(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<u32> {
    u32::try_from(di64(doc, dict, key)?).ok()
}
fn dbool(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<bool> {
    dres(doc, dict, key)?.as_bool().ok()
}
