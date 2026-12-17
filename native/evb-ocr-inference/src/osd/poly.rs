// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/blobs.cpp, src/ccstruct/normalis.cpp
//   (c) Copyright 1989, Hewlett-Packard Company.
//   (C) Copyright 1992, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! blobs.cpp subset: `TBLOB::PolygonalCopy` (`ApproximateOutline`: `edgesteps_to_edgepts`,
//! `fix2`, `poly2`, `cutline`; `poly_allow_detailed_fx = false`), `TBLOB::Normalize`
//! (`DENORM::LocalNormBlob`: Move / Scale / Rotate), `TBLOB::bounding_box` and
//! `TBLOB::ComputeMoments` (`CollectEdges` polygon path, `SegmentLLSQ`).
//!
//! The C++ types of the EDGEPT fields are preserved: position/vector `int16` (TPOINT), `runlength` `uint8`
//! (long runs overflow), `dir` `int8`.
use crate::page::geom::{FCoord, ICoord, Llsq, TBox, int_cast_rounded_f};
use crate::page::outline::{CBlob, Outlines};

/// EDGEPT (during approximation; the ring uses `next`/`prev` indices)
#[derive(Clone, Copy, Debug, Default)]
struct EdgePt {
    x: i16,
    y: i16,
    vx: i16,
    vy: i16,
    runlength: u8,
    dir: i8,
    fixed: bool,
    next: usize,
    prev: usize,
}

/// TESSLINE: polygon vertices in ring order (`loop` is the first element).
#[derive(Clone, Debug, Default)]
pub struct TessLine {
    pub pts: Vec<(i16, i16)>,
}

/// TBLOB: outer outlines and their children (ApproximateOutlineList order).
#[derive(Clone, Debug, Default)]
pub struct TBlob {
    pub outlines: Vec<TessLine>,
}

/// DIR128 `a - b` (int8, [-64, 64])
#[inline]
fn dir_sub(a: i32, b: i32) -> i32 {
    let mut r = a - b;
    if r > 64 {
        r -= 128;
    } else if r < -64 {
        r += 128;
    }
    r as i8 as i32
}
/// DIR128 value (0..127)
#[inline]
fn dir_norm(v: i32) -> i32 {
    v.rem_euclid(128)
}

/// `edgesteps_to_edgepts`: EDGEPT ring from chain codes (start 0).
fn edgesteps_to_edgepts(start: ICoord, steps: &[u8]) -> Vec<EdgePt> {
    let length = steps.len();
    let step_dir = |i: usize| steps[i] as i32 * 32;
    let step = |i: usize| crate::page::outline::STEP_COORDS[steps[i] as usize];
    let mut out: Vec<EdgePt> = Vec::with_capacity(length.min(4096));
    let (mut px, mut py) = (start.x, start.y);
    let mut stepindex = 0usize;
    let mut prevdir = 127i32; // DIR128(-1)
    let mut prev_vec = ICoord::new(0, 0);
    let mut count: u32 = 0;
    let finish = |out: &mut Vec<EdgePt>,
                  px: &mut i32,
                  py: &mut i32,
                  prev_vec: ICoord,
                  count: u32,
                  prevdir: i32| {
        let vx = prev_vec.x.wrapping_mul(count as i32);
        let vy = prev_vec.y.wrapping_mul(count as i32);
        let mut e = EdgePt {
            x: *px as i16,
            y: *py as i16,
            vx: vx as i16,
            vy: vy as i16,
            runlength: count as u8,
            ..Default::default()
        };
        // ICOORD (int16) addition
        *px = (*px + vx) as i16 as i32;
        *py = (*py + vy) as i16 as i32;
        let pd = dir_norm(prevdir + 64);
        let mut epdir = dir_sub(0, pd) as i8;
        epdir >>= 4;
        epdir &= 7;
        e.dir = epdir;
        out.push(e);
    };
    loop {
        let mut dir = step_dir(stepindex);
        let mut vec = step(stepindex);

        let stepinc = if stepindex + 1 < length && dir_sub(step_dir(stepindex + 1), dir) == -32 {
            dir = dir_norm(dir + 128 - 16);
            vec += step(stepindex + 1);
            2
        } else {
            1
        };
        if count == 0 {
            prevdir = dir;
            prev_vec = vec;
        }
        if prevdir != dir {
            finish(&mut out, &mut px, &mut py, prev_vec, count, prevdir);
            prevdir = dir;
            prev_vec = vec;
            count = 1;
        } else {
            count += 1;
        }
        stepindex += stepinc;
        if stepindex >= length {
            break;
        }
    }
    finish(&mut out, &mut px, &mut py, prev_vec, count, prevdir);
    let n = out.len();
    for (i, e) in out.iter_mut().enumerate() {
        e.next = (i + 1) % n;
        e.prev = (i + n - 1) % n;
    }
    out
}

/// `fix2`: fixed points via a heuristic.
fn fix2(e: &mut [EdgePt], start: usize, area: i32) {
    let mut edgept = start;
    loop {
        let p = e[edgept].prev;
        let nx = e[edgept].next;
        let c1 = ((e[edgept].dir as i32 - e[p].dir as i32 + 1) & 7) < 3;
        let dir = ((e[p].dir as i32 - e[nx].dir as i32) & 7) as i8 as i32;
        if !(c1 && dir != 2 && dir != 6) {
            break;
        }
        edgept = nx;
    }
    let loopstart = edgept;
    let mut stopped = false;
    e[edgept].fixed = true;
    loop {
        let mut linestart = edgept;
        let dir1 = e[edgept].dir;
        let mut sum1: u8 = e[edgept].runlength;
        edgept = e[edgept].next;
        let dir2 = e[edgept].dir;
        let mut sum2: u8 = e[edgept].runlength;
        if ((dir1 as i32 - dir2 as i32 + 1) & 7) < 3 {
            while e[e[edgept].prev].dir == e[e[edgept].next].dir {
                edgept = e[edgept].next;
                if e[edgept].dir == dir1 {
                    sum1 = sum1.wrapping_add(e[edgept].runlength);
                } else {
                    sum2 = sum2.wrapping_add(e[edgept].runlength);
                }
            }
            if edgept == loopstart {
                stopped = true;
            }
            let lp = e[linestart].prev;
            if sum2 as i32 + sum1 as i32 > 2
                && e[lp].dir == dir2
                && (e[lp].runlength > e[linestart].runlength || sum2 > sum1)
            {
                linestart = lp;
                e[linestart].fixed = true;
            }
            let nx = e[edgept].next;
            let pv = e[edgept].prev;
            if ((e[nx].dir as i32 - e[edgept].dir as i32 + 1) & 7) >= 3
                || (e[edgept].dir == dir1 && sum1 >= sum2)
                || ((e[pv].runlength < e[edgept].runlength
                    || (e[edgept].dir == dir2 && sum2 >= sum1))
                    && e[linestart].next != edgept)
            {
                edgept = nx;
            }
        }
        e[edgept].fixed = true;
        if !(edgept != loopstart && !stopped) {
            break;
        }
    }

    edgept = start;
    loop {
        if e[edgept].runlength >= 8 {
            e[edgept].fixed = true;
            let n1 = e[edgept].next;
            e[n1].fixed = true;
        }
        edgept = e[edgept].next;
        if edgept == start {
            break;
        }
    }

    edgept = start;
    loop {
        let nx = e[edgept].next;
        let pv = e[edgept].prev;
        if e[edgept].fixed
            && e[edgept].runlength == 1
            && e[nx].fixed
            && !e[pv].fixed
            && !e[e[nx].next].fixed
            && e[pv].dir == e[nx].dir
            && e[e[pv].prev].dir == e[e[nx].next].dir
            && ((e[pv].dir as i32 - e[edgept].dir as i32 + 1) & 7) < 3
        {
            e[edgept].fixed = false;
            e[nx].fixed = false;
        }
        edgept = e[edgept].next;
        if edgept == start {
            break;
        }
    }

    stopped = false;
    let area = area.max(450);
    let gapmin = area.wrapping_mul(20 * 20) / 44000;

    edgept = start;
    let mut fixed_count = 0;
    loop {
        if e[edgept].fixed {
            fixed_count += 1;
        }
        edgept = e[edgept].next;
        if edgept == start {
            break;
        }
    }
    let next_fixed = |e: &[EdgePt], mut p: usize| {
        while !e[p].fixed {
            p = e[p].next;
        }
        p
    };
    edgept = next_fixed(e, edgept);
    let mut edgefix0 = edgept;
    edgept = next_fixed(e, e[edgept].next);
    let mut edgefix1 = edgept;
    edgept = next_fixed(e, e[edgept].next);
    let mut edgefix2 = edgept;
    edgept = next_fixed(e, e[edgept].next);
    let mut edgefix3 = edgept;
    let startfix = edgefix2;

    let len2 = |a: &EdgePt, b: &EdgePt| {
        let dx = (a.x as i32 - b.x as i32) as i16 as i32;
        let dy = (a.y as i32 - b.y as i32) as i16 as i32;
        dx * dx + dy * dy
    };
    loop {
        if fixed_count <= 3 {
            break;
        }
        let d12 = len2(&e[edgefix1], &e[edgefix2]);
        if d12 <= gapmin {
            let d01 = len2(&e[edgefix0], &e[edgefix1]);
            let d23 = len2(&e[edgefix2], &e[edgefix3]);
            if d01 > d23 {
                e[edgefix2].fixed = false;
                fixed_count -= 1;
            } else {
                e[edgefix1].fixed = false;
                fixed_count -= 1;
                edgefix1 = edgefix2;
            }
        } else {
            edgefix0 = edgefix1;
            edgefix1 = edgefix2;
        }
        edgefix2 = edgefix3;
        edgept = e[edgept].next;
        while !e[edgept].fixed {
            if edgept == startfix {
                stopped = true;
            }
            edgept = e[edgept].next;
        }
        edgefix3 = edgept;
        let edgefix = edgefix2;
        if !(edgefix != startfix && !stopped) {
            break;
        }
    }
}

/// `cutline`: fixes by splitting the line at the worst point (recursive).
fn cutline(e: &mut [EdgePt], first: usize, last: usize, area: i32) {
    let mut edge = first;
    if e[edge].next == last {
        return;
    }
    let mut vsx = (e[last].x as i32 - e[edge].x as i32) as i16 as i32;
    let mut vsy = (e[last].y as i32 - e[edge].y as i32) as i16 as i32;
    if vsx == 0 && vsy == 0 {
        let p = e[edge].prev;
        vsx = (-(e[p].vx as i32)) as i16 as i32;
        vsy = (-(e[p].vy as i32)) as i16 as i32;
    }
    let mut vlen = if vsx > 0 { vsx } else { -vsx };
    if vsy > vlen {
        vlen = vsy;
    } else if -vsy > vlen {
        vlen = -vsy;
    }
    let mut vx = e[edge].vx as i32;
    let mut vy = e[edge].vy as i32;
    let mut maxperp: i32 = 0;
    let mut squaresum: i32 = 0;
    let mut ptcount: i32 = 0;
    edge = e[edge].next;
    let mut maxpoint = edge;
    loop {
        let mut perp = vx.wrapping_mul(vsy).wrapping_sub(vy.wrapping_mul(vsx));
        if perp != 0 {
            perp = perp.wrapping_mul(perp);
        }
        squaresum = squaresum.wrapping_add(perp);
        ptcount += 1;
        if perp > maxperp {
            maxperp = perp;
            maxpoint = edge;
        }
        vx = (vx + e[edge].vx as i32) as i16 as i32;
        vy = (vy + e[edge].vy as i32) as i16 as i32;
        edge = e[edge].next;
        if edge == last {
            break;
        }
    }
    let mut perp = vsx * vsx + vsy * vsy;
    assert!(perp != 0);
    if maxperp < 256 * i16::MAX as i32 {
        maxperp <<= 8;
        maxperp /= perp;
    } else {
        maxperp /= perp;
        maxperp <<= 8;
    }
    if squaresum < 256 * i16::MAX as i32 {
        perp = (squaresum << 8) / (perp * ptcount);
    } else {
        perp = ((squaresum / perp) << 8) / ptcount;
    }
    const PAR1: i32 = 4500 / (15 * 15);
    const PAR2: i32 = 6750 / (15 * 15);
    if maxperp.wrapping_mul(PAR1) >= 10 * area
        || perp.wrapping_mul(PAR2) >= 10 * area
        || vlen >= 126
    {
        e[maxpoint].fixed = true;
        cutline(e, first, maxpoint, area);
        cutline(e, maxpoint, last, area);
    }
}

/// `poly2`: second approximation using the fixed points of the first. Returns: new ring start.
fn poly2(e: &mut [EdgePt], startpt: usize, area: i32) -> usize {
    let mut area = area.max(1200);
    let mut loopstart: Option<usize> = None;
    let mut edgept = startpt;
    loop {
        if e[edgept].fixed && !e[e[edgept].next].fixed {
            loopstart = Some(edgept);
            break;
        }
        edgept = e[edgept].next;
        if edgept == startpt {
            break;
        }
    }
    if loopstart.is_none() && !e[startpt].fixed {
        e[startpt].fixed = true;
        loopstart = Some(startpt);
    }
    if let Some(loopstart) = loopstart {
        loop {
            edgept = loopstart;
            loop {
                let linestart = edgept;
                let mut edgesum: i32 = 0;
                loop {
                    edgesum += e[edgept].runlength as i32;
                    edgept = e[edgept].next;
                    if !(!e[edgept].fixed && edgept != loopstart && edgesum < 126) {
                        break;
                    }
                }
                cutline(e, linestart, edgept, area);
                while e[e[edgept].next].fixed && edgept != loopstart {
                    edgept = e[edgept].next;
                }
                if edgept == loopstart {
                    break;
                }
            }
            let mut edgesum = 0;
            loop {
                if e[edgept].fixed {
                    edgesum += 1;
                }
                edgept = e[edgept].next;
                if edgept == loopstart {
                    break;
                }
            }
            if edgesum < 3 {
                area /= 2;
            }
            if edgesum >= 3 {
                break;
            }
        }
        loop {
            let linestart = edgept;
            loop {
                edgept = e[edgept].next;
                if e[edgept].fixed {
                    break;
                }
            }
            e[linestart].next = edgept;
            e[edgept].prev = linestart;
            e[linestart].vx = (e[edgept].x as i32 - e[linestart].x as i32) as i16;
            e[linestart].vy = (e[edgept].y as i32 - e[linestart].y as i32) as i16;
            if edgept == loopstart {
                break;
            }
        }
    } else {
        edgept = startpt;
    }
    edgept
}

/// `ApproximateOutline(false, c_outline)`
fn approximate_outline(bx: &TBox, start: ICoord, steps: &[u8]) -> TessLine {
    let mut e = edgesteps_to_edgepts(start, steps);
    // poly_wide_objects_better = true: area = height^2
    let area = bx.height() * bx.height();
    fix2(&mut e, 0, area);
    let startpt = poly2(&mut e, 0, area);
    let mut pts = Vec::new();
    let mut p = startpt;
    loop {
        pts.push((e[p].x, e[p].y));
        p = e[p].next;
        if p == startpt {
            break;
        }
    }
    TessLine { pts }
}

fn approximate_outline_list(
    ols: &Outlines,
    list: crate::page::elist::ListId,
    out: &mut Vec<TessLine>,
) {
    for o in ols.links.ids(list) {
        let c = ols.get(o);
        if c.pathlength() > 0 {
            out.push(approximate_outline(&c.bx, c.start, &c.steps));
        }
        if !ols.links.empty(c.children) {
            approximate_outline_list(ols, c.children, out);
        }
    }
}

impl TessLine {
    /// `TESSLINE::bounding_box` (ComputeBoundingBox; no hidden edge)
    pub fn bounding_box(&self) -> TBox {
        let (mut minx, mut miny, mut maxx, mut maxy) = (i32::MAX, i32::MAX, -i32::MAX, -i32::MAX);
        for &(x, y) in &self.pts {
            minx = minx.min(x as i32);
            miny = miny.min(y as i32);
            maxx = maxx.max(x as i32);
            maxy = maxy.max(y as i32);
        }
        TBox {
            l: minx as i16 as i32,
            b: miny as i16 as i32,
            r: maxx as i16 as i32,
            t: maxy as i16 as i32,
        }
    }
}

impl TBlob {
    /// `TBLOB::PolygonalCopy(false, blob)`
    pub fn polygonal_copy(ols: &Outlines, blob: &CBlob) -> TBlob {
        let mut outlines = Vec::new();
        approximate_outline_list(ols, blob.outlines, &mut outlines);
        TBlob { outlines }
    }

    /// `TBLOB::bounding_box`
    pub fn bounding_box(&self) -> TBox {
        let Some(first) = self.outlines.first() else {
            return TBox {
                l: 0,
                b: 0,
                r: 0,
                t: 0,
            };
        };
        let mut b = first.bounding_box();
        for o in &self.outlines[1..] {
            b.add(&o.bounding_box());
        }
        b
    }

    fn map(&mut self, f: impl Fn(i16, i16) -> (i16, i16)) {
        for o in &mut self.outlines {
            for p in &mut o.pts {
                *p = f(p.0, p.1);
            }
        }
    }

    /// `TBLOB::Normalize(nullptr, &rotation, nullptr, x_origin, y_origin, scale, scale, xshift,
    /// yshift, ...)` = `DENORM::LocalNormBlob`: Move, Scale (y_scale), Rotate, Move.
    pub fn normalize(
        &mut self,
        rotation: FCoord,
        x_origin: f32,
        y_origin: f32,
        scale: f32,
        final_xshift: f32,
        final_yshift: f32,
    ) {
        let tx = -int_cast_rounded_f(x_origin) as i16;
        let ty = -int_cast_rounded_f(y_origin) as i16;
        self.map(|x, y| (x.wrapping_add(tx), y.wrapping_add(ty)));
        if scale != 1.0 {
            // TESSLINE::Scale: floor(pos * factor + 0.5) (float multiply, double add)
            self.map(|x, y| {
                (
                    ((x as f32 * scale) as f64 + 0.5).floor() as i32 as i16,
                    ((y as f32 * scale) as f64 + 0.5).floor() as i32 as i16,
                )
            });
        }
        // TESSLINE::Rotate: floor(x*rx - y*ry + 0.5) (float expression, clang: fmuladd)
        let fma = crate::act::fma_contract();
        self.map(|x, y| {
            let (xf, yf) = (x as f32, y as f32);
            let nx = if fma {
                xf.mul_add(rotation.x, -(yf * rotation.y))
            } else {
                xf * rotation.x - yf * rotation.y
            };
            let ny = if fma {
                yf.mul_add(rotation.x, xf * rotation.y)
            } else {
                yf * rotation.x + xf * rotation.y
            };
            (
                (nx as f64 + 0.5).floor() as i32 as i16,
                (ny as f64 + 0.5).floor() as i32 as i16,
            )
        });
        let sx = int_cast_rounded_f(final_xshift) as i16;
        let sy = int_cast_rounded_f(final_yshift) as i16;
        self.map(|x, y| (x.wrapping_add(sx), y.wrapping_add(sy)));
    }

    /// `TBLOB::ComputeMoments`: centroid, second moments, path length (count).
    pub fn compute_moments(&self) -> (FCoord, FCoord, i32) {
        let bx = self.bounding_box();
        let mut acc = Llsq::default();
        for o in &self.outlines {
            let n = o.pts.len();
            for k in 0..n {
                let (x0, y0) = o.pts[k];
                let (x1, y1) = o.pts[(k + 1) % n];
                let next_pos = FCoord::new((x1 as i32 - bx.l) as f32, (y1 as i32 - bx.b) as f32);
                let pos = FCoord::new((x0 as i32 - bx.l) as f32, (y0 as i32 - bx.b) as f32);
                segment_llsq(next_pos, pos, &mut acc);
            }
        }
        let m = acc.mean_point();
        let center = FCoord::new(m.x + bx.l as f32, m.y + bx.b as f32);
        let mut x2nd = acc.x_variance().sqrt();
        let mut y2nd = acc.y_variance().sqrt();
        if x2nd < 1.0 {
            x2nd = 1.0;
        }
        if y2nd < 1.0 {
            y2nd = 1.0;
        }
        (center, FCoord::new(x2nd as f32, y2nd as f32), acc.count())
    }
}

/// `SegmentLLSQ`
fn segment_llsq(pt1: FCoord, pt2: FCoord, acc: &mut Llsq) {
    let step = pt2 - pt1;
    let xstart = int_cast_rounded_f(pt1.x.min(pt2.x));
    let xend = int_cast_rounded_f(pt1.x.max(pt2.x));
    let ystart = int_cast_rounded_f(pt1.y.min(pt2.y));
    let yend = int_cast_rounded_f(pt1.y.max(pt2.y));
    if xstart == xend && ystart == yend {
        return;
    }
    // float / int -> float division
    let weight = (step.length() / (xend - xstart + yend - ystart) as f32) as f64;
    for x in xstart..xend {
        let y = pt1.y as f64 + step.y as f64 * (x as f64 + 0.5 - pt1.x as f64) / step.x as f64;
        acc.add_w(x as f64 + 0.5, y, weight);
    }
    for y in ystart..yend {
        let x = pt1.x as f64 + step.x as f64 * (y as f64 + 0.5 - pt1.y as f64) / step.y as f64;
        acc.add_w(x, y as f64 + 0.5, weight);
    }
}
