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
    pub fn points_to_unit(self, pts: f64) -> f64 {
        match self {
            Self::Pt => pts,
            Self::Mm => pts / POINTS_PER_MM,
            Self::In => pts / POINTS_PER_INCH,
        }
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
