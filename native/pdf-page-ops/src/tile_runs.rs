//! Lossless desktop viewer transfer. Signed little-endian pixel counts:
//! positive precedes that many literal RGBA pixels, negative repeats the
//! following color. The renderer already knows the exact output dimensions.

/// Collapse solid spans in place, or leave an incompressible strip untouched.
/// Inspect eight pixels together to keep the scan cheap on large drawings.
pub(super) fn encode(bytes: &mut [u8]) -> Option<usize> {
    const BLOCK: usize = 32;
    let mut start = 0;
    let mut offset = 0;
    let mut written = 0;
    while offset + BLOCK <= bytes.len() {
        let color = [
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ];
        let solid = [color; BLOCK / 4];
        let first = offset;
        offset += BLOCK;
        if bytes[first..offset] != *solid.as_flattened() {
            continue;
        }
        while offset + BLOCK <= bytes.len()
            && bytes[offset..offset + BLOCK] == *solid.as_flattened()
        {
            offset += BLOCK;
        }
        if offset - first == BLOCK {
            continue;
        }
        // The first literal can overlap the start of this span by one word.
        // Its color is already captured. Each span frees at least 52 bytes
        // including both headers, so subsequent copies always fit.
        written = literal(bytes, start, first, written);
        let count = -(((offset - first) / 4) as i32);
        bytes[written..written + 4].copy_from_slice(&count.to_le_bytes());
        bytes[written + 4..written + 8].copy_from_slice(&color);
        written += 8;
        start = offset;
    }
    (written > 0).then(|| literal(bytes, start, bytes.len(), written))
}

fn literal(bytes: &mut [u8], start: usize, end: usize, written: usize) -> usize {
    if start == end {
        return written;
    }
    let size = end - start;
    bytes.copy_within(start..end, written + 4);
    bytes[written..written + 4].copy_from_slice(&((size / 4) as u32).to_le_bytes());
    written + 4 + size
}
