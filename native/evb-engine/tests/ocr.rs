use evb_engine::ocr::{
    run, OcrCheckpoint, OcrCheckpointWord, OcrDiagnostic, OcrDiagnosticCode, OcrDiagnosticSeverity,
    OcrOptions, OcrOutcome, OcrPageRange, OcrPageRequest, OcrPageSelection, OcrPreprocessingMode,
    OcrQualityProfile, OcrSupersessionPolicy,
};
use evb_native_support::job::Host;
use evb_ocr_policy::layer::{Layer, LayerBlock, LayerLine, LayerWord};
use evb_ocr_policy::Direction;
use evb_pdf_page_ops::ocr_job::OcrPdfSession;
use evb_pdf_reader::{
    pdf_source::viewer::{ReaderQuery, ViewerSourceSession},
    viewer_text::{TextBox, TextOptions},
};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt::Write as _,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

struct MemoryHost {
    inputs: Vec<Vec<u8>>,
    scratch: RefCell<HashMap<String, Vec<u8>>>,
    progress_log: RefCell<Vec<(u32, u32)>>,
    workers: Cell<usize>,
    workers_after_first_page: Option<usize>,
    cancelled: AtomicBool,
}

impl MemoryHost {
    fn new(inputs: Vec<Vec<u8>>, workers: usize) -> Self {
        Self {
            inputs,
            scratch: RefCell::new(HashMap::new()),
            progress_log: RefCell::new(Vec::new()),
            workers: Cell::new(workers),
            workers_after_first_page: None,
            cancelled: AtomicBool::new(false),
        }
    }

    fn output(&self) -> Option<Vec<u8>> {
        self.scratch.borrow().get("output").cloned()
    }

    fn scratch_bytes(&self, name: &str) -> Option<Vec<u8>> {
        self.scratch.borrow().get(name).cloned()
    }

    fn set_scratch(&self, name: &str, bytes: Vec<u8>) {
        self.scratch.borrow_mut().insert(name.to_owned(), bytes);
    }
}

struct MapWriter<'a> {
    host: &'a MemoryHost,
    name: String,
    buf: Vec<u8>,
}

impl Write for MapWriter<'_> {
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

impl Drop for MapWriter<'_> {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

impl Host for MemoryHost {
    fn input_len(&self, index: usize) -> io::Result<u64> {
        self.inputs
            .get(index)
            .map(|b| b.len() as u64)
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    fn read_at(&self, index: usize, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let data = self
            .inputs
            .get(index)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let start = usize::try_from(offset).map_err(|_| io::ErrorKind::InvalidInput)?;
        let end = start
            .checked_add(buffer.len())
            .filter(|&end| end <= data.len())
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buffer.copy_from_slice(&data[start..end]);
        Ok(())
    }

    fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        Ok(Box::new(MapWriter {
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
        let data = map
            .remove(from)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        map.insert(to.to_owned(), data);
        Ok(())
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        self.scratch.borrow_mut().remove(name);
        Ok(())
    }

    fn progress(&self, completed: u32, total: u32) -> io::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.progress_log.borrow_mut().push((completed, total));
        if completed > 0 {
            if let Some(limit) = self.workers_after_first_page {
                self.workers.set(limit);
            }
        }
        Ok(())
    }

    fn workers(&self) -> usize {
        self.workers.get()
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_fixture(rel: &str) -> Vec<u8> {
    fs::read(repo_root().join(rel)).unwrap_or_else(|e| panic!("read fixture {rel}: {e}"))
}

fn read_model(code: &str) -> Option<Vec<u8>> {
    let path = repo_root().join(format!("resources/tesseract/tessdata/{code}.traineddata"));
    fs::read(path).ok()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

fn sample_layer(text: &str) -> Layer {
    Layer {
        raster_width_px: 1000.0,
        raster_height_px: 1400.0,
        rendered_width_px: None,
        rendered_height_px: None,
        preprocess_inverse: None,
        blocks: vec![LayerBlock {
            role: Some("body".into()),
            heading_level: None,
            table_cell: None,
            lines: vec![LayerLine {
                bbox: [100.0, 120.0, 480.0, 160.0],
                direction: Direction::Ltr,
                baseline: None,
                text_angle: None,
                paragraph_break: None,
                words: vec![LayerWord {
                    text: text.to_owned(),
                    bbox: [100.0, 120.0, 480.0, 160.0],
                    direction: Direction::Ltr,
                    space_after: false,
                }],
            }],
        }],
    }
}

#[test]
fn ocr_protocol_roundtrip() {
    let json = serde_json::json!({
        "pages": { "kind": "all", "pageCount": 3, "languages": ["eng"] },
        "models": [],
        "selectOnly": true,
        "qualityProfile": "poor-scan",
        "preprocessingMode": "clean",
        "supersessionPolicy": "replace-evb"
    });
    let parsed: OcrOptions = serde_json::from_value(json).unwrap();
    assert_eq!(parsed.select_only, Some(true));
    assert_eq!(parsed.quality_profile, Some(OcrQualityProfile::PoorScan));
    assert_eq!(parsed.preprocessing_mode, Some(OcrPreprocessingMode::Clean));
    assert_eq!(
        parsed.supersession_policy,
        Some(OcrSupersessionPolicy::ReplaceEvb)
    );

    // Unknown fields must be rejected.
    let bad = serde_json::json!({
        "pages": { "kind": "all", "languages": ["eng"] },
        "models": [],
        "unknownField": true
    });
    assert!(serde_json::from_value::<OcrOptions>(bad).is_err());

    // Sample checkpoint fixture parses cleanly against OcrCheckpoint.
    let sample_checkpoint: OcrCheckpoint = serde_json::from_str(include_str!(
        "../../protocol-fixtures/ocr-checkpoint-sample.json"
    ))
    .unwrap();
    assert_eq!(sample_checkpoint.version, 1);
    assert_eq!(sample_checkpoint.page_number, 1);
    assert!(sample_checkpoint.layer.is_some());
    assert!(!sample_checkpoint.words.is_empty());
}

#[test]
fn ocr_validation_refusals() {
    let pdf = read_fixture("tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf");
    let host = MemoryHost::new(vec![pdf], 1);

    // replace-all without acknowledgement
    let err = run(
        &host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: None,
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: Some(OcrSupersessionPolicy::ReplaceAll),
            replace_all_acknowledged: None,
            select_only: Some(true),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("replaceAllAcknowledged"), "{err}");

    // renderDpi out of bounds
    let err = run(
        &host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: None,
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: Some(50),
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: Some(true),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("renderDpi"), "{err}");

    // page out of range
    let err = run(
        &host,
        &OcrOptions {
            pages: OcrPageSelection::Range {
                first_page: 1,
                last_page: 5,
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: Some(true),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("outside the document"), "{err}");

    // duplicate page in Pages
    let err = run(
        &host,
        &OcrOptions {
            pages: OcrPageSelection::Pages {
                pages: vec![
                    OcrPageRequest {
                        page_number: 1,
                        languages: vec!["eng".into()],
                    },
                    OcrPageRequest {
                        page_number: 1,
                        languages: vec!["eng".into()],
                    },
                ],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: Some(true),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("more than once"), "{err}");

    // missing model input resource
    let err = run(
        &host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: Some(1),
                languages: vec!["eng".into()],
            },
            models: vec!["eng".into()],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: None,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("Missing input resource"), "{err}");
}

#[test]
fn ocr_select_only_native_vs_scan() {
    // Native text PDF: all pages kept under missing-only, no models needed.
    let native_pdf = read_fixture("tests/fixtures/electron/generated-text.pdf");
    let native_host = MemoryHost::new(vec![native_pdf], 1);
    let report = run(
        &native_host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: None,
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
            replace_all_acknowledged: None,
            select_only: Some(true),
        },
    )
    .unwrap();
    assert_eq!(report.outcome, OcrOutcome::NoPagesToProcess);
    assert!(report.needed_models.is_empty());
    assert!(report.optional_models.is_empty());
    assert!(native_host.output().is_none());
    assert!(report
        .diagnostics
        .iter()
        .any(|d| d.code == OcrDiagnosticCode::ExistingTextSkipped));

    // Scanned PDF with Greek ("ell"): preflight includes sublanguage "grc".
    let scan_pdf = read_fixture("tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf");
    let scan_host = MemoryHost::new(vec![scan_pdf.clone()], 1);
    let greek = run(
        &scan_host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: Some(1),
                languages: vec!["ell".into()],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: Some(true),
        },
    )
    .unwrap();
    assert_eq!(greek.outcome, OcrOutcome::Selected);
    assert_eq!(greek.needed_models, vec!["ell", "grc"]);
    assert!(greek.optional_models.is_empty());
    assert!(scan_host.output().is_none());

    // Scanned PDF with Latin ("lat"): preflight reports early-print optional models.
    let latin = run(
        &scan_host,
        &OcrOptions {
            pages: OcrPageSelection::Ranges {
                ranges: vec![OcrPageRange {
                    first_page: 1,
                    last_page: 1,
                }],
                languages: vec!["lat".into()],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: Some(true),
        },
    )
    .unwrap();
    assert_eq!(latin.outcome, OcrOutcome::Selected);
    assert_eq!(latin.needed_models, vec!["lat"]);
    assert_eq!(
        latin.optional_models,
        vec!["ita_old", "fra", "lat_dictionary"]
    );
    assert!(scan_host.output().is_none());
}

#[test]
fn ocr_checkpoint_resume_writer_and_supersession_roundtrip() {
    let scan_pdf = read_fixture("tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf");
    let host = MemoryHost::new(vec![scan_pdf], 1);

    let checkpoint = OcrCheckpoint {
        version: 1,
        recognizer: evb_ocr::REVISION,
        page_number: 1,
        layer: Some(sample_layer("CheckpointTextWitness")),
        text: "CheckpointTextWitness".into(),
        words: vec![OcrCheckpointWord {
            text: "CheckpointTextWitness".into(),
            bbox: [100.0, 120.0, 480.0, 160.0],
            confidence: 96.0,
        }],
        mean_confidence: Some(96.0),
        diagnostics: vec![],
    };
    host.set_scratch("page-1.json", serde_json::to_vec(&checkpoint).unwrap());

    let report = run(
        &host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: Some(1),
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
            replace_all_acknowledged: None,
            select_only: None,
        },
    )
    .unwrap();

    assert_eq!(report.outcome, OcrOutcome::Written);
    assert_eq!(report.recognized_pages, 1);
    let written_pdf = host.output().expect("written output PDF");
    assert_eq!(
        report.result_sha256.as_deref(),
        Some(sha256_hex(&written_pdf).as_str())
    );

    // Verify the written PDF contains the searchable EVB OCR text layer.
    let verify_host = MemoryHost::new(vec![written_pdf], 1);
    let mut session = OcrPdfSession::open(&verify_host).unwrap();
    let texts = session.probe_page_texts(&[1]).unwrap();
    assert!(
        texts
            .get(&1)
            .is_some_and(|t| t.text.contains("CheckpointTextWitness")),
        "extracted texts: {texts:?}"
    );
    let vis = session.inspect_text_visibility(&[1]).unwrap();
    assert_eq!(vis.len(), 1);
    assert!(vis[0].evb_ocr_layer);

    // Re-running under missing-only skips the freshly written EVB layer cleanly.
    let rerun = run(
        &verify_host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: Some(1),
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
            replace_all_acknowledged: None,
            select_only: None,
        },
    )
    .unwrap();
    assert_eq!(rerun.outcome, OcrOutcome::NoPagesToProcess);
    assert!(verify_host.output().is_none());
}

#[test]
fn ocr_checkpoint_of_another_reader_is_not_reused() {
    let run_with = |edit: fn(&mut serde_json::Value)| {
        let scan = read_fixture("tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf");
        let host = MemoryHost::new(vec![scan], 1);
        let checkpoint = OcrCheckpoint {
            version: 1,
            recognizer: evb_ocr::REVISION,
            page_number: 1,
            layer: Some(sample_layer("SavedText")),
            text: "SavedText".into(),
            words: vec![],
            mean_confidence: None,
            diagnostics: vec![],
        };
        let mut saved = serde_json::to_value(&checkpoint).unwrap();
        edit(&mut saved);
        host.set_scratch("page-1.json", serde_json::to_vec(&saved).unwrap());
        let options = OcrOptions {
            pages: OcrPageSelection::All {
                page_count: Some(1),
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: Some(150),
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: None,
        };
        run(&host, &options).unwrap().outcome
    };
    assert_eq!(run_with(|_| {}), OcrOutcome::Written);
    // Without models the page can only come from the saved result.
    let older = |saved: &mut serde_json::Value| {
        saved["recognizer"] = (evb_ocr::REVISION - 1).into();
    };
    assert_eq!(run_with(older), OcrOutcome::Failed);
    // Saved checkpoints from revision 8 (already shipped on main before the
    // Arabic row-drop fix) must never be reused by this reader.
    let pre_arabic_row_fix = |saved: &mut serde_json::Value| {
        saved["recognizer"] = 8.into();
    };
    assert_eq!(run_with(pre_arabic_row_fix), OcrOutcome::Failed);
    // Saved checkpoints from revision 9 (already shipped on main before tilted
    // page deskew) must never be reused by this reader.
    let pre_tilted_pages = |saved: &mut serde_json::Value| {
        saved["recognizer"] = 9.into();
    };
    assert_eq!(run_with(pre_tilted_pages), OcrOutcome::Failed);
    let first = |saved: &mut serde_json::Value| {
        saved.as_object_mut().unwrap().remove("recognizer");
    };
    assert_eq!(run_with(first), OcrOutcome::Failed);
}

#[test]
fn ocr_empty_replacement_guard_and_page_failure_isolation() {
    // Empty recognition checkpoint yields NoTextRecognized with no output written.
    let scan_1 = read_fixture("tests/fixtures/electron/scans/reckendorf-1895-scan-1-page.pdf");
    let empty_host = MemoryHost::new(vec![scan_1], 1);
    let empty_cp = OcrCheckpoint {
        version: 1,
        recognizer: evb_ocr::REVISION,
        page_number: 1,
        layer: None,
        text: String::new(),
        words: vec![],
        mean_confidence: None,
        diagnostics: vec![OcrDiagnostic {
            code: OcrDiagnosticCode::NoTextRecognized,
            severity: OcrDiagnosticSeverity::Warning,
            message: "No text was recognized on the page; it keeps its existing text layer".into(),
            page_number: Some(1),
        }],
    };
    empty_host.set_scratch("page-1.json", serde_json::to_vec(&empty_cp).unwrap());
    let empty_report = run(
        &empty_host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: Some(1),
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: None,
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: None,
        },
    )
    .unwrap();
    assert_eq!(empty_report.outcome, OcrOutcome::NoTextRecognized);
    assert!(empty_report.errors.is_empty());
    assert!(empty_host.output().is_none());

    // Page failure isolation: page 1 succeeds via checkpoint while page 2 fails (missing model).
    let scan_2 = read_fixture("tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf");
    let iso_host = MemoryHost::new(vec![scan_2], 1);
    let p1_cp = OcrCheckpoint {
        version: 1,
        recognizer: evb_ocr::REVISION,
        page_number: 1,
        layer: Some(sample_layer("IsolatedPageOne")),
        text: "IsolatedPageOne".into(),
        words: vec![OcrCheckpointWord {
            text: "IsolatedPageOne".into(),
            bbox: [100.0, 120.0, 480.0, 160.0],
            confidence: 92.0,
        }],
        mean_confidence: Some(92.0),
        diagnostics: vec![],
    };
    iso_host.set_scratch("page-1.json", serde_json::to_vec(&p1_cp).unwrap());
    let iso_report = run(
        &iso_host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: Some(2),
                languages: vec!["eng".into()],
            },
            models: vec![],
            render_dpi: Some(150),
            quality_profile: None,
            preprocessing_mode: None,
            page_segmentation_mode: None,
            supersession_policy: None,
            replace_all_acknowledged: None,
            select_only: None,
        },
    )
    .unwrap();
    assert_eq!(iso_report.outcome, OcrOutcome::Written);
    assert_eq!(iso_report.recognized_pages, 1);
    let progress = iso_host.progress_log.borrow();
    assert_eq!(progress.first(), Some(&(0, 2)));
    assert!(progress.contains(&(1, 2)));
    assert_eq!(progress.last(), Some(&(2, 2)));
    assert!(progress
        .iter()
        .all(|&(done, total)| total == 2 && done <= total));
    assert!(
        iso_report.errors.iter().any(|e| e.starts_with("Page 2:")),
        "expected isolated page 2 error, got: {:?}",
        iso_report.errors
    );
    assert!(iso_host.output().is_some());
    // Failed page 2 must NOT be checkpointed so a rerun retries it.
    assert!(iso_host.scratch_bytes("page-2.json").is_none());
}

#[test]
fn ocr_real_smoke_and_multilingual_scan_samples() {
    let Some(eng) = read_model("eng") else {
        eprintln!(
            "skipping real-model OCR test: resources/tesseract/tessdata/eng.traineddata missing"
        );
        return;
    };

    // 1. Packaged English smoke fixture with polarity-only preprocessing + D7 resume.
    let smoke_pdf = read_fixture("tests/fixtures/release/packaged-core-ocr-smoke.pdf");
    let smoke_host = MemoryHost::new(vec![smoke_pdf, eng], 1);
    let opts = OcrOptions {
        pages: OcrPageSelection::All {
            page_count: None,
            languages: vec!["eng".into()],
        },
        models: vec!["eng".into()],
        render_dpi: None,
        quality_profile: Some(OcrQualityProfile::Balanced),
        preprocessing_mode: Some(OcrPreprocessingMode::Off),
        page_segmentation_mode: None,
        supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
        replace_all_acknowledged: None,
        select_only: None,
    };

    let t0 = Instant::now();
    let report = run(&smoke_host, &opts).unwrap();
    let first_ms = t0.elapsed().as_millis();
    assert_eq!(report.outcome, OcrOutcome::Written, "report: {report:?}");
    assert_eq!(report.recognized_pages, report.page_count);
    let written = smoke_host.output().expect("smoke output PDF");
    assert_eq!(
        report.result_sha256.as_deref(),
        Some(sha256_hex(&written).as_str())
    );

    let cp_bytes = smoke_host
        .scratch_bytes("page-1.json")
        .expect("page-1.json checkpoint");
    let cp: OcrCheckpoint = serde_json::from_slice(&cp_bytes).unwrap();
    assert!(!cp.text.trim().is_empty(), "checkpoint text empty");
    assert!(!cp.words.is_empty(), "checkpoint words empty");
    assert!(
        cp.mean_confidence.unwrap_or(0.0) > 60.0,
        "low conf: {:?}",
        cp.mean_confidence
    );

    // Confirm written searchable PDF has extractable text via evb-pdf-reader.
    let verify_host = MemoryHost::new(vec![written.clone()], 1);
    let mut session = OcrPdfSession::open(&verify_host).unwrap();
    let extracted = session.probe_page_texts(&[1]).unwrap();
    let page1_text = extracted.get(&1).map(|t| t.text.as_str()).unwrap_or("");
    assert!(
        page1_text.split_whitespace().count() >= 3,
        "unexpected extracted text: {page1_text:?}"
    );

    // D7 resume in the same scratch reuses page-1.json without re-recognizing
    // (proven by passing empty models: no recognizer can run on resume).
    let resume_host = MemoryHost::new(vec![smoke_host.inputs[0].clone()], 1);
    resume_host.set_scratch("page-1.json", cp_bytes);
    let t_resume = Instant::now();
    let resumed = run(
        &resume_host,
        &OcrOptions {
            models: vec![],
            ..opts.clone()
        },
    )
    .unwrap();
    let resume_ms = t_resume.elapsed().as_millis();
    assert_eq!(resumed.outcome, OcrOutcome::Written);
    let resumed_pdf = resume_host.output().expect("resumed output PDF");
    assert_eq!(
        resumed.result_sha256.as_deref(),
        Some(sha256_hex(&resumed_pdf).as_str())
    );
    let resumed_verify = MemoryHost::new(vec![resumed_pdf], 1);
    let mut resumed_session = OcrPdfSession::open(&resumed_verify).unwrap();
    let resumed_text = resumed_session
        .probe_page_texts(&[1])
        .unwrap()
        .remove(&1)
        .unwrap_or_default()
        .text;
    assert_eq!(resumed_text, page1_text);
    eprintln!(
        "[perf] packaged-core-ocr-smoke (eng, polarity-only): full={first_ms}ms, d7-resume={resume_ms}ms, words={}, mean_conf={:.1}",
        cp.words.len(),
        cp.mean_confidence.unwrap_or(0.0)
    );

    // 1b. Clean preprocessing mode on the same smoke fixture.
    let clean_host = MemoryHost::new(
        vec![smoke_host.inputs[0].clone(), smoke_host.inputs[1].clone()],
        1,
    );
    let t_clean = Instant::now();
    let clean_report = run(
        &clean_host,
        &OcrOptions {
            preprocessing_mode: Some(OcrPreprocessingMode::Clean),
            quality_profile: Some(OcrQualityProfile::PoorScan),
            ..opts
        },
    )
    .unwrap();
    let clean_ms = t_clean.elapsed().as_millis();
    assert_eq!(
        clean_report.outcome,
        OcrOutcome::Written,
        "clean: {clean_report:?}"
    );
    let clean_cp: OcrCheckpoint =
        serde_json::from_slice(&clean_host.scratch_bytes("page-1.json").unwrap()).unwrap();
    eprintln!(
        "[perf] packaged-core-ocr-smoke (eng, poor-scan+clean): {clean_ms}ms, words={}, mean_conf={:.1}",
        clean_cp.words.len(),
        clean_cp.mean_confidence.unwrap_or(0.0)
    );

    // 2. Real 2-page scanned multilingual book (German + Arabic, 2 workers) if models present.
    if let (Some(deu), Some(ara)) = (read_model("deu"), read_model("ara")) {
        let scan2 = read_fixture("tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf");
        let scan_host = MemoryHost::new(vec![scan2, deu, ara], 2);
        let t_scan = Instant::now();
        let scan_report = run(
            &scan_host,
            &OcrOptions {
                pages: OcrPageSelection::All {
                    page_count: Some(2),
                    languages: vec!["deu".into(), "ara".into()],
                },
                models: vec!["deu".into(), "ara".into()],
                render_dpi: None,
                quality_profile: Some(OcrQualityProfile::Balanced),
                preprocessing_mode: Some(OcrPreprocessingMode::Off),
                page_segmentation_mode: None,
                supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
                replace_all_acknowledged: None,
                select_only: None,
            },
        )
        .unwrap();
        let scan_ms = t_scan.elapsed().as_millis();
        assert_eq!(
            scan_report.outcome,
            OcrOutcome::Written,
            "report: {scan_report:?}"
        );
        assert_eq!(scan_report.recognized_pages, 2);
        let out_pdf = scan_host.output().expect("reckendorf output PDF");
        let check_host = MemoryHost::new(vec![out_pdf], 1);
        let mut check_session = OcrPdfSession::open(&check_host).unwrap();
        let texts = check_session.probe_page_texts(&[1, 2]).unwrap();
        assert!(texts.get(&1).is_some_and(|t| t.text.chars().count() > 50));
        assert!(texts.get(&2).is_some_and(|t| t.text.chars().count() > 50));
        eprintln!(
            "[perf] reckendorf-1895-scan-2-pages (deu+ara, 2 workers): {scan_ms}ms, p1_chars={}, p2_chars={}",
            texts[&1].text.chars().count(),
            texts[&2].text.chars().count()
        );
    }

    // 3. Real early-print Latin breviary sample (triggers ita_old + fra + lat_dictionary).
    if let (Some(lat), Some(ita_old), Some(fra), Some(lat_dict)) = (
        read_model("lat"),
        read_model("ita_old"),
        read_model("fra"),
        read_model("lat_dictionary"),
    ) {
        use evb_pdf_image_combine::{
            write_pdf, FramePolicy, ImageCompression, ImageProcessing, ImageSpec, InputSource,
            PageSpec, PdfBuildOptions,
        };
        let jpg = read_fixture("tests/fixtures/electron/early-print/breviary-1677-rubrics.jpg");
        let early_pdf = write_pdf(
            Vec::new(),
            [PageSpec::Image {
                page_size: None,
                placement: None,
                rotation_degrees: 0,
                frames: FramePolicy::ExactlyOne,
                image: ImageSpec {
                    source: InputSource::Bytes {
                        file_name: "breviary.jpg",
                        data: &jpg,
                    },
                    compression: ImageCompression::Auto,
                    processing: ImageProcessing::None,
                    size_guardrail: None,
                },
            }],
            &PdfBuildOptions::default(),
            |_| {},
        )
        .unwrap();
        let early_host = MemoryHost::new(vec![early_pdf, lat, ita_old, fra, lat_dict], 1);
        let t_early = Instant::now();
        let early_report = run(
            &early_host,
            &OcrOptions {
                pages: OcrPageSelection::All {
                    page_count: Some(1),
                    languages: vec!["lat".into()],
                },
                models: vec![
                    "lat".into(),
                    "ita_old".into(),
                    "fra".into(),
                    "lat_dictionary".into(),
                ],
                render_dpi: Some(300),
                quality_profile: Some(OcrQualityProfile::Balanced),
                preprocessing_mode: Some(OcrPreprocessingMode::Off),
                page_segmentation_mode: None,
                supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
                replace_all_acknowledged: None,
                select_only: None,
            },
        )
        .unwrap();
        let early_ms = t_early.elapsed().as_millis();
        assert_eq!(
            early_report.outcome,
            OcrOutcome::Written,
            "early: {early_report:?}"
        );
        assert!(
            !early_report
                .diagnostics
                .iter()
                .any(|d| d.code == OcrDiagnosticCode::EarlyPrintUnavailable),
            "early-print unexpectedly fell back: {:?}",
            early_report.diagnostics
        );
        let early_cp: OcrCheckpoint =
            serde_json::from_slice(&early_host.scratch_bytes("page-1.json").unwrap()).unwrap();
        assert!(
            early_cp.text.contains("ſ")
                || early_cp.text.contains("æ")
                || early_cp.text.contains("œ")
                || early_cp.text.contains("f")
                || early_cp.text.contains("s"),
            "early-print text unexpected: {:?}",
            &early_cp.text
        );
        eprintln!(
            "[perf] breviary-1677-rubrics (lat early-print): {early_ms}ms, words={}, mean_conf={:.1}, sample={:?}",
            early_cp.words.len(),
            early_cp.mean_confidence.unwrap_or(0.0),
            early_cp.text.chars().take(120).collect::<String>()
        );
    }
}

/// One Letter page with `images` (name, width, height, all grey), page content
/// and an optional FreeText note with its own appearance.
fn image_page_pdf(images: &[(&str, u32, u32)], content: &str, note: Option<&str>) -> Vec<u8> {
    let stream = |dict: &str, data: &[u8]| {
        let mut out = format!("<<{dict}/Length {}>>stream\n", data.len()).into_bytes();
        out.extend_from_slice(data);
        out.extend_from_slice(b"\nendstream");
        out
    };
    let mut objects = vec![
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        b"<</Type/Pages/Count 1/Kids[3 0 R]>>".to_vec(),
        Vec::new(),
        b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>".to_vec(),
        stream("", content.as_bytes()),
    ];
    let mut names = String::new();
    for (name, width, height) in images {
        objects.push(stream(
            &format!("/Type/XObject/Subtype/Image/Width {width}/Height {height}/ColorSpace/DeviceGray/BitsPerComponent 8"),
            &vec![200; (width * height) as usize],
        ));
        write!(names, "/{name} {} 0 R", objects.len()).unwrap();
    }
    let mut annots = String::new();
    if let Some(text) = note {
        objects.push(stream(
            "/Type/XObject/Subtype/Form/BBox[0 0 200 20]/Resources<</Font<</F 4 0 R>>>>",
            format!("BT /F 12 Tf 2 5 Td ({text}) Tj ET").as_bytes(),
        ));
        let form = objects.len();
        objects.push(
            format!("<</Type/Annot/Subtype/FreeText/Rect[72 740 272 760]/DA(/F 12 Tf 0 g)/Contents({text})/F 4/AP<</N {form} 0 R>>>>")
                .into_bytes(),
        );
        annots = format!("/Annots[{} 0 R]", objects.len());
    }
    objects[2] = format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 5 0 R{annots}/Resources<</Font<</F 4 0 R>>/XObject<<{names}>>>>>>")
        .into_bytes();
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = vec![];
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    let size = objects.len() + 1;
    let mut table = format!("xref\n0 {size}\n0000000000 65535 f \n");
    for offset in offsets {
        writeln!(table, "{offset:010} 00000 n ").unwrap();
    }
    write!(
        table,
        "trailer<</Size {size}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    pdf.extend_from_slice(table.as_bytes());
    pdf
}

const FULL_PAGE_SCAN: &str = "q 612 0 0 792 0 0 cm /I Do Q\n";

#[test]
fn a_text_note_does_not_hide_the_scan_under_it() {
    let select = |pdf| {
        run(
            &MemoryHost::new(vec![pdf], 1),
            &OcrOptions {
                pages: OcrPageSelection::All {
                    page_count: None,
                    languages: vec!["eng".into()],
                },
                models: vec![],
                render_dpi: None,
                quality_profile: None,
                preprocessing_mode: None,
                page_segmentation_mode: None,
                supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
                replace_all_acknowledged: None,
                select_only: Some(true),
            },
        )
        .unwrap()
        .outcome
    };
    let scan = [("I", 1275, 1650)];
    let note = Some("Check this page again");
    assert_eq!(
        select(image_page_pdf(&scan, FULL_PAGE_SCAN, note)),
        OcrOutcome::Selected
    );
    // The page's own text still counts, with or without a note.
    let own = "BT /F 12 Tf 72 600 Td (The committee met on the first Monday) Tj ET";
    assert_eq!(
        select(image_page_pdf(&[], own, note)),
        OcrOutcome::NoPagesToProcess
    );

    // The raster shows the note, so its text box is known to the layer writer.
    let host = MemoryHost::new(vec![image_page_pdf(&scan, FULL_PAGE_SCAN, note)], 1);
    let mut session = OcrPdfSession::open(&host).unwrap();
    let boxes = session.probe_annotation_text_boxes(&[1]);
    assert_eq!(boxes.len(), 1);
    // Boxes are shares of the page from its top left corner.
    for [left, top, right, bottom] in &boxes[&1] {
        assert!(*left > 0.1 && *right < 0.45, "{boxes:?}");
        assert!(*top > 0.03 && *bottom < 0.08, "{boxes:?}");
    }
}

#[test]
fn a_small_picture_does_not_lower_the_resolution_of_the_page() {
    let dpi = |images: &[_], content| {
        let host = MemoryHost::new(vec![image_page_pdf(images, content, None)], 1);
        let mut session = OcrPdfSession::open(&host).unwrap();
        session.page_source_dpi(1, 300.0).unwrap()
    };
    let logo = "q 110 0 0 110 72 70 cm /I Do Q\n";
    assert_eq!(dpi(&[("I", 110, 110)], logo), Some(300.0));
    // A fine picture still asks for more, and a scan sets the resolution.
    assert_eq!(dpi(&[("I", 917, 917)], logo), Some(600.0));
    assert_eq!(dpi(&[("I", 1275, 1650)], FULL_PAGE_SCAN), Some(150.0));
    assert_eq!(dpi(&[], ""), None);
}

#[test]
fn a_table_of_single_digits_is_read() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping real-model OCR test: eng.traineddata missing");
        return;
    };
    // The same 6 by 10 digits twice: without and with table rules.
    let pdf =
        fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/digit-table-scan.pdf"))
            .unwrap();
    let host = MemoryHost::new(vec![pdf, eng], 1);
    let report = run(
        &host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: None,
                languages: vec!["eng".into()],
            },
            models: vec!["eng".into()],
            render_dpi: None,
            quality_profile: Some(OcrQualityProfile::Balanced),
            preprocessing_mode: Some(OcrPreprocessingMode::Off),
            page_segmentation_mode: None,
            supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
            replace_all_acknowledged: None,
            select_only: None,
        },
    )
    .unwrap();
    assert_eq!(report.recognized_pages, 2, "report: {report:?}");
    let written = MemoryHost::new(vec![host.output().unwrap()], 1);
    let extracted = OcrPdfSession::open(&written)
        .unwrap()
        .probe_page_texts(&[1, 2])
        .unwrap();
    for page in 1..=2 {
        let bytes = host.scratch_bytes(&format!("page-{page}.json")).unwrap();
        let checkpoint: OcrCheckpoint = serde_json::from_slice(&bytes).unwrap();
        let digits: String = checkpoint.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            digits, "526018159083016613186091390996030824628194821993518190937865",
            "page {page}"
        );
        // A guessed spanning cell can move the first digits past their neighbours.
        assert_eq!(
            extracted[&page].text.split_whitespace().collect::<String>(),
            digits,
            "saved page {page}"
        );
    }
}

#[test]
fn ocr_admits_new_pages_under_a_lowered_worker_limit() {
    let Some(eng) = read_model("eng") else {
        eprintln!(
            "skipping live worker-limit OCR test: resources/tesseract/tessdata/eng.traineddata missing"
        );
        return;
    };
    // Android lowers the worker limit under thermal pressure while a job runs.
    // Pages already admitted may finish; pages admitted afterwards must obey it.
    let pdf = read_fixture("tests/fixtures/release/scan-cleanup-four-page-grayscale.pdf");
    let mut host = MemoryHost::new(vec![pdf, eng], 3);
    host.workers_after_first_page = Some(1);
    let report = run(
        &host,
        &OcrOptions {
            pages: OcrPageSelection::All {
                page_count: None,
                languages: vec!["eng".into()],
            },
            models: vec!["eng".into()],
            render_dpi: Some(150),
            quality_profile: Some(OcrQualityProfile::Balanced),
            preprocessing_mode: Some(OcrPreprocessingMode::Off),
            page_segmentation_mode: None,
            supersession_policy: Some(OcrSupersessionPolicy::MissingOnly),
            replace_all_acknowledged: None,
            select_only: None,
        },
    )
    .unwrap();
    assert_eq!(report.outcome, OcrOutcome::Written, "report: {report:?}");
    let pages = report.requested_pages;
    assert_eq!(pages, 4);

    // Each completion reports a new count; each admission re-reports the
    // current count. After the first completion, a repeated count is an admission.
    let progress = host.progress_log.borrow();
    let first_done = progress
        .iter()
        .position(|&(done, _)| done == 1)
        .expect("first page completion");
    let mut later_admissions = Vec::new();
    let mut previous = 1;
    for &(done, _) in &progress[first_done + 1..] {
        if done == pages {
            break;
        }
        if done == previous {
            later_admissions.push(done);
        }
        previous = done;
    }
    let initial = pages as usize - later_admissions.len();
    eprintln!("[workers] initial admissions={initial}, progress={progress:?}");
    assert!(
        initial > 1,
        "the job never ran pages concurrently: {progress:?}"
    );
    for (index, &done) in later_admissions.iter().enumerate() {
        let in_flight = initial + index - done as usize;
        assert_eq!(
            in_flight, 0,
            "admitted a page beside {in_flight} running pages under a one-worker limit: {progress:?}"
        );
    }
}

/// One page of 24 pt lines. `/F1` is an ordinary Helvetica; `/F2` is the same
/// font with `second` in its dictionary.
fn page_with_two_fonts(content: &[u8], second: &str, objects: &[Vec<u8>]) -> Vec<u8> {
    let stream = |data: &[u8]| {
        [
            format!("<< /Length {} >>\nstream\n", data.len()).as_bytes(),
            data,
            b"\nendstream",
        ]
        .concat()
    };
    let mut bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources \
          << /Font << /F1 5 0 R /F2 6 0 R >> >> >>"
            .to_vec(),
        stream(content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
        format!("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica {second} >>").into_bytes(),
    ];
    bodies.extend(objects.iter().map(|data| {
        if data.starts_with(b"<<") {
            data.clone()
        } else {
            stream(data)
        }
    }));
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n", index + 1).bytes());
        pdf.extend(body);
        pdf.extend(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).bytes());
    for offset in &offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    pdf.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .bytes(),
    );
    pdf
}

fn to_unicode(entries: &str) -> Vec<u8> {
    format!("begincmap 1 begincodespacerange <00> <FF> endcodespacerange {entries} endcmap")
        .into_bytes()
}

/// Lower-case letters of `/F2` have no known meaning.
fn letters_without_unicode(content: &[u8]) -> Vec<u8> {
    let map = to_unicode("1 beginbfrange <61> <7A> <D800> endbfrange");
    page_with_two_fonts(
        content,
        "/Encoding /WinAnsiEncoding /ToUnicode 7 0 R",
        &[map],
    )
}

/// All printable ASCII characters of `/F2` have no known meaning (including
/// uppercase letters, digits, and punctuation so tables are not treated as
/// partly readable existing text).
fn ascii_without_unicode(content: &[u8]) -> Vec<u8> {
    let map = to_unicode("1 beginbfrange <21> <7E> <D800> endbfrange");
    page_with_two_fonts(
        content,
        "/Encoding /WinAnsiEncoding /ToUnicode 7 0 R",
        &[map],
    )
}

fn incomplete_text_options(policy: OcrSupersessionPolicy, select_only: bool) -> OcrOptions {
    OcrOptions {
        pages: OcrPageSelection::All {
            page_count: Some(1),
            languages: vec!["eng".into()],
        },
        models: if select_only {
            vec![]
        } else {
            vec!["eng".into()]
        },
        render_dpi: None,
        quality_profile: None,
        preprocessing_mode: None,
        page_segmentation_mode: None,
        supersession_policy: Some(policy),
        replace_all_acknowledged: (policy == OcrSupersessionPolicy::ReplaceAll).then_some(true),
        select_only: Some(select_only),
    }
}

const PARTLY_READABLE: &[u8] = b"BT /F1 24 Tf 72 700 Td (Readable harvest notes) Tj \
    /F2 24 Tf 0 -60 Td (forgotten mountain village) Tj ET";

#[test]
fn ocr_reads_tilted_print_and_maps_word_boxes_back() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping: resources/tesseract/tessdata/eng.traineddata missing");
        return;
    };
    let lines = [
        "the quiet archive records each measurement",
        "a reader can follow the numbered route",
        "clear pages keep every line in order",
        "tilted scans need accurate word boxes",
    ];
    // Rotate clockwise by 7 degrees in PDF space (y up => -7 degrees rotation).
    let (s, c) = (-7.0_f64).to_radians().sin_cos();
    let mut content = format!("BT /F2 16 Tf {c:.6} {s:.6} {:.6} {c:.6} 72 520 Tm ", -s);
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            content.push_str("0 -28 Td ");
        }
        content.push_str(&format!("({line}) Tj "));
    }
    content.push_str("ET");
    let pdf = letters_without_unicode(content.as_bytes());
    let host = MemoryHost::new(vec![pdf, eng], 1);
    let options = incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false);
    let report = run(&host, &options).unwrap();
    assert_eq!(report.outcome, OcrOutcome::Written, "{report:?}");

    let written = MemoryHost::new(vec![host.output().unwrap()], 1);
    let mut session = OcrPdfSession::open(&written).unwrap();
    let pages = session.probe_page_texts(&[1]).unwrap();
    let words = pages[&1].text.split_whitespace().collect::<Vec<_>>();
    assert_eq!(words.join(" "), lines.join(" "));

    // Verify the checkpoint carries the ~7-degree inverse rotation and that
    // mapped word boxes descend along the 7-degree slope on the original page.
    let ckpt: OcrCheckpoint =
        serde_json::from_slice(&host.scratch_bytes("page-1.json").unwrap()).unwrap();
    let layer = ckpt
        .layer
        .as_ref()
        .expect("tilted page should emit a layer");
    let inv = layer
        .preprocess_inverse
        .expect("tilted page should record preprocessInverse");
    let angle = inv[1].atan2(inv[0]).to_degrees();
    assert!(
        (angle - 7.0).abs() <= 0.6,
        "expected ~7 deg inverse transform, got {angle:.2} deg"
    );
    let first_line = &layer.blocks[0].lines[0];
    let first_word = first_line.words.first().unwrap().bbox;
    let last_word = first_line.words.last().unwrap().bbox;
    let map_center = |b: [f64; 4]| {
        let cx = (b[0] + b[2]) * 0.5;
        let cy = (b[1] + b[3]) * 0.5;
        (
            inv[0] * cx + inv[2] * cy + inv[4],
            inv[1] * cx + inv[3] * cy + inv[5],
        )
    };
    let (x0, y0) = map_center(first_word);
    let (x1, y1) = map_center(last_word);
    let mapped_angle = (y1 - y0).atan2(x1 - x0).to_degrees();
    assert!(
        (mapped_angle - 7.0).abs() <= 1.0,
        "expected mapped line slope ~7 deg, got {mapped_angle:.2} deg"
    );
}

#[test]
fn ocr_reads_upside_down_print_outside_the_orientation_crops() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping: resources/tesseract/tessdata/eng.traineddata missing");
        return;
    };
    // Two lines at the bottom of an otherwise empty sheet. The broken
    // character map makes the printed words available only through OCR.
    let first = "the quiet archive records each measurement";
    let second = "a reader can follow the numbered route";
    let content =
        format!("BT /F2 16 Tf -1 0 0 -1 550 40 Tm ({first}) Tj 0 -24 Td ({second}) Tj ET");
    let pdf = letters_without_unicode(content.as_bytes());
    let host = MemoryHost::new(vec![pdf, eng], 1);
    let options = incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false);
    let report = run(&host, &options).unwrap();
    assert_eq!(report.outcome, OcrOutcome::Written, "{report:?}");
    let written = MemoryHost::new(vec![host.output().unwrap()], 1);
    let mut session = OcrPdfSession::open(&written).unwrap();
    let pages = session.probe_page_texts(&[1]).unwrap();
    let words = pages[&1].text.split_whitespace().collect::<Vec<_>>();
    assert_eq!(words.join(" "), format!("{first} {second}"));
}

#[test]
fn ocr_reads_turned_and_tilted_page_and_preserves_quarter_turn() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping: resources/tesseract/tessdata/eng.traineddata missing");
        return;
    };
    let lines = [
        "the quiet archive records each measurement",
        "a reader can follow the numbered route",
        "clear pages keep every line in order",
        "tilted scans need accurate word boxes",
        "every rotated line stays readable now",
        "accurate coordinates survive turn and tilt",
    ];
    // Turn 90 deg clockwise AND tilt an extra 10 deg clockwise (100 deg total clockwise,
    // i.e. -100 deg in PDF y-up space).
    let (s, c) = (-100.0_f64).to_radians().sin_cos();
    let mut content = format!("BT /F2 16 Tf {c:.6} {s:.6} {:.6} {c:.6} 500 720 Tm ", -s);
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            content.push_str("0 -32 Td ");
        }
        content.push_str(&format!("({line}) Tj "));
    }
    content.push_str("ET");
    let pdf = letters_without_unicode(content.as_bytes());
    let host = MemoryHost::new(vec![pdf, eng], 1);
    let options = incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false);
    let report = run(&host, &options).unwrap();
    assert_eq!(report.outcome, OcrOutcome::Written, "{report:?}");

    let written = MemoryHost::new(vec![host.output().unwrap()], 1);
    let mut session = OcrPdfSession::open(&written).unwrap();
    let pages = session.probe_page_texts(&[1]).unwrap();
    let words = pages[&1].text.split_whitespace().collect::<Vec<_>>();
    assert_eq!(words.join(" "), lines.join(" "));

    let ckpt: OcrCheckpoint =
        serde_json::from_slice(&host.scratch_bytes("page-1.json").unwrap()).unwrap();
    let inv = ckpt
        .layer
        .as_ref()
        .and_then(|l| l.preprocess_inverse)
        .expect("turned+tilted page must record preprocessInverse");
    let total_angle = inv[1].atan2(inv[0]).to_degrees();
    assert!(
        (total_angle - 100.0).abs() <= 1.2,
        "expected ~100 deg total inverse rotation, got {total_angle:.2} deg"
    );
}

#[test]
fn ocr_reads_tilted_non_primary_script_with_multiple_passes() {
    let (Some(ara), Some(eng)) = (read_model("ara"), read_model("eng")) else {
        eprintln!("skipping: resources/tesseract/tessdata/ara+eng missing");
        return;
    };
    let lines = [
        "the quiet archive records each measurement",
        "a reader can follow the numbered route",
        "clear pages keep every line in order",
        "tilted scans need accurate word boxes",
    ];
    let (s, c) = (-9.0_f64).to_radians().sin_cos();
    let mut content = format!("BT /F2 16 Tf {c:.6} {s:.6} {:.6} {c:.6} 72 560 Tm ", -s);
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            content.push_str("0 -30 Td ");
        }
        content.push_str(&format!("({line}) Tj "));
    }
    content.push_str("ET");
    let pdf = letters_without_unicode(content.as_bytes());
    // Pass 0 = ara (Arabic), Pass 1 = eng (Latin): tilted English is on the secondary pass.
    let host = MemoryHost::new(vec![pdf, ara, eng], 1);
    let options = OcrOptions {
        pages: OcrPageSelection::All {
            page_count: Some(1),
            languages: vec!["ara".into(), "eng".into()],
        },
        models: vec!["ara".into(), "eng".into()],
        render_dpi: None,
        quality_profile: None,
        preprocessing_mode: None,
        page_segmentation_mode: None,
        supersession_policy: Some(OcrSupersessionPolicy::ReplaceAll),
        replace_all_acknowledged: Some(true),
        select_only: None,
    };
    let report = run(&host, &options).unwrap();
    assert_eq!(report.outcome, OcrOutcome::Written, "{report:?}");

    let written = MemoryHost::new(vec![host.output().unwrap()], 1);
    let mut session = OcrPdfSession::open(&written).unwrap();
    let pages = session.probe_page_texts(&[1]).unwrap();
    let words = pages[&1].text.split_whitespace().collect::<Vec<_>>();
    assert_eq!(words.join(" "), lines.join(" "));

    let ckpt: OcrCheckpoint =
        serde_json::from_slice(&host.scratch_bytes("page-1.json").unwrap()).unwrap();
    let inv = ckpt
        .layer
        .as_ref()
        .and_then(|l| l.preprocess_inverse)
        .expect("multi-pass tilted page must record preprocessInverse");
    let angle = inv[1].atan2(inv[0]).to_degrees();
    assert!(
        (angle - 9.0).abs() <= 1.0,
        "expected ~9 deg inverse rotation, got {angle:.2} deg"
    );

    // Straight English page with ["ara", "eng"] must stay untouched (no preprocessInverse).
    let mut straight_content = String::from("BT /F2 16 Tf 72 680 Td ");
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            straight_content.push_str("0 -30 Td ");
        }
        straight_content.push_str(&format!("({line}) Tj "));
    }
    straight_content.push_str("ET");
    let straight_pdf = letters_without_unicode(straight_content.as_bytes());
    let straight_host = MemoryHost::new(
        vec![
            straight_pdf,
            read_model("ara").unwrap(),
            read_model("eng").unwrap(),
        ],
        1,
    );
    let straight_report = run(&straight_host, &options).unwrap();
    assert_eq!(
        straight_report.outcome,
        OcrOutcome::Written,
        "{straight_report:?}"
    );
    let straight_ckpt: OcrCheckpoint =
        serde_json::from_slice(&straight_host.scratch_bytes("page-1.json").unwrap()).unwrap();
    assert_eq!(
        straight_ckpt
            .layer
            .as_ref()
            .and_then(|l| l.preprocess_inverse),
        None,
        "straight secondary-script page must not be deskewed"
    );
}

#[derive(serde::Deserialize)]
struct PdfTextEnvelope {
    content: Option<PdfTextContent>,
}

#[derive(serde::Deserialize)]
struct PdfTextContent {
    items: Vec<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct PdfTextItem {
    str: String,
    #[serde(default)]
    transform: Option<[f64; 6]>,
}

fn read_pdf_text_items(pdf: &[u8], page_number: u32) -> Vec<(String, [f64; 6])> {
    let mut reader = ViewerSourceSession::persistent_decrypting(pdf, pdf.len() as u64).unwrap();
    let bytes = reader
        .execute_reader_query(
            ReaderQuery::Text {
                page_number,
                options: TextOptions {
                    text_box: TextBox::Media,
                    include_annotation_text: false,
                    apply_actual_text: true,
                    disable_normalization: true,
                    include_marked_content: false,
                    omit_unmapped_text: true,
                    count_unmapped_glyphs: false,
                    include_char_metrics: false,
                },
            },
            Some(""),
        )
        .unwrap();
    let env: PdfTextEnvelope = serde_json::from_slice(&bytes).unwrap();
    let mut out = Vec::new();
    for entry in env.content.map(|c| c.items).unwrap_or_default() {
        if let Ok(item) = serde_json::from_value::<PdfTextItem>(entry) {
            if let Some(transform) = item.transform {
                let text = item.str.trim().to_owned();
                if !text.is_empty() {
                    out.push((text, transform));
                }
            }
        }
    }
    out
}

#[test]
fn ocr_turn_tilt_and_upsample_align_checkpoint_and_pdf_boxes() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping: resources/tesseract/tessdata/eng.traineddata missing");
        return;
    };
    let lines = [
        "the quiet archive records each measurement",
        "a reader can follow the numbered route",
        "clear pages keep every line in order",
        "tilted scans need accurate word boxes",
        "every rotated line stays readable now",
        "accurate coordinates survive turn tilt",
        "small print enlarges cleanly after turn",
        "written boxes stay over printed ink",
    ];
    // Turn 90 deg clockwise + tilt 7 deg clockwise (97 deg total clockwise = -97 deg PDF y-up)
    // using 12pt text rendered at 96 DPI (816x1056 px, can_upsample(96) == true, word height
    // ~12-15 px <= 18 px) so `upsample_dpi` lifts the page to ~200 DPI (~1700x2200 px).
    let angle_pdf = -97.0_f64;
    let (s, c) = angle_pdf.to_radians().sin_cos();
    let (origin_x, origin_y) = (500.0_f64, 680.0_f64);
    let mut content = format!(
        "BT /F2 12 Tf {c:.6} {s:.6} {:.6} {c:.6} {origin_x:.2} {origin_y:.2} Tm ",
        -s
    );
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            content.push_str("0 -28 Td ");
        }
        content.push_str(&format!("({line}) Tj "));
    }
    content.push_str("ET");
    let pdf = ascii_without_unicode(content.as_bytes());
    let host = MemoryHost::new(vec![pdf, eng], 1);
    let mut options = incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false);
    options.render_dpi = Some(96);
    let report = run(&host, &options).unwrap();
    assert_eq!(report.outcome, OcrOutcome::Written, "{report:?}");

    let written_bytes = host.output().unwrap();
    let written = MemoryHost::new(vec![written_bytes.clone()], 1);
    let mut session = OcrPdfSession::open(&written).unwrap();
    let pages = session.probe_page_texts(&[1]).unwrap();
    let words = pages[&1].text.split_whitespace().collect::<Vec<_>>();
    assert_eq!(words.join(" "), lines.join(" "));

    // 1. Verify checkpoint recorded upsampled rendered size (> 1400x1800 px vs 816x1056 at 96 DPI),
    //    ~97 deg composed inverse, and accurately mapped word coordinates in PDF space.
    let ckpt: OcrCheckpoint =
        serde_json::from_slice(&host.scratch_bytes("page-1.json").unwrap()).unwrap();
    let layer = ckpt.layer.as_ref().expect("checkpoint layer");
    let rendered_w = layer
        .rendered_width_px
        .expect("upsampled turn+tilt must set renderedWidthPx");
    let rendered_h = layer
        .rendered_height_px
        .expect("upsampled turn+tilt must set renderedHeightPx");
    assert!(
        rendered_w > 1400.0 && rendered_h > 1800.0,
        "expected upsample from 96 DPI (~816x1056) to ~200 DPI, got {rendered_w}x{rendered_h}"
    );
    let inv = layer
        .preprocess_inverse
        .expect("turn+tilt+upsample must record preprocessInverse");
    let inv_angle = inv[1].atan2(inv[0]).to_degrees();
    assert!(
        (inv_angle - 97.0).abs() <= 1.5,
        "expected ~97 deg checkpoint inverse angle, got {inv_angle:.2} deg"
    );
    let to_pdf_pt = |b: [f64; 4]| {
        let cx = (b[0] + b[2]) * 0.5;
        let cy = (b[1] + b[3]) * 0.5;
        let rx = inv[0] * cx + inv[2] * cy + inv[4];
        let ry = inv[1] * cx + inv[3] * cy + inv[5];
        (rx * (612.0 / rendered_w), 792.0 - ry * (792.0 / rendered_h))
    };
    let ckpt_first_line = &layer.blocks[0].lines[0];
    let (ck_x0, ck_y0) = to_pdf_pt(ckpt_first_line.words.first().unwrap().bbox);
    let (ck_x1, ck_y1) = to_pdf_pt(ckpt_first_line.words.last().unwrap().bbox);
    let ck_line_angle = (ck_y1 - ck_y0).atan2(ck_x1 - ck_x0).to_degrees();
    assert!(
        (ck_line_angle - angle_pdf).abs() <= 2.0,
        "expected checkpoint line 0 angle ~{angle_pdf} deg, got {ck_line_angle:.2} deg"
    );
    // Line 0 starts at (origin_x, origin_y) = (500, 680) in PDF points.
    assert!(
        (ck_x0 - origin_x).abs() <= 18.0 && (ck_y0 - origin_y).abs() <= 22.0,
        "checkpoint first word ({ck_x0:.1}, {ck_y0:.1}) drifted from ({origin_x}, {origin_y})"
    );

    // 2. Verify the written PDF's actual text-layer transforms match both angle and position!
    let items = read_pdf_text_items(&written_bytes, 1);
    let find_word = |needle: &str| {
        items
            .iter()
            .find(|(text, _)| text.split_whitespace().any(|w| w == needle))
            .map(|(_, tr)| *tr)
            .unwrap_or_else(|| panic!("missing word '{needle}' in written PDF items"))
    };
    let first_tr = find_word("archive");
    let first_angle = first_tr[1].atan2(first_tr[0]).to_degrees();
    assert!(
        (first_angle - angle_pdf).abs() <= 2.0,
        "expected written PDF text angle ~{angle_pdf} deg, got {first_angle:.2} deg"
    );
    // Perpendicular distance from every word on line 0 to the ground-truth line 0 vector
    // passing through (origin_x, origin_y) with unit direction (c, s):
    for word in ["the", "quiet", "archive", "records", "each", "measurement"] {
        let tr = find_word(word);
        let dx = tr[4] - origin_x;
        let dy = tr[5] - origin_y;
        let perp = (-s * dx + c * dy).abs();
        let along = c * dx + s * dy;
        assert!(
            perp <= 12.0 && (-15.0..=260.0).contains(&along),
            "written PDF word '{word}' at ({:.1}, {:.1}) off line 0 (perp={perp:.1}, along={along:.1})",
            tr[4],
            tr[5]
        );
    }
    // Line 7 starts at (origin_x + 7 * 28 * s, origin_y - 7 * 28 * c) in PDF points.
    let line7_x = origin_x + 7.0 * 28.0 * s;
    let line7_y = origin_y - 7.0 * 28.0 * c;
    let written_tr = find_word("written");
    let dx7 = written_tr[4] - line7_x;
    let dy7 = written_tr[5] - line7_y;
    assert!(
        dx7.hypot(dy7) <= 22.0,
        "written PDF line 7 word 'written' at ({:.1}, {:.1}) drifted from ({line7_x:.1}, {line7_y:.1})",
        written_tr[4],
        written_tr[5]
    );
}

#[test]
fn ocr_leaves_slanted_heading_and_opposing_spread_unrotated_and_reads_tilted_table() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping: resources/tesseract/tessdata/eng.traineddata missing");
        return;
    };
    let options = incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false);

    // (A) Straight body + one slanted heading must not rotate the straight body.
    let (sh, ch) = (10.0_f64).to_radians().sin_cos();
    let heading_body = format!(
        "BT /F2 18 Tf {ch:.6} {sh:.6} {:.6} {ch:.6} 120 700 Tm (Slanted Archive Heading) Tj \
         /F2 16 Tf 1 0 0 1 72 600 Tm \
         (the quiet archive records each measurement) Tj \
         0 -28 Td (a reader can follow the numbered route) Tj \
         0 -28 Td (clear pages keep every line in order) Tj \
         0 -28 Td (straight body text stays untouched here) Tj ET",
        -sh
    );
    let host_a = MemoryHost::new(
        vec![
            letters_without_unicode(heading_body.as_bytes()),
            eng.clone(),
        ],
        1,
    );
    let report_a = run(&host_a, &options).unwrap();
    assert_eq!(report_a.outcome, OcrOutcome::Written, "{report_a:?}");
    let ckpt_a: OcrCheckpoint =
        serde_json::from_slice(&host_a.scratch_bytes("page-1.json").unwrap()).unwrap();
    assert_eq!(
        ckpt_a.layer.as_ref().and_then(|l| l.preprocess_inverse),
        None,
        "a slanted heading over straight body text must not trigger whole-page deskew"
    );
    assert!(ckpt_a.text.contains("straight body text stays untouched"));

    // (B) Opposing two-page spread (-4.5 deg left, +4.5 deg right) must not deskew onto one half.
    let (sl, cl) = (-4.5_f64).to_radians().sin_cos();
    let (sr, cr) = (4.5_f64).to_radians().sin_cos();
    let spread = format!(
        "BT /F2 14 Tf {cl:.6} {sl:.6} {:.6} {cl:.6} 40 620 Tm \
         (left page keeps steady lines) Tj \
         0 -26 Td (first column holds clear words) Tj \
         0 -26 Td (every entry reads cleanly here) Tj \
         0 -26 Td (notes remain in reading order) Tj \
         {cr:.6} {sr:.6} {:.6} {cr:.6} 330 600 Tm \
         (right page leans the other way) Tj \
         0 -26 Td (second column holds clear words) Tj \
         0 -26 Td (both halves stay intact today) Tj \
         0 -26 Td (opposing spreads stay unrotated) Tj ET",
        -sl, -sr
    );
    let host_b = MemoryHost::new(
        vec![letters_without_unicode(spread.as_bytes()), eng.clone()],
        1,
    );
    let report_b = run(&host_b, &options).unwrap();
    assert_eq!(report_b.outcome, OcrOutcome::Written, "{report_b:?}");
    let ckpt_b: OcrCheckpoint =
        serde_json::from_slice(&host_b.scratch_bytes("page-1.json").unwrap()).unwrap();
    assert_eq!(
        ckpt_b.layer.as_ref().and_then(|l| l.preprocess_inverse),
        None,
        "opposing two-page spread must not trigger single-angle whole-page deskew"
    );

    // (C) Tilted mixed/numeric table (8 deg clockwise) must deskew and recover rows & figures.
    let (st, ct) = (-8.0_f64).to_radians().sin_cos();
    let table_rows = [
        "Item      Qty    Price    Total",
        "Book      12     14.50    174.00",
        "Paper     25     18.20    455.00",
        "Index     19     21.00    399.00",
        "Stamp     30     11.40    342.00",
    ];
    let mut table_content = format!("BT /F2 16 Tf {ct:.6} {st:.6} {:.6} {ct:.6} 72 560 Tm ", -st);
    for (idx, row) in table_rows.iter().enumerate() {
        if idx > 0 {
            table_content.push_str("0 -30 Td ");
        }
        table_content.push_str(&format!("({row}) Tj "));
    }
    table_content.push_str("ET");
    let host_c = MemoryHost::new(
        vec![ascii_without_unicode(table_content.as_bytes()), eng],
        1,
    );
    let report_c = run(&host_c, &options).unwrap();
    assert_eq!(report_c.outcome, OcrOutcome::Written, "{report_c:?}");
    let ckpt_c: OcrCheckpoint =
        serde_json::from_slice(&host_c.scratch_bytes("page-1.json").unwrap()).unwrap();
    let inv_c = ckpt_c
        .layer
        .as_ref()
        .and_then(|l| l.preprocess_inverse)
        .expect("tilted table should record preprocessInverse");
    let table_angle = inv_c[1].atan2(inv_c[0]).to_degrees();
    assert!(
        (table_angle - 8.0).abs() <= 1.2,
        "expected ~8 deg inverse rotation on tilted table, got {table_angle:.2} deg"
    );
    for expected in [
        "Book", "174.00", "Paper", "455.00", "Index", "399.00", "Stamp", "342.00",
    ] {
        assert!(
            ckpt_c.text.contains(expected),
            "tilted table missing '{expected}' in:\n{}",
            ckpt_c.text
        );
    }
}

#[test]
fn replace_all_recognizes_partly_readable_text_and_repeats_no_word() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping: resources/tesseract/tessdata/eng.traineddata missing");
        return;
    };
    let all = [
        "Readable",
        "harvest",
        "notes",
        "forgotten",
        "mountain",
        "village",
    ];
    let without_encoding = "/FirstChar 97 /LastChar 122 /Widths [556 556 500 556 556 278 556 556 \
        222 222 500 222 833 556 556 556 556 333 500 278 556 500 722 500 500 500] \
        /FontDescriptor 7 0 R";
    let symbolic = b"<< /Type /FontDescriptor /FontName /Helvetica /Flags 4 /ItalicAngle 0 \
        /Ascent 718 /Descent -207 /MissingWidth 278 /CapHeight 718 /StemV 88 /FontBBox [-166 -225 1000 931] >>";
    let damaged = |damage: &str| {
        let content = format!(
            "BT /F1 24 Tf 72 700 Td (Readable harvest notes) Tj {damage} \
             /F2 24 Tf 0 -60 Td (forgotten mountain village) Tj ET"
        );
        letters_without_unicode(content.as_bytes())
    };
    let cases = [
        (
            "no Unicode",
            letters_without_unicode(PARTLY_READABLE),
            &all[..],
        ),
        (
            "no encoding",
            page_with_two_fonts(PARTLY_READABLE, without_encoding, &[symbolic.to_vec()]),
            &all,
        ),
        ("unknown operator", damaged("BOGUS"), &all),
        ("operator without operands", damaged("12 Tj"), &all),
        ("stray bracket", damaged("] 0 0 0 rg"), &all),
        (
            // Nothing after the open string is drawn or read.
            "cut content",
            letters_without_unicode(
                b"BT /F1 24 Tf 72 700 Td (Readable harvest notes) Tj 0 -60 Td (forgotten ET",
            ),
            &all[..3],
        ),
    ];
    std::thread::scope(|scope| {
        for (cause, pdf, words) in &cases {
            let eng = eng.clone();
            scope.spawn(move || {
                let host = MemoryHost::new(vec![pdf.clone(), eng], 1);
                let options = incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false);
                let report = run(&host, &options).unwrap();
                assert!(report.errors.is_empty(), "{cause}: {report:?}");
                // The page is read, also where OCR has no word to add.
                let expected = if words.len() < all.len() {
                    OcrOutcome::NoTextRecognized
                } else {
                    OcrOutcome::Written
                };
                assert_eq!(report.outcome, expected, "{cause}: {report:?}");
                let pdf = host.output().unwrap_or_else(|| pdf.clone());
                let written = MemoryHost::new(vec![pdf], 1);
                let mut session = OcrPdfSession::open(&written).unwrap();
                let text = session.probe_page_texts(&[1]).unwrap()[&1].text.clone();
                let mut found: Vec<_> = text.split_whitespace().collect();
                found.sort_unstable();
                let mut expected = words.to_vec();
                expected.sort_unstable();
                assert_eq!(found, expected, "{cause}");
            });
        }
    });
}

#[test]
fn a_word_read_in_part_is_not_added_a_second_time() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping: resources/tesseract/tessdata/eng.traineddata missing");
        return;
    };
    // Only the capital of "Mountain" and the comma can be read.
    let pdf =
        letters_without_unicode(b"BT /F2 24 Tf 72 700 Td (Mountain village, forgotten) Tj ET");
    let host = MemoryHost::new(vec![pdf, eng], 1);
    let options = incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false);
    let report = run(&host, &options).unwrap();
    assert_eq!(report.outcome, OcrOutcome::Written, "{report:?}");
    let written = MemoryHost::new(vec![host.output().unwrap()], 1);
    let mut session = OcrPdfSession::open(&written).unwrap();
    let text = session.probe_page_texts(&[1]).unwrap()[&1].text.clone();
    assert!(!text.contains("ountain"), "{text}");
    assert_eq!(text.matches('M').count(), 1, "{text}");
    assert_eq!(text.matches("village").count(), 1, "{text}");
    assert_eq!(text.matches("forgotten").count(), 1, "{text}");
}

#[test]
fn good_incomplete_text_is_kept_with_a_warning_that_names_the_page() {
    use OcrSupersessionPolicy::{MissingOnly, ReplaceAll, ReplaceEvb};
    let select = |pdf: &[u8], policy| {
        let host = MemoryHost::new(vec![pdf.to_vec()], 1);
        run(&host, &incomplete_text_options(policy, true)).unwrap()
    };
    // One unreadable word beside good text.
    let good = letters_without_unicode(
        b"BT /F1 24 Tf 72 700 Td (Readable harvest notes of this year) Tj \
          /F2 24 Tf 0 -60 Td (village) Tj ET",
    );
    // More unreadable than readable text, and no readable text at all.
    let mostly_lost = letters_without_unicode(PARTLY_READABLE);
    let lost = letters_without_unicode(b"BT /F2 24 Tf 72 700 Td (forgotten village) Tj ET");
    for (policy, keeps_good) in [(MissingOnly, true), (ReplaceEvb, true), (ReplaceAll, false)] {
        let report = select(&good, policy);
        if keeps_good {
            // As for every page OCR leaves with a warning, the run says so.
            assert_eq!(report.outcome, OcrOutcome::Failed, "{policy:?}");
            let skipped = &report.diagnostics[0];
            assert_eq!(skipped.severity, OcrDiagnosticSeverity::Warning);
            assert_eq!(skipped.page_number, Some(1));
            assert!(
                skipped.message.starts_with("Skipped page 1: part of its"),
                "{}",
                skipped.message
            );
        } else {
            assert_eq!(report.outcome, OcrOutcome::Selected, "{policy:?}");
        }
        for pdf in [&mostly_lost, &lost] {
            assert_eq!(
                select(pdf, policy).outcome,
                OcrOutcome::Selected,
                "{policy:?}"
            );
        }
    }
}

#[test]
fn text_that_only_strict_readers_refused_counts_as_existing_text() {
    // The standard Helvetica has no width for Omega; and a table of more than
    // 4,096 ranges.
    let many = (0..42)
        .map(|_| {
            let ranges = "<41> <41> <0041>\n".repeat(100);
            format!("100 beginbfrange\n{ranges}endbfrange\n")
        })
        .collect::<String>();
    let line: &[u8] = b"BT /F2 24 Tf 72 700 Td (Readable harvest notes \x01) Tj ET";
    let no_width = "/Encoding << /BaseEncoding /WinAnsiEncoding /Differences [1 /Omega] >>";
    for pdf in [
        page_with_two_fonts(line, no_width, &[]),
        page_with_two_fonts(
            b"BT /F2 24 Tf 72 700 Td (Readable harvest notes) Tj ET",
            "/Encoding /WinAnsiEncoding /ToUnicode 7 0 R",
            &[to_unicode(&many)],
        ),
    ] {
        let host = MemoryHost::new(vec![pdf], 1);
        let mut session = OcrPdfSession::open(&host).unwrap();
        let text = session.probe_page_texts(&[1]).unwrap()[&1].clone();
        assert!(text.text.starts_with("Readable harvest notes"), "{text:?}");
        assert_eq!(text.unreadable, None);
        let options = incomplete_text_options(OcrSupersessionPolicy::MissingOnly, true);
        let report = run(&host, &options).unwrap();
        assert_eq!(report.outcome, OcrOutcome::NoPagesToProcess);
        assert_eq!(report.diagnostics[0].severity, OcrDiagnosticSeverity::Info);
    }
}
