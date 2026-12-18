use evb_native_support::NativeErrorEnvelope;
use evb_scan_cleanup::{
    engine::lossless_placement::PdfPageGeometry,
    ink_consistency::PageInkConsistencyContext,
    io::raster,
    job::{self, AnalysisInput, BackgroundFile, OutputPlanes, Rasters, RenderPlan},
    protocol::manifest_v3::{CanvasScope, DocumentCanvas},
    split::DocumentPrior,
    CleanupOptions,
};
use serde_json::Value;
use std::{error::Error, fs, io, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const PLANE_KEYS: [(&str, &str); 7] = [
    ("path", "outputPath"),
    ("bilevelPath", "bilevelOutputPath"),
    ("backgroundPath", "backgroundOutputPath"),
    ("foregroundMaskPath", "foregroundMaskOutputPath"),
    ("foregroundAlphaPath", "foregroundAlphaOutputPath"),
    ("pictureMask", "pictureMaskOutputPath"),
    ("tonePreservationAlpha", "tonePreservationAlphaOutputPath"),
];

fn optional_value<T: serde::de::DeserializeOwned>(value: &Value, key: &str) -> Result<Option<T>> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(item) => Ok(Some(serde_json::from_value(item.clone())?)),
    }
}

fn fixture_path<'a>(object: &'a Value, key: &str) -> &'a Path {
    Path::new(object[key].as_str().unwrap())
}

fn capture_render(fixture: &Value, page: &Value) -> Result<()> {
    let destinations = page["outputs"].as_array().unwrap();
    let input = fs::read(fixture_path(page, "inputPath"))?;
    let analysis = page["analysisInputPath"]
        .as_str()
        .map(fs::read)
        .transpose()?;
    let mask = page["trustedForegroundMaskPath"]
        .as_str()
        .map(fs::read)
        .transpose()?;
    let background = page["trustedMrcBackgroundPath"]
        .as_str()
        .map(fs::read)
        .transpose()?;
    let options: CleanupOptions = serde_json::from_value(page["options"].clone())?;
    let canvas_scope: CanvasScope = serde_json::from_value(fixture["canvasScope"].clone())?;
    let document_canvas: Option<DocumentCanvas> = optional_value(fixture, "documentCanvas")?;
    let document_prior: Option<DocumentPrior> = optional_value(page, "documentPrior")?;
    let pdf_page: Option<PdfPageGeometry> = optional_value(page, "pdfPage")?;
    let ink: Option<PageInkConsistencyContext> = optional_value(page, "inkConsistency")?;
    let outputs = destinations
        .iter()
        .map(|output| {
            let background = output["backgroundOutputPath"].as_str().map(|path| {
                match Path::new(path).extension().and_then(|ext| ext.to_str()) {
                    Some("ppm") => BackgroundFile::Ppm,
                    Some("pgm") => BackgroundFile::Pgm,
                    _ => BackgroundFile::Png,
                }
            });
            OutputPlanes {
                allow_pdf_placement: output
                    .get("allowPdfPlacement")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                bilevel: !output["bilevelOutputPath"].is_null(),
                background,
                foreground_mask: !output["foregroundMaskOutputPath"].is_null(),
                foreground_alpha: !output["foregroundAlphaOutputPath"].is_null(),
                picture_mask: !output["pictureMaskOutputPath"].is_null(),
                tone_preservation_alpha: !output["tonePreservationAlphaOutputPath"].is_null(),
                raw_composite: false,
            }
        })
        .collect::<Vec<_>>();
    let trusted_foreground_jbig2 = page["trustedForegroundMaskPath"]
        .as_str()
        .is_some_and(|path| path.ends_with(".jb2e"));
    let (page_metadata, rendered_outputs) = job::render_planes(RenderPlan {
        source_page_index: page["sourcePageIndex"].as_u64().unwrap() as usize,
        options: &options,
        rasters: Rasters {
            input: &input,
            analysis: analysis.as_deref(),
            mask: mask.as_deref(),
            background: background.as_deref(),
        },
        trusted_foreground_jbig2,
        analysis_dpi: page.get("analysisDpi").and_then(Value::as_f64),
        document_prior,
        canvas_scope,
        document_canvas,
        pdf_page,
        ink,
        final_render: fixture["renderMode"] == "final",
        outputs,
    })?;
    fs::write(
        fixture_path(page, "pageMetadataPath"),
        serde_json::to_vec(&page_metadata)?,
    )?;
    for (output, dest) in rendered_outputs.into_iter().zip(destinations) {
        fs::write(
            fixture_path(dest, "metadataPath"),
            serde_json::to_vec(&output.metadata)?,
        )?;
        for (plane_key, path_key) in PLANE_KEYS {
            if let (Some(bytes), Some(path)) =
                (output.planes.get(plane_key), dest[path_key].as_str())
            {
                fs::write(path, bytes)?;
            }
        }
    }
    Ok(())
}

fn capture_analysis(fixture: &Value, pages: &[Value]) -> Result<()> {
    let canvas_scope: CanvasScope = serde_json::from_value(fixture["canvasScope"].clone())?;
    let document_canvas: Option<DocumentCanvas> = optional_value(fixture, "documentCanvas")?;
    let preview = fixture["renderMode"] == "preview";
    let page_plan = fixture
        .get("analysisPurpose")
        .and_then(Value::as_str)
        .unwrap_or("page-plan")
        != "classification";
    let inputs = pages
        .iter()
        .map(|page| -> Result<AnalysisInput> {
            Ok(AnalysisInput {
                source_page_index: page["sourcePageIndex"].as_u64().unwrap() as usize,
                options: serde_json::from_value(page["options"].clone())?,
                document_prior: optional_value(page, "documentPrior")?,
                alternate: optional_value(page, "alternateView")?,
                pdf_page: optional_value(page, "pdfPage")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let results = job::analyze_pages(
        &inputs,
        canvas_scope,
        document_canvas,
        preview,
        page_plan,
        |index, alternate| {
            let key = if alternate {
                "alternateInputPath"
            } else {
                "inputPath"
            };
            let bytes = pages[index][key]
                .as_str()
                .map(fs::read)
                .transpose()?
                .filter(|bytes| !bytes.is_empty());
            Ok(bytes)
        },
    )?;
    for (metadata, page) in results.into_iter().zip(pages) {
        fs::write(
            fixture_path(page, "pageMetadataPath"),
            serde_json::to_vec(&metadata)?,
        )?;
    }
    Ok(())
}

/// Run a synthetic page fixture, saving requested metadata and plane bytes as
/// test evidence through the typed Rust job entry.
pub(super) fn capture_fixture(fixture: &Value) -> Result<()> {
    let pages = fixture["pages"]
        .as_array()
        .ok_or_else(|| io::Error::other("Fixture has no pages"))?;
    match fixture["operation"].as_str() {
        Some("render") => pages
            .iter()
            .try_for_each(|page| capture_render(fixture, page)),
        Some("analyze") => capture_analysis(fixture, pages),
        _ => Err("Unknown fixture operation".into()),
    }
}

pub(super) fn error_json(error: &(dyn Error + 'static)) -> Value {
    serde_json::to_value(NativeErrorEnvelope::from_error(error)).unwrap()
}

pub(super) fn calibrate_ink(pages: &mut [Value]) -> Result<()> {
    let samples = pages
        .iter()
        .map(|page| {
            let options: CleanupOptions = serde_json::from_value(page["options"].clone())?;
            let mask = fs::read(fixture_path(page, "trustedForegroundMaskPath"))?;
            let background = fs::read(fixture_path(page, "trustedMrcBackgroundPath"))?;
            let (background_width, _) = raster::decode_dimensions_bytes(
                &background,
                options.max_pixels,
                options.max_dimension,
            )?;
            let sample = job::sample(&options, &mask, background_width)?;
            assert!(sample.is_some());
            Ok(sample)
        })
        .collect::<Result<Vec<_>>>()?;
    let contexts = job::calibrate(&samples);
    let page_count = pages.len();
    assert_eq!(contexts.len(), page_count);
    for (page, context) in pages.iter_mut().zip(contexts) {
        let context = context.expect("calibrated document ink context");
        assert_eq!(context.prior.sample_count, page_count);
        page["inkConsistency"] = serde_json::to_value(context)?;
    }
    Ok(())
}

/// A saved B&W render passes through page_workflow's density reconciliation
/// before thresholding. The lower-level clean_page entry does not.
pub(super) fn render_final_bilevel(input: Vec<u8>, options: CleanupOptions) -> (Value, Vec<u8>) {
    let (_, mut outputs) = job::render_planes(RenderPlan {
        source_page_index: 0,
        options: &options,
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
        document_canvas: None,
        pdf_page: None,
        ink: None,
        final_render: true,
        outputs: vec![OutputPlanes {
            bilevel: true,
            ..OutputPlanes::default()
        }],
    })
    .unwrap();
    assert_eq!(outputs.len(), 1);
    let mut output = outputs.remove(0);
    let bits = output
        .planes
        .remove("bilevelPath")
        .expect("explicit monochrome must produce a one-bit plane");
    (output.metadata, bits)
}
