use evb_native_support::job::Host;
use evb_scan_job::*;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
};
struct Files {
    dir: PathBuf,
    src: PathBuf,
}
impl Files {
    fn input_file(&self, i: usize) -> PathBuf {
        if i == 0 {
            self.src.clone()
        } else {
            self.dir.join("records")
        }
    }
}
impl Host for Files {
    fn input_len(&self, i: usize) -> io::Result<u64> {
        Ok(fs::metadata(self.input_file(i))?.len())
    }
    fn read_at(&self, i: usize, o: u64, b: &mut [u8]) -> io::Result<()> {
        let mut f = File::open(self.input_file(i))?;
        f.seek(SeekFrom::Start(o))?;
        f.read_exact(b)
    }
    fn create(&self, n: &str) -> io::Result<Box<dyn Write + '_>> {
        Ok(Box::new(File::create(self.dir.join(n))?))
    }
    fn scratch(&self, n: &str) -> io::Result<Option<Vec<u8>>> {
        self.dir
            .join(n)
            .exists()
            .then(|| fs::read(self.dir.join(n)))
            .transpose()
    }
    fn rename(&self, a: &str, b: &str) -> io::Result<()> {
        fs::rename(self.dir.join(a), self.dir.join(b))
    }
    fn remove(&self, n: &str) -> io::Result<()> {
        fs::remove_file(self.dir.join(n))
    }
    fn progress(&self, c: u32, t: u32) -> io::Result<()> {
        eprintln!("{c}/{t}");
        Ok(())
    }
    fn workers(&self) -> usize {
        2
    }
}

#[test]
fn scan_and_resume() -> Result<(), Box<dyn std::error::Error>> {
    let host = Files {
        dir: std::env::temp_dir().join(format!("scan-{}", std::process::id())),
        src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/electron/test-scanned.pdf"),
    };
    fs::create_dir(&host.dir)?;
    let settings = serde_json::json!({"layoutMode":"auto","outputMode":"auto","crop":true,"matchPageSize":true,"pageAlignment":"ink","marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
    let detection = DetectOptions {
        settings: settings.clone(),
    };
    let report = detect(&host, &detection)?;
    assert_eq!(report.page_count, 1);
    assert_eq!(
        report.placement_anchor_summary.as_ref().unwrap()["schemaVersion"],
        2
    );
    host.rename("output", "records")?;
    let calibrated = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            calibrate: Some(true),
            pages: Some(vec![1]),
            ..Default::default()
        },
    )?;
    assert_eq!(calibrated.page_count, 1);
    assert!(host.scratch("output")?.is_none());
    assert_eq!(
        calibrated.placement_anchor_summary,
        report.placement_anchor_summary
    );
    assert!(calibrated.placement_anchors.as_ref().unwrap()["full"]["yNormalized"].is_f64());
    detect(&host, &detection)?;
    assert_eq!(host.scratch("output")?, host.scratch("records")?);
    let record = host.input(1)?;
    let offset = u64::from_le_bytes(record[..8].try_into()?) as usize;
    let verdict: serde_json::Value = serde_json::from_slice(&record[offset..])?;
    assert_eq!(verdict["classification"], "single-uncut-page");
    assert_eq!(verdict["recommendedOutputMode"], "bw");
    let options = ConvertOptions {
        settings,
        detection: Some(true),
        ..Default::default()
    };
    let report = convert(&host, &options)?;
    assert_eq!(report.summary.unwrap().output_pages, 1);
    assert_eq!(report.output_mappings[0]["half"], "full");
    let pdf = host.scratch("output")?.unwrap();
    assert_eq!(evb_pdf_page_ops::ScanSource::open(&pdf)?.page_count(), 1);
    let report = convert(&host, &options)?;
    assert_eq!(report.summary.unwrap().input_pages, 1);
    // Each publication gets a fresh trailer ID. All page objects, streams,
    // offsets and the remaining trailer must be identical on resume.
    fn omit_id(mut bytes: Vec<u8>) -> Vec<u8> {
        while let Some(start) = bytes.windows(5).rposition(|b| b == b"/ID[<") {
            let end = bytes[start..].iter().position(|b| *b == b']').unwrap() + start;
            bytes.drain(start..=end);
        }
        bytes
    }
    assert_eq!(omit_id(host.scratch("output")?.unwrap()), omit_id(pdf));
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn detect_reuses_preserved_checkpoints_without_reanalyzing(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::cell::RefCell;

    struct TrackingHost {
        dir: PathBuf,
        src: PathBuf,
        cancel_after_progress: Option<u32>,
        writes: RefCell<Vec<String>>,
        progress_events: RefCell<Vec<(u32, u32)>>,
    }

    impl Host for TrackingHost {
        fn input_len(&self, _i: usize) -> io::Result<u64> {
            Ok(fs::metadata(&self.src)?.len())
        }
        fn read_at(&self, _i: usize, o: u64, b: &mut [u8]) -> io::Result<()> {
            let mut f = File::open(&self.src)?;
            f.seek(SeekFrom::Start(o))?;
            f.read_exact(b)
        }
        fn create(&self, n: &str) -> io::Result<Box<dyn Write + '_>> {
            self.writes.borrow_mut().push(n.to_owned());
            Ok(Box::new(File::create(self.dir.join(n))?))
        }
        fn scratch(&self, n: &str) -> io::Result<Option<Vec<u8>>> {
            self.dir
                .join(n)
                .exists()
                .then(|| fs::read(self.dir.join(n)))
                .transpose()
        }
        fn rename(&self, a: &str, b: &str) -> io::Result<()> {
            fs::rename(self.dir.join(a), self.dir.join(b))
        }
        fn remove(&self, n: &str) -> io::Result<()> {
            fs::remove_file(self.dir.join(n))
        }
        fn progress(&self, c: u32, t: u32) -> io::Result<()> {
            self.progress_events.borrow_mut().push((c, t));
            if self.cancel_after_progress == Some(c) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        }
        fn workers(&self) -> usize {
            1
        }
    }

    let dir = std::env::temp_dir().join(format!("scan-detect-resume-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/document-ops-cleanup-two.pdf");
    let settings = serde_json::json!({"layoutMode":"auto","outputMode":"auto","crop":true,"matchPageSize":true,"pageAlignment":"ink","marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
    let opts = DetectOptions { settings };

    // 1. Interrupt after page 1 finishes analysis.
    let first = TrackingHost {
        dir: dir.clone(),
        src: src.clone(),
        cancel_after_progress: Some(1),
        writes: RefCell::new(Vec::new()),
        progress_events: RefCell::new(Vec::new()),
    };
    assert!(detect(&first, &opts).is_err());
    assert!(first
        .writes
        .borrow()
        .iter()
        .any(|w| w.starts_with("analysis-false-0-")));

    // 2. Resume to completion: page 0 analysis is reused without recomputing it.
    let resumed = TrackingHost {
        dir: dir.clone(),
        src: src.clone(),
        cancel_after_progress: None,
        writes: RefCell::new(Vec::new()),
        progress_events: RefCell::new(Vec::new()),
    };
    let report_resumed = detect(&resumed, &opts)?;
    assert_eq!(report_resumed.page_count, 2);
    assert!(
        !resumed
            .writes
            .borrow()
            .iter()
            .any(|w| w.starts_with("analysis-false-0-")),
        "resumed run must not re-analyze page 0: {:?}",
        resumed.writes.borrow()
    );
    let record0_before = fs::read(dir.join("record-0"))?;
    let record1_before = fs::read(dir.join("record-1"))?;
    let output_before = fs::read(dir.join("output"))?;

    // 3. Replay with all record-* preserved: zero analysis or record-* overwrites.
    let replay = TrackingHost {
        dir: dir.clone(),
        src: src.clone(),
        cancel_after_progress: None,
        writes: RefCell::new(Vec::new()),
        progress_events: RefCell::new(Vec::new()),
    };
    let report_replay = detect(&replay, &opts)?;
    assert_eq!(report_replay.page_count, 2);
    assert_eq!(
        report_replay.placement_anchor_summary,
        report_resumed.placement_anchor_summary
    );
    assert_eq!(
        replay.writes.borrow().as_slice(),
        ["output"],
        "preserved window records must not be re-analyzed or overwritten"
    );
    assert_eq!(fs::read(dir.join("record-0"))?, record0_before);
    assert_eq!(fs::read(dir.join("record-1"))?, record1_before);
    assert_eq!(fs::read(dir.join("output"))?, output_before);

    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn zoom_replays_one_viewport_on_the_source_grid() -> Result<(), Box<dyn std::error::Error>> {
    let host = Files {
        dir: std::env::temp_dir().join(format!("scan-tile-{}", std::process::id())),
        src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/electron/test-scanned.pdf"),
    };
    fs::create_dir(&host.dir)?;
    let options = ConvertOptions {
        settings: serde_json::json!({"layoutMode":"force-single","outputMode":"grayscale","matchPageSize":false,"crop":false,"pageOverrides":{}}),
        preview: Some(1),
        preview_dpi: Some(36),
        review: Some(
            serde_json::json!({"detail":{"outputMode":"grayscale","viewports":{"full":{"rotationDegrees":0,"xNormalized":0.25,"yNormalized":0.25,"widthNormalized":0.5,"heightNormalized":0.5}}}}),
        ),
        ..Default::default()
    };
    let result = convert(&host, &options)?.preview.unwrap();
    let leaf = &result["outputs"][0];
    let region = &leaf["metadata"]["renderRegion"];
    assert_eq!(leaf["metadata"]["renderDpi"].as_f64(), Some(72.));
    let bytes = host.scratch("output")?.unwrap();
    let offset = result["rawLength"].as_u64().unwrap() as usize;
    let tile = &bytes[offset..];
    assert_eq!(tile.len(), leaf["length"].as_u64().unwrap() as usize);
    assert_eq!(&tile[..8], b"\x89PNG\r\n\x1a\n");
    for (k, start) in [("widthPx", 16), ("heightPx", 20)] {
        let n = u32::from_be_bytes(tile[start..start + 4].try_into()?);
        assert_eq!(region[k].as_f64(), Some(f64::from(n)));
        assert!(
            n > 0
                && f64::from(n)
                    < leaf["metadata"][if k == "widthPx" {
                        "outputWidthPx"
                    } else {
                        "outputHeightPx"
                    }]
                    .as_f64()
                    .unwrap()
        );
    }
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn facing_print_frame_calibration_preview_and_partial_export(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    let dir = std::env::temp_dir().join(format!("scan-facing-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("facing.pdf");

    // 8-page facing fixture (same geometry as createScanCleanupFacingFixture.ts at 0.5x scale,
    // with 5 full training spreads on both left and right sides).
    let leaf = 375usize;
    let width = 2 * leaf;
    let height = 550usize;
    let fill_rect = |pixels: &mut [u8], x: usize, y: usize, w: usize, h: usize, shade: u8| {
        for row in y..(y + h).min(height) {
            let start = row * width + x.min(width);
            let end = row * width + (x + w).min(width);
            pixels[start..end].fill(shade);
        }
    };
    let draw_line = |pixels: &mut [u8], x: usize, y: usize, columns: usize| {
        for col in 0..columns {
            let stem = x + col * 10;
            let punct = col % 7 == 6;
            fill_rect(
                pixels,
                stem,
                y + if punct { 4 } else { (col % 4) / 2 },
                if punct { 2 } else { 4 },
                if punct { 2 } else { 7 },
                22,
            );
            if !punct {
                fill_rect(pixels, stem + 4, y + 4, 3 + (col % 3) / 2, 2, 22);
            }
        }
    };
    let mut page_images: Vec<Vec<u8>> = Vec::with_capacity(8);
    for source in 1..=8usize {
        let mut pixels = vec![255u8; width * height];
        for side in [0usize, leaf] {
            if source == 8 {
                if side == 0 {
                    draw_line(&mut pixels, 135, 202, 11);
                    draw_line(&mut pixels, 150, 233, 8);
                }
                continue;
            }
            if source == 7 && side == leaf {
                fill_rect(&mut pixels, leaf + 6, 130, 240, 3, 22);
                fill_rect(&mut pixels, leaf + 6, 360, 240, 3, 22);
                fill_rect(&mut pixels, leaf + 6, 130, 3, 233, 22);
                fill_rect(&mut pixels, leaf + 243, 130, 3, 233, 22);
                for band in 0..8 {
                    fill_rect(
                        &mut pixels,
                        leaf + 21,
                        153 + band * 24,
                        205,
                        14,
                        (70 + band * 16) as u8,
                    );
                }
                draw_line(&mut pixels, leaf + 8, 377, 9);
                continue;
            }
            draw_line(&mut pixels, side + 162, 62, 6);
            for row in 0..16 {
                let narrow = source == 1 && side == 0;
                let cols = if narrow { 9 } else { 25 } - usize::from(row % 5 == 4) * 3;
                draw_line(&mut pixels, side + 62, 105 + row * 21, cols);
            }
        }
        let mut pgm = format!("P5\n{width} {height}\n255\n").into_bytes();
        pgm.extend_from_slice(&pixels);
        page_images.push(pgm);
    }
    let page_size = PdfPageSize {
        width_points: width as f64 * 72.0 / 75.0,
        height_points: height as f64 * 72.0 / 75.0,
    };
    let specs: Vec<PageSpec<_>> = page_images
        .iter()
        .map(|data| PageSpec::Image {
            page_size: Some(page_size),
            placement: None,
            rotation_degrees: 0,
            image: ImageSpec {
                source: InputSource::Bytes {
                    file_name: "facing.pgm",
                    data,
                },
                compression: ImageCompression::Auto,
                processing: ImageProcessing::None,
                size_guardrail: None,
            },
            frames: FramePolicy::ExactlyOne,
        })
        .collect();
    let pdf_bytes = write_pdf(Vec::new(), specs, &PdfBuildOptions::default(), |_| {})?;
    fs::write(&src, pdf_bytes)?;

    let host = Files {
        dir: dir.clone(),
        src,
    };
    let settings = serde_json::json!({
        "layoutMode": "auto",
        "outputMode": "bw",
        "crop": true,
        "matchPageSize": true,
        "pageAlignment": "ink",
        "marginsMm": { "leftMm": 5, "topMm": 5, "rightMm": 5, "bottomMm": 5 },
        "pageOverrides": {}
    });
    let det_report = detect(
        &host,
        &DetectOptions {
            settings: settings.clone(),
        },
    )?;
    assert_eq!(det_report.page_count, 8);
    let summary = det_report.placement_anchor_summary.as_ref().unwrap();
    let frames = summary["printFrames"].as_array().unwrap();
    assert!(
        frames.iter().any(|f| f["half"] == "left") && frames.iter().any(|f| f["half"] == "right"),
        "expected left and right print frames, got {summary}"
    );
    host.rename("output", "records")?;

    // Report-only calibration creates no output file and returns horizontal print-frame anchor.
    let cal = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            calibrate: Some(true),
            pages: Some(vec![1]),
            ..Default::default()
        },
    )?;
    assert!(host.scratch("output")?.is_none());
    let anchors = cal.placement_anchors.as_ref().unwrap();
    assert_eq!(anchors["left"]["x"]["landmark"], "body-left");

    // On a full spread (page 2), both halves match their print frames, and overriding left to
    // top-center drops left while preserving right's print-frame anchor.
    let cal_p2 = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            calibrate: Some(true),
            pages: Some(vec![2]),
            review: Some(serde_json::json!({ "placementAnchorSummary": summary })),
            ..Default::default()
        },
    )?;
    assert!(host.scratch("output")?.is_none());
    assert_eq!(
        cal_p2.placement_anchors.as_ref().unwrap()["left"]["x"]["landmark"],
        "body-left"
    );
    assert_eq!(
        cal_p2.placement_anchors.as_ref().unwrap()["right"]["x"]["landmark"],
        "body-left"
    );

    let mut edited = settings.clone();
    edited["pageOverrides"]["2"] =
        serde_json::json!({ "placementOverrides": { "left": "top-center" } });
    let cal_edited = convert(
        &host,
        &ConvertOptions {
            settings: edited,
            detection: Some(true),
            calibrate: Some(true),
            pages: Some(vec![2]),
            ..Default::default()
        },
    )?;
    assert!(host.scratch("output")?.is_none());
    assert!(cal_edited.placement_anchors.as_ref().unwrap()["left"].is_null());
    assert_eq!(
        cal_edited.placement_anchors.as_ref().unwrap()["right"]["x"]["landmark"],
        "body-left"
    );

    // Preview and partial CLI-style export (without precomputed summary) place page 1 identically.
    let preview = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            preview: Some(1),
            review: Some(serde_json::json!({ "placementAnchorSummary": summary })),
            ..Default::default()
        },
    )?
    .preview
    .unwrap();
    let preview_left_x = preview["outputs"][0]["metadata"]["placementOffsetXPx"]
        .as_f64()
        .unwrap();
    let preview_right_x = preview["outputs"][1]["metadata"]["placementOffsetXPx"]
        .as_f64()
        .unwrap();
    assert!(
        (preview_left_x - preview_right_x).abs() <= 4.0,
        "narrow left index should align with right body edge: left={preview_left_x} right={preview_right_x}"
    );

    // Partial export with detection only (no supplied summary) calibrates over all 7 pages.
    let partial = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            diagnostics: Some(true),
            pages: Some(vec![1]),
            ..Default::default()
        },
    )?;
    assert_eq!(partial.summary.as_ref().unwrap().output_pages, 2);
    let partial_left_x = partial.per_page_stream_sizes[0]["renderGeometry"]["placementOffsetXPx"]
        .as_f64()
        .unwrap();
    let partial_right_x = partial.per_page_stream_sizes[1]["renderGeometry"]["placementOffsetXPx"]
        .as_f64()
        .unwrap();
    assert!(
        (partial_left_x - partial_right_x).abs() <= 4.0,
        "partial export should align narrow left index with right body edge: left={partial_left_x} right={partial_right_x}"
    );

    fs::remove_dir_all(dir)?;
    Ok(())
}

/// Base CLI d2e9dc541d with no option flags, using its desktop worker bundles.
#[test]
fn desktop_cli_summaries() -> Result<(), Box<dyn std::error::Error>> {
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("../../protocol-fixtures/scan-cli.json"))?;
    for (i, case) in golden["cases"].as_array().unwrap().iter().enumerate() {
        let host = Files {
            dir: std::env::temp_dir().join(format!("scan-cli-{}-{i}", std::process::id())),
            src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures")
                .join(case["fixture"].as_str().unwrap()),
        };
        fs::create_dir(&host.dir)?;
        let settings = golden["settings"].clone();
        detect(
            &host,
            &DetectOptions {
                settings: settings.clone(),
            },
        )?;
        host.rename("output", "records")?;
        let report = convert(
            &host,
            &ConvertOptions {
                settings,
                detection: Some(true),
                diagnostics: Some(true),
                ..Default::default()
            },
        )?;
        assert_eq!(serde_json::to_value(report.summary)?, case["summary"]);
        assert_eq!(
            serde_json::to_value(report.output_mappings)?,
            case["mappings"]
        );
        let modes: Vec<_> = report
            .per_page_stream_sizes
            .iter()
            .map(|row| &row["semanticMode"])
            .collect();
        assert_eq!(serde_json::to_value(modes)?, case["modes"]);
        fs::remove_dir_all(host.dir)?;
    }
    Ok(())
}
