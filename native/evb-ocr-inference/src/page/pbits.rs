// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Leptonica 1.87.0 (https://github.com/DanBloomberg/leptonica),
// BSD-2-Clause: src/morph.c, src/seedfill.c, src/binreduce.c, src/conncomp.c,
// src/pix3.c and related files listed in NOTICE
//   Copyright (C) 2001 Leptonica.  All rights reserved.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 2.

//! Packed 1 bpp images (Leptonica word layout: 32 pixels per `u32`, the first pixel in the most significant
//! bit, `wpl` words per row) and the binary operations of line finding. Pixel-for-pixel identical to the
//! byte-per-pixel versions in [`super::lept`] (tested against them), with 1/8 of the memory traffic.
//!
//! Invariant: the padding bits after the last pixel of each row are 0.
#![allow(dead_code)]

use super::lept::{self, Comp, LBox};
use super::outline::Bitmap;

/// Minimum rows per thread in row-parallel operations
const PAR_MIN_ROWS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PBits {
    pub w: i32,
    pub h: i32,
    pub wpl: usize,
    pub d: Vec<u32>,
}

/// Mask of the pixels [lo, hi) of a word (0 <= lo < hi <= 32).
#[inline(always)]
fn range_mask(lo: usize, hi: usize) -> u32 {
    (u32::MAX >> lo)
        & if hi >= 32 {
            u32::MAX
        } else {
            !(u32::MAX >> hi)
        }
}

/// Sets the pixels [x0, x1) of a packed row.
#[inline]
fn fill_bits(row: &mut [u32], x0: usize, x1: usize) {
    if x0 >= x1 {
        return;
    }
    let (i0, i1) = (x0 / 32, (x1 - 1) / 32);
    if i0 == i1 {
        row[i0] |= range_mask(x0 % 32, (x1 - 1) % 32 + 1);
        return;
    }
    row[i0] |= u32::MAX >> (x0 % 32);
    for v in &mut row[i0 + 1..i1] {
        *v = u32::MAX;
    }
    row[i1] |= range_mask(0, (x1 - 1) % 32 + 1);
}

/// Clears the pixels [x0, x1) of a packed row.
#[inline]
fn clear_bits(row: &mut [u32], x0: usize, x1: usize) {
    if x0 >= x1 {
        return;
    }
    let (i0, i1) = (x0 / 32, (x1 - 1) / 32);
    if i0 == i1 {
        row[i0] &= !range_mask(x0 % 32, (x1 - 1) % 32 + 1);
        return;
    }
    row[i0] &= !(u32::MAX >> (x0 % 32));
    for v in &mut row[i0 + 1..i1] {
        *v = 0;
    }
    row[i1] &= !range_mask(0, (x1 - 1) % 32 + 1);
}

/// Number of set pixels in [x0, x1) of a packed row.
#[inline]
fn count_bits(row: &[u32], x0: usize, x1: usize) -> u32 {
    if x0 >= x1 {
        return 0;
    }
    let (i0, i1) = (x0 / 32, (x1 - 1) / 32);
    if i0 == i1 {
        return (row[i0] & range_mask(x0 % 32, (x1 - 1) % 32 + 1)).count_ones();
    }
    let mut n = (row[i0] & (u32::MAX >> (x0 % 32))).count_ones();
    n += row[i0 + 1..i1].iter().map(|v| v.count_ones()).sum::<u32>();
    n + (row[i1] & range_mask(0, (x1 - 1) % 32 + 1)).count_ones()
}

/// The 1-runs [a, b) of a packed row (`w` pixels) in increasing order.
#[inline]
fn for_each_run(row: &[u32], w: usize, mut f: impl FnMut(usize, usize)) {
    let wpl = row.len();
    let mut x = 0usize;
    while x < w {
        // next set bit at or after x
        let mut i = x / 32;
        let mut v = row[i] & (u32::MAX >> (x % 32));
        while v == 0 {
            i += 1;
            if i >= wpl {
                return;
            }
            v = row[i];
        }
        let a = i * 32 + v.leading_zeros() as usize;
        // next clear bit at or after a (the padding bits are clear)
        let mut j = a / 32;
        let mut z = !row[j] & (u32::MAX >> (a % 32));
        while z == 0 {
            j += 1;
            if j >= wpl {
                break;
            }
            z = !row[j];
        }
        let b = if j >= wpl {
            w
        } else {
            (j * 32 + z.leading_zeros() as usize).min(w)
        };
        f(a, b);
        x = b;
    }
}

impl PBits {
    pub fn new(w: i32, h: i32) -> PBits {
        let wpl = ((w.max(0) + 31) / 32) as usize;
        PBits {
            w,
            h,
            wpl,
            d: vec![0; wpl * h.max(0) as usize],
        }
    }

    /// An all-black image.
    pub fn ones(w: i32, h: i32) -> PBits {
        let mut p = PBits::new(w, h);
        p.d.fill(u32::MAX);
        p.clear_padding();
        p
    }

    /// Packs a byte image (non-zero = black).
    pub fn from_bitmap(b: &Bitmap) -> PBits {
        let (d, wpl) = lept::pack(b);
        PBits {
            w: b.w,
            h: b.h,
            wpl,
            d,
        }
    }

    pub fn to_bitmap(&self) -> Bitmap {
        lept::unpack(&self.d, self.wpl, self.w, self.h)
    }

    /// Overwrites the same-sized byte image `b` with 0/1 pixels (row-parallel).
    pub fn write_to(&self, b: &mut Bitmap) {
        assert!(b.w == self.w && b.h == self.h);
        let w = self.w.max(0) as usize;
        if w == 0 {
            return;
        }
        super::par::rows_mut(&mut b.data, w, PAR_MIN_ROWS, |y0, blk| {
            for (k, out) in blk.chunks_exact_mut(w).enumerate() {
                let words = self.row(y0 + k);
                for (ch, &word) in out.chunks_mut(32).zip(words) {
                    if ch.len() == 32 {
                        for j in 0..4 {
                            let g = ((word >> (24 - 8 * j)) & 0xff) as usize;
                            ch[8 * j..8 * j + 8].copy_from_slice(&lept::EXPAND[g].to_le_bytes());
                        }
                    } else {
                        for (k, o) in ch.iter_mut().enumerate() {
                            *o = ((word >> (31 - k)) & 1) as u8;
                        }
                    }
                }
            }
        });
    }

    #[inline]
    pub fn row(&self, y: usize) -> &[u32] {
        &self.d[y * self.wpl..(y + 1) * self.wpl]
    }
    #[inline]
    pub fn row_mut(&mut self, y: usize) -> &mut [u32] {
        &mut self.d[y * self.wpl..(y + 1) * self.wpl]
    }

    #[inline]
    pub fn get(&self, x: i32, y: i32) -> bool {
        (self.d[y as usize * self.wpl + x as usize / 32] >> (31 - x as usize % 32)) & 1 != 0
    }
    #[inline]
    pub fn clear(&mut self, x: i32, y: i32) {
        self.d[y as usize * self.wpl + x as usize / 32] &= !(1 << (31 - x as usize % 32));
    }
    #[inline]
    pub fn set(&mut self, x: i32, y: i32) {
        self.d[y as usize * self.wpl + x as usize / 32] |= 1 << (31 - x as usize % 32);
    }

    /// `pixSetInRect` ([`lept::set_in_rect`]: clipped to the image)
    pub fn set_in_rect(&mut self, bx: &LBox) {
        let Some(c) = bx.clip_to(self.w, self.h) else {
            return;
        };
        for y in c.y..c.y + c.h {
            fill_bits(self.row_mut(y as usize), c.x as usize, (c.x + c.w) as usize);
        }
    }

    /// ORs the byte image `s` in with its origin at (`dx`, `dy`), clipped to this image ([`lept::or_at`]).
    pub fn or_bitmap_at(&mut self, dx: i32, dy: i32, s: &Bitmap) {
        for y in 0..s.h {
            let ty = dy + y;
            if ty < 0 || ty >= self.h {
                continue;
            }
            for x in 0..s.w {
                let tx = dx + x;
                if tx >= 0 && tx < self.w && s.data[(y * s.w + x) as usize] != 0 {
                    self.set(tx, ty);
                }
            }
        }
    }

    /// The region `bx` (inside the image) as a byte image.
    pub fn crop_bitmap(&self, bx: &LBox) -> Bitmap {
        let mut b = Bitmap::new(bx.w, bx.h);
        for y in 0..bx.h {
            let row = self.row((bx.y + y) as usize);
            let out = &mut b.data[(y * bx.w) as usize..((y + 1) * bx.w) as usize];
            for (k, o) in out.iter_mut().enumerate() {
                let x = bx.x as usize + k;
                *o = ((row[x / 32] >> (31 - x % 32)) & 1) as u8;
            }
        }
        b
    }

    /// [`lept::clip_box_to_foreground`] on the packed image.
    pub fn clip_box_to_foreground(&self, bx: Option<LBox>) -> Option<LBox> {
        lept::clip_box_to_foreground_with(self.w, self.h, bx, |x0, y0, x1, y1| {
            self.scan_bounds(x0, y0, x1, y1)
        })
    }

    /// `pixZero`
    pub fn is_zero(&self) -> bool {
        self.d.iter().all(|&v| v == 0)
    }

    /// `pixCountPixels`
    pub fn count(&self) -> i32 {
        self.d.iter().map(|v| v.count_ones()).sum::<u32>() as i32
    }

    fn same_size(&self, o: &PBits) {
        assert!(self.w == o.w && self.h == o.h, "pbits: size mismatch");
    }

    /// `pixAnd(a, a, b)`
    pub fn and_in_place(&mut self, o: &PBits) {
        self.same_size(o);
        self.d.iter_mut().zip(&o.d).for_each(|(a, &b)| *a &= b);
    }
    /// `pixOr(a, a, b)`
    pub fn or_in_place(&mut self, o: &PBits) {
        self.same_size(o);
        self.d.iter_mut().zip(&o.d).for_each(|(a, &b)| *a |= b);
    }
    /// `pixSubtract(a, a, b)`
    pub fn subtract_in_place(&mut self, o: &PBits) {
        self.same_size(o);
        self.d.iter_mut().zip(&o.d).for_each(|(a, &b)| *a &= !b);
    }
    pub fn and(&self, o: &PBits) -> PBits {
        let mut r = self.clone();
        r.and_in_place(o);
        r
    }
    pub fn subtract(&self, o: &PBits) -> PBits {
        let mut r = self.clone();
        r.subtract_in_place(o);
        r
    }

    /// `pixClearInRect`
    pub fn clear_in_rect(&mut self, bx: &LBox) {
        let Some(c) = bx.clip_to(self.w, self.h) else {
            return;
        };
        for y in c.y..c.y + c.h {
            clear_bits(self.row_mut(y as usize), c.x as usize, (c.x + c.w) as usize);
        }
    }

    /// Black pixels inside the box (`pixClipRectangle` + `pixCountPixels`; 0 if no intersection)
    pub fn count_in_rect(&self, bx: &LBox) -> i32 {
        let Some(c) = bx.clip_to(self.w, self.h) else {
            return 0;
        };
        (c.y..c.y + c.h)
            .map(|y| count_bits(self.row(y as usize), c.x as usize, (c.x + c.w) as usize))
            .sum::<u32>() as i32
    }

    /// First set pixel of row `y` in [x0, x1).
    fn first_set(&self, y: usize, x0: usize, x1: usize) -> Option<usize> {
        if x0 >= x1 {
            return None;
        }
        let row = self.row(y);
        let (i0, i1) = (x0 / 32, (x1 - 1) / 32);
        for i in i0..=i1 {
            let lo = if i == i0 { x0 % 32 } else { 0 };
            let hi = if i == i1 { (x1 - 1) % 32 + 1 } else { 32 };
            let v = row[i] & range_mask(lo, hi);
            if v != 0 {
                return Some(i * 32 + v.leading_zeros() as usize);
            }
        }
        None
    }

    /// Last set pixel of row `y` in [x0, x1).
    fn last_set(&self, y: usize, x0: usize, x1: usize) -> Option<usize> {
        if x0 >= x1 {
            return None;
        }
        let row = self.row(y);
        let (i0, i1) = (x0 / 32, (x1 - 1) / 32);
        for i in (i0..=i1).rev() {
            let lo = if i == i0 { x0 % 32 } else { 0 };
            let hi = if i == i1 { (x1 - 1) % 32 + 1 } else { 32 };
            let v = row[i] & range_mask(lo, hi);
            if v != 0 {
                return Some(i * 32 + 31 - v.trailing_zeros() as usize);
            }
        }
        None
    }

    /// Foreground bounding box in the closed region [x0, x1] x [y0, y1] ([`lept::scan_bounds`]): the first and
    /// last non-empty rows, then the extreme pixels of the OR of the rows in between.
    pub fn scan_bounds(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> Option<LBox> {
        if x1 < x0 || y1 < y0 {
            return None;
        }
        let (xa, xb) = (x0 as usize, x1 as usize + 1);
        let (i0, i1) = (xa / 32, (xb - 1) / 32);
        let (m0, m1) = (u32::MAX >> (xa % 32), range_mask(0, (xb - 1) % 32 + 1));
        let masked = |y: usize, acc: &mut [u32]| {
            let row = &self.row(y)[i0..=i1];
            for (a, &v) in acc.iter_mut().zip(row) {
                *a |= v;
            }
        };
        let nonempty = |y: i32| -> bool {
            let row = &self.row(y as usize)[i0..=i1];
            if i0 == i1 {
                return row[0] & m0 & m1 != 0;
            }
            row[0] & m0 != 0
                || row[row.len() - 1] & m1 != 0
                || row[1..row.len() - 1].iter().any(|&v| v != 0)
        };
        let miny = (y0..=y1).find(|&y| nonempty(y))?;
        let maxy = (miny..=y1).rev().find(|&y| nonempty(y)).unwrap_or(miny);
        let mut acc = vec![0u32; i1 - i0 + 1];
        for y in miny..=maxy {
            masked(y as usize, &mut acc);
        }
        acc[0] &= m0;
        let n = acc.len();
        acc[n - 1] &= m1;
        let first = acc.iter().position(|&v| v != 0)?;
        let last = acc.iter().rposition(|&v| v != 0)?;
        let minx = (i0 + first) * 32 + acc[first].leading_zeros() as usize;
        let maxx = (i0 + last) * 32 + 31 - acc[last].trailing_zeros() as usize;
        Some(LBox::new(
            minx as i32,
            miny,
            (maxx - minx + 1) as i32,
            maxy - miny + 1,
        ))
    }

    /// The 1-runs of row `y` restricted to [x0, x1), relative to x0.
    fn runs_in(&self, y: usize, x0: usize, x1: usize, f: &mut dyn FnMut(usize, usize)) {
        let w = self.w as usize;
        for_each_run(self.row(y), w, |a, b| {
            let (a, b) = (a.max(x0), b.min(x1));
            if a < b {
                f(a - x0, b - x0);
            }
        });
    }

    /// `pixConnComp(pix, [&pixa], conn)` ([`lept::conn_comp`])
    pub fn conn_comp(&self, conn: i32, with_pix: bool) -> Vec<Comp> {
        let (w, h) = (self.w.max(0) as usize, self.h.max(0) as usize);
        if w == 0 || h == 0 {
            return vec![];
        }
        lept::conn_comp_runs(h, conn, with_pix, |y, f| self.runs_in(y, 0, w, f))
    }

    /// `pixConnComp(pixClipRectangle(pix, box), conn)` component count (0 if no intersection)
    pub fn conn_comp_count_in_rect(&self, bx: &LBox, conn: i32) -> usize {
        let Some(c) = bx.clip_to(self.w, self.h) else {
            return 0;
        };
        let (x0, x1) = (c.x as usize, (c.x + c.w) as usize);
        lept::conn_comp_runs(c.h as usize, conn, false, |y, f| {
            self.runs_in(c.y as usize + y, x0, x1, f)
        })
        .len()
    }

    /// An image of this size whose rows are produced by `f(first_row, rows)` (row-parallel).
    fn map_rows(&self, f: impl Fn(usize, &mut [u32]) + Sync) -> PBits {
        let mut out = PBits::new(self.w, self.h);
        if out.wpl > 0 {
            super::par::rows_mut(&mut out.d, self.wpl, PAR_MIN_ROWS, f);
        }
        out
    }

    /// Horizontal dilation, sel width `hs`, origin `hs/2` (see `lept::dilate_h`): each run [a, b) fills
    /// [a - hs/2, b + hs-1-hs/2) clipped to the image.
    pub fn dilate_h(&self, hs: i32) -> PBits {
        if hs <= 1 {
            return self.clone();
        }
        let cx = hs as usize / 2;
        let (lo, hi) = (hs as usize - 1 - cx, cx);
        let w = self.w as usize;
        self.map_rows(|y0, blk| {
            for (k, out) in blk.chunks_exact_mut(self.wpl).enumerate() {
                for_each_run(self.row(y0 + k), w, |a, b| {
                    fill_bits(out, a.saturating_sub(hi), (b + lo).min(w))
                });
            }
        })
    }

    /// Horizontal erosion (see `lept::erode_h`): each run [a, b) of length >= hs fills [a + hs/2, b - (hs-1-hs/2)).
    pub fn erode_h(&self, hs: i32) -> PBits {
        if hs <= 1 {
            return self.clone();
        }
        let cx = hs as usize / 2;
        let (lo, hi) = (cx, hs as usize - 1 - cx);
        let w = self.w as usize;
        self.map_rows(|y0, blk| {
            for (k, out) in blk.chunks_exact_mut(self.wpl).enumerate() {
                for_each_run(self.row(y0 + k), w, |a, b| {
                    if b - a >= hs as usize {
                        fill_bits(out, a + lo, b - hi);
                    }
                });
            }
        })
    }

    /// Vertical window [y - lo, y + hi] with zero rows outside the image: OR (dilation, = the clipped
    /// window) or AND (erosion, = 0 when the window leaves the image). Window doubling: P_2k[t] =
    /// P_k[t] op P_k[t + k]; the window of length L is P_k[t] op P_k[t + L - k] (k = the largest power of
    /// two <= L; the overlap is harmless as the operations are idempotent).
    fn vwindow(&self, lo: usize, hi: usize, and: bool) -> PBits {
        let (h, wpl) = (self.h.max(0) as usize, self.wpl);
        let len = lo + hi + 1;
        if h == 0 || wpl == 0 {
            return self.clone();
        }
        // P over rows t in [-lo, h) stored at index t + lo; rows past the end are zero
        let n = h + lo;
        let mut p = vec![0u32; n * wpl];
        p[lo * wpl..].copy_from_slice(&self.d);
        let op = |a: u32, b: u32| if and { a & b } else { a | b };
        let mut k = 1;
        let mut q = vec![0u32; n * wpl];
        while 2 * k <= len {
            let src = &p;
            super::par::rows_mut(&mut q, wpl, PAR_MIN_ROWS, |t0, blk| {
                for (r, out) in blk.chunks_exact_mut(wpl).enumerate() {
                    let t = t0 + r;
                    let a = &src[t * wpl..(t + 1) * wpl];
                    if t + k < n {
                        let b = &src[(t + k) * wpl..(t + k + 1) * wpl];
                        for ((o, &x), &y) in out.iter_mut().zip(a).zip(b) {
                            *o = op(x, y);
                        }
                    } else if and {
                        out.fill(0);
                    } else {
                        out.copy_from_slice(a);
                    }
                }
            });
            std::mem::swap(&mut p, &mut q);
            k *= 2;
        }
        let src = &p;
        let off = len - k;
        self.map_rows(|y0, blk| {
            for (r, out) in blk.chunks_exact_mut(wpl).enumerate() {
                // window start t = y - lo -> index y
                let y = y0 + r;
                let a = &src[y * wpl..(y + 1) * wpl];
                if y + off < n {
                    let b = &src[(y + off) * wpl..(y + off + 1) * wpl];
                    for ((o, &x), &v) in out.iter_mut().zip(a).zip(b) {
                        *o = op(x, v);
                    }
                } else if !and {
                    out.copy_from_slice(a);
                }
            }
        })
    }

    /// Vertical dilation, sel height `vs`, origin `vs/2`: window [y-(vs-1-vs/2), y+vs/2].
    pub fn dilate_v(&self, vs: i32) -> PBits {
        if vs <= 1 {
            return self.clone();
        }
        let cy = vs as usize / 2;
        self.vwindow(vs as usize - 1 - cy, cy, false)
    }

    /// Vertical erosion: window [y-vs/2, y+vs-1-vs/2], 0 if it leaves the image.
    pub fn erode_v(&self, vs: i32) -> PBits {
        if vs <= 1 {
            return self.clone();
        }
        let cy = vs as usize / 2;
        self.vwindow(cy, vs as usize - 1 - cy, true)
    }

    /// `pixDilateBrick`
    pub fn dilate_brick(&self, hsize: i32, vsize: i32) -> PBits {
        self.dilate_h(hsize).dilate_v(vsize)
    }
    /// `pixErodeBrick`
    pub fn erode_brick(&self, hsize: i32, vsize: i32) -> PBits {
        self.erode_h(hsize).erode_v(vsize)
    }
    /// `pixOpenBrick`
    pub fn open_brick(&self, hsize: i32, vsize: i32) -> PBits {
        self.erode_brick(hsize, vsize).dilate_brick(hsize, vsize)
    }
    /// `pixCloseBrick`
    pub fn close_brick(&self, hsize: i32, vsize: i32) -> PBits {
        self.dilate_brick(hsize, vsize).erode_brick(hsize, vsize)
    }

    /// Clears the padding bits after pixel `w` in every row.
    fn clear_padding(&mut self) {
        let r = self.w.max(0) as usize % 32;
        if r != 0 && self.wpl > 0 {
            let m = !(u32::MAX >> r);
            for row in self.d.chunks_exact_mut(self.wpl) {
                row[self.wpl - 1] &= m;
            }
        }
    }

    /// `op(d, s)` in the intersection region (pixRasterop clipping; outside it `d` is unchanged).
    fn rop_clipped(&mut self, o: &PBits, op: impl Fn(u32, u32) -> u32) {
        let w = self.w.min(o.w).max(0) as usize;
        let h = self.h.min(o.h).max(0) as usize;
        if w == 0 {
            return;
        }
        let (full, rem) = (w / 32, w % 32);
        for y in 0..h {
            let (dr, sr) = (y * self.wpl, y * o.wpl);
            for j in 0..full {
                self.d[dr + j] = op(self.d[dr + j], o.d[sr + j]);
            }
            if rem != 0 {
                let m = !(u32::MAX >> rem);
                let (dv, sv) = (self.d[dr + full], o.d[sr + full]);
                self.d[dr + full] = (op(dv, sv) & m) | (dv & !m);
            }
        }
    }

    /// `pixAnd(d, d, s)` with images of any size
    pub fn and_clipped(&mut self, o: &PBits) {
        self.rop_clipped(o, |d, s| d & s);
    }
    /// `pixOr(d, d, s)` with images of any size
    pub fn or_clipped(&mut self, o: &PBits) {
        self.rop_clipped(o, |d, s| d | s);
    }

    /// `pixReduceRankBinary2(pix, level)`: a pixel of the half-size image is black if at least `level` of
    /// its 2x2 block are.
    pub fn reduce_rank2(&self, level: i32) -> PBits {
        const M: u32 = 0x5555_5555;
        // the even bits (pair results) of a word -> 16 bits, first pair in the most significant
        #[inline(always)]
        fn compress(mut x: u32) -> u32 {
            x &= M;
            x = (x | (x >> 1)) & 0x3333_3333;
            x = (x | (x >> 2)) & 0x0f0f_0f0f;
            x = (x | (x >> 4)) & 0x00ff_00ff;
            (x | (x >> 8)) & 0x0000_ffff
        }
        let (wd, hd) = (self.w / 2, self.h / 2);
        let mut out = PBits::new(wd, hd);
        if out.wpl == 0 || hd <= 0 {
            return out;
        }
        let rank = |a: u32, b: u32| -> u32 {
            let (e0, e1, e2, e3) = ((a >> 1) & M, a & M, (b >> 1) & M, b & M);
            match level {
                1 => e0 | e1 | e2 | e3,
                2 => (e0 & e1) | (e0 & e2) | (e0 & e3) | (e1 & e2) | (e1 & e3) | (e2 & e3),
                3 => (e0 & e1 & e2) | (e0 & e1 & e3) | (e0 & e2 & e3) | (e1 & e2 & e3),
                4 => e0 & e1 & e2 & e3,
                l if l <= 0 => M,
                _ => 0,
            }
        };
        let wpls = self.wpl;
        super::par::rows_mut(&mut out.d, out.wpl, PAR_MIN_ROWS, |y0, blk| {
            for (k, orow) in blk.chunks_exact_mut(out.wpl).enumerate() {
                let y = y0 + k;
                let (ra, rb) = (self.row(2 * y), self.row(2 * y + 1));
                for (j, o) in orow.iter_mut().enumerate() {
                    let hi = compress(rank(ra[2 * j], rb[2 * j]));
                    let lo = if 2 * j + 1 < wpls {
                        compress(rank(ra[2 * j + 1], rb[2 * j + 1]))
                    } else {
                        0
                    };
                    *o = (hi << 16) | lo;
                }
            }
        });
        out.clear_padding();
        out
    }

    /// `pixReduceRankBinaryCascade` (stops at the first level <= 0; a copy if level1 <= 0)
    pub fn reduce_cascade(&self, levels: [i32; 4]) -> PBits {
        if levels[0] <= 0 {
            return self.clone();
        }
        let mut cur = self.reduce_rank2(levels[0]);
        for &l in &levels[1..] {
            if l <= 0 {
                break;
            }
            cur = cur.reduce_rank2(l);
        }
        cur
    }

    /// `pixExpandReplicate` by 2: every pixel becomes a 2x2 block.
    fn expand2(&self) -> PBits {
        // 16 bits -> 32 bits, every bit doubled (first pixel in the most significant bits)
        #[inline(always)]
        fn spread(x: u32) -> u32 {
            let mut x = x & 0xffff;
            x = (x | (x << 8)) & 0x00ff_00ff;
            x = (x | (x << 4)) & 0x0f0f_0f0f;
            x = (x | (x << 2)) & 0x3333_3333;
            x = (x | (x << 1)) & 0x5555_5555;
            x | (x << 1)
        }
        let mut out = PBits::new(self.w * 2, self.h * 2);
        if out.wpl == 0 {
            return out;
        }
        let owpl = out.wpl;
        super::par::rows_mut(&mut out.d, owpl, PAR_MIN_ROWS, |y0, blk| {
            for (k, orow) in blk.chunks_exact_mut(owpl).enumerate() {
                let src = self.row((y0 + k) / 2);
                for (j, o) in orow.iter_mut().enumerate() {
                    let v = src[j / 2];
                    *o = if j % 2 == 0 {
                        spread(v >> 16)
                    } else {
                        spread(v)
                    };
                }
            }
        });
        out
    }

    /// `pixExpandReplicate(pix, f)`: every pixel becomes an f x f block.
    pub fn expand_replicate(&self, f: i32) -> PBits {
        match f {
            1 => self.clone(),
            2 => self.expand2(),
            4 => self.expand2().expand2(),
            8 => self.expand2().expand2().expand2(),
            16 => self.expand2().expand2().expand2().expand2(),
            _ => PBits::from_bitmap(&lept::expand_replicate(&self.to_bitmap(), f)),
        }
    }

    /// `pixCloseSafeBrick`: a zero border of a multiple of 32 pixels, close, remove the border.
    pub fn close_safe_brick(&self, hsize: i32, vsize: i32) -> PBits {
        if hsize == 1 && vsize == 1 {
            return self.clone();
        }
        let maxtrans = (hsize / 2).max(vsize / 2);
        let bord = 32 * ((maxtrans + 31) / 32);
        let (bw, bh) = (self.w + 2 * bord, self.h + 2 * bord);
        let mut b = PBits::new(bw, bh);
        let off = (bord / 32) as usize;
        for y in 0..self.h.max(0) as usize {
            let dst = (y + bord as usize) * b.wpl + off;
            b.d[dst..dst + self.wpl].copy_from_slice(self.row(y));
        }
        let c = b.close_brick(hsize, vsize);
        let mut d = PBits::new(self.w, self.h);
        for y in 0..self.h.max(0) as usize {
            let src = (y + bord as usize) * c.wpl + off;
            let wpl = d.wpl;
            d.row_mut(y).copy_from_slice(&c.d[src..src + wpl]);
        }
        d.clear_padding();
        d
    }

    /// `pixSeedfillBinary(NULL, seed, mask, conn)` (result has the seed's size)
    pub fn seedfill(seed: &PBits, mask: &PBits, conn: i32) -> PBits {
        let (d, wpl) = lept::seedfill_packed_iter(
            seed.d.clone(),
            seed.wpl,
            seed.w,
            seed.h.max(0) as usize,
            &mask.d,
            mask.wpl,
            mask.h.max(0) as usize,
            conn,
        );
        PBits {
            w: seed.w,
            h: seed.h,
            wpl,
            d,
        }
    }
}

/// Rectangle pixel counts on a packed image: a summed-area table over 32-pixel word columns (exact for the
/// fully covered words) plus per-row popcounts of the at most two partially covered words. Much smaller
/// and cheaper to build than a per-pixel table; a query costs O(rows) only for the partial words.
pub struct WordCounts {
    bits: PBits,
    /// (h + 1) x (wpl + 1): pixels in rows < y and words < j
    sat: Vec<u32>,
}

impl WordCounts {
    pub fn new(b: &Bitmap) -> WordCounts {
        Self::from_bits(PBits::from_bitmap(b))
    }

    /// The packed image
    pub fn bits(&self) -> &PBits {
        &self.bits
    }

    pub fn from_bits(bits: PBits) -> WordCounts {
        let (h, wpl) = (bits.h.max(0) as usize, bits.wpl);
        let s = wpl + 1;
        let mut sat = Vec::with_capacity(s * (h + 1));
        sat.extend(std::iter::repeat_n(0u32, s));
        for y in 0..h {
            let above = y * s;
            sat.push(0);
            let mut run = 0u32;
            for (j, v) in bits.row(y).iter().enumerate() {
                run += v.count_ones();
                let a = sat[above + 1 + j];
                sat.push(a + run);
            }
        }
        WordCounts { bits, sat }
    }

    /// Pixels in [x0, x1) x [y0, y1) (inside the image).
    fn count(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> u32 {
        if x0 >= x1 || y0 >= y1 {
            return 0;
        }
        let s = self.bits.wpl + 1;
        let full = |j0: usize, j1: usize| -> u32 {
            if j0 >= j1 {
                return 0;
            }
            self.sat[y1 * s + j1] + self.sat[y0 * s + j0]
                - self.sat[y0 * s + j1]
                - self.sat[y1 * s + j0]
        };
        let partial = |j: usize, m: u32| -> u32 {
            (y0..y1)
                .map(|y| (self.bits.d[y * self.bits.wpl + j] & m).count_ones())
                .sum()
        };
        let (jl, jr) = (x0 / 32, (x1 - 1) / 32);
        if jl == jr {
            return partial(jl, range_mask(x0 % 32, (x1 - 1) % 32 + 1));
        }
        let mut n = 0;
        let mut j0 = jl;
        if !x0.is_multiple_of(32) {
            n += partial(jl, u32::MAX >> (x0 % 32));
            j0 += 1;
        }
        let mut j1 = jr + 1;
        if !x1.is_multiple_of(32) {
            n += partial(jr, range_mask(0, x1 % 32));
            j1 -= 1;
        }
        n + full(j0, j1)
    }
}

impl super::colpartgrid::PixCount for PBits {
    fn pw(&self) -> i32 {
        self.w
    }
    fn ph(&self) -> i32 {
        self.h
    }
    fn count_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> usize {
        (y0..y1)
            .map(|y| count_bits(self.row(y as usize), x0 as usize, x1 as usize) as usize)
            .sum()
    }
    fn any_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
        (y0..y1).any(|y| {
            self.first_set(y as usize, x0 as usize, x1 as usize)
                .is_some()
        })
    }
}

impl super::colpartgrid::PixCount for WordCounts {
    fn pw(&self) -> i32 {
        self.bits.w
    }
    fn ph(&self) -> i32 {
        self.bits.h
    }
    fn count_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> usize {
        self.count(x0 as usize, y0 as usize, x1 as usize, y1 as usize) as usize
    }
}
