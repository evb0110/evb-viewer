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
fn detect_records(
    host: &impl Host,
    settings: &serde_json::Value,
) -> Result<Report, Box<dyn std::error::Error>> {
    let report = detect(
        host,
        &DetectOptions {
            settings: settings.clone(),
        },
    )?;
    host.rename("output", "records")?;
    Ok(report)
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
    fn scratch_len(&self, n: &str) -> io::Result<Option<u64>> {
        match fs::metadata(self.dir.join(n)) {
            Ok(meta) => Ok(Some(meta.len())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }
    fn read_scratch_at(&self, n: &str, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut f = File::open(self.dir.join(n))?;
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(buf)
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
        fail_record_write: bool,
        shorten_after_first: bool,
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
            if self.fail_record_write && n == "record-1.part" {
                return Err(io::ErrorKind::StorageFull.into());
            }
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
            if self.shorten_after_first && c == 1 {
                File::options().write(true).open(&self.src)?.set_len(0)?;
            }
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
        fail_record_write: false,
        shorten_after_first: false,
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
        fail_record_write: false,
        shorten_after_first: false,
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
        fail_record_write: false,
        shorten_after_first: false,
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

    // Scratch read faults must abort. On resume, refresh only the obsolete
    // record, keeping the other page and the completed analysis checkpoints.
    let path = dir.join("record-1");
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    let error = detect(&replay, &opts).err().unwrap();
    assert!(error.is::<io::Error>(), "{error}");
    fs::remove_dir(&path)?;
    for stale in [
        serde_json::json!({"pageNumber":2,"inspectionError":"unavailable"}),
        serde_json::json!({"pageNumber":2,"alternateView":true}),
    ] {
        fs::write(&path, serde_json::to_vec(&stale)?)?;
        replay.writes.borrow_mut().clear();
        assert_eq!(detect(&replay, &opts)?.page_count, 2);
        assert_eq!(fs::read(&path)?, record1_before);
        assert_eq!(fs::read(dir.join("output"))?, output_before);
        assert_eq!(
            replay.writes.borrow().as_slice(),
            ["record-1.part", "output"]
        );
    }

    // Full disk during the second record publication may leave completed
    // analysis checkpoints, but must never publish a failed-page record.
    fs::remove_file(&path)?;
    fs::remove_file(dir.join("output"))?;
    let full = TrackingHost {
        dir: dir.clone(),
        src: src.clone(),
        cancel_after_progress: None,
        fail_record_write: true,
        shorten_after_first: false,
        writes: RefCell::new(Vec::new()),
        progress_events: RefCell::new(Vec::new()),
    };
    let error = detect(&full, &opts).err().unwrap();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::StorageFull
    );
    assert!(!path.exists());
    assert!(!dir.join("output").exists());
    assert_eq!(fs::read(dir.join("record-0"))?, record0_before);
    // Restore storage and use the same job. The successful records, not a
    // fabricated page error, survive the retry.
    assert_eq!(detect(&replay, &opts)?.page_count, 2);
    assert_eq!(fs::read(&path)?, record1_before);
    assert_eq!(fs::read(dir.join("output"))?, output_before);

    // A real snapshot read after its first page is cut short. Restore the
    // original bytes before retrying the same job.
    let short_dir = dir.join("short");
    fs::create_dir(&short_dir)?;
    let bytes = build_vector_pages_pdf(&[
        (300., 400., "0 g 30 40 70 80 re f".into()),
        (
            300.,
            400.,
            format!("0 g 40 50 60 80 re f\n%{}\n", "x".repeat(1 << 20)),
        ),
    ]);
    let short_src = short_dir.join("source.pdf");
    fs::write(&short_src, &bytes)?;
    let short = TrackingHost {
        dir: short_dir.clone(),
        src: short_src.clone(),
        cancel_after_progress: None,
        fail_record_write: false,
        shorten_after_first: true,
        writes: RefCell::new(Vec::new()),
        progress_events: RefCell::new(Vec::new()),
    };
    let error = detect(&short, &opts)
        .map(|report| report.page_count)
        .expect_err("short snapshot must stop the job");
    assert!(
        evb_native_support::job::is_io_failure(error.as_ref()),
        "{error}"
    );
    assert!(!short_dir.join("record-1").exists());
    assert!(!short_dir.join("output").exists());
    fs::write(&short_src, bytes)?;
    let resumed_short = TrackingHost {
        shorten_after_first: false,
        ..short
    };
    resumed_short.writes.borrow_mut().clear();
    assert_eq!(detect(&resumed_short, &opts)?.page_count, 2);
    assert!(!resumed_short
        .writes
        .borrow()
        .iter()
        .any(|w| w.starts_with("analysis-false-0-")));
    for index in 0..2 {
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(short_dir.join(format!("record-{index}")))?)?;
        assert!(record["inspectionError"].is_null());
    }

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
        detect_records(&host, &settings)?;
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

/// The renderer takes no page with more than 64 MiB of picture data.
#[test]
fn a_page_with_too_much_picture_data_is_named_in_the_error(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("scan-large-page-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let rgb = vec![224u8; 4_800 * 5_000 * 3];
    assert!(rgb.len() > 64 * 1024 * 1024);
    let host = Files {
        src: dir.join("source.pdf"),
        dir: dir.clone(),
    };
    fs::write(
        &host.src,
        build_image_and_text_pdf(&rgb, 4_800, 5_000, 576., 600., None, None),
    )?;
    drop(rgb);
    let detection = DetectOptions {
        settings: serde_json::json!({"layoutMode":"force-single","outputMode":"color","crop":true,"matchPageSize":false,"marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}}),
    };
    // The page is damaged for this tool, the rest of the document is not.
    detect(&host, &detection)?;
    let record: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("record-0"))?)?;
    let error = record["inspectionError"]
        .as_str()
        .expect("the page is refused");
    assert!(error.starts_with("Page 1: "), "{error}");
    fs::remove_dir_all(dir)?;
    Ok(())
}

fn write_pdf_objects(objects: &[(u32, Vec<u8>)], root_id: u32) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let max_id = objects.iter().map(|(id, _)| *id).max().unwrap_or(0);
    let mut offsets = vec![0usize; max_id as usize + 1];
    for (id, body) in objects {
        offsets[*id as usize] = pdf.len();
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_start = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
    for offset in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root_id} 0 R >>\nstartxref\n{xref_start}\n%%EOF\n",
            max_id + 1
        )
        .as_bytes(),
    );
    pdf
}

fn build_image_and_text_pdf(
    rgb: &[u8],
    width_px: u32,
    height_px: u32,
    width_pt: f64,
    height_pt: f64,
    crop_box: Option<[f64; 4]>,
    text_label: Option<(f64, f64, &str)>,
) -> Vec<u8> {
    let mut img_obj = format!(
        "<< /Type /XObject /Subtype /Image /Width {width_px} /Height {height_px} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
        rgb.len()
    )
    .into_bytes();
    img_obj.extend_from_slice(rgb);
    img_obj.extend_from_slice(b"\nendstream");

    let mut content = format!("q {width_pt:.4} 0 0 {height_pt:.4} 0 0 cm /Im0 Do Q\n");
    if let Some((x, y, label)) = text_label {
        content.push_str(&format!(
            "BT /F1 10 Tf 0 0 0 rg {x:.4} {y:.4} Td ({label}) Tj ET\n"
        ));
    }
    let content_obj = format!(
        "<< /Length {} >>\nstream\n{content}endstream",
        content.len()
    )
    .into_bytes();

    let crop_entry = crop_box
        .map(|[x0, y0, x1, y1]| format!(" /CropBox [{x0:.4} {y0:.4} {x1:.4} {y1:.4}]"))
        .unwrap_or_default();
    let page_obj = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width_pt:.4} {height_pt:.4}]{crop_entry} /Resources << /XObject << /Im0 4 0 R >> /Font << /F1 5 0 R >> >> /Contents 6 0 R >>"
    )
    .into_bytes();

    write_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (3, page_obj),
            (4, img_obj),
            (
                5,
                b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            ),
            (6, content_obj),
        ],
        1,
    )
}

fn build_vector_pages_pdf(pages: &[(f64, f64, String)]) -> Vec<u8> {
    let mut objects: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, Vec::new()),
        (
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ),
    ];
    let mut kids = Vec::new();
    let mut next_id = 4u32;
    for (w, h, stream) in pages {
        let page_id = next_id;
        let content_id = next_id + 1;
        next_id += 2;
        kids.push(format!("{page_id} 0 R"));
        objects.push((
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w:.4} {h:.4}] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        ));
        objects.push((
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            )
            .into_bytes(),
        ));
    }
    objects[1].1 = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    )
    .into_bytes();
    write_pdf_objects(&objects, 1)
}

fn count_dark_pixels_in_png(bytes: &[u8]) -> Result<(u32, u32, usize), Box<dyn std::error::Error>> {
    let decoded = evb_scan_cleanup::io::raster::decode_image_bytes(bytes, 45_000_000, 40_000)?;
    let rgb = &decoded.rgb;
    let dark = rgb
        .data()
        .chunks_exact(3)
        .filter(|px| {
            let gray =
                (u16::from(px[0]) * 77 + u16::from(px[1]) * 150 + u16::from(px[2]) * 29) >> 8;
            gray < 200
        })
        .count();
    Ok((rgb.width() as u32, rgb.height() as u32, dark))
}

struct PagePixelStats {
    dark: usize,
    min_gray: u8,
    max_gray: u8,
}

fn render_pdf_page_dark_pixels(
    pdf: &[u8],
    page_number: u32,
    dpi: u32,
) -> Result<PagePixelStats, Box<dyn std::error::Error>> {
    let mut src = evb_pdf_page_ops::ScanSource::open(pdf)?;
    let info: serde_json::Value = serde_json::from_slice(&src.inspect(page_number, page_number)?)?;
    let p = &info["pages"][0];
    let w_pt = p["widthPoints"].as_f64().unwrap();
    let h_pt = p["heightPoints"].as_f64().unwrap();
    let x_pt = p["xPoints"].as_f64().unwrap_or(0.);
    let y_pt = p["yPoints"].as_f64().unwrap_or(0.);
    let w_px = (w_pt * f64::from(dpi) / 72.).round().max(1.) as u32;
    let h_px = (h_pt * f64::from(dpi) / 72.).round().max(1.) as u32;
    let slice_bytes = src.slice(page_number, evb_pdf_tile::MAX_PDF_BYTES)?.bytes;
    let mut slice = evb_pdf_tile::SinglePageSlice::open(slice_bytes).map_err(|e| e.to_string())?;
    let sx = f64::from(w_px) / w_pt;
    let sy = f64::from(h_px) / h_pt;
    let matrix = [sx, 0., 0., -sy, -x_pt * sx, (y_pt + h_pt) * sy];
    let rgba = slice
        .render_tile(
            w_px,
            h_px,
            evb_pdf_tile::TileBackground::OpaqueWhite,
            matrix,
        )
        .and_then(evb_pdf_tile::Rendered::complete)
        .map_err(|e| e.to_string())?;
    let mut dark = 0usize;
    let mut min_gray = 255u8;
    let mut max_gray = 0u8;
    for px in rgba.chunks_exact(4) {
        let gray =
            ((u16::from(px[0]) * 77 + u16::from(px[1]) * 150 + u16::from(px[2]) * 29) >> 8) as u8;
        min_gray = min_gray.min(gray);
        max_gray = max_gray.max(gray);
        if gray < 200 {
            dark += 1;
        }
    }
    Ok(PagePixelStats {
        dark,
        min_gray,
        max_gray,
    })
}

#[test]
fn inspection_failure_stays_with_its_page() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("scan-inspection-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let host = Files {
        src: dir.join("source.pdf"),
        dir: dir.clone(),
    };
    let page = (144., 216., "0 g 30 30 60 90 re f".to_owned());
    let mut pdf =
        lopdf::Document::load_mem(&build_vector_pages_pdf(&[page.clone(), page.clone(), page]))?;
    let bad = pdf.get_pages()[&2];
    let damaged = pdf.get_object_mut(bad)?.as_dict_mut()?;
    damaged.set("Annots", 42);
    damaged.set(
        "CropBox",
        vec![10.into(), 20.into(), 130.into(), 200.into()],
    );
    pdf.save(&host.src)?;
    let settings =
        serde_json::json!({"layoutMode":"auto","outputMode":"color","matchPageSize":false});
    let mut options = ConvertOptions {
        settings: settings.clone(),
        pages: Some(vec![1, 3]),
        ..Default::default()
    };
    assert_eq!(convert(&host, &options)?.summary.unwrap().output_pages, 2);
    host.remove("page-1")?;
    host.remove("page-3")?;
    detect(&host, &DetectOptions { settings })?;
    host.rename("output", "records")?;
    let record = |i| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        Ok(serde_json::from_slice(
            &host.scratch(&format!("record-{i}"))?.unwrap(),
        )?)
    };
    let failed = record(1)?;
    assert_eq!(failed["pageNumber"], 2);
    let view = &failed["sourcePageMetadata"];
    assert_eq!(view["renderBox"], "cropbox");
    assert_eq!(
        (
            view["xPoints"].as_f64(),
            view["yPoints"].as_f64(),
            view["widthPoints"].as_f64(),
            view["heightPoints"].as_f64()
        ),
        (Some(10.), Some(20.), Some(120.), Some(180.))
    );
    assert!(record(0)?["inspectionError"].is_null());
    assert!(record(2)?["inspectionError"].is_null());
    let reason = failed["inspectionError"].as_str().unwrap();
    assert!(
        reason.contains("Page 2") && reason.contains("/Annots"),
        "{reason}"
    );
    assert_eq!(record(2)?["pageNumber"], 3);
    options.detection = Some(true);
    options.settings["matchPageSize"] = true.into();
    assert_eq!(convert(&host, &options)?.summary.unwrap().output_pages, 2);
    host.remove("page-1")?;
    host.remove("page-3")?;
    options.preview = Some(3);
    assert_eq!(convert(&host, &options)?.preview.unwrap()["pageNumber"], 3);
    options.preview = Some(2);
    let error = convert(&host, &options).err().unwrap().to_string();
    assert!(
        error.contains("Page 2") && error.contains("/Annots"),
        "{error}"
    );
    options.preview = None;
    options.pages = None;
    let error = convert(&host, &options).err().unwrap().to_string();
    assert!(
        error.contains("Page 2") && error.contains("/Annots"),
        "{error}"
    );
    options.settings["pageOverrides"]["2"]["excluded"] = true.into();
    let summary = convert(&host, &options)?.summary.unwrap();
    assert_eq!((summary.output_pages, summary.excluded_pages), (2, 1));
    options.settings["preserveOriginalQuality"] = true.into();
    let report = convert(&host, &options)?;
    assert_eq!(report.summary.unwrap().output_pages, 2);
    assert_eq!(report.output_mappings[1]["excluded"], true);
    fs::remove_dir_all(dir)?;
    Ok(())
}

// A one-shot failure of the actual host byte source, after inspection. The
// reader's optional image-resource proof reads the encoded page stream; on a
// failed read it declines pruning and the ordinary slice copies it again.
struct OptionalDecodeReadFault {
    files: Files,
    stream: (u64, usize),
    arm_on_analysis: bool,
    armed: std::cell::Cell<bool>,
    failures: std::cell::Cell<usize>,
    retries: std::cell::Cell<usize>,
}

const UNUSED_IMAGE_SAMPLES: &[u8] = b"unused-image-samples";

impl OptionalDecodeReadFault {
    fn new(dir: PathBuf, arm_on_analysis: bool) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let content = "q 120 0 0 120 0 0 cm /Used Do Q";
        let mut encoded = content
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .concat();
        encoded.push('>');
        let image = |width: usize, height: usize, samples: &[u8]| {
            let mut bytes = format!("<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /BitsPerComponent 8 /ColorSpace /DeviceGray /Length {} >>\nstream\n", samples.len()).into_bytes();
            bytes.extend_from_slice(samples);
            bytes.extend_from_slice(b"\nendstream");
            bytes
        };
        let mut samples = vec![245; 120 * 120];
        for y in 20..80 {
            samples[y * 120 + 20..y * 120 + 100].fill(20);
        }
        let pdf = write_pdf_objects(&[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R 7 0 R] /Count 2 >>".to_vec()),
            (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 120] /Resources << /XObject << /Used 4 0 R /Unused 5 0 R >> >> /Contents 6 0 R >>".to_vec()),
            (4, image(120, 120, &samples)),
            (5, image(UNUSED_IMAGE_SAMPLES.len(), 1, UNUSED_IMAGE_SAMPLES)),
            (6, format!("<< /Length {} /Filter /ASCIIHexDecode >>\nstream\n{encoded}\nendstream", encoded.len()).into_bytes()),
            (7, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 120] /Resources << /XObject << /Used 4 0 R >> >> /Contents 8 0 R >>".to_vec()),
            (8, format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes()),
        ], 1);
        let offset = pdf
            .windows(encoded.len())
            .position(|bytes| bytes == encoded.as_bytes())
            .unwrap();
        let src = dir.join("source.pdf");
        fs::write(&src, pdf)?;
        Ok(Self {
            files: Files { dir, src },
            stream: (offset as u64, encoded.len()),
            arm_on_analysis,
            armed: false.into(),
            failures: 0.into(),
            retries: 0.into(),
        })
    }
}

impl Host for OptionalDecodeReadFault {
    fn input_len(&self, i: usize) -> io::Result<u64> {
        self.files.input_len(i)
    }
    fn read_at(&self, i: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        // The reader can take the stream within a larger read.
        let end = offset + buffer.len() as u64;
        let target =
            i == 0 && offset <= self.stream.0 && self.stream.0 + self.stream.1 as u64 <= end;
        if target && self.armed.replace(false) {
            self.failures.set(self.failures.get() + 1);
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.files.read_at(i, offset, buffer)?;
        if target && self.failures.get() > 0 {
            self.retries.set(self.retries.get() + 1);
        }
        Ok(())
    }
    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        self.files.create(name)
    }
    fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        if self.arm_on_analysis
            && name == "analysis-false-0-false-false"
            && self.failures.get() == 0
        {
            self.armed.set(true);
        }
        self.files.scratch(name)
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        self.files.rename(from, to)
    }
    fn remove(&self, name: &str) -> io::Result<()> {
        self.files.remove(name)
    }
    fn progress(&self, completed: u32, total: u32) -> io::Result<()> {
        self.files.progress(completed, total)
    }
    fn workers(&self) -> usize {
        1
    }
}

#[test]
fn host_read_failure_swallowed_by_scan_slice_fallback_stops_detection(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_native_support::job::is_io_failure;
    let dir = std::env::temp_dir().join(format!("scan-fallback-reader-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let host = OptionalDecodeReadFault::new(dir.clone(), true)?;
    let options = DetectOptions {
        settings: serde_json::json!({"layoutMode":"force-single","outputMode":"auto","crop":true,"matchPageSize":false,"pageOverrides":{}}),
    };
    let error = detect(&host, &options)
        .map(|report| report.page_count)
        .expect_err("a swallowed host read must abort detection");
    assert_eq!(
        host.failures.get(),
        1,
        "the actual source fault was injected"
    );
    assert!(host.retries.get() > 0, "the fallback read the stream again");
    assert!(is_io_failure(error.as_ref()), "{error}");
    assert!(!dir.join("output").exists());
    assert!(!dir.join("record-0").exists());
    assert!(!dir.join("analysis-false-0-false-false").exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn read_fault_is_consumed_before_the_next_page_of_the_same_source(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_native_support::job::{is_io_failure, StorageFault};
    use evb_pdf_page_ops::ScanSource;
    let dir = std::env::temp_dir().join(format!("scan-fallback-next-page-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let host = OptionalDecodeReadFault::new(dir.clone(), false)?;
    let fault = StorageFault::default();
    {
        let mut source = ScanSource::snapshot_tracked(&host, &fault)?;
        fault.finish(source.inspect(1, 2))?;
        host.armed.set(true);
        let raw = source.slice(1, 1 << 20);
        assert_eq!(host.failures.get(), 1);
        let error = fault.finish(raw).unwrap_err();
        assert!(is_io_failure(error.as_ref()), "{error}");

        // Do not recreate the host, source, reader session or latch.
        let next = fault.finish(source.slice(2, 1 << 20))?;
        assert!(next.complete);
        let pixels = fault
            .finish(source.raster(2, 72., false, 100_000))?
            .expect("the healthy next page is rendered");
        assert!(pixels.starts_with(b"P6\n120 120\n255\n"));
        assert_eq!(host.failures.get(), 1);
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn optional_wide_analysis_io_failure_aborts_and_is_retried(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_scan_cleanup::{
        engine::{document_analysis::AlternateView, lossless_placement::PdfPageGeometry},
        job::{analyze, Page},
        CleanupOptions,
    };
    let dir = std::env::temp_dir().join(format!("scan-wide-io-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let host = Files {
        dir: dir.clone(),
        src: dir.join("unused"),
    };
    let mut options = serde_json::to_value(CleanupOptions::default())?;
    options["dpi"] = 72.into();
    options["sourceDpi"] = 72.into();
    options["layout"] = "auto".into();
    options["matchPageSize"] = false.into();
    options["outputMode"] = "color".into();
    let options: CleanupOptions = serde_json::from_value(options)?;
    let page = Page {
        index: 0,
        geometry: PdfPageGeometry {
            x_points: 0.,
            y_points: 0.,
            width_points: 160.,
            height_points: 240.,
            rotation: 0,
            source_dpi: 72.,
            user_unit: None,
        },
        alternate: Some(AlternateView {
            primary_width_points: 160.,
            primary_height_points: 240.,
            width_points: 400.,
            height_points: 240.,
            options: options.clone(),
        }),
        options,
        document_prior: None,
    };
    let make_raster = |wide| {
        let w = if wide { 400 } else { 160 };
        let mut bytes = format!("P6\n{w} 240\n255\n").into_bytes();
        let start = bytes.len();
        bytes.resize(start + 3 * w * 240, 255);
        for y in [50, 70, 90, 110, 130, 150, 170] {
            for x in (35..120).step_by(8) {
                for row in y..y + 7 {
                    bytes[start + 3 * (row * w + x)..start + 3 * (row * w + x + 5)].fill(20);
                }
            }
        }
        bytes
    };
    for worker_failure in [false, true] {
        let error = analyze(
            &host,
            std::slice::from_ref(&page),
            None,
            true,
            |_, wide| {
                if wide && !worker_failure {
                    return Err(evb_native_support::job::storage_error(
                        io::ErrorKind::PermissionDenied.into(),
                    )
                    .into());
                }
                Ok((wide, make_raster(wide)))
            },
            |(wide, pixels)| {
                if wide && worker_failure {
                    return Err(evb_native_support::job::storage_error(
                        io::ErrorKind::StorageFull.into(),
                    )
                    .into());
                }
                Ok(pixels)
            },
            |_| Ok(()),
        )
        .map(|pages| pages[0].to_string())
        .expect_err("wide-view I/O failure must stop the job");
        assert_eq!(
            evb_native_support::NativeErrorEnvelope::from_error(error.as_ref()).code,
            evb_native_support::NativeErrorCode::Io
        );
    }
    let mut attempted_wide = false;
    let result = analyze(
        &host,
        std::slice::from_ref(&page),
        None,
        true,
        |_, wide| {
            attempted_wide |= wide;
            Ok(make_raster(wide))
        },
        Ok,
        |_| Ok(()),
    )?;
    assert!(attempted_wide, "failed alternate was not retained");
    assert_eq!(result[0]["layoutClassification"], "single-uncut-page");
    assert_ne!(result[0]["alternateView"], true);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn b1_mediabox_fallback_render_preserves_right_leaf_and_keeps_cropbox_clipped(
) -> Result<(), Box<dyn std::error::Error>> {
    let png_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../scan-cleanup/tests/fixtures/split/spread-soft-gutter-01.png");
    let png_bytes = fs::read(&png_path)?;
    let decoded = evb_scan_cleanup::io::raster::decode_image_bytes(&png_bytes, 45_000_000, 40_000)?;
    let w_px = decoded.rgb.width() as u32;
    let h_px = decoded.rgb.height() as u32;
    let w_pt = 288.0;
    let h_pt = 223.92;
    let text_x = 0.72 * w_pt;
    let text_y = (1.0 - 0.88) * h_pt;

    let cropped_pdf = build_image_and_text_pdf(
        decoded.rgb.data(),
        w_px,
        h_px,
        w_pt,
        h_pt,
        Some([0.0, 0.0, w_pt / 2.0, h_pt]),
        Some((text_x, text_y, "Right leaf")),
    );

    let dir = std::env::temp_dir().join(format!("scan-b1-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("half-cropped.pdf");
    fs::write(&src, &cropped_pdf)?;
    let host = Files {
        dir: dir.clone(),
        src: src.clone(),
    };

    let settings = serde_json::json!({
        "layoutMode": "auto",
        "outputMode": "color",
        "crop": false,
        "matchPageSize": false,
        "normalizeIllumination": false,
        "pageOverrides": {}
    });

    // Crop-only control (no detection / alternateView=false) must stay clipped to the left half.
    let crop_only_preview = convert(
        &host,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": "force-single",
                "outputMode": "color",
                "crop": false,
                "matchPageSize": false,
                "normalizeIllumination": false,
                "pageOverrides": {}
            }),
            preview: Some(1),
            ..Default::default()
        },
    )?
    .preview
    .unwrap();
    let crop_raw_w = crop_only_preview["rawWidthPx"].as_u64().unwrap();
    let crop_raw_h = crop_only_preview["rawHeightPx"].as_u64().unwrap();
    assert!(
        crop_raw_w < crop_raw_h,
        "crop-only render must remain portrait/half-sheet clipped, got {crop_raw_w}x{crop_raw_h}"
    );
    let _ = fs::remove_file(dir.join("output"));

    // Auto detection may propose the wider spread, but cannot accept it.
    let _det = detect_records(&host, &settings)?;
    let record_bytes = host.input(1)?;
    let offset = u64::from_le_bytes(record_bytes[..8].try_into()?) as usize;
    let record: serde_json::Value = serde_json::from_slice(&record_bytes[offset..])?;
    let mut automatic = ConvertOptions {
        settings: settings.clone(),
        detection: Some(true),
        ..Default::default()
    };
    assert_eq!(convert(&host, &automatic)?.summary.unwrap().output_pages, 1);
    // Start a new job without the resumable export receipt.
    host.remove("page-1")?;
    automatic.preview = Some(1);
    let preview = convert(&host, &automatic)?.preview.unwrap();
    assert_eq!(preview["rawWidthPx"], crop_raw_w);
    assert_eq!(preview["outputs"].as_array().unwrap().len(), 1);
    assert_eq!(record["alternateView"], false);
    assert_eq!(record["sourcePageMetadata"]["renderBox"], "cropbox");
    let proposal = &record["alternateViewProposal"];
    assert_eq!(proposal["classification"], "two-page-spread");
    assert_eq!(proposal["alternateView"], true);
    assert_eq!(proposal["sourcePageMetadata"]["renderBox"], "mediabox");
    let accept = serde_json::json!({"1":{"renderBox":"mediabox"}});

    // Base preview right leaf must contain substantial printed ink (not white).
    let base_preview = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            preview: Some(1),
            review: Some(serde_json::json!({"sourcePageMetadataByPage":accept})),
            ..Default::default()
        },
    )?
    .preview
    .unwrap();
    let preview_blob = host.scratch("output")?.unwrap();
    let raw_len = base_preview["rawLength"].as_u64().unwrap() as usize;
    let left_len = base_preview["outputs"][0]["length"].as_u64().unwrap() as usize;
    let right_len = base_preview["outputs"][1]["length"].as_u64().unwrap() as usize;
    let right_png = &preview_blob[raw_len + left_len..raw_len + left_len + right_len];
    let (_, _, right_preview_dark) = count_dark_pixels_in_png(right_png)?;
    assert!(
        right_preview_dark > 10_000,
        "right preview leaf must retain printed ink, got {right_preview_dark} dark pixels"
    );

    // Detail preview tile on the right leaf must also retain printed ink.
    let detail_preview = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            preview: Some(1),
            preview_dpi: Some(75),
            review: Some(serde_json::json!({
                "sourcePageMetadataByPage":accept,
                "detail": {
                    "outputMode": "color",
                    "viewports": {
                        "right": {
                            "rotationDegrees": 0,
                            "xNormalized": 0.1,
                            "yNormalized": 0.1,
                            "widthNormalized": 0.8,
                            "heightNormalized": 0.8
                        }
                    }
                }
            })),
            ..Default::default()
        },
    )?
    .preview
    .unwrap();
    let detail_blob = host.scratch("output")?.unwrap();
    let d_raw = detail_preview["rawLength"].as_u64().unwrap() as usize;
    let d_left = detail_preview["outputs"][0]["length"].as_u64().unwrap() as usize;
    let d_right = detail_preview["outputs"][1]["length"].as_u64().unwrap() as usize;
    let detail_right_png = &detail_blob[d_raw + d_left..d_raw + d_left + d_right];
    let (_, _, detail_right_dark) = count_dark_pixels_in_png(detail_right_png)?;
    assert!(
        detail_right_dark > 10_000,
        "detail tile on right leaf must retain printed ink, got {detail_right_dark} dark pixels"
    );

    // Final PDF export must have 2 pages, and page 2 (right leaf) must retain ink independently.
    let report = convert(
        &host,
        &ConvertOptions {
            settings,
            detection: Some(true),
            review: Some(serde_json::json!({"sourcePageMetadataByPage":accept})),
            ..Default::default()
        },
    )?;
    let summary = report.summary.unwrap();
    assert_eq!(summary.output_pages, 2);
    assert_eq!(summary.spreads_split, 1);
    assert_eq!(summary.blank_pages_skipped, 0);
    let out_pdf = host.scratch("output")?.unwrap();
    let stats = render_pdf_page_dark_pixels(&out_pdf, 2, 300)?;
    assert!(
        stats.dark > 50_000,
        "saved PDF right leaf must retain printed ink, got {} dark pixels (min={}, max={})",
        stats.dark,
        stats.min_gray,
        stats.max_gray
    );
    // Independent external reader check when Poppler pdftoppm is installed.
    let out_pdf_path = dir.join("saved.pdf");
    fs::write(&out_pdf_path, &out_pdf)?;
    let poppler_prefix = dir.join("poppler-p2");
    if let Ok(status) = std::process::Command::new("pdftoppm")
        .args(["-png", "-r", "300", "-f", "2", "-l", "2"])
        .arg(&out_pdf_path)
        .arg(&poppler_prefix)
        .status()
    {
        if status.success() {
            let poppler_png = fs::read_dir(&dir)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("poppler-p2") && n.ends_with(".png"))
                })
                .ok_or("pdftoppm did not write page 2 PNG")?;
            let (_, _, poppler_dark) = count_dark_pixels_in_png(&fs::read(poppler_png)?)?;
            assert!(
                poppler_dark > 50_000,
                "independent Poppler render of saved page 2 must retain ink, got {poppler_dark}"
            );
        }
    }

    fs::remove_dir_all(dir)?;
    Ok(())
}

/// PDF assembly generates a fresh trailer ID; nothing else may differ.
fn omit_id(mut bytes: Vec<u8>) -> Vec<u8> {
    while let Some(start) = bytes.windows(5).rposition(|b| b == b"/ID[<") {
        let end = bytes[start..].iter().position(|b| *b == b']').unwrap() + start;
        bytes.drain(start..=end);
    }
    bytes
}

/// A paused Android run continues after an update with the records of the old
/// version. They count as not there, and the reader's own choices stay.
#[test]
fn a_record_of_an_older_version_is_measured_again() -> Result<(), Box<dyn std::error::Error>> {
    // Written by the released 0.2.8-nightly.20270101.5 for this very page.
    let old: serde_json::Value = serde_json::from_str(include_str!(
        "fixtures/record-0.2.8-nightly.20270101.5.json"
    ))?;
    let png = fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../scan-cleanup/tests/fixtures/split/spread-polyglot-01.png"),
    )?;
    let page = evb_scan_cleanup::io::raster::decode_image_bytes(&png, 45_000_000, 40_000)?.rgb;
    let (width, height) = (page.width() as u32, page.height() as u32);
    let points = |px: u32| f64::from(px) * 72.0 / 150.0;
    let pdf = build_image_and_text_pdf(
        page.data(),
        width,
        height,
        points(width),
        points(height),
        None,
        None,
    );
    let clean = |label: &str, margin: f64, detection: bool, review: serde_json::Value| {
        let dir = std::env::temp_dir().join(format!("scan-old-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir)?;
        let src = dir.join("page.pdf");
        fs::write(&src, &pdf)?;
        let record = serde_json::to_vec(&old)?;
        let mut records = 16u64.to_le_bytes().to_vec();
        records.extend((16 + record.len() as u64).to_le_bytes());
        records.extend(record);
        fs::write(dir.join("records"), records)?;
        let host = Files {
            dir: dir.clone(),
            src,
        };
        let margins = serde_json::json!({
            "leftMm": margin, "topMm": margin, "rightMm": margin, "bottomMm": margin
        });
        let report = convert(
            &host,
            &ConvertOptions {
                settings: serde_json::json!({
                    "layoutMode": "auto",
                    "outputMode": "auto",
                    "crop": true,
                    "matchPageSize": false,
                    "normalizeIllumination": true,
                    "pageOverrides": {"1": {"marginsMm": margins}}
                }),
                detection: Some(detection),
                review: Some(review),
                ..Default::default()
            },
        )?;
        let output = host.scratch("output")?.ok_or("no output")?;
        fs::remove_dir_all(dir)?;
        Ok::<_, Box<dyn std::error::Error>>((report.summary.unwrap().output_pages, omit_id(output)))
    };
    let none = serde_json::Value::Null;
    let (pages, fresh) = clean("fresh", 9.0, false, none.clone())?;
    assert_eq!(pages, 2);
    let stored = clean("records", 9.0, true, none.clone())?;
    assert!(stored == (2, fresh.clone()), "the old record was used");
    let review = serde_json::json!({
        "layoutByPage": {"1": old["classification"]},
        "pagePlanEvidenceByPage": {"1": old["pagePlanEvidence"]}
    });
    let sent = clean("review", 9.0, false, review)?;
    assert!(sent == (2, fresh.clone()), "the old page plan was used");
    assert!(clean("margins", 2.0, true, none)?.1 != fresh);
    Ok(())
}

#[test]
fn b2_discarded_leaf_manual_box_cannot_size_kept_leaf() -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    let png_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../scan-cleanup/tests/fixtures/split/spread-grammar-01.png");
    let png_bytes = fs::read(&png_path)?;
    let w_pt = 1200.0 * 72.0 / 300.0;
    let h_pt = 884.0 * 72.0 / 300.0;
    let pdf_bytes = write_pdf(
        Vec::new(),
        [PageSpec::Image {
            page_size: Some(PdfPageSize {
                width_points: w_pt,
                height_points: h_pt,
            }),
            placement: None,
            rotation_degrees: 0,
            image: ImageSpec {
                source: InputSource::Bytes {
                    file_name: "spread-grammar-01.png",
                    data: &png_bytes,
                },
                compression: ImageCompression::Auto,
                processing: ImageProcessing::None,
                size_guardrail: None,
            },
            frames: FramePolicy::ExactlyOne,
        }],
        &PdfBuildOptions::default(),
        |_| {},
    )?;

    let run_case = |label: &str,
                    layout_override: &str,
                    manual_boxes: serde_json::Value|
     -> std::result::Result<(f64, f64), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("scan-b2-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir)?;
        let src = dir.join("grammar.pdf");
        fs::write(&src, &pdf_bytes)?;
        let host = Files {
            dir: dir.clone(),
            src,
        };
        let settings = serde_json::json!({
            "layoutMode": "auto",
            "outputMode": "color",
            "crop": true,
            "matchPageSize": true,
            "marginsMm": { "leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0 },
            "pageOverrides": {
                "1": {
                    "layoutOverride": layout_override,
                    "manualSkewDegrees": 0,
                    "manualContentBoxes": manual_boxes
                }
            }
        });
        let report = convert(
            &host,
            &ConvertOptions {
                settings,
                ..Default::default()
            },
        )?;
        assert_eq!(report.summary.unwrap().output_pages, 1);
        let out_pdf = host.scratch("output")?.unwrap();
        let mut out_src = evb_pdf_page_ops::ScanSource::open(&out_pdf)?;
        let info: serde_json::Value = serde_json::from_slice(&out_src.inspect(1, 1)?)?;
        let p = &info["pages"][0];
        let dims = (
            p["widthPoints"].as_f64().unwrap(),
            p["heightPoints"].as_f64().unwrap(),
        );
        fs::remove_dir_all(dir)?;
        Ok(dims)
    };

    let left_box = serde_json::json!({
        "xNormalized": 0.05, "yNormalized": 0.30,
        "widthNormalized": 0.22, "heightNormalized": 0.30,
        "rotationDegrees": 0
    });
    let big_right_box = serde_json::json!({
        "xNormalized": 0.01, "yNormalized": 0.02,
        "widthNormalized": 0.46, "heightNormalized": 0.90,
        "rotationDegrees": 0
    });
    let keep_left_only = run_case(
        "kl-only",
        "keep-left",
        serde_json::json!({ "left": left_box }),
    )?;
    let keep_left_with_discarded = run_case(
        "kl-both",
        "keep-left",
        serde_json::json!({ "left": left_box, "right": big_right_box }),
    )?;
    assert!(
        (keep_left_only.0 - keep_left_with_discarded.0).abs() < 0.1
            && (keep_left_only.1 - keep_left_with_discarded.1).abs() < 0.1,
        "discarded right box must not change keep-left page size: only={keep_left_only:?} vs both={keep_left_with_discarded:?}"
    );

    let keep_right_only = run_case(
        "kr-only",
        "keep-right",
        serde_json::json!({ "right": left_box }),
    )?;
    let keep_right_with_discarded = run_case(
        "kr-both",
        "keep-right",
        serde_json::json!({ "left": big_right_box, "right": left_box }),
    )?;
    assert!(
        (keep_right_only.0 - keep_right_with_discarded.0).abs() < 0.1
            && (keep_right_only.1 - keep_right_with_discarded.1).abs() < 0.1,
        "discarded left box must not change keep-right page size: only={keep_right_only:?} vs both={keep_right_with_discarded:?}"
    );
    Ok(())
}

#[test]
fn b3_forced_single_uses_measured_content_boxes_and_rejects_stale_rotation(
) -> Result<(), Box<dyn std::error::Error>> {
    let pages: Vec<(f64, f64, String)> = (1..=3)
        .map(|n| {
            let stream = format!(
                "0 0 0 rg\n\
                 BT /F1 12 Tf 10 144 Td (Page {n}: Hello world) Tj ET\n\
                 12 60 120 70 re f\n\
                 BT /F1 10 Tf 10 40 Td (Caption line for page {n}) Tj ET"
            );
            (200.0, 180.0, stream)
        })
        .collect();
    let pdf_bytes = build_vector_pages_pdf(&pages);

    let run_mode = |label: &str,
                    layout_mode: &str,
                    rotate_after_detect: bool|
     -> Result<(f64, f64), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("scan-b3-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir)?;
        let src = dir.join("three-pages.pdf");
        fs::write(&src, &pdf_bytes)?;
        let host = Files {
            dir: dir.clone(),
            src,
        };
        let mut settings = serde_json::json!({
            "layoutMode": layout_mode,
            "outputMode": "color",
            "crop": true,
            "matchPageSize": true,
            "marginsMm": { "leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0 },
            "pageOverrides": {}
        });
        detect_records(&host, &settings)?;
        if rotate_after_detect {
            settings["pageOverrides"] = serde_json::json!({
                "1": { "rotationDegrees": 90 },
                "2": { "rotationDegrees": 90 },
                "3": { "rotationDegrees": 90 }
            });
        }
        let report = convert(
            &host,
            &ConvertOptions {
                settings,
                detection: Some(true),
                ..Default::default()
            },
        )?;
        assert_eq!(report.summary.unwrap().output_pages, 3);
        let out_pdf = host.scratch("output")?.unwrap();
        let mut out_src = evb_pdf_page_ops::ScanSource::open(&out_pdf)?;
        let info: serde_json::Value = serde_json::from_slice(&out_src.inspect(1, 1)?)?;
        let p = &info["pages"][0];
        let dims = (
            p["widthPoints"].as_f64().unwrap(),
            p["heightPoints"].as_f64().unwrap(),
        );
        fs::remove_dir_all(dir)?;
        Ok(dims)
    };

    let auto_dims = run_mode("auto", "auto", false)?;
    let single_dims = run_mode("single", "force-single", false)?;
    let stale_rot_dims = run_mode("stale-rot", "force-single", true)?;
    assert!(
        auto_dims.0 < 170.0 && auto_dims.1 < 150.0,
        "auto should crop well below 200x180, got {auto_dims:?}"
    );
    assert!(
        (auto_dims.0 - single_dims.0).abs() < 0.5 && (auto_dims.1 - single_dims.1).abs() < 0.5,
        "force-single must match auto cropped matched size: auto={auto_dims:?} vs single={single_dims:?}"
    );
    // Stale 0-deg detection evidence must not be reused for 90-deg rotated pages; falls back to rotated sheet 180x200.
    assert!(
        (stale_rot_dims.0 - 180.0).abs() < 0.5 && (stale_rot_dims.1 - 200.0).abs() < 0.5,
        "stale rotation evidence must be ignored (fallback to 180x200), got {stale_rot_dims:?}"
    );
    Ok(())
}

fn make_lined_pgm(w_px: usize, h_px: usize) -> Vec<u8> {
    let mut pixels = vec![255u8; w_px * h_px];
    for row_idx in [h_px / 3, h_px / 2, (2 * h_px) / 3] {
        for dy in 0..3 {
            let y = (row_idx + dy).min(h_px - 1);
            for x in (w_px / 6)..((5 * w_px) / 6) {
                pixels[y * w_px + x] = 24;
            }
        }
    }
    let mut pgm = format!("P5\n{w_px} {h_px}\n255\n").into_bytes();
    pgm.extend_from_slice(&pixels);
    pgm
}

#[test]
fn matched_page_size_is_independent_of_narrow_minority_crop_position(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    let dir = std::env::temp_dir().join(format!("scan-matched-size-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let ordinary_pgm = make_lined_pgm(24, 36);
    let wide_pgm = make_lined_pgm(33, 36);
    let batch = |count: usize, w: f64, file_name, data| -> Result<Vec<u8>> {
        let specs: Vec<_> = (0..count)
            .map(|_| PageSpec::Image {
                page_size: Some(PdfPageSize {
                    width_points: w,
                    height_points: 36.0,
                }),
                placement: None,
                rotation_degrees: 0,
                image: ImageSpec {
                    source: InputSource::Bytes { file_name, data },
                    compression: ImageCompression::Auto,
                    processing: ImageProcessing::None,
                    size_guardrail: None,
                },
                frames: FramePolicy::ExactlyOne,
            })
            .collect();
        write_pdf(Vec::new(), specs, &PdfBuildOptions::default(), |_| {})
    };
    let join_batches = |ord: usize, wide: usize| -> Result<Vec<u8>> {
        evb_pdf_page_ops::ScanSource::join(&[
            batch(ord, 24.0, "ordinary.pgm", &ordinary_pgm)?,
            batch(wide, 33.0, "wide.pgm", &wide_pgm)?,
        ])
    };
    let run_case = |pdf: &[u8], total: u32, narrow: u32| -> Result<(f64, f64, serde_json::Value)> {
        let case_dir = dir.join(format!("{total}-{narrow}"));
        fs::create_dir_all(&case_dir)?;
        let src = case_dir.join("input.pdf");
        fs::write(&src, pdf)?;
        let host = Files { dir: case_dir, src };
        let page_overrides: serde_json::Map<_, _> = (1..=total)
            .map(|n| {
                let w = if n == narrow { 0.76 } else { 0.9 };
                (
                    n.to_string(),
                    serde_json::json!({
                        "rotationDegrees": 0,
                        "skewDegrees": 0,
                        "manualContentBoxes": {
                            "full": {
                                "xNormalized": 0.05,
                                "yNormalized": 0.1,
                                "widthNormalized": w,
                                "heightNormalized": 0.8,
                                "rotationDegrees": 0
                            }
                        }
                    }),
                )
            })
            .collect();
        let settings = serde_json::json!({
            "layoutMode": "force-single",
            "outputMode": "color",
            "crop": true,
            "matchPageSize": true,
            "illuminationNormalization": false,
            "marginsMm": { "leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0 },
            "pageOverrides": page_overrides
        });
        let det = detect_records(&host, &settings)?;
        let review = det.matched_size_review.ok_or("missing matchedSizeReview")?;
        let conv = convert(
            &host,
            &ConvertOptions {
                settings,
                detection: Some(true),
                pages: Some(vec![1]),
                ..Default::default()
            },
        )?;
        assert_eq!(conv.summary.ok_or("missing summary")?.output_pages, 1);
        let out_pdf = host.scratch("output")?.ok_or("missing output PDF")?;
        let mut out_src = evb_pdf_page_ops::ScanSource::open(&out_pdf)?;
        assert_eq!(out_src.page_count(), 1);
        let info: serde_json::Value = serde_json::from_slice(&out_src.inspect(1, 1)?)?;
        let page = &info["pages"][0];
        Ok((
            page["widthPoints"].as_f64().ok_or("missing widthPoints")?,
            page["heightPoints"]
                .as_f64()
                .ok_or("missing heightPoints")?,
            review,
        ))
    };
    let assert_dims = |label: &str, w: f64, h: f64, review: &serde_json::Value| {
        assert!(
            (w - 25.08).abs() < 0.05 && (h - 28.80).abs() < 0.05,
            "{label}: expected 25.08x28.80 pt, got {w:.2}x{h:.2} pt (totalCount={})",
            review["totalCount"]
        );
    };

    // Small-document controls: 12 ordinary (24x36 pt) + 3 wide (33x36 pt).
    let small_pdf = join_batches(12, 3)?;
    for narrow in [13, 15] {
        let (w, h, review) = run_case(&small_pdf, 15, narrow)?;
        assert_dims(&format!("control ({narrow})"), w, h, &review);
        assert_eq!(review["totalCount"], 2);
        assert_eq!(review["entries"].as_array().unwrap().len(), 2);
    }

    // More than 128 equally tall minority sheets used to hide a late narrow crop.
    let large_pdf = join_batches(400, 130)?;
    let (wa, ha, rev_a) = run_case(&large_pdf, 530, 401)?;
    let (wb, hb, rev_b) = run_case(&large_pdf, 530, 530)?;
    assert_dims("narrow crop on sheet 401", wa, ha, &rev_a);
    assert_dims("narrow crop on sheet 530", wb, hb, &rev_b);
    assert!((wa - wb).abs() < 0.01 && (ha - hb).abs() < 0.01);
    assert_eq!(rev_a["totalCount"], 129);
    assert_eq!(rev_b["totalCount"], 129);
    let entries_a = rev_a["entries"].as_array().unwrap();
    let entries_b = rev_b["entries"].as_array().unwrap();
    assert_eq!(entries_a.len(), 64);
    assert_eq!(entries_b.len(), 64);
    for (i, (ea, eb)) in entries_a.iter().zip(entries_b.iter()).enumerate() {
        assert_eq!(ea["pageNumber"], 402 + i);
        assert_eq!(eb["pageNumber"], 401 + i);
        for e in [ea, eb] {
            assert_eq!(e["role"], "fitted-to-canvas");
            assert_eq!(e["axes"], "width");
        }
    }

    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn b4_matched_size_review_emitted_for_detection_and_base_preview(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    let ordinary_pgm = make_lined_pgm(140, 210);
    let wide_pgm = make_lined_pgm(182, 210);
    let mut page_overrides = serde_json::Map::new();
    let mut specs = Vec::with_capacity(20);
    for n in 1..=20u32 {
        let minority = n == 20;
        let w = if minority { 260.0 } else { 200.0 };
        let h = 300.0;
        specs.push(PageSpec::Image {
            page_size: Some(PdfPageSize {
                width_points: w,
                height_points: h,
            }),
            placement: None,
            rotation_degrees: 0,
            image: ImageSpec {
                source: InputSource::Bytes {
                    file_name: if minority { "wide.pgm" } else { "ordinary.pgm" },
                    data: if minority { &wide_pgm } else { &ordinary_pgm },
                },
                compression: ImageCompression::Auto,
                processing: ImageProcessing::None,
                size_guardrail: None,
            },
            frames: FramePolicy::ExactlyOne,
        });
        let (bw, bh) = if minority {
            (130.0 / w, 125.0 / h)
        } else if n == 1 {
            (115.0 / w, 135.0 / h)
        } else {
            (100.0 / w, 99.0 / h)
        };
        page_overrides.insert(
            n.to_string(),
            serde_json::json!({
                "manualContentBoxes": {
                    "full": {
                        "xNormalized": 0.05,
                        "yNormalized": 0.05,
                        "widthNormalized": bw,
                        "heightNormalized": bh,
                        "rotationDegrees": 0
                    }
                }
            }),
        );
    }
    let pdf_bytes = write_pdf(Vec::new(), specs, &PdfBuildOptions::default(), |_| {})?;
    let dir = std::env::temp_dir().join(format!("scan-b4-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("mixed-20.pdf");
    fs::write(&src, &pdf_bytes)?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    let settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "color",
        "crop": true,
        "matchPageSize": true,
        "marginsMm": { "leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0 },
        "pageOverrides": page_overrides
    });

    let det_report = detect_records(&host, &settings)?;
    let det_json = serde_json::to_value(&det_report)?;
    let det_review = &det_json["matchedSizeReview"];
    assert_eq!(det_review["appliedPolicy"], "cropped-matched");
    assert_eq!(det_review["settled"], true);
    assert!((det_review["targetWidthPoints"].as_f64().unwrap() - 130.0).abs() < 0.01);
    assert!((det_review["targetHeightPoints"].as_f64().unwrap() - 135.0).abs() < 0.01);
    assert_eq!(det_review["totalCount"], 2);
    let entries = det_review["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["pageNumber"], 1);
    assert_eq!(entries[0]["half"], "whole");
    assert_eq!(entries[0]["axes"], "height");
    assert_eq!(entries[0]["role"], "sets-size");
    assert_eq!(entries[1]["pageNumber"], 20);
    assert_eq!(entries[1]["half"], "whole");
    assert_eq!(entries[1]["axes"], "width");
    assert_eq!(entries[1]["role"], "sets-size");

    // Base preview on page 1 must emit the matching review; detail tile must omit it.
    let preview_report = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            preview: Some(1),
            ..Default::default()
        },
    )?;
    let preview_review = serde_json::to_value(&preview_report)?["matchedSizeReview"].clone();
    assert_eq!(preview_review["entries"], det_review["entries"]);

    let detail_report = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            preview: Some(1),
            preview_dpi: Some(36),
            review: Some(serde_json::json!({
                "detail": {
                    "outputMode": "color",
                    "viewports": {
                        "full": {
                            "rotationDegrees": 0,
                            "xNormalized": 0.1,
                            "yNormalized": 0.1,
                            "widthNormalized": 0.5,
                            "heightNormalized": 0.5
                        }
                    }
                }
            })),
            ..Default::default()
        },
    )?;
    assert!(serde_json::to_value(&detail_report)?["matchedSizeReview"].is_null());

    // After editing p.20's manual box down to ordinary 100x99, revised base preview drops p.20.
    let mut edited = settings.clone();
    edited["pageOverrides"]["20"]["manualContentBoxes"]["full"]["widthNormalized"] =
        serde_json::json!(100.0 / 260.0);
    edited["pageOverrides"]["20"]["manualContentBoxes"]["full"]["heightNormalized"] =
        serde_json::json!(99.0 / 300.0);
    let edited_preview = convert(
        &host,
        &ConvertOptions {
            settings: edited,
            detection: Some(true),
            preview: Some(20),
            ..Default::default()
        },
    )?;
    let edited_review = serde_json::to_value(&edited_preview)?["matchedSizeReview"].clone();
    assert!((edited_review["targetWidthPoints"].as_f64().unwrap() - 115.0).abs() < 0.01);
    assert!((edited_review["targetHeightPoints"].as_f64().unwrap() - 135.0).abs() < 0.01);
    let edited_entries = edited_review["entries"].as_array().unwrap();
    assert_eq!(edited_entries.len(), 1);
    assert_eq!(edited_entries[0]["pageNumber"], 1);
    assert_eq!(edited_entries[0]["axes"], "height");
    assert_eq!(edited_entries[0]["role"], "sets-size");

    // Minority crop exceeding 1.2x the dominant target is fitted-to-canvas without widening canvas.
    let mut oversized_minority = settings.clone();
    oversized_minority["pageOverrides"]["20"]["manualContentBoxes"]["full"]["widthNormalized"] =
        serde_json::json!(200.0 / 260.0);
    let fitted_preview = convert(
        &host,
        &ConvertOptions {
            settings: oversized_minority,
            detection: Some(true),
            preview: Some(20),
            ..Default::default()
        },
    )?;
    let fitted_review = serde_json::to_value(&fitted_preview)?["matchedSizeReview"].clone();
    assert!((fitted_review["targetWidthPoints"].as_f64().unwrap() - 115.0).abs() < 0.01);
    let fitted_entries = fitted_review["entries"].as_array().unwrap();
    assert_eq!(fitted_entries.len(), 2);
    assert_eq!(fitted_entries[1]["pageNumber"], 20);
    assert_eq!(fitted_entries[1]["axes"], "width");
    assert_eq!(fitted_entries[1]["role"], "fitted-to-canvas");

    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn detect_and_convert_honor_a_lowered_worker_limit_after_the_current_batch(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    use std::cell::{Cell, RefCell};

    struct ThrottledHost {
        files: Files,
        completed: Cell<u32>,
        admissions: RefCell<Vec<(u32, u32)>>,
    }

    // Detection checkpoints use zero-based source indices, conversion uses page numbers.
    fn checkpoint_page(name: &str) -> Option<u32> {
        if let Some(page) = name.strip_prefix("page-") {
            return page.parse().ok();
        }
        let index: u32 = name
            .strip_prefix("analysis-")?
            .split('-')
            .nth(1)?
            .parse()
            .ok()?;
        Some(index + 1)
    }

    impl Host for ThrottledHost {
        fn input_len(&self, i: usize) -> io::Result<u64> {
            self.files.input_len(i)
        }
        fn read_at(&self, i: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.files.read_at(i, offset, buf)
        }
        fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
            self.files.create(name)
        }
        fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            if let Some(page) = checkpoint_page(name) {
                self.admissions
                    .borrow_mut()
                    .push((page, self.completed.get()));
            }
            self.files.scratch(name)
        }
        fn scratch_len(&self, name: &str) -> io::Result<Option<u64>> {
            self.files.scratch_len(name)
        }
        fn read_scratch_at(&self, name: &str, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.files.read_scratch_at(name, offset, buf)
        }
        fn checkpoint(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
            self.files.checkpoint(name, bytes)?;
            if checkpoint_page(name).is_some() {
                self.completed.set(self.completed.get() + 1);
            }
            Ok(())
        }
        fn rename(&self, a: &str, b: &str) -> io::Result<()> {
            self.files.rename(a, b)
        }
        fn remove(&self, name: &str) -> io::Result<()> {
            self.files.remove(name)
        }
        fn progress(&self, c: u32, t: u32) -> io::Result<()> {
            self.files.progress(c, t)
        }
        fn workers(&self) -> usize {
            if self.admissions.borrow().len() < 4 {
                4
            } else {
                1
            }
        }
    }

    let pgm = make_lined_pgm(70, 105);
    let specs = (0..8).map(|_| PageSpec::Image {
        page_size: Some(PdfPageSize {
            width_points: 140.0,
            height_points: 210.0,
        }),
        placement: None,
        rotation_degrees: 0,
        image: ImageSpec {
            source: InputSource::Bytes {
                file_name: "page.pgm",
                data: &pgm,
            },
            compression: ImageCompression::Auto,
            processing: ImageProcessing::None,
            size_guardrail: None,
        },
        frames: FramePolicy::ExactlyOne,
    });
    let pdf_bytes = write_pdf(Vec::new(), specs, &PdfBuildOptions::default(), |_| {})?;

    let dir = std::env::temp_dir().join(format!("scan-r10-live-budget-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let src = dir.join("eight-pages.pdf");
    fs::write(&src, &pdf_bytes)?;

    let host = ThrottledHost {
        files: Files {
            dir: dir.clone(),
            src,
        },
        completed: Cell::new(0),
        admissions: RefCell::new(Vec::new()),
    };
    let settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "grayscale",
        "crop": false,
        "matchPageSize": false,
        "normalizeIllumination": false,
        "pageOverrides": {}
    });
    // Once concurrency drops to 1 after the first 4 pages are admitted, all
    // in-flight pages drain before page 5 starts and pages 5..=8 run strictly
    // sequentially with every preceding page already on disk.
    let expected_tail = [(5, 4), (6, 5), (7, 6), (8, 7)];
    let detected = detect(
        &host,
        &DetectOptions {
            settings: settings.clone(),
        },
    )?;
    assert_eq!(detected.page_count, 8);
    let detect_admissions = host.admissions.take();
    assert_eq!(detect_admissions.len(), 8, "detection");
    assert_eq!(&detect_admissions[4..], &expected_tail, "detection");
    host.completed.set(0);
    host.rename("output", "records")?;

    let report = convert(
        &host,
        &ConvertOptions {
            settings,
            ..Default::default()
        },
    )?;

    fs::remove_dir_all(dir)?;
    assert_eq!(report.summary.unwrap().output_pages, 8);
    assert_eq!(report.output_mappings.len(), 8);
    let convert_admissions = host.admissions.into_inner();
    assert_eq!(convert_admissions.len(), 8, "conversion");
    assert_eq!(&convert_admissions[4..], &expected_tail, "conversion");
    Ok(())
}

#[test]
fn lossless_scan_convert_emits_source_preserved_per_page_diagnostics(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("scan-lossless-diag-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let host = Files {
        dir: dir.clone(),
        src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/electron/generated-text.pdf"),
    };
    let settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "color",
        "crop": false,
        "matchPageSize": false,
        "preserveOriginalQuality": true,
        "normalizeIllumination": false,
        "readingOrder": "ltr",
        "binarization": "auto",
        "thickness": 0,
        "despeckleLevel": "off",
        "autoDewarp": false,
        "skipBlankPages": false,
        "pageOverrides": {}
    });
    detect_records(&host, &settings)?;
    let report = convert(
        &host,
        &ConvertOptions {
            settings,
            detection: Some(true),
            diagnostics: Some(true),
            ..Default::default()
        },
    )?;
    let summary = report.summary.expect("expected summary");
    assert_eq!(summary.output_pages, 1);
    assert_eq!(report.per_page_stream_sizes.len(), 1);
    let row = &report.per_page_stream_sizes[0];
    assert_eq!(row["sourcePageNumber"], 1);
    assert_eq!(row["outputPageNumber"], 1);
    assert_eq!(row["outputOrdinal"], 1);
    assert_eq!(row["representation"], "source-preserved");
    assert_eq!(row["preservationReason"], "source-preserved");
    assert_eq!(row["half"], "full");
    assert_eq!(row["excluded"], false);
    assert_eq!(row["blank"], false);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn preview_stage_raw_emits_original_png_and_cleaned_stage_omits_duplicate_raw(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("scan-preview-stages-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let host = Files {
        dir: dir.clone(),
        src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/electron/test-scanned.pdf"),
    };
    let settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "bw",
        "matchPageSize": false,
        "crop": false,
        "pageOverrides": {}
    });
    let raw_report = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            preview: Some(1),
            preview_stage: Some(PreviewStage::Raw),
            preview_dpi: Some(36),
            ..Default::default()
        },
    )?
    .preview
    .expect("expected raw preview report");
    let raw_len = raw_report["rawLength"].as_u64().unwrap() as usize;
    assert!(raw_len > 8);
    assert_eq!(raw_report["outputs"].as_array().unwrap().len(), 0);
    let raw_bytes = host.scratch("output")?.unwrap();
    assert_eq!(raw_bytes.len(), raw_len);
    assert_eq!(&raw_bytes[..8], b"\x89PNG\r\n\x1a\n");

    let cleaned_report = convert(
        &host,
        &ConvertOptions {
            settings,
            preview: Some(1),
            preview_stage: Some(PreviewStage::Cleaned),
            preview_dpi: Some(36),
            ..Default::default()
        },
    )?
    .preview
    .expect("expected cleaned preview report");
    assert_eq!(cleaned_report["rawLength"], 0);
    assert_eq!(cleaned_report["rawWidthPx"], raw_report["rawWidthPx"]);
    assert_eq!(cleaned_report["rawHeightPx"], raw_report["rawHeightPx"]);
    let outputs = cleaned_report["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 1);
    let cleaned_bytes = host.scratch("output")?.unwrap();
    assert_eq!(
        cleaned_bytes.len(),
        outputs[0]["length"].as_u64().unwrap() as usize
    );
    assert_eq!(&cleaned_bytes[..8], b"\x89PNG\r\n\x1a\n");

    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn a_raw_preview_reads_the_record_of_no_other_page() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("scan-raw-records-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("book.pdf");
    let page = (200., 300., "20 20 100 200 re f".to_string());
    fs::write(&src, build_vector_pages_pdf(&vec![page; 3]))?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    let settings = serde_json::json!({
        "readingOrder": "auto",
        "layoutMode": "force-single",
        "outputMode": "auto",
        "crop": true,
        "matchPageSize": true,
        "pageAlignment": "ink",
        "pageOverrides": {}
    });
    detect_records(&host, &settings)?;
    let original = || -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        convert(
            &host,
            &ConvertOptions {
                settings: settings.clone(),
                detection: Some(true),
                preview: Some(2),
                preview_stage: Some(PreviewStage::Raw),
                ..Default::default()
            },
        )?;
        Ok(host.scratch("output")?.expect("a raw preview"))
    };
    let expected = original()?;
    // The records of pages 1 and 3 can no longer be read. The index in front
    // of them holds four offsets of eight bytes.
    let mut records = host.input(1)?;
    let offset = |i: usize| u64::from_le_bytes(records[i * 8..][..8].try_into().unwrap()) as usize;
    let (own, end) = (offset(1), offset(2));
    records[32..own].fill(b'x');
    records[end..].fill(b'x');
    fs::write(dir.join("records"), records)?;
    assert_eq!(original()?, expected);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn a_cleaned_preview_told_the_matched_size_reads_the_record_of_no_other_page(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("scan-told-size-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("book.pdf");
    // Page 2 has the smallest ink: its canvas comes from the other pages.
    let page = |ink: &str| (200., 300., format!("{ink} re f"));
    fs::write(
        &src,
        build_vector_pages_pdf(&[
            page("20 20 150 200"),
            page("40 40 120 190"),
            page("20 20 140 230"),
        ]),
    )?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    let settings = serde_json::json!({
        "readingOrder": "auto",
        "layoutMode": "force-single",
        "outputMode": "grayscale",
        "crop": true,
        "matchPageSize": true,
        "pageAlignment": "ink",
        "pageOverrides": {}
    });
    let detected = detect_records(&host, &settings)?;
    let cleaned = |review: &serde_json::Value| {
        let report = convert(
            &host,
            &ConvertOptions {
                settings: settings.clone(),
                detection: Some(true),
                preview: Some(2),
                preview_stage: Some(PreviewStage::Cleaned),
                review: Some(review.clone()),
                ..Default::default()
            },
        )?;
        let image = host.scratch("output")?.expect("a cleaned preview");
        Ok::<_, Box<dyn std::error::Error>>((report, image))
    };
    let mut review = serde_json::json!({
        "layoutDetectionComplete": true,
        "placementAnchorSummary": detected.placement_anchor_summary,
    });
    let (measured, image) = cleaned(&review)?;
    let size = measured.matched_size_review.expect("a measured size");
    assert_eq!(Some(&size), detected.matched_size_review.as_ref());
    assert_ne!(size["widthDriver"]["pageNumber"], 2);
    let mut supplied = serde_json::json!({
        "widthPoints": size["targetWidthPoints"],
        "heightPoints": size["targetHeightPoints"],
    });
    if !size["croppedMarginScale"].is_null() {
        supplied["croppedMarginScale"] = size["croppedMarginScale"].clone();
    }
    review["matchedPageSize"] = supplied;
    // The records of pages 1 and 3 can no longer be read. The index in front
    // of them holds four offsets of eight bytes.
    let mut records = host.input(1)?;
    let offset = |i: usize| u64::from_le_bytes(records[i * 8..][..8].try_into().unwrap()) as usize;
    let (own, end) = (offset(1), offset(2));
    records[32..own].fill(b'x');
    records[end..].fill(b'x');
    fs::write(dir.join("records"), records)?;
    let (told, same) = cleaned(&review)?;
    assert_eq!(told.preview, measured.preview);
    assert_eq!(same, image);
    assert!(told.matched_size_review.is_none());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn a_cropped_72dpi_preview_told_the_matched_size_keeps_its_margin_scale(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    let dir = std::env::temp_dir().join(format!("scan-told-scale-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("pocket.pdf");
    let (w, h) = (1100, 1650);
    let sheet = make_lined_pgm(w, h);
    let mut settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "grayscale",
        "pageAlignment": "top-left",
        "crop": true,
        "matchPageSize": true,
        "pageOverrides": {}
    });
    let pages = (1..=2).map(|n| {
        let bw = if n == 1 { 0.75 } else { 0.6 };
        settings["pageOverrides"][n.to_string()] = serde_json::json!({
            "marginsMm": {"leftMm": 5, "topMm": 5, "rightMm": 5, "bottomMm": 5},
            "manualContentBoxes": {"full": {
                "xNormalized": (1. - bw) / 2., "yNormalized": 0.125,
                "widthNormalized": bw, "heightNormalized": 0.75, "rotationDegrees": 0
            }}
        });
        PageSpec::Image {
            page_size: Some(PdfPageSize {
                width_points: w as f64,
                height_points: h as f64,
            }),
            placement: None,
            rotation_degrees: 0,
            image: ImageSpec {
                source: InputSource::Bytes {
                    file_name: "sheet.pgm",
                    data: &sheet,
                },
                compression: ImageCompression::Auto,
                processing: ImageProcessing::None,
                size_guardrail: None,
            },
            frames: FramePolicy::ExactlyOne,
        }
    });
    fs::write(
        &src,
        write_pdf(Vec::new(), pages, &PdfBuildOptions::default(), |_| {})?,
    )?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    let detected = detect_records(&host, &settings)?;
    let cleaned = |review: &serde_json::Value| {
        let report = convert(
            &host,
            &ConvertOptions {
                settings: settings.clone(),
                detection: Some(true),
                preview: Some(2),
                preview_stage: Some(PreviewStage::Cleaned),
                review: Some(review.clone()),
                ..Default::default()
            },
        )?;
        let image = host.scratch("output")?.expect("a cleaned preview");
        Ok::<_, Box<dyn std::error::Error>>((report, image))
    };
    let mut review = serde_json::json!({
        "layoutDetectionComplete": true,
        "placementAnchorSummary": detected.placement_anchor_summary,
    });
    let (measured, image) = cleaned(&review)?;
    let size = measured.matched_size_review.expect("a measured size");
    assert_eq!(Some(&size), detected.matched_size_review.as_ref());
    let scale = size["croppedMarginScale"]
        .as_f64()
        .expect("a cropped margin scale");
    assert!((scale - 300. / 72.).abs() < 1e-6, "scale={scale}");
    review["matchedPageSize"] = serde_json::json!({
        "widthPoints": size["targetWidthPoints"],
        "heightPoints": size["targetHeightPoints"],
        "croppedMarginScale": scale,
    });
    // Corrupt page 1's record so page 2 cannot re-measure the document.
    let mut records = host.input(1)?;
    let offset = |i: usize| u64::from_le_bytes(records[i * 8..][..8].try_into().unwrap()) as usize;
    let own = offset(1);
    records[24..own].fill(b'x');
    fs::write(dir.join("records"), records)?;
    let (told, same) = cleaned(&review)?;
    assert_eq!(told.preview, measured.preview);
    assert_eq!(same, image);
    assert!(told.matched_size_review.is_none());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn page_validation_errors_keep_their_invalid_request_code_through_the_page_workers(
) -> Result<(), Box<dyn std::error::Error>> {
    let host = Files {
        dir: std::env::temp_dir().join(format!("scan-skew-{}", std::process::id())),
        src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/electron/test-scanned.pdf"),
    };
    fs::create_dir(&host.dir)?;
    // The allowed manual skew interval is -15 to +15 degrees.
    let settings = serde_json::json!({"layoutMode":"force-single","outputMode":"bw","pageOverrides":{"1":{"manualSkewDegrees":16}}});
    let error = convert(
        &host,
        &ConvertOptions {
            settings,
            pages: Some(vec![1]),
            ..Default::default()
        },
    )
    .expect_err("an out-of-range skew must be rejected");
    let native = error
        .downcast_ref::<evb_native_support::NativeError>()
        .unwrap_or_else(|| panic!("untyped page error: {error}"));
    assert_eq!(
        native.code,
        evb_native_support::NativeErrorCode::InvalidRequest
    );
    assert!(native.message.to_lowercase().contains("page 1"), "{native}");
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn open_detection_preview_does_not_size_canvas_from_unclassified_spreads(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    let png_bytes = fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../scan-cleanup/tests/fixtures/split/spread-grammar-01.png"),
    )?;
    let page = || PageSpec::Image {
        page_size: Some(PdfPageSize {
            width_points: 1200.0 * 72.0 / 300.0,
            height_points: 884.0 * 72.0 / 300.0,
        }),
        placement: None,
        rotation_degrees: 0,
        image: ImageSpec {
            source: InputSource::Bytes {
                file_name: "spread-grammar-01.png",
                data: &png_bytes,
            },
            compression: ImageCompression::Auto,
            processing: ImageProcessing::None,
            size_guardrail: None,
        },
        frames: FramePolicy::ExactlyOne,
    };
    let pdf = write_pdf(
        Vec::new(),
        [page(), page(), page()],
        &PdfBuildOptions::default(),
        |_| {},
    )?;
    let dir = std::env::temp_dir().join(format!("scan-open-canvas-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("spreads.pdf");
    fs::write(&src, pdf)?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    let preview = |review: serde_json::Value| {
        convert(
            &host,
            &ConvertOptions {
                settings: serde_json::json!({
                    "layoutMode": "auto",
                    "outputMode": "color",
                    "crop": false,
                    "matchPageSize": true,
                    "pageOverrides": {}
                }),
                preview: Some(2),
                preview_stage: Some(PreviewStage::Cleaned),
                preview_dpi: Some(40),
                review: Some(review),
                ..Default::default()
            },
        )
    };
    // No sheet is classified yet: none of them can say how large a page is,
    // so the preview draws the page at its own size.
    let report = preview(serde_json::json!({ "layoutDetectionComplete": false }))?;
    assert_eq!(report.matched_size_review, None);
    let outputs = report.preview.as_ref().unwrap()["outputs"]
        .as_array()
        .unwrap();
    assert!(!outputs.is_empty());
    for output in outputs {
        assert_eq!(output["metadata"]["canvasPolicy"], "intrinsic");
    }
    // Sheets detection has not reached yet abstain; the classified spread
    // sets a portrait half-sheet canvas, not the landscape scanned sheet.
    let review = preview(serde_json::json!({
        "layoutDetectionComplete": false,
        "layoutByPage": { "1": "two-page-spread" }
    }))?
    .matched_size_review
    .expect("a classified sheet sizes the provisional canvas");
    assert_eq!(review["settled"], false);
    let (w, h) = (
        review["targetWidthPoints"].as_f64().unwrap(),
        review["targetHeightPoints"].as_f64().unwrap(),
    );
    assert!(
        (w - 144.).abs() < 0.01 && (h - 212.16).abs() < 0.01,
        "{w}x{h}"
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn excluded_sheet_with_incomplete_inventory_does_not_refuse_whole_auto_job(
) -> Result<(), Box<dyn std::error::Error>> {
    // Page 1: plain vector page (complete inventory).
    // Page 2: valid OCMD with /VE visibility expression (incomplete inventory).
    let p1_stream = b"BT /F1 12 Tf 20 80 Td (Page one) Tj ET";
    let p2_stream = b"/OC /MC0 BDC 0 0 0 rg 10 10 40 40 re f EMC";
    let pdf = write_pdf_objects(
        &[
            (
                1,
                b"<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [7 0 R] /D << /BaseState /ON >> >> >>".to_vec(),
            ),
            (2, b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 140] /Resources << /Font << /F1 9 0 R >> >> /Contents 4 0 R >>".to_vec(),
            ),
            (
                4,
                format!(
                    "<< /Length {} >>\nstream\n{}\nendstream",
                    p1_stream.len(),
                    std::str::from_utf8(p1_stream)?
                )
                .into_bytes(),
            ),
            (
                5,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 140] /Resources << /Properties << /MC0 8 0 R >> >> /Contents 6 0 R >>".to_vec(),
            ),
            (
                6,
                format!(
                    "<< /Length {} >>\nstream\n{}\nendstream",
                    p2_stream.len(),
                    std::str::from_utf8(p2_stream)?
                )
                .into_bytes(),
            ),
            (7, b"<< /Type /OCG /Name (LayerA) >>".to_vec()),
            (8, b"<< /Type /OCMD /VE [/And 7 0 R] >>".to_vec()),
            (
                9,
                b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            ),
        ],
        1,
    );

    let dir = std::env::temp_dir().join(format!("scan-r42-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("ocmd.pdf");
    fs::write(&src, pdf)?;
    let host = Files {
        dir: dir.clone(),
        src,
    };

    // Included page 2 still fails the whole-document Auto inventory check.
    let included_err = convert(
        &host,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": "force-single",
                "outputMode": "auto",
                "crop": false,
                "matchPageSize": false,
                "pageOverrides": {}
            }),
            ..Default::default()
        },
    )
    .expect_err("included page with incomplete inventory must fail whole-document auto");
    assert!(
        included_err
            .to_string()
            .contains("Page 2 has pictures that could not be read"),
        "unexpected error: {included_err}"
    );

    // Excluding page 2 lets the whole-document Auto run publish page 1.
    let report = convert(
        &host,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": "force-single",
                "outputMode": "auto",
                "crop": false,
                "matchPageSize": false,
                "pageOverrides": { "2": { "excluded": true } }
            }),
            ..Default::default()
        },
    )?;
    let summary = report.summary.unwrap();
    assert_eq!(summary.input_pages, 2);
    assert_eq!(summary.output_pages, 1);
    assert_eq!(summary.excluded_pages, 1);
    assert_eq!(report.output_mappings.len(), 2);
    assert_eq!(report.output_mappings[1]["sourcePage"], 2);
    assert_eq!(report.output_mappings[1]["excluded"], true);

    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn page_resolution_stays_independent_and_preserves_vector_text_without_enlarging_scans(
) -> Result<(), Box<dyn std::error::Error>> {
    let color_settings = |overrides: serde_json::Value| {
        serde_json::json!({
            "layoutMode": "force-single",
            "outputMode": "color",
            "crop": false,
            "matchPageSize": false,
            "normalizeIllumination": false,
            "despeckle": false,
            "skipBlankPages": false,
            "marginsMm": { "leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0 },
            "pageOverrides": overrides
        })
    };

    let output_image_dims = |pdf: &[u8]| -> Result<Vec<(u64, u64)>, Box<dyn std::error::Error>> {
        let mut src = evb_pdf_page_ops::ScanSource::open(pdf)?;
        let count = src.page_count();
        let info: serde_json::Value = serde_json::from_slice(&src.inspect(1, count)?)?;
        Ok(info["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let u = &p["rasterUses"][0];
                (
                    u["widthPx"].as_u64().unwrap(),
                    u["heightPx"].as_u64().unwrap(),
                )
            })
            .collect())
    };

    let gray_img_obj = |w: u32, h: u32| -> Vec<u8> {
        let data = vec![180u8; (w * h) as usize];
        let mut obj = format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
            data.len()
        )
        .into_bytes();
        obj.extend_from_slice(&data);
        obj.extend_from_slice(b"\nendstream");
        obj
    };

    let run_color = |label: &str,
                     pdf: &[u8],
                     overrides: serde_json::Value|
     -> Result<Vec<(u64, u64)>, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("scan-res-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir)?;
        let src = dir.join("in.pdf");
        fs::write(&src, pdf)?;
        let host = Files {
            dir: dir.clone(),
            src,
        };
        let settings = color_settings(overrides);
        let _ = convert(
            &host,
            &ConvertOptions {
                settings,
                ..Default::default()
            },
        )?;
        let out = host.scratch("output")?.unwrap();
        let dims = output_image_dims(&out)?;
        fs::remove_dir_all(dir)?;
        Ok(dims)
    };

    let font = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec();

    // Fractional image placement and UserUnit must not round the unscaled DPI first.
    let user_unit_stream = "q 143.9 0 0 143.9 0 0 cm /Im0 Do Q";
    let user_unit_pdf = write_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Version /1.6 /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 143.9 143.9] /UserUnit 2 /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>".to_vec()),
            (4, gray_img_obj(401, 401)),
            (5, format!("<< /Length {} >>\nstream\n{user_unit_stream}\nendstream", user_unit_stream.len()).into_bytes()),
        ], 1,
    );
    assert_eq!(
        run_color(
            "fractional-user-unit",
            &user_unit_pdf,
            serde_json::json!({})
        )?,
        vec![(400, 400)],
        "200.64 unscaled DPI is 100.32 physical DPI, not 101",
    );

    // 1. Partial 24-dpi illustration (2x2 in) + visible vector text on 4x5 in page -> 300 dpi (1200x1500).
    let partial_stream = "q 144 0 0 144 72 200 cm /Im0 Do Q\nBT /F1 8 Tf 0 0 0 rg 36 120 Td (Sharp vector text 247) Tj ET";
    let partial_pdf = write_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 288 360] /Resources << /XObject << /Im0 4 0 R >> /Font << /F1 5 0 R >> >> /Contents 6 0 R >>".to_vec()),
            (4, gray_img_obj(48, 48)),
            (5, font.clone()),
            (6, format!("<< /Length {} >>\nstream\n{partial_stream}\nendstream", partial_stream.len()).into_bytes()),
        ],
        1,
    );
    assert_eq!(
        run_color("partial", &partial_pdf, serde_json::json!({}))?,
        vec![(1200, 1500)],
        "partial low-res illustration must not pull vector text below 300 dpi"
    );

    // 2. Large 92%-area 72-dpi image + visible vector text outside it in margin -> 300 dpi (1200x1500).
    // The caption counts however much text stands inside the image before it.
    let margin_text_stream = format!(
        "q 288 0 0 332 0 28 cm /Im0 Do Q\nBT /F1 8 Tf 0 0 0 rg 36 100 Td {}0 -90 Td (Margin caption 247) Tj ET",
        "(a) Tj ".repeat(1100)
    );
    let margin_text_pdf = write_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 288 360] /Resources << /XObject << /Im0 4 0 R >> /Font << /F1 5 0 R >> >> /Contents 6 0 R >>".to_vec()),
            (4, gray_img_obj(288, 332)),
            (5, font.clone()),
            (6, format!("<< /Length {} >>\nstream\n{margin_text_stream}\nendstream", margin_text_stream.len()).into_bytes()),
        ],
        1,
    );
    assert_eq!(
        run_color("margin-text", &margin_text_pdf, serde_json::json!({}))?,
        vec![(1200, 1500)],
        "visible vector text outside a covering low-res image must keep 300 dpi"
    );

    // 3. Vector-only page 1 + full-page 24-dpi scan on page 2 (both excluded and included).
    let vec_stream = "BT /F1 8 Tf 0 0 0 rg 36 120 Td (Vector only page 247) Tj ET";
    let full_scan_stream = "q 288 0 0 360 0 0 cm /Im0 Do Q";
    let two_page_pdf = write_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_vec()),
            (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 288 360] /Resources << /Font << /F1 8 0 R >> >> /Contents 4 0 R >>".to_vec()),
            (4, format!("<< /Length {} >>\nstream\n{vec_stream}\nendstream", vec_stream.len()).into_bytes()),
            (5, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 288 360] /Resources << /XObject << /Im0 7 0 R >> >> /Contents 6 0 R >>".to_vec()),
            (6, format!("<< /Length {} >>\nstream\n{full_scan_stream}\nendstream", full_scan_stream.len()).into_bytes()),
            (7, gray_img_obj(96, 120)),
            (8, font.clone()),
        ],
        1,
    );
    assert_eq!(
        run_color(
            "sibling-excluded",
            &two_page_pdf,
            serde_json::json!({ "2": { "excluded": true } })
        )?,
        vec![(1200, 1500)],
        "excluded low-res sibling must not lower vector page 1 below 300 dpi"
    );
    assert_eq!(
        run_color("sibling-included", &two_page_pdf, serde_json::json!({}))?,
        vec![(1200, 1500), (96, 120)],
        "vector page 1 stays 300 dpi while real full-page 24-dpi scan on page 2 is not enlarged"
    );

    // 4. Real full-page 72-dpi scan with invisible OCR text (3 Tr) keeps exact 72 dpi (288x360).
    let ocr_scan_stream =
        "q 288 0 0 360 0 0 cm /Im0 Do Q\nBT /F1 10 Tf 3 Tr 36 120 Td (Invisible OCR) Tj ET";
    let ocr_scan_pdf = write_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 288 360] /Resources << /XObject << /Im0 4 0 R >> /Font << /F1 5 0 R >> >> /Contents 6 0 R >>".to_vec()),
            (4, gray_img_obj(288, 360)),
            (5, font),
            (6, format!("<< /Length {} >>\nstream\n{ocr_scan_stream}\nendstream", ocr_scan_stream.len()).into_bytes()),
        ],
        1,
    );
    assert_eq!(
        run_color("ocr-scan", &ocr_scan_pdf, serde_json::json!({}))?,
        vec![(288, 360)],
        "real scan with invisible OCR layer must keep its native 72 dpi"
    );

    Ok(())
}

#[test]
fn convert_progress_reports_distinct_phases_and_excludes_skipped_sheets(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::cell::RefCell;

    type ProgressEvent = (u32, u32, Option<&'static str>, Option<u32>);

    struct ProgressHost {
        dir: PathBuf,
        src: PathBuf,
        events: RefCell<Vec<ProgressEvent>>,
    }

    impl Host for ProgressHost {
        fn input_len(&self, _i: usize) -> io::Result<u64> {
            Ok(fs::metadata(&self.src)?.len())
        }
        fn read_at(&self, _i: usize, o: u64, b: &mut [u8]) -> io::Result<()> {
            let mut f = File::open(&self.src)?;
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
            self.events.borrow_mut().push((c, t, None, None));
            Ok(())
        }
        fn progress_detail(
            &self,
            c: u32,
            t: u32,
            phase: Option<&'static str>,
            page: Option<u32>,
        ) -> io::Result<()> {
            self.events.borrow_mut().push((c, t, phase, page));
            Ok(())
        }
        fn workers(&self) -> usize {
            1
        }
    }

    let pages: Vec<_> = (1..=4)
        .map(|n| {
            (
                144.0,
                180.0,
                format!("BT /F1 12 Tf 20 80 Td (Sheet {n}) Tj ET"),
            )
        })
        .collect();
    let pdf = build_vector_pages_pdf(&pages);

    // 1. Preserve Original Quality (4 pages, none excluded): analysis is its own phase,
    //    converting reports each finished sheet once and names it.
    let dir1 = std::env::temp_dir().join(format!("scan-prog-lossless-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir1);
    fs::create_dir(&dir1)?;
    let src1 = dir1.join("four.pdf");
    fs::write(&src1, &pdf)?;
    let host1 = ProgressHost {
        dir: dir1.clone(),
        src: src1,
        events: RefCell::new(Vec::new()),
    };
    let _ = convert(
        &host1,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": "force-single",
                "outputMode": "color",
                "preserveOriginalQuality": true,
                "crop": false,
                "matchPageSize": false,
                "pageOverrides": {}
            }),
            ..Default::default()
        },
    )?;
    let lossless_events = host1.events.borrow().clone();
    let analyzing: Vec<_> = lossless_events
        .iter()
        .filter(|e| e.2 == Some("analyzing"))
        .copied()
        .collect();
    let converting: Vec<_> = lossless_events
        .iter()
        .filter(|e| e.2 == Some("converting") && e.3.is_some())
        .copied()
        .collect();
    assert!(
        !analyzing.is_empty() && analyzing.iter().all(|e| e.3.is_none()),
        "lossless analysis must be its own phase without finished page numbers: {lossless_events:?}"
    );
    assert_eq!(
        converting,
        vec![
            (1, 4, Some("converting"), Some(1)),
            (2, 4, Some("converting"), Some(2)),
            (3, 4, Some("converting"), Some(3)),
            (4, 4, Some("converting"), Some(4)),
        ],
        "converting must report each finished sheet once and name it: {lossless_events:?}"
    );
    fs::remove_dir_all(dir1)?;

    // 2. Raster mode with page 1 excluded: total is 3, page 1 never counts, pages 2..=4 named once.
    let dir2 = std::env::temp_dir().join(format!("scan-prog-excl-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir2);
    fs::create_dir(&dir2)?;
    let src2 = dir2.join("four.pdf");
    fs::write(&src2, &pdf)?;
    let host2 = ProgressHost {
        dir: dir2.clone(),
        src: src2,
        events: RefCell::new(Vec::new()),
    };
    let report = convert(
        &host2,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": "force-single",
                "outputMode": "color",
                "crop": false,
                "matchPageSize": false,
                "normalizeIllumination": false,
                "pageOverrides": { "1": { "excluded": true } }
            }),
            ..Default::default()
        },
    )?;
    assert_eq!(report.summary.as_ref().unwrap().excluded_pages, 1);
    assert_eq!(report.summary.as_ref().unwrap().output_pages, 3);
    let excl_events = host2.events.borrow().clone();
    assert_eq!(
        excl_events,
        vec![
            (0, 3, Some("converting"), None),
            (1, 3, Some("converting"), Some(2)),
            (2, 3, Some("converting"), Some(3)),
            (3, 3, Some("converting"), Some(4)),
            (3, 3, Some("converting"), None),
        ],
        "excluded sheet must never count for another sheet: {excl_events:?}"
    );
    fs::remove_dir_all(dir2)?;
    Ok(())
}

#[test]
fn cleared_manual_crop_and_reincluded_page_match_plain_output(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    use evb_pdf_tile::{SinglePageSlice, TileBackground, MAX_PDF_BYTES};

    let make_single_pgm = |w: usize, h: usize| -> Vec<u8> {
        let mut pixels = vec![250u8; w * h];
        let mut y = 44;
        while y + 6 < h - 44 {
            for dy in 0..4 {
                for x in 34..(w - 34) {
                    if (x / 7) % 5 != 0 {
                        pixels[(y + dy) * w + x] = 18;
                    }
                }
            }
            y += 14;
        }
        let mut pgm = format!("P5\n{w} {h}\n255\n").into_bytes();
        pgm.extend_from_slice(&pixels);
        pgm
    };

    let make_spread_pgm = |w: usize, h: usize| -> Vec<u8> {
        let mut pixels = vec![250u8; w * h];
        let half = w / 2;
        for y in 0..h {
            for dx in 0..6 {
                let x = half.saturating_sub(3) + dx;
                if x < w {
                    pixels[y * w + x] = 205;
                }
            }
        }
        for side in 0..2 {
            let x0 = side * half + 30;
            let x1 = (side + 1) * half - 30;
            let mut y = 40;
            while y + 6 < h - 40 {
                for dy in 0..4 {
                    for x in x0..x1 {
                        if (x / 6) % 5 != 0 {
                            pixels[(y + dy) * w + x] = 18;
                        }
                    }
                }
                y += 14;
            }
        }
        let mut pgm = format!("P5\n{w} {h}\n255\n").into_bytes();
        pgm.extend_from_slice(&pixels);
        pgm
    };

    let single_pgm = make_single_pgm(300, 400);
    let spread_pgm = make_spread_pgm(600, 400);
    let pdf_bytes = write_pdf(
        Vec::new(),
        [
            PageSpec::Image {
                page_size: Some(PdfPageSize {
                    width_points: 144.0,
                    height_points: 192.0,
                }),
                placement: None,
                rotation_degrees: 0,
                image: ImageSpec {
                    source: InputSource::Bytes {
                        file_name: "single.pgm",
                        data: &single_pgm,
                    },
                    compression: ImageCompression::Auto,
                    processing: ImageProcessing::None,
                    size_guardrail: None,
                },
                frames: FramePolicy::ExactlyOne,
            },
            PageSpec::Image {
                page_size: Some(PdfPageSize {
                    width_points: 288.0,
                    height_points: 192.0,
                }),
                placement: None,
                rotation_degrees: 0,
                image: ImageSpec {
                    source: InputSource::Bytes {
                        file_name: "spread.pgm",
                        data: &spread_pgm,
                    },
                    compression: ImageCompression::Auto,
                    processing: ImageProcessing::None,
                    size_guardrail: None,
                },
                frames: FramePolicy::ExactlyOne,
            },
        ],
        &PdfBuildOptions::default(),
        |_| {},
    )?;

    type RenderedPage = ((f64, f64), Vec<u8>);

    let render_pdf = |pdf: &[u8]| -> Result<Vec<RenderedPage>> {
        let mut out_src = evb_pdf_page_ops::ScanSource::open(pdf)?;
        let count = out_src.page_count();
        let info: serde_json::Value = serde_json::from_slice(&out_src.inspect(1, count)?)?;
        let mut pages = Vec::with_capacity(count as usize);
        for n in 1..=count {
            let p = &info["pages"][(n - 1) as usize];
            let x = p["xPoints"].as_f64().unwrap_or(0.0);
            let y = p["yPoints"].as_f64().unwrap_or(0.0);
            let w = p["widthPoints"].as_f64().unwrap();
            let h = p["heightPoints"].as_f64().unwrap();
            let pw = w.round().max(1.0) as u32;
            let ph = h.round().max(1.0) as u32;
            let mut slice =
                SinglePageSlice::open(out_src.slice_view(n, false, MAX_PDF_BYTES)?.bytes)
                    .map_err(|e| e.to_string())?;
            let sx = pw as f64 / w;
            let sy = ph as f64 / h;
            let rgba = slice
                .render_tile(
                    pw,
                    ph,
                    TileBackground::OpaqueWhite,
                    [sx, 0.0, 0.0, -sy, -x * sx, (y + h) * sy],
                )
                .and_then(evb_pdf_tile::Rendered::complete)
                .map_err(|e| e.to_string())?;
            pages.push(((w, h), rgba));
        }
        Ok(pages)
    };

    let base_dir = std::env::temp_dir().join(format!("scan-det-indep-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base_dir);
    fs::create_dir_all(&base_dir)?;

    let run_case = |label: &str,
                    detect_settings: &serde_json::Value,
                    convert_settings: &serde_json::Value,
                    same_calibration: bool|
     -> Result<(Summary, Vec<RenderedPage>)> {
        let dir = base_dir.join(label);
        fs::create_dir_all(&dir)?;
        let src = dir.join("input.pdf");
        fs::write(&src, &pdf_bytes)?;
        let host = Files { dir, src };
        let det = detect(
            &host,
            &DetectOptions {
                settings: detect_settings.clone(),
            },
        )?;
        host.rename("output", "records")?;
        let mut review = serde_json::json!({"layoutDetectionComplete": true});
        if same_calibration {
            if let Some(summary) = det.placement_anchor_summary {
                review["placementAnchorSummary"] = summary;
            }
        }
        let conv = convert(
            &host,
            &ConvertOptions {
                settings: convert_settings.clone(),
                detection: Some(true),
                review: Some(review),
                ..Default::default()
            },
        )?;
        let out_pdf = host.scratch("output")?.ok_or("missing output PDF")?;
        Ok((conv.summary.unwrap(), render_pdf(&out_pdf)?))
    };

    let plain = serde_json::json!({
        "layoutMode": "auto",
        "outputMode": "bw",
        "crop": true,
        "matchPageSize": true,
        "pageAlignment": "ink",
        "marginsMm": { "leftMm": 5, "topMm": 5, "rightMm": 5, "bottomMm": 5 },
        "pageOverrides": {}
    });
    let mut cropped = plain.clone();
    cropped["pageOverrides"]["1"] = serde_json::json!({
        "manualContentBoxes": {
            "full": {
                "rotationDegrees": 0,
                "xNormalized": 0.12,
                "yNormalized": 0.12,
                "widthNormalized": 0.35,
                "heightNormalized": 0.35
            }
        }
    });
    let mut excluded = plain.clone();
    excluded["pageOverrides"]["2"] = serde_json::json!({ "excluded": true });

    let assert_same_pages = |label: &str, actual: &[RenderedPage], expected: &[RenderedPage]| {
        assert_eq!(actual.len(), expected.len(), "{label}: page count");
        for (idx, ((aw, ah), a_px)) in actual.iter().enumerate() {
            let ((ew, eh), e_px) = &expected[idx];
            assert!(
                (aw - ew).abs() < 0.01 && (ah - eh).abs() < 0.01,
                "{label} page {}: size ({aw:.2}, {ah:.2}) != ({ew:.2}, {eh:.2})",
                idx + 1
            );
            let diffs = a_px.iter().zip(e_px.iter()).filter(|(a, b)| a != b).count();
            assert_eq!(
                (a_px.len(), diffs),
                (e_px.len(), 0),
                "{label} page {}: pixel bytes differ ({diffs} channel diffs)",
                idx + 1
            );
        }
    };

    let (plain_sum, plain_pages) = run_case("plain", &plain, &plain, true)?;
    assert_eq!(plain_sum.output_pages, 3, "plain: single + 2-half spread");
    assert_eq!(plain_sum.excluded_pages, 0);

    let (cleared_sum, cleared_pages) = run_case("crop-detect-clear", &cropped, &plain, false)?;
    assert_eq!(cleared_sum.output_pages, plain_sum.output_pages);
    assert_same_pages("crop-detect-clear", &cleared_pages, &plain_pages);

    let (reincluded_sum, reincluded_pages) =
        run_case("exclude-detect-include", &excluded, &plain, false)?;
    assert_eq!(reincluded_sum.output_pages, plain_sum.output_pages);
    assert_same_pages("exclude-detect-include", &reincluded_pages, &plain_pages);

    // Controls: when manual crop or exclusion stays, both detection orders agree and differ from plain.
    let (crop_stays_a_sum, crop_stays_a) =
        run_case("crop-stays-det-cropped", &cropped, &cropped, true)?;
    let (crop_stays_b_sum, crop_stays_b) =
        run_case("crop-stays-det-plain", &plain, &cropped, false)?;
    assert_eq!(crop_stays_a_sum.output_pages, 3);
    assert_eq!(crop_stays_b_sum.output_pages, 3);
    assert_same_pages("crop-stays-order", &crop_stays_a, &crop_stays_b);
    assert_ne!(
        crop_stays_a[0].1, plain_pages[0].1,
        "manual crop control must visibly change page 1 output pixels"
    );

    let (excl_stays_a_sum, excl_stays_a) =
        run_case("excl-stays-det-excl", &excluded, &excluded, true)?;
    let (excl_stays_b_sum, excl_stays_b) =
        run_case("excl-stays-det-plain", &plain, &excluded, false)?;
    assert_eq!(excl_stays_a_sum.output_pages, 1);
    assert_eq!(excl_stays_a_sum.excluded_pages, 1);
    assert_eq!(excl_stays_b_sum.output_pages, 1);
    assert_eq!(excl_stays_b_sum.excluded_pages, 1);
    assert_same_pages("excl-stays-order", &excl_stays_a, &excl_stays_b);

    fs::remove_dir_all(&base_dir)?;
    Ok(())
}

#[test]
fn a_preview_reads_the_content_of_no_other_page() -> Result<(), Box<dyn std::error::Error>> {
    use std::cell::Cell;

    struct CountingHost {
        files: Files,
        read: Cell<usize>,
    }
    impl Host for CountingHost {
        fn input_len(&self, i: usize) -> io::Result<u64> {
            self.files.input_len(i)
        }
        fn read_at(&self, i: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.read.set(self.read.get() + buf.len());
            self.files.read_at(i, offset, buf)
        }
        fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
            self.files.create(name)
        }
        fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
            self.files.scratch(name)
        }
        fn rename(&self, a: &str, b: &str) -> io::Result<()> {
            self.files.rename(a, b)
        }
        fn remove(&self, name: &str) -> io::Result<()> {
            self.files.remove(name)
        }
        fn progress(&self, c: u32, t: u32) -> io::Result<()> {
            self.files.progress(c, t)
        }
        fn workers(&self) -> usize {
            self.files.workers()
        }
    }

    const CONTENT: usize = 2 << 20;
    let dir = std::env::temp_dir().join(format!("scan-preview-reads-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let bytes_read = |pages: usize, stage: PreviewStage| {
        let page = (
            200.,
            300.,
            format!("20 20 100 200 re f\n{}", " ".repeat(CONTENT)),
        );
        let src = dir.join(format!("{pages}-pages.pdf"));
        fs::write(&src, build_vector_pages_pdf(&vec![page; pages]))?;
        let host = CountingHost {
            files: Files {
                dir: dir.clone(),
                src,
            },
            read: Cell::new(0),
        };
        convert(
            &host,
            &ConvertOptions {
                settings: serde_json::json!({
                    "layoutMode": "force-single",
                    "outputMode": "color",
                    "crop": true,
                    "matchPageSize": true,
                    "pageOverrides": {}
                }),
                preview: Some(2),
                preview_stage: Some(stage),
                preview_dpi: Some(36),
                ..Default::default()
            },
        )?;
        Ok::<_, Box<dyn std::error::Error>>(host.read.get())
    };
    for stage in [PreviewStage::Raw, PreviewStage::Cleaned] {
        let (short, long) = (bytes_read(2, stage)?, bytes_read(8, stage)?);
        assert!(
            long < short + CONTENT,
            "{stage:?}: 2 pages read {short} bytes, 8 pages {long}"
        );
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn a_preview_scales_the_margins_of_an_oversized_72_dpi_sheet(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    let small = make_lined_pgm(200, 300);
    let oversized = make_lined_pgm(1000, 1500);
    let page = |data, width_points, height_points| PageSpec::Image {
        page_size: Some(PdfPageSize {
            width_points,
            height_points,
        }),
        placement: None,
        rotation_degrees: 0,
        image: ImageSpec {
            source: InputSource::Bytes {
                file_name: "page.pgm",
                data,
            },
            compression: ImageCompression::Auto,
            processing: ImageProcessing::None,
            size_guardrail: None,
        },
        frames: FramePolicy::ExactlyOne,
    };
    let dir = std::env::temp_dir().join(format!("scan-preview-dpi-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("scan.pdf");
    fs::write(
        &src,
        write_pdf(
            Vec::new(),
            [page(&small, 48., 72.), page(&oversized, 1000., 1500.)],
            &PdfBuildOptions::default(),
            |_| {},
        )?,
    )?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    // Margins on an oversized 72 dpi scan are drawn at 300 dpi, so the 5 mm on
    // each side of the 800x1200 box count for 300/72 as much. There is no record
    // of the sheet, only its own content says what it was scanned at.
    let review = convert(
        &host,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": "force-single",
                "outputMode": "grayscale",
                "crop": true,
                "matchPageSize": true,
                "marginsMm": { "leftMm": 5, "topMm": 5, "rightMm": 5, "bottomMm": 5 },
                "pageOverrides": { "2": { "manualContentBoxes": { "full": {
                    "xNormalized": 0.1, "yNormalized": 0.1,
                    "widthNormalized": 0.8, "heightNormalized": 0.8,
                    "rotationDegrees": 0
                } } } }
            }),
            preview: Some(1),
            preview_stage: Some(PreviewStage::Cleaned),
            preview_dpi: Some(72),
            ..Default::default()
        },
    )?
    .matched_size_review
    .expect("the boxed sheet sizes the canvas");
    let (w, h) = (
        review["targetWidthPoints"].as_f64().unwrap(),
        review["targetHeightPoints"].as_f64().unwrap(),
    );
    let margins = 10. * 300. / 25.4;
    assert!(
        (w - 800. - margins).abs() < 0.5 && (h - 1200. - margins).abs() < 0.5,
        "{w}x{h}"
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn a_preview_opens_a_document_that_lists_one_page_twice() -> Result<(), Box<dyn std::error::Error>>
{
    let page = || (200., 300., "20 20 100 200 re f".to_string());
    let mut pdf = build_vector_pages_pdf(&[page(), page()]);
    let kids = b"[4 0 R 6 0 R]";
    let at = pdf.windows(kids.len()).position(|w| w == kids).unwrap();
    pdf[at..at + kids.len()].copy_from_slice(b"[4 0 R 4 0 R]");
    let dir = std::env::temp_dir().join(format!("scan-preview-twice-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("twice.pdf");
    fs::write(&src, pdf)?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    let report = convert(
        &host,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": "force-single",
                "outputMode": "color",
                "matchPageSize": true,
                "pageOverrides": {}
            }),
            preview: Some(2),
            preview_dpi: Some(36),
            ..Default::default()
        },
    )?;
    assert!(report.preview.is_some());
    fs::remove_dir_all(dir)?;
    Ok(())
}

/// Two raster-only sheets with different heights and asymmetric ink blocks.
/// A spread has two distinct blocks and a visible gutter; no annotations or vector text.
fn margin_reuse_fixture(spread: bool, scale: usize) -> Vec<u8> {
    let mut objects = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 6 0 R] /Count 2 >>".to_vec(),
        ),
    ];
    for sheet in 0..2 {
        let (width, height): (usize, usize) = if spread {
            (1200 + 24 * sheet, 810 + 15 * sheet)
        } else {
            (620 + 20 * sheet, 810 + 15 * sheet)
        };
        let raster_width = width.div_ceil(scale);
        let raster_height = height.div_ceil(scale);
        let mut rgb = [246, 244, 241].repeat(raster_width * raster_height);
        let mut paint = |left: usize, top: usize, right: usize, bottom: usize, color: [u8; 3]| {
            for y in top / scale..=bottom / scale {
                for x in left / scale..=right / scale {
                    let start = (y * raster_width + x) * 3;
                    rgb[start..start + 3].copy_from_slice(&color);
                }
            }
        };
        let block_starts = if spread { &[65, 680][..] } else { &[65][..] };
        for (side, &left) in block_starts.iter().enumerate() {
            let top = 90 + 18 * sheet + side * 23;
            for line in 0..17 - sheet {
                let y = top + line * 27;
                for word in 0..7 {
                    let x = left + word * 60;
                    let run = 25 + (word * 7 + line * 5 + side * 3) % 24;
                    for i in 0..4 {
                        paint(
                            x + i * 5,
                            y + i % 2,
                            x + i * 5 + 2,
                            y + 12 + i % 3,
                            [18, 17, 15],
                        );
                    }
                    paint(x + 2, y + 10, x + run, y + 12, [25, 24, 22]);
                }
            }
        }
        if spread {
            paint(width / 2 - 7, 5, width / 2 + 6, height - 6, [125, 121, 116]);
        }
        let page = 3 + sheet as u32 * 3;
        let (wp, hp) = (width as f64 * 72. / 150., height as f64 * 72. / 150.);
        objects.push((page, format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {wp:.4} {hp:.4}] /Resources << /XObject << /Im0 {} 0 R >> >> /Contents {} 0 R >>",
            page + 1, page + 2
        ).into_bytes()));
        let mut image = format!(
            "<< /Type /XObject /Subtype /Image /Width {raster_width} /Height {raster_height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
            rgb.len()
        ).into_bytes();
        image.extend(rgb);
        image.extend(b"\nendstream");
        objects.push((page + 1, image));
        let content = format!("q {wp:.4} 0 0 {hp:.4} 0 0 cm /Im0 Do Q\n");
        objects.push((
            page + 2,
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            )
            .into_bytes(),
        ));
    }
    write_pdf_objects(&objects, 1)
}

/// Document margins affect the output frame, not stored detection or placement calibration.
/// A regular CI regression runs actual detection, cleaned preview and conversion on two small sheets.
#[test]
fn changed_document_margins_reuse_detection_in_a_small_matched_scan(
) -> Result<(), Box<dyn std::error::Error>> {
    margin_reuse_cases(&[false], &[true], &[[0, 4, 9, 15]], 2)
}

/// The full single/spread, matched/unmatched, symmetric/asymmetric matrix is an explicit long check.
/// From the repository root:
/// cargo test --manifest-path native/Cargo.toml -p evb-scan-job --test scan changed_document_margins_reuse_real_detection_records_without_changing_output -- --ignored --exact --test-threads=1
#[test]
#[ignore = "full 16-case real-engine matrix; run explicitly with --ignored"]
fn changed_document_margins_reuse_real_detection_records_without_changing_output(
) -> Result<(), Box<dyn std::error::Error>> {
    margin_reuse_cases(
        &[false, true],
        &[false, true],
        &[[0; 4], [4; 4], [15; 4], [0, 4, 9, 15]],
        1,
    )
}

fn margin_reuse_cases(
    spreads: &[bool],
    matching_modes: &[bool],
    variants: &[[u32; 4]],
    scale: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    use serde_json::{json, Value};
    fn host(root: &std::path::Path, name: &str, source: &std::path::Path) -> io::Result<Files> {
        let dir = root.join(name);
        fs::create_dir(&dir)?;
        Ok(Files {
            dir,
            src: source.to_owned(),
        })
    }
    fn settings(spread: bool, matching: bool, margins: [u32; 4]) -> Value {
        let [left, top, right, bottom] = margins;
        json!({
            "preserveOriginalQuality": false,
            "layoutMode": if spread { "force-two-page" } else { "force-single" },
            "outputMode": "auto", "binarization": "auto", "normalizeIllumination": true,
            "thickness": 0, "crop": true, "matchPageSize": matching, "pageAlignment": "ink",
            "marginsMm": {"leftMm": left, "topMm": top, "rightMm": right, "bottomMm": bottom},
            "despeckleLevel": "normal", "autoDewarp": false, "readingOrder": "ltr",
            "skipBlankPages": false, "pageOverrides": {},
        })
    }
    fn detected(
        root: &std::path::Path,
        name: &str,
        source: &std::path::Path,
        settings: Value,
    ) -> Result<(Vec<u8>, Report), Box<dyn std::error::Error>> {
        let host = host(root, name, source)?;
        let report = detect(&host, &DetectOptions { settings })?;
        Ok((host.scratch("output")?.unwrap(), report))
    }
    fn rendered(
        root: &std::path::Path,
        name: &str,
        source: &std::path::Path,
        settings: Value,
        records: &[u8],
        detection: &Report,
        preview: Option<u32>,
    ) -> Result<(Vec<u8>, Value), Box<dyn std::error::Error>> {
        let host = host(root, name, source)?;
        fs::write(host.dir.join("records"), records)?;
        let report = convert(
            &host,
            &ConvertOptions {
                settings,
                detection: Some(true),
                review: Some(json!({
                    "layoutDetectionComplete": true,
                    "placementAnchorSummary": detection.placement_anchor_summary,
                })),
                preview,
                // This is the actual default Next preview DPI, not an artificial cap.
                preview_stage: preview.map(|_| PreviewStage::Cleaned),
                diagnostics: preview.is_none().then_some(true),
                ..Default::default()
            },
        )?;
        Ok((
            host.scratch("output")?.unwrap(),
            serde_json::to_value(report)?,
        ))
    }

    let root =
        std::env::temp_dir().join(format!("scan-margin-reuse-{}-{scale}", std::process::id()));
    fs::create_dir(&root)?;
    for &spread in spreads {
        let source = root.join(format!("source-{spread}.pdf"));
        fs::write(&source, margin_reuse_fixture(spread, scale))?;
        for &matching in matching_modes {
            let case = root.join(format!("{spread}-{matching}"));
            fs::create_dir(&case)?;
            let (stored_records, stored) = detected(
                &case,
                "detect-stored",
                &source,
                settings(spread, matching, [9; 4]),
            )?;
            assert_eq!(stored.page_count, 2);
            for sheet in 0..2 {
                let offset = |i: usize| {
                    u64::from_le_bytes(stored_records[i * 8..i * 8 + 8].try_into().unwrap())
                        as usize
                };
                let record: Value =
                    serde_json::from_slice(&stored_records[offset(sheet)..offset(sheet + 1)])?;
                assert_eq!(
                    record["classification"],
                    if spread {
                        "two-page-spread"
                    } else {
                        "single-uncut-page"
                    }
                );
            }
            let mut previous_target = None;
            // Even a one-variant CI run must prove margins changed the actual matched frame.
            if variants.len() == 1 && matching {
                let measured = stored.matched_size_review.as_ref().unwrap();
                previous_target = Some((
                    measured["targetWidthPoints"].as_f64().unwrap(),
                    measured["targetHeightPoints"].as_f64().unwrap(),
                ));
            }
            for (index, &margins) in variants.iter().enumerate() {
                let variant = case.join(format!("margin-{index}"));
                fs::create_dir(&variant)?;
                let options = settings(spread, matching, margins);
                let (fresh_records, fresh) =
                    detected(&variant, "detect-fresh", &source, options.clone())?;
                assert_eq!(
                    fresh_records, stored_records,
                    "{spread}/{matching}/{margins:?}: detect records"
                );
                assert_eq!(
                    fresh.placement_anchor_summary,
                    stored.placement_anchor_summary
                );
                let (new_pdf, new_report) = rendered(
                    &variant,
                    "convert-fresh",
                    &source,
                    options.clone(),
                    &fresh_records,
                    &fresh,
                    None,
                )?;
                let (old_pdf, old_report) = rendered(
                    &variant,
                    "convert-stored",
                    &source,
                    options.clone(),
                    &stored_records,
                    &stored,
                    None,
                )?;
                assert_eq!(
                    new_report, old_report,
                    "{spread}/{matching}/{margins:?}: conversion geometry"
                );
                let output_count = if spread { 4 } else { 2 };
                assert_eq!(
                    new_report["outputMappings"].as_array().unwrap().len(),
                    output_count
                );
                assert_eq!(
                    omit_id(new_pdf),
                    omit_id(old_pdf),
                    "{spread}/{matching}/{margins:?}: PDF streams and dimensions"
                );

                let mut target = None;
                for page in 1..=2 {
                    let (new_preview, new_metadata) = rendered(
                        &variant,
                        &format!("preview-{page}-fresh"),
                        &source,
                        options.clone(),
                        &fresh_records,
                        &fresh,
                        Some(page),
                    )?;
                    let (old_preview, old_metadata) = rendered(
                        &variant,
                        &format!("preview-{page}-stored"),
                        &source,
                        options.clone(),
                        &stored_records,
                        &stored,
                        Some(page),
                    )?;
                    assert_eq!(
                        new_metadata, old_metadata,
                        "{spread}/{matching}/{margins:?}: preview geometry and matched review"
                    );
                    assert_eq!(
                        new_preview, old_preview,
                        "{spread}/{matching}/{margins:?}: preview pixels"
                    );
                    assert_eq!(
                        new_metadata["preview"]["outputs"].as_array().unwrap().len(),
                        if spread { 2 } else { 1 }
                    );
                    let review = &new_metadata["matchedSizeReview"];
                    assert_eq!(review.is_object(), matching);
                    if matching {
                        target = Some((
                            review["targetWidthPoints"].as_f64().unwrap(),
                            review["targetHeightPoints"].as_f64().unwrap(),
                        ));
                    }
                }
                if (index > 0 || variants.len() == 1) && matching {
                    assert_ne!(
                        target, previous_target,
                        "margins actually change the matched frame"
                    );
                }
                previous_target = target;
            }
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

type Checked<T> = Result<T, Box<dyn std::error::Error>>;

/// Letter pages at 150 dpi with a block of words from x 150 to 480 pt and
/// y 180 to 612 pt, and the given annotations on each page.
fn annotated_scan_pdf(pages: &[&str]) -> Vec<u8> {
    annotated_scan_pdf_with_page_extras(pages, "")
}

fn annotated_scan_pdf_with_page_extras(pages: &[&str], page_extras: &str) -> Vec<u8> {
    scan_with_catalog(pages, page_extras, "")
}

fn scan_with_catalog(pages: &[&str], page_extras: &str, catalog: &str) -> Vec<u8> {
    let (width, height) = (1275usize, 1650usize);
    let mut pixels = vec![250u8; width * height];
    for line in 0..30 {
        for word in 0..11 {
            let (left, top) = (313 + word * 63, 375 + line * 30);
            for stroke in 0..6 {
                for y in top..top + 14 {
                    let x = left + stroke * 8;
                    pixels[y * width + x..y * width + x + 4].fill(20);
                }
            }
        }
    }
    let mut image = format!("<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n", pixels.len()).into_bytes();
    image.extend_from_slice(&pixels);
    image.extend_from_slice(b"\nendstream");
    let content = "q 612 0 0 792 0 0 cm /Im0 Do Q\n";
    let mut objects = vec![
        (
            1,
            format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>").into_bytes(),
        ),
        (3, image),
        (
            4,
            format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            )
            .into_bytes(),
        ),
    ];
    let mut kids = String::new();
    for (index, annotations) in pages.iter().enumerate() {
        let id = 5 + index as u32;
        kids.push_str(&format!("{id} 0 R "));
        objects.push((id, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] {page_extras} /Resources << /XObject << /Im0 3 0 R >> >> /Contents 4 0 R /Annots [{annotations}] >>").into_bytes()));
    }
    objects.push((
        2,
        format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()).into_bytes(),
    ));
    write_pdf_objects(&objects, 1)
}

/// Detects and converts `pdf` with automatic crop, zero margins and `extra`
/// settings. Returns each output page's size and the summary.
fn cleaned_sizes(
    label: &str,
    pages: &[&str],
    extra: serde_json::Value,
) -> Checked<(Vec<(f64, f64)>, Summary)> {
    cleaned_pdf_sizes(label, annotated_scan_pdf(pages), extra)
}

fn cleaned_pdf_sizes(
    label: &str,
    pdf: Vec<u8>,
    extra: serde_json::Value,
) -> Checked<(Vec<(f64, f64)>, Summary)> {
    let (output, summary) = cleaned_pdf(label, pdf, extra)?;
    let sizes = evb_pdf_page_ops::ScanSource::open(&output)?
        .outline()?
        .iter()
        .map(|page| {
            (
                page["widthPoints"].as_f64().unwrap(),
                page["heightPoints"].as_f64().unwrap(),
            )
        })
        .collect();
    Ok((sizes, summary))
}

fn cleaned_pdf(label: &str, pdf: Vec<u8>, extra: serde_json::Value) -> Checked<(Vec<u8>, Summary)> {
    let dir = std::env::temp_dir().join(format!("scan-notes-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("input.pdf");
    fs::write(&src, pdf)?;
    let host = Files { dir, src };
    let mut settings = serde_json::json!({
        "layoutMode": "force-single", "outputMode": "grayscale", "crop": true,
        "matchPageSize": false,
        "marginsMm": {"leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0},
        "pageOverrides": {},
    });
    for (key, value) in extra.as_object().unwrap() {
        settings[key] = value.clone();
    }
    detect_records(&host, &settings)?;
    // The app converts in a folder of its own, without detection's checkpoints.
    for entry in fs::read_dir(&host.dir)? {
        let path = entry?.path();
        if !path.ends_with("records") && path != host.src {
            fs::remove_file(path)?;
        }
    }
    let report = convert(
        &host,
        &ConvertOptions {
            settings,
            detection: Some(true),
            ..Default::default()
        },
    )?;
    let output = host.scratch("output")?.unwrap();
    fs::remove_dir_all(host.dir)?;
    Ok((output, report.summary.unwrap()))
}

const MARGIN_NOTE: &str =
    "<< /Type /Annot /Subtype /Square /Rect [20 400 60 430] /C [1 0 0] /F 4 >>";

#[test]
fn automatic_crop_keeps_margin_annotations() -> Checked<()> {
    let plain = cleaned_sizes("plain", &[""], serde_json::json!({}))?.0[0];
    assert!(plain.0 < 345., "the crop follows the print: {plain:?}");

    let (sizes, summary) = cleaned_sizes("note", &[MARGIN_NOTE], serde_json::json!({}))?;
    // From the note's left edge to the right edge of the words.
    assert!(
        (sizes[0].0 - plain.0 - 130.).abs() < 8.,
        "{sizes:?} {plain:?}"
    );
    assert!((sizes[0].1 - plain.1).abs() < 1., "{sizes:?} {plain:?}");
    assert!(summary.annotations_outside_crop.is_none());

    for (label, unseen) in [
        ("link", "/Subtype /Link /Border [0 0 0]"),
        ("field", "/Subtype /Widget /FT /Tx /T (name)"),
        ("popup", "/Subtype /Popup"),
        ("hidden", "/Subtype /Square /F 2"),
    ] {
        let page = format!("<< /Type /Annot {unseen} /Rect [20 400 60 430] >>");
        let (sizes, summary) = cleaned_sizes(label, &[&page], serde_json::json!({}))?;
        assert_eq!(sizes[0], plain, "{label}");
        assert!(summary.annotations_outside_crop.is_none(), "{label}");
    }
    Ok(())
}

#[test]
fn a_manual_crop_stays_and_the_summary_names_the_annotations_it_cuts() -> Checked<()> {
    let settings = serde_json::json!({"pageOverrides": {"2": {"manualContentBoxes": {"full": {
        "xNormalized": 0.25, "yNormalized": 0.25, "widthNormalized": 0.5, "heightNormalized": 0.5,
        "rotationDegrees": 0,
    }}}}});
    for lossless in [false, true] {
        let mut settings = settings.clone();
        settings["preserveOriginalQuality"] = lossless.into();
        let (sizes, summary) = cleaned_sizes(
            if lossless {
                "manual-lossless"
            } else {
                "manual"
            },
            &[MARGIN_NOTE, MARGIN_NOTE, ""],
            settings,
        )?;
        assert!((sizes[1].0 - 306.).abs() < 1., "{sizes:?}");
        assert_eq!(
            summary.annotations_outside_crop,
            Some(serde_json::json!({"count": 1, "pages": [2]})),
            "lossless {lossless}"
        );
    }
    Ok(())
}

#[test]
fn a_discarded_half_neither_grows_for_its_annotations_nor_hides_them() -> Checked<()> {
    let keep_right = serde_json::json!({"pageOverrides": {"1": {
        "layoutOverride": "keep-right",
        "manualSplit": {"xNormalized": 0.2, "rotationDegrees": 0},
    }}});
    let (plain, _) = cleaned_sizes("half-plain", &[""], keep_right.clone())?;
    let (noted, summary) = cleaned_sizes("half-note", &[MARGIN_NOTE], keep_right)?;
    assert_eq!(noted, plain);
    assert_eq!(
        summary.annotations_outside_crop,
        Some(serde_json::json!({"count": 1, "pages": [1]}))
    );
    Ok(())
}

#[test]
fn one_far_annotation_does_not_size_the_matched_pages() -> Checked<()> {
    let matched = serde_json::json!({"matchPageSize": true});
    let (plain, _) = cleaned_sizes("matched-plain", &[""; 6], matched.clone())?;
    let mut pages = [""; 6];
    pages[2] = MARGIN_NOTE;
    let (one, summary) = cleaned_sizes("matched-one", &pages, matched.clone())?;
    for (size, expected) in one.iter().zip(&plain) {
        assert!(
            (size.0 - expected.0).abs() < 1. && (size.1 - expected.1).abs() < 1.,
            "{one:?} {plain:?}"
        );
    }
    assert!(summary.annotations_outside_crop.is_none(), "{summary:?}");

    let (all, _) = cleaned_sizes("matched-all", &[MARGIN_NOTE; 6], matched)?;
    assert!(all[0].0 > plain[0].0 + 120., "{all:?} {plain:?}");
    Ok(())
}

#[test]
fn alternate_view_mediabox_annotation_outside_crop_is_reported() -> Checked<()> {
    // Source page has MediaBox [0 0 612 792] and tighter CropBox [100 0 612 792],
    // while MARGIN_NOTE sits at [20 400 60 430] (outside CropBox, inside MediaBox).
    let pdf = annotated_scan_pdf_with_page_extras(&[MARGIN_NOTE], "/CropBox [100 0 612 792]");
    let run = |label: &str,
               lossless: bool,
               mediabox: bool,
               manual_crop: bool|
     -> Checked<Option<serde_json::Value>> {
        let dir = std::env::temp_dir().join(format!(
            "scan-altview-annot-{label}-{lossless}-{mediabox}-{manual_crop}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir)?;
        let src = dir.join("input.pdf");
        fs::write(&src, &pdf)?;
        let host = Files { dir, src };
        let mut settings = serde_json::json!({
            "layoutMode": "force-single",
            "outputMode": "grayscale",
            "crop": true,
            "matchPageSize": false,
            "preserveOriginalQuality": lossless,
            "marginsMm": {"leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0},
            "pageOverrides": {},
        });
        if manual_crop {
            settings["pageOverrides"]["1"] = serde_json::json!({
                "manualContentBoxes": {"full": {
                    "xNormalized": 0.25, "yNormalized": 0.25,
                    "widthNormalized": 0.5, "heightNormalized": 0.5,
                    "rotationDegrees": 0,
                }}
            });
        }
        let review = mediabox.then(|| {
            serde_json::json!({
                "sourcePageMetadataByPage": {"1": {"renderBox": "mediabox"}}
            })
        });
        let report = convert(
            &host,
            &ConvertOptions {
                settings,
                review,
                ..Default::default()
            },
        )?;
        fs::remove_dir_all(host.dir)?;
        Ok(report.summary.unwrap().annotations_outside_crop)
    };
    for lossless in [false, true] {
        // Under the default CropBox, the annotation was never visible.
        assert_eq!(
            run("cropbox-cut", lossless, false, true)?,
            None,
            "lossless {lossless}"
        );
        // Under the MediaBox alternate view, cutting it off must be reported.
        assert_eq!(
            run("mediabox-cut", lossless, true, true)?,
            Some(serde_json::json!({"count": 1, "pages": [1]})),
            "lossless {lossless}"
        );
        // Automatic crop keeps the visible MediaBox annotation without warning.
        assert_eq!(
            run("mediabox-auto", lossless, true, false)?,
            None,
            "lossless {lossless}"
        );
    }
    Ok(())
}

#[test]
fn rotated_lossless_annotations_outside_crop_tracks_assembled_transform() -> Checked<()> {
    // 1. Rotated lossless manual crop (90 and 270 deg): reports when the crop
    //    excludes the annotation and stays silent when the crop keeps it.
    for rotation in [90, 270] {
        let cut_settings = serde_json::json!({
            "preserveOriginalQuality": true,
            "pageOverrides": {"1": {
                "rotationDegrees": rotation,
                "manualContentBoxes": {"full": {
                    "xNormalized": 0.25, "yNormalized": 0.25,
                    "widthNormalized": 0.5, "heightNormalized": 0.5,
                    "rotationDegrees": rotation,
                }},
            }},
        });
        let (_, summary) = cleaned_sizes(
            &format!("rot-lossless-cut-{rotation}"),
            &[MARGIN_NOTE],
            cut_settings,
        )?;
        assert_eq!(
            summary.annotations_outside_crop,
            Some(serde_json::json!({"count": 1, "pages": [1]})),
            "rotation {rotation} cut"
        );

        let keep_settings = serde_json::json!({
            "preserveOriginalQuality": true,
            "pageOverrides": {"1": {
                "rotationDegrees": rotation,
                "manualContentBoxes": {"full": {
                    "xNormalized": 0.0, "yNormalized": 0.0,
                    "widthNormalized": 1.0, "heightNormalized": 1.0,
                    "rotationDegrees": rotation,
                }},
            }},
        });
        let (_, summary) = cleaned_sizes(
            &format!("rot-lossless-keep-{rotation}"),
            &[MARGIN_NOTE],
            keep_settings,
        )?;
        assert_eq!(
            summary.annotations_outside_crop, None,
            "rotation {rotation} keep"
        );
    }

    // 2. Rotated lossless matched-size output (`half == "full"`): the output
    //    page box is the larger matched canvas, so only `sourceClipRect` clips
    //    out page 2's annotation.
    let matched_settings = serde_json::json!({
        "preserveOriginalQuality": true,
        "matchPageSize": true,
        "pageOverrides": {
            "1": {
                "rotationDegrees": 90,
                "manualContentBoxes": {"full": {
                    "xNormalized": 0.0, "yNormalized": 0.0,
                    "widthNormalized": 1.0, "heightNormalized": 1.0,
                    "rotationDegrees": 90,
                }},
            },
            "2": {
                "rotationDegrees": 90,
                "manualContentBoxes": {"full": {
                    "xNormalized": 0.25, "yNormalized": 0.25,
                    "widthNormalized": 0.5, "heightNormalized": 0.5,
                    "rotationDegrees": 90,
                }},
            },
        },
    });
    let (_, summary) = cleaned_sizes(
        "rot-lossless-matched-clip",
        &["", MARGIN_NOTE],
        matched_settings,
    )?;
    assert_eq!(
        summary.annotations_outside_crop,
        Some(serde_json::json!({"count": 1, "pages": [2]}))
    );

    // 3. Rotated lossless `keep-right` with padded margins: the annotation in
    //    the discarded left half (near bottom of unrotated user space under
    //    90 deg CW rotation) falls inside the padded output box yet outside
    //    `keptRegion`, so `split_output` drops it and the notice must report it.
    let bottom_note = "<< /Type /Annot /Subtype /Square /Rect [250 110 290 140] /C [1 0 0] /F 4 >>";
    let dir = std::env::temp_dir().join(format!("scan-rot-keep-right-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("input.pdf");
    fs::write(&src, annotated_scan_pdf(&[bottom_note]))?;
    let host = Files { dir, src };
    let report = convert(
        &host,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": "force-single",
                "outputMode": "grayscale",
                "crop": true,
                "matchPageSize": false,
                "preserveOriginalQuality": true,
                "marginsMm": {"leftMm": 40, "topMm": 0, "rightMm": 0, "bottomMm": 0},
                "pageOverrides": {"1": {
                    "rotationDegrees": 90,
                    "layoutOverride": "keep-right",
                    "manualSplit": {"xNormalized": 0.22, "rotationDegrees": 90},
                }},
            }),
            ..Default::default()
        },
    )?;
    let output = host.scratch("output")?.unwrap();
    let doc = lopdf::Document::load_mem(&output)?;
    let page_id = *doc.get_pages().values().next().unwrap();
    let page_dict = doc.get_dictionary(page_id)?;
    assert_eq!(page_dict.get(b"Rotate")?.as_i64()?, 90);
    let kept_annots = page_dict
        .get(b"Annots")
        .ok()
        .and_then(|obj| obj.as_array().ok())
        .map_or(0, Vec::len);
    assert_eq!(
        kept_annots, 0,
        "discarded left-half annotation must be omitted from the rotated lossless page"
    );
    assert_eq!(
        report.summary.unwrap().annotations_outside_crop,
        Some(serde_json::json!({"count": 1, "pages": [1]}))
    );
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn a_small_clip_below_five_percent_is_still_reported() -> Checked<()> {
    // Source page is 612x792; manual crop `x=0.25..0.75` keeps `x=153..459`.
    // A 300 pt highlight at `[140 400 440 420]` loses 13 pt (4.3%, leaving
    // 95.7% shown), which the old `< 0.95` scalar sum silently missed.
    let clipped_highlight =
        "<< /Type /Annot /Subtype /Highlight /Rect [140 400 440 420] /C [1 1 0] /F 4 >>";
    let inside_highlight =
        "<< /Type /Annot /Subtype /Highlight /Rect [155 400 440 420] /C [1 1 0] /F 4 >>";
    for lossless in [false, true] {
        let settings = serde_json::json!({
            "preserveOriginalQuality": lossless,
            "pageOverrides": {"1": {"manualContentBoxes": {"full": {
                "xNormalized": 0.25, "yNormalized": 0.25,
                "widthNormalized": 0.5, "heightNormalized": 0.5,
                "rotationDegrees": 0,
            }}}},
        });
        let (_, cut_summary) = cleaned_sizes(
            &format!("small-clip-cut-{lossless}"),
            &[clipped_highlight],
            settings.clone(),
        )?;
        assert_eq!(
            cut_summary.annotations_outside_crop,
            Some(serde_json::json!({"count": 1, "pages": [1]})),
            "lossless {lossless}"
        );
        let (_, kept_summary) = cleaned_sizes(
            &format!("small-clip-kept-{lossless}"),
            &[inside_highlight],
            settings,
        )?;
        assert_eq!(
            kept_summary.annotations_outside_crop, None,
            "lossless {lossless}"
        );
    }
    Ok(())
}

/// 150 dpi synthetic pages (`720x960` px, `345.6x460.8` pt), each either
/// cylindrically bowed (amplitude 34 px, matching the harness curl fixture) or
/// flat, with the given raw PDF `/Annots` entries.
fn curved_and_flat_annotated_pdf(pages: &[(bool, &str)]) -> Vec<u8> {
    let (width, height) = (720usize, 960usize);
    let render_raster = |curved: bool| -> Vec<u8> {
        let mut pixels = vec![241u8; width * height];
        let amplitude = if curved { 34.0 } else { 0.0 };
        let baselines = [190.0, 260.0, 330.0, 400.0, 470.0, 540.0, 610.0, 680.0];
        for (line, baseline) in baselines.iter().copied().enumerate() {
            let ink = 65 + (line % 2) as u8 * 8;
            for column in 0..18 {
                let left = 105 + column * 29;
                let normalized = (left as f64 - width as f64 * 0.5) / (width as f64 * 0.5);
                let top = (baseline + amplitude * normalized * normalized).round() as usize;
                let (gw, gh) = (10usize, 15usize);
                for y in top..top + gh {
                    for x in left..left + 2 {
                        pixels[y * width + x] = ink;
                    }
                    for x in left + gw - 2..left + gw {
                        pixels[y * width + x] = ink;
                    }
                }
                for y in [top, top + gh / 2, top + gh - 2] {
                    for dy in 0..2 {
                        pixels[(y + dy) * width + left..(y + dy) * width + left + gw].fill(ink);
                    }
                }
            }
        }
        pixels
    };
    let image_stream = |pixels: &[u8]| {
        let mut out = format!(
            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
             /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
            pixels.len()
        )
        .into_bytes();
        out.extend_from_slice(pixels);
        out.extend_from_slice(b"\nendstream");
        out
    };
    let curved_pixels = render_raster(true);
    let flat_pixels = render_raster(false);
    let content = "q 345.6 0 0 460.8 0 0 cm /Im0 Do Q\n";
    let content_stream = format!(
        "<< /Length {} >>\nstream\n{content}endstream",
        content.len()
    )
    .into_bytes();
    let mut objects = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (3, image_stream(&curved_pixels)),
        (4, image_stream(&flat_pixels)),
        (5, content_stream),
    ];
    let mut kids = String::new();
    for (index, &(curved, annotations)) in pages.iter().enumerate() {
        let id = 6 + index as u32;
        let image_obj = if curved { 3 } else { 4 };
        kids.push_str(&format!("{id} 0 R "));
        objects.push((
            id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 345.6 460.8] \
                 /Resources << /XObject << /Im0 {image_obj} 0 R >> >> \
                 /Contents 5 0 R /Annots [{annotations}] >>"
            )
            .into_bytes(),
        ));
    }
    objects.push((
        2,
        format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()).into_bytes(),
    ));
    write_pdf_objects(&objects, 1)
}

#[test]
fn auto_dewarp_skips_only_curved_annotated_pages_with_a_warning() -> Checked<()> {
    let note = "<< /Type /Annot /Subtype /Square /Rect [100 200 140 240] /C [1 0 0] /F 4 >>";
    let dir = std::env::temp_dir().join(format!("scan-dewarp-annot-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = dir.join("input.pdf");
    // Page 1: curved, unannotated (must be flattened).
    // Page 2: curved, annotated (must skip flattening, keep annotation, emit warning).
    // Page 3: flat, annotated (must keep annotation with no false flattening warning).
    fs::write(
        &src,
        curved_and_flat_annotated_pdf(&[(true, ""), (true, note), (false, note), (true, note)]),
    )?;
    let host = Files { dir, src };
    let settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "grayscale",
        "crop": true,
        "matchPageSize": false,
        "autoDewarp": true,
        "marginsMm": {"leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0},
        "pageOverrides": {},
    });
    detect_records(&host, &settings)?;
    for entry in fs::read_dir(&host.dir)? {
        let path = entry?.path();
        if !path.ends_with("records") && path != host.src {
            fs::remove_file(path)?;
        }
    }

    // Preview of the curved annotated page also skips flattening and carries the warning.
    let preview_report = convert(
        &host,
        &ConvertOptions {
            settings: settings.clone(),
            detection: Some(true),
            preview: Some(2),
            ..Default::default()
        },
    )?;
    let preview = preview_report.preview.expect("preview payload");
    let preview_meta = &preview["outputs"][0]["metadata"];
    assert!(
        preview_meta["dewarpMapping"].is_null(),
        "preview of curved annotated page should not be flattened: {preview_meta}"
    );
    assert!(
        preview_meta["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .any(|warning| warning.contains("flattening") && warning.contains("annotations")),
        "preview missing annotation flattening warning: {preview_meta}"
    );

    // Clear preview scratch so full convert runs cleanly.
    for entry in fs::read_dir(&host.dir)? {
        let path = entry?.path();
        if !path.ends_with("records") && path != host.src {
            fs::remove_file(path)?;
        }
    }

    let report = convert(
        &host,
        &ConvertOptions {
            settings,
            detection: Some(true),
            diagnostics: Some(true),
            ..Default::default()
        },
    )?;
    let summary = report.summary.expect("convert summary");
    assert_eq!(summary.output_pages, 4);
    assert_eq!(
        summary.flattening_skipped,
        Some(serde_json::json!({"count":2,"pages":[2,4]}))
    );
    assert_eq!(
        report.per_page_stream_sizes[0]["renderGeometry"]["dewarped"],
        serde_json::json!(true),
        "unannotated curved page 1 must still be flattened: {:?}",
        report.per_page_stream_sizes[0]
    );
    assert_eq!(
        report.per_page_stream_sizes[1]["renderGeometry"]["dewarped"],
        serde_json::json!(false),
        "annotated curved page 2 must skip flattening: {:?}",
        report.per_page_stream_sizes[1]
    );
    assert_eq!(
        report.per_page_stream_sizes[2]["renderGeometry"]["dewarped"],
        serde_json::json!(false),
        "flat annotated page 3 must stay unflattened: {:?}",
        report.per_page_stream_sizes[2]
    );
    let skipped: Vec<_> = summary
        .warnings
        .iter()
        .filter(|warning| warning.contains("flattening"))
        .collect();
    assert_eq!(skipped.len(), 2, "warnings: {:?}", summary.warnings);
    assert!(skipped[1].starts_with("Page 4:"), "{skipped:?}");
    assert!(skipped[0].starts_with("Page 2:"), "{skipped:?}");
    let output = host.scratch("output")?.unwrap();
    let mut out_src = evb_pdf_page_ops::ScanSource::open(&output)?;
    let inspected: serde_json::Value = serde_json::from_slice(&out_src.inspect(1, 4)?)?;
    assert_eq!(
        inspected["pages"][0]["hasAnnotations"],
        serde_json::json!(false)
    );
    assert_eq!(
        inspected["pages"][1]["hasAnnotations"],
        serde_json::json!(true)
    );
    assert_eq!(
        inspected["pages"][2]["hasAnnotations"],
        serde_json::json!(true)
    );
    assert_eq!(inspected["pages"][3]["hasAnnotations"], true);
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

/// Vector pages before a long tail of unused objects: a small file with a large index.
fn pages_with_a_large_index(count: usize) -> Vec<u8> {
    let mut objects: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, Vec::new()),
        (
            3,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ),
    ];
    let mut kids = String::new();
    for page in 0..count as u32 {
        let id = 4 + 2 * page;
        kids.push_str(&format!("{id} 0 R "));
        let text: String = (0..12)
            .map(|line| {
                format!(
                    "BT /F1 12 Tf 60 {} Td (Page {page}, line {line} of the text) Tj ET\n",
                    340 - line * 22
                )
            })
            .collect();
        objects.push((id, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", id + 1).into_bytes()));
        objects.push((
            id + 1,
            format!(
                "<< /Length {} >>\nstream\n{text}\nendstream",
                text.len() + 1
            )
            .into_bytes(),
        ));
    }
    objects[1].1 = format!("<< /Type /Pages /Kids [{kids}] /Count {count} >>").into_bytes();
    let next = objects.last().unwrap().0 + 1;
    objects.extend((next..next + 10_000).map(|id| (id, b"null".to_vec())));
    write_pdf_objects(&objects, 1)
}

#[test]
fn a_page_is_drawn_without_reading_the_index_of_the_book_again(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::cell::Cell;

    struct Counted {
        files: Files,
        workers: usize,
        read: Cell<usize>,
    }
    impl Host for Counted {
        fn input_len(&self, i: usize) -> io::Result<u64> {
            self.files.input_len(i)
        }
        fn read_at(&self, i: usize, o: u64, b: &mut [u8]) -> io::Result<()> {
            self.read.set(self.read.get() + b.len());
            self.files.read_at(i, o, b)
        }
        fn create(&self, n: &str) -> io::Result<Box<dyn Write + '_>> {
            self.files.create(n)
        }
        fn scratch(&self, n: &str) -> io::Result<Option<Vec<u8>>> {
            self.files.scratch(n)
        }
        fn scratch_len(&self, n: &str) -> io::Result<Option<u64>> {
            self.files.scratch_len(n)
        }
        fn read_scratch_at(&self, n: &str, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.files.read_scratch_at(n, offset, buf)
        }
        fn rename(&self, a: &str, b: &str) -> io::Result<()> {
            self.files.rename(a, b)
        }
        fn remove(&self, n: &str) -> io::Result<()> {
            self.files.remove(n)
        }
        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            self.workers
        }
    }

    let root = std::env::temp_dir().join(format!("scan-index-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root)?;
    let src = root.join("book.pdf");
    let pdf = pages_with_a_large_index(24);
    fs::write(&src, &pdf)?;
    let detected = |workers: usize| -> Result<(Vec<u8>, usize), Box<dyn std::error::Error>> {
        let dir = root.join(workers.to_string());
        fs::create_dir(&dir)?;
        let host = Counted {
            files: Files {
                dir,
                src: src.clone(),
            },
            workers,
            read: Cell::new(0),
        };
        let settings = serde_json::json!({"layoutMode":"auto","outputMode":"auto","crop":true,"matchPageSize":true,"pageAlignment":"ink","marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
        detect(&host, &DetectOptions { settings })?;
        Ok((host.scratch("output")?.unwrap(), host.read.get()))
    };
    let (one, read) = detected(1)?;
    // Half of the file is its index, and every page used to read that again.
    assert!(
        read < 5 * pdf.len(),
        "{read} bytes read of a {} byte file",
        pdf.len()
    );
    assert!(
        detected(4)?.0 == one,
        "the number of workers changed the records"
    );
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn a_damaged_picture_is_named_and_retried_without_stopping_other_pages(
) -> Result<(), Box<dyn std::error::Error>> {
    let text = "BT /F1 12 Tf 60 340 Td (Some text) Tj ET q 200 0 0 150 50 60 cm /Im Do Q";
    let pdf = write_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [7 0 R 4 0 R 9 0 R] /Count 3 >>".to_vec()),
            (3, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec()),
            (4, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /CropBox [10 20 290 380] /Resources << /Font << /F1 3 0 R >> /XObject << /Im 6 0 R >> >> /Contents 5 0 R >>".to_vec()),
            (5, format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()).into_bytes()),
            (6, b"<< /Type /XObject /Subtype /Image /Width 100 /Height 100 /BitsPerComponent 8 /ColorSpace /DeviceGray /Length 10 >>\nstream\n0123456789\nendstream".to_vec()),
            (7, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 8 0 R >>".to_vec()),
            (8, b"<< /Length 20 >>\nstream\n0 g 30 40 70 80 re f\nendstream".to_vec()),
            (9, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 10 0 R >>".to_vec()),
            (10, b"<< /Length 20 >>\nstream\n0 g 40 50 70 80 re f\nendstream".to_vec()),
        ],
        1,
    );
    let root = std::env::temp_dir().join(format!("scan-damaged-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root)?;
    let src = root.join("book.pdf");
    fs::write(&src, pdf)?;
    let host = Files {
        dir: root.clone(),
        src,
    };
    let settings = serde_json::json!({"layoutMode":"auto","outputMode":"auto","crop":true,"matchPageSize":true,"pageAlignment":"ink","marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
    let opts = DetectOptions { settings };
    assert_eq!(detect(&host, &opts)?.page_count, 3);
    let record = |i| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        Ok(serde_json::from_slice(
            &host.scratch(&format!("record-{i}"))?.unwrap(),
        )?)
    };
    let mut failed = record(1)?;
    let reason = failed["inspectionError"]
        .as_str()
        .expect("damaged image is a page error");
    assert!(reason.contains("Page 2"), "{reason}");
    assert_eq!(failed["sourcePageMetadata"]["renderBox"], "cropbox");
    assert_eq!(
        failed["sourcePageMetadata"]["widthPoints"].as_f64(),
        Some(280.)
    );
    assert_eq!(
        failed["sourcePageMetadata"]["heightPoints"].as_f64(),
        Some(360.)
    );
    assert!(record(0)?["inspectionError"].is_null());
    assert!(record(2)?["inspectionError"].is_null());
    assert!(!root.join("analysis-false-1-false-false").exists());
    let original_failure = failed.clone();
    failed["inspectionError"] = "obsolete failure".into();
    fs::write(root.join("record-1"), serde_json::to_vec(&failed)?)?;
    let good = [record(0)?, record(2)?];
    assert_eq!(detect(&host, &opts)?.page_count, 3);
    assert_eq!(record(1)?, original_failure);
    assert_eq!([record(0)?, record(2)?], good);
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// Hidden text inside a form cannot be copied to the cleaned page. It used to stop the whole book at
/// its last step.
#[test]
fn a_book_is_cleaned_and_only_the_page_with_form_text_loses_its_text(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("scan-form-text-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let (width, height) = (300usize, 400usize);
    let mut picture = vec![245u8; width * height * 3];
    for line in 0..12 {
        for y in 40 + line * 26..46 + line * 26 {
            picture[(y * width + 40) * 3..(y * width + 260) * 3].fill(20);
        }
    }
    let stream = |entries: &str, data: &[u8]| {
        let mut body = format!("<< {entries} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        body
    };
    let hidden = |word: &str| format!("BT 3 Tr /F1 10 Tf 40 300 Td ({word}) Tj ET");
    let page = |contents: u32| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents {contents} 0 R \
             /Resources << /XObject << /Im0 4 0 R /Fm0 5 0 R >> /Font << /F1 6 0 R >> >> >>"
        )
        .into_bytes()
    };
    let image = "q 300 0 0 400 0 0 cm /Im0 Do Q ";
    let src = dir.join("book.pdf");
    fs::write(
        &src,
        write_pdf_objects(
            &[
                (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
                (
                    2,
                    b"<< /Type /Pages /Kids [7 0 R 8 0 R 9 0 R] /Count 3 >>".to_vec(),
                ),
                (
                    4,
                    stream(
                        "/Type /XObject /Subtype /Image /Width 300 /Height 400 \
                         /ColorSpace /DeviceRGB /BitsPerComponent 8",
                        &picture,
                    ),
                ),
                (
                    5,
                    stream(
                        "/Type /XObject /Subtype /Form /BBox [0 0 300 400] \
                         /Resources << /Font << /F1 6 0 R >> >>",
                        hidden("Second").as_bytes(),
                    ),
                ),
                (
                    6,
                    b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
                ),
                (7, page(10)),
                (8, page(11)),
                (9, page(12)),
                (
                    10,
                    stream("", format!("{image}{}", hidden("First")).as_bytes()),
                ),
                (11, stream("", format!("{image}/Fm0 Do").as_bytes())),
                (
                    12,
                    stream("", format!("{image}{}", hidden("Third")).as_bytes()),
                ),
            ],
            1,
        ),
    )?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    let settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "bw",
        "crop": false,
        "matchPageSize": false,
        "pageOverrides": {}
    });
    detect_records(&host, &settings)?;
    let report = convert(
        &host,
        &ConvertOptions {
            settings,
            detection: Some(true),
            ..Default::default()
        },
    )?;
    let summary = report.summary.expect("expected summary");
    assert_eq!(summary.output_pages, 3);
    assert_eq!(
        summary.source_text_omission,
        Some(serde_json::json!({"count": 1, "pages": [2]}))
    );
    let text = std::process::Command::new("pdftotext")
        .arg(dir.join("output"))
        .arg("-")
        .output()?;
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("First") && text.contains("Third"), "{text}");
    assert!(!text.contains("Second"), "{text}");
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn cropped_paper_keeps_pocket_scan_margins() -> Result<(), Box<dyn std::error::Error>> {
    // The 1100 × 1650 scan needs 59 px per side even after its cropped
    // paper becomes smaller than 500 mm at one point per pixel.
    check_cropped_paper("pocket", 1, None)
}

#[test]
fn mixed_crop_scales_do_not_shrink_the_ordinary_page() -> Result<(), Box<dyn std::error::Error>> {
    // Equal requests with different scales, then separate width and height
    // setters. In all cases check the same ordinary page, including its PDF
    // image transform: shrinking it can leave the outer paper unchanged.
    check_cropped_paper("ordinary-first", 2, Some(2))?;
    check_cropped_paper("tall-first", 2, Some(1))?;
    check_cropped_paper("twenty-plus-one", 21, Some(21))
}

fn check_cropped_paper(
    label: &str,
    count: u32,
    tall_page: Option<u32>,
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("scan-crop-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let host = Files {
        src: dir.join("scan.pdf"),
        dir,
    };
    let pocket = tall_page.is_none();
    let (w, h) = if pocket { (1100, 1650) } else { (3000, 4000) };
    let ordinary = make_lined_pgm(w, h);
    let tall = tall_page.map(|_| make_lined_pgm(4500, 6000));
    let mut settings = json!({
        "layoutMode":"force-single", "outputMode":"grayscale", "pageAlignment":"top-left",
        "crop":true, "matchPageSize":true, "preserveOriginalQuality":true, "pageOverrides":{}
    });
    let pages = (1..=count).map(|n| {
        let (data, width_points, height_points, bw, bh, mm) = if Some(n) == tall_page {
            if count == 2 {
                (tall.as_ref().unwrap(), 4500., 6000., 0.5, 0.5, 5)
            } else {
                (tall.as_ref().unwrap(), 4500., 6000., 0.4, 0.5, 10)
            }
        } else {
            (
                &ordinary,
                w as f64,
                h as f64,
                0.75,
                0.75,
                if pocket { 5 } else { 10 },
            )
        };
        settings["pageOverrides"][n.to_string()] = json!({
            "marginsMm":{"leftMm":mm,"topMm":mm,"rightMm":mm,"bottomMm":mm},
            "manualContentBoxes":{"full":{
                "xNormalized":(1.-bw)/2., "yNormalized":(1.-bh)/2.,
                "widthNormalized":bw,"heightNormalized":bh,"rotationDegrees":0
            }}
        });
        PageSpec::Image {
            page_size: Some(PdfPageSize {
                width_points,
                height_points,
            }),
            placement: None,
            rotation_degrees: 0,
            image: ImageSpec {
                source: InputSource::Bytes {
                    file_name: "sheet.pgm",
                    data,
                },
                compression: ImageCompression::Auto,
                processing: ImageProcessing::None,
                size_guardrail: None,
            },
            frames: FramePolicy::ExactlyOne,
        }
    });
    fs::write(
        &host.src,
        write_pdf(Vec::new(), pages, &PdfBuildOptions::default(), |_| {})?,
    )?;
    let number = if tall_page == Some(1) { 2 } else { 1 };
    let options = ConvertOptions {
        settings,
        pages: Some(vec![number]),
        ..Default::default()
    };
    let report = convert(
        &host,
        &ConvertOptions {
            preview: Some(number),
            preview_stage: Some(PreviewStage::Cleaned),
            ..options.clone()
        },
    )?;
    let margin = if pocket { 5. } else { 10. } * 300. / 25.4;
    let paper_width = w as f64 * 0.75 + 2. * margin;
    let review = report.matched_size_review.unwrap();
    let width = review["targetWidthPoints"].as_f64().unwrap();
    assert!((width - paper_width).abs() < 0.5, "{label}: {review}");
    let height = review["targetHeightPoints"].as_f64().unwrap();
    let paper_height = h as f64 * 0.75
        + if count == 21 {
            4. * margin
        } else {
            2. * margin
        };
    assert!((height - paper_height).abs() < 0.5, "{label}: {review}");
    let meta = &report.preview.unwrap()["outputs"][0]["metadata"];
    let px_per_pt = meta["canvasWidthPx"].as_f64().unwrap() / paper_width;
    let left = meta["placementOffsetXPx"].as_f64().unwrap();
    let content = meta["matchedCanvasContentWidthPx"].as_f64().unwrap();
    assert!(
        (left - margin * px_per_pt).abs() < 3.,
        "{label}: left {left}"
    );
    assert!(
        (content - w as f64 * 0.75 * px_per_pt).abs() < 4.,
        "{label}: content {content}"
    );

    convert(&host, &options)?;
    let bytes = fs::read(host.dir.join("output"))?;
    let mut pdf = evb_pdf_page_ops::ScanSource::open(&bytes)?;
    let info: serde_json::Value = serde_json::from_slice(&pdf.inspect(1, 1)?)?;
    let matrix = &info["pages"][0]["rasterUses"][0]["placement"];
    let placed_width = matrix[0]
        .as_f64()
        .unwrap()
        .hypot(matrix[1].as_f64().unwrap());
    assert!((placed_width - w as f64).abs() < 4., "{label}: {matrix}");
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn convert_streams_assembly_from_scratch_without_whole_leaf_reads(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::cell::RefCell;

    struct AssemblyTracker {
        files: Files,
        whole_leaf_reads: RefCell<Vec<String>>,
        range_leaf_reads: RefCell<usize>,
    }
    impl Host for AssemblyTracker {
        fn input_len(&self, i: usize) -> io::Result<u64> {
            self.files.input_len(i)
        }
        fn read_at(&self, i: usize, o: u64, b: &mut [u8]) -> io::Result<()> {
            self.files.read_at(i, o, b)
        }
        fn create(&self, n: &str) -> io::Result<Box<dyn Write + '_>> {
            self.files.create(n)
        }
        fn scratch(&self, n: &str) -> io::Result<Option<Vec<u8>>> {
            if n.starts_with("leaf-") {
                self.whole_leaf_reads.borrow_mut().push(n.to_owned());
            }
            self.files.scratch(n)
        }
        fn scratch_len(&self, n: &str) -> io::Result<Option<u64>> {
            self.files.scratch_len(n)
        }
        fn read_scratch_at(&self, n: &str, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            if n.starts_with("leaf-") {
                *self.range_leaf_reads.borrow_mut() += 1;
            }
            self.files.read_scratch_at(n, offset, buf)
        }
        fn rename(&self, a: &str, b: &str) -> io::Result<()> {
            self.files.rename(a, b)
        }
        fn remove(&self, n: &str) -> io::Result<()> {
            self.files.remove(n)
        }
        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            2
        }
    }

    let dir = std::env::temp_dir().join(format!("scan-stream-asm-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/document-ops-cleanup-two.pdf");
    let host = AssemblyTracker {
        files: Files {
            dir: dir.clone(),
            src,
        },
        whole_leaf_reads: RefCell::new(Vec::new()),
        range_leaf_reads: RefCell::new(0),
    };
    let settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "grayscale",
        "crop": false,
        "matchPageSize": false,
        "pageOverrides": {}
    });
    let report = convert(
        &host,
        &ConvertOptions {
            settings,
            ..Default::default()
        },
    )?;
    assert_eq!(report.summary.unwrap().output_pages, 2);
    assert!(
        host.whole_leaf_reads.borrow().is_empty(),
        "assembly must stream leaf PDFs by range instead of reading them whole: {:?}",
        host.whole_leaf_reads.borrow()
    );
    assert!(
        *host.range_leaf_reads.borrow() > 0,
        "expected range-backed scratch reads of leaf PDFs during assembly"
    );
    assert!(
        !dir.join("assembled.pdf").exists() && !dir.join("assembled-out.pdf").exists(),
        "temporary assembly files must be cleaned up"
    );
    let out = fs::read(dir.join("output"))?;
    assert_eq!(evb_pdf_page_ops::ScanSource::open(&out)?.page_count(), 2);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn convert_cleans_up_assembled_temp_file_when_join_scratch_fails(
) -> Result<(), Box<dyn std::error::Error>> {
    struct FailAssembledWrite<'a> {
        inner: Box<dyn Write + 'a>,
    }
    impl Write for FailAssembledWrite<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = self.inner.write(buf)?;
            Err(io::Error::other("simulated disk full during join"))
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    struct FailingJoinHost {
        files: Files,
        saw_assembled: std::sync::atomic::AtomicBool,
    }
    impl Host for FailingJoinHost {
        fn input_len(&self, i: usize) -> io::Result<u64> {
            self.files.input_len(i)
        }
        fn read_at(&self, i: usize, o: u64, b: &mut [u8]) -> io::Result<()> {
            self.files.read_at(i, o, b)
        }
        fn create(&self, n: &str) -> io::Result<Box<dyn Write + '_>> {
            let inner = self.files.create(n)?;
            if n == "assembled.pdf" {
                self.saw_assembled
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(Box::new(FailAssembledWrite { inner }))
            } else {
                Ok(inner)
            }
        }
        fn scratch(&self, n: &str) -> io::Result<Option<Vec<u8>>> {
            self.files.scratch(n)
        }
        fn scratch_len(&self, n: &str) -> io::Result<Option<u64>> {
            self.files.scratch_len(n)
        }
        fn read_scratch_at(&self, n: &str, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            self.files.read_scratch_at(n, offset, buf)
        }
        fn rename(&self, a: &str, b: &str) -> io::Result<()> {
            self.files.rename(a, b)
        }
        fn remove(&self, n: &str) -> io::Result<()> {
            self.files.remove(n)
        }
        fn progress(&self, _: u32, _: u32) -> io::Result<()> {
            Ok(())
        }
        fn workers(&self) -> usize {
            2
        }
    }

    let dir = std::env::temp_dir().join(format!("scan-join-fail-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/document-ops-cleanup-two.pdf");
    let host = FailingJoinHost {
        files: Files {
            dir: dir.clone(),
            src,
        },
        saw_assembled: std::sync::atomic::AtomicBool::new(false),
    };
    let settings = serde_json::json!({
        "layoutMode": "force-single",
        "outputMode": "grayscale",
        "crop": false,
        "matchPageSize": false,
        "pageOverrides": {}
    });
    let err = convert(
        &host,
        &ConvertOptions {
            settings,
            ..Default::default()
        },
    );
    assert!(
        host.saw_assembled.load(std::sync::atomic::Ordering::SeqCst),
        "test must reach join_scratch(assembled.pdf)"
    );
    assert!(
        err.is_err(),
        "expected join_scratch write failure to fail conversion"
    );
    assert!(
        !dir.join("assembled.pdf").exists(),
        "failed join_scratch must not leave partial assembled.pdf behind"
    );
    assert!(
        !dir.join("assembled-out.pdf").exists(),
        "failed assembly must not leave assembled-out.pdf behind"
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}

fn annotated_spread([first, second, third, fourth]: [Vec<u8>; 4]) -> Vec<u8> {
    // Print on both halves of a 720 x 480 pt sheet with an empty gutter.
    let (width, height) = (1_500_usize, 1_000_usize);
    let mut rgb = vec![246_u8; width * height * 3];
    for row in 0..28 {
        for column in 0..34 {
            for half in [110, 860] {
                let (left, top) = (half + column * 16, 90 + row * 30);
                for y in top..top + 14 {
                    for x in left..left + 10 {
                        if x < left + 3 || y < top + 3 {
                            rgb[(y * width + x) * 3..][..3].fill(30);
                        }
                    }
                }
            }
        }
    }
    let mut image = format!(
        "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n",
        rgb.len()
    )
    .into_bytes();
    image.extend_from_slice(&rgb);
    image.extend_from_slice(b"\nendstream");
    let content = "q 720 0 0 480 0 0 cm /Im0 Do Q";
    write_pdf_objects(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 720 480] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R /Annots [6 0 R 7 0 R 8 0 R 9 0 R] >>".to_vec(),
            ),
            (4, image),
            (
                5,
                format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len())
                    .into_bytes(),
            ),
            (6, first),
            (7, second),
            (8, third),
            (9, fourth),
        ],
        1,
    )
}

/// The comments and marks in the whole output file, after `layout` cut one half
/// off a two-page sheet. Both halves carry a note and a highlight.
fn comments_after(
    layout: &str,
    lossless: bool,
) -> std::result::Result<Vec<String>, Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!(
        "scan-kept-half-{layout}-{lossless}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let note = |x: i32, name: &str| {
        format!(
            "<< /Type /Annot /Subtype /Text /P 3 0 R /Rect [{x} 300 {} 318] /Contents ({name}) >>",
            x + 18
        )
        .into_bytes()
    };
    let mark = |x: i32, name: &str| {
        let right = x + 90;
        format!("<< /Type /Annot /Subtype /Highlight /P 3 0 R /C [1 1 0] /Rect [{x} 200 {right} 214] /QuadPoints [{x} 214 {right} 214 {x} 200 {right} 200] /Contents ({name}) >>")
            .into_bytes()
    };
    let pdf = annotated_spread([
        note(120, "left note"),
        mark(120, "left mark"),
        note(500, "right note"),
        mark(500, "right mark"),
    ]);
    let src = dir.join("sheet.pdf");
    fs::write(&src, pdf)?;
    let host = Files {
        dir: dir.clone(),
        src,
    };
    let report = convert(
        &host,
        &ConvertOptions {
            settings: serde_json::json!({
                "layoutMode": layout,
                "outputMode": "color",
                "crop": true,
                "matchPageSize": false,
                "preserveOriginalQuality": lossless,
                "marginsMm": { "leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0 },
                "pageOverrides": {}
            }),
            ..Default::default()
        },
    )?;
    assert_eq!(report.summary.unwrap().output_pages, 1, "{layout}");
    assert_ne!(report.output_mappings[0]["half"], "full", "{layout}");
    let output = host.scratch("output")?.unwrap();
    // Every object of the file, so a mark that no page lists counts too.
    let mut names = lopdf::Document::load_mem(&output)?
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok()?.get(b"Contents").ok()?.as_str().ok())
        .map(|text| String::from_utf8_lossy(text).into_owned())
        .collect::<Vec<_>>();
    names.sort();
    fs::remove_dir_all(dir)?;
    Ok(names)
}

/// Both apps count with these cases before a cleanup, so the cleanup must make these pages.
#[test]
fn a_cleanup_makes_the_halves_the_apps_count() -> Result<(), Box<dyn std::error::Error>> {
    let hidden = || b"<< /Type /Annot /Subtype /Text /Rect [350 20 360 30] /F 2 >>".to_vec();
    let two_pages = annotated_spread([hidden(), hidden(), hidden(), hidden()]);
    let single = build_vector_pages_pdf(&[(144., 216., "0 g 30 30 60 90 re f".to_owned())]);
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../desktop/tests/fixtures/scan-output-halves.json"
    ))?;
    for case in cases.as_array().unwrap() {
        let source = match case["classification"].as_str() {
            Some("two-page-spread") => &two_pages,
            Some("single-uncut-page") => &single,
            // `an_automatic_offcut_loses_no_comment` counts an offcut's page. A sheet that is
            // not measured yet is an answer only the apps give.
            _ => continue,
        };
        let dir = std::env::temp_dir().join(format!("scan-halves-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir)?;
        let src = dir.join("sheet.pdf");
        fs::write(&src, source)?;
        let cut = case["cut"]
            .as_f64()
            .map(|x| serde_json::json!({"xNormalized": x, "rotationDegrees": 0}));
        let report = convert(
            &Files {
                dir: dir.clone(),
                src,
            },
            &ConvertOptions {
                settings: serde_json::json!({
                    "layoutMode": case["layoutMode"],
                    "outputMode": "grayscale",
                    "crop": false,
                    "matchPageSize": false,
                    "pageOverrides": {"1": {
                        "layoutOverride": case["layoutOverride"], "manualSplit": cut
                    }}
                }),
                ..Default::default()
            },
        )?;
        let halves: Vec<_> = report
            .output_mappings
            .iter()
            .map(|page| page["half"].clone())
            .collect();
        assert_eq!(
            serde_json::json!(halves),
            case["halves"],
            "{}",
            case["name"]
        );
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[test]
fn a_refused_half_leaves_no_comment_or_mark_in_the_file() -> Result<(), Box<dyn std::error::Error>>
{
    for lossless in [false, true] {
        for (layout, kept) in [("keep-left", "left"), ("keep-right", "right")] {
            assert_eq!(
                comments_after(layout, lossless)?,
                [format!("{kept} mark"), format!("{kept} note")],
                "{layout}, lossless {lossless}"
            );
        }
    }
    Ok(())
}

#[test]
fn an_automatic_offcut_loses_no_comment() -> Result<(), Box<dyn std::error::Error>> {
    for lossless in [false, true] {
        assert_eq!(
            comments_after("page-with-offcut", lossless)?,
            ["left mark", "left note", "right mark", "right note"],
            "lossless {lossless}"
        );
    }
    Ok(())
}

#[test]
fn padded_spreads_keep_a_note_thread_once_on_its_leaf() -> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("scan-padded-notes-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let host = Files {
        src: dir.join("sheet.pdf"),
        dir,
    };
    // The offsets start at each leaf's origin, but use the full sheet's scale.
    let content = |start: i32, end: i32| {
        json!({
            "rotationDegrees": 0, "xNormalized": f64::from(start) / 720.,
            "widthNormalized": f64::from(end - start) / 720.,
            "yNormalized": 0.125, "heightNormalized": 0.75,
        })
    };
    // Physical content edges in points, then the marker centre. First the
    // inside margin crosses the divider. Next only an outside margin spills,
    // with the marker in neither crop. Removing that spill must change nothing.
    for ([a, b, c, d], centre) in [
        ([60, 350, 400, 660], 375),
        ([60, 265, 460, 700], 342),
        ([60, 265, 460, 670], 342),
        ([60, 350, 370, 660], 360),
    ] {
        for mirror in [false, true] {
            let [left, right, start, end] = if mirror {
                [720 - d, 720 - c, 720 - b, 720 - a]
            } else {
                [a, b, c, d]
            };
            let x = if mirror { 720 - centre } else { centre };
            let owner = if x < 360 { "left" } else { "right" };
            let pdf = annotated_spread([
                format!("<< /Type /Annot /Subtype /Text /P 3 0 R /Rect [{} 230 {} 248] /Contents (root) /Popup 8 0 R >>",x-9,x+9).into_bytes(),
                b"<< /Type /Annot /Subtype /Text /P 3 0 R /Rect [90 230 108 248] /Contents (reply) /IRT 6 0 R >>".to_vec(),
                b"<< /Type /Annot /Subtype /Popup /P 3 0 R /Rect [500 250 600 350] /Parent 6 0 R >>".to_vec(),
                b"<< /Type /Annot /Subtype /Highlight /P 3 0 R /Rect [250 200 470 214] /QuadPoints [250 214 470 214 250 200 470 200] /Contents (crossing) >>".to_vec(),
            ]);
            let margin = if centre == 375 { 12.7 } else { 13.0 };
            let runs = [
                ("force-two-page", "ltr"),
                ("force-two-page", "rtl"),
                ("keep-left", "ltr"),
                ("keep-right", "rtl"),
            ];
            for (layout, order) in runs.into_iter().take(if centre == 375 { 4 } else { 2 }) {
                // A shared scratch directory would resume the first layout's analysis.
                fs::create_dir(&host.dir)?;
                fs::write(&host.src, &pdf)?;
                let report = convert(
                    &host,
                    &ConvertOptions {
                        settings: json!({
                            "layoutMode":layout, "outputMode":"color",
                            "crop":true, "matchPageSize":false, "preserveOriginalQuality":true,
                            "readingOrder":order,
                            "marginsMm":{"leftMm":margin,"topMm":margin,"rightMm":margin,"bottomMm":margin},
                            "pageOverrides":{"1":{
                                "manualSplit":{"xNormalized":0.5,"rotationDegrees":0},
                                "manualContentBoxes":{"left":content(left,right),"right":content(start-360,end-360)}
                            }}
                        }),
                        ..Default::default()
                    },
                )?;
                let pdf = lopdf::Document::load_mem(&fs::read(host.dir.join("output"))?)?;
                let pages = pdf.get_pages();
                let pair = layout == "force-two-page";
                assert_eq!(pages.len(), if pair { 2 } else { 1 });
                for (i, page) in pages.into_values().enumerate() {
                    let half = if !pair {
                        layout.strip_prefix("keep-").unwrap()
                    } else if (i == 0) == (order == "ltr") {
                        "left"
                    } else {
                        "right"
                    };
                    assert_eq!(report.output_mappings[i]["half"], half);
                    let annots = pdf.get_dictionary(page)?.get(b"Annots")?.as_array()?;
                    let mut root = None;
                    let mut reply = None;
                    let mut popup = None;
                    let mut marks = 0;
                    for item in annots {
                        let id = item.as_reference()?;
                        let annot = pdf.get_dictionary(id)?;
                        assert_eq!(annot.get(b"P")?.as_reference()?, page);
                        match annot.get(b"Subtype")?.as_name()? {
                            b"Text" if annot.has(b"IRT") => reply = Some(annot),
                            b"Text" => root = Some((id, annot)),
                            b"Popup" => popup = Some((id, annot)),
                            b"Highlight" => marks += 1,
                            _ => panic!("unexpected annotation"),
                        }
                    }
                    assert_eq!(marks, 1, "{layout} {order} {half}, x={x}");
                    assert_eq!(
                        annots.len(),
                        if half == owner { 4 } else { 1 },
                        "{order} {half}, x={x}, boxes {left}..{right} and {start}..{end}"
                    );
                    if half == owner {
                        let (id, note) = root.unwrap();
                        let (popup_id, window) = popup.unwrap();
                        assert_eq!(reply.unwrap().get(b"IRT")?.as_reference()?, id);
                        assert_eq!(note.get(b"Popup")?.as_reference()?, popup_id);
                        assert_eq!(window.get(b"Parent")?.as_reference()?, id);
                    }
                }
                fs::remove_dir_all(&host.dir)?;
            }
        }
    }
    Ok(())
}

#[test]
fn an_uncropped_original_scan_recovers_the_page_size_while_direct_split_uses_its_request(
) -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_page_ops::{FileOperation, FileRequest, FileRequestIo, FileRequestRunner};
    use serde_json::json;
    use std::cell::RefCell;

    // Reopen with the geometry reader. Loading the output with lopdf alone
    // would discard precisely the difference this test needs to observe.
    #[derive(Clone)]
    struct Pdf<'a>(&'a [u8], &'a RefCell<Vec<u8>>);
    impl FileRequestIo for Pdf<'_> {
        fn source_len(&self, _: u32) -> io::Result<u64> {
            Ok(self.0.len() as u64)
        }
        fn source_read(&self, _: u32, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            (&self.0[offset as usize..]).read_exact(buf)
        }
        fn sink_write(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
            let mut sink = self.1.borrow_mut();
            let mut cursor = io::Cursor::new(&mut *sink);
            cursor.set_position(offset);
            cursor.write_all(buf)
        }
        fn sink_read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
            (&self.1.borrow()[offset as usize..]).read_exact(buf)
        }
    }
    let geometry = |bytes: &[u8]| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let report =
            FileRequestRunner::new(Pdf(bytes, &RefCell::default())).execute(FileRequest {
                operation: FileOperation::GetPageGeometry,
                source_count: 1,
                after_page: 0,
                pages: &[1],
                payload: &[],
            })?;
        Ok(serde_json::from_slice(&report.data)?)
    };
    let dir = std::env::temp_dir().join(format!("scan-exact-view-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir)?;
    let host = Files {
        src: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../pdf-page-ops/tests/fixtures/scan-raster-written-real/input.pdf"),
        dir,
    };
    convert(
        &host,
        &ConvertOptions {
            settings: json!({
                "layoutMode":"force-single","outputMode":"color","crop":false,
                "matchPageSize":false,"preserveOriginalQuality":true,
                "marginsMm":{"leftMm":0,"topMm":0,"rightMm":0,"bottomMm":0},"pageOverrides":{}
            }),
            ..Default::default()
        },
    )?;
    let input = fs::read(&host.src)?;
    let saved = geometry(&fs::read(host.dir.join("output"))?)?;
    let original = geometry(&input)?;
    assert_eq!(original["mediaBox"]["height"], 418.08);
    // GetPageGeometry reports no separate crop when it matches the media box.
    assert_eq!(original["cropBox"], serde_json::Value::Null);
    assert_eq!(saved, original);

    let height = f64::from(418.08_f32);
    let request = json!({"pages":[{
        "sourcePageIndex":0,"rotationQuarterTurns":0,"wholePage":true,
        "outputs":[{"cropRect":{"x":0,"y":0,"width":576,"height":height}}]
    }]});
    let direct = RefCell::default();
    FileRequestRunner::new(Pdf(&input, &direct)).execute(FileRequest {
        operation: FileOperation::SplitPagesFile,
        source_count: 1,
        after_page: 0,
        pages: &[],
        payload: &serde_json::to_vec(&request)?,
    })?;
    let split = geometry(&direct.into_inner())?;
    let mut expected = original;
    expected["mediaBox"]["height"] = json!(height);
    assert_eq!(split, expected);
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn automatic_order_survives_resume_and_yields_to_an_explicit_choice(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("scan-order-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let host = Files {
        src: dir.join("input.pdf"),
        dir,
    };
    let spread = |left: u32, right: u32| {
        (300.,200.,format!("30 40 80 120 re f 180 40 80 120 re f BT /F1 10 Tf 60 12 Td ({left}) Tj ET BT /F1 10 Tf 210 12 Td ({right}) Tj ET"))
    };
    fs::write(
        &host.src,
        build_vector_pages_pdf(&[spread(2, 1), spread(4, 3)]),
    )?;
    let mut settings = serde_json::json!({"layoutMode":"force-two-page","outputMode":"auto","readingOrder":"auto","pageOverrides":{}});
    let detect_options = DetectOptions {
        settings: settings.clone(),
    };
    detect(&host, &detect_options)?;
    let first = host.scratch("output")?;
    detect(&host, &detect_options)?;
    assert_eq!(host.scratch("output")?, first);
    for (choice, expected) in [("auto", "right"), ("ltr", "left"), ("rtl", "right")] {
        // Each conversion job has its own resumable output checkpoints.
        let host = Files {
            dir: host.dir.join(choice),
            src: host.src.clone(),
        };
        fs::create_dir(&host.dir)?;
        fs::write(host.dir.join("records"), first.as_deref().unwrap())?;
        settings["readingOrder"] = serde_json::json!(choice);
        let report = convert(
            &host,
            &ConvertOptions {
                settings: settings.clone(),
                detection: Some(true),
                ..Default::default()
            },
        )?;
        assert_eq!(report.output_mappings.len(), 4);
        assert_eq!(report.output_mappings[0]["half"], expected, "{choice}");
        assert_eq!(report.output_mappings[2]["half"], expected, "{choice}");
    }
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn automatic_paper_keeps_the_print_origin_in_preview_and_in_both_pdfs(
) -> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("scan-original-paper-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let src = dir.join("source.pdf");
    let body: String = (60..780).step_by(20).map(|y| format!("BT /F1 12 Tf 55 {y} Td (summer book morning lines paper summer book morning lines paper) Tj ET\n")).collect();
    let mut pages = vec![(595., 842., body.clone()); 7];
    pages.push((595., 842., "BT /F1 12 Tf 335 25 Td (35) Tj ET".to_owned()));
    pages.extend(vec![(595., 842., format!("0 0 9 842 re f\n{body}")); 2]);
    fs::write(&src, build_vector_pages_pdf(&pages))?;
    for lossless in [false, true] {
        let host = Files {
            dir: dir.join(lossless.to_string()),
            src: src.clone(),
        };
        fs::create_dir_all(&host.dir)?;
        let settings = json!({"layoutMode":"auto","outputMode":"auto",
            "crop":true,"matchPageSize":true,"pageAlignment":"ink","preserveOriginalQuality":lossless,
            "marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
        let report = detect_records(&host, &settings)?;
        let size = report.matched_size_review.unwrap();
        let options = ConvertOptions {
            settings,
            detection: Some(true),
            ..Default::default()
        };
        let preview=convert(&host,&ConvertOptions{preview:Some(8),review:Some(json!({
            "layoutDetectionComplete":true,"matchedPageSize":{"widthPoints":size["targetWidthPoints"],
            "heightPoints":size["targetHeightPoints"],"originalPapers":size["originalPapers"]}})),
            ..options.clone()})?.preview.unwrap();
        let m = &preview["outputs"][0]["metadata"];
        assert_eq!(m["placementOffsetXPx"], 0);
        assert_eq!(m["placementOffsetYPx"], 0);
        assert_eq!(m["cropRect"]["xPx"].as_f64(), Some(0.));
        assert_eq!(m["cropRect"]["yPx"].as_f64(), Some(0.));
        host.remove("output")?;
        convert(&host, &options)?;
        let bytes = fs::read(host.dir.join("output"))?;
        let mut pdf = evb_pdf_page_ops::ScanSource::open(&bytes)?;
        let info: serde_json::Value = serde_json::from_slice(&pdf.inspect(1, 10)?)?;
        assert_eq!(info["pages"].as_array().unwrap().len(), 10);
        for page in info["pages"].as_array().unwrap() {
            assert!((page["widthPoints"].as_f64().unwrap() - 595.).abs() < 0.001);
            assert!((page["heightPoints"].as_f64().unwrap() - 842.).abs() < 0.001);
        }
        assert!(render_pdf_page_dark_pixels(&bytes, 8, 150)?.dark > 0);
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn automatic_paper_bounds_a4_preview_grids() -> Result<(), Box<dyn std::error::Error>> {
    use evb_pdf_image_combine::*;
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("scan-paper-preview-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let src = dir.join("input.pdf");
    let pgm = make_lined_pgm(4960, 7016);
    let spec = PageSpec::Image {
        page_size: Some(PdfPageSize {
            width_points: 595.2,
            height_points: 841.92,
        }),
        placement: None,
        rotation_degrees: 0,
        image: ImageSpec {
            source: InputSource::Bytes {
                file_name: "sheet.pgm",
                data: &pgm,
            },
            compression: ImageCompression::Auto,
            processing: ImageProcessing::None,
            size_guardrail: None,
        },
        frames: FramePolicy::ExactlyOne,
    };
    fs::write(
        &src,
        write_pdf(Vec::new(), vec![spec], &PdfBuildOptions::default(), |_| {})?,
    )?;
    let host = Files { dir, src };
    let settings = json!({"layoutMode":"auto","outputMode":"bw",
        "crop":true,"matchPageSize":true,"pageAlignment":"ink",
        "marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
    detect_records(&host, &settings)?;
    let mut grids = Vec::new();
    for detail in [serde_json::Value::Null, json!({"outputMode":"mixed"})] {
        let review = json!({"layoutDetectionComplete":true,"detail":detail,
            "matchedPageSize":{"widthPoints":595.2,"heightPoints":841.92,"originalPapers":[[[642,677],[595.2,841.92]],null]}});
        let preview = convert(
            &host,
            &ConvertOptions {
                settings: settings.clone(),
                preview: Some(1),
                preview_stage: Some(PreviewStage::Cleaned),
                detection: Some(true),
                review: Some(review),
                ..Default::default()
            },
        )?
        .preview
        .unwrap();
        let png = host.scratch("output")?.unwrap();
        let dim = |i| u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as u64;
        let m = &preview["outputs"][0]["metadata"];
        let (w, h) = (
            m["canvasWidthPx"].as_u64().unwrap(),
            m["canvasHeightPx"].as_u64().unwrap(),
        );
        eprintln!("A4 canvas {w}x{h}, PNG {}x{}", dim(16), dim(20));
        assert!(w * h <= 4_000_000 && dim(16) * dim(20) <= 4_000_000);
        grids.push(w);
    }
    assert!(grids[0] <= 1241 && grids[1] > grids[0], "{grids:?}");
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn automatic_paper_keeps_detached_ink_local_to_its_leaf() -> Result<(), Box<dyn std::error::Error>>
{
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("scan-detached-{}", std::process::id()));
    fs::create_dir_all(&dir)?;
    let src = dir.join("source.pdf");
    let mut pages = vec![(600., 720., "20 300 480 6 re f".to_owned()); 4];
    // The only ink on the final sheet is outside the size vote.
    pages.push((600., 720., "576 300 10 10 re f".to_owned()));
    fs::write(&src, build_vector_pages_pdf(&pages))?;
    let area = |width: f64| {
        json!({"rotationDegrees":0,"xNormalized":10./600.,
        "yNormalized":0.1,"widthNormalized":width/600.,"heightNormalized":0.8})
    };
    let mut evidence = json!({"layoutDetectionComplete":true});
    for n in 1..=5 {
        evidence["layoutByPage"][n.to_string()] = json!("single-uncut-page");
        evidence["pagePlanEvidenceByPage"][n.to_string()] = json!({
            "pageNumber":n,"rotationDegrees":0,"layoutClassification":"single-uncut-page",
            "outputs":{"full":{"paperTurn":if n<5 {Some(0.)} else {None},"printLandmarks":{"bodyRows":if n<5 {20} else {0}},
                "contentBox":area(if n==5 {580.} else {500.}),"sizeVotingContentBox":area(500.)}}});
    }
    for (margin, manual) in [(5, false), (10, true), (10, false)] {
        let host = Files {
            dir: dir.join(format!("{margin}-{manual}")),
            src: src.clone(),
        };
        fs::create_dir_all(&host.dir)?;
        let mut settings = json!({"layoutMode":"auto","outputMode":"grayscale","crop":true,
            "matchPageSize":true,"pageAlignment":"ink","pageOverrides":{},
            "marginsMm":{"leftMm":margin,"topMm":margin,"rightMm":margin,"bottomMm":margin}});
        if manual {
            settings["pageOverrides"]["5"]["manualContentBoxes"]["full"] = area(580.);
        }
        let expected = if manual {
            580. + 20. * 72. / 25.4
        } else {
            600.
        };
        let mut review = evidence.clone();
        let preview = |review| {
            convert(
                &host,
                &ConvertOptions {
                    settings: settings.clone(),
                    preview: Some(5),
                    preview_stage: Some(PreviewStage::Cleaned),
                    review: Some(review),
                    ..Default::default()
                },
            )
        };
        let measured = preview(review.clone())?;
        let size = measured.matched_size_review.unwrap();
        assert_eq!(size["targetWidthPoints"].as_f64(), Some(expected));
        let image = host.scratch("output")?.unwrap();
        host.remove("output")?;
        review["matchedPageSize"] = json!({"widthPoints":expected,"heightPoints":720,"originalPapers":size["originalPapers"]});
        let supplied = preview(review.clone())?;
        assert!(supplied.matched_size_review.is_none());
        assert_eq!(supplied.preview, measured.preview);
        assert_eq!(host.scratch("output")?.unwrap(), image);
        assert!(count_dark_pixels_in_png(&image)?.2 > 0);
        host.remove("output")?;
        convert(
            &host,
            &ConvertOptions {
                settings,
                review: Some(review),
                pages: Some(vec![1, 5]),
                ..Default::default()
            },
        )?;
        let bytes = fs::read(host.dir.join("output"))?;
        let mut pdf = evb_pdf_page_ops::ScanSource::open(&bytes)?;
        let info: serde_json::Value = serde_json::from_slice(&pdf.inspect(1, 2)?)?;
        for page in info["pages"].as_array().unwrap() {
            assert!((page["widthPoints"].as_f64().unwrap() - expected).abs() < 0.001);
        }
        assert!(render_pdf_page_dark_pixels(&bytes, 2, 144)?.dark > 300);
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn paper_turn_preserves_rail_folio() -> Result<(), Box<dyn std::error::Error>> {
    check_paper_turn("rail", true)
}

#[test]
fn paper_turn_protects_detached_corner_mark() -> Result<(), Box<dyn std::error::Error>> {
    check_paper_turn("corner", true)
}

#[test]
fn paper_turn_equalizes_a_damaged_sixth_sheet() -> Result<(), Box<dyn std::error::Error>> {
    check_paper_turn("book", false)?;
    check_paper_turn("book", true)
}

#[test]
fn paper_turn_tinted_half() -> Result<(), Box<dyn std::error::Error>> {
    check_paper_turn("half", true)
}

#[test]
fn paper_turn_tinted_one() -> Result<(), Box<dyn std::error::Error>> {
    check_paper_turn("one", true)
}

#[test]
fn paper_turn_pale_corner() -> Result<(), Box<dyn std::error::Error>> {
    check_paper_turn("pale", true)
}

#[test]
fn paper_turn_punctuation_beside_a_rail() -> Result<(), Box<dyn std::error::Error>> {
    for dpi in [200, 300] {
        check_turn_at_dpi("punct", true, dpi)?;
        check_turn_at_dpi("plain", true, dpi)?;
    }
    Ok(())
}

#[test]
fn paper_turn_clean_high_resolution() -> Result<(), Box<dyn std::error::Error>> {
    for dpi in [300, 600] {
        check_turn_at_dpi("clean", true, dpi)?;
    }
    Ok(())
}

#[test]
fn paper_turn_grayscale_holds_thin_stroke_geometry_at_600_dpi(
) -> Result<(), Box<dyn std::error::Error>> {
    check_turn_at_dpi("thin_gray", true, 600)
}

#[test]
fn paper_turn_color_retains_thin_stroke_pixels_at_600_dpi() -> Result<(), Box<dyn std::error::Error>>
{
    check_turn_at_dpi("thin", true, 600)
}

#[test]
fn paper_turn_dark_rule_600() -> Result<(), Box<dyn std::error::Error>> {
    check_turn_at_dpi("dark_rule", true, 600)
}

#[test]
fn paper_turn_pale_rule_600() -> Result<(), Box<dyn std::error::Error>> {
    check_turn_at_dpi("pale_rule", true, 600)
}

#[test]
fn paper_turn_colour_zone() -> Result<(), Box<dyn std::error::Error>> {
    check_paper_turn("zone", true)
}

fn check_paper_turn(case: &str, equalize: bool) -> Result<(), Box<dyn std::error::Error>> {
    check_turn_at_dpi(case, equalize, 0)
}

fn check_turn_at_dpi(
    case: &str,
    equalize: bool,
    dpi: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    use serde_json::{json, Value};
    let dir = std::env::temp_dir().join(format!(
        "paper-turn-{dpi}-{case}-{equalize}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    let host = Files {
        src: dir.join("source.pdf"),
        dir,
    };
    let angle: f64 = match case {
        "corner" | "pale" | "punct" | "plain" | "thin" | "thin_gray" | "dark_rule"
        | "pale_rule" | "zone" => 2.,
        "one" => 1.,
        _ => 0.5,
    };
    let slope = angle.to_radians().tan();
    let text = "The morning sun was shining over the river and the trees beside the road.";
    let body: String = (68..516)
        .step_by(17)
        .map(|y| format!("BT /F1 10 Tf 48 {y} Td ({text}) Tj ET\n"))
        .collect();
    let count = match case {
        "book" => 6,
        "half" | "one" => 3,
        _ => 1,
    };
    let pages: Vec<_> = (0..count)
        .map(|i| {
            let paper = match case {
                "zone"=>240./255.,
                "half"|"one"=>[225.,240.,250.][i as usize]/255.,
                _=>1.,
            };
            let extra = match case {
                "zone" => "1 0.91 0.94 rg 416 569 16 7 re f",
                "dark_rule" | "pale_rule" => "0.53 g 427 0 5 576 re f",
                "pale" => "0.82 g 425 571 5 1 re f",
                "plain" => "BT /F1 9 Tf 423 569 Td (:) Tj ET",
                "punct" => "0.53 g 427 0 5 576 re f 0 g BT /F1 9 Tf 423 569 Td (:) Tj ET",
                "rail" => "0.53 g 0 0 5 576 re f 0 g BT /F1 10 Tf 400 14 Td (27) Tj ET",
                "corner" => "426 571 3 3 re f",
                _ if i == 5 => "0 200 12 8 re f",
                _ => "",
            };
            (
                432.,
                576.,
                format!(
                    "{paper} g 0 0 432 576 re f 0 g q 1 -{slope} {slope} 1 {} {} cm\n{body}Q\n{extra}",
                    -288. * slope,
                    216. * slope
                ),
            )
        })
        .collect();
    let mut input = build_vector_pages_pdf(&pages);
    if dpi > 0 {
        let mut slice = evb_pdf_tile::SinglePageSlice::open(input)?;
        let scale = f64::from(dpi) / 72.;
        let mut rgb = Vec::new();
        for i in 0..4 {
            let rgba = slice
                .render_tile(
                    6 * dpi,
                    2 * dpi,
                    evb_pdf_tile::TileBackground::OpaqueWhite,
                    [scale, 0., 0., -scale, 0., f64::from((8 - i * 2) * dpi)],
                )
                .and_then(evb_pdf_tile::Rendered::complete)?;
            rgb.extend(rgba.chunks_exact(4).flat_map(|p| p[..3].iter().copied()));
        }
        if dpi == 600 && case != "clean" {
            let (x, rows, tone) = match case {
                "thin" | "thin_gray" => (3510, 12..72, 218),
                "dark_rule" => (3582, 0..4800, 20),
                "pale_rule" => (3582, 0..4800, 196),
                _ => unreachable!(),
            };
            for y in rows {
                let pos = (y * 3600 + x) * 3;
                rgb[pos..pos + 3].fill(tone);
            }
        }
        input = build_image_and_text_pdf(&rgb, 6 * dpi, 8 * dpi, 432., 576., None, None);
    }
    fs::write(&host.src, input)?;
    let mut settings = json!({"layoutMode":"auto","outputMode":"grayscale","crop":true,"matchPageSize":equalize,"pageAlignment":"ink","preserveOriginalQuality":false,"marginsMm":{"leftMm":5,"topMm":5,"rightMm":5,"bottomMm":5},"pageOverrides":{}});
    if case == "thin" {
        settings["outputMode"] = json!("color");
    }
    if case == "zone" {
        settings["outputMode"] = json!("color");
        settings["pageOverrides"]["1"] = json!({"layoutOverride":"auto","manualZones":{"picture":[{"polygon":{"rotationDegrees":0,"points":[{"xNormalized":0.96,"yNormalized":0.0},{"xNormalized":1.0,"yNormalized":0.0},{"xNormalized":1.0,"yNormalized":0.014},{"xNormalized":0.96,"yNormalized":0.014}]},"layer":"painter2"}],"fill":[]}});
    }
    let report = detect_records(&host, &settings)?;
    let options = ConvertOptions {
        settings,
        detection: Some(true),
        diagnostics: Some(true),
        ..Default::default()
    };
    let mut review = json!({"layoutDetectionComplete":true});
    if let Some(size) = report.matched_size_review {
        review["matchedPageSize"] = json!({"widthPoints":size["targetWidthPoints"],"heightPoints":size["targetHeightPoints"],"originalPapers":size["originalPapers"]});
    }
    let mut previews = Vec::new();
    for n in 1..=count {
        let out = convert(
            &host,
            &ConvertOptions {
                preview: Some(n),
                preview_stage: Some(PreviewStage::Cleaned),
                review: Some(review.clone()),
                ..options.clone()
            },
        )?
        .preview
        .unwrap();
        let meta = &out["outputs"][0]["metadata"];
        let record: Value =
            serde_json::from_slice(&fs::read(host.dir.join(format!("record-{}", n - 1)))?)?;
        let full = &record["pagePlanEvidence"]["outputs"]["full"];
        let png = host.scratch("output")?.unwrap();
        let im = evb_scan_cleanup::io::raster::decode_image_bytes(&png, 45_000_000, 40_000)?.rgb;
        let turn = meta["detectedSkewDegrees"].as_f64().unwrap();
        let held = angle == 2. || case == "rail";
        if held {
            assert_eq!(full["paperTurn"], "held", "{case} {turn}");
        }
        match case {
            "half" => assert_eq!(turn, 0.4921875),
            "one" => assert_eq!(turn, 0.99609375),
            _ => (),
        }
        let px = |key: &str| meta[key].as_u64().unwrap() as usize;
        let canvas = (px("canvasWidthPx"), px("canvasHeightPx"));
        let offset = (px("placementOffsetXPx"), px("placementOffsetYPx"));
        previews.push((
            im,
            turn,
            if full["paperTurn"] == "held" {
                Some(0.)
            } else {
                full["paperTurn"].as_f64()
            },
            canvas,
            offset,
        ));
        host.remove("output")?;
    }
    let export = convert(&host, &options)?;
    for (i, row) in export.per_page_stream_sizes.iter().enumerate() {
        let m = &row["renderGeometry"]["forwardTransform"]["matrix"];
        let degrees = m[1][0]
            .as_f64()
            .unwrap()
            .atan2(m[0][0].as_f64().unwrap())
            .to_degrees();
        if dpi > 0 {
            assert_eq!(row["sourceDpi"].as_f64(), Some(f64::from(dpi)));
        }
        assert!((degrees + previews[i].1).abs() < 0.001);
    }
    let bytes = fs::read(host.dir.join("output"))?;
    let mut pdf = evb_pdf_page_ops::ScanSource::open(&bytes)?;
    let info: Value = serde_json::from_slice(&pdf.inspect(1, count)?)?;
    for (i, (im, turn, planned, canvas, offset)) in previews.iter().enumerate() {
        let page = &info["pages"][i];
        let w = page["widthPoints"].as_f64().unwrap();
        let h = page["heightPoints"].as_f64().unwrap();
        let (pw, ph) = *canvas;
        let (dx, dy) = *offset;
        assert_eq!(*canvas, if equalize { (900, 1200) } else { (755, 1010) });
        let (width, height) = if equalize {
            (432., 576.)
        } else {
            (362.4, 484.32)
        };
        assert!(
            (w - width).abs() < 0.01 && (h - height).abs() < 0.01,
            "{i} {w}x{h}"
        );
        if i == 5 {
            assert!(planned.is_none());
        }
        let mut slice = evb_pdf_tile::SinglePageSlice::open(
            pdf.slice(i as u32 + 1, evb_pdf_tile::MAX_PDF_BYTES)?.bytes,
        )?;
        if case == "thin" {
            let scale = 600. / 72.;
            let tile = slice
                .render_tile(
                    120,
                    96,
                    evb_pdf_tile::TileBackground::OpaqueWhite,
                    [scale, 0., 0., -scale, -3480., 4800.],
                )
                .and_then(evb_pdf_tile::Rendered::complete)?;
            let retained = (12..72)
                .filter(|y| (28..33).any(|x| tile[(y * 120 + x) * 4] < 247))
                .count();
            assert!(retained >= 45, "only {retained} stroke rows retained");
        }
        let pixels = slice
            .render_tile(
                pw as u32,
                ph as u32,
                evb_pdf_tile::TileBackground::OpaqueWhite,
                [pw as f64 / w, 0., 0., -(ph as f64) / h, 0., ph as f64],
            )
            .and_then(evb_pdf_tile::Rendered::complete)?;
        // Preview stores the unpadded image and its position on the paper.
        let mut bounds = [(pw, ph, 0, 0); 2];
        for (index, b) in bounds.iter_mut().enumerate() {
            for v in 0..ph {
                for u in 0..pw {
                    let threshold = if case == "pale" { 235 } else { 160 };
                    let dark = if index == 1 {
                        pixels[(v * pw + u) * 4] < threshold
                    } else {
                        (dx..dx + im.width()).contains(&u)
                            && (dy..dy + im.height()).contains(&v)
                            && im.get(u - dx, v - dy)[0] < threshold
                    };
                    if dark {
                        b.0 = b.0.min(u);
                        b.1 = b.1.min(v);
                        b.2 = b.2.max(u);
                        b.3 = b.3.max(v);
                    }
                }
            }
            match case {
                "thin" | "thin_gray" | "dark_rule" | "pale_rule" | "zone" => assert_eq!(*turn, 0.),
                "rail" => assert!(b.2 > 830 && b.3 > 1150, "folio {b:?}"),
                // Rail cleanup can independently erase this colon at zero tilt.
                // Check its geometry here and both dots on the rail-free control.
                "punct" => assert_eq!(*turn, 0.),
                "plain" => assert!(
                    [3..8, 11..16]
                        .into_iter()
                        .all(
                            |rows| rows.into_iter().any(|y| (880..889).any(|x| if index == 1 {
                                pixels[(y * pw + x) * 4] < 120
                            } else {
                                im.get(x, y)[0] < 120
                            }))
                        ),
                    "punctuation {index} {b:?}"
                ),
                "corner" | "pale" => assert!(b.2 > 885 && b.1 < 12, "mark {b:?}"),
                _ if equalize && i < 5 => assert!(
                    b.0.abs_diff(100) < 5 && b.3.abs_diff(1058) < 5,
                    "body {b:?}"
                ),
                _ => assert!(b.2 > b.0 + 650 && b.3 > b.1 + 900, "body {b:?}"),
            }
        }
        let [(a, b, c, d), (e, f, g, h)] = bounds;
        assert!(
            a.abs_diff(e) <= 3 && b.abs_diff(f) <= 3 && c.abs_diff(g) <= 3 && d.abs_diff(h) <= 3,
            "{case} {i} {bounds:?}"
        );
        if equalize && i < 5 {
            assert_eq!(*planned, Some(*turn));
            if angle == 2. || case == "rail" {
                assert_eq!(*turn, 0.)
            } else {
                assert!((turn.abs() - angle).abs() < 0.12);
            }
        }
    }
    fs::remove_dir_all(host.dir)?;
    Ok(())
}

#[test]
fn cleanup_keeps_filled_fields_on_otherwise_blank_pages() -> Checked<()> {
    let mut pdf = annotated_scan_pdf(&[
        "",
        "<< /Subtype /Widget /FT /Tx /T (filled) /V (answer) /Rect [35 35 200 60] >>",
        "<< /Subtype /Widget /FT /Tx /T (empty) /V () /Rect [35 35 200 60] >>",
        "<< /Subtype /Widget /FT /Tx /T (hidden) /V (answer) /F 2 /Rect [35 35 200 60] >>",
        "<< /Subtype /Widget /FT /Tx /T (unplaced) /V (answer) /F 2 /Rect [0 0 0 0] >>",
        "<< /Subtype /Widget /FT /Tx /T (zero) /V (answer) /Rect [0 0 0 0] >>",
    ]);
    let contents = b"/Contents 4 0 R";
    let offsets: Vec<_> = pdf
        .windows(contents.len())
        .enumerate()
        .filter_map(|(i, v)| (v == contents).then_some(i))
        .collect();
    assert_eq!(offsets.len(), 6);
    for &offset in &offsets[1..] {
        pdf[offset..offset + contents.len()].fill(b' ');
    }
    let (sizes, summary) = cleaned_pdf_sizes(
        "blank-fields",
        pdf,
        serde_json::json!({
            "skipBlankPages": true, "crop": false, "preserveOriginalQuality": false
        }),
    )?;
    assert_eq!(sizes.len(), 2);
    assert_eq!(summary.blank_pages_skipped, 4);
    assert_eq!(
        summary.annotations_outside_crop.unwrap()["pages"],
        serde_json::json!([4, 5, 6])
    );
    Ok(())
}

#[test]
fn cleanup_keeps_copy_warnings_for_signature_and_broken_attachment() -> Checked<()> {
    let pdf = scan_with_catalog(&[""], "", "/AcroForm << /Fields [<< /FT /Sig /T (signed) /V << /Type /Sig /Contents (sample) /ByteRange [0 1 4 5] >> >>] >> /Names << /EmbeddedFiles << /Names [(missing.csv) << /Type /Filespec /F (missing.csv) /EF << /F 42 >> >>] >> >>");
    let (_, summary) = cleaned_pdf_sizes(
        "copy-losses",
        pdf,
        serde_json::json!({"preserveOriginalQuality":false}),
    )?;
    assert_eq!(summary.signed_source, Some(true));
    assert_eq!(
        summary.omitted_attachments,
        Some(vec!["missing.csv".to_owned()])
    );
    Ok(())
}

#[test]
fn cleanup_keeps_warning_for_unreadable_names_only() -> Checked<()> {
    for (label, names, damaged) in [("no-names", "", false), ("bad-names", "/Names 42", true)] {
        let (_, report) = cleaned_pdf_sizes(
            label,
            scan_with_catalog(&[""], "", names),
            serde_json::json!({"preserveOriginalQuality":false}),
        )?;
        assert_eq!(report.omitted_attachments.is_some(), damaged);
    }
    Ok(())
}

#[test]
fn odd_page_sizes_keep_the_scan_grid_and_written_extent() -> Checked<()> {
    let (w, h) = (1536usize, 2500usize);
    let mut rgb = vec![255u8; w * h * 3];
    for row in (300..2200).step_by(60) {
        for y in row..row + 12 {
            rgb[(y * w + 260) * 3..(y * w + w - 260) * 3].fill(20);
        }
    }
    for (name, width, height) in [("large", 1536., 2500.), ("tiny", 5.39815, 8.78606)] {
        let pdf = build_image_and_text_pdf(&rgb, w as u32, h as u32, width, height, None, None);
        for split in [false, true] {
            let dir = std::env::temp_dir().join(format!("odd-scan-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir)?;
            let host = Files {
                src: dir.join("input.pdf"),
                dir,
            };
            fs::write(&host.src, &pdf)?;
            let mut settings = serde_json::json!({"layoutMode":"force-single","outputMode":"grayscale",
            "crop":split,"matchPageSize":false,"pageOverrides":{}});
            if split {
                let crop = serde_json::json!({"rotationDegrees":0,"xNormalized":0.125,"yNormalized":0.25,
                "widthNormalized":0.25,"heightNormalized":0.5});
                settings["layoutMode"] = "force-two-page".into();
                settings["marginsMm"] =
                    serde_json::json!({"leftMm":0,"topMm":0,"rightMm":0,"bottomMm":0});
                settings["pageOverrides"]["1"] = serde_json::json!({"manualSplit":{"xNormalized":0.5,"rotationDegrees":0},
                "manualContentBoxes":{"left":crop,"right":crop}});
            }
            detect_records(&host, &settings)?;
            let report = convert(
                &host,
                &ConvertOptions {
                    settings,
                    detection: Some(true),
                    ..Default::default()
                },
            )?;
            let out = host.scratch("output")?.unwrap();
            let pages = evb_pdf_page_ops::ScanSource::open(&out)?.outline()?;
            assert_eq!(pages.len(), if split { 2 } else { 1 });
            assert_eq!(report.summary.unwrap().output_pages as usize, pages.len());
            // The placed image and the output box use four decimal places.
            // Rasterizing the box can add one source pixel on either axis.
            let pixel = (width / w as f64).max(height / h as f64);
            let (width, height) = if split {
                (width / 4., height / 2.)
            } else {
                (width, height)
            };
            for page in pages {
                for (key, expected) in [("widthPoints", width), ("heightPoints", height)] {
                    assert!(
                        (page[key].as_f64().unwrap() - expected).abs() <= pixel + 0.0001,
                        "{name} split={split} {page}"
                    );
                }
            }
            fs::remove_dir_all(host.dir)?;
        }
    }
    Ok(())
}

#[test]
fn cleanup_keeps_blank_sheet_with_page_file() -> Checked<()> {
    use lopdf::{dictionary, Document, Object, Stream};

    let mut doc = Document::load_mem(&scan_with_catalog(&["", ""], "", ""))?;
    let payload = b"Only the second sheet owns this file.";
    let embedded = doc.add_object(Stream::new(
        dictionary! { "Type" => "EmbeddedFile" },
        payload.to_vec(),
    ));
    let file = doc.add_object(dictionary! {
        "Type" => "Filespec",
        "F" => Object::string_literal("sheet.bin"),
        "EF" => dictionary! { "F" => embedded },
    });
    let page_id = doc.get_pages()[&2];
    let page = doc.get_dictionary_mut(page_id)?;
    page.remove(b"Contents");
    page.set("AF", vec![Object::Reference(file)]);
    let mut pdf = Vec::new();
    doc.save_to(&mut pdf)?;
    let (output, summary) = cleaned_pdf(
        "blank-file",
        pdf,
        serde_json::json!({"skipBlankPages":true,"crop":false,"preserveOriginalQuality":false}),
    )?;
    let mut doc = Document::load_mem(&output)?;
    doc.decompress();
    let pages = doc.get_pages();
    assert_eq!(pages.len(), 2);
    assert_eq!(summary.blank_pages_skipped, 0);
    assert!(summary.omitted_attachments.is_none());
    assert!(!doc.get_dictionary(pages[&1])?.has(b"AF"));
    let page = doc.get_dictionary(pages[&2])?;
    let files = page.get_deref(b"AF", &doc)?.as_array()?;
    assert_eq!(files.len(), 1);
    let spec = doc.dereference(&files[0])?.1.as_dict()?;
    assert_eq!(spec.get_deref(b"F", &doc)?.as_str()?, b"sheet.bin");
    let embedded = spec.get_deref(b"EF", &doc)?.as_dict()?;
    let stream = embedded.get_deref(b"F", &doc)?.as_stream()?;
    assert_eq!(stream.content.as_slice(), payload);
    Ok(())
}

#[test]
fn closely_trimmed_printed_rules_survive_blank_filtering() -> Checked<()> {
    let dir = std::env::temp_dir().join(format!("scan-edge-rules-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let host = Files {
        src: dir.join("rules.pdf"),
        dir,
    };
    let mut page = vec![250u8; 600 * 600 * 3];
    for y in 1..=10 {
        for x in [160, 260, 360] {
            let start = (600 * y + x) * 3;
            page[start..start + 80 * 3].fill(0);
        }
    }
    // Scattered weak dust must not decide whether the rules survive.
    for y in (120..=420).step_by(100) {
        for x in (120..=420).step_by(100) {
            let start = (600 * y + x) * 3;
            page[start..start + 3].fill(190);
        }
    }
    fs::write(
        &host.src,
        build_image_and_text_pdf(&page, 600, 600, 288., 288., None, None),
    )?;
    for skip in [false, true] {
        let settings = serde_json::json!({"layoutMode":"force-single","outputMode":"grayscale",
            "normalizeIllumination":false,"crop":false,"matchPageSize":false,
            "skipBlankPages":skip,"pageOverrides":{"1":{"manualSkewDegrees":0}}});
        detect_records(&host, &settings)?;
        let record = host.input(1)?;
        let offset = u64::from_le_bytes(record[..8].try_into()?) as usize;
        let verdict: serde_json::Value = serde_json::from_slice(&record[offset..])?;
        assert_eq!(
            verdict["pagePlanEvidence"]["outputs"]["full"]["blankVerdict"], "kept",
            "skip={skip}"
        );
        let report = convert(
            &host,
            &ConvertOptions {
                settings,
                detection: Some(true),
                ..Default::default()
            },
        )?;
        let out = host.scratch("output")?.unwrap();
        let dark = render_pdf_page_dark_pixels(&out, 1, 150)?.dark;
        assert_eq!(report.summary.unwrap().output_pages, 1);
        assert_eq!(dark, 3 * 80 * 10, "skip={skip}");
    }
    fs::remove_dir_all(host.dir)?;
    Ok(())
}
