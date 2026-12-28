use evb_engine::ocr::{
    run, OcrCheckpoint, OcrCheckpointWord, OcrDiagnostic, OcrDiagnosticCode, OcrDiagnosticSeverity,
    OcrOptions, OcrOutcome, OcrPageRange, OcrPageRequest, OcrPageSelection, OcrPreprocessingMode,
    OcrQualityProfile, OcrSupersessionPolicy,
};
use evb_native_support::job::Host;
use evb_ocr_policy::layer::{Layer, LayerBlock, LayerLine, LayerWord};
use evb_ocr_policy::Direction;
use evb_pdf_page_ops::ocr_job::OcrPdfSession;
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
        },
    )
    .unwrap();
    assert_eq!(iso_report.outcome, OcrOutcome::Written);
    assert_eq!(iso_report.recognized_pages, 1);
    assert!(iso_report.page_outcomes.contains(&(2, "unreadable".into())));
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
        finished_only: None,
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
                finished_only: None,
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
                finished_only: None,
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
    pdf_from_objects(&objects)
}

fn pdf_from_objects(objects: &[Vec<u8>]) -> Vec<u8> {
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
                finished_only: None,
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
            finished_only: None,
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
            finished_only: None,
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
    page_with_resources(content, "/Font << /F1 5 0 R /F2 6 0 R >>", second, objects)
}

fn page_with_resources(
    content: &[u8],
    resources: &str,
    second: &str,
    objects: &[Vec<u8>],
) -> Vec<u8> {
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
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << {resources} >> >>").into_bytes(),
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
        finished_only: None,
    }
}

const PARTLY_READABLE: &[u8] = b"BT /F1 24 Tf 72 700 Td (Readable harvest notes) Tj \
    /F2 24 Tf 0 -60 Td (forgotten mountain village) Tj ET";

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
fn missing_only_refuses_an_unreadable_font() {
    let pdf = page_with_resources(
        b"BT /F 12 Tf 72 720 Td (unreadable) Tj ET",
        "/Font << /F 7 0 R >>",
        "",
        &[b"<< /Type /Font /Subtype /Type3 /BaseFont /Helvetica >>".to_vec()],
    );
    assert_unsafe_text_skipped(pdf);
}

#[test]
fn missing_only_refuses_a_form_without_a_stream() {
    let pdf = page_with_resources(
        b"/Fm Do",
        "/XObject << /Fm 7 0 R >>",
        "",
        &[b"<< /Type /XObject /Subtype /Form >>".to_vec()],
    );
    assert_unsafe_text_skipped(pdf);
}

fn assert_unsafe_text_skipped(pdf: Vec<u8>) {
    let host = MemoryHost::new(vec![pdf], 1);
    let options = incomplete_text_options(OcrSupersessionPolicy::MissingOnly, true);
    let report = run(&host, &options).unwrap();
    assert_eq!(report.outcome, OcrOutcome::Failed, "{report:?}");
    assert!(report.diagnostics.iter().any(|d| d.page_number == Some(1)
        && d.code == OcrDiagnosticCode::ExistingTextSkipped
        && d.severity == OcrDiagnosticSeverity::Warning));
    assert!(host.output().is_none());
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

#[test]
fn ocr_reports_every_page_without_recognized_text_including_empty_pages() {
    let Some(eng) = read_model("eng") else {
        eprintln!("skipping: resources/tesseract/tessdata/eng.traineddata missing");
        return;
    };
    // Build a 3-page PDF:
    //  1) readable text in an unmapped font (OCR recognizes words),
    //  2) empty white page (still reported as no text — no pixel blank-page guessing),
    //  3) geometric blocks with no text (reported as no text).
    let stream = |data: &[u8]| {
        [
            format!("<< /Length {} >>\nstream\n", data.len()).as_bytes(),
            data,
            b"\nendstream",
        ]
        .concat()
    };
    let map = to_unicode("1 beginbfrange <61> <7A> <D800> endbfrange");
    let bodies: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R /Resources << /Font << /F2 9 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 7 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 8 0 R >>".to_vec(),
        stream(b"BT /F2 24 Tf 72 700 Td (Readable harvest notes) Tj ET"),
        stream(b""),
        stream(b"0.15 0.15 0.15 rg 120 300 360 220 re f 0.8 0.1 0.1 rg 140 200 320 40 re f"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 10 0 R >>".to_vec(),
        stream(&map),
    ];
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

    let options_for = |pages| OcrOptions {
        pages,
        models: vec!["eng".into()],
        render_dpi: Some(150),
        quality_profile: Some(OcrQualityProfile::Balanced),
        preprocessing_mode: Some(OcrPreprocessingMode::Off),
        page_segmentation_mode: None,
        supersession_policy: Some(OcrSupersessionPolicy::ReplaceAll),
        replace_all_acknowledged: Some(true),
        select_only: None,
        finished_only: None,
    };

    // Mixed run: page 1 recognized, both page 2 and page 3 counted and named without text.
    let host = MemoryHost::new(vec![pdf.clone(), eng.clone()], 1);
    let report = run(
        &host,
        &options_for(OcrPageSelection::All {
            page_count: Some(3),
            languages: vec!["eng".into()],
        }),
    )
    .unwrap();
    assert_eq!(report.outcome, OcrOutcome::Written, "{report:?}");
    assert_eq!(report.recognized_pages, 1, "{report:?}");
    assert_eq!(report.no_text_pages, Some(2), "{report:?}");
    let no_text_pages: Vec<Option<u32>> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == OcrDiagnosticCode::NoTextRecognized)
        .map(|d| d.page_number)
        .collect();
    assert_eq!(no_text_pages, vec![Some(2), Some(3)], "{report:?}");

    // Running OCR on only an empty page or a drawing page reports NoTextRecognized (never NoPagesToProcess).
    for page in [2u32, 3u32] {
        let single_host = MemoryHost::new(vec![pdf.clone(), eng.clone()], 1);
        let single_report = run(
            &single_host,
            &options_for(OcrPageSelection::Range {
                first_page: page,
                last_page: page,
                languages: vec!["eng".into()],
            }),
        )
        .unwrap();
        assert_eq!(
            single_report.outcome,
            OcrOutcome::NoTextRecognized,
            "page {page}: {single_report:?}"
        );
        assert_eq!(single_report.no_text_pages, Some(1), "{single_report:?}");
        assert!(
            single_report
                .diagnostics
                .iter()
                .any(|d| d.code == OcrDiagnosticCode::NoTextRecognized
                    && d.page_number == Some(page)
                    && d.severity
                        == if page == 2 {
                            OcrDiagnosticSeverity::Info
                        } else {
                            OcrDiagnosticSeverity::Warning
                        }),
            "page {page}: {single_report:?}"
        );
    }
}

#[cfg(not(any(target_family = "wasm", target_os = "android")))]
#[test]
fn ocr_search_and_selection_follow_the_print_after_reopening() {
    use evb_pdf_reader::{
        pdf_source::viewer::{ReaderQuery, ViewerSourceSession},
        viewer_text::TextOptions,
    };
    let Some(eng) = read_model("eng") else {
        return;
    };
    for degrees in [7.0_f64, -7., 100., 0., 4.] {
        let (s, c) = (-degrees).to_radians().sin_cos();
        let (x, y) = if degrees == 100. {
            (500., 720.)
        } else {
            (40., 520.)
        };
        let mut options = incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false);
        let (inputs, word) = if degrees == 4. {
            let (Some(ell), Some(grc)) = (read_model("ell"), read_model("grc")) else {
                continue;
            };
            let png =
                read_fixture("tests/fixtures/electron/greek-sublanguage/ell-registry-200ppi.png");
            let image = evb_raster_io::decode_png_gray(
                &png[..],
                evb_raster_io::DecodeLimits {
                    max_pixels: 1_000_000,
                    max_dimension: 2000,
                    max_compressed_bytes: 1_000_000,
                },
            )
            .unwrap();
            let mut content = format!(
                "q {c} {s} {} {c} {x} {y} cm 540 0 0 144 0 -144 cm BI /W 1654 /H 440 /BPC 8 /CS /G /F /AHx ID\n",
                -s
            );
            for byte in image.data() {
                write!(content, "{byte:02x}").unwrap();
            }
            content.push_str(">\nEI Q");
            options.models = vec!["ell".into(), "grc".into()];
            options.pages = OcrPageSelection::All {
                page_count: Some(1),
                languages: vec!["ell".into()],
            };
            (
                vec![letters_without_unicode(content.as_bytes()), ell, grc],
                "σελίδα",
            )
        } else {
            let content = format!(
                "BT /F2 16 Tf {c} {s} {} {c} {x} {y} Tm 32 TL \
                (the quiet archive records each measurement) Tj T* \
                (a reader can follow the numbered route) Tj T* \
                (clear pages keep every line in order) Tj T* \
                (tilted scans need accurate word boxes) Tj T* \
                (every rotated line stays readable now) Tj T* \
                (accurate coordinates survive turn and tilt) Tj ET",
                -s
            );
            (
                vec![letters_without_unicode(content.as_bytes()), eng.clone()],
                "archive",
            )
        };
        let host = MemoryHost::new(inputs, 1);
        let report = run(&host, &options).unwrap();
        assert_eq!(report.outcome, OcrOutcome::Written, "{degrees}° {report:?}");
        let pdf = host.output().unwrap();
        let mut reader =
            ViewerSourceSession::persistent_decrypting(&pdf[..], pdf.len() as u64).unwrap();
        let bytes = reader
            .execute_reader_query(
                ReaderQuery::Text {
                    page_number: 1,
                    options: TextOptions {
                        omit_unmapped_text: true,
                        include_char_metrics: true,
                        ..TextOptions::default()
                    },
                },
                Some(""),
            )
            .unwrap();
        let text: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let items = text["content"]["items"].as_array().unwrap();
        let item = items
            .iter()
            .find(|item| {
                let value = item["str"].as_str().unwrap_or_default();
                evb_pdf_search::match_page_window(value, word, false, true, false, 1, None)
                    .unwrap()
                    .match_count
                    == 1
            })
            .unwrap_or_else(|| panic!("missing {word} at {degrees}°"));
        let [a, b, _, _, left, bottom]: [f64; 6] =
            serde_json::from_value(item["transform"].clone()).unwrap();
        let width = item["width"].as_f64().unwrap();
        let along = (left - x) * c + (bottom - y) * s;
        let across = (bottom - y) * c - (left - x) * s;
        assert!(
            (b.atan2(a).to_degrees() + degrees).abs() < 1.,
            "{degrees}° {item}"
        );
        // The Greek second word spans x=215..313 on the 1654 px scan.
        // The English positions use the printed 16 pt Helvetica advances.
        let (start, end, baseline) = if degrees == 4. {
            (70., 102., -32.)
        } else {
            (66., 117., 0.)
        };
        assert!(
            (along - start).abs() < 5.
                && (along + width - end).abs() < 6.
                && (across - baseline).abs() < 4.,
            "{degrees}° {item} along={along} across={across}"
        );
        if degrees == 0. {
            let checkpoint: OcrCheckpoint =
                serde_json::from_slice(&host.scratch_bytes("page-1.json").unwrap()).unwrap();
            assert_eq!(checkpoint.layer.unwrap().preprocess_inverse, None);
        }
    }
}

fn saved_layer(page_number: u32, text: &str) -> Vec<u8> {
    let page = OcrCheckpoint {
        version: 1,
        recognizer: evb_ocr::REVISION,
        page_number,
        layer: Some(sample_layer(text)),
        text: text.into(),
        words: vec![],
        mean_confidence: None,
        diagnostics: vec![],
    };
    serde_json::to_vec(&page).unwrap()
}

#[test]
fn stopped_reader_and_finished_writer_use_the_same_engine_checkpoint() {
    use evb_engine::Control;
    use serde_json::json;

    let root = std::env::temp_dir().join(format!("evb-ocr-keep-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let scratch = root.join("work");
    let source = root.join("scan.pdf");
    let scan = read_fixture("tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf");
    fs::write(&source, &scan).unwrap();
    let model = root.join("eng.traineddata");
    fs::write(&model, b"model A").unwrap();
    let mut request = json!({
        "inputs": [source, model], "scratch": scratch,
        "job": {"kind": "ocr", "options": {
            "pages": {"kind": "all", "pageCount": 2, "languages": ["eng"]},
            "models": ["eng"]
        }}
    });

    // Seed one saved layer when the real reader opens its directory. Stop
    // after it restores that page, before recognition needs a trained model.
    let control = Control::default();
    let seeded = Cell::new(false);
    let reader =
        evb_engine::run_with_progress(&serde_json::to_vec(&request).unwrap(), &control, &|event| {
            let evb_engine::Event::Progress {
                completed,
                total,
                phase,
                ..
            } = event
            else {
                unreachable!()
            };
            assert_eq!(total, 2);
            if !seeded.replace(true) {
                let dir = fs::read_dir(&scratch)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                fs::write(dir.join("page-2.json"), saved_layer(2, "FinishedPageTwo")).unwrap();
            }
            if completed == 1 {
                assert_eq!(phase, Some("ocr-words"));
                control.cancel();
            }
        });
    let reader = serde_json::to_value(reader).unwrap();
    assert_eq!(reader["code"], "cancelled", "{reader}");

    request["job"]["options"]["finishedOnly"] = json!(true);
    let write = || {
        serde_json::to_value(evb_engine::run(
            &serde_json::to_vec(&request).unwrap(),
            &Control::default(),
            &|_, _| {},
        ))
        .unwrap()
    };
    let written = write();
    let result = &written["result"];
    assert_eq!(result["report"]["recognizedPages"], 1, "{written}");
    assert_eq!(
        result["report"]["pageOutcomes"],
        json!([[1, "untouched"], [2, "added"]])
    );
    let output = fs::read(scratch.join(result["output"].as_str().unwrap())).unwrap();
    let host = MemoryHost::new(vec![output], 1);
    let mut pdf = OcrPdfSession::open(&host).unwrap();
    let texts = pdf.probe_page_texts(&[1, 2]).unwrap();
    assert!(texts[&2].text.contains("FinishedPageTwo"));

    // Neither a different model of the same size nor a changed document
    // can claim the layer. A refusal leaves it available for a retry.
    fs::write(&model, b"model B").unwrap();
    assert_eq!(write()["type"], "error");
    fs::write(&model, b"model A").unwrap();
    fs::write(&source, [&scan[..], b"\n"].concat()).unwrap();
    assert_eq!(write()["type"], "error");
    fs::write(&source, scan).unwrap();
    let slot = fs::read_dir(&scratch)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(slot.join("page-2.json"), b"truncated").unwrap();
    assert_eq!(write()["type"], "error");
    fs::write(slot.join("page-2.json"), saved_layer(2, "FinishedPageTwo")).unwrap();
    assert_eq!(write()["result"]["report"]["recognizedPages"], 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn replacing_the_same_500_pages_after_stop_leaves_each_word_once() {
    let mut kids = String::new();
    for id in 3..=502 {
        write!(kids, "{id} 0 R ").unwrap();
    }
    let mut objects = vec![
        b"<</Type/Catalog/Pages 2 0 R>>".to_vec(),
        format!("<</Type/Pages/Count 500/Kids[{kids}]>>").into_bytes(),
    ];
    objects.resize(
        502,
        b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 500 700]/Resources<<>>/Contents 503 0 R>>"
            .to_vec(),
    );
    objects.push(b"<</Length 0>>stream\n\nendstream".to_vec());
    let mut book = pdf_from_objects(&objects);
    let pages: Vec<u32> = (1..=500).collect();
    for (first, last) in [(1, 400), (1, 500)] {
        let host = MemoryHost::new(vec![book], 1);
        for number in first..=last {
            host.set_scratch(
                &format!("page-{number}.json"),
                saved_layer(number, &format!("Page{number}")),
            );
        }
        let options = OcrOptions {
            pages: OcrPageSelection::Range {
                first_page: first,
                last_page: 500,
                languages: vec!["eng".into()],
            },
            models: vec![],
            finished_only: (last == 400).then_some(true),
            ..incomplete_text_options(OcrSupersessionPolicy::ReplaceAll, false)
        };
        let report = run(&host, &options).unwrap();
        assert_eq!(report.recognized_pages, last - first + 1);
        assert_eq!(
            report.page_outcomes,
            pages
                .iter()
                .map(|&n| (
                    n,
                    String::from(if n <= last { "added" } else { "untouched" })
                ))
                .collect::<Vec<_>>()
        );
        assert_eq!(report.no_text_pages, None);
        book = host.output().unwrap();
        let check = MemoryHost::new(vec![book.clone()], 1);
        let mut pdf = OcrPdfSession::open(&check).unwrap();
        let texts = pdf.probe_page_texts(&pages).unwrap();
        for &number in &pages {
            let expected = if number <= last {
                format!("Page{number}")
            } else {
                String::new()
            };
            assert_eq!(texts[&number].text.trim(), expected, "page {number}");
        }
    }
}
