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
        let (_, w, h) = crate::layout::page_transform(page.view_box, 1., 1., page.rotation);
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
        let width = (r.width + x * dx).max(0.01);
        let height = (r.height + y * dy).max(0.01);
        if lock && x != 0. && y != 0. {
            let factor = self
                .projection(width, height)
                .max(0.01 / r.width)
                .max(0.01 / r.height);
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
}
