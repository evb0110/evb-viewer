//! Unsaved highlights. A saved one multiplies the page under it, and GPUI only paints over what it has:
//! the view multiplies them into its own copy of each page picture they touch.

use super::*;
use crate::viewport::Frame as Painted;
use gpui::RenderImage;
use std::{collections::HashMap, sync::Arc};

/// How far a corner may lie from where a copy has it, in picture pixels: window positions are `f32`.
const SAME_CORNER: f32 = 0.125;

/// Vertical strips partitioning a page for O(1) conservative overlay overlap queries.
const OVERLAY_BANDS: usize = 64;

/// Longest diagonal step before subdividing a straight stroke segment into axis-aligned boxes
/// so neighbouring lines beside a long diagonal line or arrow still multiply.
const DIAGONAL_BOX_STEP: f32 = 16.0;

/// Maximum cached pages kept across scrolling in a long document.
const MAX_CACHED_PAGES: usize = 32;

/// One highlight: its lines as corner points in turning order, joined like the one path a Save writes.
#[derive(Clone)]
struct Mark {
    lines: Vec<[[f32; 2]; 4]>,
    /// Blue, green, red.
    ink: [f32; 3],
    opacity: f32,
}

impl Mark {
    fn close_to(&self, other: &Self) -> bool {
        self.ink == other.ink
            && self.opacity == other.opacity
            && self.lines.len() == other.lines.len()
            && std::iter::zip(self.lines.as_flattened(), other.lines.as_flattened())
                .all(|(a, b)| (0..2).all(|i| (a[i] - b[i]).abs() <= SAME_CORNER))
    }
}

/// A highlight in the window, on its own page only.
pub(in crate::viewport) struct PageMark {
    page: Bounds<Pixels>,
    mark: Mark,
}

impl PageMark {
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
        let axis = |at: f32, start: Pixels, length: Pixels, pixels: u32| {
            (at - f32::from(start)) / f32::from(length) * (pixels as f32 - 2.) + 1.
        };
        let mut mark = self.mark.clone();
        for [x, y] in mark.lines.as_flattened_mut() {
            *x = axis(*x, bounds.origin.x, bounds.size.width, size[0]);
            *y = axis(*y, bounds.origin.y, bounds.size.height, size[1]);
        }
        mark.lines
            .retain(|line| span(line, 0, size[0]).is_some() && span(line, 1, size[1]).is_some());
        (!mark.lines.is_empty()).then_some(mark)
    }
}

type OverlaidMap = HashMap<String, Vec<usize>>;

/// Highlight lines painted in the overlay pass rather than multiplied into page tiles.
#[derive(Clone, Default)]
pub(in crate::viewport) struct OverlaidHighlights {
    shared: Vec<Arc<OverlaidMap>>,
}

impl OverlaidHighlights {
    fn push_shared(&mut self, map: Arc<OverlaidMap>) {
        if !map.is_empty() {
            self.shared.push(map);
        }
    }

    pub(super) fn contains(&self, id: &str, line: usize) -> bool {
        self.shared
            .iter()
            .any(|map| map.get(id).is_some_and(|lines| lines.contains(&line)))
    }

    pub(super) fn contains_any(&self, id: &str) -> bool {
        self.shared
            .iter()
            .any(|map| map.get(id).is_some_and(|lines| !lines.is_empty()))
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.shared
            .iter()
            .all(|map| map.values().all(Vec::is_empty))
    }

    #[cfg(test)]
    fn line_count(&self) -> usize {
        self.shared
            .iter()
            .flat_map(|map| map.values())
            .map(Vec::len)
            .sum()
    }
}

/// Conservative page-local bounding rectangles bucketed into horizontal strips.
#[derive(Clone)]
struct OverlayBands {
    page_height: f32,
    bands: Vec<Vec<Bounds<Pixels>>>,
}

impl OverlayBands {
    fn new(page_height: f32) -> Self {
        Self {
            page_height: page_height.max(1.0),
            bands: vec![Vec::new(); OVERLAY_BANDS],
        }
    }

    fn band_range(&self, rect: Bounds<Pixels>) -> std::ops::RangeInclusive<usize> {
        let scale = OVERLAY_BANDS as f32 / self.page_height;
        let max_band = (OVERLAY_BANDS - 1) as f32;
        let top = (f32::from(rect.top()) * scale).floor().clamp(0.0, max_band) as usize;
        let bottom = (f32::from(rect.bottom()) * scale)
            .floor()
            .clamp(0.0, max_band) as usize;
        top..=bottom
    }

    fn push(&mut self, rect: Bounds<Pixels>) {
        if rect.is_empty() {
            return;
        }
        for band in self.band_range(rect) {
            self.bands[band].push(rect);
        }
    }

    fn touches(&self, rect: Bounds<Pixels>) -> bool {
        if rect.is_empty() {
            return false;
        }
        self.band_range(rect).any(|band| {
            self.bands[band]
                .iter()
                .any(|overlay| !rect.intersect(overlay).is_empty())
        })
    }
}

fn enclosing_points(points: &[Point<Pixels>]) -> Option<Bounds<Pixels>> {
    let &first = points.first()?;
    let (mut min_x, mut max_x) = (first.x, first.x);
    let (mut min_y, mut max_y) = (first.y, first.y);
    for &p in &points[1..] {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    Some(Bounds::new(
        point(min_x, min_y),
        gpui::size(max_x - min_x, max_y - min_y),
    ))
}

fn push_segment_boxes(
    a: Point<Pixels>,
    b: Point<Pixels>,
    half_width: f32,
    clip: Bounds<Pixels>,
    out: &mut OverlayBands,
) {
    let dx = (f32::from(b.x) - f32::from(a.x)).abs();
    let dy = (f32::from(b.y) - f32::from(a.y)).abs();
    let pad = px(half_width);
    if dx <= DIAGONAL_BOX_STEP || dy <= DIAGONAL_BOX_STEP {
        if let Some(rect) = enclosing_points(&[a, b]) {
            out.push(rect.dilate(pad).intersect(&clip));
        }
        return;
    }
    let steps = ((dx.min(dy) / DIAGONAL_BOX_STEP).ceil() as usize).clamp(2, 32);
    let mut prev = a;
    for i in 1..=steps {
        let next = lerp(a, b, i as f32 / steps as f32);
        if let Some(rect) = enclosing_points(&[prev, next]) {
            out.push(rect.dilate(pad).intersect(&clip));
        }
        prev = next;
    }
}

/// One highlight line in page-local coordinates (relative to `placement.bounds.origin`).
#[derive(Clone)]
struct LocalLine {
    index: usize,
    corners: [[f32; 2]; 4],
    bounds: Bounds<Pixels>,
}

/// One highlight in page-local coordinates, reusable across scroll frames.
#[derive(Clone)]
struct LocalMark {
    id: String,
    lines: Vec<LocalLine>,
    /// Blue, green, red.
    ink: [f32; 3],
    opacity: f32,
}

impl LocalMark {
    fn to_full_page_mark(&self, page: Bounds<Pixels>, alpha: f32) -> PageMark {
        let (ox, oy) = (f32::from(page.origin.x), f32::from(page.origin.y));
        let lines = self
            .lines
            .iter()
            .map(|line| line.corners.map(|[x, y]| [x + ox, y + oy]))
            .collect();
        PageMark {
            page,
            mark: Mark {
                lines,
                ink: self.ink,
                opacity: self.opacity * alpha,
            },
        }
    }

    fn to_page_mark(
        &self,
        page: Bounds<Pixels>,
        alpha: f32,
        mut skip_line: impl FnMut(usize) -> bool,
    ) -> Option<PageMark> {
        let (ox, oy) = (f32::from(page.origin.x), f32::from(page.origin.y));
        let lines: Vec<[[f32; 2]; 4]> = self
            .lines
            .iter()
            .filter(|line| !skip_line(line.index))
            .map(|line| line.corners.map(|[x, y]| [x + ox, y + oy]))
            .collect();
        (!lines.is_empty()).then_some(PageMark {
            page,
            mark: Mark {
                lines,
                ink: self.ink,
                opacity: self.opacity * alpha,
            },
        })
    }
}

/// Scroll-invariant key for a page's cached highlight geometry and resting overlay classification.
#[derive(Clone, PartialEq, Eq)]
struct PageKey {
    doc_id: u64,
    pages_generation: u64,
    edits_generation: u64,
    appearances_version: u64,
    settling_version: u64,
    pictures_version: u64,
    labels_version: u64,
    /// Linear part (`[a, b, c, d]`) of `placement.matrix`; scroll shifts only `matrix[4..6]`.
    linear: [u64; 4],
    size: [u32; 2],
    scale_factor: u32,
    editing_label: Option<String>,
}

impl PageKey {
    fn of(
        doc: &Document,
        edits: &crate::pilot_edit::PilotEdit,
        label_pictures: &LabelPictures,
        placement: Placement,
        scale_factor: f32,
        editing_label: Option<&str>,
    ) -> Self {
        let [a, b, c, d, ..] = placement.matrix;
        Self {
            doc_id: doc.id,
            pages_generation: doc.pages_generation,
            edits_generation: edits.generation(),
            appearances_version: edits.appearances_version(),
            settling_version: doc.settling.version(),
            pictures_version: doc.pictures.borrow().version(),
            labels_version: label_pictures.version(),
            linear: [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()],
            size: [
                f32::from(placement.bounds.size.width).to_bits(),
                f32::from(placement.bounds.size.height).to_bits(),
            ],
            scale_factor: scale_factor.to_bits(),
            editing_label: editing_label.map(str::to_owned),
        }
    }
}

struct CachedPage {
    key: PageKey,
    /// All highlights on the page (used during active gestures for erasing/carried lookup).
    highlights: Vec<LocalMark>,
    /// Pre-filtered resting multiplied marks (only lines not in `resting_overlaid`).
    resting_multiplied: Vec<LocalMark>,
    /// Resting overlaid lines, shared by `Arc` across steady and scroll frames.
    resting_overlaid: Arc<OverlaidMap>,
}

/// Per-gesture frozen highlight classification so moving, resizing, rotating, or erasing
/// never flips any highlight line between multiply and overlay mid-gesture.
struct GestureState {
    doc_id: u64,
    frozen: HashMap<u32, Arc<OverlaidMap>>,
}

struct PageContext<'a> {
    doc: &'a Document,
    label_pictures: &'a LabelPictures,
    placement: Placement,
    held: Option<&'a [Placement]>,
    scale_factor: f32,
}

/// The pixels a line reaches on one axis.
fn span(line: &[[f32; 2]; 4], axis: usize, pixels: u32) -> Option<std::ops::Range<usize>> {
    let at = line.map(|corner| corner[axis]);
    let start = at.into_iter().fold(f32::INFINITY, f32::min).floor().max(0.) as usize;
    let end = at.into_iter().fold(0., f32::max).ceil().min(pixels as f32) as usize;
    (start < end).then_some(start..end)
}

/// How much of the pixel around `[x, y]` the line covers.
fn cover(line: &[[f32; 2]; 4], [x, y]: [f32; 2]) -> f32 {
    let edge = |i: usize| {
        let ([ax, ay], [bx, by]) = (line[i], line[(i + 1) % 4]);
        let (dx, dy) = (bx - ax, by - ay);
        (dx * (y - ay) - dy * (x - ax)) / dx.hypot(dy).max(f32::EPSILON)
    };
    let [ax, ay] = line[0];
    let [bx, by] = line[1];
    let [cx, cy] = line[2];
    // The corners of a page turned by a quarter run the other way round.
    let turn = ((bx - ax) * (cy - by) - (by - ay) * (cx - bx)).signum();
    (0..4)
        .map(|i| (edge(i) * turn + 0.5).clamp(0., 1.))
        .fold(1., f32::min)
}

/// `source` with the marks multiplied in, each at its opacity.
fn multiply(source: &RenderImage, marks: &[Mark]) -> Option<Arc<RenderImage>> {
    let size = source.size(0);
    let (width, height) = (size.width.0 as u32, size.height.0 as u32);
    let mut pixels = source.as_bytes(0)?.to_vec();
    for mark in marks {
        let spans: Vec<_> = mark
            .lines
            .iter()
            .filter_map(|line| Some((line, span(line, 0, width)?, span(line, 1, height)?)))
            .collect();
        // Only the rows and columns the mark reaches: a page can hold hundreds of short marks.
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
                    *at = at.max(cover(line, [x as f32 + 0.5, y as f32 + 0.5]));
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

struct Copy {
    source: gpui::ImageId,
    marks: Vec<Mark>,
    pixels: Arc<RenderImage>,
}

/// The copies the last frame painted, plus scroll-invariant per-page highlight classification
/// and gesture-start snapshots.
#[derive(Default)]
pub(in crate::viewport) struct Multiplied {
    copies: Vec<Copy>,
    pages: HashMap<u32, CachedPage>,
    gesture: Option<GestureState>,
    #[cfg(test)]
    cache_builds: usize,
    #[cfg(test)]
    overlay_builds: usize,
}

impl Multiplied {
    /// Puts copies in place of the `pictures` the marks touch, and returns those no longer painted.
    fn apply<'a>(
        &mut self,
        marks: &[PageMark],
        pictures: impl Iterator<Item = (Bounds<Pixels>, &'a mut Arc<RenderImage>)>,
    ) -> Vec<Arc<RenderImage>> {
        let mut before = std::mem::take(&mut self.copies);
        for (bounds, picture) in pictures {
            let size = picture.size(0);
            let size = [size.width.0 as u32, size.height.0 as u32];
            let marks: Vec<Mark> = marks
                .iter()
                .filter_map(|mark| mark.in_picture(bounds, size))
                .collect();
            if marks.is_empty() {
                continue;
            }
            let same = |copy: &Copy| {
                copy.source == picture.id
                    && copy.marks.len() == marks.len()
                    && std::iter::zip(&copy.marks, &marks).all(|(a, b)| a.close_to(b))
            };
            let copy = if let Some(copy) = self.copies.iter().find(|copy| same(copy)) {
                copy.pixels.clone()
            } else {
                let copy = match before.iter().position(same) {
                    Some(index) => before.swap_remove(index),
                    None => match multiply(picture, &marks) {
                        Some(pixels) => Copy {
                            source: picture.id,
                            marks,
                            pixels,
                        },
                        None => continue,
                    },
                };
                let pixels = copy.pixels.clone();
                self.copies.push(copy);
                pixels
            };
            *picture = copy;
        }
        before.into_iter().map(|copy| copy.pixels).collect()
    }

    pub(in crate::viewport) fn clear(&mut self) {
        self.copies.clear();
        self.pages.clear();
        self.gesture = None;
    }

    #[cfg(test)]
    pub(in crate::viewport) fn contains(&self, image: &RenderImage) -> bool {
        self.copies.iter().any(|copy| copy.pixels.id == image.id)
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

fn local_mark(doc: &Document, entity: &Entity, placement: Placement) -> Option<LocalMark> {
    let page = *doc.pages.get(entity.page_index as usize)?;
    let placed = Placed { placement, page };
    let lines: Vec<Rect> = serde_json::from_value(entity.fields["quadPoints"].clone()).ok()?;
    let [red, green, blue] = kinds::rgb(entity.fields.get("color"))?;
    let opacity = entity.fields.get("opacity").and_then(Value::as_f64);
    let origin = placement.bounds.origin;
    let (ox, oy) = (f32::from(origin.x), f32::from(origin.y));
    let local_page = Bounds::new(Point::default(), placement.bounds.size);
    let lines = lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let corners = placed.corners(line);
            let local_corners = corners.map(|p| point(p.x - origin.x, p.y - origin.y));
            let bounds = placement::enclosing(local_corners).intersect(&local_page);
            let coords = corners.map(|p| [f32::from(p.x) - ox, f32::from(p.y) - oy]);
            LocalLine {
                index,
                corners: coords,
                bounds,
            }
        })
        .collect();
    Some(LocalMark {
        id: entity.identity.id.clone(),
        lines,
        ink: [blue, green, red].map(|channel| f32::from(channel) / 255.),
        opacity: opacity.unwrap_or(1.) as f32,
    })
}

/// Appends conservative page-local bounding rectangles for a separately painted non-highlight annotation.
fn push_overlays(ctx: &PageContext<'_>, entity: &Entity, out: &mut OverlayBands) {
    let doc = ctx.doc;
    let placement = ctx.placement;
    let scale_factor = ctx.scale_factor;
    let Some(&page) = doc.pages.get(entity.page_index as usize) else {
        return;
    };
    let placed = Placed { placement, page };
    let origin = placement.bounds.origin;
    let local = |p: Point<Pixels>| point(p.x - origin.x, p.y - origin.y);
    let clip = Bounds::new(Point::default(), placement.bounds.size);
    match entity.kind {
        Kind::TextBox => {
            if let Some(bounds) = ctx
                .label_pictures
                .bounds(doc, entity, ctx.held, scale_factor)
            {
                // Pad by one device pixel so scroll-dependent device-pixel snapping stays enclosed.
                let pad = px(1.0 / scale_factor.max(1.0));
                let local_bounds = Bounds::new(local(bounds.origin), bounds.size)
                    .dilate(pad)
                    .intersect(&clip);
                out.push(local_bounds);
            } else if let Some(frame) = Frame::of(entity, placed.page) {
                let corners = frame_corners(&placed, frame).map(local);
                for i in 0..4 {
                    push_segment_boxes(corners[i], corners[(i + 1) % 4], 0.5, clip, out);
                }
            }
        }
        Kind::PlacedImage => {
            let Some(frame) = Frame::of(entity, placed.page) else {
                return;
            };
            let corners = frame_corners(&placed, frame).map(local);
            if doc.pictures.borrow().holds(entity) {
                out.push(placement::enclosing(corners).intersect(&clip));
            } else {
                for i in 0..4 {
                    push_segment_boxes(corners[i], corners[(i + 1) % 4], 0.5, clip, out);
                }
            }
        }
        Kind::Note => {
            let Some(position) = rect_field(entity, "position") else {
                return;
            };
            let corners = placed.corners(position).map(local);
            let (mut cx_sum, mut cy_sum) = (0.0_f32, 0.0_f32);
            for corner in corners {
                cx_sum += f32::from(corner.x);
                cy_sum += f32::from(corner.y);
            }
            let center = point(px(cx_sum * 0.25), px(cy_sum * 0.25));
            let diameter = px(crate::ui::tokens::NOTE_ANCHOR_SIZE + 1.0);
            out.push(Bounds::centered_at(center, gpui::size(diameter, diameter)).intersect(&clip));
        }
        Kind::TextMarkup => {
            if is_highlight(entity) || kinds::rgb(entity.fields.get("color")).is_none() {
                return;
            }
            let lines: Vec<Rect> =
                serde_json::from_value(entity.fields["quadPoints"].clone()).unwrap_or_default();
            let subtype = entity.fields["subtype"].as_str().unwrap_or("Highlight");
            let quads = lines.into_iter().map(|r| {
                let (l, t, right, bottom) = (r.left, r.top, r.left + r.width, r.top + r.height);
                [[l, t], [right, t], [l, bottom], [right, bottom]].map(|p| {
                    let [x, y] = pdf_point(placed.page, p);
                    (x, y)
                })
            });
            let [a, b, c, d, e, f] = placed.placement.matrix;
            let (ox, oy) = (
                f64::from(f32::from(origin.x)),
                f64::from(f32::from(origin.y)),
            );
            let project = |(x, y)| {
                point(
                    px((a * x + c * y + e - ox) as f32),
                    px((b * x + d * y + f - oy) as f32),
                )
            };
            for stroke in strokes::strokes(subtype, quads) {
                let half_width = (stroke.width as f32 * placed.scale()).max(1.0) * 0.5;
                let mut prev = project(stroke.start);
                for segment in stroke.segments() {
                    match segment {
                        strokes::Segment::Line(end) => {
                            let end = project(end);
                            push_segment_boxes(prev, end, half_width, clip, out);
                            prev = end;
                        }
                        strokes::Segment::Curve(c1, c2, end) => {
                            let (c1, c2, end) = (project(c1), project(c2), project(end));
                            if let Some(rect) = enclosing_points(&[prev, c1, c2, end]) {
                                out.push(rect.dilate(px(half_width)).intersect(&clip));
                            }
                            prev = end;
                        }
                    }
                }
            }
        }
        Kind::Shape => {
            let width = placed.shape_width(entity);
            let half_width = width.max(1.0) * 0.5;
            let tool = entity.fields["tool"].as_str().unwrap_or("rectangle");
            let closed = shape_is_closed(entity);
            let filled = closed && kinds::rgb(entity.fields.get("fill")).is_some();
            for path in placed.shape_paths(entity) {
                let local_path: Vec<Point<Pixels>> = path.into_iter().map(local).collect();
                if matches!(tool, "line" | "arrow")
                    && let [a, b] = local_path[..]
                {
                    for (kind, tri) in line_arrowheads(entity, a, b, width) {
                        let tri_half = match kind {
                            ArrowKind::Closed => 0.0,
                            ArrowKind::Open => half_width,
                        };
                        if let Some(rect) = enclosing_points(&tri) {
                            out.push(rect.dilate(px(tri_half)).intersect(&clip));
                        }
                    }
                }
                if filled {
                    if let Some(rect) = enclosing_points(&local_path) {
                        out.push(rect.dilate(px(half_width)).intersect(&clip));
                    }
                } else {
                    match local_path.as_slice() {
                        [] => {}
                        [p] => {
                            if let Some(rect) = enclosing_points(&[*p]) {
                                out.push(rect.dilate(px(half_width)).intersect(&clip));
                            }
                        }
                        [first, .., last] => {
                            for edge in local_path.windows(2) {
                                push_segment_boxes(edge[0], edge[1], half_width, clip, out);
                            }
                            if closed {
                                push_segment_boxes(*last, *first, half_width, clip, out);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn build_page_cache(
    ctx: &PageContext<'_>,
    page_index: u32,
    key: PageKey,
    #[cfg(test)] overlay_builds: &mut usize,
) -> CachedPage {
    let doc = ctx.doc;
    let editing = key.editing_label.as_deref();
    let last_highlight = doc
        .painted_on(page_index)
        .enumerate()
        .filter(|(_, entity)| editing != Some(entity.identity.id.as_str()) && is_highlight(entity))
        .map(|(idx, _)| idx)
        .last();
    let Some(last_highlight) = last_highlight else {
        return CachedPage {
            key,
            highlights: Vec::new(),
            resting_multiplied: Vec::new(),
            resting_overlaid: Arc::new(OverlaidMap::new()),
        };
    };
    #[cfg(test)]
    {
        *overlay_builds += 1;
    }
    let mut bands = OverlayBands::new(f32::from(ctx.placement.bounds.size.height));
    let mut highlights = Vec::new();
    let mut resting_multiplied = Vec::new();
    let mut resting_overlaid = OverlaidMap::new();
    for (idx, entity) in doc.painted_on(page_index).enumerate() {
        if idx > last_highlight {
            break;
        }
        if editing == Some(entity.identity.id.as_str()) {
            continue;
        }
        if is_highlight(entity) {
            if let Some(mark) = local_mark(doc, entity, ctx.placement) {
                let mut multiplied_lines = Vec::new();
                for line in &mark.lines {
                    if bands.touches(line.bounds) {
                        resting_overlaid
                            .entry(mark.id.clone())
                            .or_default()
                            .push(line.index);
                        bands.push(line.bounds);
                    } else {
                        multiplied_lines.push(line.clone());
                    }
                }
                if !multiplied_lines.is_empty() {
                    resting_multiplied.push(LocalMark {
                        id: mark.id.clone(),
                        lines: multiplied_lines,
                        ink: mark.ink,
                        opacity: mark.opacity,
                    });
                }
                highlights.push(mark);
            }
        } else {
            push_overlays(ctx, entity, &mut bands);
        }
    }
    CachedPage {
        key,
        highlights,
        resting_multiplied,
        resting_overlaid: Arc::new(resting_overlaid),
    }
}

impl Viewer {
    /// Multiplies the unsaved highlights into the page pictures of `frame`.
    pub(in crate::viewport) fn multiply_highlights(
        &mut self,
        frame: &mut Painted,
        window: &Window,
    ) {
        let (marks, overlaid) = self.highlights(frame.held, window);
        frame.highlights = marks;
        frame.overlaid_highlights = overlaid;
        let images = frame.images.iter_mut();
        let fading = frame.fading.iter_mut().flat_map(|(_, images)| images);
        let pictures = images
            .map(|(bounds, image, _)| (*bounds, image))
            .chain(fading.map(|(bounds, image)| (*bounds, image)));
        self.retired_stand_ins
            .extend(self.multiplied.apply(&frame.highlights, pictures));
    }

    /// The highlights `paint_annotations` or, on a held picture, `paint_held_annotations` leaves out,
    /// and the per-line set of highlights that paint in the explicit overlay pass.
    fn highlights(&mut self, held: bool, window: &Window) -> (Vec<PageMark>, OverlaidHighlights) {
        let Some(doc) = &self.document else {
            return Default::default();
        };
        let Some(edits) = &doc.edits else {
            return Default::default();
        };
        let hold = self
            .page_turn_hold
            .as_ref()
            .filter(|hold| held && !self.quiet.on && hold.frame.document_id == doc.id);
        if held && hold.is_none() {
            return Default::default();
        }
        let sf = window.scale_factor();
        let editing_label = self.editor.editing_label();
        let erasing = self
            .editor
            .eraser
            .as_ref()
            .map_or(&[][..], |s| s.ids.as_slice());

        // Held page-turn frames render from `hold.frame.places` without touching the live cache.
        if let Some(hold) = hold {
            let places = hold.frame.places.as_slice();
            let mut marks = Vec::new();
            let mut overlaid = OverlaidHighlights::default();
            #[cfg(test)]
            let mut held_overlay_builds = 0usize;
            for place in places {
                let page_index = place.number as u32 - 1;
                let key = PageKey::of(doc, edits, &self.label_pictures, *place, sf, editing_label);
                let ctx = PageContext {
                    doc,
                    label_pictures: &self.label_pictures,
                    placement: *place,
                    held: Some(places),
                    scale_factor: sf,
                };
                let page = build_page_cache(
                    &ctx,
                    page_index,
                    key,
                    #[cfg(test)]
                    &mut held_overlay_builds,
                );
                overlaid.push_shared(Arc::clone(&page.resting_overlaid));
                for mark in &page.resting_multiplied {
                    if erasing.contains(&mark.id) {
                        continue;
                    }
                    marks.push(mark.to_full_page_mark(place.bounds, 1.0));
                }
            }
            return (marks, overlaid);
        }

        let carry = self
            .editor
            .carry
            .as_ref()
            .filter(|carry| carry.press.is_none() && carry.movable);
        let gesture_active = carry.is_some() || self.editor.eraser.is_some();
        let selected = &self.editor.selected;
        let shown: Vec<(u32, Placement)> = doc
            .text
            .placed_pages()
            .filter_map(|number| {
                let placement = doc.text.placement(number)?;
                Some((number as u32 - 1, placement))
            })
            .collect();

        // Keep the per-page cache bounded when scrolling through long documents.
        if self.multiplied.pages.len() > MAX_CACHED_PAGES {
            let doc_id = doc.id;
            self.multiplied.pages.retain(|page_index, cached| {
                cached.key.doc_id == doc_id
                    && shown.iter().any(|(shown_idx, _)| shown_idx == page_index)
            });
        }

        // Refresh cache entries for currently visible pages (O(1) hit across scroll/steady frames).
        for &(page_index, placement) in &shown {
            let key = PageKey::of(
                doc,
                edits,
                &self.label_pictures,
                placement,
                sf,
                editing_label,
            );
            let hit = self
                .multiplied
                .pages
                .get(&page_index)
                .is_some_and(|cached| cached.key == key);
            if !hit {
                #[cfg(test)]
                {
                    self.multiplied.cache_builds += 1;
                }
                let ctx = PageContext {
                    doc,
                    label_pictures: &self.label_pictures,
                    placement,
                    held: None,
                    scale_factor: sf,
                };
                let built = build_page_cache(
                    &ctx,
                    page_index,
                    key,
                    #[cfg(test)]
                    &mut self.multiplied.overlay_builds,
                );
                self.multiplied.pages.insert(page_index, built);
            }
        }

        if gesture_active {
            if self
                .multiplied
                .gesture
                .as_ref()
                .is_some_and(|state| state.doc_id != doc.id)
            {
                self.multiplied.gesture = None;
            }
            let gesture = self.multiplied.gesture.get_or_insert_with(|| GestureState {
                doc_id: doc.id,
                frozen: HashMap::new(),
            });
            for &(page_index, _) in &shown {
                gesture.frozen.entry(page_index).or_insert_with(|| {
                    self.multiplied
                        .pages
                        .get(&page_index)
                        .map(|cached| cached.resting_overlaid.clone())
                        .unwrap_or_default()
                });
            }
        } else {
            self.multiplied.gesture = None;
        }

        let mut marks = Vec::new();
        let mut overlaid = OverlaidHighlights::default();

        // Fast steady/scroll path when no gesture is active: O(1) Arc share for overlaid lines
        // and direct translation of only the pre-filtered resting multiplied marks.
        if !gesture_active {
            for &(page_index, placement) in &shown {
                let Some(cached) = self.multiplied.pages.get(&page_index) else {
                    continue;
                };
                overlaid.push_shared(Arc::clone(&cached.resting_overlaid));
                for mark in &cached.resting_multiplied {
                    marks.push(mark.to_full_page_mark(placement.bounds, 1.0));
                }
            }
            return (marks, overlaid);
        }

        // Active gesture path: keep gesture-start per-line classification frozen for resting,
        // erasing, and carried highlights so no line jumps blend mode mid-gesture.
        let frozen_map = |map: Option<&Arc<OverlaidMap>>, id: &str, line: usize| {
            map.is_some_and(|m| m.get(id).is_some_and(|lines| lines.contains(&line)))
        };

        // 1) Resting highlights.
        for &(page_index, placement) in &shown {
            let Some(cached) = self.multiplied.pages.get(&page_index) else {
                continue;
            };
            let page_overlaid = self
                .multiplied
                .gesture
                .as_ref()
                .and_then(|g| g.frozen.get(&page_index));
            if let Some(frozen) = page_overlaid {
                overlaid.push_shared(Arc::clone(frozen));
            }
            for mark in &cached.highlights {
                if erasing.contains(&mark.id) || (carry.is_some() && selected.contains(&mark.id)) {
                    continue;
                }
                if let Some(page_mark) = mark.to_page_mark(placement.bounds, 1.0, |line| {
                    frozen_map(page_overlaid, &mark.id, line)
                }) {
                    marks.push(page_mark);
                }
            }
        }

        // 2) Erasing highlights: keep each line's gesture-start blend mode at 0.25 preview opacity.
        for id in erasing {
            let Some(entity) = edits.get(id).filter(|entity| is_highlight(entity)) else {
                continue;
            };
            let page_index = entity.page_index;
            let Some(placement) = doc.text.placement(page_index as usize + 1) else {
                continue;
            };
            let page_overlaid = self
                .multiplied
                .gesture
                .as_ref()
                .and_then(|g| g.frozen.get(&page_index));
            let owned_mark;
            let mark = match self
                .multiplied
                .pages
                .get(&page_index)
                .and_then(|cached| cached.highlights.iter().find(|m| m.id == *id))
            {
                Some(mark) => mark,
                None => {
                    owned_mark = local_mark(doc, entity, placement);
                    let Some(mark) = owned_mark.as_ref() else {
                        continue;
                    };
                    mark
                }
            };
            if let Some(page_mark) = mark.to_page_mark(placement.bounds, 0.25, |line| {
                frozen_map(page_overlaid, id, line)
            }) {
                marks.push(page_mark);
            }
        }

        // 3) Carried highlights: keep each line's gesture-start blend mode at 0.7 preview opacity.
        if let Some(carry) = carry {
            for entity in selected
                .iter()
                .filter_map(|id| edits.get(id))
                .filter(|entity| {
                    editing_label != Some(entity.identity.id.as_str())
                        && !erasing.contains(&entity.identity.id)
                        && is_highlight(entity)
                })
            {
                let mut moved = entity.clone();
                if let Some(patch) = carry.selection_patch(entity, doc, window) {
                    moved.fields.extend(patch);
                }
                let page_index = moved.page_index;
                let Some(placement) = doc.text.placement(page_index as usize + 1) else {
                    continue;
                };
                let page_overlaid = self
                    .multiplied
                    .gesture
                    .as_ref()
                    .and_then(|g| g.frozen.get(&page_index));
                let Some(mark) = local_mark(doc, &moved, placement) else {
                    continue;
                };
                if let Some(page_mark) = mark.to_page_mark(placement.bounds, 0.7, |line| {
                    frozen_map(page_overlaid, &moved.identity.id, line)
                }) {
                    marks.push(page_mark);
                }
            }
        }

        (marks, overlaid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot_edit::PilotEdit;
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
        PageMark {
            page: bounds(),
            mark: Mark {
                lines,
                ink: [0., 1., 1.],
                opacity: 0.5,
            },
        }
    }

    fn line(left: f32, right: f32) -> [[f32; 2]; 4] {
        [[left, 50.], [right, 50.], [right, 60.], [left, 60.]]
    }

    fn shown(cache: &mut Multiplied, marks: &[PageMark]) -> (Arc<RenderImage>, usize) {
        thread_local!(static PAGE: Arc<RenderImage> = page());
        let mut picture = PAGE.with(Arc::clone);
        let retired = cache.apply(marks, [(bounds(), &mut picture)].into_iter());
        (picture, retired.len())
    }

    fn at(picture: &RenderImage, x: usize, y: usize) -> [u8; 4] {
        picture.as_bytes(0).unwrap().as_chunks().0[y * SIDE as usize + x]
    }

    fn draw_and_deliver(
        view: &gpui::Entity<Viewer>,
        cx: &mut gpui::VisualTestContext,
        fill_rgba: [u8; 4],
    ) {
        use super::settling::tests::deliver_drawn;
        for _ in 0..2 {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            view.update(cx, |viewer, _| {
                deliver_drawn(viewer, |_, key| {
                    image::RgbaImage::from_pixel(key.rect[2], key.rect[3], image::Rgba(fill_rgba))
                });
            });
        }
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }

    fn draw_order(
        view: &gpui::Entity<Viewer>,
        cx: &mut gpui::VisualTestContext,
    ) -> Vec<PaintedItem> {
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        view.read_with(cx, |viewer, _| viewer.painted_order.clone())
    }

    fn tile_pixel_at(
        view: &gpui::Entity<Viewer>,
        cx: &mut gpui::VisualTestContext,
        fx: f32,
        fy: f32,
    ) -> [u8; 4] {
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                let page = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .placement(1)
                    .unwrap()
                    .bounds;
                let pt = page.origin + point(page.size.width * fx, page.size.height * fy);
                let geometry = viewer.geometry.clone().unwrap();
                let placed = viewer.place(&geometry, viewer.scale_factor);
                let bounds = Bounds::new(point(px(0.), px(0.)), size(px(900.), px(700.)));
                let mut frame = viewer.frame(&placed, bounds, viewer.scale_factor);
                viewer.multiply_highlights(&mut frame, window);
                let (tile_bounds, image, _) = frame
                    .images
                    .iter()
                    .find(|(b, _, _)| b.contains(&pt))
                    .expect("tile covering sample point");
                let s = image.size(0);
                let (w, h) = (s.width.0 as usize, s.height.0 as usize);
                let tx = (f32::from(pt.x - tile_bounds.origin.x)
                    / f32::from(tile_bounds.size.width))
                .clamp(0., 1.);
                let ty = (f32::from(pt.y - tile_bounds.origin.y)
                    / f32::from(tile_bounds.size.height))
                .clamp(0., 1.);
                let x = ((tx * (w as f32 - 2.) + 1.).round() as usize).min(w - 1);
                let y = ((ty * (h as f32 - 2.) + 1.).round() as usize).min(h - 1);
                image.as_bytes(0).unwrap().as_chunks::<4>().0[y * w + x]
            })
        })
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

    #[gpui::test]
    fn a_highlight_over_a_separately_painted_picture_or_label_is_painted_after_it(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::{PAGE, editable_tab};
        use base64::Engine as _;
        use gpui::{Modifiers, MouseButton};

        let (dir, view, cx) = editable_tab("highlight-over-picture", cx);
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 4, image::Rgba([20, 40, 220, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let data_base64 = base64::engine::general_purpose::STANDARD.encode(png.into_inner());

        let (
            picture_id,
            label_id,
            highlight_id,
            picture_bounds_in_page,
            label_bounds,
            highlight_start,
        ) = view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let picture = serde_json::json!({
                "rect": {"left": 0.1, "top": 0.3, "width": 0.4, "height": 0.18},
                "rotation": 0,
                "image": {"sha256": "blue-square", "byteLength": 64, "dataBase64": data_base64},
            });
            let picture_id = edits.create(Kind::PlacedImage, 0, picture).unwrap();
            let label = serde_json::json!({
                "text": "Painted label",
                "fontSize": 14,
                "color": "#111827",
                "rotation": 0,
                "rect": {"left": 0.6, "top": 0.3, "width": 0.25, "height": 0.08},
            });
            let label_id = edits.create(Kind::TextBox, 0, label).unwrap();
            let line = [72., 720., 300., 720., 72., 680., 300., 680.];
            let highlight_id = edits
                .markup("Highlight", 0, PAGE, &[line], "#ffdf40", 0.5)
                .unwrap();
            viewer.commit_edits(edits, cx);
            let doc = viewer.document.as_ref().unwrap();
            let entity = doc.edits.as_ref().unwrap().get(&label_id).unwrap().clone();
            viewer.label_pictures.insert_for_test(doc, &entity);
            let page = doc.text.placement(1).unwrap();
            let b = page.bounds;
            let pic_rect = Bounds::new(
                b.origin + point(b.size.width * 0.1, b.size.height * 0.3),
                size(b.size.width * 0.4, b.size.height * 0.18),
            );
            let label_bounds = Bounds::new(
                b.origin + point(b.size.width * 0.6, b.size.height * 0.3),
                size(px(20.), px(20.)),
            );
            let hl_center = b.origin + point(b.size.width * 0.30, b.size.height * 0.116);
            (
                picture_id,
                label_id,
                highlight_id,
                pic_rect,
                label_bounds,
                hl_center,
            )
        });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);

        let pos = |items: &[PaintedItem], needle: &PaintedItem| {
            items.iter().position(|item| item == needle)
        };
        let overlay_pos = |items: &[PaintedItem], id: &str| {
            items.iter().position(|item| {
                matches!(item, PaintedItem::HighlightOverlay { id: shown, .. } if shown == id)
            })
        };

        // Disjoint on the page: highlight stays multiplied into the page tile, no overlay path.
        let order = draw_order(&view, cx);
        assert!(
            order.contains(&PaintedItem::PageTile { multiplied: true }),
            "disjoint highlight must stay multiplied in the page tile: {order:?}"
        );
        assert!(
            overlay_pos(&order, &highlight_id).is_none(),
            "disjoint highlight must not paint as an overlay: {order:?}"
        );

        // Drag the highlight across the picture and onto the label: during the drag it keeps its
        // gesture-start blend mode (multiplied, no mid-gesture jump); on drop onto the label it
        // switches to painting AFTER the label picture.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(highlight_id.clone()));
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_down(highlight_start, MouseButton::Left, Modifiers::none());
        let drag_to = picture_bounds_in_page.center();
        cx.simulate_mouse_move(drag_to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let order = draw_order(&view, cx);
        assert!(
            overlay_pos(&order, &highlight_id).is_none(),
            "carried highlight that started multiplied must not flip mid-drag: {order:?}"
        );

        let onto_label = label_bounds.center();
        cx.simulate_mouse_move(onto_label, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let order = draw_order(&view, cx);
        assert!(
            overlay_pos(&order, &highlight_id).is_none(),
            "carried highlight must stay in its gesture-start blend mode until drop: {order:?}"
        );
        cx.simulate_mouse_up(onto_label, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let order = draw_order(&view, cx);
        let label_at = pos(&order, &PaintedItem::LabelPicture(label_id));
        let hl_at = overlay_pos(&order, &highlight_id);
        assert!(
            matches!((label_at, hl_at), (Some(l), Some(h)) if h > l),
            "after dropping onto the label picture, highlight must paint after it: {order:?}"
        );

        // A second highlight created after the picture and overlapping it must also paint after it at rest.
        let resting_id = view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let line = [100., 500., 280., 500., 100., 460., 280., 460.];
            let id = edits
                .markup("Highlight", 0, PAGE, &[line], "#ffdf40", 0.5)
                .unwrap();
            viewer.commit_edits(edits, cx);
            id
        });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);
        let order = draw_order(&view, cx);
        let pic_at = pos(&order, &PaintedItem::Picture(picture_id.clone()));
        let rest_at = overlay_pos(&order, &resting_id);
        assert!(
            matches!((pic_at, rest_at), (Some(p), Some(h)) if h > p),
            "resting highlight after picture must paint after it: {order:?}"
        );

        // On a 90-degree rotated view, the resting highlight over the picture still paints after it.
        view.update(cx, |viewer, cx| {
            viewer.rotation = 90;
            cx.notify();
        });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);
        let order = draw_order(&view, cx);
        let pic_at = pos(&order, &PaintedItem::Picture(picture_id));
        let rest_at = overlay_pos(&order, &resting_id);
        assert!(
            matches!((pic_at, rest_at), (Some(p), Some(h)) if h > p),
            "rotated resting highlight after picture must paint after it: {order:?}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_erasing_highlight_keeps_its_blend_mode_at_reduced_opacity(cx: &mut gpui::TestAppContext) {
        use crate::viewport::tab::tests::{PAGE, editable_tab};
        use evb_pointer::{PointerSample, Source};
        use gpui::MouseButton;

        let (dir, view, cx) = editable_tab("erasing-highlight-preview", cx);

        let (unsaved_id, saved_id, shape_id, over_shape_id, page_center) =
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let saved: Entity = serde_json::from_value(serde_json::json!({
                    "kind": "text-markup",
                    "identity": {"id": "saved-hl", "pdfRef": "12 0 R"},
                    "pageIndex": 0,
                    "revision": 1,
                    "persistedRevision": 1,
                    "deleted": false,
                    "subtype": "Highlight",
                    "color": "#ffdf40",
                    "opacity": 0.5,
                    "quadPoints": [{"left": 0.1, "top": 0.25, "width": 0.4, "height": 0.05}],
                }))
                .unwrap();
                edits.import(vec![saved], "rev-1").unwrap();
                // Plain-page unsaved highlight at top (y ~ 0.09..0.14).
                let line = [72., 720., 300., 720., 72., 680., 300., 680.];
                let unsaved_id = edits
                    .markup("Highlight", 0, PAGE, &[line], "#ffdf40", 0.5)
                    .unwrap();
                // Earlier opaque shape + highlight overlapping it (y ~ 0.42..0.48).
                let shape = serde_json::json!({
                    "tool": "rectangle",
                    "rect": {"left": 0.1, "top": 0.40, "width": 0.35, "height": 0.10},
                    "strokeColor": "#1e3a8a",
                    "strokeWidth": 2,
                    "fill": "#3b82f6",
                    "opacity": 1.0,
                });
                let shape_id = edits.create(Kind::Shape, 0, shape).unwrap();
                let over_line = [100., 455., 260., 455., 100., 415., 260., 415.];
                let over_shape_id = edits
                    .markup("Highlight", 0, PAGE, &[over_line], "#ffdf40", 0.5)
                    .unwrap();
                viewer.commit_edits(edits, cx);
                let center = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .placement(1)
                    .unwrap()
                    .bounds
                    .center();
                (
                    unsaved_id,
                    "saved-hl".to_owned(),
                    shape_id,
                    over_shape_id,
                    center,
                )
            });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);

        // At rest: plain-page unsaved highlight is multiplied into the tile at 0.5 opacity;
        // highlight over the shape is overlaid.
        let order = draw_order(&view, cx);
        assert!(order.contains(&PaintedItem::PageTile { multiplied: true }));
        let full_px = tile_pixel_at(&view, cx, 0.30, 0.115);
        assert_ne!(full_px, [255, 255, 255, 255]);
        assert!(order.contains(&PaintedItem::HighlightOverlay {
            id: over_shape_id.clone(),
            line: 0,
            alpha: (0.5_f32 * 255.0).round() as u8,
        }));

        // During an erase gesture touching the plain-page unsaved highlight, the saved highlight,
        // AND the overlaid highlight:
        // - Plain-page unsaved & saved highlights STAY multiplied (no blend-mode jump!), tinted at 0.5 * 0.25.
        // - The overlaid highlight STAYS overlaid at 0.5 * 0.25 (no blend-mode jump!).
        let expected_erase_alpha = (0.5_f32 * 0.25 * 255.0).round() as u8;
        view.update(cx, |viewer, cx| {
            let sample = PointerSample::new(Source::Eraser);
            viewer.begin_eraser(page_center, MouseButton::Left, &sample);
            let eraser = viewer.editor.eraser.as_mut().unwrap();
            eraser.ids.push(unsaved_id.clone());
            eraser.ids.push(saved_id.clone());
            eraser.ids.push(over_shape_id.clone());
            cx.notify();
        });
        let order = draw_order(&view, cx);
        assert!(
            order.contains(&PaintedItem::PageTile { multiplied: true }),
            "erasing plain-page highlights must stay multiplied at 0.25 opacity: {order:?}"
        );
        assert!(
            !order.iter().any(|item| matches!(
                item,
                PaintedItem::HighlightOverlay { id, .. } if id == &unsaved_id || id == &saved_id
            )),
            "erasing plain-page highlights must not jump to alpha overlay: {order:?}"
        );
        assert!(
            order.contains(&PaintedItem::HighlightOverlay {
                id: over_shape_id.clone(),
                line: 0,
                alpha: expected_erase_alpha,
            }),
            "erasing overlaid highlight must keep overlay mode at preview opacity {expected_erase_alpha}: {order:?}"
        );
        // Tile pixels under both plain-page erasing highlights are tinted lighter than full 0.5 opacity
        // (blue channel of #ffdf40 multiplied at 0.125 vs 0.5).
        let erased_unsaved_px = tile_pixel_at(&view, cx, 0.30, 0.115);
        let erased_saved_px = tile_pixel_at(&view, cx, 0.30, 0.275);
        assert!(
            erased_unsaved_px[0] > full_px[0] && erased_unsaved_px[0] < 255,
            "erasing unsaved highlight must keep multiply at reduced 0.25 opacity (full={full_px:?}, erased={erased_unsaved_px:?})"
        );
        assert!(
            erased_saved_px[0] > full_px[0] && erased_saved_px[0] < 255,
            "erasing saved highlight must multiply at reduced 0.25 opacity (erased={erased_saved_px:?})"
        );

        // Erasing the shape underneath a resting overlaid highlight must not flip that highlight mid-erase.
        view.update(cx, |viewer, cx| {
            viewer.take_eraser();
            cx.notify();
        });
        let _ = draw_order(&view, cx);
        view.update(cx, |viewer, cx| {
            let sample = PointerSample::new(Source::Eraser);
            viewer.begin_eraser(page_center, MouseButton::Left, &sample);
            viewer.editor.eraser.as_mut().unwrap().ids.push(shape_id);
            cx.notify();
        });
        let order = draw_order(&view, cx);
        assert!(
            order.contains(&PaintedItem::HighlightOverlay {
                id: over_shape_id.clone(),
                line: 0,
                alpha: (0.5_f32 * 255.0).round() as u8,
            }),
            "erasing a shape must not flip its resting highlight mid-gesture: {order:?}"
        );

        // Cancelling the eraser restores full resting multiply on the plain-page highlight.
        view.update(cx, |viewer, cx| {
            viewer.take_eraser();
            cx.notify();
        });
        let _ = draw_order(&view, cx);
        assert_eq!(tile_pixel_at(&view, cx, 0.30, 0.115), full_px);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_highlight_over_an_earlier_shape_paints_after_the_shape(cx: &mut gpui::TestAppContext) {
        use crate::viewport::tab::tests::{PAGE, editable_tab};
        use gpui::{Modifiers, MouseButton};

        let (dir, view, cx) = editable_tab("highlight-over-shape", cx);
        let pos = |items: &[PaintedItem], needle: &PaintedItem| {
            items.iter().position(|item| item == needle)
        };
        let overlay_item = |items: &[PaintedItem], id: &str| {
            items.iter().enumerate().find_map(|(i, item)| match item {
                PaintedItem::HighlightOverlay {
                    id: shown, alpha, ..
                } if shown == id => Some((i, *alpha)),
                _ => None,
            })
        };

        let (
            before_id,
            filled_rect_id,
            over_filled_id,
            disjoint_id,
            hollow_rect_id,
            inside_hollow_id,
            across_hollow_id,
            before_center,
            filled_center,
        ) = view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let before_line = [72., 720., 220., 720., 72., 680., 220., 680.];
            let before_id = edits
                .markup("Highlight", 0, PAGE, &[before_line], "#ffdf40", 0.5)
                .unwrap();
            let filled_rect = serde_json::json!({
                "tool": "rectangle",
                "rect": {"left": 0.1, "top": 0.25, "width": 0.25, "height": 0.2},
                "strokeColor": "#1e3a8a",
                "strokeWidth": 2,
                "fill": "#3b82f6",
                "opacity": 1.0,
            });
            let filled_rect_id = edits.create(Kind::Shape, 0, filled_rect).unwrap();
            let over_line = [100., 545., 250., 545., 100., 500., 250., 500.];
            let over_filled_id = edits
                .markup("Highlight", 0, PAGE, &[over_line], "#ffdf40", 0.5)
                .unwrap();
            let disjoint_line = [400., 720., 550., 720., 400., 680., 550., 680.];
            let disjoint_id = edits
                .markup("Highlight", 0, PAGE, &[disjoint_line], "#ffdf40", 0.5)
                .unwrap();
            let hollow_rect = serde_json::json!({
                "tool": "rectangle",
                "rect": {"left": 0.55, "top": 0.25, "width": 0.37, "height": 0.3},
                "strokeColor": "#dc2626",
                "strokeWidth": 2,
                "fill": null,
                "opacity": 1.0,
            });
            let hollow_rect_id = edits.create(Kind::Shape, 0, hollow_rect).unwrap();
            let inside_line = [400., 505., 500., 505., 400., 468., 500., 468.];
            let inside_hollow_id = edits
                .markup("Highlight", 0, PAGE, &[inside_line], "#ffdf40", 0.5)
                .unwrap();
            let across_line = [400., 372., 500., 372., 400., 332., 500., 332.];
            let across_hollow_id = edits
                .markup("Highlight", 0, PAGE, &[across_line], "#ffdf40", 0.5)
                .unwrap();
            viewer.commit_edits(edits, cx);
            let page = viewer
                .document
                .as_ref()
                .unwrap()
                .text
                .placement(1)
                .unwrap()
                .bounds;
            let before_center =
                page.origin + point(page.size.width * 0.24, page.size.height * 0.116);
            let filled_center =
                page.origin + point(page.size.width * 0.225, page.size.height * 0.35);
            (
                before_id,
                filled_rect_id,
                over_filled_id,
                disjoint_id,
                hollow_rect_id,
                inside_hollow_id,
                across_hollow_id,
                before_center,
                filled_center,
            )
        });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);

        let order = draw_order(&view, cx);
        let filled_at = pos(&order, &PaintedItem::Shape(filled_rect_id.clone()));
        let over_at = overlay_item(&order, &over_filled_id);
        let expected_rest_alpha = (0.5_f32 * 255.0).round() as u8;
        assert!(
            matches!((filled_at, over_at), (Some(s), Some((h, a))) if h > s && a == expected_rest_alpha),
            "later highlight over opaque filled rect must paint after it: {order:?}"
        );
        assert!(
            overlay_item(&order, &disjoint_id).is_none(),
            "disjoint highlight must stay multiplied in the tile: {order:?}"
        );
        assert!(
            overlay_item(&order, &before_id).is_none(),
            "highlight created before the shape stays multiplied at rest: {order:?}"
        );
        assert!(
            overlay_item(&order, &inside_hollow_id).is_none(),
            "highlight inside the empty interior of an unfilled rect stays multiplied: {order:?}"
        );
        let hollow_at = pos(&order, &PaintedItem::Shape(hollow_rect_id));
        let across_at = overlay_item(&order, &across_hollow_id);
        assert!(
            matches!((hollow_at, across_at), (Some(s), Some((h, _))) if h > s),
            "highlight crossing an unfilled rect border must paint after it: {order:?}"
        );

        assert_ne!(
            tile_pixel_at(&view, cx, 0.75, 0.115),
            [255, 255, 255, 255],
            "disjoint highlight must multiply into the tile pixels"
        );
        assert_ne!(
            tile_pixel_at(&view, cx, 0.73, 0.385),
            [255, 255, 255, 255],
            "highlight inside hollow rect interior must multiply into the tile pixels"
        );
        assert_eq!(
            tile_pixel_at(&view, cx, 0.225, 0.34),
            [255, 255, 255, 255],
            "overlaid highlight over filled rect must not also multiply into the tile pixels"
        );

        let (chained_id, circle_id, over_circle_id, ink_id, over_ink_id) =
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let chained_line = [235., 545., 310., 545., 235., 500., 310., 500.];
                let chained_id = edits
                    .markup("Highlight", 0, PAGE, &[chained_line], "#86efac", 0.5)
                    .unwrap();
                let circle = serde_json::json!({
                    "tool": "circle",
                    "rect": {"left": 0.1, "top": 0.56, "width": 0.2, "height": 0.12},
                    "strokeColor": "#15803d",
                    "strokeWidth": 2,
                    "fill": "#22c55e",
                    "opacity": 1.0,
                });
                let circle_id = edits.create(Kind::Shape, 0, circle).unwrap();
                let circle_line = [90., 315., 160., 315., 90., 285., 160., 285.];
                let over_circle_id = edits
                    .markup("Highlight", 0, PAGE, &[circle_line], "#ffdf40", 0.5)
                    .unwrap();
                let ink_id = edits
                    .ink(0, &[vec![[0.45, 0.58], [0.75, 0.66]]], "#111827", 4., 1.)
                    .unwrap();
                let ink_line = [340., 315., 410., 315., 340., 285., 410., 285.];
                let over_ink_id = edits
                    .markup("Highlight", 0, PAGE, &[ink_line], "#ffdf40", 0.5)
                    .unwrap();
                viewer.commit_edits(edits, cx);
                (chained_id, circle_id, over_circle_id, ink_id, over_ink_id)
            });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);
        let order = draw_order(&view, cx);
        let over_at = overlay_item(&order, &over_filled_id);
        let chained_at = overlay_item(&order, &chained_id);
        assert!(
            matches!((over_at, chained_at), (Some((first, _)), Some((second, _))) if second > first),
            "highlight overlapping an earlier overlaid highlight must paint after it: {order:?}"
        );
        let circle_at = pos(&order, &PaintedItem::Shape(circle_id));
        let over_circle_at = overlay_item(&order, &over_circle_id);
        assert!(
            matches!((circle_at, over_circle_at), (Some(c), Some((h, _))) if h > c),
            "highlight over filled circle must paint after it: {order:?}"
        );
        let ink_at = pos(&order, &PaintedItem::Shape(ink_id));
        let over_ink_at = overlay_item(&order, &over_ink_id);
        assert!(
            matches!((ink_at, over_ink_at), (Some(i), Some((h, _))) if h > i),
            "highlight crossing an ink stroke must paint after it: {order:?}"
        );

        // Dragging a highlight keeps its gesture-start blend mode mid-drag (no colour jump):
        // `before_id` started multiplied so it stays multiplied while dragged over `filled_rect_id`.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(before_id.clone()));
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_down(before_center, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(filled_center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let order = draw_order(&view, cx);
        assert!(
            overlay_item(&order, &before_id).is_none(),
            "carried highlight that started multiplied must not flip to overlay mid-drag: {order:?}"
        );
        cx.simulate_mouse_up(filled_center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        // Conversely, dragging `over_filled_id` (which started overlaid) keeps it overlaid at
        // 0.7 carry opacity mid-drag, and switches to multiply only after dropping on plain paper.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(over_filled_id.clone()));
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_down(filled_center, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(before_center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let order = draw_order(&view, cx);
        let expected_carry_alpha = (0.5_f32 * 0.7 * 255.0).round() as u8;
        assert!(
            matches!(overlay_item(&order, &over_filled_id), Some((_, a)) if a == expected_carry_alpha),
            "carried highlight that started overlaid must stay overlaid at carry opacity mid-drag: {order:?}"
        );
        cx.simulate_mouse_up(before_center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let after_drop = draw_order(&view, cx);
        assert!(
            overlay_item(&after_drop, &over_filled_id).is_none(),
            "after dropping overlaid highlight onto plain paper, it returns to multiply: {after_drop:?}"
        );
        // Undo the drag so `over_filled_id` sits over `filled_rect_id` again for the rotation check.
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert!(edits.undo());
            viewer.commit_edits(edits, cx);
        });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);

        view.update(cx, |viewer, cx| {
            viewer.rotation = 90;
            cx.notify();
        });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);
        let order = draw_order(&view, cx);
        let filled_at = pos(&order, &PaintedItem::Shape(filled_rect_id));
        let over_at = overlay_item(&order, &over_filled_id);
        assert!(
            matches!((filled_at, over_at), (Some(s), Some((h, _))) if h > s),
            "rotated highlight over filled rect must still paint after it: {order:?}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_highlight_touching_a_squiggly_cubic_crest_paints_after_it_while_neighbour_multiplies(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::editable_tab;

        let (dir, view, cx) = editable_tab("squiggly-cubic-crest", cx);
        // Zoom in so the squiggly wave amplitude is several logical pixels and a highlight can
        // touch a cubic Bézier curve interior without intersecting any control-polygon chord.
        view.update(cx, |viewer, cx| {
            viewer.zoom = crate::viewport::Zoom::Manual(5.0);
            cx.notify();
        });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);

        let (crest_hl_id, neighbour_hl_id, diag_cross_id, diag_side_id) =
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                // Tall text quad so squiggly lift reaches 1.3 pt (= ~6.5 px at 5x zoom).
                let squiggly = serde_json::json!({
                    "subtype": "Squiggly",
                    "color": "#ef4444",
                    "opacity": 1.0,
                    "quadPoints": [{"left": 0.10, "top": 0.10, "width": 0.20, "height": 0.05}],
                });
                let squiggly_id = edits.create(Kind::TextMarkup, 0, squiggly).unwrap();
                // Inspect the first cubic segment's actual midpoint to place a tiny highlight
                // touching the cubic interior between the control-polygon edges.
                let doc = viewer.document.as_ref().unwrap();
                let page = doc.pages[0];
                let r = Rect {
                    left: 0.10,
                    top: 0.10,
                    width: 0.20,
                    height: 0.05,
                };
                let quad = [
                    [r.left, r.top],
                    [r.left + r.width, r.top],
                    [r.left, r.top + r.height],
                    [r.left + r.width, r.top + r.height],
                ]
                .map(|p| {
                    let [x, y] = pdf_point(page, p);
                    (x, y)
                });
                let stroke = strokes::strokes("Squiggly", std::iter::once(quad))
                    .next()
                    .unwrap();
                let strokes::Segment::Curve(c1, c2, end) = stroke.segments().next().unwrap() else {
                    panic!("expected cubic curve for squiggly");
                };
                let p0 = stroke.start;
                // Evaluate the cubic at t = 0.25 (inside the convex hull, strictly off all 3 chords).
                let eval = |t: f64| {
                    let u = 1.0 - t;
                    let x = u * u * u * p0.0
                        + 3.0 * u * u * t * c1.0
                        + 3.0 * u * t * t * c2.0
                        + t * t * t * end.0;
                    let y = u * u * u * p0.1
                        + 3.0 * u * u * t * c1.1
                        + 3.0 * u * t * t * c2.1
                        + t * t * t * end.1;
                    marker_point(page, [x, y])
                };
                let [mx, my] = eval(0.25);
                let _ = squiggly_id;
                let crest_hl = serde_json::json!({
                    "subtype": "Highlight",
                    "color": "#ffdf40",
                    "opacity": 0.5,
                    "quadPoints": [{"left": mx - 0.0001, "top": my - 0.0001, "width": 0.0002, "height": 0.0002}],
                });
                let crest_hl_id = edits.create(Kind::TextMarkup, 0, crest_hl).unwrap();

                // Ordinary neighbouring highlight on the next text line below the squiggly.
                let neighbour_hl = serde_json::json!({
                    "subtype": "Highlight",
                    "color": "#86efac",
                    "opacity": 0.5,
                    "quadPoints": [{"left": 0.10, "top": 0.17, "width": 0.20, "height": 0.02}],
                });
                let neighbour_hl_id = edits.create(Kind::TextMarkup, 0, neighbour_hl).unwrap();

                // Long diagonal arrow: crossing highlight overlays, off-side highlight still multiplies.
                let arrow = serde_json::json!({
                    "tool": "arrow",
                    "rect": {"left": 0.05, "top": 0.22, "width": 0.30, "height": 0.20},
                    "points": [{"x": 0.05, "y": 0.22}, {"x": 0.35, "y": 0.42}],
                    "strokeColor": "#111827",
                    "strokeWidth": 2.0,
                    "fill": null,
                    "opacity": 1.0,
                });
                edits.create(Kind::Shape, 0, arrow).unwrap();
                let diag_cross = serde_json::json!({
                    "subtype": "Highlight",
                    "color": "#ffdf40",
                    "opacity": 0.5,
                    "quadPoints": [{"left": 0.18, "top": 0.31, "width": 0.04, "height": 0.02}],
                });
                let diag_cross_id = edits.create(Kind::TextMarkup, 0, diag_cross).unwrap();
                let diag_side = serde_json::json!({
                    "subtype": "Highlight",
                    "color": "#86efac",
                    "opacity": 0.5,
                    "quadPoints": [{"left": 0.28, "top": 0.22, "width": 0.06, "height": 0.02}],
                });
                let diag_side_id = edits.create(Kind::TextMarkup, 0, diag_side).unwrap();

                viewer.commit_edits(edits, cx);
                (crest_hl_id, neighbour_hl_id, diag_cross_id, diag_side_id)
            });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);

        let overlaid =
            cx.update(|window, cx| view.update(cx, |viewer, _| viewer.highlights(false, window).1));
        assert!(
            overlaid.contains(&crest_hl_id, 0),
            "highlight touching a squiggly cubic crest must paint in the overlay pass"
        );
        assert!(
            !overlaid.contains(&neighbour_hl_id, 0),
            "ordinary neighbouring highlight beside the squiggly must still multiply"
        );
        assert!(
            overlaid.contains(&diag_cross_id, 0),
            "highlight crossing a diagonal arrow must paint in the overlay pass"
        );
        assert!(
            !overlaid.contains(&diag_side_id, 0),
            "highlight beside a long diagonal arrow must still multiply"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_shape_at_one_end_of_a_multiline_highlight_only_overlays_that_line_and_never_jumps_during_gesture(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::editable_tab;
        use gpui::{Modifiers, MouseButton};

        let (dir, view, cx) = editable_tab("multiline-per-line-and-gesture-stable", cx);
        let (shape_id, hl_id, shape_grab, shape_br, onto_line2, resize_target) =
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                // Earlier filled rectangle overlapping ONLY line 0 of the 3-line highlight,
                // with its top strip exposed above line 0 so a pointer drag grabs the shape.
                let shape = serde_json::json!({
                    "tool": "rectangle",
                    "rect": {"left": 0.12, "top": 0.06, "width": 0.20, "height": 0.08},
                    "strokeColor": "#1e3a8a",
                    "strokeWidth": 2.0,
                    "fill": "#3b82f6",
                    "opacity": 1.0,
                });
                let shape_id = edits.create(Kind::Shape, 0, shape).unwrap();
                let hl = serde_json::json!({
                    "subtype": "Highlight",
                    "color": "#ffdf40",
                    "opacity": 0.5,
                    "quadPoints": [
                        {"left": 0.10, "top": 0.11, "width": 0.45, "height": 0.04},
                        {"left": 0.10, "top": 0.24, "width": 0.45, "height": 0.04},
                        {"left": 0.10, "top": 0.37, "width": 0.45, "height": 0.04},
                    ],
                });
                let hl_id = edits.create(Kind::TextMarkup, 0, hl).unwrap();
                viewer.commit_edits(edits, cx);
                let b = viewer
                    .document
                    .as_ref()
                    .unwrap()
                    .text
                    .placement(1)
                    .unwrap()
                    .bounds;
                let shape_grab = b.origin + point(b.size.width * 0.22, b.size.height * 0.08);
                let shape_br = b.origin + point(b.size.width * 0.32, b.size.height * 0.14);
                let onto_line2 = b.origin + point(b.size.width * 0.22, b.size.height * 0.35);
                let resize_target = b.origin + point(b.size.width * 0.32, b.size.height * 0.27);
                (
                    shape_id,
                    hl_id,
                    shape_grab,
                    shape_br,
                    onto_line2,
                    resize_target,
                )
            });
        draw_and_deliver(&view, cx, [255, 255, 255, 255]);

        // 1) At rest: ONLY line 0 is overlaid; distant lines 1 and 2 stay multiplied in page tiles.
        let order = draw_order(&view, cx);
        let alpha = (0.5_f32 * 255.0).round() as u8;
        assert!(
            order.contains(&PaintedItem::HighlightOverlay {
                id: hl_id.clone(),
                line: 0,
                alpha,
            }),
            "line 0 touching the earlier shape must paint as an overlay: {order:?}"
        );
        assert!(
            !order.iter().any(|item| matches!(
                item,
                PaintedItem::HighlightOverlay { id, line, .. } if id == &hl_id && *line != 0
            )),
            "distant lines 1 and 2 must NOT switch to overlay: {order:?}"
        );
        assert_eq!(
            tile_pixel_at(&view, cx, 0.42, 0.13),
            [255, 255, 255, 255],
            "overlaid line 0 must not double-paint into tile pixels"
        );
        assert_ne!(
            tile_pixel_at(&view, cx, 0.30, 0.26),
            [255, 255, 255, 255],
            "distant line 1 must stay multiplied into tile pixels"
        );
        assert_ne!(
            tile_pixel_at(&view, cx, 0.30, 0.39),
            [255, 255, 255, 255],
            "distant line 2 must stay multiplied into tile pixels"
        );

        // 2) Move gesture: dragging the shape from line 0 onto line 2 must keep the gesture-start
        // classification (line 0 overlaid, lines 1 & 2 multiplied) until drop.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(shape_id.clone()));
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_down(shape_grab, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(onto_line2, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            assert!(
                viewer.editor.carry.is_some(),
                "move drag on shape must be active"
            );
        });
        let mid_move = draw_order(&view, cx);
        assert!(
            mid_move.contains(&PaintedItem::HighlightOverlay {
                id: hl_id.clone(),
                line: 0,
                alpha,
            }),
            "line 0 must not jump blend mode mid-move: {mid_move:?}"
        );
        assert!(
            !mid_move.iter().any(|item| matches!(
                item,
                PaintedItem::HighlightOverlay { id, line, .. } if id == &hl_id && *line != 0
            )),
            "lines 1 and 2 must not jump blend mode mid-move: {mid_move:?}"
        );
        // Drop onto line 2: now ONLY line 2 is overlaid; lines 0 and 1 multiply.
        cx.simulate_mouse_up(onto_line2, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let after_move = draw_order(&view, cx);
        assert!(
            after_move.contains(&PaintedItem::HighlightOverlay {
                id: hl_id.clone(),
                line: 2,
                alpha,
            }),
            "after dropping shape on line 2, line 2 must paint as overlay: {after_move:?}"
        );
        assert!(
            !after_move.iter().any(|item| matches!(
                item,
                PaintedItem::HighlightOverlay { id, line, .. } if id == &hl_id && *line != 2
            )),
            "after dropping shape on line 2, lines 0 and 1 must multiply: {after_move:?}"
        );

        // 3) Undo back to line 0, then resize the shape downward across line 1:
        // during the resize drag, classification stays frozen at gesture start (only line 0);
        // after release, lines 0 and 1 are overlaid while distant line 2 still multiplies.
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            assert!(edits.undo());
            viewer.commit_edits(edits, cx);
            viewer.editor.select(Some(shape_id));
            cx.notify();
        });
        cx.run_until_parked();
        let _ = draw_order(&view, cx);
        cx.simulate_mouse_down(shape_br, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(resize_target, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            assert!(
                viewer.editor.carry.is_some(),
                "resize drag on shape must be active"
            );
        });
        let mid_resize = draw_order(&view, cx);
        assert!(
            mid_resize.contains(&PaintedItem::HighlightOverlay {
                id: hl_id.clone(),
                line: 0,
                alpha,
            }) && !mid_resize.iter().any(|item| matches!(
                item,
                PaintedItem::HighlightOverlay { id, line, .. } if id == &hl_id && *line != 0
            )),
            "resizing a shape across line 1 must not flip line 1 mid-gesture: {mid_resize:?}"
        );
        cx.simulate_mouse_up(resize_target, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let after_resize = draw_order(&view, cx);
        assert!(
            after_resize.contains(&PaintedItem::HighlightOverlay {
                id: hl_id.clone(),
                line: 0,
                alpha,
            }) && after_resize.contains(&PaintedItem::HighlightOverlay {
                id: hl_id.clone(),
                line: 1,
                alpha,
            }) && !after_resize.iter().any(|item| matches!(
                item,
                PaintedItem::HighlightOverlay { id, line, .. } if id == &hl_id && *line == 2
            )),
            "after resize, lines 0 and 1 overlay while distant line 2 still multiplies: {after_resize:?}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn highlight_geometry_cache_reuses_across_scroll_skips_unhighlighted_pages_and_invalidates(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::tab::tests::{PAGE, editable_tab};

        let (dir, view, cx) = editable_tab("highlight-cache-invalidation", cx);

        // Page with only non-highlight shapes: skips overlay construction completely.
        let base = view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let rect = serde_json::json!({
                "tool": "rectangle",
                "rect": {"left": 0.1, "top": 0.2, "width": 0.3, "height": 0.1},
                "strokeColor": "#1e3a8a",
                "strokeWidth": 2.0,
                "fill": "#3b82f6",
                "opacity": 1.0,
            });
            edits.create(Kind::Shape, 0, rect).unwrap();
            viewer.commit_edits(edits, cx);
            viewer.multiplied.cache_builds = 0;
            viewer.multiplied.overlay_builds = 0;
            viewer.document.as_ref().unwrap().text.placement(1).unwrap()
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                let (marks, overlaid) = viewer.highlights(false, window);
                assert!(marks.is_empty() && overlaid.is_empty());
                assert_eq!(viewer.multiplied.cache_builds, 1);
                assert_eq!(
                    viewer.multiplied.overlay_builds, 0,
                    "page without highlights must skip building overlays"
                );
                // Scroll 10 frames: zero rebuilds.
                for step in 1..=10 {
                    let mut shifted = base;
                    shifted.bounds.origin.y -= px(4.0 * step as f32);
                    shifted.matrix[5] -= 4.0 * step as f64;
                    viewer
                        .document
                        .as_mut()
                        .unwrap()
                        .text
                        .place(std::iter::once(shifted));
                    let _ = viewer.highlights(false, window);
                }
                assert_eq!(viewer.multiplied.cache_builds, 1);
            });
        });

        // Add a highlight + label: invalidates edits_generation and builds once.
        let (label_id, before_builds) = view.update(cx, |viewer, cx| {
            let before_builds = viewer.multiplied.cache_builds;
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let label = serde_json::json!({
                "text": "Caption",
                "fontSize": 14,
                "color": "#111827",
                "rotation": 0,
                "rect": {"left": 0.1, "top": 0.4, "width": 0.3, "height": 0.08},
            });
            let label_id = edits.create(Kind::TextBox, 0, label).unwrap();
            let line = [72., 450., 280., 450., 72., 420., 280., 420.];
            edits
                .markup("Highlight", 0, PAGE, &[line], "#ffdf40", 0.5)
                .unwrap();
            viewer.commit_edits(edits, cx);
            (label_id, before_builds)
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                let _ = viewer.highlights(false, window);
                assert_eq!(viewer.multiplied.cache_builds, before_builds + 1);
                assert_eq!(viewer.multiplied.overlay_builds, 1);
                // Scroll 20 frames: zero rebuilds.
                for step in 1..=20 {
                    let mut shifted = base;
                    shifted.bounds.origin.y -= px(3.0 * step as f32);
                    shifted.matrix[5] -= 3.0 * step as f64;
                    viewer
                        .document
                        .as_mut()
                        .unwrap()
                        .text
                        .place(std::iter::once(shifted));
                    let _ = viewer.highlights(false, window);
                }
                assert_eq!(
                    viewer.multiplied.cache_builds,
                    before_builds + 1,
                    "scroll must hit cache"
                );
                // Zoom change (linear matrix change): rebuilds once.
                let mut zoomed = base;
                zoomed.matrix[0] *= 1.5;
                zoomed.matrix[3] *= 1.5;
                zoomed.bounds.size.width *= 1.5;
                zoomed.bounds.size.height *= 1.5;
                viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .text
                    .place(std::iter::once(zoomed));
                let _ = viewer.highlights(false, window);
                assert_eq!(
                    viewer.multiplied.cache_builds,
                    before_builds + 2,
                    "zoom change must invalidate cache"
                );
                // Label picture arrival: invalidates cache and rebuilds once.
                let doc = viewer.document.as_ref().unwrap();
                let entity = doc.edits.as_ref().unwrap().get(&label_id).unwrap().clone();
                viewer.label_pictures.insert_for_test(doc, &entity);
                let _ = viewer.highlights(false, window);
                assert_eq!(
                    viewer.multiplied.cache_builds,
                    before_builds + 3,
                    "label picture change must invalidate cache"
                );
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn measure_thousand_marks_per_page(cx: &mut gpui::TestAppContext) {
        use crate::viewport::tab::tests::editable_tab;
        use std::time::Instant;

        let build_mixed = |edits: &mut PilotEdit| {
            // 1,000 marks on page 0: 200 squigglies, 150 ink strokes, 150 rectangles, 500 2-line highlights.
            for i in 0..200 {
                let y = 0.02 + (i as f64) * 0.0046;
                let fields = serde_json::json!({
                    "subtype": "Squiggly",
                    "color": "#ef4444",
                    "opacity": 1.0,
                    "quadPoints": [{"left": 0.08, "top": y, "width": 0.35, "height": 0.004}],
                });
                edits.create(Kind::TextMarkup, 0, fields).unwrap();
            }
            for i in 0..150 {
                let y = 0.02 + (i as f64) * 0.0062;
                edits
                    .ink(
                        0,
                        &[vec![
                            [0.46, y],
                            [0.52, y + 0.002],
                            [0.58, y - 0.001],
                            [0.64, y + 0.002],
                            [0.70, y],
                        ]],
                        "#111827",
                        2.0,
                        1.0,
                    )
                    .unwrap();
            }
            for i in 0..150 {
                let y = 0.02 + (i as f64) * 0.0062;
                let fill = if i % 2 == 0 { Some("#3b82f6") } else { None };
                let fields = serde_json::json!({
                    "tool": "rectangle",
                    "rect": {"left": 0.74, "top": y, "width": 0.18, "height": 0.004},
                    "strokeColor": "#1e3a8a",
                    "strokeWidth": 1.5,
                    "fill": fill,
                    "opacity": 1.0,
                });
                edits.create(Kind::Shape, 0, fields).unwrap();
            }
            for i in 0..500 {
                let y = 0.015 + (i as f64) * 0.0019;
                let left = if i % 10 == 0 { 0.10 } else { 0.45 };
                let fields = serde_json::json!({
                    "subtype": "Highlight",
                    "color": if i % 2 == 0 { "#ffdf40" } else { "#86efac" },
                    "opacity": 0.45,
                    "quadPoints": [
                        {"left": left, "top": y, "width": 0.20, "height": 0.0014},
                        {"left": 0.72, "top": y + 0.0002, "width": 0.16, "height": 0.0014},
                    ],
                });
                edits.create(Kind::TextMarkup, 0, fields).unwrap();
            }
        };

        let (dir1, view1, cx1) = editable_tab("bench-1000-mixed", cx);
        let base1 = view1.update(cx1, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            build_mixed(&mut edits);
            assert_eq!(edits.on_page(0).count(), 1000);
            viewer.commit_edits(edits, cx);
            viewer.multiplied.cache_builds = 0;
            viewer.multiplied.overlay_builds = 0;
            viewer.document.as_ref().unwrap().text.placement(1).unwrap()
        });
        cx1.run_until_parked();
        let (mixed_cold_us, mixed_scroll60_us, mixed_marks, mixed_overlaid) =
            cx1.update(|window, cx| {
                view1.update(cx, |viewer, _| {
                    viewer.multiplied.pages.clear();
                    viewer.multiplied.cache_builds = 0;
                    viewer.multiplied.overlay_builds = 0;
                    let t0 = Instant::now();
                    let (marks, overlaid) = viewer.highlights(false, window);
                    let cold = t0.elapsed().as_micros();
                    let t1 = Instant::now();
                    for step in 1..=60 {
                        let mut shifted = base1;
                        shifted.bounds.origin.y -= px(2.0 * step as f32);
                        shifted.matrix[5] -= 2.0 * step as f64;
                        viewer
                            .document
                            .as_mut()
                            .unwrap()
                            .text
                            .place(std::iter::once(shifted));
                        let _ = std::hint::black_box(viewer.highlights(false, window));
                    }
                    let scroll60 = t1.elapsed().as_micros();
                    assert_eq!(viewer.multiplied.cache_builds, 1);
                    assert_eq!(viewer.multiplied.overlay_builds, 1);
                    (cold, scroll60, marks.len(), overlaid.line_count())
                })
            });

        let (dir2, view2, cx2) = editable_tab("bench-1000-no-hl", cx);
        let base2 = view2.update(cx2, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            for i in 0..400 {
                let y = 0.02 + (i as f64) * 0.0023;
                let fields = serde_json::json!({
                    "subtype": "Squiggly",
                    "color": "#ef4444",
                    "opacity": 1.0,
                    "quadPoints": [{"left": 0.08, "top": y, "width": 0.35, "height": 0.002}],
                });
                edits.create(Kind::TextMarkup, 0, fields).unwrap();
            }
            for i in 0..300 {
                let y = 0.02 + (i as f64) * 0.0031;
                edits
                    .ink(
                        0,
                        &[vec![[0.46, y], [0.55, y + 0.001], [0.64, y]]],
                        "#111827",
                        2.0,
                        1.0,
                    )
                    .unwrap();
            }
            for i in 0..300 {
                let y = 0.02 + (i as f64) * 0.0031;
                let fields = serde_json::json!({
                    "tool": "rectangle",
                    "rect": {"left": 0.74, "top": y, "width": 0.18, "height": 0.002},
                    "strokeColor": "#1e3a8a",
                    "strokeWidth": 1.5,
                    "fill": null,
                    "opacity": 1.0,
                });
                edits.create(Kind::Shape, 0, fields).unwrap();
            }
            assert_eq!(edits.on_page(0).count(), 1000);
            viewer.commit_edits(edits, cx);
            viewer.multiplied.cache_builds = 0;
            viewer.multiplied.overlay_builds = 0;
            viewer.document.as_ref().unwrap().text.placement(1).unwrap()
        });
        cx2.run_until_parked();
        let (nohl_cold_us, nohl_scroll60_us) = cx2.update(|window, cx| {
            view2.update(cx, |viewer, _| {
                viewer.multiplied.pages.clear();
                viewer.multiplied.cache_builds = 0;
                viewer.multiplied.overlay_builds = 0;
                let t0 = Instant::now();
                let (marks, overlaid) = viewer.highlights(false, window);
                let cold = t0.elapsed().as_micros();
                assert!(marks.is_empty() && overlaid.is_empty());
                let t1 = Instant::now();
                for step in 1..=60 {
                    let mut shifted = base2;
                    shifted.bounds.origin.y -= px(2.0 * step as f32);
                    shifted.matrix[5] -= 2.0 * step as f64;
                    viewer
                        .document
                        .as_mut()
                        .unwrap()
                        .text
                        .place(std::iter::once(shifted));
                    let _ = std::hint::black_box(viewer.highlights(false, window));
                }
                let scroll60 = t1.elapsed().as_micros();
                assert_eq!(viewer.multiplied.cache_builds, 1);
                assert_eq!(viewer.multiplied.overlay_builds, 0);
                (cold, scroll60)
            })
        });

        eprintln!(
            "BENCH_1000_AFTER mixed: cold={}us scroll60={}us (per_frame={}us) marks={} overlaid_lines={} | no_hl: cold={}us scroll60={}us (per_frame={}us)",
            mixed_cold_us,
            mixed_scroll60_us,
            mixed_scroll60_us / 60,
            mixed_marks,
            mixed_overlaid,
            nohl_cold_us,
            nohl_scroll60_us,
            nohl_scroll60_us / 60,
        );
        let _ = std::fs::remove_dir_all(dir1);
        let _ = std::fs::remove_dir_all(dir2);
    }
}
