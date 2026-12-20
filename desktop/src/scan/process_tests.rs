//! Scan cleanup against the real engine, without a window (section 11.2). Run with evb-engine beside
//! the test executable and `EVB_SCAN_CHECK_DIR` naming a folder holding `one-page.pdf` and
//! `two-pages.pdf` (`tests/fixtures/electron/scans/reckendorf-1895-scan-{1-page,2-pages}.pdf`).
use super::{
    job::{self, Basis, Layout, Records},
    settings::{Binarization, LayoutMode, Options, OutputMode, Rect},
};
use crate::jobs::{self, Stop};
use std::{env, path::PathBuf, sync::mpsc, thread, time::Duration};

fn fixture(name: &str) -> Basis {
    let input = PathBuf::from(env::var_os("EVB_SCAN_CHECK_DIR").unwrap()).join(name);
    assert!(input.exists(), "{} is missing", input.display());
    Basis {
        input,
        generation: 0,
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

fn preview(basis: &Basis, options: &Options, records: Option<&Records>, page: u32) -> job::Preview {
    job::preview(
        &jobs::app().unwrap(),
        1,
        basis,
        options,
        records,
        page,
        &Stop::default(),
    )
    .unwrap_or_else(|error| panic!("preview failed: {error:?}"))
}

fn px(metadata: &serde_json::Value, key: &str) -> f64 {
    metadata[key]
        .as_f64()
        .unwrap_or_else(|| panic!("{key} in {metadata}"))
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
    assert!(shown.detected);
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
    let provisional = preview(&basis, &forced, Some(&records), 1);
    assert!(!provisional.detected);
    // A new generation of the same file is other bytes.
    let next = Basis {
        generation: 1,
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
            basis,
            options,
            records,
            pages,
        },
        stop,
        &mut |_, _| {},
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
    let keep = PathBuf::from(env::var_os("EVB_SCAN_CHECK_DIR").unwrap()).join("cleaned.pdf");
    std::fs::copy(&cleaned.output.path, &keep).unwrap();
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
            basis: &basis,
            options: &options,
            records: &records,
            pages: None,
        },
        &stop,
        &mut |_, _| stopping.stop(),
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
    let cleaned = root.join("cleaned.pdf");
    assert!(
        cleaned.exists(),
        "run cleanup_writes_a_checked_output_and_leaves_the_source first"
    );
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
    let json = std::process::Command::new("qpdf")
        .args([
            "--json=2",
            "--json-key=outlines",
            "--json-key=pagelabels",
            "--json-key=pages",
        ])
        .arg(&cleaned.output.path)
        .output()
        .unwrap();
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
