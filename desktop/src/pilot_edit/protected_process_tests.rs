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
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    let start = if broken { 0 } else { xref };
    pdf.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    fs::write(path, pdf).unwrap();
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
    edits
        .highlight(
            0,
            pages[0],
            &[[30., 130., 200., 130., 30., 100., 200., 100.]],
        )
        .unwrap();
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
    edits
        .highlight(
            0,
            pages[0],
            &[[30., 130., 200., 130., 30., 100., 200., 100.]],
        )
        .unwrap();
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

    // A signature field with a value: a plain Save would invalidate it.
    let signed = docs.join("signed-clear.pdf");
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
    fs::write(&signed, pdf).unwrap();
    let source = docs.join("signed.pdf");
    encrypt(&signed, &source, SENTINEL);
    let edits = opened(PilotEdit::unlock(&source, &store, Some(&secret(SENTINEL))).unwrap());
    assert!(edits.needs_save_as(), "a signed original needs Save As");
    edits.retire(true).unwrap();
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
    edits
        .highlight(
            0,
            pages[0],
            &[[30., 130., 200., 130., 30., 100., 200., 100.]],
        )
        .unwrap();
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

/// Builds a two-page PDF reading "Page number 1" and "Page number 2" whose page 2 content stream
/// optionally has a wrong declared `/Length` (preserving every xref offset so viewing still opens
/// it normally) and optionally carries a PDF signature field + `/Sig` dictionary.
fn plain_with_page2_length(path: &Path, bad_length: bool, signed: bool) {
    let mut objects = vec![
        if signed {
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [8 0 R] /SigFlags 3 >> >>"
                .to_owned()
        } else {
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned()
        },
        "<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    let p1_content = "BT /F1 24 Tf 30 100 Td (Page number 1) Tj ET".to_owned();
    let mut p2_content = "BT /F1 24 Tf 30 100 Td (Page number 2) Tj ET".to_owned();
    while p2_content.len() < 120 {
        p2_content.push(' ');
    }
    objects.push(if signed {
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] \
         /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R /Annots [8 0 R] >>"
            .into()
    } else {
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] \
         /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>"
            .into()
    });
    objects.push(format!(
        "<< /Length {} >>\nstream\n{p1_content}\nendstream",
        p1_content.len()
    ));
    objects.push(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] \
         /Resources << /Font << /F1 3 0 R >> >> /Contents 7 0 R >>"
            .into(),
    );
    let declared_p2 = if bad_length {
        p2_content.len() + 400
    } else {
        p2_content.len()
    };
    objects.push(format!(
        "<< /Length {declared_p2} >>\nstream\n{p2_content}\nendstream"
    ));
    if signed {
        objects.push(
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Sig1) /Rect [0 0 0 0] /P 4 0 R /V 9 0 R >>"
                .into(),
        );
        objects.push(
            "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
             /ByteRange [0 10 20 30] /Contents <00112233> >>"
                .into(),
        );
    }
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    pdf.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    fs::write(path, pdf).unwrap();
}

fn assert_qpdf_ok(path: &Path) {
    let check = Command::new("qpdf")
        .arg("--check")
        .arg(path)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "qpdf --check failed for {}: {}\n{}",
        path.display(),
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr),
    );
}

fn has_page1_highlight(path: &Path) -> bool {
    PilotEdit::read_annotations(path)
        .unwrap()
        .iter()
        .any(|entity| {
            entity.kind == crate::history::annotations::Kind::TextMarkup && entity.page_index == 0
        })
}

fn open_with_page1_highlight(source: &Path, store: &Store) -> (PilotEdit, String, Arc<[PageBox]>) {
    open_with_page1_highlight_pages(source, store, 2)
}

fn open_with_page1_highlight_pages(
    source: &Path,
    store: &Store,
    expected_pages: usize,
) -> (PilotEdit, String, Arc<[PageBox]>) {
    let pages = boxes(source);
    assert_eq!(pages.len(), expected_pages);
    let revision = engine::file_revision(source).unwrap();
    let mut edits = PilotEdit::new(source.to_path_buf(), Some(store.clone()));
    edits
        .import(PilotEdit::read_annotations(source).unwrap(), &revision)
        .unwrap();
    edits
        .highlight(
            0,
            pages[0],
            &[[30., 130., 200., 130., 30., 100., 200., 100.]],
        )
        .unwrap();
    let permit = Arc::new(());
    edits
        .clone()
        .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
        .unwrap();
    (edits, revision, pages)
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn wrong_length_on_page_two_saves_highlight_on_page_one_via_save_save_as_and_repair_and_save() {
    let (docs, store) = root("bad-page2-length");

    // 1. Ordinary Save repairs the damaged base and writes the page-1 highlight.
    let save_path = docs.join("save.pdf");
    plain_with_page2_length(&save_path, true, false);
    let (mut edits, revision, pages) = open_with_page1_highlight(&save_path, &store);
    let ticket = edits
        .begin_save(None, &revision, pages.clone(), false)
        .unwrap();
    edits.finish_save(ticket.run()).unwrap();
    assert!(!edits.dirty());
    assert_qpdf_ok(&save_path);
    let saved_text = text(&save_path);
    assert!(saved_text.contains("Page number 1") && saved_text.contains("Page number 2"));
    assert!(has_page1_highlight(&save_path));
    edits.retire(false).unwrap();

    // 2. Save As leaves the original untouched and writes a clean copy with the highlight.
    let save_as_src = docs.join("save-as-src.pdf");
    let save_as_dst = docs.join("save-as-dst.pdf");
    plain_with_page2_length(&save_as_src, true, false);
    let original = fs::read(&save_as_src).unwrap();
    let (mut edits, revision, pages) = open_with_page1_highlight(&save_as_src, &store);
    let ticket = edits
        .begin_save(Some(&save_as_dst), &revision, pages.clone(), false)
        .unwrap();
    edits.finish_save(ticket.run()).unwrap();
    assert!(!edits.dirty());
    assert_eq!(fs::read(&save_as_src).unwrap(), original);
    assert_qpdf_ok(&save_as_dst);
    let copy_text = text(&save_as_dst);
    assert!(copy_text.contains("Page number 1") && copy_text.contains("Page number 2"));
    assert!(has_page1_highlight(&save_as_dst));
    edits.retire(false).unwrap();

    // 3. Repair PDF and Save builds and validates a repaired copy first, then applies pending edits.
    let repair_path = docs.join("repair-save.pdf");
    plain_with_page2_length(&repair_path, true, false);
    let (mut edits, revision, pages) = open_with_page1_highlight(&repair_path, &store);
    let ticket = edits
        .begin_save(None, &revision, pages.clone(), true)
        .unwrap();
    edits.finish_save(ticket.run()).unwrap();
    assert!(!edits.dirty());
    assert_qpdf_ok(&repair_path);
    let repaired_text = text(&repair_path);
    assert!(repaired_text.contains("Page number 1") && repaired_text.contains("Page number 2"));
    assert!(has_page1_highlight(&repair_path));
    edits.retire(false).unwrap();

    // 4. Ordinary Save on a healthy PDF still appends incrementally without rewriting the base.
    let healthy_path = docs.join("healthy.pdf");
    plain_with_page2_length(&healthy_path, false, false);
    let healthy_original = fs::read(&healthy_path).unwrap();
    let (mut edits, revision, pages) = open_with_page1_highlight(&healthy_path, &store);
    let ticket = edits.begin_save(None, &revision, pages, false).unwrap();
    edits.finish_save(ticket.run()).unwrap();
    let healthy_saved = fs::read(&healthy_path).unwrap();
    assert!(
        healthy_saved.starts_with(&healthy_original)
            && healthy_saved.len() > healthy_original.len(),
        "healthy ordinary Save must remain an incremental append"
    );
    assert_qpdf_ok(&healthy_path);
    assert!(has_page1_highlight(&healthy_path));
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn signed_original_with_wrong_stream_length_and_repair_and_save_never_overwrite_and_keep_drafts() {
    let (docs, store) = root("signed-bad-length");

    // A. Signed PDF with wrong /Length on page 2: Save, Repair PDF and Save, and Save As same path
    //    all refuse without touching the original and preserve drafts; Save As new path succeeds.
    let signed_bad = docs.join("signed-bad.pdf");
    let signed_bad_copy = docs.join("signed-bad-copy.pdf");
    plain_with_page2_length(&signed_bad, true, true);
    let original = fs::read(&signed_bad).unwrap();
    let (mut edits, revision, pages) = open_with_page1_highlight(&signed_bad, &store);
    for (save_as, repair, expected_code) in [
        (None, false, "save-as"),
        (None, true, "save-as"),
        (Some(signed_bad.as_path()), false, "signed-original"),
    ] {
        let ticket = edits
            .begin_save(save_as, &revision, pages.clone(), repair)
            .unwrap();
        let err = edits.finish_save(ticket.run()).unwrap_err();
        assert_eq!(
            err.code, expected_code,
            "save_as={save_as:?} repair={repair}: {err:?}"
        );
        assert_eq!(fs::read(&signed_bad).unwrap(), original);
        assert!(edits.dirty(), "refusal must preserve pending highlight");
        assert!(edits.needs_save_as());
    }
    let ticket = edits
        .begin_save(Some(&signed_bad_copy), &revision, pages.clone(), false)
        .unwrap();
    edits.finish_save(ticket.run()).unwrap();
    assert!(!edits.dirty());
    assert_eq!(fs::read(&signed_bad).unwrap(), original);
    assert_qpdf_ok(&signed_bad_copy);
    assert!(has_page1_highlight(&signed_bad_copy));
    edits.retire(false).unwrap();

    // B. Healthy signed PDF: Repair PDF and Save must refuse in-place rewrite and keep drafts,
    //    WITHOUT persisting `protect_signed_original` so cancelling Save As leaves ordinary
    //    signature-preserving incremental Save working.
    let signed_ok = docs.join("signed-healthy.pdf");
    let signed_ok_copy = docs.join("signed-healthy-copy.pdf");
    plain_with_page2_length(&signed_ok, false, true);
    let ok_original = fs::read(&signed_ok).unwrap();
    let (mut edits, revision, pages) = open_with_page1_highlight(&signed_ok, &store);
    let ticket = edits
        .begin_save(None, &revision, pages.clone(), true)
        .unwrap();
    let err = edits.finish_save(ticket.run()).unwrap_err();
    assert_eq!(err.code, "save-as");
    assert_eq!(fs::read(&signed_ok).unwrap(), ok_original);
    assert!(edits.dirty());
    assert!(
        !edits.needs_save_as(),
        "cancelling Repair PDF and Save on a healthy signed PDF must not poison ordinary Save"
    );

    let ticket = edits
        .begin_save(Some(&signed_ok), &revision, pages.clone(), true)
        .unwrap();
    assert_eq!(
        edits.finish_save(ticket.run()).unwrap_err().code,
        "signed-original"
    );
    assert_eq!(fs::read(&signed_ok).unwrap(), ok_original);
    assert!(edits.dirty() && !edits.needs_save_as());

    // After those cancelled/refused Repair attempts, ordinary Save still appends incrementally
    // onto the healthy signed PDF without rewriting its signed prefix.
    let ticket = edits
        .begin_save(None, &revision, pages.clone(), false)
        .unwrap();
    edits.finish_save(ticket.run()).unwrap();
    let signed_appended = fs::read(&signed_ok).unwrap();
    assert!(
        signed_appended.starts_with(&ok_original) && signed_appended.len() > ok_original.len(),
        "ordinary Save on healthy signed PDF must remain an incremental append"
    );
    assert_qpdf_ok(&signed_ok);
    assert!(has_page1_highlight(&signed_ok));
    edits.retire(false).unwrap();

    // And Repair PDF and Save to a separate copy repairs cleanly without touching the signed file.
    let signed_ok2 = docs.join("signed-healthy-copy-src.pdf");
    plain_with_page2_length(&signed_ok2, false, true);
    let ok2_original = fs::read(&signed_ok2).unwrap();
    let (mut edits, revision, pages) = open_with_page1_highlight(&signed_ok2, &store);
    let ticket = edits
        .begin_save(Some(&signed_ok_copy), &revision, pages, true)
        .unwrap();
    edits.finish_save(ticket.run()).unwrap();
    assert_eq!(fs::read(&signed_ok2).unwrap(), ok2_original);
    assert_qpdf_ok(&signed_ok_copy);
    assert!(has_page1_highlight(&signed_ok_copy));
    edits.retire(false).unwrap();

    // C. Signed PDF with wrong /Length on page 2: even a direct Save As targeting the original
    //    path (without an earlier Save attempt) must protect it and refuse overwrite.
    let signed_direct = docs.join("signed-direct-same.pdf");
    plain_with_page2_length(&signed_direct, true, true);
    let direct_original = fs::read(&signed_direct).unwrap();
    let (mut edits, revision, pages) = open_with_page1_highlight(&signed_direct, &store);
    let ticket = edits
        .begin_save(Some(&signed_direct), &revision, pages, false)
        .unwrap();
    assert_eq!(
        edits.finish_save(ticket.run()).unwrap_err().code,
        "signed-original"
    );
    assert_eq!(fs::read(&signed_direct).unwrap(), direct_original);
    assert!(edits.dirty() && edits.needs_save_as());
    edits.retire(true).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn repair_and_save_failure_preserves_drafts_and_original() {
    use crate::store::directory::DocumentDirectory;

    let (docs, store) = root("repair-failure-drafts");
    let source = docs.join("bad-length.pdf");
    plain_with_page2_length(&source, true, false);
    let original = fs::read(&source).unwrap();
    let (mut edits, revision, pages) = open_with_page1_highlight(&source, &store);
    let dir_id = edits
        .directory_id()
        .expect("drafts created store directory");

    // Asking for 3 pages on a 2-page PDF forces repaired_copy validation to fail.
    let wrong_pages: Arc<[PageBox]> = [pages[0], pages[1], pages[0]].into();
    for repair in [true, false] {
        let ticket = edits
            .begin_save(None, &revision, wrong_pages.clone(), repair)
            .unwrap();
        let err = edits.finish_save(ticket.run()).unwrap_err();
        assert_eq!(err.code, "validation", "repair={repair}: {err:?}");
        assert_eq!(fs::read(&source).unwrap(), original);
        assert!(edits.dirty(), "drafts must stay dirty after failure");
        assert_eq!(edits.live().count(), 1);
    }

    // Stored crash drafts still exist and recover the highlight even if the session ends here.
    drop(edits);
    let doc = DocumentDirectory::open(&store, &dir_id).unwrap();
    let (mut recovered, _) = PilotEdit::recover(source.clone(), &store, doc, "tab", |index| {
        pages.get(index as usize).copied()
    })
    .unwrap();
    assert!(recovered.dirty());
    recovered
        .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
        .unwrap();
    assert_eq!(recovered.live().count(), 1);

    // Repair PDF and Save with the actual page list now publishes the recovered highlight.
    let ticket = recovered.begin_save(None, &revision, pages, true).unwrap();
    recovered.finish_save(ticket.run()).unwrap();
    assert!(!recovered.dirty());
    assert_qpdf_ok(&source);
    assert!(has_page1_highlight(&source));
    recovered.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn repair_cancellation_and_disk_full_preserve_drafts_and_error_classification() {
    use crate::store::drill::testing as drill;

    let (docs, store) = root("repair-cancel-enospc");
    let source = docs.join("bad-length.pdf");
    plain_with_page2_length(&source, true, false);
    let original = fs::read(&source).unwrap();

    // 1. Cancellation during repaired_copy must report `cancelled` (never `validation`).
    let cancelled = super::protected::repaired_copy(&source, Some(2), &|| true)
        .err()
        .expect("cancelled repair must fail");
    assert_eq!(cancelled.code, "cancelled", "{cancelled:?}");
    assert_eq!(fs::read(&source).unwrap(), original);

    // 2. Full-disk failure while staging Repair PDF and Save must report `disk-full`, leave the
    //    original untouched, and preserve pending edits so a later retry succeeds.
    let (mut edits, revision, pages) = open_with_page1_highlight(&source, &store);
    drill::clear();
    drill::on("s3-copied", || {
        Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
    });
    let ticket = edits
        .begin_save(None, &revision, pages.clone(), true)
        .unwrap();
    let run = ticket.run();
    drill::clear();
    let err = edits.finish_save(run).unwrap_err();
    assert_eq!(err.code, "disk-full", "{err:?}");
    assert_eq!(fs::read(&source).unwrap(), original);
    assert!(
        edits.dirty(),
        "drafts must survive a full-disk repair failure"
    );
    assert_eq!(edits.live().count(), 1);

    // Once space is available, retrying Repair PDF and Save publishes the preserved highlight.
    let ticket = edits.begin_save(None, &revision, pages, true).unwrap();
    edits.finish_save(ticket.run()).unwrap();
    assert!(!edits.dirty());
    assert_qpdf_ok(&source);
    assert!(has_page1_highlight(&source));
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn encrypted_pdf_with_wrong_stream_length_refuses_dropped_page_and_preserves_eol_recovered_page() {
    let (docs, store) = root("encrypted-wrong-length");
    let clear = docs.join("clear.pdf");
    plain(&clear, false);

    // 1. `qpdf --encrypt` omits EOL before `endstream`. Corrupting page 2's /Length makes lopdf
    //    skip that stream object; unlock must refuse with `corrupt-xref` instead of silently
    //    opening a blank Page 2 and overwriting the encrypted original on Save.
    let enc_no_eol = docs.join("enc-no-eol.pdf");
    encrypt(&clear, &enc_no_eol, SENTINEL);
    let mut bytes = fs::read(&enc_no_eol).unwrap();
    let len_needle = b"/Length ";
    // Page 2's content stream is the second `/Length ` stream in the encrypted PDF.
    let second_len_pos = bytes
        .windows(len_needle.len())
        .enumerate()
        .filter_map(|(i, w)| (w == len_needle).then_some(i))
        .nth(1)
        .expect("second stream /Length");
    let num_start = second_len_pos + len_needle.len();
    let mut num_end = num_start;
    while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
        num_end += 1;
    }
    let width = num_end - num_start;
    let orig: usize = std::str::from_utf8(&bytes[num_start..num_end])
        .unwrap()
        .parse()
        .unwrap();
    let mutated = orig.saturating_sub(5).max(1);
    bytes[num_start..num_end].copy_from_slice(format!("{mutated:0width$}").as_bytes());
    fs::write(&enc_no_eol, &bytes).unwrap();
    let original = bytes.clone();

    let err = match PilotEdit::unlock(&enc_no_eol, &store, Some(&secret(SENTINEL))) {
        Err(error) => error,
        Ok(_) => panic!("unlock must refuse encrypted PDF whose content stream was dropped"),
    };
    assert_eq!(err.code, "corrupt-xref", "{err:?}");
    assert_eq!(fs::read(&enc_no_eol).unwrap(), original);

    // 2. When an EOL precedes `endstream` (`\nendstream\n`), lopdf recovers the encrypted stream
    //    accurately; unlock preserves Page 2 text and Save yields a qpdf-clean PDF.
    let enc_with_eol = docs.join("enc-with-eol.pdf");
    let status = Command::new("qpdf")
        .args([
            "--object-streams=disable",
            "--encrypt",
            SENTINEL,
            "Owner-9d",
            "256",
            "--print=none",
            "--modify=none",
            "--",
        ])
        .arg(&clear)
        .arg(&enc_with_eol)
        .status()
        .unwrap();
    assert!(status.success());
    let mut eol_bytes = fs::read(&enc_with_eol).unwrap();
    let eol_len_pos = eol_bytes
        .windows(len_needle.len())
        .enumerate()
        .filter_map(|(i, w)| (w == len_needle).then_some(i))
        .nth(1)
        .expect("second stream /Length in classic xref encrypted PDF");
    let eol_num_start = eol_len_pos + len_needle.len();
    let mut eol_num_end = eol_num_start;
    while eol_num_end < eol_bytes.len() && eol_bytes[eol_num_end].is_ascii_digit() {
        eol_num_end += 1;
    }
    let eol_width = eol_num_end - eol_num_start;
    let eol_orig: usize = std::str::from_utf8(&eol_bytes[eol_num_start..eol_num_end])
        .unwrap()
        .parse()
        .unwrap();
    let eol_mutated = eol_orig.saturating_sub(5).max(1);
    eol_bytes[eol_num_start..eol_num_end]
        .copy_from_slice(format!("{eol_mutated:0eol_width$}").as_bytes());
    let marker = b"endstream\n";
    let mpos = eol_bytes[eol_num_end..]
        .windows(marker.len())
        .position(|w| w == marker)
        .map(|rel| eol_num_end + rel)
        .expect("endstream\\n after page 2 stream");
    eol_bytes.insert(mpos, b'\n');
    let xref_pos = eol_bytes
        .windows(6)
        .rposition(|w| w == b"\nxref\n")
        .map(|pos| pos + 1)
        .expect("classic xref table");
    let xref_text = std::str::from_utf8(&eol_bytes[xref_pos..])
        .unwrap()
        .to_owned();
    let mut rebuilt = String::with_capacity(xref_text.len());
    let mut next_is_startxref = false;
    for line in xref_text.lines() {
        let trimmed = line.trim_end();
        if next_is_startxref {
            rebuilt.push_str(&format!("{xref_pos}\n"));
            next_is_startxref = false;
        } else if trimmed.len() == 18
            && trimmed.ends_with(" n")
            && trimmed[..10].bytes().all(|b| b.is_ascii_digit())
        {
            let off: usize = trimmed[..10].parse().unwrap();
            let shifted = if off > mpos { off + 1 } else { off };
            rebuilt.push_str(&format!("{shifted:010}{}\n", &line[10..]));
        } else {
            if trimmed == "startxref" {
                next_is_startxref = true;
            }
            rebuilt.push_str(line);
            rebuilt.push('\n');
        }
    }
    eol_bytes.truncate(xref_pos);
    eol_bytes.extend_from_slice(rebuilt.as_bytes());
    fs::write(&enc_with_eol, &eol_bytes).unwrap();

    let mut edits =
        opened(PilotEdit::unlock(&enc_with_eol, &store, Some(&secret(SENTINEL))).unwrap());
    let copy = working(&edits);
    let copy_text = text(&copy);
    assert!(
        copy_text.contains("Page number 1") && copy_text.contains("Page number 2"),
        "unlocked copy lost page text: {copy_text:?}"
    );
    let revision = engine::file_revision(&copy).unwrap();
    edits
        .import(PilotEdit::read_annotations(&copy).unwrap(), &revision)
        .unwrap();
    let pages = boxes(&copy);
    edits
        .highlight(
            0,
            pages[0],
            &[[30., 130., 200., 130., 30., 100., 200., 100.]],
        )
        .unwrap();
    edits.save(None, &revision, &pages).unwrap();
    assert_qpdf_ok(&enc_with_eol);
    assert!(has_page1_highlight(&enc_with_eol));
    let saved_text = text(&enc_with_eol);
    assert!(saved_text.contains("Page number 1") && saved_text.contains("Page number 2"));
    edits.retire(false).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn automatic_repair_on_save_refuses_to_resurrect_freed_annotation() {
    let (docs, store) = root("freed-annot-no-resurrect");
    let source = docs.join("freed-annot.pdf");

    // Revision 1: page with /Annots [8 0 R], annotation 8, stream 4 with wrong /Length,
    // and unrelated object 9. Revision 2: frees annotation 8 and corrupts object 9's offset.
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let objects: [(u32, &str); 6] = [
        (1, "<< /Type /Catalog /Pages 2 0 R >>"),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        (
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R /Annots [8 0 R] >>",
        ),
        (4, "<< /Length 9999 >>\nstream\n0 0 50 50 re f\nendstream"),
        (
            8,
            "<< /Type /Annot /Subtype /Highlight /Rect [10 10 80 30] /QuadPoints [10 30 80 30 10 10 80 10] /Contents (Freed secret) >>",
        ),
        (9, "<< /Extra true >>"),
    ];
    let mut offsets = Vec::new();
    for (num, body) in objects {
        offsets.push((num, pdf.len()));
        pdf.extend_from_slice(format!("{num} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let first_xref = pdf.len();
    pdf.extend_from_slice(b"xref\n0 1\n0000000000 65535 f \n");
    for &(num, off) in &offsets {
        pdf.extend_from_slice(format!("{num} 1\n{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size 10 /Root 1 0 R >>\nstartxref\n{first_xref}\n%%EOF\n").as_bytes(),
    );
    let bad_offset = offsets[0].1 + 5;
    let second_xref = pdf.len();
    pdf.extend_from_slice(
        format!(
            "xref\n8 1\n0000000000 00001 f \n9 1\n{bad_offset:010} 00000 n \ntrailer\n<< /Size 10 /Root 1 0 R /Prev {first_xref} >>\nstartxref\n{second_xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    fs::write(&source, &pdf).unwrap();

    // Opening reads zero live annotations (freed annotation 8 is not shown), and repair_open
    // refuses to publish a rebuild that would resurrect freed annotation 8.
    let existing = PilotEdit::read_annotations(&source).unwrap();
    assert!(existing.is_empty(), "freed annotation must not be read");
    let open_err = match PilotEdit::repair_open(&source, &store) {
        Ok(_) => panic!("repair_open must refuse a rebuild that resurrects freed annotation 8"),
        Err(err) => err,
    };
    assert_eq!(open_err.code, "corrupt-xref", "repair_open: {open_err:?}");
    let (mut edits, revision, pages) = open_with_page1_highlight_pages(&source, &store, 1);

    // In-place Save / Repair PDF and Save refuse without touching the original (unreadable
    // object 9 makes signature inspection fail closed -> "save-as"), and Save As to a new path
    // under both automatic repair (repair=false) and explicit Repair PDF and Save (repair=true)
    // refuses with "corrupt-xref" rather than publishing a rebuild that resurrects annotation 8.
    let copy = docs.join("freed-annot-copy.pdf");
    for (target, repair, expected_code) in [
        (None, false, "save-as"),
        (None, true, "save-as"),
        (Some(copy.as_path()), false, "corrupt-xref"),
        (Some(copy.as_path()), true, "corrupt-xref"),
    ] {
        let ticket = edits
            .begin_save(target, &revision, pages.clone(), repair)
            .unwrap();
        let err = edits.finish_save(ticket.run()).unwrap_err();
        assert_eq!(
            err.code, expected_code,
            "target={target:?} repair={repair}: {err:?}"
        );
        assert!(!copy.exists(), "must not publish {copy:?}");
        assert_eq!(fs::read(&source).unwrap(), pdf);
        assert!(edits.dirty());
        assert_eq!(edits.live().count(), 1);
    }
    edits.retire(true).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn healthy_pdf_with_long_comment_before_endobj_saves_incrementally() {
    let (docs, store) = root("long-comment-save");
    let source = docs.join("long-comment.pdf");
    let comment = format!("% {}\n", "c".repeat(400));
    let stream_body = b"0 0 50 50 re f";
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{}\nendstream\n{comment}",
            stream_body.len(),
            std::str::from_utf8(stream_body).unwrap(),
        ),
    ];
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        let sep = if body.ends_with('\n') { "" } else { "\n" };
        pdf.extend_from_slice(format!("{} 0 obj\n{body}{sep}endobj\n", i + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for off in &offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    fs::write(&source, &pdf).unwrap();

    let (mut edits, revision, pages) = open_with_page1_highlight_pages(&source, &store, 1);
    let ticket = edits.begin_save(None, &revision, pages, false).unwrap();
    edits.finish_save(ticket.run()).unwrap();
    let saved = fs::read(&source).unwrap();
    assert!(
        saved.starts_with(&pdf) && saved.len() > pdf.len(),
        "healthy long-comment PDF must save via incremental append, not repair"
    );
    assert_qpdf_ok(&source);
    assert!(has_page1_highlight(&source));
    edits.retire(false).unwrap();
}
