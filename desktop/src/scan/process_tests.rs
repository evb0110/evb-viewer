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
