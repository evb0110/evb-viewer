//! The engine reports run transforms and advances, not UI font shapes.
//! Work in each run's own axes until the last step, including for skewed OCR.
mod bands;

use super::{Direction, Entry, Style};
use crate::search::text::Item;
use std::collections::{HashMap, HashSet};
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
    // Outward fractions for marks only. Hit testing keeps the PDF endpoints.
    margin: [f64; 2],
    ink_end: f64,
    glyphless: bool,
}

pub(super) fn inverse([a, b, c, d, e, f]: [f64; 6], [x, y]: [f64; 2]) -> [f64; 2] {
    let det = a * d - b * c;
    [
        ((x - e) * d - (y - f) * c) / det,
        ((y - f) * a - (x - e) * b) / det,
    ]
}

/// A GlyphLessFont shared by EVB and Tesseract describes cap height, not
/// descender depth. As in Stable, infer a band only for words that actually
/// share a baseline. Individually fitted words keep their PDF boxes.
pub(super) fn ocr_bands(items: &[Entry], styles: &HashMap<String, Style>) -> Vec<Option<f64>> {
    let fonts: HashSet<_> = styles
        .iter()
        .filter(|(_, style)| style.glyphless_font)
        .map(|(name, _)| name)
        .collect();
    if fonts.is_empty() {
        return Vec::new();
    }

    /// Words drawn on one baseline, measured along it and across it: a scan is often a little
    /// askew, and its text layer with it.
    struct Row {
        members: Vec<usize>,
        words: usize,
        up: [f64; 2],
        origin: [f64; 2],
        /// Where the latest word starts. The space after it still has its height.
        last: [f64; 2],
        cap: f64,
        left: f64,
        right: f64,
    }
    let along = |up: [f64; 2], [x, y]: [f64; 2]| x * up[1] - y * up[0];
    let across = |up: [f64; 2], [x, y]: [f64; 2]| x * up[0] + y * up[1];
    // Where the baseline of a row lies at a place along it.
    let at = |row: &Row, place: f64| {
        let start = along(row.up, row.origin);
        let run = along(row.up, row.last) - start;
        let rise = across(row.up, row.last) - across(row.up, row.origin);
        let slope = if run == 0. { 0. } else { rise / run };
        let [far, high] = [place - start, slope * (place - start)];
        [
            row.origin[0] + row.up[1] * far + row.up[0] * high,
            row.origin[1] - row.up[0] * far + row.up[1] * high,
        ]
    };
    let mut rows: Vec<Row> = Vec::new();
    let mut ended = true;
    for (i, entry) in items.iter().enumerate() {
        let Entry::Item(item) = entry else { continue };
        if item.str.is_empty() {
            ended |= item.has_eol;
            continue;
        }
        let (Some([a, b, c, d, x, y]), Some(width)) = (item.matrix(), item.width) else {
            continue;
        };
        let (advance, cap) = (a.hypot(b), c.hypot(d));
        let up = [c / cap, d / cap];
        if !(advance > 0.0 && cap > 0.0)
            || (across(up, [a, b]) / advance).abs() > 0.01
            || item.dir == Direction::Ttb
            || !item
                .font_name
                .as_ref()
                .is_some_and(|name| fonts.contains(name))
        {
            ended |= item.has_eol;
            continue;
        }
        let word = usize::from(!item.str.trim().is_empty());
        let start = along(up, [x, y]);
        let end = start + width.copysign(along(up, [a, b]));
        // Rounding only: a line has one letter height, words fitted one by one do not.
        // Tesseract writes a small lean as upright words that step along the baseline.
        let same = |a: f64, b: f64| (a - b).abs() <= cap * 1e-3;
        if !ended
            && let Some(last) = rows.last_mut()
            && same(last.cap, cap)
            && same(last.up[0] * cap, up[0] * cap)
            && same(last.up[1] * cap, up[1] * cap)
            && (across(up, last.last) - across(up, [x, y])).abs()
                <= cap * 1e-3 + 0.03 * (along(up, last.last) - start).abs()
        {
            last.members.push(i);
            if word > 0 {
                last.last = [x, y];
            }
            last.words += word;
            last.left = last.left.min(start.min(end));
            last.right = last.right.max(start.max(end));
        } else {
            rows.push(Row {
                members: vec![i],
                words: word,
                up,
                origin: [x, y],
                last: [x, y],
                cap,
                left: start.min(end),
                right: start.max(end),
            });
        }
        ended = item.has_eol;
    }
    let mut bands = vec![None; items.len()];
    for (i, row) in rows.iter().enumerate().filter(|(_, row)| row.words >= 2) {
        // The measured cap already contains accent ink. Only the extension
        // below the baseline may yield to the next row, never the cap itself.
        let mut descent = row.cap / 3.;
        for next in [i.checked_sub(1).and_then(|j| rows.get(j)), rows.get(i + 1)]
            .into_iter()
            .flatten()
        {
            // Lines of one block lean alike; text turned another way limits nothing.
            if across(row.up, next.up) < 0.99 {
                continue;
            }
            // Lines that step or lean by different amounts come closest at an end of what they share.
            let ends = [next.left, next.right].map(|place| at(next, place));
            let [from, to] = ends.map(|end| along(row.up, end));
            let [low, high] = ends.map(|end| across(row.up, end));
            let shared = [row.left.max(from), row.right.min(to)];
            let below = shared
                .map(|place| {
                    let next = low + (high - low) * (place - from) / (to - from);
                    across(row.up, at(row, place)) - next
                })
                .into_iter()
                .fold(f64::INFINITY, f64::min);
            let gap = below - next.cap;
            if below > 0. && shared[0] < shared[1] {
                descent = descent.min((gap - 1.0_f64.min(gap.max(0.) * 0.5)).max(0.));
            }
        }
        for &member in &row.members {
            bands[member] = Some(descent / row.cap);
        }
    }
    bands
}

impl Run {
    pub fn new(
        index: usize,
        offset: usize,
        item: &Item,
        text: &str,
        style: &Style,
        band: Option<f64>,
    ) -> Option<Self> {
        let bytes = offset..offset + text.len();
        let [a, b, c, d, x, y] = item.matrix()?;
        let (width, height) = (item.width?, item.height?);
        let vertical = item.dir == Direction::Ttb;
        let mut matrix = if vertical {
            // Identity-V advances down from the column's centre line.
            let advance = height / c.hypot(d);
            [-c * advance, -d * advance, a, b, x - a / 2.0, y - b / 2.0]
        } else {
            // A direction change can produce a backwards gap across the entire line.
            let advance = if height == 0. && width > c.hypot(d) && a * d - b * c < 0. && text == " "
            {
                0.
            } else {
                width / a.hypot(b)
            };
            let (bottom, height) = match band {
                Some(descent) => (-descent, 1.0 + descent),
                None => {
                    let bottom = style.descent.unwrap_or(-0.2);
                    (bottom, style.ascent.unwrap_or(1.0 + bottom) - bottom)
                }
            };
            [
                a * advance,
                b * advance,
                c * height,
                d * height,
                x + c * bottom,
                y + d * bottom,
            ]
        };
        // Clusters are in visual order. A mirrored OCR run starts on the right.
        if item.dir == Direction::Rtl && a * d - b * c < 0. {
            for axis in 0..2 {
                matrix[4 + axis] += matrix[axis];
                matrix[axis] = -matrix[axis];
            }
        }
        let clusters = clusters(item, text, style, offset).unwrap_or_else(|| {
            // A multi-scalar ToUnicode mapping may be a single glyph. If
            // metrics cannot distinguish positions, select the item atomically.
            vec![Cluster {
                bytes: bytes.clone(),
                rtl: item.dir == Direction::Rtl,
                end: 1.0,
            }]
        });
        let mut margin = [0.; 2];
        let mut ink_end = 1.;
        if style.glyphless_font && !vertical && width > 0. && !text.trim().is_empty() {
            if text.ends_with(' ') && item.dir == Direction::Ltr {
                let end = offset + text.trim_end().len();
                if let Some(last) = clusters.iter().rev().find(|c| c.bytes.end == end) {
                    ink_end = last.end;
                }
            }
            margin = [0.05 * matrix[2].hypot(matrix[3]) / width; 2];
        }
        Some(Self {
            index,
            bytes,
            matrix,
            margin,
            ink_end,
            glyphless: style.glyphless_font && !vertical,
            clusters,
        })
    }

    /// The advance of a separately painted vowel belongs to its base.
    pub fn include_mark(&mut self, width: f64) {
        let em = self.matrix[0].hypot(self.matrix[1]);
        if em > 0. {
            for axis in 0..2 {
                let step = self.matrix[axis] * width / em;
                self.matrix[4 + axis] -= step;
                self.matrix[axis] += step;
            }
        }
    }

    // Consecutive words can be in either reading direction, with separate
    // space items between them. Measure the gap in each word's own axes.
    pub fn limit_margins(runs: &mut [Self], text: &str) {
        let mut words = runs
            .iter_mut()
            .filter(|run| !text[run.bytes.clone()].trim().is_empty());
        let Some(mut previous) = words.next() else {
            return;
        };
        for next in words {
            previous.limit_at(next);
            next.limit_at(previous);
            previous = next;
        }
    }

    fn limit_at(&mut self, other: &Self) {
        if self.margin == [0.; 2] {
            return;
        }
        let [a, b, c, d, x, y] = other.matrix;
        let [left, v] = inverse(self.matrix, [x + c / 2., y + d / 2.]);
        let [right, _] = inverse(
            self.matrix,
            [
                x + a * other.ink_end + c / 2.,
                y + b * other.ink_end + d / 2.,
            ],
        );
        if (0.0..=1.0).contains(&v) {
            if left + right >= self.ink_end {
                self.margin[1] = self.margin[1].min((left.min(right) - self.ink_end).max(0.) / 2.);
            } else {
                self.margin[0] = self.margin[0].min((-left.max(right)).max(0.) / 2.);
            }
        }
    }

    /// A DjVu text zone, in raw image pixels until [`Run::turn`] places it. The file names one box
    /// for the whole zone, so its letters share the width evenly.
    pub fn zone(index: usize, bytes: Range<usize>, text: &str, rect: [f64; 4]) -> Self {
        let [left, bottom, right, top] = rect;
        let letters = text
            .grapheme_indices(true)
            .map(|(i, letter)| Cluster {
                bytes: bytes.start + i..bytes.start + i + letter.len(),
                rtl: false,
                end: 0.0,
            })
            .collect();
        let mut clusters = in_visual_order(text, bytes.start, None, letters);
        let count = clusters.len() as f64;
        for (i, cluster) in clusters.iter_mut().enumerate() {
            cluster.end = (i + 1) as f64 / count;
        }
        Self {
            index,
            bytes,
            margin: [0.; 2],
            ink_end: 1.,
            glyphless: false,
            matrix: [right - left, 0.0, 0.0, top - bottom, left, bottom],
            clusters,
        }
    }

    /// Moves a zone from the raw image, `width` by `height`, onto the page that shows the image
    /// turned by `turn` degrees. What lies outside the image is cut off.
    pub fn turn(&mut self, turn: u16, (width, height): (f64, f64)) {
        let [across, _, _, up, x, y] = self.matrix;
        let (l, r) = (x.clamp(0.0, width), (x + across).clamp(0.0, width));
        let (b, t) = (y.clamp(0.0, height), (y + up).clamp(0.0, height));
        let [l, b, r, t] = match turn {
            90 => [height - t, l, height - b, r],
            180 => [width - r, height - t, width - l, height - b],
            270 => [b, width - r, t, width - l],
            _ => [l, b, r, t],
        };
        self.matrix = [(r - l).max(0.0), 0.0, 0.0, (t - b).max(0.0), l, b];
    }

    pub fn cluster_bytes(&self) -> usize {
        self.clusters.capacity() * size_of::<Cluster>()
    }

    /// Only stored marks can refer to the old equal cells. Compare both
    /// edges in the dominant run axis, undoing the cross-axis overhang of
    /// the bounding rectangle. An exact tie belongs to the old cells.
    fn old_cells(&self, rect: [f64; 4], word: &[Cluster], start: f64, step: f64) -> bool {
        let [a, b, c, d, x, y] = self.matrix;
        let [l, lo, r, hi] = rect;
        let (along, across, origin, low, high) = if a.abs() >= b.abs() {
            (a, c, x, l, r)
        } else {
            (b, d, y, lo, hi)
        };
        let left = (low - origin - across.min(0.)) / along;
        let right = (high - origin - across.max(0.)) / along;
        let (left, right) = (left.min(right), left.max(right));
        let error = |old: bool| {
            let (mut dl, mut dr) = (f64::INFINITY, f64::INFINITY);
            let mut from = start;
            for (i, cluster) in word.iter().enumerate() {
                let to = if old {
                    start + (i + 1) as f64 * step
                } else {
                    cluster.end
                };
                let (first, last) = if old {
                    (from, to)
                } else {
                    self.mark_edges(from, to)
                };
                dl = dl.min((left - first).abs());
                dr = dr.min((right - last).abs());
                from = to;
            }
            dl + dr
        };
        error(true) <= error(false) + 1e-12
    }

    pub fn bytes_in(&self, text: &str, rects: &[[f64; 4]], taken: &mut Vec<Range<usize>>) {
        let [a, b, c, d, x, y] = self.matrix;
        let space = |cl: &Cluster| self.glyphless && &text[cl.bytes.clone()] == " ";
        let mut start = 0.;
        for word in self.clusters.chunk_by(|p, q| !space(p) && !space(q)) {
            let end = word[word.len() - 1].end;
            let step = (end - start) / word.len() as f64;
            let (x0, x1) = (x + c / 2. + a * start, x + c / 2. + a * end);
            let (y0, y1) = (y + d / 2. + b * start, y + d / 2. + b * end);
            for &[l, lo, r, hi] in rects {
                if x0.max(x1) < l || x0.min(x1) > r || y0.max(y1) < lo || y0.min(y1) > hi {
                    continue;
                }
                let inside = |u: f64| {
                    (l..=r).contains(&(x + a * u + c / 2.))
                        && (lo..=hi).contains(&(y + b * u + d / 2.))
                };
                let old = self.glyphless
                    && word.len() > 1
                    && self.old_cells([l, lo, r, hi], word, start, step);
                let mut from = start;
                for (i, cluster) in word.iter().enumerate() {
                    let middle = if old {
                        start + (i as f64 + 0.5) * step
                    } else {
                        (from + cluster.end) / 2.
                    };
                    if inside(middle) {
                        taken.push(cluster.bytes.clone());
                    }
                    from = cluster.end;
                }
            }
            start = end;
        }
    }

    /// Where `hit` finds this run, as a quad.
    pub fn area(&self) -> [f64; 8] {
        self.quad(0., 1.)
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

    fn mark(&self, start: f64, end: f64) -> [f64; 8] {
        // Internal cuts share a boundary with the next letter: no gap.
        let (first, last) = self.mark_edges(start, end);
        self.quad(first, last)
    }

    fn mark_edges(&self, start: f64, end: f64) -> (f64, f64) {
        (
            if start == 0. { -self.margin[0] } else { start },
            if end == self.ink_end {
                end + self.margin[1]
            } else {
                end
            },
        )
    }

    /// `range` with every cluster of this run that it cuts taken whole.
    pub fn whole(&self, range: &Range<usize>) -> Range<usize> {
        self.clusters
            .iter()
            .filter(|cluster| range.start < cluster.bytes.end && range.end > cluster.bytes.start)
            .fold(range.clone(), |whole, cluster| {
                whole.start.min(cluster.bytes.start)..whole.end.max(cluster.bytes.end)
            })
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
                quads.push(self.mark(left, cursor));
            }
            cursor = cluster.end;
        }
        if let Some(left) = start {
            quads.push(self.mark(left, cursor));
        }
        Ok(())
    }
}

// Relative advances for common print faces. Unlisted letters share the
// default width, including scripts for which we have no estimate.
fn print_width(ch: char) -> f64 {
    match ch {
        'i' | 'l' | 'I' | 'j' | 'ι' | 'і' | '!' | '.' | ',' | ':' | ';' => 27.,
        'f' | 't' | 'r' | '(' | ')' | 'τ' | 'г' => 35.,
        's' | 'z' | 'J' | 'ε' | 'ς' | 'ζ' | 'з' | 'с' => 45.,
        'm' | 'w' | 'M' | 'ш' | 'щ' | 'ю' | 'ж' | 'ω' => 82.,
        'W' | 'Ш' | 'Щ' | 'Ж' | 'Ю' => 95.,
        'A'..='Z' | 'Α'..='Ω' | 'А'..='Я' | 'ы' | 'м' | 'ф' | 'ψ' | 'φ' => 68.,
        'a' | 'b' | 'd' | 'g' | 'h' | 'n' | 'o' | 'p' | 'q' | 'u' | 'α' | 'μ' | 'π' | 'σ' | 'η'
        | 'ν' | 'и' | 'н' | 'п' | 'я' => 56.,
        _ => 50.,
    }
}

/// Use PDF metrics for relative positions, fitting the sum to the measured
/// item advance. Word spaces are already in PDF units. The protocol omits
/// per-glyph W2, so only subdivide vertical runs consistent with full em cells.
fn clusters(item: &Item, text: &str, style: &Style, offset: usize) -> Option<Vec<Cluster>> {
    let [a, b, c, d, ..] = item.matrix()?;
    let em = a.hypot(b);
    let vertical = item.dir == Direction::Ttb;
    let mut clusters: Vec<Cluster> = Vec::new();
    // A glyph that stands for several letters gives none of them a width: the
    // index of its cluster and the letters in it.
    let mut unknown: Vec<(usize, usize)> = Vec::new();
    for (i, g) in text.grapheme_indices(true) {
        let advance = if vertical {
            c.hypot(d)
        } else if style.glyphless_font && g != " " {
            print_width(g.chars().next()?)
        } else if g == " " && text != item.str {
            // A separator moved before a mirrored glyph has no ink of its own.
            0.
        } else if g == " " {
            item.space_width
                .or_else(|| style.glyphless_font.then_some(em * 0.5))?
        } else {
            let width: Option<f64> = g
                .chars()
                .map(|ch| style.char_widths.get(&ch).copied().map(f64::from))
                .sum();
            let Some(width) = width else {
                let bytes = offset + i..offset + i + g.len();
                match unknown.last_mut() {
                    Some((at, letters)) if *at + 1 == clusters.len() => {
                        clusters[*at].bytes.end = bytes.end;
                        *letters += 1;
                    }
                    _ => {
                        unknown.push((clusters.len(), 1));
                        clusters.push(Cluster {
                            bytes,
                            rtl: false,
                            end: 0.0,
                        });
                    }
                }
                continue;
            };
            width * em / 1000.0
        };
        if advance <= 0.0 && !(g == " " && text != item.str) {
            return None;
        }
        clusters.push(Cluster {
            bytes: offset + i..offset + i + g.len(),
            rtl: false,
            end: advance,
        });
    }
    if !unknown.is_empty() {
        // Such glyphs share what the others leave of the item's width.
        let rest = item.width? - clusters.iter().map(|cluster| cluster.end).sum::<f64>();
        if rest.is_nan() || rest <= 0.0 {
            return None;
        }
        let all: usize = unknown.iter().map(|(_, letters)| letters).sum();
        for (at, letters) in unknown {
            clusters[at].end = rest * letters as f64 / all as f64;
        }
    }
    if style.glyphless_font && !vertical && text.contains(' ') {
        // Preserve the original 500-unit cells' total for each word, even
        // when the extractor includes a trailing space in the same item.
        let space = |cluster: &Cluster| {
            &text[cluster.bytes.start - offset..cluster.bytes.end - offset] == " "
        };
        for word in clusters.split_mut(space).filter(|word| !word.is_empty()) {
            let scale = em * 0.5 * word.len() as f64 / word.iter().map(|c| c.end).sum::<f64>();
            for cluster in word {
                cluster.end *= scale;
            }
        }
    }
    if !vertical {
        let level = if item.dir == Direction::Rtl {
            Level::rtl()
        } else {
            Level::ltr()
        };
        clusters = in_visual_order(text, offset, Some(level), clusters);
    }
    let mut total = 0.0;
    for cluster in &mut clusters {
        total += cluster.end;
        cluster.end = total;
    }
    if vertical && (total - item.height?).abs() > 1e-6 * total {
        return None;
    }
    for cluster in &mut clusters {
        cluster.end /= total;
    }
    Some(clusters)
}

/// Clusters from left to right, as `text` is drawn. Without a level the text's first strong letter
/// gives the direction.
fn in_visual_order(
    text: &str,
    offset: usize,
    level: Option<Level>,
    mut clusters: Vec<Cluster>,
) -> Vec<Cluster> {
    let bidi = ParagraphBidiInfo::new(text, level);
    let levels = bidi.reordered_levels(0..text.len());
    let cluster_levels: Vec<_> = clusters
        .iter_mut()
        .map(|cluster| {
            let level = levels[cluster.bytes.start - offset];
            cluster.rtl = level.is_rtl();
            level
        })
        .collect();
    ParagraphBidiInfo::reorder_visual(&cluster_levels)
        .into_iter()
        .map(|index| clusters[index].clone())
        .collect()
}
