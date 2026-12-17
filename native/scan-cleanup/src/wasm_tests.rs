//! Wire-level requests and observable scan-cleanup results.
use super::*;
use crate::engine::page_workflow::MAX_DETAIL_METADATA_BYTES;
use crate::io::png::{encode_gray, encode_rgb};
use crate::sub_page_progress::{
    SUB_PAGE_STAGE_ANALYZE, SUB_PAGE_STAGE_BACKGROUND, SUB_PAGE_STAGE_DECODE,
    SUB_PAGE_STAGE_DESKEW, SUB_PAGE_STAGE_ENCODE, SUB_PAGE_STAGE_RENDER,
};
use scan_primitives::RgbImage;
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

fn frame(
    operation: u32,
    plane_encoding: u32,
    json: &serde_json::Value,
    attachments: &[(u32, &[u8])],
) -> Vec<u8> {
    let json = serde_json::to_vec(json).unwrap();
    let mut bytes = REQUEST_MAGIC.to_vec();
    for value in [
        REQUEST_VERSION,
        operation,
        plane_encoding,
        json.len() as u32,
        attachments.len() as u32,
    ] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    for (role, data) in attachments {
        bytes.extend_from_slice(&role.to_le_bytes());
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    }
    bytes.extend_from_slice(&json);
    for (_, data) in attachments {
        bytes.extend_from_slice(data);
    }
    assert_eq!(
        bytes.len(),
        REQUEST_HEADER_BYTES
            + attachments.len() * ATTACHMENT_HEADER_BYTES
            + json.len()
            + attachments
                .iter()
                .map(|(_, data)| data.len())
                .sum::<usize>()
    );
    bytes
}

struct DecodedPlane {
    role: u32,
    kind: u32,
    encoding: u32,
    width: u32,
    height: u32,
    data: Vec<u8>,
}

struct DecodedOutput {
    metadata: Vec<u8>,
    planes: Vec<DecodedPlane>,
}

impl DecodedOutput {
    fn plane(&self, role: u32) -> Option<&DecodedPlane> {
        self.planes.iter().find(|plane| plane.role == role)
    }
}

struct DecodedResult {
    page: Vec<u8>,
    details: Vec<u8>,
    outputs: Vec<DecodedOutput>,
}

fn decode_result(bytes: &[u8]) -> DecodedResult {
    let mut offset = 0;
    let page_len = read_len(bytes, &mut offset).unwrap();
    let details_len = read_len(bytes, &mut offset).unwrap();
    let count = read_len(bytes, &mut offset).unwrap();
    let page = take(bytes, &mut offset, page_len).unwrap().to_vec();
    let details = take(bytes, &mut offset, details_len).unwrap().to_vec();
    let mut outputs = Vec::new();
    for _ in 0..count {
        let metadata_len = read_len(bytes, &mut offset).unwrap();
        let plane_count = read_len(bytes, &mut offset).unwrap();
        let metadata = take(bytes, &mut offset, metadata_len).unwrap().to_vec();
        let mut planes = Vec::new();
        for _ in 0..plane_count {
            let role = read_u32(bytes, &mut offset).unwrap();
            let kind = read_u32(bytes, &mut offset).unwrap();
            let encoding = read_u32(bytes, &mut offset).unwrap();
            let width = read_u32(bytes, &mut offset).unwrap();
            let height = read_u32(bytes, &mut offset).unwrap();
            let data_len = read_len(bytes, &mut offset).unwrap();
            planes.push(DecodedPlane {
                role,
                kind,
                encoding,
                width,
                height,
                data: take(bytes, &mut offset, data_len).unwrap().to_vec(),
            });
        }
        outputs.push(DecodedOutput { metadata, planes });
    }
    assert_eq!(offset, bytes.len(), "result frame has trailing bytes");
    DecodedResult {
        page,
        details,
        outputs,
    }
}

fn run(frame: &[u8]) -> DecodedResult {
    decode_result(&run_request(frame).unwrap())
}

fn options(overrides: serde_json::Value) -> serde_json::Value {
    let mut options = serde_json::to_value(CleanupOptions::default()).unwrap();
    for (key, value) in overrides.as_object().unwrap() {
        options[key] = value.clone();
    }
    options
}

/// The pinned OCR preprocessing options desktop OCR passes to the CLI.
fn ocr_options(polarity_only: bool) -> serde_json::Value {
    let mut overrides = serde_json::json!({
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
        for (key, value) in serde_json::json!({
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
    overrides
}

fn preview_request(options: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "options": options,
        "sourcePageIndex": 0,
        "canvasScope": "page",
        "renderMode": "preview",
    })
}

fn output_planes(background: &str) -> serde_json::Value {
    serde_json::json!({
        "bilevel": true, "background": background, "foregroundMask": true, "foregroundAlpha": true,
        "pictureMask": true, "tonePreservationAlpha": true,
    })
}

#[test]
fn preview_returns_an_encoded_composite_and_page_metadata() {
    let input = fixture(GLYPH_FIXTURE);
    for (label, options) in [
        ("ocr-clean", ocr_options(false)),
        ("ocr-polarity-only", ocr_options(true)),
        (
            "grayscale",
            options(
                serde_json::json!({"outputMode": "grayscale", "layout": "force-single", "matchPageSize": false}),
            ),
        ),
        (
            "auto",
            options(serde_json::json!({"outputMode": "auto", "matchPageSize": false})),
        ),
    ] {
        let result = run(&frame(
            OP_RENDER_PAGE,
            PLANES_ENCODED,
            &preview_request(options),
            &[(ATTACHMENT_INPUT, &input)],
        ));
        assert_eq!(result.outputs.len(), 1, "{label}");
        let output = &result.outputs[0];
        assert_eq!(
            output.planes.len(),
            1,
            "{label}: a preview takes its composite only"
        );
        let composite = output.plane(PLANE_ROLE_COMPOSITE).unwrap();
        assert_eq!(composite.encoding, PLANE_ENCODING_PNG, "{label}");
        assert!(composite.data.starts_with(b"\x89PNG\r\n\x1a\n"), "{label}");
        let _: serde_json::Value = serde_json::from_slice(&output.metadata).unwrap();
        assert!(result.details.is_empty());
        let page: serde_json::Value = serde_json::from_slice(&result.page).unwrap();
        assert_eq!(page["outputCount"], 1, "{label}");
        assert_eq!(page["canvasScope"], "page", "{label}");
    }
}

fn glyph_canvas() -> serde_json::Value {
    // The glyph page at its 300 DPI: 880 x 600 pixels.
    serde_json::json!({"widthPoints": 211.2, "heightPoints": 144.0, "widthPx": 880, "heightPx": 600})
}

/// A colored photo beside four text rules: a mixed page with a picture zone,
/// which a final render publishes as separable layers.
fn mixed_page() -> (Vec<u8>, serde_json::Value, serde_json::Value) {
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
    let options = options(serde_json::json!({
        "outputMode": "mixed", "layout": "force-single", "normalizeIllumination": false,
        "cropContent": true, "matchPageSize": true, "pageAlignment": "center",
        "margins": {"leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0},
        "automaticContentBoxes": {"full": {"xNormalized": 0.0, "yNormalized": 10.0 / 120.0, "widthNormalized": 170.0 / 180.0,
            "heightNormalized": 100.0 / 120.0, "rotationDegrees": 0}},
        "dpi": 600, "sourceDpi": 300,
        "manualZones": {"picture": [{"polygon": {"points": [
            {"xNormalized": 0.5, "yNormalized": 0.15}, {"xNormalized": 0.96, "yNormalized": 0.15}, {"xNormalized": 0.96, "yNormalized": 0.85}, {"xNormalized": 0.5, "yNormalized": 0.85}
        ], "rotationDegrees": 0}, "layer": "painter2"}], "fill": []},
    }));
    let canvas = serde_json::json!({"widthPoints": 21.6, "heightPoints": 14.4, "widthPx": 180, "heightPx": 120});
    (encode_rgb(&image).unwrap(), options, canvas)
}

struct FinalCase {
    label: &'static str,
    input: Vec<u8>,
    options: serde_json::Value,
    canvas: serde_json::Value,
    background_extension: &'static str,
    outputs: usize,
}

fn final_cases() -> Vec<FinalCase> {
    let glyph = fixture(GLYPH_FIXTURE);
    let glyph_options = |overrides: serde_json::Value| {
        let mut options = ocr_options(false);
        options["ocrMode"] = false.into();
        for (key, value) in overrides.as_object().unwrap() {
            options[key] = value.clone();
        }
        options
    };
    let (mixed, mixed_options, mixed_canvas) = mixed_page();
    let spread = half_size(SPREAD_FIXTURES[0]);
    // The spread at half size is 600 x 435 pixels at 75 DPI; a leaf is half.
    let spread_canvas = serde_json::json!({"widthPoints": 288.0, "heightPoints": 417.6, "widthPx": 300, "heightPx": 435});
    let spread_options = |mode: &str| {
        let mut options = glyph_options(serde_json::json!({
            "dpi": 75, "sourceDpi": 75, "requestedRenderDpi": 75,
            "layout": "force-two-page", "outputMode": mode,
        }));
        options["margins"] =
            serde_json::json!({"leftMm": 2, "topMm": 2, "rightMm": 2, "bottomMm": 2});
        options
    };
    vec![
        FinalCase {
            label: "bw page on a matched canvas",
            input: glyph.clone(),
            options: glyph_options(serde_json::json!({})),
            canvas: glyph_canvas(),
            background_extension: "ppm",
            outputs: 1,
        },
        FinalCase {
            label: "grayscale page with a gray PGM background destination",
            input: glyph.clone(),
            options: glyph_options(serde_json::json!({"outputMode": "grayscale"})),
            canvas: glyph_canvas(),
            background_extension: "pgm",
            outputs: 1,
        },
        FinalCase {
            label: "color page, unmatched",
            input: glyph,
            options: glyph_options(
                serde_json::json!({"outputMode": "color", "matchPageSize": false}),
            ),
            canvas: glyph_canvas(),
            background_extension: "png",
            outputs: 1,
        },
        FinalCase {
            label: "mixed page with separable layers",
            input: mixed.clone(),
            options: mixed_options.clone(),
            canvas: mixed_canvas.clone(),
            background_extension: "ppm",
            outputs: 1,
        },
        FinalCase {
            label: "mixed page with a PNG background",
            input: mixed,
            options: mixed_options,
            canvas: mixed_canvas,
            background_extension: "png",
            outputs: 1,
        },
        FinalCase {
            label: "bw spread on a matched canvas",
            input: spread.clone(),
            options: spread_options("bw"),
            canvas: spread_canvas.clone(),
            background_extension: "ppm",
            outputs: 2,
        },
        FinalCase {
            label: "mixed spread materialized on the canvas",
            input: spread,
            options: spread_options("mixed"),
            canvas: spread_canvas,
            background_extension: "ppm",
            outputs: 2,
        },
    ]
}

#[test]
fn final_render_returns_planes_for_every_resolved_output() {
    for case in final_cases() {
        let request = serde_json::json!({
            "options": case.options, "sourcePageIndex": 0, "canvasScope": "document",
            "renderMode": "final", "documentCanvas": case.canvas,
            "outputs": [output_planes(case.background_extension), output_planes(case.background_extension)],
        });
        let result = run(&frame(
            OP_RENDER_PAGE,
            PLANES_ENCODED,
            &request,
            &[(ATTACHMENT_INPUT, &case.input)],
        ));
        let metadata: serde_json::Value = serde_json::from_slice(&result.page).unwrap();
        assert_eq!(metadata["outputCount"], case.outputs, "{}", case.label);
        assert_eq!(result.outputs.len(), case.outputs, "{}", case.label);
        for output in &result.outputs {
            assert!(!output.planes.is_empty(), "{}", case.label);
            assert!(
                output.planes.iter().all(|plane| !plane.data.is_empty()),
                "{}",
                case.label
            );
        }
    }
}

#[test]
fn final_layered_render_publishes_the_layers_instead_of_the_composite() {
    let (input, options, canvas) = mixed_page();
    let result = run(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &serde_json::json!({
            "options": options, "sourcePageIndex": 0, "canvasScope": "document",
            "renderMode": "final", "documentCanvas": canvas,
            "outputs": [output_planes("ppm")],
        }),
        &[(ATTACHMENT_INPUT, &input)],
    ));
    let output = &result.outputs[0];
    let metadata: serde_json::Value = serde_json::from_slice(&output.metadata).unwrap();
    assert_eq!(metadata["layeredWritten"], true);
    assert!(output.plane(PLANE_ROLE_BACKGROUND).unwrap().encoding == PLANE_ENCODING_PPM);
    assert!(output.plane(PLANE_ROLE_FOREGROUND_MASK).unwrap().encoding == PLANE_ENCODING_PBM);
    assert!(output.plane(PLANE_ROLE_COMPOSITE).is_none());
}

#[test]
fn raw_planes_carry_the_encoded_planes_pixels() {
    let input = fixture(GLYPH_FIXTURE);
    let mut bw = ocr_options(false);
    bw["ocrMode"] = false.into();
    for (request, role) in [
        (
            preview_request(options(
                serde_json::json!({"outputMode": "color", "layout": "force-single", "matchPageSize": false}),
            )),
            PLANE_ROLE_COMPOSITE,
        ),
        (
            serde_json::json!({
                "options": bw, "sourcePageIndex": 0, "canvasScope": "document",
                "renderMode": "final", "documentCanvas": glyph_canvas(),
                "outputs": [{"bilevel": true}],
            }),
            PLANE_ROLE_BILEVEL,
        ),
    ] {
        let attachments = [(ATTACHMENT_INPUT, input.as_slice())];
        let encoded = run(&frame(
            OP_RENDER_PAGE,
            PLANES_ENCODED,
            &request,
            &attachments,
        ));
        let raw = run(&frame(OP_RENDER_PAGE, PLANES_RAW, &request, &attachments));
        let (encoded, raw) = (
            encoded.outputs[0].plane(role).unwrap(),
            raw.outputs[0].plane(role).unwrap(),
        );
        assert_eq!(raw.encoding, PLANE_ENCODING_RAW);
        assert_eq!(
            (raw.kind, raw.width, raw.height),
            (encoded.kind, encoded.width, encoded.height)
        );
        match raw.kind {
            PLANE_KIND_RGB8 => {
                let decoded =
                    raster::decode_image_bytes(&encoded.data, u64::MAX, u32::MAX).unwrap();
                assert_eq!(decoded.rgb.data(), raw.data.as_slice());
            }
            PLANE_KIND_BILEVEL1 => {
                let rows = (raw.width as usize).div_ceil(8) * raw.height as usize;
                assert_eq!(raw.data.len(), rows);
                assert_eq!(
                    &encoded.data[encoded.data.len() - rows..],
                    raw.data.as_slice()
                );
            }
            kind => panic!("unexpected plane kind {kind}"),
        }
    }
}

#[test]
fn preview_on_a_document_canvas_records_source_placement() {
    let input = fixture(GLYPH_FIXTURE);
    let mut options = ocr_options(false);
    options["ocrMode"] = false.into();
    let pdf_page = serde_json::json!({"xPoints": 0.0, "yPoints": 0.0, "widthPoints": 211.2,
        "heightPoints": 144.0, "rotation": 0, "sourceDpi": 300.0});
    let result = run(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &serde_json::json!({
            "options": options, "sourcePageIndex": 0, "canvasScope": "page",
            "renderMode": "preview", "documentCanvas": glyph_canvas(), "pdfPage": pdf_page,
            "outputs": [{}],
        }),
        &[(ATTACHMENT_INPUT, &input)],
    ));
    let metadata: serde_json::Value = serde_json::from_slice(&result.outputs[0].metadata).unwrap();
    assert_eq!(
        metadata["uniformCanvas"], true,
        "the document canvas was applied"
    );
    assert!(
        metadata["sourcePdfPlacement"].is_object(),
        "source preservation was recorded"
    );
}

#[test]
fn detail_render_uses_the_base_preview() {
    let source = fixture(GLYPH_FIXTURE);
    let options = options(serde_json::json!({
        "outputMode": "grayscale", "layout": "force-single", "matchPageSize": false,
        "dpi": 300, "sourceDpi": 300, "requestedRenderDpi": 300,
    }));
    let base = run(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &preview_request(options.clone()),
        &[(ATTACHMENT_INPUT, &source)],
    ));
    let base = &base.outputs[0];
    let decoded = raster::decode_image_bytes(&source, u64::MAX, u32::MAX).unwrap();
    let (x, y, width, height) = (100usize, 80usize, 300usize, 200usize);
    let mut crop = GrayImage::new(width, height, 255);
    for row in 0..height {
        for column in 0..width {
            crop.set(column, row, decoded.gray.get(x + column, y + row));
        }
    }
    let crop = encode_gray(&crop).unwrap();
    let geometry = serde_json::json!({
        "sourceCrop": {"xPx": x, "yPx": y, "widthPx": width, "heightPx": height},
        "fullSourceWidthPx": decoded.gray.width(), "fullSourceHeightPx": decoded.gray.height(),
        "scale": 1.0,
        "renderRegion": {"xPx": 140, "yPx": 100, "widthPx": 200, "heightPx": 150},
        "sampledRegion": {"xPx": x, "yPx": y, "widthPx": width, "heightPx": height},
    });
    let base_metadata = &base.metadata;
    let base_cleaned = &base.plane(PLANE_ROLE_COMPOSITE).unwrap().data;
    let mut request = preview_request(options);
    request["detailRenderPlan"] = geometry;
    let result = run(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &request,
        &[
            (ATTACHMENT_INPUT, &crop),
            (ATTACHMENT_DETAIL_BASE_METADATA, base_metadata),
            (ATTACHMENT_DETAIL_BASE_SOURCE, &source),
            (ATTACHMENT_DETAIL_BASE_CLEANED, base_cleaned),
        ],
    ));
    assert_eq!(result.outputs.len(), 1);
    let plane = result.outputs[0].plane(PLANE_ROLE_COMPOSITE).unwrap();
    assert_eq!(plane.encoding, PLANE_ENCODING_PNG);
    assert!(plane.width > 0 && plane.height > 0);
}

/// Twelve producer MRC pages: enough body text for a document ink prior. The
/// first page's selection is thinner than the rest, so the prior restores it.
#[test]
fn analyze_returns_a_page_and_reconciliation_candidate() {
    let input = fixture(GLYPH_FIXTURE);
    let options = options(serde_json::json!({"outputMode": "auto"}));
    let result = run(&frame(
        OP_ANALYZE_PAGE,
        PLANES_RAW,
        &serde_json::json!({"options": options, "sourcePageIndex": 0, "canvasScope": "page"}),
        &[(ATTACHMENT_INPUT, &input)],
    ));
    assert!(result.outputs.is_empty());
    let details: serde_json::Value = serde_json::from_slice(&result.details).unwrap();
    assert!(details["reconciliation"]["tier1Verdict"].is_string());
    assert!(details["reconciliation"]["rotatedWidth"].as_u64().unwrap() > 0);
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
    let options = options(serde_json::json!({"dpi": 75, "sourceDpi": 75, "outputMode": "auto"}));
    let pdf_page = serde_json::json!({"xPoints": 0.0, "yPoints": 0.0, "widthPoints": 576.0,
        "heightPoints": 417.6, "rotation": 0, "sourceDpi": 75.0});
    let canvas = serde_json::json!({"widthPoints": 288.0, "heightPoints": 417.6, "widthPx": 300, "heightPx": 435});
    for (label, render_mode, lossless) in
        [("page plan", "preview", false), ("lossless", "final", true)]
    {
        let canvas_scope = if lossless { "document" } else { "page" };
        let analyze = |index: usize, prior: Option<&serde_json::Value>| {
            let mut request = serde_json::json!({"options": options, "sourcePageIndex": index,
                "canvasScope": canvas_scope});
            if let Some(prior) = prior {
                request["documentPrior"] = prior.clone();
            }
            run(&frame(
                OP_ANALYZE_PAGE,
                PLANES_RAW,
                &request,
                &[(ATTACHMENT_INPUT, &pages[index])],
            ))
        };
        let mut plan_request = serde_json::json!({
            "renderMode": render_mode,
            "pages": (0..pages.len()).map(|index| {
                let mut page = serde_json::json!({"options": options, "sourcePageIndex": index});
                if lossless {
                    page["pdfPage"] = pdf_page.clone();
                }
                page
            }).collect::<Vec<_>>(),
            "analyses": [],
        });
        if lossless {
            plan_request["documentCanvas"] = canvas.clone();
        }
        let finished = loop {
            let plan = run(&frame(OP_PLAN_ANALYSIS, PLANES_RAW, &plan_request, &[]));
            let plan: serde_json::Value = serde_json::from_slice(&plan.details).unwrap();
            if plan["kind"] == "finished" {
                break plan["pages"].as_array().unwrap().clone();
            }
            for job in plan["jobs"].as_array().unwrap() {
                assert_eq!(job["view"], "primary", "{label}");
                let index = job["index"].as_u64().unwrap() as usize;
                let analysis = analyze(index, job.get("documentPrior"));
                let details: serde_json::Value = serde_json::from_slice(&analysis.details).unwrap();
                plan_request["analyses"]
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!({
                        "job": job,
                        "pageMetadataJson": String::from_utf8(analysis.page).unwrap(),
                        "reconciliation": details["reconciliation"],
                    }));
            }
        };
        assert_eq!(finished.len(), pages.len(), "{label}");
        for page in finished {
            let metadata: serde_json::Value = serde_json::from_str(page.as_str().unwrap()).unwrap();
            assert_eq!(metadata["canvasScope"], canvas_scope, "{label}");
        }
    }
}

#[path = "../tests/support/cohort_sheets.rs"]
mod cohort_sheets;

/// Drives a preview document plan through the browser entry the way the
/// browser host does, and returns every finished page's metadata JSON.
fn plan_document_through_wasm(pages: &[Vec<u8>], options: &serde_json::Value) -> Vec<String> {
    let mut plan_request = serde_json::json!({
        "renderMode": "preview",
        "pages": (0..pages.len())
            .map(|index| serde_json::json!({"options": options, "sourcePageIndex": index}))
            .collect::<Vec<_>>(),
        "analyses": [],
    });
    loop {
        let plan = run(&frame(OP_PLAN_ANALYSIS, PLANES_RAW, &plan_request, &[]));
        let plan: serde_json::Value = serde_json::from_slice(&plan.details).unwrap();
        if plan["kind"] == "finished" {
            return plan["pages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|page| page.as_str().unwrap().to_owned())
                .collect();
        }
        for job in plan["jobs"].as_array().unwrap() {
            let index = job["index"].as_u64().unwrap() as usize;
            let mut request = serde_json::json!({"options": options, "sourcePageIndex": index,
                "canvasScope": "page"});
            if let Some(prior) = job.get("documentPrior") {
                request["documentPrior"] = prior.clone();
            }
            let analysis = run(&frame(
                OP_ANALYZE_PAGE,
                PLANES_RAW,
                &request,
                &[(ATTACHMENT_INPUT, &pages[index])],
            ));
            let details: serde_json::Value = serde_json::from_slice(&analysis.details).unwrap();
            plan_request["analyses"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({
                    "job": job,
                    "pageMetadataJson": String::from_utf8(analysis.page).unwrap(),
                    "reconciliation": details["reconciliation"],
                }));
        }
    }
}

#[test]
fn cohort_backed_cuts_keep_honest_fallbacks() {
    let options = options(serde_json::json!({"dpi": cohort_sheets::DPI}));
    let pages = cohort_sheets::cohort()
        .into_iter()
        .map(|(_, sheet)| encode_gray(&cohort_sheets::render(sheet)).unwrap())
        .collect::<Vec<_>>();
    let finished = plan_document_through_wasm(&pages, &options);
    let mut bases = Vec::new();
    for (index, page) in finished.iter().enumerate() {
        let metadata: serde_json::Value = serde_json::from_str(page).unwrap();
        bases.push(metadata["layoutDecisionBasis"].as_str().unwrap().to_owned());
        assert!(metadata["firstPassConfidence"].is_f64(), "page {index}");
    }
    // Both hosts recover the abstaining sheets through the cohort and keep the
    // blank sheet's honest fallback with its conflict.
    assert!(
        bases
            .iter()
            .filter(|basis| *basis == "cohort-reconciled")
            .count()
            >= 4,
        "{bases:?}"
    );
    let blank: serde_json::Value = serde_json::from_str(&finished[13]).unwrap();
    assert_eq!(blank["layoutDecisionBasis"], "abstention-fallback");
    assert_eq!(blank["cohortConflict"]["reason"], "ambiguous-layout");
    assert!(blank["documentPrior"]["cutterCorridor"]["expectedRatio"].is_f64());
}

#[test]
fn a_plan_refuses_an_analysis_whose_reconciliation_inputs_belong_to_another_page() {
    let input = fixture(GLYPH_FIXTURE);
    let options = options(serde_json::json!({}));
    let analysis = run(&frame(
        OP_ANALYZE_PAGE,
        PLANES_RAW,
        &serde_json::json!({"options": options, "sourcePageIndex": 0, "canvasScope": "page"}),
        &[(ATTACHMENT_INPUT, &input)],
    ));
    let mut candidate = serde_json::from_slice::<serde_json::Value>(&analysis.details).unwrap()
        ["reconciliation"]
        .clone();
    candidate["excluded"] = (!candidate["excluded"].as_bool().unwrap()).into();
    let request = serde_json::json!({
        "renderMode": "preview",
        "pages": [{"options": options, "sourcePageIndex": 0}],
        "analyses": [{
            "job": {"index": 0, "view": "primary", "rerun": false},
            "pageMetadataJson": String::from_utf8(analysis.page).unwrap(),
            "reconciliation": candidate,
        }],
    });
    let message = error_of(&frame(OP_PLAN_ANALYSIS, PLANES_RAW, &request, &[])).message;
    assert!(message.contains("does not belong"), "{message}");
}

#[test]
fn the_input_can_be_its_own_analysis_plane() {
    let input = fixture(GLYPH_FIXTURE);
    let mut request = preview_request(options(serde_json::json!({"matchPageSize": false})));
    request["analysisDpi"] = serde_json::json!(300);
    let separate = run_request(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &request,
        &[(ATTACHMENT_INPUT, &input), (ATTACHMENT_ANALYSIS, &input)],
    ))
    .unwrap();
    request["analysisIsInput"] = serde_json::Value::Bool(true);
    let shared = run_request(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &request,
        &[(ATTACHMENT_INPUT, &input)],
    ))
    .unwrap();
    assert!(separate == shared);
}

fn error_of(request: &[u8]) -> NativeError {
    let error = run_request(request).unwrap_err();
    let error = error.downcast_ref::<NativeError>().expect("a native error");
    NativeError::new(error.code, error.message.clone())
}

#[test]
fn rejects_malformed_frames_and_requests() {
    let input = fixture(GLYPH_FIXTURE);
    let request = preview_request(options(serde_json::json!({"matchPageSize": false})));
    let attachments = [(ATTACHMENT_INPUT, input.as_slice())];
    let valid = frame(OP_RENDER_PAGE, PLANES_ENCODED, &request, &attachments);

    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert!(error_of(&bad_magic).message.contains("magic"));
    let mut bad_version = valid.clone();
    bad_version[4] = 9;
    assert!(error_of(&bad_version).message.contains("version"));
    let mut trailing = valid.clone();
    trailing.push(0);
    assert!(error_of(&trailing).message.contains("Trailing"));
    assert!(error_of(&valid[..valid.len() - 1])
        .message
        .contains("Truncated"));
    assert!(error_of(&frame(99, PLANES_ENCODED, &request, &attachments))
        .message
        .contains("operation"));
    assert!(error_of(&frame(OP_RENDER_PAGE, 7, &request, &attachments))
        .message
        .contains("plane encoding"));
    assert!(
        error_of(&frame(OP_RENDER_PAGE, PLANES_ENCODED, &request, &[]))
            .message
            .contains("no input raster")
    );
    assert!(error_of(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &request,
        &[(ATTACHMENT_INPUT, &input), (ATTACHMENT_ANALYSIS, &input)]
    ))
    .message
    .contains("analysisDpi"));
    assert!(error_of(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &request,
        &[(ATTACHMENT_INPUT, &input), (ATTACHMENT_INPUT, &input)]
    ))
    .message
    .contains("repeats"));
    assert!(error_of(&frame(
        OP_ANALYZE_PAGE,
        PLANES_RAW,
        &request,
        &[
            (ATTACHMENT_INPUT, &input),
            (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &input)
        ]
    ))
    .message
    .contains("takes no attachment"));
    assert!(error_of(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &request,
        &[
            (ATTACHMENT_INPUT, &input),
            (ATTACHMENT_DETAIL_BASE_SOURCE, &input)
        ]
    ))
    .message
    .contains("detailRenderPlan"));
    assert!(error_of(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &request,
        &[(ATTACHMENT_INPUT, &input), (42, &input)]
    ))
    .message
    .contains("role"));
    assert!(error_of(&frame(
        OP_ANALYZE_PAGE,
        PLANES_ENCODED,
        &request,
        &attachments
    ))
    .message
    .contains("plane encoding"));

    let mut unknown_field = request.clone();
    unknown_field["outputPath"] = serde_json::json!("/tmp/out.png");
    assert_eq!(
        error_of(&frame(
            OP_RENDER_PAGE,
            PLANES_ENCODED,
            &unknown_field,
            &attachments
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
    let mut matched_without_canvas = request.clone();
    matched_without_canvas["options"]["matchPageSize"] = true.into();
    assert!(error_of(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &matched_without_canvas,
        &attachments
    ))
    .message
    .contains("documentCanvas"));
    let mut few_destinations = request.clone();
    few_destinations["options"]["layout"] = "force-two-page".into();
    few_destinations["outputs"] = serde_json::json!([{}]);
    assert!(error_of(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &few_destinations,
        &attachments
    ))
    .message
    .contains("output destinations"));
    let oversized = preview_request(options(serde_json::json!({"maxPixels": u64::MAX})));
    assert_eq!(
        error_of(&frame(
            OP_RENDER_PAGE,
            PLANES_ENCODED,
            &oversized,
            &attachments
        ))
        .code,
        NativeErrorCode::TooLarge
    );
    let mut long_json = REQUEST_MAGIC.to_vec();
    for value in [
        REQUEST_VERSION,
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        (MAX_REQUEST_JSON_BYTES + 1) as u32,
        0,
    ] {
        long_json.extend_from_slice(&value.to_le_bytes());
    }
    assert_eq!(error_of(&long_json).code, NativeErrorCode::TooLarge);
    assert!(error_of(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &request,
        &[(ATTACHMENT_INPUT, b"not an image")]
    ))
    .message
    .contains("Unable to read scan-cleanup raster for page 1"));
    assert!(error_of(&frame(
        OP_PLAN_ANALYSIS,
        PLANES_RAW,
        &serde_json::json!({"renderMode": "preview", "pages": [{"options": options(serde_json::json!({})),
            "sourcePageIndex": 0, "documentPrior": {"dominantLayout": "two-page-spread",
                "cutterRatioMedian": 2.0, "clusterDims": {"widthPx": 10.0, "heightPx": 10.0},
                "agreementStrength": 0.5}}]}),
        &[]
    ))
    .code
    .eq(&NativeErrorCode::InvalidRequest));
    assert!(error_of(&frame(
        OP_PLAN_ANALYSIS,
        PLANES_RAW,
        &serde_json::json!({"renderMode": "preview", "pages": [],
            "analyses": [{"job": {"index": 0, "view": "primary", "rerun": false}}]}),
        &[]
    ))
    .message
    .contains("outside the document"));
}

#[test]
fn exports_check_the_live_request_allocation() {
    assert_eq!(
        evb_wasm_request_allocation_abi_version(),
        WASM_REQUEST_ALLOCATION_ABI_VERSION
    );
    let input = fixture(GLYPH_FIXTURE);
    let request = frame(
        OP_ANALYZE_PAGE,
        PLANES_RAW,
        &serde_json::json!({"options": options(serde_json::json!({})), "sourcePageIndex": 0, "canvasScope": "page"}),
        &[(ATTACHMENT_INPUT, &input)],
    );
    unsafe {
        assert_eq!(evb_scan_cleanup_run(request.as_ptr(), request.len()), -1);
        let error =
            std::slice::from_raw_parts(evb_scan_cleanup_error_ptr(), evb_scan_cleanup_error_len());
        assert!(String::from_utf8_lossy(error).contains("does not match the live allocation"));

        let pointer = evb_scan_cleanup_alloc(request.len());
        assert!(!pointer.is_null());
        std::ptr::copy_nonoverlapping(request.as_ptr(), pointer, request.len());
        assert_eq!(evb_scan_cleanup_run(pointer, request.len()), 0);
        assert_eq!(evb_scan_cleanup_error_len(), 0);
        let output = std::slice::from_raw_parts(
            evb_scan_cleanup_output_ptr(),
            evb_scan_cleanup_output_len(),
        );
        let result = decode_result(output);
        assert!(
            serde_json::from_slice::<serde_json::Value>(&result.page).unwrap()
                ["layoutClassification"]
                .is_string()
        );
        evb_scan_cleanup_free(pointer, request.len());
    }
}

fn generated() -> String {
    use std::fmt::Write;
    let mut output = String::from(
        "// Generated from the evb-scan-cleanup Rust WASM entry; do not edit.\n\
         // Regenerate with `EVB_UPDATE_GENERATED=1 cargo test --manifest-path native/Cargo.toml -p evb-scan-cleanup generated_wasm_typescript`.\n\
         // Numeric frame fields are little-endian u32 values.\n\n",
    );
    writeln!(
        output,
        "export const SCAN_CLEANUP_WASM_REQUEST_MAGIC = '{}';",
        std::str::from_utf8(REQUEST_MAGIC).unwrap()
    )
    .unwrap();
    for (name, value) in [
        ("REQUEST_VERSION", REQUEST_VERSION as usize),
        ("OP_RENDER_PAGE", OP_RENDER_PAGE as usize),
        ("OP_ANALYZE_PAGE", OP_ANALYZE_PAGE as usize),
        ("OP_PLAN_ANALYSIS", OP_PLAN_ANALYSIS as usize),
        ("OP_SAMPLE_INK", OP_SAMPLE_INK as usize),
        ("OP_REDUCE_INK_PRIOR", OP_REDUCE_INK_PRIOR as usize),
        ("OP_ANALYZE_OCR_LAYOUT", OP_ANALYZE_OCR_LAYOUT as usize),
        ("OP_ANALYZE_TABLE_GRID", OP_ANALYZE_TABLE_GRID as usize),
        ("OP_DETECT_ORIENTATION", OP_DETECT_ORIENTATION as usize),
        ("PLANES_RAW", PLANES_RAW as usize),
        ("PLANES_ENCODED", PLANES_ENCODED as usize),
        ("ATTACHMENT_INPUT", ATTACHMENT_INPUT as usize),
        ("ATTACHMENT_ANALYSIS", ATTACHMENT_ANALYSIS as usize),
        (
            "ATTACHMENT_TRUSTED_FOREGROUND_SELECTION",
            ATTACHMENT_TRUSTED_FOREGROUND_SELECTION as usize,
        ),
        (
            "ATTACHMENT_TRUSTED_MRC_BACKGROUND",
            ATTACHMENT_TRUSTED_MRC_BACKGROUND as usize,
        ),
        (
            "ATTACHMENT_DETAIL_BASE_METADATA",
            ATTACHMENT_DETAIL_BASE_METADATA as usize,
        ),
        (
            "ATTACHMENT_DETAIL_BASE_SOURCE",
            ATTACHMENT_DETAIL_BASE_SOURCE as usize,
        ),
        (
            "ATTACHMENT_DETAIL_BASE_CLEANED",
            ATTACHMENT_DETAIL_BASE_CLEANED as usize,
        ),
        ("PLANE_ROLE_COMPOSITE", PLANE_ROLE_COMPOSITE as usize),
        ("PLANE_ROLE_BILEVEL", PLANE_ROLE_BILEVEL as usize),
        ("PLANE_ROLE_BACKGROUND", PLANE_ROLE_BACKGROUND as usize),
        (
            "PLANE_ROLE_FOREGROUND_MASK",
            PLANE_ROLE_FOREGROUND_MASK as usize,
        ),
        (
            "PLANE_ROLE_FOREGROUND_ALPHA",
            PLANE_ROLE_FOREGROUND_ALPHA as usize,
        ),
        ("PLANE_ROLE_PICTURE_MASK", PLANE_ROLE_PICTURE_MASK as usize),
        (
            "PLANE_ROLE_TONE_PRESERVATION_ALPHA",
            PLANE_ROLE_TONE_PRESERVATION_ALPHA as usize,
        ),
        ("PLANE_KIND_GRAY8", PLANE_KIND_GRAY8 as usize),
        ("PLANE_KIND_RGB8", PLANE_KIND_RGB8 as usize),
        ("PLANE_KIND_BILEVEL1", PLANE_KIND_BILEVEL1 as usize),
        ("PLANE_ENCODING_RAW", PLANE_ENCODING_RAW as usize),
        ("PLANE_ENCODING_PNG", PLANE_ENCODING_PNG as usize),
        ("PLANE_ENCODING_PBM", PLANE_ENCODING_PBM as usize),
        ("PLANE_ENCODING_PPM", PLANE_ENCODING_PPM as usize),
        ("PLANE_ENCODING_PGM", PLANE_ENCODING_PGM as usize),
        ("REQUEST_HEADER_BYTES", REQUEST_HEADER_BYTES),
        ("ATTACHMENT_HEADER_BYTES", ATTACHMENT_HEADER_BYTES),
        ("RESULT_HEADER_BYTES", RESULT_HEADER_BYTES),
        ("OUTPUT_HEADER_BYTES", OUTPUT_HEADER_BYTES),
        ("PLANE_HEADER_BYTES", PLANE_HEADER_BYTES),
        ("MAX_REQUEST_JSON_BYTES", MAX_REQUEST_JSON_BYTES),
        ("MAX_REQUEST_BYTES", MAX_REQUEST_BYTES),
        ("MAX_OUTPUT_BYTES", MAX_OUTPUT_BYTES),
        ("MAX_DETAIL_METADATA_BYTES", MAX_DETAIL_METADATA_BYTES),
        ("MAX_INK_PRIOR_SAMPLES", MAX_INK_PRIOR_SAMPLES),
        ("SUB_PAGE_STAGE_DECODE", SUB_PAGE_STAGE_DECODE as usize),
        (
            "SUB_PAGE_STAGE_BACKGROUND",
            SUB_PAGE_STAGE_BACKGROUND as usize,
        ),
        ("SUB_PAGE_STAGE_ANALYZE", SUB_PAGE_STAGE_ANALYZE as usize),
        ("SUB_PAGE_STAGE_DESKEW", SUB_PAGE_STAGE_DESKEW as usize),
        ("SUB_PAGE_STAGE_RENDER", SUB_PAGE_STAGE_RENDER as usize),
        ("SUB_PAGE_STAGE_ENCODE", SUB_PAGE_STAGE_ENCODE as usize),
    ] {
        writeln!(output, "export const SCAN_CLEANUP_WASM_{name} = {value};").unwrap();
    }
    output
}

#[test]
fn generated_wasm_typescript_is_current() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/contracts/scan-cleanup/browserScanCleanupWasm.generated.ts");
    let current = generated();
    if std::env::var_os("EVB_UPDATE_GENERATED").is_some() {
        fs::write(&path, current).unwrap();
        return;
    }
    let checked_in = fs::read_to_string(&path).unwrap_or_default();
    assert!(
        checked_in == current,
        "{} is stale; regenerate it with EVB_UPDATE_GENERATED=1 cargo test --manifest-path native/Cargo.toml -p evb-scan-cleanup generated_wasm_typescript",
        path.display()
    );
}

#[test]
fn raw_bilevel_packing_matches_p4_payload_across_widths_and_heights() {
    for height in 1..=4 {
        for width in 1..=65 {
            let mut image = BinaryImage::new(width, height);
            for y in 0..height {
                for x in 0..width {
                    if (x * 7 + y * 13 + width) % 5 < 2 {
                        image.set(x, y, true);
                    }
                }
            }
            let encoded = crate::io::pbm::encode_p4_bilevel(&image).unwrap();
            let payload_len = width.div_ceil(8) * height;
            let expected = &encoded[encoded.len() - payload_len..];
            let actual = pack_raw_bilevel(&image).unwrap();
            assert_eq!(
                actual.as_slice(),
                expected,
                "raw bilevel payload mismatch for {width}x{height}"
            );
            assert_eq!(actual.capacity(), payload_len);
        }
    }
    assert!(pack_raw_bilevel(&BinaryImage::new(0, 4)).is_err());
    assert!(pack_raw_bilevel(&BinaryImage::new(4, 0)).is_err());
}

#[test]
fn encode_result_preserves_wire_format_and_enforces_too_large_limits() {
    let page_json = br#"{"page":1}"#;
    let details_json = br#"{"ok":true}"#;
    let make_outputs = || {
        vec![
            FrameOutput {
                metadata_json: br#"{"out":0}"#.to_vec(),
                planes: vec![
                    FramePlane {
                        role: PLANE_ROLE_BACKGROUND,
                        kind: PLANE_KIND_RGB8,
                        encoding: PLANE_ENCODING_RAW,
                        width: 2,
                        height: 1,
                        data: vec![1, 2, 3, 4, 5, 6],
                    },
                    FramePlane {
                        role: PLANE_ROLE_FOREGROUND_MASK,
                        kind: PLANE_KIND_BILEVEL1,
                        encoding: PLANE_ENCODING_RAW,
                        width: 2,
                        height: 1,
                        data: vec![0b1000_0000],
                    },
                ],
            },
            FrameOutput {
                metadata_json: br#"{"out":1}"#.to_vec(),
                planes: vec![FramePlane {
                    role: PLANE_ROLE_COMPOSITE,
                    kind: PLANE_KIND_GRAY8,
                    encoding: PLANE_ENCODING_RAW,
                    width: 3,
                    height: 1,
                    data: vec![10, 20, 30],
                }],
            },
        ]
    };

    let encoded = encode_result(page_json, details_json, make_outputs()).unwrap();
    let decoded = decode_result(&encoded);
    assert_eq!(decoded.page, page_json);
    assert_eq!(decoded.details, details_json);
    assert_eq!(decoded.outputs.len(), 2);
    assert_eq!(decoded.outputs[0].metadata, br#"{"out":0}"#);
    assert_eq!(decoded.outputs[0].planes.len(), 2);
    let bg = &decoded.outputs[0].planes[0];
    assert_eq!(
        (bg.role, bg.kind, bg.encoding, bg.width, bg.height),
        (
            PLANE_ROLE_BACKGROUND,
            PLANE_KIND_RGB8,
            PLANE_ENCODING_RAW,
            2,
            1
        )
    );
    assert_eq!(bg.data, vec![1, 2, 3, 4, 5, 6]);
    let fg = &decoded.outputs[0].planes[1];
    assert_eq!(
        (fg.role, fg.kind, fg.encoding, fg.width, fg.height),
        (
            PLANE_ROLE_FOREGROUND_MASK,
            PLANE_KIND_BILEVEL1,
            PLANE_ENCODING_RAW,
            2,
            1
        )
    );
    assert_eq!(fg.data, vec![0b1000_0000]);
    assert_eq!(decoded.outputs[1].metadata, br#"{"out":1}"#);
    let comp = &decoded.outputs[1].planes[0];
    assert_eq!(
        (comp.role, comp.kind, comp.encoding, comp.width, comp.height),
        (
            PLANE_ROLE_COMPOSITE,
            PLANE_KIND_GRAY8,
            PLANE_ENCODING_RAW,
            3,
            1
        )
    );
    assert_eq!(comp.data, vec![10, 20, 30]);

    let exact_limit =
        encode_result_with_limit(page_json, details_json, make_outputs(), encoded.len()).unwrap();
    assert_eq!(exact_limit, encoded);

    let err = encode_result_with_limit(page_json, details_json, make_outputs(), encoded.len() - 1)
        .unwrap_err();
    let native = err.downcast_ref::<NativeError>().expect("a native error");
    assert_eq!(native.code, NativeErrorCode::TooLarge);

    #[cfg(target_pointer_width = "64")]
    {
        let mut oversized_width = make_outputs();
        oversized_width[0].planes[0].width = u32::MAX as usize + 1;
        let err = encode_result(page_json, details_json, oversized_width).unwrap_err();
        let native = err.downcast_ref::<NativeError>().expect("a native error");
        assert_eq!(native.code, NativeErrorCode::TooLarge);
    }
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
    let page_options = options(serde_json::json!({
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
    // Sample all 12 pages with OP_SAMPLE_INK (op 4), exercising JBIG2 on page 0 too.
    let sample_page = |index: usize, selection: &[u8], jbig2: bool| -> serde_json::Value {
        let mut req = serde_json::json!({
            "sourcePageIndex": index,
            "outputMode": "bw",
            "sourceHasBilevelLayer": true,
            "thickness": 0,
            "maxPixels": crate::DEFAULT_MAX_PIXELS,
            "maxDimensionPx": crate::DEFAULT_MAX_DIMENSION,
        });
        if jbig2 {
            req["trustedForegroundJbig2"] = serde_json::Value::Bool(true);
        }
        let result = run(&frame(
            OP_SAMPLE_INK,
            PLANES_RAW,
            &req,
            &[
                (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, selection),
                (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
            ],
        ));
        assert!(result.page.is_empty());
        assert!(result.outputs.is_empty());
        let details: serde_json::Value = serde_json::from_slice(&result.details).unwrap();
        details["sample"].clone()
    };

    let thin_sample = sample_page(0, &thin_mask, false);
    let thin_sample_jbig2 = sample_page(0, &thin_mask_jbig2, true);
    assert_eq!(
        thin_sample, thin_sample_jbig2,
        "JBIG2 and PNG selections must yield identical ink samples"
    );
    let mut samples = vec![thin_sample.clone()];
    for index in 1..12 {
        samples.push(sample_page(index, &median_mask, false));
    }

    // Reduce with OP_REDUCE_INK_PRIOR (op 5).
    let reduced = run(&frame(
        OP_REDUCE_INK_PRIOR,
        PLANES_RAW,
        &serde_json::json!({ "samples": samples }),
        &[],
    ));
    assert!(reduced.page.is_empty());
    assert!(reduced.outputs.is_empty());
    let reduced_details: serde_json::Value = serde_json::from_slice(&reduced.details).unwrap();
    let prior = &reduced_details["documentInkPrior"];
    assert_eq!(prior["status"], "calibrated");
    assert_eq!(prior["sampleCount"], 12);
    assert!((prior["survivalMedian"].as_f64().unwrap() - 0.525).abs() < 1e-12);

    // Render page 0 with inkConsistency (op 1).
    let render_with_ink = run(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &serde_json::json!({
            "options": page_options,
            "sourcePageIndex": 0,
            "canvasScope": "document",
            "renderMode": "final",
            "outputs": [{"bilevel": true}],
            "inkConsistency": {
                "documentInkPrior": prior,
                "sourceSample": thin_sample,
            },
        }),
        &[
            (ATTACHMENT_INPUT, &thin_raw),
            (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
            (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
        ],
    ));
    let rendered_output = &render_with_ink.outputs[0];
    let rendered_pbm = rendered_output.plane(PLANE_ROLE_BILEVEL).unwrap();
    assert_eq!(rendered_pbm.encoding, PLANE_ENCODING_PBM);

    let metadata: serde_json::Value = serde_json::from_slice(&rendered_output.metadata).unwrap();
    let diag = &metadata["inkConsistencyDiagnostics"];
    assert_eq!(diag["priorSampleCount"], 12);
    assert!((diag["priorSurvivalMedian"].as_f64().unwrap() - 0.525).abs() < 1e-12);
    assert!((diag["survivalBefore"].as_f64().unwrap() - 0.45).abs() < 1e-12);
    assert!((diag["survivalAfter"].as_f64().unwrap() - 0.52875).abs() < 1e-12);
    assert_eq!(diag["addedInkPixels"], 480);
    assert_eq!(diag["applied"], true);

    // Old-client backward compatibility: omitting inkConsistency equals status=none.
    let render_omitted = run(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &serde_json::json!({
            "options": page_options,
            "sourcePageIndex": 0,
            "canvasScope": "document",
            "renderMode": "final",
            "outputs": [{"bilevel": true}],
        }),
        &[
            (ATTACHMENT_INPUT, &thin_raw),
            (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
            (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
        ],
    ));
    let render_none = run(&frame(
        OP_RENDER_PAGE,
        PLANES_ENCODED,
        &serde_json::json!({
            "options": page_options,
            "sourcePageIndex": 0,
            "canvasScope": "document",
            "renderMode": "final",
            "outputs": [{"bilevel": true}],
            "inkConsistency": {
                "documentInkPrior": {"status": "none"},
                "sourceSample": null,
            },
        }),
        &[
            (ATTACHMENT_INPUT, &thin_raw),
            (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
            (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
        ],
    ));
    assert_eq!(
        render_omitted.outputs[0]
            .plane(PLANE_ROLE_BILEVEL)
            .unwrap()
            .data,
        render_none.outputs[0]
            .plane(PLANE_ROLE_BILEVEL)
            .unwrap()
            .data
    );
    assert_ne!(
        render_omitted.outputs[0]
            .plane(PLANE_ROLE_BILEVEL)
            .unwrap()
            .data,
        rendered_pbm.data
    );
    let omitted_meta: serde_json::Value =
        serde_json::from_slice(&render_omitted.outputs[0].metadata).unwrap();
    assert!(omitted_meta.get("inkConsistencyDiagnostics").is_none());
}

#[test]
fn sample_ink_and_reduce_ink_prior_validate_eligibility_and_reject_malformed_requests() {
    let InkCalibrationFixtureImages {
        thin_raw,
        thin_mask,
        background,
        ..
    } = ink_calibration_fixture_images();
    let full_res_bg = encode_gray(&GrayImage::new(120, 100, 250)).unwrap();
    let blank_mask = encode_gray(&GrayImage::new(120, 100, 255)).unwrap();

    let base_sample_req = |overrides: serde_json::Value| {
        let mut req = serde_json::json!({
            "sourcePageIndex": 0,
            "outputMode": "bw",
            "sourceHasBilevelLayer": true,
            "thickness": 0,
            "maxPixels": crate::DEFAULT_MAX_PIXELS,
            "maxDimensionPx": crate::DEFAULT_MAX_DIMENSION,
        });
        for (key, value) in overrides.as_object().unwrap() {
            req[key] = value.clone();
        }
        req
    };

    // Ineligible outputMode / sourceHasBilevelLayer / thickness -> null sample.
    for overrides in [
        serde_json::json!({"outputMode": "grayscale"}),
        serde_json::json!({"sourceHasBilevelLayer": false}),
        serde_json::json!({"thickness": 1}),
    ] {
        let res = run(&frame(
            OP_SAMPLE_INK,
            PLANES_RAW,
            &base_sample_req(overrides),
            &[
                (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
                (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
            ],
        ));
        let details: serde_json::Value = serde_json::from_slice(&res.details).unwrap();
        assert_eq!(details, serde_json::json!({"sample": null}));
    }

    // Incomplete selection (background_width * 2 > selection_width) -> null sample.
    let incomplete = run(&frame(
        OP_SAMPLE_INK,
        PLANES_RAW,
        &base_sample_req(serde_json::json!({})),
        &[
            (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
            (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &full_res_bg),
        ],
    ));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&incomplete.details).unwrap(),
        serde_json::json!({"sample": null})
    );

    // Blank selection -> null sample.
    let blank = run(&frame(
        OP_SAMPLE_INK,
        PLANES_RAW,
        &base_sample_req(serde_json::json!({})),
        &[
            (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &blank_mask),
            (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
        ],
    ));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&blank.details).unwrap(),
        serde_json::json!({"sample": null})
    );

    // Fewer than 12 eligible samples -> {"status": "none"}.
    let too_few = run(&frame(
        OP_REDUCE_INK_PRIOR,
        PLANES_RAW,
        &serde_json::json!({
            "samples": vec![serde_json::json!({
                "metrics": {"inkFraction": 0.16, "erosionSurvival": 0.5},
                "width": 120,
                "height": 100
            }); 11]
        }),
        &[],
    ));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&too_few.details).unwrap(),
        serde_json::json!({"documentInkPrior": {"status": "none"}})
    );

    // Attachment & plane-encoding gates on op 4 and op 5.
    assert_eq!(
        error_of(&frame(
            OP_SAMPLE_INK,
            PLANES_RAW,
            &base_sample_req(serde_json::json!({})),
            &[(ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask)],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        error_of(&frame(
            OP_SAMPLE_INK,
            PLANES_RAW,
            &base_sample_req(serde_json::json!({})),
            &[
                (ATTACHMENT_INPUT, &thin_raw),
                (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
                (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
            ],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        error_of(&frame(
            OP_SAMPLE_INK,
            PLANES_ENCODED,
            &base_sample_req(serde_json::json!({})),
            &[
                (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
                (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
            ],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
    // Guardrail ceilings on op 4.
    assert_eq!(
        error_of(&frame(
            OP_SAMPLE_INK,
            PLANES_RAW,
            &base_sample_req(serde_json::json!({"maxPixels": 0})),
            &[
                (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
                (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
            ],
        ))
        .code,
        NativeErrorCode::TooLarge
    );
    assert_eq!(
        error_of(&frame(
            OP_SAMPLE_INK,
            PLANES_RAW,
            &base_sample_req(serde_json::json!({"maxDimensionPx": 32})),
            &[
                (ATTACHMENT_TRUSTED_FOREGROUND_SELECTION, &thin_mask),
                (ATTACHMENT_TRUSTED_MRC_BACKGROUND, &background),
            ],
        ))
        .code,
        NativeErrorCode::TooLarge
    );

    // Op 5 rejects attachments, encoded planes, and out-of-range samples.
    assert_eq!(
        error_of(&frame(
            OP_REDUCE_INK_PRIOR,
            PLANES_RAW,
            &serde_json::json!({"samples": []}),
            &[(ATTACHMENT_INPUT, &thin_raw)],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        error_of(&frame(
            OP_REDUCE_INK_PRIOR,
            PLANES_ENCODED,
            &serde_json::json!({"samples": []}),
            &[],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        error_of(&frame(
            OP_REDUCE_INK_PRIOR,
            PLANES_RAW,
            &serde_json::json!({
                "samples": [{"metrics": {"inkFraction": 1.5, "erosionSurvival": 0.5}, "width": 120, "height": 100}]
            }),
            &[],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );

    // Op 1 rejects invalid inkConsistency prior or sample.
    let mut bad_render = preview_request(options(serde_json::json!({"matchPageSize": false})));
    bad_render["inkConsistency"] = serde_json::json!({
        "documentInkPrior": {
            "status": "calibrated",
            "sampleCount": 3,
            "survivalP10": 0.4,
            "survivalMedian": 0.5,
            "survivalP90": 0.6,
            "referenceWidth": 120,
            "referenceHeight": 100
        },
        "sourceSample": null
    });
    assert_eq!(
        error_of(&frame(
            OP_RENDER_PAGE,
            PLANES_ENCODED,
            &bad_render,
            &[(ATTACHMENT_INPUT, &thin_raw)],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
}

#[test]
fn analyze_ocr_layout_accepts_png_ppm_and_pgm_rasters() {
    let png_input = fixture(GLYPH_FIXTURE);
    let png_result = run(&frame(
        OP_ANALYZE_OCR_LAYOUT,
        PLANES_RAW,
        &serde_json::json!({"sourcePageIndex": 0}),
        &[(ATTACHMENT_INPUT, &png_input)],
    ));
    assert!(png_result.page.is_empty());
    assert!(png_result.outputs.is_empty());
    let parsed: evb_ml::page_layout::PageLayoutAnalysis =
        serde_json::from_slice(&png_result.details).unwrap();
    assert_eq!(parsed.grid_width, evb_ml::page_layout::LAYOUT_GRID_W);
    assert_eq!(parsed.grid_height, evb_ml::page_layout::LAYOUT_GRID_H);
    assert!(!parsed.role_grid_base64.is_empty());

    // Verify zero-copy P5 (PGM) and P6 (PPM) fast paths match byte-for-byte
    // on both uniform and patterned grayscale content.
    let mut pgm = b"P5\n200 260\n255\n".to_vec();
    let mut ppm = b"P6\n200 260\n255\n".to_vec();
    for y in 0..260usize {
        for x in 0..200usize {
            let v = if (y % 18 < 4 && (20..180).contains(&x) && x % 9 < 6)
                || (x == 100 && (30..230).contains(&y))
            {
                ((x * 7 + y * 13) % 90) as u8
            } else {
                238u8.saturating_sub(((x + y) % 12) as u8)
            };
            pgm.push(v);
            ppm.extend_from_slice(&[v, v, v]);
        }
    }
    let pgm_result = run(&frame(
        OP_ANALYZE_OCR_LAYOUT,
        PLANES_RAW,
        &serde_json::json!({}),
        &[(ATTACHMENT_INPUT, &pgm)],
    ));
    let pgm_parsed: evb_ml::page_layout::PageLayoutAnalysis =
        serde_json::from_slice(&pgm_result.details).unwrap();
    assert_eq!(pgm_parsed.grid_width, evb_ml::page_layout::LAYOUT_GRID_W);

    let ppm_result = run(&frame(
        OP_ANALYZE_OCR_LAYOUT,
        PLANES_RAW,
        &serde_json::json!({}),
        &[(ATTACHMENT_INPUT, &ppm)],
    ));
    assert_eq!(ppm_result.details, pgm_result.details);

    // Reject missing input attachment and unsupported plane encoding.
    assert_eq!(
        error_of(&frame(
            OP_ANALYZE_OCR_LAYOUT,
            PLANES_RAW,
            &serde_json::json!({}),
            &[],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
    assert_eq!(
        error_of(&frame(
            OP_ANALYZE_OCR_LAYOUT,
            PLANES_ENCODED,
            &serde_json::json!({}),
            &[(ATTACHMENT_INPUT, &pgm)],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
}

#[test]
fn analyze_table_grid_crops_zero_copy_and_decodes_spanned_cells() {
    let w = 400usize;
    let h = 400usize;
    let mut pgm = format!("P5\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            let on_h = [100, 200, 300]
                .iter()
                .any(|&ry| y.abs_diff(ry) <= 1 && (20..=380).contains(&x));
            let on_v = [133, 266]
                .iter()
                .any(|&cx| x.abs_diff(cx) <= 1 && (100..=380).contains(&y));
            pgm.push(if on_h || on_v { 20 } else { 242 });
        }
    }
    let result = run(&frame(
        OP_ANALYZE_TABLE_GRID,
        PLANES_RAW,
        &serde_json::json!({
            "sourcePageIndex": 0,
            "tableBbox": [0.0, 0.0, 1.0, 1.0],
            "words": [{"bbox": [0.1, 0.05, 0.6, 0.18]}],
        }),
        &[(ATTACHMENT_INPUT, &pgm)],
    ));
    assert!(result.page.is_empty());
    assert!(result.outputs.is_empty());
    let parsed: evb_ml::table_grid::TableGridAnalysis =
        serde_json::from_slice(&result.details).unwrap();
    assert!(parsed.rows >= 3);
    assert!(parsed.cols >= 2);
    assert!(parsed.cells.iter().any(|c| c.row == 0 && c.col_span >= 2));

    // Reject invalid tableBbox.
    assert_eq!(
        error_of(&frame(
            OP_ANALYZE_TABLE_GRID,
            PLANES_RAW,
            &serde_json::json!({"tableBbox": [0.8, 0.2, 0.3, 0.9]}),
            &[(ATTACHMENT_INPUT, &pgm)],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
}

#[test]
fn detect_orientation_accepts_p5_p6_and_png() {
    let w = 240usize;
    let h = 320usize;
    let mut pgm = format!("P5\n{w} {h}\n255\n").into_bytes();
    pgm.resize(pgm.len() + w * h, 240);
    let pgm_res = run(&frame(
        OP_DETECT_ORIENTATION,
        PLANES_RAW,
        &serde_json::json!({"sourcePageIndex": 0}),
        &[(ATTACHMENT_INPUT, &pgm)],
    ));
    assert!(pgm_res.page.is_empty());
    assert!(pgm_res.outputs.is_empty());
    let pred: evb_ml::orientation::OrientationPrediction =
        serde_json::from_slice(&pgm_res.details).unwrap();
    assert_eq!(pred.detected_degrees, 0);
    assert!(pred.has_text < evb_ml::orientation::ORIENTATION_HAS_TEXT_THRESHOLD);

    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    ppm.resize(ppm.len() + w * h * 3, 240);
    let ppm_res = run(&frame(
        OP_DETECT_ORIENTATION,
        PLANES_RAW,
        &serde_json::json!({"sourcePageIndex": 1}),
        &[(ATTACHMENT_INPUT, &ppm)],
    ));
    let ppm_pred: evb_ml::orientation::OrientationPrediction =
        serde_json::from_slice(&ppm_res.details).unwrap();
    assert_eq!(ppm_pred.detected_degrees, 0);

    // Reject unknown JSON fields.
    assert_eq!(
        error_of(&frame(
            OP_DETECT_ORIENTATION,
            PLANES_RAW,
            &serde_json::json!({"unexpected": true}),
            &[(ATTACHMENT_INPUT, &pgm)],
        ))
        .code,
        NativeErrorCode::InvalidRequest
    );
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn strip_timings(value: &mut serde_json::Value) {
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
    // 320x420 @ 300 DPI tinted chromatic paper with colorful ink and dark print.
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
    // Near-isoluminant chromatic band: luma looks very pale, chroma vetoes blankness.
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
    // Bright title bars on dark cover background.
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
    // 400x520 @ 300 DPI page with tilted text lines (~2.5 deg) and shaded paper.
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
    // Shaded paper (210) with dark border rail + text lines.
    let (w, h) = (320usize, 420usize);
    let mut gray = GrayImage::new(w, h, 212);
    // Left dark scanner rail.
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
    // Soft continuous-tone pale plate with low contrast that triggers B&W collapse.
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

    let mut picture_masked_dark_opts = ocr_options(false);
    picture_masked_dark_opts["manualZones"] = serde_json::json!({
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

    let mut matched_preview_opts = options(serde_json::json!({
        "dpi": 300,
        "sourceDpi": 300,
        "requestedRenderDpi": 300,
        "outputMode": "bw",
        "ocrMode": false,
        "layout": "force-single",
        "matchPageSize": true,
    }));
    let matched_canvas = serde_json::json!({
        "widthPoints": 67.2,
        "heightPoints": 86.4,
        "widthPx": 280,
        "heightPx": 360,
    });
    let matched_preview_req = serde_json::json!({
        "options": matched_preview_opts,
        "sourcePageIndex": 0,
        "canvasScope": "document",
        "renderMode": "preview",
        "documentCanvas": matched_canvas,
    });
    matched_preview_opts["matchPageSize"] = serde_json::json!(false);
    let final_pale_req = serde_json::json!({
        "options": matched_preview_opts,
        "sourcePageIndex": 0,
        "canvasScope": "page",
        "renderMode": "final",
        "outputs": [output_planes("pgm")],
    });

    let cases: Vec<(&str, serde_json::Value, &[u8])> = vec![
        (
            "glyph-ocr",
            preview_request(ocr_options(false)),
            &glyph_input,
        ),
        (
            "chromatic-ocr",
            preview_request(ocr_options(false)),
            &chromatic_input,
        ),
        (
            "chromatic-veto-ocr",
            preview_request(ocr_options(false)),
            &chromatic_veto_input,
        ),
        (
            "dark-cover-ocr",
            preview_request(ocr_options(false)),
            &dark_cover_input,
        ),
        (
            "dark-cover-picture-masked-ocr",
            preview_request(picture_masked_dark_opts),
            &dark_cover_input,
        ),
        (
            "deskewed-ocr",
            preview_request(ocr_options(false)),
            &deskewed_input,
        ),
        (
            "border-overshoot-ocr",
            preview_request(ocr_options(false)),
            &overshoot_input,
        ),
        (
            "blank-ocr",
            preview_request(ocr_options(false)),
            &blank_input,
        ),
        (
            "pale-collapse-ocr",
            preview_request(ocr_options(false)),
            &pale_input,
        ),
        (
            "pale-collapse-matched-preview",
            matched_preview_req,
            &pale_input,
        ),
        ("pale-collapse-final", final_pale_req, &pale_input),
    ];

    type PlaneDigest = (u32, u32, u32, u32, u32, u64);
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
                // A rescued grayscale page keeps all its samples in the composite.
                (1, 1, 0, 332, 404, 7_866_027_043_118_663_539),
            ],
        },
    ];

    for ((label, req, input), exp) in cases.into_iter().zip(expected) {
        assert_eq!(label, exp.label);
        let res = run(&frame(
            OP_RENDER_PAGE,
            PLANES_RAW,
            &req,
            &[(ATTACHMENT_INPUT, input)],
        ));
        assert_eq!(res.outputs.len(), 1, "{label}: output count");
        let mut page_json: serde_json::Value = serde_json::from_slice(&res.page).unwrap();
        strip_timings(&mut page_json);
        let page_hash = fnv1a64(&serde_json::to_vec(&page_json).unwrap());
        let out = &res.outputs[0];
        let mut meta_json: serde_json::Value = serde_json::from_slice(&out.metadata).unwrap();
        strip_timings(&mut meta_json);
        let meta_hash = fnv1a64(&serde_json::to_vec(&meta_json).unwrap());
        let plane_summary: Vec<PlaneDigest> = out
            .planes
            .iter()
            .map(|p| {
                (
                    p.role,
                    p.kind,
                    p.encoding,
                    p.width,
                    p.height,
                    fnv1a64(&p.data),
                )
            })
            .collect();
        assert_eq!(meta_json["outputMode"], exp.mode, "{label}: outputMode");
        assert_eq!(meta_json["skewApplied"], exp.skew, "{label}: skewApplied");
        assert_eq!(page_hash, exp.page, "{label}: page metadata diverged");
        assert_eq!(meta_hash, exp.meta, "{label}: output metadata diverged");
        assert_eq!(
            plane_summary.as_slice(),
            exp.planes,
            "{label}: rendered planes diverged"
        );
    }
}

fn encode_p6(rgb: &RgbImage) -> Vec<u8> {
    let mut bytes = format!("P6\n{} {}\n255\n", rgb.width(), rgb.height()).into_bytes();
    bytes.extend_from_slice(rgb.data());
    bytes
}

fn make_dark_cover_with_faint_strokes_p6() -> Vec<u8> {
    let (w, h) = (320usize, 420usize);
    let mut rgb = RgbImage::new(w, h, [22, 22, 24]);
    // Bright title glyphs + fainter subtitle strokes on a dark cover.
    for row_band in [80usize, 140, 200] {
        for glyph in 0..6 {
            let gx = 44 + glyph * 38;
            for dy in 0..22 {
                for dx in 0..22 {
                    if !(5..16).contains(&dx) || dy < 5 || (9..13).contains(&dy) {
                        rgb.set(gx + dx, row_band + dy, [228, 228, 226]);
                    }
                }
            }
        }
    }
    for row_band in [270usize, 310] {
        for glyph in 0..8 {
            let gx = 36 + glyph * 30;
            for dy in 0..14 {
                for dx in 0..16 {
                    if dx % 4 < 2 || dy < 3 {
                        rgb.set(gx + dx, row_band + dy, [118, 118, 120]);
                    }
                }
            }
        }
    }
    encode_p6(&rgb)
}

fn make_normal_text_p6() -> Vec<u8> {
    let (w, h) = (320usize, 420usize);
    let mut rgb = RgbImage::new(w, h, [242, 238, 228]);
    for line in 0..10 {
        let y0 = 36 + line * 36;
        for word in 0..5 {
            let x0 = 28 + word * 54;
            for dy in 0..14 {
                for dx in 0..34 {
                    if dx % 6 < 3 || !(3..=10).contains(&dy) {
                        rgb.set(x0 + dx, y0 + dy, [28, 30, 34]);
                    }
                }
            }
        }
    }
    encode_p6(&rgb)
}

fn plane_to_pnm(plane: &DecodedPlane) -> Vec<u8> {
    assert_eq!(plane.encoding, PLANE_ENCODING_RAW);
    let magic = match plane.kind {
        PLANE_KIND_GRAY8 => "P5",
        PLANE_KIND_RGB8 => "P6",
        other => panic!("unexpected composite plane kind: {other}"),
    };
    let mut pnm = format!("{magic}\n{} {}\n255\n", plane.width, plane.height).into_bytes();
    pnm.extend_from_slice(&plane.data);
    pnm
}

#[test]
fn render_page_fused_orientation_matches_standalone_across_ocr_modes() {
    let normal_p6 = make_normal_text_p6();
    let dark_cover_p6 = make_dark_cover_with_faint_strokes_p6();
    let glyph_png = fixture(GLYPH_FIXTURE);
    let deskewed_png = make_deskewed_text_page();

    let cases: [(&str, serde_json::Value, &[u8]); 4] = [
        ("polarity-only-p6-normal", ocr_options(true), &normal_p6),
        (
            "polarity-only-p6-dark-cover",
            ocr_options(true),
            &dark_cover_p6,
        ),
        ("clean-glyph", ocr_options(false), &glyph_png),
        ("clean-deskewed", ocr_options(false), &deskewed_png),
    ];

    for (label, opts, input) in cases {
        // Explicit detectOrientation: false keeps detailsJson empty.
        let mut disabled_req = preview_request(opts.clone());
        disabled_req["detectOrientation"] = serde_json::json!(false);
        let disabled_res = run(&frame(
            OP_RENDER_PAGE,
            PLANES_RAW,
            &disabled_req,
            &[(ATTACHMENT_INPUT, input)],
        ));
        assert!(
            disabled_res.details.is_empty(),
            "{label}: detectOrientation=false must emit empty detailsJson"
        );

        // Omitted detectOrientation also keeps detailsJson empty.
        let omitted_res = run(&frame(
            OP_RENDER_PAGE,
            PLANES_RAW,
            &preview_request(opts.clone()),
            &[(ATTACHMENT_INPUT, input)],
        ));
        assert!(
            omitted_res.details.is_empty(),
            "{label}: omitted detectOrientation must emit empty detailsJson"
        );

        // detectOrientation: true must emit identical composite pixels and byte-identical
        // OrientationPrediction JSON compared with standalone OP_DETECT_ORIENTATION.
        let mut fused_req = preview_request(opts);
        fused_req["detectOrientation"] = serde_json::json!(true);
        let fused_res = run(&frame(
            OP_RENDER_PAGE,
            PLANES_RAW,
            &fused_req,
            &[(ATTACHMENT_INPUT, input)],
        ));
        assert_eq!(
            fused_res.outputs.len(),
            1,
            "{label}: expected single output"
        );
        let composite = fused_res.outputs[0].plane(PLANE_ROLE_COMPOSITE).unwrap();
        let baseline_composite = omitted_res.outputs[0].plane(PLANE_ROLE_COMPOSITE).unwrap();
        assert_eq!(
            composite.data, baseline_composite.data,
            "{label}: fused orientation must not alter composite pixels"
        );

        let published_pnm = plane_to_pnm(composite);
        let standalone = run(&frame(
            OP_DETECT_ORIENTATION,
            PLANES_RAW,
            &serde_json::json!({"sourcePageIndex": 0}),
            &[(ATTACHMENT_INPUT, &published_pnm)],
        ));

        let expected_details = format!(
            "{{\"orientation\":{}}}",
            std::str::from_utf8(&standalone.details).unwrap()
        );
        assert_eq!(
            std::str::from_utf8(&fused_res.details).unwrap(),
            expected_details,
            "{label}: fused orientation details must match standalone byte-for-byte"
        );
    }
}

#[test]
fn detect_orientation_from_bilevel_plane_matches_p5_expansion_and_handles_empty_plane() {
    let mut binary = BinaryImage::new(240, 320);
    for line in 0..8 {
        let y0 = 40 + line * 30;
        for word in 0..4 {
            let x0 = 24 + word * 48;
            for dy in 0..10 {
                for dx in 0..28 {
                    if dx % 5 < 3 || dy < 3 {
                        binary.set(x0 + dx, y0 + dy, true);
                    }
                }
            }
        }
    }
    let from_bilevel = detect_orientation_from_plane(&PlanePixels::Bilevel(&binary))
        .expect("non-empty bilevel plane produces prediction");
    let expanded_gray = crate::bw::binary_to_gray(&binary);
    let mut pgm = format!(
        "P5\n{} {}\n255\n",
        expanded_gray.width(),
        expanded_gray.height()
    )
    .into_bytes();
    for y in 0..expanded_gray.height() {
        pgm.extend_from_slice(expanded_gray.row(y));
    }
    let standalone = run(&frame(
        OP_DETECT_ORIENTATION,
        PLANES_RAW,
        &serde_json::json!({"sourcePageIndex": 0}),
        &[(ATTACHMENT_INPUT, &pgm)],
    ));
    assert_eq!(
        serde_json::to_vec(&from_bilevel).unwrap(),
        standalone.details,
        "bilevel plane sampling must match P5 0/255 expansion byte-for-byte"
    );

    let empty = GrayImage::new(0, 0, 255);
    assert!(
        detect_orientation_from_plane(&PlanePixels::Gray(std::borrow::Cow::Borrowed(&empty)))
            .is_none()
    );
}
