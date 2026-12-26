//! Unsaved highlights. A saved one multiplies the page under it, and GPUI only paints over what it has:
//! the view multiplies them into its own copy of each page picture they touch.

use super::*;
use crate::viewport::Frame as Painted;
use gpui::RenderImage;
use std::{collections::HashSet, sync::Arc};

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

    fn touches_overlay(&self, overlay: &Overlay) -> bool {
        self.mark.lines.iter().any(|line| {
            let rect =
                placement::enclosing(line.map(|[x, y]| point(px(x), px(y)))).intersect(&self.page);
            !rect.is_empty() && overlay.touches(rect)
        })
    }
}

/// An earlier annotation painted after the page tiles, whose region a later highlight must paint over.
enum Overlay {
    Rect(Bounds<Pixels>),
    Path {
        bounds: Bounds<Pixels>,
        points: Vec<Point<Pixels>>,
        half_width: f32,
        closed: bool,
        filled: bool,
    },
}

impl Overlay {
    fn path(
        points: Vec<Point<Pixels>>,
        half_width: f32,
        closed: bool,
        filled: bool,
    ) -> Option<Self> {
        let first = *points.first()?;
        let bounds = points[1..]
            .iter()
            .fold(Bounds::new(first, gpui::Size::default()), |bounds, p| {
                bounds.union(&Bounds::new(*p, gpui::Size::default()))
            })
            .dilate(px(half_width));
        Some(Self::Path {
            bounds,
            points,
            half_width,
            closed,
            filled,
        })
    }

    fn touches(&self, rect: Bounds<Pixels>) -> bool {
        match self {
            Self::Rect(bounds) => !rect.intersect(bounds).is_empty(),
            Self::Path {
                bounds,
                points,
                half_width,
                closed,
                filled,
            } => {
                !rect.intersect(bounds).is_empty()
                    && path_touches_rect(points, *closed, *filled, *half_width, rect)
            }
        }
    }
}

fn segment_touches_rect(a: Point<Pixels>, b: Point<Pixels>, rect: Bounds<Pixels>) -> bool {
    let (ax, ay) = (f32::from(a.x), f32::from(a.y));
    let (dx, dy) = (f32::from(b.x) - ax, f32::from(b.y) - ay);
    let (left, right) = (f32::from(rect.left()), f32::from(rect.right()));
    let (top, bottom) = (f32::from(rect.top()), f32::from(rect.bottom()));
    let (mut t0, mut t1) = (0.0_f32, 1.0_f32);
    for (p, q) in [
        (-dx, ax - left),
        (dx, right - ax),
        (-dy, ay - top),
        (dy, bottom - ay),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                t0 = t0.max(r);
            } else {
                if r < t0 {
                    return false;
                }
                t1 = t1.min(r);
            }
        }
    }
    t0 <= t1
}

fn path_touches_rect(
    points: &[Point<Pixels>],
    closed: bool,
    filled: bool,
    half_width: f32,
    rect: Bounds<Pixels>,
) -> bool {
    let expanded = rect.dilate(px(half_width));
    let stroke = match points {
        [] => false,
        [p] => segment_touches_rect(*p, *p, expanded),
        [first, .., last] => {
            points
                .windows(2)
                .any(|edge| segment_touches_rect(edge[0], edge[1], expanded))
                || (closed && segment_touches_rect(*last, *first, expanded))
        }
    };
    stroke || (filled && eraser::point_in_polygon(rect.center(), points))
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

/// The copies the last frame painted.
#[derive(Default)]
pub(in crate::viewport) struct Multiplied(Vec<Copy>);

impl Multiplied {
    /// Puts copies in place of the `pictures` the marks touch, and returns those no longer painted.
    fn apply<'a>(
        &mut self,
        marks: &[PageMark],
        pictures: impl Iterator<Item = (Bounds<Pixels>, &'a mut Arc<RenderImage>)>,
    ) -> Vec<Arc<RenderImage>> {
        let mut before = std::mem::take(&mut self.0);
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
            let copy = if let Some(copy) = self.0.iter().find(|copy| same(copy)) {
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

    #[cfg(test)]
    pub(in crate::viewport) fn contains(&self, image: &RenderImage) -> bool {
        self.0.iter().any(|copy| copy.pixels.id == image.id)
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

fn page_mark(
    doc: &Document,
    entity: &Entity,
    held: Option<&[Placement]>,
    alpha: f32,
) -> Option<PageMark> {
    let placed = Placed::on(doc, entity, held)?;
    let lines: Vec<Rect> = serde_json::from_value(entity.fields["quadPoints"].clone()).ok()?;
    let [red, green, blue] = kinds::rgb(entity.fields.get("color"))?;
    let opacity = entity.fields.get("opacity").and_then(Value::as_f64);
    Some(PageMark {
        page: placed.placement.bounds,
        mark: Mark {
            lines: lines
                .into_iter()
                .map(|line| placed.corners(line).map(|p| [p.x.into(), p.y.into()]))
                .collect(),
            ink: [blue, green, red].map(|channel| f32::from(channel) / 255.),
            opacity: opacity.unwrap_or(1.) as f32 * alpha,
        },
    })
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

    fn push_overlays(
        &self,
        doc: &Document,
        entity: &Entity,
        held: Option<&[Placement]>,
        scale_factor: f32,
        out: &mut Vec<(u32, Overlay)>,
    ) {
        let page = entity.page_index;
        let mut push = |overlay: Overlay| out.push((page, overlay));
        match entity.kind {
            Kind::TextBox => {
                if let Some(bounds) = self.label_pictures.bounds(doc, entity, held, scale_factor) {
                    push(Overlay::Rect(bounds));
                } else if let Some(placed) = Placed::on(doc, entity, held)
                    && let Some(frame) = Frame::of(entity, placed.page)
                    && let Some(overlay) =
                        Overlay::path(frame_corners(&placed, frame).to_vec(), 0.5, true, false)
                {
                    push(overlay);
                }
            }
            Kind::PlacedImage => {
                let Some(placed) = Placed::on(doc, entity, held) else {
                    return;
                };
                let Some(frame) = Frame::of(entity, placed.page) else {
                    return;
                };
                let corners = frame_corners(&placed, frame);
                if doc.pictures.borrow().holds(entity) {
                    push(Overlay::Rect(placement::enclosing(corners)));
                } else if let Some(overlay) = Overlay::path(corners.to_vec(), 0.5, true, false) {
                    push(overlay);
                }
            }
            Kind::Note => {
                let Some(placed) = Placed::on(doc, entity, held) else {
                    return;
                };
                let Some(position) = rect_field(entity, "position") else {
                    return;
                };
                let corners = placed.corners(position);
                let (mut cx_sum, mut cy_sum) = (0.0_f32, 0.0_f32);
                for corner in corners {
                    cx_sum += f32::from(corner.x);
                    cy_sum += f32::from(corner.y);
                }
                let center = point(px(cx_sum * 0.25), px(cy_sum * 0.25));
                let diameter = px(crate::ui::tokens::NOTE_ANCHOR_SIZE + 1.0);
                push(Overlay::Rect(Bounds::centered_at(
                    center,
                    gpui::size(diameter, diameter),
                )));
            }
            Kind::TextMarkup => {
                if is_highlight(entity) || kinds::rgb(entity.fields.get("color")).is_none() {
                    return;
                }
                let Some(placed) = Placed::on(doc, entity, held) else {
                    return;
                };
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
                let project = |(x, y)| {
                    point(
                        px((a * x + c * y + e) as f32),
                        px((b * x + d * y + f) as f32),
                    )
                };
                for stroke in strokes::strokes(subtype, quads) {
                    let half_width = (stroke.width as f32 * placed.scale()).max(1.0) * 0.5;
                    let mut points = vec![project(stroke.start)];
                    for segment in stroke.segments() {
                        match segment {
                            strokes::Segment::Line(end) => points.push(project(end)),
                            strokes::Segment::Curve(c1, c2, end) => {
                                points.push(project(c1));
                                points.push(project(c2));
                                points.push(project(end));
                            }
                        }
                    }
                    if let Some(overlay) = Overlay::path(points, half_width, false, false) {
                        push(overlay);
                    }
                }
            }
            Kind::Shape => {
                let Some(placed) = Placed::on(doc, entity, held) else {
                    return;
                };
                let width = placed.shape_width(entity);
                let half_width = width.max(1.0) * 0.5;
                let tool = entity.fields["tool"].as_str().unwrap_or("rectangle");
                let closed = shape_is_closed(entity);
                let filled = closed && kinds::rgb(entity.fields.get("fill")).is_some();
                for path in placed.shape_paths(entity) {
                    if matches!(tool, "line" | "arrow")
                        && let [a, b] = path[..]
                    {
                        for (kind, tri) in line_arrowheads(entity, a, b, width) {
                            let (tri_closed, tri_filled, tri_half) = match kind {
                                ArrowKind::Closed => (true, true, 0.0),
                                ArrowKind::Open => (false, false, half_width),
                            };
                            if let Some(overlay) =
                                Overlay::path(tri.to_vec(), tri_half, tri_closed, tri_filled)
                            {
                                push(overlay);
                            }
                        }
                    }
                    if let Some(overlay) = Overlay::path(path, half_width, closed, filled) {
                        push(overlay);
                    }
                }
            }
        }
    }

    /// The highlights `paint_annotations` or, on a held picture, `paint_held_annotations` leaves out,
    /// and the IDs of highlights that paint in the explicit overlay pass (erasing previews and
    /// highlights touching an earlier separately painted picture, label, or vector overlay).
    fn highlights(&self, held: bool, window: &Window) -> (Vec<PageMark>, HashSet<String>) {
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
        let places = hold.map(|hold| hold.frame.places.as_slice());
        let carry = self
            .editor
            .carry
            .as_ref()
            .filter(|carry| !held && carry.press.is_none() && carry.movable);
        let erasing = self
            .editor
            .eraser
            .as_ref()
            .map_or(&[][..], |s| s.ids.as_slice());
        let selected = &self.editor.selected;
        let shown: Vec<usize> = places.map_or_else(
            || doc.text.placed_pages().collect(),
            |places| places.iter().map(|place| place.number).collect(),
        );
        let mut marks = Vec::new();
        let mut overlaid = HashSet::new();
        let mut overlays: Vec<(u32, Overlay)> = Vec::new();
        let sf = window.scale_factor();
        let push_mark_overlays =
            |page: u32, mark: &PageMark, overlays: &mut Vec<(u32, Overlay)>| {
                for line in &mark.mark.lines {
                    let rect = placement::enclosing(line.map(|[x, y]| point(px(x), px(y))))
                        .intersect(&mark.page);
                    if !rect.is_empty() {
                        overlays.push((page, Overlay::Rect(rect)));
                    }
                }
            };
        let mut record = |entity: &Entity,
                          alpha: f32,
                          held_places: Option<&[Placement]>,
                          force_overlay: bool| {
            if is_highlight(entity) {
                let mark = page_mark(doc, entity, held_places, alpha);
                let must_overlay = force_overlay
                    || mark.as_ref().is_some_and(|mark| {
                        overlays.iter().any(|(page, overlay)| {
                            *page == entity.page_index && mark.touches_overlay(overlay)
                        })
                    });
                if must_overlay {
                    overlaid.insert(entity.identity.id.clone());
                    if let Some(mark) = &mark {
                        push_mark_overlays(entity.page_index, mark, &mut overlays);
                    }
                } else if let Some(mark) = mark {
                    marks.push(mark);
                }
            } else {
                self.push_overlays(doc, entity, held_places, sf, &mut overlays);
            }
        };
        for entity in shown
            .into_iter()
            .flat_map(|number| doc.painted_on(number as u32 - 1))
        {
            if self.editor.editing_label() == Some(entity.identity.id.as_str())
                || erasing.contains(&entity.identity.id)
                || (carry.is_some() && selected.contains(&entity.identity.id))
            {
                continue;
            }
            record(entity, 1., places, false);
        }
        if !held {
            for id in erasing {
                if let Some(entity) = edits.get(id) {
                    record(entity, 0.25, None, true);
                }
            }
        }
        if let Some(carry) = carry {
            for entity in self
                .editor
                .image
                .iter()
                .chain(selected.iter().filter_map(|id| edits.get(id)))
                .filter(|entity| {
                    self.editor.editing_label() != Some(entity.identity.id.as_str())
                        && !erasing.contains(&entity.identity.id)
                })
            {
                let mut moved = entity.clone();
                if let Some(patch) = carry.selection_patch(entity, doc, window) {
                    moved.fields.extend(patch);
                }
                record(&moved, 0.7, None, false);
            }
        }
        (marks, overlaid)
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
        use super::settling::tests::deliver_drawn;
        use crate::viewport::tab::tests::{PAGE, editable_tab};
        use base64::Engine as _;
        use gpui::{Modifiers, MouseButton, VisualTestContext};

        let (dir, view, cx) = editable_tab("highlight-over-picture", cx);
        let draw_and_deliver = |view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext| {
            for _ in 0..2 {
                view.update(cx, |_, cx| cx.notify());
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                view.update(cx, |viewer, _| {
                    deliver_drawn(viewer, |_, key| {
                        image::RgbaImage::from_pixel(
                            key.rect[2],
                            key.rect[3],
                            image::Rgba([255, 255, 255, 255]),
                        )
                    });
                });
            }
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        };

        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 4, image::Rgba([20, 40, 220, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let data_base64 = base64::engine::general_purpose::STANDARD.encode(png.into_inner());

        // Highlight first (at top of page), unsaved picture below it (disjoint, both in viewport).
        let (highlight_id, picture_id, picture_bounds_in_page, highlight_start) =
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let line = [72., 720., 300., 720., 72., 680., 300., 680.];
                let highlight_id = edits
                    .markup("Highlight", 0, PAGE, &[line], "#ffdf40", 0.5)
                    .unwrap();
                let picture = serde_json::json!({
                    "rect": {"left": 0.1, "top": 0.3, "width": 0.4, "height": 0.18},
                    "rotation": 0,
                    "image": {"sha256": "blue-square", "byteLength": 64, "dataBase64": data_base64},
                });
                let picture_id = edits.create(Kind::PlacedImage, 0, picture).unwrap();
                viewer.commit_edits(edits, cx);
                let page = viewer.document.as_ref().unwrap().text.placement(1).unwrap();
                let b = page.bounds;
                let pic_rect = Bounds::new(
                    b.origin + point(b.size.width * 0.1, b.size.height * 0.3),
                    size(b.size.width * 0.4, b.size.height * 0.18),
                );
                let hl_center = b.origin + point(b.size.width * 0.30, b.size.height * 0.116);
                (highlight_id, picture_id, pic_rect, hl_center)
            });
        draw_and_deliver(&view, cx);

        // Add a label drawn as a picture on the right side of the same page.
        let (label_id, label_bounds) = view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let label = serde_json::json!({
                "text": "Painted label",
                "fontSize": 14,
                "color": "#111827",
                "rotation": 0,
                "rect": {"left": 0.6, "top": 0.3, "width": 0.25, "height": 0.08},
            });
            let label_id = edits.create(Kind::TextBox, 0, label).unwrap();
            viewer.commit_edits(edits, cx);
            let doc = viewer.document.as_ref().unwrap();
            let entity = doc.edits.as_ref().unwrap().get(&label_id).unwrap().clone();
            viewer.label_pictures.insert_for_test(doc, &entity);
            let page = doc.text.placement(1).unwrap().bounds;
            (
                label_id,
                Bounds::new(
                    page.origin + point(page.size.width * 0.6, page.size.height * 0.3),
                    size(px(20.), px(20.)),
                ),
            )
        });

        let draw_order = |view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext| {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            view.read_with(cx, |viewer, _| viewer.painted_order.clone())
        };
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

        // Drag the highlight across the unsaved picture: carried highlight must paint AFTER the picture.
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
        let pic_at = pos(&order, &PaintedItem::Picture(picture_id.clone()));
        let hl_at = overlay_pos(&order, &highlight_id);
        assert!(
            matches!((pic_at, hl_at), (Some(p), Some(h)) if h > p),
            "carried highlight must paint after the picture: {order:?}"
        );
        assert!(
            !order.contains(&PaintedItem::PageTile { multiplied: true }),
            "overlaid highlight must not also be multiplied into the page tile: {order:?}"
        );

        // Continue dragging the highlight onto the label drawn as a picture: must paint AFTER the label.
        let onto_label = label_bounds.center();
        cx.simulate_mouse_move(onto_label, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let order = draw_order(&view, cx);
        let label_at = pos(&order, &PaintedItem::LabelPicture(label_id.clone()));
        let hl_at = overlay_pos(&order, &highlight_id);
        assert!(
            matches!((label_at, hl_at), (Some(l), Some(h)) if h > l),
            "carried highlight must paint after the label picture: {order:?}"
        );
        cx.simulate_mouse_up(onto_label, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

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
        draw_and_deliver(&view, cx);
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
        draw_and_deliver(&view, cx);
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
    fn an_erasing_highlight_paints_its_translucent_preview_as_an_overlay(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::settling::tests::deliver_drawn;
        use crate::viewport::tab::tests::{PAGE, editable_tab};
        use evb_pointer::{PointerSample, Source};
        use gpui::{MouseButton, VisualTestContext};

        let (dir, view, cx) = editable_tab("erasing-highlight-preview", cx);
        let draw_and_deliver = |view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext| {
            for _ in 0..2 {
                view.update(cx, |_, cx| cx.notify());
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                view.update(cx, |viewer, _| {
                    deliver_drawn(viewer, |_, key| {
                        image::RgbaImage::from_pixel(
                            key.rect[2],
                            key.rect[3],
                            image::Rgba([255, 255, 255, 255]),
                        )
                    });
                });
            }
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        };
        let draw_order = |view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext| {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            view.read_with(cx, |viewer, _| viewer.painted_order.clone())
        };

        let (unsaved_id, saved_id, page_center) = view.update(cx, |viewer, cx| {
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
            let line = [72., 720., 300., 720., 72., 680., 300., 680.];
            let unsaved_id = edits
                .markup("Highlight", 0, PAGE, &[line], "#ffdf40", 0.5)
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
            (unsaved_id, "saved-hl".to_owned(), center)
        });
        draw_and_deliver(&view, cx);

        // At rest: unsaved highlight is multiplied into the tile, not an overlay.
        let order = draw_order(&view, cx);
        assert!(order.contains(&PaintedItem::PageTile { multiplied: true }));
        assert!(
            !order
                .iter()
                .any(|item| matches!(item, PaintedItem::HighlightOverlay { .. }))
        );

        // During an erase gesture touching both an unsaved and a saved highlight:
        // neither is multiplied into the tile, and both paint at reduced preview opacity (0.5 * 0.25).
        let expected_alpha = (0.5_f32 * 0.25 * 255.0).round() as u8;
        view.update(cx, |viewer, cx| {
            let sample = PointerSample::new(Source::Eraser);
            viewer.begin_eraser(page_center, MouseButton::Left, &sample);
            let eraser = viewer.editor.eraser.as_mut().unwrap();
            eraser.ids.push(unsaved_id.clone());
            eraser.ids.push(saved_id.clone());
            cx.notify();
        });
        let order = draw_order(&view, cx);
        assert!(
            !order.contains(&PaintedItem::PageTile { multiplied: true }),
            "erasing highlight must not stay multiplied in the tile: {order:?}"
        );
        assert!(
            order.contains(&PaintedItem::HighlightOverlay {
                id: unsaved_id.clone(),
                alpha: expected_alpha,
            }),
            "unsaved highlight being erased must paint at preview opacity {expected_alpha}: {order:?}"
        );
        assert!(
            order.contains(&PaintedItem::HighlightOverlay {
                id: saved_id,
                alpha: expected_alpha,
            }),
            "saved highlight being erased must paint at preview opacity {expected_alpha}: {order:?}"
        );

        // Cancelling the eraser returns the unsaved highlight to multiplied tile rendering.
        view.update(cx, |viewer, cx| {
            viewer.take_eraser();
            cx.notify();
        });
        let order = draw_order(&view, cx);
        assert!(order.contains(&PaintedItem::PageTile { multiplied: true }));
        assert!(!order.iter().any(|item| matches!(
            item,
            PaintedItem::HighlightOverlay { id, .. } if id == &unsaved_id
        )));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_highlight_over_an_earlier_shape_paints_after_the_shape(cx: &mut gpui::TestAppContext) {
        use super::settling::tests::deliver_drawn;
        use crate::viewport::tab::tests::{PAGE, editable_tab};
        use gpui::{Modifiers, MouseButton, VisualTestContext};

        let (dir, view, cx) = editable_tab("highlight-over-shape", cx);
        let draw_and_deliver = |view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext| {
            for _ in 0..2 {
                view.update(cx, |_, cx| cx.notify());
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                view.update(cx, |viewer, _| {
                    deliver_drawn(viewer, |_, key| {
                        image::RgbaImage::from_pixel(
                            key.rect[2],
                            key.rect[3],
                            image::Rgba([255, 255, 255, 255]),
                        )
                    });
                });
            }
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        };
        let draw_order = |view: &gpui::Entity<Viewer>, cx: &mut VisualTestContext| {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            view.read_with(cx, |viewer, _| viewer.painted_order.clone())
        };
        let pos = |items: &[PaintedItem], needle: &PaintedItem| {
            items.iter().position(|item| item == needle)
        };
        let overlay_item = |items: &[PaintedItem], id: &str| {
            items.iter().enumerate().find_map(|(i, item)| match item {
                PaintedItem::HighlightOverlay { id: shown, alpha } if shown == id => {
                    Some((i, *alpha))
                }
                _ => None,
            })
        };

        // 1) Earlier highlight (before shape), 2) opaque filled rectangle, 3) later overlapping highlight,
        // 4) later disjoint highlight, 5) unfilled hollow rectangle with an interior highlight and a border-crossing highlight.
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
            // Highlight created BEFORE the filled rect, at top-left (y in [0.09, 0.14]).
            let before_line = [72., 720., 220., 720., 72., 680., 220., 680.];
            let before_id = edits
                .markup("Highlight", 0, PAGE, &[before_line], "#ffdf40", 0.5)
                .unwrap();
            // Opaque filled rectangle covering x in [0.1, 0.35], y in [0.25, 0.45].
            let filled_rect = serde_json::json!({
                "tool": "rectangle",
                "rect": {"left": 0.1, "top": 0.25, "width": 0.25, "height": 0.2},
                "strokeColor": "#1e3a8a",
                "strokeWidth": 2,
                "fill": "#3b82f6",
                "opacity": 1.0,
            });
            let filled_rect_id = edits.create(Kind::Shape, 0, filled_rect).unwrap();
            // Highlight created AFTER the filled rect, overlapping its interior and extending slightly past its right edge.
            let over_line = [100., 545., 250., 545., 100., 500., 250., 500.];
            let over_filled_id = edits
                .markup("Highlight", 0, PAGE, &[over_line], "#ffdf40", 0.5)
                .unwrap();
            // Disjoint highlight created AFTER the filled rect, on the right (x ~ 0.65..0.9, y ~ 0.09..0.14).
            let disjoint_line = [400., 720., 550., 720., 400., 680., 550., 680.];
            let disjoint_id = edits
                .markup("Highlight", 0, PAGE, &[disjoint_line], "#ffdf40", 0.5)
                .unwrap();
            // Unfilled hollow rectangle covering x in [0.55, 0.92], y in [0.25, 0.55].
            let hollow_rect = serde_json::json!({
                "tool": "rectangle",
                "rect": {"left": 0.55, "top": 0.25, "width": 0.37, "height": 0.3},
                "strokeColor": "#dc2626",
                "strokeWidth": 2,
                "fill": null,
                "opacity": 1.0,
            });
            let hollow_rect_id = edits.create(Kind::Shape, 0, hollow_rect).unwrap();
            // Highlight strictly inside the empty interior of the hollow rect (x ~ 0.65..0.82, y ~ 0.36..0.41).
            let inside_line = [400., 505., 500., 505., 400., 468., 500., 468.];
            let inside_hollow_id = edits
                .markup("Highlight", 0, PAGE, &[inside_line], "#ffdf40", 0.5)
                .unwrap();
            // Highlight crossing the bottom edge of the hollow rect (y ~ 0.53..0.58).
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
        draw_and_deliver(&view, cx);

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
        let hollow_at = pos(&order, &PaintedItem::Shape(hollow_rect_id.clone()));
        let across_at = overlay_item(&order, &across_hollow_id);
        assert!(
            matches!((hollow_at, across_at), (Some(s), Some((h, _))) if h > s),
            "highlight crossing an unfilled rect border must paint after it: {order:?}"
        );

        // Verify drawn pixels of the multiplied page tiles: the disjoint and hollow-interior
        // highlights tint their tiles yellow while the area under `over_filled_id` remains white.
        let tile_pixel_at = |view: &gpui::Entity<Viewer>,
                             cx: &mut VisualTestContext,
                             fx: f32,
                             fy: f32|
         -> [u8; 4] {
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
        };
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

        // Chained overlap: a later highlight overlapping an already-overlaid highlight (without directly
        // touching the shape) also paints after it, and highlights over a filled circle or ink stroke
        // paint after those shapes too.
        let (chained_id, circle_id, over_circle_id, ink_id, over_ink_id) =
            view.update(cx, |viewer, cx| {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                // Overlaps `over_filled_id` on [235..250] in a different colour (so it stays a separate
                // highlight) while staying outside `filled_rect` (ends at 214.2) and `hollow_rect` (starts at 336.6).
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
        draw_and_deliver(&view, cx);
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

        // Dragging `before_id` onto the filled rect paints it as a carried overlay AFTER the shape.
        view.update(cx, |viewer, cx| {
            viewer.editor.select(Some(before_id.clone()));
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_down(before_center, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(filled_center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let order = draw_order(&view, cx);
        let filled_at = pos(&order, &PaintedItem::Shape(filled_rect_id.clone()));
        let carried_at = overlay_item(&order, &before_id);
        let expected_carry_alpha = (0.5_f32 * 0.7 * 255.0).round() as u8;
        assert!(
            matches!((filled_at, carried_at), (Some(s), Some((h, a))) if h > s && a == expected_carry_alpha),
            "carried highlight dragged over filled rect must paint after it at carry opacity: {order:?}"
        );
        cx.simulate_mouse_up(filled_center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        // Also check a rotated view (90 degrees): the highlight over the filled rect still paints after it.
        view.update(cx, |viewer, cx| {
            viewer.rotation = 90;
            cx.notify();
        });
        draw_and_deliver(&view, cx);
        let order = draw_order(&view, cx);
        let filled_at = pos(&order, &PaintedItem::Shape(filled_rect_id));
        let over_at = overlay_item(&order, &over_filled_id);
        assert!(
            matches!((filled_at, over_at), (Some(s), Some((h, _))) if h > s),
            "rotated highlight over filled rect must still paint after it: {order:?}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
