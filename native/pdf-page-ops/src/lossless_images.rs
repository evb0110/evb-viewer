//! Lossless image rewrites for `recompress-images --losslessOnly`: removing
//! EXIF/XMP/comment metadata from JPEG headers, and re-encoding ordinary
//! one-bit gray images as JBIG2 or CCITT Group 4. Neither changes a pixel.

use super::*;

const MARKER_SOI: u8 = 0xD8;
const MARKER_EOI: u8 = 0xD9;
const MARKER_SOS: u8 = 0xDA;
const MARKER_TEM: u8 = 0x01;
const MARKER_APP1: u8 = 0xE1;
const MARKER_COM: u8 = 0xFE;
const EXIF_IDENTIFIER: &[u8] = b"Exif\0\0";
const XMP_IDENTIFIER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

/// The JPEG without its EXIF and XMP `APP1` segments and its comments, or
/// `None` when it holds none or its header is not well formed. Only header
/// segments before the first `SOS` are read; every other segment and the
/// entropy-coded data after `SOS` are kept byte for byte.
pub(crate) fn strip_jpeg_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.get(..2)? != [0xFF, MARKER_SOI] {
        return None;
    }
    let mut output = Vec::with_capacity(bytes.len());
    output.extend_from_slice(&bytes[..2]);
    let mut offset = 2;
    let mut removed = false;
    loop {
        let segment_start = offset;
        if *bytes.get(offset)? != 0xFF {
            return None;
        }
        // Fill bytes may precede a marker.
        while bytes.get(offset) == Some(&0xFF) {
            offset += 1;
        }
        let marker = *bytes.get(offset)?;
        offset += 1;
        match marker {
            0x00 | MARKER_SOI | MARKER_EOI | 0xD0..=0xD7 => return None,
            MARKER_TEM => {
                output.extend_from_slice(&bytes[segment_start..offset]);
                continue;
            }
            MARKER_SOS => {
                output.extend_from_slice(&bytes[segment_start..]);
                break;
            }
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes([
            *bytes.get(offset)?,
            *bytes.get(offset + 1)?,
        ]));
        if length < 2 {
            return None;
        }
        let end = offset
            .checked_add(length)
            .filter(|end| *end <= bytes.len())?;
        let payload = &bytes[offset + 2..end];
        let metadata = (marker == MARKER_APP1
            && (payload.starts_with(EXIF_IDENTIFIER) || payload.starts_with(XMP_IDENTIFIER)))
            || marker == MARKER_COM;
        if metadata {
            removed = true;
        } else {
            output.extend_from_slice(&bytes[segment_start..end]);
        }
        offset = end;
    }
    if !removed {
        return None;
    }
    // The frame must read back the same once the metadata is gone.
    let before = evb_image_codecs::jpeg::parse_jpeg_metadata(bytes).ok()?;
    let after = evb_image_codecs::jpeg::parse_jpeg_metadata(&output).ok()?;
    (before.width == after.width
        && before.height == after.height
        && before.components == after.components)
        .then_some(output)
}

/// A one-bit image as painted: rows of `ceil(width / 8)` bytes in which a set
/// bit marks a black pixel, padding bits zero.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct CanonicalBilevel {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rows: Vec<u8>,
}

/// How a one-bit image is stored now.
enum BilevelSource {
    Raw,
    Flate,
    CcittG4 { black_is_1: bool },
}

pub(crate) fn resolved_entry<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Object> {
    let value = dict.get(key).ok()?;
    document.dereference(value).ok().map(|(_, value)| value)
}

pub(crate) fn single_filter_name(
    document: &Document,
    dict: &Dictionary,
) -> Option<Option<Vec<u8>>> {
    match resolved_entry(document, dict, b"Filter") {
        None | Some(Object::Null) => Some(None),
        Some(Object::Name(name)) => Some(Some(name.clone())),
        Some(Object::Array(filters)) if filters.is_empty() => Some(None),
        Some(Object::Array(filters)) if filters.len() == 1 => {
            let (_, name) = document.dereference(&filters[0]).ok()?;
            Some(Some(name.as_name().ok()?.to_vec()))
        }
        _ => None,
    }
}

/// The single `/DecodeParms` dictionary of a one-filter stream, if any.
pub(crate) fn decode_parms_of_single_filter(
    document: &Document,
    dict: &Dictionary,
) -> Option<Option<Dictionary>> {
    match resolved_entry(document, dict, b"DecodeParms") {
        None | Some(Object::Null) => Some(None),
        Some(Object::Dictionary(parms)) => Some(Some(parms.clone())),
        Some(Object::Array(slots)) if slots.len() == 1 => {
            match document.dereference(&slots[0]).ok()?.1 {
                Object::Null => Some(None),
                Object::Dictionary(parms) => Some(Some(parms.clone())),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether the image's `/Decode` inverts its samples: absent and `[0 1]`
/// keep them, `[1 0]` inverts, anything else is not admitted.
fn decode_inverts(document: &Document, dict: &Dictionary) -> Option<bool> {
    let Some(decode) = resolved_entry(document, dict, b"Decode") else {
        return Some(false);
    };
    let values = decode
        .as_array()
        .ok()?
        .iter()
        .map(|value| object_to_f64(value).ok())
        .collect::<Option<Vec<_>>>()?;
    match values.as_slice() {
        [low, high] if *low == 0.0 && *high == 1.0 => Some(false),
        [low, high] if *low == 1.0 && *high == 0.0 => Some(true),
        _ => None,
    }
}

pub(crate) fn dict_int(document: &Document, dict: &Dictionary, key: &[u8]) -> Option<i64> {
    resolved_entry(document, dict, key).and_then(|value| value.as_i64().ok())
}

fn dict_bool(document: &Document, dict: &Dictionary, key: &[u8]) -> Option<bool> {
    resolved_entry(document, dict, key).and_then(|value| value.as_bool().ok())
}

/// Whether `dict` describes an ordinary one-bit `DeviceGray` image this pass
/// can decode exactly, and how it is stored. Stencil masks, images carrying
/// or acting through masks, and CCITT variants other than plain Group 4 are
/// not admitted.
fn bilevel_source(
    document: &Document,
    dict: &Dictionary,
) -> Option<(u32, u32, bool, BilevelSource)> {
    if dict_bool(document, dict, b"ImageMask").unwrap_or(false)
        || dict.has(b"Mask")
        || dict.has(b"SMask")
        || dict.has(b"SMaskInData")
        || dict_int(document, dict, b"BitsPerComponent") != Some(1)
        || resolved_entry(document, dict, b"ColorSpace").and_then(|space| space.as_name().ok())
            != Some(b"DeviceGray".as_slice())
    {
        return None;
    }
    let width = u32::try_from(dict_int(document, dict, b"Width")?)
        .ok()
        .filter(|v| *v > 0)?;
    let height = u32::try_from(dict_int(document, dict, b"Height")?)
        .ok()
        .filter(|v| *v > 0)?;
    let inverts = decode_inverts(document, dict)?;
    let parms = decode_parms_of_single_filter(document, dict)?;
    let source = match single_filter_name(document, dict)?.as_deref() {
        None => BilevelSource::Raw,
        Some(b"FlateDecode") => {
            if let Some(parms) = &parms {
                let predictor = dict_int(document, parms, b"Predictor").unwrap_or(1);
                let columns = dict_int(document, parms, b"Columns").unwrap_or(1);
                let colors = dict_int(document, parms, b"Colors").unwrap_or(1);
                let bits = dict_int(document, parms, b"BitsPerComponent").unwrap_or(8);
                if predictor != 1
                    && !((10..=15).contains(&predictor)
                        && columns == i64::from(width)
                        && colors == 1
                        && bits == 1)
                {
                    return None;
                }
            }
            BilevelSource::Flate
        }
        Some(b"CCITTFaxDecode") => {
            let parms = parms.unwrap_or_default();
            let k = dict_int(document, &parms, b"K").unwrap_or(0);
            let columns = dict_int(document, &parms, b"Columns").unwrap_or(1728);
            let rows = dict_int(document, &parms, b"Rows").unwrap_or(0);
            let byte_align = dict_bool(document, &parms, b"EncodedByteAlign").unwrap_or(false);
            let end_of_line = dict_bool(document, &parms, b"EndOfLine").unwrap_or(false);
            if k >= 0
                || columns != i64::from(width)
                || (rows != 0 && rows != i64::from(height))
                || byte_align
                || end_of_line
            {
                return None;
            }
            BilevelSource::CcittG4 {
                black_is_1: dict_bool(document, &parms, b"BlackIs1").unwrap_or(false),
            }
        }
        Some(_) => return None,
    };
    Some((width, height, inverts, source))
}

/// Whether `dict` describes an ordinary one-bit image that the lossless pass
/// can inspect without materializing unrelated large image streams first.
pub(crate) fn admits_bilevel(document: &Document, dict: &Dictionary) -> bool {
    bilevel_source(document, dict).is_some()
}

/// Decodes a one-bit image's stored bytes into its painted pixels, honoring
/// `/Decode` and `/BlackIs1`, or `None` when it is not an admitted image or
/// its data does not decode to exactly its declared rows.
pub(crate) fn canonical_bilevel(
    document: &Document,
    dict: &Dictionary,
    encoded: &[u8],
) -> Option<CanonicalBilevel> {
    let (width, height, inverts, source) = bilevel_source(document, dict)?;
    let stride = (width as usize).div_ceil(8);
    let expected = stride.checked_mul(height as usize)?;
    if u64::from(width) * u64::from(height) > evb_image_codecs::DEFAULT_MAX_IMAGE_PIXELS {
        return None;
    }
    // Set bits mark samples equal to one (Raw/Flate) or black-coded pixels
    // (CCITT); `painted_black_when_set` says which paints black.
    let (mut rows, painted_black_when_set) = match source {
        BilevelSource::Raw => {
            if encoded.len() != expected {
                return None;
            }
            // Sample 1 is white under the default Decode.
            (encoded.to_vec(), inverts)
        }
        BilevelSource::Flate => {
            let mut stage_dict = dict.clone();
            for key in [b"Filter".as_slice(), b"DecodeParms"] {
                if let Some(value) = resolved_entry(document, dict, key) {
                    stage_dict.set(key, value.clone());
                }
            }
            let stage = Stream::new(stage_dict, encoded.to_vec());
            // PNG predictors prepend one filter-type byte per scanline before unprediction.
            let inflate_limit = expected.checked_add(height as usize)?;
            let decoded =
                decompressed_stream_with_limit_in_document(document, &stage, inflate_limit).ok()?;
            if decoded.len() != expected {
                return None;
            }
            (decoded, inverts)
        }
        BilevelSource::CcittG4 { black_is_1 } => {
            let mut decoded = vec![0u8; expected];
            evb_image_codecs::ccitt::decode_g4_rows(
                encoded.iter().map(|&byte| Ok(byte)),
                width,
                stride,
                &mut decoded,
            )
            .ok()?;
            // A black-coded pixel is sample 1 under BlackIs1, else sample 0.
            (decoded, black_is_1 == inverts)
        }
    };
    let tail_bits = width % 8;
    let tail_mask = if tail_bits == 0 {
        0xFF
    } else {
        0xFFu8 << (8 - tail_bits)
    };
    if !painted_black_when_set {
        for byte in &mut rows {
            *byte = !*byte;
        }
    }
    if tail_mask != 0xFF {
        for row in rows.chunks_exact_mut(stride) {
            if let Some(last) = row.last_mut() {
                *last &= tail_mask;
            }
        }
    }
    Some(CanonicalBilevel {
        width,
        height,
        rows,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BilevelCodec {
    Jbig2,
    CcittG4,
}

#[cfg(test)]
thread_local! {
    pub(crate) static CODEC_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The smallest lossless encoding of `image` and the dictionary entries that
/// read it back with black painted black, or `None` when neither encoder ran.
/// The `/Filter`, `/DecodeParms` and `/Decode` entries are always written
/// together so the stored polarity and its reading cannot disagree.
pub(crate) fn encode_smallest_bilevel(
    image: &CanonicalBilevel,
    parallel: bool,
) -> Option<(BilevelCodec, Vec<u8>, Dictionary)> {
    let encode = |codec: fn(&[u8], u32, u32) -> evb_image_codecs::Result<Vec<u8>>| {
        #[cfg(test)]
        CODEC_CALLS.set(CODEC_CALLS.get() + 1);
        codec(&image.rows, image.width, image.height).ok()
    };
    let ccitt = || encode(evb_image_codecs::bilevel::encode_ccitt_g4);
    let jbig2 = || encode(evb_image_codecs::bilevel::encode_jbig2_generic);
    #[cfg(not(target_family = "wasm"))]
    let (ccitt, jbig2) = if parallel {
        rayon::join(ccitt, jbig2)
    } else {
        (ccitt(), jbig2())
    };
    #[cfg(target_family = "wasm")]
    let (ccitt, jbig2) = {
        let _ = parallel;
        (ccitt(), jbig2())
    };
    let mut best: Option<(BilevelCodec, Vec<u8>)> = ccitt.map(|data| (BilevelCodec::CcittG4, data));
    if let Some(data) = jbig2 {
        if best
            .as_ref()
            .is_none_or(|(_, current)| data.len() < current.len())
        {
            best = Some((BilevelCodec::Jbig2, data));
        }
    }
    let (codec, data) = best?;
    let mut entries = Dictionary::new();
    entries.set("Decode", vec![Object::Integer(0), Object::Integer(1)]);
    match codec {
        BilevelCodec::Jbig2 => {
            entries.set("Filter", Object::Name(b"JBIG2Decode".to_vec()));
        }
        BilevelCodec::CcittG4 => {
            entries.set("Filter", Object::Name(b"CCITTFaxDecode".to_vec()));
            entries.set(
                "DecodeParms",
                dictionary! {
                    "K" => -1,
                    "Columns" => i64::from(image.width),
                    "Rows" => i64::from(image.height),
                    "BlackIs1" => false,
                },
            );
        }
    }
    Some((codec, data, entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xFF, marker];
        bytes.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    /// A real baseline JPEG split after SOI, so metadata segments can be
    /// inserted in front of its own header.
    fn jpeg_parts() -> (Vec<u8>, Vec<u8>) {
        let mut bytes = Vec::new();
        jpeg_encoder::Encoder::new(&mut bytes, 80)
            .encode(&[90u8; 8 * 8 * 3], 8, 8, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        (bytes[..2].to_vec(), bytes[2..].to_vec())
    }

    #[test]
    fn strips_exif_xmp_and_comments_but_keeps_other_app_segments() {
        let (soi, rest) = jpeg_parts();
        let app0 = segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        let exif = segment(0xE1, b"Exif\0\0MM\0*\0\0\0\x08");
        let xmp = segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>");
        let xmp_extension = segment(0xE1, b"http://ns.adobe.com/xmp/extension/\0abc");
        let icc = segment(0xE2, b"ICC_PROFILE\0\x01\x01fake");
        let photoshop = segment(0xED, b"Photoshop 3.0\0");
        let adobe = segment(0xEE, b"Adobe\0\x64\0\0\0\0\x01");
        let comment = segment(0xFE, b"made by a scanner");
        let mut source = soi.clone();
        for part in [
            &app0,
            &exif,
            &icc,
            &comment,
            &xmp,
            &photoshop,
            &adobe,
            &xmp_extension,
        ] {
            source.extend_from_slice(part);
        }
        source.extend_from_slice(&rest);
        let stripped = strip_jpeg_metadata(&source).unwrap();
        let mut expected = soi;
        for part in [&app0, &icc, &photoshop, &adobe, &xmp_extension] {
            expected.extend_from_slice(part);
        }
        expected.extend_from_slice(&rest);
        assert_eq!(stripped, expected);
    }

    #[test]
    fn leaves_jpegs_without_metadata_or_with_malformed_headers_alone() {
        let (soi, rest) = jpeg_parts();
        let mut plain = soi.clone();
        plain.extend_from_slice(&rest);
        assert_eq!(strip_jpeg_metadata(&plain), None);

        // A segment length running past the end of the data.
        let mut truncated = soi.clone();
        truncated.extend_from_slice(&[0xFF, 0xFE, 0x40, 0x00, b'x']);
        assert_eq!(strip_jpeg_metadata(&truncated), None);

        // A comment followed by no scan at all.
        let mut no_scan = soi.clone();
        no_scan.extend_from_slice(&segment(0xFE, b"comment"));
        no_scan.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(strip_jpeg_metadata(&no_scan), None);

        // Bytes that are not a marker where one must be.
        let mut garbage = soi;
        garbage.extend_from_slice(&segment(0xFE, b"comment"));
        garbage.extend_from_slice(b"garbage");
        assert_eq!(strip_jpeg_metadata(&garbage), None);

        assert_eq!(strip_jpeg_metadata(b"not a jpeg"), None);
    }
}
