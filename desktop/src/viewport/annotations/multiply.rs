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

    fn touches(&self, bounds: Bounds<Pixels>) -> bool {
        let bounds = bounds.intersect(&self.page);
        if bounds.is_empty() {
            return false;
        }
        self.mark.lines.iter().any(|line| {
            let rect = placement::enclosing(line.map(|[x, y]| point(px(x), px(y))));
            !rect.intersect(&bounds).is_empty()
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

    fn separately_painted_bounds(
        &self,
        doc: &Document,
        entity: &Entity,
        held: Option<&[Placement]>,
        scale_factor: f32,
    ) -> Option<Bounds<Pixels>> {
        match entity.kind {
            Kind::TextBox => self.label_pictures.bounds(doc, entity, held, scale_factor),
            Kind::PlacedImage => {
                if !doc.pictures.borrow().holds(entity) {
                    return None;
                }
                let placed = Placed::on(doc, entity, held)?;
                let frame = Frame::of(entity, placed.page)?;
                Some(placement::enclosing(frame_corners(&placed, frame)))
            }
            _ => None,
        }
    }

    /// The highlights `paint_annotations` or, on a held picture, `paint_held_annotations` leaves out,
    /// and the IDs of highlights that touch a preceding separately painted picture and stay as overlays.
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
        let mut rasters: Vec<(u32, Bounds<Pixels>)> = Vec::new();
        let sf = window.scale_factor();
        let mut record = |entity: &Entity, alpha: f32, held_places: Option<&[Placement]>| {
            if is_highlight(entity) {
                if let Some(mark) = page_mark(doc, entity, held_places, alpha) {
                    if rasters
                        .iter()
                        .any(|(page, bounds)| *page == entity.page_index && mark.touches(*bounds))
                    {
                        overlaid.insert(entity.identity.id.clone());
                    } else {
                        marks.push(mark);
                    }
                }
            } else if let Some(bounds) =
                self.separately_painted_bounds(doc, entity, held_places, sf)
            {
                rasters.push((entity.page_index, bounds));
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
            record(entity, 1., places);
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
                record(&moved, 0.7, None);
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

        // Disjoint on the page: highlight stays multiplied into the page tile, no overlay path.
        let order = draw_order(&view, cx);
        assert!(
            order.contains(&PaintedItem::PageTile { multiplied: true }),
            "disjoint highlight must stay multiplied in the page tile: {order:?}"
        );
        assert!(
            pos(&order, &PaintedItem::HighlightOverlay(highlight_id.clone())).is_none(),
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
        let hl_at = pos(&order, &PaintedItem::HighlightOverlay(highlight_id.clone()));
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
        let hl_at = pos(&order, &PaintedItem::HighlightOverlay(highlight_id.clone()));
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
        let rest_at = pos(&order, &PaintedItem::HighlightOverlay(resting_id.clone()));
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
        let rest_at = pos(&order, &PaintedItem::HighlightOverlay(resting_id));
        assert!(
            matches!((pic_at, rest_at), (Some(p), Some(h)) if h > p),
            "rotated resting highlight after picture must paint after it: {order:?}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
