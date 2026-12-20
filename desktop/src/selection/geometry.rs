//! The engine reports run transforms and advances, not UI font shapes.
//! Work in each run's own axes until the last step, including for skewed OCR.
mod bands;

use super::{Direction, Item, Style};
use std::ops::Range;
use unicode_bidi::{Level, ParagraphBidiInfo};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
struct Cluster {
    bytes: Range<usize>,
    rtl: bool,
    end: f64,
}

pub(super) struct Run {
    pub index: usize,
    pub bytes: Range<usize>,
    // Map (inline fraction, cross fraction) to PDF coordinates.
    matrix: [f64; 6],
    // Visual order. The preceding cluster's end is the next one's start.
    clusters: Vec<Cluster>,
}

pub(super) fn inverse([a, b, c, d, e, f]: [f64; 6], [x, y]: [f64; 2]) -> [f64; 2] {
    let det = a * d - b * c;
    [
        ((x - e) * d - (y - f) * c) / det,
        ((y - f) * a - (x - e) * b) / det,
    ]
}

impl Run {
    pub fn new(index: usize, offset: usize, item: &Item, style: &Style) -> Self {
        let bytes = offset..offset + item.str.len();
        let [a, b, c, d, x, y] = item.transform;
        let vertical = item.dir == Direction::Ttb;
        let matrix = if vertical {
            // Identity-V advances down from the column's centre line.
            let advance = item.height / c.hypot(d);
            [-c * advance, -d * advance, a, b, x - a / 2.0, y - b / 2.0]
        } else {
            let advance = item.width / a.hypot(b);
            let bottom = style.descent.unwrap_or(-0.2);
            let height = style.ascent.unwrap_or(1.0 + bottom) - bottom;
            [
                a * advance,
                b * advance,
                c * height,
                d * height,
                x + c * bottom,
                y + d * bottom,
            ]
        };
        let clusters = clusters(item, style, offset).unwrap_or_else(|| {
            // A multi-scalar ToUnicode mapping may be a single glyph. If
            // metrics cannot distinguish positions, select the item atomically.
            vec![Cluster {
                bytes: bytes.clone(),
                rtl: item.dir == Direction::Rtl,
                end: 1.0,
            }]
        });
        Self {
            index,
            bytes,
            matrix,
            clusters,
        }
    }

    pub fn cluster_bytes(&self) -> usize {
        self.clusters.capacity() * size_of::<Cluster>()
    }

    pub fn hit(&self, point: [f64; 2]) -> Option<(usize, bool)> {
        let [u, v] = inverse(self.matrix, point);
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return None;
        }
        let i = self.clusters.partition_point(|cluster| cluster.end < u);
        let cluster = self.clusters.get(i)?;
        let start = if i == 0 {
            0.0
        } else {
            self.clusters[i - 1].end
        };
        let end = (u >= (start + cluster.end) / 2.0) != cluster.rtl;
        Some((
            if end {
                cluster.bytes.end
            } else {
                cluster.bytes.start
            },
            end,
        ))
    }

    /// A pointer beside this run on its own line: the distance along the line in PDF units, and the
    /// boundary at the near edge. A press just before a line or a drag past its end takes the line's
    /// first or last glyph, as the predecessor's browser selection does.
    pub fn beside(&self, point: [f64; 2]) -> Option<(f64, usize, bool)> {
        let [u, v] = inverse(self.matrix, point);
        if !(0.0..=1.0).contains(&v) || (0.0..=1.0).contains(&u) || !u.is_finite() {
            return None;
        }
        let length = self.matrix[0].hypot(self.matrix[1]);
        let (first, last) = (self.clusters.first()?, self.clusters.last()?);
        Some(if u < 0.0 {
            // The visual start: a left-to-right cluster's start, a right-to-left one's end.
            let end = first.rtl;
            (
                -u * length,
                if end {
                    first.bytes.end
                } else {
                    first.bytes.start
                },
                end,
            )
        } else {
            let end = !last.rtl;
            (
                (u - 1.0) * length,
                if end {
                    last.bytes.end
                } else {
                    last.bytes.start
                },
                end,
            )
        })
    }

    fn quad(&self, start: f64, end: f64) -> [f64; 8] {
        let [a, b, c, d, x, y] = self.matrix;
        let (l, r) = (x + a * start, x + a * end);
        let (ly, ry) = (y + b * start, y + b * end);
        [l + c, ly + d, r + c, ry + d, l, ly, r, ry]
    }

    pub fn append_quads(
        &self,
        range: &Range<usize>,
        quads: &mut Vec<[f64; 8]>,
    ) -> Result<(), String> {
        if range.start >= self.bytes.end || range.end <= self.bytes.start {
            return Ok(());
        }
        let [a, b, c, d, _, _] = self.matrix;
        if !(a * d - b * c).is_finite() || a * d == b * c {
            // Separately painted combining marks and synthetic spaces
            // can have zero advance. Keep their text, without adding ink.
            return Ok(());
        }
        let mut start = None;
        let mut cursor = 0.0;
        for cluster in &self.clusters {
            if range.start < cluster.bytes.end && range.end > cluster.bytes.start {
                if range.start > cluster.bytes.start || range.end < cluster.bytes.end {
                    return Err(format!("No glyph boundary in text item {}", self.index));
                }
                start.get_or_insert(cursor);
            } else if let Some(left) = start.take() {
                quads.push(self.quad(left, cursor));
            }
            cursor = cluster.end;
        }
        if let Some(left) = start {
            quads.push(self.quad(left, cursor));
        }
        Ok(())
    }
}

/// Use PDF metrics for relative positions, fitting the sum to the measured
/// item advance. Word spaces are already in PDF units. The protocol omits
/// per-glyph W2, so only subdivide vertical runs consistent with full em cells.
fn clusters(item: &Item, style: &Style, offset: usize) -> Option<Vec<Cluster>> {
    let [a, b, c, d, ..] = item.transform;
    let em = a.hypot(b);
    let vertical = item.dir == Direction::Ttb;
    let mut clusters = Vec::new();
    for (i, g) in item.str.grapheme_indices(true) {
        let advance = if vertical {
            c.hypot(d)
        } else if g == " " {
            item.space_width?
        } else {
            let mut width = 0.0;
            for ch in g.chars() {
                width += f64::from(*style.char_widths.get(&ch)?);
            }
            width * em / 1000.0
        };
        if advance <= 0.0 {
            return None;
        }
        clusters.push(Cluster {
            bytes: offset + i..offset + i + g.len(),
            rtl: false,
            end: advance,
        });
    }
    if !vertical {
        let level = if item.dir == Direction::Rtl {
            Level::rtl()
        } else {
            Level::ltr()
        };
        let bidi = ParagraphBidiInfo::new(&item.str, Some(level));
        let levels = bidi.reordered_levels(0..item.str.len());
        let cluster_levels: Vec<_> = clusters
            .iter_mut()
            .map(|cluster| {
                let level = levels[cluster.bytes.start - offset];
                cluster.rtl = level.is_rtl();
                level
            })
            .collect();
        clusters = ParagraphBidiInfo::reorder_visual(&cluster_levels)
            .into_iter()
            .map(|index| clusters[index].clone())
            .collect();
    }
    let mut total = 0.0;
    for cluster in &mut clusters {
        total += cluster.end;
        cluster.end = total;
    }
    if vertical && (total - item.height).abs() > 1e-6 * total {
        return None;
    }
    for cluster in &mut clusters {
        cluster.end /= total;
    }
    Some(clusters)
}
