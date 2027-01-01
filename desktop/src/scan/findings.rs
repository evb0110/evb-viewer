//! Scan cleanup page findings and size warnings.
use super::{
    job::{Layout, MatchedSizeEntry, MatchedSizeReview, PageRecord},
    settings::{Half, LayoutMode, Options, PageLayout, PageOverride},
};

use std::collections::{BTreeMap, BTreeSet};

/// `SCAN_CLEANUP_LOW_LAYOUT_CONFIDENCE`.
pub const LOW_LAYOUT_CONFIDENCE: f64 = 0.6;
/// `SCAN_CLEANUP_MANUAL_SPLIT_MIN` / `MAX`.
pub const MANUAL_SPLIT_MIN: f64 = 0.02;
pub const MANUAL_SPLIT_MAX: f64 = 0.98;

/// Open question about one source page (`TScanCleanupPageFinding`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finding {
    ParkedCrop(Half),
    CohortConflict,
    LayoutFallback,
    LowConfidenceLayout,
    LayoutSize,
    MatchedSize,
    SidewaysText,
}

fn finding_classification(
    record: Option<&PageRecord>,
    size_review: Option<&MatchedSizeEntry>,
) -> Option<Layout> {
    if let Some(record) = record {
        return Some(record.layout);
    }
    size_review.map(|entry| match entry.half {
        Half::Full => Layout::Single,
        Half::Left | Half::Right => Layout::Spread,
    })
}

fn is_automatic_spread(
    record: Option<&PageRecord>,
    size_review: Option<&MatchedSizeEntry>,
) -> bool {
    finding_classification(record, size_review) == Some(Layout::Spread)
}

/// Stable key identifying one measured matched-size outlier decision (`sizeOutlierKey`).
/// "Keep this size" stores these keys so a changed crop, role, or target size asks again while
/// revisiting the same measured size retains the acknowledgment.
pub fn size_outlier_key(entry: &MatchedSizeEntry, review: &MatchedSizeReview) -> String {
    let target_w = review.target_width_points.unwrap_or(0.0);
    let target_h = review.target_height_points.unwrap_or(0.0);
    format!(
        "{}:{}:{:?}:{:?}:{:.1}:{:.1}:{:.1}:{:.1}",
        entry.page,
        entry.half.id(),
        entry.role,
        entry.axes,
        entry.width_points,
        entry.height_points,
        target_w,
        target_h,
    )
}

/// One current, page-indexed projection of open matched-size warnings for the document's active
/// options, computed once per change and shared by the rail badge, count, banner, and Page tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SizeWarnings {
    pub review: Option<MatchedSizeReview>,
    pub by_page: BTreeMap<u32, MatchedSizeEntry>,
}

impl SizeWarnings {
    pub fn build(
        review: Option<&MatchedSizeReview>,
        options: &Options,
        acknowledged: &BTreeSet<String>,
    ) -> Self {
        let Some(review) = review.filter(|r| r.settled && options.match_page_size) else {
            return Self::default();
        };
        let mut by_page: BTreeMap<u32, MatchedSizeEntry> = BTreeMap::new();
        for entry in &review.entries {
            if options.page(entry.page).excluded
                || acknowledged.contains(&size_outlier_key(entry, review))
            {
                continue;
            }
            match by_page.get(&entry.page) {
                Some(existing) if existing.role.rank() <= entry.role.rank() => {}
                _ => {
                    by_page.insert(entry.page, entry.clone());
                }
            }
        }
        Self {
            review: Some(review.clone()),
            by_page,
        }
    }

    pub fn entry_for(&self, page: u32) -> Option<&MatchedSizeEntry> {
        self.by_page.get(&page)
    }
}

/// Layout, size and orientation findings (`scanCleanupPageFindings`).
/// `size_review` must come from the current [`SizeWarnings`] projection (which already filters
/// stale signatures, excluded pages, and acknowledged measurements).
fn page_findings(
    record: Option<&PageRecord>,
    page_override: &PageOverride,
    size_review: Option<&MatchedSizeEntry>,
) -> Vec<Finding> {
    let layout_chosen = page_override.layout_override != PageLayout::Auto;
    let rotated = page_override.rotation_degrees != 0;
    let mut findings = Vec::new();
    let effective_size = (!page_override.excluded).then_some(size_review).flatten();

    let layout_finding = if !layout_chosen {
        if record.is_some_and(|r| r.cohort_conflict.is_some()) {
            Some(Finding::CohortConflict)
        } else if record.is_some_and(|r| r.decision_basis.as_deref() == Some("abstention-fallback"))
        {
            Some(Finding::LayoutFallback)
        } else if record.is_some_and(|r| r.confidence < LOW_LAYOUT_CONFIDENCE) {
            Some(Finding::LowConfidenceLayout)
        } else {
            None
        }
    } else {
        None
    };

    if let Some(layout_finding) = layout_finding {
        findings.push(layout_finding);
    } else if effective_size.is_some() {
        findings.push(
            if !layout_chosen && !is_automatic_spread(record, effective_size) {
                Finding::LayoutSize
            } else {
                Finding::MatchedSize
            },
        );
    }

    if !rotated && record.is_some_and(|r| r.text_axis_sideways) {
        findings.push(Finding::SidewaysText);
    }

    findings
}

/// The halves a run makes of a sheet that is not left out, one page each, or `None` while its
/// layout is not known. The engine and the web share the cases in `scan-output-halves.json`.
pub(crate) fn output_halves(
    mode: LayoutMode,
    page: &PageOverride,
    record: Option<&PageRecord>,
) -> Option<&'static [Half]> {
    const WHOLE: &[Half] = &[Half::Full];
    const BOTH: &[Half] = &[Half::Left, Half::Right];
    Some(match (page.layout_override, mode) {
        (PageLayout::Single, _) | (PageLayout::Auto, LayoutMode::ForceSingle) => WHOLE,
        (PageLayout::Spread, _) | (PageLayout::Auto, LayoutMode::ForceTwoPage) => BOTH,
        (PageLayout::KeepLeft, _) => &[Half::Left],
        (PageLayout::KeepRight, _) => &[Half::Right],
        (PageLayout::Auto, LayoutMode::Auto) if page.manual_split.is_some() => BOTH,
        (PageLayout::Auto, LayoutMode::Auto) => match record?.layout {
            Layout::Single => WHOLE,
            Layout::Spread => BOTH,
            Layout::Offcut if record?.cut.is_some_and(|x| x < 0.5) => &[Half::Right],
            Layout::Offcut => &[Half::Left],
        },
    })
}

pub(crate) fn uses_halves(
    mode: LayoutMode,
    page: &PageOverride,
    record: Option<&PageRecord>,
    shown_split: bool,
) -> bool {
    output_halves(mode, page, record).map_or(shown_split, |halves| halves != [Half::Full])
}

/// A single cover can inherit the book's half crop without needing attention.
pub fn for_page(
    options: &Options,
    number: u32,
    record: Option<&PageRecord>,
    size: Option<&MatchedSizeEntry>,
) -> Vec<Finding> {
    let page = options.page_ref(number);
    let mut findings = page_findings(record, page, size);
    if options.crop
        && !page.excluded
        && let Some(record) = record
        && let Some(crop) = page.turned_crop()
    {
        if uses_halves(options.layout_mode, page, Some(record), false) {
            if page.waiting_for_fold() {
                // A half turn exchanges left and right.
                let half = if crop[1].is_some() {
                    Half::Left
                } else {
                    Half::Right
                };
                findings.insert(0, Finding::ParkedCrop(half));
            }
        } else if Some(crop) != options.page_override_defaults.turned_crop()
            && page.manual_content_boxes.full.is_none()
        {
            findings.insert(0, Finding::ParkedCrop(Half::Full));
        }
    }
    findings
}

/// All 1-based page numbers that currently have at least one open finding.
#[cfg(test)]
pub fn flagged_pages(
    total_pages: u32,
    records: Option<&super::job::Records>,
    options: &Options,
    size_warnings: &SizeWarnings,
) -> Vec<u32> {
    if records.is_none() && size_warnings.by_page.is_empty() {
        return Vec::new();
    }
    (1..=total_pages)
        .filter(|&page| {
            let record = records.and_then(|r| r.page(page));
            let size_review = size_warnings.entry_for(page);
            !for_page(options, page, record, size_review).is_empty()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{
        job::{SizeReviewAxes, SizeReviewRole},
        settings::PerHalf,
    };

    fn sample_record(page: u32) -> PageRecord {
        PageRecord {
            page,
            layout: Layout::Single,
            confidence: 0.92,
            recommended: None,
            reason: None,
            rotation: 0,
            content: PerHalf::default(),
            cut: None,
            conflict: false,
            cohort_conflict: None,
            decision_basis: None,
            text_axis_sideways: false,
            suggested_keep_half: None,
            alternate_view: None,
        }
    }

    #[test]
    fn sideways_text_and_matched_size_findings_clear_independently() {
        let mut record = sample_record(2);
        record.text_axis_sideways = true;
        let size = MatchedSizeEntry {
            page: 2,
            half: Half::Full,
            axes: SizeReviewAxes::Width,
            role: SizeReviewRole::SetsSize,
            width_points: 700.0,
            height_points: 800.0,
        };
        let mut page = PageOverride::default();
        assert_eq!(
            page_findings(Some(&record), &page, Some(&size)),
            vec![Finding::LayoutSize, Finding::SidewaysText]
        );

        // Rotating clears sideways text; choosing single turns LayoutSize into MatchedSize.
        page.rotate_to(90);
        page.choose_layout(PageLayout::Single);
        assert_eq!(
            page_findings(Some(&record), &page, Some(&size)),
            vec![Finding::MatchedSize]
        );
        // Once acknowledged, `SizeWarnings` omits the entry so `page_findings` clears.
        let review = MatchedSizeReview {
            settled: true,
            total_count: 1,
            target_width_points: Some(700.0),
            target_height_points: Some(800.0),
            entries: vec![size.clone()],
            ..Default::default()
        };
        let ack = BTreeSet::from([size_outlier_key(&size, &review)]);
        let warnings = SizeWarnings::build(Some(&review), &Options::default(), &ack);
        assert!(warnings.entry_for(2).is_none());
        assert!(page_findings(Some(&record), &page, warnings.entry_for(2)).is_empty());
    }

    #[test]
    fn low_confidence_and_layout_fallback_are_distinct() {
        let mut record = sample_record(4);
        record.confidence = 0.42;
        let page = PageOverride::default();
        assert_eq!(
            page_findings(Some(&record), &page, None),
            vec![Finding::LowConfidenceLayout]
        );

        record.decision_basis = Some("abstention-fallback".to_owned());
        assert_eq!(
            page_findings(Some(&record), &page, None),
            vec![Finding::LayoutFallback]
        );
    }

    #[test]
    fn output_halves_match_the_cases_shared_with_the_engine_and_the_web() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../../native/protocol-fixtures/scan-output-halves.json"
        ))
        .unwrap();
        for case in cases.as_array().unwrap() {
            let page = PageOverride {
                layout_override: serde_json::from_value(case["layoutOverride"].clone()).unwrap(),
                manual_split: case["cut"].as_f64().map(|x_normalized| {
                    crate::scan::settings::Split {
                        x_normalized,
                        rotation_degrees: 0,
                    }
                }),
                ..PageOverride::default()
            };
            let record = case["classification"].as_str().map(|layout| PageRecord {
                layout: Layout::parse(layout).unwrap(),
                ..sample_record(1)
            });
            let mode = serde_json::from_value(case["layoutMode"].clone()).unwrap();
            let expected = case["halves"].as_array().map(|halves| {
                halves
                    .iter()
                    .map(|half| Half::parse(half.as_str().unwrap()).unwrap())
                    .collect::<Vec<_>>()
            });
            assert_eq!(
                output_halves(mode, &page, record.as_ref()),
                expected.as_deref(),
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn manual_split_bounds_match_contract_0_02_to_0_98() {
        assert_eq!(MANUAL_SPLIT_MIN, 0.02);
        assert_eq!(MANUAL_SPLIT_MAX, 0.98);
        assert_eq!(0.95_f64.clamp(MANUAL_SPLIT_MIN, MANUAL_SPLIT_MAX), 0.95);
        assert_eq!(0.04_f64.clamp(MANUAL_SPLIT_MIN, MANUAL_SPLIT_MAX), 0.04);
    }

    #[test]
    fn fresh_size_warning_is_not_hidden_by_manual_crop_and_exclusion_clears_it() {
        let mut record = sample_record(20);
        record.text_axis_sideways = true;
        let fresh_entry = MatchedSizeEntry {
            page: 20,
            half: Half::Full,
            axes: SizeReviewAxes::Width,
            role: SizeReviewRole::FittedToCanvas,
            width_points: 205.4,
            height_points: 108.0,
        };
        let mut page = PageOverride {
            layout_override: PageLayout::Single,
            ..Default::default()
        };
        page.manual_content_boxes.full = Some(crate::scan::settings::Rect {
            rotation_degrees: 0,
            x_normalized: 0.05,
            y_normalized: 0.1,
            width_normalized: 0.85,
            height_normalized: 0.5,
        });
        assert_eq!(
            page_findings(Some(&record), &page, Some(&fresh_entry)),
            vec![Finding::MatchedSize, Finding::SidewaysText]
        );

        let excluded_page = PageOverride {
            excluded: true,
            ..Default::default()
        };
        assert_eq!(
            page_findings(Some(&record), &excluded_page, Some(&fresh_entry)),
            vec![Finding::SidewaysText]
        );
    }
}
