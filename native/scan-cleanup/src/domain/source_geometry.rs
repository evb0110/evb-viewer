//! The compact, bounded record of one page's source-space cleanup geometry:
//! which vertical acquisition marks the page analysis owns, and where a
//! certified automatic cut puts both leaves' boundaries. It travels from the
//! page plan to every render of the page, so preview, final planes and OCR
//! input remove exactly the marks the plan measured, and a pinned cut replays
//! its sealed endpoints instead of remeasuring the raw band.
//!
//! Ownership is a few Y-monotone ribbons on the upright source sheet: narrow
//! ones along vertical acquisition marks, and at most one per side spanning
//! that side's outer acquisition zone.
//! Each ribbon is a run of knots `(y, left, right)`, each coordinate a u16
//! fraction of the sheet's full extent, packed little-endian and base64
//! encoded. The caller rasterizes ribbons on its own grid with conservative
//! rounding, so a mark measured on the canonical analysis grid is covered on
//! any finer render grid. No raster mask ever crosses the bridge.

use crate::OrthogonalRotation;
use serde::{Deserialize, Serialize};

pub const SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION: u32 = 1;
pub const MAX_OWNERSHIP_RIBBONS: usize = 32;
pub const MAX_RIBBON_KNOTS: usize = 32;
/// The serialized record's cap, ribbons and leaf boundaries included.
pub const MAX_SOURCE_CLEANUP_GEOMETRY_BYTES: usize = 4096;
const KNOT_BYTES: usize = 6;
const UNIT: f64 = u16::MAX as f64;
const BOUNDARY_EPSILON: f64 = 1e-6;

/// How the engine arrived at a certified automatic cut.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CutterCertification {
    /// The proposed cut and its fold exclusion touch no protected support.
    Kept,
    /// The cut was clean, but the fold exclusion beside it was not, so both
    /// leaves now meet at the cut.
    FoldCollapsed,
    /// The proposed cut crossed protected support and moved to the nearest
    /// certified column of its authorized corridor.
    Repaired,
}

/// The certified split's leaf boundaries, normalized on the upright sheet's
/// width. The cut itself is the page's `automaticSplit`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CertifiedLeafBoundaries {
    pub left_end_x_normalized: f64,
    pub right_start_x_normalized: f64,
    pub certification: CutterCertification,
}

/// One owned ribbon: base64 of packed little-endian u16 `(y, left, right)`
/// knots in strictly increasing `y`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnershipRibbon {
    pub knots: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceCleanupGeometry {
    pub schema_version: u32,
    /// The upright orientation the record was measured under.
    pub rotation_degrees: OrthogonalRotation,
    /// The canonical analysis grid the ribbons were measured on.
    pub grid_width_px: u32,
    pub grid_height_px: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_boundaries: Option<CertifiedLeafBoundaries>,
    /// Empty is a measured verdict: the page owns no vertical mark.
    pub vertical_ownership: Vec<OwnershipRibbon>,
}

/// One decoded ribbon knot, as u16 fractions of the sheet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Knot {
    pub y: u16,
    pub left: u16,
    pub right: u16,
}

impl SourceCleanupGeometry {
    /// Sheet rows run down from the top. PDF rectangles run up from the bottom.
    /// A malformed ribbon cannot prove that preserving the source is safe.
    pub fn retained_mark(&self, [x, y, w, h]: [f64; 4], [cx, cy, cw, ch]: [f64; 4]) -> bool {
        self.vertical_ownership.iter().any(|ribbon| {
            let Ok(knots) = decode_knots(&ribbon.knots) else {
                return true;
            };
            knots.windows(2).any(|pair| {
                let (upper, lower) = (pair[0], pair[1]);
                let left = x + f64::from(upper.left.min(lower.left)) / UNIT * w;
                let right = x + f64::from(upper.right.max(lower.right)) / UNIT * w;
                let top = y + (1. - f64::from(upper.y) / UNIT) * h;
                let bottom = y + (1. - f64::from(lower.y) / UNIT) * h;
                left < cx + cw && right > cx && bottom < cy + ch && top > cy
            })
        })
    }

    /// The trust-boundary check: schema, grid, bounds, ordering and the
    /// serialized cap. Everything downstream decodes without rechecking.
    pub fn validate(
        &self,
        rotation: OrthogonalRotation,
        automatic_split_x: Option<f64>,
    ) -> Result<(), String> {
        if self.schema_version != SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION {
            return Err(format!(
                "Source cleanup geometry schema {} is not supported",
                self.schema_version
            ));
        }
        if self.rotation_degrees != rotation {
            return Err("Source cleanup geometry was measured under another rotation".into());
        }
        if self.grid_width_px == 0 || self.grid_height_px == 0 {
            return Err("Source cleanup geometry needs a nonempty grid".into());
        }
        if self.vertical_ownership.len() > MAX_OWNERSHIP_RIBBONS {
            return Err("Source cleanup geometry carries too many ribbons".into());
        }
        let mut previous_start: Option<(u16, u16)> = None;
        for ribbon in &self.vertical_ownership {
            let knots = decode_knots(&ribbon.knots)?;
            let first = knots[0];
            let start = (first.y, first.left);
            if previous_start.is_some_and(|previous| previous > start) {
                return Err("Source cleanup geometry ribbons are out of order".into());
            }
            previous_start = Some(start);
        }
        if let Some(boundaries) = self.leaf_boundaries {
            let cut = automatic_split_x
                .ok_or("Certified leaf boundaries need the automatic split they bound")?;
            let (left, right) = (
                boundaries.left_end_x_normalized,
                boundaries.right_start_x_normalized,
            );
            if !left.is_finite()
                || !right.is_finite()
                || left < -BOUNDARY_EPSILON
                || right > 1.0 + BOUNDARY_EPSILON
                || left > cut + BOUNDARY_EPSILON
                || right < cut - BOUNDARY_EPSILON
            {
                return Err("Certified leaf boundaries must enclose the automatic split".into());
            }
        }
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_SOURCE_CLEANUP_GEOMETRY_BYTES {
            return Err(format!(
                "Source cleanup geometry is {} bytes, above its {MAX_SOURCE_CLEANUP_GEOMETRY_BYTES}-byte cap",
                bytes.len()
            ));
        }
        Ok(())
    }

    /// Decoded ribbons of a validated record.
    pub(crate) fn ribbons(&self) -> Vec<Vec<Knot>> {
        self.vertical_ownership
            .iter()
            .filter_map(|ribbon| decode_knots(&ribbon.knots).ok())
            .collect()
    }
}

/// Packs knots into a ribbon. Knots must already satisfy the ribbon's
/// invariants; the encoder is the detector's, not a trust boundary.
pub(crate) fn encode_ribbon(knots: &[Knot]) -> OwnershipRibbon {
    let mut bytes = Vec::with_capacity(knots.len() * KNOT_BYTES);
    for knot in knots {
        bytes.extend_from_slice(&knot.y.to_le_bytes());
        bytes.extend_from_slice(&knot.left.to_le_bytes());
        bytes.extend_from_slice(&knot.right.to_le_bytes());
    }
    OwnershipRibbon {
        knots: base64_encode(&bytes),
    }
}

pub(crate) fn decode_knots(encoded: &str) -> Result<Vec<Knot>, String> {
    let bytes = base64_decode(encoded).ok_or("Ownership ribbon is not valid base64")?;
    if bytes.len() % KNOT_BYTES != 0 {
        return Err("Ownership ribbon length is not a whole number of knots".into());
    }
    let count = bytes.len() / KNOT_BYTES;
    if !(2..=MAX_RIBBON_KNOTS).contains(&count) {
        return Err(format!(
            "Ownership ribbon needs 2 to {MAX_RIBBON_KNOTS} knots, found {count}"
        ));
    }
    let word = |offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
    let knots: Vec<Knot> = (0..count)
        .map(|index| {
            let base = index * KNOT_BYTES;
            Knot {
                y: word(base),
                left: word(base + 2),
                right: word(base + 4),
            }
        })
        .collect();
    if knots.iter().any(|knot| knot.left > knot.right) {
        return Err("Ownership ribbon knot has left beyond right".into());
    }
    if knots.windows(2).any(|pair| pair[0].y >= pair[1].y) {
        return Err("Ownership ribbon knots must increase strictly in y".into());
    }
    Ok(knots)
}

/// Normalizes a pixel row centre on a grid of `height` rows.
pub(crate) fn quantize_row(y: usize, height: usize) -> u16 {
    (((y as f64 + 0.5) / height.max(1) as f64) * UNIT)
        .round()
        .clamp(0.0, UNIT) as u16
}

/// A left pixel edge, quantized outward.
pub(crate) fn quantize_left(x: usize, width: usize) -> u16 {
    ((x as f64 / width.max(1) as f64) * UNIT)
        .floor()
        .clamp(0.0, UNIT) as u16
}

/// An exclusive right pixel edge, quantized outward.
pub(crate) fn quantize_right(x_end: usize, width: usize) -> u16 {
    ((x_end as f64 / width.max(1) as f64) * UNIT)
        .ceil()
        .clamp(0.0, UNIT) as u16
}

/// The columns `[start, end)` a ribbon covers on row `y` of a `width` by
/// `height` grid, rounded outward, or `None` outside the ribbon.
pub(crate) fn ribbon_columns_at(
    knots: &[Knot],
    y: usize,
    width: usize,
    height: usize,
) -> Option<(usize, usize)> {
    let (first, last) = (knots.first()?, knots.last()?);
    let center = (y as f64 + 0.5) / height.max(1) as f64 * UNIT;
    // Half a row of the target grid on each end, so the knot rows measured on
    // the canonical grid stay covered on any other grid.
    let half_row = 0.5 / height.max(1) as f64 * UNIT;
    if center < f64::from(first.y) - half_row || center > f64::from(last.y) + half_row {
        return None;
    }
    let position = center.clamp(f64::from(first.y), f64::from(last.y));
    let segment = knots
        .windows(2)
        .find(|pair| position <= f64::from(pair[1].y))
        .unwrap_or(&knots[knots.len().saturating_sub(2)..]);
    let (a, b) = (segment[0], segment[segment.len() - 1]);
    let span = f64::from(b.y) - f64::from(a.y);
    let fraction = if span <= 0.0 {
        0.0
    } else {
        ((position - f64::from(a.y)) / span).clamp(0.0, 1.0)
    };
    let left = f64::from(a.left) + (f64::from(b.left) - f64::from(a.left)) * fraction;
    let right = f64::from(a.right) + (f64::from(b.right) - f64::from(a.right)) * fraction;
    let start = ((left / UNIT) * width as f64).floor().max(0.0) as usize;
    let end = (((right / UNIT) * width as f64).ceil() as usize).min(width);
    (start < end).then_some((start, end))
}

/// Rasterizes decoded ribbons on a `width` by `height` grid.
pub(crate) fn rasterize_ribbons(
    ribbons: &[Vec<Knot>],
    width: usize,
    height: usize,
) -> scan_primitives::BinaryImage {
    let mut mask = scan_primitives::BinaryImage::new(width, height);
    for knots in ribbons {
        for y in 0..height {
            if let Some((start, end)) = ribbon_columns_at(knots, y, width, height) {
                for x in start..end {
                    mask.set(x, y, true);
                }
            }
        }
    }
    mask
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        for index in 0..4 {
            if index <= chunk.len() {
                output.push(BASE64_ALPHABET[((value >> (18 - 6 * index)) & 63) as usize] as char);
            } else {
                output.push('=');
            }
        }
    }
    output
}

fn base64_decode(encoded: &str) -> Option<Vec<u8>> {
    let bytes = encoded.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let value_of = |byte: u8| BASE64_ALPHABET.iter().position(|&symbol| symbol == byte);
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let padding = chunk.iter().rev().take_while(|&&byte| byte == b'=').count();
        if padding > 2 || (padding > 0 && !last) {
            return None;
        }
        let mut value = 0u32;
        for (position, &byte) in chunk.iter().enumerate() {
            let digit = if position >= 4 - padding {
                0
            } else {
                value_of(byte)? as u32
            };
            value = (value << 6) | digit;
        }
        let produced = 3 - padding;
        for shift in 0..produced {
            output.push(((value >> (16 - 8 * shift)) & 0xff) as u8);
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn knot(y: u16, left: u16, right: u16) -> Knot {
        Knot { y, left, right }
    }

    fn record(ribbons: Vec<OwnershipRibbon>) -> SourceCleanupGeometry {
        SourceCleanupGeometry {
            schema_version: SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
            rotation_degrees: OrthogonalRotation::None,
            grid_width_px: 1759,
            grid_height_px: 1246,
            leaf_boundaries: None,
            vertical_ownership: ribbons,
        }
    }

    #[test]
    fn compact_source_retains_only_marks_inside_the_pdf_clip() {
        let geometry = record(vec![encode_ribbon(&[
            knot(0, 0, 2000),
            knot(16384, 3000, 4000),
        ])]);
        let page = [10., 20., 200., 100.];
        assert!(geometry.retained_mark(page, [20., 96., 50., 20.]));
        assert!(!geometry.retained_mark(page, [23., 20., 180., 100.]));
        assert!(!geometry.retained_mark(page, [10., 20., 200., 70.]));
        let malformed = record(vec![OwnershipRibbon {
            knots: "abc".into(),
        }]);
        assert!(malformed.retained_mark(page, [10., 20., 200., 70.]));
    }

    #[test]
    fn base64_round_trips_every_tail_length() {
        for length in 0..20 {
            let bytes: Vec<u8> = (0..length).map(|value| (value * 37 + 11) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&bytes)).unwrap(), bytes);
        }
        assert!(base64_decode("abc").is_none());
        assert!(base64_decode("a=bc").is_none());
        assert!(base64_decode("ab!c").is_none());
    }

    #[test]
    fn ribbons_round_trip_and_rasterize_conservatively() {
        let knots = vec![
            knot(
                quantize_row(10, 100),
                quantize_left(40, 200),
                quantize_right(43, 200),
            ),
            knot(
                quantize_row(90, 100),
                quantize_left(44, 200),
                quantize_right(47, 200),
            ),
        ];
        let geometry = record(vec![encode_ribbon(&knots)]);
        geometry.validate(OrthogonalRotation::None, None).unwrap();
        let decoded = geometry.ribbons();
        assert_eq!(decoded, vec![knots]);
        let mask = rasterize_ribbons(&decoded, 200, 100);
        // The measured rows and columns are covered on the canonical grid.
        assert!(mask.get(40, 10) && mask.get(42, 10));
        assert!(mask.get(44, 90) && mask.get(46, 90));
        assert!(!mask.get(40, 8) && !mask.get(46, 92));
        // A finer grid covers the same physical support.
        let fine = rasterize_ribbons(&decoded, 800, 400);
        assert!(fine.get(160, 42) && fine.get(171, 42));
    }

    #[test]
    fn validation_rejects_malformed_geometry() {
        let good = vec![knot(10, 100, 200), knot(20_000, 110, 210)];
        let reversed = vec![knot(20_000, 100, 200), knot(10, 110, 210)];
        let inverted = vec![knot(10, 300, 200), knot(20_000, 110, 210)];
        let lone = vec![knot(10, 100, 200)];
        for ribbon in [&reversed, &inverted, &lone] {
            assert!(record(vec![encode_ribbon(ribbon)])
                .validate(OrthogonalRotation::None, None)
                .is_err());
        }
        let truncated = OwnershipRibbon {
            knots: base64_encode(&[1, 2, 3, 4, 5, 6, 7, 8]),
        };
        assert!(record(vec![truncated])
            .validate(OrthogonalRotation::None, None)
            .is_err());
        assert!(
            record(vec![encode_ribbon(&good); MAX_OWNERSHIP_RIBBONS + 1])
                .validate(OrthogonalRotation::None, None)
                .is_err()
        );
        assert!(record(vec![encode_ribbon(&good)])
            .validate(OrthogonalRotation::Clockwise90, None)
            .is_err());
        let out_of_order = record(vec![
            encode_ribbon(&[knot(500, 100, 200), knot(600, 100, 200)]),
            encode_ribbon(&[knot(10, 100, 200), knot(600, 100, 200)]),
        ]);
        assert!(out_of_order
            .validate(OrthogonalRotation::None, None)
            .is_err());
        let mut bounded = record(Vec::new());
        bounded.leaf_boundaries = Some(CertifiedLeafBoundaries {
            left_end_x_normalized: 0.48,
            right_start_x_normalized: 0.52,
            certification: CutterCertification::Kept,
        });
        assert!(bounded.validate(OrthogonalRotation::None, None).is_err());
        assert!(bounded
            .validate(OrthogonalRotation::None, Some(0.6))
            .is_err());
        bounded
            .validate(OrthogonalRotation::None, Some(0.5))
            .unwrap();
    }

    #[test]
    fn the_largest_emitted_record_fits_the_byte_cap() {
        let knots: Vec<Knot> = (0..MAX_RIBBON_KNOTS as u16)
            .map(|index| knot(index * 2000 + 1, u16::MAX - 1, u16::MAX))
            .collect();
        let mut geometry = record(vec![encode_ribbon(&knots); MAX_OWNERSHIP_RIBBONS]);
        assert!(geometry.validate(OrthogonalRotation::None, None).is_err());
        geometry.vertical_ownership[8..].fill(encode_ribbon(&knots[..6]));
        geometry.leaf_boundaries = Some(CertifiedLeafBoundaries {
            left_end_x_normalized: 0.123_456_789_012_345_67,
            right_start_x_normalized: 0.723_456_789_012_345_6,
            certification: CutterCertification::FoldCollapsed,
        });
        geometry
            .validate(OrthogonalRotation::None, Some(0.5))
            .unwrap();
        assert!(serde_json::to_vec(&geometry).unwrap().len() <= MAX_SOURCE_CLEANUP_GEOMETRY_BYTES);
    }

    #[test]
    fn a_protected_gap_is_two_ribbons_and_stays_empty() {
        let height = 200;
        let upper = vec![
            knot(quantize_row(0, height), 1000, 1200),
            knot(quantize_row(80, height), 1000, 1200),
        ];
        let lower = vec![
            knot(quantize_row(120, height), 1000, 1200),
            knot(quantize_row(199, height), 1000, 1200),
        ];
        let geometry = record(vec![encode_ribbon(&upper), encode_ribbon(&lower)]);
        geometry.validate(OrthogonalRotation::None, None).unwrap();
        let mask = rasterize_ribbons(&geometry.ribbons(), 400, height);
        assert!(mask.get(7, 50) && mask.get(7, 150));
        assert!((81..120).all(|y| !(0..400).any(|x| mask.get(x, y))));
    }
}
