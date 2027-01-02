//! Scan cleanup against the real engine, without a window (section 11.2). Run with evb-engine beside
//! the test executable and `EVB_SCAN_CHECK_DIR` naming a folder holding `one-page.pdf` and
//! `two-pages.pdf` (`tests/fixtures/electron/scans/reckendorf-1895-scan-{1-page,2-pages}.pdf`).
use super::{
    job::{self, Basis, Layout, Records},
    settings::{Binarization, Half, LayoutMode, Options, OutputMode, Rect},
};
use crate::jobs::{self, Stop};
use std::{env, path::PathBuf, sync::mpsc, thread, time::Duration};

fn fixture(name: &str) -> Basis {
    let input = PathBuf::from(env::var_os("EVB_SCAN_CHECK_DIR").unwrap()).join(name);
    assert!(input.exists(), "{} is missing", input.display());
    Basis {
        input,
        generation: 0,
        file_revision: None,
        copy_of: None,
    }
}

fn detect(basis: &Basis, options: &Options) -> Records {
    let mut seen = Vec::new();
    let records = job::detect(
        &jobs::app().unwrap(),
        1,
        basis.clone(),
        options,
        &Stop::default(),
        None,
        &mut |done, total| seen.push((done, total)),
    )
    .unwrap_or_else(|error| panic!("detection failed: {error:?}"));
    assert_eq!(
        seen.last().map(|(done, total)| done == total),
        Some(true),
        "progress reaches the end: {seen:?}"
    );
    records
}

// Compare the other client's engine response with a freshly written PDF.
// A single request returns the source PNG followed by the cleaned images.
pub(crate) struct Preview {
    pub(crate) original: image::RgbaImage,
    pub(crate) outputs: Vec<PreviewOutput>,
}

pub(crate) struct PreviewOutput {
    metadata: serde_json::Value,
    pub(crate) image: image::RgbaImage,
}

impl PreviewOutput {
    fn half(&self) -> Half {
        self.metadata["half"]
            .as_str()
            .and_then(Half::parse)
            .unwrap_or(Half::Full)
    }

    // The wire images are unplaced. Apply the reported offsets and fold clips
    // independently of the PDF writer before comparing edges and ink positions.
    fn composed(&self) -> image::RgbaImage {
        let field = |key: &str| self.metadata[key].as_f64().unwrap_or(0.);
        let dim = |key: &str, fallback: f64| {
            self.metadata[key]
                .as_f64()
                .filter(|v| *v >= 1.)
                .unwrap_or(fallback)
        };
        let (w, h) = (
            f64::from(self.image.width()),
            f64::from(self.image.height()),
        );
        let mut canvas = image::RgbaImage::from_pixel(
            dim("canvasWidthPx", w).round() as u32,
            dim("canvasHeightPx", h).round() as u32,
            image::Rgba([255; 4]),
        );
        let width = dim("outputWidthPx", w);
        let height = dim("outputHeightPx", h);
        let content = dim("matchedCanvasContentWidthPx", width);
        let tw = (width * content / dim("intrinsicRasterWidthPx", width))
            .round()
            .max(1.) as u32;
        let th = (height * dim("matchedCanvasContentHeightPx", height)
            / dim("intrinsicRasterHeightPx", height))
        .round()
        .max(1.) as u32;
        let raster =
            image::imageops::resize(&self.image, tw, th, image::imageops::FilterType::Triangle);
        let clip = |key| (field(key) / content * f64::from(tw)).round() as u32;
        let left = clip("foldClipLeftPx");
        let right = tw.saturating_sub(clip("foldClipRightPx"));
        if left < right {
            let visible = image::GenericImageView::view(&raster, left, 0, right - left, th);
            let x = field("placementOffsetXPx") - field("matchedCanvasIntrinsicOverflowLeftPx");
            let y = field("placementOffsetYPx") - field("matchedCanvasIntrinsicOverflowTopPx");
            image::imageops::overlay(
                &mut canvas,
                &*visible,
                x.round() as i64 + i64::from(left),
                y.round() as i64,
            );
        }
        canvas
    }
}

pub(crate) fn preview(
    basis: &Basis,
    options: &Options,
    records: Option<&Records>,
    page: u32,
) -> Preview {
    use serde_json::json;
    let mut inputs = vec![basis.input.clone()];
    let mut job = if let Some(records) = records {
        assert!(records.fits(basis, options));
        inputs.push(records.path().to_owned());
        job::convert_job(options, records, None)
    } else {
        json!({"kind":"scan-convert","options":{"settings":options.engine_settings(),"previewStage":"raw","detection":false,"review":{"layoutDetectionComplete":false}}})
    };
    job["options"]["preview"] = json!(page);
    let (file, report) = jobs::app()
        .unwrap()
        .run_short(
            jobs::Spec {
                owner: 1,
                job,
                inputs,
                storage: jobs::Storage::Scratch,
            },
            &Stop::default(),
        )
        .unwrap();
    let file = file.unwrap();
    let bytes = std::fs::read(&file.path).unwrap();
    let mut rest = bytes.as_slice();
    let mut decode = |length: &serde_json::Value| {
        let (image, next) = rest.split_at(length.as_u64().unwrap() as usize);
        rest = next;
        image::load_from_memory(image).unwrap().into_rgba8()
    };
    let preview = &report["preview"];
    let original = decode(&preview["rawLength"]);
    let outputs = preview["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| PreviewOutput {
            image: decode(&row["length"]),
            metadata: row["metadata"].clone(),
        })
        .collect();
    assert!(rest.is_empty());
    Preview { original, outputs }
}

fn px(metadata: &serde_json::Value, key: &str) -> f64 {
    metadata[key]
        .as_f64()
        .unwrap_or_else(|| panic!("{key} in {metadata}"))
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn converting_a_blank_scan_reports_no_output_pages() {
    let dir = tempfile::tempdir().unwrap();
    let basis = Basis {
        input: dir.path().join("blank.pdf"),
        generation: 0,
        file_revision: None,
        copy_of: None,
    };
    std::fs::write(&basis.input, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let options = Options {
        skip_blank_pages: true,
        ..Default::default()
    };
    let records = detect(&basis, &options);
    let result = job::convert(
        &jobs::app().unwrap(),
        1,
        job::Cleanup {
            storage: jobs::Storage::Resume,
            basis: &basis,
            output_edits: None,
            prepared: None,
            options: &options,
            records: &records,
            pages: None,
        },
        &Stop::default(),
        &mut |_| {},
    );
    let Err(Some(error)) = result else {
        panic!("expected the engine to report no output pages");
    };
    assert_eq!(error.message, "Scan cleanup produced no output pages");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn detection_reads_every_page_and_the_preview_uses_its_records() {
    let basis = fixture("two-pages.pdf");
    let options = Options::default();
    let records = detect(&basis, &options);
    assert_eq!(records.pages.len(), 2);
    assert!(records.fits(&basis, &options));
    assert!(records.summary.is_object(), "a placement calibration");
    for record in &records.pages {
        assert!(
            record.recommended.is_some(),
            "page {} has a mode",
            record.page
        );
        assert!(
            !record.content.is_empty() || record.layout == Layout::Spread,
            "page {} has a measured box",
            record.page
        );
    }
    let shown = preview(&basis, &options, Some(&records), 1);
    assert!(shown.original.width() > 100 && shown.original.height() > 100);
    assert!(!shown.outputs.is_empty());
    for output in &shown.outputs {
        assert_ne!(output.metadata["outputMode"], "auto");
        assert_eq!(
            output.image.width() as f64,
            px(&output.metadata, "outputWidthPx"),
            "the image is the output it describes"
        );
    }
    // A layout change is measured again: these records no longer fit and are not read.
    let mut forced = options.clone();
    forced.layout_mode = LayoutMode::ForceSingle;
    assert!(!records.fits(&basis, &forced));
    // A new generation of the same file is other bytes.
    let next = Basis {
        generation: 1,
        file_revision: None,
        ..basis.clone()
    };
    assert!(!records.fits(&next, &options));
}

/// SC03: the engine binarizes with the method the reader chose and says so.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn the_engine_binarizes_with_the_chosen_method() {
    let basis = fixture("one-page.pdf");
    let mut options = Options {
        output_mode: OutputMode::Bw,
        ..Default::default()
    };
    let records = detect(&basis, &options);
    let mut images = Vec::new();
    for (choice, reported) in [
        (Binarization::Auto, "otsu"),
        (Binarization::Wolf, "wolf"),
        (Binarization::Sauvola, "sauvola"),
    ] {
        options.binarization = choice;
        assert!(
            records.fits(&basis, &options),
            "binarization is not measured"
        );
        let shown = preview(&basis, &options, Some(&records), 1);
        let output = &shown.outputs[0];
        assert_eq!(output.metadata["outputMode"], "bw");
        assert_eq!(
            output.metadata["binarizationMode"], reported,
            "{choice:?}: {}",
            output.metadata["binarizationDiagnostics"]
        );
        images.push(output.image.clone());
    }
    assert_ne!(images[0], images[1], "Wolf is not Auto");
    assert_ne!(images[1], images[2], "Sauvola is not Wolf");
}

/// SC06: a crop drawn while detection runs is the one the preview places, after detection finishes.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn a_manual_crop_outlasts_a_later_detection() {
    let basis = fixture("one-page.pdf");
    let options = Options::default();
    let (tx, rx) = mpsc::channel();
    let detecting = {
        let (basis, options) = (basis.clone(), options.clone());
        thread::spawn(move || {
            let records = detect(&basis, &options);
            tx.send(()).unwrap();
            records
        })
    };
    let manual = Rect {
        rotation_degrees: 0,
        x_normalized: 0.2,
        y_normalized: 0.25,
        width_normalized: 0.5,
        height_normalized: 0.4,
    };
    let mut edited = options.clone();
    edited.edit_page(1, |page| page.manual_content_boxes.full = Some(manual));
    rx.recv_timeout(Duration::from_secs(600)).unwrap();
    let records = detecting.join().unwrap();
    assert!(records.fits(&basis, &edited), "a crop is not measured");
    let measured = records.page(1).unwrap().content.full.unwrap();
    assert!((measured.x_normalized - manual.x_normalized).abs() > 0.01);
    let shown = preview(&basis, &edited, Some(&records), 1);
    let output = &shown.outputs[0];
    let metadata = &output.metadata;
    let (width, height) = (px(metadata, "inputWidthPx"), px(metadata, "inputHeightPx"));
    let content = &metadata["contentBox"];
    // As the engine normalizes a measured box (`scan-job` `detect::project`).
    let left = px(content, "xPx") / width;
    let top = px(content, "yPx") / height;
    let w = px(content, "widthPx") / width;
    let h = px(content, "heightPx") / height;
    for (got, want, what) in [
        (left, manual.x_normalized, "left"),
        (top, manual.y_normalized, "top"),
        (w, manual.width_normalized, "width"),
        (h, manual.height_normalized, "height"),
    ] {
        assert!(
            (got - want).abs() < 0.01,
            "{what}: {got} for {want}, {metadata}"
        );
    }
}

/// A stop ends detection with nothing, its engine gone: asked at its first progress, and asked
/// before it starts.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn a_stopped_detection_leaves_no_records_and_no_engine() {
    let supervisor = jobs::app().unwrap();
    let stop = Stop::default();
    let stopping = stop.clone();
    let result = job::detect(
        &supervisor,
        2,
        fixture("two-pages.pdf"),
        &Options::default(),
        &stop,
        None,
        &mut |_, _| stopping.stop(),
    );
    assert!(
        matches!(result, Err(None)),
        "a stop is no failure and no result"
    );
    assert_eq!(supervisor.running(), 0, "no engine is left");
    let result = job::detect(
        &supervisor,
        2,
        fixture("one-page.pdf"),
        &Options::default(),
        &stop,
        None,
        &mut |_, _| {},
    );
    assert!(matches!(result, Err(None)));
}

fn cleanup(
    basis: &Basis,
    options: &Options,
    records: &Records,
    pages: Option<&[u32]>,
    stop: &Stop,
) -> Result<job::Cleaned, Option<crate::engine::Error>> {
    job::convert(
        &jobs::app().unwrap(),
        3,
        job::Cleanup {
            storage: jobs::Storage::Resume,
            basis,
            output_edits: None,
            prepared: None,
            options,
            records,
            pages,
        },
        stop,
        &mut |_| {},
    )
}

/// A run writes a checked output beside nothing: the source keeps its bytes, the output has the pages
/// the summary names, and a run of one page is a cleaned selection of one page.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn cleanup_writes_a_checked_output_and_leaves_the_source() {
    let basis = fixture("two-pages.pdf");
    let before = std::fs::read(&basis.input).unwrap();
    let options = Options::default();
    let records = detect(&basis, &options);
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default())
        .unwrap_or_else(|error| panic!("cleanup failed: {error:?}"));
    let summary = &cleaned.summary;
    assert_eq!(summary.input_pages, 2);
    let read = crate::engine::read_page_sizes(&cleaned.output.path).unwrap();
    assert_eq!(read.page_count, summary.output_pages);
    assert!(summary.output_pages >= 2, "{summary:?}");
    let one = cleanup(&basis, &options, &records, Some(&[2]), &Stop::default()).unwrap();
    assert_eq!(one.summary.input_pages, 1);
    assert_eq!(
        crate::engine::read_page_sizes(&one.output.path)
            .unwrap()
            .page_count,
        one.summary.output_pages
    );
    assert_eq!(
        std::fs::read(&basis.input).unwrap(),
        before,
        "the source is untouched"
    );
    // Records of other choices are refused before the engine starts.
    let mut other = options.clone();
    other.layout_mode = LayoutMode::ForceTwoPage;
    let refused = cleanup(&basis, &other, &records, None, &Stop::default()).err();
    assert_eq!(refused.flatten().map(|e| e.code), Some("stale".into()));
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn cleanup_keeps_the_checked_scan_when_its_path_is_replaced() {
    use crate::{engine, layout::PageBox, pilot_edit::PilotEdit, store::drill::testing};
    use std::fs;

    // The same page size, byte count and timestamp, but a horizontal bar instead of a vertical one.
    let scan = |horizontal| {
        let mut pixels = vec![255; 256 * 256];
        for y in 48..208 {
            for x in 112..144 {
                pixels[if horizontal { x * 256 + y } else { y * 256 + x }] = 0;
            }
        }
        minimal_spread_pdf(&[(256, 256, &pixels)])
    };
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("scan.pdf");
    let other = dir.path().join("other.pdf");
    fs::write(&input, scan(false)).unwrap();
    let replacement = scan(true);
    fs::write(&other, &replacement).unwrap();
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(fs::metadata(&input).unwrap().modified().unwrap())
        .unwrap();
    let basis = Basis {
        file_revision: Some(engine::file_revision(&input).unwrap()),
        input: input.clone(),
        generation: 0,
        copy_of: None,
    };
    let edits = PilotEdit::new(input.clone(), None).output_edits(
        [PageBox {
            view_box: [0., 0., 256., 256.],
            rotation: 0,
            user_unit: 1.,
        }]
        .into(),
    );
    let mut options = Options {
        crop: true,
        ..whole_pages()
    };
    let records = detect(&basis, &options);
    options.edit_page(1, |page| {
        page.manual_content_boxes.full = Some(Rect {
            rotation_degrees: 0,
            x_normalized: 0.25,
            y_normalized: 0.25,
            width_normalized: 0.5,
            height_normalized: 0.5,
        });
    });
    testing::on("scan-input-checked", move || fs::rename(&other, &input));
    let cleaned = job::convert(
        &jobs::app().unwrap(),
        1,
        job::Cleanup {
            storage: jobs::Storage::Resume,
            basis: &basis,
            output_edits: Some(&edits),
            prepared: None,
            options: &options,
            records: &records,
            pages: None,
        },
        &Stop::default(),
        &mut |_| {},
    )
    .unwrap();
    testing::clear();
    assert!(fs::read(&basis.input).unwrap() == replacement);
    assert_eq!(
        engine::file_revision(&basis.input).unwrap(),
        basis.file_revision.unwrap()
    );
    let sizes = engine::read_page_sizes(&cleaned.output.path).unwrap();
    assert_eq!(sizes.page_count, 1);
    assert!(sizes.pages[0].width_points < 256. && sizes.pages[0].height_points < 256.);
    let written = Basis {
        input: cleaned.output.path.clone(),
        file_revision: None,
        ..basis
    };
    let rendered = preview(&written, &whole_pages(), None, 1).original;
    let (left, right, top, bottom) = normalized_ink_bbox(&rendered);
    assert!(
        bottom - top > right - left,
        "expected the original vertical bar, got ink at {left}..{right} by {top}..{bottom}"
    );
}

/// A stop ends a run with nothing and no engine; the source keeps its bytes (G08).
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn a_stopped_cleanup_leaves_nothing() {
    let basis = fixture("two-pages.pdf");
    let before = std::fs::read(&basis.input).unwrap();
    let options = Options::default();
    let records = detect(&basis, &options);
    let stop = Stop::default();
    let stopping = stop.clone();
    let supervisor = jobs::app().unwrap();
    let result = job::convert(
        &supervisor,
        4,
        job::Cleanup {
            storage: jobs::Storage::Resume,
            basis: &basis,
            output_edits: None,
            prepared: None,
            options: &options,
            records: &records,
            pages: None,
        },
        &stop,
        &mut |_| stopping.stop(),
    );
    assert!(matches!(result, Err(None)));
    assert_eq!(supervisor.running(), 0, "no engine is left");
    assert_eq!(std::fs::read(&basis.input).unwrap(), before);
}

/// The output is an unsaved store document: dirty, Save asks for a name, Save As writes its bytes, and its
/// store entry goes once it is saved and closed, or discarded.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn the_output_is_an_unsaved_store_document() {
    use crate::{pilot_edit::PilotEdit, store::Store};
    let root = PathBuf::from(env::var_os("EVB_SCAN_CHECK_DIR").unwrap());
    let basis = fixture("two-pages.pdf");
    let options = Options::default();
    let records = detect(&basis, &options);
    let written = cleanup(&basis, &options, &records, None, &Stop::default())
        .unwrap_or_else(|error| panic!("cleanup failed: {error:?}"));
    let cleaned = written.output.path.clone();
    let stores = root.join("store-output");
    let _ = std::fs::remove_dir_all(&stores);
    let store = Store::open(&stores).unwrap();
    let documents = || {
        std::fs::read_dir(stores.join("documents"))
            .map(|d| d.count())
            .unwrap_or(0)
    };
    let source = PilotEdit::new(root.join("two-pages.pdf"), Some(store.clone()));
    let name = crate::scan::output::path(&root.join("two-pages.pdf"), false);
    let mut made = source.generated(name.clone(), &cleaned).unwrap();
    assert!(made.dirty(), "unsaved from the start");
    assert!(made.needs_save_as(), "Save asks for a name");
    assert_eq!(made.source(), name, "Save As proposes the cleaned name");
    assert!(!name.exists(), "no file is written until Save As");
    assert_eq!(documents(), 1);
    let working = made
        .working()
        .expect("the output's bytes are the working revision");
    assert_eq!(
        std::fs::read(&working.path).unwrap(),
        std::fs::read(&cleaned).unwrap()
    );
    drop(working);
    let pages: Vec<crate::layout::PageBox> = crate::engine::read_page_sizes(&cleaned)
        .unwrap()
        .pages
        .iter()
        .map(|p| crate::layout::PageBox {
            view_box: [
                p.x_points,
                p.y_points,
                p.x_points + p.width_points,
                p.y_points + p.height_points,
            ],
            rotation: crate::layout::quarter(p.rotation),
            user_unit: p.user_unit,
        })
        .collect();
    let target = root.join("saved-output.pdf");
    let _ = std::fs::remove_file(&target);
    made.save(Some(&target), "", &pages).unwrap();
    assert!(!made.dirty());
    assert_eq!(
        std::fs::read(&target).unwrap(),
        std::fs::read(&cleaned).unwrap()
    );
    made.retire(false).unwrap();
    assert_eq!(documents(), 0, "a saved output's entry goes when it closes");
    let discarded = source.generated(name, &cleaned).unwrap();
    assert_eq!(documents(), 1);
    discarded.retire(true).unwrap();
    assert_eq!(documents(), 0, "a discarded output leaves nothing");
    std::fs::remove_file(&target).unwrap();
    std::fs::remove_dir_all(&stores).unwrap();
}

/// A repository fixture stored as hex, written into the check folder as a PDF.
fn hex_fixture(name: &str, out: &str) -> Basis {
    let hex = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/release")
            .join(name),
    )
    .unwrap();
    let hex: String = hex.split_whitespace().collect();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let path = PathBuf::from(env::var_os("EVB_SCAN_CHECK_DIR").unwrap()).join(out);
    std::fs::write(&path, bytes).unwrap();
    Basis {
        input: path,
        generation: 0,
        file_revision: None,
        copy_of: None,
    }
}

/// E145's settings: each scan kept whole, no crop, no matched size, blank pages kept, no illumination
/// normalization, output on Auto.
fn whole_pages() -> Options {
    Options {
        layout_mode: LayoutMode::ForceSingle,
        crop: false,
        match_page_size: false,
        skip_blank_pages: false,
        normalize_illumination: false,
        ..Default::default()
    }
}

fn pdftotext(pdf: &std::path::Path) -> String {
    let out = std::process::Command::new("pdftotext")
        .args([pdf.as_os_str(), "-".as_ref()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// SC07 / E145: page labels, nested bookmarks and named destinations survive on the raster pages, and
/// an excluded page leaves the output while its bookmark stays, read back by qpdf.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn navigation_survives_cleanup() {
    let basis = hex_fixture("scan-cleanup-navigation.pdf.hex", "navigation.pdf");
    let mut options = whole_pages();
    options.edit_page(2, |page| page.excluded = true);
    let records = detect(&basis, &options);
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default())
        .unwrap_or_else(|error| panic!("cleanup failed: {error:?}"));
    assert_eq!(cleaned.summary.excluded_pages, 1, "{:?}", cleaned.summary);
    // Stage an exact `.pdf` copy for strict qpdf AppArmor profiles that deny extensionless `output`.
    let qpdf_input = PathBuf::from(env::var_os("EVB_SCAN_CHECK_DIR").unwrap())
        .join(format!("qpdf-navigation-{}.pdf", std::process::id()));
    std::fs::copy(&cleaned.output.path, &qpdf_input).unwrap();
    let json = std::process::Command::new("qpdf")
        .args([
            "--json=2",
            "--json-key=outlines",
            "--json-key=pagelabels",
            "--json-key=pages",
        ])
        .arg(&qpdf_input)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&qpdf_input);
    assert!(
        json.status.success(),
        "qpdf --json failed: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let read: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    let pages = read["pages"].as_array().unwrap().len();
    assert_eq!(pages, 2, "three pages, one excluded");
    let labels: Vec<String> = read["pagelabels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["label"]["/S"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(labels, ["/r", "/D"], "{}", read["pagelabels"]);
    fn titles(
        items: &serde_json::Value,
        depth: usize,
        into: &mut Vec<(String, usize, Option<u64>)>,
    ) {
        for item in items.as_array().into_iter().flatten() {
            into.push((
                item["title"].as_str().unwrap_or("").to_owned(),
                depth,
                item["destpageposfrom1"].as_u64(),
            ));
            titles(&item["kids"], depth + 1, into);
        }
    }
    let mut outline = Vec::new();
    titles(&read["outlines"], 0, &mut outline);
    let names: Vec<&str> = outline.iter().map(|(t, _, _)| t.as_str()).collect();
    assert_eq!(
        names,
        [
            "first",
            "removed",
            "Third named destination",
            "Body chapter"
        ],
        "{outline:?}"
    );
    assert!(
        outline[3].1 > outline[2].1,
        "Body chapter is nested: {outline:?}"
    );
    assert_eq!(
        outline[3].2,
        Some(2),
        "Body chapter leads to the second output page: {outline:?}"
    );
}

/// SC07 / E146: hidden OCR text whose text state lies outside BT/ET stays searchable on the cleaned pages.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn hidden_text_survives_cleanup() {
    let basis = hex_fixture(
        "scan-cleanup-outside-text-state.pdf.hex",
        "outside-text.pdf",
    );
    let source = pdftotext(&basis.input);
    assert!(source.contains("Tagereise"), "{source}");
    let options = whole_pages();
    let records = detect(&basis, &options);
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default())
        .unwrap_or_else(|error| panic!("cleanup failed: {error:?}"));
    assert_eq!(pdftotext(&cleaned.output.path), source);
}

const PLATE_W: usize = 720;
const PLATE_H: usize = 960;
const PLATE_DPI: f64 = 150.0;

/// E151's tonal plate: a bounded continuous-tone gradient in a dark frame on bright paper, with a
/// printed caption below (`createTonalPlateFixturePdf`, value for value).
fn tonal_plate() -> Vec<u8> {
    let mut pixels = vec![248u8; PLATE_W * PLATE_H];
    let (left, top, right, bottom) = (110, 120, 610, 720);
    for y in top..bottom {
        for x in left..right {
            let frame = x < left + 10 || x >= right - 10 || y < top + 10 || y >= bottom - 10;
            pixels[y * PLATE_W + x] = if frame {
                36
            } else {
                let u = (x - left) as f64 / (right - left) as f64;
                let v = (y - top) as f64 / (bottom - top) as f64;
                let radial = (u - 0.5).hypot(v - 0.45);
                let shade = (92.0
                    + u * 54.0
                    + v * 36.0
                    + (radial * std::f64::consts::PI * 2.5).sin() * 18.0)
                    .round();
                shade.clamp(70.0, 205.0) as u8
            };
        }
    }
    let mut fill = |l: usize, t: usize, w: usize, h: usize| {
        for y in t..t + h {
            pixels[y * PLATE_W + l..y * PLATE_W + l + w].fill(28);
        }
    };
    for column in 0..20 {
        let l = 130 + column * 22;
        fill(l, 790, 8, 20);
        fill(l + 8, 800, 7, 5);
    }
    pixels
}

/// A one-page PDF holding `gray` as an 8-bit Flate image at `PLATE_DPI`.
fn image_pdf(gray: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(gray).unwrap();
    let data = encoder.finish().unwrap();
    let (w, h) = (
        PLATE_W as f64 / PLATE_DPI * 72.0,
        PLATE_H as f64 / PLATE_DPI * 72.0,
    );
    let content = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q");
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    let mut object = |out: &mut Vec<u8>, body: Vec<u8>| {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", offsets.len()).as_bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    };
    object(&mut out, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    object(
        &mut out,
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
    );
    object(&mut out, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>").into_bytes());
    let mut image = format!("<< /Type /XObject /Subtype /Image /Width {PLATE_W} /Height {PLATE_H} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n", data.len()).into_bytes();
    image.extend(&data);
    image.extend(b"\nendstream");
    object(&mut out, image);
    let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    stream.extend(content.as_bytes());
    stream.extend(b"\nendstream");
    object(&mut out, stream);
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
    for offset in &offsets {
        out.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend(
        format!(
            "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[derive(Debug)]
struct Tonal {
    dark: f64,
    light: f64,
    low_gradient_midtone: f64,
    midtone_bins: usize,
}

/// `measureGrayscaleTonalStatistics`.
fn tonal(gray: &[u8], width: usize, height: usize) -> Tonal {
    let inset_x = ((width as f64 * 0.04).round() as usize).max(2);
    let inset_y = ((height as f64 * 0.04).round() as usize).max(2);
    let mut bins = [0u32; 256];
    let (mut total, mut dark, mut light, mut low) = (0f64, 0f64, 0f64, 0f64);
    let at = |x: usize, y: usize| i32::from(gray[y * width + x]);
    for y in inset_y..height - inset_y {
        for x in inset_x..width - inset_x {
            let value = at(x, y);
            bins[value as usize] += 1;
            total += 1.0;
            if value < 50 {
                dark += 1.0;
            } else if value > 215 {
                light += 1.0;
            } else {
                let diff = [at(x - 1, y), at(x + 1, y), at(x, y - 1), at(x, y + 1)]
                    .iter()
                    .map(|n| (value - n).abs())
                    .max()
                    .unwrap();
                if diff <= 12 {
                    low += 1.0;
                }
            }
        }
    }
    Tonal {
        dark: dark / total,
        light: light / total,
        low_gradient_midtone: low / total,
        midtone_bins: (50..=215).filter(|level| bins[*level] >= 16).count(),
    }
}

/// SC10 / E151: on Auto, a continuous-tone plate keeps its midtones, bright paper and dark ink through
/// the saved output, with E151's thresholds, measured on a render by poppler.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn auto_keeps_the_midtones_of_a_tonal_plate() {
    let plate = tonal_plate();
    let source = tonal(&plate, PLATE_W, PLATE_H);
    assert!(
        source.low_gradient_midtone >= 0.25 && source.midtone_bins >= 40,
        "{source:?}"
    );
    let root = PathBuf::from(env::var_os("EVB_SCAN_CHECK_DIR").unwrap());
    let input = root.join("tonal-plate.pdf");
    std::fs::write(&input, image_pdf(&plate)).unwrap();
    let basis = Basis {
        input,
        generation: 0,
        file_revision: None,
        copy_of: None,
    };
    let options = Options::default();
    let records = detect(&basis, &options);
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default())
        .unwrap_or_else(|error| panic!("cleanup failed: {error:?}"));
    let prefix = root.join("tonal-out");
    let status = std::process::Command::new("pdftoppm")
        .args([
            "-f",
            "1",
            "-l",
            "1",
            "-singlefile",
            "-gray",
            "-png",
            "-r",
            "150",
        ])
        .arg(&cleaned.output.path)
        .arg(&prefix)
        .status()
        .unwrap();
    assert!(status.success());
    let render = image::open(prefix.with_extension("png"))
        .unwrap()
        .into_luma8();
    let out = tonal(
        render.as_raw(),
        render.width() as usize,
        render.height() as usize,
    );
    let detail = format!("{source:?} → {out:?}");
    eprintln!("tonal plate: {detail}");
    assert!(
        out.low_gradient_midtone >= source.low_gradient_midtone * 0.4,
        "midtones collapsed: {detail}"
    );
    assert!(out.midtone_bins >= 15, "midtone range collapsed: {detail}");
    assert!(out.light > 0.05, "paper lost: {detail}");
    assert!(out.dark > 0.02, "ink lost: {detail}");
}

// Appendix D witnesses whose fixtures `desktop/scripts/make-scan-witnesses.mjs` writes into the check
// folder with the Electron tests' own builders.

/// The text of one output page, its whitespace collapsed.
fn page_text(pdf: &std::path::Path, page: u32) -> String {
    let n = page.to_string();
    let out = std::process::Command::new("pdftotext")
        .args(["-f", &n, "-l", &n])
        .arg(pdf)
        .arg("-")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Each output page's leading marker, or its whole text (`cleanUp` in the Electron test).
fn markers(pdf: &std::path::Path) -> Vec<String> {
    let count = crate::engine::read_page_sizes(pdf).unwrap().page_count;
    (1..=count)
        .map(|page| {
            let text = page_text(pdf, page);
            ["TITLE PAGE", "VERSO TWO", "RECTO TWO", "RECTO THREE"]
                .iter()
                .find(|marker| text.starts_with(*marker))
                .map_or(text.clone(), |marker| (*marker).to_owned())
        })
        .collect()
}

fn layouts_and_cuts(records: &Records) -> Vec<(Layout, Option<f64>)> {
    records.pages.iter().map(|p| (p.layout, p.cut)).collect()
}

/// E143: a born-digital spread export is cut where its pages meet, and each page keeps its text.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn e143_spreads_are_cut_where_pages_meet_and_keep_their_text() {
    let basis = fixture("born-digital-spreads.pdf");
    let options = Options::default();
    let records = detect(&basis, &options);
    assert_eq!(
        layouts_and_cuts(&records),
        [
            (Layout::Single, None),
            (Layout::Spread, Some(0.5)),
            (Layout::Spread, Some(0.5))
        ]
    );
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default()).unwrap();
    assert_eq!(
        markers(&cleaned.output.path),
        ["TITLE PAGE", "VERSO TWO", "RECTO TWO", "", "RECTO THREE"]
    );
}

/// E144: when a split cannot measure its text, the run names the source pages whose text it omitted.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn e144_the_pages_whose_text_a_split_could_not_keep_are_named() {
    let basis = fixture("born-digital-unmeasured.pdf");
    let options = Options::default();
    let records = detect(&basis, &options);
    assert_eq!(
        records.pages.iter().map(|p| p.layout).collect::<Vec<_>>(),
        [Layout::Single, Layout::Spread, Layout::Spread]
    );
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default()).unwrap();
    assert_eq!(
        markers(&cleaned.output.path),
        ["TITLE PAGE", "", "", "", ""]
    );
    let omitted = cleaned.summary.source_text_omission.clone().unwrap();
    assert_eq!((omitted.count, omitted.pages), (2, vec![2, 3]));
}

/// E149: a scan stored at one pixel per point previews as a cleaned page, not as unavailable.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn e149_a_one_pixel_per_point_scan_previews() {
    let basis = fixture("one-pixel-per-point.pdf");
    let options = Options::default();
    let records = detect(&basis, &options);
    let shown = preview(&basis, &options, Some(&records), 1);
    let image = shown.outputs[0].composed();
    assert!(image.width() > 100 && image.height() > 100);
    let luma: Vec<u8> = image::DynamicImage::ImageRgba8(image)
        .into_luma8()
        .into_raw();
    let (min, max) = (luma.iter().min().unwrap(), luma.iter().max().unwrap());
    assert!(max - min > 64, "contrast {min}..{max}");
}

/// `facingInk`: the first ink row, the head block's centre and the body's left edge, in points.
#[derive(Debug)]
struct Ink {
    body_x: Option<f64>,
    head_x: Option<f64>,
    head_y: Option<f64>,
    tallest_column_share: f64,
}

fn facing_ink(gray: &[u8], width: usize, height: usize, dpi: f64) -> Ink {
    let mut rows = Vec::new();
    let mut columns = vec![0u32; width];
    for y in 0..height {
        let (mut left, mut right, mut count) = (width, 0, 0);
        for x in 0..width {
            if gray[y * width + x] < 100 {
                left = left.min(x);
                right = x;
                count += 1;
                columns[x] += 1;
            }
        }
        if count >= 8 {
            rows.push((y, left, right));
        }
    }
    let pt = 72.0 / dpi;
    let body = (1..rows.len()).find(|&i| (rows[i].0 - rows[i - 1].0) as f64 > dpi / 12.0);
    let head = &rows[..body.unwrap_or(rows.len())];
    Ink {
        body_x: body.map(|b| {
            rows[b..(b + 6).min(rows.len())]
                .iter()
                .map(|r| r.1)
                .min()
                .unwrap() as f64
                * pt
        }),
        head_x: rows.first().map(|_| {
            (head.iter().map(|r| r.1).min().unwrap() + head.iter().map(|r| r.2).max().unwrap())
                as f64
                * pt
                / 2.0
        }),
        head_y: rows.first().map(|r| r.0 as f64 * pt),
        tallest_column_share: *columns.iter().max().unwrap_or(&0) as f64 / height as f64,
    }
}

fn saved_ink(pdf: &std::path::Path, page: u32, dpi: f64) -> Ink {
    let dir = PathBuf::from(env::var_os("EVB_SCAN_CHECK_DIR").unwrap());
    let prefix = dir.join(format!("saved-ink-{page}"));
    let n = page.to_string();
    let r = format!("{dpi}");
    assert!(
        std::process::Command::new("pdftoppm")
            .args(["-f", &n, "-l", &n, "-singlefile", "-gray", "-png", "-r", &r])
            .arg(pdf)
            .arg(&prefix)
            .status()
            .unwrap()
            .success()
    );
    let render = image::open(prefix.with_extension("png"))
        .unwrap()
        .into_luma8();
    facing_ink(
        render.as_raw(),
        render.width() as usize,
        render.height() as usize,
        dpi,
    )
}

/// `FACING_FIXTURE_INDEX` and `FACING_FIXTURE_PLATE` of `createScanCleanupFacingFixture.ts`.
const FACING_INDEX: u32 = 1;
const FACING_PLATE: u32 = 6;

/// E147: the facing index is placed alike in the preview and the saved raster, the scanner rail is
/// removed, and the plate keeps its border.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn e147_ink_lands_where_the_preview_shows_it() {
    let basis = fixture("facing-book.pdf");
    let options = Options {
        output_mode: OutputMode::Bw,
        ..Default::default()
    };
    let records = detect(&basis, &options);
    let shown = preview(&basis, &options, Some(&records), FACING_INDEX);
    let previews: Vec<(Half, f64, Ink)> = shown
        .outputs
        .iter()
        .map(|output| {
            let dpi = output.metadata["renderDpi"].as_f64().unwrap();
            let composed = image::DynamicImage::ImageRgba8(output.composed()).into_luma8();
            let ink = facing_ink(
                composed.as_raw(),
                composed.width() as usize,
                composed.height() as usize,
                dpi,
            );
            (output.half(), dpi, ink)
        })
        .collect();
    assert_eq!(
        previews.iter().map(|p| p.0).collect::<Vec<_>>(),
        [Half::Left, Half::Right]
    );
    let mm2 = 2.0 * 72.0 / 25.4;
    let pick = |ink: &Ink| [ink.body_x, ink.head_x, ink.head_y];
    for (a, b) in pick(&previews[0].2).iter().zip(pick(&previews[1].2)) {
        assert!(
            (a.unwrap() - b.unwrap()).abs() < mm2,
            "halves disagree: {previews:?}"
        );
    }
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default()).unwrap();
    for (index, (half, dpi, ink)) in previews.iter().enumerate() {
        let saved = saved_ink(
            &cleaned.output.path,
            FACING_INDEX * 2 - 1 + index as u32,
            *dpi,
        );
        assert!(
            saved.tallest_column_share < 0.42,
            "{half:?} keeps the rail: {saved:?}"
        );
        for (p, s) in pick(ink).iter().zip(pick(&saved)) {
            assert!(
                (p.unwrap() - s.unwrap()).abs() <= 72.0 / dpi + 0.01,
                "{half:?} preview {ink:?} saved {saved:?}"
            );
        }
    }
    let plate = saved_ink(&cleaned.output.path, FACING_PLATE * 2, 150.0);
    assert!(
        plate.tallest_column_share > 0.5 && plate.body_x.is_some(),
        "{plate:?}"
    );
}

/// E148: with Original images the plate is kept, its caption follows it inside the matched page's
/// margins, and source text outside its placed crop is clipped.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_SCAN_CHECK_DIR"]
fn e148_original_images_keep_the_plate_and_clip_outside_text() {
    let basis = fixture("facing-book.pdf");
    let options = Options {
        preserve_original_quality: true,
        ..Default::default()
    };
    let records = detect(&basis, &options);
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default()).unwrap();
    let page = FACING_PLATE * 2;
    let n = page.to_string();
    let bbox = std::process::Command::new("pdftotext")
        .args(["-bbox", "-f", &n, "-l", &n])
        .arg(&cleaned.output.path)
        .arg("-")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&bbox.stdout).into_owned();
    let caption = text
        .lines()
        .find(|line| line.contains(">Vat.</word>"))
        .unwrap_or_else(|| panic!("no caption: {text}"));
    let attr = |name: &str| -> f64 {
        let start = caption.find(&format!("{name}=\"")).unwrap() + name.len() + 2;
        caption[start..].split('"').next().unwrap().parse().unwrap()
    };
    let height = crate::engine::read_page_sizes(&cleaned.output.path)
        .unwrap()
        .pages[page as usize - 1]
        .height_points;
    let margin = 5.0 * 72.0 / 25.4;
    assert!(attr("xMin") >= margin - 1.0, "{caption}");
    assert!(attr("yMin") < height - margin, "{caption}");
    assert!(!text.contains("Outside"), "text outside the crop survives");
    assert!(saved_ink(&cleaned.output.path, page, 150.0).tallest_column_share > 0.5);
}

fn minimal_spread_pdf(pages: &[(u32, u32, &[u8])]) -> Vec<u8> {
    // Builds a minimal valid PDF where each page is a single DeviceGray image XObject at 72 DPI
    // (1 pixel = 1 point), with no external tool dependencies.
    let mut out = Vec::new();
    let mut offsets = vec![0usize];
    out.extend_from_slice(b"%PDF-1.4\n");
    let page_count = pages.len();
    // Object 1: Catalog, Object 2: Pages, then per page: Page (3 + 3*i), Contents (4 + 3*i), Image (5 + 3*i).
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", 3 + i * 3))
        .collect();
    let push_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };
    push_obj(
        &mut out,
        &mut offsets,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );
    push_obj(
        &mut out,
        &mut offsets,
        2,
        format!(
            "<< /Type /Pages /Count {page_count} /Kids [{}] >>",
            kids.join(" ")
        )
        .as_bytes(),
    );
    for (i, &(w, h, gray)) in pages.iter().enumerate() {
        let page_id = 3 + i * 3;
        let content_id = page_id + 1;
        let img_id = page_id + 2;
        push_obj(
            &mut out,
            &mut offsets,
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] \
                 /Resources << /XObject << /Im0 {img_id} 0 R >> >> /Contents {content_id} 0 R >>"
            )
            .as_bytes(),
        );
        let stream = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q");
        push_obj(
            &mut out,
            &mut offsets,
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            )
            .as_bytes(),
        );
        let mut img_obj = format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} \
             /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
            gray.len()
        )
        .into_bytes();
        img_obj.extend_from_slice(gray);
        img_obj.extend_from_slice(b"\nendstream");
        push_obj(&mut out, &mut offsets, img_id, &img_obj);
    }
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

fn synthetic_spread_raster(w: u32, h: u32, text_pad_x: u32, text_pad_y: u32) -> Vec<u8> {
    let mut gray = vec![250u8; (w * h) as usize];
    let half = w / 2;
    // Draw a subtle fold shadow down the center gutter and crisp simulated text lines on both halves.
    for y in 0..h {
        for dx in 0..6 {
            let x = half.saturating_sub(3) + dx;
            if x < w {
                gray[(y * w + x) as usize] = 205;
            }
        }
    }
    for side in 0..2 {
        let x0 = side * half + text_pad_x;
        let x1 = (side + 1) * half - text_pad_x;
        let mut y = text_pad_y;
        while y + 6 < h - text_pad_y {
            for dy in 0..4 {
                for x in x0..x1 {
                    if (x / 6) % 5 != 0 {
                        gray[((y + dy) * w + x) as usize] = 15;
                    }
                }
            }
            y += 14;
        }
    }
    gray
}

fn normalized_ink_bbox(img: &image::RgbaImage) -> (f64, f64, f64, f64) {
    let (w, h) = img.dimensions();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0u32, 0u32);
    for (x, y, px) in img.enumerate_pixels() {
        let luma = (u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2])) / 3;
        if luma < 140 {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    assert!(min_x < max_x && min_y < max_y, "no dark ink found");
    (
        f64::from(min_x) / f64::from(w),
        f64::from(max_x) / f64::from(w),
        f64::from(min_y) / f64::from(h),
        f64::from(max_y) / f64::from(h),
    )
}

mod turned_export {
    use super::*;

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn turn_restore_exports_one_page_with_the_kept_ink() {
        use crate::scan::settings::{PageLayout, Split};
        let dir = tempfile::tempdir().unwrap();
        let mut raster = synthetic_spread_raster(800, 560, 36, 40);
        for row in raster.as_chunks_mut::<800>().0 {
            row[400..].fill(255);
        }
        let basis = Basis {
            input: dir.path().join("leaf.pdf"),
            generation: 0,
            file_revision: None,
            copy_of: None,
        };
        std::fs::write(&basis.input, minimal_spread_pdf(&[(800, 560, &raster)])).unwrap();
        let mut options = Options {
            match_page_size: false,
            ..Default::default()
        };
        options.edit_page(1, |p| {
            p.layout_override = PageLayout::KeepLeft;
            p.manual_split = Some(Split {
                x_normalized: 0.5,
                rotation_degrees: 0,
            });
            p.manual_content_boxes.left = Some(Rect {
                rotation_degrees: 0,
                x_normalized: 0.04,
                y_normalized: 0.07,
                width_normalized: 0.42,
                height_normalized: 0.86,
            });
            p.rotate_to(180);
        });
        let records = detect(&basis, &options);
        let cleaned = cleanup(&basis, &options, &records, None, &Stop::default()).unwrap();
        let path = &cleaned.output.path;
        assert_eq!(crate::engine::read_page_sizes(path).unwrap().page_count, 1);
        let written = Basis {
            input: path.clone(),
            ..basis
        };
        let image = preview(&written, &whole_pages(), None, 1).original;
        let dark = image.pixels().filter(|p| p[0] < 100).count();
        assert!(
            dark > image.pixels().len() / 20,
            "the kept leaf has text across its width"
        );
    }

    #[test]
    #[ignore = "requires evb-engine beside the test executable"]
    fn document_layout_change_preserves_kept_side_across_rotations() {
        use crate::scan::settings::{Half, PageLayout};

        let dir = tempfile::tempdir().unwrap();
        let mut raster = synthetic_spread_raster(800, 560, 36, 40);
        // Distinct ink markers so we can prove the exported page is the left half, not the right.
        for y in 40..110 {
            for x in 36..220 {
                raster[y * 800 + x] = 0;
            }
        }
        for y in 450..520 {
            for x in 580..764 {
                raster[y * 800 + x] = 0;
            }
        }
        let basis = Basis {
            input: dir.path().join("spread.pdf"),
            generation: 0,
            file_revision: None,
            copy_of: None,
        };
        std::fs::write(&basis.input, minimal_spread_pdf(&[(800, 560, &raster)])).unwrap();

        for angle in [90u16, 180, 270] {
            let mut options = Options {
                layout_mode: LayoutMode::Auto,
                skip_blank_pages: false,
                match_page_size: false,
                ..Default::default()
            };
            options.edit_page(1, |p| p.choose_layout(PageLayout::KeepLeft));
            options.edit_page(1, |p| p.rotate_to(angle));
            options.set_document_layout(LayoutMode::ForceTwoPage);
            options.edit_page(1, |p| p.rotate_to(0));

            assert_eq!(
                options.page(1).layout_override,
                PageLayout::KeepLeft,
                "angle {angle}: document layout change must preserve KeepLeft on turn back"
            );
            let records = detect(&basis, &options);
            let shown = preview(&basis, &options, Some(&records), 1);
            assert_eq!(
                shown.outputs.len(),
                1,
                "angle {angle}: preview keeps one half"
            );
            assert_eq!(
                shown.outputs[0].half(),
                Half::Left,
                "angle {angle}: kept left half"
            );

            let cleaned = cleanup(&basis, &options, &records, None, &Stop::default()).unwrap();
            assert_eq!(
                cleaned.summary.output_pages, 1,
                "angle {angle}: export summary count"
            );
            let path = &cleaned.output.path;
            assert_eq!(
                crate::engine::read_page_sizes(path).unwrap().page_count,
                1,
                "angle {angle}: exported PDF has only the kept half"
            );
            let written = Basis {
                input: path.clone(),
                ..basis.clone()
            };
            let image = preview(&written, &whole_pages(), None, 1).original;
            let dark_in = |x0: u32, x1: u32, y0: u32, y1: u32| -> usize {
                let mut count = 0;
                for y in y0..y1 {
                    for x in x0..x1 {
                        if image.get_pixel(x, y)[0] < 100 {
                            count += 1;
                        }
                    }
                }
                count
            };
            let (w, h) = image.dimensions();
            let top_left = dark_in(0, w / 2, 0, h / 4);
            let bottom_right = dark_in(w / 2, w, h * 3 / 4, h);
            assert!(
                top_left > bottom_right * 2,
                "angle {angle}: exported page must be the left half (top_left={top_left}, bottom_right={bottom_right})"
            );
        }

        // An explicit choice on the page itself still clears saved sides across rotations.
        let mut explicit = Options::default();
        explicit.edit_page(1, |p| p.choose_layout(PageLayout::KeepLeft));
        explicit.edit_page(1, |p| p.rotate_to(90));
        explicit.edit_page(1, |p| p.choose_layout(PageLayout::Auto));
        explicit.edit_page(1, |p| p.rotate_to(0));
        assert_eq!(explicit.page(1).layout_override, PageLayout::Auto);
    }
}

/// Verifies that `PreviewOutput::composed()` matches the actual written PDF pages produced by
/// `scan-convert` when `matchPageSize` rescales a wider two-page spread onto a matched book canvas.
#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn matched_canvas_preview_matches_written_pdf_pages() {
    let dir = tempfile::tempdir().unwrap();
    // Pages 1..3 are normal spreads (800x560); page 4 is a wider spread (1200x560) whose halves
    // must be scaled down onto the matched canvas rather than clipped on the right.
    let normal = synthetic_spread_raster(800, 560, 36, 40);
    let wide = synthetic_spread_raster(1200, 560, 24, 40);
    let pdf_bytes = minimal_spread_pdf(&[
        (800, 560, &normal),
        (800, 560, &normal),
        (800, 560, &normal),
        (1200, 560, &wide),
    ]);
    let source = dir.path().join("synthetic-matched-spread.pdf");
    std::fs::write(&source, pdf_bytes).unwrap();
    let basis = Basis {
        input: source,
        generation: 0,
        file_revision: None,
        copy_of: None,
    };
    let options = Options {
        output_mode: OutputMode::Bw,
        layout_mode: LayoutMode::ForceTwoPage,
        match_page_size: true,
        ..Default::default()
    };
    let records = detect(&basis, &options);
    let shown = preview(&basis, &options, Some(&records), 4);
    assert_eq!(shown.outputs.len(), 2, "spread splits into two halves");
    let cleaned = cleanup(&basis, &options, &records, None, &Stop::default()).unwrap();
    assert_eq!(cleaned.summary.output_pages, 8);
    let written_basis = Basis {
        input: cleaned.output.path.clone(),
        generation: 0,
        file_revision: None,
        copy_of: None,
    };
    let raw_opts = Options::default();
    for (index, output) in shown.outputs.iter().enumerate() {
        let composed = output.composed();
        let written_page = 7 + index as u32;
        let rendered_written = preview(&written_basis, &raw_opts, None, written_page).original;
        let preview_aspect = f64::from(composed.width()) / f64::from(composed.height());
        let written_aspect =
            f64::from(rendered_written.width()) / f64::from(rendered_written.height());
        assert!(
            (preview_aspect - written_aspect).abs() < 0.03,
            "half {:?} aspect mismatch: preview={preview_aspect:.3} written={written_aspect:.3}",
            output.half()
        );
        let p_box = normalized_ink_bbox(&composed);
        let w_box = normalized_ink_bbox(&rendered_written);
        for (edge, p, w) in [
            ("left", p_box.0, w_box.0),
            ("right", p_box.1, w_box.1),
            ("top", p_box.2, w_box.2),
            ("bottom", p_box.3, w_box.3),
        ] {
            assert!(
                (p - w).abs() < 0.03,
                "half {:?} {edge} disagrees: preview={p_box:?} written={w_box:?} meta={}",
                output.half(),
                output.metadata
            );
        }
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn original_quality_cleanup_applies_an_unsaved_note_deletion() {
    use crate::{
        layout::PageBox,
        pilot_edit::{NoteDraft, PilotEdit},
    };

    let dir = tempfile::tempdir().unwrap();
    let basis = Basis {
        input: dir.path().join("scan.pdf"),
        generation: 0,
        file_revision: None,
        copy_of: None,
    };
    std::fs::write(&basis.input, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let page = PageBox {
        view_box: [0., 0., 595., 842.],
        rotation: 0,
        user_unit: 1.,
    };
    let mut edit = PilotEdit::new(basis.input.clone(), None);
    let mut note = NoteDraft::sticky(0, page, [100., 100.], "#ffc400").unwrap();
    note.text = "Saved scan note".into();
    edit.accept_sticky(note).unwrap();
    let (_scratch, seeded) = edit
        .output_edits([page].into())
        .apply(&basis.input, &crate::jobs::Stop::default(), None)
        .unwrap();
    let original = std::fs::read(seeded).unwrap();
    std::fs::write(&basis.input, &original).unwrap();

    let mut edit = PilotEdit::new(basis.input.clone(), None);
    let notes = PilotEdit::read_annotations(&basis.input).unwrap();
    assert_eq!(notes.len(), 1);
    let id = notes[0].identity.id.clone();
    edit.import(notes, &crate::engine::file_revision(&basis.input).unwrap())
        .unwrap();
    edit.remove(&id).unwrap();
    let options = Options {
        preserve_original_quality: true,
        crop: false,
        layout_mode: LayoutMode::ForceSingle,
        ..Default::default()
    };
    let records = detect(&basis, &options);
    let before = cleanup(&basis, &options, &records, None, &Stop::default()).unwrap();
    let notes = PilotEdit::read_annotations(&before.output.path).unwrap();
    assert_eq!(notes[0].fields["contents"], "Saved scan note");

    let edits = edit.output_edits([page].into());
    let input = &job::PreparedInput::new();
    let browsing = || jobs::Storage::Browsing(None, 1 << 30);
    for (storage, prepared, output_edits, pages) in [
        (jobs::Storage::Resume, None, Some(&edits), None),
        (browsing(), Some(input), Some(&edits), None),
        (browsing(), Some(input), None, Some(&[1][..])),
    ] {
        let output = job::convert(
            &jobs::app().unwrap(),
            1,
            job::Cleanup {
                storage,
                basis: &basis,
                output_edits,
                prepared,
                options: &options,
                records: &records,
                pages,
            },
            &Stop::default(),
            &mut |_| {},
        )
        .unwrap();
        assert!(
            PilotEdit::read_annotations(&output.output.path)
                .unwrap()
                .is_empty()
        );
    }
    let stop = Stop::default();
    assert!(edits.apply(&basis.input, &stop, Some(&mut 0)).is_err());
    // The 17th picture needs a second append. Enough room for the final PDF
    // alone must not let both private copies consume the same allowance.
    let mut edit = PilotEdit::new(basis.input.clone(), None);
    let png = crate::pilot_edit::recovery::tests::tiny_png();
    for _ in 0..17 {
        edit.accept_image(PilotEdit::image_draft(0, page, &png).unwrap())
            .unwrap();
    }
    let pictures = edit.output_edits([page].into());
    let write = |limit: &mut u64| pictures.apply(&basis.input, &stop, Some(limit));
    let (_scratch, pdf) = write(&mut (1 << 30)).unwrap();
    let room = pdf.metadata().unwrap().len() + 4096;
    let mut limit = room;
    assert!(write(&mut limit).is_err());
    assert!(limit < room, "the first batch must fit");
    assert_eq!(std::fs::read(&basis.input).unwrap(), original);
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn finished_scan_restarts_once() {
    use crate::{
        jobs::Output,
        pilot_edit::PilotEdit,
        store::{Store, drill::testing},
    };
    use std::{fs, io, process};
    const CHILD: &str = "EVB_SCAN_HANDOFF_CHILD";
    if let Some(root) = env::var_os(CHILD) {
        let root = PathBuf::from(root);
        let case = env::var("EVB_SCAN_HANDOFF_CASE").unwrap();
        let profile = root.join("profile");
        fs::create_dir_all(&profile).unwrap();
        if case == "fallback" {
            fs::write(profile.join("finished-v1"), b"blocked").unwrap();
        }
        let input = root.join("source.pdf");
        let mut pixels = vec![255; 256 * 256];
        pixels[3000..7000].fill(0);
        fs::write(&input, minimal_spread_pdf(&[(256, 256, &pixels)])).unwrap();
        let basis = Basis {
            input,
            generation: 1,
            file_revision: None,
            copy_of: None,
        };
        let options = whole_pages();
        let records = detect(&basis, &options);
        let name = root.join("cleaned.pdf");
        let store = Store::open(&root.join("store")).unwrap();
        let source = PilotEdit::new(basis.input.clone(), Some(store));
        let result = job::convert(
            &jobs::app().unwrap(),
            1,
            job::Cleanup {
                storage: jobs::Storage::Result(
                    profile.clone(),
                    serde_json::json!({"id":"finished-test","name":name,"revision":"one"}),
                ),
                basis: &basis,
                output_edits: None,
                prepared: None,
                options: &options,
                records: &records,
                pages: None,
            },
            &Stop::default(),
            &mut |_| {},
        )
        .unwrap();
        let out = result.output;
        fs::copy(&out.path, root.join("expected")).unwrap();
        let full = || Err(io::Error::from(io::ErrorKind::StorageFull));
        if case == "full" {
            testing::on("manifest-temp-written", full);
        }
        let recorded = out.validated(serde_json::json!({"name":name,"summary":result.summary}));
        testing::clear();
        if case == "full" {
            assert!(recorded.is_err());
            testing::on("copy-new-checked", full);
        }
        if case == "parent" {
            testing::on("generated-parent", full);
        }
        let made = source.adopt_scan(name, &out, "finished-test".into());
        match case.as_str() {
            "full" | "parent" => assert!(made.is_err()),
            "discarded" => {
                made.unwrap().retire(true).unwrap();
            }
            "fallback" | "commit" => {
                made.unwrap();
            }
            _ => unreachable!(),
        }
        process::exit(77);
    }
    let mut errors = Vec::new();
    for case in ["full", "commit", "fallback", "parent", "discarded"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let child = process::Command::new(env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "scan::process_tests::finished_scan_restarts_once",
                "--nocapture",
            ])
            .env(CHILD, root)
            .env("EVB_SCAN_HANDOFF_CASE", case)
            .output()
            .unwrap();
        if child.status.code() != Some(77) {
            errors.push(format!(
                "{case}: {}",
                String::from_utf8_lossy(&child.stderr)
            ));
            continue;
        }
        let profile = root.join("profile");
        let store = Store::open(&root.join("store")).unwrap();
        let slots = profile.join("finished-v1/engine-checkpoints");
        for entry in fs::read_dir(&slots).into_iter().flatten().flatten() {
            if case == "full" {
                assert!(!entry.path().join(".evb-checkpoint.json").exists());
                fs::File::options()
                    .write(true)
                    .open(entry.path().join(jobs::checkpoint::waiting::WAITING))
                    .unwrap()
                    .set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap();
            }
            if let Ok(record) = fs::File::options()
                .write(true)
                .open(entry.path().join(".evb-checkpoint.json"))
            {
                record
                    .set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap();
            }
        }
        if case == "parent" {
            assert!(
                fs::read_dir(&slots)
                    .unwrap()
                    .flatten()
                    .any(|s| s.path().join(jobs::checkpoint::waiting::WAITING).exists())
            );
        }
        let mut results = Output::recover(&profile, &store);
        if case == "fallback" {
            assert!(results.pop().unwrap().1.is_err());
            assert_eq!(store.document_ids().unwrap().len(), 1);
        }
        if case == "parent" {
            assert_eq!(results.pop().unwrap().1.unwrap()["verify"], true);
        }
        let expected = usize::from(case == "full");
        if results.len() != expected {
            errors.push(format!(
                "{case}: {} offered, expected {expected}",
                results.len()
            ));
            continue;
        }
        if case == "full" {
            let (dir, receipt) = results.pop().unwrap();
            let receipt = receipt.unwrap();
            assert!(receipt["summary"].is_null());
            let path = dir.join(receipt["file"].as_str().unwrap());
            assert_eq!(crate::engine::read_page_sizes(&path).unwrap().page_count, 1);
            assert_eq!(
                fs::read(&path).unwrap(),
                fs::read(root.join("expected")).unwrap()
            );
            let made =
                jobs::checkpoint::waiting::act(&store, &dir, receipt.clone(), false, |selected| {
                    let jobs::checkpoint::waiting::Selected::Pdf { file: path, id } = selected
                    else {
                        panic!()
                    };
                    assert_eq!(crate::engine::read_page_sizes(path).unwrap().page_count, 1);
                    PilotEdit::generated_as(&store, root.join("cleaned.pdf"), path, Some(id))
                        .map_err(|e| io::Error::other(e.to_string()))
                })
                .unwrap()
                .unwrap();
            assert_eq!(
                fs::read(made.working().unwrap().path.clone()).unwrap(),
                fs::read(root.join("expected")).unwrap()
            );
            assert!(Output::recover(&profile, &store).is_empty());
            assert_eq!(store.document_ids().unwrap().len(), 1);
        }
    }
    assert!(errors.is_empty(), "{errors:?}");
}
