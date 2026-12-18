//! Typed Rust coverage for document job analysis, rendering, detail replay,
//! ink calibration, and OCR cleanup parity scenarios.
use super::*;
use crate::io::png::{encode_gray, encode_rgb};
use crate::protocol::manifest_v3::{DetailPixelRect, DetailRenderGeometry};
use scan_primitives::{BinaryImage, GrayImage, RgbImage};
use serde_json::json;
use std::{fs, path::Path};

const GLYPH_FIXTURE: &str = "tests/fixtures/glyphs/toc-speckles-input.png";
const SPREAD_FIXTURES: [&str; 4] = [
    "tests/fixtures/split/spread-soft-gutter-01.png",
    "tests/fixtures/split/spread-soft-gutter-02.png",
    "tests/fixtures/split/spread-soft-gutter-03.png",
    "tests/fixtures/split/spread-soft-gutter-04.png",
];

fn fixture(path: &str) -> Vec<u8> {
    fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

/// A fixture at half size, so the spread and reconciliation cases stay quick.
fn half_size(path: &str) -> Vec<u8> {
    let decoded = raster::decode_image_bytes(&fixture(path), u64::MAX, u32::MAX).unwrap();
    let (width, height) = (decoded.rgb.width() / 2, decoded.rgb.height() / 2);
    encode_rgb(&decoded.rgb.resample_to_dimensions(width, height)).unwrap()
}

fn options(overrides: Value) -> CleanupOptions {
    let mut value = serde_json::to_value(CleanupOptions::default()).unwrap();
    for (key, item) in overrides.as_object().unwrap() {
        value[key] = item.clone();
    }
    serde_json::from_value(value).unwrap()
}

/// The pinned OCR preprocessing options OCR passes to scan-cleanup.
fn ocr_options(polarity_only: bool) -> CleanupOptions {
    let mut overrides = json!({
        "dpi": 300, "sourceDpi": 300, "requestedRenderDpi": 300,
        "sourceHasBilevelLayer": false, "binarization": "auto", "thickness": 0,
        "normalizeIllumination": true, "despeckle": true, "despeckleLevel": "normal",
        "outputMode": "bw", "ocrMode": true, "layout": "auto", "manualSplit": null,
        "manualContentBoxes": {}, "manualZones": {"picture": [], "fill": []},
        "cropContent": true, "matchPageSize": true, "pageAlignment": "top-center",
        "placementOverrides": {},
        "margins": {"leftMm": 5, "topMm": 5, "rightMm": 5, "bottomMm": 5},
        "experimental": {"autoDewarp": false}, "rotationDegrees": 0, "excluded": false,
        "skipBlankPages": false, "maxPixels": 160_000_000, "maxDimensionPx": 40_000,
    });
    if polarity_only {
        for (key, value) in json!({
            "normalizeIllumination": false, "despeckle": false, "layout": "force-single",
            "cropContent": false, "matchPageSize": false,
            "margins": {"leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0},
            "ocrPolarityOnly": true,
        })
        .as_object()
        .unwrap()
        {
            overrides[key] = value.clone();
        }
    }
    serde_json::from_value(overrides).unwrap()
}

fn output_planes(background: BackgroundFile) -> OutputPlanes {
    OutputPlanes {
        allow_pdf_placement: false,
        bilevel: true,
        background: Some(background),
        foreground_mask: true,
        foreground_alpha: true,
        picture_mask: true,
        tone_preservation_alpha: true,
        raw_composite: false,
    }
}

fn glyph_canvas() -> DocumentCanvas {
    DocumentCanvas {
        width_points: 211.2,
        height_points: 144.0,
        width_px: 880,
        height_px: 600,
    }
}

/// A colored photo beside four text rules: a mixed page with a picture zone,
/// which a final render publishes as separable layers.
fn mixed_page() -> (Vec<u8>, CleanupOptions, DocumentCanvas) {
    let mut image = RgbImage::new(180, 120, [248; 3]);
    for y in 24..94 {
        for x in 96..168 {
            image.set(
                x,
                y,
                [
                    30 + ((x * 7 + y * 11) % 180) as u8,
                    45 + ((x * 13 + y * 3) % 150) as u8,
                    70 + ((x * 5 + y * 17) % 150) as u8,
                ],
            );
        }
    }
    for y in [22, 42, 62, 82] {
        for x in 16..78 {
            image.set(x, y, [18; 3]);
            image.set(x, y + 1, [18; 3]);
        }
    }
    let opts = options(json!({
        "outputMode": "mixed", "layout": "force-single", "normalizeIllumination": false,
        "cropContent": true, "matchPageSize": true, "pageAlignment": "center",
        "margins": {"leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0},
        "automaticContentBoxes": {"full": {"xNormalized": 0.0, "yNormalized": 10.0 / 120.0, "widthNormalized": 170.0 / 180.0,
            "heightNormalized": 100.0 / 120.0, "rotationDegrees": 0}},
        "dpi": 600, "sourceDpi": 300,
        "manualZones": {"picture": [{"polygon": {"points": [
            {"xNormalized": 0.5, "yNormalized": 0.15}, {"xNormalized": 0.96, "yNormalized": 0.15},
            {"xNormalized": 0.96, "yNormalized": 0.85}, {"xNormalized": 0.5, "yNormalized": 0.85}
        ], "rotationDegrees": 0}, "layer": "painter2"}], "fill": []},
    }));
    let canvas = DocumentCanvas {
        width_points: 21.6,
        height_points: 14.4,
        width_px: 180,
        height_px: 120,
    };
    (encode_rgb(&image).unwrap(), opts, canvas)
}

#[test]
fn preview_returns_an_encoded_composite_and_page_metadata() {
    let input = fixture(GLYPH_FIXTURE);
    for (label, opts) in [
        ("ocr-clean", ocr_options(false)),
        ("ocr-polarity-only", ocr_options(true)),
        (
            "grayscale",
            options(
                json!({"outputMode": "grayscale", "layout": "force-single", "matchPageSize": false}),
            ),
        ),
        (
            "auto",
            options(json!({"outputMode": "auto", "matchPageSize": false})),
        ),
    ] {
        let (page, outputs) = render_planes(RenderPlan {
            source_page_index: 0,
            options: &opts,
            rasters: Rasters {
                input: &input,
                analysis: None,
                mask: None,
                background: None,
            },
            trusted_foreground_jbig2: false,
            analysis_dpi: None,
            document_prior: None,
            canvas_scope: CanvasScope::Page,
            document_canvas: None,
            pdf_page: None,
            ink: None,
            final_render: false,
            outputs: Vec::new(),
        })
        .unwrap();
        assert_eq!(outputs.len(), 1, "{label}");
        assert_eq!(
            outputs[0].planes.len(),
            1,
            "{label}: a preview takes its composite only"
        );
        let composite = outputs[0].planes.get("path").unwrap();
        assert!(composite.starts_with(b"\x89PNG\r\n\x1a\n"), "{label}");
        assert!(outputs[0].metadata.is_object(), "{label}");
        assert_eq!(page["outputCount"], 1, "{label}");
        assert_eq!(page["canvasScope"], "page", "{label}");
    }
}

struct FinalCase {
    label: &'static str,
    input: Vec<u8>,
    options: CleanupOptions,
    canvas: DocumentCanvas,
    background: BackgroundFile,
    outputs: usize,
}

fn final_cases() -> Vec<FinalCase> {
    let glyph = fixture(GLYPH_FIXTURE);
    let glyph_options = |overrides: Value| {
        let mut opts = serde_json::to_value(ocr_options(false)).unwrap();
        opts["ocrMode"] = false.into();
        for (key, value) in overrides.as_object().unwrap() {
            opts[key] = value.clone();
        }
        serde_json::from_value(opts).unwrap()
    };
    let (mixed, mixed_options, mixed_canvas) = mixed_page();
    let spread = half_size(SPREAD_FIXTURES[0]);
    let spread_canvas = DocumentCanvas {
        width_points: 288.0,
        height_points: 417.6,
        width_px: 300,
        height_px: 435,
    };
    let spread_options = |mode: &str| {
        glyph_options(json!({
            "dpi": 75, "sourceDpi": 75, "requestedRenderDpi": 75,
            "layout": "force-two-page", "outputMode": mode,
            "margins": {"leftMm": 2, "topMm": 2, "rightMm": 2, "bottomMm": 2},
        }))
    };
    vec![
        FinalCase {
            label: "bw page on a matched canvas",
            input: glyph.clone(),
            options: glyph_options(json!({})),
            canvas: glyph_canvas(),
            background: BackgroundFile::Ppm,
            outputs: 1,
        },
        FinalCase {
            label: "grayscale page with a gray PGM background destination",
            input: glyph.clone(),
            options: glyph_options(json!({"outputMode": "grayscale"})),
            canvas: glyph_canvas(),
            background: BackgroundFile::Pgm,
            outputs: 1,
        },
        FinalCase {
            label: "color page, unmatched",
            input: glyph,
            options: glyph_options(json!({"outputMode": "color", "matchPageSize": false})),
            canvas: glyph_canvas(),
            background: BackgroundFile::Png,
            outputs: 1,
        },
        FinalCase {
            label: "mixed page with separable layers",
            input: mixed.clone(),
            options: mixed_options.clone(),
            canvas: mixed_canvas,
            background: BackgroundFile::Ppm,
            outputs: 1,
        },
        FinalCase {
            label: "mixed page with a PNG background",
            input: mixed,
            options: mixed_options,
            canvas: mixed_canvas,
            background: BackgroundFile::Png,
            outputs: 1,
        },
        FinalCase {
            label: "bw spread on a matched canvas",
            input: spread.clone(),
            options: spread_options("bw"),
            canvas: spread_canvas,
            background: BackgroundFile::Ppm,
            outputs: 2,
        },
        FinalCase {
            label: "mixed spread materialized on the canvas",
            input: spread,
            options: spread_options("mixed"),
            canvas: spread_canvas,
            background: BackgroundFile::Ppm,
            outputs: 2,
        },
    ]
}

#[test]
fn final_render_returns_planes_for_every_resolved_output() {
    for case in final_cases() {
        let (page, outputs) = render_planes(RenderPlan {
            source_page_index: 0,
            options: &case.options,
            rasters: Rasters {
                input: &case.input,
                analysis: None,
                mask: None,
                background: None,
            },
            trusted_foreground_jbig2: false,
            analysis_dpi: None,
            document_prior: None,
            canvas_scope: CanvasScope::Document,
            document_canvas: Some(case.canvas),
            pdf_page: None,
            ink: None,
            final_render: true,
            outputs: vec![output_planes(case.background); 2],
        })
        .unwrap();
        assert_eq!(page["outputCount"], case.outputs, "{}", case.label);
        assert_eq!(outputs.len(), case.outputs, "{}", case.label);
        for output in &outputs {
            assert!(!output.planes.is_empty(), "{}", case.label);
            assert!(
                output.planes.values().all(|bytes| !bytes.is_empty()),
                "{}",
                case.label
            );
        }
    }
}

#[test]
fn final_layered_render_publishes_the_layers_instead_of_the_composite() {
    let (input, opts, canvas) = mixed_page();
    let (_, outputs) = render_planes(RenderPlan {
        source_page_index: 0,
        options: &opts,
        rasters: Rasters {
            input: &input,
            analysis: None,
            mask: None,
            background: None,
        },
        trusted_foreground_jbig2: false,
        analysis_dpi: None,
        document_prior: None,
        canvas_scope: CanvasScope::Document,
        document_canvas: Some(canvas),
        pdf_page: None,
        ink: None,
        final_render: true,
        outputs: vec![output_planes(BackgroundFile::Ppm)],
    })
    .unwrap();
    let output = &outputs[0];
    assert_eq!(output.metadata["layeredWritten"], true);
    assert!(output
        .planes
        .get("backgroundPath")
        .unwrap()
        .starts_with(b"P6\n"));
    assert!(output
        .planes
        .get("foregroundMaskPath")
        .unwrap()
        .starts_with(b"P4\n"));
    assert!(!output.planes.contains_key("path"));
}

/// Explicit Mixed with no recorded soft-alpha decision measures the page's
/// own glyph sampling. This 190 DPI page's antialiased text must keep its
/// 8-bit soft foreground instead of becoming a 1-bit stencil.
#[test]
fn explicit_mixed_without_a_soft_alpha_decision_keeps_antialiased_text_soft() {
    let input = fixture("tests/fixtures/glyphs/antialiased-mixed-190dpi.png");
    let opts = options(json!({
        "outputMode": "mixed", "layout": "force-single", "cropContent": false,
        "matchPageSize": false, "normalizeIllumination": false, "dpi": 190, "sourceDpi": 190,
    }));
    assert_eq!(opts.prefer_soft_alpha_foreground, None);
    let (_, outputs) = render_planes(RenderPlan {
        source_page_index: 0,
        options: &opts,
        rasters: Rasters {
            input: &input,
            analysis: None,
            mask: None,
            background: None,
        },
        trusted_foreground_jbig2: false,
        analysis_dpi: None,
        document_prior: None,
        canvas_scope: CanvasScope::Page,
        document_canvas: None,
        pdf_page: None,
        ink: None,
        final_render: true,
        outputs: vec![output_planes(BackgroundFile::Ppm)],
    })
    .unwrap();
    let planes = &outputs[0].planes;
    assert!(
        planes.contains_key("foregroundAlphaPath"),
        "{:?}",
        planes.keys()
    );
    assert!(!planes.contains_key("foregroundMaskPath"));
}

#[test]
fn preview_on_a_document_canvas_records_source_placement() {
    let input = fixture(GLYPH_FIXTURE);
    let mut opts = ocr_options(false);
    opts.ocr_mode = false;
    let pdf_page = PdfPageGeometry {
        x_points: 0.0,
        y_points: 0.0,
        width_points: 211.2,
        height_points: 144.0,
        rotation: 0,
        source_dpi: 300.0,
        user_unit: None,
    };
    let (_, outputs) = render_planes(RenderPlan {
        source_page_index: 0,
        options: &opts,
        rasters: Rasters {
            input: &input,
            analysis: None,
            mask: None,
            background: None,
        },
        trusted_foreground_jbig2: false,
        analysis_dpi: None,
        document_prior: None,
        canvas_scope: CanvasScope::Page,
        document_canvas: Some(glyph_canvas()),
        pdf_page: Some(pdf_page),
        ink: None,
        final_render: false,
        outputs: vec![OutputPlanes::default()],
    })
    .unwrap();
    assert_eq!(
        outputs[0].metadata["uniformCanvas"], true,
        "the document canvas was applied"
    );
    assert!(
        outputs[0].metadata["sourcePdfPlacement"].is_object(),
        "source preservation was recorded"
    );
}

#[test]
fn detail_render_uses_the_base_preview() {
    let source = fixture(GLYPH_FIXTURE);
    let opts = options(json!({
        "outputMode": "grayscale", "layout": "force-single", "matchPageSize": false,
        "dpi": 300, "sourceDpi": 300, "requestedRenderDpi": 300,
    }));
    let (_, base_outputs) = render_planes(RenderPlan {
        source_page_index: 0,
        options: &opts,
        rasters: Rasters {
            input: &source,
            analysis: None,
            mask: None,
            background: None,
        },
        trusted_foreground_jbig2: false,
        analysis_dpi: None,
        document_prior: None,
        canvas_scope: CanvasScope::Page,
        document_canvas: None,
        pdf_page: None,
        ink: None,
        final_render: false,
        outputs: Vec::new(),
    })
    .unwrap();
    let base = &base_outputs[0];
    let decoded = raster::decode_image_bytes(&source, u64::MAX, u32::MAX).unwrap();
    let (x, y, width, height) = (100usize, 80usize, 300usize, 200usize);
    let mut crop = GrayImage::new(width, height, 255);
    for row in 0..height {
        for column in 0..width {
            crop.set(column, row, decoded.gray.get(x + column, y + row));
        }
    }
    let crop = encode_gray(&crop).unwrap();
    let geometry = DetailRenderGeometry {
        source_crop: DetailPixelRect {
            x_px: x as f64,
            y_px: y as f64,
            width_px: width as f64,
            height_px: height as f64,
        },
        full_source_width_px: decoded.gray.width(),
        full_source_height_px: decoded.gray.height(),
        scale: 1.0,
        render_region: DetailPixelRect {
            x_px: 140.0,
            y_px: 100.0,
            width_px: 200.0,
            height_px: 150.0,
        },
        sampled_region: DetailPixelRect {
            x_px: x as f64,
            y_px: y as f64,
            width_px: width as f64,
            height_px: height as f64,
        },
    };
    let base_metadata = serde_json::to_vec(&base.metadata).unwrap();
    let base_cleaned = base.planes.get("path").unwrap();
    let detail_rasters = RequestRasters {
        input: &crop,
        analysis: AnalysisRaster::None,
        trusted_foreground_selection: None,
        trusted_foreground_jbig2: false,
        trusted_mrc_background: None,
        detail_base_metadata: Some(&base_metadata),
        detail_base_source: Some(&source),
        detail_base_cleaned: Some(base_cleaned),
        source_page_index: 0,
    };
    let rendered = render_page(
        &detail_rasters,
        PageRenderRequest {
            options: &opts,
            source_page_index: 0,
            analysis_dpi: None,
            document_prior: None,
            detail_render_plan: Some(&geometry),
            canvas_scope: CanvasScope::Page,
            final_render: false,
            layer_destinations: false,
            tone_alpha_destination: false,
            page_ink_consistency: None,
        },
        &RUNNING,
    )
    .unwrap();
    let planes = vec![OutputPlanes::default(); rendered.outputs.len()];
    let mut finished = finish_page(rendered, false, None, planes).unwrap();
    assert_eq!(finished.outputs.len(), 1);
    let mut sink = Output::default();
    finished.outputs[0].publish(&mut sink).unwrap();
    let png = sink.planes.get("path").unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let tile = raster::decode_image_bytes(png, u64::MAX, u32::MAX).unwrap();
    assert!(tile.gray.width() > 0 && tile.gray.height() > 0);
}

#[test]
fn analyze_returns_a_page_and_reconciliation_candidate() {
    let input = fixture(GLYPH_FIXTURE);
    let opts = options(json!({"outputMode": "auto"}));
    let rasters = Rasters {
        input: &input,
        analysis: None,
        mask: None,
        background: None,
    };
    let (metadata, _) = classify_page(
        &rasters.source(0),
        &opts,
        0,
        CanvasScope::Page,
        None,
        true,
        true,
        &RUNNING,
    )
    .unwrap();
    let candidate = ReconciliationCandidate::of(&metadata);
    let value = serde_json::to_value(candidate).unwrap();
    assert!(value["tier1Verdict"].is_string());
    assert!(value["rotatedWidth"].as_u64().unwrap() > 0);
}

/// Four soft-gutter spreads, and the first again shifted a twentieth of its
/// width. Its confident cutter must survive document reconciliation even
/// though it falls away from the document median.
fn reconciliation_pages() -> Vec<Vec<u8>> {
    let mut pages = SPREAD_FIXTURES.map(half_size).to_vec();
    let decoded = raster::decode_image_bytes(&pages[0], u64::MAX, u32::MAX).unwrap();
    let shift = decoded.rgb.width() / 20;
    let mut shifted = RgbImage::new(decoded.rgb.width(), decoded.rgb.height(), [255; 3]);
    for y in 0..decoded.rgb.height() {
        for x in shift..decoded.rgb.width() {
            shifted.set(x, y, decoded.rgb.get(x - shift, y));
        }
    }
    pages.push(encode_rgb(&shifted).unwrap());
    pages
}

#[test]
fn document_reconciliation_finishes_preview_and_lossless_plans() {
    let pages = reconciliation_pages();
    let opts = options(json!({"dpi": 75, "sourceDpi": 75, "outputMode": "auto"}));
    let pdf_page = PdfPageGeometry {
        x_points: 0.0,
        y_points: 0.0,
        width_points: 576.0,
        height_points: 417.6,
        rotation: 0,
        source_dpi: 75.0,
        user_unit: None,
    };
    let canvas = DocumentCanvas {
        width_points: 288.0,
        height_points: 417.6,
        width_px: 300,
        height_px: 435,
    };
    for (label, preview, lossless) in [("page plan", true, false), ("lossless", false, true)] {
        let canvas_scope = if lossless {
            CanvasScope::Document
        } else {
            CanvasScope::Page
        };
        let inputs = (0..pages.len())
            .map(|index| AnalysisInput {
                source_page_index: index,
                options: opts.clone(),
                document_prior: None,
                alternate: None,
                pdf_page: lossless.then_some(pdf_page),
            })
            .collect::<Vec<_>>();
        let finished = analyze_pages(
            &inputs,
            canvas_scope,
            lossless.then_some(canvas),
            preview,
            true,
            |index, alternate| {
                assert!(!alternate, "{label}");
                Ok(Some(pages[index].clone()))
            },
        )
        .unwrap();
        assert_eq!(finished.len(), pages.len(), "{label}");
        let expected_scope = if lossless { "document" } else { "page" };
        for metadata in finished {
            assert_eq!(metadata["canvasScope"], expected_scope, "{label}");
        }
    }
}

#[path = "../tests/support/cohort_sheets.rs"]
mod cohort_sheets;

#[test]
fn cohort_backed_cuts_keep_honest_fallbacks() {
    let opts = options(json!({"dpi": cohort_sheets::DPI}));
    let pages = cohort_sheets::cohort()
        .into_iter()
        .map(|(_, sheet)| encode_gray(&cohort_sheets::render(sheet)).unwrap())
        .collect::<Vec<_>>();
    let inputs = (0..pages.len())
        .map(|index| AnalysisInput {
            source_page_index: index,
            options: opts.clone(),
            document_prior: None,
            alternate: None,
            pdf_page: None,
        })
        .collect::<Vec<_>>();
    let finished = analyze_pages(&inputs, CanvasScope::Page, None, true, true, |index, _| {
        Ok(Some(pages[index].clone()))
    })
    .unwrap();
    let mut bases = Vec::new();
    for (index, metadata) in finished.iter().enumerate() {
        bases.push(metadata["layoutDecisionBasis"].as_str().unwrap().to_owned());
        assert!(metadata["firstPassConfidence"].is_f64(), "page {index}");
    }
    assert!(
        bases
            .iter()
            .filter(|basis| *basis == "cohort-reconciled")
            .count()
            >= 4,
        "{bases:?}"
    );
    let blank = &finished[13];
    assert_eq!(blank["layoutDecisionBasis"], "abstention-fallback");
    assert_eq!(blank["cohortConflict"]["reason"], "ambiguous-layout");
    assert!(blank["documentPrior"]["cutterCorridor"]["expectedRatio"].is_f64());
}

#[test]
fn reconciliation_restore_refuses_candidate_from_another_page() {
    let input = fixture(GLYPH_FIXTURE);
    let opts = options(json!({}));
    let rasters = Rasters {
        input: &input,
        analysis: None,
        mask: None,
        background: None,
    };
    let (mut metadata, _) = classify_page(
        &rasters.source(0),
        &opts,
        0,
        CanvasScope::Page,
        None,
        true,
        true,
        &RUNNING,
    )
    .unwrap();
    let mut candidate = ReconciliationCandidate::of(&metadata);
    candidate.excluded = !candidate.excluded;
    let message = candidate.restore(&mut metadata).unwrap_err();
    assert!(message.contains("does not belong"), "{message}");
}

#[test]
fn the_input_can_be_its_own_analysis_plane() {
    let input = fixture(GLYPH_FIXTURE);
    let opts = options(json!({"matchPageSize": false}));
    let separate = render_planes(RenderPlan {
        source_page_index: 0,
        options: &opts,
        rasters: Rasters {
            input: &input,
            analysis: Some(&input.clone()),
            mask: None,
            background: None,
        },
        trusted_foreground_jbig2: false,
        analysis_dpi: Some(300.0),
        document_prior: None,
        canvas_scope: CanvasScope::Page,
        document_canvas: None,
        pdf_page: None,
        ink: None,
        final_render: false,
        outputs: Vec::new(),
    })
    .unwrap();
    let shared = render_planes(RenderPlan {
        source_page_index: 0,
        options: &opts,
        rasters: Rasters {
            input: &input,
            analysis: Some(&input),
            mask: None,
            background: None,
        },
        trusted_foreground_jbig2: false,
        analysis_dpi: Some(300.0),
        document_prior: None,
        canvas_scope: CanvasScope::Page,
        document_canvas: None,
        pdf_page: None,
        ink: None,
        final_render: false,
        outputs: Vec::new(),
    })
    .unwrap();
    assert_eq!(separate.1.len(), shared.1.len());
    assert_eq!(separate.1[0].planes, shared.1[0].planes);
    let mut separate_meta = separate.1[0].metadata.clone();
    let mut shared_meta = shared.1[0].metadata.clone();
    strip_timings(&mut separate_meta);
    strip_timings(&mut shared_meta);
    assert_eq!(separate_meta, shared_meta);
}

struct InkCalibrationFixtureImages {
    thin_raw: Vec<u8>,
    thin_mask: Vec<u8>,
    thin_mask_jbig2: Vec<u8>,
    median_mask: Vec<u8>,
    background: Vec<u8>,
}

/// Builds the 12-page ink calibration fixture (1 thin page 4x20 glyphs + 11
/// median pages 5x16 glyphs, 120x100 gray + 60x50 background).
fn ink_calibration_fixture_images() -> InkCalibrationFixtureImages {
    let build = |glyph_width: usize, glyph_height: usize| -> (GrayImage, GrayImage) {
        let mut raw = GrayImage::new(120, 100, 250);
        let mut mask = GrayImage::new(120, 100, 255);
        for row in 0usize..4 {
            for col in 0usize..6 {
                let left = 5 + col * 18;
                let top = 5 + row * 23;
                for y in top - 1..=top + glyph_height {
                    for x in left - 1..=left + glyph_width {
                        raw.set(x, y, 180);
                    }
                }
                for y in top..top + glyph_height {
                    for x in left..left + glyph_width {
                        raw.set(x, y, 32);
                        mask.set(x, y, 0);
                    }
                }
            }
        }
        (raw, mask)
    };
    let (thin_raw, thin_mask) = build(4, 20);
    let (_, median_mask) = build(5, 16);
    let background = GrayImage::new(60, 50, 250);
    let stride = thin_mask.width().div_ceil(8);
    let mut jbig2_rows = vec![0u8; stride * thin_mask.height()];
    for y in 0..thin_mask.height() {
        for x in 0..thin_mask.width() {
            if thin_mask.get(x, y) < 128 {
                jbig2_rows[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    let thin_mask_jbig2 = jbig2_codec::encode_pdf_generic(jbig2_codec::Bilevel {
        width: thin_mask.width() as u32,
        height: thin_mask.height() as u32,
        rows: &jbig2_rows,
    })
    .unwrap();
    InkCalibrationFixtureImages {
        thin_raw: encode_gray(&thin_raw).unwrap(),
        thin_mask: encode_gray(&thin_mask).unwrap(),
        thin_mask_jbig2,
        median_mask: encode_gray(&median_mask).unwrap(),
        background: encode_gray(&background).unwrap(),
    }
}

#[test]
fn ink_calibration_restores_a_thin_mask_against_twelve_samples() {
    let InkCalibrationFixtureImages {
        thin_raw,
        thin_mask,
        thin_mask_jbig2,
        median_mask,
        background,
    } = ink_calibration_fixture_images();
    let page_options = options(json!({
        "dpi": 150,
        "sourceDpi": 150,
        "sourceHasBilevelLayer": true,
        "despeckle": true,
        "pageAlignment": "top-center",
        "sourceBackgroundDpi": 75,
        "outputMode": "bw",
        "layout": "force-single",
        "normalizeIllumination": false,
        "cropContent": true,
        "matchPageSize": false,
        "margins": {"leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0},
        "automaticContentBoxes": {
            "full": {
                "xNormalized": 0.04,
                "yNormalized": 0.04,
                "widthNormalized": 0.90,
                "heightNormalized": 0.92,
                "rotationDegrees": 0
            }
        }
    }));

    let (bg_width, _) = raster::decode_dimensions_bytes(
        &background,
        page_options.max_pixels,
        page_options.max_dimension,
    )
    .unwrap();
    let thin_sample = sample(&page_options, &thin_mask, bg_width).unwrap();
    let jbig2_selection = raster::decode_foreground_selection_bytes(
        &thin_mask_jbig2,
        true,
        page_options.max_pixels,
        page_options.max_dimension,
    )
    .unwrap();
    let thin_sample_jbig2 = ink_sample_of(&jbig2_selection, bg_width);
    assert_eq!(
        thin_sample, thin_sample_jbig2,
        "JBIG2 and PNG selections must yield identical ink samples"
    );

    let mut samples = vec![thin_sample];
    for _ in 1..12 {
        samples.push(sample(&page_options, &median_mask, bg_width).unwrap());
    }
    let contexts = calibrate(&samples);
    let context = contexts[0].expect("12 eligible samples produce a calibrated context");
    assert_eq!(context.prior.sample_count, 12);
    assert!((context.prior.survival_median - 0.525).abs() < 1e-12);

    let render_page_0 = |ink: Option<PageInkConsistencyContext>| {
        render_planes(RenderPlan {
            source_page_index: 0,
            options: &page_options,
            rasters: Rasters {
                input: &thin_raw,
                analysis: None,
                mask: Some(&thin_mask),
                background: Some(&background),
            },
            trusted_foreground_jbig2: false,
            analysis_dpi: None,
            document_prior: None,
            canvas_scope: CanvasScope::Document,
            document_canvas: None,
            pdf_page: None,
            ink,
            final_render: true,
            outputs: vec![OutputPlanes {
                bilevel: true,
                ..OutputPlanes::default()
            }],
        })
        .unwrap()
    };

    let (_, with_ink) = render_page_0(Some(context));
    let rendered_pbm = with_ink[0].planes.get("bilevelPath").unwrap();
    assert!(rendered_pbm.starts_with(b"P4\n"));
    let diag = &with_ink[0].metadata["inkConsistencyDiagnostics"];
    assert_eq!(diag["priorSampleCount"], 12);
    assert!((diag["priorSurvivalMedian"].as_f64().unwrap() - 0.525).abs() < 1e-12);
    assert!((diag["survivalBefore"].as_f64().unwrap() - 0.45).abs() < 1e-12);
    assert!((diag["survivalAfter"].as_f64().unwrap() - 0.52875).abs() < 1e-12);
    assert_eq!(diag["addedInkPixels"], 480);
    assert_eq!(diag["applied"], true);

    let (_, without_ink) = render_page_0(None);
    assert_ne!(
        without_ink[0].planes.get("bilevelPath").unwrap(),
        rendered_pbm
    );
    assert!(without_ink[0]
        .metadata
        .get("inkConsistencyDiagnostics")
        .is_none());
}

#[test]
fn ink_sampling_and_calibration_enforce_eligibility_and_minimum_page_count() {
    let InkCalibrationFixtureImages { thin_mask, .. } = ink_calibration_fixture_images();
    let blank_mask = encode_gray(&GrayImage::new(120, 100, 255)).unwrap();
    let eligible_options = options(json!({
        "outputMode": "bw",
        "sourceHasBilevelLayer": true,
        "thickness": 0,
    }));

    for ineligible in [
        options(json!({"outputMode": "grayscale", "sourceHasBilevelLayer": true, "thickness": 0})),
        options(json!({"outputMode": "bw", "sourceHasBilevelLayer": false, "thickness": 0})),
        options(json!({"outputMode": "bw", "sourceHasBilevelLayer": true, "thickness": 1})),
    ] {
        assert_eq!(sample(&ineligible, &thin_mask, 60).unwrap(), None);
    }

    // Incomplete selection (background_width * 2 > selection_width) -> None.
    assert_eq!(sample(&eligible_options, &thin_mask, 120).unwrap(), None);
    // Blank selection -> None.
    assert_eq!(sample(&eligible_options, &blank_mask, 60).unwrap(), None);

    // Fewer than 12 eligible samples -> no document prior.
    let one_sample = sample(&eligible_options, &thin_mask, 60).unwrap();
    assert!(one_sample.is_some());
    assert!(calibrate(&vec![one_sample; 11])
        .into_iter()
        .all(|c| c.is_none()));
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn strip_timings(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("timings");
        obj.remove("stageTimings");
        obj.remove("processingTimeMs");
        obj.remove("totalMs");
        obj.retain(|k, _| !k.ends_with("Ms"));
        for child in obj.values_mut() {
            strip_timings(child);
        }
    } else if let Some(arr) = value.as_array_mut() {
        for item in arr {
            strip_timings(item);
        }
    }
}

fn make_chromatic_text_page() -> Vec<u8> {
    let (w, h) = (320usize, 420usize);
    let mut rgb = RgbImage::new(w, h, [242, 232, 206]);
    for line in 0..8 {
        let y0 = 40 + line * 42;
        for word in 0..5 {
            let x0 = 28 + word * 54;
            for dy in 0..14 {
                for dx in 0..34 {
                    if (dx % 6 < 3) || !(3..=10).contains(&dy) {
                        let color = if line == 0 {
                            [185, 42, 36]
                        } else {
                            [32, 34, 42]
                        };
                        rgb.set(x0 + dx, y0 + dy, color);
                    }
                }
            }
        }
    }
    encode_rgb(&rgb).unwrap()
}

fn make_chromatic_veto_blank_page() -> Vec<u8> {
    let (w, h) = (260usize, 320usize);
    let mut rgb = RgbImage::new(w, h, [238, 238, 238]);
    for y in 90..210 {
        for x in 50..210 {
            rgb.set(x, y, [252, 238, 175]);
        }
    }
    encode_rgb(&rgb).unwrap()
}

fn make_dark_cover_page() -> Vec<u8> {
    let (w, h) = (300usize, 400usize);
    let mut gray = GrayImage::new(w, h, 26);
    for row_band in [90usize, 150, 210] {
        for glyph in 0..6 {
            let gx = 48 + glyph * 34;
            for dy in 0..22 {
                for dx in 0..20 {
                    if !(5..15).contains(&dx) || dy < 5 || (9..13).contains(&dy) {
                        gray.set(gx + dx, row_band + dy, 226);
                    }
                }
            }
        }
    }
    encode_gray(&gray).unwrap()
}

fn make_deskewed_text_page() -> Vec<u8> {
    let (w, h) = (400usize, 520usize);
    let mut gray = GrayImage::new(w, h, 236);
    let angle = 2.6_f64.to_radians();
    let (sin_a, cos_a) = angle.sin_cos();
    let (cx, cy) = (w as f64 * 0.5, h as f64 * 0.5);
    for line in 0..11 {
        let base_y = 65.0 + line as f64 * 36.0;
        for word in 0..6 {
            let base_x = 45.0 + word as f64 * 52.0;
            for dy in 0..10 {
                for dx in 0..34 {
                    if dx % 5 < 3 || !(2..=7).contains(&dy) {
                        let px = base_x + dx as f64 - cx;
                        let py = base_y + dy as f64 - cy;
                        let rx = (px * cos_a - py * sin_a + cx).round() as isize;
                        let ry = (px * sin_a + py * cos_a + cy).round() as isize;
                        if rx >= 0 && ry >= 0 && (rx as usize) < w && (ry as usize) < h {
                            gray.set(rx as usize, ry as usize, 28);
                        }
                    }
                }
            }
        }
    }
    encode_gray(&gray).unwrap()
}

fn make_border_overshoot_page() -> Vec<u8> {
    let (w, h) = (320usize, 420usize);
    let mut gray = GrayImage::new(w, h, 212);
    for y in 0..h {
        for x in 0..6 {
            gray.set(x, y, 22);
        }
    }
    for line in 0..8 {
        let y0 = 50 + line * 40;
        for word in 0..5 {
            let x0 = 40 + word * 50;
            for dy in 0..12 {
                for dx in 0..30 {
                    if dx % 5 < 3 || dy < 3 {
                        gray.set(x0 + dx, y0 + dy, 24);
                    }
                }
            }
        }
    }
    encode_gray(&gray).unwrap()
}

fn make_blank_page() -> Vec<u8> {
    encode_gray(&GrayImage::new(280, 360, 240)).unwrap()
}

fn make_pale_collapse_page() -> Vec<u8> {
    let (w, h) = (280usize, 360usize);
    let mut gray = GrayImage::new(w, h, 238);
    for y in 40..320 {
        for x in 36..244 {
            let dx = x as f64 - 140.0;
            let dy = y as f64 - 180.0;
            let r = (dx * dx + dy * dy).sqrt();
            let shade = (206.0 + (r / 12.0).sin() * 14.0)
                .round()
                .clamp(185.0, 230.0) as u8;
            gray.set(x, y, shade);
        }
    }
    encode_gray(&gray).unwrap()
}

fn pack_bilevel_payload(image: &BinaryImage) -> Vec<u8> {
    let encoded = crate::io::pbm::encode_p4_bilevel(image).unwrap();
    let payload_len = image.width().div_ceil(8) * image.height();
    encoded[encoded.len() - payload_len..].to_vec()
}

type PlaneDigest = (u32, u32, u32, u32, u32, u64);

#[derive(Default)]
struct RawDigestSink {
    planes: Vec<PlaneDigest>,
}

fn role_tag(role: PlaneRole) -> u32 {
    match role {
        PlaneRole::Composite => 1,
        PlaneRole::Bilevel => 2,
        PlaneRole::Background => 3,
        PlaneRole::ForegroundMask => 4,
        PlaneRole::ForegroundAlpha => 5,
        PlaneRole::PictureMask => 6,
        PlaneRole::TonePreservationAlpha => 7,
    }
}

impl PlaneSink for RawDigestSink {
    fn publish(&mut self, plane: &OutputPlane<'_>) -> Result<(), String> {
        let (kind, width, height, data) = match &plane.pixels {
            PlanePixels::Gray(image) => {
                let mut data = Vec::with_capacity(image.width() * image.height());
                for y in 0..image.height() {
                    data.extend_from_slice(image.row(y));
                }
                (1u32, image.width() as u32, image.height() as u32, data)
            }
            PlanePixels::Rgb(image) => (
                2u32,
                image.width() as u32,
                image.height() as u32,
                image.data().to_vec(),
            ),
            PlanePixels::Bilevel(image) => (
                3u32,
                image.width() as u32,
                image.height() as u32,
                pack_bilevel_payload(image),
            ),
        };
        self.planes
            .push((role_tag(plane.role), kind, 0, width, height, fnv1a64(&data)));
        Ok(())
    }

    fn discard(&mut self, role: PlaneRole) {
        let tag = role_tag(role);
        self.planes.retain(|plane| plane.0 != tag);
    }
}

#[test]
fn l7_ocr_clean_parity_scenarios() {
    let glyph_input = fixture(GLYPH_FIXTURE);
    let chromatic_input = make_chromatic_text_page();
    let chromatic_veto_input = make_chromatic_veto_blank_page();
    let dark_cover_input = make_dark_cover_page();
    let deskewed_input = make_deskewed_text_page();
    let overshoot_input = make_border_overshoot_page();
    let blank_input = make_blank_page();
    let pale_input = make_pale_collapse_page();

    let mut picture_masked_dark_opts = serde_json::to_value(ocr_options(false)).unwrap();
    picture_masked_dark_opts["manualZones"] = json!({
        "picture": [{
            "layer": "painter2",
            "polygon": {
                "points": [
                    {"xNormalized": 0.0, "yNormalized": 0.0},
                    {"xNormalized": 1.0, "yNormalized": 0.0},
                    {"xNormalized": 1.0, "yNormalized": 1.0},
                    {"xNormalized": 0.0, "yNormalized": 1.0}
                ],
                "rotationDegrees": 0
            }
        }],
        "fill": []
    });
    let picture_masked_dark_opts: CleanupOptions =
        serde_json::from_value(picture_masked_dark_opts).unwrap();

    let matched_preview_opts = options(json!({
        "dpi": 300,
        "sourceDpi": 300,
        "requestedRenderDpi": 300,
        "outputMode": "bw",
        "ocrMode": false,
        "layout": "force-single",
        "matchPageSize": true,
    }));
    let matched_canvas = DocumentCanvas {
        width_points: 67.2,
        height_points: 86.4,
        width_px: 280,
        height_px: 360,
    };
    let mut final_pale_opts = matched_preview_opts.clone();
    final_pale_opts.match_page_size = false;

    struct Scenario<'a> {
        label: &'a str,
        options: CleanupOptions,
        canvas_scope: CanvasScope,
        final_render: bool,
        canvas: Option<DocumentCanvas>,
        planes: Option<Vec<OutputPlanes>>,
        input: &'a [u8],
    }

    let preview_case = |label, opts, input| Scenario {
        label,
        options: opts,
        canvas_scope: CanvasScope::Page,
        final_render: false,
        canvas: None,
        planes: None,
        input,
    };

    let cases = vec![
        preview_case("glyph-ocr", ocr_options(false), &glyph_input),
        preview_case("chromatic-ocr", ocr_options(false), &chromatic_input),
        preview_case(
            "chromatic-veto-ocr",
            ocr_options(false),
            &chromatic_veto_input,
        ),
        preview_case("dark-cover-ocr", ocr_options(false), &dark_cover_input),
        preview_case(
            "dark-cover-picture-masked-ocr",
            picture_masked_dark_opts,
            &dark_cover_input,
        ),
        preview_case("deskewed-ocr", ocr_options(false), &deskewed_input),
        preview_case("border-overshoot-ocr", ocr_options(false), &overshoot_input),
        preview_case("blank-ocr", ocr_options(false), &blank_input),
        preview_case("pale-collapse-ocr", ocr_options(false), &pale_input),
        Scenario {
            label: "pale-collapse-matched-preview",
            options: matched_preview_opts,
            canvas_scope: CanvasScope::Document,
            final_render: false,
            canvas: Some(matched_canvas),
            planes: None,
            input: &pale_input,
        },
        Scenario {
            label: "pale-collapse-final",
            options: final_pale_opts,
            canvas_scope: CanvasScope::Page,
            final_render: true,
            canvas: None,
            planes: Some(vec![output_planes(BackgroundFile::Pgm)]),
            input: &pale_input,
        },
    ];

    struct ExpectedScenario<'a> {
        label: &'a str,
        page: u64,
        meta: u64,
        mode: &'a str,
        skew: bool,
        planes: &'a [PlaneDigest],
    }

    let expected: &[ExpectedScenario<'_>] = &[
        ExpectedScenario {
            label: "glyph-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0xd80c_09c0_595b_0ad9,
            mode: "bw",
            skew: true,
            planes: &[(1, 1, 0, 680, 600, 11_601_276_819_947_190_145)],
        },
        ExpectedScenario {
            label: "chromatic-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0x3971_d9cd_0381_43fc,
            mode: "bw",
            skew: true,
            planes: &[(1, 1, 0, 320, 420, 8_496_715_332_641_123_717)],
        },
        ExpectedScenario {
            label: "chromatic-veto-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0xf3bd_63d7_ef1d_0111,
            mode: "grayscale",
            skew: false,
            planes: &[(1, 1, 0, 260, 320, 4_118_371_058_630_686_245)],
        },
        ExpectedScenario {
            label: "dark-cover-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0xe8b5_6e4a_3167_10ff,
            mode: "bw",
            skew: true,
            planes: &[(1, 1, 0, 300, 400, 412_364_557_793_441_193)],
        },
        ExpectedScenario {
            label: "dark-cover-picture-masked-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0xa4e9_8696_7acf_35db,
            mode: "grayscale",
            skew: false,
            planes: &[(1, 1, 0, 300, 400, 12_726_274_869_700_080_213)],
        },
        ExpectedScenario {
            label: "deskewed-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0x3b06_446b_28bc_a5fd,
            mode: "bw",
            skew: true,
            planes: &[(1, 1, 0, 400, 520, 9_130_641_208_594_134_325)],
        },
        ExpectedScenario {
            label: "border-overshoot-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0x6237_713b_f26e_7814,
            mode: "bw",
            skew: true,
            planes: &[(1, 1, 0, 320, 420, 16_930_445_436_223_108_773)],
        },
        ExpectedScenario {
            label: "blank-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0x3cca_32fa_dfe5_4c23,
            mode: "bw",
            skew: false,
            planes: &[(1, 1, 0, 280, 360, 2_413_147_155_051_552_357)],
        },
        ExpectedScenario {
            label: "pale-collapse-ocr",
            page: 0x22b7_8240_0942_10e0,
            meta: 0x751e_d507_7045_34c0,
            mode: "grayscale",
            skew: false,
            planes: &[(1, 1, 0, 280, 360, 2_605_860_363_239_043_843)],
        },
        ExpectedScenario {
            label: "pale-collapse-matched-preview",
            page: 0x6024_ddd2_a2e9_6dac,
            meta: 0x2253_df6a_9dcb_82d5,
            mode: "grayscale",
            skew: false,
            planes: &[(1, 1, 0, 212, 284, 7_533_698_959_384_125_619)],
        },
        ExpectedScenario {
            label: "pale-collapse-final",
            page: 0xd8e8_8b9c_f9b8_0a7e,
            meta: 0xe655_b8bc_d35b_39e0,
            mode: "grayscale",
            skew: false,
            planes: &[
                (7, 1, 0, 332, 404, 15_000_025_362_420_461_524),
                (1, 1, 0, 332, 404, 7_866_027_043_118_663_539),
            ],
        },
    ];

    for (case, exp) in cases.into_iter().zip(expected) {
        let label = case.label;
        assert_eq!(label, exp.label);
        let rasters = Rasters {
            input: case.input,
            analysis: None,
            mask: None,
            background: None,
        };
        let declared = case.planes.as_deref().unwrap_or_default();
        let rendered = render_page(
            &rasters.source(0),
            PageRenderRequest {
                options: &case.options,
                source_page_index: 0,
                analysis_dpi: None,
                document_prior: None,
                detail_render_plan: None,
                canvas_scope: case.canvas_scope,
                final_render: case.final_render,
                layer_destinations: OutputPlanes::take_layers(declared),
                tone_alpha_destination: declared
                    .iter()
                    .any(|planes| planes.tone_preservation_alpha),
                page_ink_consistency: None,
            },
            &RUNNING,
        )
        .unwrap();
        let output_count = rendered.outputs.len();
        let planes = case
            .planes
            .unwrap_or_else(|| vec![OutputPlanes::default(); output_count]);
        let FinishedPage {
            mut outputs,
            metadata,
        } = finish_page(rendered, case.final_render, case.canvas, planes).unwrap();
        assert_eq!(outputs.len(), 1, "{label}: output count");

        let mut page_json = serde_json::to_value(&metadata).unwrap();
        strip_timings(&mut page_json);
        let page_hash = fnv1a64(&serde_json::to_vec(&page_json).unwrap());

        let mut sink = RawDigestSink::default();
        outputs[0].publish(&mut sink).unwrap();
        let mut meta_json = serde_json::to_value(&outputs[0].result.metadata).unwrap();
        strip_timings(&mut meta_json);
        let meta_hash = fnv1a64(&serde_json::to_vec(&meta_json).unwrap());

        assert_eq!(meta_json["outputMode"], exp.mode, "{label}: outputMode");
        assert_eq!(meta_json["skewApplied"], exp.skew, "{label}: skewApplied");
        assert_eq!(page_hash, exp.page, "{label}: page metadata diverged");
        assert_eq!(meta_hash, exp.meta, "{label}: output metadata diverged");
        assert_eq!(
            sink.planes.as_slice(),
            exp.planes,
            "{label}: rendered planes diverged"
        );
    }
}

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[test]
fn single_thread_pool_uses_one_thread_and_reuses_it() {
    let mut pool = SingleThreadPool::default();
    let (first_id, first_threads) = pool
        .run(|| {
            (
                std::thread::current().id(),
                scan_primitives::parallel::current_num_threads(),
            )
        })
        .unwrap();
    let (second_id, second_threads) = pool
        .run(|| {
            (
                std::thread::current().id(),
                scan_primitives::parallel::current_num_threads(),
            )
        })
        .unwrap();
    assert_eq!(first_threads, 1);
    assert_eq!(second_threads, 1);
    assert_eq!(first_id, second_id, "pool must be reused across calls");
}

#[test]
fn analyze_rereads_workers_between_batches_and_preserves_output() {
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
        io::{self, Write},
    };

    struct AnalyzeHost {
        workers: Cell<usize>,
        drop_after: Option<(usize, usize)>,
        queries: RefCell<Vec<usize>>,
        events: RefCell<Vec<String>>,
        scratch: RefCell<HashMap<String, Vec<u8>>>,
    }

    struct MemWriter<'a> {
        host: &'a AnalyzeHost,
        name: String,
        buf: Vec<u8>,
    }

    impl Write for MemWriter<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.buf.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            self.host
                .scratch
                .borrow_mut()
                .insert(self.name.clone(), self.buf.clone());
            Ok(())
        }
    }

    impl Drop for MemWriter<'_> {
        fn drop(&mut self) {
            let _ = self.flush();
        }
    }

    impl Host for AnalyzeHost {
        fn input_len(&self, _: usize) -> io::Result<u64> {
            Ok(0)
        }
        fn read_at(&self, _: usize, _: u64, _: &mut [u8]) -> io::Result<()> {
            Ok(())
        }
        fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
            Ok(Box::new(MemWriter {
                host: self,
                name: name.to_owned(),
                buf: Vec::new(),
            }))
        }
        fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            Ok(self.scratch.borrow().get(name).cloned())
        }
        fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            let mut map = self.scratch.borrow_mut();
            let data = map.remove(from).ok_or(io::ErrorKind::NotFound)?;
            map.insert(to.to_owned(), data);
            self.events.borrow_mut().push(format!("checkpoint:{to}"));
            Ok(())
        }
        fn remove(&self, name: &str) -> io::Result<()> {
            self.scratch.borrow_mut().remove(name);
            Ok(())
        }
        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            let w = self.workers.get();
            self.queries.borrow_mut().push(w);
            w
        }
    }

    let mut gray = GrayImage::new(64, 84, 248);
    for row in [16, 28, 40, 52, 64] {
        for x in 10..54 {
            gray.set(x, row, 24);
            gray.set(x, row + 1, 24);
        }
    }
    let input = encode_gray(&gray).unwrap();
    let opts = options(json!({
        "outputMode": "auto",
        "layout": "force-single",
        "cropContent": true,
        "matchPageSize": false,
    }));
    let pages: Vec<Page> = (0..6)
        .map(|index| Page {
            index,
            geometry: PdfPageGeometry {
                x_points: 0.0,
                y_points: 0.0,
                width_points: 76.8,
                height_points: 100.8,
                rotation: 0,
                source_dpi: 300.0,
                user_unit: None,
            },
            options: opts.clone(),
            alternate: None,
            document_prior: None,
        })
        .collect();

    let run = |initial: usize, drop_after: Option<(usize, usize)>| {
        let host = AnalyzeHost {
            workers: Cell::new(initial),
            drop_after,
            queries: RefCell::new(Vec::new()),
            events: RefCell::new(Vec::new()),
            scratch: RefCell::new(HashMap::new()),
        };
        let mut out = analyze(
            &host,
            &pages,
            None,
            |page, _| {
                host.events
                    .borrow_mut()
                    .push(format!("fetch:{}", page.index));
                Ok(input.clone())
            },
            |completed| {
                host.events
                    .borrow_mut()
                    .push(format!("progress:{completed}"));
                if let Some((at, limit)) = host.drop_after {
                    if completed >= at {
                        host.workers.set(limit);
                    }
                }
                Ok(())
            },
        )
        .unwrap();
        for value in &mut out {
            strip_timings(value);
        }
        (out, host.queries.into_inner(), host.events.into_inner())
    };

    let (downgraded, queries, events) = run(4, Some((1, 1)));
    let (single, single_queries, single_events) = run(1, None);
    let (four, four_queries, _) = run(4, None);

    assert_eq!(downgraded, single);
    assert_eq!(downgraded, four);
    assert_eq!(queries, vec![4, 1, 1]);
    assert_eq!(single_queries, vec![1; 6]);
    assert_eq!(four_queries, vec![4, 4]);

    let after_first_batch = events
        .iter()
        .position(|e| e == "progress:4")
        .expect("progress:4 event");
    assert_eq!(
        &events[after_first_batch + 1..],
        &[
            "fetch:4",
            "checkpoint:analysis-false-4-false-false",
            "progress:5",
            "fetch:5",
            "checkpoint:analysis-false-5-false-false",
            "progress:6",
        ]
    );
    for page in 0..6 {
        let fetch = single_events
            .iter()
            .position(|e| e == &format!("fetch:{page}"))
            .unwrap();
        assert_eq!(
            single_events[fetch + 1],
            format!("checkpoint:analysis-false-{page}-false-false")
        );
    }
}
