use evb_scan_cleanup::split::LayoutClassification;
use serde::Deserialize;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetectionMetadata {
    layout_classification: LayoutClassification,
    layout_confidence: f64,
    output_count: usize,
    cutter_x_px: Option<f64>,
    tier1_verdict: LayoutClassification,
    reconciled: bool,
    cluster_agreement: f64,
    document_prior: Option<DocumentPrior>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentPrior {
    dominant_layout: LayoutClassification,
    cutter_ratio_median: Option<f64>,
    agreement_strength: f64,
}

fn page_options() -> serde_json::Value {
    json!({
        "dpi": 81.7067635043123,
        "binarization": "auto",
        "thickness": 0,
        "normalizeIllumination": true,
        "despeckle": true,
        "outputMode": "bw",
        "ocrMode": false,
        "layout": "auto",
        "manualSplit": null,
        "manualContentBoxes": {},
        "cropContent": true,
        "matchPageSize": true,
        "pageAlignment": "top-center",
        "placementOverrides": {},
        "margins": { "leftMm": 5, "topMm": 5, "rightMm": 5, "bottomMm": 5 },
        "experimental": { "autoDewarp": false },
        "rotationDegrees": 0,
        "excluded": false,
        "skipBlankPages": false,
        "maxPixels": 160000000,
        "maxDimensionPx": 40000
    })
}

/// A unique scratch directory, removed when the test ends or unwinds.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "evb-scan-cleanup-document-consistency-{}-{nonce}-{sequence}",
            std::process::id(),
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn luther_soft_gutter_batch_is_consistently_high_confidence() {
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/split");
    let scratch = Scratch::new();

    let pages = (1..=4)
        .map(|page| {
            json!({
                "inputPath": fixture_root.join(format!("spread-luther-soft-gutter-p{page:05}.png")),
                "sourcePageIndex": page - 1,
                "pageMetadataPath": scratch.join(format!("page-{page}.json")),
                "options": page_options(),
                "outputs": []
            })
        })
        .collect::<Vec<_>>();
    let manifest = scratch.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec_pretty(&json!({
            "version": 3,
            "operation": "analyze",
            "renderMode": "preview",
            "canvasScope": "page",
            "pages": pages
        }))
        .unwrap(),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-scan-cleanup"))
        .args(["--manifest", manifest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    for page in 1..=4 {
        let result: DetectionMetadata =
            serde_json::from_slice(&fs::read(scratch.join(format!("page-{page}.json"))).unwrap())
                .unwrap();
        assert_eq!(
            result.layout_classification,
            LayoutClassification::TwoPageSpread,
            "page {page}: {result:?}"
        );
        assert_eq!(
            result.tier1_verdict,
            LayoutClassification::TwoPageSpread,
            "page {page}: {result:?}"
        );
        assert!(result.layout_confidence >= 0.8, "page {page}: {result:?}");
        let cutter_ratio = result.cutter_x_px.unwrap() / 1200.0;
        assert!(
            (cutter_ratio - 0.54).abs() <= 0.03,
            "page {page}: {result:?}"
        );
        assert!(!result.reconciled, "page {page}: {result:?}");
        assert!(result.cluster_agreement >= 0.6, "page {page}: {result:?}");
        let document_prior = result.document_prior.unwrap();
        assert_eq!(
            document_prior.dominant_layout,
            LayoutClassification::TwoPageSpread
        );
        assert!(document_prior.cutter_ratio_median.is_some());
        assert!(document_prior.agreement_strength >= 0.6);
    }
}

#[test]
fn document_reconciliation_never_touches_manual_layouts() {
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/split");
    let scratch = Scratch::new();
    let mut manual_options = page_options();
    manual_options["layout"] = json!("force-single");
    let pages = (1..=4)
        .map(|page| {
            json!({
                "inputPath": fixture_root.join(format!("spread-luther-soft-gutter-p{page:05}.png")),
                "sourcePageIndex": page - 1,
                "pageMetadataPath": scratch.join(format!("page-{page}.json")),
                "options": if page == 2 { manual_options.clone() } else { page_options() },
                "outputs": []
            })
        })
        .collect::<Vec<_>>();
    let manifest = scratch.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec_pretty(&json!({
            "version": 3,
            "operation": "analyze",
            "renderMode": "preview",
            "canvasScope": "page",
            "pages": pages
        }))
        .unwrap(),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_evb-scan-cleanup"))
        .args(["--manifest", manifest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let manual: DetectionMetadata =
        serde_json::from_slice(&fs::read(scratch.join("page-2.json")).unwrap()).unwrap();
    assert_eq!(
        manual.layout_classification,
        LayoutClassification::SingleUncutPage
    );
    assert_eq!(manual.tier1_verdict, LayoutClassification::SingleUncutPage);
    assert_eq!(manual.layout_confidence, 1.0);
    assert!(!manual.reconciled);
    assert_eq!(manual.cluster_agreement, 0.0);
    assert!(manual.document_prior.is_none());
}

#[test]
fn mixed_layout_batch_keeps_a_confident_minority_spread() {
    use evb_scan_cleanup::{engine::render::classify_page, io::png::encode_gray, CleanupOptions};
    use scan_primitives::GrayImage;

    let mut single = GrayImage::new(600, 400, 245);
    let mut spread = single.clone();
    for y in (30..370).step_by(18) {
        for x in 35..565 {
            single.set(x, y, 20);
            single.set(x, y + 1, 20);
            if !(265..335).contains(&x) {
                spread.set(x, y, 20);
                spread.set(x, y + 1, 20);
            }
        }
    }
    for y in 4..396 {
        spread.set(300, y, 95);
        spread.set(301, y, 175);
    }
    let options = CleanupOptions {
        dpi: 150.0,
        ..CleanupOptions::default()
    };
    let local_single = classify_page(&single, &options).unwrap();
    let local_spread = classify_page(&spread, &options).unwrap();
    assert_eq!(
        local_single.classification,
        LayoutClassification::SingleUncutPage
    );
    assert_eq!(
        local_spread.classification,
        LayoutClassification::TwoPageSpread
    );
    assert_eq!(local_single.confidence, 1.0);
    assert_eq!(local_spread.confidence, 1.0);

    let scratch = Scratch::new();
    let single_path = scratch.join("single.png");
    let spread_path = scratch.join("spread.png");
    fs::write(&single_path, encode_gray(&single).unwrap()).unwrap();
    fs::write(&spread_path, encode_gray(&spread).unwrap()).unwrap();
    let mut options = page_options();
    options["dpi"] = json!(150);
    let pages = [&single_path, &single_path, &spread_path]
        .iter()
        .enumerate()
        .map(|(index, input)| {
            json!({
                "inputPath": input,
                "sourcePageIndex": index,
                "pageMetadataPath": scratch.join(format!("page-{index}.json")),
                "options": options,
                "outputs": []
            })
        })
        .collect::<Vec<_>>();
    let manifest = scratch.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec_pretty(&json!({
            "version": 3, "operation": "analyze", "analysisPurpose": "classification",
            "renderMode": "preview", "canvasScope": "page", "pages": pages
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_evb-scan-cleanup"))
        .args(["--manifest", manifest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let minority: DetectionMetadata =
        serde_json::from_slice(&fs::read(scratch.join("page-2.json")).unwrap()).unwrap();
    eprintln!("mixed cohort minority: {minority:?}");
    assert_eq!(
        minority.layout_classification,
        LayoutClassification::TwoPageSpread
    );
    assert_eq!(minority.cutter_x_px, local_spread.cutter_x);
    assert_eq!(minority.output_count, 2);
    assert_eq!(minority.layout_confidence, 1.0);
    assert!(!minority.reconciled);
}

/// Analyzes the sheets as one manifest and returns every page's metadata.
fn analyze_sheets(sheets: &[scan_primitives::GrayImage]) -> Vec<serde_json::Value> {
    use evb_scan_cleanup::io::png::encode_gray;

    let scratch = Scratch::new();
    let mut options = page_options();
    options["dpi"] = json!(crate::cohort_sheets::DPI);
    let pages = sheets
        .iter()
        .enumerate()
        .map(|(index, sheet)| {
            let input = scratch.join(format!("sheet-{index}.png"));
            fs::write(&input, encode_gray(sheet).unwrap()).unwrap();
            json!({
                "inputPath": input,
                "sourcePageIndex": index,
                "pageMetadataPath": scratch.join(format!("page-{index}.json")),
                "options": options,
                "outputs": []
            })
        })
        .collect::<Vec<_>>();
    let manifest = scratch.join("manifest.json");
    fs::write(
        &manifest,
        serde_json::to_vec(&json!({
            "version": 3, "operation": "analyze", "renderMode": "preview",
            "canvasScope": "page", "pages": pages
        }))
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_evb-scan-cleanup"))
        .args(["--manifest", manifest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (0..sheets.len())
        .map(|index| {
            serde_json::from_slice(&fs::read(scratch.join(format!("page-{index}.json"))).unwrap())
                .unwrap()
        })
        .collect()
}

/// The dark columns of `sheet` within `[from, to)`.
fn inked_columns(sheet: &scan_primitives::GrayImage, from: usize, to: usize) -> Vec<usize> {
    (from..to.min(sheet.width()))
        .filter(|&x| (0..sheet.height()).any(|y| sheet.get(x, y) < 128))
        .collect()
}

/// The source columns each leaf's content box spans.
fn leaf_content_columns(result: &serde_json::Value) -> Vec<Option<(f64, f64)>> {
    result["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|output| {
            let left = output["sourceRegion"]["xPx"].as_f64().unwrap();
            output["contentBox"].as_object().map(|content| {
                let x = left + content["xPx"].as_f64().unwrap();
                (x, x + content["widthPx"].as_f64().unwrap())
            })
        })
        .collect()
}

#[test]
fn a_cpa_shaped_cohort_cuts_its_abstaining_sheets_only_at_verified_clean_gutters() {
    use crate::cohort_sheets::{cohort, render, Sheet, WIDTH};

    let cohort = cohort();
    let sheets = cohort
        .iter()
        .map(|&(_, sheet)| render(sheet))
        .collect::<Vec<_>>();
    let results = analyze_sheets(&sheets);
    let report = cohort
        .iter()
        .zip(&results)
        .map(|((name, _), result)| {
            format!(
                "{name}: {} conf={:.3} cut={:?} basis={} first={} conflict={}",
                result["layoutClassification"],
                result["layoutConfidence"].as_f64().unwrap(),
                result["cutterXPx"].as_f64(),
                result["layoutDecisionBasis"],
                result["firstPassConfidence"],
                result["cohortConflict"],
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    for (((name, sheet), image), result) in cohort.iter().zip(&sheets).zip(&results) {
        let classification = result["layoutClassification"].as_str().unwrap();
        let basis = result["layoutDecisionBasis"].as_str().unwrap();
        let confidence = result["layoutConfidence"].as_f64().unwrap();
        let prior = &result["documentPrior"];
        assert_eq!(
            prior["dominantLayout"], "two-page-spread",
            "{name}\n{report}"
        );
        assert!(
            prior["cutterCorridor"].is_object(),
            "the CPA cohort passes the corridor gate: {name}\n{report}"
        );
        match sheet {
            Sheet::Anchor { .. } => {
                assert_eq!(classification, "two-page-spread", "{name}\n{report}");
                assert_eq!(basis, "local-evidence", "{name}\n{report}");
            }
            Sheet::CrossingText | Sheet::CrossingArtwork => {
                // Content across the gutter is positive single-page proof,
                // whatever the cohort says, and needs no review.
                assert_eq!(classification, "single-uncut-page", "{name}\n{report}");
                assert_eq!(basis, "local-evidence", "{name}\n{report}");
                assert!(confidence >= 0.60, "{name}\n{report}");
                assert!(result["cohortConflict"].is_null(), "{name}\n{report}");
            }
            Sheet::Blank => {
                // Nothing on either leaf: the safe cut is reported, but the
                // sheet stays whole and asks for review.
                assert_eq!(classification, "single-uncut-page", "{name}\n{report}");
                assert_eq!(basis, "abstention-fallback", "{name}\n{report}");
                assert!(confidence < 0.60, "{name}\n{report}");
                let conflict = &result["cohortConflict"];
                assert_eq!(conflict["expectedClassification"], "spread", "{report}");
                assert_eq!(conflict["reason"], "ambiguous-layout", "{report}");
                assert!(conflict["supportCount"].as_u64().unwrap() >= 4, "{report}");
                assert!(conflict["verifiedSafeCutterRatio"].is_f64(), "{report}");
            }
            _ => {
                // The sheets the shipped detector left whole: each becomes a
                // spread without a review flag, cut inside clean paper. A
                // sheet its own gates already prove keeps that local proof.
                assert_eq!(classification, "two-page-spread", "{name}\n{report}");
                assert!(confidence >= 0.60, "{name}\n{report}");
                assert!(result["cohortConflict"].is_null(), "{name}\n{report}");
                if basis != "local-evidence" {
                    assert_eq!(basis, "cohort-reconciled", "{name}\n{report}");
                    assert!(
                        result["firstPassConfidence"].as_f64().unwrap() < 0.60,
                        "{name}\n{report}"
                    );
                }
                assert!(
                    !matches!(
                        sheet,
                        Sheet::LeftColumnsBlankRight
                            | Sheet::SparseRightTitle
                            | Sheet::DenseRightBlankLeftFold { .. }
                    ) || basis == "cohort-reconciled",
                    "{name}\n{report}"
                );
                assert_eq!(result["outputCount"], 2, "{name}\n{report}");
                let cutter = result["cutterXPx"].as_f64().unwrap().round() as usize;
                assert!(
                    inked_columns(image, cutter - 8, cutter + 9).is_empty(),
                    "{name} cut at {cutter} touches ink\n{report}"
                );
            }
        }
        let leaves = leaf_content_columns(result);
        match *sheet {
            Sheet::BilateralCleanGutter {
                left_end,
                right_start,
            } => {
                let cutter = result["cutterXPx"].as_f64().unwrap();
                // CPA p48: the cohort median would slice the right leaf's
                // first column; the cut stays in this sheet's own gutter.
                assert!(
                    cutter > left_end as f64 && cutter < right_start as f64,
                    "{name}: {cutter} outside {left_end}..{right_start}"
                );
                let (left, right) = (leaves[0].unwrap(), leaves[1].unwrap());
                assert!(
                    left.0 <= 61.0 && left.1 >= left_end as f64 - 1.0,
                    "{name}: {leaves:?}"
                );
                assert!(
                    right.0 <= right_start as f64 + 1.0 && right.1 >= (WIDTH - 61) as f64,
                    "{name}: {leaves:?}"
                );
            }
            Sheet::LeftColumnsBlankRight => {
                // Both columns stay on the left leaf; the outer mark is not
                // content of a blank right leaf.
                let left = leaves[0].unwrap();
                assert!(left.0 <= 67.0 && left.1 >= 439.0, "{name}: {leaves:?}");
                assert!(
                    leaves[1].is_none_or(|(_, right)| right < WIDTH as f64 - 20.0),
                    "{name}: {leaves:?}"
                );
            }
            Sheet::SparseRightTitle => {
                let title = leaves[1].unwrap();
                assert!(title.0 <= 705.0 && title.1 >= 765.0, "{name}: {leaves:?}");
            }
            Sheet::DenseRightBlankLeftFold { fold } => {
                let right = leaves[1].unwrap();
                assert!(right.0 <= (fold + 57) as f64, "{name}: {leaves:?}");
            }
            _ => {}
        }
    }
}

#[test]
fn geometry_outside_the_cohort_and_a_lone_sheet_keep_their_own_evidence() {
    use crate::cohort_sheets::{render, Sheet, WIDTH};

    let at = |ratio: f64| (WIDTH as f64 * ratio).round() as usize;
    let mut sheets = (0..5)
        .map(|_| render(Sheet::Anchor { cutter: at(0.50) }))
        .collect::<Vec<_>>();
    sheets.push(render(Sheet::PortraitCover));
    sheets.push(render(Sheet::Foldout));
    let results = analyze_sheets(&sheets);
    for result in &results[..5] {
        assert_eq!(
            result["layoutClassification"], "two-page-spread",
            "{result}"
        );
    }
    for result in &results[5..] {
        // Neither a distinct portrait cover nor a wider foldout joins the
        // spread cohort, so nothing cuts them.
        assert_eq!(
            result["layoutClassification"], "single-uncut-page",
            "{result}"
        );
        assert!(result["cohortConflict"].is_null(), "{result}");
        assert_ne!(
            result["documentPrior"]["dominantLayout"], "two-page-spread",
            "{result}"
        );
    }

    // One landscape sheet with an open gutter and nothing to compare with:
    // an honest whole-sheet fallback, not proof, and no cohort conflict.
    let lone = analyze_sheets(&[render(Sheet::LeftColumnsBlankRight)]);
    assert_eq!(lone[0]["layoutClassification"], "single-uncut-page");
    assert_eq!(lone[0]["layoutDecisionBasis"], "abstention-fallback");
    assert!(lone[0]["layoutConfidence"].as_f64().unwrap() <= 0.50);
    assert!(lone[0]["cohortConflict"].is_null());
    assert!(lone[0]["documentPrior"].is_null());
    // The suggestion names the half and the verified cut that keeps it, past
    // both left columns, so keeping it never falls back to the middle.
    let suggestion = &lone[0]["suggestedKeepHalf"];
    assert_eq!(suggestion["side"], "left", "{suggestion}");
    let cutter = suggestion["cutterRatio"].as_f64().unwrap() * WIDTH as f64;
    assert!(
        cutter >= 440.0
            && inked_columns(
                &render(Sheet::LeftColumnsBlankRight),
                cutter as usize - 8,
                cutter as usize + 9
            )
            .is_empty(),
        "{suggestion}"
    );
}

#[test]
#[ignore = "writes the synthetic cohort sheets for inspection"]
fn dump_cohort_sheets() {
    let target = PathBuf::from(std::env::var("COHORT_DUMP").unwrap());
    fs::create_dir_all(&target).unwrap();
    for (index, (_, sheet)) in crate::cohort_sheets::cohort().into_iter().enumerate() {
        fs::write(
            target.join(format!("p-{:02}.png", index + 1)),
            evb_scan_cleanup::io::png::encode_gray(&crate::cohort_sheets::render(sheet)).unwrap(),
        )
        .unwrap();
    }
}
