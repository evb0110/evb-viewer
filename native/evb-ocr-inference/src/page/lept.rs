// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Leptonica 1.87.0 (https://github.com/DanBloomberg/leptonica),
// BSD-2-Clause: src/morph.c, src/seedfill.c, src/binreduce.c, src/binexpand.c, src/conncomp.c,
// src/pix3.c and related files listed in NOTICE
//   Copyright (C) 2001 Leptonica.  All rights reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 2.

//! Pixel-level bit-exact ports of Leptonica binary image operations (morph.c, seedfill.c, binreduce.c, binexpand.c, conncomp.c,
//! pix3.c). Line finding (linefind) and image region finding
//! (imagefind) use them.
//!
//! Semantic details:
//! - Morphology with ASYMMETRIC_MORPH_BC: off-image is 0 for dilation; for erosion every pixel where the structuring element
//!   extends past the image is 0 (identical to Leptonica's edge cleanup). Brick sel origin (w/2, h/2);
//!   for even sizes the dilation window and the erosion window are mirror images of each other.
//! - For images of different sizes, binary operations (`pixAnd/pixOr/pixSubtract`) apply only in the intersection
//!   region, the result has the size of the first image, and outside the intersection is unchanged (pixRasterop clipping).
//! - `pixSeedfillBinary` is emulated exactly at word (32 bit) level with at most 40 iterations (because fill
//!   can spill into the word's fill bits and there is an iteration limit).
#![allow(dead_code)]

use super::outline::Bitmap;

/// Leptonica BOX (x, y, w, h; y downward)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl LBox {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> LBox {
        LBox { x, y, w, h }
    }
    /// `boxClipToRectangle`: intersection with the image (None if empty)
    pub fn clip_to(&self, w: i32, h: i32) -> Option<LBox> {
        if self.x >= w || self.y >= h || self.x + self.w <= 0 || self.y + self.h <= 0 {
            return None;
        }
        let x0 = self.x.max(0);
        let y0 = self.y.max(0);
        let x1 = (self.x + self.w).min(w);
        let y1 = (self.y + self.h).min(h);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(LBox::new(x0, y0, x1 - x0, y1 - y0))
    }
}

// ------------------------------------------------------------------ basic helpers

/// `pixZero`: are there no black pixels at all?
pub fn is_zero(b: &Bitmap) -> bool {
    first_nz(&b.data).is_none()
}

/// `pixCountPixels`
pub fn count_pixels(b: &Bitmap) -> i32 {
    count_nz(&b.data) as i32
}

/// `pixClipRectangle` (box is clipped to the image; None if no intersection)
pub fn clip_rectangle(b: &Bitmap, bx: &LBox) -> Option<Bitmap> {
    let c = bx.clip_to(b.w, b.h)?;
    let mut d = Bitmap::new(c.w, c.h);
    for y in 0..c.h {
        let s = ((c.y + y) * b.w + c.x) as usize;
        let t = (y * c.w) as usize;
        d.data[t..t + c.w as usize].copy_from_slice(&b.data[s..s + c.w as usize]);
    }
    Some(d)
}

/// Number of black pixels inside the box (`pixClipRectangle` + `pixCountPixels`; 0 if no intersection)
pub fn count_pixels_in_rect(b: &Bitmap, bx: &LBox) -> i32 {
    let Some(c) = bx.clip_to(b.w, b.h) else {
        return 0;
    };
    let mut n = 0;
    for y in c.y..c.y + c.h {
        let s = (y * b.w + c.x) as usize;
        n += count_nz(&b.data[s..s + c.w as usize]) as i32;
    }
    n
}

fn fill_rect(b: &mut Bitmap, bx: &LBox, v: u8) {
    let Some(c) = bx.clip_to(b.w, b.h) else {
        return;
    };
    for y in c.y..c.y + c.h {
        let s = (y * b.w + c.x) as usize;
        b.data[s..s + c.w as usize].iter_mut().for_each(|p| *p = v);
    }
}
/// `pixClearInRect`
pub fn clear_in_rect(b: &mut Bitmap, bx: &LBox) {
    fill_rect(b, bx, 0);
}
/// `pixSetInRect`
pub fn set_in_rect(b: &mut Bitmap, bx: &LBox) {
    fill_rect(b, bx, 1);
}

/// `boxCreate(x, y, w, h)`: None if invalid (negative size; box extending outside the +quarter)
pub fn box_create(mut x: i32, mut y: i32, mut w: i32, mut h: i32) -> Option<LBox> {
    if w < 0 || h < 0 {
        return None;
    }
    if x < 0 {
        w += x;
        x = 0;
        if w <= 0 {
            return None;
        }
    }
    if y < 0 {
        h += y;
        y = 0;
        if h <= 0 {
            return None;
        }
    }
    Some(LBox::new(x, y, w, h))
}

/// Foreground bounding box (`pixScanForForeground` 4 directions); `r` is the region clipped to the image
/// (closed intervals). Rows are scanned at word level: first the first/last non-empty row, then for the rows
/// in between only the part outside the left/right boundary found so far.
pub fn scan_bounds(b: &Bitmap, x0: i32, y0: i32, x1: i32, y1: i32) -> Option<LBox> {
    if x1 < x0 || y1 < y0 {
        return None;
    }
    let w = b.w as usize;
    let (xa, xb) = (x0 as usize, x1 as usize + 1);
    let row = |y: i32| &b.data[y as usize * w + xa..y as usize * w + xb];
    let miny = (y0..=y1).find(|&y| first_nz(row(y)).is_some())?;
    let maxy = (miny..=y1)
        .rev()
        .find(|&y| first_nz(row(y)).is_some())
        .unwrap_or(miny);
    let (mut minx, mut maxx) = (usize::MAX, None::<usize>);
    for y in miny..=maxy {
        let r = row(y);
        // left: only the [0, minx) interval can give new information
        if let Some(i) = first_nz(&r[..minx.min(r.len())]) {
            minx = i;
        }
        // right: only the (maxx, len) interval
        let from = maxx.map_or(0, |m| m + 1);
        if from < r.len()
            && let Some(i) = last_nz(&r[from..])
        {
            maxx = Some(from + i);
        }
    }
    let (minx, maxx) = (minx as i32 + x0, maxx? as i32 + x0);
    Some(LBox::new(minx, miny, maxx - minx + 1, maxy - miny + 1))
}

const WORD: usize = 8;

/// Index of the first non-zero byte (with 8-byte words).
#[inline]
pub fn first_nz(s: &[u8]) -> Option<usize> {
    // skip all-zero 32-byte blocks with SIMD, use words for the rest
    let mut i = zero_prefix32(s);
    while i + WORD <= s.len() {
        let v = u64::from_le_bytes(s[i..i + WORD].try_into().unwrap());
        if v != 0 {
            return Some(i + (v.trailing_zeros() / 8) as usize);
        }
        i += WORD;
    }
    s[i..].iter().position(|&v| v != 0).map(|k| i + k)
}

/// Index of the last non-zero byte.
#[inline]
pub fn last_nz(s: &[u8]) -> Option<usize> {
    let mut e = s.len() - zero_suffix32(s);
    while e >= WORD {
        let v = u64::from_le_bytes(s[e - WORD..e].try_into().unwrap());
        if v != 0 {
            return Some(e - 1 - (v.leading_zeros() / 8) as usize);
        }
        e -= WORD;
    }
    s[..e].iter().rposition(|&v| v != 0)
}

/// Total length of the leading all-zero 32-byte blocks (NEON / SSE2; with words otherwise).
#[inline]
fn zero_prefix32(s: &[u8]) -> usize {
    let mut i = 0;
    while i + 32 <= s.len() && block32_zero(&s[i..i + 32]) {
        i += 32;
    }
    i
}

/// Total length of the trailing all-zero 32-byte blocks.
#[inline]
fn zero_suffix32(s: &[u8]) -> usize {
    let mut k = 0;
    while k + 32 <= s.len() && block32_zero(&s[s.len() - k - 32..s.len() - k]) {
        k += 32;
    }
    k
}

/// Are the 32 bytes all zero?
#[inline(always)]
fn block32_zero(b: &[u8]) -> bool {
    debug_assert_eq!(b.len(), 32);
    #[cfg(target_arch = "aarch64")]
    // SAFETY: NEON is a baseline feature on aarch64; b is 32 bytes.
    unsafe {
        use std::arch::aarch64::*;
        let v = vorrq_u8(vld1q_u8(b.as_ptr()), vld1q_u8(b.as_ptr().add(16)));
        vmaxvq_u8(v) == 0
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is a baseline feature on x86_64; b is 32 bytes (unaligned load).
    unsafe {
        use std::arch::x86_64::*;
        let v = _mm_or_si128(
            _mm_loadu_si128(b.as_ptr() as *const __m128i),
            _mm_loadu_si128(b.as_ptr().add(16) as *const __m128i),
        );
        _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_setzero_si128())) == 0xffff
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        b.chunks_exact(8)
            .all(|c| u64::from_le_bytes(c.try_into().unwrap()) == 0)
    }
}

/// Number of non-zero bytes (vectorizes with u8 lane counters).
#[inline]
pub fn count_nz(s: &[u8]) -> usize {
    let mut total = 0usize;
    // 16 lanes x at most 255 steps: u8 counters do not overflow
    for blk in s.chunks(16 * 255) {
        let mut acc = [0u8; 16];
        let mut it = blk.chunks_exact(16);
        for c in &mut it {
            for k in 0..16 {
                acc[k] += (c[k] != 0) as u8;
            }
        }
        total += acc.iter().map(|&v| v as usize).sum::<usize>();
        total += it.remainder().iter().filter(|&&v| v != 0).count();
    }
    total
}

/// `pixClipBoxToForeground(pixs, boxs, NULL, &boxd)`: if `boxs` is None, the whole image
/// (`pixClipToForeground`). None if there is no foreground or the box is invalid.
pub fn clip_box_to_foreground(b: &Bitmap, boxs: Option<LBox>) -> Option<LBox> {
    clip_box_to_foreground_with(b.w, b.h, boxs, |x0, y0, x1, y1| {
        scan_bounds(b, x0, y0, x1, y1)
    })
}

/// [`clip_box_to_foreground`] for a `w` x `h` image whose foreground box in a closed region is given by
/// `scan(x0, y0, x1, y1)` ([`scan_bounds`] semantics).
pub fn clip_box_to_foreground_with(
    w: i32,
    h: i32,
    boxs: Option<LBox>,
    scan: impl Fn(i32, i32, i32, i32) -> Option<LBox>,
) -> Option<LBox> {
    let Some(bs) = boxs else {
        if w <= 0 || h <= 0 {
            return None;
        }
        return scan(0, 0, w - 1, h - 1);
    };
    let cbw = bs.w.min(w - bs.x);
    let cbh = bs.h.min(h - bs.y);
    if cbw < 0 || cbh < 0 {
        return None;
    }
    // boxt = boxCreate(...); if NULL, pixScanForForeground scans the whole image
    match box_create(bs.x, bs.y, cbw, cbh) {
        None => {
            if w <= 0 || h <= 0 {
                return None;
            }
            scan(0, 0, w - 1, h - 1)
        }
        Some(bt) => {
            let c = bt.clip_to(w, h)?;
            scan(c.x, c.y, c.x + c.w - 1, c.y + c.h - 1)
        }
    }
}

/// `pixRasterop(d, dx, dy, s.w, s.h, PIX_SRC | PIX_DST, s, 0, 0)` (clipped OR)
pub fn or_at(d: &mut Bitmap, dx: i32, dy: i32, s: &Bitmap) {
    for y in 0..s.h {
        let ty = dy + y;
        if ty < 0 || ty >= d.h {
            continue;
        }
        for x in 0..s.w {
            let tx = dx + x;
            if tx >= 0 && tx < d.w && s.data[(y * s.w + x) as usize] != 0 {
                d.data[(ty * d.w + tx) as usize] = 1;
            }
        }
    }
}

/// 8 bpp gray image (row-major)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gray8 {
    pub w: i32,
    pub h: i32,
    pub data: Vec<u8>,
}

impl Gray8 {
    pub fn new(w: i32, h: i32) -> Gray8 {
        Gray8 {
            w,
            h,
            data: vec![0; (w.max(0) * h.max(0)) as usize],
        }
    }
    #[inline]
    pub fn get(&self, x: i32, y: i32) -> i32 {
        self.data[(y * self.w + x) as usize] as i32
    }
    #[inline]
    pub fn set(&mut self, x: i32, y: i32, v: u8) {
        self.data[(y * self.w + x) as usize] = v;
    }
}

/// `pixBlockconv(pix, wc, hc)` (8 bpp; `pixBlockconvGray` + `blockconvLow`, including border normalization)
pub fn blockconv(s: &Gray8, mut wc: i32, mut hc: i32) -> Gray8 {
    let (w, h) = (s.w, s.h);
    if wc <= 0 || hc <= 0 {
        return s.clone();
    }
    if w < 2 * wc + 1 || h < 2 * hc + 1 {
        wc = wc.min((w - 1) / 2);
        hc = hc.min((h - 1) / 2);
    }
    if wc == 0 || hc == 0 {
        return s.clone();
    }
    // pixBlockconvAccum: acc(i, j) = v + acc(i, j-1) + acc(i-1, j) - acc(i-1, j-1) (wrapping) equals the row's
    // running sum + acc(i-1, j) in the same ring
    let (wu, hu) = (w as usize, h as usize);
    let mut acc: Vec<u32> = Vec::with_capacity(wu * hu);
    for i in 0..hu {
        let mut rs = 0u32;
        for j in 0..wu {
            rs = rs.wrapping_add(s.data[i * wu + j] as u32);
            let above = if i == 0 { 0 } else { acc[(i - 1) * wu + j] };
            acc.push(rs.wrapping_add(above));
        }
    }
    let mut d = Gray8::new(w, h);
    let wmwc = w - wc;
    let hmhc = h - hc;
    if wmwc <= 0 || hmhc <= 0 {
        return d;
    }
    let fwc = 2 * wc + 1;
    let fhc = 2 * hc + 1;
    let norm: f32 = (1.0f64 / (fwc as f32 * fhc as f32) as f64) as f32;
    // rows are independent given the accumulator
    super::par::rows_mut(&mut d.data, wu, 256, |y0, blk| {
        for (k, out) in blk.chunks_exact_mut(wu).enumerate() {
            let i = (y0 + k) as i32;
            let imin = (i - 1 - hc).max(0) as usize;
            let imax = (i + hc).min(h - 1) as usize;
            let (rmin, rmax) = (
                &acc[imin * wu..(imin + 1) * wu],
                &acc[imax * wu..(imax + 1) * wu],
            );
            for (j, o) in out.iter_mut().enumerate() {
                let jj = j as i32;
                let jmin = (jj - 1 - wc).max(0) as usize;
                let jmax = (jj + wc).min(w - 1) as usize;
                let val = rmax[jmax]
                    .wrapping_sub(rmax[jmin])
                    .wrapping_add(rmin[jmin])
                    .wrapping_sub(rmin[jmax]);
                // (l_uint8)(norm * val + 0.5): product is float, addition is double (no fusion)
                *o = ((norm * val as f32) as f64 + 0.5) as u8;
            }
        }
    });
    let fix = |d: &mut Gray8, i: i32, j: i32, f: f32| {
        let val = d.get(j, i) as u32;
        let r = (val as f32 * f).min(255.0);
        d.set(j, i, r as u8);
    };
    for i in 0..=hc {
        let hn = 1.max(hc + i);
        let normh = fhc as f32 / hn as f32;
        for j in 0..=wc {
            let wn = 1.max(wc + j);
            let normw = fwc as f32 / wn as f32;
            let val = d.get(j, i) as u32;
            let r = (val as f32 * normh * normw).min(255.0);
            d.set(j, i, r as u8);
        }
        for j in wc + 1..wmwc {
            fix(&mut d, i, j, normh);
        }
        for j in wmwc..w {
            let wn = wc + w - j;
            let normw = fwc as f32 / wn as f32;
            let val = d.get(j, i) as u32;
            let r = (val as f32 * normh * normw).min(255.0);
            d.set(j, i, r as u8);
        }
    }
    for i in hmhc..h {
        let hn = hc + h - i;
        let normh = fhc as f32 / hn as f32;
        for j in 0..=wc {
            let wn = wc + j;
            let normw = fwc as f32 / wn as f32;
            let val = d.get(j, i) as u32;
            let r = (val as f32 * normh * normw).min(255.0);
            d.set(j, i, r as u8);
        }
        for j in wc + 1..wmwc {
            fix(&mut d, i, j, normh);
        }
        for j in wmwc..w {
            let wn = wc + w - j;
            let normw = fwc as f32 / wn as f32;
            let val = d.get(j, i) as u32;
            let r = (val as f32 * normh * normw).min(255.0);
            d.set(j, i, r as u8);
        }
    }
    for i in hc + 1..hmhc {
        for j in 0..=wc {
            let wn = wc + j;
            fix(&mut d, i, j, fwc as f32 / wn as f32);
        }
        for j in wmwc..w {
            let wn = wc + w - j;
            fix(&mut d, i, j, fwc as f32 / wn as f32);
        }
    }
    d
}

/// `pixRasterop(d, 0, 0, d.w, d.h, op, s, 0, 0)`: d = op(s, d) in the intersection region.
fn rop(d: &mut Bitmap, s: &Bitmap, op: impl Fn(u8, u8) -> u8) {
    let w = d.w.min(s.w).max(0) as usize;
    let h = d.h.min(s.h).max(0) as usize;
    if w == 0 {
        return;
    }
    let (dw, sw) = (d.w as usize, s.w as usize);
    // row slices (bounds checked once per row: the loop vectorizes)
    for (drow, srow) in d
        .data
        .chunks_exact_mut(dw)
        .zip(s.data.chunks_exact(sw))
        .take(h)
    {
        for (o, &v) in drow[..w].iter_mut().zip(&srow[..w]) {
            *o = op(v, *o);
        }
    }
}
/// `pixSubtract(a, a, b)`: a &= !b (in the intersection)
pub fn subtract_in_place(a: &mut Bitmap, b: &Bitmap) {
    rop(a, b, |s, d| d & (s ^ 1));
}
/// `pixSubtract(NULL, a, b)`
pub fn subtract(a: &Bitmap, b: &Bitmap) -> Bitmap {
    let mut d = a.clone();
    subtract_in_place(&mut d, b);
    d
}
/// `pixAnd(a, a, b)` (`a &= b`)
pub fn and_in_place(a: &mut Bitmap, b: &Bitmap) {
    rop(a, b, |s, d| d & s);
}
/// `pixAnd(NULL, a, b)` (`a & b`)
pub fn and(a: &Bitmap, b: &Bitmap) -> Bitmap {
    let mut d = a.clone();
    and_in_place(&mut d, b);
    d
}
/// `pixOr(a, a, b)` (`a |= b`)
pub fn or_in_place(a: &mut Bitmap, b: &Bitmap) {
    rop(a, b, |s, d| d | s);
}

// ------------------------------------------------------------------ morphology (brick sels)

/// Yields the 1-runs in a row (half-open [a, b)) in order. Pixels are 0/1; arrays of zeros and ones
/// are skipped in 8-byte words.
#[inline]
fn for_each_run(row: &[u8], mut f: impl FnMut(usize, usize)) {
    const ONES: u64 = 0x0101_0101_0101_0101;
    let n = row.len();
    let word = |i: usize| u64::from_le_bytes(row[i..i + 8].try_into().unwrap());
    let mut i = 0;
    while i < n {
        // run start: first non-zero byte
        while i + 8 <= n {
            let v = word(i);
            if v != 0 {
                i += (v.trailing_zeros() / 8) as usize;
                break;
            }
            i += 8;
        }
        while i < n && row[i] == 0 {
            i += 1;
        }
        if i >= n {
            return;
        }
        let a = i;
        // run end: first zero byte (for 0/1 bytes v ^ ONES makes zero bytes 1)
        while i + 8 <= n {
            let z = word(i) ^ ONES;
            if z != 0 {
                i += (z.trailing_zeros() / 8) as usize;
                break;
            }
            i += 8;
        }
        while i < n && row[i] != 0 {
            i += 1;
        }
        f(a, i);
    }
}

/// [`for_each_run`] variant that counts any non-zero byte as a pixel (run end byte-wise).
#[inline]
fn for_each_run_nz(row: &[u8], mut f: impl FnMut(usize, usize)) {
    let n = row.len();
    let mut i = 0;
    while i < n {
        match first_nz(&row[i..]) {
            None => return,
            Some(k) => i += k,
        }
        let a = i;
        while i < n && row[i] != 0 {
            i += 1;
        }
        f(a, i);
    }
}

/// A `w` x `h` image whose rows are produced by `f(first_row, rows)` on zeroed row blocks, in parallel
/// like [`super::par::rows_mut`]. The buffer is not zeroed up front (`calloc` of a reused large block
/// clears it serially): each row block is cleared by the thread that fills it.
pub(crate) fn new_rows_par(
    w: i32,
    h: i32,
    min_rows: usize,
    f: impl Fn(usize, &mut [u8]) + Sync,
) -> Bitmap {
    let (wu, hu) = (w.max(0) as usize, h.max(0) as usize);
    let n = wu * hu;
    let mut data: Vec<u8> = Vec::with_capacity(n);
    if wu > 0 {
        super::par::rows_mut(
            &mut data.spare_capacity_mut()[..n],
            wu,
            min_rows,
            |y0, blk| {
                for v in blk.iter_mut() {
                    v.write(0);
                }
                // SAFETY: every element of `blk` was just initialized; MaybeUninit<u8> has u8's layout.
                let blk = unsafe { &mut *(blk as *mut [std::mem::MaybeUninit<u8>] as *mut [u8]) };
                f(y0, blk);
            },
        );
    }
    // SAFETY: rows_mut hands out every row block of the first n elements exactly once (all initialized above).
    unsafe { data.set_len(n) };
    Bitmap { w, h, data }
}

/// Horizontal dilation, sel width `hs`, origin `hs/2`: d(x) = OR s[x-(hs-1-cx) ..= x+cx] (within the image).
/// Each 1-run [a, b) fills the interval [a-cx, b-1+(hs-1-cx)] in the output (clipped to the image).
fn dilate_h(s: &Bitmap, hs: i32) -> Bitmap {
    if hs <= 1 {
        return s.clone();
    }
    let cx = hs as usize / 2;
    let (lo, hi) = (hs as usize - 1 - cx, cx);
    let w = s.w as usize;
    new_rows_par(s.w, s.h, PAR_MIN_ROWS, |y0, out| {
        for (row, drow) in s.data[y0 * w..]
            .chunks_exact(w)
            .zip(out.chunks_exact_mut(w))
        {
            for_each_run(row, |a, b| {
                let (x0, x1) = (a.saturating_sub(hi), (b + lo).min(w));
                drow[x0..x1].fill(1);
            });
        }
    })
}

/// Minimum rows per thread in parallel operations split into row blocks
const PAR_MIN_ROWS: usize = 256;

/// Vertical sliding window (column counters in row order): window [y-lo, y+hi] (clipped to the image).
/// Dilation: counter > 0; erosion: window fully inside and counter == lo+hi+1. Counters are u8 or u16
/// depending on the window size (the compiler vectorizes the row loops).
fn vwindow(s: &Bitmap, lo: i32, hi: i32, erode: bool) -> Bitmap {
    if lo + hi < u8::MAX as i32 {
        vwindow_t::<u8>(s, lo, hi, erode)
    } else {
        vwindow_t::<u16>(s, lo, hi, erode)
    }
}

trait Counter: Copy + Default + Eq + Send + Sync {
    fn from_i32(v: i32) -> Self;
    fn from_u8(v: u8) -> Self;
    fn add(self, o: Self) -> Self;
    fn sub(self, o: Self) -> Self;
}
impl Counter for u8 {
    #[inline(always)]
    fn from_i32(v: i32) -> Self {
        v as u8
    }
    #[inline(always)]
    fn from_u8(v: u8) -> Self {
        v
    }
    #[inline(always)]
    fn add(self, o: Self) -> Self {
        self.wrapping_add(o)
    }
    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        self.wrapping_sub(o)
    }
}
impl Counter for u16 {
    #[inline(always)]
    fn from_i32(v: i32) -> Self {
        v as u16
    }
    #[inline(always)]
    fn from_u8(v: u8) -> Self {
        v as u16
    }
    #[inline(always)]
    fn add(self, o: Self) -> Self {
        self.wrapping_add(o)
    }
    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        self.wrapping_sub(o)
    }
}

fn vwindow_t<C: Counter>(s: &Bitmap, lo: i32, hi: i32, erode: bool) -> Bitmap {
    let (w, h) = (s.w as usize, s.h);
    if w == 0 || h <= 0 {
        return Bitmap::new(s.w, s.h);
    }
    let full = C::from_i32(lo + hi + 1);
    let zero = C::default();
    let row = |r: i32| &s.data[r as usize * w..(r as usize + 1) * w];
    // row blocks are independent: at block start the counters are rebuilt from the window
    new_rows_par(s.w, s.h, PAR_MIN_ROWS, |y0, out| {
        let y0 = y0 as i32;
        let y1 = y0 + (out.len() / w) as i32;
        let mut cnt = vec![zero; w];
        for r in (y0 - lo).max(0)..=(y0 + hi).min(h - 1) {
            for (c, &p) in cnt.iter_mut().zip(row(r)) {
                *c = c.add(C::from_u8(p));
            }
        }
        for y in y0..y1 {
            if !erode || (y - lo >= 0 && y + hi < h) {
                let drow = &mut out[(y - y0) as usize * w..(y - y0 + 1) as usize * w];
                if erode {
                    for (o, &c) in drow.iter_mut().zip(cnt.iter()) {
                        *o = (c == full) as u8;
                    }
                } else {
                    for (o, &c) in drow.iter_mut().zip(cnt.iter()) {
                        *o = (c != zero) as u8;
                    }
                }
            }
            if y + 1 == y1 {
                break;
            }
            let out_r = y - lo >= 0;
            let inn = y + 1 + hi < h;
            match (out_r, inn) {
                (true, true) => {
                    for ((c, &a), &b) in cnt.iter_mut().zip(row(y + 1 + hi)).zip(row(y - lo)) {
                        *c = c.add(C::from_u8(a)).sub(C::from_u8(b));
                    }
                }
                (true, false) => {
                    for (c, &b) in cnt.iter_mut().zip(row(y - lo)) {
                        *c = c.sub(C::from_u8(b));
                    }
                }
                (false, true) => {
                    for (c, &a) in cnt.iter_mut().zip(row(y + 1 + hi)) {
                        *c = c.add(C::from_u8(a));
                    }
                }
                (false, false) => {}
            }
        }
    })
}

/// Vertical dilation, sel height `vs`, origin `vs/2`: window [y-(vs-1-cy), y+cy].
fn dilate_v(s: &Bitmap, vs: i32) -> Bitmap {
    if vs <= 1 {
        return s.clone();
    }
    let cy = vs / 2;
    vwindow(s, vs - 1 - cy, cy, false)
}

/// Horizontal erosion: d(x) = AND s[x-cx ..= x+hs-1-cx]; 0 if the window extends past the image.
/// Each 1-run [a, b) fills the interval [a+cx, b-1-(hs-1-cx)] in the output (since the run is inside the image
/// the overflow condition holds automatically).
fn erode_h(s: &Bitmap, hs: i32) -> Bitmap {
    if hs <= 1 {
        return s.clone();
    }
    let cx = hs as usize / 2;
    let (lo, hi) = (cx, hs as usize - 1 - cx);
    let w = s.w as usize;
    new_rows_par(s.w, s.h, PAR_MIN_ROWS, |y0, out| {
        for (row, drow) in s.data[y0 * w..]
            .chunks_exact(w)
            .zip(out.chunks_exact_mut(w))
        {
            for_each_run(row, |a, b| {
                if b - a >= hs as usize {
                    drow[a + lo..b - hi].fill(1);
                }
            });
        }
    })
}

/// Vertical erosion: window [y-cy, y+vs-1-cy], 0 if it overflows.
fn erode_v(s: &Bitmap, vs: i32) -> Bitmap {
    if vs <= 1 {
        return s.clone();
    }
    let cy = vs / 2;
    vwindow(s, cy, vs - 1 - cy, true)
}

/// `pixDilateBrick`
pub fn dilate_brick(s: &Bitmap, hsize: i32, vsize: i32) -> Bitmap {
    dilate_v(&dilate_h(s, hsize), vsize)
}
/// `pixErodeBrick`
pub fn erode_brick(s: &Bitmap, hsize: i32, vsize: i32) -> Bitmap {
    erode_v(&erode_h(s, hsize), vsize)
}
/// `pixOpenBrick` (separable: erosion h, v; dilation h, v)
pub fn open_brick(s: &Bitmap, hsize: i32, vsize: i32) -> Bitmap {
    let e = erode_brick(s, hsize, vsize);
    dilate_brick(&e, hsize, vsize)
}
/// `pixCloseBrick` (dilation h, v; erosion h, v; with edge effects)
pub fn close_brick(s: &Bitmap, hsize: i32, vsize: i32) -> Bitmap {
    let d = dilate_brick(s, hsize, vsize);
    erode_brick(&d, hsize, vsize)
}
/// `pixCloseSafeBrick`: adds a zero border of width a multiple of 32, closes, removes the border.
pub fn close_safe_brick(s: &Bitmap, hsize: i32, vsize: i32) -> Bitmap {
    if hsize == 1 && vsize == 1 {
        return s.clone();
    }
    let maxtrans = (hsize / 2).max(vsize / 2);
    let bord = 32 * ((maxtrans + 31) / 32);
    let (bw, bh) = (s.w + 2 * bord, s.h + 2 * bord);
    let mut b = Bitmap::new(bw, bh);
    for y in 0..s.h {
        let src = (y * s.w) as usize;
        let dst = ((y + bord) * bw + bord) as usize;
        b.data[dst..dst + s.w as usize].copy_from_slice(&s.data[src..src + s.w as usize]);
    }
    let c = close_brick(&b, hsize, vsize);
    let mut d = Bitmap::new(s.w, s.h);
    for y in 0..s.h {
        let src = ((y + bord) * bw + bord) as usize;
        let dst = (y * s.w) as usize;
        d.data[dst..dst + s.w as usize].copy_from_slice(&c.data[src..src + s.w as usize]);
    }
    d
}

// ------------------------------------------------------------------ seed filling (word level)

/// Packing 8 bytes (zero/non-zero) into 8 bits with the first byte as the most significant bit.
#[inline(always)]
fn pack8(x: u64) -> u32 {
    // per byte: high bit if non-zero
    const L: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let nz = (((x & L) + L) | x) & !L;
    // high bit of byte k -> bit (7 - k) in the result
    (((nz >> 7).wrapping_mul(0x8040_2010_0804_0201)) >> 56) as u32
}

/// Leptonica 1 bpp packing: `wpl` words per row, pixel x -> word x/32, bit 31 - x%32.
pub(crate) fn pack(b: &Bitmap) -> (Vec<u32>, usize) {
    let wpl = ((b.w + 31) / 32) as usize;
    if b.w <= 0 {
        return (vec![0u32; wpl * b.h.max(0) as usize], wpl);
    }
    // every word is produced in order (no zero-filled buffer)
    let pack32 = pack32_fn();
    let mut v = Vec::with_capacity(wpl * b.h as usize);
    for row in b.data.chunks_exact(b.w as usize) {
        v.extend(row.chunks(32).map(|ch| {
            if ch.len() == 32 {
                pack32(ch.try_into().unwrap())
            } else {
                let mut word = 0u32;
                for (k, &p) in ch.iter().enumerate() {
                    word |= ((p != 0) as u32) << (31 - k);
                }
                word
            }
        }));
    }
    (v, wpl)
}

/// 32 bytes -> one Leptonica word (non-zero byte k -> bit 31 - k), portable version.
#[inline]
fn pack32_scalar(ch: &[u8; 32]) -> u32 {
    let mut word = 0u32;
    for j in 0..4 {
        word |= pack8(u64::from_le_bytes(ch[8 * j..8 * j + 8].try_into().unwrap())) << (24 - 8 * j);
    }
    word
}

/// [`pack32_scalar`] with NEON: byte masks weighted 128..1 per group of 8 and summed pairwise.
#[cfg(target_arch = "aarch64")]
#[inline]
fn pack32_neon(ch: &[u8; 32]) -> u32 {
    use std::arch::aarch64::*;
    // SAFETY: NEON is a baseline feature on aarch64; `ch` is 32 bytes.
    unsafe {
        const W: [u8; 16] = [128, 64, 32, 16, 8, 4, 2, 1, 128, 64, 32, 16, 8, 4, 2, 1];
        let w = vld1q_u8(W.as_ptr());
        let (a, b) = (vld1q_u8(ch.as_ptr()), vld1q_u8(ch.as_ptr().add(16)));
        let (ta, tb) = (vandq_u8(vtstq_u8(a, a), w), vandq_u8(vtstq_u8(b, b), w));
        let s = vpaddq_u8(ta, tb);
        let s = vpaddq_u8(s, s);
        let s = vpaddq_u8(s, s);
        u32::from_be(vgetq_lane_u32::<0>(vreinterpretq_u32_u8(s)))
    }
}

/// [`pack32_scalar`] with SSE2 (baseline on x86_64): zero-byte masks, inverted, bit-reversed.
#[cfg(target_arch = "x86_64")]
#[inline]
fn pack32_sse2(ch: &[u8; 32]) -> u32 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is a baseline feature on x86_64; unaligned loads of the 32 bytes.
    unsafe {
        let z = _mm_setzero_si128();
        let lo = _mm_movemask_epi8(_mm_cmpeq_epi8(
            _mm_loadu_si128(ch.as_ptr() as *const __m128i),
            z,
        )) as u32;
        let hi = _mm_movemask_epi8(_mm_cmpeq_epi8(
            _mm_loadu_si128(ch.as_ptr().add(16) as *const __m128i),
            z,
        )) as u32;
        (!(lo | (hi << 16))).reverse_bits()
    }
}

/// [`pack32_scalar`] with AVX2 (one compare and mask per 32 bytes).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack32_avx2_impl(ch: &[u8; 32]) -> u32 {
    use std::arch::x86_64::*;
    // SAFETY: the caller checked AVX2; unaligned load of the 32 bytes.
    let m = unsafe {
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(
            _mm256_loadu_si256(ch.as_ptr() as *const __m256i),
            _mm256_setzero_si256(),
        ))
    } as u32;
    (!m).reverse_bits()
}

#[cfg(target_arch = "x86_64")]
fn pack32_avx2(ch: &[u8; 32]) -> u32 {
    // SAFETY: only selected by `pack32_fn` when AVX2 is available.
    unsafe { pack32_avx2_impl(ch) }
}

/// The fastest available 32-byte packer (all give identical words).
fn pack32_fn() -> fn(&[u8; 32]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        pack32_neon
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            pack32_avx2
        } else {
            pack32_sse2
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        pack32_scalar
    }
}

/// byte value (8 bits, MSB is the first pixel) -> 8 pixel bytes
pub(crate) static EXPAND: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut v = 0;
    while v < 256 {
        let mut x = 0u64;
        let mut k = 0;
        while k < 8 {
            if v & (0x80 >> k) != 0 {
                x |= 1 << (8 * k);
            }
            k += 1;
        }
        t[v] = x;
        v += 1;
    }
    t
};

/// Inverse of [`pack`]: bit -> 0/1 byte (`w` pixels/row).
pub(crate) fn unpack(d: &[u32], wpl: usize, w: i32, h: i32) -> Bitmap {
    let mut out = Bitmap::new(w, h);
    unpack_or_into(d, wpl, &mut out);
    out
}

/// `out |= unpack(d)` (`out` has the packed image's size; pixels are 0/1).
fn unpack_or_into(d: &[u32], wpl: usize, out: &mut Bitmap) {
    let w = out.w;
    if w <= 0 {
        return;
    }
    for (row, words) in out
        .data
        .chunks_exact_mut(w as usize)
        .zip(d.chunks_exact(wpl))
    {
        for (ch, &word) in row.chunks_mut(32).zip(words) {
            if word == 0 {
                continue;
            }
            if ch.len() == 32 {
                for j in 0..4 {
                    let g = ((word >> (24 - 8 * j)) & 0xff) as usize;
                    let o: &mut [u8; 8] = (&mut ch[8 * j..8 * j + 8]).try_into().unwrap();
                    *o = (u64::from_le_bytes(*o) | EXPAND[g]).to_le_bytes();
                }
            } else {
                for (k, o) in ch.iter_mut().enumerate() {
                    *o |= ((word >> (31 - k)) & 1) as u8;
                }
            }
        }
    }
}

/// Intra-word horizontal filling: all of `mask`'s 1-runs that intersect `word` (the fixed point of
/// Leptonica's `word = (word | word>>1 | word<<1) & mask` iteration). With a carry chain: for a seeded
/// run `mask + seed` zeroes the bits from the seed to the end of the run and sets the bit right above the run (0 in mask)
/// -> upward direction; downward direction via bit reversal.
#[inline]
fn hfill(word: u32, mask: u32) -> u32 {
    let s = word & mask;
    if s == 0 || s == mask {
        return s;
    }
    let up = |m: u32, s: u32| m & ((m.wrapping_add(s) ^ m) | s);
    up(mask, s) | up(mask.reverse_bits(), s.reverse_bits()).reverse_bits()
}


/// Geometry of a packed seed fill: `h` rows / `wpl` words are processed (the intersection of seed and mask).
/// `full` / `endmask`: the `pixEqual` comparison of the seed (whole words, then the masked last word).
#[derive(Clone, Copy)]
struct FillGeom {
    h: usize,
    wpl: usize,
    wpls: usize,
    wplm: usize,
    conn: i32,
    full: usize,
    endmask: u32,
}

impl FillGeom {
    /// Is a change `diff` of word `j` visible to `pixEqual` (inside the image width)?
    #[inline(always)]
    fn visible(&self, j: usize, diff: u32) -> bool {
        j < self.full || (j == self.full && diff & self.endmask != 0)
    }
}

/// Non-zero word range [lo, hi) of a row (lo == hi: all zero).
type Span = (usize, usize);

fn span_of(row: &[u32]) -> Span {
    match row.iter().position(|&v| v != 0) {
        None => (0, 0),
        Some(lo) => (
            lo,
            row.len() - row.iter().rev().position(|&v| v != 0).unwrap(),
        ),
    }
}

/// The words a row update can change: its own non-zero words and those reached from the processed
/// neighbour row's non-zero words (one word to each side for 8-connectivity: the corner bits).
#[inline]
fn work_span(me: Span, nb: Span, g: &FillGeom) -> Span {
    let ext = if g.conn == 4 { 0 } else { 1 };
    let (mut lo, mut hi) = (usize::MAX, 0);
    if me.0 < me.1 {
        (lo, hi) = me;
    }
    if nb.0 < nb.1 {
        lo = lo.min(nb.0.saturating_sub(ext));
        hi = hi.max((nb.1 + ext).min(g.wpl));
    }
    if lo >= hi { (0, 0) } else { (lo, hi) }
}

/// Word `j` of row `i` in the UL->LR pass of `seedfillBinaryLow` (reads row `i - 1` as already processed
/// and word `j - 1` of row `i` as already processed).
#[inline(always)]
fn fill_word_fwd(d: &[u32], m: &[u32], g: &FillGeom, i: usize, j: usize) -> u32 {
    let (wpl, wpls) = (g.wpl, g.wpls);
    let mut word = d[i * wpls + j];
    let mask = m[i * g.wplm + j];
    if i > 0 {
        let above = d[(i - 1) * wpls + j];
        if g.conn == 4 {
            word |= above;
        } else {
            word |= above | (above << 1) | (above >> 1);
            if j > 0 {
                word |= d[(i - 1) * wpls + j - 1] << 31;
            }
            if j < wpl - 1 {
                word |= d[(i - 1) * wpls + j + 1] >> 31;
            }
        }
    }
    if j > 0 {
        word |= d[i * wpls + j - 1] << 31;
    }
    word &= mask;
    hfill(word, mask)
}

/// Word `j` of row `i` in the LR->UL pass (reads row `i + 1` and word `j + 1` of row `i` as processed).
#[inline(always)]
fn fill_word_bwd(d: &[u32], m: &[u32], g: &FillGeom, i: usize, j: usize) -> u32 {
    let (h, wpl, wpls) = (g.h, g.wpl, g.wpls);
    let mut word = d[i * wpls + j];
    let mask = m[i * g.wplm + j];
    if i < h - 1 {
        let below = d[(i + 1) * wpls + j];
        if g.conn == 4 {
            word |= below;
        } else {
            word |= below | (below << 1) | (below >> 1);
            if j > 0 {
                word |= d[(i + 1) * wpls + j - 1] << 31;
            }
            if j < wpl - 1 {
                word |= d[(i + 1) * wpls + j + 1] >> 31;
            }
        }
    }
    if j < wpl - 1 {
        word |= d[i * wpls + j + 1] >> 31;
    }
    word &= mask;
    hfill(word, mask)
}

/// Result of a row update: (changed, changed inside the image width, new non-zero span).
type RowUpd = (bool, bool, Span);

/// Row `i` of the UL->LR pass restricted to the work span `ws` (the words outside it and outside the
/// carry run continuing to its right have zero inputs and stay zero).
fn fill_row_fwd(d: &mut [u32], m: &[u32], g: &FillGeom, i: usize, ws: Span, old: Span) -> RowUpd {
    let (mut changed, mut vis) = (false, false);
    if ws.0 >= ws.1 {
        return (false, false, old);
    }
    let mut j = ws.0;
    while j < g.wpl {
        // past the work span only the carry from the left word can set bits
        if j >= ws.1 && (d[i * g.wpls + j - 1] << 31) & m[i * g.wplm + j] == 0 {
            break;
        }
        let nw = fill_word_fwd(d, m, g, i, j);
        let o = &mut d[i * g.wpls + j];
        if nw != *o {
            changed = true;
            vis |= g.visible(j, nw ^ *o);
            *o = nw;
        }
        j += 1;
    }
    if !changed {
        return (false, false, old);
    }
    let sp = span_of(&d[i * g.wpls + ws.0..i * g.wpls + j]);
    (
        true,
        vis,
        if sp.0 < sp.1 {
            (sp.0 + ws.0, sp.1 + ws.0)
        } else {
            (0, 0)
        },
    )
}

/// Row `i` of the LR->UL pass restricted to the work span `ws` (and the carry run continuing to its left).
fn fill_row_bwd(d: &mut [u32], m: &[u32], g: &FillGeom, i: usize, ws: Span, old: Span) -> RowUpd {
    let (mut changed, mut vis) = (false, false);
    if ws.0 >= ws.1 {
        return (false, false, old);
    }
    let mut j = ws.1;
    let mut lo = ws.0;
    while j > 0 {
        let k = j - 1;
        if k < ws.0 {
            if (d[i * g.wpls + k + 1] >> 31) & m[i * g.wplm + k] == 0 {
                break;
            }
            lo = k;
        }
        let nw = fill_word_bwd(d, m, g, i, k);
        let o = &mut d[i * g.wpls + k];
        if nw != *o {
            changed = true;
            vis |= g.visible(k, nw ^ *o);
            *o = nw;
        }
        j -= 1;
    }
    if !changed {
        return (false, false, old);
    }
    let sp = span_of(&d[i * g.wpls + lo..i * g.wpls + ws.1]);
    (
        true,
        vis,
        if sp.0 < sp.1 {
            (sp.0 + lo, sp.1 + lo)
        } else {
            (0, 0)
        },
    )
}

/// Row state carried between [`seedfill_iter`] calls.
struct FillRows {
    /// non-zero word span of each row (current state)
    span: Vec<Span>,
    /// the previous LR->UL pass changed the row (relative to its input)
    bwd_grew: Vec<bool>,
    /// this UL->LR pass changed the row (relative to the iteration's starting state)
    fwd_grew: Vec<bool>,
    first: bool,
}

/// One `seedfillBinaryLow` iteration (UL->LR + LR->UL pass), recomputing only the rows whose inputs changed
/// and in each row only the words its inputs can reach. Returns whether the state changed inside the image
/// width (the caller's `pixEqual` test: the passes only grow the state, so it changed iff a pass changed a
/// visible bit).
///
/// Exactness: a pass computes row `i` from (row `i`'s current words, the already processed neighbouring row,
/// the mask); once a row was processed all its words lie inside the mask, and the row operation is
/// extensive and idempotent (`F(F(r, n), n) = F(r, n)`). So when neither input of a row changed since the
/// previous pass of the same direction, the recomputation would reproduce the current words -> skipping it
/// yields the same state. Inputs: UL->LR row `i` = (row `i` after the previous LR->UL pass, the new row `i-1`);
/// LR->UL row `i` = (row `i` after this UL->LR pass, the new row `i+1`). The first iteration visits every row
/// (rows with all-zero inputs are trivially unchanged). Within a row, words with zero inputs (own word,
/// neighbour words, carry) stay zero, so only the work span and the carry run beyond it are computed.
fn seedfill_iter(d: &mut [u32], m: &[u32], g: &FillGeom, st: &mut FillRows) -> bool {
    let h = g.h;
    if h == 0 || g.wpl == 0 {
        return false;
    }
    let first = st.first;
    st.first = false;
    let mut any = false;
    // UL->LR. `above_changed`: the new row i-1 differs from its value after the previous UL->LR pass.
    let mut above_changed = false;
    for i in 0..h {
        if first || st.bwd_grew[i] || above_changed {
            let nb = if i > 0 { st.span[i - 1] } else { (0, 0) };
            let ws = work_span(st.span[i], nb, g);
            let (grew, vis, sp) = fill_row_fwd(d, m, g, i, ws, st.span[i]);
            st.span[i] = sp;
            any |= vis;
            st.fwd_grew[i] = grew;
            // the previous UL->LR output of row i equals the row's input unless the LR->UL pass grew it
            // (then the new output, a superset of that input, differs from it as well)
            above_changed = st.bwd_grew[i] || grew;
        } else {
            st.fwd_grew[i] = false;
            above_changed = false;
        }
    }
    // LR->UL. `below_changed`: the new row i+1 differs from its value after the previous LR->UL pass
    // (= the state at the start of this iteration; the passes only grow the rows).
    let mut below_changed = false;
    for i in (0..h).rev() {
        if first || st.fwd_grew[i] || below_changed {
            let nb = if i + 1 < h { st.span[i + 1] } else { (0, 0) };
            let ws = work_span(st.span[i], nb, g);
            let (grew, vis, sp) = fill_row_bwd(d, m, g, i, ws, st.span[i]);
            st.span[i] = sp;
            any |= vis;
            st.bwd_grew[i] = grew;
            below_changed = grew || st.fwd_grew[i];
        } else {
            st.bwd_grew[i] = false;
            below_changed = false;
        }
    }
    any
}

/// `pixSeedfillBinary(NULL, seed, mask, conn)`: result has the seed's size.
pub fn seedfill_binary(seed: &Bitmap, mask: &Bitmap, conn: i32) -> Bitmap {
    let (d, wpld) = seedfill_packed(seed, mask, conn);
    unpack(&d, wpld, seed.w, seed.h)
}

/// `seed |= pixSeedfillBinary(NULL, seed, mask, conn)` without a separate unpacked result image (the same
/// pixels as `or_in_place(seed, &seedfill_binary(seed, mask, conn))`).
pub fn seedfill_binary_or(seed: &mut Bitmap, mask: &Bitmap, conn: i32) {
    let (d, wpld) = seedfill_packed(seed, mask, conn);
    unpack_or_into(&d, wpld, seed);
}

/// `pixSeedfillBinary(NULL, seed, mask, conn)` with the seed = the mask's pixels on the bitmap rows `rows`
/// (packed result, mask's size, `wpl` words per row).
pub fn seedfill_from_rows(mask: &Bitmap, rows: &[usize], conn: i32) -> (Vec<u32>, usize) {
    let (m, wpl) = pack(mask);
    let mut d = vec![0u32; m.len()];
    for &r in rows {
        d[r * wpl..(r + 1) * wpl].copy_from_slice(&m[r * wpl..(r + 1) * wpl]);
    }
    seedfill_packed_iter(
        d,
        wpl,
        mask.w,
        mask.h as usize,
        &m,
        wpl,
        mask.h as usize,
        conn,
    )
}

/// The packed result of `pixSeedfillBinary` (seed's size, `wpl` words per row).
fn seedfill_packed(seed: &Bitmap, mask: &Bitmap, conn: i32) -> (Vec<u32>, usize) {
    let (d, wpld) = pack(seed);
    let (m, wplm) = pack(mask);
    seedfill_packed_iter(
        d,
        wpld,
        seed.w,
        seed.h as usize,
        &m,
        wplm,
        mask.h as usize,
        conn,
    )
}

/// The iterations of `pixSeedfillBinary` on a packed seed `d` (`seed_w` pixels / `wpld` words per row, `hd`
/// rows) and packed mask `m`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn seedfill_packed_iter(
    mut d: Vec<u32>,
    wpld: usize,
    seed_w: i32,
    hd: usize,
    m: &[u32],
    wplm: usize,
    hm: usize,
    conn: i32,
) -> (Vec<u32>, usize) {
    // pixEqual: only bits within the image width are compared
    let full = (seed_w.max(0) / 32) as usize;
    let endbits = seed_w.max(0) % 32;
    let endmask: u32 = if endbits == 0 {
        0
    } else {
        !(u32::MAX >> endbits)
    };
    let g = FillGeom {
        h: hd.min(hm),
        wpl: wpld.min(wplm),
        wpls: wpld,
        wplm,
        conn,
        full,
        endmask,
    };
    // rows outside the processed region never change: the pixEqual test of the iteration reduces to the
    // processed rows (seedfill_iter's return value)
    let span = (0..g.h)
        .map(|i| span_of(&d[i * wpld..i * wpld + g.wpl]))
        .collect();
    let mut st = FillRows {
        span,
        bwd_grew: vec![false; g.h],
        fwd_grew: vec![false; g.h],
        first: true,
    };
    for _ in 0..40 {
        if !seedfill_iter(&mut d, m, &g, &mut st) {
            break;
        }
    }
    (d, wpld)
}

// ------------------------------------------------------------------ connected components

/// Connected component: box and (optionally) a box-sized image carrying only the component's pixels.
#[derive(Clone, Debug)]
pub struct Comp {
    pub bx: LBox,
    pub pix: Option<Bitmap>,
}

/// `pixConnComp(pixs, [&pixa], conn)`: components ordered by their first pixel in raster order.
///
/// Run-based two-pass labeling: 1-runs in the rows are numbered in raster order and merged with the
/// neighboring runs of the row above (including the diagonal for 8-connectivity) via union-find.
/// The root is always the lowest-numbered run of the set; since the start of this run is the component's first
/// pixel in raster order, the component order is identical to pixel-by-pixel flood fill.
pub fn conn_comp(b: &Bitmap, conn: i32, with_pix: bool) -> Vec<Comp> {
    let (w, h) = (b.w.max(0) as usize, b.h.max(0) as usize);
    if w == 0 || h == 0 {
        return vec![];
    }
    conn_comp_runs(h, conn, with_pix, |y, f| {
        for_each_run_nz(&b.data[y * w..(y + 1) * w], f)
    })
}

/// [`conn_comp`] over an image given by its rows' 1-runs: `row_runs(y, f)` calls `f(a, b)` for each
/// half-open run [a, b) of row `y` in increasing order (`h` rows).
pub(crate) fn conn_comp_runs(
    h: usize,
    conn: i32,
    with_pix: bool,
    mut row_runs: impl FnMut(usize, &mut dyn FnMut(usize, usize)),
) -> Vec<Comp> {
    // runs: (x0, x1) half-open; row_start[y]..row_start[y+1]
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut run_y: Vec<u32> = Vec::new();
    let mut row_start = Vec::with_capacity(h + 1);
    for y in 0..h {
        row_start.push(runs.len());
        row_runs(y, &mut |a, e| {
            runs.push((a as u32, e as u32));
            run_y.push(y as u32);
        });
    }
    row_start.push(runs.len());
    let n = runs.len();
    let mut parent: Vec<u32> = (0..n as u32).collect();
    fn find(p: &mut [u32], mut i: u32) -> u32 {
        while p[i as usize] != i {
            let g = p[p[i as usize] as usize];
            p[i as usize] = g;
            i = g;
        }
        i
    }
    // 8-connectivity: diagonal adjacency -> intervals overlap as if expanded by 1 pixel
    let ext = if conn == 4 { 0 } else { 1 };
    for y in 1..h {
        let (mut i, ie) = (row_start[y - 1], row_start[y]);
        let (mut j, je) = (row_start[y], row_start[y + 1]);
        while i < ie && j < je {
            let (pa, pb) = runs[i];
            let (ca, cb) = runs[j];
            // overlap: pa < cb + ext && ca < pb + ext
            if pa < cb + ext && ca < pb + ext {
                let (ri, rj) = (find(&mut parent, i as u32), find(&mut parent, j as u32));
                if ri != rj {
                    let (lo, hi) = if ri < rj { (ri, rj) } else { (rj, ri) };
                    parent[hi as usize] = lo;
                }
            }
            // the run that ends first advances
            if pb < cb {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    // component numbers in root order (= raster order)
    let mut comp_of = vec![u32::MAX; n];
    let mut boxes: Vec<(u32, u32, u32, u32)> = Vec::new(); // minx, miny, maxx (inclusive), maxy
    for r in 0..n {
        let root = find(&mut parent, r as u32) as usize;
        let c = if root == r {
            comp_of[r] = boxes.len() as u32;
            boxes.push((u32::MAX, u32::MAX, 0, 0));
            comp_of[r]
        } else {
            comp_of[root]
        };
        comp_of[r] = c;
        let (a, e) = runs[r];
        let y = run_y[r];
        let bx = &mut boxes[c as usize];
        bx.0 = bx.0.min(a);
        bx.1 = bx.1.min(y);
        bx.2 = bx.2.max(e - 1);
        bx.3 = bx.3.max(y);
    }
    let mut out: Vec<Comp> = boxes
        .iter()
        .map(|&(x0, y0, x1, y1)| {
            let bx = LBox::new(
                x0 as i32,
                y0 as i32,
                (x1 - x0 + 1) as i32,
                (y1 - y0 + 1) as i32,
            );
            Comp {
                bx,
                pix: with_pix.then(|| Bitmap::new(bx.w, bx.h)),
            }
        })
        .collect();
    if with_pix {
        for r in 0..n {
            let c = &mut out[comp_of[r] as usize];
            let (a, e) = runs[r];
            let (bx, p) = (c.bx, c.pix.as_mut().unwrap());
            let o = ((run_y[r] as i32 - bx.y) * bx.w) as usize;
            let (a, e) = ((a as i32 - bx.x) as usize, (e as i32 - bx.x) as usize);
            p.data[o + a..o + e].fill(1);
        }
    }
    out
}

// ------------------------------------------------------------------ reduction / expansion

/// `pixReduceRankBinary2`: 1 if the number of black pixels in the 2x2 block >= level (size w/2 x h/2).
pub fn reduce_rank_binary2(s: &Bitmap, level: i32) -> Bitmap {
    let (wd, hd) = (s.w / 2, s.h / 2);
    let mut d = Bitmap::new(wd, hd);
    let (w, wd) = (s.w as usize, wd.max(0) as usize);
    if wd == 0 {
        return d;
    }
    for (y, drow) in d.data.chunks_exact_mut(wd).enumerate() {
        let r0 = &s.data[2 * y * w..2 * y * w + 2 * wd];
        let r1 = &s.data[(2 * y + 1) * w..(2 * y + 1) * w + 2 * wd];
        for ((o, a), b) in drow
            .iter_mut()
            .zip(r0.chunks_exact(2))
            .zip(r1.chunks_exact(2))
        {
            let c = a[0] as i32 + a[1] as i32 + b[0] as i32 + b[1] as i32;
            *o = (c >= level) as u8;
        }
    }
    d
}

/// `pixReduceRankBinaryCascade` (stops at the first level where level <= 0; a copy if level1 <= 0)
pub fn reduce_rank_binary_cascade(s: &Bitmap, levels: [i32; 4]) -> Bitmap {
    if levels[0] <= 0 {
        return s.clone();
    }
    let mut cur = reduce_rank_binary2(s, levels[0]);
    for &l in &levels[1..] {
        if l <= 0 {
            break;
        }
        cur = reduce_rank_binary2(&cur, l);
    }
    cur
}

/// `pixExpandReplicate` (binary): each pixel becomes an f x f block.
pub fn expand_replicate(s: &Bitmap, f: i32) -> Bitmap {
    if f == 1 {
        return s.clone();
    }
    let (w, h) = (s.w * f, s.h * f);
    let mut d = Bitmap::new(w, h);
    let (f, w) = (f as usize, w as usize);
    for sy in 0..s.h as usize {
        let src = &s.data[sy * s.w as usize..(sy + 1) * s.w as usize];
        let dr = sy * f * w;
        {
            let row = &mut d.data[dr..dr + w];
            for (ch, &p) in row.chunks_mut(f).zip(src) {
                ch.iter_mut().for_each(|o| *o = p);
            }
        }
        for k in 1..f {
            d.data.copy_within(dr..dr + w, dr + k * w);
        }
    }
    d
}

/// `pixAnd(d, d, pixExpandReplicate(s, f))` without the expanded image: `d &= s` scaled by `f` in the
/// intersection region (outside it `d` is unchanged).
pub fn and_with_expanded(d: &mut Bitmap, s: &Bitmap, f: i32) {
    if f == 1 {
        and_in_place(d, s);
        return;
    }
    let w = d.w.min(s.w * f).max(0) as usize;
    let h = d.h.min(s.h * f).max(0) as usize;
    let (f, dw, sw) = (f as usize, d.w as usize, s.w as usize);
    for y in 0..h {
        let src = &s.data[(y / f) * sw..(y / f) * sw + sw];
        let row = &mut d.data[y * dw..y * dw + w];
        for (ch, &p) in row.chunks_mut(f).zip(src) {
            if p == 0 {
                ch.fill(0);
            } else {
                ch.iter_mut().for_each(|o| *o &= p);
            }
        }
    }
}
