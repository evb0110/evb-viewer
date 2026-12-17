// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/scanedg.cpp, src/textord/edgloop.cpp,
// src/ccstruct/coutln.cpp, src/ccstruct/stepblob.cpp, src/textord/edgblob.cpp
//   (C) Copyright 1991, Hewlett-Packard Ltd.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Edge extraction and blob construction: bit-exact port of scanedg.cpp (`block_edges`, `line_edges`,
//! `h_edge`, `v_edge`, `join_edges`), edgloop.cpp (`complete_edge`, `check_path_legal`,
//! `loop_bounding_box`), coutln.cpp (C_OUTLINE: area, perimeter, transition count, containment
//! `operator<`, winding count, inversion), stepblob.cpp (C_BLOB: `ConstructBlobsFromOutlines`,
//! `position_outline`, `EstimateBaselinePosition`, `render`) and edgblob.cpp (`OL_BUCKETS`,
//! `count_children`, `capture_children`, `empty_buckets`).
//!
//! The step codes are identical to C_OUTLINE::step_coords: 0 = (-1,0), 1 = (0,-1), 2 = (1,0), 3 = (0,1).
#![allow(dead_code)]
#![allow(unused_assignments)]

use super::elist::{EIt, Links, ListId, NIL};
use super::geom::{ICoord, TBox};

pub const STEP_COORDS: [ICoord; 4] = [
    ICoord::new(-1, 0),
    ICoord::new(0, -1),
    ICoord::new(1, 0),
    ICoord::new(0, 1),
];
/// C_OUTLINE::kMaxOutlineLength
pub const K_MAX_OUTLINE_LENGTH: i32 = 16000;
const MINEDGELENGTH: i32 = 8;
const BUCKETSIZE: i32 = 16;
const EDGES_CHILDREN_PER_GRANDCHILD: i32 = 10;
const EDGES_MIN_NONHOLE: i32 = 12;
const EDGES_PATHAREA_RATIO: i32 = 40;

/// Global parameters of edgblob.cpp that the language configuration can change (CJK models change them).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeParams {
    /// `edges_use_new_outline_complexity`
    pub use_new_outline_complexity: bool,
    /// `edges_children_fix`
    pub children_fix: bool,
    /// `edges_max_children_per_outline`
    pub max_children_per_outline: i32,
    /// `edges_max_children_layers`
    pub max_children_layers: i32,
    /// `edges_children_count_limit`
    pub children_count_limit: i32,
}
impl Default for EdgeParams {
    fn default() -> Self {
        EdgeParams {
            use_new_outline_complexity: false,
            children_fix: false,
            max_children_per_outline: 10,
            max_children_layers: 5,
            children_count_limit: 45,
        }
    }
}
const EDGES_CHILDAREA: f64 = 0.5;
const EDGES_BOXAREA: f64 = 0.875;
const WHITE_PIX: u8 = 1;
const BLACK_PIX: u8 = 0;
const INTERSECTING: i32 = i16::MAX as i32;

/// C_OUTLINE
#[derive(Clone, Debug)]
pub struct COutline {
    pub bx: TBox,
    pub start: ICoord,
    /// chain codes (0..3)
    pub steps: Vec<u8>,
    /// child outlines (list within the same store)
    pub children: ListId,
    /// COUT_INVERSE
    pub inverse: bool,
}

impl COutline {
    #[inline]
    pub fn pathlength(&self) -> i32 {
        self.steps.len() as i32
    }
    #[inline]
    pub fn step(&self, i: usize) -> ICoord {
        STEP_COORDS[self.steps[i] as usize]
    }
    /// DIR128 value (code*32)
    #[inline]
    fn step_dir(&self, i: usize) -> i32 {
        self.steps[i] as i32 * 32
    }

    /// `C_OUTLINE::outer_area`
    pub fn outer_area(&self) -> i32 {
        if self.steps.is_empty() {
            return self.bx.area();
        }
        let mut pos = self.start;
        let mut total = 0i32;
        for &s in &self.steps {
            let st = STEP_COORDS[s as usize];
            if st.x < 0 {
                total += pos.y;
            } else if st.x > 0 {
                total -= pos.y;
            }
            pos += st;
        }
        total
    }

    /// `C_OUTLINE::count_transitions`
    pub fn count_transitions(&self, threshold: i32) -> i32 {
        let mut pos = self.start;
        let (mut max_x, mut min_x, mut max_y, mut min_y) = (pos.x, pos.x, pos.y, pos.y);
        let (mut lf_max_x, mut lf_min_x, mut lf_max_y, mut lf_min_y) = (true, true, true, true);
        let (mut first_was_max_x, mut first_was_max_y) = (false, false);
        let (mut initial_x, mut initial_y) = (pos.x, pos.y);
        let mut total = 0;
        for &s in &self.steps {
            let st = STEP_COORDS[s as usize];
            pos += st;
            if st.x < 0 {
                if lf_max_x && pos.x < min_x {
                    min_x = pos.x;
                }
                if lf_min_x && max_x - pos.x > threshold {
                    if lf_max_x {
                        initial_x = max_x;
                        first_was_max_x = false;
                    }
                    total += 1;
                    lf_max_x = true;
                    lf_min_x = false;
                    min_x = pos.x;
                }
            } else if st.x > 0 {
                if lf_min_x && pos.x > max_x {
                    max_x = pos.x;
                }
                if lf_max_x && pos.x - min_x > threshold {
                    if lf_min_x {
                        initial_x = min_x;
                        first_was_max_x = true;
                    }
                    total += 1;
                    lf_max_x = false;
                    lf_min_x = true;
                    max_x = pos.x;
                }
            } else if st.y < 0 {
                if lf_max_y && pos.y < min_y {
                    min_y = pos.y;
                }
                if lf_min_y && max_y - pos.y > threshold {
                    if lf_max_y {
                        initial_y = max_y;
                        first_was_max_y = false;
                    }
                    total += 1;
                    lf_max_y = true;
                    lf_min_y = false;
                    min_y = pos.y;
                }
            } else {
                if lf_min_y && pos.y > max_y {
                    max_y = pos.y;
                }
                if lf_max_y && pos.y - min_y > threshold {
                    if lf_min_y {
                        initial_y = min_y;
                        first_was_max_y = true;
                    }
                    total += 1;
                    lf_max_y = false;
                    lf_min_y = true;
                    max_y = pos.y;
                }
            }
        }
        if first_was_max_x && lf_min_x {
            total += if max_x - initial_x > threshold { 1 } else { -1 };
        } else if !first_was_max_x && lf_max_x {
            total += if initial_x - min_x > threshold { 1 } else { -1 };
        }
        if first_was_max_y && lf_min_y {
            total += if max_y - initial_y > threshold { 1 } else { -1 };
        } else if !first_was_max_y && lf_max_y {
            total += if initial_y - min_y > threshold { 1 } else { -1 };
        }
        total
    }

    /// `C_OUTLINE::winding_number`
    pub fn winding_number(&self, point: ICoord) -> i32 {
        let mut vec = self.start - point;
        let mut count = 0i32;
        for &s in &self.steps {
            let sv = STEP_COORDS[s as usize];
            if vec.y <= 0 && vec.y + sv.y > 0 {
                let cross = vec.cross(sv);
                if cross > 0 {
                    count += 1;
                } else if cross == 0 {
                    return INTERSECTING;
                }
            } else if vec.y > 0 && vec.y + sv.y <= 0 {
                let cross = vec.cross(sv);
                if cross < 0 {
                    count -= 1;
                } else if cross == 0 {
                    return INTERSECTING;
                }
            }
            vec += sv;
        }
        count
    }

    /// `C_OUTLINE::turn_direction`
    pub fn turn_direction(&self) -> i32 {
        if self.steps.is_empty() {
            return 128;
        }
        let mut count = 0i32;
        let mut prevdir = self.step_dir(self.steps.len() - 1);
        for i in 0..self.steps.len() {
            let dir = self.step_dir(i);
            count += dir128_diff(dir, prevdir);
            prevdir = dir;
        }
        count
    }

    /// `C_OUTLINE::reverse` (this outline only)
    pub fn reverse_steps(&mut self) {
        let n = self.steps.len();
        let half = n.div_ceil(2);
        for i in 0..half {
            let far = n - i - 1;
            let sd = self.steps[i];
            self.steps[i] = (self.steps[far] + 2) % 4;
            self.steps[far] = (sd + 2) % 4;
        }
    }

    /// `C_OUTLINE::render`: draws the outline into the `pix` bitmap (with XOR fill); `left`/`top` is the bitmap's top-left corner.
    pub fn render(&self, left: i32, top: i32, pix: &mut Bitmap) {
        let mut pos = self.start;
        for &s in &self.steps {
            let st = STEP_COORDS[s as usize];
            if st.y < 0 {
                pix.invert_row_prefix(top - pos.y, pos.x - left);
            } else if st.y > 0 {
                pix.invert_row_prefix(top - pos.y - 1, pos.x - left);
            }
            pos += st;
        }
    }
}

/// DIR128 difference (wrapped into the int8 range)
fn dir128_diff(a: i32, b: i32) -> i32 {
    let mut r = a - b;
    if r > 64 {
        r -= 128;
    } else if r < -64 {
        r += 128;
    }
    r
}

/// 1 bit/pixel image (1 = black), rows top to bottom (Leptonica layout).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bitmap {
    pub w: i32,
    pub h: i32,
    pub data: Vec<u8>,
}

impl Bitmap {
    pub fn new(w: i32, h: i32) -> Bitmap {
        Bitmap {
            w,
            h,
            data: vec![0; (w.max(0) * h.max(0)) as usize],
        }
    }
    #[inline]
    pub fn get(&self, x: i32, y: i32) -> bool {
        self.data[(y * self.w + x) as usize] != 0
    }
    #[inline]
    pub fn set(&mut self, x: i32, y: i32, v: bool) {
        self.data[(y * self.w + x) as usize] = v as u8;
    }
    /// invert the range [0, n) in row y (pixRasterop PIX_NOT(PIX_DST), clipped to the bounds)
    fn invert_row_prefix(&mut self, y: i32, n: i32) {
        if y < 0 || y >= self.h {
            return;
        }
        let n = n.min(self.w);
        let base = (y * self.w) as usize;
        for x in 0..n.max(0) as usize {
            self.data[base + x] ^= 1;
        }
    }
    pub fn count(&self) -> usize {
        self.data.iter().filter(|&&v| v != 0).count()
    }
    pub fn from_bools(bin: &[bool], w: usize, h: usize) -> Bitmap {
        Bitmap {
            w: w as i32,
            h: h as i32,
            data: bin.iter().map(|&b| b as u8).collect(),
        }
    }
}

/// C_OUTLINE store (all outlines in a single arena; the lists live in `links`).
#[derive(Clone, Debug, Default)]
pub struct Outlines {
    pub ol: Vec<COutline>,
    pub links: Links,
}

impl Outlines {
    pub fn new() -> Outlines {
        Outlines {
            ol: Vec::new(),
            links: Links::new(false),
        }
    }
    pub fn add(&mut self, bx: TBox, start: ICoord, steps: Vec<u8>) -> u32 {
        let children = self.links.new_list();
        self.ol.push(COutline {
            bx,
            start,
            steps,
            children,
            inverse: false,
        });
        self.links.add_elem()
    }
    #[inline]
    pub fn get(&self, i: u32) -> &COutline {
        &self.ol[i as usize]
    }

    /// `C_OUTLINE::operator<`: is a inside b?
    pub fn less(&self, a: u32, b: u32) -> bool {
        let (s, o) = (&self.ol[a as usize], &self.ol[b as usize]);
        if !s.bx.overlap(&o.bx) {
            return false;
        }
        if s.steps.is_empty() {
            return o.bx.contains(&s.bx);
        }
        let mut pos = s.start;
        let mut count = INTERSECTING;
        for i in 0..s.steps.len() {
            count = o.winding_number(pos);
            if count != INTERSECTING {
                break;
            }
            pos += s.step(i);
        }
        if count == INTERSECTING {
            let mut pos = o.start;
            for i in 0..o.steps.len() {
                count = s.winding_number(pos);
                if count != INTERSECTING {
                    break;
                }
                pos += o.step(i);
            }
            return count == INTERSECTING || count == 0;
        }
        count != 0
    }

    /// `C_OUTLINE::area` (children included, recursive)
    pub fn area(&self, i: u32) -> i32 {
        let mut total = self.ol[i as usize].outer_area_steps();
        for c in self.links.ids(self.ol[i as usize].children) {
            total += self.area(c);
        }
        total
    }
    /// `C_OUTLINE::perimeter` (itself + first-level children)
    pub fn perimeter(&self, i: u32) -> i32 {
        let mut total = self.ol[i as usize].pathlength();
        for c in self.links.ids(self.ol[i as usize].children) {
            total += self.ol[c as usize].pathlength();
        }
        total
    }
    /// `C_OUTLINE::IsLegallyNested`
    pub fn is_legally_nested(&self, i: u32) -> bool {
        let o = &self.ol[i as usize];
        if o.steps.is_empty() {
            return true;
        }
        let parent_area = o.outer_area() as i64;
        for c in self.links.ids(o.children) {
            if self.ol[c as usize].outer_area() as i64 * parent_area > 0
                || !self.is_legally_nested(c)
            {
                return false;
            }
        }
        true
    }
    /// `reverse_outline_list`
    fn reverse_list(&mut self, l: ListId) {
        for c in self.links.ids(l) {
            self.ol[c as usize].reverse_steps();
            self.ol[c as usize].inverse = true;
            let ch = self.ol[c as usize].children;
            if !self.links.empty(ch) {
                self.reverse_list(ch);
            }
        }
    }
    /// `C_BLOB::CheckInverseFlagAndDirection` (for one outline list)
    pub fn check_inverse_flag_and_direction(&mut self, l: ListId) {
        for o in self.links.ids(l) {
            if self.ol[o as usize].turn_direction() < 0 {
                self.ol[o as usize].reverse_steps();
                let ch = self.ol[o as usize].children;
                self.reverse_list(ch);
                self.ol[o as usize].inverse = true;
            } else {
                self.ol[o as usize].inverse = false;
            }
        }
    }

    /// `position_outline`: inserts the outline into the list according to the containment order.
    fn position_outline(&mut self, outline: u32, dest: ListId) {
        let mut it = EIt::new(&self.links, dest);
        let child_list = self.ol[outline as usize].children;
        if !it.empty(&self.links) {
            loop {
                let dest_ol = it.data();
                if self.less(dest_ol, outline) {
                    let d = it.extract(&mut self.links);
                    it.add_after_then_move(&mut self.links, outline);
                    self.links.push_back(child_list, d);
                    while !it.at_last(&self.links) {
                        it.forward(&self.links);
                        let d2 = it.data();
                        if self.less(d2, outline) {
                            let d2 = it.extract(&mut self.links);
                            self.links.push_back(child_list, d2);
                            if it.empty(&self.links) {
                                break;
                            }
                        }
                    }
                    return;
                } else if self.less(outline, dest_ol) {
                    let dch = self.ol[dest_ol as usize].children;
                    self.position_outline(outline, dch);
                    return;
                }
                it.forward(&self.links);
                if it.at_first(&self.links) {
                    break;
                }
            }
        }
        self.links.push_back(dest, outline);
    }
}

impl COutline {
    fn outer_area_steps(&self) -> i32 {
        // C_OUTLINE::area's own part (0 if there are no steps)
        let mut pos = self.start;
        let mut total = 0i32;
        for &s in &self.steps {
            let st = STEP_COORDS[s as usize];
            if st.x < 0 {
                total += pos.y;
            } else if st.x > 0 {
                total -= pos.y;
            }
            pos += st;
        }
        total
    }
}

/// C_BLOB: outer outline list (the outlines live in the `Outlines` store).
#[derive(Clone, Copy, Debug)]
pub struct CBlob {
    pub outlines: ListId,
}

impl Outlines {
    /// C_BLOB from a single outline (`C_BLOB(C_OUTLINE*)`).
    pub fn blob_from_outline(&mut self, o: u32) -> CBlob {
        let l = self.links.new_list();
        self.links.push_back(l, o);
        CBlob { outlines: l }
    }
    /// `C_BLOB::FakeBlob(box)`: stepless fake outline.
    pub fn fake_blob(&mut self, bx: TBox) -> CBlob {
        // C_OUTLINE(&start, box.topleft(), box.botright(), 0): TBOX(topleft, botright) rebuilds the box
        let o = self.add(
            TBox::from_pts(bx.topleft(), bx.botright()),
            bx.topleft(),
            Vec::new(),
        );
        self.blob_from_outline(o)
    }
    pub fn blob_box(&self, b: &CBlob) -> TBox {
        let mut bx = TBox::NULL;
        for o in self.links.ids(b.outlines) {
            bx.add(&self.ol[o as usize].bx);
        }
        bx
    }
    pub fn blob_area(&self, b: &CBlob) -> i32 {
        self.links
            .ids(b.outlines)
            .into_iter()
            .map(|o| self.area(o))
            .sum()
    }
    pub fn blob_perimeter(&self, b: &CBlob) -> i32 {
        self.links
            .ids(b.outlines)
            .into_iter()
            .map(|o| self.perimeter(o))
            .sum()
    }
    pub fn blob_outer_area(&self, b: &CBlob) -> i32 {
        self.links
            .ids(b.outlines)
            .into_iter()
            .map(|o| self.ol[o as usize].outer_area())
            .sum()
    }
    pub fn blob_count_transitions(&self, b: &CBlob, threshold: i32) -> i32 {
        self.links
            .ids(b.outlines)
            .into_iter()
            .map(|o| self.ol[o as usize].count_transitions(threshold))
            .sum()
    }

    /// `C_BLOB::EstimateBaselinePosition`
    pub fn estimate_baseline_position(&self, b: &CBlob) -> i32 {
        const K_MAX_PERIMETER_WIDTH_RATIO: f64 = 8.0;
        let bx = self.blob_box(b);
        let (left, width, bottom) = (bx.l, bx.width(), bx.b);
        if self.links.empty(b.outlines)
            || self.blob_perimeter(b) as f64 > width as f64 * K_MAX_PERIMETER_WIDTH_RATIO
        {
            return bottom;
        }
        let mut y_mins = vec![bx.t; (width + 1) as usize];
        for o in self.links.ids(b.outlines) {
            let ol = &self.ol[o as usize];
            let mut pos = ol.start;
            for s in 0..ol.steps.len() {
                let xi = (pos.x - left) as usize;
                if pos.y < y_mins[xi] {
                    y_mins[xi] = pos.y;
                }
                pos += ol.step(s);
            }
        }
        let mut bottom_extent = 0;
        for &y in &y_mins {
            if y == bottom || y == bottom + 1 {
                bottom_extent += 1;
            }
        }
        let w = width as usize;
        let mut best_min = bx.t;
        let mut prev_run = 0usize;
        let mut prev_y = bx.t;
        let mut prev_prev_y = bx.t;
        let mut x = 0usize;
        while x < w {
            let y_at_x = y_mins[x];
            let mut run = 1;
            while x + run <= w && y_mins[x + run] == y_at_x {
                run += 1;
            }
            if y_at_x > bottom + 1 {
                let mut total_run = run;
                while x + total_run <= w
                    && (y_mins[x + total_run] == y_at_x || y_mins[x + total_run] == y_at_x + 1)
                {
                    total_run += 1;
                }
                if prev_prev_y > y_at_x + 1
                    || x + total_run > w
                    || y_mins[x + total_run] > y_at_x + 1
                {
                    if prev_run > 0 && prev_y == y_at_x + 1 {
                        total_run += prev_run;
                    }
                    if total_run as i32 > bottom_extent && y_at_x < best_min {
                        best_min = y_at_x;
                    }
                }
            }
            prev_run = run;
            prev_prev_y = prev_y;
            prev_y = y_at_x;
            x += prev_run;
        }
        if best_min == bx.t { bottom } else { best_min }
    }

    /// `C_BLOB::render`: bitmap the size of the blob box (1 = black).
    pub fn render_blob(&self, b: &CBlob) -> Bitmap {
        let bx = self.blob_box(b);
        let mut pix = Bitmap::new(bx.width(), bx.height());
        self.render_list(b.outlines, bx.l, bx.t, &mut pix);
        pix
    }
    fn render_list(&self, l: ListId, left: i32, top: i32, pix: &mut Bitmap) {
        for o in self.links.ids(l) {
            self.ol[o as usize].render(left, top, pix);
            let ch = self.ol[o as usize].children;
            if !self.links.empty(ch) {
                self.render_list(ch, left, top, pix);
            }
        }
    }

    /// `C_OUTLINE::deep_copy` (with its children)
    pub fn deep_copy(&mut self, o: u32) -> u32 {
        let src = self.ol[o as usize].clone();
        let n = self.add(src.bx, src.start, src.steps.clone());
        self.ol[n as usize].inverse = src.inverse;
        let nch = self.ol[n as usize].children;
        for c in self.links.ids(src.children) {
            let cc = self.deep_copy(c);
            self.links.push_back(nch, cc);
        }
        n
    }
    /// `C_BLOB::deep_copy`
    pub fn deep_copy_blob(&mut self, b: &CBlob) -> CBlob {
        let l = self.links.new_list();
        for o in self.links.ids(b.outlines) {
            let c = self.deep_copy(o);
            self.links.push_back(l, c);
        }
        CBlob { outlines: l }
    }

    /// `C_OUTLINE::RemoveSmallRecursive` for every element of a list (mimicking iteration with `it`).
    pub fn remove_small_recursive_list(&mut self, l: ListId, min_size: i32) {
        let mut it = EIt::new(&self.links, l);
        it.mark_cycle_pt();
        while !it.cycled_list(&self.links) {
            let o = it.data();
            let bx = self.ol[o as usize].bx;
            if bx.width() < min_size || bx.height() < min_size {
                it.extract(&mut self.links);
            } else {
                let ch = self.ol[o as usize].children;
                if !self.links.empty(ch) {
                    self.remove_small_recursive_list(ch, min_size);
                }
            }
            it.forward(&self.links);
        }
    }
}

// ------------------------------------------------------------------ crack edges (scanedg.cpp)
#[derive(Clone, Copy, Default)]
struct Crack {
    pos: ICoord,
    stepx: i8,
    stepy: i8,
    stepdir: i8,
    prev: u32,
    next: u32,
}

struct Scanner {
    cr: Vec<Crack>,
    free: u32,
    /// completed outlines (in completion order)
    done: Vec<(TBox, ICoord, Vec<u8>)>,
    /// scan position of the current join ([`scan_key`]) and the position at which each `done` outline completed
    at: u64,
    keys: Vec<u64>,
}

/// Scan order position of pixel step `x` of the row at Tesseract `y` (rows top-down, x left to right).
#[inline(always)]
fn scan_key(y: i32, x: i32) -> u64 {
    (((1i64 << 31) - y as i64) as u64) << 32 | x as u32 as u64
}

impl Scanner {
    fn new() -> Scanner {
        Scanner {
            cr: Vec::new(),
            free: NIL,
            done: Vec::new(),
            at: 0,
            keys: Vec::new(),
        }
    }
}

impl Scanner {
    fn alloc(&mut self) -> u32 {
        if self.free != NIL {
            let c = self.free;
            self.free = self.cr[c as usize].next;
            c
        } else {
            self.cr.push(Crack::default());
            (self.cr.len() - 1) as u32
        }
    }

    fn h_edge(&mut self, sign: i32, join: u32, x: i32, y: i32) -> u32 {
        let n = self.alloc();
        {
            let e = &mut self.cr[n as usize];
            e.pos.y = y + 1;
            e.stepy = 0;
            if sign > 0 {
                e.pos.x = x + 1;
                e.stepx = -1;
                e.stepdir = 0;
            } else {
                e.pos.x = x;
                e.stepx = 1;
                e.stepdir = 2;
            }
        }
        self.join_new(n, join, true);
        n
    }

    fn v_edge(&mut self, sign: i32, join: u32, x: i32, y: i32) -> u32 {
        let n = self.alloc();
        {
            let e = &mut self.cr[n as usize];
            e.pos.x = x;
            e.stepx = 0;
            if sign > 0 {
                e.pos.y = y;
                e.stepy = 1;
                e.stepdir = 3;
            } else {
                e.pos.y = y + 1;
                e.stepy = -1;
                e.stepdir = 1;
            }
        }
        self.join_new(n, join, false);
        n
    }

    fn join_new(&mut self, n: u32, join: u32, horizontal: bool) {
        if join == NIL {
            self.cr[n as usize].next = n;
            self.cr[n as usize].prev = n;
            return;
        }
        let e = self.cr[n as usize];
        let j = self.cr[join as usize];
        let before = if horizontal {
            e.pos.x + e.stepx as i32 == j.pos.x && e.pos.y == j.pos.y
        } else {
            e.pos.x == j.pos.x && e.pos.y + e.stepy as i32 == j.pos.y
        };
        if before {
            // newpt -> join
            let p = j.prev;
            self.cr[n as usize].prev = p;
            self.cr[p as usize].next = n;
            self.cr[n as usize].next = join;
            self.cr[join as usize].prev = n;
        } else {
            let nx = j.next;
            self.cr[n as usize].next = nx;
            self.cr[nx as usize].prev = n;
            self.cr[n as usize].prev = join;
            self.cr[join as usize].next = n;
        }
    }

    fn join_edges(&mut self, mut e1: u32, mut e2: u32) {
        let a = self.cr[e1 as usize];
        let b = self.cr[e2 as usize];
        if a.pos.x + a.stepx as i32 != b.pos.x || a.pos.y + a.stepy as i32 != b.pos.y {
            std::mem::swap(&mut e1, &mut e2);
        }
        if self.cr[e1 as usize].next == e2 {
            self.complete_edge(e1);
            // return the loop to the free list
            let p = self.cr[e1 as usize].prev;
            self.cr[p as usize].next = self.free;
            self.free = e1;
        } else {
            let e2p = self.cr[e2 as usize].prev;
            let e1n = self.cr[e1 as usize].next;
            self.cr[e2p as usize].next = e1n;
            self.cr[e1n as usize].prev = e2p;
            self.cr[e1 as usize].next = e2;
            self.cr[e2 as usize].prev = e1;
        }
    }

    /// `complete_edge`: C_OUTLINE from a legal loop
    fn complete_edge(&mut self, start: u32) {
        // check_path_legal
        let mut length = 0i32;
        let mut chainsum = 0i32;
        let mut e = start;
        let mut lastchain = self.cr[self.cr[e as usize].prev as usize].stepdir as i32;
        loop {
            length += 1;
            let sd = self.cr[e as usize].stepdir as i32;
            if sd != lastchain {
                let mut cd = sd - lastchain;
                if cd > 2 {
                    cd -= 4;
                } else if cd < -2 {
                    cd += 4;
                }
                chainsum += cd;
                lastchain = sd;
            }
            e = self.cr[e as usize].next;
            if e == start || length >= K_MAX_OUTLINE_LENGTH {
                break;
            }
        }
        if (chainsum != 4 && chainsum != -4) || e != start || length < MINEDGELENGTH {
            return; // YELLOW / MAGENTA / GREEN: the outline is discarded
        }
        // loop_bounding_box: the start moves to the leftmost point of the topmost row
        let mut e = start;
        let mut realstart = start;
        let p0 = self.cr[e as usize].pos;
        let (mut bl, mut tr) = (p0, p0);
        let mut leftmost = p0.x;
        let mut len = 0i32;
        loop {
            e = self.cr[e as usize].next;
            let p = self.cr[e as usize].pos;
            if p.x < bl.x {
                bl.x = p.x;
            } else if p.x > tr.x {
                tr.x = p.x;
            }
            if p.y < bl.y {
                bl.y = p.y;
            } else if p.y > tr.y {
                realstart = e;
                leftmost = p.x;
                tr.y = p.y;
            } else if p.y == tr.y && p.x < leftmost {
                leftmost = p.x;
                realstart = e;
            }
            len += 1;
            if e == start {
                break;
            }
        }
        let len = len as i16 as i32; // int16_t looplength
        let mut steps = Vec::with_capacity(len.max(0) as usize);
        let mut e = realstart;
        for _ in 0..len {
            steps.push(self.cr[e as usize].stepdir as u8);
            e = self.cr[e as usize].next;
        }
        let start_pos = self.cr[realstart as usize].pos;
        self.done.push((TBox::from_pts(bl, tr), start_pos, steps));
        self.keys.push(self.at);
    }

    /// `line_edges`
    fn line_edges(
        &mut self,
        x0: i32,
        y: i32,
        xext: i32,
        mut uppercolour: u8,
        bw: &[u8],
        prevline: &mut [u32],
    ) {
        let xmax = x0 + xext;
        let mut prevcolour = uppercolour;
        let mut current = NIL;
        let mut pi = 0usize;
        let mut x = x0;
        while x < xmax {
            let colour = bw[(x - x0) as usize];
            if prevline[pi] == NIL && colour == prevcolour && colour == uppercolour {
                // edgeless run (no edge above, colour unchanged, same as the upper colour): its only effect is current = NIL.
                // Skip to the end of the run word by word.
                current = NIL;
                let k = quiet_run_len(
                    &bw[(x - x0) as usize..(xmax - x0) as usize],
                    &prevline[pi..],
                    colour,
                );
                x += k as i32;
                pi += k;
                continue;
            }
            if prevline[pi] != NIL {
                uppercolour = 1 - uppercolour;
                if colour == prevcolour {
                    if colour == uppercolour {
                        let pl = prevline[pi];
                        self.at = scan_key(y, x);
                        self.join_edges(current, pl);
                        current = NIL;
                    } else {
                        current =
                            self.h_edge(uppercolour as i32 - colour as i32, prevline[pi], x, y);
                    }
                    prevline[pi] = NIL;
                } else {
                    if colour == uppercolour {
                        prevline[pi] =
                            self.v_edge(colour as i32 - prevcolour as i32, prevline[pi], x, y);
                    } else if colour == WHITE_PIX {
                        let pl = prevline[pi];
                        self.at = scan_key(y, x);
                        self.join_edges(current, pl);
                        current = self.h_edge(uppercolour as i32 - colour as i32, NIL, x, y);
                        prevline[pi] =
                            self.v_edge(colour as i32 - prevcolour as i32, current, x, y);
                    } else {
                        let newcurrent =
                            self.h_edge(uppercolour as i32 - colour as i32, prevline[pi], x, y);
                        prevline[pi] =
                            self.v_edge(colour as i32 - prevcolour as i32, current, x, y);
                        current = newcurrent;
                    }
                    prevcolour = colour;
                }
            } else {
                if colour != prevcolour {
                    let v = self.v_edge(colour as i32 - prevcolour as i32, current, x, y);
                    prevline[pi] = v;
                    current = v;
                    prevcolour = colour;
                }
                if colour != uppercolour {
                    current = self.h_edge(uppercolour as i32 - colour as i32, current, x, y);
                } else {
                    current = NIL;
                }
            }
            x += 1;
            pi += 1;
        }
        if current != NIL {
            if prevline[pi] != NIL {
                let pl = prevline[pi];
                self.at = scan_key(y, x);
                self.join_edges(current, pl);
                prevline[pi] = NIL;
            } else {
                prevline[pi] =
                    self.v_edge((1 - prevcolour) as i32 - prevcolour as i32, current, x, y);
            }
        } else if prevline[pi] != NIL {
            prevline[pi] = self.v_edge(
                (1 - prevcolour) as i32 - prevcolour as i32,
                prevline[pi],
                x,
                y,
            );
        }
    }
}

/// Length of the run where `bw[i] == colour && prev[i] == NIL` (assumes at least 1; up to the `bw` bound).
#[inline]
fn quiet_run_len(bw: &[u8], prev: &[u32], colour: u8) -> usize {
    let n = bw.len();
    let pat = u64::from_ne_bytes([colour; 8]);
    let mut i = 0;
    while i + 8 <= n {
        let wb = u64::from_ne_bytes(bw[i..i + 8].try_into().unwrap());
        let p = &prev[i..i + 8];
        let all_nil = p.iter().fold(u32::MAX, |a, &v| a & v) == NIL;
        if wb != pat || !all_nil {
            break;
        }
        i += 8;
    }
    while i < n && bw[i] == colour && prev[i] == NIL {
        i += 1;
    }
    i
}

/// `block_edges` (rectangular block = the whole image): outlines in completion order (box, start, steps).
///
/// With a thread budget the scan runs in horizontal bands. The scanner's decision at a pixel step only
/// depends on the 2x2 pixel window ending there, and two black pixels in one window are 8-adjacent. So the
/// black pixels split into 8-connected sets that are scanned independently with identical outlines and
/// completion positions:
/// - `C`: the pixels 8-connected to the black pixels of the split rows (seed fill), scanned whole;
/// - the rest, in which the split rows are white: after a white row the scanner is back in its initial
///   state (no open edges), so each band is scanned by its own scanner.
///
/// The outlines are merged by completion position (unique per position: one join per pixel step), which
/// is the serial completion order. Split rows are all-white rows where possible (then `C` is empty).
pub fn block_edges(bin: &Bitmap) -> Vec<(TBox, ICoord, Vec<u8>)> {
    let (w, h) = (bin.w.max(0) as usize, bin.h.max(0) as usize);
    // below ~96 rows per band the thread start costs more than the scan
    let n = super::par::threads().min(h / 96).max(1);
    if n <= 1 || w == 0 {
        return scan_band(bin, RowSrc::All, 0, h).done;
    }
    let splits = split_rows(bin, n);
    let crossing: Vec<usize> = splits.iter().filter(|s| !s.1).map(|s| s.0).collect();
    let cset = if crossing.is_empty() {
        None
    } else {
        Some(super::lept::seedfill_from_rows(bin, &crossing, 8))
    };
    let mut jobs = Vec::with_capacity(n + 1);
    let mut r0 = 0;
    for &(r, _) in &splits {
        jobs.push((r0, r + 1));
        r0 = r + 1;
    }
    jobs.push((r0, h));
    let mut parts = match &cset {
        None => super::par::map(&jobs, 1, |&(r0, r1)| scan_band(bin, RowSrc::All, r0, r1)),
        Some((c, wpl)) => {
            // the C scan first (the longest job: it spans every band)
            jobs.insert(0, (usize::MAX, 0));
            // the set's column range: outside it the set's image is white, which the scanner treats like its margin
            let mut cols = vec![0u32; *wpl];
            for row in c.chunks_exact(*wpl) {
                for (a, &v) in cols.iter_mut().zip(row) {
                    *a |= v;
                }
            }
            let first = cols
                .iter()
                .position(|&v| v != 0)
                .map_or(0, |i| i * 32 + cols[i].leading_zeros() as usize);
            let last = cols
                .iter()
                .rposition(|&v| v != 0)
                .map_or(0, |i| i * 32 + 31 - cols[i].trailing_zeros() as usize);
            // word-aligned start: the rows convert word by word
            let (cx0, cx1) = (first & !31, (last + 1).max(first + 1).min(w));
            super::par::map(&jobs, 1, |&(r0, r1)| {
                if r0 == usize::MAX {
                    scan_band_x(bin, RowSrc::Only(c, *wpl), 0, h, cx0, cx1)
                } else {
                    scan_band(bin, RowSrc::Not(c, *wpl), r0, r1)
                }
            })
        }
    };
    if cset.is_none() {
        return parts.into_iter().flat_map(|p| p.done).collect();
    }
    // merge by completion position (each part is already in order)
    let mut all: Vec<(u64, (TBox, ICoord, Vec<u8>))> =
        Vec::with_capacity(parts.iter().map(|p| p.done.len()).sum());
    for p in parts.iter_mut() {
        all.extend(p.keys.iter().copied().zip(p.done.drain(..)));
    }
    all.sort_by_key(|e| e.0);
    debug_assert!(all.windows(2).all(|p| p[0].0 != p[1].0));
    all.into_iter().map(|e| e.1).collect()
}

/// `block_edges(pix, block)` for a rectangular block with corners `bleft`..`tright` (Tesseract coordinates,
/// `tright.x <= w`, `tright.y <= h`) whose `make_margins` blanks nothing: the block's pixels
/// scanned like a whole image of that size, so the outlines (box, start, completion order) are those of the
/// cropped image moved by `bleft`. `all_margin`: `make_margins` blanks every pixel (no outlines). Columns left
/// of the image (`bleft.x < 0`) read like `Image::getDataBit(line, x)` with a negative `x`: the end of the
/// previous raster line of the 1 bpp image (rows padded to 32 bits with white). Rows below the image
/// (`bleft.y < 0`) and bits before the first row are outside Tesseract's buffer: white here.
pub fn block_edges_rect(
    bin: &Bitmap,
    bleft: ICoord,
    tright: ICoord,
    all_margin: bool,
) -> Vec<(TBox, ICoord, Vec<u8>)> {
    let (bw, bh) = ((tright.x - bleft.x).max(0), (tright.y - bleft.y).max(0));
    if all_margin {
        return Vec::new();
    }
    let mut crop = Bitmap::new(bw, bh);
    let row_bits = (bin.w + 31) / 32 * 32;
    for cy in 0..bh {
        // bitmap row of Tesseract y = tright.y - 1 - cy
        let r = bin.h - tright.y + cy;
        if r >= bin.h {
            break;
        }
        for cx in 0..bw {
            let x = bleft.x + cx;
            let black = if x >= 0 {
                bin.get(x, r)
            } else {
                let bit = r as i64 * row_bits as i64 + x as i64;
                let (rr, xx) = (
                    bit.div_euclid(row_bits as i64),
                    bit.rem_euclid(row_bits as i64),
                );
                bit >= 0 && (xx as i32) < bin.w && bin.get(xx as i32, rr as i32)
            };
            if black {
                crop.set(cx, cy, true);
            }
        }
    }
    let mut edges = block_edges(&crop);
    if bleft.x != 0 || bleft.y != 0 {
        for (bx, start, _) in &mut edges {
            *bx = TBox::new(
                bx.l + bleft.x,
                bx.b + bleft.y,
                bx.r + bleft.x,
                bx.t + bleft.y,
            );
            *start = ICoord::new(start.x + bleft.x, start.y + bleft.y);
        }
    }
    edges
}

/// `n - 1` split rows near the even split points: (bitmap row, all white). An all-white row within an
/// eighth of the band height is preferred; otherwise the even row itself.
fn split_rows(bin: &Bitmap, n: usize) -> Vec<(usize, bool)> {
    let (w, h) = (bin.w.max(0) as usize, bin.h.max(0) as usize);
    let white = |r: usize| super::lept::first_nz(&bin.data[r * w..(r + 1) * w]).is_none();
    let reach = h / n / 8;
    let mut out: Vec<(usize, bool)> = Vec::with_capacity(n - 1);
    for k in 1..n {
        let t = k * h / n;
        let lo = out.last().map_or(0, |s| s.0 + 1);
        let r = (0..=reach).find_map(|d| {
            [t.checked_sub(d), Some(t + d)]
                .into_iter()
                .flatten()
                .find(|&r| r >= lo && r + 1 < h && white(r))
        });
        let pick = match r {
            Some(r) => (r, true),
            None if t >= lo && t + 1 < h => (t, false),
            None => continue,
        };
        out.push(pick);
    }
    out
}

/// Pixel source of a band scan: all black pixels, only those of a packed set `C`, or those outside it.
#[derive(Clone, Copy)]
enum RowSrc<'a> {
    All,
    Only(&'a [u32], usize),
    Not(&'a [u32], usize),
}

/// The scan of bitmap rows [r0, r1) (Tesseract y = h-1-r) from the initial state; the band ending at the
/// image bottom also scans the white margin row below the image (y = -1).
fn scan_band(bin: &Bitmap, src: RowSrc, r0: usize, r1: usize) -> Scanner {
    scan_band_x(bin, src, r0, r1, 0, bin.w.max(0) as usize)
}

/// [`scan_band`] over the columns [x0, x1) only (the pixels of the scanned set outside them must be white:
/// the scanner treats the outside like its white margin).
fn scan_band_x(bin: &Bitmap, src: RowSrc, r0: usize, r1: usize, x0: usize, x1: usize) -> Scanner {
    let (iw, h) = (bin.w, bin.h);
    let w = (x1 - x0) as i32;
    let mut sc = Scanner::new();
    let mut ptrline = vec![NIL; (w + 1) as usize];
    let mut bwline = vec![WHITE_PIX; w.max(0) as usize];
    let margin = WHITE_PIX;
    let mut prev_white = true;
    for r in r0..r1 {
        let row = r * iw as usize;
        let data = &bin.data[row + x0..row + x1];
        match src {
            RowSrc::All => {
                for (o, &v) in bwline.iter_mut().zip(data) {
                    *o = if v != 0 { BLACK_PIX } else { WHITE_PIX };
                }
            }
            RowSrc::Only(c, wpl) | RowSrc::Not(c, wpl) => {
                let words = &c[r * wpl..(r + 1) * wpl];
                let only = matches!(src, RowSrc::Only(..));
                if only && prev_white && words.iter().all(|&v| v == 0) {
                    // a white row after a white row: no open edges, nothing happens
                    continue;
                }
                let mut any = false;
                if !x0.is_multiple_of(32) {
                    // column range not word aligned: bit by bit
                    for (k, (o, &v)) in bwline.iter_mut().zip(data).enumerate() {
                        let x = x0 + k;
                        let inc = (words[x / 32] >> (31 - x % 32)) & 1 != 0;
                        let black = if only { inc } else { v != 0 && !inc };
                        any |= black;
                        *o = if black { BLACK_PIX } else { WHITE_PIX };
                    }
                    prev_white = !any;
                    sc.line_edges(
                        x0 as i32,
                        h - 1 - r as i32,
                        w,
                        margin,
                        &bwline,
                        &mut ptrline,
                    );
                    continue;
                }
                for ((ch, d), &word) in bwline
                    .chunks_mut(32)
                    .zip(data.chunks(32))
                    .zip(&words[x0 / 32..])
                {
                    if word == 0 {
                        // no pixel of the set in these 32: all white (Only) or the plain pixels (Not)
                        if only {
                            ch.fill(WHITE_PIX);
                        } else {
                            for (o, &v) in ch.iter_mut().zip(d) {
                                any |= v != 0;
                                *o = if v != 0 { BLACK_PIX } else { WHITE_PIX };
                            }
                        }
                        continue;
                    }
                    for (k, (o, &v)) in ch.iter_mut().zip(d).enumerate() {
                        let inc = (word >> (31 - k)) & 1 != 0;
                        let black = if only { inc } else { v != 0 && !inc };
                        any |= black;
                        *o = if black { BLACK_PIX } else { WHITE_PIX };
                    }
                }
                prev_white = !any;
            }
        }
        sc.line_edges(
            x0 as i32,
            h - 1 - r as i32,
            w,
            margin,
            &bwline,
            &mut ptrline,
        );
    }
    if r1 == h.max(0) as usize {
        bwline.iter_mut().for_each(|v| *v = margin);
        sc.line_edges(x0 as i32, -1, w, margin, &bwline, &mut ptrline);
    }
    debug_assert!(ptrline.iter().all(|&p| p == NIL));
    sc
}

// ------------------------------------------------------------------ winding number index

/// Vertical steps of an outline by row, for O(log n) `C_OUTLINE::winding_number` queries. Only vertical
/// steps can cross the ray: an up step starting at (x, p.y) counts +1 if x > p.x, a down step starting at
/// (x, p.y + 1) counts -1 if x > p.x, and either at x == p.x means the point is on the outline
/// (`INTERSECTING`, whatever the order of the steps).
struct WindIndex {
    y0: i32,
    up_off: Vec<u32>,
    up_x: Vec<i32>,
    dn_off: Vec<u32>,
    dn_x: Vec<i32>,
}

impl WindIndex {
    fn build(o: &COutline) -> WindIndex {
        let y0 = o.bx.b;
        let ny = (o.bx.t - o.bx.b + 1).max(1) as usize;
        let (mut ups, mut dns): (Vec<(i32, i32)>, Vec<(i32, i32)>) = (Vec::new(), Vec::new());
        let mut pos = o.start;
        for &st in &o.steps {
            match st {
                3 => ups.push((pos.y - y0, pos.x)),
                1 => dns.push((pos.y - y0, pos.x)),
                _ => {}
            }
            pos += STEP_COORDS[st as usize];
        }
        let csr = |mut v: Vec<(i32, i32)>| -> (Vec<u32>, Vec<i32>) {
            v.sort_unstable();
            let mut off = vec![0u32; ny + 1];
            for &(r, _) in &v {
                off[r as usize + 1] += 1;
            }
            for i in 0..ny {
                off[i + 1] += off[i];
            }
            (off, v.into_iter().map(|e| e.1).collect())
        };
        let (up_off, up_x) = csr(ups);
        let (dn_off, dn_x) = csr(dns);
        WindIndex {
            y0,
            up_off,
            up_x,
            dn_off,
            dn_x,
        }
    }

    fn winding(&self, p: ICoord) -> i32 {
        let ny = self.up_off.len() - 1;
        let row = |off: &[u32], xs: &'_ [i32], r: i32| -> Option<(bool, i32)> {
            if r < 0 || r as usize >= ny {
                return None;
            }
            let xs = &xs[off[r as usize] as usize..off[r as usize + 1] as usize];
            let k = xs.partition_point(|&x| x < p.x);
            let on = k < xs.len() && xs[k] == p.x;
            Some((on, (xs.len() - k - on as usize) as i32))
        };
        let mut count = 0;
        if let Some((on, n)) = row(&self.up_off, &self.up_x, p.y - self.y0) {
            if on {
                return INTERSECTING;
            }
            count += n;
        }
        if let Some((on, n)) = row(&self.dn_off, &self.dn_x, p.y + 1 - self.y0) {
            if on {
                return INTERSECTING;
            }
            count -= n;
        }
        count
    }
}

/// Lazily built [`WindIndex`]es of the outlines queried often during the bucket phase of `outlines_to_blobs`
/// (outlines are not modified while they are in the buckets).
struct WindCache {
    queries: std::cell::RefCell<Vec<u16>>,
    idx: std::cell::RefCell<Vec<Option<std::rc::Rc<WindIndex>>>>,
}

impl WindCache {
    /// Outlines with at least this many steps get an index after `MIN_QUERIES` queries.
    const MIN_STEPS: usize = 96;
    const MIN_QUERIES: u16 = 8;

    fn new(n: usize) -> WindCache {
        WindCache {
            queries: std::cell::RefCell::new(vec![0; n]),
            idx: std::cell::RefCell::new(vec![None; n]),
        }
    }

    /// `s.ol[o].winding_number(p)`
    fn winding(&self, s: &Outlines, o: u32, p: ICoord) -> i32 {
        let ol = &s.ol[o as usize];
        if ol.steps.len() < Self::MIN_STEPS || o as usize >= self.queries.borrow().len() {
            return ol.winding_number(p);
        }
        if let Some(ix) = self.idx.borrow()[o as usize].clone() {
            return ix.winding(p);
        }
        let q = {
            let mut qs = self.queries.borrow_mut();
            qs[o as usize] = qs[o as usize].saturating_add(1);
            qs[o as usize]
        };
        if q < Self::MIN_QUERIES {
            return ol.winding_number(p);
        }
        let ix = std::rc::Rc::new(WindIndex::build(ol));
        self.idx.borrow_mut()[o as usize] = Some(ix.clone());
        ix.winding(p)
    }

    /// [`Outlines::less`] with indexed winding numbers.
    fn less(&self, s: &Outlines, a: u32, b: u32) -> bool {
        let (so, o) = (&s.ol[a as usize], &s.ol[b as usize]);
        if !so.bx.overlap(&o.bx) {
            return false;
        }
        if so.steps.is_empty() {
            return o.bx.contains(&so.bx);
        }
        let mut pos = so.start;
        let mut count = INTERSECTING;
        for i in 0..so.steps.len() {
            count = self.winding(s, b, pos);
            if count != INTERSECTING {
                break;
            }
            pos += so.step(i);
        }
        if count == INTERSECTING {
            let mut pos = o.start;
            for i in 0..o.steps.len() {
                count = self.winding(s, a, pos);
                if count != INTERSECTING {
                    break;
                }
                pos += o.step(i);
            }
            return count == INTERSECTING || count == 0;
        }
        count != 0
    }
}

// ------------------------------------------------------------------ OL_BUCKETS (edgblob.cpp)
struct Buckets {
    bxdim: i32,
    bydim: i32,
    lists: Vec<ListId>,
    bl: ICoord,
    it: usize,
    wind: WindCache,
}

impl Buckets {
    fn idx(&self, x: i32, y: i32) -> usize {
        ((y - self.bl.y) / BUCKETSIZE * self.bxdim + (x - self.bl.x) / BUCKETSIZE) as usize
    }
    fn range(&self, bx: &TBox) -> (i32, i32, i32, i32) {
        (
            (bx.l - self.bl.x) / BUCKETSIZE,
            (bx.r - self.bl.x) / BUCKETSIZE,
            (bx.b - self.bl.y) / BUCKETSIZE,
            (bx.t - self.bl.y) / BUCKETSIZE,
        )
    }
    fn scan_next(&mut self, s: &Outlines, from: usize) -> Option<ListId> {
        let mut i = from;
        while i < self.lists.len() && s.links.empty(self.lists[i]) {
            i += 1;
        }
        self.it = i;
        if i < self.lists.len() {
            Some(self.lists[i])
        } else {
            None
        }
    }

    /// `OL_BUCKETS::outline_complexity` (edges_use_new_outline_complexity)
    fn outline_complexity(
        &self,
        s: &Outlines,
        ep: &EdgeParams,
        outline: u32,
        max_count: i32,
        mut depth: i16,
    ) -> i32 {
        let olbox = s.ol[outline as usize].bx;
        let (xmin, xmax, ymin, ymax) = self.range(&olbox);
        let mut child_count = 0i32;
        let mut grandchild_count = 0i32;
        depth += 1;
        if depth as i32 > ep.max_children_layers {
            return max_count + depth as i32;
        }
        for yi in ymin..=ymax {
            for xi in xmin..=xmax {
                let l = self.lists[(yi * self.bxdim + xi) as usize];
                if s.links.empty(l) {
                    continue;
                }
                for child in s.links.ids(l) {
                    if child == outline || !self.wind.less(s, child, outline) {
                        continue;
                    }
                    child_count += 1;
                    if child_count > ep.max_children_per_outline {
                        return max_count + child_count;
                    }
                    let remaining_count = max_count - child_count - grandchild_count;
                    if remaining_count > 0 {
                        grandchild_count += EDGES_CHILDREN_PER_GRANDCHILD
                            * self.outline_complexity(s, ep, child, remaining_count, depth);
                    }
                    if child_count + grandchild_count > max_count {
                        return child_count + grandchild_count;
                    }
                }
            }
        }
        child_count + grandchild_count
    }

    /// `OL_BUCKETS::count_children`
    fn count_children(&self, s: &Outlines, ep: &EdgeParams, outline: u32, max_count: i32) -> i32 {
        let olbox = s.ol[outline as usize].bx;
        let (xmin, xmax, ymin, ymax) = self.range(&olbox);
        let mut child_count = 0i32;
        let mut grandchild_count = 0i32;
        let mut parent_area = 0i32;
        let mut max_parent_area = 0f32;
        let mut parent_box = true;
        for yi in ymin..=ymax {
            for xi in xmin..=xmax {
                let l = self.lists[(yi * self.bxdim + xi) as usize];
                if s.links.empty(l) {
                    continue;
                }
                for child in s.links.ids(l) {
                    if child != outline && self.wind.less(s, child, outline) {
                        child_count += 1;
                        if child_count <= max_count {
                            let max_grand =
                                (max_count - child_count) / EDGES_CHILDREN_PER_GRANDCHILD;
                            if max_grand > 0 {
                                grandchild_count += self.count_children(s, ep, child, max_grand)
                                    * EDGES_CHILDREN_PER_GRANDCHILD;
                            } else {
                                grandchild_count += self.count_children(s, ep, child, 1);
                            }
                        }
                        if child_count + grandchild_count > max_count {
                            return child_count + grandchild_count;
                        }
                        if parent_area == 0 {
                            parent_area = s.ol[outline as usize].outer_area();
                            if parent_area < 0 {
                                parent_area = -parent_area;
                            }
                            max_parent_area =
                                (s.ol[outline as usize].bx.area() as f64 * EDGES_BOXAREA) as f32;
                            if (parent_area as f32) < max_parent_area {
                                parent_box = false;
                            }
                        }
                        if parent_box
                            && (!ep.children_fix
                                || s.ol[child as usize].bx.height() > EDGES_MIN_NONHOLE)
                        {
                            let mut child_area = s.ol[child as usize].outer_area();
                            if child_area < 0 {
                                child_area = -child_area;
                            }
                            if ep.children_fix {
                                if ((parent_area - child_area) as f32) < max_parent_area {
                                    parent_box = false;
                                    continue;
                                }
                                if grandchild_count > 0 {
                                    return max_count + 1;
                                }
                                let child_length = s.ol[child as usize].pathlength();
                                if child_length.wrapping_mul(child_length)
                                    > child_area.wrapping_mul(EDGES_PATHAREA_RATIO)
                                {
                                    return max_count + 1;
                                }
                            }
                            if (child_area as f64)
                                < s.ol[child as usize].bx.area() as f64 * EDGES_CHILDAREA
                            {
                                return max_count + 1;
                            }
                        }
                    }
                }
            }
        }
        child_count + grandchild_count
    }

    /// `OL_BUCKETS::extract_children`: moves the children to the `it` position (add_after_then_move).
    fn extract_children(&self, s: &mut Outlines, outline: u32, it: &mut EIt) {
        let olbox = s.ol[outline as usize].bx;
        let (xmin, xmax, ymin, ymax) = self.range(&olbox);
        for yi in ymin..=ymax {
            for xi in xmin..=xmax {
                let l = self.lists[(yi * self.bxdim + xi) as usize];
                let mut cit = EIt::new(&s.links, l);
                cit.mark_cycle_pt();
                while !cit.cycled_list(&s.links) {
                    if self.wind.less(s, cit.data(), outline) {
                        let c = cit.extract(&mut s.links);
                        it.add_after_then_move(&mut s.links, c);
                    }
                    cit.forward(&s.links);
                }
            }
        }
    }
}

impl Outlines {
    /// `C_BLOB::ConstructBlobsFromOutlines`
    fn construct_blobs(
        &mut self,
        good_blob: bool,
        outline_list: ListId,
        good: &mut Vec<CBlob>,
        bad: &mut Vec<CBlob>,
    ) {
        let nested = self.links.new_list();
        {
            let mut it = EIt::new(&self.links, outline_list);
            while !it.empty(&self.links) {
                let o = it.extract(&mut self.links);
                self.position_outline(o, nested);
                it.forward(&self.links);
            }
        }
        let mut it = EIt::new(&self.links, nested);
        while !it.empty(&self.links) {
            let o = it.extract(&mut self.links);
            let mut blob_is_good = good_blob;
            if !self.is_legally_nested(o) {
                blob_is_good = false;
                let ch = self.ol[o as usize].children;
                it.add_list_after(&mut self.links, ch);
            }
            let blob = self.blob_from_outline(o);
            self.check_inverse_flag_and_direction(blob.outlines);
            if !blob_is_good {
                bad.push(blob);
            } else {
                good.push(blob);
            }
            it.forward(&self.links);
        }
    }
}

/// `extract_edges` (whole image block): (outline store, good blobs, rejected blobs) — in the order of
/// `blob_list` / `reject_blobs`.
pub fn extract_edges(bin: &Bitmap) -> (Outlines, Vec<CBlob>, Vec<CBlob>) {
    let mut s = Outlines::new();
    let (good, bad) = extract_edges_into(bin, &mut s);
    (s, good, bad)
}

/// [`extract_edges`], with the outlines appended to an existing store: (good blobs, rejected blobs)
pub fn extract_edges_into(bin: &Bitmap, s: &mut Outlines) -> (Vec<CBlob>, Vec<CBlob>) {
    extract_edges_into_p(bin, s, &EdgeParams::default())
}

/// [`extract_edges_into`] with edgblob parameters
pub fn extract_edges_into_p(
    bin: &Bitmap,
    s: &mut Outlines,
    ep: &EdgeParams,
) -> (Vec<CBlob>, Vec<CBlob>) {
    outlines_to_blobs_p(block_edges(bin), bin.w, bin.h, s, ep)
}

/// The `outlines_to_blobs` part of [`extract_edges_into_p`]: the outlines of [`block_edges`] (image `w` x `h`)
/// into good and rejected blobs.
pub fn outlines_to_blobs_p(
    edges: Vec<(TBox, ICoord, Vec<u8>)>,
    w: i32,
    h: i32,
    s: &mut Outlines,
    ep: &EdgeParams,
) -> (Vec<CBlob>, Vec<CBlob>) {
    outlines_to_blobs_box(edges, ICoord::new(0, 0), ICoord::new(w, h), s, ep)
}

/// `outlines_to_blobs(block, bleft, tright, outlines)`: the outlines of a block whose bounding box is
/// `bleft`..`tright` (the bucket grid covers that box) into good and rejected blobs.
pub fn outlines_to_blobs_box(
    edges: Vec<(TBox, ICoord, Vec<u8>)>,
    bleft: ICoord,
    tright: ICoord,
    s: &mut Outlines,
    ep: &EdgeParams,
) -> (Vec<CBlob>, Vec<CBlob>) {
    // block_edges -> outline list
    let outlines_list = s.links.new_list();
    for (bx, start, steps) in edges {
        let o = s.add(bx, start, steps);
        s.links.push_back(outlines_list, o);
    }
    // outlines_to_blobs
    let bxdim = (tright.x - bleft.x) / BUCKETSIZE + 1;
    let bydim = (tright.y - bleft.y) / BUCKETSIZE + 1;
    let lists: Vec<ListId> = (0..bxdim * bydim).map(|_| s.links.new_list()).collect();
    let mut buckets = Buckets {
        bxdim,
        bydim,
        lists,
        bl: bleft,
        it: 0,
        wind: WindCache::new(s.ol.len()),
    };
    // fill_buckets
    {
        let mut it = EIt::new(&s.links, outlines_list);
        it.mark_cycle_pt();
        while !it.cycled_list(&s.links) {
            let o = it.extract(&mut s.links);
            let b = s.ol[o as usize].bx;
            let bl = buckets.lists[buckets.idx(b.l, b.b)];
            s.links.push_back(bl, o);
            it.forward(&s.links);
        }
    }
    // empty_buckets
    let mut good = Vec::new();
    let mut bad = Vec::new();
    let Some(first) = buckets.scan_next(s, 0) else {
        return (good, bad);
    };
    let mut bucket_it = EIt::new(&s.links, first);
    let tmp = s.links.new_list();
    while !bucket_it.empty(&s.links) {
        let mut out_it = EIt::new(&s.links, tmp);
        let mut parent_it;
        loop {
            parent_it = bucket_it;
            loop {
                bucket_it.forward(&s.links);
                if bucket_it.at_first(&s.links)
                    || buckets.wind.less(s, parent_it.data(), bucket_it.data())
                {
                    break;
                }
            }
            if bucket_it.at_first(&s.links) {
                break;
            }
        }
        let p = parent_it.extract(&mut s.links);
        out_it.add_after_then_move(&mut s.links, p);
        // capture_children
        let outline = out_it.data();
        let child_count = if ep.use_new_outline_complexity {
            buckets.outline_complexity(s, ep, outline, ep.children_count_limit, 0)
        } else {
            buckets.count_children(s, ep, outline, ep.children_count_limit)
        };
        let good_blob = if child_count > ep.children_count_limit {
            false
        } else {
            if child_count > 0 {
                buckets.extract_children(s, outline, &mut out_it);
            }
            true
        };
        s.construct_blobs(good_blob, tmp, &mut good, &mut bad);
        let from = buckets.it;
        match buckets.scan_next(s, from) {
            Some(l) => bucket_it.set_to_list(&s.links, l),
            None => break,
        }
    }
    (good, bad)
}

// ------------------------------------------------------------------ rotation (C_OUTLINE(srcline, rotation))
/// mod128.cpp `dirtab` (DIR128(FCOORD) quantization table), (x, y) pairs
const IDIRTAB: [i32; 256] = [
    1000, 0, 998, 49, 995, 98, 989, 146, 980, 195, 970, 242, 956, 290, 941, 336, 923, 382, 903,
    427, 881, 471, 857, 514, 831, 555, 803, 595, 773, 634, 740, 671, 707, 707, 671, 740, 634, 773,
    595, 803, 555, 831, 514, 857, 471, 881, 427, 903, 382, 923, 336, 941, 290, 956, 242, 970, 195,
    980, 146, 989, 98, 995, 49, 998, 0, 1000, -49, 998, -98, 995, -146, 989, -195, 980, -242, 970,
    -290, 956, -336, 941, -382, 923, -427, 903, -471, 881, -514, 857, -555, 831, -595, 803, -634,
    773, -671, 740, -707, 707, -740, 671, -773, 634, -803, 595, -831, 555, -857, 514, -881, 471,
    -903, 427, -923, 382, -941, 336, -956, 290, -970, 242, -980, 195, -989, 146, -995, 98, -998,
    49, -1000, 0, -998, -49, -995, -98, -989, -146, -980, -195, -970, -242, -956, -290, -941, -336,
    -923, -382, -903, -427, -881, -471, -857, -514, -831, -555, -803, -595, -773, -634, -740, -671,
    -707, -707, -671, -740, -634, -773, -595, -803, -555, -831, -514, -857, -471, -881, -427, -903,
    -382, -923, -336, -941, -290, -956, -242, -970, -195, -980, -146, -989, -98, -995, -49, -998,
    0, -1000, 49, -998, 98, -995, 146, -989, 195, -980, 242, -970, 290, -956, 336, -941, 382, -923,
    427, -903, 471, -881, 514, -857, 555, -831, 595, -803, 634, -773, 671, -740, 707, -707, 740,
    -671, 773, -634, 803, -595, 831, -555, 857, -514, 881, -471, 903, -427, 923, -382, 941, -336,
    956, -290, 970, -242, 980, -195, 989, -146, 995, -98, 998, -49,
];

/// `DIR128(FCOORD)`: 0..127
fn dir128_of(fx: f32, fy: f32) -> i32 {
    if fy == 0.0 {
        return if fx >= 0.0 { 0 } else { 64 };
    }
    let (mut low, mut high) = (0i32, 128i32);
    loop {
        let current = (high + low) / 2;
        let (dx, dy) = (
            IDIRTAB[(current * 2) as usize] as f32,
            IDIRTAB[(current * 2 + 1) as usize] as f32,
        );
        // dirtab[current] * fc (cross product)
        if dx * fy - dy * fx >= 0.0 {
            low = current;
        } else {
            high = current;
        }
        if high - low <= 1 {
            break;
        }
    }
    low
}

/// chain code from the DIR128 value (0..127) (dir >> 5)
#[inline]
fn chain_of(dir: i32) -> u8 {
    ((dir.rem_euclid(128)) >> 5) as u8
}

impl Outlines {
    /// `C_OUTLINE::C_OUTLINE(C_OUTLINE *srcline, FCOORD rotation)` (excluding children).
    pub fn rotated_outline(&mut self, src: u32, rotation: super::geom::FCoord) -> u32 {
        let s = self.ol[src as usize].clone();
        let stepcount = s.steps.len() * 2;
        if stepcount == 0 {
            let mut bx = s.bx;
            bx.rotate(rotation);
            return self.add(bx, s.start, Vec::new());
        }
        let mut steps = vec![0u8; stepcount.max(1)];
        let mut start = ICoord::default();
        let mut bx = TBox::NULL;
        let mut destindex: usize = 0;
        let step_of = |c: u8| STEP_COORDS[c as usize];
        for iteration in 0..2 {
            let round1 = if iteration == 0 { 32 } else { 0 };
            let round2 = if iteration != 0 { 32 } else { 0 };
            let mut pos = s.start;
            let mut prevpos = pos;
            prevpos.rotate(rotation);
            start = prevpos;
            bx = TBox::from_pts(start, start);
            destindex = 0;
            let mut destpos = prevpos;
            for si in 0..s.steps.len() {
                pos += s.step(si);
                destpos = pos;
                destpos.rotate(rotation);
                while destpos.x != prevpos.x || destpos.y != prevpos.y {
                    let d = destpos - prevpos;
                    let dir = (dir128_of(d.x as f32, d.y as f32) + 64).rem_euclid(128);
                    if dir & 31 != 0 {
                        steps[destindex] = chain_of(dir + round1);
                        destindex += 1;
                        prevpos += step_of(steps[destindex - 1]);
                        let dd = if destindex >= 2 {
                            dir128_diff(
                                steps[destindex - 1] as i32 * 32,
                                steps[destindex - 2] as i32 * 32,
                            )
                        } else {
                            0
                        };
                        if destindex < 2 || (dd != -64 && dd != 64) {
                            steps[destindex] = chain_of(dir + round2);
                            destindex += 1;
                            prevpos += step_of(steps[destindex - 1]);
                        } else {
                            prevpos -= step_of(steps[destindex - 1]);
                            destindex -= 1;
                            prevpos -= step_of(steps[destindex - 1]);
                            steps[destindex - 1] = chain_of(dir + round2);
                            prevpos += step_of(steps[destindex - 1]);
                        }
                    } else {
                        steps[destindex] = chain_of(dir);
                        destindex += 1;
                        prevpos += step_of(steps[destindex - 1]);
                    }
                    while destindex >= 2 {
                        let dd = dir128_diff(
                            steps[destindex - 1] as i32 * 32,
                            steps[destindex - 2] as i32 * 32,
                        );
                        if dd != -64 && dd != 64 {
                            break;
                        }
                        prevpos -= step_of(steps[destindex - 1]);
                        prevpos -= step_of(steps[destindex - 2]);
                        destindex -= 2;
                    }
                    bx.add(&TBox::from_pts(destpos, destpos));
                }
            }
            let _ = destpos;
            while destindex > 1 {
                let dd = dir128_diff(steps[destindex - 1] as i32 * 32, steps[0] as i32 * 32);
                if dd != 64 && dd != -64 {
                    break;
                }
                start += step_of(steps[0]);
                destindex -= 2;
                for i in 0..destindex {
                    steps[i] = steps[i + 1];
                }
            }
            if destindex >= 4 {
                steps.truncate(destindex);
                let n = self.add(bx, start, steps);
                return n;
            }
        }
        steps.truncate(destindex);
        self.add(bx, start, steps)
    }
}

/// `crotate_cblob`: rotated copy (top-level outlines only; `C_BLOB(&out_list)` rebuilds the containment).
pub fn rotate_cblob(s: &mut Outlines, b: &CBlob, rotation: super::geom::FCoord) -> CBlob {
    let ids = s.links.ids(b.outlines);
    let tmp = s.links.new_list();
    for o in ids {
        let n = s.rotated_outline(o, rotation);
        s.links.push_back(tmp, n);
    }
    // C_BLOB(C_OUTLINE_LIST*): position_outline + CheckInverseFlagAndDirection
    let dst = s.links.new_list();
    let mut it = EIt::new(&s.links, tmp);
    while !it.empty(&s.links) {
        let o = it.extract(&mut s.links);
        s.position_outline_pub(o, dst);
        it.forward(&s.links);
    }
    s.check_inverse_flag_and_direction(dst);
    CBlob { outlines: dst }
}

impl Outlines {
    pub fn position_outline_pub(&mut self, outline: u32, dest: ListId) {
        self.position_outline(outline, dest)
    }
}

impl Outlines {
    /// `RotateOutlineList(rotation, outlines)` (stepblob.cpp): each outline is replaced by its rotated
    /// copy, children are rotated recursively and moved to the new outline (containment is preserved;
    /// flags are not copied).
    pub fn rotate_outline_list(&mut self, list: ListId, rotation: super::geom::FCoord) {
        let new_list = self.links.new_list();
        let mut src_it = EIt::new(&self.links, list);
        while !src_it.empty(&self.links) {
            let old = src_it.extract(&mut self.links);
            src_it.forward(&self.links);
            let n = self.rotated_outline(old, rotation);
            let oc = self.ol[old as usize].children;
            if !self.links.empty(oc) {
                self.rotate_outline_list(oc, rotation);
                let nc = self.ol[n as usize].children;
                let mut child_it = EIt::new(&self.links, nc);
                child_it.add_list_after(&mut self.links, oc);
            }
            self.links.push_back(new_list, n);
        }
        let mut it = EIt::new(&self.links, list);
        it.add_list_after(&mut self.links, new_list);
    }
}
