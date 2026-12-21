//! The vertical scrollbar overlays the page gutter. Its track covers the
//! entire document, including rows beyond the browser's physical scroll limit.
use super::{Drag, Viewer};
use crate::{
    shell::{settings::Settings, theme::Theme},
    ui::tokens,
};
use gpui::{
    AnyElement, App, Bounds, BoxShadow, InteractiveElement, IntoElement, ParentElement, Pixels,
    Point, Role, StatefulInteractiveElement, Styled, Window, div, fill, point, px, rgba, size,
};

const WIDTH: f32 = 14.0;
const MIN_THUMB: f64 = 24.0;
const BUBBLE_HEIGHT: f32 = 24.0;
const BUBBLE_GAP: f32 = 8.0;
const BUBBLE_MARGIN: f64 = 8.0;

struct Bar {
    viewport: f64,
    range: f64,
    top: f64,
    length: f64,
}

impl Bar {
    fn new(viewport: f64, content: f64, scroll: f64) -> Option<Self> {
        if content <= viewport || viewport <= MIN_THUMB {
            return None;
        }
        let range = content - viewport;
        let length = (viewport * viewport / content).max(MIN_THUMB);
        let top = (viewport - length) * (scroll / range).clamp(0.0, 1.0);
        Some(Self {
            viewport,
            range,
            top,
            length,
        })
    }

    /// Keep the point the user grabbed under the pointer, even on a long
    /// document where the minimum thumb length dominates the ratio.
    fn scroll_at(&self, y: f64, grab: f64) -> f64 {
        ((y - grab) / (self.viewport - self.length)).clamp(0.0, 1.0) * self.range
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
        let max_top = (self.viewport - bubble_height - BUBBLE_MARGIN).max(BUBBLE_MARGIN);
        (self.top + self.length / 2.0 - bubble_height / 2.0).clamp(BUBBLE_MARGIN, max_top)
    }
}

impl Viewer {
    fn scrollbar(&self) -> Option<Bar> {
        let g = self.geometry.as_ref()?;
        Bar::new(g.viewport_height, g.content_height, self.scroll.top)
    }

    pub(super) fn scrollbar_down(&mut self, position: Point<Pixels>) -> bool {
        if f32::from(position.x) < self.origin.0 + self.viewport.0 as f32 - WIDTH {
            return false;
        }
        let Some(bar) = self.scrollbar() else {
            return false;
        };
        let y = f64::from(f32::from(position.y) - self.origin.1);
        let delta = bar.page_delta(y);
        if delta == 0.0 {
            self.drag = Some(Drag::Thumb(y - bar.top));
        } else {
            self.scroll_by(0.0, delta);
        }
        true
    }

    pub(super) fn drag_thumb(&mut self, y: Pixels, grab: f64) {
        if let Some(bar) = self.scrollbar() {
            let top = bar.scroll_at(f64::from(f32::from(y) - self.origin.1), grab);
            self.scroll_by(0.0, top - self.scroll.top);
        }
    }

    /// Floating localized page label and vertical position while dragging the
    /// scrollbar thumb (D44 item 1). Resolves the live page directly from
    /// `self.scroll` so the readout stays zero-frame-lag during fast drags.
    pub(super) fn scrollbar_bubble(&self, cx: &App) -> Option<(String, f32)> {
        if !matches!(self.drag, Some(Drag::Thumb(_))) || self.capture.active() {
            return None;
        }
        let bar = self.scrollbar()?;
        let total = self.pages().len();
        if total == 0 {
            return None;
        }
        let page = match &self.geometry {
            Some(geometry) if self.continuous => geometry.page_indicator(self.scroll, self.page),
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
        let palette = if active.dark {
            tokens::DARK
        } else {
            tokens::LIGHT
        };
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
                .role(Role::Status)
                .aria_label(label.clone())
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
        let Some(bar) = self.scrollbar() else { return };
        let origin = point(bounds.right() - px(WIDTH), bounds.top());
        let track = Bounds::new(origin, size(px(WIDTH), bounds.size.height));
        let thumb = Bounds::new(
            origin + point(px(3.0), px(bar.top as f32)),
            size(px(WIDTH - 6.0), px(bar.length as f32)),
        );
        let color = if matches!(self.drag, Some(Drag::Thumb(_))) {
            theme.primary
        } else {
            theme.muted.opacity(0.65)
        };
        window.paint_quad(fill(track, theme.chrome.opacity(0.68)));
        window.paint_quad(fill(thumb, color).corner_radii(px(4.0)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::PageBox;

    #[test]
    fn thumb_covers_the_visible_fraction_and_track_clicks_page() {
        assert!(Bar::new(800.0, 800.0, 0.0).is_none());
        let bar = Bar::new(800.0, 3200.0, 800.0).unwrap();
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
        let bar = Bar::new(height, content, middle).unwrap();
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
        let top_bar = Bar::new(height, content, 0.0).unwrap();
        assert_eq!(top_bar.bubble_top(24.0), BUBBLE_MARGIN);

        let mid_bar = Bar::new(height, content, (content - height) / 2.0).unwrap();
        assert!((mid_bar.bubble_top(24.0) - (height / 2.0 - 12.0)).abs() < 1e-6);

        let bottom_bar = Bar::new(height, content, content - height).unwrap();
        assert_eq!(bottom_bar.bubble_top(24.0), height - 24.0 - BUBBLE_MARGIN);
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
            let Some(Drag::Thumb(grab)) = viewer.drag else {
                panic!("expected Drag::Thumb");
            };
            viewer.drag_thumb(px(400.0), grab);
            let (label_mid, top_mid) = viewer
                .scrollbar_bubble(cx)
                .expect("bubble visible mid-drag");
            assert!(
                label_mid.starts_with("Page 11") && label_mid.ends_with(" of 2280"),
                "expected mid-document page readout, got {label_mid}"
            );
            assert!(top_mid > 350.0 && top_mid < 450.0, "got top {top_mid}");

            // Drag near the bottom of the track.
            viewer.drag_thumb(px(795.0), grab);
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
}
