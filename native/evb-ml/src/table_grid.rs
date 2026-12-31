//! Compact folded-BN INT8 `TableGridNet` runner and split-and-merge grid decoder.
//!
//! Predicts 2D `[h_seam, v_seam]` (`96x96`) + 1D `row_sep` (`96`) + 1D `col_sep` (`96`)
//! on a cropped table region (`384x384` RGB), combines with optional OCR word-box
//! seam-crossing evidence, and decodes a validated rectangular cell grid supporting
//! `rowSpan` and `colSpan` (e.g. grouped headers and Semitic verb paradigms).

use crate::{
    conv1d_k1, conv1d_k5_relu, conv2d_1x1, conv2d_3x3_s1_relu, conv2d_3x3_s2_relu, dec_stage,
    ds_seq, maxpool2d_2x2, resize_rgb_3ch, sigmoid, ConvParams, DecStageParams, DsBlockParams,
    EvbNetArchive,
};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

const TABLE_GRID_MODEL_BYTES: &[u8] = include_bytes!("../models/table_grid_v1.evbnet");
static GLOBAL_TABLE_GRID_MODEL: OnceLock<TableGridModel> = OnceLock::new();

pub fn global_table_grid_model() -> &'static TableGridModel {
    GLOBAL_TABLE_GRID_MODEL.get_or_init(|| TableGridModel::from_bytes(TABLE_GRID_MODEL_BYTES))
}

pub fn analyze_table_grid(
    crop_w: usize,
    crop_h: usize,
    sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
    words: &[TableWordBox],
) -> TableGridAnalysis {
    global_table_grid_model().analyze(crop_w, crop_h, sample_rgb, words)
}

pub const TABLE_IN_SZ: usize = 384;
pub const TABLE_OUT_SZ: usize = 96;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableWordBox {
    /// Normalized `[x1, y1, x2, y2]` inside the table crop (`[0, 1]`).
    pub bbox: [f32; 4],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecodedTableCell {
    pub row: u32,
    pub col: u32,
    pub row_span: u32,
    pub col_span: u32,
    /// Normalized `[x1, y1, x2, y2]` inside the table crop (`[0, 1]`).
    pub bbox: [f32; 4],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableGridAnalysis {
    pub rows: u32,
    pub cols: u32,
    pub confidence: f32,
    pub row_cuts: Vec<f32>,
    pub col_cuts: Vec<f32>,
    pub cells: Vec<DecodedTableCell>,
}

pub struct TableGridModel {
    stem1: ConvParams,
    stem2: ConvParams,
    enc2: [DsBlockParams; 2],
    enc3: [DsBlockParams; 2],
    enc4: [DsBlockParams; 2],
    bottleneck: [DsBlockParams; 2],
    dec4: DecStageParams,
    dec3: DecStageParams,
    dec2: DecStageParams,
    seam_head0: ConvParams,
    seam_head1: ConvParams,
    row0: ConvParams,
    row1: ConvParams,
    row2: ConvParams,
    col0: ConvParams,
    col1: ConvParams,
    col2: ConvParams,
}

impl TableGridModel {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut archive = EvbNetArchive::from_bytes(bytes);
        Self {
            stem1: archive.take_conv("stem1"),
            stem2: archive.take_conv("stem2"),
            enc2: [archive.take_ds("enc2.0"), archive.take_ds("enc2.1")],
            enc3: [archive.take_ds("enc3.0"), archive.take_ds("enc3.1")],
            enc4: [archive.take_ds("enc4.0"), archive.take_ds("enc4.1")],
            bottleneck: [
                archive.take_ds("bottleneck.0"),
                archive.take_ds("bottleneck.1"),
            ],
            dec4: archive.take_dec("dec4"),
            dec3: archive.take_dec("dec3"),
            dec2: archive.take_dec("dec2"),
            seam_head0: archive.take_conv("seam_head.0"),
            seam_head1: archive.take_conv("seam_head.1"),
            row0: archive.take_conv("row_head.0"),
            row1: archive.take_conv("row_head.1"),
            row2: archive.take_conv("row_head.2"),
            col0: archive.take_conv("col_head.0"),
            col1: archive.take_conv("col_head.1"),
            col2: archive.take_conv("col_head.2"),
        }
    }

    /// Raw forward pass on `[3, 384, 384]` CHW float32 input.
    /// Returns `(seam_2d [2 * 96 * 96], row_1d [96], col_1d [96])`.
    pub fn forward(&self, input: &[f32]) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
        let s1 = conv2d_3x3_s2_relu(input, 3, TABLE_IN_SZ, TABLE_IN_SZ, &self.stem1); // 192
        let s2_in = conv2d_3x3_s2_relu(
            &s1,
            self.stem1.c_out,
            TABLE_IN_SZ / 2,
            TABLE_IN_SZ / 2,
            &self.stem2,
        ); // 96
        drop(s1);
        let s2 = ds_seq(&s2_in, TABLE_OUT_SZ, TABLE_OUT_SZ, &self.enc2);
        drop(s2_in);

        let c2 = self.enc2[1].pw.c_out;
        let p2 = maxpool2d_2x2(&s2, c2, TABLE_OUT_SZ, TABLE_OUT_SZ); // 48
        let s3 = ds_seq(&p2, TABLE_OUT_SZ / 2, TABLE_OUT_SZ / 2, &self.enc3);
        drop(p2);

        let c3 = self.enc3[1].pw.c_out;
        let p3 = maxpool2d_2x2(&s3, c3, TABLE_OUT_SZ / 2, TABLE_OUT_SZ / 2); // 24
        let s4 = ds_seq(&p3, TABLE_OUT_SZ / 4, TABLE_OUT_SZ / 4, &self.enc4);
        drop(p3);

        let c4 = self.enc4[1].pw.c_out;
        let p4 = maxpool2d_2x2(&s4, c4, TABLE_OUT_SZ / 4, TABLE_OUT_SZ / 4); // 12
        let b = ds_seq(&p4, TABLE_OUT_SZ / 8, TABLE_OUT_SZ / 8, &self.bottleneck);
        drop(p4);

        let d4 = dec_stage(&b, &s4, TABLE_OUT_SZ / 8, TABLE_OUT_SZ / 8, &self.dec4);
        drop(b);
        drop(s4);
        let d3 = dec_stage(&d4, &s3, TABLE_OUT_SZ / 4, TABLE_OUT_SZ / 4, &self.dec3);
        drop(d4);
        drop(s3);
        let d2 = dec_stage(&d3, &s2, TABLE_OUT_SZ / 2, TABLE_OUT_SZ / 2, &self.dec2);
        drop(d3);
        drop(s2);

        let sm0 = conv2d_3x3_s1_relu(&d2, TABLE_OUT_SZ, TABLE_OUT_SZ, &self.seam_head0);
        let mut seam_2d = conv2d_1x1(&sm0, TABLE_OUT_SZ, TABLE_OUT_SZ, &self.seam_head1, false);
        drop(sm0);
        for v in &mut seam_2d {
            *v = sigmoid(*v);
        }

        let c_d2 = self.dec2.ds.pw.c_out;
        let plane = TABLE_OUT_SZ * TABLE_OUT_SZ;
        let inv = 1.0 / TABLE_OUT_SZ as f32;

        // Row features: pool horizontally along X -> [c_d2, 96]
        let mut row_feat = vec![0.0f32; c_d2 * TABLE_OUT_SZ];
        // Col features: pool vertically along Y -> [c_d2, 96]
        let mut col_feat = vec![0.0f32; c_d2 * TABLE_OUT_SZ];
        for c in 0..c_d2 {
            let p = &d2[c * plane..(c + 1) * plane];
            let r_out = &mut row_feat[c * TABLE_OUT_SZ..(c + 1) * TABLE_OUT_SZ];
            let c_out = &mut col_feat[c * TABLE_OUT_SZ..(c + 1) * TABLE_OUT_SZ];
            let mut col_sums = [0.0f32; TABLE_OUT_SZ];
            let mut col_maxs = [f32::NEG_INFINITY; TABLE_OUT_SZ];
            for y in 0..TABLE_OUT_SZ {
                let row = &p[y * TABLE_OUT_SZ..(y + 1) * TABLE_OUT_SZ];
                let mut r_sum = 0.0f32;
                let mut r_max = f32::NEG_INFINITY;
                for x in 0..TABLE_OUT_SZ {
                    let v = row[x];
                    r_sum += v;
                    if v > r_max {
                        r_max = v;
                    }
                    col_sums[x] += v;
                    if v > col_maxs[x] {
                        col_maxs[x] = v;
                    }
                }
                r_out[y] = 0.5 * (r_sum * inv) + 0.5 * r_max;
            }
            for x in 0..TABLE_OUT_SZ {
                c_out[x] = 0.5 * (col_sums[x] * inv) + 0.5 * col_maxs[x];
            }
        }

        let r0 = conv1d_k5_relu(&row_feat, TABLE_OUT_SZ, &self.row0);
        let r1 = conv1d_k5_relu(&r0, TABLE_OUT_SZ, &self.row1);
        let mut row_1d = conv1d_k1(&r1, TABLE_OUT_SZ, &self.row2);
        for v in &mut row_1d {
            *v = sigmoid(*v);
        }

        let co0 = conv1d_k5_relu(&col_feat, TABLE_OUT_SZ, &self.col0);
        let co1 = conv1d_k5_relu(&co0, TABLE_OUT_SZ, &self.col1);
        let mut col_1d = conv1d_k1(&co1, TABLE_OUT_SZ, &self.col2);
        for v in &mut col_1d {
            *v = sigmoid(*v);
        }

        (seam_2d, row_1d, col_1d)
    }

    pub fn analyze(
        &self,
        crop_w: usize,
        crop_h: usize,
        sample_rgb: impl FnMut(usize, usize) -> [u8; 3],
        words: &[TableWordBox],
    ) -> TableGridAnalysis {
        let input = resize_rgb_3ch(crop_w, crop_h, TABLE_IN_SZ, TABLE_IN_SZ, sample_rgb);
        let (seam_2d, row_1d, col_1d) = self.forward(&input);
        decode_split_and_merge_grid(&seam_2d, &row_1d, &col_1d, words)
    }
}

fn find_1d_cuts(
    profile: &[f32],
    threshold: f32,
    min_gap: usize,
    max_cuts: usize,
) -> Vec<(usize, f32)> {
    let n = profile.len();
    let margin = 3usize.min(n / 6);
    let mut peaks: Vec<(usize, f32)> = Vec::new();
    for i in margin..(n.saturating_sub(margin)) {
        let v = profile[i];
        if v >= threshold && v >= profile[i - 1] && v >= profile[i + 1] {
            peaks.push((i, v));
        }
    }
    peaks.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut kept: Vec<(usize, f32)> = Vec::new();
    for (idx, score) in peaks {
        if kept
            .iter()
            .all(|&(other, _)| idx.abs_diff(other) >= min_gap)
        {
            kept.push((idx, score));
            if kept.len() >= max_cuts {
                break;
            }
        }
    }
    kept.sort_by_key(|&(idx, _)| idx);
    kept
}

/// Minimum width of a word-free vertical lane, as a share of the table crop width.
const WORD_LANE_MIN_WIDTH: f32 = 0.02;
/// Horizontal sampling resolution for word-free vertical lanes.
const WORD_LANE_BINS: usize = 384;

/// The non-empty text rows (between consecutive `row_cuts`) as the indices of
/// the words whose vertical centers they hold.
fn text_rows(words: &[TableWordBox], row_cuts: &[f32]) -> Vec<Vec<usize>> {
    let mut rows = vec![Vec::new(); row_cuts.len().saturating_sub(1)];
    for (index, word) in words.iter().enumerate() {
        let cy = 0.5 * (word.bbox[1] + word.bbox[3]);
        if let Some(row) = (0..rows.len()).find(|&r| cy >= row_cuts[r] && cy <= row_cuts[r + 1]) {
            rows[row].push(index);
        }
    }
    rows.retain(|row| !row.is_empty());
    rows
}

#[derive(PartialEq)]
enum RowAtCut {
    /// A word of the row crosses the cut.
    Crossed,
    /// The row has words wholly on both sides of the cut and none across it.
    Separated,
    /// All of the row's words lie on one side of the cut.
    OneSided,
}

fn row_at_cut(words: &[TableWordBox], row: &[usize], x: f32) -> RowAtCut {
    let boxes = || row.iter().map(|&index| &words[index].bbox);
    if boxes().any(|b| b[0] < x && b[2] > x) {
        RowAtCut::Crossed
    } else if boxes().any(|b| b[2] <= x) && boxes().any(|b| b[0] >= x) {
        RowAtCut::Separated
    } else {
        RowAtCut::OneSided
    }
}

/// Column cuts read from OCR words alone for tables drawn without rules, such as
/// aligned word lists: the centers of vertical lanes at least
/// `WORD_LANE_MIN_WIDTH` wide that no word crosses in at least three quarters of
/// the text rows and that separate at least `max(3, 60%)` of them.
/// Each cut scores its share of separated text rows.
fn find_word_lane_cuts(words: &[TableWordBox], rows: &[Vec<usize>]) -> Vec<(f32, f32)> {
    if rows.len() < 3 {
        return Vec::new();
    }
    let min_support = 3usize.max((0.6 * rows.len() as f32).ceil() as usize);
    let support_at = |x: f32| -> Option<usize> {
        let states: Vec<RowAtCut> = rows.iter().map(|row| row_at_cut(words, row, x)).collect();
        let crossed = states
            .iter()
            .filter(|&state| *state == RowAtCut::Crossed)
            .count();
        let separated = states
            .iter()
            .filter(|&state| *state == RowAtCut::Separated)
            .count();
        (4 * crossed <= rows.len() && separated >= min_support).then_some(separated)
    };
    let min_bins = (WORD_LANE_MIN_WIDTH * WORD_LANE_BINS as f32).ceil() as usize;
    let mut cuts = Vec::new();
    let mut lane_start: Option<usize> = None;
    for bin in 0..=WORD_LANE_BINS {
        let open = bin < WORD_LANE_BINS
            && support_at((bin as f32 + 0.5) / WORD_LANE_BINS as f32).is_some();
        match (open, lane_start) {
            (true, None) => lane_start = Some(bin),
            (false, Some(start)) => {
                lane_start = None;
                if bin - start >= min_bins {
                    let x = 0.5 * (start + bin) as f32 / WORD_LANE_BINS as f32;
                    let support = support_at(x).unwrap_or(min_support);
                    cuts.push((x, support as f32 / rows.len() as f32));
                }
            }
            _ => {}
        }
    }
    cuts
}

/// Drops outer rows (`axis` 1) or columns (`axis` 0) without a word, such as the
/// paper between the edge of the crop and the table's border. A word is in a strip
/// that holds more than a quarter of it.
fn drop_empty_edges(cuts: &mut Vec<f32>, words: &[TableWordBox], axis: usize) {
    let empty = |strip: &[f32]| {
        words.iter().all(|word| {
            let (start, end) = (word.bbox[axis], word.bbox[axis + 2]);
            end.min(strip[1]) - start.max(strip[0]) <= 0.25 * (end - start)
        })
    };
    while !words.is_empty() && cuts.len() > 2 && empty(&cuts[..2]) {
        cuts.remove(0);
    }
    while !words.is_empty() && cuts.len() > 2 && empty(&cuts[cuts.len() - 2..]) {
        cuts.pop();
    }
}

/// Split-and-merge rectangular table grid decoder:
/// 1. Proposes row and column cuts from `row_1d` and `col_1d` peaks. An outer
///    column cut that no text row separates is a text margin and is dropped;
///    when no model column cut remains, column cuts come from word-free
///    vertical lanes (`find_word_lane_cuts`).
/// 2. Builds an initial `R x C` grid without empty outer rows and columns.
/// 3. Merges horizontally adjacent cells whenever the local 2D vertical seam
///    along their shared edge is weak (`< 0.30`) OR an OCR word bridges the seam;
///    cells split by a word lane merge only where a word bridges it.
/// 4. Merges vertically adjacent cells (of matching horizontal span) whenever
///    the local 2D horizontal seam is weak (`< 0.30`) OR a word bridges it.
pub fn decode_split_and_merge_grid(
    seam_2d: &[f32],
    row_1d: &[f32],
    col_1d: &[f32],
    words: &[TableWordBox],
) -> TableGridAnalysis {
    let plane = TABLE_OUT_SZ * TABLE_OUT_SZ;
    let h_seam = &seam_2d[0..plane];
    let v_seam = &seam_2d[plane..2 * plane];

    let row_peaks = find_1d_cuts(row_1d, 0.42, 3, 60);
    let col_peaks = find_1d_cuts(col_1d, 0.42, 4, 24);

    let mut row_cuts = Vec::with_capacity(row_peaks.len() + 2);
    row_cuts.push(0.0f32);
    for &(idx, _) in &row_peaks {
        row_cuts.push((idx as f32 + 0.5) / TABLE_OUT_SZ as f32);
    }
    row_cuts.push(1.0f32);

    let mut col_scored: Vec<(f32, f32)> = col_peaks
        .iter()
        .map(|&(idx, score)| ((idx as f32 + 0.5) / TABLE_OUT_SZ as f32, score))
        .collect();
    // With words in at least three text rows, an outer column cut that no row
    // separates is a text margin, such as the left edge of a word list, rather
    // than a column boundary.
    let rows = text_rows(words, &row_cuts);
    let separated_by = |x: f32| {
        rows.iter()
            .any(|row| row_at_cut(words, row, x) == RowAtCut::Separated)
    };
    if rows.len() >= 3 {
        while col_scored.first().is_some_and(|&(x, _)| !separated_by(x)) {
            col_scored.remove(0);
        }
        while col_scored.last().is_some_and(|&(x, _)| !separated_by(x)) {
            col_scored.pop();
        }
    }
    let word_lane_columns = col_scored.is_empty();
    if word_lane_columns {
        col_scored = find_word_lane_cuts(words, &rows);
    }

    let mut col_cuts = Vec::with_capacity(col_scored.len() + 2);
    col_cuts.push(0.0f32);
    col_cuts.extend(col_scored.iter().map(|&(x, _)| x));
    col_cuts.push(1.0f32);

    // Average peak confidence across both axes; require at least 2x2 structure for high confidence.
    let confidence = if row_cuts.len() < 3 || col_cuts.len() < 3 {
        0.0
    } else {
        let r_mean = row_peaks.iter().map(|&(_, s)| s).sum::<f32>() / row_peaks.len() as f32;
        let c_mean = col_scored.iter().map(|&(_, s)| s).sum::<f32>() / col_scored.len() as f32;
        (0.5 * (r_mean + c_mean)).clamp(0.0, 1.0)
    };
    drop_empty_edges(&mut row_cuts, words, 1);
    drop_empty_edges(&mut col_cuts, words, 0);
    let nrows = row_cuts.len() - 1;
    let ncols = col_cuts.len() - 1;

    // Helper: mean 2D vertical seam strength along x = col_cuts[c] over y in [y1, y2]
    let v_seam_strength = |c_idx: usize, y1: f32, y2: f32| -> f32 {
        let gx = ((col_cuts[c_idx] * TABLE_OUT_SZ as f32).round() as usize).min(TABLE_OUT_SZ - 1);
        let gy1 = ((y1 * TABLE_OUT_SZ as f32).floor() as usize).min(TABLE_OUT_SZ - 1);
        let gy2 = ((y2 * TABLE_OUT_SZ as f32).ceil() as usize).clamp(gy1 + 1, TABLE_OUT_SZ);
        let mut sum = 0.0f32;
        for y in gy1..gy2 {
            let mut m = v_seam[y * TABLE_OUT_SZ + gx];
            if gx > 0 {
                m = m.max(v_seam[y * TABLE_OUT_SZ + gx - 1]);
            }
            if gx + 1 < TABLE_OUT_SZ {
                m = m.max(v_seam[y * TABLE_OUT_SZ + gx + 1]);
            }
            sum += m;
        }
        sum / (gy2 - gy1) as f32
    };

    let h_seam_strength = |r_idx: usize, x1: f32, x2: f32| -> f32 {
        let gy = ((row_cuts[r_idx] * TABLE_OUT_SZ as f32).round() as usize).min(TABLE_OUT_SZ - 1);
        let gx1 = ((x1 * TABLE_OUT_SZ as f32).floor() as usize).min(TABLE_OUT_SZ - 1);
        let gx2 = ((x2 * TABLE_OUT_SZ as f32).ceil() as usize).clamp(gx1 + 1, TABLE_OUT_SZ);
        let mut sum = 0.0f32;
        for x in gx1..gx2 {
            let mut m = h_seam[gy * TABLE_OUT_SZ + x];
            if gy > 0 {
                m = m.max(h_seam[(gy - 1) * TABLE_OUT_SZ + x]);
            }
            if gy + 1 < TABLE_OUT_SZ {
                m = m.max(h_seam[(gy + 1) * TABLE_OUT_SZ + x]);
            }
            sum += m;
        }
        sum / (gx2 - gx1) as f32
    };

    let word_bridges_vertical = |x_cut: f32, y1: f32, y2: f32| -> bool {
        words.iter().any(|w| {
            let cy = 0.5 * (w.bbox[1] + w.bbox[3]);
            let ww = w.bbox[2] - w.bbox[0];
            cy >= y1
                && cy <= y2
                && ww > 0.0
                && (x_cut - w.bbox[0]) > 0.22 * ww
                && (w.bbox[2] - x_cut) > 0.22 * ww
        })
    };

    let word_bridges_horizontal = |y_cut: f32, x1: f32, x2: f32| -> bool {
        words.iter().any(|w| {
            let cx = 0.5 * (w.bbox[0] + w.bbox[2]);
            let wh = w.bbox[3] - w.bbox[1];
            cx >= x1
                && cx <= x2
                && wh > 0.0
                && (y_cut - w.bbox[1]) > 0.28 * wh
                && (w.bbox[3] - y_cut) > 0.28 * wh
        })
    };

    // Pass 1: Horizontal merges within each row (colSpan)
    // Represent each row as a list of (c_start, col_span)
    let mut row_spans: Vec<Vec<(usize, usize)>> = Vec::with_capacity(nrows);
    for r in 0..nrows {
        let y1 = row_cuts[r];
        let y2 = row_cuts[r + 1];
        let mut spans: Vec<(usize, usize)> = Vec::new();
        let mut c = 0usize;
        while c < ncols {
            let start = c;
            while c + 1 < ncols {
                let x_cut = col_cuts[c + 1];
                let weak_seam = !word_lane_columns && v_seam_strength(c + 1, y1, y2) < 0.28;
                if weak_seam || word_bridges_vertical(x_cut, y1, y2) {
                    c += 1;
                } else {
                    break;
                }
            }
            spans.push((start, c - start + 1));
            c += 1;
        }
        row_spans.push(spans);
    }

    // Pass 2: Vertical merges across consecutive rows with identical (c_start, col_span)
    let mut merged_into_prev = vec![vec![false; ncols]; nrows];
    let mut cells: Vec<DecodedTableCell> = Vec::new();
    for r in 0..nrows {
        for &(c_start, col_span) in &row_spans[r] {
            if merged_into_prev[r][c_start] {
                continue;
            }
            let x1 = col_cuts[c_start];
            let x2 = col_cuts[c_start + col_span];
            let mut row_span = 1usize;
            while r + row_span < nrows {
                let next_r = r + row_span;
                let has_exact_span = row_spans[next_r]
                    .iter()
                    .any(|&(nc, ncs)| nc == c_start && ncs == col_span);
                if !has_exact_span {
                    break;
                }
                let y_cut = row_cuts[next_r];
                let seam = h_seam_strength(next_r, x1, x2);
                if seam < 0.26 || word_bridges_horizontal(y_cut, x1, x2) {
                    merged_into_prev[next_r][c_start] = true;
                    row_span += 1;
                } else {
                    break;
                }
            }
            cells.push(DecodedTableCell {
                row: r as u32,
                col: c_start as u32,
                row_span: row_span as u32,
                col_span: col_span as u32,
                bbox: [x1, row_cuts[r], x2, row_cuts[r + row_span]],
            });
        }
    }

    TableGridAnalysis {
        rows: nrows as u32,
        cols: ncols as u32,
        confidence,
        row_cuts,
        col_cuts,
        cells,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_grid_evbnet_matches_pytorch_reference_numerically() {
        let model = global_table_grid_model();
        let plane = TABLE_IN_SZ * TABLE_IN_SZ;
        let mut inp = vec![0.92f32; 3 * plane];
        for c in 0..3 {
            let base = c * plane;
            for &r in &[96usize, 192, 288] {
                for y in (r - 1)..=(r + 1) {
                    for x in 16..(TABLE_IN_SZ - 16) {
                        inp[base + y * TABLE_IN_SZ + x] = 0.15;
                    }
                }
            }
            for &col in &[128usize, 256] {
                for y in 16..(TABLE_IN_SZ - 16) {
                    for x in (col - 1)..=(col + 1) {
                        inp[base + y * TABLE_IN_SZ + x] = 0.15;
                    }
                }
            }
        }
        let (s2, r1, c1) = model.forward(&inp);
        let out_plane = TABLE_OUT_SZ * TABLE_OUT_SZ;
        let h_mean = s2[..out_plane].iter().sum::<f32>() / out_plane as f32;
        let v_mean = s2[out_plane..].iter().sum::<f32>() / out_plane as f32;
        let r_mean = r1.iter().sum::<f32>() / TABLE_OUT_SZ as f32;
        let c_mean = c1.iter().sum::<f32>() / TABLE_OUT_SZ as f32;
        let r_max = r1.iter().copied().fold(0.0f32, f32::max);
        let c_max = c1.iter().copied().fold(0.0f32, f32::max);

        assert!((h_mean - 0.08981).abs() < 0.015, "h_mean={h_mean}");
        assert!((v_mean - 0.117342).abs() < 0.015, "v_mean={v_mean}");
        assert!((r_mean - 0.097567).abs() < 0.015, "r_mean={r_mean}");
        assert!((c_mean - 0.265365).abs() < 0.025, "c_mean={c_mean}");
        assert!((r_max - 0.999278).abs() < 0.02, "r_max={r_max}");
        assert!((c_max - 0.991966).abs() < 0.02, "c_max={c_max}");
    }

    /// Model outputs for a rule-less six-row word list whose only column peak
    /// sits on the list's left text edge (bin 16), as `TableGridNet` reads one.
    fn word_list_model_outputs() -> (Vec<f32>, Vec<f32>, Vec<f32>) {
        let plane = TABLE_OUT_SZ * TABLE_OUT_SZ;
        let row_bins = [16usize, 32, 48, 64, 80];
        let mut seam = vec![0.0f32; 2 * plane];
        for y in 0..TABLE_OUT_SZ {
            for x in 0..TABLE_OUT_SZ {
                if row_bins.contains(&y) {
                    seam[y * TABLE_OUT_SZ + x] = 0.9;
                }
                if x == 16 {
                    seam[plane + y * TABLE_OUT_SZ + x] = 0.6;
                }
            }
        }
        let mut rows = vec![0.0f32; TABLE_OUT_SZ];
        for &bin in &row_bins {
            rows[bin] = 0.9;
        }
        let mut cols = vec![0.0f32; TABLE_OUT_SZ];
        cols[16] = 0.8;
        (seam, rows, cols)
    }

    fn row_band(row: usize) -> (f32, f32) {
        let y1 = row as f32 / 6.0;
        (y1 + 0.03, y1 + 0.13)
    }

    #[test]
    fn decoder_splits_rule_less_word_list_at_its_word_lane() {
        let (seam, rows, cols) = word_list_model_outputs();
        let (hy1, hy2) = row_band(0);
        // A centered header word crosses the model's margin cut at x = 0.172.
        let mut words = vec![
            TableWordBox {
                bbox: [0.10, hy1, 0.20, hy2],
            },
            TableWordBox {
                bbox: [0.22, hy1, 0.34, hy2],
            },
            TableWordBox {
                bbox: [0.57, hy1, 0.86, hy2],
            },
        ];
        for row in 1..6 {
            let (y1, y2) = row_band(row);
            words.push(TableWordBox {
                bbox: [0.18, y1, 0.26, y2],
            });
            words.push(TableWordBox {
                bbox: [0.70, y1, 0.78, y2],
            });
        }
        let grid = decode_split_and_merge_grid(&seam, &rows, &cols, &words);
        assert_eq!((grid.rows, grid.cols), (6, 2), "{grid:?}");
        assert!(
            grid.col_cuts[1] > 0.34 && grid.col_cuts[1] < 0.57,
            "{:?}",
            grid.col_cuts
        );
        assert!(grid.confidence >= 0.48, "conf={}", grid.confidence);
        assert_eq!(grid.cells.len(), 12, "{:?}", grid.cells);
        assert!(grid
            .cells
            .iter()
            .all(|cell| cell.row_span == 1 && cell.col_span == 1));
    }

    #[test]
    fn decoder_keeps_prose_without_a_shared_word_lane_in_one_column() {
        let (seam, rows, cols) = word_list_model_outputs();
        let mut words = Vec::new();
        for row in 0..6 {
            let (y1, y2) = row_band(row);
            let shift = 0.07 * row as f32;
            for start in [0.18 + shift, 0.45 + shift] {
                words.push(TableWordBox {
                    bbox: [start, y1, start + 0.24, y2],
                });
            }
        }
        let grid = decode_split_and_merge_grid(&seam, &rows, &cols, &words);
        assert_eq!(grid.cols, 1, "{grid:?}");
        assert_eq!(grid.confidence, 0.0);
    }

    #[test]
    fn decoder_drops_the_paper_around_a_border_and_keeps_an_empty_middle_row() {
        let seam = vec![0.9f32; 2 * TABLE_OUT_SZ * TABLE_OUT_SZ];
        let mut rows = vec![0.0f32; TABLE_OUT_SZ];
        let mut cols = vec![0.0f32; TABLE_OUT_SZ];
        for bin in [6, 34, 62, 90] {
            rows[bin] = 0.9;
        }
        for bin in [5, 48, 90] {
            cols[bin] = 0.9;
        }
        let word = |x: f32, y: f32| TableWordBox {
            bbox: [x, y, x + 0.2, y + 0.1],
        };
        let words = [
            word(0.2, 0.15),
            word(0.6, 0.15),
            word(0.2, 0.75),
            word(0.6, 0.75),
        ];
        let grid = decode_split_and_merge_grid(&seam, &rows, &cols, &words);
        assert_eq!((grid.rows, grid.cols), (3, 2), "{grid:?}");
        assert_eq!((grid.cells[0].row, grid.cells[0].col), (0, 0));
        assert_eq!(grid.cells.len(), 6, "{:?}", grid.cells);
    }

    #[test]
    fn analyze_table_grid_decodes_ruled_grid_and_word_bridged_colspan() {
        let w = 384usize;
        let h = 384usize;
        let sample = |x: usize, y: usize| -> [u8; 3] {
            let on_h = [96, 192, 288]
                .iter()
                .any(|&ry| y.abs_diff(ry) <= 1 && x >= 12 && x <= w - 12);
            let on_v = [128, 256]
                .iter()
                .any(|&cx| x.abs_diff(cx) <= 1 && y >= 96 && y <= h - 12);
            if on_h || on_v {
                [25, 25, 25]
            } else {
                [240, 240, 240]
            }
        };
        // Word spanning across x=128 in the top header row forces colSpan >= 2.
        let words = [
            TableWordBox {
                bbox: [0.10, 0.06, 0.60, 0.18],
            },
            TableWordBox {
                bbox: [0.75, 0.80, 0.90, 0.90],
            },
        ];
        let analysis = analyze_table_grid(w, h, sample, &words);
        assert!(analysis.rows >= 3, "rows={}", analysis.rows);
        assert!(analysis.cols >= 2, "cols={}", analysis.cols);
        assert!(analysis.confidence >= 0.5, "conf={}", analysis.confidence);
        assert!(
            analysis
                .cells
                .iter()
                .any(|cell| cell.row == 0 && cell.col_span >= 2),
            "expected merged header cell: {:?}",
            analysis.cells
        );
    }
}
