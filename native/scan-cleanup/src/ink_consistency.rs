use scan_primitives::{
    morphology::{dilate, erode},
    BinaryImage, ComponentMap, GrayImage,
};
use serde::{Deserialize, Serialize};

const DENSE_TEXT_INK_FRACTION_MIN: f64 = 0.15;
const DENSE_TEXT_INK_FRACTION_MAX: f64 = 0.185;
pub const MINIMUM_PRIOR_PAGES: usize = 12;
const MAXIMUM_ADDED_INK_FRACTION: f64 = 0.25;
const MINIMUM_RAW_EDGE_DEPTH: u8 = 12;
// Per-component survival deltas slightly over-predict the page result because
// the final 3x3 erosion sees neighboring components at once. Corpus sampling
// measured a 1.0–1.7 point difference, so stop the projection above the
// document target while retaining the exact final measurement in metadata.
const PROJECTED_SURVIVAL_SAFETY_MARGIN: f64 = 0.018;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StrokeMassMetrics {
    pub ink_fraction: f64,
    pub erosion_survival: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentInkPrior {
    pub sample_count: usize,
    pub survival_p10: f64,
    pub survival_median: f64,
    pub survival_p90: f64,
    pub reference_width: usize,
    pub reference_height: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocumentInkSample {
    pub metrics: StrokeMassMetrics,
    pub width: usize,
    pub height: usize,
}

/// Batch-owned runtime evidence for applying one document prior to a specific
/// producer-authored mask. The source sample keeps dense-text eligibility in
/// the uncropped mask coordinate system; crop geometry must not change whether
/// a page belongs to the document's body-text population.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageInkConsistencyContext {
    pub prior: DocumentInkPrior,
    pub source_sample: DocumentInkSample,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InkConsistencyDiagnostics {
    pub prior_sample_count: usize,
    pub prior_survival_median: f64,
    pub survival_before: f64,
    pub survival_after: f64,
    pub added_ink_pixels: usize,
    pub applied: bool,
}

impl DocumentInkSample {
    /// The admission a page ink sample passes across a trust boundary.
    pub fn validate(&self) -> Result<(), String> {
        let unit = |value: f64| value.is_finite() && (0.0..=1.0).contains(&value);
        if !unit(self.metrics.ink_fraction)
            || !unit(self.metrics.erosion_survival)
            || self.width == 0
            || self.height == 0
        {
            return Err("Document ink sample is out of range".to_string());
        }
        Ok(())
    }
}

impl PageInkConsistencyContext {
    /// The admission a context passes when it comes back across a trust
    /// boundary: the in-range evidence a document prior and a page sample are
    /// made of.
    pub fn validate(&self) -> Result<(), String> {
        let unit = |value: f64| value.is_finite() && (0.0..=1.0).contains(&value);
        let prior = self.prior;
        if prior.sample_count < MINIMUM_PRIOR_PAGES
            || ![
                prior.survival_p10,
                prior.survival_median,
                prior.survival_p90,
            ]
            .into_iter()
            .all(unit)
            || prior.reference_width == 0
            || prior.reference_height == 0
            || self.source_sample.validate().is_err()
        {
            return Err("Page ink consistency evidence is out of range".to_string());
        }
        Ok(())
    }
}

pub fn stroke_mass_metrics(binary: &BinaryImage) -> Option<StrokeMassMetrics> {
    let pixels = binary.width().checked_mul(binary.height())?;
    let ink = binary.count_black();
    if pixels == 0 || ink == 0 {
        return None;
    }
    let surviving = erode(binary, 1, 1).count_black();
    Some(StrokeMassMetrics {
        ink_fraction: ink as f64 / pixels as f64,
        erosion_survival: surviving as f64 / ink as f64,
    })
}

/// Producer soft masks use both polarities. The selected ink is the minority
/// class; exact ties are ambiguous without the flattened source and therefore
/// cannot contribute to a document prior.
pub fn minority_selection_mask(selection: &GrayImage) -> Option<BinaryImage> {
    let high = selection
        .data()
        .iter()
        .filter(|&&sample| sample >= 128)
        .count();
    let low = selection.data().len().saturating_sub(high);
    if high == low {
        return None;
    }
    let high_is_ink = high < low;
    Some(BinaryImage::from_fn_parallel(
        selection.width(),
        selection.height(),
        |x, y| (selection.get(x, y) >= 128) == high_is_ink,
    ))
}

impl DocumentInkPrior {
    pub fn from_page_metrics(metrics: impl IntoIterator<Item = StrokeMassMetrics>) -> Option<Self> {
        Self::from_page_samples(metrics.into_iter().map(|metrics| DocumentInkSample {
            metrics,
            width: 1,
            height: 1,
        }))
    }

    pub fn from_page_samples(samples: impl IntoIterator<Item = DocumentInkSample>) -> Option<Self> {
        let mut eligible = samples
            .into_iter()
            .filter(|sample| {
                (DENSE_TEXT_INK_FRACTION_MIN..=DENSE_TEXT_INK_FRACTION_MAX)
                    .contains(&sample.metrics.ink_fraction)
                    && sample.metrics.erosion_survival.is_finite()
                    && (0.0..=1.0).contains(&sample.metrics.erosion_survival)
                    && sample.width > 0
                    && sample.height > 0
            })
            .collect::<Vec<_>>();
        if eligible.len() < MINIMUM_PRIOR_PAGES {
            return None;
        }
        let mut survival = eligible
            .iter()
            .map(|sample| sample.metrics.erosion_survival)
            .collect::<Vec<_>>();
        survival.sort_by(f64::total_cmp);
        eligible.sort_by_key(|sample| sample.width);
        let reference_width = eligible[eligible.len() / 2].width;
        eligible.sort_by_key(|sample| sample.height);
        let reference_height = eligible[eligible.len() / 2].height;
        Some(Self {
            sample_count: survival.len(),
            survival_p10: quantile(&survival, 0.10),
            survival_median: quantile(&survival, 0.50),
            survival_p90: quantile(&survival, 0.90),
            reference_width,
            reference_height,
        })
    }

    fn target_survival(self, width: usize, height: usize) -> f64 {
        let scale_x = width as f64 / self.reference_width.max(1) as f64;
        let scale_y = height as f64 / self.reference_height.max(1) as f64;
        let scale = ((scale_x + scale_y) * 0.5).clamp(0.5, 4.0);
        (1.0 - (1.0 - self.survival_median) / scale).clamp(0.0, 1.0)
    }
}

fn quantile(sorted: &[f64], fraction: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    let position = (sorted.len() - 1) as f64 * fraction;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    sorted[lower] + (sorted[upper] - sorted[lower]) * (position - lower as f64)
}

#[derive(Clone, Copy)]
struct GrowthCandidate {
    x: u32,
    y: u32,
    owner: u32,
}

/// Raises unusually thin producer-authored text toward the document median
/// without deleting ink, filling glyph counters, or joining components.
///
/// The source mask remains authoritative: growth is limited to its exterior
/// one-pixel boundary and requires independent dark-tone evidence from the
/// flattened source. Explicit thickness controls are gated by the caller.
/// This is intentionally a trusted-mask mechanism: it does not constrain or
/// lock binarization routes on pages that need a fresh gray-to-binary decision.
/// The illustrated-book fixture's dense body pages use authored masks and therefore bypass
/// those thresholds entirely; document-level route-flapping policy remains a
/// separate limitation for freshly binarized documents.
pub fn stabilize_trusted_stroke_mass(
    binary: &BinaryImage,
    raw: &GrayImage,
    protected: Option<&BinaryImage>,
    context: PageInkConsistencyContext,
    full_render_width: usize,
    full_render_height: usize,
    dpi: f64,
) -> (BinaryImage, InkConsistencyDiagnostics) {
    debug_assert_eq!(
        (binary.width(), binary.height()),
        (raw.width(), raw.height())
    );
    debug_assert!(protected
        .is_none_or(|mask| { (mask.width(), mask.height()) == (binary.width(), binary.height()) }));
    let Some(before) = stroke_mass_metrics(binary) else {
        return (binary.clone(), InkConsistencyDiagnostics::default());
    };
    let target_survival = context
        .prior
        .target_survival(full_render_width, full_render_height);
    let mut diagnostics = InkConsistencyDiagnostics {
        prior_sample_count: context.prior.sample_count,
        prior_survival_median: target_survival,
        survival_before: before.erosion_survival,
        survival_after: before.erosion_survival,
        ..InkConsistencyDiagnostics::default()
    };
    if !(DENSE_TEXT_INK_FRACTION_MIN..=DENSE_TEXT_INK_FRACTION_MAX)
        .contains(&context.source_sample.metrics.ink_fraction)
        || before.erosion_survival >= target_survival
    {
        return (binary.clone(), diagnostics);
    }

    let components = ComponentMap::from_binary(binary);
    let exterior = exterior_white_components(binary);
    let boundary = dilate(binary, 1, 1).subtract(binary);
    let paper = page_paper_reference(raw);
    let darkest_allowed = paper.saturating_sub(MINIMUM_RAW_EDGE_DEPTH);
    let mut candidates = vec![Vec::<GrowthCandidate>::new(); components.components().len() + 1];
    for y in 0..binary.height() {
        for x in 0..binary.width() {
            if !boundary.get(x, y)
                || !exterior.get(x, y)
                || protected.is_some_and(|mask| mask.get(x, y))
            {
                continue;
            }
            let tone = raw.get(x, y);
            if tone > darkest_allowed {
                continue;
            }
            let Some(owner) = unique_neighbor_owner(&components, x, y) else {
                continue;
            };
            candidates[owner as usize].push(GrowthCandidate {
                x: x as u32,
                y: y as u32,
                owner,
            });
        }
    }
    let maximum_additions =
        ((binary.count_black() as f64 * MAXIMUM_ADDED_INK_FRACTION).round() as usize).max(1);
    let (stabilized, added) = apply_component_growth(
        binary,
        &components,
        &candidates,
        before,
        target_survival,
        maximum_additions,
        dpi,
    );
    let after = stroke_mass_metrics(&stabilized).unwrap_or(before);
    diagnostics.survival_after = after.erosion_survival;
    diagnostics.added_ink_pixels = added;
    diagnostics.applied = added > 0;
    (stabilized, diagnostics)
}

fn exterior_white_components(binary: &BinaryImage) -> BinaryImage {
    let mut exterior = BinaryImage::new(binary.width(), binary.height());
    let mut stack = Vec::new();
    let push_paper =
        |x: usize, y: usize, exterior: &mut BinaryImage, stack: &mut Vec<(usize, usize)>| {
            if !binary.get(x, y) && !exterior.get(x, y) {
                exterior.set(x, y, true);
                stack.push((x, y));
            }
        };
    if binary.width() == 0 || binary.height() == 0 {
        return exterior;
    }
    for x in 0..binary.width() {
        push_paper(x, 0, &mut exterior, &mut stack);
        push_paper(x, binary.height() - 1, &mut exterior, &mut stack);
    }
    for y in 0..binary.height() {
        push_paper(0, y, &mut exterior, &mut stack);
        push_paper(binary.width() - 1, y, &mut exterior, &mut stack);
    }
    while let Some((x, y)) = stack.pop() {
        if x > 0 {
            push_paper(x - 1, y, &mut exterior, &mut stack);
        }
        if x + 1 < binary.width() {
            push_paper(x + 1, y, &mut exterior, &mut stack);
        }
        if y > 0 {
            push_paper(x, y - 1, &mut exterior, &mut stack);
        }
        if y + 1 < binary.height() {
            push_paper(x, y + 1, &mut exterior, &mut stack);
        }
    }
    exterior
}

fn unique_neighbor_owner(components: &ComponentMap, x: usize, y: usize) -> Option<u32> {
    let mut owner = 0u32;
    let left = x.saturating_sub(1);
    let right = x
        .saturating_add(1)
        .min(components.width().saturating_sub(1));
    let top = y.saturating_sub(1);
    let bottom = y
        .saturating_add(1)
        .min(components.height().saturating_sub(1));
    for sample_y in top..=bottom {
        for sample_x in left..=right {
            let label = components.label_at(sample_x, sample_y);
            if label == 0 {
                continue;
            }
            if owner != 0 && owner != label {
                return None;
            }
            owner = label;
        }
    }
    (owner != 0).then_some(owner)
}

struct ComponentGrowth<'a> {
    component_index: usize,
    survival: f64,
    candidates: &'a [GrowthCandidate],
}

#[allow(clippy::too_many_arguments)]
fn apply_component_growth(
    binary: &BinaryImage,
    components: &ComponentMap,
    candidates: &[Vec<GrowthCandidate>],
    before: StrokeMassMetrics,
    target_survival: f64,
    maximum_additions: usize,
    dpi: f64,
) -> (BinaryImage, usize) {
    let eroded = erode(binary, 1, 1);
    let mut surviving_by_component = vec![0usize; components.components().len() + 1];
    for y in 0..binary.height() {
        for x in 0..binary.width() {
            if eroded.get(x, y) {
                surviving_by_component[components.label_at(x, y) as usize] += 1;
            }
        }
    }
    let maximum_extent = (dpi.max(1.0) * 8.0 / 25.4).round().max(8.0) as usize;
    let mut growth = components
        .components()
        .iter()
        .enumerate()
        .filter_map(|(index, component)| {
            let width = component.right - component.left + 1;
            let height = component.bottom - component.top + 1;
            if component.area < 4
                || width.max(height) > maximum_extent
                || width.max(height) > width.min(height).max(1) * 10
            {
                return None;
            }
            let additions = candidates.get(component.label as usize)?.as_slice();
            if additions.is_empty() {
                return None;
            }
            let old_surviving = surviving_by_component[component.label as usize];
            let old_survival = old_surviving as f64 / component.area as f64;
            if old_survival >= target_survival {
                return None;
            }
            let new_surviving = component_survival_after_growth(components, component, additions);
            let added_survival = new_surviving.saturating_sub(old_surviving);
            if added_survival * component.area <= additions.len() * old_surviving {
                return None;
            }
            Some(ComponentGrowth {
                component_index: index,
                survival: old_survival,
                candidates: additions,
            })
        })
        .collect::<Vec<_>>();
    growth.sort_by(|left, right| {
        left.survival
            .total_cmp(&right.survival)
            .then(left.component_index.cmp(&right.component_index))
    });

    let mut output = binary.clone();
    let mut added = 0usize;
    let mut projected_ink = binary.count_black();
    let mut projected_surviving = (before.erosion_survival * projected_ink as f64).round() as usize;
    let projected_target = (target_survival + PROJECTED_SURVIVAL_SAFETY_MARGIN).clamp(0.0, 1.0);
    for group in growth {
        if projected_surviving as f64 / projected_ink as f64 >= projected_target {
            break;
        }
        // Each group in `growth` owns a distinct non-zero component label and
        // has not written any of its own candidates into `output` yet, while
        // rolled-back groups clear their writes from `output`. Any pixel
        // currently set in `output` whose original label is 0 therefore came
        // from an earlier accepted component (`!= candidate.owner`), so
        // `output` + `components` tracks conflicts without a full-page
        // `added_owner` array.
        let conflicts = group.candidates.iter().any(|candidate| {
            let x = candidate.x as usize;
            let y = candidate.y as usize;
            let left = x.saturating_sub(1);
            let right = x.saturating_add(1).min(binary.width().saturating_sub(1));
            let top = y.saturating_sub(1);
            let bottom = y.saturating_add(1).min(binary.height().saturating_sub(1));
            (top..=bottom).any(|sample_y| {
                (left..=right).any(|sample_x| {
                    output.get(sample_x, sample_y)
                        && components.label_at(sample_x, sample_y) != candidate.owner
                })
            })
        });
        if conflicts {
            continue;
        }
        let component = &components.components()[group.component_index];
        let old_surviving = surviving_by_component[component.label as usize];
        let mut accepted = Vec::with_capacity(group.candidates.len());
        for candidate in group.candidates {
            if added.saturating_add(accepted.len()) >= maximum_additions {
                break;
            }
            let x = candidate.x as usize;
            let y = candidate.y as usize;
            if !addition_preserves_topology(&output, x, y) {
                continue;
            }
            output.set(x, y, true);
            accepted.push(*candidate);
        }
        if accepted.is_empty() {
            continue;
        }
        let new_surviving = component_survival_after_growth(components, component, &accepted);
        let added_survival = new_surviving.saturating_sub(old_surviving);
        if added_survival * component.area <= accepted.len() * old_surviving {
            for candidate in accepted {
                let x = candidate.x as usize;
                let y = candidate.y as usize;
                output.set(x, y, false);
            }
            continue;
        }
        added += accepted.len();
        projected_ink += accepted.len();
        projected_surviving += added_survival;
    }
    (output, added)
}

const fn paper_mask_has_single_4_component(mask: usize) -> bool {
    let paper = mask & !(1 << 4);
    if paper == 0 {
        return false;
    }
    let mut visited = 1usize << paper.trailing_zeros();
    loop {
        // 3x3 bit layout:
        //   0 1 2
        //   3 4 5
        //   6 7 8
        let east = (visited & 0b011_011_011) << 1;
        let west = (visited & 0b110_110_110) >> 1;
        let south = (visited << 3) & 0b111_111_111;
        let north = visited >> 3;
        let expanded = (visited | east | west | south | north) & paper;
        if expanded == visited {
            break;
        }
        visited = expanded;
    }
    visited == paper
}

const fn build_addition_preserves_topology_lut() -> [bool; 512] {
    let mut lut = [false; 512];
    let mut mask = 0usize;
    while mask < 512 {
        lut[mask] = paper_mask_has_single_4_component(mask);
        mask += 1;
    }
    lut
}

static ADDITION_PRESERVES_TOPOLOGY_LUT: [bool; 512] = build_addition_preserves_topology_lut();

/// Adding an 8-connected foreground point is topology-preserving when the
/// surrounding 4-connected paper remains one local component. Rechecking
/// after every accepted point matters: individually harmless additions can
/// otherwise cooperate to close the aperture of a Cyrillic glyph.
fn addition_preserves_topology(binary: &BinaryImage, x: usize, y: usize) -> bool {
    debug_assert!(!binary.get(x, y));
    let width = binary.width();
    let height = binary.height();
    let has_west = x > 0;
    let has_east = x + 1 < width;
    let has_north = y > 0;
    let has_south = y + 1 < height;
    // Out-of-image cells and the center cell (bit 4) stay 0 so they are
    // excluded from the local 4-connected paper graph.
    let mut paper_mask = 0usize;
    if has_north {
        let ny = y - 1;
        if has_west && !binary.get(x - 1, ny) {
            paper_mask |= 1 << 0;
        }
        if !binary.get(x, ny) {
            paper_mask |= 1 << 1;
        }
        if has_east && !binary.get(x + 1, ny) {
            paper_mask |= 1 << 2;
        }
    }
    if has_west && !binary.get(x - 1, y) {
        paper_mask |= 1 << 3;
    }
    if has_east && !binary.get(x + 1, y) {
        paper_mask |= 1 << 5;
    }
    if has_south {
        let sy = y + 1;
        if has_west && !binary.get(x - 1, sy) {
            paper_mask |= 1 << 6;
        }
        if !binary.get(x, sy) {
            paper_mask |= 1 << 7;
        }
        if has_east && !binary.get(x + 1, sy) {
            paper_mask |= 1 << 8;
        }
    }
    ADDITION_PRESERVES_TOPOLOGY_LUT[paper_mask]
}

fn component_survival_after_growth(
    components: &ComponentMap,
    component: &scan_primitives::Component,
    additions: &[GrowthCandidate],
) -> usize {
    let left = component.left.saturating_sub(1);
    let top = component.top.saturating_sub(1);
    let right = component
        .right
        .saturating_add(1)
        .min(components.width().saturating_sub(1));
    let bottom = component
        .bottom
        .saturating_add(1)
        .min(components.height().saturating_sub(1));
    let mut local = BinaryImage::new(right - left + 1, bottom - top + 1);
    for y in component.top..=component.bottom {
        for x in component.left..=component.right {
            if components.label_at(x, y) == component.label {
                local.set(x - left, y - top, true);
            }
        }
    }
    for candidate in additions {
        local.set(
            candidate.x as usize - left,
            candidate.y as usize - top,
            true,
        );
    }
    erode(&local, 1, 1).count_black()
}

fn page_paper_reference(image: &GrayImage) -> u8 {
    let mut histogram = [0usize; 256];
    for &sample in image.data() {
        histogram[usize::from(sample)] += 1;
    }
    let target = image.data().len().saturating_sub(1) * 3 / 4;
    let mut cumulative = 0usize;
    histogram
        .iter()
        .position(|frequency| {
            cumulative += frequency;
            cumulative > target
        })
        .unwrap_or(255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph_page(glyph_width: usize) -> (BinaryImage, GrayImage) {
        let mut binary = BinaryImage::new(240, 200);
        for row in 0..10 {
            for column in 0..18 {
                let left = 5 + column * 13;
                let top = 10 + row * 18;
                for y in top..top + 10 {
                    for x in left..left + glyph_width {
                        binary.set(x, y, true);
                    }
                }
            }
        }
        let fringe = dilate(&binary, 1, 1);
        let mut raw = GrayImage::new(binary.width(), binary.height(), 250);
        for y in 0..raw.height() {
            for x in 0..raw.width() {
                if fringe.get(x, y) {
                    raw.set(x, y, if binary.get(x, y) { 32 } else { 180 });
                }
            }
        }
        (binary, raw)
    }

    fn enclosed_paper_components(binary: &BinaryImage) -> usize {
        ComponentMap::from_binary(&binary.invert())
            .components()
            .iter()
            .filter(|component| {
                component.left > 0
                    && component.top > 0
                    && component.right + 1 < binary.width()
                    && component.bottom + 1 < binary.height()
            })
            .count()
    }

    fn page_context(
        prior: DocumentInkPrior,
        source_sample: DocumentInkSample,
    ) -> PageInkConsistencyContext {
        PageInkConsistencyContext {
            prior,
            source_sample,
        }
    }

    #[test]
    fn prior_uses_only_valid_dense_pages_and_interpolates_their_survival() {
        let eligible: Vec<_> = (0..13)
            .map(|i| DocumentInkSample {
                metrics: StrokeMassMetrics {
                    ink_fraction: 0.16,
                    erosion_survival: 0.20 + 0.04 * i as f64,
                },
                width: 100 + 2 * i,
                height: 210 - 2 * i,
            })
            .collect();
        let valid = eligible[0];
        let noise = [
            DocumentInkSample {
                metrics: StrokeMassMetrics {
                    ink_fraction: 0.05,
                    ..valid.metrics
                },
                ..valid
            },
            DocumentInkSample {
                metrics: StrokeMassMetrics {
                    erosion_survival: 1.20,
                    ..valid.metrics
                },
                ..valid
            },
            DocumentInkSample {
                metrics: StrokeMassMetrics {
                    erosion_survival: f64::NAN,
                    ..valid.metrics
                },
                ..valid
            },
            DocumentInkSample { width: 0, ..valid },
            DocumentInkSample { height: 0, ..valid },
        ];
        let prior = |count| {
            DocumentInkPrior::from_page_samples(
                eligible[..count].iter().rev().copied().chain(noise),
            )
        };
        assert!(prior(11).is_none());
        for (count, height, expected_quantiles) in [
            (12, 200, [0.244, 0.420, 0.596]),
            (13, 198, [0.248, 0.440, 0.632]),
        ] {
            let actual = prior(count).unwrap();
            assert_eq!(actual.sample_count, count);
            assert_eq!(
                (actual.reference_width, actual.reference_height),
                (112, height),
            );
            for (actual, expected) in [
                actual.survival_p10,
                actual.survival_median,
                actual.survival_p90,
            ]
            .into_iter()
            .zip(expected_quantiles)
            {
                assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
            }
        }
    }

    #[test]
    fn a_blank_mask_has_no_stroke_mass_sample() {
        assert_eq!(stroke_mass_metrics(&BinaryImage::new(4, 3)), None);
    }

    #[test]
    fn exterior_paper_reaches_each_edge_without_entering_a_diagonal_counter() {
        let corridors = [
            (0, 2),
            (1, 2),
            (2, 2),
            (6, 4),
            (5, 4),
            (4, 4),
            (4, 0),
            (4, 1),
            (4, 2),
            (2, 6),
            (2, 5),
            (2, 4),
        ];
        let mut expected = BinaryImage::new(7, 7);
        for (x, y) in corridors {
            expected.set(x, y, true);
        }
        let mut ink = expected.invert();
        ink.set(3, 3, false);
        assert_eq!(exterior_white_components(&ink), expected);
    }

    fn paint_ink_block(
        binary: &mut BinaryImage,
        left: usize,
        top: usize,
        width: usize,
        height: usize,
    ) {
        for y in top..top + height {
            for x in left..left + width {
                binary.set(x, y, true);
            }
        }
    }

    fn raw_page(binary: &BinaryImage, paper: u8) -> GrayImage {
        let mut raw = GrayImage::new(binary.width(), binary.height(), paper);
        for y in 0..binary.height() {
            for x in 0..binary.width() {
                if binary.get(x, y) {
                    raw.set(x, y, 32);
                }
            }
        }
        raw
    }

    fn dense_page_context(binary: &BinaryImage, target: f64) -> PageInkConsistencyContext {
        let (width, height) = (binary.width(), binary.height());
        page_context(
            DocumentInkPrior {
                sample_count: 17,
                survival_p10: target,
                survival_median: target,
                survival_p90: target,
                reference_width: width,
                reference_height: height,
            },
            DocumentInkSample {
                metrics: StrokeMassMetrics {
                    ink_fraction: 0.16,
                    erosion_survival: 0.0,
                },
                width,
                height,
            },
        )
    }

    #[test]
    fn raw_supported_inner_fringe_stays_paper() {
        let mut ring = BinaryImage::new(16, 16);
        paint_ink_block(&mut ring, 4, 4, 7, 7);
        for y in 6..9 {
            for x in 6..9 {
                ring.set(x, y, false);
            }
        }
        let mut raw = raw_page(&ring, 250);
        for y in 6..9 {
            raw.set(6, y, 180);
        }

        let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
            &ring,
            &raw,
            None,
            dense_page_context(&ring, 0.85),
            16,
            16,
            300.0,
        );
        assert_eq!(stabilized, ring);
        assert_eq!(diagnostics.added_ink_pixels, 0);
        assert!(!diagnostics.applied);
    }

    #[test]
    fn growth_obeys_area_aspect_ratio_and_physical_extent_limits() {
        let square_support = [(7, 5), (7, 6), (7, 7), (5, 7), (6, 7)];
        let short_bar_support = [(5, 4), (6, 4), (7, 4), (5, 6), (6, 6), (7, 6)];
        let thin_stem_support = [(4, 6), (6, 6), (4, 7), (6, 7), (4, 8), (6, 8)];
        let wide_stem_support = [(8, 6), (8, 7), (8, 8)];
        // At 40 DPI an 8 mm maximum extent rounds to 13 pixels.
        for (width, height, support, grows) in [
            (2, 2, square_support.as_slice(), true),
            (3, 1, short_bar_support.as_slice(), false),
            (1, 10, thin_stem_support.as_slice(), true),
            (1, 11, thin_stem_support.as_slice(), false),
            (3, 13, wide_stem_support.as_slice(), true),
            (3, 14, wide_stem_support.as_slice(), false),
        ] {
            let mut ink = BinaryImage::new(40, 28);
            paint_ink_block(&mut ink, 5, 5, width, height);
            // An inert second component supplies enough ink budget in every case.
            paint_ink_block(&mut ink, 24, 15, 5, 4);
            let mut raw = raw_page(&ink, 250);
            let mut expected = ink.clone();
            for &(x, y) in support {
                raw.set(x, y, 180);
                if grows {
                    expected.set(x, y, true);
                }
            }

            let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
                &ink,
                &raw,
                None,
                dense_page_context(&ink, 0.70),
                40,
                28,
                40.0,
            );
            assert_eq!(stabilized, expected, "component {width}x{height}");
            assert_eq!(diagnostics.applied, grows);
        }
    }

    #[test]
    fn growth_uses_the_measured_paper_tone_and_the_scaled_prior() {
        let mut ink = BinaryImage::new(14, 12);
        paint_ink_block(&mut ink, 3, 3, 3, 4);
        paint_ink_block(&mut ink, 9, 6, 4, 4);
        let mut raw = raw_page(&ink, 200);
        let mut expected = ink.clone();
        // Paper is 200, so a 12-level difference qualifies and an 11-level one does not.
        for y in 3..6 {
            raw.set(6, y, 188);
            raw.set(2, y, 189);
            expected.set(6, y, true);
        }
        let mut context = dense_page_context(&ink, 0.50);
        context.prior.reference_width = 7;
        context.prior.reference_height = 6;

        let (stabilized, diagnostics) =
            stabilize_trusted_stroke_mass(&ink, &raw, None, context, 14, 12, 300.0);
        assert_eq!(stabilized, expected);
        assert!((diagnostics.prior_survival_median - 0.75).abs() < 1e-12);
        assert_eq!(diagnostics.prior_sample_count, 17);
        assert_eq!(diagnostics.added_ink_pixels, 3);
    }

    #[test]
    fn growth_stops_at_the_projected_target_with_pixel_budget_remaining() {
        let mut ink = BinaryImage::new(15, 10);
        paint_ink_block(&mut ink, 2, 2, 3, 2);
        paint_ink_block(&mut ink, 8, 2, 3, 2);
        paint_ink_block(&mut ink, 2, 6, 3, 4);
        let mut raw = raw_page(&ink, 250);
        let mut expected = ink.clone();
        for x in [2, 3, 4, 8, 9, 10] {
            raw.set(x, 4, 180);
        }
        paint_ink_block(&mut expected, 2, 4, 3, 1);

        let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
            &ink,
            &raw,
            None,
            dense_page_context(&ink, 0.09),
            15,
            10,
            300.0,
        );
        assert_eq!(stabilized, expected);
        assert_eq!(diagnostics.added_ink_pixels, 3);
        assert!((diagnostics.survival_before - 2.0 / 24.0).abs() < 1e-12);
        assert!((diagnostics.survival_after - 3.0 / 27.0).abs() < 1e-12);
    }

    #[test]
    fn growth_respects_the_page_ink_budget_below_the_target() {
        let mut ink = BinaryImage::new(16, 8);
        paint_ink_block(&mut ink, 2, 2, 3, 2);
        paint_ink_block(&mut ink, 9, 2, 3, 2);
        let mut raw = raw_page(&ink, 250);
        for x in [2, 3, 4, 9, 10, 11] {
            raw.set(x, 4, 180);
        }
        let mut expected = ink.clone();
        paint_ink_block(&mut expected, 2, 4, 3, 1);

        let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
            &ink,
            &raw,
            None,
            dense_page_context(&ink, 0.50),
            16,
            8,
            300.0,
        );
        // A quarter of 12 ink pixels buys one three-pixel row.
        assert_eq!(stabilized, expected);
        assert_eq!(diagnostics.added_ink_pixels, 3);
        assert!((diagnostics.survival_after - 1.0 / 15.0).abs() < 1e-12);
    }

    #[test]
    fn document_prior_normalizes_both_source_mask_polarities() {
        let mut selection = GrayImage::new(30, 20, 0);
        for y in 5..15 {
            for x in 4..12 {
                selection.set(x, y, 255);
            }
        }
        let mut opposite = selection.clone();
        for sample in opposite.data_mut() {
            *sample = 255 - *sample;
        }
        let ink = minority_selection_mask(&selection).unwrap();
        let inverted = minority_selection_mask(&opposite).unwrap();
        assert_eq!(ink, inverted);
        assert_eq!(ink.count_black(), 80);
    }

    #[test]
    fn trusted_growth_adds_raw_supported_ink_without_merging_components() {
        let (thin, raw) = glyph_page(4);
        let component_count = ComponentMap::from_binary(&thin).components().len();
        let before = stroke_mass_metrics(&thin).unwrap();
        let prior = DocumentInkPrior {
            sample_count: 208,
            survival_p10: 0.486,
            survival_median: 0.515,
            survival_p90: 0.539,
            reference_width: thin.width(),
            reference_height: thin.height(),
        };
        let source_sample = DocumentInkSample {
            metrics: before,
            width: thin.width(),
            height: thin.height(),
        };
        let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
            &thin,
            &raw,
            None,
            page_context(prior, source_sample),
            thin.width(),
            thin.height(),
            360.0,
        );
        assert!(diagnostics.applied);
        assert!(stabilized.count_black() > thin.count_black());
        assert_eq!(thin.subtract(&stabilized).count_black(), 0);
        assert_eq!(
            ComponentMap::from_binary(&stabilized).components().len(),
            component_count,
        );
        assert!(
            stroke_mass_metrics(&stabilized).unwrap().erosion_survival > before.erosion_survival
        );
    }

    #[test]
    fn growth_preserves_enclosed_glyph_counters_and_picture_ownership() {
        let mut ring = BinaryImage::new(60, 60);
        for y in 15..45 {
            for x in 15..45 {
                if !(21..39).contains(&x) || !(21..39).contains(&y) {
                    ring.set(x, y, true);
                }
            }
        }
        let mut raw = GrayImage::new(60, 60, 250);
        for y in 0..60 {
            for x in 0..60 {
                if dilate(&ring, 1, 1).get(x, y) {
                    raw.set(x, y, 80);
                }
            }
        }
        let mut protected = BinaryImage::new(60, 60);
        for y in 14..46 {
            protected.set(14, y, true);
        }
        let prior = DocumentInkPrior {
            sample_count: 20,
            survival_p10: 0.7,
            survival_median: 0.8,
            survival_p90: 0.9,
            reference_width: ring.width(),
            reference_height: ring.height(),
        };
        let source_sample = DocumentInkSample {
            metrics: stroke_mass_metrics(&ring).unwrap(),
            width: ring.width(),
            height: ring.height(),
        };
        let (stabilized, _) = stabilize_trusted_stroke_mass(
            &ring,
            &raw,
            Some(&protected),
            page_context(prior, source_sample),
            ring.width(),
            ring.height(),
            360.0,
        );
        assert!(!stabilized.get(30, 30));
        assert!(!stabilized.get(14, 30));
    }

    #[test]
    fn growth_does_not_close_open_glyph_apertures_into_new_counters() {
        let mut page = BinaryImage::new(240, 200);
        for row in 0..7 {
            for column in 0..18 {
                let left = 5 + column * 13;
                let top = 10 + row * 25;
                for y in top..top + 12 {
                    for x in left..left + 9 {
                        let border = x < left + 2 || x >= left + 7 || y < top + 2 || y >= top + 10;
                        let aperture = x >= left + 7 && y == top + 6;
                        if border && !aperture {
                            page.set(x, y, true);
                        }
                    }
                }
            }
        }
        let fringe = dilate(&page, 1, 1);
        let mut raw = GrayImage::new(page.width(), page.height(), 250);
        for y in 0..raw.height() {
            for x in 0..raw.width() {
                if fringe.get(x, y) {
                    raw.set(x, y, 80);
                }
            }
        }
        let prior = DocumentInkPrior {
            sample_count: 20,
            survival_p10: 0.7,
            survival_median: 0.8,
            survival_p90: 0.9,
            reference_width: page.width(),
            reference_height: page.height(),
        };
        let counters_before = enclosed_paper_components(&page);
        let source_sample = DocumentInkSample {
            metrics: stroke_mass_metrics(&page).unwrap(),
            width: page.width(),
            height: page.height(),
        };
        let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
            &page,
            &raw,
            None,
            page_context(prior, source_sample),
            page.width(),
            page.height(),
            360.0,
        );
        assert!(diagnostics.applied);
        assert_eq!(page.subtract(&stabilized).count_black(), 0);
        assert_eq!(enclosed_paper_components(&stabilized), counters_before);
    }

    #[test]
    fn crop_geometry_does_not_change_dense_eligibility_or_lower_the_target() {
        // Five-pixel glyphs occupy 18.75% of this cropped raster, just above
        // the dense-source band. The uncropped producer mask remains the
        // authority for classification, while the full render grid (not this
        // crop) determines the true raster scale.
        let (cropped, raw) = glyph_page(5);
        let prior = DocumentInkPrior {
            sample_count: 208,
            survival_p10: 0.486,
            survival_median: 0.515,
            survival_p90: 0.539,
            reference_width: cropped.width(),
            reference_height: cropped.height(),
        };
        let source_sample = DocumentInkSample {
            metrics: StrokeMassMetrics {
                ink_fraction: 0.16,
                erosion_survival: 0.48,
            },
            width: cropped.width(),
            height: cropped.height(),
        };
        let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
            &cropped,
            &raw,
            None,
            page_context(prior, source_sample),
            cropped.width(),
            cropped.height(),
            360.0,
        );
        assert!(diagnostics.applied);
        assert!((diagnostics.prior_survival_median - prior.survival_median).abs() < 1e-12);
        assert_eq!(cropped.subtract(&stabilized).count_black(), 0);
    }

    #[test]
    fn sparse_source_sample_is_not_promoted_by_a_dense_render_crop() {
        let (cropped, raw) = glyph_page(4);
        let prior = DocumentInkPrior {
            sample_count: 208,
            survival_p10: 0.486,
            survival_median: 0.515,
            survival_p90: 0.539,
            reference_width: cropped.width(),
            reference_height: cropped.height(),
        };
        let source_sample = DocumentInkSample {
            metrics: StrokeMassMetrics {
                ink_fraction: 0.05,
                erosion_survival: 0.40,
            },
            width: cropped.width(),
            height: cropped.height(),
        };
        let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
            &cropped,
            &raw,
            None,
            page_context(prior, source_sample),
            cropped.width(),
            cropped.height(),
            360.0,
        );
        assert!(!diagnostics.applied);
        assert_eq!(stabilized, cropped);
    }

    fn reference_addition_preserves_topology(binary: &BinaryImage, x: usize, y: usize) -> bool {
        debug_assert!(!binary.get(x, y));
        let left = x.saturating_sub(1);
        let right = x.saturating_add(1).min(binary.width().saturating_sub(1));
        let top = y.saturating_sub(1);
        let bottom = y.saturating_add(1).min(binary.height().saturating_sub(1));
        let local_width = right - left + 1;
        let local_height = bottom - top + 1;
        let center_x = x - left;
        let center_y = y - top;
        let mut paper = BinaryImage::new(local_width, local_height);
        for sample_y in 0..local_height {
            for sample_x in 0..local_width {
                let is_paper = !(binary.get(left + sample_x, top + sample_y)
                    || sample_x == center_x && sample_y == center_y);
                paper.set(sample_x, sample_y, is_paper);
            }
        }
        let mut visited = [false; 9];
        let mut components = 0usize;
        for start_y in 0..local_height {
            for start_x in 0..local_width {
                let start = start_y * 3 + start_x;
                if !paper.get(start_x, start_y) || visited[start] {
                    continue;
                }
                components += 1;
                if components > 1 {
                    return false;
                }
                let mut stack = vec![(start_x, start_y)];
                visited[start] = true;
                while let Some((sample_x, sample_y)) = stack.pop() {
                    let neighbors = [
                        sample_x.checked_sub(1).map(|next| (next, sample_y)),
                        (sample_x + 1 < local_width).then_some((sample_x + 1, sample_y)),
                        sample_y.checked_sub(1).map(|next| (sample_x, next)),
                        (sample_y + 1 < local_height).then_some((sample_x, sample_y + 1)),
                    ];
                    for (next_x, next_y) in neighbors.into_iter().flatten() {
                        let next = next_y * 3 + next_x;
                        if paper.get(next_x, next_y) && !visited[next] {
                            visited[next] = true;
                            stack.push((next_x, next_y));
                        }
                    }
                }
            }
        }
        components == 1
    }

    #[test]
    fn addition_preserves_topology_lut_matches_reference_dfs_exhaustively() {
        // 1. All 512 3x3 bit patterns at an interior pixel (center forced white).
        for pattern in 0..512usize {
            let mut image = BinaryImage::new(3, 3);
            for dy in 0..3 {
                for dx in 0..3 {
                    let bit = dy * 3 + dx;
                    if bit != 4 && (pattern & (1 << bit)) != 0 {
                        image.set(dx, dy, true);
                    }
                }
            }
            assert_eq!(
                addition_preserves_topology(&image, 1, 1),
                reference_addition_preserves_topology(&image, 1, 1),
                "interior 3x3 mismatch for pattern {pattern:#011b}"
            );
            // Also verify direct LUT entry ignores bit 4.
            assert_eq!(
                ADDITION_PRESERVES_TOPOLOGY_LUT[pattern],
                ADDITION_PRESERVES_TOPOLOGY_LUT[pattern ^ (1 << 4)],
                "LUT must ignore center bit 4 for pattern {pattern:#011b}"
            );
        }

        // 2. Corners, borders, and degenerate 1xN / Nx1 / 2x2 shapes across all states.
        for (width, height) in [
            (1, 1),
            (1, 2),
            (1, 3),
            (1, 5),
            (2, 1),
            (3, 1),
            (5, 1),
            (2, 2),
            (3, 2),
            (2, 3),
            (3, 3),
        ] {
            let cells = width * height;
            let total_states = 1usize << cells;
            for state in 0..total_states {
                let mut image = BinaryImage::new(width, height);
                for y in 0..height {
                    for x in 0..width {
                        if (state & (1 << (y * width + x))) != 0 {
                            image.set(x, y, true);
                        }
                    }
                }
                for y in 0..height {
                    for x in 0..width {
                        if image.get(x, y) {
                            continue;
                        }
                        assert_eq!(
                            addition_preserves_topology(&image, x, y),
                            reference_addition_preserves_topology(&image, x, y),
                            "mismatch on {width}x{height} at ({x}, {y}) state {state:#b}"
                        );
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reference_apply_component_growth(
        binary: &BinaryImage,
        components: &ComponentMap,
        candidates: &[Vec<GrowthCandidate>],
        before: StrokeMassMetrics,
        target_survival: f64,
        maximum_additions: usize,
        dpi: f64,
    ) -> (BinaryImage, usize) {
        let eroded = erode(binary, 1, 1);
        let mut surviving_by_component = vec![0usize; components.components().len() + 1];
        for y in 0..binary.height() {
            for x in 0..binary.width() {
                if eroded.get(x, y) {
                    surviving_by_component[components.label_at(x, y) as usize] += 1;
                }
            }
        }
        let maximum_extent = (dpi.max(1.0) * 8.0 / 25.4).round().max(8.0) as usize;
        let mut growth = components
            .components()
            .iter()
            .enumerate()
            .filter_map(|(index, component)| {
                let width = component.right - component.left + 1;
                let height = component.bottom - component.top + 1;
                if component.area < 4
                    || width.max(height) > maximum_extent
                    || width.max(height) > width.min(height).max(1) * 10
                {
                    return None;
                }
                let additions = candidates.get(component.label as usize)?.as_slice();
                if additions.is_empty() {
                    return None;
                }
                let old_surviving = surviving_by_component[component.label as usize];
                let old_survival = old_surviving as f64 / component.area as f64;
                if old_survival >= target_survival {
                    return None;
                }
                let new_surviving =
                    component_survival_after_growth(components, component, additions);
                let added_survival = new_surviving.saturating_sub(old_surviving);
                if added_survival * component.area <= additions.len() * old_surviving {
                    return None;
                }
                Some(ComponentGrowth {
                    component_index: index,
                    survival: old_survival,
                    candidates: additions,
                })
            })
            .collect::<Vec<_>>();
        growth.sort_by(|left, right| {
            left.survival
                .total_cmp(&right.survival)
                .then(left.component_index.cmp(&right.component_index))
        });

        let mut output = binary.clone();
        let mut added_owner = vec![0u32; binary.width().saturating_mul(binary.height())];
        let mut added = 0usize;
        let mut projected_ink = binary.count_black();
        let mut projected_surviving =
            (before.erosion_survival * projected_ink as f64).round() as usize;
        let projected_target = (target_survival + PROJECTED_SURVIVAL_SAFETY_MARGIN).clamp(0.0, 1.0);
        for group in growth {
            if projected_surviving as f64 / projected_ink as f64 >= projected_target {
                break;
            }
            let conflicts = group.candidates.iter().any(|candidate| {
                let x = candidate.x as usize;
                let y = candidate.y as usize;
                let left = x.saturating_sub(1);
                let right = x.saturating_add(1).min(binary.width().saturating_sub(1));
                let top = y.saturating_sub(1);
                let bottom = y.saturating_add(1).min(binary.height().saturating_sub(1));
                (top..=bottom).any(|sample_y| {
                    (left..=right).any(|sample_x| {
                        let original_owner = components.label_at(sample_x, sample_y);
                        let grown_owner = added_owner[sample_y * binary.width() + sample_x];
                        original_owner != 0 && original_owner != candidate.owner
                            || grown_owner != 0 && grown_owner != candidate.owner
                    })
                })
            });
            if conflicts {
                continue;
            }
            let component = &components.components()[group.component_index];
            let old_surviving = surviving_by_component[component.label as usize];
            let mut accepted = Vec::with_capacity(group.candidates.len());
            for candidate in group.candidates {
                if added.saturating_add(accepted.len()) >= maximum_additions {
                    break;
                }
                let x = candidate.x as usize;
                let y = candidate.y as usize;
                if !reference_addition_preserves_topology(&output, x, y) {
                    continue;
                }
                output.set(x, y, true);
                added_owner[y * binary.width() + x] = candidate.owner;
                accepted.push(*candidate);
            }
            if accepted.is_empty() {
                continue;
            }
            let new_surviving = component_survival_after_growth(components, component, &accepted);
            let added_survival = new_surviving.saturating_sub(old_surviving);
            if added_survival * component.area <= accepted.len() * old_surviving {
                for candidate in accepted {
                    let x = candidate.x as usize;
                    let y = candidate.y as usize;
                    output.set(x, y, false);
                    added_owner[y * binary.width() + x] = 0;
                }
                continue;
            }
            added += accepted.len();
            projected_ink += accepted.len();
            projected_surviving += added_survival;
        }
        (output, added)
    }

    #[test]
    fn apply_component_growth_matches_dense_owner_reference_with_conflicts_and_rollback() {
        // Build a synthetic page with:
        // 1. Border-touching components (testing clipped 3x3 topology LUT)
        // 2. Adjacent thin stems separated by 3 px (grown pixels conflict with neighbor)
        // 3. Open C-shaped glyphs (testing sequential pixel rechecking + rollback)
        let mut binary = BinaryImage::new(64, 48);
        // Border-touching bar at (0..3, 0..8)
        for y in 0..8 {
            for x in 0..3 {
                binary.set(x, y, true);
            }
        }
        // Adjacent thin bars separated by 2 white columns at y=12..24:
        // growing the first stem adds its right boundary column, which is
        // 8-adjacent to the next stem's left boundary candidate and must
        // trigger the cross-component conflict guard.
        for offset in [4usize, 9, 14, 19] {
            for y in 12..24 {
                for x in offset..offset + 3 {
                    binary.set(x, y, true);
                }
            }
        }
        // Open C-shaped aperture glyph at x=34..43, y=10..22
        for y in 10..22 {
            for x in 34..43 {
                let border = !(36..41).contains(&x) || !(12..20).contains(&y);
                let aperture = x >= 41 && y == 16;
                if border && !aperture {
                    binary.set(x, y, true);
                }
            }
        }
        // Near-bottom-right corner component
        for y in 40..48 {
            for x in 59..64 {
                binary.set(x, y, true);
            }
        }

        let components = ComponentMap::from_binary(&binary);
        let exterior = exterior_white_components(&binary);
        let boundary = dilate(&binary, 1, 1).subtract(&binary);
        let mut candidates = vec![Vec::<GrowthCandidate>::new(); components.components().len() + 1];
        for y in 0..binary.height() {
            for x in 0..binary.width() {
                if !boundary.get(x, y) || !exterior.get(x, y) {
                    continue;
                }
                if let Some(owner) = unique_neighbor_owner(&components, x, y) {
                    candidates[owner as usize].push(GrowthCandidate {
                        x: x as u32,
                        y: y as u32,
                        owner,
                    });
                }
            }
        }
        let before = stroke_mass_metrics(&binary).unwrap();
        // Test across multiple budget caps (forcing partial acceptance & rollback).
        for maximum_additions in [3usize, 12, 40, 200] {
            let actual = apply_component_growth(
                &binary,
                &components,
                &candidates,
                before,
                0.95,
                maximum_additions,
                300.0,
            );
            let expected = reference_apply_component_growth(
                &binary,
                &components,
                &candidates,
                before,
                0.95,
                maximum_additions,
                300.0,
            );
            assert_eq!(
                actual, expected,
                "component growth diverged for maximum_additions={maximum_additions}"
            );
            if maximum_additions == 200 {
                // Verify the cross-component conflict guard actually triggered:
                // stem 1 (x=4..7) grows into x=7, blocking stem 2 (x=9..12)
                // from growing into x=8 (adjacent to x=7).
                assert!(
                    (12..24).any(|y| actual.0.get(7, y)),
                    "expected first stem to grow toward the 2-column gap"
                );
                assert!(
                    (12..24).all(|y| !actual.0.get(8, y) && !actual.0.get(12, y)),
                    "expected second stem to stay unchanged due to cross-component conflict"
                );
            }
        }
    }
}
