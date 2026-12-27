//! Scrollbars overlay the pane without changing page layout.
use super::{Drag, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::{
    layout::{AxisRange, Geometry, Scroll},
    shell::{settings::Settings, theme::Theme},
    ui::tokens,
};
use gpui::{
    AnyElement, App, Bounds, BoxShadow, InteractiveElement, IntoElement, ParentElement, Pixels,
    Point, Styled, Window, div, fill, point, px, rgba, size,
};

const WIDTH: f32 = 14.0;
const MIN_THUMB: f64 = 24.0;
const BUBBLE_HEIGHT: f32 = 24.0;
const BUBBLE_GAP: f32 = 8.0;
const BUBBLE_MARGIN: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Axis {
    Vertical,
    Horizontal,
}

pub(super) struct Bar {
    viewport: f64,
    track: f64,
    range: f64,
    offset: f64,
    top: f64,
    length: f64,
}

impl Bar {
    fn new(viewport: f64, track: f64, range: f64, scroll: f64) -> Option<Self> {
        if range <= 0.0 || track <= MIN_THUMB {
            return None;
        }
        let length = (track * viewport / (viewport + range)).max(MIN_THUMB);
        let top = (track - length) * (scroll / range).clamp(0.0, 1.0);
        Some(Self {
            viewport,
            track,
            range,
            offset: scroll,
            top,
            length,
        })
    }

    /// Keep the point the user grabbed under the pointer, even on a long
    /// document where the minimum thumb length dominates the ratio.
    fn scroll_at(&self, y: f64, grab: f64) -> f64 {
        ((y - grab) / (self.track - self.length)).clamp(0.0, 1.0) * self.range
    }

    fn page_delta(&self, y: f64) -> f64 {
        if y < self.top {
            -self.viewport
        } else if y >= self.top + self.length {
            self.viewport
        } else {
            0.0
        }
    }

    /// Vertical top of the floating page bubble centred beside the thumb,
    /// clamped inside the viewport with `BUBBLE_MARGIN` inset.
    fn bubble_top(&self, bubble_height: f64) -> f64 {
        let max_top = (self.track - bubble_height - BUBBLE_MARGIN).max(BUBBLE_MARGIN);
        (self.top + self.length / 2.0 - bubble_height / 2.0).clamp(BUBBLE_MARGIN, max_top)
    }
}

impl Viewer {
    /// Where the view is in single-page mode, as (rows passed, rows): the rows
    /// before the one shown and how far down inside it. Slack a zoom left is
    /// outside every row, so it does not move the position.
    pub(super) fn row_position(&self, geometry: &Geometry) -> (f64, f64) {
        let total = self.pages().len();
        let max_top = (geometry.content_height - geometry.viewport_height).max(0.0);
        (
            self.view_mode.row_index(self.page, total) as f64
                + self.scroll.top.clamp(0.0, max_top) / geometry.content_height.max(1.0),
            self.view_mode.row_count(total) as f64,
        )
    }

    /// Moves the view to `offset` of the vertical bar. In single-page mode the
    /// bar stands for every row, each as long as the one shown.
    fn scroll_bar_to(&mut self, offset: f64, from: f64) {
        if self.continuous {
            self.scroll_by(0.0, offset - from);
            return;
        }
        let Some(geometry) = &self.geometry else {
            return;
        };
        let total = self.pages().len();
        let rows = self.view_mode.row_count(total);
        let at = offset / geometry.content_height.max(1.0);
        // Between the foot of one row and the head of the next, the nearer wins.
        let gap = geometry.viewport_height / geometry.content_height.max(1.0);
        let row = ((at + gap / 2.0).floor().max(0.0) as usize).min(rows.saturating_sub(1));
        self.wheel.fence();
        self.editor.note_tooltip.dismiss_on_viewport_change();
        self.cancel_reveal();
        let changed = row != self.view_mode.row_index(self.page, total);
        if changed {
            self.scroll_dir.1 = if offset > from { 1 } else { -1 };
            self.entry.clear();
            self.position_page(self.view_mode.row_start(row));
        } else if (offset - from).abs() > 0.5 {
            self.cancel_pending_zoom_for_scroll();
        }
        let geometry = self.layout(self.viewport, self.scale_factor);
        let max_top = (geometry.content_height - geometry.viewport_height).max(0.0);
        let top = ((at - row as f64) * geometry.content_height).clamp(0.0, max_top);
        if (top - self.scroll.top).abs() > 0.5 {
            self.scroll.top = top;
            self.scroll.slack.y = 0.0;
            self.resize_anchor = None;
            self.rested = false;
            // Within one row the reader moved on; a new row keeps its hold.
            if !changed {
                self.clear_page_turn_hold();
            }
        }
    }

    fn scrollbar(&self, axis: Axis) -> Option<Bar> {
        let g = self.geometry.as_ref()?;
        let range = |along: Axis, range: AxisRange, position: f64, slack: f64| {
            // A held thumb keeps the range it was taken in, so it stays under the pointer.
            let held = matches!(self.drag, Some(Drag::Thumb(axis, _)) if axis == along);
            range.widened(if held || slack == 0.0 {
                slack
            } else {
                range.excess(position)
            })
        };
        let Scroll { left, top, slack } = self.scroll;
        let (first, last) = range(Axis::Vertical, g.vertical_range(), top, slack.y);
        // In single-page mode the bar stands for every row instead.
        let (range_y, offset_y) = if self.continuous {
            (last - first, top - first)
        } else {
            let (at, rows) = self.row_position(g);
            (
                rows * g.content_height - g.viewport_height,
                at * g.content_height,
            )
        };
        match axis {
            Axis::Vertical => Bar::new(g.viewport_height, g.viewport_height, range_y, offset_y),
            Axis::Horizontal => {
                let across = g.horizontal_range(top, None);
                let (min, max) = range(Axis::Horizontal, across, left, slack.x);
                let track = if range_y > 0.0 && g.viewport_height > MIN_THUMB {
                    g.viewport_width - f64::from(WIDTH)
                } else {
                    g.viewport_width
                };
                Bar::new(g.viewport_width, track, max - min, left - min)
            }
        }
    }

    /// Whether a scrollbar lies along the foot of the pane.
    pub(crate) fn has_bar_at_foot(&self) -> bool {
        self.scrollbar(Axis::Horizontal).is_some()
    }

    pub(super) fn scrollbar_at(&self, position: Point<Pixels>) -> Option<(Axis, Bar, f64)> {
        let x = f64::from(f32::from(position.x) - self.origin.0);
        let y = f64::from(f32::from(position.y) - self.origin.1);
        for (axis, along, across, edge) in [
            (Axis::Vertical, y, x, self.viewport.0),
            (Axis::Horizontal, x, y, self.viewport.1),
        ] {
            if across < edge - f64::from(WIDTH) || across >= edge {
                continue;
            }
            let Some(bar) = self.scrollbar(axis) else {
                continue;
            };
            if !(0.0..bar.track).contains(&along) {
                continue;
            }
            return Some((axis, bar, along));
        }
        None
    }

    pub(super) fn scrollbar_down(&mut self, position: Point<Pixels>) -> bool {
        let Some((axis, bar, along)) = self.scrollbar_at(position) else {
            return false;
        };
        let delta = bar.page_delta(along);
        if delta == 0.0 {
            // What a zoom left unused is not part of the range it is taken in.
            if let Some(geometry) = &self.geometry {
                self.scroll = geometry.scrolled(self.scroll, 0.0, 0.0);
            }
            self.drag = Some(Drag::Thumb(axis, along - bar.top));
        } else {
            match axis {
                Axis::Vertical => {
                    let to = (bar.offset + delta).clamp(0.0, bar.range);
                    self.scroll_bar_to(to, bar.offset);
                }
                Axis::Horizontal => self.scroll_by(delta, 0.0),
            }
        }
        true
    }

    pub(super) fn drag_thumb(&mut self, position: Point<Pixels>, axis: Axis, grab: f64) {
        if let Some(bar) = self.scrollbar(axis) {
            let (position, origin) = match axis {
                Axis::Vertical => (position.y, self.origin.1),
                Axis::Horizontal => (position.x, self.origin.0),
            };
            let to = bar.scroll_at(f64::from(f32::from(position) - origin), grab);
            let held = self.scroll.slack;
            match axis {
                Axis::Vertical => {
                    self.scroll_bar_to(to, bar.offset);
                    // In single-page mode the thumb names a row: the drag ends any slack.
                    if self.continuous {
                        self.scroll.slack.y = held.y;
                    }
                }
                Axis::Horizontal => {
                    self.scroll_by(to - bar.offset, 0.0);
                    self.scroll.slack.x = held.x;
                }
            }
        }
    }

    /// Floating localized page label and vertical position while dragging the
    /// scrollbar thumb (D44 item 1). Resolves the live page directly from
    /// `self.scroll` so the readout stays zero-frame-lag during fast drags.
    pub(super) fn scrollbar_bubble(&self, cx: &App) -> Option<(String, f32)> {
        // A fast drag shows the number once, in the middle of the pages.
        if !matches!(self.drag, Some(Drag::Thumb(Axis::Vertical, _)))
            || self.capture.active()
            || self.quiet.on
        {
            return None;
        }
        let bar = self.scrollbar(Axis::Vertical)?;
        let total = self.pages().len();
        if total == 0 {
            return None;
        }
        let page = match &self.geometry {
            Some(geometry) if self.continuous => self.indicated_page(geometry, self.scroll),
            _ => self.page,
        }
        .clamp(1, total);
        let page_text = self
            .document
            .as_ref()
            .and_then(|doc| doc.labels.label(page))
            .unwrap_or_else(|| page.to_string());
        let active = &cx.global::<Settings>().active;
        let label = active
            .strings
            .text("scanCleanup.preview.page")
            .replace("{page}", &page_text)
            .replace("{total}", &total.to_string());
        let scale = active.scale();
        let top = bar.bubble_top(f64::from(BUBBLE_HEIGHT * scale)) as f32;
        Some((label, top))
    }

    pub(super) fn scrollbar_page_bubble(&self, theme: Theme, cx: &App) -> Option<AnyElement> {
        let (label, top) = self.scrollbar_bubble(cx)?;
        let active = &cx.global::<Settings>().active;
        let scale = active.scale();
        let palette = crate::ui::contrast::palette(active.dark);
        let shadows: Vec<BoxShadow> = palette
            .shadow_sm
            .iter()
            .map(|shadow| BoxShadow {
                color: rgba(shadow.color).into(),
                offset: point(px(shadow.x), px(shadow.y)),
                blur_radius: px(shadow.blur),
                spread_radius: px(shadow.spread),
                inset: false,
            })
            .collect();
        Some(
            div()
                .id("scrollbar-page-bubble")
                .message(Voice::Quiet, label.clone())
                .absolute()
                .right(px(WIDTH + BUBBLE_GAP * scale))
                .top(px(top))
                .px(px(8.0 * scale))
                .py(px(3.0 * scale))
                .rounded(px(tokens::RADIUS_SM))
                .bg(theme.overlay)
                .border_1()
                .border_color(theme.border)
                .shadow(shadows)
                .text_size(px(tokens::FONT_SIZE_XS * scale))
                .text_color(theme.text)
                .whitespace_nowrap()
                .child(label)
                .into_any_element(),
        )
    }

    pub(super) fn paint_scrollbar(
        &self,
        bounds: Bounds<Pixels>,
        theme: Theme,
        window: &mut Window,
    ) {
        for axis in [Axis::Vertical, Axis::Horizontal] {
            let Some(bar) = self.scrollbar(axis) else {
                continue;
            };
            let width = px(WIDTH);
            let inset = px(3.0);
            let start = px(bar.top as f32);
            let length = px(bar.length as f32);
            let span = px(bar.track as f32);
            let (track, thumb) = match axis {
                Axis::Vertical => {
                    let origin = point(bounds.right() - width, bounds.top());
                    (
                        Bounds::new(origin, size(width, span)),
                        Bounds::new(
                            origin + point(inset, start),
                            size(width - inset * 2., length),
                        ),
                    )
                }
                Axis::Horizontal => {
                    let origin = point(bounds.left(), bounds.bottom() - width);
                    (
                        Bounds::new(origin, size(span, width)),
                        Bounds::new(
                            origin + point(start, inset),
                            size(length, width - inset * 2.),
                        ),
                    )
                }
            };
            let color = if matches!(self.drag, Some(Drag::Thumb(drag_axis, _)) if drag_axis == axis)
            {
                theme.primary
            } else {
                theme.muted.opacity(0.65)
            };
            window.paint_quad(fill(track, theme.chrome.opacity(0.68)));
            window.paint_quad(fill(thumb, color).corner_radii(px(4.0)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::PageBox;

    #[test]
    fn thumb_covers_the_visible_fraction_and_track_clicks_page() {
        assert!(Bar::new(800.0, 800.0, 0.0, 0.0).is_none());
        let bar = Bar::new(800.0, 800.0, 2400.0, 800.0).unwrap();
        assert_eq!((bar.top, bar.length), (200.0, 200.0));
        assert_eq!(bar.page_delta(199.0), -800.0);
        assert_eq!(bar.page_delta(200.0), 0.0);
        assert_eq!(bar.page_delta(399.0), 0.0);
        assert_eq!(bar.page_delta(400.0), 800.0);
    }

    #[test]
    fn minimum_thumb_traverses_all_21601_pages_without_a_jump_on_grab() {
        let height = 826.0;
        let content = 21601.0 * 1680.0;
        let middle = (content - height) / 2.0;
        let bar = Bar::new(height, height, content - height, middle).unwrap();
        assert_eq!(bar.length, MIN_THUMB);
        let grab = 7.0;
        assert_eq!(bar.scroll_at(bar.top + grab, grab), middle);
        assert_eq!(bar.scroll_at(height, grab), content - height);
        assert_eq!(bar.scroll_at(0.0, grab), 0.0);
    }

    #[test]
    fn bubble_top_tracks_thumb_center_and_clamps_to_viewport_edges() {
        let height = 800.0;
        let content = 2280.0 * 1000.0;
        let top_bar = Bar::new(height, height, content - height, 0.0).unwrap();
        assert_eq!(top_bar.bubble_top(24.0), BUBBLE_MARGIN);

        let mid_bar = Bar::new(height, height, content - height, (content - height) / 2.0).unwrap();
        assert!((mid_bar.bubble_top(24.0) - (height / 2.0 - 12.0)).abs() < 1e-6);

        let bottom_bar = Bar::new(height, height, content - height, content - height).unwrap();
        assert_eq!(bottom_bar.bubble_top(24.0), height - 24.0 - BUBBLE_MARGIN);
    }

    #[gpui::test]
    fn horizontal_thumb_tracks_visible_bounds_and_drags_to_both_ends(
        cx: &mut gpui::TestAppContext,
    ) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let bounds = Bounds::new(point(px(100.), px(40.)), size(px(400.), px(350.)));
            viewer.zoom = super::super::Zoom::FitWidth;
            viewer.prepare(bounds, 1.0, false, cx);
            assert!(viewer.scrollbar(Axis::Horizontal).is_none());

            viewer.zoom = super::super::Zoom::Manual(2.4);
            viewer.prepare(bounds, 1.0, false, cx);
            let geometry = viewer.geometry.as_ref().unwrap();
            let (left, right) = geometry.visible_horizontal_bounds(viewer.scroll.top, None);
            assert!(right > left);
            let bar = viewer.scrollbar(Axis::Horizontal).unwrap();
            assert_eq!(bar.track, 400. - f64::from(WIDTH));
            assert!(viewer.scrollbar_down(point(px(499.), px(389.))));
            assert!(!matches!(
                viewer.drag,
                Some(Drag::Thumb(Axis::Horizontal, _))
            ));

            viewer.scroll_by(left - viewer.scroll.left, 0.);
            let bar = viewer.scrollbar(Axis::Horizontal).unwrap();
            assert_eq!(bar.top, 0.);
            assert!(viewer.scrollbar_down(point(px(105.), px(389.))));
            let Some(Drag::Thumb(axis @ Axis::Horizontal, grab)) = viewer.drag else {
                panic!("expected horizontal thumb drag");
            };
            viewer.drag_thumb(point(px(500.), px(389.)), axis, grab);
            assert!((viewer.scroll.left - right).abs() < 1e-6);
            let bar = viewer.scrollbar(Axis::Horizontal).unwrap();
            assert!((bar.top + bar.length - bar.track).abs() < 1e-6);
            viewer.drag_thumb(point(px(100.), px(389.)), axis, grab);
            assert!((viewer.scroll.left - left).abs() < 1e-6);
            viewer.drag = None;
            assert!(viewer.scrollbar_down(point(px(480.), px(389.))));
            assert_eq!(viewer.scroll.left, (left + 400.).min(right));
        });
    }

    /// A zoom around a point can leave a narrow page off centre: the thumb
    /// moves it back evenly, and past the centre there is nothing.
    #[gpui::test]
    fn a_thumb_uses_up_the_slack_a_zoom_left(cx: &mut gpui::TestAppContext) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            use super::super::Zoom::Manual;
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(700.)));
            viewer.zoom = Manual(0.3);
            viewer.prepare(bounds, 1.0, false, cx);
            let page = viewer.geometry.as_ref().unwrap().page_rects[0];
            let edge = page.left + page.width - viewer.scroll.left;
            viewer.zoom_to(Manual(1.2), (edge, 40.0));
            viewer.prepare(bounds, 1.0, false, cx);
            let start = viewer.scroll;
            assert!(start.slack.x > 100.0);
            let bar = viewer.scrollbar(Axis::Horizontal).unwrap();
            let x = (bar.top + bar.length / 2.0) as f32;
            assert!(viewer.scrollbar_down(point(px(x), px(695.))));
            let Some(Drag::Thumb(axis, grab)) = viewer.drag else {
                panic!("expected a thumb drag");
            };
            for _ in 0..5 {
                viewer.drag_thumb(point(px(x - 20.0), px(695.)), axis, grab);
                viewer.prepare(bounds, 1.0, false, cx);
            }
            let step = 20.0 * bar.range / (bar.track - bar.length);
            assert!((start.left - viewer.scroll.left - step).abs() < 0.5);
            viewer.drag_thumb(point(px(-500.), px(695.)), axis, grab);
            viewer.drag = None;
            viewer.prepare(bounds, 1.0, false, cx);
            assert!(viewer.scroll.left.abs() < 1e-6);
            assert!(viewer.scrollbar(Axis::Horizontal).is_none());
        });
    }

    /// The thumb follows the mouse only while it moves: letting go moves nothing.
    #[gpui::test]
    fn letting_go_of_a_thumb_leaves_the_view(cx: &mut gpui::TestAppContext) {
        use super::super::Zoom::Manual;
        use gpui::{Modifiers, MouseButton::Left};
        let (dir, view, cx) = super::super::tab::tests::editable_tab("thumb-release", cx);
        for continuous in [true, false] {
            for axis in [Axis::Horizontal, Axis::Vertical] {
                view.update(cx, |viewer, cx| {
                    viewer.set_continuous(continuous);
                    viewer.zoom_to(Manual(0.1), viewer.centre());
                    cx.notify();
                });
                cx.run_until_parked();
                // Zooming in at the last corner leaves slack on both axes.
                view.update(cx, |viewer, cx| {
                    let page = *viewer.geometry.as_ref().unwrap().page_rects.last().unwrap();
                    let corner = (
                        page.left + page.width - viewer.scroll.left,
                        page.bottom() - viewer.scroll.top,
                    );
                    viewer.zoom_to(Manual(0.9), corner);
                    cx.notify();
                });
                cx.run_until_parked();
                let (from, to) = view.update(cx, |viewer, _| {
                    let bar = viewer.scrollbar(axis).unwrap();
                    let at = |along: f64| match axis {
                        Axis::Horizontal => (along, viewer.viewport.1 - 5.0),
                        Axis::Vertical => (viewer.viewport.0 - 5.0, along),
                    };
                    let window = |(x, y): (f64, f64)| {
                        point(
                            px(x as f32 + viewer.origin.0),
                            px(y as f32 + viewer.origin.1),
                        )
                    };
                    let middle = bar.top + bar.length / 2.0;
                    (window(at(middle)), window(at(middle - bar.top / 2.0)))
                });
                let start = view.update(cx, |viewer, _| viewer.scroll);
                cx.simulate_mouse_down(from, Left, Modifiers::none());
                cx.simulate_mouse_move(to, Left, Modifiers::none());
                let held = view.update(cx, |viewer, _| viewer.scroll);
                let what = format!("{axis:?}, continuous {continuous}");
                let (moved, slack) = match axis {
                    Axis::Horizontal => (start.left - held.left, held.slack.x),
                    Axis::Vertical => (start.top - held.top, held.slack.y),
                };
                assert!(moved.abs() > 20.0, "{what}: {start:?} {held:?}");
                // In single-page mode the thumb names a row and ends the slack.
                if continuous || axis == Axis::Horizontal {
                    assert!(slack > 20.0, "{what}: {held:?}");
                }
                cx.simulate_mouse_up(to, Left, Modifiers::none());
                cx.run_until_parked();
                view.update(cx, |viewer, _| {
                    assert!(viewer.drag.is_none());
                    assert_eq!(viewer.scroll, held, "{what}");
                });
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn scrollbar_page_bubble_tracks_live_drag_page_localized_and_hides_on_release(
        cx: &mut gpui::TestAppContext,
    ) {
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let page = PageBox {
                view_box: [0.0, 0.0, 462.0, 650.0],
                rotation: 0,
                user_unit: 1.0,
            };
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page; 2280];
            doc.pages_generation = doc.pages_generation.wrapping_add(1);
            viewer.continuous = true;
            viewer.zoom = super::super::Zoom::Manual(2.4);

            let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1200.0), px(800.0)));
            viewer.prepare(bounds, 1.0, false, cx);

            // Hidden at rest before grabbing the scrollbar thumb.
            assert!(viewer.scrollbar_bubble(cx).is_none());

            // Grab the thumb at the top of the track.
            assert!(viewer.scrollbar_down(point(px(1195.0), px(10.0))));
            let (label_start, top_start) = viewer
                .scrollbar_bubble(cx)
                .expect("bubble visible while dragging thumb");
            assert_eq!(label_start, "Page 1 of 2280");
            assert!((top_start - BUBBLE_MARGIN as f32).abs() < 1.0);

            // Drag to the middle of the track: label updates immediately from
            // `scroll` even before the next `prepare()` frame runs.
            let Some(Drag::Thumb(axis, grab)) = viewer.drag else {
                panic!("expected Drag::Thumb");
            };
            viewer.drag_thumb(point(px(1195.), px(400.0)), axis, grab);
            let (label_mid, top_mid) = viewer
                .scrollbar_bubble(cx)
                .expect("bubble visible mid-drag");
            assert!(
                label_mid.starts_with("Page 11") && label_mid.ends_with(" of 2280"),
                "expected mid-document page readout, got {label_mid}"
            );
            assert!(top_mid > 350.0 && top_mid < 450.0, "got top {top_mid}");

            // Drag near the bottom of the track.
            viewer.drag_thumb(point(px(1195.), px(795.0)), axis, grab);
            let (label_end, top_end) = viewer
                .scrollbar_bubble(cx)
                .expect("bubble visible near bottom");
            assert_eq!(label_end, "Page 2280 of 2280");
            assert!(top_end > 750.0 && top_end <= 800.0 - BUBBLE_MARGIN as f32);

            // Releasing the thumb immediately hides the bubble.
            viewer.drag = None;
            assert!(viewer.scrollbar_bubble(cx).is_none());

            // Key resolves cleanly across every bundled desktop locale.
            for (idx, (code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
                let template = crate::shell::catalog::Strings::new(idx)
                    .text("scanCleanup.preview.page")
                    .to_owned();
                assert!(
                    template.contains("{page}") && template.contains("{total}"),
                    "locale {code} missing placeholders in scanCleanup.preview.page: {template}"
                );
            }
        });
    }

    #[gpui::test]
    fn single_page_bar_stands_for_the_whole_document(cx: &mut gpui::TestAppContext) {
        use crate::layout::ViewMode;
        super::super::tab::tests::with_reader(cx, |viewer, _, cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
            let mut set = |viewer: &mut Viewer, pages, mode, zoom| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![super::super::tab::tests::PAGE; pages];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.continuous = false;
                viewer.view_mode = mode;
                viewer.zoom = zoom;
                viewer.prepare(bounds, 1.0, false, cx);
                viewer.jump(1);
            };
            let fit = super::super::Zoom::FitHeight;
            let tall = super::super::Zoom::Manual(2.);

            set(viewer, 1, ViewMode::Single, fit);
            assert!(viewer.scrollbar(Axis::Vertical).is_none());

            for (mode, rows, middle) in [(ViewMode::Single, 100, 51), (ViewMode::Facing, 50, 51)] {
                set(viewer, 100, mode, fit);
                let bar = viewer.scrollbar(Axis::Vertical).unwrap();
                assert_eq!((bar.offset, bar.top), (0., 0.));
                // Drag the thumb to the middle, the end and back.
                assert!(viewer.scrollbar_down(point(px(1195.), px(2.))));
                let Some(Drag::Thumb(axis, grab)) = viewer.drag else {
                    panic!("expected a thumb drag");
                };
                let height = viewer.scrollbar(axis).unwrap().length;
                let half = (800. - height) / 2. + grab + 1.;
                viewer.drag_thumb(point(px(1195.), px(half as f32)), axis, grab);
                assert_eq!(viewer.page, middle, "{mode:?}");
                viewer.drag_thumb(point(px(1195.), px(900.)), axis, grab);
                assert_eq!(viewer.page, viewer.view_mode.row_start(rows - 1));
                let bar = viewer.scrollbar(axis).unwrap();
                assert!((bar.top + bar.length - bar.track).abs() < 1., "{mode:?}");
                viewer.drag_thumb(point(px(1195.), px(0.)), axis, grab);
                assert_eq!(viewer.page, 1);
                viewer.drag = None;
                // A press below the thumb goes one row on.
                assert!(viewer.scrollbar_down(point(px(1195.), px(700.))));
                assert_eq!(viewer.page, viewer.view_mode.row_start(1));
            }

            // A tall page: the bar says how far down it the view is.
            set(viewer, 4, ViewMode::Single, tall);
            viewer.jump(3);
            viewer.scroll_by(0., 200.);
            let row = viewer.row_height() + 2. * crate::layout::GUTTER;
            let bar = viewer.scrollbar(Axis::Vertical).unwrap();
            assert!(
                (bar.offset - (2. * row + 200.)).abs() < 1.,
                "{}",
                bar.offset
            );
            viewer.scroll_bar_to(bar.offset + 100., bar.offset);
            assert_eq!(viewer.page, 3);
            assert!((viewer.scroll.top - 300.).abs() < 1.);
            set(viewer, 1, ViewMode::Single, tall);
            assert!(viewer.scrollbar(Axis::Vertical).is_some());
        });
    }

    /// A zoom near the foot of a short page leaves the view past the page's
    /// range. The thumb still names the page: dragging it up and down again
    /// stays there, and every page turn drops the slack.
    #[gpui::test]
    fn single_page_thumb_ignores_the_slack_a_zoom_left(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, MouseButton::Left, ScrollDelta, ScrollEvent};
        let (dir, view, cx) = super::super::tab::tests::editable_tab("thumb-slack", cx);
        let zoom_at_the_foot = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.zoom = super::super::Zoom::Manual(0.5);
                    viewer.jump(3);
                    let geometry = viewer.layout(viewer.viewport, viewer.scale_factor);
                    let page = geometry.rows[0].rect;
                    let at = (viewer.viewport.0 / 2., page.bottom() - 5.);
                    viewer.zoom_to(super::super::Zoom::Manual(0.8), at);
                    cx.notify();
                })
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert!(viewer.scroll.slack.y > 0. && viewer.scroll.top > 0.);
            });
        };
        // The thumb's middle, and how far one row is along the track.
        let thumb = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                let viewer = view.read(cx);
                let bar = viewer.scrollbar(Axis::Vertical).unwrap();
                let row = viewer.geometry.as_ref().unwrap().content_height;
                assert!((bar.offset - (viewer.page - 1) as f64 * row).abs() < 1.);
                let x = viewer.origin.0 + viewer.viewport.0 as f32 - WIDTH / 2.;
                let y = viewer.origin.1 + (bar.top + bar.length / 2.) as f32;
                let step = (row * (bar.track - bar.length) / bar.range) as f32;
                (point(px(x), px(y)), step)
            })
        };
        let at = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| (view.read(cx).page, view.read(cx).scroll))
        };
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![
                    PageBox {
                        view_box: [0., 0., 800., 300.],
                        rotation: 0,
                        user_unit: 1.,
                    };
                    6
                ];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                viewer.continuous = false;
                cx.notify();
            })
        });
        cx.run_until_parked();

        zoom_at_the_foot(cx);
        let (grab, step) = thumb(cx);
        cx.simulate_event(ScrollEvent {
            position: grab - point(px(200.), px(0.)),
            delta: ScrollDelta::Lines(point(0., -3.)),
            ..Default::default()
        });
        cx.run_until_parked();
        let (page, scroll) = at(cx);
        assert_eq!((page, scroll.slack.y, scroll.top), (4, 0., 0.));
        thumb(cx);

        zoom_at_the_foot(cx);
        let (grab, _) = thumb(cx);
        cx.simulate_mouse_down(grab, Left, Modifiers::none());
        for dy in [-3., 3., 4., 2., 5.] {
            cx.simulate_mouse_move(grab + point(px(0.), px(dy)), Left, Modifiers::none());
            cx.run_until_parked();
            assert_eq!(at(cx).0, 3, "after a move by {dy}");
        }
        cx.simulate_mouse_move(grab + point(px(0.), px(step)), Left, Modifiers::none());
        cx.run_until_parked();
        let (page, scroll) = at(cx);
        assert_eq!((page, scroll.slack.y, scroll.top), (4, 0., 0.));
        thumb(cx);
        cx.simulate_mouse_up(grab, Left, Modifiers::none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
