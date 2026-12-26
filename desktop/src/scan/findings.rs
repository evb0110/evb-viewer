//! Scan cleanup page findings, attention hints, and one-click answers (PR-S05), ported from
//! Stable's `describeScanCleanupPage.ts`, `scanCleanupPageReviewEvidence.ts`, and
//! `ScanCleanupPageFindings.vue`.
use super::{
    job::{
        Layout, MatchedSizeEntry, MatchedSizeReview, PageRecord, Records, SizeReviewAxes,
        SizeReviewRole,
    },
    settings::{Half, Options, PageLayout, PageOverride, Split},
};
use crate::{ocr::session::fill, shell::catalog::Strings};
use std::collections::{BTreeMap, BTreeSet};

/// `SCAN_CLEANUP_LOW_LAYOUT_CONFIDENCE`.
pub const LOW_LAYOUT_CONFIDENCE: f64 = 0.6;
/// `SCAN_CLEANUP_MANUAL_SPLIT_MIN` / `MAX`.
pub const MANUAL_SPLIT_MIN: f64 = 0.02;
pub const MANUAL_SPLIT_MAX: f64 = 0.98;

/// Open question about one source page (`TScanCleanupPageFinding`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finding {
    CohortConflict,
    LayoutFallback,
    LowConfidenceLayout,
    LayoutSize,
    MatchedSize,
    SidewaysText,
}

/// Action that directly answers a finding on the current page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindingAnswer {
    Spread,
    Single,
    KeepLeft,
    KeepRight,
    RotateLeft,
    RotateRight,
    CheckCrop(Half),
    KeepThisSize,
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

/// Only spread-like width outliers ask the layout question ("Check layout" ->
/// Spread / Single); height-only outliers and mild crop reductions ask the
/// crop question directly ("Page reduced" / "Check crop" -> Check crop / Keep
/// this size).
fn is_layout_size_candidate(entry: &MatchedSizeEntry) -> bool {
    match entry.axes {
        SizeReviewAxes::Height => false,
        SizeReviewAxes::Width => match entry.role {
            SizeReviewRole::FittedToCanvas => {
                entry.scale_percent.is_none_or(|percent| percent <= 75.0)
            }
            SizeReviewRole::SetsSize | SizeReviewRole::OversizedPeer => true,
        },
        SizeReviewAxes::Both => match entry.role {
            SizeReviewRole::FittedToCanvas => {
                entry.scale_percent.is_none_or(|percent| percent <= 75.0)
                    && entry.width_points >= entry.height_points * 0.9
            }
            SizeReviewRole::SetsSize | SizeReviewRole::OversizedPeer => true,
        },
    }
}

fn entry_overflow_severity(entry: &MatchedSizeEntry, review: &MatchedSizeReview) -> f64 {
    match (review.target_width_points, review.target_height_points) {
        (Some(tw), Some(th)) if tw > 0.0 && th > 0.0 => {
            (entry.width_points / tw).max(entry.height_points / th)
        }
        _ => entry.width_points * entry.height_points,
    }
}

/// Stable key identifying one measured matched-size outlier decision (`sizeOutlierKey`).
/// "Keep this size" stores these keys so a changed crop, role, or target size asks again while
/// revisiting the same measured size retains the acknowledgment.
pub fn size_outlier_key(
    entry: &MatchedSizeEntry,
    review: &MatchedSizeReview,
    options: &Options,
) -> String {
    let page = options.page(entry.page);
    let crop = page.manual_content_boxes.get(entry.half);
    let margins = page.margins_mm.unwrap_or(options.margins_mm);
    let target_w = review.target_width_points.unwrap_or(0.0);
    let target_h = review.target_height_points.unwrap_or(0.0);
    format!(
        "{}:{}:{:?}:{:?}:{:.1}:{:.1}:{:.1}:{:.1}:{:.1}:{crop:?}:{margins:?}",
        entry.page,
        entry.half.id(),
        entry.role,
        entry.axes,
        entry.width_points,
        entry.height_points,
        target_w,
        target_h,
        entry.scale_percent.unwrap_or_default(),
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
                || acknowledged.contains(&size_outlier_key(entry, review, options))
            {
                continue;
            }
            let Some(existing) = by_page.get_mut(&entry.page) else {
                by_page.insert(entry.page, entry.clone());
                continue;
            };
            // Preserve the other final scale while selecting the half to inspect.
            if existing.role.rank() < entry.role.rank()
                || (existing.role.rank() == entry.role.rank()
                    && entry_overflow_severity(existing, review)
                        >= entry_overflow_severity(entry, review))
            {
                existing.other_half_scale = entry.scale_percent;
            } else {
                let other_half_scale = existing.scale_percent;
                *existing = MatchedSizeEntry {
                    other_half_scale,
                    ..entry.clone()
                };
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

    /// Resolves the preview banner's size-review jump target from this projection.
    pub fn jump(&self) -> Option<SizeReviewJump> {
        if self.by_page.is_empty() {
            return None;
        }
        let drivers: Vec<u32> = self
            .by_page
            .iter()
            .filter_map(|(&page, entry)| (entry.role == SizeReviewRole::SetsSize).then_some(page))
            .collect();
        let page = drivers
            .first()
            .copied()
            .or_else(|| self.by_page.keys().next().copied())?;
        let entry = self.by_page.get(&page)?.clone();
        Some(SizeReviewJump {
            page,
            entry,
            count: self.by_page.len(),
            unique_driver: drivers.len() == 1,
        })
    }
}

/// The single source of truth for whether a page needs review and why (`scanCleanupPageFindings`).
/// `size_review` must come from the current [`SizeWarnings`] projection (which already filters
/// stale signatures, excluded pages, and acknowledged measurements).
pub fn page_findings(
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
    } else if let Some(entry) = effective_size {
        findings.push(
            if !layout_chosen
                && !is_automatic_spread(record, effective_size)
                && is_layout_size_candidate(entry)
            {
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

pub fn is_page_flagged(
    record: Option<&PageRecord>,
    page_override: &PageOverride,
    size_review: Option<&MatchedSizeEntry>,
) -> bool {
    !page_findings(record, page_override, size_review).is_empty()
}

/// All 1-based page numbers that currently have at least one open finding.
pub fn flagged_pages(
    total_pages: u32,
    records: Option<&Records>,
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
            let page_override = options.page(page);
            is_page_flagged(record, &page_override, size_review)
        })
        .collect()
}

pub fn summary_key(finding: Finding, size_review: Option<&MatchedSizeEntry>) -> &'static str {
    match finding {
        Finding::CohortConflict
        | Finding::LayoutFallback
        | Finding::LowConfidenceLayout
        | Finding::LayoutSize => "scanCleanup.pages.findingSummary.checkLayout",
        Finding::MatchedSize => match size_review.map(|entry| entry.role) {
            Some(SizeReviewRole::FittedToCanvas) => "scanCleanup.pages.findingSummary.pageReduced",
            _ => "scanCleanup.pages.findingSummary.checkCrop",
        },
        Finding::SidewaysText => "scanCleanup.pages.findingSummary.checkRotation",
    }
}

fn size_sentence_key(entry: &MatchedSizeEntry) -> &'static str {
    match (entry.role, entry.axes) {
        (SizeReviewRole::SetsSize, SizeReviewAxes::Width) => "scanCleanup.pages.size.setsWidth",
        (SizeReviewRole::SetsSize, SizeReviewAxes::Height) => "scanCleanup.pages.size.setsHeight",
        (SizeReviewRole::SetsSize, SizeReviewAxes::Both) => "scanCleanup.pages.size.setsBoth",
        (SizeReviewRole::OversizedPeer, SizeReviewAxes::Width) => {
            "scanCleanup.pages.size.widerThanPeers"
        }
        (SizeReviewRole::OversizedPeer, SizeReviewAxes::Height) => {
            "scanCleanup.pages.size.tallerThanPeers"
        }
        (SizeReviewRole::OversizedPeer, SizeReviewAxes::Both) => {
            "scanCleanup.pages.size.largerThanPeers"
        }
        (SizeReviewRole::FittedToCanvas, SizeReviewAxes::Width) => {
            "scanCleanup.pages.size.fittedWidth"
        }
        (SizeReviewRole::FittedToCanvas, SizeReviewAxes::Height) => {
            "scanCleanup.pages.size.fittedHeight"
        }
        (SizeReviewRole::FittedToCanvas, SizeReviewAxes::Both) => {
            "scanCleanup.pages.size.fittedBoth"
        }
    }
}

pub fn fitted_page_text(page: u32, half: Half, scale: f64, strings: &Strings) -> String {
    let label = match half {
        Half::Full => page.to_string(),
        Half::Left => format!("{page} ({})", strings.text("scanCleanup.pageSize.halfLeft")),
        Half::Right => format!(
            "{page} ({})",
            strings.text("scanCleanup.pageSize.halfRight")
        ),
    };
    fill(
        strings.text("scanCleanup.preview.sizeReview.fittedBothPercent"),
        &[
            ("page", label),
            ("percent", strings.format_decimal(scale, 1)),
        ],
    )
}

fn spread_fit_text(entry: &MatchedSizeEntry, scale: f64, strings: &Strings) -> String {
    let line = |half, value| fitted_page_text(entry.page, half, value, strings);
    match (entry.half, entry.other_half_scale) {
        (_, Some(other)) if other == scale => line(Half::Full, scale),
        (Half::Left, Some(right)) => {
            format!("{} {}", line(Half::Left, scale), line(Half::Right, right))
        }
        (Half::Right, Some(left)) => {
            format!("{} {}", line(Half::Left, left), line(Half::Right, scale))
        }
        _ => line(entry.half, scale),
    }
}

fn size_sentence(entry: &MatchedSizeEntry, strings: &Strings) -> String {
    if entry.role == SizeReviewRole::FittedToCanvas
        && let Some(scale) = entry.scale_percent.filter(|v| v.is_finite() && *v > 0.0)
    {
        if entry.paper_fit || entry.half != Half::Full {
            return spread_fit_text(entry, scale, strings);
        }
        let key = match entry.axes {
            SizeReviewAxes::Width => "scanCleanup.pages.size.fittedWidthPercent",
            SizeReviewAxes::Height => "scanCleanup.pages.size.fittedHeightPercent",
            SizeReviewAxes::Both => "scanCleanup.pages.size.fittedBothPercent",
        };
        return fill(
            strings.text(key),
            &[("percent", strings.format_decimal(scale.clamp(0.1, 99.9), 1))],
        );
    }
    strings.text(size_sentence_key(entry)).to_owned()
}

fn classification_label(layout: Option<Layout>, strings: &Strings) -> String {
    match layout {
        Some(Layout::Spread) => strings
            .text("scanCleanup.pages.classification.spread")
            .to_owned(),
        Some(Layout::Offcut) => strings
            .text("scanCleanup.pages.classification.offcut")
            .to_owned(),
        Some(Layout::Single) => strings
            .text("scanCleanup.pages.classification.single")
            .to_owned(),
        None => "—".to_owned(),
    }
}

fn detected_layout_sentence(layout: Option<Layout>, strings: &Strings) -> String {
    strings
        .text(match layout {
            Some(Layout::Spread) => "scanCleanup.pages.detectedSpread",
            Some(Layout::Offcut) => "scanCleanup.pages.detectedOffcut",
            _ => "scanCleanup.pages.detectedSingle",
        })
        .to_owned()
}

pub fn hint_text(
    finding: Finding,
    record: Option<&PageRecord>,
    size_review: Option<&MatchedSizeEntry>,
    strings: &Strings,
) -> String {
    match finding {
        Finding::SidewaysText => strings.text("scanCleanup.pages.textAxisHint").to_owned(),
        Finding::MatchedSize => size_review
            .map(|entry| size_sentence(entry, strings))
            .unwrap_or_default(),
        Finding::CohortConflict
        | Finding::LayoutFallback
        | Finding::LowConfidenceLayout
        | Finding::LayoutSize => {
            let lead = match finding {
                Finding::CohortConflict => {
                    if record
                        .and_then(|r| r.cohort_conflict)
                        .is_some_and(|c| c.expected_single)
                    {
                        strings
                            .text("scanCleanup.pages.cohortConflictSingleHint")
                            .to_owned()
                    } else {
                        strings
                            .text("scanCleanup.pages.cohortConflictSpreadHint")
                            .to_owned()
                    }
                }
                Finding::LayoutFallback => strings
                    .text("scanCleanup.pages.layoutFallbackHint")
                    .to_owned(),
                Finding::LayoutSize => {
                    detected_layout_sentence(finding_classification(record, size_review), strings)
                }
                Finding::LowConfidenceLayout => {
                    if size_review.is_some() {
                        detected_layout_sentence(
                            finding_classification(record, size_review),
                            strings,
                        )
                    } else {
                        let confidence = record.map_or_else(
                            || {
                                strings
                                    .text("scanCleanup.pages.diagnostics.unavailable")
                                    .to_owned()
                            },
                            |r| strings.format_percent((r.confidence * 100.0).round() as i64),
                        );
                        let classification = format!(
                            "{} · {confidence}",
                            classification_label(record.map(|r| r.layout), strings)
                        );
                        fill(
                            strings.text("scanCleanup.pages.lowConfidenceHint"),
                            &[("classification", classification)],
                        )
                    }
                }
                Finding::MatchedSize | Finding::SidewaysText => unreachable!(),
            };
            match size_review {
                Some(entry) => format!("{lead} {}", size_sentence(entry, strings)),
                None => lead,
            }
        }
    }
}

/// Answer buttons offered for `finding` (`scanCleanupLayoutFindingAnswers` + `findingActions`).
pub fn answers(
    finding: Finding,
    record: Option<&PageRecord>,
    size_review: Option<&MatchedSizeEntry>,
) -> Vec<FindingAnswer> {
    match finding {
        Finding::CohortConflict
        | Finding::LayoutFallback
        | Finding::LowConfidenceLayout
        | Finding::LayoutSize => {
            if is_automatic_spread(record, size_review) {
                vec![FindingAnswer::Spread, FindingAnswer::Single]
            } else {
                let mut list = vec![FindingAnswer::Spread];
                if let Some(keep) = record.and_then(|r| r.suggested_keep_half) {
                    match keep.side {
                        Half::Left => list.push(FindingAnswer::KeepLeft),
                        Half::Right => list.push(FindingAnswer::KeepRight),
                        Half::Full => {}
                    }
                }
                list.push(FindingAnswer::Single);
                list
            }
        }
        Finding::MatchedSize => vec![
            FindingAnswer::CheckCrop(size_review.map_or(Half::Full, |entry| entry.half)),
            FindingAnswer::KeepThisSize,
        ],
        Finding::SidewaysText => vec![FindingAnswer::RotateLeft, FindingAnswer::RotateRight],
    }
}

pub fn answer_label_key(
    answer: FindingAnswer,
    record: Option<&PageRecord>,
    size_review: Option<&MatchedSizeEntry>,
) -> &'static str {
    let classification = finding_classification(record, size_review);
    let automatic_spread = classification == Some(Layout::Spread);
    let automatic_single = matches!(classification, Some(Layout::Single | Layout::Offcut));
    match answer {
        FindingAnswer::Spread => {
            if automatic_spread {
                "scanCleanup.pages.keepAsSpread"
            } else {
                "scanCleanup.pages.override.spread"
            }
        }
        FindingAnswer::Single => {
            if automatic_single {
                "scanCleanup.pages.keepAsSingle"
            } else {
                "scanCleanup.pages.override.single"
            }
        }
        FindingAnswer::KeepLeft => "scanCleanup.pages.override.keepLeft",
        FindingAnswer::KeepRight => "scanCleanup.pages.override.keepRight",
        FindingAnswer::RotateLeft => "scanCleanup.pages.rotateLeft",
        FindingAnswer::RotateRight => "scanCleanup.pages.rotateRight",
        FindingAnswer::CheckCrop(_) => "scanCleanup.pages.checkCrop",
        FindingAnswer::KeepThisSize => "scanCleanup.pages.keepThisSize",
    }
}

/// Applies a layout or rotation finding answer to `page_override`.
pub fn apply_override_answer(
    answer: FindingAnswer,
    record: Option<&PageRecord>,
    page_override: &mut PageOverride,
) -> bool {
    match answer {
        FindingAnswer::Spread => {
            page_override.layout_override = PageLayout::Spread;
            true
        }
        FindingAnswer::Single => {
            page_override.layout_override = PageLayout::Single;
            true
        }
        FindingAnswer::KeepLeft | FindingAnswer::KeepRight => {
            page_override.layout_override = if answer == FindingAnswer::KeepLeft {
                PageLayout::KeepLeft
            } else {
                PageLayout::KeepRight
            };
            if let Some(suggestion) = record.and_then(|r| r.suggested_keep_half) {
                page_override.manual_split = Some(Split {
                    x_normalized: suggestion
                        .cutter_ratio
                        .clamp(MANUAL_SPLIT_MIN, MANUAL_SPLIT_MAX),
                    rotation_degrees: page_override.rotation_degrees,
                });
            }
            true
        }
        FindingAnswer::RotateLeft => {
            page_override.rotate_to(270);
            true
        }
        FindingAnswer::RotateRight => {
            page_override.rotate_to(90);
            true
        }
        FindingAnswer::CheckCrop(_) | FindingAnswer::KeepThisSize => false,
    }
}

/// The source page the matched size most depends on, and how many pages affect it
/// (`IScanCleanupSizeReviewJump` in `describeScanCleanupPage.ts`).
#[derive(Clone, Debug, PartialEq)]
pub struct SizeReviewJump {
    pub page: u32,
    pub entry: MatchedSizeEntry,
    pub count: usize,
    /// `page` is the one output that sets the matched size.
    pub unique_driver: bool,
}

/// The preview's one-line explanation of the matched size and its review action
/// (`scanCleanupSizeReviewJumpText` in `describeScanCleanupPage.ts`).
pub fn size_review_jump_text(jump: &SizeReviewJump, strings: &Strings) -> (String, String) {
    let named =
        jump.count == 1 || (jump.unique_driver && jump.entry.role == SizeReviewRole::SetsSize);
    let message = if !named {
        strings.count("scanCleanup.preview.sizeReview.multiple", jump.count)
    } else if jump.entry.half != Half::Full && jump.entry.role == SizeReviewRole::FittedToCanvas {
        size_sentence(&jump.entry, strings)
    } else if jump.entry.role == SizeReviewRole::FittedToCanvas
        && let Some(scale) = jump
            .entry
            .scale_percent
            .filter(|v| v.is_finite() && *v > 0.0)
    {
        let key = match jump.entry.axes {
            SizeReviewAxes::Width => "scanCleanup.preview.sizeReview.fittedWidthPercent",
            SizeReviewAxes::Height => "scanCleanup.preview.sizeReview.fittedHeightPercent",
            SizeReviewAxes::Both => "scanCleanup.preview.sizeReview.fittedBothPercent",
        };
        fill(
            strings.text(key),
            &[
                ("page", jump.page.to_string()),
                ("percent", strings.format_decimal(scale.clamp(0.1, 99.9), 1)),
            ],
        )
    } else {
        let key = match (jump.entry.role, jump.entry.axes) {
            (SizeReviewRole::SetsSize, SizeReviewAxes::Width) => {
                "scanCleanup.preview.sizeReview.setsWidth"
            }
            (SizeReviewRole::SetsSize, SizeReviewAxes::Height) => {
                "scanCleanup.preview.sizeReview.setsHeight"
            }
            (SizeReviewRole::SetsSize, SizeReviewAxes::Both) => {
                "scanCleanup.preview.sizeReview.setsBoth"
            }
            (SizeReviewRole::FittedToCanvas, SizeReviewAxes::Width) => {
                "scanCleanup.preview.sizeReview.fittedWidth"
            }
            (SizeReviewRole::FittedToCanvas, SizeReviewAxes::Height) => {
                "scanCleanup.preview.sizeReview.fittedHeight"
            }
            (SizeReviewRole::FittedToCanvas, SizeReviewAxes::Both) => {
                "scanCleanup.preview.sizeReview.fittedBoth"
            }
            (SizeReviewRole::OversizedPeer, _) => "scanCleanup.preview.sizeReview.affects",
        };
        fill(strings.text(key), &[("page", jump.page.to_string())])
    };
    let action = if jump.count == 1 {
        fill(
            strings.text("scanCleanup.preview.sizeReview.reviewPage"),
            &[("page", jump.page.to_string())],
        )
    } else {
        strings.count("scanCleanup.preview.sizeReview.reviewPages", jump.count)
    };
    (message, action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{
        job::{CohortConflict, SuggestedKeepHalf},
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
        }
    }

    #[test]
    fn cohort_conflict_and_suggested_keep_half_offer_expected_answers_and_clear_on_answer() {
        let mut record = sample_record(3);
        record.cohort_conflict = Some(CohortConflict {
            expected_single: false,
        });
        record.suggested_keep_half = Some(SuggestedKeepHalf {
            side: Half::Left,
            cutter_ratio: 0.48,
        });
        let mut page = PageOverride::default();

        let findings = page_findings(Some(&record), &page, None);
        assert_eq!(findings, vec![Finding::CohortConflict]);
        let offered = answers(Finding::CohortConflict, Some(&record), None);
        assert_eq!(
            offered,
            vec![
                FindingAnswer::Spread,
                FindingAnswer::KeepLeft,
                FindingAnswer::Single
            ]
        );
        assert!(apply_override_answer(
            FindingAnswer::KeepLeft,
            Some(&record),
            &mut page
        ));
        assert_eq!(page.layout_override, PageLayout::KeepLeft);
        assert_eq!(
            page.manual_split,
            Some(Split {
                x_normalized: 0.48,
                rotation_degrees: 0
            })
        );
        assert!(page_findings(Some(&record), &page, None).is_empty());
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
            other_half_scale: None,
            paper_fit: false,
            scale_percent: None,
        };
        let mut page = PageOverride::default();
        assert_eq!(
            page_findings(Some(&record), &page, Some(&size)),
            vec![Finding::LayoutSize, Finding::SidewaysText]
        );

        // Rotating clears sideways text; choosing single turns LayoutSize into MatchedSize.
        apply_override_answer(FindingAnswer::RotateRight, Some(&record), &mut page);
        apply_override_answer(FindingAnswer::Single, Some(&record), &mut page);
        assert_eq!(
            page_findings(Some(&record), &page, Some(&size)),
            vec![Finding::MatchedSize]
        );
        assert_eq!(
            answers(Finding::MatchedSize, Some(&record), Some(&size)),
            vec![
                FindingAnswer::CheckCrop(Half::Full),
                FindingAnswer::KeepThisSize
            ]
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
        let mut options = Options::default();
        options.edit_page(2, |p| {
            p.manual_content_boxes.full = Some(crate::scan::settings::Rect {
                rotation_degrees: 0,
                x_normalized: 0.1,
                y_normalized: 0.1,
                width_normalized: 0.6,
                height_normalized: 0.7,
            });
            p.margins_mm = Some(crate::scan::settings::Margins {
                left_mm: 4.,
                right_mm: 8.,
                ..Default::default()
            });
        });
        let ack = BTreeSet::from([size_outlier_key(&size, &review, &options)]);
        let warnings = SizeWarnings::build(Some(&review), &options, &ack);
        assert!(warnings.entry_for(2).is_none());
        assert!(page_findings(Some(&record), &page, warnings.entry_for(2)).is_empty());
        let mut moved = options.clone();
        moved.edit_page(2, |p| {
            p.manual_content_boxes.full.as_mut().unwrap().x_normalized = 0.2
        });
        assert!(
            SizeWarnings::build(Some(&review), &moved, &ack)
                .entry_for(2)
                .is_some()
        );
        options.edit_page(2, |p| {
            let m = p.margins_mm.as_mut().unwrap();
            std::mem::swap(&mut m.left_mm, &mut m.right_mm);
        });
        assert!(
            SizeWarnings::build(Some(&review), &options, &ack)
                .entry_for(2)
                .is_some()
        );
    }

    #[test]
    fn low_confidence_and_layout_fallback_produce_localized_hints() {
        let strings = Strings::new(0);
        let mut record = sample_record(4);
        record.confidence = 0.42;
        let page = PageOverride::default();
        assert_eq!(
            page_findings(Some(&record), &page, None),
            vec![Finding::LowConfidenceLayout]
        );
        let text = hint_text(Finding::LowConfidenceLayout, Some(&record), None, &strings);
        assert!(text.contains("42%"), "expected confidence in hint: {text}");

        record.decision_basis = Some("abstention-fallback".to_owned());
        assert_eq!(
            page_findings(Some(&record), &page, None),
            vec![Finding::LayoutFallback]
        );
        assert_eq!(
            hint_text(Finding::LayoutFallback, Some(&record), None, &strings),
            strings.text("scanCleanup.pages.layoutFallbackHint")
        );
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
            other_half_scale: None,
            paper_fit: false,
            scale_percent: Some(54.4),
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

    #[test]
    fn paper_review_names_the_insert_without_advising_crop_confirmation() {
        let review = MatchedSizeReview::from_value(&serde_json::json!({
            "settled":true,"totalCount":1,"targetWidthPoints":600,"targetHeightPoints":800,
            "entries":[{"pageNumber":4,"half":"whole","role":"fitted-to-canvas","axes":"both",
                "widthPoints":900,"heightPoints":1200,"paperFit":true,"scalePercent":66.7}]
        }))
        .unwrap();
        let strings = Strings::new(0);
        let text = size_sentence(&review.entries[0], &strings);
        assert!(text.contains("Page 4 was scaled to 66.7%"), "{text}");
        assert!(!text.contains("crop"));
    }

    #[test]
    fn crop_and_height_outliers_ask_matched_size_while_uncut_spread_asks_layout_size() {
        let strings = Strings::new(0);
        let record = sample_record(10);
        let auto_page = PageOverride::default();

        // Mild width crop outlier (86.2% scale) asks Check crop / Keep this size with its real %.
        let mild_crop = MatchedSizeEntry {
            page: 10,
            half: Half::Full,
            axes: SizeReviewAxes::Width,
            role: SizeReviewRole::FittedToCanvas,
            width_points: 116.0,
            height_points: 150.0,
            other_half_scale: None,
            paper_fit: false,
            scale_percent: Some(86.2),
        };
        assert_eq!(
            page_findings(Some(&record), &auto_page, Some(&mild_crop)),
            vec![Finding::MatchedSize]
        );
        let mild_hint = hint_text(
            Finding::MatchedSize,
            Some(&record),
            Some(&mild_crop),
            &strings,
        );
        assert!(
            mild_hint.contains("86.2%"),
            "expected 86.2% in hint: {mild_hint}"
        );

        // Height-only outlier even at 60% asks MatchedSize, never LayoutSize.
        let height_outlier = MatchedSizeEntry {
            page: 10,
            half: Half::Full,
            axes: SizeReviewAxes::Height,
            role: SizeReviewRole::FittedToCanvas,
            width_points: 100.0,
            height_points: 250.0,
            other_half_scale: None,
            paper_fit: false,
            scale_percent: Some(60.0),
        };
        assert_eq!(
            page_findings(Some(&record), &auto_page, Some(&height_outlier)),
            vec![Finding::MatchedSize]
        );

        // Uncut spread (~50% width scale) asks LayoutSize (Spread / Single) and names 50%.
        let uncut_spread = MatchedSizeEntry {
            page: 10,
            half: Half::Full,
            axes: SizeReviewAxes::Width,
            role: SizeReviewRole::FittedToCanvas,
            width_points: 200.0,
            height_points: 150.0,
            other_half_scale: None,
            paper_fit: false,
            scale_percent: Some(50.0),
        };
        assert_eq!(
            page_findings(Some(&record), &auto_page, Some(&uncut_spread)),
            vec![Finding::LayoutSize]
        );
        let spread_hint = hint_text(
            Finding::LayoutSize,
            Some(&record),
            Some(&uncut_spread),
            &strings,
        );
        assert!(
            spread_hint.contains("50%"),
            "expected 50% in spread hint: {spread_hint}"
        );

        // Near-100% reduction keeps one decimal and never rounds up to 100%.
        let jump = SizeReviewJump {
            page: 10,
            entry: MatchedSizeEntry {
                scale_percent: Some(99.4),
                ..mild_crop
            },
            count: 1,
            unique_driver: false,
        };
        let (jump_msg, _) = size_review_jump_text(&jump, &strings);
        assert!(
            jump_msg.contains("99.4%"),
            "expected 99.4% in jump text: {jump_msg}"
        );
    }

    #[test]
    fn size_warnings_picks_offending_spread_half_for_check_crop() {
        let review = MatchedSizeReview {
            settled: true,
            total_count: 1,
            target_width_points: Some(100.0),
            target_height_points: Some(150.0),
            entries: vec![
                MatchedSizeEntry {
                    page: 4,
                    half: Half::Left,
                    axes: SizeReviewAxes::Width,
                    role: SizeReviewRole::FittedToCanvas,
                    width_points: 100.0,
                    height_points: 150.0,
                    other_half_scale: None,
                    paper_fit: false,
                    scale_percent: Some(71.4),
                },
                MatchedSizeEntry {
                    page: 4,
                    half: Half::Right,
                    axes: SizeReviewAxes::Width,
                    role: SizeReviewRole::FittedToCanvas,
                    width_points: 140.0,
                    height_points: 100.0,
                    other_half_scale: None,
                    paper_fit: false,
                    scale_percent: Some(71.4),
                },
            ],
            ..Default::default()
        };
        let warnings = SizeWarnings::build(Some(&review), &Options::default(), &BTreeSet::new());
        assert_eq!(warnings.entry_for(4).map(|e| e.half), Some(Half::Right));
        let mut mixed = review;
        mixed.entries[0].scale_percent = Some(85.7);
        mixed.entries[1].scale_percent = Some(64.3);
        mixed.entries[1].paper_fit = true;
        let warnings = SizeWarnings::build(Some(&mixed), &Options::default(), &BTreeSet::new());
        let strings = Strings::new(0);
        let text = size_sentence(warnings.entry_for(4).unwrap(), &strings);
        assert!(text.contains("Page 4 (left) was scaled to 85.7%"), "{text}");
        assert!(
            text.contains("Page 4 (right) was scaled to 64.3%"),
            "{text}"
        );
        assert_eq!(
            size_review_jump_text(&warnings.jump().unwrap(), &strings).0,
            text
        );
    }
}
