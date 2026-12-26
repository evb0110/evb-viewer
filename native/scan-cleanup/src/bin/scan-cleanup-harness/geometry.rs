//! Where detection cuts and crops every sheet, to compare two builds sheet by
//! sheet. The scored report only knows fixtures with annotated truth, and only
//! their first output.
use crate::corpus::CorpusEntry;
use evb_scan_cleanup::{
    engine::analyze::{analyze_page, PageAnalysisResult},
    split::{LayoutClassification, LayoutDecisionBasis},
    CleanupOptions, NormalizedSplit, OrthogonalRotation,
};
use scan_primitives::parallel::prelude::*;
use serde::Serialize;

/// How far beside the found cut a divider set by hand lies, as a share of the
/// way to the facing leaf's content, so that it never cuts through print.
const HAND_MOVES: [(&str, f64); 3] = [("hand", 0.0), ("hand-left", -0.5), ("hand-right", 0.5)];

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SheetGeometry {
    pub id: String,
    /// The sheet as scanned, turned upside down, or with a divider set by hand.
    pub variant: &'static str,
    pub size_px: [usize; 2],
    pub classification: LayoutClassification,
    pub basis: LayoutDecisionBasis,
    /// All coordinates are on the sheet as scanned, also for a turned one.
    pub cutter_x: Option<f64>,
    /// `[left, top, right, bottom]` of each output's content.
    pub content_boxes: Vec<Option<[f64; 4]>>,
}

pub fn measure(entries: &[CorpusEntry]) -> Result<Vec<SheetGeometry>, String> {
    let sheets = entries
        .par_iter()
        .map(measure_entry)
        .collect::<Vec<_>>()
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    Ok(sheets.into_iter().flatten().collect())
}

fn measure_entry(entry: &CorpusEntry) -> Result<Vec<SheetGeometry>, String> {
    let options = CleanupOptions {
        crop_content: true,
        ..entry.options.clone()
    };
    let analyze = |variant: &'static str, options: &CleanupOptions| {
        analyze_page(&entry.image, options)
            .map(|page| sheet_geometry(entry, variant, &page))
            .map_err(|error| format!("{} ({variant}) failed: {error}", entry.id))
    };
    let scanned = analyze("scanned", &options)?;
    let found = scanned
        .cutter_x
        .filter(|_| scanned.classification == LayoutClassification::TwoPageSpread);
    let turned = CleanupOptions {
        rotation: OrthogonalRotation::Clockwise180,
        ..options.clone()
    };
    let leaves = match scanned.content_boxes[..] {
        [left, right] => [left, right],
        _ => [None, None],
    };
    let mut sheets = vec![scanned, analyze("turned", &turned)?];
    if let Some(cutter) = found {
        for (variant, share) in HAND_MOVES {
            let gutter_edge = if share < 0.0 {
                leaves[0].map(|content| content[2])
            } else {
                leaves[1].map(|content| content[0])
            };
            let reach = gutter_edge.map_or(0.0, |edge| (edge - cutter).abs());
            let by_hand = CleanupOptions {
                manual_split_x: Some(NormalizedSplit {
                    x: (cutter + share * reach) / entry.image.width() as f64,
                    rotation: options.rotation,
                }),
                ..options.clone()
            };
            sheets.push(analyze(variant, &by_hand)?);
        }
    }
    Ok(sheets)
}

fn sheet_geometry(
    entry: &CorpusEntry,
    variant: &'static str,
    page: &PageAnalysisResult,
) -> SheetGeometry {
    let (width, height) = (entry.image.width(), entry.image.height());
    let turned = page.rotation == OrthogonalRotation::Clockwise180;
    let tenth = |value: f64| (value * 10.0).round() / 10.0;
    let as_scanned = |x: f64, span: usize| tenth(if turned { span as f64 - x } else { x });
    SheetGeometry {
        id: entry.id.clone(),
        variant,
        size_px: [width, height],
        classification: page.classification,
        basis: page.decision_basis,
        cutter_x: page.cutter_x.map(|x| as_scanned(x, width)),
        content_boxes: page
            .outputs
            .iter()
            .map(|output| {
                output.content_box.map(|content| {
                    let (left, top) = (
                        output.source_region.x + content.x,
                        output.source_region.y + content.y,
                    );
                    let xs = [left, left + content.width].map(|x| as_scanned(x, width));
                    let ys = [top, top + content.height].map(|y| as_scanned(y, height));
                    [
                        xs[0].min(xs[1]),
                        ys[0].min(ys[1]),
                        xs[0].max(xs[1]),
                        ys[0].max(ys[1]),
                    ]
                })
            })
            .collect(),
    }
}
