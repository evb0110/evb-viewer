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

/// The single source of truth for whether a page needs review and why (`scanCleanupPageFindings`).
pub fn page_findings(
    record: Option<&PageRecord>,
    page_override: &PageOverride,
    size_review: Option<&MatchedSizeEntry>,
    size_acknowledged: bool,
) -> Vec<Finding> {
    let layout_chosen = page_override.layout_override != PageLayout::Auto;
    let rotated = page_override.rotation_degrees != 0;
    let mut findings = Vec::new();
    let manual_crop_edited = size_review
        .is_some_and(|entry| page_override.manual_content_boxes.get(entry.half).is_some());
    let effective_size = if page_override.excluded || size_acknowledged || manual_crop_edited {
        None
    } else {
        size_review
    };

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

pub fn is_page_flagged(
    record: Option<&PageRecord>,
    page_override: &PageOverride,
    size_review: Option<&MatchedSizeEntry>,
    size_acknowledged: bool,
) -> bool {
    !page_findings(record, page_override, size_review, size_acknowledged).is_empty()
}

/// All 1-based page numbers that currently have at least one open finding.
pub fn flagged_pages(
    total_pages: u32,
    records: Option<&Records>,
    options: &Options,
    acknowledged_sizes: &BTreeSet<u32>,
) -> Vec<u32> {
    let Some(records) = records else {
        return Vec::new();
    };
    let size_enabled = options.match_page_size;
    (1..=total_pages)
        .filter(|&page| {
            let record = records.page(page);
            let size_review = size_enabled
                .then(|| records.size_review_for(page, options))
                .flatten();
            let page_override = options.page(page);
            is_page_flagged(
                record,
                &page_override,
                size_review,
                acknowledged_sizes.contains(&page),
            )
        })
        .collect()
}

/// Steps from `current` to the next or previous flagged page, wrapping around.
pub fn step_flagged_page(current: u32, flagged: &[u32], forward: bool) -> Option<u32> {
    if flagged.is_empty() {
        return None;
    }
    if forward {
        flagged
            .iter()
            .copied()
            .find(|&page| page > current)
            .or_else(|| flagged.first().copied())
    } else {
        flagged
            .iter()
            .rev()
            .copied()
            .find(|&page| page < current)
            .or_else(|| flagged.last().copied())
    }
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
            .map(|entry| strings.text(size_sentence_key(entry)).to_owned())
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
                            |r| format!("{}%", (r.confidence * 100.0).round() as i64),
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
                Some(entry) => format!("{lead} {}", strings.text(size_sentence_key(entry))),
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

/// Resolves the preview banner's size-review jump target from a settled `MatchedSizeReview`,
/// skipping excluded or acknowledged pages (`resolveScanCleanupSizeReviewJump`).
pub fn resolve_size_review_jump(
    review: &MatchedSizeReview,
    options: &Options,
    acknowledged_sizes: &BTreeSet<u32>,
) -> Option<SizeReviewJump> {
    if !review.settled || !options.match_page_size {
        return None;
    }
    let mut by_page: BTreeMap<u32, MatchedSizeEntry> = BTreeMap::new();
    for entry in &review.entries {
        if acknowledged_sizes.contains(&entry.page) || options.page(entry.page).excluded {
            continue;
        }
        match by_page.get(&entry.page) {
            Some(existing) if existing.role.rank() <= entry.role.rank() => {}
            _ => {
                by_page.insert(entry.page, entry.clone());
            }
        }
    }
    if by_page.is_empty() {
        return None;
    }
    let drivers: Vec<u32> = by_page
        .iter()
        .filter_map(|(&page, entry)| (entry.role == SizeReviewRole::SetsSize).then_some(page))
        .collect();
    let page = drivers
        .first()
        .copied()
        .or_else(|| by_page.keys().next().copied())?;
    let entry = by_page.get(&page)?.clone();
    Some(SizeReviewJump {
        page,
        entry,
        count: by_page.len(),
        unique_driver: drivers.len() == 1,
    })
}

/// The preview's one-line explanation of the matched size and its review action
/// (`scanCleanupSizeReviewJumpText` in `describeScanCleanupPage.ts`).
pub fn size_review_jump_text(jump: &SizeReviewJump, strings: &Strings) -> (String, String) {
    let named =
        jump.count == 1 || (jump.unique_driver && jump.entry.role == SizeReviewRole::SetsSize);
    let message = if !named {
        strings.count("scanCleanup.preview.sizeReview.multiple", jump.count)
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

        let findings = page_findings(Some(&record), &page, None, false);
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
        assert!(page_findings(Some(&record), &page, None, false).is_empty());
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
            page_findings(Some(&record), &page, Some(&size), false),
            vec![Finding::LayoutSize, Finding::SidewaysText]
        );

        // Rotating clears sideways text; choosing single turns LayoutSize into MatchedSize.
        apply_override_answer(FindingAnswer::RotateRight, Some(&record), &mut page);
        apply_override_answer(FindingAnswer::Single, Some(&record), &mut page);
        assert_eq!(
            page_findings(Some(&record), &page, Some(&size), false),
            vec![Finding::MatchedSize]
        );
        assert_eq!(
            answers(Finding::MatchedSize, Some(&record), Some(&size)),
            vec![
                FindingAnswer::CheckCrop(Half::Full),
                FindingAnswer::KeepThisSize
            ]
        );
        // "Keep this size" acknowledges the matched-size finding.
        assert!(page_findings(Some(&record), &page, Some(&size), true).is_empty());
    }

    #[test]
    fn low_confidence_and_layout_fallback_produce_localized_hints() {
        let strings = Strings::new(0);
        let mut record = sample_record(4);
        record.confidence = 0.42;
        let page = PageOverride::default();
        assert_eq!(
            page_findings(Some(&record), &page, None, false),
            vec![Finding::LowConfidenceLayout]
        );
        let text = hint_text(Finding::LowConfidenceLayout, Some(&record), None, &strings);
        assert!(text.contains("42%"), "expected confidence in hint: {text}");

        record.decision_basis = Some("abstention-fallback".to_owned());
        assert_eq!(
            page_findings(Some(&record), &page, None, false),
            vec![Finding::LayoutFallback]
        );
        assert_eq!(
            hint_text(Finding::LayoutFallback, Some(&record), None, &strings),
            strings.text("scanCleanup.pages.layoutFallbackHint")
        );
    }

    #[test]
    fn step_flagged_page_wraps_both_directions() {
        let flagged = vec![2, 5, 9];
        assert_eq!(step_flagged_page(1, &flagged, true), Some(2));
        assert_eq!(step_flagged_page(2, &flagged, true), Some(5));
        assert_eq!(step_flagged_page(9, &flagged, true), Some(2));
        assert_eq!(step_flagged_page(9, &flagged, false), Some(5));
        assert_eq!(step_flagged_page(2, &flagged, false), Some(9));
        assert_eq!(step_flagged_page(5, &[], true), None);
    }

    #[test]
    fn manual_split_bounds_match_contract_0_02_to_0_98() {
        assert_eq!(MANUAL_SPLIT_MIN, 0.02);
        assert_eq!(MANUAL_SPLIT_MAX, 0.98);
        assert_eq!(0.95_f64.clamp(MANUAL_SPLIT_MIN, MANUAL_SPLIT_MAX), 0.95);
        assert_eq!(0.04_f64.clamp(MANUAL_SPLIT_MIN, MANUAL_SPLIT_MAX), 0.04);
    }

    #[test]
    fn manual_crop_edit_and_exclusion_clear_stale_sets_width_finding() {
        let mut record = sample_record(2);
        record.text_axis_sideways = true;
        let size = MatchedSizeEntry {
            page: 2,
            half: Half::Full,
            axes: SizeReviewAxes::Width,
            role: SizeReviewRole::SetsSize,
            width_points: 720.0,
            height_points: 800.0,
        };
        let mut page = PageOverride::default();
        assert_eq!(
            page_findings(Some(&record), &page, Some(&size), false),
            vec![Finding::LayoutSize, Finding::SidewaysText]
        );

        // Editing the manual content box on the flagged half clears the stale width finding
        // while keeping unrelated findings (such as sideways text).
        page.manual_content_boxes.full = Some(crate::scan::settings::Rect {
            rotation_degrees: 0,
            x_normalized: 0.1,
            y_normalized: 0.1,
            width_normalized: 0.6,
            height_normalized: 0.8,
        });
        assert_eq!(
            page_findings(Some(&record), &page, Some(&size), false),
            vec![Finding::SidewaysText]
        );

        // Excluding the page also suppresses the matched-size finding.
        let excluded_page = PageOverride {
            excluded: true,
            ..Default::default()
        };
        assert_eq!(
            page_findings(Some(&record), &excluded_page, Some(&size), false),
            vec![Finding::SidewaysText]
        );

        // `flagged_pages` also drops the page once a manual crop invalidates the detection-time
        // matched-size review.
        let dir = std::env::temp_dir().join(format!("evb-scan-findings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clean_record = sample_record(2);
        let base_options = Options::default();
        let records = Records::for_test(
            &dir,
            crate::scan::job::Basis {
                input: dir.join("sample.pdf"),
                generation: 1,
                file_revision: None,
            },
            base_options.detection_signature(),
            vec![sample_record(1), clean_record],
        )
        .with_matched_size_review(
            &base_options,
            MatchedSizeReview {
                settled: true,
                total_count: 1,
                entries: vec![size],
                ..Default::default()
            },
        );
        let ack = BTreeSet::new();
        assert_eq!(
            flagged_pages(2, Some(&records), &base_options, &ack),
            vec![2]
        );

        let mut cropped_options = base_options.clone();
        cropped_options.edit_page(2, |p| {
            p.manual_content_boxes.full = Some(crate::scan::settings::Rect {
                rotation_degrees: 0,
                x_normalized: 0.1,
                y_normalized: 0.1,
                width_normalized: 0.55,
                height_normalized: 0.75,
            });
        });
        assert!(flagged_pages(2, Some(&records), &cropped_options, &ack).is_empty());

        let mut excluded_options = base_options.clone();
        excluded_options.edit_page(2, |p| p.excluded = true);
        assert!(flagged_pages(2, Some(&records), &excluded_options, &ack).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
