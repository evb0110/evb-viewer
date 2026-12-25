//! The unit a page measure is shown and typed in. The measure itself stays in PDF points.

const POINTS_PER_INCH: f64 = 72.0;
const POINTS_PER_MM: f64 = POINTS_PER_INCH / 25.4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Pt,
    Mm,
    In,
}

impl Unit {
    /// A length to show. The division leaves 594 pt a hair under its 209.55 mm,
    /// which would then round down, so digits past the ninth are dropped.
    pub fn points_to_unit(self, pts: f64) -> f64 {
        let value = match self {
            Self::Pt => return pts,
            Self::Mm => pts / POINTS_PER_MM,
            Self::In => pts / POINTS_PER_INCH,
        };
        (value * 1e9).round() / 1e9
    }

    pub fn unit_to_points(self, value: f64) -> f64 {
        match self {
            Self::Pt => value,
            Self::Mm => value * POINTS_PER_MM,
            Self::In => value * POINTS_PER_INCH,
        }
    }

    pub fn max_fraction_digits(self) -> u8 {
        match self {
            Self::Pt | Self::Mm => 1,
            Self::In => 2,
        }
    }
}
