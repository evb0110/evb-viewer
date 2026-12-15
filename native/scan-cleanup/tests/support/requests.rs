use evb_native_support::NativeErrorEnvelope;
use evb_scan_cleanup::{execute_request, Attachment, PlaneEncoding, Request, RequestOperation};
use serde_json::{json, Value};
use std::{error::Error, fs, io, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Output<'a> {
    metadata: &'a [u8],
    planes: Vec<(u32, &'a [u8])>,
}

struct Response<'a> {
    page: &'a [u8],
    details: &'a [u8],
    outputs: Vec<Output<'a>>,
}

impl<'a> Response<'a> {
    fn decode(bytes: &'a [u8]) -> Self {
        fn number(bytes: &mut &[u8]) -> usize {
            let (word, tail) = bytes.split_at(4);
            *bytes = tail;
            u32::from_le_bytes(word.try_into().unwrap()) as usize
        }
        fn take<'a>(bytes: &mut &'a [u8], len: usize) -> &'a [u8] {
            let (part, tail) = bytes.split_at(len);
            *bytes = tail;
            part
        }
        let mut rest = bytes;
        let page_len = number(&mut rest);
        let details_len = number(&mut rest);
        let count = number(&mut rest);
        let page = take(&mut rest, page_len);
        let details = take(&mut rest, details_len);
        let outputs = (0..count)
            .map(|_| {
                let metadata_len = number(&mut rest);
                let plane_count = number(&mut rest);
                let metadata = take(&mut rest, metadata_len);
                let planes = (0..plane_count)
                    .map(|_| {
                        let role = number(&mut rest) as u32;
                        take(&mut rest, 16);
                        let len = number(&mut rest);
                        (role, take(&mut rest, len))
                    })
                    .collect();
                Output { metadata, planes }
            })
            .collect();
        assert!(rest.is_empty());
        Self {
            page,
            details,
            outputs,
        }
    }
}

fn request(
    operation: RequestOperation,
    encoding: PlaneEncoding,
    metadata: Value,
    data: &[(Attachment, Vec<u8>)],
) -> Result<Vec<u8>> {
    let attachments = data
        .iter()
        .map(|(role, bytes)| (*role, bytes.as_slice()))
        .collect::<Vec<_>>();
    execute_request(Request {
        operation,
        plane_encoding: encoding,
        metadata: &serde_json::to_vec(&metadata)?,
        attachments: &attachments,
    })
}

const PLANE_PATHS: [&str; 7] = [
    "outputPath",
    "bilevelOutputPath",
    "backgroundOutputPath",
    "foregroundMaskOutputPath",
    "foregroundAlphaOutputPath",
    "pictureMaskOutputPath",
    "tonePreservationAlphaOutputPath",
];

fn capture_render(fixture: &Value, page: &Value) -> Result<()> {
    let destinations = page["outputs"].as_array().unwrap();
    let mut attachments = vec![(
        Attachment::Input,
        fs::read(fixture_path(page, "inputPath"))?,
    )];
    for (role, key) in [
        (Attachment::Analysis, "analysisInputPath"),
        (Attachment::TrustedForeground, "trustedForegroundMaskPath"),
        (Attachment::TrustedBackground, "trustedMrcBackgroundPath"),
    ] {
        if let Some(path) = page[key].as_str() {
            attachments.push((role, fs::read(path)?));
        }
    }
    let planes = destinations
        .iter()
        .map(|output| {
            let background = output["backgroundOutputPath"].as_str().map(|path| {
                match Path::new(path).extension().and_then(|ext| ext.to_str()) {
                    Some("ppm") => "ppm",
                    Some("pgm") => "pgm",
                    _ => "png",
                }
            });
            let mut planes = json!({
                "bilevel": !output["bilevelOutputPath"].is_null(),
                "background": background,
                "foregroundMask": !output["foregroundMaskOutputPath"].is_null(),
                "foregroundAlpha": !output["foregroundAlphaOutputPath"].is_null(),
                "pictureMask": !output["pictureMaskOutputPath"].is_null(),
                "tonePreservationAlpha": !output["tonePreservationAlphaOutputPath"].is_null(),
            });
            if let Some(value) = output.get("allowPdfPlacement") {
                planes["allowPdfPlacement"] = value.clone();
            }
            planes
        })
        .collect::<Vec<_>>();
    let mut metadata = json!({
        "sourcePageIndex": page["sourcePageIndex"],
        "renderMode": fixture["renderMode"],
        "canvasScope": fixture["canvasScope"],
        "documentCanvas": fixture["documentCanvas"],
        "options": page["options"],
        "outputs": planes,
    });
    for key in ["documentPrior", "analysisDpi", "pdfPage", "inkConsistency"] {
        if let Some(value) = page.get(key) {
            metadata[key] = value.clone();
        }
    }
    if page["trustedForegroundMaskPath"]
        .as_str()
        .is_some_and(|path| path.ends_with(".jb2e"))
    {
        metadata["trustedForegroundJbig2"] = json!(true);
    }
    let bytes = request(
        RequestOperation::RenderPage,
        PlaneEncoding::Encoded,
        metadata,
        &attachments,
    )?;
    let response = Response::decode(&bytes);
    fs::write(fixture_path(page, "pageMetadataPath"), response.page)?;
    for (output, dest) in response.outputs.into_iter().zip(destinations) {
        fs::write(fixture_path(dest, "metadataPath"), output.metadata)?;
        for (role, bytes) in output.planes {
            if let Some(path) = dest[PLANE_PATHS[role as usize - 1]].as_str() {
                fs::write(path, bytes)?;
            }
        }
    }
    Ok(())
}

fn capture_analysis(fixture: &Value, pages: &[Value]) -> Result<()> {
    let mut plan = json!({
        "renderMode": fixture["renderMode"],
        "documentCanvas": fixture["documentCanvas"],
        "pages": pages.iter().map(|page| json!({
            "sourcePageIndex": page["sourcePageIndex"],
            "options": page["options"],
            "documentPrior": page["documentPrior"],
            "alternateView": page["alternateView"],
            "pdfPage": page["pdfPage"],
        })).collect::<Vec<_>>(),
        "analyses": [],
    });
    loop {
        let result = request(
            RequestOperation::PlanAnalysis,
            PlaneEncoding::Raw,
            plan.clone(),
            &[],
        )?;
        let result: Value = serde_json::from_slice(Response::decode(&result).details)?;
        if result["kind"] == "finished" {
            for (metadata, page) in result["pages"].as_array().unwrap().iter().zip(pages) {
                fs::write(
                    fixture_path(page, "pageMetadataPath"),
                    metadata.as_str().unwrap(),
                )?;
            }
            return Ok(());
        }
        for job in result["jobs"].as_array().unwrap() {
            let page = &pages[job["index"].as_u64().unwrap() as usize];
            let alternate = job["view"] == "alternate";
            let input_key = if alternate {
                "alternateInputPath"
            } else {
                "inputPath"
            };
            let raster = page[input_key]
                .as_str()
                .map(fs::read)
                .transpose()?
                .unwrap_or_default();
            let mut recorded = json!({"job": job});
            if !raster.is_empty() {
                let mut options = page["options"].clone();
                if alternate {
                    options = page["alternateView"]["options"].clone();
                }
                let metadata = json!({
                    "sourcePageIndex": page["sourcePageIndex"],
                    "canvasScope": fixture["canvasScope"],
                    "analysisPurpose": fixture.get("analysisPurpose").cloned().unwrap_or(json!("page-plan")),
                    "options": options,
                    "documentPrior": job["documentPrior"],
                });
                let result = request(
                    RequestOperation::AnalyzePage,
                    PlaneEncoding::Raw,
                    metadata,
                    &[(Attachment::Input, raster)],
                )?;
                let result = Response::decode(&result);
                let details: Value = serde_json::from_slice(result.details)?;
                recorded["pageMetadataJson"] = json!(std::str::from_utf8(result.page)?);
                recorded["reconciliation"] = details["reconciliation"].clone();
            }
            plan["analyses"].as_array_mut().unwrap().push(recorded);
        }
    }
}

fn fixture_path<'a>(object: &'a Value, key: &str) -> &'a Path {
    Path::new(object[key].as_str().unwrap())
}

/// Run a synthetic page fixture, saving requested metadata and plane bytes as
/// test evidence. All analysis and rendering uses the shared request entry.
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
            let options = &page["options"];
            let bytes = request(
                RequestOperation::SampleInk,
                PlaneEncoding::Raw,
                json!({
                    "sourcePageIndex": page["sourcePageIndex"],
                    "outputMode": options["outputMode"],
                    "sourceHasBilevelLayer": options["sourceHasBilevelLayer"],
                    "thickness": options["thickness"],
                    "maxPixels": options["maxPixels"],
                    "maxDimensionPx": options["maxDimensionPx"],
                }),
                &[
                    (
                        Attachment::TrustedForeground,
                        fs::read(fixture_path(page, "trustedForegroundMaskPath"))?,
                    ),
                    (
                        Attachment::TrustedBackground,
                        fs::read(fixture_path(page, "trustedMrcBackgroundPath"))?,
                    ),
                ],
            )?;
            let report: Value = serde_json::from_slice(Response::decode(&bytes).details)?;
            assert!(!report["sample"].is_null());
            Ok(report["sample"].clone())
        })
        .collect::<Result<Vec<_>>>()?;
    let bytes = request(
        RequestOperation::ReduceInkPrior,
        PlaneEncoding::Raw,
        json!({"samples": samples}),
        &[],
    )?;
    let report: Value = serde_json::from_slice(Response::decode(&bytes).details)?;
    let prior = &report["documentInkPrior"];
    assert_eq!(prior["status"], "calibrated");
    assert_eq!(prior["sampleCount"], pages.len());
    for (page, sample) in pages.iter_mut().zip(samples) {
        page["inkConsistency"] = json!({"documentInkPrior": prior, "sourceSample": sample});
    }
    Ok(())
}

/// A saved B&W render passes through page_workflow's density reconciliation
/// before thresholding. The lower-level clean_page entry does not.
pub(super) fn render_final_bilevel(
    input: Vec<u8>,
    options: evb_scan_cleanup::CleanupOptions,
) -> (Value, Vec<u8>) {
    let response = request(
        RequestOperation::RenderPage,
        PlaneEncoding::Encoded,
        json!({
            "sourcePageIndex": 0,
            "renderMode": "final",
            "canvasScope": "document",
            "options": options,
            "outputs": [{ "bilevel": true }],
        }),
        &[(Attachment::Input, input)],
    )
    .unwrap();
    let result = Response::decode(&response);
    assert_eq!(result.outputs.len(), 1);
    let output = &result.outputs[0];
    let metadata = serde_json::from_slice(output.metadata).unwrap();
    let bits = output
        .planes
        .iter()
        .find(|(role, _)| PLANE_PATHS[*role as usize - 1] == "bilevelOutputPath")
        .expect("explicit monochrome must produce a one-bit plane");
    (metadata, bits.1.to_vec())
}
