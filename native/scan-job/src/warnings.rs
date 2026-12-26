//! Aggregate the same conditions the review UI presents, in output order.
use crate::{Result, Summary};
use evb_scan_cleanup::engine::render::{CleanupWarningEvent as Event, WarningExtentUnit};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const SEVERE_SCALE_THRESHOLD_TENTHS: i64 = 750;

#[derive(Default)]
pub struct Warnings {
    fitted: BTreeMap<usize, Option<i64>>,
    scaled: BTreeSet<usize>,
}

impl Warnings {
    pub fn record(&mut self, summary: &mut Summary, n: usize, leaf: &Value) -> Result<()> {
        if leaf["scaledRaster"] == true {
            self.scaled.insert(n);
        }
        for event in leaf["warningEvents"].as_array().into_iter().flatten() {
            let warning: Event = serde_json::from_value(event.clone())?;
            let text = match warning {
                Event::MatchedCanvasContentFitted {
                    scale_percent_tenths,
                    ..
                } if leaf["lossless"] != true
                    && scale_percent_tenths.is_none_or(|t| t >= SEVERE_SCALE_THRESHOLD_TENTHS) =>
                {
                    self.fitted
                        .entry(n)
                        .and_modify(|existing| {
                            *existing = match (*existing, scale_percent_tenths) {
                                (Some(a), Some(b)) => Some(a.min(b)),
                                (Some(a), None) | (None, Some(a)) => Some(a),
                                (None, None) => None,
                            };
                        })
                        .or_insert(scale_percent_tenths);
                    continue;
                }
                Event::MatchedCanvasContentFitted {
                    unit,
                    content_width,
                    content_height,
                    inner_width,
                    inner_height,
                    document_canvas_width,
                    document_canvas_height,
                    scale_percent_tenths,
                } => {
                    let size = extent(&unit, content_width, content_height);
                    let inner = extent(&unit, inner_width, inner_height);
                    let canvas = document_canvas_width
                        .zip(document_canvas_height)
                        .map(|(w, h)| {
                            format!(
                                "requested margin box on the {} document canvas",
                                extent(&unit, w, h)
                            )
                        })
                        .unwrap_or_else(|| "margin box".into());
                    match scale_percent_tenths {
                        Some(tenths) if tenths < SEVERE_SCALE_THRESHOLD_TENTHS => format!(
                            "Matched page size reduced this page to {:.1}% of the document's scale ({size} inside the {inner} {canvas}); check its layout or crop",
                            tenths as f64 / 10.
                        ),
                        Some(tenths) => format!(
                            "Matched page size fitted this page to {size} ({:.1}% of the document's scale) inside the {inner} {canvas}",
                            tenths as f64 / 10.
                        ),
                        None => format!(
                            "Matched page size fitted this page to {size} inside the {inner} {canvas}, below the document's scale"
                        ),
                    }
                }
                Event::MatchedCanvasMarginsReduced => {
                    "Matched page size reduced requested margins because they leave no drawable canvas".into()
                }
                Event::MatchedCanvasMarginsUnavailable => {
                    "Requested margins were not applied because content detection or cropping is unavailable".into()
                }
                Event::MatchedCanvasPaperDownscaled {
                    unit, scale_percent_tenths, document_canvas_width, document_canvas_height,
                    paper_width, paper_height,
                } => {
                    let paper = paper_width.zip(paper_height)
                        .map(|(w,h)| format!("{} paper", extent(&unit, w, h)))
                        .unwrap_or_else(|| "paper".into());
                    let scale = scale_percent_tenths as f64 / 10.;
                    let canvas = extent(&unit, document_canvas_width, document_canvas_height);
                    format!(
                        "Matched page size placed this page at {scale:.1}% of the document's scale \
                         because its {paper} is larger than the {canvas} document canvas, \
                         which was measured from a different layout for this page"
                    )
                }
                Event::MatchedCanvasOpticalCenteringFallback => {
                    "Optical centering was requested but the optical bounds could not fit inside \
                     the canvas margins; raster alignment was retained".into()
                }
                Event::MatchedCanvasIntrinsicOverflow { left_px, right_px } => format!(
                    "Matched page raster extends beyond the canvas by {left_px} px on the left \
                     and {right_px} px on the right; optical content remains bounded"
                ),
                Event::MatchedCanvasSpreadHeadroomTrimmed { top_px } => format!(
                    "Matched spread placement trimmed {top_px} px of source headroom above the shared content anchor"
                ),
                Event::MatchedCanvasFoldColumnsDiscarded { left_columns, right_columns } => format!(
                    "Matched spread discarded {left_columns} provably-paper fold-side columns \
                     on the left and {right_columns} on the right (all samples met the leaf-specific \
                     paper bound) before overflow fitting"
                ),
                Event::RenderDpiLimited { applied_dpi_thousandths, requested_dpi_thousandths } => format!(
                    "Requested render DPI {:.3} was limited to {:.3} by native raster safety limits",
                    requested_dpi_thousandths as f64 / 1000.,
                    applied_dpi_thousandths as f64 / 1000.,
                ),
            };
            summary
                .warning_events
                .push(json!({"event":event,"pageNumber":n,"half":leaf["half"]}));
            summary.warnings.push(format!("Page {n}: {text}"));
        }
        for warning in leaf["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            summary.warnings.push(format!("Page {n}: {warning}"));
        }
        Ok(())
    }
    pub fn finish(self, summary: &mut Summary) {
        if !self.scaled.is_empty() {
            let count = self.scaled.len();
            let pages = describe(&self.scaled);
            summary.warning_events.insert(
                0,
                json!({
                    "event": {"code": "matched-canvas-pages-scaled-in-place", "pages": self.scaled}
                }),
            );
            summary.warnings.insert(0, format!("Matched page size scaled {count} page(s) that carry their own raster without re-rendering them: {pages}"));
        }
        let count = self.fitted.len();
        if count == 0 {
            return;
        }
        let fitted_pages: BTreeSet<usize> = self.fitted.keys().copied().collect();
        let min_scale = self.fitted.values().flatten().copied().min();
        let pages = describe(&fitted_pages);
        summary.warning_events.push(
            json!({"event":{"code":"matched-canvas-content-fitted-pages","pages":fitted_pages}}),
        );
        let text = match min_scale {
            Some(tenths) => format!(
                "Matched page size fitted {count} page(s) inside their requested margin boxes, down to {:.1}% of the document's scale: {pages}",
                tenths as f64 / 10.
            ),
            None => format!(
                "Matched page size fitted {count} page(s) inside their requested margin boxes, below the document's scale: {pages}"
            ),
        };
        summary.warnings.push(text);
    }
}

fn extent(unit: &WarningExtentUnit, w: f64, h: f64) -> String {
    match unit {
        WarningExtentUnit::Px => format!("{w}x{h} px"),
        WarningExtentUnit::Pt => format!("{w:.1}x{h:.1} pt"),
    }
}

fn describe(numbers: &BTreeSet<usize>) -> String {
    let mut pages = numbers
        .iter()
        .take(20)
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if numbers.len() > 20 {
        pages.push_str(&format!(" and {} more", numbers.len() - 20));
    }
    pages
}

#[test]
fn typescript_warning_summaries() {
    let cases: Value =
        serde_json::from_str(include_str!("../../protocol-fixtures/scan-warnings.json")).unwrap();
    for key in ["lossless", "raster"] {
        let mut summary = Summary::default();
        let mut warnings = Warnings::default();
        let leaf = json!({
            "half": "full", "warningEvents": cases["events"],
            "scaledRaster": key == "lossless", "lossless": key == "lossless",
        });
        warnings.record(&mut summary, 5, &leaf).unwrap();
        warnings.finish(&mut summary);
        assert_eq!(json!(summary.warnings), cases[key]);
        assert_eq!(summary.warning_events.len(), summary.warnings.len());
    }
}

#[test]
fn severe_content_fit_emits_per_page_scale_warning_on_raster_and_lossless() {
    for lossless in [false, true] {
        let mut summary = Summary::default();
        let mut warnings = Warnings::default();
        let leaf = json!({
            "half": "full",
            "lossless": lossless,
            "warningEvents": [{
                "code": "matched-canvas-content-fitted",
                "unit": if lossless { "pt" } else { "px" },
                "contentWidth": 300.0,
                "contentHeight": 200.0,
                "innerWidth": 300.0,
                "innerHeight": 400.0,
                "documentCanvasWidth": 320.0,
                "documentCanvasHeight": 420.0,
                "scalePercentTenths": 500
            }]
        });
        warnings.record(&mut summary, 12, &leaf).unwrap();
        warnings.finish(&mut summary);
        assert_eq!(summary.warnings.len(), 1);
        assert!(
            summary.warnings[0].contains("Page 12:")
                && summary.warnings[0].contains("50.0%")
                && summary.warnings[0].contains("layout or crop"),
            "lossless={lossless}: {:?}",
            summary.warnings
        );
    }
}
