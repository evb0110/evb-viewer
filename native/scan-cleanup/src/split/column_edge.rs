//! Column-edge and flat-paper gutter validation.
//!
//! A justified text column, framed map border, or dark manuscript plate meets
//! a flat white gutter along a sharp vertical step that can vote like a fold
//! line or one-sided gutter shadow. Cutting there slices into printed content
//! instead of dividing the gutter between the two pages.

use super::{
    column_counts_range, mean_luminance, Candidate, FoldCandidate, SoftGutterCandidate,
    MAX_EVIDENCE_DISAGREEMENT,
};
use scan_primitives::{BinaryImage, GrayImage};

pub(super) struct ColumnEdgeRejection {
    pub(super) rejected: bool,
    pub(super) disagreeing: bool,
    pub(super) fallback_x: f64,
}

pub(super) fn evaluate_column_edge(
    gray: &GrayImage,
    spine_gray: &GrayImage,
    binary: &BinaryImage,
    whitespace: Candidate,
    decision_x: f64,
    soft_gutter: Option<SoftGutterCandidate>,
    fold: Option<FoldCandidate>,
    agrees: bool,
    position: f64,
) -> ColumnEdgeRejection {
    let edge_reach = (gray.width() as f64 * 0.01).max(3.0);
    let at_edge = |x: f64| {
        [whitespace.start, whitespace.end]
            .iter()
            .any(|&edge| (x - edge as f64).abs() <= edge_reach)
    };
    let at_ink_edge = at_edge(decision_x);
    let soft_only_at_edge = soft_gutter.is_none_or(|candidate| at_edge(candidate.x));
    let reference_gray =
        if spine_gray.width() == gray.width() && spine_gray.height() == gray.height() {
            spine_gray
        } else {
            gray
        };
    let clean_midpoint = flat_paper_clean_midpoint(reference_gray, binary, whitespace, edge_reach);
    let rejected = at_ink_edge && soft_only_at_edge && clean_midpoint.is_some();
    let disagreeing = rejected
        && !agrees
        && fold.is_some_and(|global| {
            let w = gray.width().max(1) as f64;
            let global_pos = global.x / w;
            let global_gap = (global.x - decision_x).abs() / w;
            (0.42..=0.58).contains(&global_pos)
                && (position - 0.5).abs() > 0.08
                && global_gap > MAX_EVIDENCE_DISAGREEMENT
        });
    ColumnEdgeRejection {
        rejected,
        disagreeing,
        fallback_x: clean_midpoint.unwrap_or(whitespace.x),
    }
}

/// Checks whether the whitespace interior away from both edges is flat,
/// shadow-free paper (ignoring sparse `quiet_limit` edge tails and isolated
/// specks), and returns the midpoint of its longest binary-clean paper run.
fn flat_paper_clean_midpoint(
    gray: &GrayImage,
    binary: &BinaryImage,
    whitespace: Candidate,
    reach: f64,
) -> Option<f64> {
    let left = whitespace.start + reach.ceil() as usize;
    let right = whitespace.end.saturating_sub(reach.ceil() as usize);
    if left >= right || right > gray.width() || right > binary.width() {
        return None;
    }
    let clean_limit = (binary.height() as f64 * 0.002).round().max(1.0) as usize;
    let all_counts =
        column_counts_range(binary, whitespace.start, whitespace.end.min(binary.width()));
    let interior_start = left - whitespace.start;
    let interior_end = right - whitespace.start;
    let interior_len = interior_end - interior_start;
    let mut clean_means = Vec::with_capacity(interior_len);
    for (offset, &count) in all_counts[interior_start..interior_end].iter().enumerate() {
        if count <= clean_limit {
            let x = left + offset;
            clean_means.push(mean_luminance(gray, x, x + 1));
        }
    }
    // Require most of the interior to be clean paper so a broad shadow or
    // printed structure is never treated as flat paper.
    if clean_means.is_empty() || clean_means.len() * 4 < interior_len * 3 {
        return None;
    }
    clean_means.sort_by(f64::total_cmp);
    let p02 = clean_means[clean_means.len() * 2 / 100];
    let p05 = clean_means[clean_means.len() * 5 / 100];
    let p95 = clean_means[(clean_means.len().saturating_sub(1)) * 95 / 100];
    if p95 - p05 > 3.0 || p95 - p02 > 5.0 {
        return None;
    }
    // Trim sparse non-clean edge prefixes/suffixes (such as `quiet_limit` text
    // tails at either end of `whitespace`) without letting an isolated interior
    // dust speck split the gutter in half.
    let first_clean = all_counts.iter().position(|&count| count <= clean_limit);
    let last_clean = all_counts.iter().rposition(|&count| count <= clean_limit);
    let width_f = gray.width().max(1) as f64;
    let midpoint = first_clean
        .zip(last_clean)
        .filter(|&(start, end)| start <= end)
        .map(|(start, end)| whitespace.start as f64 + (start + end + 1) as f64 * 0.5)
        .filter(|&mid| (0.28..=0.72).contains(&(mid / width_f)))
        .unwrap_or(whitespace.x);
    Some(midpoint)
}
