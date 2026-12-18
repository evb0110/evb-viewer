// Modified by EVB Viewer: omitted upstream development fixtures.
// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/ccstruct/rect.cpp, src/ccstruct/statistc.cpp,
// src/ccstruct/detlinefit.cpp, src/ccstruct/linlsq.cpp,
// src/ccstruct/quspline.cpp and related files listed in NOTICE
//   (C) Copyright 1991, Hewlett-Packard Ltd.
//   (C) Copyright 2008, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! Tesseract ccstruct basic geometry and statistics types: ICOORD, FCOORD, TBOX (rect.h/rect.cpp),
//! STATS (statistc.cpp), DetLineFit (detlinefit.cpp), LLSQ (linlsq.cpp), QSPLINE/QLSQ (quspline.cpp,
//! qlsq). Float/double distinctions and integer truncations are identical to C++. Coordinates are
//! y-up as in Tesseract; TBOX holds corner coordinates.
#![allow(dead_code)]
use crate::act::ContractFma;

#[inline]
pub fn int_cast_rounded(x: f64) -> i32 {
    if x >= 0.0 {
        (x + 0.5) as i32
    } else {
        -((-x + 0.5) as i32)
    }
}
#[inline]
pub fn int_cast_rounded_f(x: f32) -> i32 {
    // IntCastRounded(float)
    if x >= 0.0 {
        (x + 0.5f32) as i32
    } else {
        -((-x + 0.5f32) as i32)
    }
}
#[inline]
pub fn clip<T: PartialOrd>(x: T, lo: T, hi: T) -> T {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}
/// `Modulo(a, b)`: non-negative remainder.
#[inline]
pub fn modulo(a: i32, b: i32) -> i32 {
    (a % b + b) % b
}
/// `DivRounded(a, b)`
#[inline]
pub fn div_rounded(a: i32, b: i32) -> i32 {
    if b < 0 {
        return -div_rounded(a, -b);
    }
    if a >= 0 {
        (a + b / 2) / b
    } else {
        (a - b / 2) / b
    }
}

// ------------------------------------------------------------------ ICOORD / FCOORD
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ICoord {
    pub x: i32,
    pub y: i32,
}
impl ICoord {
    pub const fn new(x: i32, y: i32) -> ICoord {
        ICoord { x, y }
    }
    pub fn sqlength(&self) -> f32 {
        (self.x * self.x + self.y * self.y) as f32
    }
    pub fn length(&self) -> f32 {
        self.sqlength().sqrt()
    }
    /// `ICOORD::rotate`
    pub fn rotate(&mut self, v: FCoord) {
        // clang: fma(x, vx, -(y*vy)) + 0.5 and fma(y, vx, x*vy) + 0.5 (C_OUTLINE rotation disassembly)
        let (x, y) = (self.x as f32, self.y as f32);
        let tmp = ((x.fma_c(v.x, -(y * v.y)) + 0.5f32).floor()) as i16 as i32;
        self.y = ((y.fma_c(v.x, x * v.y) + 0.5f32).floor()) as i16 as i32;
        self.x = tmp;
    }
    /// dot product (operator%)
    pub fn dot(&self, o: ICoord) -> i32 {
        self.x * o.x + self.y * o.y
    }
    /// cross product (operator*)
    pub fn cross(&self, o: ICoord) -> i32 {
        self.x * o.y - self.y * o.x
    }
    pub fn angle(&self) -> f32 {
        (self.y as f32).atan2(self.x as f32)
    }
}
impl std::ops::Add for ICoord {
    type Output = ICoord;
    fn add(self, o: ICoord) -> ICoord {
        ICoord::new(self.x + o.x, self.y + o.y)
    }
}
impl std::ops::Sub for ICoord {
    type Output = ICoord;
    fn sub(self, o: ICoord) -> ICoord {
        ICoord::new(self.x - o.x, self.y - o.y)
    }
}
impl std::ops::AddAssign for ICoord {
    fn add_assign(&mut self, o: ICoord) {
        self.x += o.x;
        self.y += o.y;
    }
}
impl std::ops::SubAssign for ICoord {
    fn sub_assign(&mut self, o: ICoord) {
        self.x -= o.x;
        self.y -= o.y;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FCoord {
    pub x: f32,
    pub y: f32,
}
impl FCoord {
    pub const fn new(x: f32, y: f32) -> FCoord {
        FCoord { x, y }
    }
    pub fn from_i(p: ICoord) -> FCoord {
        FCoord::new(p.x as f32, p.y as f32)
    }
    /// `x*x + y*y` (clang FMA fusion: the second product is rounded, the first is fused)
    pub fn sqlength(&self) -> f32 {
        self.x.fma_c(self.x, self.y * self.y)
    }
    pub fn length(&self) -> f32 {
        self.sqlength().sqrt()
    }
    pub fn angle(&self) -> f32 {
        self.y.atan2(self.x)
    }
    /// `FCOORD::rotate`: (x*cos - y*sin, y*cos + x*sin)
    pub fn rotate(&mut self, v: FCoord) {
        let tmp = self.x * v.x - self.y * v.y;
        self.y = self.y * v.x + self.x * v.y;
        self.x = tmp;
    }
    /// `FCOORD::unrotate`
    pub fn unrotate(&mut self, v: FCoord) {
        self.rotate(FCoord::new(v.x, -v.y));
    }
    pub fn normalise(&mut self) -> bool {
        let len = self.length();
        if len < 0.0000000001 {
            return false;
        }
        self.x /= len;
        self.y /= len;
        true
    }
    /// dot product (operator%), with FMA fusion
    pub fn dot(&self, o: FCoord) -> f32 {
        self.x.fma_c(o.x, self.y * o.y)
    }
    /// cross product (operator*), with FMA fusion: fma(x1, y2, -(y1*x2))
    pub fn cross(&self, o: FCoord) -> f32 {
        self.x.fma_c(o.y, -(self.y * o.x))
    }
    /// 90 degrees counterclockwise (operator!)
    pub fn perp(&self) -> FCoord {
        FCoord::new(-self.y, self.x)
    }
    /// `binary_angle_plus_pi`
    pub fn binary_angle_plus_pi(radians: f64) -> u8 {
        modulo(
            int_cast_rounded((radians + std::f64::consts::PI) * 128.0 / std::f64::consts::PI),
            256,
        ) as u8
    }
    pub fn angle_from_direction(direction: u8) -> f64 {
        direction as f64 * std::f64::consts::PI / 128.0 - std::f64::consts::PI
    }
    pub fn to_direction(&self) -> u8 {
        Self::binary_angle_plus_pi(self.angle() as f64)
    }
}
impl std::ops::Sub for FCoord {
    type Output = FCoord;
    fn sub(self, o: FCoord) -> FCoord {
        FCoord::new(self.x - o.x, self.y - o.y)
    }
}
impl std::ops::Add for FCoord {
    type Output = FCoord;
    fn add(self, o: FCoord) -> FCoord {
        FCoord::new(self.x + o.x, self.y + o.y)
    }
}

// ------------------------------------------------------------------ TBOX
/// Tesseract TBOX (y-up, corner coordinates). The fields are `TDimension` (int16) values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TBox {
    pub l: i32,
    pub b: i32,
    pub r: i32,
    pub t: i32,
}

impl Default for TBox {
    fn default() -> TBox {
        TBox::NULL
    }
}

impl TBox {
    /// Empty box (INT16_MAX, INT16_MAX, -INT16_MAX, -INT16_MAX)
    pub const NULL: TBox = TBox {
        l: i16::MAX as i32,
        b: i16::MAX as i32,
        r: -(i16::MAX as i32),
        t: -(i16::MAX as i32),
    };
    pub const fn new(l: i32, b: i32, r: i32, t: i32) -> TBox {
        TBox { l, b, r, t }
    }
    /// `TBOX(pt1, pt2)`: sorts the corners.
    pub fn from_pts(p1: ICoord, p2: ICoord) -> TBox {
        TBox {
            l: p1.x.min(p2.x),
            b: p1.y.min(p2.y),
            r: p1.x.max(p2.x),
            t: p1.y.max(p2.y),
        }
    }
    #[inline]
    pub fn null_box(&self) -> bool {
        self.l >= self.r || self.t <= self.b
    }
    #[inline]
    pub fn left(&self) -> i32 {
        self.l
    }
    #[inline]
    pub fn right(&self) -> i32 {
        self.r
    }
    #[inline]
    pub fn top(&self) -> i32 {
        self.t
    }
    #[inline]
    pub fn bottom(&self) -> i32 {
        self.b
    }
    #[inline]
    pub fn width(&self) -> i32 {
        if self.null_box() { 0 } else { self.r - self.l }
    }
    #[inline]
    pub fn height(&self) -> i32 {
        if self.null_box() { 0 } else { self.t - self.b }
    }
    pub fn area(&self) -> i32 {
        if self.null_box() {
            0
        } else {
            self.width() * self.height()
        }
    }
    pub fn x_middle(&self) -> i32 {
        (self.l + self.r) / 2
    }
    pub fn y_middle(&self) -> i32 {
        (self.b + self.t) / 2
    }
    pub fn botleft(&self) -> ICoord {
        ICoord::new(self.l, self.b)
    }
    pub fn topright(&self) -> ICoord {
        ICoord::new(self.r, self.t)
    }
    pub fn topleft(&self) -> ICoord {
        ICoord::new(self.l, self.t)
    }
    pub fn botright(&self) -> ICoord {
        ICoord::new(self.r, self.b)
    }
    pub fn set_left(&mut self, v: i32) {
        self.l = v as i16 as i32;
    }
    pub fn set_right(&mut self, v: i32) {
        self.r = v as i16 as i32;
    }
    pub fn set_top(&mut self, v: i32) {
        self.t = v as i16 as i32;
    }
    pub fn set_bottom(&mut self, v: i32) {
        self.b = v as i16 as i32;
    }
    pub fn pad(&mut self, xpad: i32, ypad: i32) {
        self.l -= xpad;
        self.b -= ypad;
        self.r += xpad;
        self.t += ypad;
    }
    pub fn move_by(&mut self, v: ICoord) {
        self.l += v.x;
        self.r += v.x;
        self.b += v.y;
        self.t += v.y;
    }
    pub fn move_bottom_edge(&mut self, y: i32) {
        self.b += y;
    }
    pub fn move_top_edge(&mut self, y: i32) {
        self.t += y;
    }
    pub fn move_left_edge(&mut self, x: i32) {
        self.l += x;
    }
    pub fn move_right_edge(&mut self, x: i32) {
        self.r += x;
    }
    /// `operator+=` (union; min/max as in C++ even for an empty box)
    pub fn union(&self, o: &TBox) -> TBox {
        let mut r = *self;
        r.add(o);
        r
    }
    pub fn add(&mut self, o: &TBox) {
        if o.l < self.l {
            self.l = o.l;
        }
        if o.r > self.r {
            self.r = o.r;
        }
        if o.b < self.b {
            self.b = o.b;
        }
        if o.t > self.t {
            self.t = o.t;
        }
    }
    /// `bounding_union`
    pub fn bounding_union(&self, o: &TBox) -> TBox {
        TBox {
            l: self.l.min(o.l),
            b: self.b.min(o.b),
            r: self.r.max(o.r),
            t: self.t.max(o.t),
        }
    }
    pub fn intersection(&self, o: &TBox) -> TBox {
        if self.overlap(o) {
            TBox {
                l: self.l.max(o.l),
                b: self.b.max(o.b),
                r: self.r.min(o.r),
                t: self.t.min(o.t),
            }
        } else {
            TBox::NULL
        }
    }
    /// `operator&=`
    pub fn intersect_with(&mut self, o: &TBox) {
        *self = self.intersection(o);
    }
    pub fn contains_pt(&self, x: f32, y: f32) -> bool {
        x >= self.l as f32 && x <= self.r as f32 && y >= self.b as f32 && y <= self.t as f32
    }
    pub fn contains_ipt(&self, p: ICoord) -> bool {
        p.x >= self.l && p.x <= self.r && p.y >= self.b && p.y <= self.t
    }
    pub fn contains(&self, o: &TBox) -> bool {
        self.contains_ipt(o.botleft()) && self.contains_ipt(o.topright())
    }
    pub fn overlap(&self, o: &TBox) -> bool {
        o.l <= self.r && o.r >= self.l && o.b <= self.t && o.t >= self.b
    }
    pub fn major_overlap(&self, o: &TBox) -> bool {
        let mut ov = o.r.min(self.r) - o.l.max(self.l);
        ov += ov;
        if ov < o.width().min(self.width()) {
            return false;
        }
        let mut ov = o.t.min(self.t) - o.b.max(self.b);
        ov += ov;
        ov >= o.height().min(self.height())
    }
    pub fn x_overlap(&self, o: &TBox) -> bool {
        o.l <= self.r && o.r >= self.l
    }
    pub fn y_overlap(&self, o: &TBox) -> bool {
        o.b <= self.t && o.t >= self.b
    }
    pub fn x_gap(&self, o: &TBox) -> i32 {
        self.l.max(o.l) - self.r.min(o.r)
    }
    pub fn y_gap(&self, o: &TBox) -> i32 {
        self.b.max(o.b) - self.t.min(o.t)
    }
    pub fn major_x_overlap(&self, o: &TBox) -> bool {
        let mut ov = o.width();
        if self.l > o.l {
            ov -= self.l - o.l;
        }
        if self.r < o.r {
            ov -= o.r - self.r;
        }
        ov >= o.width() / 2 || ov >= self.width() / 2
    }
    pub fn major_y_overlap(&self, o: &TBox) -> bool {
        let mut ov = o.height();
        if self.b > o.b {
            ov -= self.b - o.b;
        }
        if self.t < o.t {
            ov -= o.t - self.t;
        }
        ov >= o.height() / 2 || ov >= self.height() / 2
    }
    pub fn overlap_fraction(&self, o: &TBox) -> f64 {
        let a = self.area();
        if a != 0 {
            self.intersection(o).area() as f64 * 1.0 / a as f64
        } else {
            0.0
        }
    }
    pub fn x_overlap_fraction(&self, o: &TBox) -> f64 {
        let low = self.l.max(o.l);
        let high = self.r.min(o.r);
        let width = self.r - self.l;
        if width == 0 {
            let x = self.l;
            if o.l <= x && x <= o.r { 1.0 } else { 0.0 }
        } else {
            0f64.max((high - low) as f64 / width as f64)
        }
    }
    pub fn y_overlap_fraction(&self, o: &TBox) -> f64 {
        let low = self.b.max(o.b);
        let high = self.t.min(o.t);
        let height = self.t - self.b;
        if height == 0 {
            let y = self.b;
            if o.b <= y && y <= o.t { 1.0 } else { 0.0 }
        } else {
            0f64.max((high - low) as f64 / height as f64)
        }
    }
    pub fn x_almost_equal(&self, o: &TBox, tol: i32) -> bool {
        (self.l - o.l).abs() <= tol && (self.r - o.r).abs() <= tol
    }
    pub fn almost_equal(&self, o: &TBox, tol: i32) -> bool {
        (self.l - o.l).abs() <= tol
            && (self.r - o.r).abs() <= tol
            && (self.t - o.t).abs() <= tol
            && (self.b - o.b).abs() <= tol
    }
    /// `TBOX::rotate`
    pub fn rotate(&mut self, v: FCoord) {
        let mut bl = self.botleft();
        let mut tr = self.topright();
        bl.rotate(v);
        tr.rotate(v);
        *self = TBox::from_pts(bl, tr);
    }
    /// `TBOX::rotate_large`
    pub fn rotate_large(&mut self, v: FCoord) {
        let mut tl = ICoord::new(self.l, self.t);
        let mut br = ICoord::new(self.r, self.b);
        tl.rotate(v);
        br.rotate(v);
        self.rotate(v);
        let b2 = TBox::from_pts(tl, br);
        self.add(&b2);
    }
    /// `TBOX::scale(float)`
    pub fn scale(&mut self, f: f32) {
        self.l = (self.l as f32 * f).floor() as i16 as i32;
        self.b = (self.b as f32 * f).floor() as i16 as i32;
        self.r = (self.r as f32 * f).ceil() as i16 as i32;
        self.t = (self.t as f32 * f).ceil() as i16 as i32;
    }
    /// `TBOX::move(FCOORD)`
    pub fn move_f(&mut self, v: FCoord) {
        self.l = (self.l as f32 + v.x).floor() as i16 as i32;
        self.b = (self.b as f32 + v.y).floor() as i16 as i32;
        self.r = (self.r as f32 + v.x).ceil() as i16 as i32;
        self.t = (self.t as f32 + v.y).ceil() as i16 as i32;
    }
}

// ------------------------------------------------------------------ STATS
#[derive(Clone, Debug)]
pub struct Stats {
    pub min: i32,
    pub max: i32,
    pub b: Vec<i32>,
    pub total: i32,
}

impl Stats {
    pub fn new(mut min: i32, mut max: i32) -> Stats {
        if max < min {
            min = 0;
            max = 1;
        }
        Stats {
            min,
            max,
            b: vec![0; (max - min + 1) as usize],
            total: 0,
        }
    }
    pub fn set_range(&mut self, min: i32, max: i32) -> bool {
        if max < min {
            return false;
        }
        self.min = min;
        self.max = max;
        self.b = vec![0; (max - min + 1) as usize];
        self.total = 0;
        true
    }
    pub fn clear(&mut self) {
        self.total = 0;
        self.b.iter_mut().for_each(|v| *v = 0);
    }
    pub fn add(&mut self, v: i32, count: i32) {
        let v = clip(v, self.min, self.max);
        self.b[(v - self.min) as usize] += count;
        self.total += count;
    }
    pub fn get_total(&self) -> i32 {
        self.total
    }
    pub fn pile_count(&self, v: i32) -> i32 {
        if v <= self.min {
            return self.b[0];
        }
        if v >= self.max {
            return self.b[(self.max - self.min) as usize];
        }
        self.b[(v - self.min) as usize]
    }
    pub fn mode(&self) -> i32 {
        let mut max = self.b[0];
        let mut maxi = 0;
        for i in (1..=(self.max - self.min) as usize).rev() {
            if self.b[i] > max {
                max = self.b[i];
                maxi = i;
            }
        }
        maxi as i32 + self.min
    }
    pub fn mean(&self) -> f64 {
        if self.total <= 0 {
            return self.min as f64;
        }
        let mut sum = 0i64;
        for i in (0..=(self.max - self.min) as usize).rev() {
            sum += i as i64 * self.b[i] as i64;
        }
        sum as f64 / self.total as f64 + self.min as f64
    }
    pub fn sd(&self) -> f64 {
        if self.total <= 0 {
            return 0.0;
        }
        let mut sum = 0i64;
        let mut sqsum = 0f64;
        for i in (0..=(self.max - self.min) as usize).rev() {
            sum += i as i64 * self.b[i] as i64;
            sqsum += i as f64 * i as f64 * self.b[i] as f64;
        }
        let mut variance = sum as f64 / self.total as f64;
        variance = sqsum / self.total as f64 - variance * variance;
        if variance > 0.0 { variance.sqrt() } else { 0.0 }
    }
    pub fn ile(&self, frac: f64) -> f64 {
        if self.total == 0 {
            return self.min as f64;
        }
        let target = clip(frac * self.total as f64, 1.0, self.total as f64);
        let mut sum = 0i32;
        let mut index = 0usize;
        let n = (self.max - self.min) as usize;
        while index <= n && (sum as f64) < target {
            sum += self.b[index];
            index += 1;
        }
        if index > 0 {
            self.min as f64 + index as f64 - (sum as f64 - target) / self.b[index - 1] as f64
        } else {
            self.min as f64
        }
    }
    pub fn min_bucket(&self) -> i32 {
        if self.total == 0 {
            return self.min;
        }
        let n = (self.max - self.min) as usize;
        let mut m = 0;
        while m <= n && self.b[m] == 0 {
            m += 1;
        }
        self.min + m as i32
    }
    pub fn max_bucket(&self) -> i32 {
        if self.total == 0 {
            return self.min;
        }
        let mut m = (self.max - self.min) as usize;
        while m > 0 && self.b[m] == 0 {
            m -= 1;
        }
        self.min + m as i32
    }
    /// `STATS::print` + `STATS::print_summary` (statistc.cpp): the text of its `tprintf` calls, without the
    /// final newline (one message line of [`super::lparams::LayoutParams::tprintf`]).
    pub fn print_text(&self) -> String {
        let mut s = String::new();
        let mut num_printed = 0;
        for index in self.min_bucket() - self.min..=self.max_bucket() - self.min {
            let c = self.b[index as usize];
            if c != 0 {
                s.push_str(&format!("{:4}:{:<3} ", self.min + index, c));
                num_printed += 1;
                if num_printed % 8 == 0 {
                    s.push('\n');
                }
            }
        }
        s.push('\n');
        let (min, max) = (self.min_bucket(), self.max_bucket());
        s.push_str(&format!("Total count={}\n", self.total));
        s.push_str(&format!("Min={:.2} Really={min}\n", self.ile(0.0)));
        s.push_str(&format!("Lower quartile={:.2}\n", self.ile(0.25)));
        s.push_str(&format!(
            "Median={:.2}, ile(0.5)={:.2}\n",
            self.median(),
            self.ile(0.5)
        ));
        s.push_str(&format!("Upper quartile={:.2}\n", self.ile(0.75)));
        s.push_str(&format!("Max={:.2} Really={max}\n", self.ile(1.0)));
        s.push_str(&format!("Range={}\n", max + 1 - min));
        s.push_str(&format!("Mean= {:.2}\n", self.mean()));
        s.push_str(&format!("SD= {:.2}", self.sd()));
        s
    }
    pub fn median(&self) -> f64 {
        let mut median = self.ile(0.5);
        let pile = median.floor() as i32;
        if self.total > 1 && self.pile_count(pile) == 0 {
            let mut lo = pile;
            while self.pile_count(lo) == 0 {
                lo -= 1;
            }
            let mut hi = pile;
            while self.pile_count(hi) == 0 {
                hi += 1;
            }
            median = (lo + hi) as f64 / 2.0;
        }
        median
    }
    /// [`Stats::local_min`] for all x in [lo, hi], in one pass of O(range + buckets)
    /// (runs of equal values are scanned once). `out[x - lo]`.
    pub fn local_min_table(&self, lo: i32, hi: i32) -> Vec<bool> {
        let b = &self.b;
        let n = b.len();
        // result per bucket: a local minimum if neither neighbour of the flat is smaller (or the value is 0)
        let mut at = vec![false; n];
        let mut i = 0;
        while i < n {
            let mut j = i;
            while j + 1 < n && b[j + 1] == b[i] {
                j += 1;
            }
            let v = b[i];
            let r = v == 0 || !((i > 0 && b[i - 1] < v) || (j + 1 < n && b[j + 1] < v));
            at[i..=j].iter_mut().for_each(|o| *o = r);
            i = j + 1;
        }
        (lo..=hi)
            .map(|x| at[(clip(x, self.min, self.max) - self.min) as usize])
            .collect()
    }
    pub fn local_min(&self, x: i32) -> bool {
        let x = (clip(x, self.min, self.max) - self.min) as i64;
        let b = &self.b;
        if b[x as usize] == 0 {
            return true;
        }
        let mut index = x - 1;
        while index >= 0 && b[index as usize] == b[x as usize] {
            index -= 1;
        }
        if index >= 0 && b[index as usize] < b[x as usize] {
            return false;
        }
        let n = (self.max - self.min) as i64;
        index = x + 1;
        while index <= n && b[index as usize] == b[x as usize] {
            index += 1;
        }
        !(index <= n && b[index as usize] < b[x as usize])
    }
    pub fn smooth(&mut self, factor: i32) {
        if factor < 2 {
            return;
        }
        let mut result = Stats::new(self.min, self.max);
        let entrycount = 1 + self.max - self.min;
        for entry in 0..entrycount {
            let mut count = self.b[entry as usize] * factor;
            for offset in 1..factor {
                if entry - offset >= 0 {
                    count += self.b[(entry - offset) as usize] * (factor - offset);
                }
                if entry + offset < entrycount {
                    count += self.b[(entry + offset) as usize] * (factor - offset);
                }
            }
            result.add(entry + self.min, count);
        }
        self.total = result.total;
        self.b = result.b;
    }
    /// `STATS::cluster`: `clusters[0]` is the total; 1..=max_clusters are the clusters. Returns: cluster count.
    pub fn cluster(
        &self,
        lower: f32,
        upper: f32,
        multiple: f32,
        max_clusters: i32,
        clusters: &mut [Stats],
    ) -> i32 {
        if max_clusters < 1 {
            return 0;
        }
        let mut centres = vec![0f32; max_clusters as usize + 1];
        let mut cluster_count = 1i32;
        let mut new_centre = 0i32;
        while cluster_count <= max_clusters && clusters[cluster_count as usize].total > 0 {
            let cc = cluster_count as usize;
            centres[cc] = clusters[cc].ile(0.5) as f32;
            new_centre = clusters[cc].mode();
            let mut entry = new_centre - 1;
            while centres[cc] - (entry as f32) < lower
                && entry >= self.min
                && self.pile_count(entry) <= self.pile_count(entry + 1)
            {
                let count = self.pile_count(entry) - clusters[0].pile_count(entry);
                if count > 0 {
                    clusters[cc].add(entry, count);
                    clusters[0].add(entry, count);
                }
                entry -= 1;
            }
            let mut entry = new_centre + 1;
            while (entry as f32) - centres[cc] < lower
                && entry <= self.max
                && self.pile_count(entry) <= self.pile_count(entry - 1)
            {
                let count = self.pile_count(entry) - clusters[0].pile_count(entry);
                if count > 0 {
                    clusters[cc].add(entry, count);
                    clusters[0].add(entry, count);
                }
                entry += 1;
            }
            cluster_count += 1;
        }
        cluster_count -= 1;
        if cluster_count == 0 {
            clusters[0].set_range(self.min, self.max);
        }
        loop {
            let mut new_cluster = false;
            let mut new_mode = 0;
            for entry in 0..=(self.max - self.min) {
                let count = self.b[entry as usize] - clusters[0].b[entry as usize];
                if count > 0 {
                    let mut min_dist = i32::MAX as f32;
                    let mut best_cluster = 0usize;
                    for cluster in 1..=cluster_count as usize {
                        let mut dist = (entry + self.min) as f32 - centres[cluster];
                        if dist < 0.0 {
                            dist = -dist;
                        }
                        if dist < min_dist {
                            min_dist = dist;
                            best_cluster = cluster;
                        }
                    }
                    if min_dist > upper
                        && (best_cluster == 0
                            || ((entry + self.min) as f32) > centres[best_cluster] * multiple
                            || ((entry + self.min) as f32) < centres[best_cluster] / multiple)
                        && count > new_mode
                    {
                        new_mode = count;
                        new_centre = entry + self.min;
                    }
                }
            }
            if new_mode > 0 && cluster_count < max_clusters {
                cluster_count += 1;
                new_cluster = true;
                let cc = cluster_count as usize;
                if !clusters[cc].set_range(self.min, self.max) {
                    return 0;
                }
                centres[cc] = new_centre as f32;
                clusters[cc].add(new_centre, new_mode);
                clusters[0].add(new_centre, new_mode);
                let mut entry = new_centre - 1;
                while centres[cc] - (entry as f32) < lower
                    && entry >= self.min
                    && self.pile_count(entry) <= self.pile_count(entry + 1)
                {
                    let count = self.pile_count(entry) - clusters[0].pile_count(entry);
                    if count > 0 {
                        clusters[cc].add(entry, count);
                        clusters[0].add(entry, count);
                    }
                    entry -= 1;
                }
                let mut entry = new_centre + 1;
                while (entry as f32) - centres[cc] < lower
                    && entry <= self.max
                    && self.pile_count(entry) <= self.pile_count(entry - 1)
                {
                    let count = self.pile_count(entry) - clusters[0].pile_count(entry);
                    if count > 0 {
                        clusters[cc].add(entry, count);
                        clusters[0].add(entry, count);
                    }
                    entry += 1;
                }
                centres[cc] = clusters[cc].ile(0.5) as f32;
            }
            if !(new_cluster && cluster_count < max_clusters) {
                break;
            }
        }
        cluster_count
    }
    /// `top_n_modes`: (peak mean, total count), decreasing by count.
    #[allow(clippy::needless_range_loop)]
    pub fn top_n_modes(&self, max_modes: usize) -> Vec<(f32, i32)> {
        let src_count = (self.max - self.min + 1) as usize;
        let mut used = vec![0i32; src_count];
        let mut modes: Vec<(f32, i32)> = Vec::new();
        if max_modes == 0 {
            return modes;
        }
        let mut least_count = 1;
        loop {
            let mut max_count = 0;
            let mut max_index = 0usize;
            for i in 0..src_count {
                let pc = self.b[i] - used[i];
                if pc > max_count {
                    max_count = pc;
                    max_index = i;
                }
            }
            if max_count <= 0 {
                break;
            }
            used[max_index] = max_count;
            let mut total_value = (max_index as i32 * max_count) as f64;
            let mut total_count = max_count;
            let mut prev_pile = max_count;
            let gather = |idx: usize,
                          prev: &mut i32,
                          tc: &mut i32,
                          tv: &mut f64,
                          used: &mut Vec<i32>|
             -> bool {
                let pc = self.b[idx] - used[idx];
                if pc <= *prev && pc > 0 {
                    *tc += pc;
                    *tv += (idx as i32 * pc) as f64;
                    used[idx] = self.b[idx];
                    *prev = pc;
                    true
                } else {
                    false
                }
            };
            let mut off = 1;
            while max_index + off < src_count {
                if !gather(
                    max_index + off,
                    &mut prev_pile,
                    &mut total_count,
                    &mut total_value,
                    &mut used,
                ) {
                    break;
                }
                off += 1;
            }
            prev_pile = self.b[max_index];
            let mut off = 1;
            while off <= max_index {
                if !gather(
                    max_index - off,
                    &mut prev_pile,
                    &mut total_count,
                    &mut total_value,
                    &mut used,
                ) {
                    break;
                }
                off += 1;
            }
            if total_count > least_count || modes.len() < max_modes {
                if modes.len() == max_modes {
                    modes.truncate(max_modes - 1);
                }
                let mut ti = 0;
                while ti < modes.len() && modes[ti].1 >= total_count {
                    ti += 1;
                }
                let peak_mean = (total_value / total_count as f64 + self.min as f64) as f32;
                modes.insert(ti, (peak_mean, total_count));
                least_count = modes.last().unwrap().1;
            }
        }
        modes
    }
}

// ------------------------------------------------------------------ DetLineFit
const K_NUM_END_POINTS: usize = 3;
const K_MIN_POINTS_FOR_ERROR_COUNT: usize = 16;
const K_MAX_REAL_DISTANCE: f64 = 2.0;

#[derive(Default, Clone)]
pub struct DetLineFit {
    pts: Vec<(ICoord, i32)>,
    distances: Vec<(f64, ICoord)>,
    square_length: f64,
}

impl DetLineFit {
    pub fn clear(&mut self) {
        self.pts.clear();
        self.distances.clear();
    }
    pub fn add(&mut self, pt: ICoord) {
        self.pts.push((pt, 0));
    }
    pub fn add_hw(&mut self, pt: ICoord, halfwidth: i32) {
        self.pts.push((pt, halfwidth));
    }
    pub fn len(&self) -> usize {
        self.pts.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pts.is_empty()
    }

    /// `Fit(skip_first, skip_last, &pt1, &pt2)`
    pub fn fit_skip(&mut self, skip_first: usize, skip_last: usize) -> (f64, ICoord, ICoord) {
        if self.pts.is_empty() {
            return (0.0, ICoord::default(), ICoord::default());
        }
        let pt_count = self.pts.len();
        let skip_first = skip_first.min(pt_count - 1);
        let end_i = (skip_first + K_NUM_END_POINTS).min(pt_count);
        let starts: Vec<ICoord> = (skip_first..end_i).map(|i| self.pts[i].0).collect();
        let skip_last = skip_last.min(pt_count - 1);
        let end_i = (pt_count as i64 - K_NUM_END_POINTS as i64 - skip_last as i64).max(0);
        let mut ends = Vec::new();
        let mut i = pt_count as i64 - 1 - skip_last as i64;
        while i >= end_i {
            ends.push(self.pts[i as usize].0);
            i -= 1;
        }
        if pt_count <= 2 {
            let p1 = starts[0];
            let p2 = if pt_count > 1 { ends[0] } else { p1 };
            return (0.0, p1, p2);
        }
        let mut best_uq = -1.0f64;
        let (mut p1, mut p2) = (ICoord::default(), ICoord::default());
        for &s in &starts {
            for &e in &ends {
                if s != e {
                    self.compute_distances(s, e);
                    let dist = self.evaluate_line_fit();
                    if dist < best_uq || best_uq < 0.0 {
                        best_uq = dist;
                        p1 = s;
                        p2 = e;
                    }
                }
            }
        }
        (
            if best_uq > 0.0 {
                best_uq.sqrt()
            } else {
                best_uq
            },
            p1,
            p2,
        )
    }
    pub fn fit(&mut self) -> (f64, ICoord, ICoord) {
        self.fit_skip(0, 0)
    }

    /// `Fit(float *m, float *c)`
    pub fn fit_mc(&mut self) -> (f64, f32, f32) {
        let (err, s, e) = self.fit_skip(0, 0);
        if e.x != s.x {
            let m = (e.y - s.y) as f32 / (e.x - s.x) as f32;
            let c = s.y as f32 - m * s.x as f32;
            (err, m, c)
        } else {
            (err, 0.0, 0.0)
        }
    }

    /// `ConstrainedFit(direction, min_dist, max_dist, debug, &line_pt)`
    pub fn constrained_fit(
        &mut self,
        direction: FCoord,
        min_dist: f64,
        max_dist: f64,
    ) -> (f64, ICoord) {
        self.distances.clear();
        self.square_length = direction.sqlength() as f64;
        for &(pt, _) in &self.pts {
            let pv = FCoord::from_i(pt);
            let d = direction.cross(pv) as f64;
            if min_dist <= d && d <= max_dist {
                self.distances.push((d, pt));
            }
        }
        if self.pts.is_empty() || self.distances.is_empty() {
            return (0.0, ICoord::default());
        }
        let mi = self.distances.len() / 2;
        super::sort::nth_element(&mut self.distances, mi, |a, b| a.0 < b.0);
        let line_pt = self.distances[mi].1;
        let dist_origin = direction.cross(FCoord::from_i(line_pt)) as f64;
        for d in &mut self.distances {
            d.0 -= dist_origin;
        }
        (self.evaluate_line_fit().sqrt(), line_pt)
    }

    /// `ConstrainedFit(double m, float *c)`
    pub fn constrained_fit_m(&mut self, m: f64) -> (f64, f32) {
        if self.pts.is_empty() {
            return (0.0, 0.0);
        }
        let cos = 1.0 / (1.0 + m * m).sqrt();
        let direction = FCoord::new(cos as f32, (m * cos) as f32);
        let (err, lp) = self.constrained_fit(direction, -(f32::MAX as f64), f32::MAX as f64);
        (err, (lp.y as f64 - lp.x as f64 * m) as f32)
    }

    pub fn sufficient_points(&self) -> bool {
        self.distances.len() >= K_MIN_POINTS_FOR_ERROR_COUNT
    }

    fn evaluate_line_fit(&mut self) -> f64 {
        let mut dist = self.upper_quartile_error();
        if self.distances.len() >= K_MIN_POINTS_FOR_ERROR_COUNT
            && dist > K_MAX_REAL_DISTANCE * K_MAX_REAL_DISTANCE
        {
            let threshold = K_MAX_REAL_DISTANCE * self.square_length.sqrt();
            dist = self.distances.iter().filter(|d| d.0 > threshold).count() as f64;
        }
        dist
    }

    fn upper_quartile_error(&mut self) -> f64 {
        let n = self.distances.len();
        if n == 0 {
            return 0.0;
        }
        for d in &mut self.distances {
            if d.0 < 0.0 {
                d.0 = -d.0;
            }
        }
        let index = 3 * n / 4;
        super::sort::nth_element(&mut self.distances, index, |a, b| a.0 < b.0);
        let dist = self.distances[index].0;
        if self.square_length > 0.0 {
            dist * dist / self.square_length
        } else {
            0.0
        }
    }

    fn compute_distances(&mut self, start: ICoord, end: ICoord) {
        self.distances.clear();
        let lv = end - start;
        self.square_length = lv.sqlength() as f64;
        let line_length = int_cast_rounded(self.square_length.sqrt());
        let (mut prev_abs_dist, mut prev_dot) = (0i32, 0i32);
        for i in 0..self.pts.len() {
            let (pt, hw) = self.pts[i];
            let pv = pt - start;
            let dot = lv.dot(pv);
            let dist = lv.cross(pv);
            let abs_dist = dist.abs();
            if abs_dist > prev_abs_dist && i > 0 {
                let separation = (dot - prev_dot).abs();
                if separation < line_length * hw || separation < line_length * self.pts[i - 1].1 {
                    continue;
                }
            }
            self.distances.push((dist as f64, pt));
            prev_abs_dist = abs_dist;
            prev_dot = dot;
        }
    }
}

// ------------------------------------------------------------------ LLSQ
#[derive(Clone, Copy, Debug, Default)]
pub struct Llsq {
    pub total_weight: f64,
    pub sigx: f64,
    pub sigy: f64,
    pub sigxx: f64,
    pub sigxy: f64,
    pub sigyy: f64,
}
impl Llsq {
    pub fn clear(&mut self) {
        *self = Llsq::default();
    }
    // Note: fusion depends on the compiler (act::Site::LlsqAdd / LlsqAddPair / LlsqRemove): arm64 clang fuses
    // `add` into fmadd, arm64 GCC does not (SLP); the opposite for `remove`; x86-64-v3 GCC fuses only the
    // sigxy/sigyy pair of `add` (one 2-wide vfmadd) and all of `remove`.
    pub fn add(&mut self, x: f64, y: f64) {
        use crate::act::{
            Site::{LlsqAdd, LlsqAddPair},
            mul_add_at_f64 as fma,
        };
        self.total_weight += 1.0;
        self.sigx += x;
        self.sigy += y;
        self.sigxx = fma(LlsqAdd, self.sigxx, x, x);
        self.sigxy = fma(LlsqAddPair, self.sigxy, x, y);
        self.sigyy = fma(LlsqAddPair, self.sigyy, y, y);
    }
    pub fn add_w(&mut self, x: f64, y: f64, w: f64) {
        use crate::act::{
            Site::{LlsqAdd, LlsqAddPair},
            mul_add_at_f64 as fma,
        };
        self.total_weight += w;
        self.sigx = fma(LlsqAdd, self.sigx, x, w);
        self.sigy = fma(LlsqAdd, self.sigy, y, w);
        self.sigxx = fma(LlsqAdd, self.sigxx, x * x, w);
        self.sigxy = fma(LlsqAddPair, self.sigxy, x * y, w);
        self.sigyy = fma(LlsqAddPair, self.sigyy, y * y, w);
    }
    pub fn add_llsq(&mut self, o: &Llsq) {
        self.total_weight += o.total_weight;
        self.sigx += o.sigx;
        self.sigy += o.sigy;
        self.sigxx += o.sigxx;
        self.sigxy += o.sigxy;
        self.sigyy += o.sigyy;
    }
    pub fn remove(&mut self, x: f64, y: f64) {
        self.total_weight -= 1.0;
        self.sigx -= x;
        self.sigy -= y;
        use crate::act::{Site::LlsqRemove, mul_add_at_f64 as fma};
        self.sigxx = fma(LlsqRemove, self.sigxx, -x, x);
        self.sigxy = fma(LlsqRemove, self.sigxy, -x, y);
        self.sigyy = fma(LlsqRemove, self.sigyy, -y, y);
    }
    pub fn count(&self) -> i32 {
        (self.total_weight + 0.5) as i32
    }
    pub fn covariance(&self) -> f64 {
        if self.total_weight > 0.0 {
            (self.sigxy - self.sigx * self.sigy / self.total_weight) / self.total_weight
        } else {
            0.0
        }
    }
    pub fn x_variance(&self) -> f64 {
        if self.total_weight > 0.0 {
            (self.sigxx - self.sigx * self.sigx / self.total_weight) / self.total_weight
        } else {
            0.0
        }
    }
    pub fn y_variance(&self) -> f64 {
        if self.total_weight > 0.0 {
            (self.sigyy - self.sigy * self.sigy / self.total_weight) / self.total_weight
        } else {
            0.0
        }
    }
    pub fn m(&self) -> f64 {
        let covar = self.covariance();
        let x_var = self.x_variance();
        if x_var != 0.0 { covar / x_var } else { 0.0 }
    }
    pub fn c(&self, m: f64) -> f64 {
        if self.total_weight > 0.0 {
            (-m).fma_c(self.sigx, self.sigy) / self.total_weight
        } else {
            0.0
        }
    }
    pub fn rms(&self, m: f64, c: f64) -> f64 {
        if self.total_weight > 0.0 {
            let t1 = 2.0 * c.fma_c(self.sigx, -self.sigxy);
            let t2 = m.fma_c(m.fma_c(self.sigxx, t1), self.sigyy);
            let t3 = self.total_weight.fma_c(c, self.sigy * -2.0);
            let e = c.fma_c(t3, t2);
            if e >= 0.0 {
                (e / self.total_weight).sqrt()
            } else {
                0.0
            }
        } else {
            0.0
        }
    }
    pub fn pearson(&self) -> f64 {
        let covar = self.covariance();
        if covar != 0.0 {
            let vp = self.x_variance() * self.y_variance();
            if vp > 0.0 {
                return covar / vp.sqrt();
            }
        }
        0.0
    }
    pub fn mean_point(&self) -> FCoord {
        if self.total_weight > 0.0 {
            FCoord::new(
                (self.sigx / self.total_weight) as f32,
                (self.sigy / self.total_weight) as f32,
            )
        } else {
            FCoord::new(0.0, 0.0)
        }
    }
    pub fn rms_orth(&self, dir: FCoord) -> f64 {
        let mut v = dir.perp();
        v.normalise();
        let (vx, vy) = (v.x as f64, v.y as f64);
        (self.x_variance() * vx * vx
            + 2.0 * self.covariance() * vx * vy
            + self.y_variance() * vy * vy)
            .sqrt()
    }
    pub fn vector_fit(&self) -> FCoord {
        let x_var = self.x_variance();
        let y_var = self.y_variance();
        let covar = self.covariance();
        let theta = 0.5 * (2.0 * covar).atan2(x_var - y_var);
        FCoord::new(theta.cos() as f32, theta.sin() as f32)
    }
}

// ------------------------------------------------------------------ QSPLINE / QLSQ
#[derive(Clone, Copy, Debug, Default)]
pub struct Quad {
    pub a: f64,
    pub b: f32,
    pub c: f32,
}

impl Quad {
    pub fn new(a: f64, b: f32, c: f32) -> Quad {
        Quad { a, b, c }
    }
    #[inline]
    /// `(a * x + b) * x + c` (clang: two fmadd, double)
    pub fn y(&self, x: f32) -> f32 {
        self.a
            .fma_c(x as f64, self.b as f64)
            .fma_c(x as f64, self.c as f64) as f32
    }
    /// `QUAD_COEFFS::move`: `c - b * p` in float (fmsub), then `+ a*p*p` (fmadd) and `+ q` in double;
    /// `b - 2*a*p` fmadd (per disassembly).
    pub fn move_by(&mut self, v: ICoord) {
        let pi = v.x as i16;
        let p = pi as f64;
        let q = v.y as i16 as f64;
        let t = (-self.b).fma_c(pi as f32, self.c);
        self.c = ((self.a * p).fma_c(p, t as f64) + q) as f32;
        self.b = (self.a * -2.0).fma_c(p, self.b as f64) as f32;
    }
}

#[derive(Clone, Debug)]
pub struct QSpline {
    pub xcoords: Vec<i32>,
    pub quads: Vec<Quad>,
}

impl Default for QSpline {
    fn default() -> QSpline {
        QSpline {
            xcoords: vec![0],
            quads: vec![],
        }
    }
}

/// QLSQ (quadratic least squares); `long double` is double on arm64 macOS.
#[derive(Default, Clone, Copy)]
pub struct Qlsq {
    pub n: i32,
    sigx: f64,
    sigy: f64,
    sigxx: f64,
    sigxy: f64,
    sigxxx: f64,
    sigxxy: f64,
    sigxxxx: f64,
}

impl Qlsq {
    pub fn add(&mut self, x: f64, y: f64) {
        self.n += 1;
        self.sigx += x;
        self.sigy += y;
        self.sigxx += x * x;
        self.sigxy += x * y;
        self.sigxxx += x * x * x;
        self.sigxxy += x * x * y;
        self.sigxxxx += x * x * x * x;
    }
    /// `QLSQ::fit` -> (a, b, c)
    pub fn fit(&self, degree: i32) -> (f64, f64, f64) {
        const K_MIN_VARIANCE: f64 = 1.0 / 1024.0;
        let n = self.n as f64;
        let x_variance = self.sigxx * n - self.sigx * self.sigx;
        if x_variance < K_MIN_VARIANCE * n * n || degree < 1 || self.n < 2 {
            let c = if self.n >= 1 && degree >= 0 {
                self.sigy / n
            } else {
                0.0
            };
            return (0.0, 0.0, c);
        }
        let mut top96 = 0.0;
        let mut bottom96 = 0.0;
        let cubevar = self.sigxxx * n - self.sigxx * self.sigx;
        let covariance = self.sigxy * n - self.sigx * self.sigy;
        if self.n >= 4 && degree >= 2 {
            top96 = cubevar * covariance;
            top96 += x_variance * (self.sigxx * self.sigy - self.sigxxy * n);
            bottom96 = cubevar * cubevar;
            bottom96 -= x_variance * (self.sigxxxx * n - self.sigxx * self.sigxx);
        }
        let (a, b);
        if bottom96 >= K_MIN_VARIANCE * n * n * n * n {
            a = top96 / bottom96;
            top96 = covariance - cubevar * a;
            b = top96 / x_variance;
        } else {
            a = 0.0;
            b = covariance / x_variance;
        }
        let c = (self.sigy - a * self.sigxx - b * self.sigx) / n;
        (a, b, c)
    }
}

impl QSpline {
    /// `QSPLINE(count, xstarts, coeffs)`
    pub fn from_coeffs(xstarts: &[i32], coeffs: &[(f64, f64, f64)]) -> QSpline {
        QSpline {
            xcoords: xstarts[..=coeffs.len()].to_vec(),
            quads: coeffs
                .iter()
                .map(|&(a, b, c)| Quad::new(a, b as f32, c as f32))
                .collect(),
        }
    }
    /// Point-fitting constructor.
    pub fn fit(
        xstarts: &[i32],
        segcount: usize,
        xpts: &[i32],
        ypts: &[i32],
        pointcount: usize,
        degree: i32,
    ) -> QSpline {
        let xcoords = xstarts[..=segcount].to_vec();
        let mut ptcounts = vec![0usize; segcount + 1];
        let mut segment = 0usize;
        for &xp in &xpts[..pointcount] {
            while segment < segcount && xp >= xstarts[segment] {
                segment += 1;
                ptcounts[segment] = ptcounts[segment - 1];
            }
            ptcounts[segment] += 1;
        }
        while segment < segcount {
            segment += 1;
            ptcounts[segment] = ptcounts[segment - 1];
        }
        let mut quads = Vec::with_capacity(segcount);
        for seg in 0..segcount {
            let mut q = Qlsq::default();
            let mut pi = ptcounts[seg];
            if pi > 0 && xpts[pi] != xpts[pi - 1] && xpts[pi] != xstarts[seg] {
                let y = ypts[pi - 1]
                    + (ypts[pi] - ypts[pi - 1]) * (xstarts[seg] - xpts[pi - 1])
                        / (xpts[pi] - xpts[pi - 1]);
                q.add(xstarts[seg] as f64, y as f64);
            }
            while pi < ptcounts[seg + 1] {
                q.add(xpts[pi] as f64, ypts[pi] as f64);
                pi += 1;
            }
            if pi > 0 && pi < pointcount && xpts[pi] != xstarts[seg + 1] {
                let y = ypts[pi - 1]
                    + (ypts[pi] - ypts[pi - 1]) * (xstarts[seg + 1] - xpts[pi - 1])
                        / (xpts[pi] - xpts[pi - 1]);
                q.add(xstarts[seg + 1] as f64, y as f64);
            }
            let (a, b, c) = q.fit(degree);
            quads.push(Quad::new(a, b as f32, c as f32));
        }
        QSpline { xcoords, quads }
    }

    pub fn segments(&self) -> usize {
        self.quads.len()
    }

    pub fn spline_index(&self, x: f64) -> usize {
        let (mut bottom, mut top) = (0usize, self.segments());
        while top - bottom > 1 {
            let index = (top + bottom) / 2;
            if x >= self.xcoords[index] as f64 {
                bottom = index;
            } else {
                top = index;
            }
        }
        bottom
    }

    pub fn y(&self, x: f64) -> f64 {
        self.quads[self.spline_index(x)].y(x as f32) as f64
    }

    pub fn step(&self, x1: f64, x2: f64) -> f64 {
        let mut i1 = self.spline_index(x1);
        let i2 = self.spline_index(x2);
        let mut total = 0.0f64;
        while i1 < i2 {
            let xc = self.xcoords[i1 + 1] as f32;
            total += self.quads[i1 + 1].y(xc) as f64;
            total -= self.quads[i1].y(xc) as f64;
            i1 += 1;
        }
        total
    }

    pub fn move_by(&mut self, v: ICoord) {
        let xs = v.x as i16 as i32;
        for s in 0..self.segments() {
            self.xcoords[s] += xs;
            self.quads[s].move_by(v);
        }
        let n = self.segments();
        self.xcoords[n] += xs;
    }

    pub fn extrapolate(&mut self, gradient: f64, xmin: i32, xmax: i32) {
        let segs = self.segments();
        let mut inc = if xmin < self.xcoords[0] { 1 } else { 0 };
        if xmax > self.xcoords[segs] {
            inc += 1;
        }
        if inc == 0 {
            return;
        }
        let mut xs = Vec::with_capacity(segs + 1 + inc);
        let mut qs = Vec::with_capacity(segs + inc);
        if xmin < self.xcoords[0] {
            xs.push(xmin);
            let b = gradient as f32;
            // `y(x) - b * x`: b*x is a float product (int -> float), the subtraction is in float (disassembly)
            let c = self.y(self.xcoords[0] as f64) as f32 - b * self.xcoords[0] as f32;
            qs.push(Quad { a: 0.0, b, c });
        }
        for s in 0..segs {
            xs.push(self.xcoords[s]);
            qs.push(self.quads[s]);
        }
        xs.push(self.xcoords[segs]);
        if xmax > self.xcoords[segs] {
            let b = gradient as f32;
            // `y(x) - b * x`: b*x is a float product (int -> float), the subtraction is in float (disassembly)
            let c = self.y(self.xcoords[segs] as f64) as f32 - b * self.xcoords[segs] as f32;
            qs.push(Quad { a: 0.0, b, c });
            xs.push(xmax + 1);
        }
        self.xcoords = xs;
        self.quads = qs;
    }
}
