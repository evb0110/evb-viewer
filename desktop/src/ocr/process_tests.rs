//! OCR against the real engine, without a window (section 11.1 items 4 and 5). Run with evb-engine
//! beside the test executable, `EVB_OCR_CHECK_DIR` naming a fresh folder holding `scanned.pdf` (an
//! image-only page reading "Hello World / English Test 123") and `EVB_NEXT_STORE_DIR` a fresh
//! absolute store folder. Models download into `EVB_OCR_CHECK_DIR/tessdata` on first use.
use super::{
    chooser::{Pages, Settings},
    models::Models,
    run::{self, Event, Finish, Phase, Request},
};
use crate::{jobs, pilot_edit::PilotEdit, store::Store};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, OnceLock, mpsc},
    time::Duration,
};

struct Check {
    root: PathBuf,
    source: PathBuf,
    original: Vec<u8>,
    store: Store,
    models: Models,
}

fn check(name: &str) -> Check {
    check_of(name, "scanned.pdf")
}

fn check_of(name: &str, fixture: &str) -> Check {
    let root = PathBuf::from(env::var_os("EVB_OCR_CHECK_DIR").unwrap());
    let fixture = root.join(fixture);
    let source = root.join(format!("doc-{name}.pdf"));
    fs::copy(&fixture, &source).unwrap();
    let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
    let store = Store::open(&stores.join(name)).unwrap();
    Check {
        original: fs::read(&source).unwrap(),
        models: Models::new(root.join("tessdata")),
        root,
        source,
        store,
    }
}

fn text_of(pdf: &Path) -> String {
    let out = Command::new("pdftotext")
        .arg(pdf)
        .arg("-")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Runs OCR of every page; `on` sees each phase on the run's thread and may stop it.
fn recognize(
    check: &Check,
    edits: &PilotEdit,
    on: impl Fn(&Phase, &run::Handle) + Send + 'static,
) -> (Finish, run::Handle) {
    recognize_with(check, edits, Settings::default(), 1, on)
}

fn recognize_with(
    check: &Check,
    edits: &PilotEdit,
    settings: Settings,
    pages: u32,
    on: impl Fn(&Phase, &run::Handle) + Send + 'static,
) -> (Finish, run::Handle) {
    let basis = edits.ocr_basis().unwrap();
    let handle: Arc<OnceLock<run::Handle>> = Arc::default();
    let seen = handle.clone();
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let started = run::start(
        Request {
            mode: run::Mode::Read,
            input: basis.input.clone(),
            pages: Pages::All { count: pages },
            settings,
            owner: 7,
        },
        check.models.clone(),
        jobs::app().unwrap(),
        move |event| match event {
            Event::Phase(phase) => {
                if let Some(handle) = seen.get() {
                    on(&phase, handle);
                }
            }
            Event::Finished(finish) => {
                let _ = tx.lock().unwrap().send(finish);
            }
        },
    )
    .unwrap();
    let _ = handle.set(started.clone());
    (rx.recv_timeout(Duration::from_secs(300)).unwrap(), started)
}

fn unchanged(check: &Check, edits: &PilotEdit) {
    assert_eq!(
        fs::read(&check.source).unwrap(),
        check.original,
        "the original is untouched"
    );
    assert!(!edits.dirty(), "nothing was claimed");
    assert!(
        edits.working().is_none(),
        "no working revision was published"
    );
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_OCR_CHECK_DIR"]
fn a_validated_result_becomes_the_working_revision_and_saves() {
    let check = check("adopt");
    let revision = crate::engine::file_revision(&check.source).unwrap();
    let mut edits = PilotEdit::new(check.source.clone(), Some(check.store.clone()));
    let basis = edits.ocr_basis().unwrap();
    let (finish, _) = recognize(&check, &edits, |_, _| {});
    let Finish::Written(candidate, outline) = finish else {
        panic!("OCR wrote nothing");
    };
    assert!(outline.errors.is_empty(), "{:?}", outline.errors);
    let adopted = edits
        .adopt_ocr(
            &basis,
            &revision,
            candidate.path(),
            &Default::default(),
            &|| false,
        )
        .unwrap();
    drop(candidate);
    edits.ocr_adopted(adopted);
    assert!(edits.dirty());
    let working = edits
        .working()
        .expect("the searchable copy is the working revision");
    let read = text_of(&working.path);
    assert!(read.contains("Hello") && read.contains("123"), "{read}");
    drop(working);
    assert_eq!(
        fs::read(&check.source).unwrap(),
        check.original,
        "the original waits for Save"
    );
    // A12: Undo returns to the bytes as opened, Redo to the searchable copy; nothing is copied.
    assert!(edits.undo());
    assert!(!edits.dirty(), "the bytes are the destination's again");
    assert!(edits.working().is_none());
    assert!(edits.redo());
    assert!(edits.dirty());
    let again = text_of(&edits.working().unwrap().path);
    assert!(again.contains("Hello"), "{again}");
    // Save publishes the searchable copy; an independent reader finds its text in the file.
    let letter = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    edits.save(None, &revision, &[letter]).unwrap();
    assert!(!edits.dirty());
    let saved = text_of(&check.source);
    assert!(
        saved.contains("Hello") && saved.contains("World"),
        "{saved}"
    );
    fs::copy(&check.source, check.root.join("adopt-saved.pdf")).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_OCR_CHECK_DIR"]
fn a_stop_at_each_point_publishes_nothing() {
    // Model load: the run stops while it reads or fetches its models.
    let models_check = check("stop-models");
    let edits = PilotEdit::new(
        models_check.source.clone(),
        Some(models_check.store.clone()),
    );
    let (finish, _) = recognize(&models_check, &edits, |phase, handle| {
        if matches!(phase, Phase::Models(_)) {
            handle.cancel();
        }
    });
    assert!(matches!(finish, Finish::Cancelled));
    unchanged(&models_check, &edits);

    // Page processing: the engine is stopped while it recognizes.
    let pages = check("stop-pages");
    let edits = PilotEdit::new(pages.source.clone(), Some(pages.store.clone()));
    let (finish, _) = recognize(&pages, &edits, |phase, handle| {
        if matches!(phase, Phase::Processing { .. }) {
            handle.cancel();
        }
    });
    assert!(matches!(finish, Finish::Cancelled));
    unchanged(&pages, &edits);
    assert_eq!(jobs::app().unwrap().running(), 0, "no engine is left");

    // Candidate validation: the copy was written but is never offered.
    let validation = check("stop-validation");
    let edits = PilotEdit::new(validation.source.clone(), Some(validation.store.clone()));
    let (finish, _) = recognize(&validation, &edits, |phase, handle| {
        if *phase == Phase::Validating {
            handle.cancel();
        }
    });
    assert!(matches!(finish, Finish::Cancelled));
    unchanged(&validation, &edits);

    // Adoption: a stop that arrives before the commit leaves the document as it was.
    let adoption = check("stop-adoption");
    let revision = crate::engine::file_revision(&adoption.source).unwrap();
    let edits = PilotEdit::new(adoption.source.clone(), Some(adoption.store.clone()));
    let basis = edits.ocr_basis().unwrap();
    let (finish, _) = recognize(&adoption, &edits, |_, _| {});
    let Finish::Written(candidate, _) = finish else {
        panic!("OCR wrote nothing");
    };
    let refused = edits
        .adopt_ocr(
            &basis,
            &revision,
            candidate.path(),
            &Default::default(),
            &|| true,
        )
        .unwrap_err();
    assert_eq!(refused.code, "cancelled");
    unchanged(&adoption, &edits);
}

/// `long.pdf` is a scan of several pages. A stop after the first finished one keeps what is read, and
/// the pages it names are then read into the same document.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_OCR_CHECK_DIR"]
fn a_kept_stop_adds_the_finished_pages_and_the_rest_follows() {
    let check = check_of("stop-keeps", "long.pdf");
    let revision = crate::engine::file_revision(&check.source).unwrap();
    let count = crate::engine::read_page_sizes_cancellable(&check.source, &|| false)
        .unwrap()
        .page_count;
    let mut edits = PilotEdit::new(check.source.clone(), Some(check.store.clone()));
    let mut basis = edits.ocr_basis().unwrap();
    let (finish, stopped) = recognize_with(
        &check,
        &edits,
        Settings::default(),
        count,
        |phase, handle| {
            if matches!(
                phase,
                Phase::Processing {
                    has_words: true,
                    ..
                }
            ) {
                handle.keep();
            }
        },
    );
    let Finish::Written(candidate, outline) = finish else {
        panic!("the finished pages are gone: {}", describe(&finish));
    };
    assert!(
        outline.read > 0 && !outline.unread.is_empty(),
        "{outline:?}"
    );
    assert_eq!(outline.read + outline.unread.len() as u32, count);
    for page in 1..=count {
        let has_text = !page_text(candidate.path(), page).is_empty();
        assert_eq!(has_text, !outline.unread.contains(&page), "page {page}");
    }
    let adopt = |edits: &mut PilotEdit, basis: &_, candidate: &run::Candidate| {
        let adopted = edits
            .adopt_ocr(
                basis,
                &revision,
                candidate.path(),
                &Default::default(),
                &|| false,
            )
            .unwrap();
        edits.ocr_adopted(adopted);
    };
    adopt(&mut edits, &basis, &candidate);
    assert!(edits.dirty());
    assert_eq!(fs::read(&check.source).unwrap(), check.original);

    basis = edits.ocr_basis().unwrap();
    let (tx, rx) = mpsc::channel();
    run::start(
        Request {
            mode: run::Mode::Continue(stopped.models.get().unwrap().clone()),
            input: basis.input.clone(),
            pages: Pages::of(&outline.unread),
            settings: Settings::default(),
            owner: 7,
        },
        check.models.clone(),
        jobs::app().unwrap(),
        move |event| {
            if let Event::Finished(finish) = event {
                let _ = tx.send(finish);
            }
        },
    )
    .unwrap();
    let Finish::Written(candidate, rest) = rx.recv_timeout(Duration::from_secs(300)).unwrap()
    else {
        panic!("the rest was not read");
    };
    assert_eq!(rest.read as usize, outline.unread.len());
    adopt(&mut edits, &basis, &candidate);
    for page in 1..=count {
        let text = page_text(&edits.working().unwrap().path, page);
        assert!(!text.is_empty(), "page {page}");
    }
    assert!(edits.undo() && edits.undo());
    assert!(!edits.dirty(), "each run is one step");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_OCR_CHECK_DIR"]
fn a_result_for_bytes_that_changed_is_refused() {
    let check = check("stale");
    let revision = crate::engine::file_revision(&check.source).unwrap();
    let mut edits = PilotEdit::new(check.source.clone(), Some(check.store.clone()));
    let basis = edits.ocr_basis().unwrap();
    let (finish, _) = recognize(&check, &edits, |_, _| {});
    let Finish::Written(candidate, _) = finish else {
        panic!("OCR wrote nothing");
    };
    // A first result lands, so the second one's bytes are no longer current.
    let adopted = edits
        .adopt_ocr(
            &basis,
            &revision,
            candidate.path(),
            &Default::default(),
            &|| false,
        )
        .unwrap();
    edits.ocr_adopted(adopted);
    let current = edits.working().unwrap().path.clone();
    let before = fs::read(&current).unwrap();
    let refused = edits
        .adopt_ocr(
            &basis,
            &revision,
            candidate.path(),
            &Default::default(),
            &|| false,
        )
        .unwrap_err();
    assert_eq!(refused.code, "revision");
    assert_eq!(
        fs::read(edits.working().unwrap().path.clone()).unwrap(),
        before
    );
    // A file changed by another program before the first commit is refused the same way.
    let external = check_external();
    assert_eq!(external, "revision");
}

fn check_external() -> String {
    let check = check("external");
    let revision = crate::engine::file_revision(&check.source).unwrap();
    let edits = PilotEdit::new(check.source.clone(), Some(check.store.clone()));
    let basis = edits.ocr_basis().unwrap();
    let (finish, _) = recognize(&check, &edits, |_, _| {});
    let Finish::Written(candidate, _) = finish else {
        panic!("OCR wrote nothing");
    };
    let mut bytes = fs::read(&check.source).unwrap();
    bytes.extend_from_slice(b"\n% another program\n");
    fs::write(&check.source, &bytes).unwrap();
    let code = edits
        .adopt_ocr(
            &basis,
            &revision,
            candidate.path(),
            &Default::default(),
            &|| false,
        )
        .unwrap_err()
        .code;
    assert_eq!(
        fs::read(&check.source).unwrap(),
        bytes,
        "the other program's bytes stay"
    );
    assert!(edits.working().is_none());
    code
}

fn describe(finish: &Finish) -> String {
    match finish {
        Finish::Written(..) => "written".into(),
        Finish::NothingToDo(outline) => format!("nothing to do {outline:?}"),
        Finish::Failed { code, outline } => format!("failed {code} {outline:?}"),
        Finish::Cancelled => "cancelled".into(),
    }
}

fn page_text(pdf: &Path, page: u32) -> String {
    let out = Command::new("pdftotext")
        .args(["-f", &page.to_string(), "-l", &page.to_string()])
        .arg(pdf)
        .arg("-")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Section 11.1: each policy against a usable current EVB layer, and born-digital text kept.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_OCR_CHECK_DIR"]
fn policies_follow_the_existing_text() {
    use crate::ocr::chooser::Policy;
    // A first run gives the Chapter / Alpha / Bravo page a current EVB layer.
    let check = check_of("policy", "chapter.pdf");
    let revision = crate::engine::file_revision(&check.source).unwrap();
    let mut edits = PilotEdit::new(check.source.clone(), Some(check.store.clone()));
    let basis = edits.ocr_basis().unwrap();
    let Finish::Written(candidate, _) = recognize(&check, &edits, |_, _| {}).0 else {
        panic!("OCR wrote nothing");
    };
    let adopted = edits
        .adopt_ocr(
            &basis,
            &revision,
            candidate.path(),
            &Default::default(),
            &|| false,
        )
        .unwrap();
    drop(candidate);
    edits.ocr_adopted(adopted);
    let layered = page_text(&edits.working().unwrap().path, 1);
    assert!(
        layered.contains("Chapter") && layered.contains("Bravo"),
        "{layered}"
    );
    let with = |policy| Settings {
        policy,
        ..Settings::default()
    };
    // Missing-only keeps a usable layer: nothing to do.
    let (finish, _) = recognize_with(&check, &edits, with(Policy::MissingOnly), 1, |_, _| {});
    let Finish::NothingToDo(outline) = finish else {
        panic!("missing-only processed a page with a usable EVB layer");
    };
    assert_eq!(outline.kept_pages(), 1);
    // Replace-EVB reads the page again.
    let (finish, _) = recognize_with(&check, &edits, with(Policy::ReplaceEvb), 1, |_, _| {});
    let Finish::Written(candidate, _) = finish else {
        panic!("replace-evb skipped the EVB layer: {}", describe(&finish));
    };
    let again = page_text(candidate.path(), 1);
    assert!(again.contains("Alpha"), "{again}");
    assert_eq!(
        again.matches("Alpha").count(),
        1,
        "one layer, not two: {again}"
    );
    // Replace-all without its acknowledgement is refused by the engine.
    let mut unacknowledged = crate::ocr::run::engine_options(
        &Pages::All { count: 1 },
        &with(Policy::ReplaceAll),
        &[],
        true,
    );
    unacknowledged["options"]
        .as_object_mut()
        .unwrap()
        .remove("replaceAllAcknowledged");
    let scratch = crate::engine::Scratch::create().unwrap();
    let input = edits.working().unwrap().path.clone();
    assert!(crate::engine::run(&[&input], &scratch, unacknowledged).is_err());

    // A mixed book: the scan gains text, the born-digital page keeps its own.
    let mixed = check_of("mixed", "mixed.pdf");
    let edits = PilotEdit::new(mixed.source.clone(), Some(mixed.store.clone()));
    let (finish, _) = recognize_with(&mixed, &edits, Settings::default(), 2, |_, _| {});
    let Finish::Written(candidate, outline) = finish else {
        panic!("OCR wrote nothing: {}", describe(&finish));
    };
    assert_eq!(page_text(candidate.path(), 1), "Born digital preface text");
    assert!(page_text(candidate.path(), 2).contains("Page number 2"));
    assert_eq!(outline.kept_pages(), 1, "{outline:?}");
}

/// A25: the review reads an OCR page with its layout, and a word correction becomes one undoable revision.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_OCR_CHECK_DIR"]
fn review_corrections_apply_to_the_layer_and_undo() {
    use crate::ocr::{
        catalog::{Read, read_page},
        review::{Choice, Draft, correction},
    };
    let check = check("review");
    let revision = crate::engine::file_revision(&check.source).unwrap();
    let mut edits = PilotEdit::new(check.source.clone(), Some(check.store.clone()));
    let basis = edits.ocr_basis().unwrap();
    let Finish::Written(candidate, _) = recognize(&check, &edits, |_, _| {}).0 else {
        panic!("OCR wrote nothing");
    };
    let adopted = edits
        .adopt_ocr(
            &basis,
            &revision,
            candidate.path(),
            &Default::default(),
            &|| false,
        )
        .unwrap();
    drop(candidate);
    edits.ocr_adopted(adopted);
    let working = edits.working().unwrap().path.clone();
    let Read::Page(page) = read_page(&working, 1).unwrap() else {
        panic!("the OCR page reads as text");
    };
    assert!(page.layout.is_some(), "an EVB layer has a layout");
    assert!(page.text.contains("Hello World"), "{}", page.text);
    let mut draft = Draft::new(&page);
    let index = draft
        .paragraphs
        .iter()
        .position(|p| p.source.contains("Hello"))
        .unwrap();
    let corrected = draft.paragraphs[index].source.replace("Hello", "Hallo");
    draft.edit(index, corrected, Choice::Auto);
    let words = correction(&page, &draft.paragraphs).expect("a word-for-word edit");
    let basis = edits.ocr_basis().unwrap();
    let applied = edits
        .correct_ocr(&basis, &revision, &words, &Default::default())
        .unwrap();
    edits.ocr_adopted(applied);
    let after = edits.working().unwrap().path.clone();
    let read = text_of(&after);
    assert!(
        read.contains("Hallo World") && !read.contains("Hello"),
        "{read}"
    );
    let Read::Page(again) = read_page(&after, 1).unwrap() else {
        panic!("the corrected page reads as text");
    };
    assert_ne!(again.digest, page.digest);
    // Undo returns to the OCR result as recognized.
    assert!(edits.undo());
    let back = text_of(&edits.working().unwrap().path);
    assert!(back.contains("Hello World"), "{back}");
}

/// Writes `layer` (an `OcrStructuredPageLayer`) onto page 1 of `pdf` with the engine's `ocrTextLayer`.
pub(crate) fn with_layer(pdf: &Path, layer: &serde_json::Value, out: &Path) {
    let dir = out.parent().unwrap();
    let json = dir.join(format!(
        "{}.layer.json",
        out.file_stem().unwrap().to_string_lossy()
    ));
    fs::write(&json, layer.to_string()).unwrap();
    let scratch = crate::engine::Scratch::create().unwrap();
    let result = crate::engine::run(
        &[pdf, &json],
        &scratch,
        serde_json::json!({"kind": "pdf-operation", "options": {"operation": "ocrTextLayer",
            "payload": {"pages": [{"pageNumber": 1, "source": 0}]}}}),
    )
    .unwrap();
    fs::copy(result.output.unwrap(), out).unwrap();
    fs::remove_file(json).unwrap();
}

fn word(text: &str, bbox: [f64; 4], direction: &str) -> serde_json::Value {
    serde_json::json!({"text": text, "bbox": bbox, "direction": direction, "spaceAfter": false})
}

fn line_of(words: Vec<serde_json::Value>, bbox: [f64; 4], direction: &str) -> serde_json::Value {
    serde_json::json!({"bbox": bbox, "direction": direction, "words": words})
}

fn docx_request(input: &Path) -> crate::output::docx::Request {
    let root = input.parent().unwrap();
    crate::output::docx::Request {
        source: crate::output::Source {
            grant: crate::application::grant::Grant::acquire(input.to_owned()).unwrap(),
            destination: input.to_owned(),
            lease: None,
            edits: None,
            components: None,
            total: 1,
            owner: 5,
            store: Store::open(&root.join("docx-store")).unwrap(),
        },
        pages: None,
        reviewed: Default::default(),
        fallback_rtl: false,
    }
}

fn export_docx(input: &Path, out: &Path) -> (crate::output::docx::Outcome, Option<String>) {
    let request = docx_request(input);
    let chosen = request.choose(out, &Default::default()).unwrap();
    let outcome = request
        .run(
            chosen,
            &jobs::Stop::default(),
            &Default::default(),
            &|_, _| {},
        )
        .unwrap();
    let xml = out.exists().then(|| {
        let bytes = fs::read(out).unwrap();
        crate::ocr::docx::tests::unzip(&bytes)
            .into_iter()
            .find(|(name, _)| name == "word/document.xml")
            .unwrap()
            .1
    });
    (outcome, xml)
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn docx_exports_readable_text_but_names_incomplete_page() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("mixed.pdf");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/electron/interop/print-semitic/reference.pdf"),
        &input,
    )
    .unwrap();
    let (outcome, xml) = export_docx(&input, &dir.path().join("mixed.docx"));
    assert_eq!(
        outcome,
        crate::output::docx::Outcome::Saved {
            unavailable: vec![1]
        }
    );
    assert!(xml.unwrap().contains("ABC"));
}

/// Section 11.1, the required R15 counterexample: identical pixels and words, a structure only one
/// layer stores, and DOCX from the read-back of each.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_OCR_CHECK_DIR"]
fn r15_structure_reaches_docx_only_from_a_structured_layer() {
    let root = PathBuf::from(env::var_os("EVB_OCR_CHECK_DIR").unwrap());
    let raster = root.join("r15.pdf");
    // 540 × 700 pt at 300 dpi: Chapter at (70, 120), A at (70, 220) and B at (300, 220), 34 pt type.
    let s = 300.0 / 72.0;
    let chapter = [70.0 * s, 86.0 * s, 210.0 * s, 128.0 * s];
    let a = [70.0 * s, 186.0 * s, 95.0 * s, 228.0 * s];
    let b = [300.0 * s, 186.0 * s, 325.0 * s, 228.0 * s];
    let lines = [
        line_of(vec![word("Chapter", chapter, "ltr")], chapter, "ltr"),
        line_of(vec![word("A", a, "ltr")], a, "ltr"),
        line_of(vec![word("B", b, "ltr")], b, "ltr"),
    ];
    let size = (540.0 * s, 700.0 * s);
    let body = serde_json::json!({"rasterWidthPx": size.0, "rasterHeightPx": size.1, "blocks": [
        {"lines": [lines[0]]}, {"lines": [lines[1]]}, {"lines": [lines[2]]},
    ]});
    let structured = serde_json::json!({"rasterWidthPx": size.0, "rasterHeightPx": size.1, "blocks": [
        {"role": "heading", "headingLevel": 1, "lines": [lines[0]]},
        {"role": "table", "tableCell": {"tableId": 0, "row": 0, "col": 0}, "lines": [lines[1]]},
        {"role": "table", "tableCell": {"tableId": 0, "row": 0, "col": 1}, "lines": [lines[2]]},
    ]});
    let plain_pdf = root.join("r15-body.pdf");
    let tagged_pdf = root.join("r15-structured.pdf");
    with_layer(&raster, &body, &plain_pdf);
    with_layer(&raster, &structured, &tagged_pdf);
    // The control without OCR has no text to export.
    let (control, _) = export_docx(&raster, &root.join("r15-control.docx"));
    assert_eq!(control, crate::output::docx::Outcome::NoText);
    assert!(!root.join("r15-control.docx").exists());
    // Identical pages and identical plain text, read by independent readers.
    let render = |pdf: &Path| {
        let out = Command::new("pdftoppm")
            .args(["-r", "72", "-f", "1", "-l", "1"])
            .arg(pdf)
            .output()
            .unwrap();
        assert!(out.status.success());
        out.stdout
    };
    assert_eq!(
        render(&plain_pdf),
        render(&tagged_pdf),
        "visually identical pages"
    );
    let plain_text = text_of(&plain_pdf);
    assert_eq!(plain_text, text_of(&tagged_pdf));
    assert!(plain_text.contains("Chapter") && plain_text.contains('A') && plain_text.contains('B'));
    // Only the structured layer's DOCX has a level-1 heading, one table and two cells.
    let (_, plain) = export_docx(&plain_pdf, &root.join("r15-body.docx"));
    let (_, tagged) = export_docx(&tagged_pdf, &root.join("r15-structured.docx"));
    let (plain, tagged) = (plain.unwrap(), tagged.unwrap());
    let count = |xml: &str, needle: &str| xml.matches(needle).count();
    assert_eq!(
        count(&tagged, "<w:pStyle w:val=\"Heading1\"/>"),
        1,
        "{tagged}"
    );
    assert_eq!(count(&tagged, "<w:tbl>"), 1, "{tagged}");
    assert_eq!(count(&tagged, "<w:tc>"), 2, "{tagged}");
    assert_eq!(count(&plain, "Heading"), 0, "{plain}");
    assert_eq!(count(&plain, "<w:tbl>"), 0, "{plain}");
    for word in ["Chapter", ">A<", ">B<"] {
        assert!(plain.contains(word) && tagged.contains(word), "{word}");
    }
}

/// A05: two columns and mixed right-to-left text in a real package, and a stop before publication.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_OCR_CHECK_DIR"]
fn a05_exports_columns_and_right_to_left_and_a_stop_publishes_nothing() {
    use crate::output::docx::Outcome;
    let root = PathBuf::from(env::var_os("EVB_OCR_CHECK_DIR").unwrap());
    let s = 300.0 / 72.0;
    let column = |left: f64, texts: &[&str], direction: &str| -> serde_json::Value {
        let lines: Vec<serde_json::Value> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let top = (100.0 + 20.0 * i as f64) * s;
                let count = text.split(' ').count();
                let words: Vec<serde_json::Value> = text
                    .split(' ')
                    .enumerate()
                    .map(|(j, w)| {
                        let x = (left + 45.0 * j as f64) * s;
                        let mut w = word(w, [x, top, x + 40.0 * s, top + 14.0 * s], direction);
                        w["spaceAfter"] = serde_json::json!(j + 1 < count);
                        w
                    })
                    .collect();
                line_of(
                    words,
                    [left * s, top, (left + 230.0) * s, top + 14.0 * s],
                    direction,
                )
            })
            .collect();
        serde_json::json!({"lines": lines})
    };
    let layer = serde_json::json!({"rasterWidthPx": 612.0 * s, "rasterHeightPx": 792.0 * s, "blocks": [
        column(60.0, &["The left column", "of English text", "with ABC-123 codes"], "ltr"),
        column(330.0, &["שלום עולם", "טקסט בעברית", "עם 42 מספרים"], "rtl"),
    ]});
    let pdf = root.join("a05.pdf");
    with_layer(&root.join("blank.pdf"), &layer, &pdf);
    let docx = root.join("a05.docx");
    let _ = fs::remove_file(&docx);
    let (outcome, xml) = export_docx(&pdf, &docx);
    assert_eq!(
        outcome,
        Outcome::Saved {
            unavailable: vec![]
        }
    );
    let xml = xml.unwrap();
    assert_eq!(
        xml.matches("<w:tbl>").count(),
        1,
        "the columns sit side by side: {xml}"
    );
    assert!(
        xml.contains("<w:bidi/>") && xml.contains("<w:rtl/>"),
        "right-to-left paragraphs: {xml}"
    );
    assert!(
        xml.contains("שלום עולם") && xml.contains("The left column"),
        "{xml}"
    );
    // An independent ZIP reader accepts the package.
    let test = Command::new("unzip")
        .arg("-tq")
        .arg(&docx)
        .output()
        .unwrap();
    assert!(
        test.status.success(),
        "{}",
        String::from_utf8_lossy(&test.stdout)
    );
    // A stop before publication leaves no file and no private copy.
    let stopped = root.join("a05-stopped.docx");
    let stop = jobs::Stop::default();
    let request = docx_request(&pdf);
    let chosen = request.choose(&stopped, &Default::default()).unwrap();
    let outcome = request
        .run(chosen, &stop, &Default::default(), &|_, _| stop.stop())
        .unwrap();
    assert_eq!(outcome, Outcome::Cancelled);
    assert!(!stopped.exists());
    let leftovers: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

fn minimal_blank_pdf(width: u32, height: u32) -> Vec<u8> {
    let objects = [
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_owned(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_owned(),
        format!(
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents 4 0 R >>\nendobj\n"
        ),
        "4 0 obj\n<< /Length 0 >>\nstream\n\nendstream\nendobj\n".to_owned(),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = vec![0usize];
    for object in &objects {
        offsets.push(pdf.len());
        pdf.push_str(object);
    }
    let xref = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()));
    for offset in &offsets[1..] {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        offsets.len()
    ));
    pdf.into_bytes()
}

fn pdftotext_word_positions(pdf: &Path) -> Vec<(f64, String)> {
    let out = Command::new("pdftotext")
        .args(["-bbox"])
        .arg(pdf)
        .arg("-")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "pdftotext -bbox failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let html = String::from_utf8_lossy(&out.stdout);
    let mut words = Vec::new();
    let mut rest: &str = &html;
    while let Some(start) = rest.find("<word ") {
        rest = &rest[start + 6..];
        let Some(tag_end) = rest.find('>') else {
            break;
        };
        let attrs = &rest[..tag_end];
        rest = &rest[tag_end + 1..];
        let Some(close) = rest.find("</word>") else {
            break;
        };
        let text = rest[..close].to_owned();
        rest = &rest[close + 7..];
        let x_min = attrs
            .split_whitespace()
            .find_map(|part| part.strip_prefix("xMin=\"")?.strip_suffix('"'))
            .unwrap()
            .parse::<f64>()
            .unwrap();
        words.push((x_min, text));
    }
    words
}

fn apply_review_correction(pdf: &Path, correction: &serde_json::Value, out: &Path) {
    let scratch = crate::engine::Scratch::create().unwrap();
    let result = crate::engine::run(
        &[pdf],
        &scratch,
        serde_json::json!({
            "kind": "pdf-operation",
            "options": {
                "operation": "saveMutations",
                "payload": {"ocrCorrection": correction}
            }
        }),
    )
    .unwrap();
    fs::copy(result.output.unwrap(), out).unwrap();
}

/// R3.1: editing the second of two identical words after a line-end hyphen must rewrite the
/// physical word at x=259 and leave the first word at x=176 untouched.
#[test]
#[ignore = "requires evb-engine beside the test executable and pdftotext"]
fn text_review_correction_after_hyphen_updates_exact_word_position() {
    use super::{
        catalog::{Read, read_page},
        review::{Choice, Draft, correction},
    };
    let dir = env::temp_dir().join(format!("evb-r31-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let blank = dir.join("blank.pdf");
    fs::write(&blank, minimal_blank_pdf(400, 250)).unwrap();

    let spaced = |text: &str, bbox: [f64; 4], space_after: bool| {
        let mut w = word(text, bbox, "ltr");
        w["spaceAfter"] = serde_json::json!(space_after);
        w
    };
    let build_layer = |first_end: &str, left_num: &str, right_num: &str| {
        serde_json::json!({
            "rasterWidthPx": 400.0,
            "rasterHeightPx": 250.0,
            "blocks": [{
                "lines": [
                    line_of(vec![
                        spaced("Two", [20.0, 50.0, 75.0, 70.0], true),
                        spaced("years", [85.0, 50.0, 155.0, 70.0], true),
                        spaced("of", [165.0, 50.0, 200.0, 70.0], true),
                        spaced(first_end, [210.0, 50.0, 285.0, 70.0], true),
                    ], [20.0, 50.0, 285.0, 70.0], "ltr"),
                    line_of(vec![
                        spaced("known", [20.0, 90.0, 75.0, 110.0], true),
                        spaced("amounts", [85.0, 90.0, 160.0, 110.0], true),
                        spaced(left_num, [176.0, 90.0, 206.0, 110.0], true),
                        spaced(right_num, [259.0, 90.0, 289.0, 110.0], false),
                    ], [20.0, 90.0, 289.0, 110.0], "ltr"),
                ]
            }]
        })
    };

    // Equal neighbours after a line-end hyphen: edit ONLY the second `12` -> `13`.
    let equal_in = dir.join("equal-in.pdf");
    let equal_out = dir.join("equal-out.pdf");
    with_layer(&blank, &build_layer("well-", "12", "12"), &equal_in);
    let Read::Page(page) = read_page(&equal_in, 1).unwrap() else {
        panic!("expected readable OCR page");
    };
    let mut draft = Draft::new(&page);
    assert_eq!(
        draft.paragraphs[0].source,
        "Two years of wellknown amounts 12 12"
    );
    draft.edit(
        0,
        "Two years of wellknown amounts 12 13".into(),
        Choice::Auto,
    );
    let payload = correction(&page, &draft.paragraphs).expect("word correction must be allowed");
    apply_review_correction(&equal_in, &payload, &equal_out);
    let positions = pdftotext_word_positions(&equal_out);
    let at_176 = positions
        .iter()
        .find(|(x, _)| (*x - 176.0).abs() < 4.0)
        .expect("word near x=176");
    let at_259 = positions
        .iter()
        .find(|(x, _)| (*x - 259.0).abs() < 4.0)
        .expect("word near x=259");
    assert_eq!(
        at_176.1, "12",
        "first 12 at x=176 must stay 12; got {positions:?}"
    );
    assert_eq!(
        at_259.1, "13",
        "second 12 at x=259 must become 13; got {positions:?}"
    );

    // Unequal neighbours (`11 12`): edit `12` -> `13` must succeed and update x=259.
    let unequal_in = dir.join("unequal-in.pdf");
    let unequal_out = dir.join("unequal-out.pdf");
    with_layer(&blank, &build_layer("well-", "11", "12"), &unequal_in);
    let Read::Page(page) = read_page(&unequal_in, 1).unwrap() else {
        panic!("expected readable OCR page");
    };
    let mut draft = Draft::new(&page);
    draft.edit(
        0,
        "Two years of wellknown amounts 11 13".into(),
        Choice::Auto,
    );
    let payload = correction(&page, &draft.paragraphs).expect("word correction must be allowed");
    apply_review_correction(&unequal_in, &payload, &unequal_out);
    let positions = pdftotext_word_positions(&unequal_out);
    assert_eq!(
        positions
            .iter()
            .find(|(x, _)| (*x - 176.0).abs() < 4.0)
            .map(|(_, t)| t.as_str()),
        Some("11"),
        "{positions:?}"
    );
    assert_eq!(
        positions
            .iter()
            .find(|(x, _)| (*x - 259.0).abs() < 4.0)
            .map(|(_, t)| t.as_str()),
        Some("13"),
        "{positions:?}"
    );

    // Joined word itself edited: must be refused (`None`).
    let mut draft = Draft::new(&page);
    draft.edit(
        0,
        "Two years of well-known amounts 11 12".into(),
        Choice::Auto,
    );
    assert_eq!(correction(&page, &draft.paragraphs), None);

    // No-hyphen control: edit second `12` -> `13` updates x=259 and keeps x=176.
    let plain_in = dir.join("plain-in.pdf");
    let plain_out = dir.join("plain-out.pdf");
    with_layer(&blank, &build_layer("well", "12", "12"), &plain_in);
    let Read::Page(page) = read_page(&plain_in, 1).unwrap() else {
        panic!("expected readable OCR page");
    };
    let mut draft = Draft::new(&page);
    draft.edit(
        0,
        "Two years of well known amounts 12 13".into(),
        Choice::Auto,
    );
    let payload = correction(&page, &draft.paragraphs).expect("no-hyphen correction");
    apply_review_correction(&plain_in, &payload, &plain_out);
    let positions = pdftotext_word_positions(&plain_out);
    assert_eq!(
        positions
            .iter()
            .find(|(x, _)| (*x - 176.0).abs() < 4.0)
            .map(|(_, t)| t.as_str()),
        Some("12"),
        "{positions:?}"
    );
    assert_eq!(
        positions
            .iter()
            .find(|(x, _)| (*x - 259.0).abs() < 4.0)
            .map(|(_, t)| t.as_str()),
        Some("13"),
        "{positions:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}
