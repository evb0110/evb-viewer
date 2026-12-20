//! Combine, images import and Optimize against the real engine, without a window (M18 piece 3b). Run as
//! `page_process_tests` are: evb-engine beside the test executable, `EVB_PAGES_CHECK_DIR` naming a fresh
//! folder and `EVB_NEXT_STORE_DIR` a fresh absolute store folder; `pdftotext` and `qpdf` read the
//! results back independently.
use super::{
    PageOp, PilotEdit, combine,
    optimize::{self, Optimized},
};
use crate::{engine, jobs, layout::PageBox, store::Store};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

fn root(name: &str) -> (PathBuf, Store) {
    let docs = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap()).join(name);
    fs::create_dir_all(&docs).unwrap();
    let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
    (docs, Store::open(&stores.join(name)).unwrap())
}

/// `count` pages of 300 by 200 points reading "<label> N"; `extra` objects go into the catalog.
fn pdf(path: &Path, label: &str, count: usize, catalog_extra: &str, extra: &[&str]) {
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
    let out = Command::new("qpdf")
        .arg("--check")
        .arg(pdf)
        .output()
        .unwrap();
    out.status.success() && !String::from_utf8_lossy(&out.stdout).contains("WARNING")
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
    let mut seen = Vec::new();
    let output = combine::combine(&supervisor, 1, &inputs, true, &stop, &mut |done, total| {
        seen.push((done, total))
    })
    .unwrap();
    assert_eq!(
        texts(&output.path),
        ["Alpha 1", "Alpha 2", "", "Bravo 1", ""],
        "the files in the order given"
    );
    assert_eq!(widths(&output.path), [300., 300., 595.276, 300., 595.276]);
    assert!(qpdf_check(&output.path));
    assert!(
        seen.last().is_some_and(|(done, total)| done == total),
        "{seen:?}"
    );
    let plain = combine::combine(&supervisor, 1, &inputs, false, &stop, &mut |_, _| {}).unwrap();
    assert_ne!(
        widths(&plain.path)[2],
        595.276,
        "image pages keep their own size"
    );

    // The result is a new unsaved document whose Save proposes `combined-<ms>.pdf` beside the first.
    let name = combine::combined_name(&inputs);
    assert!(
        name.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("combined-")
    );
    assert_eq!(name.parent(), Some(docs.as_path()));
    let edits = PilotEdit::generated_in(&store, name.clone(), &output.path).unwrap();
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
        combine::combine(&supervisor, 1, &inputs, false, &stopped, &mut |_, _| {}),
        Err(None)
    ));
    let text = docs.join("notes.txt");
    fs::write(&text, "x").unwrap();
    assert!(matches!(
        combine::combine(&supervisor, 1, &[a, text], false, &stop, &mut |_, _| {}),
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
fn optimize_offers_a_smaller_valid_copy_and_refuses_what_it_must_not_rewrite() {
    let (docs, _store) = root("optimize");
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
    let scan = combine::combine(&supervisor, 1, &pages, false, &stop, &mut |_, _| {}).unwrap();
    let source = docs.join("scan.pdf");
    fs::copy(&scan.path, &source).unwrap();
    let original = fs::read(&source).unwrap();
    let ready = optimize::optimize(
        &supervisor,
        1,
        &source,
        "smallScanned",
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
    assert!(optimize::save_copy(&candidate.output.path, &source, &source).is_err());
    let copy = docs.join(optimize::copy_name(&source));
    optimize::save_copy(&candidate.output.path, &copy, &source).unwrap();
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

    // A small text PDF has nothing to shrink losslessly.
    let text = docs.join("text.pdf");
    pdf(&text, "Text", 1, "", &[]);
    let lossless = optimize::optimize(
        &supervisor,
        1,
        &text,
        "lossless",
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
            "lossless",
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
        "lossless",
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
            "lossless",
            false,
            &stopped,
            &mut |_, _| {}
        ),
        Err(None)
    ));
}
