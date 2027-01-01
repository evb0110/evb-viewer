//! Combine, images import and Optimize against the real engine, without a window (M18 piece 3b). Run as
//! `page_process_tests` are: evb-engine beside the test executable, `EVB_PAGES_CHECK_DIR` naming a fresh
//! folder and `EVB_NEXT_STORE_DIR` a fresh absolute store folder; `pdftotext` and `qpdf` read the
//! results back independently.
use super::{
    PageOp, PilotEdit, combine,
    optimize::{self, Optimized},
};
use crate::{
    engine,
    jobs::{self, Storage::Scratch},
    layout::PageBox,
    store::Store,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

fn root(name: &str) -> (PathBuf, Store) {
    let docs = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap()).join(name);
    fs::create_dir_all(&docs).unwrap();
    let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
    (docs, Store::open(&stores.join(name)).unwrap())
}

/// `count` pages of 300 by 200 points reading "<label> N"; `extra` objects go into the catalog.
pub(super) fn pdf(path: &Path, label: &str, count: usize, catalog_extra: &str, extra: &[&str]) {
    let mut objects = vec![
        format!("<< /Type /Catalog /Pages 2 0 R {catalog_extra} >>"),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {count} >>",
            (0..count)
                .map(|i| format!("{} 0 R", 4 + 2 * i))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    for i in 0..count {
        let content = format!("BT /F1 24 Tf 30 100 Td ({label} {}) Tj ET", i + 1);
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
    objects.extend(extra.iter().map(|object| object.to_string()));
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    fs::write(path, out).unwrap();
}

/// A `w` by `h` image with a gradient and a dark band, as PNG or JPEG by its extension.
fn image(path: &Path, w: u32, h: u32) {
    let picture = image::RgbImage::from_fn(w, h, |x, y| {
        if (h / 3..h / 3 + 20).contains(&y) {
            image::Rgb([10, 10, 10])
        } else {
            image::Rgb([
                (x * 255 / w) as u8,
                (y * 255 / h) as u8,
                ((x ^ y) & 0xff) as u8,
            ])
        }
    });
    picture.save(path).unwrap();
}

fn texts(pdf: &Path) -> Vec<String> {
    let out = Command::new("pdftotext")
        .arg(pdf)
        .arg("-")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split('\u{c}')
        .map(|page| page.trim().to_owned())
        .collect::<Vec<_>>()
        .into_iter()
        .take(engine::read_page_sizes(pdf).unwrap().pages.len())
        .collect()
}

fn widths(pdf: &Path) -> Vec<f64> {
    engine::read_page_sizes(pdf)
        .unwrap()
        .pages
        .iter()
        .map(|page| (page.width_points * 1000.).round() / 1000.)
        .collect()
}

fn qpdf_check(pdf: &Path) -> bool {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let has_pdf_ext = pdf
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
    let staged = if has_pdf_ext {
        None
    } else {
        // Strict qpdf AppArmor profiles (e.g. Ubuntu 26.04 / qpdf 12.3.2) permit
        // reads only for recognized extensions (.pdf/.qdf/.json) and deny
        // extensionless engine scratch outputs named `output`. Stage an exact
        // byte copy with a `.pdf` suffix in the test check directory.
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("qpdf-check-{}-{id}.pdf", std::process::id());
        let copy = env::var_os("EVB_PAGES_CHECK_DIR")
            .map(PathBuf::from)
            .map_or_else(
                || pdf.with_extension("qpdf-check.pdf"),
                |dir| dir.join(name),
            );
        fs::copy(pdf, &copy).unwrap();
        Some(copy)
    };
    let target = staged.as_deref().unwrap_or(pdf);
    let out = Command::new("qpdf")
        .arg("--check")
        .arg(target)
        .output()
        .unwrap();
    if let Some(copy) = staged {
        let _ = fs::remove_file(copy);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let ok = out.status.success() && !stdout.contains("WARNING") && !stderr.contains("WARNING");
    if !ok {
        eprintln!(
            "qpdf --check {} failed (status {:?}):\nstdout: {stdout}\nstderr: {stderr}",
            pdf.display(),
            out.status.code()
        );
    }
    ok
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, qpdf and pdftotext"]
fn combine_keeps_the_order_matches_image_widths_and_opens_unsaved() {
    let (docs, store) = root("combine");
    let a = docs.join("a.pdf");
    pdf(&a, "Alpha", 2, "", &[]);
    let b = docs.join("b.pdf");
    pdf(&b, "Bravo", 1, "", &[]);
    let png = docs.join("wide.png");
    image(&png, 800, 400);
    let jpg = docs.join("tall.jpg");
    image(&jpg, 300, 600);
    let inputs = vec![a.clone(), png.clone(), b.clone(), jpg.clone()];
    let originals: Vec<Vec<u8>> = inputs.iter().map(|path| fs::read(path).unwrap()).collect();
    let supervisor = jobs::app().unwrap();
    let stop = jobs::Stop::default();
    let strings = crate::shell::catalog::Strings::default();
    let mut seen = Vec::new();
    let name = combine::combined_name(&inputs);
    let id = "finished-combined";
    let storage = jobs::Storage::Result(
        docs.clone(),
        serde_json::json!({"id":id,"kind":"combine","name":name}),
    );
    let output = combine::combine(&supervisor, 1, &inputs, true, storage, &stop, &mut |at| {
        seen.push((at.fraction(), at.line(&strings)))
    })
    .unwrap();
    assert!(output.losses.is_empty());
    let output = output.output;
    assert_eq!(
        texts(&output.path),
        ["Alpha 1", "Alpha 2", "", "Bravo 1", ""],
        "the files in the order given"
    );
    assert_eq!(widths(&output.path), [300., 300., 595.276, 300., 595.276]);
    assert!(qpdf_check(&output.path));
    assert!(
        seen.iter()
            .filter_map(|(fraction, _)| *fraction)
            .is_sorted(),
        "{seen:?}"
    );
    let lines: Vec<&str> = seen.iter().map(|(_, line)| line.as_str()).collect();
    assert!(lines.contains(&"File 3 of 4"), "{lines:?}");
    assert_eq!(
        lines[lines.len() - 2..],
        ["Writing the PDF…", "Opening document…"]
    );
    let plain = combine::combine(&supervisor, 1, &inputs, false, Scratch, &stop, &mut |_| {})
        .unwrap()
        .output;
    assert_ne!(
        widths(&plain.path)[2],
        595.276,
        "image pages keep their own size"
    );

    // The result is a new unsaved document whose Save proposes `combined-<ms>.pdf` beside the first.
    assert!(
        name.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("combined-")
    );
    assert_eq!(name.parent(), Some(docs.as_path()));
    // The private copy hits a full disk. Opening the waiting result after freeing
    // space recovers the complete PDF without converting the inputs again.
    use crate::{jobs::checkpoint::waiting, store::drill::testing};
    testing::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    let made = PilotEdit::adopt_result(&store, name.clone(), &output, id.into());
    testing::clear();
    assert!(made.is_err());
    drop(output);
    jobs::cleanup_done();
    let mut results = jobs::Output::recover(&docs, &store);
    assert_eq!(results.len(), 1);
    let (dir, receipt) = results.pop().unwrap();
    let edits = waiting::act(&store, &dir, receipt.unwrap(), false, |selected| {
        let waiting::Selected::Pdf { file, id } = selected else {
            panic!()
        };
        PilotEdit::generated_as(&store, name.clone(), file, Some(id))
            .map_err(|e| std::io::Error::other(e.to_string()))
    })
    .unwrap()
    .unwrap();
    assert_eq!(
        texts(&edits.working().unwrap().path),
        ["Alpha 1", "Alpha 2", "", "Bravo 1", ""]
    );
    assert!(jobs::Output::recover(&docs, &store).is_empty());
    assert!(edits.dirty() && edits.needs_save_as() && !name.exists());
    assert_eq!(
        combine::combined_name(std::slice::from_ref(&png)),
        docs.join("wide.pdf")
    );
    for (path, bytes) in inputs.iter().zip(originals) {
        assert_eq!(
            fs::read(path).unwrap(),
            bytes,
            "{} is not written",
            path.display()
        );
    }

    // A stop before or during the run makes nothing; an unsupported file is refused.
    let stopped = jobs::Stop::default();
    stopped.stop();
    assert!(matches!(
        combine::combine(
            &supervisor,
            1,
            &inputs,
            false,
            Scratch,
            &stopped,
            &mut |_| {}
        ),
        Err(None)
    ));
    let text = docs.join("notes.txt");
    fs::write(&text, "x").unwrap();
    assert!(matches!(
        combine::combine(
            &supervisor,
            1,
            &[a, text],
            false,
            Scratch,
            &stop,
            &mut |_| {}
        ),
        Err(Some(_))
    ));
    edits.retire(true).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, qpdf and pdftotext"]
fn images_insert_as_pages_in_their_order_and_undo_removes_them() {
    let (docs, store) = root("insert-images");
    let source = docs.join("book.pdf");
    pdf(&source, "Page", 3, "", &[]);
    let original = fs::read(&source).unwrap();
    let png = docs.join("plate.png");
    image(&png, 600, 400);
    let jpg = docs.join("photo.jpg");
    image(&jpg, 400, 600);
    let revision = engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
        .unwrap();
    let boxes = |path: &Path| -> Arc<[PageBox]> {
        engine::read_page_sizes(path)
            .unwrap()
            .pages
            .iter()
            .map(|page| PageBox {
                view_box: [0., 0., page.width_points, page.height_points],
                rotation: page.rotation as u16,
                user_unit: page.user_unit,
            })
            .collect()
    };
    let op = PageOp::Insert {
        after: 1,
        sources: vec![png, jpg],
    };
    let ticket = edits.begin_pages(op, &revision, boxes(&source)).unwrap();
    edits.finish_pages(ticket.run()).unwrap();
    let current = edits.working().unwrap().path.clone();
    assert_eq!(texts(&current), ["Page 1", "", "", "Page 2", "Page 3"]);
    assert!(qpdf_check(&current));
    assert_eq!(
        fs::read(&source).unwrap(),
        original,
        "only a Save writes the file"
    );
    assert!(edits.undo());
    let current = edits
        .working()
        .map_or_else(|| source.clone(), |lease| lease.path.clone());
    assert_eq!(texts(&current), ["Page 1", "Page 2", "Page 3"]);
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, qpdf and pdftotext"]
fn a_damaged_list_of_attached_files_is_named_when_combined_or_inserted() {
    let (docs, store) = root("damaged-attachments");
    let source = docs.join("book.pdf");
    pdf(&source, "Page", 1, "", &[]);
    let damaged = docs.join("damaged.pdf");
    let list = "/Names << /EmbeddedFiles << /Names [(lost) 99 0 R] >> >>";
    pdf(&damaged, "Damaged", 1, list, &[]);
    let expected = [combine::FileLoss {
        file: "damaged.pdf".into(),
        lost: combine::Lost::Attachments,
    }];
    let png = docs.join("plate.png");
    image(&png, 60, 40);
    // The place among the files counts the images of one run too.
    let list = [png.clone(), png, source.clone(), damaged.clone()];
    let supervisor = jobs::app().unwrap();
    let stop = jobs::Stop::default();
    let combined =
        combine::combine(&supervisor, 1, &list, false, Scratch, &stop, &mut |_| {}).unwrap();
    assert_eq!(combined.losses, expected);

    let revision = engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
        .unwrap();
    let op = PageOp::Insert {
        after: 1,
        sources: vec![damaged],
    };
    let page = PageBox {
        view_box: [0., 0., 300., 200.],
        rotation: 0,
        user_unit: 1.,
    };
    let ticket = edits.begin_pages(op, &revision, vec![page].into()).unwrap();
    let done = edits.finish_pages(ticket.run()).unwrap();
    assert!(matches!(done, super::pages::Paged::Done { losses, .. } if losses == expected));
    edits.retire(true).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn inserting_several_files_names_the_one_that_cannot_be_read() {
    let (docs, store) = root("insert-damaged");
    let source = docs.join("book.pdf");
    pdf(&source, "Page", 1, "", &[]);
    let good = docs.join("plate.png");
    image(&good, 60, 40);
    let broken = |name: &str, head: &[u8]| {
        let path = docs.join(name);
        fs::write(&path, [head, b" and nothing more"].concat()).unwrap();
        path
    };
    let picture = broken("broken.png", b"\x89PNG\r\n\x1a\n");
    let document = broken("broken.pdf", b"%PDF-1.4\n");
    let scan = broken("broken.djvu", b"AT&TFORM\0\0\0\x20DJVU");
    for (sources, named) in [
        (vec![good.clone(), picture.clone()], "broken.png"),
        (vec![source.clone(), picture], "broken.png"),
        (vec![good.clone(), document], "broken.pdf"),
        (vec![good, scan], "broken.djvu"),
    ] {
        let revision = engine::file_revision(&source).unwrap();
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        edits
            .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
            .unwrap();
        let op = PageOp::Insert { after: 1, sources };
        let page = PageBox {
            view_box: [0., 0., 300., 200.],
            rotation: 0,
            user_unit: 1.,
        };
        let ticket = edits.begin_pages(op, &revision, vec![page].into()).unwrap();
        let error = edits.finish_pages(ticket.run()).err().unwrap();
        assert_eq!((error.code.as_str(), &*error.message), ("input", named));
        edits.retire(true).unwrap();
    }
}

/// `pdf` with one more index entry, for an unused number, that points at another object.
fn with_dead_entry(pdf: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(pdf);
    let after = |key: &str| text.rsplit(key).next().unwrap().trim_start();
    let word = |text: &str| -> String { text.chars().take_while(char::is_ascii_digit).collect() };
    let (previous, root, size) = (
        word(after("startxref")),
        word(after("/Root")),
        word(after("/Size")),
    );
    let target = pdf
        .windows(8)
        .position(|bytes| bytes == b"\n1 0 obj")
        .unwrap()
        + 1;
    let next = size.parse::<u32>().unwrap() + 1;
    let mut damaged = pdf.to_vec();
    damaged.push(b'\n');
    let start = damaged.len();
    damaged.extend(
        format!(
            "xref\n{size} 1\n{target:010} 00000 n \ntrailer\n<< /Size {next} /Root {root} 0 R /Prev {previous} >>\nstartxref\n{start}\n%%EOF\n"
        )
        .bytes(),
    );
    damaged
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, qpdf and pdftotext"]
fn optimize_offers_a_smaller_valid_copy_and_refuses_what_it_must_not_rewrite() {
    let (docs, store) = root("optimize");
    let supervisor = jobs::app().unwrap();
    let stop = jobs::Stop::default();
    // A scan-like PDF: two large photographic pages, losslessly compressed.
    let pages: Vec<PathBuf> = (0..2)
        .map(|index| {
            let path = docs.join(format!("scan-{index}.png"));
            image(&path, 1700, 2200);
            path
        })
        .collect();
    let scan = combine::combine(&supervisor, 1, &pages, false, Scratch, &stop, &mut |_| {})
        .unwrap()
        .output;
    let source = docs.join("scan.pdf");
    fs::copy(&scan.path, &source).unwrap();
    let original = fs::read(&source).unwrap();
    let ready = optimize::optimize(
        &supervisor,
        1,
        &source,
        &optimize::Choice::Preset(3),
        false,
        &stop,
        &mut |_, _| {},
    )
    .unwrap();
    let Optimized::Ready(candidate) = ready else {
        panic!("a smaller copy");
    };
    assert!(candidate.optimized < candidate.original && candidate.pages == 2);
    assert_eq!(candidate.original, original.len() as u64);
    // Save Copy never writes the document's own file, and writes a new one whole.
    let strings = crate::shell::catalog::Strings::default();
    assert!(
        crate::output::pdf_copy::PdfCopy::select(
            source.clone(),
            &[source.as_path()],
            store.root(),
            &strings
        )
        .is_err()
    );
    let copy = docs.join(optimize::copy_name(&source));
    crate::output::pdf_copy::PdfCopy::select(
        copy.clone(),
        &[source.as_path()],
        store.root(),
        &strings,
    )
    .unwrap()
    .write(&candidate.output.path, &strings)
    .unwrap();
    assert!(qpdf_check(&copy));
    assert_eq!(engine::read_page_sizes(&copy).unwrap().pages.len(), 2);
    assert_eq!(fs::metadata(&copy).unwrap().len(), candidate.optimized);
    assert_eq!(
        fs::read(&source).unwrap(),
        original,
        "the source is never written"
    );
    assert!(
        fs::read_dir(&docs)
            .unwrap()
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp")),
        "no staged file is left"
    );

    // Another program left an index entry that names an object the file no longer has. The document
    // opens, so Optimize answers from its repaired copy, with the document's own size.
    let damaged = docs.join("damaged.pdf");
    fs::write(&damaged, with_dead_entry(&original)).unwrap();
    let size = fs::metadata(&damaged).unwrap().len();
    let inspected = optimize::inspect(&damaged).unwrap();
    assert_eq!((inspected.file_bytes, inspected.page_count), (size, 2));
    let Ok(Optimized::Ready(candidate)) = optimize::optimize(
        &supervisor,
        1,
        &damaged,
        &optimize::Choice::Preset(3),
        false,
        &stop,
        &mut |_, _| {},
    ) else {
        panic!("a smaller copy of the damaged file");
    };
    assert_eq!((candidate.original, candidate.pages), (size, 2));
    assert!(qpdf_check(&candidate.output.path));
    // Stop ends the repair itself, and a file replaced meanwhile is never taken for the document.
    let revision = engine::file_revision(&damaged).unwrap();
    let asked = std::cell::Cell::new(0);
    let stopped = optimize::repaired(&damaged, &revision, &|| asked.replace(asked.get() + 1) > 0);
    assert_eq!(stopped.err().unwrap().code, "cancelled");
    assert_eq!(asked.get(), 2, "the running engine was ended, not awaited");
    fs::write(&damaged, with_dead_entry(&with_dead_entry(&original))).unwrap();
    let replaced = optimize::repaired(&damaged, &revision, &|| false);
    assert_eq!(replaced.err().unwrap().code, "revision");

    // A small text PDF has nothing to shrink losslessly.
    let text = docs.join("text.pdf");
    pdf(&text, "Text", 1, "", &[]);
    let lossless = optimize::optimize(
        &supervisor,
        1,
        &text,
        &optimize::Choice::Preset(0),
        false,
        &stop,
        &mut |_, _| {},
    );
    assert!(
        matches!(
            lossless,
            Ok(Optimized::NotSmaller { .. }) | Ok(Optimized::Ready(_))
        ),
        "a valid outcome"
    );

    // Signed and encrypted PDFs are refused, and say why.
    let signed = docs.join("signed.pdf");
    pdf(
        &signed,
        "Signed",
        1,
        "/AcroForm << /Fields [7 0 R] /SigFlags 3 >>",
        &[
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Sig1) /Rect [0 0 0 0] /P 4 0 R /V 8 0 R >>",
            "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange [0 10 20 30] /Contents <00112233> >>",
        ],
    );
    assert!(matches!(
        optimize::optimize(
            &supervisor,
            1,
            &signed,
            &optimize::Choice::Preset(0),
            false,
            &stop,
            &mut |_, _| {}
        ),
        Ok(Optimized::Ineligible("signed"))
    ));
    let encrypted = docs.join("encrypted.pdf");
    let status = Command::new("qpdf")
        .args(["--encrypt", "", "owner-pw", "256", "--"])
        .arg(&text)
        .arg(&encrypted)
        .status()
        .unwrap();
    assert!(status.success());
    let refused = optimize::optimize(
        &supervisor,
        1,
        &encrypted,
        &optimize::Choice::Preset(0),
        false,
        &stop,
        &mut |_, _| {},
    );
    assert!(
        matches!(
            refused,
            Ok(Optimized::Ineligible("encrypted")) | Err(Some(_))
        ),
        "an encrypted PDF is never rewritten"
    );
    let stopped = jobs::Stop::default();
    stopped.stop();
    assert!(matches!(
        optimize::optimize(
            &supervisor,
            1,
            &source,
            &optimize::Choice::Preset(0),
            false,
            &stopped,
            &mut |_, _| {}
        ),
        Err(None)
    ));
}

fn fixture(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures")
        .join(relative)
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, qpdf and pdftotext"]
fn every_format_combines_with_pdfs_and_indirect_djvu_and_a_corrupt_file_is_named() {
    let (docs, _store) = root("formats");
    let supervisor = jobs::app().unwrap();
    let stop = jobs::Stop::default();
    let w01 = |name: &str| fixture(&format!("browser/image-combine-w01/{name}"));
    let png = docs.join("plate.png");
    image(&png, 320, 200);
    let book = docs.join("book.pdf");
    pdf(&book, "Book", 2, "", &[]);
    let djvu = fixture("djvu/sources/indirect/index.djvu");
    let pages = |inputs: &[PathBuf]| {
        let output = combine::combine(&supervisor, 1, inputs, false, Scratch, &stop, &mut |_| {})
            .unwrap()
            .output;
        assert!(qpdf_check(&output.path), "{inputs:?}");
        engine::read_page_sizes(&output.path).unwrap().pages.len()
    };
    // Each format on its own: one page each, two for the two-frame TIFF.
    let singles = [
        (png.clone(), 1),
        (w01("jpeg-exif-orient6.jpg"), 1),
        (fixture("scan-cleanup-mrc/bg.jp2"), 1),
        (w01("tiff-two-frame.tif"), 2),
        (w01("bmp-24-300dpi.bmp"), 1),
        (w01("webp-lossless.webp"), 1),
        (w01("gif-static.gif"), 1),
    ];
    for (input, expected) in &singles {
        assert_eq!(
            pages(std::slice::from_ref(input)),
            *expected,
            "{}",
            input.display()
        );
    }
    // An indirect DjVu converts with its components first, as BASE does.
    let djvu_pages = pages(std::slice::from_ref(&djvu));
    assert!(djvu_pages >= 1);
    // Mixed PDF, images and DjVu in one list, in its order.
    let mixed: Vec<PathBuf> = std::iter::once(book.clone())
        .chain(singles.iter().map(|(input, _)| input.clone()))
        .chain(std::iter::once(djvu.clone()))
        .collect();
    let output = combine::combine(&supervisor, 1, &mixed, true, Scratch, &stop, &mut |_| {})
        .unwrap()
        .output;
    let total = 2 + singles.iter().map(|(_, n)| n).sum::<usize>() + djvu_pages;
    assert_eq!(
        engine::read_page_sizes(&output.path).unwrap().pages.len(),
        total
    );
    assert_eq!(&texts(&output.path)[..2], ["Book 1", "Book 2"]);
    assert!(qpdf_check(&output.path));

    // A corrupt file in the middle: nothing is made, the file is named, every input is untouched.
    let list = [
        w01("gif-static.gif"),
        w01("bad-truncated.webp"),
        w01("bmp-24-300dpi.bmp"),
    ];
    let before: Vec<Vec<u8>> = list.iter().map(|path| fs::read(path).unwrap()).collect();
    let refused = combine::combine(&supervisor, 1, &list, false, Scratch, &stop, &mut |_| {});
    let Err(Some(error)) = refused else {
        panic!("a corrupt file refuses the combine");
    };
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("input", "bad-truncated.webp")
    );
    for (path, bytes) in list.iter().zip(before) {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    // The same list without it combines.
    assert_eq!(pages(&[list[0].clone(), list[2].clone()]), 2);
    // Images inserted as pages take the same conversion, DjVu included.
    let (_scratch, one, _) = combine::one_pdf(&[w01("webp-lossy.webp"), djvu]).unwrap();
    assert_eq!(
        engine::read_page_sizes(&one).unwrap().pages.len(),
        1 + djvu_pages
    );

    // A DjVu whose text cannot be read is named with its page, combined or inserted.
    let mut bytes = fs::read(fixture("djvu/sources/search-marker.djvu")).unwrap();
    let at = bytes.windows(4).position(|id| id == b"TXTz").unwrap();
    // Read as plain text, the packed bytes claim far more than they hold.
    bytes[at + 3] = b'a';
    let damaged = docs.join("damaged.djvu");
    fs::write(&damaged, bytes).unwrap();
    let list = [book, damaged];
    let expected = [combine::FileLoss {
        file: "damaged.djvu".into(),
        lost: combine::Lost::Text(vec![1]),
    }];
    let combined =
        combine::combine(&supervisor, 1, &list, false, Scratch, &stop, &mut |_| {}).unwrap();
    assert_eq!(combined.losses, expected);
    assert_eq!(combine::one_pdf(&list).unwrap().2, expected);
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, qpdf and pdftotext"]
fn optimize_on_the_typeset_photo_control_meets_the_ledger_checks() {
    let (docs, store) = root("optimize-control");
    let supervisor = jobs::app().unwrap();
    let stop = jobs::Stop::default();
    // P04's control with compressible areas and image content (section 18 fixtures).
    let source = docs.join("optimize-typeset-photo.pdf");
    fs::copy(fixture("optimize-typeset-photo.pdf"), &source).unwrap();
    let original = fs::read(&source).unwrap();

    // The inspection before a run: one 600 DPI JPEG page, High quality recommended, nothing refused.
    let found = optimize::inspect(&source).unwrap();
    assert_eq!(
        (found.page_count, found.image_count, found.ineligible),
        (1, 1, None)
    );
    assert_eq!(found.recommended, Some(1), "highQuality");
    assert_eq!(found.file_bytes, original.len() as u64);
    assert!(found.image_share() > 0.9);

    // Lossless cannot shrink an already-compressed photo: a same-size copy is never offered.
    let lossless = optimize::Choice::Preset(0);
    match optimize::optimize(
        &supervisor,
        1,
        &source,
        &lossless,
        false,
        &stop,
        &mut |_, _| {},
    )
    .unwrap()
    {
        Optimized::Ready(candidate) => {
            eprintln!("control: lossless ready {}", candidate.optimized);
            assert!(candidate.optimized < candidate.original)
        }
        declined @ Optimized::NotSmaller { .. } => {
            eprintln!("control: lossless declined as not smaller");
            let (key, suggestion) = optimize::declined(&declined, &lossless, Some(&found));
            assert_eq!(
                (key, suggestion),
                (
                    "optimizePdf.notice.losslessNothing",
                    Some("switchToHighQuality")
                )
            );
        }
        _ => panic!("a valid outcome"),
    }

    // The recommended preset: smaller, valid, measured; structure and text kept; pixels close.
    let high = optimize::Choice::Preset(1);
    let Optimized::Ready(candidate) =
        optimize::optimize(&supervisor, 1, &source, &high, false, &stop, &mut |_, _| {}).unwrap()
    else {
        panic!("High quality shrinks a 600 DPI photo");
    };
    let copy = &candidate.output.path;
    assert!(candidate.optimized < candidate.original);
    assert_eq!(
        fs::metadata(copy).unwrap().len(),
        candidate.optimized,
        "measured output"
    );
    assert!(qpdf_check(copy));
    assert_eq!(texts(copy), texts(&source), "the text layer is kept");
    let boxes = |path: &Path| {
        engine::read_page_sizes(path)
            .unwrap()
            .pages
            .iter()
            .map(|page| (page.width_points, page.height_points, page.rotation))
            .collect::<Vec<_>>()
    };
    assert_eq!(boxes(copy), boxes(&source), "page geometry is kept");
    let (before, after) = optimize::render_pair(&source, copy, 1).unwrap();
    assert!(!before.partial && !after.partial);
    let lossy = optimize::difference(&before.image, &after.image).unwrap();
    assert!(lossy < 6., "decoded pixels stay close: {lossy}");
    assert_eq!(candidate.preview_pages(found.sample_page)[0], 1);
    eprintln!(
        "control: original {} high {} difference {lossy:.3}",
        candidate.original, candidate.optimized
    );

    // The reader's own settings: grayscale at 100 DPI, quality 40, smaller than High quality's copy.
    let mut values = optimize::Settings::of_preset(1);
    values.max_dpi = Some(100);
    values.jpeg_quality = 40;
    values.color = 1;
    let custom = optimize::Choice::Custom(values);
    let Optimized::Ready(gray) = optimize::optimize(
        &supervisor,
        1,
        &source,
        &custom,
        false,
        &stop,
        &mut |_, _| {},
    )
    .unwrap() else {
        panic!("custom settings shrink further");
    };
    assert!(gray.optimized < candidate.optimized);
    eprintln!("control: custom grayscale 100 DPI q40 {}", gray.optimized);
    let (_, after) = optimize::render_pair(&source, &gray.output.path, 1).unwrap();
    assert!(!after.partial);
    let colored = after
        .image
        .pixels()
        .filter(|p| p[0].abs_diff(p[1]) > 12 || p[1].abs_diff(p[2]) > 12)
        .count();
    assert!(
        colored * 100 < after.image.pixels().len(),
        "grayscale output: {colored} coloured pixels"
    );

    // A run stopped while it works makes nothing.
    let stopping = jobs::Stop::default();
    let held = stopping.clone();
    let stopped = optimize::optimize(
        &supervisor,
        1,
        &source,
        &high,
        false,
        &stopping,
        &mut |_, _| held.stop(),
    );
    assert!(matches!(stopped, Err(None)), "a stop during the run wins");

    // A destination that cannot be written writes nothing and leaves the source.
    let strings = crate::shell::catalog::Strings::default();
    let missing = docs.join("missing-folder").join("copy.pdf");
    assert!(
        crate::output::pdf_copy::PdfCopy::select(
            missing.clone(),
            &[source.as_path()],
            store.root(),
            &strings
        )
        .and_then(|target| target.write(copy, &strings))
        .is_err()
    );
    assert!(!missing.exists());
    assert_eq!(
        fs::read(&source).unwrap(),
        original,
        "the source is never written"
    );
}

/// Whether a stop in the first quarter of a conversion waited for the end of the process and the
/// clean-up only, not for the work. A loaded machine takes longer for both, so the limit follows
/// `whole`, the time the same conversion takes here when it is left alone.
fn stopped_at_once(waited: Duration, whole: Duration) -> bool {
    waited < whole / 4
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, qpdf and djvulibre"]
fn cancel_stops_a_long_djvu_conversion_at_once_and_leaves_no_scratch() {
    let (docs, _store) = root("combine-cancel");
    let run = |command: &str, args: &[&str]| {
        let status = Command::new(command)
            .args(args)
            .current_dir(&docs)
            .status()
            .unwrap();
        assert!(status.success(), "{command} {args:?}");
    };
    // One large photographic page, repeated: seconds of decoding per few pages.
    let mut picture = b"P6 3000 4000 255\n".to_vec();
    for (x, y) in (0..4000u32).flat_map(|y| (0..3000u32).map(move |x| (x, y))) {
        let v = (x / 3).wrapping_mul(2_654_435_761) ^ (y / 3).wrapping_mul(2_246_822_519);
        picture.extend_from_slice(&v.to_be_bytes()[..3]);
    }
    fs::write(docs.join("page.ppm"), picture).unwrap();
    run("c44", &["page.ppm", "page.djvu"]);
    const PAGES: usize = 8;
    let pages: Vec<String> = (0..PAGES).map(|n| format!("p{n:03}.djvu")).collect();
    for page in &pages {
        fs::copy(docs.join("page.djvu"), docs.join(page)).unwrap();
    }
    let mut args = vec!["-c", "bundled.djvu"];
    args.extend(pages.iter().map(String::as_str));
    run("djvm", &args);
    fs::create_dir_all(docs.join("indirect")).unwrap();
    run("djvmcvt", &["-i", "bundled.djvu", "indirect", "index.djvu"]);
    // The two books hold them now.
    for page in &pages {
        fs::remove_file(docs.join(page)).unwrap();
    }
    let book = docs.join("book.pdf");
    pdf(&book, "Book", 2, "", &[]);

    // Its own scratch folder: the one of the app also holds the jobs of the tests beside this one.
    let jobs_root = docs.join("jobs");
    let supervisor = jobs::Supervisor::new(jobs::Config {
        root: jobs_root.clone(),
        ..jobs::Config::for_app().unwrap()
    });
    let scratch = || {
        // Combine drops the intermediate PDF of an indirect book on return.
        // Its workspace and the final output's are removed off the caller.
        jobs::cleanup_done();
        fs::read_dir(&jobs_root)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(jobs::scratch::PREFIX)
            })
            .count()
    };
    let indirect = vec![docs.join("indirect/index.djvu")];
    // Left alone, the conversion ends on its own. Measure it once to judge both stops.
    let started = Instant::now();
    let output = combine::combine(
        &supervisor,
        1,
        &indirect,
        false,
        Scratch,
        &jobs::Stop::default(),
        &mut |_| {},
    )
    .unwrap()
    .output;
    let whole = started.elapsed();
    assert_eq!(scratch(), 1, "indirect works in this folder");
    assert!(engine::read_page_sizes(&output.path).unwrap().pages.len() >= PAGES);
    drop(output);
    assert_eq!(scratch(), 0, "indirect left scratch after success");

    for (name, inputs) in [
        ("indirect", indirect),
        ("mixed", vec![book, docs.join("bundled.djvu")]),
    ] {
        let stop = jobs::Stop::default();
        let asked = std::thread::spawn({
            let stop = stop.clone();
            move || {
                std::thread::sleep(whole / 4);
                let asked = Instant::now();
                stop.stop();
                asked
            }
        });
        let ran = combine::combine(&supervisor, 1, &inputs, false, Scratch, &stop, &mut |_| {});
        let returned = Instant::now();
        let waited = returned.saturating_duration_since(asked.join().unwrap());
        println!("{name}: stopped in {waited:?}, whole {whole:?}");
        assert!(matches!(ran, Err(None)), "{name} ended before the stop");
        assert!(
            stopped_at_once(waited, whole),
            "{name}: {waited:?} of {whole:?}"
        );
        assert_eq!(scratch(), 0, "{name} left scratch");
    }
}

/// `pages` grey pages of noise, each a TIFF picture of its own in one file.
pub(super) fn long_tiff(path: &Path, pages: usize) {
    use std::io::Write;
    let (w, h) = (2400u32, 3200u32);
    let mut noise = 1u32;
    let picture: Vec<u8> = (0..w * h)
        .map(|_| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 28) as u8 * 16
        })
        .collect();
    let mut out = std::io::BufWriter::new(fs::File::create(path).unwrap());
    let mut at = 8u32;
    out.write_all(b"II*\0").unwrap();
    out.write_all(&(at + picture.len() as u32).to_le_bytes())
        .unwrap();
    for page in 0..pages {
        out.write_all(&picture).unwrap();
        let entries: [(u16, u16, u32); 9] = [
            (256, 4, w),
            (257, 4, h),
            (258, 3, 8),
            (259, 3, 1),
            (262, 3, 1),
            (273, 4, at),
            (277, 3, 1),
            (278, 4, h),
            (279, 4, w * h),
        ];
        out.write_all(&(entries.len() as u16).to_le_bytes())
            .unwrap();
        for (tag, kind, value) in entries {
            out.write_all(&tag.to_le_bytes()).unwrap();
            out.write_all(&kind.to_le_bytes()).unwrap();
            out.write_all(&1u32.to_le_bytes()).unwrap();
            out.write_all(&value.to_le_bytes()).unwrap();
        }
        at += w * h + 2 + 9 * 12 + 4;
        let next = if page + 1 < pages { at + w * h } else { 0 };
        out.write_all(&next.to_le_bytes()).unwrap();
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_long_tiff_counts_its_pages_and_cancels_in_the_middle() {
    let (docs, _store) = root("tiff-cancel");
    let file = docs.join("long.tif");
    long_tiff(&file, 24);
    let strings = crate::shell::catalog::Strings::default();
    let supervisor = jobs::app().unwrap();
    // Both ways in: the Combine page and opening the file as a document.
    for way in ["combine", "open"] {
        let inputs = std::slice::from_ref(&file);
        let convert =
            |stop: &jobs::Stop, seen: &mut dyn FnMut(super::combine_progress::Progress)| {
                if way == "combine" {
                    combine::combine(&supervisor, 1, inputs, false, Scratch, stop, seen).map(|_| ())
                } else {
                    combine::one_pdf_reporting(inputs, stop, seen).map(|_| ())
                }
            };
        let started = Instant::now();
        assert!(convert(&jobs::Stop::default(), &mut |_| {}).is_ok());
        let whole = started.elapsed();
        let stop = jobs::Stop::default();
        let mut asked = None;
        let mut lines: Vec<String> = Vec::new();
        let mut last = 0.;
        let started = Instant::now();
        let mut seen = |at: super::combine_progress::Progress| {
            let line = at.line(&strings);
            if let Some(fraction) = at.fraction() {
                assert!(fraction >= last, "{line}: {fraction} after {last}");
                last = fraction;
            }
            if line.starts_with("Page 5 of 24") && asked.is_none() {
                asked = Some(Instant::now());
                stop.stop();
            }
            if lines.is_empty() {
                println!("{way}: first word after {:?}", started.elapsed());
            }
            lines.push(line);
        };
        let ended = convert(&stop, &mut seen);
        let waited = asked.expect("page 5 is told").elapsed();
        println!("{way}: stopped in {waited:?}, whole {whole:?}, after {lines:?}");
        assert!(matches!(ended, Err(None)), "{way} ended before the stop");
        assert!(
            stopped_at_once(waited, whole),
            "{way}: {waited:?} of {whole:?}"
        );
        assert_eq!(lines[0], "Reading pages…");
        assert!(last > 0. && last < 1.);
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn viewed_picture_preserves_all_tiff_pages() {
    let (docs, store) = root("view-tiff");
    let image = docs.join("scan.tiff");
    long_tiff(&image, 2);
    let (edits, _) =
        PilotEdit::convert_picture(&store, &image, &jobs::Stop::default(), &mut |_| {}).unwrap();
    assert_eq!(widths(&edits.working().unwrap().path).len(), 2);
    assert!(!edits.dirty() && edits.needs_save_as());
}

#[test]
#[ignore = "paired image-open timing with evb-engine, EVB_PAGES_CHECK_DIR and EVB_NEXT_STORE_DIR"]
fn viewed_picture_open_timings() {
    let (docs, store) = root("picture-timing");
    let jpeg = docs.join("12mp.jpg");
    image(&jpeg, 4000, 3000);
    let tiff = docs.join("2.tif");
    long_tiff(&tiff, 2);
    for source in [jpeg, tiff] {
        let sources = std::slice::from_ref(&source);
        for index in [0, 1] {
            let start = Instant::now();
            let edits = if index == 0 {
                let (_scratch, pdf, _) = combine::one_pdf(sources).unwrap();
                PilotEdit::generated_in(&store, combine::combined_name(sources), &pdf).unwrap()
            } else {
                PilotEdit::convert_picture(&store, &source, &jobs::Stop::default(), &mut |_| {})
                    .unwrap()
                    .0
            };
            let label = if index == 0 { "generated" } else { "viewed" };
            eprintln!("{source:?} {label} {:?}", start.elapsed());
            assert_eq!(edits.dirty(), index == 0);
            edits.retire(true).unwrap();
        }
    }
}
