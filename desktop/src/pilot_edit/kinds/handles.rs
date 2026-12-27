//! Handle positions and drag geometry for the annotation frame. Annotations
//! store unrotated rectangles in marker space. Rotate in page units so the
//! two fractions of a non-square page never stand for the same distance.
use super::{Entity, Kind, PageBox, Rect, bounds};
use serde_json::{Map, Value, json};

pub(crate) type Handle = [f64; 2];
pub(crate) const HANDLES: [Handle; 8] = [
    [-1., -1.],
    [0., -1.],
    [1., -1.],
    [1., 0.],
    [1., 1.],
    [0., 1.],
    [-1., 1.],
    [-1., 0.],
];

#[derive(Clone, Copy)]
pub(crate) struct Frame {
    pub rect: Rect,
    pub rotation: f64,
    kind: Kind,
    w: f64,
    h: f64,
}

impl Frame {
    pub fn of(entity: &Entity, page: PageBox) -> Option<Self> {
        let (_, w, h) =
            crate::layout::page_transform(page.view_box, page.user_unit, 1., page.rotation);
        Some(Self {
            kind: entity.kind,
            rect: bounds(entity)?,
            rotation: entity
                .fields
                .get("rotation")
                .and_then(Value::as_f64)
                .unwrap_or(0.),
            w,
            h,
        })
    }

    fn rotate(self, [x, y]: [f64; 2], degrees: f64) -> [f64; 2] {
        let (s, c) = degrees.to_radians().sin_cos();
        [
            x * c - y * s * self.h / self.w,
            x * s * self.w / self.h + y * c,
        ]
    }

    pub fn at(self, [x, y]: Handle) -> [f64; 2] {
        let r = self.rect;
        let [dx, dy] = self.rotate([x * r.width / 2., y * r.height / 2.], self.rotation);
        [r.left + r.width / 2. + dx, r.top + r.height / 2. + dy]
    }

    pub fn contains(self, [x, y]: [f64; 2], slop: f64) -> bool {
        let [cx, cy] = self.at([0., 0.]);
        let [dx, dy] = self.rotate([x - cx, y - cy], -self.rotation);
        self.rect.grown(slop).contains([cx + dx, cy + dy])
    }

    pub fn visible(self) -> Rect {
        if self.rotation == 0. {
            return self.rect;
        }
        let [cx, cy] = self.at([0., 0.]);
        let [x, y] = self.rotate([self.rect.width, 0.], self.rotation);
        let [u, v] = self.rotate([0., self.rect.height], self.rotation);
        let width = x.abs() + u.abs();
        let height = y.abs() + v.abs();
        Rect {
            left: cx - width / 2.,
            top: cy - height / 2.,
            width,
            height,
        }
    }

    /// Hold the opposite corner or side at its painted position. As in
    /// resizeImagePlacementRect, Shift projects the requested size onto
    /// the image's aspect ratio in page points.
    pub fn resize(self, [x, y]: Handle, delta: (f64, f64), lock: bool) -> Rect {
        let r = self.rect;
        let [dx, dy] = self.rotate([delta.0, delta.1], -self.rotation);
        let floor = |span: f64| {
            if span.is_finite() && span > 0. {
                (1. / span).min(0.01)
            } else {
                0.01
            }
        };
        let side_min = |side: f64, axis: f64, f: f64| {
            if side > 0. && side < f {
                if axis == 0. {
                    side
                } else {
                    (f * 0.01).min(side * 0.5).max(1e-9)
                }
            } else {
                f
            }
        };
        let min_width = side_min(r.width, x, floor(self.w));
        let min_height = side_min(r.height, y, floor(self.h));
        let width = (r.width + x * dx).max(min_width);
        let height = (r.height + y * dy).max(min_height);
        if lock && x != 0. && y != 0. && r.width > 0. && r.height > 0. {
            let min_x = min_width / r.width;
            let min_y = min_height / r.height;
            let factor = self.projection(width, height).max(min_x).max(min_y);
            return self.anchored([x, y], r.width * factor, r.height * factor);
        }
        self.anchored([x, y], width, height)
    }

    fn projection(self, width: f64, height: f64) -> f64 {
        let (w, h) = (self.rect.width * self.w, self.rect.height * self.h);
        (width * self.w * w + height * self.h * h) / (w * w + h * h)
    }

    /// Project a corner drag onto the label's diagonal in page points.
    /// A side keeps the type size and fits the rewrapped text about its anchor.
    pub fn resize_label(
        self,
        [x, y]: Handle,
        delta: (f64, f64),
        size: f64,
        limits: (f64, f64),
        lines: impl FnOnce(f64) -> usize,
    ) -> (Rect, f64) {
        let r = self.rect;
        if x != 0. && y != 0. {
            let [dx, dy] = self.rotate([delta.0, delta.1], -self.rotation);
            let factor = self
                .projection(r.width + x * dx, r.height + y * dy)
                .clamp((limits.0 / size).min(1.), (limits.1 / size).max(1.));
            let rect = self.anchored([x, y], r.width * factor, r.height * factor);
            return (rect, size * (rect.width / r.width));
        }
        let rect = self.resize([x, y], delta, false);
        let content =
            super::super::label_height(lines(rect.width * self.w / size - 0.6)) * size / self.h;
        let height = if x != 0. {
            content
        } else {
            content.max(rect.height)
        };
        let fitted = self.anchored([x, y], rect.width, height);
        if (fitted.height - height).abs() > 1e-8 {
            return (r, size);
        }
        (fitted, size)
    }

    fn anchored(self, [x, y]: Handle, width: f64, height: f64) -> Rect {
        let r = self.rect;
        let [a, b] = self.at([-x, -y]);
        let candidate = |fraction: f64| {
            let width = r.width + (width - r.width) * fraction;
            let height = r.height + (height - r.height) * fraction;
            let [u, v] = self.rotate([x * width / 2., y * height / 2.], self.rotation);
            Rect {
                left: a + u - width / 2.,
                top: b + v - height / 2.,
                width,
                height,
            }
        };
        let inside = |rect: Rect| {
            (self.kind == Kind::TextBox || rect.valid())
                && (Frame { rect, ..self }).visible().valid()
        };
        let requested = candidate(1.);
        if inside(requested) {
            return requested;
        }
        // Stop where the drag meets the page, leaving its anchor fixed.
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..32 {
            let mid = (lo + hi) / 2.;
            if inside(candidate(mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        candidate(lo)
    }

    /// Measure the pointer angle in physical page units, including for a
    /// non-square page viewed sideways. Shift snaps the final orientation.
    pub fn turn_drag(
        self,
        start: [f64; 2],
        end: [f64; 2],
        snap: bool,
    ) -> Option<Map<String, Value>> {
        let [cx, cy] = self.at([0., 0.]);
        let angle = |[x, y]: [f64; 2]| ((y - cy) * self.h).atan2((x - cx) * self.w);
        let delta = (angle(end) - angle(start)).to_degrees();
        let target = self.rotation + delta;
        self.turned(if snap {
            (target / 15.).round() * 15. - self.rotation
        } else {
            delta
        })
    }

    pub fn turned(self, degrees: f64) -> Option<Map<String, Value>> {
        let rotation = (self.rotation + degrees).rem_euclid(360.);
        let visible = Self { rotation, ..self }.visible();
        if visible.width > 1. + 1e-9 || visible.height > 1. + 1e-9 {
            return None;
        }
        let (dx, dy) = super::clamp_delta(visible, (0., 0.));
        let rect = self.rect.translated(dx, dy);
        rect.valid().then(|| {
            Map::from_iter([
                ("rect".into(), json!(rect)),
                (
                    "rotation".into(),
                    if rotation.fract() == 0. {
                        json!(rotation as u16)
                    } else {
                        json!(rotation)
                    },
                ),
            ])
        })
    }
}

pub(crate) fn rotatable(entity: &Entity) -> bool {
    matches!(entity.kind, Kind::PlacedImage | Kind::TextBox) && super::movable(entity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_grips_resize_a_turned_label_near_the_page_edge() {
        // On a turned page the text is horizontal near the top of the view.
        // Only the layout box before rotation extends past the page edge.
        let frame = Frame {
            kind: Kind::TextBox,
            w: 600.,
            h: 800.,
            rotation: 90.,
            rect: Rect {
                left: -0.05,
                top: 0.4,
                width: 0.2,
                height: 0.03,
            },
        };
        assert!(frame.visible().valid());
        let anchor = frame.at([-1., -1.]);
        let [x, y] = frame.rotate([0.04, 0.006], frame.rotation);
        let (rect, size) = frame.resize_label([1., 1.], (x, y), 14., (8., 72.), |_| 1);
        let after = Frame { rect, ..frame };
        assert!((size - 16.8).abs() < 1e-8);
        let [u, v] = after.at([-1., -1.]);
        assert!((anchor[0] - u).hypot(anchor[1] - v) < 1e-8);
        assert!(after.visible().valid());
    }

    #[test]
    fn rotated_corner_keeps_anchor_and_shift_keeps_image_proportions() {
        for rotation in [0., 90., 180., 270.] {
            let frame = Frame {
                kind: Kind::PlacedImage,
                w: 600.,
                h: 800.,
                rotation,
                rect: Rect {
                    left: 0.4,
                    top: 0.4,
                    width: 0.2,
                    height: 0.1,
                },
            };
            for [x, y] in HANDLES {
                let fixed = frame.at([-x, -y]);
                let [u, v] = frame.rotate([x * 0.12, y * 0.04], rotation);
                let rect = frame.resize([x, y], (u, v), true);
                let moved = Frame { rect, ..frame };
                let [a, b] = moved.at([-x, -y]);
                assert!((fixed[0] - a).hypot(fixed[1] - b) < 1e-9);
                assert!(rect.width > 0.2 || rect.height > 0.1);
                if x * y != 0. {
                    assert!((rect.width / rect.height - 2.).abs() < 1e-9);
                }
                let rect = frame.resize([x, y], (u * 10., v * 10.), false);
                assert!((Frame { rect, ..frame }).visible().valid());
            }
        }
    }

    #[test]
    fn thin_picture_under_one_percent_resizes_without_jumping_or_blowing_up() {
        let frame = Frame {
            kind: Kind::PlacedImage,
            w: 600.,
            h: 800.,
            rotation: 0.,
            rect: Rect {
                left: 0.2,
                top: 0.4,
                width: 0.2,
                height: 0.004,
            },
        };
        // Side drag widens the thin picture without snapping height up to 1%.
        let wider = frame.resize([1., 0.], (0.04, 0.), false);
        assert!((wider.width - 0.24).abs() < 1e-9, "{wider:?}");
        assert!((wider.height - 0.004).abs() < 1e-9, "{wider:?}");

        // Corner drag with Shift grows proportionally instead of blowing width up to 2.5x.
        let grown = frame.resize([1., 1.], (0.04, 0.0008), true);
        assert!((grown.width - 0.24).abs() < 1e-6, "{grown:?}");
        assert!((grown.height - 0.0048).abs() < 1e-6, "{grown:?}");

        // Corner drag with Shift inward shrinks proportionally while staying valid.
        let shrunk = frame.resize([1., 1.], (-0.08, -0.0016), true);
        assert!((shrunk.width - 0.12).abs() < 1e-6, "{shrunk:?}");
        assert!((shrunk.height - 0.0024).abs() < 1e-6, "{shrunk:?}");
        assert!(shrunk.valid());

        // A 90-degree rotated thin picture also keeps its thin side on side drag.
        let rotated = Frame {
            rotation: 90.,
            ..frame
        };
        let rotated_wider = rotated.resize([1., 0.], (0., 0.03), false);
        assert!(
            (rotated_wider.width - 0.24).abs() < 1e-9,
            "{rotated_wider:?}"
        );
        assert!(
            (rotated_wider.height - 0.004).abs() < 1e-9,
            "{rotated_wider:?}"
        );

        // Even an ultra-thin strip under 1 pt keeps its thickness on side drag.
        let hairline = Frame {
            rect: Rect {
                height: 0.0005,
                ..frame.rect
            },
            ..frame
        };
        let hairline_wider = hairline.resize([1., 0.], (0.02, 0.), false);
        assert!((hairline_wider.height - 0.0005).abs() < 1e-9);
        assert!(hairline_wider.valid());
    }

    #[test]
    fn zero_negative_hairline_and_user_unit_resize_safely() {
        // 0-height horizontal Kind::Shape must not freeze on resize.
        let horiz_line = Frame {
            kind: Kind::Shape,
            w: 600.,
            h: 800.,
            rotation: 0.,
            rect: Rect {
                left: 0.2,
                top: 0.5,
                width: 0.2,
                height: 0.0,
            },
        };
        let dragged_h = horiz_line.resize([1., 0.], (0.05, 0.), false);
        assert!(
            dragged_h.width > 0.24 && dragged_h.height > 0. && dragged_h.valid(),
            "0-height shape must not freeze: {dragged_h:?}"
        );

        // 0-width vertical Kind::Shape must not freeze on resize.
        let vert_line = Frame {
            kind: Kind::Shape,
            w: 600.,
            h: 800.,
            rotation: 0.,
            rect: Rect {
                left: 0.5,
                top: 0.2,
                width: 0.0,
                height: 0.2,
            },
        };
        let dragged_v = vert_line.resize([0., 1.], (0., 0.05), false);
        assert!(
            dragged_v.height > 0.24 && dragged_v.width > 0. && dragged_v.valid(),
            "0-width shape must not freeze: {dragged_v:?}"
        );

        // Negative side on TextBox must never survive resize.
        let bad_box = Frame {
            kind: Kind::TextBox,
            w: 600.,
            h: 800.,
            rotation: 0.,
            rect: Rect {
                left: 0.2,
                top: 0.2,
                width: -0.05,
                height: 0.04,
            },
        };
        let fixed_box = bad_box.resize([1., 0.], (0., 0.), false);
        assert!(
            fixed_box.width > 0. && fixed_box.height > 0.,
            "negative TextBox size must be clamped positive: {fixed_box:?}"
        );

        // Shift-shrinking a < 1 pt hairline must shrink proportionally instead of clamping at 1.0x.
        let hairline = Frame {
            kind: Kind::PlacedImage,
            w: 600.,
            h: 800.,
            rotation: 0.,
            rect: Rect {
                left: 0.2,
                top: 0.4,
                width: 0.2,
                height: 0.0005,
            },
        };
        let shrunk_hairline = hairline.resize([1., 1.], (-0.1, -0.00025), true);
        assert!(
            shrunk_hairline.width < 0.15
                && shrunk_hairline.height < 0.0004
                && shrunk_hairline.height > 0.,
            "Shift-shrinking < 1 pt hairline must shrink proportionally: {shrunk_hairline:?}"
        );

        // Growing past 0.01 and shrinking back must have no 0.01 cliff / ratchet.
        let thin = Frame {
            kind: Kind::PlacedImage,
            w: 600.,
            h: 800.,
            rotation: 0.,
            rect: Rect {
                left: 0.2,
                top: 0.4,
                width: 0.2,
                height: 0.004,
            },
        };
        let grown = thin.resize([0., 1.], (0., 0.011), false);
        assert!((grown.height - 0.015).abs() < 1e-9);
        let shrunk_back = (Frame {
            rect: grown,
            ..thin
        })
        .resize([0., 1.], (0., -0.011), false);
        assert!(
            (shrunk_back.height - 0.004).abs() < 1e-6,
            "shrinking back from > 0.01 must not hit a 0.01 cliff: {shrunk_back:?}"
        );

        // Frame::of must respect page.user_unit when computing the 1 pt minimum span.
        let page = PageBox {
            view_box: [0., 0., 400., 400.],
            rotation: 0,
            user_unit: 2.0,
        };
        let entity = crate::pilot_edit::kinds::from_parse(&json!({
            "kind": "stamp",
            "pageIndex": 0,
            "objectNumber": 10,
            "generationNumber": 0,
            "name": "thin-user-unit",
            "author": null,
            "createdAt": null,
            "modifiedAt": null,
            "rect": { "left": 0.2, "top": 0.4, "width": 0.2, "height": 0.004 },
            "rotation": 0,
            "image": { "objectNumber": 11, "generationNumber": 0, "byteLength": 1, "sha256": "aa" }
        }))
        .unwrap();
        let uu_frame = Frame::of(&entity, page).unwrap();
        let min_rect = uu_frame.resize([0., 1.], (0., -0.01), false);
        assert!(
            (min_rect.height - (1. / 800.)).abs() < 1e-6,
            "1 pt floor on 400x400 userUnit=2 page must be 1/800, got: {min_rect:?}"
        );
    }
}
