//! The margin-clamped horizontal origin Ink placement shares between the
//! raster canvas and the lossless PDF route.
//!
//! A leaf is fitted first, by the existing paper and overflow policy, at an
//! actual scale `s`. A landmark at intrinsic X `a` should land at canvas X
//! `T`. The retained content `[lo, hi)` must stay inside the usable box
//! `[min, max]`. The origin is then `clamp(T - s*a, min - s*lo, max - s*hi)`,
//! or no anchored origin at all when that interval is empty, in which case
//! the caller keeps its ordinary fitted placement. Neither crop, scale nor any
//! single layer is ever changed to reach the anchor.

/// One horizontal placement request, in canvas units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HorizontalAnchor {
    /// Where the landmark should land.
    pub target: f64,
    /// The fitted intrinsic-to-canvas scale.
    pub scale: f64,
    /// The landmark's intrinsic X.
    pub anchor: f64,
    /// Intrinsic interval of retained content that must stay on the box.
    pub retained: (f64, f64),
    /// The usable horizontal box on the canvas.
    pub limits: (f64, f64),
}

impl HorizontalAnchor {
    fn bounds(self) -> (f64, f64) {
        (
            self.limits.0 - self.scale * self.retained.0,
            self.limits.1 - self.scale * self.retained.1,
        )
    }

    fn valid(self) -> bool {
        [
            self.target,
            self.scale,
            self.anchor,
            self.retained.0,
            self.retained.1,
            self.limits.0,
            self.limits.1,
        ]
        .iter()
        .all(|value| value.is_finite())
            && self.scale > 0.0
            && self.retained.0 <= self.retained.1
    }

    /// The continuous origin, for a placement without a pixel grid.
    pub(crate) fn origin(self) -> Option<f64> {
        if !self.valid() {
            return None;
        }
        let (lower, upper) = self.bounds();
        (lower <= upper).then(|| (self.target - self.scale * self.anchor).clamp(lower, upper))
    }

    /// The origin on an integer raster grid: the lower bound rounds up, the
    /// upper bound down, and the desired origin rounds once.
    pub(crate) fn origin_on_grid(self) -> Option<isize> {
        if !self.valid() {
            return None;
        }
        let (lower, upper) = self.bounds();
        let (lower, upper) = (lower.ceil(), upper.floor());
        (lower <= upper).then(|| {
            ((self.target - self.scale * self.anchor).round()).clamp(lower, upper) as isize
        })
    }
}

/// The physical target of a print-frame anchor: the usable box's midpoint
/// plus the frame's signed offset, in canvas units.
pub(crate) fn frame_target(limits: (f64, f64), offset_canvas_units: f64) -> f64 {
    (limits.0 + limits.1) * 0.5 + offset_canvas_units
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(anchor: f64, retained: (f64, f64)) -> HorizontalAnchor {
        HorizontalAnchor {
            target: frame_target((50.0, 950.0), -100.0),
            scale: 2.0,
            anchor,
            retained,
            limits: (50.0, 950.0),
        }
    }

    #[test]
    fn the_landmark_lands_on_its_target_when_the_content_fits() {
        let placed = request(30.0, (20.0, 300.0));
        assert_eq!(placed.origin(), Some(340.0));
        assert_eq!(placed.origin_on_grid(), Some(340));
        assert_eq!(340.0 + 2.0 * 30.0, frame_target((50.0, 950.0), -100.0));
    }

    #[test]
    fn asymmetric_content_clamps_on_both_sides() {
        // The target would push the retained right edge past the box.
        let right = request(0.0, (0.0, 400.0));
        assert_eq!(right.origin(), Some(150.0));
        // A landmark far right of the target would pull the left edge out.
        let left = request(400.0, (100.0, 410.0));
        assert_eq!(left.origin(), Some(-150.0));
        assert_eq!(left.origin_on_grid(), Some(-150));
    }

    #[test]
    fn an_infeasible_interval_keeps_the_ordinary_placement() {
        assert_eq!(request(10.0, (0.0, 600.0)).origin(), None);
        assert_eq!(request(10.0, (0.0, 600.0)).origin_on_grid(), None);
        let mut invalid = request(10.0, (0.0, 100.0));
        invalid.scale = f64::NAN;
        assert_eq!(invalid.origin(), None);
    }

    #[test]
    fn grid_rounding_rounds_bounds_inward_and_the_target_once() {
        let placed = HorizontalAnchor {
            target: 500.4,
            scale: 1.5,
            anchor: 10.0,
            retained: (0.3, 100.3),
            limits: (10.2, 300.9),
        };
        // lower = 10.2 - 0.45 = 9.75 -> 10; upper = 300.9 - 150.45 = 150.45 -> 150.
        assert_eq!(placed.origin_on_grid(), Some(150));
        let centred = HorizontalAnchor {
            target: 100.4,
            ..placed
        };
        // desired 100.4 - 15 = 85.4 -> 85.
        assert_eq!(centred.origin_on_grid(), Some(85));
    }
}
