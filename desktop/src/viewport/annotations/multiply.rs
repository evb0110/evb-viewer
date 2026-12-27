//! Unsaved highlights. A saved one multiplies the page under it, and GPUI only paints over what it has:
//! the view multiplies them into its own copy of each page picture they touch.

use super::*;
use crate::viewport::Frame as Painted;
use gpui::RenderImage;
use std::sync::Arc;

/// How far a corner may lie from where a copy has it, in picture pixels: window positions are `f32`.
const SAME_CORNER: f32 = 0.125;

/// One highlight: its lines as corner points in turning order, joined like the one path a Save writes.
#[derive(Clone)]
struct Mark {
    lines: Vec<[[f32; 2]; 4]>,
    /// Blue, green, red.
    ink: [f32; 3],
    opacity: f32,
}

impl Mark {
    fn close_to(&self, other: &Self, tol: [f32; 2]) -> bool {
        self.ink == other.ink
            && self.opacity == other.opacity
            && self.lines.len() == other.lines.len()
            && std::iter::zip(self.lines.as_flattened(), other.lines.as_flattened())
                .all(|(a, b)| (a[0] - b[0]).abs() <= tol[0] && (a[1] - b[1]).abs() <= tol[1])
    }
}

fn mark_bbox(lines: &[[[f32; 2]; 4]]) -> [f32; 4] {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for [x, y] in lines.as_flattened() {
        min_x = min_x.min(*x);
        min_y = min_y.min(*y);
        max_x = max_x.max(*x);
        max_y = max_y.max(*y);
    }
    [min_x, min_y, max_x, max_y]
}

/// A highlight in the window, on its own page only.
pub(in crate::viewport) struct PageMark {
    page: Bounds<Pixels>,
    mark: Mark,
    /// Scale- and scroll-invariant corners in `[0..1] x [0..1]` of the view-rotated page.
    canonical: Mark,
    /// Window-pixel bounding box `[min_x, min_y, max_x, max_y]` of `mark.lines`.
    bbox: [f32; 4],
}

impl PageMark {
    #[cfg(test)]
    fn from_window(page: Bounds<Pixels>, mark: Mark) -> Self {
        let ox = f32::from(page.origin.x);
        let oy = f32::from(page.origin.y);
        let pw = f32::from(page.size.width).max(f32::EPSILON);
        let ph = f32::from(page.size.height).max(f32::EPSILON);
        let canonical = Mark {
            lines: mark
                .lines
                .iter()
                .map(|line| line.map(|[x, y]| [(x - ox) / pw, (y - oy) / ph]))
                .collect(),
            ink: mark.ink,
            opacity: mark.opacity,
        };
        let bbox = mark_bbox(&mark.lines);
        Self {
            page,
            mark,
            canonical,
            bbox,
        }
    }

    /// Paper is white, where multiplying is the same as covering. Page pictures hide this.
    pub(in crate::viewport) fn paint_on_paper(&self, window: &mut Window) {
        let [blue, green, red] = self.mark.ink;
        let ink = gpui::Rgba {
            r: red,
            g: green,
            b: blue,
            a: self.mark.opacity,
        };
        window.with_content_mask(Some(ContentMask { bounds: self.page }), |window| {
            for line in &self.mark.lines {
                fill(window, &line.map(|[x, y]| point(px(x), px(y))), ink.into());
            }
        });
    }

    /// The highlight in the pixels of a page picture painted at `bounds`, which has a one pixel border.
    fn in_picture(&self, bounds: Bounds<Pixels>, size: [u32; 2]) -> Option<Mark> {
        if !self.page.contains(&bounds.center()) {
            return None;
        }
        let inner_w = size[0] as f32 - 2.;
        let inner_h = size[1] as f32 - 2.;
        let bw = f32::from(bounds.size.width);
        let bh = f32::from(bounds.size.height);
        if inner_w <= 0. || inner_h <= 0. || bw <= 0. || bh <= 0. {
            return None;
        }
        let left = f32::from(bounds.origin.x);
        let top = f32::from(bounds.origin.y);
        // Conservative reject including the one-pixel border around the tile.
        let pad_x = bw / inner_w * 2.;
        let pad_y = bh / inner_h * 2.;
        if self.bbox[2] <= left - pad_x
            || self.bbox[0] >= left + bw + pad_x
            || self.bbox[3] <= top - pad_y
            || self.bbox[1] >= top + bh + pad_y
        {
            return None;
        }
        let axis =
            |at: f32, start: f32, length: f32, inner: f32| (at - start) / length * inner + 1.;
        let mut lines = Vec::new();
        for line in &self.mark.lines {
            let mapped = line.map(|[x, y]| [axis(x, left, bw, inner_w), axis(y, top, bh, inner_h)]);
            if span(&mapped, 0, size[0]).is_some() && span(&mapped, 1, size[1]).is_some() {
                lines.push(mapped);
            }
        }
        (!lines.is_empty()).then_some(Mark {
            lines,
            ink: self.mark.ink,
            opacity: self.mark.opacity,
        })
    }
}

/// The pixels a line reaches on one axis.
fn span(line: &[[f32; 2]; 4], axis: usize, pixels: u32) -> Option<std::ops::Range<usize>> {
    let at = line.map(|corner| corner[axis]);
    let start = at.into_iter().fold(f32::INFINITY, f32::min).floor().max(0.) as usize;
    let end = at.into_iter().fold(0., f32::max).ceil().min(pixels as f32) as usize;
    (start < end).then_some(start..end)
}

#[derive(Clone, Copy)]
struct Edge {
    ax: f32,
    ay: f32,
    dx: f32,
    dy: f32,
    /// `turn / hypot(dx, dy)` precomputed once per line instead of per pixel.
    inv_len_turn: f32,
}

enum Geometry {
    /// Non-degenerate axis-aligned rectangle `[x0, x1] x [y0, y1]` (every 0/90/180/270 degree highlight).
    Rect { x0: f32, x1: f32, y0: f32, y1: f32 },
    /// General convex quad with precomputed edge normals.
    Quad([Edge; 4]),
}

struct PreparedLine {
    geometry: Geometry,
    across: std::ops::Range<usize>,
    down: std::ops::Range<usize>,
}

fn axis_aligned_rect(line: &[[f32; 2]; 4]) -> Option<Geometry> {
    let mut prev_horiz = None;
    let (mut x0, mut x1) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
    for i in 0..4 {
        let ([ax, ay], [bx, by]) = (line[i], line[(i + 1) % 4]);
        let (dx, dy) = (bx - ax, by - ay);
        let horiz = if dy == 0. && dx != 0. {
            true
        } else if dx == 0. && dy != 0. {
            false
        } else {
            return None;
        };
        if prev_horiz == Some(horiz) {
            return None;
        }
        prev_horiz = Some(horiz);
        x0 = x0.min(ax);
        x1 = x1.max(ax);
        y0 = y0.min(ay);
        y1 = y1.max(ay);
    }
    ((x1 - x0) >= f32::EPSILON && (y1 - y0) >= f32::EPSILON).then_some(Geometry::Rect {
        x0,
        x1,
        y0,
        y1,
    })
}

impl PreparedLine {
    fn new(line: &[[f32; 2]; 4], width: u32, height: u32) -> Option<Self> {
        let across = span(line, 0, width)?;
        let down = span(line, 1, height)?;
        let geometry = axis_aligned_rect(line).unwrap_or_else(|| {
            let [ax, ay] = line[0];
            let [bx, by] = line[1];
            let [cx, cy] = line[2];
            // The corners of a page turned by a quarter run the other way round.
            let turn = ((bx - ax) * (cy - by) - (by - ay) * (cx - bx)).signum();
            let edges = std::array::from_fn(|i| {
                let ([ax, ay], [bx, by]) = (line[i], line[(i + 1) % 4]);
                let (dx, dy) = (bx - ax, by - ay);
                Edge {
                    ax,
                    ay,
                    dx,
                    dy,
                    inv_len_turn: turn / dx.hypot(dy).max(f32::EPSILON),
                }
            });
            Geometry::Quad(edges)
        });
        Some(Self {
            geometry,
            across,
            down,
        })
    }
}

fn channel_lut(ink: [f32; 3], alpha: f32) -> [[u8; 256]; 3] {
    std::array::from_fn(|ch| {
        let kept = 1. - alpha * (1. - ink[ch]);
        std::array::from_fn(|v| (v as f32 * kept).round() as u8)
    })
}

#[inline]
fn blend_full(pixel: &mut [u8; 4], lut: &[[u8; 256]; 3]) {
    pixel[0] = lut[0][pixel[0] as usize];
    pixel[1] = lut[1][pixel[1] as usize];
    pixel[2] = lut[2][pixel[2] as usize];
}

#[inline]
fn blend_partial(pixel: &mut [u8; 4], ink: [f32; 3], opacity: f32, cov: f32) {
    let alpha = cov * opacity;
    for (channel, ink) in std::iter::zip(pixel, ink) {
        let kept = 1. - alpha * (1. - ink);
        *channel = (f32::from(*channel) * kept).round() as u8;
    }
}

#[inline]
fn quad_cover(edges: &[Edge; 4], row_terms: [f32; 4], px: f32) -> f32 {
    edges
        .iter()
        .zip(row_terms)
        .map(|(e, term)| (term - e.dy * (px - e.ax)) * e.inv_len_turn + 0.5)
        .fold(1.0f32, f32::min)
        .clamp(0., 1.)
}

fn apply_single_line(
    line: &PreparedLine,
    row: &mut [[u8; 4]],
    y: usize,
    mark: &Mark,
    lut: &[[u8; 256]; 3],
) {
    let py = y as f32 + 0.5;
    let (ink, opacity) = (mark.ink, mark.opacity);
    match &line.geometry {
        Geometry::Rect { x0, x1, y0, y1 } => {
            let cov_y = (py - y0 + 0.5).min(y1 - py + 0.5).clamp(0., 1.);
            if cov_y == 0. {
                return;
            }
            let inner_start =
                (x0.ceil().max(0.) as usize + 1).clamp(line.across.start, line.across.end);
            let inner_end = (x1.floor().max(0.) as usize)
                .saturating_sub(1)
                .clamp(inner_start, line.across.end);
            for x in line.across.start..inner_start {
                let px = x as f32 + 0.5;
                let cov = (px - x0 + 0.5).min(x1 - px + 0.5).min(cov_y).clamp(0., 1.);
                if cov == 1. {
                    blend_full(&mut row[x], lut);
                } else if cov > 0. {
                    blend_partial(&mut row[x], ink, opacity, cov);
                }
            }
            if cov_y == 1. {
                for pixel in &mut row[inner_start..inner_end] {
                    blend_full(pixel, lut);
                }
            } else if inner_end - inner_start >= 64 {
                let row_lut = channel_lut(ink, cov_y * opacity);
                for pixel in &mut row[inner_start..inner_end] {
                    blend_full(pixel, &row_lut);
                }
            } else {
                let kept = ink.map(|c| 1. - cov_y * opacity * (1. - c));
                for pixel in &mut row[inner_start..inner_end] {
                    pixel[0] = (f32::from(pixel[0]) * kept[0]).round() as u8;
                    pixel[1] = (f32::from(pixel[1]) * kept[1]).round() as u8;
                    pixel[2] = (f32::from(pixel[2]) * kept[2]).round() as u8;
                }
            }
            for x in inner_end..line.across.end {
                let px = x as f32 + 0.5;
                let cov = (px - x0 + 0.5).min(x1 - px + 0.5).min(cov_y).clamp(0., 1.);
                if cov == 1. {
                    blend_full(&mut row[x], lut);
                } else if cov > 0. {
                    blend_partial(&mut row[x], ink, opacity, cov);
                }
            }
        }
        Geometry::Quad(edges) => {
            let row_terms = edges.map(|e| e.dx * (py - e.ay));
            for x in line.across.clone() {
                let cov = quad_cover(edges, row_terms, x as f32 + 0.5);
                if cov == 1. {
                    blend_full(&mut row[x], lut);
                } else if cov > 0. {
                    blend_partial(&mut row[x], ink, opacity, cov);
                }
            }
        }
    }
}

fn accumulate_line(line: &PreparedLine, covered: &mut [f32], col_start: usize, y: usize) {
    let py = y as f32 + 0.5;
    match &line.geometry {
        Geometry::Rect { x0, x1, y0, y1 } => {
            let cov_y = (py - y0 + 0.5).min(y1 - py + 0.5).clamp(0., 1.);
            if cov_y == 0. {
                return;
            }
            let inner_start =
                (x0.ceil().max(0.) as usize + 1).clamp(line.across.start, line.across.end);
            let inner_end = (x1.floor().max(0.) as usize)
                .saturating_sub(1)
                .clamp(inner_start, line.across.end);
            for x in line.across.start..inner_start {
                let px = x as f32 + 0.5;
                let cov = (px - x0 + 0.5).min(x1 - px + 0.5).min(cov_y).clamp(0., 1.);
                let at = &mut covered[x - col_start];
                *at = at.max(cov);
            }
            for at in &mut covered[(inner_start - col_start)..(inner_end - col_start)] {
                *at = at.max(cov_y);
            }
            for x in inner_end..line.across.end {
                let px = x as f32 + 0.5;
                let cov = (px - x0 + 0.5).min(x1 - px + 0.5).min(cov_y).clamp(0., 1.);
                let at = &mut covered[x - col_start];
                *at = at.max(cov);
            }
        }
        Geometry::Quad(edges) => {
            let row_terms = edges.map(|e| e.dx * (py - e.ay));
            for x in line.across.clone() {
                let cov = quad_cover(edges, row_terms, x as f32 + 0.5);
                let at = &mut covered[x - col_start];
                *at = at.max(cov);
            }
        }
    }
}

/// `source` with the marks multiplied in, each at its opacity.
fn multiply(source: &RenderImage, marks: &[Mark]) -> Option<Arc<RenderImage>> {
    let size = source.size(0);
    let (width, height) = (size.width.0 as u32, size.height.0 as u32);
    let mut pixels = source.as_bytes(0)?.to_vec();
    let stride = width as usize;
    let mut covered: Vec<f32> = Vec::new();
    let mut active = Vec::new();
    for mark in marks {
        let prepared: Vec<PreparedLine> = mark
            .lines
            .iter()
            .filter_map(|line| PreparedLine::new(line, width, height))
            .collect();
        if prepared.is_empty() {
            continue;
        }
        let lut = channel_lut(mark.ink, mark.opacity);
        let chunks = pixels.as_chunks_mut::<4>().0;
        if let [only] = prepared.as_slice() {
            for y in only.down.clone() {
                let row = &mut chunks[y * stride..(y + 1) * stride];
                apply_single_line(only, row, y, mark, &lut);
            }
            continue;
        }
        let row_start = prepared.iter().map(|it| it.down.start).min().unwrap_or(0);
        let row_end = prepared.iter().map(|it| it.down.end).max().unwrap_or(0);
        for y in row_start..row_end {
            active.clear();
            for (index, line) in prepared.iter().enumerate() {
                if line.down.contains(&y) {
                    active.push(index);
                }
            }
            match active.as_slice() {
                [] => continue,
                &[only] => {
                    let row = &mut chunks[y * stride..(y + 1) * stride];
                    apply_single_line(&prepared[only], row, y, mark, &lut);
                }
                many => {
                    let col_start = many
                        .iter()
                        .map(|&i| prepared[i].across.start)
                        .min()
                        .unwrap_or(0);
                    let col_end = many
                        .iter()
                        .map(|&i| prepared[i].across.end)
                        .max()
                        .unwrap_or(0);
                    let len = col_end - col_start;
                    covered.clear();
                    covered.resize(len, 0.);
                    for &i in many {
                        accumulate_line(&prepared[i], &mut covered, col_start, y);
                    }
                    let row = &mut chunks[y * stride + col_start..y * stride + col_end];
                    for (pixel, &cov) in std::iter::zip(row, &covered) {
                        if cov == 1. {
                            blend_full(pixel, &lut);
                        } else if cov > 0. {
                            blend_partial(pixel, mark.ink, mark.opacity, cov);
                        }
                    }
                }
            }
        }
    }
    let pixels = image::RgbaImage::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

struct Copy {
    source: gpui::ImageId,
    /// True when `pixels` was computed for an unstretched tile at its native raster scale.
    exact: bool,
    /// All canonical highlights on this tile's page when `pixels` was built.
    page_marks: Arc<[Mark]>,
    /// `SAME_CORNER` converted to canonical `[0..1]` page units for this tile's raster scale.
    canonical_tol: [f32; 2],
    /// Highlights clipped into this tile's pixel coordinates when `pixels` was built.
    tile_marks: Vec<Mark>,
    pixels: Arc<RenderImage>,
}

struct Picture<'a> {
    bounds: Bounds<Pixels>,
    image: &'a mut Arc<RenderImage>,
    /// Raster size of the tile's `TileKey`, when sharp/stand-in; `None` for held/fading pictures.
    key_raster: Option<(u32, u32)>,
}

struct PageGroup {
    page: Bounds<Pixels>,
    indices: Vec<usize>,
    canonical: Arc<[Mark]>,
}

/// The copies the last frame painted.
#[derive(Default)]
pub(in crate::viewport) struct Multiplied(Vec<Copy>);

impl Multiplied {
    /// Puts copies in place of the `pictures` the marks touch, and returns those no longer painted.
    fn apply<'a>(
        &mut self,
        marks: &[PageMark],
        scale_factor: f32,
        pictures: impl Iterator<Item = Picture<'a>>,
    ) -> Vec<Arc<RenderImage>> {
        let mut before = std::mem::take(&mut self.0);
        if marks.is_empty() {
            return before.into_iter().map(|copy| copy.pixels).collect();
        }
        let mut groups: Vec<PageGroup> = Vec::new();
        for (index, mark) in marks.iter().enumerate() {
            if let Some(group) = groups.iter_mut().find(|g| g.page == mark.page) {
                group.indices.push(index);
            } else {
                groups.push(PageGroup {
                    page: mark.page,
                    indices: vec![index],
                    canonical: Arc::from([]),
                });
            }
        }
        for group in &mut groups {
            let canonical: Vec<Mark> = group
                .indices
                .iter()
                .map(|&i| marks[i].canonical.clone())
                .collect();
            group.canonical = Arc::from(canonical);
        }
        let tile_tol = [SAME_CORNER, SAME_CORNER];
        for Picture {
            bounds,
            image: picture,
            key_raster,
        } in pictures
        {
            let Some(group) = groups.iter().find(|g| g.page.contains(&bounds.center())) else {
                continue;
            };
            let exact = key_raster.is_some_and(|(rw, rh)| {
                (rw as f32 / scale_factor - f32::from(group.page.size.width)).abs() <= 1e-3
                    && (rh as f32 / scale_factor - f32::from(group.page.size.height)).abs() <= 1e-3
            });
            let page_hit = |copy: &Copy| {
                copy.source == picture.id
                    && (!exact || copy.exact)
                    && copy.page_marks.len() == group.canonical.len()
                    && std::iter::zip(copy.page_marks.iter(), group.canonical.iter())
                        .all(|(a, b)| a.close_to(b, copy.canonical_tol))
            };
            if let Some(copy) = self.0.iter().find(|copy| page_hit(copy)) {
                *picture = copy.pixels.clone();
                continue;
            }
            if let Some(index) = before.iter().position(page_hit) {
                let copy = before.swap_remove(index);
                *picture = copy.pixels.clone();
                self.0.push(copy);
                continue;
            }
            let size = picture.size(0);
            let size = [size.width.0 as u32, size.height.0 as u32];
            let tile_marks: Vec<Mark> = group
                .indices
                .iter()
                .filter_map(|&i| marks[i].in_picture(bounds, size))
                .collect();
            if tile_marks.is_empty() {
                continue;
            }
            let tile_hit = |copy: &Copy| {
                copy.source == picture.id
                    && (!exact || copy.exact)
                    && copy.tile_marks.len() == tile_marks.len()
                    && std::iter::zip(&copy.tile_marks, &tile_marks)
                        .all(|(a, b)| a.close_to(b, tile_tol))
            };
            let copy = if let Some(copy) = self.0.iter().find(|copy| tile_hit(copy)) {
                copy.pixels.clone()
            } else if let Some(index) = before.iter().position(tile_hit) {
                let mut copy = before.swap_remove(index);
                copy.page_marks = Arc::clone(&group.canonical);
                copy.exact |= exact;
                let pixels = copy.pixels.clone();
                self.0.push(copy);
                pixels
            } else {
                let Some(pixels) = multiply(picture, &tile_marks) else {
                    continue;
                };
                let inner_w = (size[0].saturating_sub(2) as f32).max(1.);
                let inner_h = (size[1].saturating_sub(2) as f32).max(1.);
                let page_w_px = (f32::from(group.page.size.width)
                    / f32::from(bounds.size.width).max(f32::EPSILON)
                    * inner_w)
                    .max(1.);
                let page_h_px = (f32::from(group.page.size.height)
                    / f32::from(bounds.size.height).max(f32::EPSILON)
                    * inner_h)
                    .max(1.);
                let copy = Copy {
                    source: picture.id,
                    exact,
                    page_marks: Arc::clone(&group.canonical),
                    canonical_tol: [SAME_CORNER / page_w_px, SAME_CORNER / page_h_px],
                    tile_marks,
                    pixels: pixels.clone(),
                };
                self.0.push(copy);
                pixels
            };
            *picture = copy;
        }
        before.into_iter().map(|copy| copy.pixels).collect()
    }

    pub(in crate::viewport) fn clear(&mut self) {
        self.0.clear();
    }
}

/// Whether the view shows `entity` by multiplying it into the page.
pub(super) fn is_highlight(entity: &Entity) -> bool {
    entity.kind == Kind::TextMarkup
        && !matches!(
            entity.fields["subtype"].as_str(),
            Some("Underline" | "StrikeOut" | "Squiggly")
        )
}

fn quad_rects(value: &Value) -> Option<Vec<Rect>> {
    let array = value.as_array()?;
    let mut rects = Vec::with_capacity(array.len());
    for item in array {
        let map = item.as_object()?;
        if map.len() != 4 {
            return None;
        }
        rects.push(Rect {
            left: map.get("left")?.as_f64()?,
            top: map.get("top")?.as_f64()?,
            width: map.get("width")?.as_f64()?,
            height: map.get("height")?.as_f64()?,
        });
    }
    Some(rects)
}

fn canonical_transform(placed: &Placed) -> ([f64; 6], f64, f64) {
    let [a, b, _, _, _, _] = placed.placement.matrix;
    let total_rotation = if a > 0.0 {
        0
    } else if b > 0.0 {
        90
    } else if a < 0.0 {
        180
    } else {
        270
    };
    crate::layout::page_transform(
        placed.page.view_box,
        placed.page.user_unit,
        1.0,
        total_rotation,
    )
}

fn page_mark(
    doc: &Document,
    entity: &Entity,
    held: Option<&[Placement]>,
    alpha: f32,
) -> Option<PageMark> {
    let placed = Placed::on(doc, entity, held)?;
    let rects = quad_rects(entity.fields.get("quadPoints")?)?;
    let [red, green, blue] = kinds::rgb(entity.fields.get("color"))?;
    let opacity = entity.fields.get("opacity").and_then(Value::as_f64);
    let [ma, mb, mc, md, me, mf] = placed.placement.matrix;
    let (m1, w1, h1) = canonical_transform(&placed);
    if w1 <= 0.0 || h1 <= 0.0 {
        return None;
    }
    let mut lines = Vec::with_capacity(rects.len());
    let mut canonical_lines = Vec::with_capacity(rects.len());
    for rect in rects {
        let (l, t, r, b) = (
            rect.left,
            rect.top,
            rect.left + rect.width,
            rect.top + rect.height,
        );
        let pdf = [[l, t], [r, t], [r, b], [l, b]].map(|p| pdf_point(placed.page, p));
        lines
            .push(pdf.map(|[x, y]| [(ma * x + mc * y + me) as f32, (mb * x + md * y + mf) as f32]));
        canonical_lines.push(pdf.map(|[x, y]| {
            [
                ((m1[0] * x + m1[2] * y + m1[4]) / w1) as f32,
                ((m1[1] * x + m1[3] * y + m1[5]) / h1) as f32,
            ]
        }));
    }
    let ink = [blue, green, red].map(|channel| f32::from(channel) / 255.);
    let opacity = opacity.unwrap_or(1.) as f32 * alpha;
    let bbox = mark_bbox(&lines);
    Some(PageMark {
        page: placed.placement.bounds,
        mark: Mark {
            lines,
            ink,
            opacity,
        },
        canonical: Mark {
            lines: canonical_lines,
            ink,
            opacity,
        },
        bbox,
    })
}

impl Viewer {
    /// Multiplies the unsaved highlights into the page pictures of `frame`.
    pub(in crate::viewport) fn multiply_highlights(
        &mut self,
        frame: &mut Painted,
        window: &Window,
    ) {
        frame.highlights = self.highlights(frame.held, window);
        let sf = window.scale_factor();
        let images = frame.images.iter_mut().map(|(bounds, image, key)| Picture {
            bounds: *bounds,
            image,
            key_raster: key.as_ref().map(|key| key.raster),
        });
        let fading =
            frame
                .fading
                .iter_mut()
                .flat_map(|(_, images)| images)
                .map(|(bounds, image)| Picture {
                    bounds: *bounds,
                    image,
                    key_raster: None,
                });
        self.retired_stand_ins.extend(self.multiplied.apply(
            &frame.highlights,
            sf,
            images.chain(fading),
        ));
    }

    /// The highlights `paint_annotations` or, on a held picture, `paint_held_annotations` leaves out.
    fn highlights(&self, held: bool, window: &Window) -> Vec<PageMark> {
        let Some(doc) = &self.document else {
            return Vec::new();
        };
        let Some(edits) = &doc.edits else {
            return Vec::new();
        };
        let hold = self
            .page_turn_hold
            .as_ref()
            .filter(|hold| held && !self.quiet.on && hold.frame.document_id == doc.id);
        if held && hold.is_none() {
            return Vec::new();
        }
        let places = hold.map(|hold| hold.frame.places.as_slice());
        let carry = self
            .editor
            .carry
            .as_ref()
            .filter(|carry| !held && carry.press.is_none() && carry.movable);
        let selected = &self.editor.selected;
        let shown: Vec<usize> = places.map_or_else(
            || doc.text.placed_pages().collect(),
            |places| places.iter().map(|place| place.number).collect(),
        );
        let mut marks: Vec<PageMark> = shown
            .into_iter()
            .flat_map(|number| doc.painted_on(number as u32 - 1))
            .filter(|entity| is_highlight(entity))
            .filter(|entity| carry.is_none() || !selected.contains(&entity.identity.id))
            .filter_map(|entity| page_mark(doc, entity, places, 1.))
            .collect();
        if let Some(carry) = carry {
            let carried = selected.iter().filter_map(|id| edits.get(id));
            marks.extend(
                carried
                    .filter(|entity| is_highlight(entity))
                    .filter_map(|entity| {
                        let mut moved = entity.clone();
                        if let Some(patch) = carry.selection_patch(entity, doc, window) {
                            moved.fields.extend(patch);
                        }
                        page_mark(doc, &moved, None, 0.7)
                    }),
            );
        }
        marks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    const SIDE: u32 = 12;

    /// A page picture with its border: white above, black below.
    fn page() -> Arc<RenderImage> {
        let pixels = image::RgbaImage::from_fn(SIDE, SIDE, |_, y| {
            image::Rgba(if y < SIDE / 2 {
                [255; 4]
            } else {
                [0, 0, 0, 255]
            })
        });
        Arc::new(RenderImage::new([image::Frame::new(pixels)]))
    }

    fn bounds() -> Bounds<Pixels> {
        let side = px(SIDE as f32 - 2.);
        Bounds::new(point(px(100.), px(50.)), size(side, side))
    }

    /// Half-covering yellow over `lines` in window pixels.
    fn yellow(lines: Vec<[[f32; 2]; 4]>) -> PageMark {
        PageMark::from_window(
            bounds(),
            Mark {
                lines,
                ink: [0., 1., 1.],
                opacity: 0.5,
            },
        )
    }

    fn line(left: f32, right: f32) -> [[f32; 2]; 4] {
        [[left, 50.], [right, 50.], [right, 60.], [left, 60.]]
    }

    fn shown(cache: &mut Multiplied, marks: &[PageMark]) -> (Arc<RenderImage>, usize) {
        thread_local!(static PAGE: Arc<RenderImage> = page());
        let mut picture = PAGE.with(Arc::clone);
        let retired = cache.apply(
            marks,
            1.0,
            [Picture {
                bounds: bounds(),
                image: &mut picture,
                key_raster: Some((SIDE - 2, SIDE - 2)),
            }]
            .into_iter(),
        );
        (picture, retired.len())
    }

    fn at(picture: &RenderImage, x: usize, y: usize) -> [u8; 4] {
        picture.as_bytes(0).unwrap().as_chunks().0[y * SIDE as usize + x]
    }

    /// Reference implementation from before this change, used for exact pixel proofs.
    fn reference_cover(line: &[[f32; 2]; 4], [x, y]: [f32; 2]) -> f32 {
        let edge = |i: usize| {
            let ([ax, ay], [bx, by]) = (line[i], line[(i + 1) % 4]);
            let (dx, dy) = (bx - ax, by - ay);
            (dx * (y - ay) - dy * (x - ax)) / dx.hypot(dy).max(f32::EPSILON)
        };
        let [ax, ay] = line[0];
        let [bx, by] = line[1];
        let [cx, cy] = line[2];
        let turn = ((bx - ax) * (cy - by) - (by - ay) * (cx - bx)).signum();
        (0..4)
            .map(|i| (edge(i) * turn + 0.5).clamp(0., 1.))
            .fold(1., f32::min)
    }

    fn reference_multiply(source: &RenderImage, marks: &[Mark]) -> Option<Arc<RenderImage>> {
        let size = source.size(0);
        let (width, height) = (size.width.0 as u32, size.height.0 as u32);
        let mut pixels = source.as_bytes(0)?.to_vec();
        for mark in marks {
            let spans: Vec<_> = mark
                .lines
                .iter()
                .filter_map(|line| Some((line, span(line, 0, width)?, span(line, 1, height)?)))
                .collect();
            let joined = |a: std::ops::Range<usize>, b: std::ops::Range<usize>| {
                a.start.min(b.start)..a.end.max(b.end)
            };
            let columns = spans.iter().map(|it| it.1.clone()).reduce(joined);
            let rows = spans.iter().map(|it| it.2.clone()).reduce(joined);
            let (Some(columns), Some(rows)) = (columns, rows) else {
                continue;
            };
            let mut covered = vec![0f32; columns.len()];
            for y in rows {
                covered.fill(0.);
                for (line, across, _) in spans.iter().filter(|(_, _, down)| down.contains(&y)) {
                    for x in across.clone() {
                        let at = &mut covered[x - columns.start];
                        *at = at.max(reference_cover(line, [x as f32 + 0.5, y as f32 + 0.5]));
                    }
                }
                let row = &mut pixels.as_chunks_mut::<4>().0[y * width as usize..][columns.clone()];
                for (pixel, covered) in std::iter::zip(row, &covered) {
                    for (channel, ink) in std::iter::zip(pixel, mark.ink) {
                        let kept = 1. - covered * mark.opacity * (1. - ink);
                        *channel = (f32::from(*channel) * kept).round() as u8;
                    }
                }
            }
        }
        let pixels = image::RgbaImage::from_raw(width, height, pixels)?;
        Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
    }

    #[test]
    fn a_highlight_colours_the_paper_and_leaves_black_text_black() {
        // Two lines that share columns 4 to 6 are one highlight: nothing is darkened twice.
        let marks = [yellow(vec![line(102., 107.), line(104., 109.)])];
        let (picture, _) = shown(&mut Multiplied::default(), &marks);
        let paper = [128, 255, 255, 255];
        assert_eq!(at(&picture, 3, 2), paper);
        assert_eq!(at(&picture, 6, 2), paper);
        assert_eq!(at(&picture, 9, 2), paper);
        assert_eq!(at(&picture, 1, 2), [255; 4]);
        assert_eq!(at(&picture, 6, 9), [0, 0, 0, 255]);
    }

    /// Lines apart from each other leave the paper between them white.
    #[test]
    fn a_highlight_of_two_lines_leaves_the_space_between_them() {
        let line = |top: f32| {
            let bottom = top + 2.;
            [[102., top], [107., top], [107., bottom], [102., bottom]]
        };
        let (picture, _) = shown(
            &mut Multiplied::default(),
            &[yellow(vec![line(50.), line(53.)])],
        );
        let paper = [128, 255, 255, 255];
        assert_eq!(at(&picture, 3, 1), paper);
        assert_eq!(at(&picture, 3, 3), [255; 4]);
        assert_eq!(at(&picture, 3, 4), paper);
        assert_eq!(at(&picture, 9, 1), [255; 4]);
    }

    #[test]
    fn a_turned_page_runs_its_corners_the_other_way() {
        let mut turned = line(102., 107.);
        turned.reverse();
        let (one, _) = shown(
            &mut Multiplied::default(),
            &[yellow(vec![line(102., 107.)])],
        );
        let (other, _) = shown(&mut Multiplied::default(), &[yellow(vec![turned])]);
        assert_eq!(one.as_bytes(0), other.as_bytes(0));
    }

    #[test]
    fn a_copy_lives_as_long_as_the_highlight_stays_put() {
        let mut cache = Multiplied::default();
        let (first, _) = shown(&mut cache, &[yellow(vec![line(102., 107.)])]);
        let (again, retired) = shown(&mut cache, &[yellow(vec![line(102.01, 107.01)])]);
        assert_eq!((first.id, retired), (again.id, 0));
        let (moved, retired) = shown(&mut cache, &[yellow(vec![line(103., 108.)])]);
        assert_ne!(moved.id, first.id);
        assert_eq!(retired, 1);
        let (bare, retired) = shown(&mut cache, &[]);
        assert_eq!(at(&bare, 3, 2), [255; 4]);
        assert_eq!(retired, 1);
    }

    #[test]
    fn fast_multiply_matches_reference_pixel_for_pixel() {
        // Mixed tile: light paper, dark-mode/dark-slide band, midtone gradient, and black ink.
        let (w, h) = (130u32, 130u32);
        let pixels = image::RgbaImage::from_fn(w, h, |x, y| {
            let rgba = if y < 32 {
                [255, 255, 255, 255]
            } else if y < 64 {
                [28, 34, 42, 255]
            } else if y < 96 {
                [((x * 2) & 0xff) as u8, ((y * 3) & 0xff) as u8, 180, 255]
            } else if (x + y) % 5 == 0 {
                [0, 0, 0, 255]
            } else {
                [242, 240, 235, 255]
            };
            image::Rgba(rgba)
        });
        let source = Arc::new(RenderImage::new([image::Frame::new(pixels)]));

        let rect = |x0: f32, y0: f32, x1: f32, y1: f32, rot: usize| -> [[f32; 2]; 4] {
            let mut corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
            corners.rotate_left(rot % 4);
            if rot >= 4 {
                corners.reverse();
            }
            corners
        };

        // Overlapping highlights of different colours, sub-1 opacities, rotated corner orders,
        // clipped tile edges, multi-line unions, and a tilted non-axis-aligned quad.
        let marks = vec![
            Mark {
                lines: vec![
                    rect(-3.25, 8.3, 92.7, 26.6, 0),
                    rect(18.4, 20.1, 118.8, 44.9, 1),
                    rect(10.0, 52.25, 134.5, 68.75, 2),
                ],
                ink: [0.0, 212.0 / 255.0, 1.0],
                opacity: 0.35,
            },
            Mark {
                lines: vec![
                    rect(24.6, 12.2, 108.4, 72.8, 3),
                    rect(40.1, 78.3, 122.9, 98.4, 5),
                ],
                ink: [1.0, 196.0 / 255.0, 34.0 / 255.0],
                opacity: 0.5,
            },
            Mark {
                lines: vec![
                    rect(5.5, 30.2, 65.4, 116.8, 6),
                    [[14.2, 92.5], [112.8, 101.3], [110.1, 121.6], [11.5, 112.8]],
                ],
                ink: [170.0 / 255.0, 68.0 / 255.0, 1.0],
                opacity: 0.73,
            },
            Mark {
                lines: vec![rect(60.0, 2.5, 61.2, 127.5, 7)],
                ink: [60.0 / 255.0, 200.0 / 255.0, 80.0 / 255.0],
                opacity: 0.2,
            },
        ];

        let expected = reference_multiply(&source, &marks).unwrap();
        let actual = multiply(&source, &marks).unwrap();
        assert_eq!(actual.as_bytes(0), expected.as_bytes(0));
    }

    #[test]
    fn pinch_stretch_hits_cache_and_settles_without_flash_or_doubling() {
        let tile_side = 66u32; // 64 inner + 2 border
        let make_tile = |fill: [u8; 4]| {
            Arc::new(RenderImage::new([image::Frame::new(
                image::RgbaImage::from_pixel(tile_side, tile_side, image::Rgba(fill)),
            )]))
        };
        let rest_left = make_tile([255, 255, 255, 255]);
        let rest_right = make_tile([240, 240, 240, 255]);
        let sharp_left = make_tile([255, 255, 255, 255]);
        let sharp_right = make_tile([240, 240, 240, 255]);

        let page_at = |scale: f64| -> (Bounds<Pixels>, (u32, u32), Vec<PageMark>) {
            // Integer-snapped page raster (like Viewer::place) vs unsnapped mark scale (like page_transform).
            let raw_w = 128.0 * scale;
            let raw_h = 64.0 * scale;
            let rw = raw_w.round() as u32;
            let rh = raw_h.round() as u32;
            let ox = 20.0f32;
            let oy = 30.0f32;
            let page = Bounds::new(point(px(ox), px(oy)), size(px(rw as f32), px(rh as f32)));
            let canonical_rect = |u0: f32, v0: f32, u1: f32, v1: f32| -> [[f32; 2]; 4] {
                [[u0, v0], [u1, v0], [u1, v1], [u0, v1]]
            };
            let window_rect = |u0: f32, v0: f32, u1: f32, v1: f32| -> [[f32; 2]; 4] {
                let sw = raw_w as f32;
                let sh = raw_h as f32;
                [
                    [ox + u0 * sw, oy + v0 * sh],
                    [ox + u1 * sw, oy + v0 * sh],
                    [ox + u1 * sw, oy + v1 * sh],
                    [ox + u0 * sw, oy + v1 * sh],
                ]
            };
            let make_mark = |u0, v0, u1, v1, ink, opacity| {
                let win = vec![window_rect(u0, v0, u1, v1)];
                let bbox = mark_bbox(&win);
                PageMark {
                    page,
                    mark: Mark {
                        lines: win,
                        ink,
                        opacity,
                    },
                    canonical: Mark {
                        lines: vec![canonical_rect(u0, v0, u1, v1)],
                        ink,
                        opacity,
                    },
                    bbox,
                }
            };
            let marks = vec![
                make_mark(0.1, 0.2, 0.9, 0.45, [0.0, 1.0, 1.0], 0.5),
                make_mark(0.35, 0.3, 0.85, 0.75, [1.0, 0.7, 0.1], 0.4),
            ];
            (page, (rw, rh), marks)
        };

        let mut cache = Multiplied::default();
        // 1. At rest (scale 1.0, raster 128x64): builds exact multiplied tiles.
        let (page0, raster0, marks0) = page_at(1.0);
        let tile_bounds = |page: Bounds<Pixels>, half: usize| {
            let half_w = page.size.width * 0.5;
            Bounds::new(
                point(page.origin.x + half_w * half as f32, page.origin.y),
                size(half_w, page.size.height),
            )
        };
        let mut p_left = Arc::clone(&rest_left);
        let mut p_right = Arc::clone(&rest_right);
        let retired = cache.apply(
            &marks0,
            1.0,
            [
                Picture {
                    bounds: tile_bounds(page0, 0),
                    image: &mut p_left,
                    key_raster: Some(raster0),
                },
                Picture {
                    bounds: tile_bounds(page0, 1),
                    image: &mut p_right,
                    key_raster: Some(raster0),
                },
            ]
            .into_iter(),
        );
        assert_eq!(retired.len(), 0);
        assert_ne!(p_left.id, rest_left.id);
        assert_ne!(p_right.id, rest_right.id);
        let rest_left_id = p_left.id;
        let rest_right_id = p_right.id;

        // 2. Eight pinch steps stretching rest tiles: zero cache misses, zero retired copies.
        let mut last_page = page0;
        let mut last_marks = marks0;
        let mut last_raster = raster0;
        for step in 1..=8 {
            let scale = 1.0 + step as f64 * 0.063;
            let (page, raster, marks) = page_at(scale);
            assert_ne!(raster, raster0);
            let mut s_left = Arc::clone(&rest_left);
            let mut s_right = Arc::clone(&rest_right);
            let retired = cache.apply(
                &marks,
                1.0,
                [
                    Picture {
                        bounds: tile_bounds(page, 0),
                        image: &mut s_left,
                        key_raster: Some(raster0),
                    },
                    Picture {
                        bounds: tile_bounds(page, 1),
                        image: &mut s_right,
                        key_raster: Some(raster0),
                    },
                ]
                .into_iter(),
            );
            assert_eq!(retired.len(), 0, "pinch step {step} must not retire copies");
            assert_eq!(s_left.id, rest_left_id, "pinch step {step} must hit left");
            assert_eq!(
                s_right.id, rest_right_id,
                "pinch step {step} must hit right"
            );
            last_page = page;
            last_marks = marks;
            last_raster = raster;
        }

        // 3. Settle frame: sharp tiles arrive while old stretched tiles fade out over them.
        let mut n_left = Arc::clone(&sharp_left);
        let mut n_right = Arc::clone(&sharp_right);
        let mut f_left = Arc::clone(&rest_left);
        let mut f_right = Arc::clone(&rest_right);
        let retired = cache.apply(
            &last_marks,
            1.0,
            [
                Picture {
                    bounds: tile_bounds(last_page, 0),
                    image: &mut n_left,
                    key_raster: Some(last_raster),
                },
                Picture {
                    bounds: tile_bounds(last_page, 1),
                    image: &mut n_right,
                    key_raster: Some(last_raster),
                },
                Picture {
                    bounds: tile_bounds(last_page, 0),
                    image: &mut f_left,
                    key_raster: None,
                },
                Picture {
                    bounds: tile_bounds(last_page, 1),
                    image: &mut f_right,
                    key_raster: None,
                },
            ]
            .into_iter(),
        );
        assert_eq!(
            retired.len(),
            0,
            "fading copies stay alive during cross-fade"
        );
        assert_eq!(
            f_left.id, rest_left_id,
            "fading left hits cache without flash"
        );
        assert_eq!(
            f_right.id, rest_right_id,
            "fading right hits cache without flash"
        );
        // Sharp settled tiles match reference pixel-for-pixel (no missing or doubled highlight).
        for (sharp_src, sharp_out, half) in [
            (&sharp_left, &n_left, 0usize),
            (&sharp_right, &n_right, 1usize),
        ] {
            let b = tile_bounds(last_page, half);
            let tile_marks: Vec<Mark> = last_marks
                .iter()
                .filter_map(|m| m.in_picture(b, [tile_side, tile_side]))
                .collect();
            let expected = reference_multiply(sharp_src, &tile_marks).unwrap();
            assert_eq!(sharp_out.as_bytes(0), expected.as_bytes(0));
        }

        // 4. After cross-fade ends: only sharp tiles remain; old copies retire cleanly.
        let sharp_left_id = n_left.id;
        let sharp_right_id = n_right.id;
        let mut after_left = Arc::clone(&sharp_left);
        let mut after_right = Arc::clone(&sharp_right);
        let retired = cache.apply(
            &last_marks,
            1.0,
            [
                Picture {
                    bounds: tile_bounds(last_page, 0),
                    image: &mut after_left,
                    key_raster: Some(last_raster),
                },
                Picture {
                    bounds: tile_bounds(last_page, 1),
                    image: &mut after_right,
                    key_raster: Some(last_raster),
                },
            ]
            .into_iter(),
        );
        assert_eq!(retired.len(), 2, "old fading copies retire after fade");
        assert_eq!(after_left.id, sharp_left_id);
        assert_eq!(after_right.id, sharp_right_id);

        // 5. A tile first multiplied while stretched upgrades to exact rest pixels at native scale.
        let mut stretch_first = Multiplied::default();
        let late_tile = make_tile([250, 248, 245, 255]);
        let (stretched_page, _, stretched_marks) = page_at(1.137);
        let mut p_stretched = Arc::clone(&late_tile);
        let _ = stretch_first.apply(
            &stretched_marks,
            1.0,
            [Picture {
                bounds: tile_bounds(stretched_page, 0),
                image: &mut p_stretched,
                key_raster: Some(raster0),
            }]
            .into_iter(),
        );
        let (rest_page, _, rest_marks) = page_at(1.0);
        let mut p_rest = Arc::clone(&late_tile);
        let _ = stretch_first.apply(
            &rest_marks,
            1.0,
            [Picture {
                bounds: tile_bounds(rest_page, 0),
                image: &mut p_rest,
                key_raster: Some(raster0),
            }]
            .into_iter(),
        );
        let expected_rest_marks: Vec<Mark> = rest_marks
            .iter()
            .filter_map(|m| m.in_picture(tile_bounds(rest_page, 0), [tile_side, tile_side]))
            .collect();
        let expected_rest = reference_multiply(&late_tile, &expected_rest_marks).unwrap();
        assert_eq!(p_rest.as_bytes(0), expected_rest.as_bytes(0));
    }

    #[gpui::test]
    fn gpui_pinch_rotated_and_dark_mode_keep_exact_highlights(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("multiply-pinch", cx);
        // Add overlapping highlights of different colours and sub-1 opacities.
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            edits
                .create(
                    Kind::TextMarkup,
                    0,
                    json!({
                        "subtype": "Highlight",
                        "color": "#ffdf40",
                        "opacity": 0.45,
                        "quadPoints": [
                            {"left": 0.12, "top": 0.15, "width": 0.72, "height": 0.08},
                            {"left": 0.20, "top": 0.20, "width": 0.65, "height": 0.08}
                        ]
                    }),
                )
                .unwrap();
            edits
                .create(
                    Kind::TextMarkup,
                    0,
                    json!({
                        "subtype": "Highlight",
                        "color": "#22c55e",
                        "opacity": 0.35,
                        "quadPoints": [
                            {"left": 0.30, "top": 0.18, "width": 0.55, "height": 0.14}
                        ]
                    }),
                )
                .unwrap();
            viewer.commit_edits(edits, cx);
        });
        cx.run_until_parked();

        // Check both light and dark UI themes, and all four page rotations (0, 90, 180, 270).
        for (dark, rotation) in [
            (false, 0u16),
            (true, 0u16),
            (true, 90u16),
            (false, 180u16),
            (true, 270u16),
        ] {
            cx.update(|window, cx| {
                cx.update_global::<crate::shell::settings::Settings, _>(|settings, _| {
                    settings.active.dark = dark;
                });
                view.update(cx, |viewer, _| {
                    viewer.multiplied.clear();
                    viewer.retired_stand_ins.clear();
                    let doc = viewer.document.as_mut().unwrap();
                    let page_box = doc.pages[0];
                    let sf = window.scale_factor();

                    let place_at =
                        |doc: &mut Document, scale: f64| -> (Bounds<Pixels>, (u32, u32)) {
                            let (mut matrix, raw_w, raw_h) = crate::layout::page_transform(
                                page_box.view_box,
                                page_box.user_unit,
                                scale / f64::from(sf),
                                rotation,
                            );
                            let rw = (raw_w * f64::from(sf)).round().max(1.0) as u32;
                            let rh = (raw_h * f64::from(sf)).round().max(1.0) as u32;
                            let ox = 40.0;
                            let oy = 24.0;
                            matrix[4] += ox;
                            matrix[5] += oy;
                            let bounds = Bounds::new(
                                point(px(ox as f32), px(oy as f32)),
                                size(px(rw as f32 / sf), px(rh as f32 / sf)),
                            );
                            doc.text.place(std::iter::once(Placement {
                                number: 1,
                                view: page_box.view_box,
                                matrix,
                                bounds,
                            }));
                            (bounds, (rw, rh))
                        };

                    let (bounds0, raster0) = place_at(doc, 0.25);
                    let src_w = raster0.0 + 2;
                    let src_h = raster0.1 + 2;
                    let base = Arc::new(RenderImage::new([image::Frame::new(
                        image::RgbaImage::from_fn(src_w, src_h, |x, y| {
                            image::Rgba(if (x + y) % 13 == 0 {
                                [20, 20, 20, 255]
                            } else {
                                [255, 255, 255, 255]
                            })
                        }),
                    )]));
                    let key0 = crate::tiles::TileKey {
                        document: doc.id,
                        revision: Arc::clone(&doc.revision),
                        appearance: doc.appearance,
                        page: 1,
                        rotation,
                        scale: 0.25f64.to_bits(),
                        raster: raster0,
                        rect: [0, 0, raster0.0, raster0.1],
                    };

                    let mut frame0 = Painted {
                        images: vec![(bounds0, Arc::clone(&base), Some(key0.clone()))],
                        ..Painted::default()
                    };
                    viewer.multiply_highlights(&mut frame0, window);
                    let rest_id = frame0.images[0].1.id;
                    assert_ne!(rest_id, base.id);
                    // Exact pixel equality with reference at rest.
                    let tile_marks: Vec<Mark> = frame0
                        .highlights
                        .iter()
                        .filter_map(|m| m.in_picture(bounds0, [src_w, src_h]))
                        .collect();
                    let expected = reference_multiply(&base, &tile_marks).unwrap();
                    assert_eq!(
                        frame0.images[0].1.as_bytes(0),
                        expected.as_bytes(0),
                        "dark={dark} rotation={rotation} rest pixels must match reference"
                    );

                    // Pinch through 5 stretched scales using the same stand-in tile: 0 misses.
                    let mut last_bounds = bounds0;
                    let mut last_raster = raster0;
                    for step in 1..=5 {
                        let scale = 0.25 + step as f64 * 0.037;
                        let doc = viewer.document.as_mut().unwrap();
                        let (bounds_s, raster_s) = place_at(doc, scale);
                        viewer.retired_stand_ins.clear();
                        let mut frame_s = Painted {
                            images: vec![(bounds_s, Arc::clone(&base), Some(key0.clone()))],
                            ..Painted::default()
                        };
                        viewer.multiply_highlights(&mut frame_s, window);
                        assert_eq!(
                            frame_s.images[0].1.id, rest_id,
                            "dark={dark} rotation={rotation} step={step} must hit cache"
                        );
                        assert!(viewer.retired_stand_ins.is_empty());
                        last_bounds = bounds_s;
                        last_raster = raster_s;
                    }

                    // Settle at final pinch scale: sharp new tile + fading old stretched tile.
                    let sharp_w = last_raster.0 + 2;
                    let sharp_h = last_raster.1 + 2;
                    let sharp_base = Arc::new(RenderImage::new([image::Frame::new(
                        image::RgbaImage::from_fn(sharp_w, sharp_h, |x, y| {
                            image::Rgba(if (x + y) % 13 == 0 {
                                [20, 20, 20, 255]
                            } else {
                                [255, 255, 255, 255]
                            })
                        }),
                    )]));
                    let doc = viewer.document.as_ref().unwrap();
                    let key_sharp = crate::tiles::TileKey {
                        document: doc.id,
                        revision: Arc::clone(&doc.revision),
                        appearance: doc.appearance,
                        page: 1,
                        rotation,
                        scale: (0.25 + 5.0 * 0.037f64).to_bits(),
                        raster: last_raster,
                        rect: [0, 0, last_raster.0, last_raster.1],
                    };
                    let mut settle_frame = Painted {
                        images: vec![(last_bounds, Arc::clone(&sharp_base), Some(key_sharp))],
                        fading: vec![(0.6, vec![(last_bounds, Arc::clone(&base))])],
                        ..Painted::default()
                    };
                    viewer.retired_stand_ins.clear();
                    viewer.multiply_highlights(&mut settle_frame, window);
                    assert!(viewer.retired_stand_ins.is_empty());
                    assert_eq!(
                        settle_frame.fading[0].1[0].1.id, rest_id,
                        "dark={dark} rotation={rotation} fading tile must hit cache"
                    );
                    let settled_marks: Vec<Mark> = settle_frame
                        .highlights
                        .iter()
                        .filter_map(|m| m.in_picture(last_bounds, [sharp_w, sharp_h]))
                        .collect();
                    let expected_settled = reference_multiply(&sharp_base, &settled_marks).unwrap();
                    assert_eq!(
                        settle_frame.images[0].1.as_bytes(0),
                        expected_settled.as_bytes(0),
                        "dark={dark} rotation={rotation} settled sharp tile must match reference"
                    );
                });
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
