//! PDF's explicit DeviceRGB takes precedence over a JP2 colour declaration.
//! Hayro converts sYCC during decoding. Change only that declaration in the
//! temporary page slice, leaving the codestream and the source file intact.

use crate::pdf_source::ByteSource;
use crate::types::{PdfObjectSource, Result};
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::HashMap;
use std::io::{self, Write};

const SIGNATURE: &[u8] = b"\0\0\0\x0cjP  \r\n\x87\n";
const MAX_HEADER_BYTES: usize = 16 * 1024;

// Only examine complete boxes inside the bounded prefix. Each iteration
// consumes at least eight bytes, including boxes with extended lengths.
fn take_box<'a>(input: &mut &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
    let kind = input.get(4..8)?;
    let (header, len) = match u32::from_be_bytes(input.get(..4)?.try_into().ok()?) {
        0 => (8, input.len()),
        1 => (
            16,
            usize::try_from(u64::from_be_bytes(input.get(8..16)?.try_into().ok()?)).ok()?,
        ),
        n => (8, n as usize),
    };
    let data = input.get(header..len)?;
    *input = &input[len..];
    Some((kind, data))
}

fn sycc_byte(prefix: &[u8]) -> Option<usize> {
    let mut boxes = prefix.strip_prefix(SIGNATURE)?;
    let (b"ftyp", _) = take_box(&mut boxes)? else {
        return None;
    };
    let mut header = loop {
        let (kind, data) = take_box(&mut boxes)?;
        match kind {
            b"jp2h" => break data,
            b"jp2c" => return None,
            _ => {}
        }
    };
    let (b"ihdr", info) = take_box(&mut header)? else {
        return None;
    };
    if info.len() != 14 || u16::from_be_bytes([info[8], info[9]]) < 3 {
        return None;
    }
    let mut offset = None;
    while !header.is_empty() {
        let (kind, data) = take_box(&mut header)?;
        match kind {
            b"colr" if offset.is_none() => {
                // Method 1, enumerated colour space 18 (sYCC). Only the
                // low byte differs from 16 (sRGB).
                if !matches!(data, [1, _, _, 0, 0, 0, 18]) {
                    return None;
                }
                offset = Some(prefix.len() - boxes.len() - header.len() - 1);
            }
            b"ihdr" | b"pclr" | b"cmap" => return None,
            _ => {}
        }
    }
    offset
}

fn rgb_image(doc: &Document, dict: &Dictionary) -> bool {
    let named = |key: &[u8], expected: &[u8]| match dict.get_deref(key, doc) {
        Ok(Object::Name(n)) => n == expected,
        Ok(Object::Array(a)) if a.len() == 1 => {
            matches!(doc.resolved(&a[0]), Ok(Object::Name(name)) if name == expected)
        }
        _ => false,
    };
    !dict.has(b"F")
        && !dict.has(b"ImageMask")
        && named(b"Filter", b"JPXDecode")
        && named(b"Subtype", b"Image")
        && named(b"ColorSpace", b"DeviceRGB")
}

pub(super) struct SliceStream<'a, S> {
    source: &'a S,
    srgb: Option<u64>,
}

impl<'a, S> SliceStream<'a, S> {
    pub(super) fn original(source: &'a S) -> Self {
        Self { source, srgb: None }
    }
}

impl<S: ByteSource> ByteSource for SliceStream<'_, S> {
    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        self.source.read_at(offset, buffer)?;
        if let Some(byte) = self
            .srgb
            .and_then(|p| p.checked_sub(offset))
            .and_then(|p| usize::try_from(p).ok())
            .and_then(|i| buffer.get_mut(i))
        {
            *byte = 16;
        }
        Ok(())
    }

    fn copy_range(&self, offset: u64, len: u64, out: &mut impl Write) -> io::Result<()> {
        let Some(p) = self.srgb.filter(|&p| p >= offset && p - offset < len) else {
            return self.source.copy_range(offset, len, out);
        };
        self.source.copy_range(offset, p - offset, out)?;
        out.write_all(&[16])?;
        self.source.copy_range(p + 1, len - (p - offset) - 1, out)
    }
}

// Address overrides by object ID. Two stream objects can share a source
// range while only one is interpreted as an RGB image.
pub(super) fn rgb_streams<'a, S: ByteSource>(
    source: &'a S,
    doc: &Document,
    streams: &HashMap<ObjectId, (u64, u64)>,
) -> Result<HashMap<ObjectId, SliceStream<'a, S>>> {
    let mut rgb = HashMap::new();
    for (&id, &(offset, len)) in streams {
        let Some(Object::Stream(image)) = doc.objects.get(&id) else {
            continue;
        };
        if image.content.is_empty() && rgb_image(doc, &image.dict) {
            let mut header = vec![0; len.min(MAX_HEADER_BYTES as u64) as usize];
            source.read_at(offset, &mut header)?;
            if let Some(pos) = sycc_byte(&header) {
                rgb.insert(
                    id,
                    SliceStream {
                        source,
                        srgb: Some(offset + pos as u64),
                    },
                );
            }
        }
    }
    if !rgb.is_empty() {
        for stream in doc.objects.values().filter_map(|o| o.as_stream().ok()) {
            for key in [b"Mask".as_slice(), b"SMask"] {
                if let Ok(Object::Reference(id)) = stream.dict.get(key) {
                    rgb.remove(id);
                }
            }
        }
    }
    Ok(rgb)
}
