//! Unsaved highlights. A saved one multiplies the page under it, and GPUI only paints over what it has:
//! the view multiplies them into its own copy of each page picture they touch.

use super::*;
use crate::viewport::Frame as Painted;
use gpui::RenderImage;
use std::sync::Arc;

/// How far a corner may lie from where a copy has it, in picture pixels: window positions are `f32`.
const SAME_CORNER: f32 = 0.125;

/// One highlight: its lines as corner points in turning order, joined like the one path a Save writes.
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
    /// Painted sharp bands when the page is partially revealed; `None` means all of `page`.
    clips: Option<Vec<Bounds<Pixels>>>,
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
        let clips = self
            .clips
            .as_deref()
            .unwrap_or(std::slice::from_ref(&self.page));
        for &bounds in clips {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for line in &self.mark.lines {
                    fill(window, &line.map(|[x, y]| point(px(x), px(y))), ink.into());
                }
            });
        }
    }

    /// The highlight in the pixels of a page picture painted at `bounds`, which has a one pixel border.
    fn in_picture(&self, bounds: Bounds<Pixels>, size: [u32; 2]) -> Option<Mark> {
        if !self.page.contains(&bounds.center()) {
            return None;
        }
        let axis = |at: f32, start: Pixels, length: Pixels, pixels: u32| {
            (at - f32::from(start)) / f32::from(length) * (pixels as f32 - 2.) + 1.
        };
        let lines: Vec<_> = self
            .mark
            .lines
            .iter()
            .filter_map(|line| {
                let local = line.map(|[x, y]| {
                    [
                        axis(x, bounds.origin.x, bounds.size.width, size[0]),
                        axis(y, bounds.origin.y, bounds.size.height, size[1]),
                    ]
                });
                span(&local, 0, size[0])?;
                span(&local, 1, size[1])?;
                Some(local)
            })
            .collect();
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

/// An axis-aligned rectangle has constant coverage between its two edge
/// pixels, even on a fractional top or bottom row. Keep the original
/// signed-distance division at the edges, including for reversed corners.
fn rectangular([[ax, ay], [bx, by], [cx, cy], [dx, dy]]: [[f32; 2]; 4]) -> bool {
    (ax - cx).abs() >= f32::EPSILON
        && (ay - cy).abs() >= f32::EPSILON
        && ((ax == bx && by == cy && cx == dx && dy == ay)
            || (ay == by && bx == cx && cy == dy && dx == ax))
}

/// `source` with the marks multiplied in, each at its opacity.
fn multiply(source: &RenderImage, marks: &[Mark]) -> Option<Arc<RenderImage>> {
    let size = source.size(0);
    let (width, height) = (size.width.0 as u32, size.height.0 as u32);
    let mut pixels = source.as_bytes(0)?.to_vec();
    let mut spans = Vec::new();
    let mut covered = Vec::<f32>::new();
    for mark in marks {
        spans.clear();
        spans.extend(
            mark.lines
                .iter()
                .filter_map(|line| Some((line, span(line, 0, width)?, span(line, 1, height)?))),
        );
        // Only the rows and columns the mark reaches: a page can hold hundreds of short marks.
        let joined = |a: std::ops::Range<usize>, b: std::ops::Range<usize>| {
            a.start.min(b.start)..a.end.max(b.end)
        };
        let columns = spans.iter().map(|it| it.1.clone()).reduce(joined);
        let rows = spans.iter().map(|it| it.2.clone()).reduce(joined);
        let (Some(columns), Some(rows)) = (columns, rows) else {
            continue;
        };
        covered.resize(columns.len(), 0.);
        let mut full = None;
        for y in rows {
            covered.fill(0.);
            for (line, across, _) in spans.iter().filter(|(_, _, down)| down.contains(&y)) {
                let sample = |x| cover(line, [x as f32 + 0.5, y as f32 + 0.5]);
                let row = &mut covered[across.start - columns.start..across.end - columns.start];
                if row.len() > 3 && rectangular(**line) {
                    let last = row.len() - 1;
                    row[0] = row[0].max(sample(across.start));
                    row[last] = row[last].max(sample(across.end - 1));
                    let interior = sample(across.start + 1);
                    for at in &mut row[1..last] {
                        *at = at.max(interior);
                    }
                    // Only build a table when a single opaque-coverage span
                    // pays for it. Small marks always take the scalar path.
                    if interior == 1. && last > 256 && full.is_none() {
                        full = Some(mark.ink.map(|ink| {
                            let kept = 1. - mark.opacity * (1. - ink);
                            std::array::from_fn::<_, 256, _>(|v| (v as f32 * kept).round() as u8)
                        }));
                    }
                } else {
                    for (at, x) in row.iter_mut().zip(across.clone()) {
                        *at = at.max(sample(x));
                    }
                }
            }
            let row = &mut pixels.as_chunks_mut::<4>().0[y * width as usize..][columns.clone()];
            for (pixel, &coverage) in std::iter::zip(row, &covered) {
                if coverage == 0. {
                    continue;
                }
                if coverage == 1.
                    && let Some(table) = &full
                {
                    for (channel, values) in pixel.iter_mut().zip(table) {
                        *channel = values[*channel as usize];
                    }
                } else {
                    for (channel, ink) in std::iter::zip(pixel, mark.ink) {
                        let kept = 1. - coverage * mark.opacity * (1. - ink);
                        *channel = (f32::from(*channel) * kept).round() as u8;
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
    let projected: Vec<[[f32; 2]; 4]> = lines
        .into_iter()
        .map(|line| placed.corners(line).map(|p| [p.x.into(), p.y.into()]))
        .collect();
    let clips = if held.is_none() {
        let partial = doc
            .text
            .partial_painted_bounds(entity.page_index as usize + 1);
        if let Some(bands) = partial {
            let touches = projected.iter().any(|quad| {
                let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
                let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
                for [x, y] in quad {
                    min_x = min_x.min(*x);
                    min_y = min_y.min(*y);
                    max_x = max_x.max(*x);
                    max_y = max_y.max(*y);
                }
                let rect =
                    Bounds::from_corners(point(px(min_x), px(min_y)), point(px(max_x), px(max_y)));
                bands.iter().any(|band| band.intersects(&rect))
            });
            if !touches {
                return None;
            }
            Some(bands.to_vec())
        } else {
            None
        }
    } else {
        None
    };
    Some(PageMark {
        page: placed.placement.bounds,
        clips,
        mark: Mark {
            lines: projected,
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
        frame.highlights = self.highlights(frame.held, window);
        let pictures = frame
            .images
            .iter_mut()
            .map(|(bounds, image, _)| (*bounds, image));
        self.retired_stand_ins
            .extend(self.multiplied.apply(&frame.highlights, pictures));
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
            .filter(|hold| held && hold.frame.document_id == doc.id);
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
        PageMark {
            page: bounds(),
            clips: None,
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

    #[test]
    fn zoom_at_the_same_raster_size_repositions_an_existing_highlight() {
        let mut cache = Multiplied::default();
        let at_scale = |width: f32| {
            let mut mark = yellow(vec![line(100. + width * 0.25, 100. + width * 0.9)]);
            mark.page.size.width = px(width);
            mark
        };
        let (first, _) = shown(&mut cache, &[at_scale(10.49)]);
        let (settled, retired) = shown(&mut cache, &[at_scale(9.51)]);
        let (exact, _) = shown(&mut Multiplied::default(), &[at_scale(9.51)]);
        assert_ne!(at(&first, 9, 2), at(&settled, 9, 2));
        assert_eq!(retired, 1);
        assert_eq!(settled.as_bytes(0), exact.as_bytes(0));
    }

    #[test]
    fn zoom_highlights_match_scalar_edges_union_and_order() {
        let pixels = image::RgbaImage::from_fn(512, 40, |x, y| {
            image::Rgba([(x % 256) as u8, (y * 5) as u8, 255, 211])
        });
        let source = RenderImage::new([image::Frame::new(pixels)]);
        let rect = [
            [-3.2, 0.9823529],
            [467.7, 0.9823529],
            [467.7, 14.6],
            [-3.2, 14.6],
        ];
        let mut reversed = rect;
        reversed.reverse();
        reversed.rotate_left(1);
        let tilted = [[20., 4.], [39., 6.], [38., 16.], [19., 14.]];
        let tiny = [[10.1, 8.2], [10.3, 8.2], [10.3, 8.7], [10.1, 8.7]];
        let marks = [
            Mark {
                lines: vec![rect, tilted],
                ink: [0., 0.2, 0.],
                opacity: 1.,
            },
            Mark {
                lines: vec![reversed],
                ink: [0.22, 0., 0.8],
                opacity: 0.39,
            },
            Mark {
                lines: vec![tiny],
                ink: [0., 1., 1.],
                opacity: 0.8,
            },
        ];
        let actual = multiply(&source, &marks).unwrap();
        let mut reference = source.as_bytes(0).unwrap().to_vec();
        for (i, pixel) in reference.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % 512, i / 512);
            for mark in &marks {
                let coverage = mark
                    .lines
                    .iter()
                    .filter(|line| {
                        span(line, 0, 512).is_some_and(|r| r.contains(&x))
                            && span(line, 1, 40).is_some_and(|r| r.contains(&y))
                    })
                    .map(|line| cover(line, [x as f32 + 0.5, y as f32 + 0.5]))
                    .fold(0., f32::max);
                for (value, ink) in pixel.iter_mut().zip(mark.ink) {
                    *value = (f32::from(*value) * (1. - coverage * mark.opacity * (1. - ink)))
                        .round() as u8;
                }
            }
        }
        assert_eq!(actual.as_bytes(0).unwrap(), reference.as_slice());
    }
}
