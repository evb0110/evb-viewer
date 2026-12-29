//! Protected and damaged inputs against the real engine, without a window (M18, section 9.2). Run as
//! `page_process_tests` are: evb-engine beside the test executable, `EVB_PAGES_CHECK_DIR` naming a
//! fresh folder and `EVB_NEXT_STORE_DIR` a fresh absolute store folder; `qpdf` makes the protected
//! fixtures and reads the results back independently.
use super::{PilotEdit, Secret, Unlock};
use crate::{engine, layout::PageBox, store::Store};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

/// The user password of the protected fixtures: no store file, draft or log may ever hold it.
const SENTINEL: &str = "Sentinel-Pw-7f3a";

const MARK: [[f64; 8]; 1] = [[30., 130., 200., 130., 30., 100., 200., 100.]];

fn root(name: &str) -> (PathBuf, Store) {
    let docs = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap()).join(name);
    fs::create_dir_all(&docs).unwrap();
    let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
    (docs, Store::open(&stores.join(name)).unwrap())
}

/// A two-page PDF reading "Page number N", with `startxref` pointing at `xref` or at 0.
fn plain(path: &Path, broken: bool) {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    for i in 0..2 {
        let content = format!("BT /F1 24 Tf 30 100 Td (Page number {}) Tj ET", i + 1);
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * i
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    super::page_process_tests::write_pdf(path, objects);
    if broken {
        let pdf = fs::read_to_string(path).unwrap();
        let (body, _) = pdf.split_once("startxref\n").unwrap();
        fs::write(path, format!("{body}startxref\n0\n%%EOF\n")).unwrap();
    }
}

/// `qpdf --encrypt`: AES-256 with `user` (empty for restrictions alone) and an owner password.
fn encrypt(plain: &Path, out: &Path, user: &str) {
    let status = Command::new("qpdf")
        .args([
            "--encrypt",
            user,
            "Owner-9d",
            "256",
            "--print=none",
            "--modify=none",
            "--",
        ])
        .arg(plain)
        .arg(out)
        .status()
        .unwrap();
    assert!(status.success());
}

fn secret(text: &str) -> Secret {
    let mut secret = Secret::default();
    secret.push(text);
    secret
}

fn opened(unlock: Unlock) -> PilotEdit {
    match unlock {
        Unlock::Opened(edits) => *edits,
        _ => panic!("not opened"),
    }
}

fn working(edits: &PilotEdit) -> PathBuf {
    edits.working().unwrap().path.clone()
}

fn boxes(path: &Path) -> Arc<[PageBox]> {
    engine::read_page_sizes(path)
        .unwrap()
        .pages
        .iter()
        .map(|page| PageBox {
            view_box: [
                page.x_points,
                page.y_points,
                page.x_points + page.width_points,
                page.y_points + page.height_points,
            ],
            rotation: page.rotation as u16,
            user_unit: page.user_unit,
        })
        .collect()
}

fn text(pdf: &Path) -> String {
    let out = Command::new("pdftotext")
        .arg(pdf)
        .arg("-")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `qpdf --show-encryption` says whether the file at `path` is protected.
fn encrypted(path: &Path) -> bool {
    let out = Command::new("qpdf")
        .arg("--show-encryption")
        .arg(path)
        .output()
        .unwrap();
    !String::from_utf8_lossy(&out.stdout).contains("File is not encrypted")
}

/// Every file under `dir`, by path, for the sentinel search.
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn holds(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn a_protected_pdf_opens_with_its_password_and_the_password_stays_out_of_the_store() {
    let (docs, store) = root("protected");
    let clear = docs.join("clear.pdf");
    plain(&clear, false);
    let source = docs.join("protected.pdf");
    encrypt(&clear, &source, SENTINEL);
    let original = fs::read(&source).unwrap();
    assert_eq!(
        engine::read_page_sizes(&source).unwrap_err().code,
        "encrypted"
    );
    assert!(matches!(
        PilotEdit::unlock(&source, &store, None).unwrap(),
        Unlock::NeedsPassword
    ));
    let wrong = secret("not-the-password");
    assert!(matches!(
        PilotEdit::unlock(&source, &store, Some(&wrong)).unwrap(),
        Unlock::NeedsPassword
    ));
    let mut edits = opened(PilotEdit::unlock(&source, &store, Some(&secret(SENTINEL))).unwrap());
    let copy = working(&edits);
    assert!(!encrypted(&copy));
    assert!(text(&copy).contains("Page number 2"));
    assert!(!edits.needs_save_as(), "an unsigned PDF saves in place");
    assert_eq!(
        fs::read(&source).unwrap(),
        original,
        "the open writes nothing to the source"
    );

    // An edit and its crash drafts, then the Save the reader agreed to.
    let revision = engine::file_revision(&copy).unwrap();
    edits
        .import(PilotEdit::read_annotations(&copy).unwrap(), &revision)
        .unwrap();
    let pages = boxes(&copy);
    edits.highlight(0, pages[0], &MARK).unwrap();
    let permit = Arc::new(());
    edits
        .clone()
        .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
        .unwrap();
    let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("protected");
    let mut stored = Vec::new();
    files(&stores, &mut stored);
    assert!(
        stored
            .iter()
            .any(|path| path.to_string_lossy().contains("drafts"))
    );
    edits.save(None, &revision, &pages).unwrap();
    assert!(
        !encrypted(&source),
        "the Save wrote the file without its protection"
    );
    assert!(text(&source).contains("Page number 1"));

    let utf16: Vec<u8> = SENTINEL.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut all = Vec::new();
    files(&stores, &mut all);
    files(&docs, &mut all);
    for path in all
        .iter()
        .filter(|path| **path != source && **path != clear)
    {
        let bytes = fs::read(path).unwrap();
        assert!(
            !holds(&bytes, SENTINEL.as_bytes()),
            "{} holds the password",
            path.display()
        );
        assert!(
            !holds(&bytes, &utf16),
            "{} holds the password",
            path.display()
        );
    }
}

/// The encrypted file on the disk is never the document's bytes, so its contents say nothing about the
/// side an Undo brings back: that is the store's own copy, before a Save and across it.
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn page_changes_of_a_protected_pdf_undo_across_a_save() {
    use super::PageOp;
    let (docs, store) = root("protected-undo");
    let clear = docs.join("clear.pdf");
    plain(&clear, false);
    let source = docs.join("protected.pdf");
    encrypt(&clear, &source, SENTINEL);
    let mut edits = opened(PilotEdit::unlock(&source, &store, Some(&secret(SENTINEL))).unwrap());
    let copy = working(&edits);
    let revision = engine::file_revision(&copy).unwrap();
    edits
        .import(PilotEdit::read_annotations(&copy).unwrap(), &revision)
        .unwrap();
    let count = boxes(&copy).len();
    let op = PageOp::Delete { pages: vec![0] };
    let ticket = edits.begin_pages(op, &revision, boxes(&copy)).unwrap();
    edits.finish_pages(ticket.run()).unwrap();
    assert!(edits.undo());
    assert_eq!(boxes(&working(&edits)).len(), count);
    assert!(edits.redo());
    let current = working(&edits);
    assert_eq!(boxes(&current).len(), count - 1);
    edits
        .import(PilotEdit::read_annotations(&current).unwrap(), &revision)
        .unwrap();
    edits.save(None, &revision, &boxes(&current)).unwrap();
    let saved = fs::read(&source).unwrap();
    assert!(edits.undo());
    assert_eq!(boxes(&working(&edits)).len(), count);
    assert!(text(&working(&edits)).contains("Page number 1"));
    assert_eq!(fs::read(&source).unwrap(), saved);
}

/// The same rules for a file whose `/Encrypt` dictionary is direct, which qpdf never writes.
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn a_direct_encrypt_dictionary_opens_displays_and_saves() {
    let (docs, store) = root("direct-encrypt");
    let source = docs.join("direct.pdf");
    // Read when run: hosted desktop jobs compile this from a checkout without `native/`.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../native/pdf-page-ops/fixtures/direct-encrypt.pdf");
    fs::copy(fixture, &source).unwrap();
    let original = fs::read(&source).unwrap();
    for wrong in [None, Some(secret("Test"))] {
        assert!(matches!(
            PilotEdit::unlock(&source, &store, wrong.as_ref()).unwrap(),
            Unlock::NeedsPassword
        ));
    }
    let mut edits = opened(PilotEdit::unlock(&source, &store, Some(&secret("test"))).unwrap());
    let copy = working(&edits);
    assert!(!encrypted(&copy));
    assert!(text(&copy).contains("Page number 2"));
    let pages = boxes(&copy);
    assert_eq!(pages.len(), 2);
    assert!(!edits.needs_save_as());
    assert_eq!(fs::read(&source).unwrap(), original);
    let revision = engine::file_revision(&copy).unwrap();
    edits
        .import(PilotEdit::read_annotations(&copy).unwrap(), &revision)
        .unwrap();
    edits.highlight(0, pages[0], &MARK).unwrap();
    edits.save(None, &revision, &pages).unwrap();
    assert!(!encrypted(&source));
    assert!(text(&source).contains("Page number 1"));
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn restrictions_alone_open_without_a_password_and_a_signed_original_needs_save_as() {
    let (docs, store) = root("restricted");
    let clear = docs.join("clear.pdf");
    plain(&clear, false);
    let source = docs.join("restricted.pdf");
    encrypt(&clear, &source, "");
    let edits = opened(PilotEdit::unlock(&source, &store, None).unwrap());
    assert!(text(&working(&edits)).contains("Page number 1"));
    assert!(!edits.needs_save_as());
    edits.retire(false).unwrap();
    assert!(
        edits.directory_id().is_none(),
        "an unedited copy is not kept"
    );

    let signed = docs.join("signed-clear.pdf");
    signature_field(&signed, true);
    let source = docs.join("signed.pdf");
    encrypt(&signed, &source, SENTINEL);
    let edits = opened(PilotEdit::unlock(&source, &store, Some(&secret(SENTINEL))).unwrap());
    assert!(edits.needs_save_as(), "a signed original needs Save As");
    check_signed_save(&source, edits, true);
}

pub(crate) fn signature_field(path: &Path, filled: bool) {
    let value = if filled { "/V 6 0 R" } else { "" };
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [5 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] >>".into(),
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Sig1) /Rect [0 0 0 0] /P 3 0 R {value} >>"
        ),
    ];
    if filled {
        objects.push(
            "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
             /ByteRange [0 10 20 30] /Contents <00112233> >>"
                .into(),
        );
    }
    super::page_process_tests::write_pdf(path, objects);
}

fn marked(source: &Path, edits: &mut PilotEdit, delete: bool) -> (String, Arc<[PageBox]>) {
    let input = edits
        .working()
        .map_or_else(|| source.to_owned(), |lease| lease.path.clone());
    let revision = engine::file_revision(&input).unwrap();
    edits
        .import(PilotEdit::read_annotations(&input).unwrap(), &revision)
        .unwrap();
    let mut pages = boxes(&input);
    if delete {
        let op = super::PageOp::Delete { pages: vec![0] };
        let ticket = edits.begin_pages(op, &revision, pages).unwrap();
        edits.finish_pages(ticket.run()).unwrap();
        let current = working(edits);
        pages = boxes(&current);
        assert_eq!(pages.len(), 1);
        edits
            .import(PilotEdit::read_annotations(&current).unwrap(), &revision)
            .unwrap();
    }
    edits.highlight(0, pages[0], &MARK).unwrap();
    (revision, pages)
}

fn assert_marked(path: &Path) {
    use crate::history::annotations::Kind;
    let notes = PilotEdit::read_annotations(path).unwrap();
    assert!(notes.iter().any(|note| note.kind == Kind::TextMarkup));
}

fn check_signed_save(source: &Path, mut edits: PilotEdit, delete: bool) {
    let original = fs::read(source).unwrap();
    let (revision, pages) = marked(source, &mut edits, delete);
    // Leave the first chooser unanswered, then retry, including a choice of the original.
    for (target, code) in [
        (None, "save-as"),
        (None, "save-as"),
        (Some(source), "signed-original"),
    ] {
        let result = edits.save(target, &revision, &pages);
        assert_eq!(fs::read(source).unwrap(), original);
        assert_eq!(result.unwrap_err().code, code);
        assert!(edits.needs_save_as() && edits.dirty());
    }
    let copy = source.with_file_name("copy.pdf");
    edits.save(Some(&copy), &revision, &pages).unwrap();
    assert!(!edits.dirty());
    assert_eq!(boxes(&copy).len(), pages.len());
    assert_marked(&copy);
    assert_eq!(fs::read(source).unwrap(), original);
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn ordinary_save_after_page_edit_starts_no_extra_engine_process() {
    use engine::watch::{self, Seen};
    use std::{cell::RefCell, rc::Rc};

    let watch_jobs = |run: &mut dyn FnMut()| -> Vec<String> {
        let started: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = started.clone();
        watch::set(Some(Box::new(move |seen| {
            if let Seen::Started(name) = seen {
                log.borrow_mut().push(name);
            }
        })));
        run();
        watch::set(None);
        started.borrow().clone()
    };

    let (docs, store) = root("no-extra-engine");
    let source = docs.join("plain.pdf");
    plain(&source, false);
    let catalog = engine::read_pdf_catalog(&source).unwrap();
    assert_eq!(catalog.is_signed, Some(false));
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits.note_opened_signature(catalog.is_signed);
    let revision = engine::file_revision(&source).unwrap();
    let pages = boxes(&source);
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
        .unwrap();

    // First and second ordinary Save after page edits start no engine process at all.
    for _ in 0..2 {
        let op = super::PageOp::Rotate {
            pages: vec![0],
            angle: 90,
        };
        let ticket = edits.begin_pages(op, &revision, pages.clone()).unwrap();
        edits.finish_pages(ticket.run()).unwrap();
        let current = working(&edits);
        let revision = engine::file_revision(&current).unwrap();
        let pages = boxes(&current);
        let jobs = watch_jobs(&mut || {
            edits.save(None, &revision, &pages).unwrap();
        });
        assert!(jobs.is_empty(), "unexpected engine jobs on Save: {jobs:?}");
        assert!(!edits.dirty());
    }

    // Annotation Save starts only the mutation write, never a signature check.
    let revision = engine::file_revision(&source).unwrap();
    let pages = boxes(&source);
    edits.highlight(0, pages[0], &MARK).unwrap();
    let jobs = watch_jobs(&mut || {
        edits.save(None, &revision, &pages).unwrap();
    });
    assert_eq!(jobs, vec!["pdf-operation saveMutations"]);
    assert!(!edits.dirty());

    // Inserting unsigned foreign pages keeps the unsigned answer without an extra Save check.
    let extra = docs.join("extra.pdf");
    plain(&extra, false);
    let revision = engine::file_revision(&source).unwrap();
    let pages = boxes(&source);
    let op = super::PageOp::Insert {
        after: 1,
        sources: vec![extra],
    };
    let ticket = edits.begin_pages(op, &revision, pages).unwrap();
    edits.finish_pages(ticket.run()).unwrap();
    let current = working(&edits);
    let revision = engine::file_revision(&current).unwrap();
    let pages = boxes(&current);
    let jobs = watch_jobs(&mut || {
        edits.save(None, &revision, &pages).unwrap();
    });
    assert!(
        jobs.is_empty(),
        "unexpected engine jobs after insert: {jobs:?}"
    );
    edits.retire(false).unwrap();

    // A signed PDF opened through the catalog refuses Save and renamed Save As,
    // and once saved to a new copy without the signature page, that copy saves in place.
    let (docs, store) = root("signed-from-catalog");
    let source = docs.join("signed.pdf");
    let moved = docs.join("signed-moved.pdf");
    let copy = docs.join("copy.pdf");
    signature_field(&source, true);
    let original = fs::read(&source).unwrap();
    let catalog = engine::read_pdf_catalog(&source).unwrap();
    assert_eq!(catalog.is_signed, None);
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits.note_opened_signature(catalog.is_signed);
    edits.check_opening_signature();
    let (revision, pages) = marked(&source, &mut edits, true);
    assert_eq!(
        edits.save(None, &revision, &pages).unwrap_err().code,
        "save-as"
    );
    assert_eq!(fs::read(&source).unwrap(), original);
    fs::rename(&source, &moved).unwrap();
    assert_eq!(
        edits
            .save(Some(&moved), &revision, &pages)
            .unwrap_err()
            .code,
        "signed-original"
    );
    assert_eq!(fs::read(&moved).unwrap(), original);
    edits.save(Some(&copy), &revision, &pages).unwrap();
    assert!(!edits.dirty());
    // The new copy no longer carries the deleted signature page, so a later edit saves in place.
    let revision = engine::file_revision(&copy).unwrap();
    let pages = boxes(&copy);
    edits
        .highlight(0, pages[0], &[[30., 80., 200., 80., 30., 50., 200., 50.]])
        .unwrap();
    edits.save(None, &revision, &pages).unwrap();
    assert!(!edits.dirty());
    assert_eq!(fs::read(&moved).unwrap(), original);
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn undo_and_redo_across_file_revisions_clear_cached_unsigned_proof() {
    use engine::watch::{self, Seen};
    use std::{cell::RefCell, rc::Rc};

    let watch_jobs = |run: &mut dyn FnMut()| -> Vec<String> {
        let started: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = started.clone();
        watch::set(Some(Box::new(move |seen| {
            if let Seen::Started(name) = seen {
                log.borrow_mut().push(name);
            }
        })));
        run();
        watch::set(None);
        started.borrow().clone()
    };

    // Undo direction (R1): open a two-page signed PDF, delete the signature page, Save As to a
    // new copy, edit and Save in place (caches unsigned for the copy's revision), confirm an
    // annotation-only Undo keeps the cache, then Undo the deletion back to the signed revision.
    // Saving must refuse instead of silently overwriting the copy.
    let (docs, store) = root("r1-undo-signed");
    let source = docs.join("signed.pdf");
    let copy = docs.join("copy.pdf");
    signature_field(&source, true);
    let original = fs::read(&source).unwrap();
    let catalog = engine::read_pdf_catalog(&source).unwrap();
    assert_eq!(catalog.is_signed, None);
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits.note_opened_signature(catalog.is_signed);
    edits.check_opening_signature();
    let (revision, pages) = marked(&source, &mut edits, true);
    edits.save(Some(&copy), &revision, &pages).unwrap();
    assert!(!edits.dirty());

    let copy_rev = engine::file_revision(&copy).unwrap();
    let copy_pages = boxes(&copy);
    edits
        .highlight(
            0,
            copy_pages[0],
            &[[30., 80., 200., 80., 30., 50., 200., 50.]],
        )
        .unwrap();
    edits.save(None, &copy_rev, &copy_pages).unwrap();
    assert!(!edits.dirty());

    // Annotation-only Undo leaves the cached unsigned revision intact.
    let copy_rev = engine::file_revision(&copy).unwrap();
    let copy_pages = boxes(&copy);
    edits
        .highlight(
            0,
            copy_pages[0],
            &[[30., 60., 200., 60., 30., 40., 200., 40.]],
        )
        .unwrap();
    edits
        .highlight(
            0,
            copy_pages[0],
            &[[30., 40., 200., 40., 30., 20., 200., 20.]],
        )
        .unwrap();
    assert!(edits.undo());
    let jobs = watch_jobs(&mut || {
        edits.save(None, &copy_rev, &copy_pages).unwrap();
    });
    assert_eq!(
        jobs,
        vec!["pdf-operation saveMutations"],
        "annotation-only undo must keep the unsigned cache: {jobs:?}"
    );

    // Undo the remaining highlights, then Undo the page deletion back to the signed revision.
    let copy_before = fs::read(&copy).unwrap();
    let current_path = |edits: &PilotEdit| {
        edits
            .working()
            .map_or_else(|| copy.clone(), |lease| lease.path.clone())
    };
    while boxes(&current_path(&edits)).len() != 2 {
        assert!(edits.undo());
    }
    let restored = current_path(&edits);
    let restored_rev = engine::file_revision(&restored).unwrap();
    let restored_pages = boxes(&restored);
    assert_eq!(restored_pages.len(), 2);
    assert_eq!(
        edits
            .save(None, &restored_rev, &restored_pages)
            .unwrap_err()
            .code,
        "save-as"
    );
    assert_eq!(fs::read(&copy).unwrap(), copy_before);
    assert_eq!(fs::read(&source).unwrap(), original);
    edits.retire(false).unwrap();

    // Redo direction (R1): highlight on r1, Rotate to r2, Undo back to r1 (still dirty with the
    // highlight so Save caches unsigned for r1 without clearing the Redo stack), then Redo back to
    // r2. Redo must clear the cached proof so Save checks r2 again instead of skipping the check.
    let (docs, store) = root("r1-redo-clears-cache");
    let source = docs.join("plain.pdf");
    plain(&source, false);
    let catalog = engine::read_pdf_catalog(&source).unwrap();
    assert_eq!(catalog.is_signed, Some(false));
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits.note_opened_signature(catalog.is_signed);
    let rev = engine::file_revision(&source).unwrap();
    let pages = boxes(&source);
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &rev)
        .unwrap();
    edits.highlight(0, pages[0], &MARK).unwrap();
    let op = super::PageOp::Rotate {
        pages: vec![0],
        angle: 90,
    };
    let ticket = edits.begin_pages(op, &rev, pages).unwrap();
    edits.finish_pages(ticket.run()).unwrap();
    assert!(edits.undo());
    let base_path = edits
        .working()
        .map_or_else(|| source.clone(), |lease| lease.path.clone());
    let base_rev = engine::file_revision(&base_path).unwrap();
    let base_pages = boxes(&base_path);
    edits.save(None, &base_rev, &base_pages).unwrap();
    assert!(edits.redo());
    let redone = working(&edits);
    let redone_rev = engine::file_revision(&redone).unwrap();
    let redone_pages = boxes(&redone);
    let jobs = watch_jobs(&mut || {
        edits.save(None, &redone_rev, &redone_pages).unwrap();
    });
    assert!(
        jobs.iter().any(|job| job == "pdf-operation conformance"),
        "redo across file revisions must clear cached unsigned proof and re-check: {jobs:?}"
    );
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn save_as_onto_externally_signed_renamed_original_ignores_cached_unsigned_proof() {
    use std::io::Write;

    let (docs, store) = root("r2-save-as-renamed-signed");
    let source = docs.join("book.pdf");
    let moved = docs.join("book-renamed.pdf");
    plain(&source, false);
    let catalog = engine::read_pdf_catalog(&source).unwrap();
    assert_eq!(catalog.is_signed, Some(false));
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits.note_opened_signature(catalog.is_signed);
    let rev = engine::file_revision(&source).unwrap();
    let pages = boxes(&source);
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &rev)
        .unwrap();

    // A page edit advances the cached unsigned proof to the new revision.
    let op = super::PageOp::Rotate {
        pages: vec![0],
        angle: 90,
    };
    let ticket = edits.begin_pages(op, &rev, pages).unwrap();
    edits.finish_pages(ticket.run()).unwrap();
    let current = working(&edits);
    let current_rev = engine::file_revision(&current).unwrap();
    let current_pages = boxes(&current);

    // Another program signs the original file in place (same file identity) and renames it.
    let signed_bytes = signed_sample();
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&source)
            .unwrap();
        file.write_all(&signed_bytes).unwrap();
        file.sync_all().unwrap();
    }
    fs::rename(&source, &moved).unwrap();

    // Save As over the renamed original must check the target itself and refuse.
    let error = edits
        .save(Some(&moved), &current_rev, &current_pages)
        .unwrap_err();
    assert_eq!(error.code, "signed-original");
    assert_eq!(fs::read(&moved).unwrap(), signed_bytes);
    assert!(edits.dirty());
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn ordinary_save_preserves_signed_originals_even_after_deleting_the_signature_page() {
    for (name, delete) in [("signed-mark", false), ("signed-delete", true)] {
        let (docs, store) = root(name);
        let source = docs.join("signed.pdf");
        signature_field(&source, true);
        check_signed_save(&source, PilotEdit::new(source.clone(), Some(store)), delete);
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn ordinary_save_accepts_an_empty_signature_field() {
    let (docs, store) = root("unsigned-field");
    let source = docs.join("empty.pdf");
    signature_field(&source, false);
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    let (revision, pages) = marked(&source, &mut edits, false);
    edits.save(None, &revision, &pages).unwrap();
    assert!(!edits.dirty());
    assert_marked(&source);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn ordinary_save_checks_a_large_signed_original() {
    use std::io::{Seek, SeekFrom, Write};
    let (docs, store) = root("large-signed");
    let source = docs.join("large.pdf");
    signature_field(&source, true);
    // Put the cross-reference table beyond 512 MiB. The gap is PDF whitespace, a sparse hole.
    let pdf = fs::read_to_string(&source).unwrap();
    let (body, table) = pdf.split_once("xref\n").unwrap();
    let (table, _) = table.split_once("startxref\n").unwrap();
    let offset = 512 * 1024 * 1024;
    let mut file = fs::File::create(&source).unwrap();
    file.write_all(body.as_bytes()).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    write!(file, "xref\n{table}startxref\n{offset}\n%%EOF\n").unwrap();
    drop(file);
    let original = crate::preview_cache::hash_file(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    let (revision, pages) = marked(&source, &mut edits, false);
    let result = edits.save(None, &revision, &pages);
    assert_eq!(crate::preview_cache::hash_file(&source).unwrap(), original);
    assert_eq!(result.unwrap_err().code, "save-as");
    assert!(edits.dirty());
}

/// A file cut off in transfer has lost its second page: the original stays as it is, and the repaired
/// copy goes to another file.
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn a_cut_off_pdf_opens_as_an_incomplete_copy_that_never_replaces_it() {
    let (docs, store) = root("cut-off");
    let source = docs.join("cut.pdf");
    plain(&source, false);
    let whole = fs::read(&source).unwrap();
    let cut = whole
        .windows(7)
        .position(|bytes| bytes == b"6 0 obj")
        .unwrap();
    let original = &whole[..cut + 40];
    fs::write(&source, original).unwrap();
    assert_eq!(
        engine::read_page_sizes(&source).unwrap_err().code,
        "corrupt-xref"
    );
    let mut edits = PilotEdit::repair_open(&source, &store).unwrap();
    assert!(edits.projection().pages_missing && edits.needs_save_as());
    let copy = working(&edits);
    let pages = boxes(&copy);
    assert_eq!(pages.len(), 1);
    let revision = engine::file_revision(&copy).unwrap();
    edits
        .import(PilotEdit::read_annotations(&copy).unwrap(), &revision)
        .unwrap();
    edits.highlight(0, pages[0], &MARK).unwrap();
    // A plain Save, Repair PDF and Save, and a Save As that names the original.
    for (save_as, repair, code) in [
        (None, false, "save-as"),
        (None, true, "save-as"),
        (Some(source.as_path()), false, "incomplete-original"),
    ] {
        let ticket = edits
            .begin_save(save_as, &revision, pages.clone(), repair)
            .unwrap();
        assert_eq!(edits.finish_save(ticket.run()).unwrap_err().code, code);
        assert_eq!(fs::read(&source).unwrap(), original);
    }
    let target = docs.join("cut-repaired.pdf");
    let ticket = edits
        .begin_save(Some(&target), &revision, pages, false)
        .unwrap();
    edits.finish_save(ticket.run()).unwrap();
    assert!(!edits.projection().pages_missing && !edits.needs_save_as());
    assert!(text(&target).contains("Page number 1"));
    assert_eq!(fs::read(&source).unwrap(), original);
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn a_damaged_pdf_opens_as_its_repaired_copy_and_repair_and_save_publishes_a_valid_file() {
    let (docs, store) = root("repaired");
    let source = docs.join("broken-xref.pdf");
    plain(&source, true);
    let original = fs::read(&source).unwrap();
    assert_eq!(
        engine::read_page_sizes(&source).unwrap_err().code,
        "corrupt-xref"
    );
    assert!(super::opens_prepared("corrupt-xref"));

    let edits = PilotEdit::repair_open(&source, &store).unwrap();
    assert!(!edits.projection().pages_missing && !edits.needs_save_as());
    let copy = working(&edits);
    assert_eq!(engine::read_page_sizes(&copy).unwrap().pages.len(), 2);
    assert!(text(&copy).contains("Page number 2"));
    assert_eq!(
        fs::read(&source).unwrap(),
        original,
        "the repair is never a silent replacement"
    );
    edits.retire(false).unwrap();
    assert_eq!(fs::read(&source).unwrap(), original);

    // Repair PDF and Save on the unedited copy publishes the validated bytes.
    let mut edits = PilotEdit::repair_open(&source, &store).unwrap();
    let copy = working(&edits);
    let revision = engine::file_revision(&copy).unwrap();
    edits
        .import(PilotEdit::read_annotations(&copy).unwrap(), &revision)
        .unwrap();
    let ticket = edits
        .begin_save(None, &revision, boxes(&copy), true)
        .unwrap();
    edits.finish_save(ticket.run()).unwrap();
    assert_eq!(engine::read_page_sizes(&source).unwrap().pages.len(), 2);
    let check = Command::new("qpdf")
        .arg("--check")
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );
    assert!(text(&source).contains("Page number 1"));
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_second_save_as_still_refuses_the_renamed_signed_original() {
    for replaced in [false, true] {
        let (docs, store) = root(&format!("renamed-signed-{replaced}"));
        let source = docs.join("Book.pdf");
        let moved = docs.join("Book-old.pdf");
        signature_field(&source, true);
        let original = fs::read(&source).unwrap();
        let mut edits = PilotEdit::new(source.clone(), Some(store));
        let (revision, pages) = marked(&source, &mut edits, true);
        fs::rename(&source, &moved).unwrap();
        if replaced {
            plain(&source, false);
        }
        let other = fs::read(&source).ok();
        for _ in 0..2 {
            let error = edits.save(Some(&moved), &revision, &pages).unwrap_err();
            assert_eq!(error.code, "signed-original");
            assert_eq!(fs::read(&moved).unwrap(), original);
            assert_eq!(fs::read(&source).ok(), other);
            assert!(edits.dirty());
        }
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn permissions_on_prepared_and_ordinary_saves() {
    for (name, catalog, restricted, protected) in [
        (
            "rights",
            "/Perms << /UR3 4 0 R >> /AcroForm << /Fields [] >>",
            false,
            false,
        ),
        ("prepared-rights", "/Perms << /UR3 4 0 R >>", true, true),
        ("null-form", "/AcroForm null", true, false),
        ("no-fields", "/AcroForm << >>", true, false),
    ] {
        let (docs, store) = root(name);
        let clear = docs.join("clear.pdf");
        super::page_process_tests::write_pdf(
            &clear,
            vec![
                format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>"),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] >>".into(),
                "<< /Type /Sig /ByteRange [0 10 20 30] /Contents <00112233> >>".into(),
            ],
        );
        let source = docs.join("source.pdf");
        let mut edits = if restricted {
            encrypt(&clear, &source, "");
            opened(PilotEdit::unlock(&source, &store, None).unwrap())
        } else {
            fs::rename(clear, &source).unwrap();
            PilotEdit::new(source.clone(), Some(store))
        };
        assert_eq!(edits.needs_save_as(), protected, "{name}");
        let original = fs::read(&source).unwrap();
        let (revision, pages) = marked(&source, &mut edits, false);
        let result = edits.save(None, &revision, &pages);
        if protected {
            assert_eq!(result.unwrap_err().code, "save-as");
            assert_eq!(fs::read(&source).unwrap(), original);
        } else {
            result.unwrap();
            assert_marked(&source);
        }
    }
}

fn signed_sample() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Annots [5 0 R] >>",
        "<< /Length 0 >>\nstream\n\nendstream",
        "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Sig1) /Rect [0 0 0 0] /P 3 0 R /V 6 0 R >>",
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
         /ByteRange [0 10 20 30] /Contents <00112233> >>",
    ];
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = pdf.len();
    pdf.extend(b"xref\n0 7\n0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    pdf.extend(format!("trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes());
    pdf
}
#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn extract_discloses_signatures_only_on_signed_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let strings = crate::shell::catalog::Strings::default();
    for signed in [false, true] {
        let path = root.join(format!("sample-{signed}.pdf"));
        if signed {
            fs::write(&path, signed_sample()).unwrap();
        } else {
            plain(&path, false);
        }
        let source = crate::output::Source {
            preview: None,
            originals: Vec::new(),
            grant: crate::application::grant::Grant::acquire(path.clone()).unwrap(),
            destination: path,
            lease: None,
            edits: None,
            components: None,
            total: if signed { 1 } else { 2 },
            owner: 11,
            store: crate::store::Store::open(&root.join("profile")).unwrap(),
        };
        let copy = source
            .choose_copy(
                std::time::SystemTime::now(),
                root.join(format!("copy-{signed}.pdf")),
                &strings,
            )
            .unwrap();
        let written = source
            .extract(
                vec![0],
                Default::default(),
                copy,
                &strings,
                &crate::jobs::Stop::default(),
            )
            .unwrap();
        assert_eq!(written.signature_warning, signed);
    }
}
