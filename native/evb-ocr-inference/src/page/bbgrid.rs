// Derived from Tesseract OCR 5.5.3, with its 5.5.4 changes (https://github.com/tesseract-ocr/tesseract),
// Apache License, Version 2.0: src/textord/bbgrid.cpp, src/textord/bbgrid.h
//   (C) Copyright 2007, Google Inc.
// Translated to Rust and modified by the tesseroxide Authors. See NOTICE, section 1.

//! bbgrid.h/.cpp port: GridBase, IntGrid, BBGrid (CLIST per cell, `SortByBoxLeft` sorted insert) and
//! GridSearch (full, radius, side, vertical, rectangle searches; `RemoveBBox` / `RepositionIterator`).
//!
//! Grid items are identifiers (u32: BLOBNBOX, ColPartition, TabVector ...); boxes are given by the caller
//! through an accessor (since an item's box can change during a search, it is read every time as in
//! Tesseract).
#![allow(dead_code)]

use super::elist::{CLinks, EIt, ListId, NIL};
use super::geom::{FCoord, ICoord, TBox};
use super::outline::Bitmap;

#[derive(Clone, Debug, Default)]
pub struct GridBase {
    pub gridsize: i32,
    pub gridwidth: i32,
    pub gridheight: i32,
    pub gridbuckets: i32,
    pub bleft: ICoord,
    pub tright: ICoord,
}

impl GridBase {
    pub fn new(gridsize: i32, bleft: ICoord, tright: ICoord) -> GridBase {
        let mut g = GridBase::default();
        g.init(gridsize, bleft, tright);
        g
    }
    pub fn init(&mut self, gridsize: i32, bleft: ICoord, tright: ICoord) {
        self.gridsize = if gridsize > 0 { gridsize } else { 1 };
        self.bleft = bleft;
        self.tright = tright;
        self.gridwidth = (tright.x - bleft.x + self.gridsize - 1) / self.gridsize;
        self.gridheight = (tright.y - bleft.y + self.gridsize - 1) / self.gridsize;
        self.gridbuckets = self.gridwidth * self.gridheight;
    }
    #[inline]
    pub fn grid_coords(&self, x: i32, y: i32) -> (i32, i32) {
        let gx = (x - self.bleft.x) / self.gridsize;
        let gy = (y - self.bleft.y) / self.gridsize;
        self.clip_grid_coords(gx, gy)
    }
    #[inline]
    pub fn clip_grid_coords(&self, x: i32, y: i32) -> (i32, i32) {
        (
            x.clamp(0, self.gridwidth - 1),
            y.clamp(0, self.gridheight - 1),
        )
    }
}

/// IntGrid
#[derive(Clone, Debug, Default)]
pub struct IntGrid {
    pub base: GridBase,
    pub grid: Vec<i32>,
}

impl IntGrid {
    pub fn new(gridsize: i32, bleft: ICoord, tright: ICoord) -> IntGrid {
        let base = GridBase::new(gridsize, bleft, tright);
        let n = base.gridbuckets.max(0) as usize;
        IntGrid {
            base,
            grid: vec![0; n],
        }
    }
    pub fn clear(&mut self) {
        self.grid.iter_mut().for_each(|v| *v = 0);
    }
    pub fn cell(&self, gx: i32, gy: i32) -> i32 {
        let (x, y) = self.base.clip_grid_coords(gx, gy);
        self.grid[(y * self.base.gridwidth + x) as usize]
    }
    pub fn set_cell(&mut self, gx: i32, gy: i32, v: i32) {
        let w = self.base.gridwidth;
        self.grid[(gy * w + gx) as usize] = v;
    }
    /// `IntGrid::Rotate`
    pub fn rotate(&mut self, rotation: FCoord) {
        let old_bleft = self.base.bleft;
        let old_width = self.base.gridwidth;
        let old_height = self.base.gridheight;
        let mut bx = TBox::from_pts(self.base.bleft, self.base.tright);
        bx.rotate(rotation);
        let old = std::mem::take(&mut self.grid);
        let gs = self.base.gridsize;
        self.base.init(gs, bx.botleft(), bx.topright());
        self.grid = vec![0; self.base.gridbuckets.max(0) as usize];
        let mut oldi = 0usize;
        let x_step = FCoord::new(rotation.x * gs as f32, rotation.y * gs as f32);
        for oldy in 0..old_height {
            let mut line_pos = FCoord::new(old_bleft.x as f32, (old_bleft.y + gs * oldy) as f32);
            line_pos.rotate(rotation);
            for _ in 0..old_width {
                let (gx, gy) = self.base.grid_coords(
                    (line_pos.x as f64 + 0.5) as i32,
                    (line_pos.y as f64 + 0.5) as i32,
                );
                let w = self.base.gridwidth;
                self.grid[(gy * w + gx) as usize] = old[oldi];
                line_pos = line_pos + x_step;
                oldi += 1;
            }
        }
    }
    /// `NeighbourhoodSum`
    pub fn neighbourhood_sum(&self) -> IntGrid {
        let mut s = IntGrid::new(self.base.gridsize, self.base.bleft, self.base.tright);
        for y in 0..self.base.gridheight {
            for x in 0..self.base.gridwidth {
                let mut c = 0;
                for yo in -1..=1 {
                    for xo in -1..=1 {
                        let (gx, gy) = self.base.clip_grid_coords(x + xo, y + yo);
                        c += self.cell(gx, gy);
                    }
                }
                if self.cell(x, y) > 1 {
                    s.set_cell(x, y, c);
                }
            }
        }
        s
    }
    /// `RectMostlyOverThreshold`
    pub fn rect_mostly_over_threshold(&self, rect: &TBox, threshold: i32) -> bool {
        let (min_x, min_y) = self.base.grid_coords(rect.l, rect.b);
        let (max_x, max_y) = self.base.grid_coords(rect.r, rect.t);
        let gs = self.base.gridsize;
        let mut total = 0;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                if self.cell(x, y) > threshold {
                    let mut cb = TBox::new(x * gs, y * gs, (x + 1) * gs, (y + 1) * gs);
                    cb.intersect_with(rect);
                    total += cb.area();
                }
            }
        }
        total * 2 > rect.area()
    }
    /// `AnyZeroInRect`
    pub fn any_zero_in_rect(&self, rect: &TBox) -> bool {
        let (min_x, min_y) = self.base.grid_coords(rect.l, rect.b);
        let (max_x, max_y) = self.base.grid_coords(rect.r, rect.t);
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                if self.cell(x, y) == 0 {
                    return true;
                }
            }
        }
        false
    }
    /// `ThresholdToPix` (page-sized, rows from the top)
    /// [`IntGrid::threshold_to_pix`] as a packed image.
    pub fn threshold_to_bits(&self, threshold: i32) -> super::pbits::PBits {
        let b = &self.base;
        let (w, h) = (b.tright.x - b.bleft.x, b.tright.y - b.bleft.y);
        let mut pix = super::pbits::PBits::new(w, h);
        let cs = b.gridsize;
        for y in 0..b.gridheight {
            for x in 0..b.gridwidth {
                if self.cell(x, y) > threshold
                    && self.cell(x - 1, y) > 0
                    && self.cell(x + 1, y) > 0
                    && self.cell(x, y - 1) > 0
                    && self.cell(x, y + 1) > 0
                {
                    // pixRasterop(pix, x*cs, tright.y - (y+1)*cs, cs, cs, PIX_SET): clipped to the image
                    pix.set_in_rect(&super::lept::LBox::new(
                        x * cs,
                        b.tright.y - (y + 1) * cs,
                        cs,
                        cs,
                    ));
                }
            }
        }
        pix
    }

    pub fn threshold_to_pix(&self, threshold: i32) -> Bitmap {
        let b = &self.base;
        let (w, h) = (b.tright.x - b.bleft.x, b.tright.y - b.bleft.y);
        let mut pix = Bitmap::new(w, h);
        let cs = b.gridsize;
        for y in 0..b.gridheight {
            for x in 0..b.gridwidth {
                if self.cell(x, y) > threshold
                    && self.cell(x - 1, y) > 0
                    && self.cell(x + 1, y) > 0
                    && self.cell(x, y - 1) > 0
                    && self.cell(x, y + 1) > 0
                {
                    // pixRasterop(pix, x*cs, tright.y - (y+1)*cs, cs, cs, PIX_SET): clipped to the image
                    let (x0, y0) = (x * cs, b.tright.y - (y + 1) * cs);
                    for yy in y0.max(0)..(y0 + cs).min(h) {
                        for xx in x0.max(0)..(x0 + cs).min(w) {
                            pix.set(xx, yy, true);
                        }
                    }
                }
            }
        }
        pix
    }
}

/// `BBGrid<BBC>`: identity cons list per cell.
#[derive(Clone, Debug, Default)]
pub struct BBGrid {
    pub base: GridBase,
    pub cl: CLinks,
    pub cells: Vec<ListId>,
}

/// `SortByBoxLeft`
pub fn sort_by_box_left(a: &TBox, b: &TBox) -> i32 {
    let mut r = a.l - b.l;
    if r != 0 {
        return r;
    }
    r = a.r - b.r;
    if r != 0 {
        return r;
    }
    r = a.b - b.b;
    if r != 0 {
        return r;
    }
    a.t - b.t
}
/// `SortRightToLeft`
pub fn sort_right_to_left(a: &TBox, b: &TBox) -> i32 {
    let mut r = b.r - a.r;
    if r != 0 {
        return r;
    }
    r = b.l - a.l;
    if r != 0 {
        return r;
    }
    r = a.b - b.b;
    if r != 0 {
        return r;
    }
    a.t - b.t
}
/// `SortByBoxBottom`
pub fn sort_by_box_bottom(a: &TBox, b: &TBox) -> i32 {
    let mut r = a.b - b.b;
    if r != 0 {
        return r;
    }
    r = a.t - b.t;
    if r != 0 {
        return r;
    }
    r = a.l - b.l;
    if r != 0 {
        return r;
    }
    a.r - b.r
}

impl BBGrid {
    pub fn new(gridsize: i32, bleft: ICoord, tright: ICoord) -> BBGrid {
        let mut g = BBGrid {
            base: GridBase::default(),
            cl: CLinks::new(),
            cells: Vec::new(),
        };
        g.init(gridsize, bleft, tright);
        g
    }
    pub fn init(&mut self, gridsize: i32, bleft: ICoord, tright: ICoord) {
        self.base.init(gridsize, bleft, tright);
        self.cl = CLinks::new();
        self.cells = (0..self.base.gridbuckets.max(0))
            .map(|_| self.cl.new_list())
            .collect();
    }
    pub fn gridsize(&self) -> i32 {
        self.base.gridsize
    }
    pub fn gridwidth(&self) -> i32 {
        self.base.gridwidth
    }
    pub fn gridheight(&self) -> i32 {
        self.base.gridheight
    }
    pub fn bleft(&self) -> ICoord {
        self.base.bleft
    }
    pub fn tright(&self) -> ICoord {
        self.base.tright
    }
    pub fn grid_coords(&self, x: i32, y: i32) -> (i32, i32) {
        self.base.grid_coords(x, y)
    }
    /// `Clear` (shallow)
    pub fn clear(&mut self) {
        for i in 0..self.cells.len() {
            let l = self.cells[i];
            self.cl.clear(l);
        }
    }
    /// `InsertBBox`
    pub fn insert_bbox(
        &mut self,
        h_spread: bool,
        v_spread: bool,
        id: u32,
        bx: &impl Fn(u32) -> TBox,
    ) {
        let b = bx(id);
        let (sx, sy) = self.base.grid_coords(b.l, b.b);
        let (mut ex, mut ey) = self.base.grid_coords(b.r, b.t);
        if !h_spread {
            ex = sx;
        }
        if !v_spread {
            ey = sy;
        }
        for y in sy..=ey {
            for x in sx..=ex {
                let l = self.cells[(y * self.base.gridwidth + x) as usize];
                self.cl
                    .add_sorted(l, |a, c| sort_by_box_left(&bx(a), &bx(c)), true, id);
            }
        }
    }
    /// `InsertPixPtBBox`: `pix` is a cell bitmap (not top-down; row 0 = bottom-most cell `bottom`)
    pub fn insert_pix_pt_bbox(
        &mut self,
        left: i32,
        bottom: i32,
        pix: &Bitmap,
        id: u32,
        bx: &impl Fn(u32) -> TBox,
    ) {
        for y in 0..pix.h {
            for x in 0..pix.w {
                if pix.get(x, y) {
                    let l = self.cells[((bottom + y) * self.base.gridwidth + x + left) as usize];
                    self.cl
                        .add_sorted(l, |a, c| sort_by_box_left(&bx(a), &bx(c)), true, id);
                }
            }
        }
    }
    /// `RemoveBBox`
    pub fn remove_bbox(&mut self, id: u32, bx: &impl Fn(u32) -> TBox) {
        let b = bx(id);
        let (sx, sy) = self.base.grid_coords(b.l, b.b);
        let (ex, ey) = self.base.grid_coords(b.r, b.t);
        for y in sy..=ey {
            for x in sx..=ex {
                let l = self.cells[(y * self.base.gridwidth + x) as usize];
                let mut it = self.cl.it(l);
                it.mark_cycle_pt();
                while !it.cycled_list(&self.cl.l) {
                    if self.cl.it_data(&it) == id {
                        self.cl.extract(&mut it);
                    }
                    it.forward(&self.cl.l);
                }
            }
        }
    }
    /// `RectangleEmpty`
    pub fn rectangle_empty(&self, rect: &TBox, bx: &impl Fn(u32) -> TBox) -> bool {
        let mut s = GridSearch::new();
        s.start_rect_search(self, rect);
        s.next_rect_search(self, bx) == NIL
    }
    /// `CountCellElements`
    pub fn count_cell_elements(&self) -> IntGrid {
        let mut ig = IntGrid::new(self.base.gridsize, self.base.bleft, self.base.tright);
        for y in 0..self.base.gridheight {
            for x in 0..self.base.gridwidth {
                let n = self
                    .cl
                    .length(self.cells[(y * self.base.gridwidth + x) as usize]);
                ig.set_cell(x, y, n);
            }
        }
        ig
    }
    /// Identifiers in the cell
    pub fn cell_items(&self, gx: i32, gy: i32) -> Vec<u32> {
        self.cl
            .items(self.cells[(gy * self.base.gridwidth + gx) as usize])
    }
}

/// GridSearch state machine
#[derive(Clone, Debug)]
pub struct GridSearch {
    x_origin: i32,
    y_origin: i32,
    max_radius: i32,
    radius: i32,
    rad_index: i32,
    rad_dir: i32,
    rect: TBox,
    x: i32,
    y: i32,
    unique_mode: bool,
    pub previous_return: u32,
    next_return: u32,
    it: EIt,
    cell: ListId,
    returns: IdSet,
}

/// Multiplicative (Fx-style) hasher for element ids: the set is only used for membership
/// (`unique_mode`), so the hash function does not affect results.
#[derive(Default, Clone, Copy)]
pub struct IdHasher(u64);
impl std::hash::Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64)
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}
/// Set of element ids with [`IdHasher`]
pub type IdSet = std::collections::HashSet<u32, std::hash::BuildHasherDefault<IdHasher>>;

impl Default for GridSearch {
    fn default() -> Self {
        GridSearch::new()
    }
}

/// C_OUTLINE::chain_step (direction 0..3)
const CHAIN_STEP: [ICoord; 4] = [
    ICoord::new(-1, 0),
    ICoord::new(0, -1),
    ICoord::new(1, 0),
    ICoord::new(0, 1),
];

impl GridSearch {
    pub fn new() -> GridSearch {
        GridSearch {
            x_origin: 0,
            y_origin: 0,
            max_radius: 0,
            radius: 0,
            rad_index: 0,
            rad_dir: 0,
            rect: TBox::NULL,
            x: 0,
            y: 0,
            unique_mode: false,
            previous_return: NIL,
            next_return: NIL,
            it: EIt::dangling(),
            cell: NIL,
            returns: IdSet::default(),
        }
    }
    pub fn grid_x(&self) -> i32 {
        self.x
    }
    pub fn grid_y(&self) -> i32 {
        self.y
    }
    pub fn set_unique_mode(&mut self, m: bool) {
        self.unique_mode = m;
    }

    /// `ReturnedSeedElement`
    pub fn returned_seed_element(&self, g: &BBGrid, bx: &impl Fn(u32) -> TBox) -> bool {
        let b = bx(self.previous_return);
        let (gx, gy) = g.grid_coords((b.l + b.r) / 2, (b.t + b.b) / 2);
        self.x == gx && self.y == gy
    }

    fn set_iterator(&mut self, g: &BBGrid) {
        self.cell = g.cells[(self.y * g.base.gridwidth + self.x) as usize];
        self.it = g.cl.it(self.cell);
        self.it.mark_cycle_pt();
    }
    fn common_start(&mut self, g: &BBGrid, x: i32, y: i32) {
        let (ox, oy) = g.grid_coords(x, y);
        self.x_origin = ox;
        self.y_origin = oy;
        self.x = ox;
        self.y = oy;
        self.set_iterator(g);
        self.previous_return = NIL;
        self.next_return = if self.it.empty(&g.cl.l) {
            NIL
        } else {
            g.cl.it_data(&self.it)
        };
        self.returns.clear();
    }
    fn common_next(&mut self, g: &BBGrid) -> u32 {
        self.previous_return = g.cl.it_data(&self.it);
        self.it.forward(&g.cl.l);
        self.next_return = if self.it.cycled_list(&g.cl.l) {
            NIL
        } else {
            g.cl.it_data(&self.it)
        };
        self.previous_return
    }
    fn common_end(&mut self) -> u32 {
        self.previous_return = NIL;
        self.next_return = NIL;
        NIL
    }

    pub fn start_full_search(&mut self, g: &BBGrid) {
        self.common_start(g, g.base.bleft.x, g.base.tright.y);
    }
    pub fn next_full_search(&mut self, g: &BBGrid, bx: &impl Fn(u32) -> TBox) -> u32 {
        loop {
            while self.it.cycled_list(&g.cl.l) {
                self.x += 1;
                if self.x >= g.base.gridwidth {
                    self.y -= 1;
                    if self.y < 0 {
                        return self.common_end();
                    }
                    self.x = 0;
                }
                self.set_iterator(g);
            }
            self.common_next(g);
            let b = bx(self.previous_return);
            let (x, y) = g.grid_coords(b.l, b.b);
            if x == self.x && y == self.y {
                return self.previous_return;
            }
        }
    }

    pub fn start_rad_search(&mut self, g: &BBGrid, x: i32, y: i32, max_radius: i32) {
        self.max_radius = max_radius;
        self.radius = 0;
        self.rad_index = 0;
        self.rad_dir = 3;
        self.common_start(g, x, y);
    }
    pub fn next_rad_search(&mut self, g: &BBGrid) -> u32 {
        loop {
            while self.it.cycled_list(&g.cl.l) {
                self.rad_index += 1;
                if self.rad_index >= self.radius {
                    self.rad_dir += 1;
                    self.rad_index = 0;
                    if self.rad_dir >= 4 {
                        self.radius += 1;
                        if self.radius > self.max_radius {
                            return self.common_end();
                        }
                        self.rad_dir = 0;
                    }
                }
                let s1 = CHAIN_STEP[(self.rad_dir & 3) as usize];
                let s2 = CHAIN_STEP[((self.rad_dir + 1) & 3) as usize];
                let k = self.radius - self.rad_index;
                let off = ICoord::new(
                    s1.x * k + s2.x * self.rad_index,
                    s1.y * k + s2.y * self.rad_index,
                );
                self.x = self.x_origin + off.x;
                self.y = self.y_origin + off.y;
                if self.x >= 0
                    && self.x < g.base.gridwidth
                    && self.y >= 0
                    && self.y < g.base.gridheight
                {
                    self.set_iterator(g);
                }
            }
            self.common_next(g);
            if !self.unique_mode || self.returns.insert(self.previous_return) {
                return self.previous_return;
            }
        }
    }

    pub fn start_side_search(&mut self, g: &BBGrid, x: i32, ymin: i32, ymax: i32) {
        self.radius = ((ymax - ymin) * 2 + g.base.gridsize - 1) / g.base.gridsize;
        self.rad_index = 0;
        self.common_start(g, x, ymax);
    }
    pub fn next_side_search(&mut self, g: &BBGrid, right_to_left: bool) -> u32 {
        loop {
            while self.it.cycled_list(&g.cl.l) {
                self.rad_index += 1;
                if self.rad_index > self.radius {
                    if right_to_left {
                        self.x -= 1;
                    } else {
                        self.x += 1;
                    }
                    self.rad_index = 0;
                    if self.x < 0 || self.x >= g.base.gridwidth {
                        return self.common_end();
                    }
                }
                self.y = self.y_origin - self.rad_index;
                if self.y >= 0 && self.y < g.base.gridheight {
                    self.set_iterator(g);
                }
            }
            self.common_next(g);
            if !self.unique_mode || self.returns.insert(self.previous_return) {
                return self.previous_return;
            }
        }
    }

    pub fn start_vertical_search(&mut self, g: &BBGrid, xmin: i32, xmax: i32, y: i32) {
        self.radius = (xmax - xmin + g.base.gridsize - 1) / g.base.gridsize;
        self.rad_index = 0;
        self.common_start(g, xmin, y);
    }
    pub fn next_vertical_search(&mut self, g: &BBGrid, top_to_bottom: bool) -> u32 {
        loop {
            while self.it.cycled_list(&g.cl.l) {
                self.rad_index += 1;
                if self.rad_index > self.radius {
                    if top_to_bottom {
                        self.y -= 1;
                    } else {
                        self.y += 1;
                    }
                    self.rad_index = 0;
                    if self.y < 0 || self.y >= g.base.gridheight {
                        return self.common_end();
                    }
                }
                self.x = self.x_origin + self.rad_index;
                if self.x >= 0 && self.x < g.base.gridwidth {
                    self.set_iterator(g);
                }
            }
            self.common_next(g);
            if !self.unique_mode || self.returns.insert(self.previous_return) {
                return self.previous_return;
            }
        }
    }

    pub fn start_rect_search(&mut self, g: &BBGrid, rect: &TBox) {
        self.rect = *rect;
        self.common_start(g, rect.l, rect.t);
        let (mr, yo) = g.grid_coords(rect.r, rect.b);
        self.max_radius = mr;
        self.y_origin = yo;
    }
    pub fn next_rect_search(&mut self, g: &BBGrid, bx: &impl Fn(u32) -> TBox) -> u32 {
        loop {
            while self.it.cycled_list(&g.cl.l) {
                self.x += 1;
                if self.x > self.max_radius {
                    self.y -= 1;
                    self.x = self.x_origin;
                    if self.y < self.y_origin {
                        return self.common_end();
                    }
                }
                self.set_iterator(g);
            }
            self.common_next(g);
            if !self.rect.overlap(&bx(self.previous_return)) {
                continue;
            }
            if !self.unique_mode || self.returns.insert(self.previous_return) {
                return self.previous_return;
            }
        }
    }

    /// `RemoveBBox`: removes the last returned item from the grid and fixes up the iterator.
    pub fn remove_bbox(&mut self, g: &mut BBGrid, bx: &impl Fn(u32) -> TBox) {
        if self.previous_return == NIL {
            return;
        }
        let mut prev_data = NIL;
        let mut new_previous_return = NIL;
        self.it.move_to_first(&g.cl.l);
        self.it.mark_cycle_pt();
        while !self.it.cycled_list(&g.cl.l) {
            if g.cl.it_data(&self.it) == self.previous_return {
                new_previous_return = prev_data;
                g.cl.extract(&mut self.it);
                self.it.forward(&g.cl.l);
                self.next_return = if self.it.cycled_list(&g.cl.l) {
                    NIL
                } else {
                    g.cl.it_data(&self.it)
                };
            } else {
                prev_data = g.cl.it_data(&self.it);
                self.it.forward(&g.cl.l);
            }
        }
        let pr = self.previous_return;
        g.remove_bbox(pr, bx);
        self.previous_return = new_previous_return;
        self.reposition_iterator(g);
    }

    /// `RepositionIterator`
    pub fn reposition_iterator(&mut self, g: &BBGrid) {
        self.returns.clear();
        self.it.move_to_first(&g.cl.l);
        if !self.it.empty(&g.cl.l) && g.cl.it_data(&self.it) == self.next_return {
            self.it.mark_cycle_pt();
            return;
        }
        self.it.mark_cycle_pt();
        while !self.it.cycled_list(&g.cl.l) {
            let d = g.cl.it_data(&self.it);
            let rel = self.it.data_relative(&g.cl.l, 1);
            if d == self.previous_return || g.cl.data[rel as usize] == self.next_return {
                self.common_next(g);
                return;
            }
            self.it.forward(&g.cl.l);
        }
        self.previous_return = NIL;
        self.next_return = NIL;
    }
}
