//! Page operations against the real engine, without a window (M18, section 9.2). Run with evb-engine
//! beside the test executable, `EVB_PAGES_CHECK_DIR` naming a fresh folder and `EVB_NEXT_STORE_DIR` a
//! fresh absolute store folder; `pdftotext` reads the results back independently.
use super::{Margins, PageOp, Paged, PilotEdit};
use crate::{engine, layout::PageBox, store::Store};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

/// A `count`-page PDF, 300 by 200 points, each page reading "Page number N".
fn numbered(path: &Path, count: usize) {
    numbered_opening(path, count, None);
}

/// As `numbered`, opening at zero-based page `opening` when given.
fn numbered_opening(path: &Path, count: usize, opening: Option<usize>) {
    numbered_with_notes(path, count, opening, &[]);
}

fn numbered_with_notes(path: &Path, count: usize, opening: Option<usize>, notes: &[usize]) {
    let catalog = match opening {
        Some(page) => format!(
            "<< /Type /Catalog /Pages 2 0 R /OpenAction [{} 0 R /Fit] >>",
            4 + 2 * page
        ),
        None => "<< /Type /Catalog /Pages 2 0 R >>".into(),
    };
    let mut objects: Vec<String> = vec![
        catalog,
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
        let content = format!("BT /F1 24 Tf 30 100 Td (Page number {}) Tj ET", i + 1);
        let annotations = notes
            .iter()
            .position(|page| *page == i)
            .map_or_else(String::new, |index| {
                format!(" /Annots [{} 0 R]", 4 + 2 * count + index)
            });
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R{annotations} >>",
            5 + 2 * i
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    for &page in notes {
        objects.push(format!(
            "<< /Type /Annot /Subtype /Text /Rect [40 130 60 150] /NM (marker-{page}) /Contents (Preserve {page}) /CreationDate (D:20260615213400Z) /M (D:20260616213400Z) >>"
        ));
    }
    write_pdf(path, objects);
}

pub(crate) fn write_pdf(path: &Path, mut objects: Vec<String>) {
    // An Info dictionary every rewrite must carry over unchanged.
    objects.push("<< /Title (Numbered fixture) /Author (EVB tests) >>".into());
    let info = objects.len();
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
            "trailer\n<< /Size {} /Root 1 0 R /Info {info} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    fs::write(path, pdf).unwrap();
}

struct Check {
    source: PathBuf,
    original: Vec<u8>,
    revision: String,
    edits: PilotEdit,
}

fn check(name: &str, count: usize) -> Check {
    check_pdf(name, |path| numbered(path, count))
}

fn check_pdf(name: &str, write: impl FnOnce(&Path)) -> Check {
    let root = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap());
    let source = root.join(format!("{name}.pdf"));
    write(&source);
    let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
    let store = Store::open(&stores.join(name)).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
        .unwrap();
    Check {
        original: fs::read(&source).unwrap(),
        source,
        revision,
        edits,
    }
}

/// The page boxes of the bytes the views would show now.
fn boxes(check: &Check) -> Arc<[PageBox]> {
    let path = current(check);
    engine::read_page_sizes(&path)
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

fn current(check: &Check) -> PathBuf {
    check
        .edits
        .working()
        .map_or_else(|| check.edits.source(), |lease| lease.path.clone())
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn combine_and_insert_name_the_signed_hybrid_input() {
    use super::combine::{FileLoss, Lost, one_pdf};
    let mut doc = check("cover", 1);
    let contract = doc.source.with_file_name("contract.pdf");
    write_pdf(&contract, vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /XFA 6 0 R /SigFlags 1 >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Sig /P 3 0 R /Rect [20 20 80 40] /T (Approval) /V 5 0 R >>".into(),
        "<< /Type /Sig /ByteRange [0 5 10 5] /Contents (sample) >>".into(),
        "<< /Length 6 >>\nstream\n<xdp/>\nendstream".into(),
    ]);
    let expected = [Lost::Signature, Lost::Xfa].map(|lost| FileLoss {
        file: "contract.pdf".into(),
        lost,
    });
    assert_eq!(
        one_pdf(&[doc.source.clone(), contract.clone()]).unwrap().2,
        expected
    );
    let prefix = doc.source.with_file_name("another-cover.pdf");
    numbered(&prefix, 2);
    let op = PageOp::Insert {
        after: 0,
        sources: vec![prefix, contract],
    };
    let ticket = doc
        .edits
        .begin_pages(op, &doc.revision, boxes(&doc))
        .unwrap();
    let done = doc.edits.finish_pages(ticket.run()).unwrap();
    assert!(matches!(done, Paged::Done {losses, ..} if losses == expected));
    doc.edits.retire(true).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn disabled_form_actions_name_the_input_in_combine_and_insert() {
    use super::combine::{FileLoss, Lost, one_pdf};
    let mut doc = check_pdf("form", |path| {
        write_pdf(path, vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /CO [4 0 R] >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /P 3 0 R /Rect [20 20 80 40] /T (Total) /V (30) /AA << /C 5 0 R /V 5 0 R /F 5 0 R >> >>".into(),
            "<< /S /JavaScript /JS (event.value=event.target.name;) >>".into(),
        ]);
    });
    let copy = doc.source.with_file_name("copy.pdf");
    fs::copy(&doc.source, &copy).unwrap();
    let expected = ["form.pdf", "copy.pdf"]
        .into_iter()
        .flat_map(|file| {
            [Lost::Calculation, Lost::Formatting, Lost::Validation].map(|lost| FileLoss {
                file: file.into(),
                lost,
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        one_pdf(&[doc.source.clone(), copy.clone()]).unwrap().2,
        expected
    );
    let op = PageOp::Insert {
        after: 0,
        sources: vec![copy],
    };
    let ticket = doc
        .edits
        .begin_pages(op, &doc.revision, boxes(&doc))
        .unwrap();
    let done = doc.edits.finish_pages(ticket.run()).unwrap();
    assert!(matches!(done, Paged::Done {losses, ..} if losses == expected));
    doc.edits.retire(true).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn unsafe_form_buttons_are_named_even_on_the_original_document() {
    use super::combine::{FileLoss, Lost, one_pdf};
    let mut doc = check_pdf("buttons", |path| {
        write_pdf(path, vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /P 3 0 R /Rect [20 20 80 40] /T (Button) /A << /S /SubmitForm /F (https://example.invalid/) /Flags 256 >> /AA << /D << /S /ResetForm /Fields [(Missing)] >> /U << /S /JavaScript /JS (this.resetForm();) >> >> >>".into(),
        ]);
    });
    let copy = doc.source.with_file_name("second.pdf");
    fs::copy(&doc.source, &copy).unwrap();
    let expected = ["buttons.pdf", "second.pdf"]
        .into_iter()
        .flat_map(|file| {
            [Lost::Submit, Lost::Reset, Lost::Button].map(|lost| FileLoss {
                file: file.into(),
                lost,
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        one_pdf(&[doc.source.clone(), copy.clone()]).unwrap().2,
        expected
    );
    let english = crate::shell::catalog::Strings::new(crate::shell::catalog::language("en"));
    let notice = crate::viewport::losses_in_files(&expected, &english);
    for file in ["buttons.pdf", "second.pdf"] {
        let line = notice.lines().find(|line| line.starts_with(file)).unwrap();
        assert!(
            line.contains("submission")
                && line.contains("reset")
                && line.contains("button actions"),
            "{line}"
        );
    }
    let op = PageOp::Insert {
        after: 0,
        sources: vec![copy],
    };
    let ticket = doc
        .edits
        .begin_pages(op, &doc.revision, boxes(&doc))
        .unwrap();
    let done = doc.edits.finish_pages(ticket.run()).unwrap();
    assert!(matches!(done, Paged::Done {losses, ..} if losses == expected));
    doc.edits.retire(true).unwrap();
}

/// A date that crosses midnight in UTC+4 must round trip as the same instant.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn annotation_time_keeps_utc_when_the_note_is_saved() {
    let mut doc = check_pdf("note-time", |path| {
        numbered_with_notes(path, 3, None, &[1, 2])
    });
    assert!(!doc.edits.dirty());
    doc.edits
        .update(
            "marker-1",
            [("contents".into(), "Edited".into())].into_iter().collect(),
        )
        .unwrap();
    let pages = boxes(&doc);
    let instant = 1_781_559_240_000_i64;
    let mut note = super::NoteDraft::sticky(0, pages[0], [45., 155.], "#ffc400").unwrap();
    Arc::make_mut(&mut note.base).fields["createdAt"] = instant.into();
    note.text = "Local date".into();
    doc.edits.accept_sticky(note).unwrap();
    let started = super::now() / 1000 * 1000;
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let finished = super::now();
    let saved = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(saved.len(), 3);
    for note in &saved {
        assert_eq!(note.fields["createdAt"], instant);
        let modified = note.fields["modifiedAt"].as_i64().unwrap();
        match note.fields["contents"].as_str().unwrap() {
            "Local date" | "Edited" => assert!(
                (started..=finished).contains(&modified),
                "saved /M was {modified}"
            ),
            "Preserve 2" => assert_eq!(modified, instant + 86_400_000),
            other => panic!("unexpected note {other}"),
        }
    }
}

/// An earlier version placed damaged pictures. Save names the one it cannot write, and once that is
/// deleted it writes everything else.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn save_names_a_draft_picture_it_cannot_write_and_keeps_the_other_changes() {
    let mut doc = check("damaged-picture", 3);
    let pages = boxes(&doc);
    let whole = super::tests::noise_png();
    let mut prepared = super::prepare_image(&whole).unwrap();
    prepared.raster = super::raster_record(&whole[..whole.len() / 2], "image/png", 64, 48);
    let damaged = PilotEdit::image_draft_from_prepared(2, pages[2], prepared, None);
    let damaged = doc.edits.accept_image(damaged).unwrap();
    let mut note = super::NoteDraft::sticky(0, pages[0], [45., 155.], "#ffc400").unwrap();
    note.text = "Kept".into();
    doc.edits.accept_sticky(note).unwrap();
    let whole = super::prepare_image(&whole).unwrap();
    let whole = PilotEdit::image_draft_from_prepared(2, pages[2], whole, None);
    doc.edits.accept_image(whole).unwrap();

    let error = doc.edits.save(None, &doc.revision, &pages).unwrap_err();
    assert_eq!(
        error.message,
        "The picture on page 3 (64 x 48 pixels) cannot be saved."
    );
    assert_eq!(fs::read(&doc.source).unwrap(), doc.original);
    assert!(doc.edits.dirty());
    assert!(doc.edits.get(&damaged).is_some());

    doc.edits.remove(&damaged).unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let saved = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(saved.len(), 2, "the note and the whole picture");
}

/// An animated PNG is placed and saved as its first frame, like every other picture.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn an_animated_png_is_placed_and_saved_as_its_first_frame() {
    let mut doc = check("animated-picture", 1);
    let mut animated = Vec::new();
    let mut encoder = png::Encoder::new(&mut animated, 60, 40);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_animated(2, 0).unwrap();
    let mut writer = encoder.write_header().unwrap();
    for colour in [[255_u8, 0, 0], [0, 0, 255]] {
        writer.write_image_data(&colour.repeat(60 * 40)).unwrap();
    }
    writer.finish().unwrap();
    assert!(animated.windows(4).any(|chunk| chunk == b"fdAT"));

    let pages = boxes(&doc);
    let prepared = super::prepare_image(&animated).unwrap();
    let draft = PilotEdit::image_draft_from_prepared(0, pages[0], prepared, None);
    doc.edits.accept_image(draft).unwrap();
    let saved = doc.edits.save(None, &doc.revision, &pages);
    assert_eq!(saved.err().map(|error| error.message), None);

    let saved = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(saved.len(), 1);
    let object = |key: &str| saved[0].fields["image"][key].as_u64().unwrap();
    let (pixels, partial) = crate::viewport::read_saved_picture(
        doc.source.clone(),
        engine::file_revision(&doc.source).unwrap(),
        1,
        (object("objectNumber"), object("generationNumber")),
        8_000_000.,
    )
    .unwrap();
    assert!(!partial);
    assert_eq!((pixels.size(0).width.0, pixels.size(0).height.0), (60, 40));
    // BGRA: red, the first frame.
    let first = pixels.as_bytes(0).unwrap();
    let red = |pixel: &[u8; 4]| *pixel == [0, 0, 255, 255];
    assert!(first.as_chunks::<4>().0.iter().all(red));
}

/// A saved picture reads back with its colours and its clear parts, and is still whole after a move.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_saved_picture_reads_back_before_and_after_a_move() {
    let mut doc = check("saved-picture", 1);
    let mut png = Vec::new();
    image::RgbaImage::from_fn(80, 40, |x, y| match (x < 40, y < 20) {
        (true, true) => image::Rgba([255, 0, 0, 255]),
        (true, false) => image::Rgba([0, 0, 255, 255]),
        (false, _) => image::Rgba([0, 0, 0, 0]),
    })
    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    .unwrap();
    let pages = boxes(&doc);
    let prepared = super::prepare_image(&png).unwrap();
    let draft = PilotEdit::image_draft_from_prepared(0, pages[0], prepared, None);
    doc.edits.accept_image(draft).unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let mut left = Vec::new();
    let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
    for name in ["saved-picture-1", "saved-picture-2"] {
        let revision = engine::file_revision(&doc.source).unwrap();
        let saved = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(saved.len(), 1);
        left.push(saved[0].fields["rect"]["left"].as_f64().unwrap());
        let object = |key: &str| saved[0].fields["image"][key].as_u64().unwrap();
        let (pixels, partial) = crate::viewport::read_saved_picture(
            doc.source.clone(),
            revision.clone(),
            1,
            (object("objectNumber"), object("generationNumber")),
            8_000_000.,
        )
        .unwrap();
        assert!(!partial);
        assert_eq!((pixels.size(0).width.0, pixels.size(0).height.0), (80, 40));
        let bytes = pixels.as_bytes(0).unwrap();
        let at = |x: usize, y: usize| &bytes[4 * (y * 80 + x)..][..4];
        // BGRA.
        assert_eq!(at(10, 5), [0, 0, 255, 255]);
        assert_eq!(at(10, 35), [255, 0, 0, 255]);
        assert_eq!(at(70, 20)[3], 0);

        let mut edits = PilotEdit::new(
            doc.source.clone(),
            Some(Store::open(&stores.join(name)).unwrap()),
        );
        let id = saved[0].identity.id.clone();
        edits.import(saved, &revision).unwrap();
        assert!(edits.move_by(&id, 0.1, 0.).unwrap());
        edits.save(None, &revision, &pages).unwrap();
    }
    assert!((left[1] - left[0] - 0.1).abs() < 1e-3, "{left:?}");
}

/// Save As can discard unused objects only after Repair PDF and Save has folded the
/// deletion into a single revision. An incremental save must keep the earlier bytes.
fn optimized_picture_copy(doc: &mut Check, revision: &str, pages: Arc<[PageBox]>, copy: &Path) {
    use crate::store::publication::Expected::Missing;
    let ticket = doc
        .edits
        .begin_save_with_options(Some(copy), Missing, revision, pages, false, true)
        .unwrap();
    doc.edits.finish_save(ticket.run()).unwrap();
    doc.source = copy.to_owned();
}

/// Undo of a picture's deletion that was saved brings the picture back, also when the deletion was
/// saved into a rebuilt file and after a crash. While the Save runs, Undo waits. A picture that is neither
/// in the file nor kept is named, and without it everything else is saved.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn undo_restores_a_saved_picture_after_its_deletion_was_saved() {
    use crate::history::ledger::Direction;
    let mut png = Vec::new();
    image::RgbaImage::from_fn(80, 40, |x, _| {
        image::Rgba([if x < 40 { 255 } else { 0 }, 0, 9, 255])
    })
    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    .unwrap();
    let mut failed = Vec::new();
    for case in [
        "saved",
        "history",
        "rebuilt",
        "crash",
        "rebuilt and crash",
        "rebuilt without a copy and crash",
    ] {
        let name = format!("undo-picture-{}", case.replace(' ', "-"));
        let rebuilt = case.starts_with("rebuilt");
        let lost = case.contains("without a copy");
        let mut doc = check(&name, 1);
        let pages = boxes(&doc);
        let prepared = super::prepare_image(&png).unwrap();
        let draft = PilotEdit::image_draft_from_prepared(0, pages[0], prepared, None);
        doc.edits.accept_image(draft).unwrap();
        doc.edits.save(None, &doc.revision, &pages).unwrap();

        // The file opened anew: the picture is in the file alone.
        let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
        let store = || Store::open(&stores.join(format!("{name}-again"))).unwrap();
        let revision = engine::file_revision(&doc.source).unwrap();
        let before = PilotEdit::read_annotations(&doc.source).unwrap();
        let id = before[0].identity.id.clone();
        doc.edits = PilotEdit::new(doc.source.clone(), Some(store()));
        doc.edits.import(before.clone(), &revision).unwrap();
        doc.edits.remove(&id).unwrap();
        let ticket = doc
            .edits
            .begin_save(None, &revision, pages.clone(), rebuilt)
            .unwrap();
        let waits = doc.edits.step(Direction::Undo, false);
        assert_eq!(waits.unwrap_err().code, "busy", "{case}");
        let mut done = ticket.run();
        if lost {
            // As when Save could not read the picture, or had already kept as much as it may.
            done.kept_pictures.clear();
        }
        doc.edits.finish_save(done).unwrap();
        if rebuilt || case == "history" {
            let copy = doc.source.with_file_name(format!("{name}-copy.pdf"));
            let saved = fs::read(&doc.source).unwrap();
            optimized_picture_copy(&mut doc, &revision, pages.clone(), &copy);
            if !rebuilt {
                assert_eq!(fs::read(&copy).unwrap(), saved);
            }
        }
        let written = fs::read(&doc.source).unwrap();
        let image = written.windows(6).any(|bytes| bytes == b"/Image");
        assert_eq!(image, !rebuilt, "{case}: the image object in the file");
        assert!(PilotEdit::read_annotations(&doc.source).unwrap().is_empty());
        assert!(doc.edits.undo());
        // The view paints an unsaved picture from its own bytes.
        let bytes = doc.edits.get(&id).unwrap().image_data_base64().is_some();
        highlight(&mut doc, 0);
        if case.ends_with("crash") {
            store_drafts(&doc);
            let directory = doc.edits.directory_id().unwrap();
            drop(doc.edits);
            let store = store();
            let directory =
                crate::store::directory::DocumentDirectory::open(&store, &directory).unwrap();
            match PilotEdit::recover(doc.source.clone(), &store, directory, "tab", |page| {
                pages.get(page as usize).copied()
            }) {
                Ok((edits, _)) => doc.edits = edits,
                Err(_) => {
                    failed.push(format!("{case}: the drafts are not recovered"));
                    continue;
                }
            }
            let read = PilotEdit::read_annotations(&current(&doc)).unwrap();
            doc.edits.import(read, &revision).unwrap();
        }
        if lost {
            let written = fs::read(&doc.source).unwrap();
            let error = doc.edits.save(None, &revision, &pages).unwrap_err();
            if !error.message.contains("picture on page 1") {
                failed.push(format!("{case}: not named: {}", error.message));
            }
            assert_eq!(fs::read(&doc.source).unwrap(), written, "{case}");
            doc.edits.remove(&id).unwrap();
            doc.edits.save(None, &revision, &pages).unwrap();
            assert_eq!(highlighted(&doc.source), [0], "{case}");
            continue;
        }
        if let Err(error) = doc.edits.save(None, &revision, &pages) {
            failed.push(format!("{case}: [{}] {}", error.code, error.message));
            continue;
        }
        let after = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(after.len(), 2, "{case}");
        let picture = after
            .iter()
            .find(|entity| entity.identity.id == id)
            .unwrap();
        assert_eq!(picture.fields["rect"], before[0].fields["rect"], "{case}");
        // A draft holds the picture itself, so that every reader can save it.
        if !rebuilt && case != "crash" {
            assert_eq!(picture.fields["image"], before[0].fields["image"], "{case}");
        }
        let object = |key: &str| picture.fields["image"][key].as_u64().unwrap();
        let (pixels, partial) = crate::viewport::read_saved_picture(
            doc.source.clone(),
            engine::file_revision(&doc.source).unwrap(),
            1,
            (object("objectNumber"), object("generationNumber")),
            8_000_000.,
        )
        .unwrap();
        assert!(!partial);
        let pixels = pixels.as_bytes(0).unwrap();
        let at = |x: usize| &pixels[4 * (20 * 80 + x)..][..4];
        // BGRA.
        assert_eq!(
            (at(10), at(70)),
            (&[9, 0, 255, 255][..], &[9, 0, 0, 255][..]),
            "{case}"
        );
        if !bytes {
            failed.push(format!("{case}: nothing to paint before the Save"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// A deleted picture that a rebuilt file lacks comes back as it was: at its full size, with its
/// transparency, and a JPEG as the same bytes.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn undo_keeps_every_pixel_of_a_deleted_picture() {
    let png = image::RgbaImage::from_fn(4000, 3000, |x, y| {
        image::Rgba([x as u8, y as u8, (x / 16) as u8, (y / 8) as u8])
    });
    let jpeg = image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([4 * x as u8, 5 * y as u8, 9]));
    let mut files = [Vec::new(), Vec::new()];
    png.write_to(
        &mut std::io::Cursor::new(&mut files[0]),
        image::ImageFormat::Png,
    )
    .unwrap();
    jpeg.write_to(
        &mut std::io::Cursor::new(&mut files[1]),
        image::ImageFormat::Jpeg,
    )
    .unwrap();
    let mut failed = Vec::new();
    for (kind, file) in ["png", "jpg"].into_iter().zip(&files) {
        let name = format!("undo-whole-{kind}");
        let mut doc = check(&name, 1);
        let pages = boxes(&doc);
        let prepared = super::prepare_image(file).unwrap();
        let draft = PilotEdit::image_draft_from_prepared(0, pages[0], prepared, None);
        doc.edits.accept_image(draft).unwrap();
        doc.edits.save(None, &doc.revision, &pages).unwrap();

        let stores = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
        let store = Store::open(&stores.join(format!("{name}-again"))).unwrap();
        let revision = engine::file_revision(&doc.source).unwrap();
        let saved = PilotEdit::read_annotations(&doc.source).unwrap();
        let id = saved[0].identity.id.clone();
        doc.edits = PilotEdit::new(doc.source.clone(), Some(store));
        doc.edits.import(saved, &revision).unwrap();
        doc.edits.remove(&id).unwrap();
        let ticket = doc
            .edits
            .begin_save(None, &revision, pages.clone(), true)
            .unwrap();
        doc.edits.finish_save(ticket.run()).unwrap();
        let copy = doc.source.with_file_name(format!("{name}-copy.pdf"));
        optimized_picture_copy(&mut doc, &revision, pages.clone(), &copy);
        let written = fs::read(&copy).unwrap();
        assert!(!written.windows(6).any(|bytes| bytes == b"/Image"));
        assert!(doc.edits.undo());
        doc.edits.save(None, &revision, &pages).unwrap();

        let out = copy.with_file_name(format!("{name}-image"));
        let status = Command::new("pdfimages")
            .arg("-all")
            .arg(&copy)
            .arg(&out)
            .status()
            .unwrap();
        assert!(status.success());
        let part = |number: u32, kind: &str| {
            let path = PathBuf::from(format!("{}-{number:03}.{kind}", out.display()));
            fs::read(&path).ok()
        };
        if kind == "jpg" {
            if part(0, "jpg").as_ref() != Some(file) {
                failed.push("the JPEG has other bytes".to_owned());
            }
            continue;
        }
        let decode =
            |number| part(number, "png").map(|bytes| image::load_from_memory(&bytes).unwrap());
        let (Some(color), Some(alpha)) = (decode(0), decode(1)) else {
            failed.push("the PNG has no colour or no transparency".to_owned());
            continue;
        };
        let (color, alpha) = (color.into_rgb8(), alpha.into_luma8());
        if color.dimensions() != (4000, 3000) {
            failed.push(format!("the PNG came back as {:?}", color.dimensions()));
            continue;
        }
        let same = png
            .pixels()
            .zip(color.pixels().zip(alpha.pixels()))
            .all(|(old, (color, alpha))| old.0[..3] == color.0 && old.0[3] == alpha.0[0]);
        if !same {
            failed.push("the PNG has other pixels".to_owned());
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn heavy_ink_saves_and_reopens_every_stroke_across_the_mutation_limit() {
    let mut doc = check("heavy-ink", 1);
    let mut expected = Vec::new();
    // E113: a short stroke on either side of 26 strokes of 4,000 points each.
    for i in 0..28 {
        let count = if i == 0 || i == 27 { 3 } else { 4_000 };
        let points: Vec<_> = (0..count)
            .map(|n| {
                let t = n as f64 / (count - 1) as f64;
                [
                    0.06 + 0.88 * t,
                    0.06 + i as f64 * 0.017 + (t * 50.).sin() * 0.004,
                ]
            })
            .collect();
        let id = doc.edits.ink(0, &[points], "#06b6d4", 2., 1.).unwrap();
        expected.push((id, count));
    }
    let pages = boxes(&doc);
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(!doc.edits.dirty());
    let mut actual = Vec::new();
    for entity in PilotEdit::read_annotations(&doc.source).unwrap() {
        assert_eq!(entity.fields["pdfSubtype"], "Ink");
        let strokes = entity.fields["strokes"].as_array().unwrap();
        assert_eq!(strokes.len(), 1);
        let saved = doc.edits.get(&entity.identity.id).unwrap();
        assert!(entity.identity.pdf_ref.is_some());
        assert_eq!(saved.identity.pdf_ref, entity.identity.pdf_ref);
        actual.push((entity.identity.id, strokes[0].as_array().unwrap().len()));
    }
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn docx_reads_one_revision_even_if_the_pdf_changes_between_catalog_windows() {
    use crate::{
        jobs::Stop,
        ocr::docx::tests::unzip,
        output::docx::{Outcome, Request},
    };
    let check = check("docx-windows", 65);
    let mut source = output_source(&check);
    source.edits = None;
    let path = check.source.with_extension("DOCX");
    let request = Request {
        source,
        pages: None,
        reviewed: Default::default(),
        fallback_rtl: false,
    };
    let other = std::str::from_utf8(&check.original)
        .unwrap()
        .replace("Page number", "Fake number")
        .into_bytes();
    assert_ne!(other, check.original);
    assert_eq!(other.len(), check.original.len());
    let result = request
        .run(
            request.choose(&path, &Default::default()).unwrap(),
            &Stop::default(),
            &Default::default(),
            &|done, total| {
                assert_eq!(total, 65);
                if done == 64 {
                    fs::write(&check.source, &other).unwrap();
                }
            },
        )
        .unwrap();
    assert_eq!(
        result,
        Outcome::Saved {
            unavailable: vec![],
            path: crate::store::fsio::resolve_destination(&path).unwrap(),
        }
    );
    assert_eq!(fs::read(&check.source).unwrap(), other);
    let (_, xml) = unzip(&fs::read(&path).unwrap())
        .into_iter()
        .find(|(name, _)| name == "word/document.xml")
        .unwrap();
    assert!(
        xml.contains("Page number 65") && !xml.contains("Fake number"),
        "{xml}"
    );
}

fn output_source(check: &Check) -> crate::output::Source {
    let pages = boxes(check);
    crate::output::Source {
        preview: None,
        originals: Vec::new(),
        grant: crate::application::grant::Grant::acquire(current(check)).unwrap(),
        destination: check.edits.source(),
        lease: check.edits.working().map(Arc::new),
        edits: Some(check.edits.output_edits(pages.clone())),
        components: None,
        total: pages.len() as u32,
        owner: 18,
        store: check.edits.document.store.clone().unwrap(),
    }
}

fn run(check: &mut Check, op: PageOp) -> Result<Paged, engine::Error> {
    let ticket = check.edits.begin_pages(op, &check.revision, boxes(check))?;
    let done = ticket.run();
    check.edits.finish_pages(done)
}

/// Each page's text, as an independent reader sees it.
fn texts(pdf: &Path) -> Vec<String> {
    let count = engine::read_page_sizes(pdf).unwrap().page_count;
    (1..=count)
        .map(|page| {
            let out = Command::new("pdftotext")
                .args(["-f", &page.to_string(), "-l", &page.to_string()])
                .arg(pdf)
                .arg("-")
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        })
        .collect()
}

fn numbers(pdf: &Path) -> Vec<String> {
    texts(pdf)
        .into_iter()
        .map(|text| text.trim_start_matches("Page number ").to_owned())
        .collect()
}

fn rotations(pdf: &Path) -> Vec<i64> {
    engine::read_page_sizes(pdf)
        .unwrap()
        .pages
        .iter()
        .map(|page| page.rotation)
        .collect()
}

fn revision_id(check: &Check) -> Option<u64> {
    check
        .edits
        .document
        .directory
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|directory| directory.state().current.map(|current| current.id))
}

/// Cancel at each stage of an insertion: while a file is read, and after the last file, before the
/// document takes the pages.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_cancelled_insertion_changes_nothing_and_the_next_one_is_one_undo_step() {
    use super::pages::PageProgress;

    let mut check = check("insert-cancel", 4);
    run(&mut check, PageOp::Delete { pages: vec![3] }).unwrap();
    let folder = check.source.with_file_name("insert-cancel-files");
    fs::create_dir_all(&folder).unwrap();
    let (scan, more) = (folder.join("scan.tif"), folder.join("more.pdf"));
    super::combine_process_tests::long_tiff(&scan, 12);
    numbered(&more, 2);
    let insert = || PageOp::Insert {
        after: 1,
        sources: vec![more.clone(), scan.clone()],
    };
    let strings = crate::shell::catalog::Strings::default();
    let before = (current(&check), revision_id(&check));
    let bytes = fs::read(&before.0).unwrap();
    for at in [
        "Page 5 of 12 · File 2 of 2",
        "Writing the PDF…",
        "Finishing…",
    ] {
        let ticket = check
            .edits
            .begin_pages(insert(), &check.revision, boxes(&check))
            .unwrap();
        let stop = crate::jobs::Stop::default();
        let mut lines = Vec::new();
        let mut asked = None;
        let done = ticket.run_cancellable(&stop, |progress| {
            if let PageProgress::Files(progress) = progress {
                let line = progress.line(&strings);
                if line.starts_with(at) {
                    asked.get_or_insert_with(std::time::Instant::now);
                    stop.stop();
                }
                lines.push(line);
            }
        });
        let waited = asked.unwrap_or_else(|| panic!("{at} is never told: {lines:?}"));
        println!("{at}: stopped in {:?}", waited.elapsed());
        let ended = check.edits.finish_pages(done).unwrap_err();
        assert_eq!(ended.code, "cancelled", "{at}");
        assert_eq!((current(&check), revision_id(&check)), before, "{at}");
        assert_eq!(fs::read(&before.0).unwrap(), bytes, "{at}");
    }

    assert!(matches!(
        run(&mut check, insert()).unwrap(),
        Paged::Done { .. }
    ));
    assert_eq!(
        engine::read_page_sizes(&current(&check))
            .unwrap()
            .page_count,
        17
    );
    undo(&mut check);
    assert_eq!(numbers(&current(&check)), ["1", "2", "3"]);
}

/// Cancel ends the job that runs at that moment, whichever it is: the unsaved edits, the page counts, the
/// insertion itself, and the reads of the result.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn cancel_ends_every_job_of_an_insertion() {
    use engine::watch::{self, Seen};
    use std::{cell::RefCell, rc::Rc};

    let mut check = check("insert-cancel-jobs", 3);
    let more = check.source.with_file_name("insert-cancel-jobs-more.pdf");
    numbered(&more, 2);
    let pages = boxes(&check);
    let mut note = super::NoteDraft::sticky(0, pages[0], [45., 155.], "#ffc400").unwrap();
    note.text = "Not saved yet".into();
    check.edits.accept_sticky(note).unwrap();
    // A first operation leaves a working copy, so every run below begins alike.
    let rotate = PageOp::Rotate {
        pages: vec![2],
        angle: 90,
    };
    run(&mut check, rotate).unwrap();
    let mut note = super::NoteDraft::sticky(1, pages[1], [45., 155.], "#ffc400").unwrap();
    note.text = "Not saved either".into();
    check.edits.accept_sticky(note).unwrap();
    let before = (current(&check), revision_id(&check));
    let bytes = fs::read(&before.0).unwrap();

    let mut stopped = Vec::new();
    loop {
        let op = PageOp::Insert {
            after: 1,
            sources: vec![more.clone()],
        };
        let ticket = check
            .edits
            .begin_pages(op, &check.revision, boxes(&check))
            .unwrap();
        let stop = crate::jobs::Stop::default();
        let seen: Rc<RefCell<Vec<Seen>>> = Rc::default();
        let (log, button, at) = (seen.clone(), stop.clone(), stopped.len() + 1);
        watch::set(Some(Box::new(move |now| {
            let mut log = log.borrow_mut();
            log.push(now);
            let started = log.iter().filter(|seen| matches!(seen, Seen::Started(_)));
            if started.count() == at {
                button.stop();
            }
        })));
        let done = ticket.run_cancellable(&stop, |_| {});
        watch::set(None);
        let seen = seen.take();
        if !stop.stopped() {
            check.edits.finish_pages(done).unwrap();
            break;
        }
        let Some(Seen::Started(job)) = seen.last().cloned() else {
            panic!("this job did not end at Cancel: {seen:?}");
        };
        let ended = check.edits.finish_pages(done).unwrap_err();
        assert_eq!(ended.code, "cancelled", "{job}: {ended}");
        assert_eq!((current(&check), revision_id(&check)), before, "{job}");
        assert_eq!(fs::read(&before.0).unwrap(), bytes, "{job}");
        stopped.push(job);
    }
    println!("{stopped:?}");
    let jobs = |operation: &str| {
        let job = format!("pdf-operation {operation}");
        stopped.iter().filter(|stopped| **stopped == job).count()
    };
    assert!(jobs("saveMutations") > 0, "the edits: {stopped:?}");
    assert_eq!(jobs("readPageSizes"), 3, "{stopped:?}");
    assert_eq!(jobs("insertPages"), 1, "{stopped:?}");
    assert_eq!(jobs("parseAnnotationsToSink"), 1, "{stopped:?}");
    assert_eq!(jobs("readCatalog"), 1, "{stopped:?}");
    let count = engine::read_page_sizes(&current(&check))
        .unwrap()
        .page_count;
    assert_eq!(count, 5);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn page_operation_reports_the_new_order_when_pruning_old_revisions_fails() {
    use crate::store::drill::{Forced, testing};

    let mut check = check("retain-failure", 4);
    // Two, so that a revision is left to prune: the opened bytes stay for the next Save to compare with.
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    Arc::make_mut(&mut check.edits.history).reset();
    let delete = || PageOp::Delete { pages: vec![0] };

    testing::on("s2-drafts-written", || Err(std::io::Error::other(Forced)));
    let failed = run(&mut check, delete());
    testing::clear();
    assert!(failed.is_err());
    assert_eq!(numbers(&current(&check)), ["3", "4"]);

    let commits = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = commits.clone();
    testing::on("commit", move || {
        seen.set(seen.get() + 1);
        if seen.get() == 2 {
            Err(std::io::Error::other(Forced))
        } else {
            Ok(())
        }
    });
    let result = run(&mut check, delete());
    testing::clear();

    assert_eq!(commits.get(), 2);
    result.unwrap();
    assert_eq!(numbers(&current(&check)), ["4"]);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn page_operation_keeps_view_and_store_in_step_after_directory_sync_fails() {
    use crate::store::directory::DocumentDirectory;
    use crate::store::drill::{Forced, testing};

    let mut check = check("page-directory-sync", 4);
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    testing::on("atomic-directory-sync", || {
        Err(std::io::Error::other(Forced))
    });
    let moved = run(
        &mut check,
        PageOp::Move {
            pages: vec![2],
            insert_at: 0,
        },
    );
    testing::clear();

    assert!(matches!(moved.unwrap(), Paged::Done { .. }));
    assert_eq!(numbers(&current(&check)), ["4", "2", "3"]);
    let view_map = check.edits.moved().unwrap();
    assert_eq!(view_map.map(2), Some(0));

    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    assert_eq!(numbers(&current(&check)), ["2", "3"]);
    let store = check.edits.document.store.clone().unwrap();
    let id = check.edits.directory_id().unwrap();
    drop(check);
    let reopened = DocumentDirectory::open(&store, &id).unwrap();
    assert_eq!(numbers(&reopened.lease_current().unwrap().path), ["2", "3"]);
}

/// The disk stops answering while the new manifest gets its name: the reader must not hear that nothing
/// changed. Closing then keeps the changed pages if they are there, and only then.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_page_operation_the_disk_no_longer_shows_is_uncertain() {
    use crate::store::{directory::DocumentDirectory, drill::testing};

    for landed in [true, false] {
        let mut check = check(&format!("page-manifest-lost-{landed}"), 4);
        // The first operation gives the document its directory; undone, nothing is unsaved.
        run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
        assert!(check.edits.undo());
        let clean = {
            let slot = check.edits.document.directory.lock().unwrap();
            !slot.as_ref().unwrap().state().dirty
        };
        assert!(clean);
        let store = check.edits.document.store.clone().unwrap();
        let id = check.edits.directory_id().unwrap();
        let folder = store.root().join("documents").join(&id);
        let access = testing::lose_change(folder.join("manifest.json"), landed);
        let lost = run(&mut check, PageOp::Delete { pages: vec![0] });
        testing::clear();
        assert_eq!(
            lost.unwrap_err().user_reason,
            Some(engine::UserReason::ChangeUncertain)
        );
        access();
        check.edits.retire(false).unwrap();
        assert_eq!(folder.exists(), landed);
        if landed {
            let reopened = DocumentDirectory::open(&store, &id).unwrap();
            assert!(reopened.state().dirty);
            assert_eq!(
                numbers(&reopened.lease_current().unwrap().path),
                ["2", "3", "4"]
            );
        }
    }
}

/// As above for Undo and Redo of a page change, which restore a kept revision.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn page_undo_keeps_view_and_store_in_step_after_directory_sync_fails() {
    use crate::history::ledger::Direction;
    use crate::store::directory::DocumentDirectory;
    use crate::store::drill::{Forced, testing};

    let mut check = check("page-undo-sync", 4);
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    for (direction, expected) in [
        (Direction::Undo, ["2", "3", "4"].as_slice()),
        (Direction::Redo, &["3", "4"]),
    ] {
        testing::on("atomic-directory-sync", || {
            Err(std::io::Error::other(Forced))
        });
        let stepped = check.edits.step(direction, false);
        testing::clear();
        assert!(stepped.unwrap());
        assert_eq!(numbers(&current(&check)), expected);
        let store = check.edits.document.store.clone().unwrap();
        let id = check.edits.directory_id().unwrap();
        let stored = store.root().join("documents").join(&id);
        let shown = current(&check);
        assert!(shown.starts_with(&stored));
        let manifest = fs::read_to_string(stored.join("manifest.json")).unwrap();
        assert!(manifest.contains(shown.file_name().unwrap().to_str().unwrap()));
    }
    // The next change starts from the pages shown.
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    assert_eq!(numbers(&current(&check)), ["4"]);
    let store = check.edits.document.store.clone().unwrap();
    let id = check.edits.directory_id().unwrap();
    drop(check);
    let reopened = DocumentDirectory::open(&store, &id).unwrap();
    assert_eq!(numbers(&reopened.lease_current().unwrap().path), ["4"]);
}

/// Section 9.2's page-index control: rotation indices are zero-based, extraction pages one-based. On
/// three visibly numbered pages, page 1 is index 0 and page 3 index 2; the unaffected pages stay.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn page_one_is_index_zero_and_page_three_index_two() {
    let mut check = check("index", 3);
    run(
        &mut check,
        PageOp::Rotate {
            pages: vec![0],
            angle: 90,
        },
    )
    .unwrap();
    assert_eq!(rotations(&current(&check)), [90, 0, 0]);
    run(
        &mut check,
        PageOp::Rotate {
            pages: vec![2],
            angle: 270,
        },
    )
    .unwrap();
    let rotated = current(&check);
    assert_eq!(rotations(&rotated), [90, 0, 270]);
    assert_eq!(numbers(&rotated), ["1", "2", "3"]);
    // Extraction writes a new file of the chosen pages and leaves the document as it is.
    let root = check.source.parent().unwrap().to_owned();
    let stop = crate::jobs::Stop::default();
    let extract = |pages: Vec<u32>, path: PathBuf| -> Result<PathBuf, engine::Error> {
        let source = output_source(&check);
        let strings = Default::default();
        let copy = source.choose_copy(std::time::SystemTime::now(), path, &strings)?;
        let written = source.extract(
            pages,
            crate::output::ExtractOptions::default(),
            copy,
            &strings,
            &stop,
        );
        written.map(|written| written.path)
    };
    fs::write(root.join("occupied.pdf"), b"not approved").unwrap();
    assert!(extract(vec![0], root.join("occupied")).is_err());
    assert_eq!(
        fs::read(root.join("occupied.pdf")).unwrap(),
        b"not approved"
    );
    for (pages, name, expected) in [
        (vec![0], "first.pdf", vec!["1"]),
        (vec![2], "last", vec!["3"]),
        (vec![2, 0], "both.pdf", vec!["1", "3"]),
    ] {
        let written = extract(pages, root.join(name)).unwrap();
        assert_eq!(written.extension().unwrap(), "pdf");
        assert_eq!(numbers(&written), expected);
    }
    // The document itself cannot be the extraction's destination.
    assert!(extract(vec![0], check.source.clone()).is_err());
    // A stopped extraction writes nothing.
    stop.stop();
    assert!(extract(vec![0], root.join("stopped.pdf")).is_err());
    assert!(!root.join("stopped.pdf").exists());
    assert_eq!(rotations(&current(&check)), [90, 0, 270]);
    assert_eq!(fs::read(&check.source).unwrap(), check.original);
    // Undo steps back one rotation at a time, without a copy.
    assert!(check.edits.undo());
    assert_eq!(rotations(&current(&check)), [90, 0, 0]);
    assert!(check.edits.undo());
    assert_eq!(rotations(&current(&check)), [0, 0, 0]);
    assert!(!check.edits.dirty());
    assert!(check.edits.redo() && check.edits.redo());
    assert_eq!(rotations(&current(&check)), [90, 0, 270]);
}

/// Run the same image export as the desktop. Task Manager consumes the
/// active-job summary for its document name, not the anonymous engine input.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn image_export_active_job_summary_names_the_actual_document() {
    use crate::{
        jobs::{self, Stop},
        output::{Export, Format, Outcome},
    };
    for name in ["export-task-first", "export-task-second"] {
        let check = check(name, 32);
        let mut source = output_source(&check);
        source.edits = None;
        let expected = check.source.file_name().unwrap().to_owned();
        let export = Export {
            format: Format::Png,
            pages: (1..=32).collect(),
            conversion: Default::default(),
            bookmarks: false,
        };
        let mut saw_active = false;
        let result = export.run(
            source.clone(),
            export
                .choose(
                    &source,
                    &check.source.with_extension("png"),
                    &Default::default(),
                )
                .unwrap(),
            &Stop::default(),
            &Default::default(),
            &mut |_, _| {
                let running = jobs::app().unwrap().active_jobs();
                for job in running.iter().filter(|job| job.kind == "image-export") {
                    saw_active = true;
                    assert_eq!(
                        job.display_name.as_deref(),
                        expected.to_str(),
                        "Task Manager must not display the scratch input name"
                    );
                    assert_eq!(
                        job.input.as_ref().and_then(|path| path.file_name()),
                        Some(std::ffi::OsStr::new("input.pdf")),
                        "the real engine request must keep its anonymous snapshot"
                    );
                }
            },
        );
        assert!(matches!(result, Outcome::Saved { .. }));
        assert!(saw_active, "the test must observe this job while active");
        assert_eq!(fs::read(&check.source).unwrap(), check.original);
    }
}

/// ED07: an unsaved highlight on page 3 goes into the bytes before page 2 is deleted, so it is on
/// page 2 after; Undo brings the three pages back with the highlight unsaved on page 3 again, Redo
/// returns, and Save publishes the two pages with the highlight once. A refused operation changes
/// nothing.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn an_unsaved_annotation_moves_with_its_page_and_undo_restores_it() {
    let mut check = check("owner", 3);
    let pages = boxes(&check);
    check
        .edits
        .highlight(2, pages[2], &[[30., 125., 250., 125., 30., 95., 250., 95.]])
        .unwrap();
    assert!(check.edits.dirty());
    let refused = run(
        &mut check,
        PageOp::Delete {
            pages: vec![0, 1, 2],
        },
    )
    .unwrap_err();
    assert!(
        refused.message.contains("Cannot delete all pages"),
        "{refused}"
    );
    assert_eq!(fs::read(&check.source).unwrap(), check.original);
    assert!(check.edits.working().is_none(), "no revision was made");
    assert_eq!(
        check.edits.overlays().count(),
        1,
        "the highlight is still pending"
    );

    run(&mut check, PageOp::Delete { pages: vec![1] }).unwrap();
    let after = current(&check);
    assert_eq!(numbers(&after), ["1", "3"]);
    let read = PilotEdit::read_annotations(&after).unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].page_index, 1, "the highlight is on the old page 3");
    assert_eq!(check.edits.overlays().count(), 0, "it is in the bytes now");
    assert_eq!(check.edits.get(&read[0].identity.id).unwrap().page_index, 1);
    assert!(check.edits.dirty());
    let moved = check.edits.moved().unwrap();
    assert_eq!(
        moved.locate(1),
        1,
        "a reader on page 2 goes to the next page"
    );
    assert_eq!(moved.map(2), Some(1));

    assert!(check.edits.undo());
    assert_eq!(numbers(&current(&check)), ["1", "2", "3"]);
    assert_eq!(
        check.edits.overlays().count(),
        1,
        "unsaved again, on page 3"
    );
    assert_eq!(check.edits.overlays().next().unwrap().page_index, 2);
    assert_eq!(check.edits.moved().unwrap().map(1), Some(2), "Undo's map");
    assert!(check.edits.redo());
    assert_eq!(numbers(&current(&check)), ["1", "3"]);

    let saved = check
        .edits
        .save(None, &check.revision, &boxes(&check))
        .unwrap();
    assert_eq!(saved, super::Saved::Done);
    assert_eq!(numbers(&check.source), ["1", "3"]);
    let published = PilotEdit::read_annotations(&check.source).unwrap();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].page_index, 1);
    assert!(!check.edits.dirty());
    // The Save published the operation's own bytes, so its entry still applies: Undo after the Save
    // writes nothing, brings the three pages back unsaved, and the next Save writes them with the
    // highlight on page 3 once.
    let bytes = fs::read(&check.source).unwrap();
    assert!(check.edits.undo());
    assert_eq!(fs::read(&check.source).unwrap(), bytes);
    assert!(check.edits.dirty());
    assert_eq!(numbers(&current(&check)), ["1", "2", "3"]);
    check
        .edits
        .save(None, &check.revision, &boxes(&check))
        .unwrap();
    assert_eq!(numbers(&check.source), ["1", "2", "3"]);
    let published = PilotEdit::read_annotations(&check.source).unwrap();
    assert_eq!(
        published
            .iter()
            .map(|entity| entity.page_index)
            .collect::<Vec<_>>(),
        [2]
    );
}

/// Move, insert, crop and its removal, each one revision with the page count it predicts.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn move_insert_and_crop_reopen_as_predicted() {
    let mut check = check("structure", 4);
    // Pages 2 and 4 to the front.
    run(
        &mut check,
        PageOp::Move {
            pages: vec![1, 3],
            insert_at: 0,
        },
    )
    .unwrap();
    assert_eq!(numbers(&current(&check)), ["2", "4", "1", "3"]);
    let root = check.source.parent().unwrap().to_owned();
    let other = root.join("structure-insert.pdf");
    numbered(&other, 2);
    run(
        &mut check,
        PageOp::Insert {
            after: 1,
            sources: vec![other],
        },
    )
    .unwrap();
    assert_eq!(numbers(&current(&check)), ["2", "1", "2", "4", "1", "3"]);
    let margins = Margins {
        top: 20.,
        bottom: 30.,
        left: 40.,
        right: 10.,
    };
    run(
        &mut check,
        PageOp::Crop {
            pages: vec![0, 5],
            margins,
            mirror_from: None,
        },
    )
    .unwrap();
    let sizes = engine::read_page_sizes(&current(&check)).unwrap();
    let size = |index: usize| {
        let page = &sizes.pages[index];
        (page.width_points, page.height_points)
    };
    assert_eq!(size(0), (250., 150.));
    assert_eq!(size(1), (300., 200.), "an unselected page keeps its box");
    assert_eq!(size(5), (250., 150.));
    run(&mut check, PageOp::RemoveCrop { pages: vec![0] }).unwrap();
    let sizes = engine::read_page_sizes(&current(&check)).unwrap();
    assert_eq!(
        (sizes.pages[0].width_points, sizes.pages[0].height_points),
        (300., 200.)
    );
    assert_eq!(sizes.pages[5].width_points, 250.);
    // Four entries, undone one at a time back to the file as opened.
    for expected in [6, 6, 4, 4] {
        assert!(check.edits.undo());
        assert_eq!(texts(&current(&check)).len(), expected);
    }
    assert_eq!(numbers(&current(&check)), ["1", "2", "3", "4"]);
    assert!(!check.edits.dirty());
    assert_eq!(fs::read(&check.source).unwrap(), check.original);
}

/// M20's handoff (section 17): OCR reads the bytes, a page operation commits while it runs, and the
/// OCR result is then refused as changed; the page operation's revision stays current and one Undo
/// steps back over it alone.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn an_ocr_result_read_before_a_page_operation_is_refused() {
    let mut check = check("ocr-conflict", 3);
    let basis = check.edits.ocr_basis().unwrap();
    run(
        &mut check,
        PageOp::Rotate {
            pages: vec![1],
            angle: 90,
        },
    )
    .unwrap();
    let paged = revision_id(&check);
    // Any validated candidate: here a copy of the bytes the run read.
    let candidate = check.source.with_file_name("ocr-conflict-candidate.pdf");
    fs::copy(&basis.input, &candidate).unwrap();
    let refused = check
        .edits
        .adopt_ocr(
            &basis,
            &check.revision,
            &candidate,
            &Default::default(),
            &|| false,
        )
        .unwrap_err();
    assert_eq!(refused.code, "revision");
    assert_eq!(
        revision_id(&check),
        paged,
        "the page operation's revision stays"
    );
    assert_eq!(rotations(&current(&check)), [0, 90, 0]);
    assert!(check.edits.undo());
    assert!(
        !check.edits.can_undo(),
        "Undo stepped over the page operation alone"
    );
    assert_eq!(rotations(&current(&check)), [0, 0, 0]);
    assert_eq!(fs::read(&check.source).unwrap(), check.original);
}

/// macOS writes the date of the last use on a file just after it handed the file to the app: the time of the
/// last change moves, and nothing that is made for the file may take that for another version.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_converted_pdf_that_the_system_touches_keeps_all_that_is_made_for_it() {
    use crate::{
        application::grant::Grant,
        output,
        store::witness,
        workspace::recent::{ReadingView, Recent},
    };
    let touch = |path: &Path| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let before = witness::approval(path).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(file.metadata().unwrap().modified().unwrap())
            .unwrap();
        drop(file);
        assert_ne!(witness::approval(path).unwrap(), before);
    };
    let mut check = check_pdf("converted-touched", |pdf| {
        let djvu = pdf.with_extension("djvu");
        let fixture = "../tests/fixtures/djvu/sources/searchable-mixed-dpi.djvu";
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture), &djvu).unwrap();
        let source = output::Source {
            preview: None,
            originals: Vec::new(),
            grant: Grant::acquire(djvu.clone()).unwrap(),
            destination: djvu,
            lease: None,
            edits: None,
            components: Some(Arc::default()),
            total: 2,
            owner: 23,
            store: Store::open(&pdf.with_extension("profile")).unwrap(),
        };
        let export = output::Export {
            format: output::Format::Pdf,
            pages: vec![1, 2],
            conversion: output::Conversion::CompactBalanced,
            bookmarks: true,
        };
        let strings = crate::shell::catalog::Strings::default();
        let chosen = export.choose(&source, pdf, &strings).unwrap();
        let stop = crate::jobs::Stop::default();
        let made = export.run(source, chosen, &stop, &strings, &mut |_, _| {});
        assert!(matches!(made, output::Outcome::Saved { .. }));
        // The conversion itself is done with the file when it opens.
        let opened = Grant::acquire(pdf.to_owned()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert_eq!(witness::approval(pdf).unwrap().unwrap(), opened.version());
    });
    let opened = Grant::acquire(check.source.clone()).unwrap();

    let place = ReadingView {
        current_page: 2,
        page_count: 2,
        zoom: 1.5,
        zoom_mode: "custom".into(),
        view_mode: "single".into(),
        continuous_scroll: true,
        view_rotation: 0,
        anchor: None,
    };
    let mut recent = Recent::load(None, true).unwrap();
    recent.opened(&check.source).unwrap();
    touch(&check.source);
    assert!(opened.recheck().is_ok());
    assert!(
        recent
            .remember(&check.source, &opened.fact(), place)
            .unwrap()
    );
    touch(&check.source);
    assert!(Recent::view(recent.entries(), &check.source).is_some());

    // Recognized text, then another page order, then a note, each after one more touch.
    let basis = check.edits.ocr_basis().unwrap();
    let candidate = check.source.with_file_name("converted-candidate.pdf");
    fs::copy(basis.pin(|| true).unwrap(), &candidate).unwrap();
    touch(&check.source);
    let read = Default::default();
    check
        .edits
        .adopt_ocr(&basis, &check.revision, &candidate, &read, &|| false)
        .unwrap();
    touch(&check.source);
    run(
        &mut check,
        PageOp::Rotate {
            pages: vec![1],
            angle: 90,
        },
    )
    .unwrap();
    let pages = boxes(&check);
    check
        .edits
        .highlight(0, pages[0], &[[30., 125., 90., 125., 30., 95., 90., 95.]])
        .unwrap();
    touch(&check.source);
    let saved = check.edits.save(None, &check.revision, &pages).unwrap();
    assert_eq!(saved, super::Saved::Done);
    let turned = rotations(&check.source);
    assert_eq!(turned[1], 90);
    let notes = |path: &Path| PilotEdit::read_annotations(path).unwrap().len();
    assert_eq!(notes(&check.source), 1);

    touch(&check.source);
    check
        .edits
        .highlight(0, pages[0], &[[30., 85., 90., 85., 30., 55., 90., 55.]])
        .unwrap();
    let copy = check.source.with_file_name("converted-copy.pdf");
    let pages = boxes(&check);
    let saved = check
        .edits
        .save(Some(&copy), &check.revision, &pages)
        .unwrap();
    assert_eq!(saved, super::Saved::Done);
    assert_eq!((notes(&check.source), notes(&copy)), (1, 2));
    assert_eq!(rotations(&copy), turned);
}

/// The opening destination follows its page through a deletion and a move, and Undo brings it back.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn the_opening_destination_follows_its_page() {
    let mut check = check("opening", 1);
    numbered_opening(&check.source, 4, Some(2));
    check.original = fs::read(&check.source).unwrap();
    check.revision = engine::file_revision(&check.source).unwrap();
    let opening = |check: &Check| {
        let path = current(check);
        let count = engine::read_page_sizes(&path).unwrap().page_count as usize;
        engine::read_pdf_catalog(&path).unwrap().opening_page(count)
    };
    assert_eq!(opening(&check), Some(3));
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    assert_eq!(opening(&check), Some(2));
    run(
        &mut check,
        PageOp::Move {
            pages: vec![1],
            insert_at: 0,
        },
    )
    .unwrap();
    assert_eq!(numbers(&current(&check)), ["3", "2", "4"]);
    assert_eq!(opening(&check), Some(1));
    assert!(check.edits.undo() && check.edits.undo());
    assert_eq!(opening(&check), Some(3));
    assert_eq!(fs::read(&check.source).unwrap(), check.original);
}

/// `pdfinfo`'s Title line: the Info dictionary an independent reader finds.
fn title(pdf: &Path) -> String {
    let out = Command::new("pdfinfo").arg(pdf).output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("Title:").map(|t| t.trim().to_owned()))
        .unwrap_or_default()
}

pub(crate) fn saved_outline(entry: serde_json::Value) -> serde_json::Value {
    let mut doc = check("turned-xyz", 1);
    doc.edits
        .import_metadata(super::metadata::read(&doc.source, 1).unwrap());
    let mut next = doc.edits.metadata().clone();
    next.bookmarks = Some(vec![entry]);
    assert!(doc.edits.set_metadata(next).unwrap());
    doc.edits.save(None, &doc.revision, &boxes(&doc)).unwrap();
    let result = Command::new("qpdf")
        .args(["--json=2", "--json-key=outlines", "--"])
        .arg(&doc.source)
        .output()
        .unwrap();
    assert!(result.status.success());
    let pdf: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let dest = &pdf["outlines"][0]["dest"];
    assert_eq!(dest[1], "/XYZ");
    assert_eq!(dest[2].as_f64(), Some(75.));
    assert_eq!(dest[3].as_f64(), Some(80.));
    catalog(&doc.source)["bookmarks"][0].take()
}

fn catalog(pdf: &Path) -> serde_json::Value {
    let scratch = engine::Scratch::create().unwrap();
    let job = serde_json::json!({"kind": "pdf-operation", "options": {"operation": "readCatalog"}});
    engine::run(&[pdf], &scratch, job).unwrap().report["data"].clone()
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn deleting_a_page_preserves_the_closed_outline_through_undo_redo_and_save() {
    let mut doc = check_pdf("delete-outlines", |path| {
        fs::write(
            path,
            fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../native/pdf-page-ops/tests/fixtures/delete-outlines.pdf"
            ))
            .unwrap(),
        )
        .unwrap();
    });
    let snapshot = doc.source.with_extension("inspect.pdf");
    let inspect = |path: &Path, deleted: bool| {
        fs::copy(path, &snapshot).unwrap();
        let result = Command::new("qpdf")
            .args(["--json=2", "--json-key=outlines", "--json-key=qpdf", "--"])
            .arg(&snapshot)
            .output()
            .unwrap();
        // qpdf answers 3 for a readable file with warnings; the fixture's pages name no resources.
        assert!(
            matches!(result.status.code(), Some(0 | 3)),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let pdf: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let items = pdf["outlines"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        if deleted {
            assert_eq!(items[0]["title"], "Survivor");
            assert_eq!(items[0]["destpageposfrom1"], 2);
        } else {
            assert_eq!(items[0]["title"], "Same");
            assert_eq!(items[0]["kids"][0]["title"], "Named");
            assert_eq!(items[0]["kids"][0]["kids"][0]["destpageposfrom1"], 3);
        }
        assert_eq!(items[1]["title"], "Same");
        let closed = items[1]["object"].as_str().unwrap();
        assert_eq!(
            pdf["qpdf"][1][format!("obj:{closed}")]["value"]["/Count"],
            -1
        );
        assert_eq!(items[1]["kids"][0]["title"], "Remote");
        assert_eq!(items[2]["title"], "Folder");
    };
    inspect(&doc.source, false);
    run(&mut doc, PageOp::Delete { pages: vec![1] }).unwrap();
    inspect(&current(&doc), true);
    assert!(doc.edits.undo());
    inspect(&current(&doc), false);
    assert!(doc.edits.redo());
    inspect(&current(&doc), true);
    doc.edits.save(None, &doc.revision, &boxes(&doc)).unwrap();
    inspect(&doc.source, true);
}

/// Section 9.2: labels, a bookmark and the opening page are one history with the annotations. Save
/// writes them, an independent read finds them, `/Info` stays; a page operation takes an unsaved label
/// edit into its bytes first and the engine moves every part with the pages; Undo brings it back unsaved.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn labels_bookmarks_and_the_opening_page_save_and_follow_a_page_operation() {
    use crate::history::metadata::{LabelRange, Opening, replace};
    let mut check = check("metadata", 4);
    check
        .edits
        .import_metadata(super::metadata::read(&check.source, 4).unwrap());
    let read = check.edits.metadata().clone();
    assert_eq!(read.bookmarks.as_deref(), Some(&[][..]));
    assert_eq!(read.opening, Some(Opening(None)));
    let mut next = read.clone();
    let roman = LabelRange {
        start_page: 1,
        style: Some("r".into()),
        prefix: String::new(),
        start_number: 1,
    };
    next.labels = Some(replace(4, read.labels.as_deref().unwrap(), 1, 2, &roman));
    next.bookmarks = Some(vec![serde_json::json!({"title": "Chapter", "pageIndex": 2,
        "namedDest": null, "bold": false, "italic": false, "color": null, "items": []})]);
    next.opening = Some(Opening(Some(3)));
    assert!(check.edits.set_metadata(next).unwrap());
    assert!(check.edits.dirty() && check.edits.labels_dirty());
    check
        .edits
        .save(None, &check.revision, &boxes(&check))
        .unwrap();
    assert!(!check.edits.dirty());
    let saved = catalog(&check.source);
    assert_eq!(saved["pageLabels"][0]["style"], "r");
    assert_eq!(saved["pageLabels"][1]["pageIndex"], 2);
    assert_eq!(saved["bookmarks"][0]["title"], "Chapter");
    assert_eq!(saved["bookmarks"][0]["pageIndex"], 2);
    assert_eq!(saved["openingPageIndex"], 3);
    assert_eq!(title(&check.source), "Numbered fixture");

    // An unsaved prefix on page 4, then page 1 deleted.
    let mut prefixed = check.edits.metadata().clone();
    let plate = LabelRange {
        start_page: 1,
        style: None,
        prefix: "Plate".into(),
        start_number: 1,
    };
    prefixed.labels = Some(replace(
        4,
        prefixed.labels.as_deref().unwrap(),
        4,
        4,
        &plate,
    ));
    assert!(check.edits.set_metadata(prefixed.clone()).unwrap());
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    let after = current(&check);
    let moved = catalog(&after);
    assert_eq!(
        moved["bookmarks"][0]["pageIndex"], 1,
        "the bookmark follows its page"
    );
    assert_eq!(moved["openingPageIndex"], 2, "so does the opening page");
    let labels = crate::page_labels::PageLabels::from_report(moved["pageLabels"].clone(), 3);
    assert_eq!(
        (1..=3)
            .map(|page| labels.label(page).unwrap_or_default())
            .collect::<Vec<_>>(),
        // Page 3 kept its own label, 3, when pages 1-2 became roman.
        ["ii", "3", "Plate"]
    );
    assert_eq!(title(&after), "Numbered fixture");
    assert_eq!(
        *check.edits.metadata(),
        crate::history::metadata::Metadata::from_catalog(&moved, 3)
    );
    assert!(check.edits.undo());
    assert_eq!(
        *check.edits.metadata(),
        prefixed,
        "the edit is back, unsaved"
    );
    assert!(check.edits.labels_dirty());
    assert!(check.edits.undo());
    assert!(!check.edits.dirty());
}

/// Two independently editable FreeText labels share a painted form. The resource
/// graph fits the inline recovery allowance once, but not a second time.
fn painted_labels(path: &Path, extra: &str) {
    let appearance = "0.8 0.9 1 rg 0 0 200 55 re f 0 0.15 0.6 rg 0 0 8 55 re f BT /F 18 Tf 0 g 15 18 Td (Original label) Tj ET";
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
    ];
    for id in [5, 6] {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [{id} 0 R] >>"
        ));
    }
    for i in 0..2 {
        objects.push(format!("<< /Type /Annot /Subtype /FreeText /P {} 0 R /NM (label-{i}) {extra} /Contents (Original label) /Rect [30 60 230 115] /DA (/F 18 Tf 0 g) /AP << /N 7 0 R >> >>", 3 + i));
    }
    objects.push(format!("<< /Type /XObject /Subtype /Form /BBox [0 0 200 55] /Resources << /Font << /F 8 0 R >> /Extra 9 0 R >> /Length {} >>\nstream\n{appearance}\nendstream", appearance.len()));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Times-Italic >>".into());
    let size = 600 * 1024;
    objects.push(format!(
        "<< /Length {size} >>\nstream\n{}\nendstream",
        "x".repeat(size)
    ));
    write_pdf(path, objects);
}

fn inline_label_ink(path: &Path) -> Vec<u8> {
    let result = Command::new("pdftoppm")
        .args([
            "-singlefile",
            "-r",
            "72",
            "-x",
            "20",
            "-y",
            "60",
            "-W",
            "160",
            "-H",
            "40",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(result.status.success() && result.stdout.starts_with(b"P6"));
    result.stdout
}

#[test]
#[ignore = "requires evb-engine, pdftoppm and EVB_PAGES_CHECK_DIR"]
fn label_write_recovers_inline_paint_after_undo_of_a_saved_edit() {
    let mut doc = check_pdf("inline-after-undo", |path| {
        // U+4E2D drawn as paths, independent of the portable editor fonts.
        let ink = "0.1 0.2 0.8 RG 3 w 10 10 30 20 re S 25 2 m 25 38 l S";
        write_pdf(path, vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R] >>".into(),
            "<< /Type /Annot /Subtype /FreeText /P 3 0 R /NM (foreign) /Contents <FEFF4E2D> /Rect [20 100 180 140] /DA (/Helv 16 Tf 0 g) /AP << /N 5 0 R >> >>".into(),
            format!("<< /Type /XObject /Subtype /Form /BBox [0 0 160 40] /Resources << >> /Length {} >>\nstream\n{ink}\nendstream", ink.len()),
        ]);
    });
    let original = inline_label_ink(&doc.source);
    let pages = boxes(&doc);
    let label = doc.edits.get("foreign").unwrap();
    assert!(label.fields.contains_key("recoveryData"));
    let mut draft = super::NoteDraft::editing(label).unwrap();
    draft.text = "Latin".into();
    doc.edits
        .accept_note(doc.edits.prepare_note(draft, pages[0])().unwrap())
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert_ne!(inline_label_ink(&doc.source), original);
    assert!(doc.edits.undo());
    doc.revision = engine::file_revision(&doc.source).unwrap();
    store_drafts(&doc);
    let store = doc.edits.document.store.clone().unwrap();
    let id = doc.edits.directory_id().unwrap();
    let source = doc.source.clone();
    drop(doc);

    let directory = crate::store::directory::DocumentDirectory::open(&store, &id).unwrap();
    let (mut edits, _) =
        PilotEdit::recover(source.clone(), &store, directory, "tab", |_| Some(pages[0])).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let saved = PilotEdit::read_annotations(&source).unwrap();
    assert_eq!(saved[0].fields["text"], "Latin");
    edits.import_with_pages(saved, &revision, &pages).unwrap();
    edits.regenerate_previews(|_| Some(pages[0]));
    assert!(edits.preview(edits.get("foreign").unwrap()).is_some());
    let mut note = super::NoteDraft::sticky(0, pages[0], [240., 155.], "#ffc400").unwrap();
    note.text = "Independent note".into();
    edits.accept_sticky(note).unwrap();
    edits.save(None, &revision, &pages).unwrap();
    let reopened = PilotEdit::read_annotations(&source).unwrap();
    assert!(
        reopened
            .iter()
            .any(|e| e.identity.id == "foreign" && e.fields["text"] == "中")
    );
    assert!(reopened.iter().any(|e| {
        e.fields
            .get("contents")
            .is_some_and(|v| v == "Independent note")
    }));
    assert_eq!(inline_label_ink(&source), original);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn label_write_previews_a_move_when_the_original_graph_reaches_a_page() {
    let mut doc = check_pdf("private-label", |path| {
        painted_labels(path, "/Private 3 0 R")
    });
    let pages = boxes(&doc);
    let id = "label-0";
    assert!(doc.edits.move_by(id, 0.25, 0.).unwrap());
    doc.edits
        .regenerate_previews(|i| pages.get(i as usize).copied());
    assert!(doc.edits.preview(doc.edits.get(id).unwrap()).is_some());
    let moved = doc.edits.get(id).unwrap().fields["rect"].clone();
    let mut draft = super::NoteDraft::editing(doc.edits.get(id).unwrap()).unwrap();
    draft.text = "Changed label".into();
    doc.edits
        .accept_note(doc.edits.prepare_note(draft, pages[0])().unwrap())
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(
        PilotEdit::read_annotations(&doc.source)
            .unwrap()
            .iter()
            .any(|e| e.identity.id == id && e.fields["text"] == "Changed label")
    );
    assert!(doc.edits.undo());
    doc.edits
        .regenerate_previews(|i| pages.get(i as usize).copied());
    assert!(doc.edits.preview(doc.edits.get(id).unwrap()).is_some());
    let mut note = super::NoteDraft::sticky(0, pages[0], [45., 155.], "#ffc400").unwrap();
    note.text = "Independent note".into();
    doc.edits.accept_sticky(note).unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
    let label = reopened.iter().find(|e| e.identity.id == id).unwrap();
    assert_eq!(label.fields["text"], "Original label");
    assert!(crate::history::semantic::same_field_within(
        label.kind,
        "rect",
        label.fields.get("rect"),
        Some(&moved),
        Some(crate::history::semantic::PageRounding::for_page(pages[0])),
    ));
    assert!(reopened.iter().any(|e| {
        e.fields
            .get("contents")
            .is_some_and(|v| v == "Independent note")
    }));
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn label_write_turns_a_moved_foreign_label_and_undo_saves_its_old_angle() {
    let mut doc = check_pdf("turned-foreign", |path| {
        let ink = "BT /Bold 16 Tf 8 20 Td (Label) Tj ET";
        write_pdf(path, vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Rotate 90 /Resources << >> /Annots [4 0 R] >>".into(),
            "<< /Type /Annot /Subtype /FreeText /P 3 0 R /NM (foreign) /Contents (Label) /Rect [70 120 230 180] /DA (/Bold 16 Tf 0 g) /AP << /N 5 0 R >> >>".into(),
            format!("<< /Type /XObject /Subtype /Form /BBox [0 0 160 60] /Resources << /Font << /Bold 6 0 R >> >> /Length {} >>\nstream\n{ink}\nendstream", ink.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".into(),
        ]);
    });
    let pages = boxes(&doc);
    let id = "foreign";
    let original = doc.edits.get(id).unwrap().fields["rect"].clone();
    assert!(doc.edits.move_by(id, 0.1, 0.1).unwrap());
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let read = || PilotEdit::read_annotations(&doc.source).unwrap().remove(0);
    let moved = read();
    assert_ne!(moved.fields["rect"], original);
    for (degrees, angle) in [(-90., 0), (90., 180)] {
        assert!(
            doc.edits
                .change_selection([(id, super::AnnotationEdit::Turn(&pages, degrees))])
                .unwrap()
        );
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        let turned = read();
        assert_eq!(turned.fields["rotation"], angle);
        assert_eq!(turned.fields["rect"], moved.fields["rect"]);
        assert!(doc.edits.undo());
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        let restored = read();
        assert_eq!(restored.fields["rotation"], 90);
        assert_eq!(restored.fields["rect"], moved.fields["rect"]);
    }
}

#[test]
#[ignore = "requires evb-engine, pdftoppm and EVB_PAGES_CHECK_DIR"]
fn label_write_restores_both_painted_forms_after_edit_save_undo_save() {
    use base64::Engine as _;
    let mut doc = check_pdf("painted-labels", |path| painted_labels(path, ""));
    let pages = boxes(&doc);
    let render = |path: &Path, page: usize| {
        let result = Command::new("pdftoppm")
            .args(["-r", "72", "-f", &page.to_string(), "-singlefile"])
            .arg(path)
            .output()
            .unwrap();
        assert!(result.status.success() && result.stdout.starts_with(b"P6"));
        result.stdout
    };
    let originals = [render(&doc.source, 1), render(&doc.source, 2)];
    for (i, page) in pages.iter().enumerate() {
        let entity = doc.edits.get(&format!("label-{i}")).unwrap();
        assert_eq!(entity.fields.contains_key("recoveryData"), i == 0);
        let mut draft = super::NoteDraft::editing(entity).unwrap();
        draft.text = "Changed label".into();
        doc.edits
            .accept_note(doc.edits.prepare_note(draft, *page)().unwrap())
            .unwrap();
    }
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    for (i, original) in originals.iter().enumerate() {
        assert!(
            &render(&doc.source, i + 1) != original,
            "edit on page {}",
            i + 1
        );
    }
    assert!(doc.edits.undo() && doc.edits.undo());
    doc.edits
        .regenerate_previews(|i| pages.get(i as usize).copied());
    for (i, original) in originals.iter().enumerate() {
        let label = doc.edits.get(&format!("label-{i}")).unwrap();
        let preview = doc.edits.preview(label).unwrap();
        let path = doc.source.with_extension(format!("preview-{i}.pdf"));
        fs::write(
            &path,
            base64::engine::general_purpose::STANDARD
                .decode(&preview.document)
                .unwrap(),
        )
        .unwrap();
        assert!(&render(&path, 1) == original, "preview on page {}", i + 1);
    }
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    for (i, original) in originals.iter().enumerate() {
        assert!(
            &render(&doc.source, i + 1) == original,
            "original appearance on page {}",
            i + 1
        );
    }

    // Hold the first pane's red shape while the second pane changes the color.
    let id = "label-0";
    assert!(doc.edits.recolor(id, "#ff0000").unwrap());
    let mut draft = super::NoteDraft::editing(doc.edits.get(id).unwrap()).unwrap();
    draft.text = "New words".into();
    let held = doc.edits.prepare_note(draft, pages[0])().unwrap();
    let path = doc.source.with_extension("merged.pdf");
    fs::write(&path, &held.bytes).unwrap();
    let red = render(&path, 1);
    assert!(doc.edits.recolor(id, "#0000ff").unwrap());
    doc.edits.accept_note(held).unwrap();
    let live = doc.edits.get(id).unwrap();
    assert_eq!(live.fields["text"], "New words");
    assert_eq!(live.fields["color"], "#0000ff");
    assert!(doc.edits.preview(live).is_none());
    doc.edits
        .regenerate_previews(|i| pages.get(i as usize).copied());
    let current = doc.edits.preview(doc.edits.get(id).unwrap()).unwrap();
    fs::write(
        &path,
        base64::engine::general_purpose::STANDARD
            .decode(&current.document)
            .unwrap(),
    )
    .unwrap();
    let blue = render(&path, 1);
    assert!(blue != red, "the display still has the held red paint");
    assert!(!doc.edits.stale_previews());
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(
        render(&doc.source, 1) == blue,
        "the merged preview differs from Save"
    );
    assert!(doc.edits.undo());
    let undone = doc.edits.get(id).unwrap();
    assert_eq!(undone.fields["text"], "Original label");
    assert_eq!(undone.fields["color"], "#0000ff");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn label_write_commits_style_and_text_together_and_undo_restores_both() {
    let mut doc = check("styled-label", 1);
    let pages = boxes(&doc);
    doc.edits
        .free_text(0, pages[0], [10., 50., 180., 80.], 14., "Before")
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let mut doc = check_pdf("styled-label-reopened", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let original = doc.edits.live().next().unwrap().clone();
    let mut draft = super::NoteDraft::editing(&original).unwrap();
    draft.text = "After".into();
    draft.restyle_label("fontSize", serde_json::json!(22.));
    draft.restyle_label("color", serde_json::json!("#123456"));
    doc.edits
        .accept_note(doc.edits.prepare_note(draft, pages[0])().unwrap())
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let saved = PilotEdit::read_annotations(&doc.source).unwrap().remove(0);
    assert_eq!(saved.fields["text"], "After");
    assert_eq!(saved.fields["fontSize"].as_f64(), Some(22.));
    assert_eq!(saved.fields["color"], "#123456");
    assert!(doc.edits.undo() && !doc.edits.can_undo());
    let undone = doc.edits.get(&original.identity.id).unwrap();
    for field in ["text", "color", "fontSize", "rect"] {
        assert_eq!(undone.fields[field], original.fields[field]);
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn label_write_fits_a_dragged_draft_and_undo_restores_its_original_box() {
    let mut doc = check("dragged-label", 1);
    let page = boxes(&doc)[0];
    doc.edits
        .free_text(0, page, [10., 50., 180., 80.], 14., "Before")
        .unwrap();
    doc.edits.save(None, &doc.revision, &[page]).unwrap();
    let mut doc = check_pdf("dragged-label-reopened", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let original = doc.edits.live().next().unwrap().clone();
    let mut draft = super::NoteDraft::editing(&original).unwrap();
    draft.text = "After\nMoving".into();
    draft.restyle_label("fontSize", serde_json::json!(18.));
    draft.restyle_label(
        "rect",
        serde_json::json!({"left":0.2,"top":0.25,"width":0.4,"height":0.16}),
    );
    let prepared = doc.edits.prepare_note(draft, page)().unwrap();
    doc.edits.accept_note(prepared).unwrap();
    doc.edits.save(None, &doc.revision, &[page]).unwrap();
    let saved = PilotEdit::read_annotations(&doc.source).unwrap().remove(0);
    assert_eq!(saved.fields["text"], "After\nMoving");
    assert_eq!(saved.fields["fontSize"].as_f64(), Some(18.));
    let rect = super::kinds::bounds(&saved).unwrap();
    assert!((rect.left - 0.2).abs() < 0.001 && (rect.top - 0.25).abs() < 0.001);
    assert!((rect.width - 0.4).abs() < 0.001 && rect.height > 0.25);
    assert!(doc.edits.undo() && !doc.edits.can_undo());
    let restored = doc.edits.get(&original.identity.id).unwrap();
    for key in ["text", "fontSize", "rect"] {
        assert_eq!(restored.fields[key], original.fields[key]);
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn label_write_grows_a_reopened_box_at_the_chosen_type_size() {
    let mut doc = check_pdf("long-label", |path| {
        write_pdf(
            path,
            vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>".into(),
            ],
        )
    });
    let pages = boxes(&doc);
    doc.edits
        .free_text(0, pages[0], [60., 660., 330., 696.], 22., "First")
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let mut doc = check_pdf("long-label-reopened", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let original = doc.edits.live().next().unwrap().clone();
    assert_eq!(original.fields["fontSize"].as_f64(), Some(22.));
    let mut draft = super::NoteDraft::editing(&original).unwrap();
    draft.text = (1..=8)
        .map(|n| format!("Line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    doc.edits
        .accept_note(doc.edits.prepare_note(draft, pages[0])().unwrap())
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let saved = PilotEdit::read_annotations(&doc.source).unwrap().remove(0);
    assert_eq!(saved.identity.pdf_ref, original.identity.pdf_ref);
    assert_eq!(saved.fields["fontSize"].as_f64(), Some(22.));
    let before = super::kinds::bounds(&original).unwrap();
    let after = super::kinds::bounds(&saved).unwrap();
    assert!(after.height > before.height * 6.);
    assert!((after.width - before.width).abs() < 1e-5 && (after.top - before.top).abs() < 1e-5);
    assert!(doc.edits.undo());
    let undone = doc.edits.get(&original.identity.id).unwrap();
    assert_eq!(undone.fields["text"], "First");
    assert!((super::kinds::bounds(undone).unwrap().height - before.height).abs() < 1e-5);
}

/// After a crash the draft still holds the box as it was placed. The file holds it rounded.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn label_write_accepts_a_saved_box_that_was_read_back_from_the_file() {
    let mut doc = check("read-back", 1);
    let pages = boxes(&doc);
    doc.edits
        .free_text(
            0,
            pages[0],
            [10.007_231_4, 50.123_456_7, 90.763_712_9, 71.333_333_3],
            14.,
            "First",
        )
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let placed = doc.edits.live().next().unwrap().clone();
    let mut reopened = check_pdf("read-back-reopened", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let read = reopened.edits.live().next().unwrap().clone();
    assert_eq!(read.identity.id, placed.identity.id);
    assert_ne!(
        read.fields["rect"], placed.fields["rect"],
        "nothing rounded"
    );

    let mut draft = super::NoteDraft::editing(&placed).unwrap();
    draft.reconcile_with_file(&read, pages[0]);
    draft.text = "First\nSecond\nThird".into();
    let moved = draft.clone();
    reopened
        .edits
        .accept_note(reopened.edits.prepare_note(draft, pages[0])().unwrap())
        .unwrap();
    reopened
        .edits
        .save(None, &reopened.revision, &pages)
        .unwrap();
    let saved = PilotEdit::read_annotations(&reopened.source).unwrap();
    assert_eq!(saved[0].fields["text"], "First\nSecond\nThird");

    // A box somebody really moved meanwhile is still not overwritten.
    let mut other = check_pdf("read-back-moved", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let mut rect = super::kinds::bounds(&read).unwrap();
    rect.left += 0.000_005;
    other
        .edits
        .update(
            &read.identity.id,
            [("rect".into(), serde_json::json!(rect))]
                .into_iter()
                .collect(),
        )
        .unwrap();
    let refused = other
        .edits
        .accept_note(other.edits.prepare_note(moved, pages[0])().unwrap());
    assert_eq!(refused.unwrap_err().code, "changed");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn one_point_move_on_a_14400_pt_page_is_dirty_saved_recovered_and_undone() {
    let mut doc = check_pdf("wide-14400", |path| {
        write_pdf(
            path,
            vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 14400 14400] /Resources << >> >>"
                    .into(),
            ],
        )
    });
    let pages = boxes(&doc);
    doc.edits
        .free_text(0, pages[0], [1000., 2000., 1400., 2120.], 24., "Wide")
        .unwrap();
    let mut sticky = super::NoteDraft::sticky(0, pages[0], [3000., 4000.], "#ffc400").unwrap();
    sticky.text = "Pin".into();
    doc.edits.accept_sticky(sticky).unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();

    let mut reopened = check_pdf("wide-14400-reopened", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    assert!(!reopened.edits.dirty());
    let label_id = reopened
        .edits
        .live()
        .find(|e| e.kind == crate::history::annotations::Kind::TextBox)
        .unwrap()
        .identity
        .id
        .clone();
    let note_id = reopened
        .edits
        .live()
        .find(|e| e.kind == crate::history::annotations::Kind::Note)
        .unwrap()
        .identity
        .id
        .clone();
    let before = super::kinds::bounds(reopened.edits.get(&label_id).unwrap()).unwrap();

    // Move by 1 pt on a 14,400 pt page (~6.94e-5 < old QUANTUM 1e-4).
    let one_pt = 1.0 / 14_400.0;
    assert!(reopened.edits.move_by(&label_id, one_pt, 0.0).unwrap());
    assert!(
        reopened.edits.dirty(),
        "1 pt move on 14,400 pt page must be unsaved"
    );
    let pending = reopened.edits.history.annotations().pending_changes();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1, vec!["rect"]);

    // Crash recovery keeps the 1 pt move.
    let permit = Arc::new(());
    reopened
        .edits
        .clone()
        .store_drafts(
            &reopened.revision,
            &super::NoteDrafts::new(),
            &Arc::downgrade(&permit),
        )
        .unwrap();
    let dir_id = reopened.edits.directory_id().unwrap();
    let store_root =
        PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("wide-14400-reopened");
    let store = Store::open(&store_root).unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();
    let (mut recovered, _) =
        PilotEdit::recover(reopened.source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
    recovered
        .import_with_pages(
            PilotEdit::read_annotations(&reopened.source).unwrap(),
            &reopened.revision,
            &pages,
        )
        .unwrap();
    assert!(recovered.dirty(), "recovered 1 pt move must stay unsaved");
    let recovered_rect = super::kinds::bounds(recovered.get(&label_id).unwrap()).unwrap();
    assert!((recovered_rect.left - (before.left + one_pt)).abs() < 1e-9);
    drop(recovered);

    // Save writes the 1 pt move to disk and re-read is clean.
    reopened
        .edits
        .save(None, &reopened.revision, &pages)
        .unwrap();
    assert!(!reopened.edits.dirty());
    let saved_entities = PilotEdit::read_annotations(&reopened.source).unwrap();
    let saved_label = saved_entities
        .iter()
        .find(|e| e.identity.id == label_id)
        .unwrap();
    let saved_rect = super::kinds::bounds(saved_label).unwrap();
    assert!((saved_rect.left - (before.left + one_pt)).abs() < 1e-6);
    assert_ne!(saved_rect, before);
    let new_rev = engine::file_revision(&reopened.source).unwrap();
    reopened
        .edits
        .import_with_pages(saved_entities, &new_rev, &pages)
        .unwrap();
    assert!(!reopened.edits.dirty());

    // Undo back to the saved state clears the unsaved mark.
    assert!(reopened.edits.move_by(&note_id, one_pt, 0.0).unwrap());
    assert!(reopened.edits.dirty());
    assert!(reopened.edits.undo());
    assert!(!reopened.edits.dirty());
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn rereading_saved_annotations_on_rotated_and_large_crop_origin_pages_stays_clean() {
    let mut doc = check_pdf("large-crop-reread", |path| {
        write_pdf(
            path,
            vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R] /Count 5 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20000 20000] /CropBox [10000 10000 10612 10792] /Rotate 90 /Resources << >> >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20000 20000] /CropBox [10000 12000 10612 12792] /Rotate 270 /Resources << >> >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20000 20000] /CropBox [8000 9000 8612 9792] /Rotate 180 /Resources << >> >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20000 20000] /CropBox [10500 11500 10700 11700] /Rotate 90 /Resources << >> >>".into(),
            ],
        )
    });
    let pages = boxes(&doc);

    // Ink with 2,000 points on rotated + large-crop-origin page 1.
    let stroke: Vec<[f64; 2]> = (0..2_000)
        .map(|i| {
            let t = i as f64 / 1_999.0;
            [0.08 + 0.84 * t, 0.12 + 0.7 * (t * 17.0).sin().abs()]
        })
        .collect();
    let ink_id = doc
        .edits
        .ink(1, &[stroke], "#1d4ed8", 2.3456, 0.85)
        .unwrap();

    // Highlight with 200 quads on rotated + large-crop-origin page 2.
    let p2 = pages[2];
    let quads: Vec<[f64; 8]> = (0..200)
        .map(|i| {
            let row = (i / 4) as f64;
            let col = (i % 4) as f64;
            let x0 = p2.view_box[0] + 20.0 + col * 140.0;
            let x1 = x0 + 110.0;
            let y0 = p2.view_box[1] + 20.0 + row * 14.0;
            let y1 = y0 + 10.0;
            [x0, y1, x1, y1, x0, y0, x1, y0]
        })
        .collect();
    let hl_id = doc
        .edits
        .markup("Highlight", 2, p2, &quads, "#ffdf40", 0.5)
        .unwrap();

    // Free-turned picture on rotated + large-crop-origin page 3, plus a free-turned picture on page 0.
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(40, 20, image::Rgba([30, 120, 210, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let mut img = PilotEdit::image_draft(3, pages[3], &png).unwrap();
    img.fields["rotation"] = serde_json::json!(32.5);
    let img_id = doc.edits.accept_image(img).unwrap();
    let mut turned_img = PilotEdit::image_draft(0, pages[0], &png).unwrap();
    turned_img.fields["rotation"] = serde_json::json!(32.5);
    let turned_img_id = doc.edits.accept_image(turned_img).unwrap();

    // Label with fractional coords & fontSize on rotated + large-crop-origin page 1.
    let p1 = pages[1];
    doc.edits
        .free_text(
            1,
            p1,
            [
                p1.view_box[0] + 40.123_456,
                p1.view_box[1] + 80.654_321,
                p1.view_box[0] + 280.987_654,
                p1.view_box[1] + 130.333_333,
            ],
            14.123456,
            "Cropped rotated label",
        )
        .unwrap();
    let label_id = doc
        .edits
        .live()
        .find(|e| e.kind == crate::history::annotations::Kind::TextBox)
        .unwrap()
        .identity
        .id
        .clone();

    // Sticky note on page 0 and narrow-crop (200 pt wide, origin > 10,000 pt) page 4.
    let mut sticky = super::NoteDraft::sticky(0, pages[0], [100.333, 400.777], "#ffc400").unwrap();
    sticky.text = "Sticky".into();
    let note_id = sticky.id().to_owned();
    doc.edits.accept_sticky(sticky).unwrap();
    let p4 = pages[4];
    doc.edits
        .free_text(
            4,
            p4,
            [
                p4.view_box[0] + 15.123_456,
                p4.view_box[1] + 25.654_321,
                p4.view_box[0] + 185.987_654,
                p4.view_box[1] + 75.333_333,
            ],
            12.345678,
            "Narrow crop",
        )
        .unwrap();
    let narrow_id = doc
        .edits
        .live()
        .find(|e| e.page_index == 4)
        .unwrap()
        .identity
        .id
        .clone();

    let authored: std::collections::HashMap<_, _> = doc
        .edits
        .live()
        .map(|e| (e.identity.id.clone(), e.clone()))
        .collect();

    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(!doc.edits.dirty());

    let parsed = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(parsed.len(), 7);
    for read in &parsed {
        let before = &authored[&read.identity.id];
        let rounding = Some(crate::history::semantic::PageRounding::for_page(
            pages[read.page_index as usize],
        ));
        if read.identity.id == ink_id {
            assert!(
                crate::history::semantic::same_field_within(
                    read.kind,
                    "strokes",
                    before.fields.get("strokes"),
                    read.fields.get("strokes"),
                    rounding,
                ),
                "2000-point ink strokes drifted past tolerance on large crop origin"
            );
            assert!(
                crate::history::semantic::same_field_within(
                    read.kind,
                    "strokeWidth",
                    before.fields.get("strokeWidth"),
                    read.fields.get("strokeWidth"),
                    rounding,
                ),
                "ink strokeWidth drifted past tolerance"
            );
        } else {
            assert!(
                crate::history::semantic::same_entity_within(before, read, rounding),
                "annotation {} ({:?}) drifted past tolerance after PDF round-trip: before={:?} read={:?}",
                read.identity.id,
                read.kind,
                before.fields,
                read.fields
            );
        }
    }

    // Re-reading the same bytes (both normal and preserve-baseline) stays clean and keeps authored numbers.
    let rev = engine::file_revision(&doc.source).unwrap();
    doc.edits
        .import_with_pages(parsed.clone(), &rev, &pages)
        .unwrap();
    assert!(!doc.edits.dirty());
    Arc::make_mut(&mut doc.edits.history)
        .read(parsed.clone(), true, Some(rev.clone()), &pages, None)
        .unwrap();
    assert!(!doc.edits.dirty());
    assert!(doc.edits.history.annotations().pending_changes().is_empty());

    // Sanity-check all seven survived round-trip cleanly.
    for id in [
        &ink_id,
        &hl_id,
        &img_id,
        &turned_img_id,
        &label_id,
        &note_id,
        &narrow_id,
    ] {
        assert!(doc.edits.get(id).is_some(), "missing {id}");
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_label_with_file_rounded_font_size_makes_no_spurious_edit_or_undo() {
    let mut doc = check("rounded-fontsize", 1);
    let pages = boxes(&doc);
    doc.edits
        .free_text(0, pages[0], [20., 80., 180., 120.], 14.123456, "Unchanged")
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let placed = doc.edits.live().next().unwrap().clone();
    let saved_on_disk = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_ne!(
        saved_on_disk[0].fields["fontSize"].as_f64(),
        Some(14.123456),
        "PDF must round fontSize"
    );

    // Open the label without changing fontSize, crash, recover, and commit against the PDF read.
    let draft = super::NoteDraft::editing(&placed).unwrap();
    let notes = super::NoteDrafts::from([("tab".into(), draft)]);
    let permit = Arc::new(());
    let rev = engine::file_revision(&doc.source).unwrap();
    doc.edits
        .clone()
        .store_drafts(&rev, &notes, &Arc::downgrade(&permit))
        .unwrap();
    let dir_id = doc.edits.directory_id().unwrap();
    let store_root =
        PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("rounded-fontsize");
    let store = Store::open(&store_root).unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();
    let mut raw_drafts = directory.drafts().unwrap().unwrap();
    let (mut recovered, mut restored_notes) =
        PilotEdit::recover(doc.source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
    recovered
        .import_with_pages(saved_on_disk.clone(), &rev, &pages)
        .unwrap();
    recovered.reconcile_recovered_notes(&mut restored_notes, &pages);
    let restored = restored_notes
        .for_tab("tab")
        .find(|n| n.id() == placed.identity.id)
        .unwrap()
        .clone();
    assert!(!restored.has_local_changes());
    recovered
        .accept_note(recovered.prepare_note(restored, pages[0])().unwrap())
        .unwrap();
    assert!(!recovered.dirty());
    assert!(!recovered.can_undo());
    assert_eq!(
        recovered.save(None, &rev, &pages).unwrap_err().code,
        "unchanged"
    );
    drop(recovered);

    // Even a pre-fix Next draft without `draftStyle` (so decode places the unrounded fontSize
    // into `draft.style`) must not create an edit or Undo entry when reconciled and committed.
    raw_drafts["annotationRecovery"]["payload"]["entities"][0]["identity"]
        .as_object_mut()
        .unwrap()
        .remove("draftStyle");
    let mut directory = crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();
    let expected = directory.snapshot().current.as_ref().map(|c| c.id);
    directory
        .set_drafts(
            expected,
            Some(raw_drafts),
            crate::store::directory::DraftGuard::default(),
        )
        .unwrap();
    drop(directory);
    let directory = crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();
    let (mut recovered, mut restored_notes) =
        PilotEdit::recover(doc.source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
    recovered
        .import_with_pages(saved_on_disk, &rev, &pages)
        .unwrap();
    recovered.reconcile_recovered_notes(&mut restored_notes, &pages);
    let restored = restored_notes
        .for_tab("tab")
        .find(|n| n.id() == placed.identity.id)
        .unwrap()
        .clone();
    recovered
        .accept_note(recovered.prepare_note(restored, pages[0])().unwrap())
        .unwrap();
    assert!(!recovered.dirty());
    assert!(!recovered.can_undo());
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn crash_recovery_preserves_changed_fields_inside_page_rounding_for_entity_and_draft() {
    let mut doc = check_pdf("uu256-changed-fields", |path| {
        write_pdf(
            path,
            vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 14400 14400] /UserUnit 256 /Resources << >> >>".into(),
            ],
        )
    });
    let pages = boxes(&doc);
    assert_eq!(pages[0].user_unit, 256.0);
    doc.edits
        .create(
            crate::history::annotations::Kind::Shape,
            0,
            serde_json::json!({
                "tool": "rectangle",
                "rect": {
                    "left": 100.0 / 14_400.0,
                    "top": 200.0 / 14_400.0,
                    "width": 300.0 / 14_400.0,
                    "height": 60.0 / 14_400.0,
                },
                "strokeColor": "#1d4ed8",
                "strokeWidth": 2.0,
                "fill": null,
                "opacity": 1.0,
            }),
        )
        .unwrap();
    doc.edits
        .free_text(0, pages[0], [100.0, 200.0, 400.0, 260.0], 24.0, "Exact")
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();

    // 7 px move at 6400% zoom on /UserUnit 256: X 100 -> 100.00042724609375 (exact f32,
    // inside page-wide f32 rounding 3.4e-8 of 14,400).
    let target_x = 100.000_427_246_093_75_f64;
    let dx = (target_x - 100.0) / 14_400.0;
    assert!(dx < crate::history::semantic::PageRounding::for_page(pages[0]).x);

    // 1. Committed move on saved rectangle: changedFields names "rect", so recovery keeps it dirty.
    let mut moved_doc = check_pdf("uu256-changed-entity", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let rect_id = moved_doc
        .edits
        .live()
        .find(|e| e.kind == crate::history::annotations::Kind::Shape)
        .unwrap()
        .identity
        .id
        .clone();
    assert!(moved_doc.edits.move_by(&rect_id, dx, 0.0).unwrap());
    assert!(moved_doc.edits.dirty());
    let permit = Arc::new(());
    moved_doc
        .edits
        .clone()
        .store_drafts(
            &moved_doc.revision,
            &super::NoteDrafts::new(),
            &Arc::downgrade(&permit),
        )
        .unwrap();
    let dir_id = moved_doc.edits.directory_id().unwrap();
    let store_root =
        PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("uu256-changed-entity");
    let store = Store::open(&store_root).unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();
    let (mut recovered, _) =
        PilotEdit::recover(moved_doc.source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
    recovered
        .import_with_pages(
            PilotEdit::read_annotations(&moved_doc.source).unwrap(),
            &moved_doc.revision,
            &pages,
        )
        .unwrap();
    assert!(
        recovered.dirty(),
        "named changedFields edit inside page rounding must remain dirty after recovery"
    );
    let recovered_rect = super::kinds::bounds(recovered.get(&rect_id).unwrap()).unwrap();
    assert!((recovered_rect.left * 14_400.0 - target_x).abs() < 1e-9);
    recovered.save(None, &moved_doc.revision, &pages).unwrap();
    let saved_after = PilotEdit::read_annotations(&moved_doc.source).unwrap();
    let saved_shape = saved_after
        .iter()
        .find(|e| e.identity.id == rect_id)
        .unwrap();
    let saved_rect = super::kinds::bounds(saved_shape).unwrap();
    assert!((saved_rect.left * 14_400.0 - target_x).abs() < 1e-5);
    drop(recovered);

    // 2. Open draft resized/moved by the same 7 px: recovery keeps style["rect"] and commits it.
    let draft_doc = check_pdf("uu256-changed-draft", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let placed = draft_doc
        .edits
        .live()
        .find(|e| e.kind == crate::history::annotations::Kind::TextBox)
        .unwrap()
        .clone();
    let label_id = placed.identity.id.clone();
    let mut draft = super::NoteDraft::editing(&placed).unwrap();
    let mut moved_rect = super::kinds::bounds(&placed).unwrap();
    moved_rect.left += dx;
    draft.restyle_label("rect", serde_json::json!(moved_rect));
    let notes = super::NoteDrafts::from([("tab".into(), draft)]);
    let permit = Arc::new(());
    draft_doc
        .edits
        .clone()
        .store_drafts(&draft_doc.revision, &notes, &Arc::downgrade(&permit))
        .unwrap();
    let dir_id = draft_doc.edits.directory_id().unwrap();
    let store_root =
        PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("uu256-changed-draft");
    let store = Store::open(&store_root).unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();
    let (mut recovered, mut restored_notes) =
        PilotEdit::recover(draft_doc.source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
    recovered
        .import_with_pages(
            PilotEdit::read_annotations(&draft_doc.source).unwrap(),
            &draft_doc.revision,
            &pages,
        )
        .unwrap();
    recovered.reconcile_recovered_notes(&mut restored_notes, &pages);
    let restored = restored_notes
        .for_tab("tab")
        .find(|n| n.id() == label_id)
        .unwrap()
        .clone();
    assert!(
        restored.has_local_changes(),
        "recovered open draft resize inside page rounding must stay pending"
    );
    let prepared = recovered.prepare_note(restored, pages[0])().unwrap();
    recovered.accept_note(prepared).unwrap();
    assert!(recovered.dirty());
    let accepted_rect = super::kinds::bounds(recovered.get(&label_id).unwrap()).unwrap();
    assert!((accepted_rect.left * 14_400.0 - target_x).abs() < 1e-9);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn accept_note_refuses_exact_in_memory_7px_move_in_linked_view() {
    let mut doc = check_pdf("uu256-linked-move", |path| {
        write_pdf(
            path,
            vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 14400 14400] /UserUnit 256 /Resources << >> >>".into(),
            ],
        )
    });
    let pages = boxes(&doc);
    doc.edits
        .free_text(0, pages[0], [100.0, 200.0, 400.0, 260.0], 24.0, "Linked")
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();

    let mut reopened = check_pdf("uu256-linked-move-reopened", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let live = reopened.edits.live().next().unwrap().clone();
    let id = live.identity.id.clone();

    // View 1 opens the saved box and resizes it.
    let mut draft = super::NoteDraft::editing(&live).unwrap();
    let mut resized = super::kinds::bounds(&live).unwrap();
    resized.width += 0.01;
    draft.restyle_label("rect", serde_json::json!(resized));

    // Linked view 2 moves the saved box by 7 px at 6400% (inside page-wide f32 rounding).
    let dx = 0.000_427_246_093_75_f64 / 14_400.0;
    assert!(dx < crate::history::semantic::PageRounding::for_page(pages[0]).x);
    assert!(reopened.edits.move_by(&id, dx, 0.0).unwrap());

    // View 1's commit must refuse because rect_before vs live entity is exact in memory.
    let prepared = reopened.edits.prepare_note(draft, pages[0])().unwrap();
    let refused = reopened.edits.accept_note(prepared);
    assert_eq!(refused.unwrap_err().code, "changed");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn sticky_note_keeps_its_size_and_centre_at_the_edge_of_a_scaled_page() {
    for unit in [1, 2] {
        let mut doc = check_pdf(&format!("pin-{unit}"), |path| {
            write_pdf(
                path,
                vec![
                    "<< /Type /Catalog /Pages 2 0 R >>".into(),
                    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 200] /Rotate 90 /UserUnit {unit} /Resources << >> >>"
                    ),
                ],
            );
        });
        let pages = boxes(&doc);
        let mut note = super::NoteDraft::sticky(0, pages[0], [0., 0.], "#ffc400").unwrap();
        let placed = note.marker().unwrap().pdf(pages[0]).unwrap();
        note.text = "Edge".into();
        doc.edits.accept_sticky(note).unwrap();
        doc.edits.save(None, &doc.revision, &pages).unwrap();

        let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
        let saved = super::kinds::bounds(&reopened[0])
            .unwrap()
            .pdf(pages[0])
            .unwrap();
        assert_eq!(saved, placed, "UserUnit {unit}");
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn case_a_14400_user_unit_2_small_drag_is_dirty_saved_recovered_and_undone() {
    let mut doc = check_pdf("case-a-wide-uu2", |path| {
        write_pdf(
            path,
            vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 14400 14400] /UserUnit 2 /Resources << >> >>".into(),
            ],
        )
    });
    let pages = boxes(&doc);
    assert_eq!(pages[0].user_unit, 2.0);
    doc.edits
        .free_text(0, pages[0], [1000., 2000., 1400., 2120.], 24., "Wide UU2")
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();

    let mut reopened = check_pdf("case-a-wide-uu2-reopened", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let label_id = reopened.edits.live().next().unwrap().identity.id.clone();
    let before = super::kinds::bounds(reopened.edits.get(&label_id).unwrap()).unwrap();

    // Case A: 7 px drag at 6400% zoom on a 14,400-unit /UserUnit 2 page = 3.8e-6 of the page.
    let drag = 3.8e-6;
    assert!(reopened.edits.move_by(&label_id, drag, 0.0).unwrap());
    assert!(
        reopened.edits.dirty(),
        "3.8e-6 move on 14,400 /UserUnit 2 page must be dirty"
    );
    let pending = reopened.edits.history.annotations().pending_changes();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1, vec!["rect"]);

    // Crash recovery keeps the 3.8e-6 move.
    let permit = Arc::new(());
    reopened
        .edits
        .clone()
        .store_drafts(
            &reopened.revision,
            &super::NoteDrafts::new(),
            &Arc::downgrade(&permit),
        )
        .unwrap();
    let dir_id = reopened.edits.directory_id().unwrap();
    let store_root =
        PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("case-a-wide-uu2-reopened");
    let store = Store::open(&store_root).unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();
    let (mut recovered, _) =
        PilotEdit::recover(reopened.source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
    recovered
        .import_with_pages(
            PilotEdit::read_annotations(&reopened.source).unwrap(),
            &reopened.revision,
            &pages,
        )
        .unwrap();
    assert!(recovered.dirty(), "recovered 3.8e-6 move must stay dirty");
    let recovered_rect = super::kinds::bounds(recovered.get(&label_id).unwrap()).unwrap();
    assert!((recovered_rect.left - (before.left + drag)).abs() < 1e-12);
    drop(recovered);

    // Undo before Save returns cleanly to the saved baseline.
    assert!(reopened.edits.undo());
    assert!(!reopened.edits.dirty());
    // Redo restores the 3.8e-6 move, Save writes it to disk, and re-read stays clean.
    assert!(reopened.edits.redo());
    assert!(reopened.edits.dirty());
    reopened
        .edits
        .save(None, &reopened.revision, &pages)
        .unwrap();
    assert!(!reopened.edits.dirty());
    let saved_entities = PilotEdit::read_annotations(&reopened.source).unwrap();
    let saved_rect = super::kinds::bounds(&saved_entities[0]).unwrap();
    assert!(
        (saved_rect.left - (before.left + drag)).abs() < 1e-7,
        "saved rect did not preserve 3.8e-6 move: saved={} expected={}",
        saved_rect.left,
        before.left + drag
    );
    let new_rev = engine::file_revision(&reopened.source).unwrap();
    reopened
        .edits
        .import_with_pages(saved_entities, &new_rev, &pages)
        .unwrap();
    assert!(!reopened.edits.dirty());
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn case_b_narrow_crop_large_origin_recovered_resize_saves_and_real_move_refuses() {
    let mut doc = check_pdf("case-b-narrow-crop", |path| {
        write_pdf(
            path,
            vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20000 20000] /CropBox [10000 0 10100 792] /Resources << >> >>".into(),
            ],
        )
    });
    let pages = boxes(&doc);
    // Case B: left edge authored at 10012.00045; file keeps 10012 (4.5e-6 of the 100 pt crop).
    doc.edits
        .free_text(
            0,
            pages[0],
            [10_012.000_45, 50.0, 10_080.0, 80.0],
            12.0,
            "Narrow",
        )
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let placed = doc.edits.live().next().unwrap().clone();
    let saved_on_disk = PilotEdit::read_annotations(&doc.source).unwrap();
    let authored_rect = super::kinds::bounds(&placed).unwrap();
    let file_rect = super::kinds::bounds(&saved_on_disk[0]).unwrap();
    let drift = (authored_rect.left - file_rect.left).abs();
    assert!(
        drift > 4.0e-6 && drift < 5.0e-6,
        "expected ~4.5e-6 drift between authored 10012.00045 and file 10012, got {drift}"
    );

    // Open the label (still holding authored 10012.00045), resize it, store crash drafts, crash.
    let mut draft = super::NoteDraft::editing(&placed).unwrap();
    let mut resized = authored_rect;
    resized.width += 0.10;
    draft.restyle_label("rect", serde_json::json!(resized));
    let notes = super::NoteDrafts::from([("tab".into(), draft)]);
    let permit = Arc::new(());
    let rev = engine::file_revision(&doc.source).unwrap();
    doc.edits
        .clone()
        .store_drafts(&rev, &notes, &Arc::downgrade(&permit))
        .unwrap();
    let dir_id = doc.edits.directory_id().unwrap();
    let store_root =
        PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("case-b-narrow-crop");
    let store = Store::open(&store_root).unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();

    // Crash recovery: file holds 10012, envelope holds 10012.00045 -> reconciled via PageBox;
    // accepting the recovered resize and saving must succeed.
    let (mut recovered, mut restored_notes) =
        PilotEdit::recover(doc.source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
    recovered
        .import_with_pages(saved_on_disk.clone(), &rev, &pages)
        .unwrap();
    recovered.reconcile_recovered_notes(&mut restored_notes, &pages);
    let restored = restored_notes
        .for_tab("tab")
        .find(|n| n.id() == placed.identity.id)
        .unwrap()
        .clone();
    let moved_check = restored.clone();
    recovered
        .accept_note(recovered.prepare_note(restored, pages[0])().unwrap())
        .unwrap();
    recovered.save(None, &rev, &pages).unwrap();
    let after_save = PilotEdit::read_annotations(&doc.source).unwrap();
    let after_rect = super::kinds::bounds(&after_save[0]).unwrap();
    assert!(
        (after_rect.width - resized.width).abs() < 1e-5,
        "resized width was not saved: {} vs {}",
        after_rect.width,
        resized.width
    );

    // A real move by another view on the same narrow crop is still refused with "changed".
    let mut other = check_pdf("case-b-other-view", |path| {
        fs::copy(&doc.source, path).unwrap();
    });
    let id = other.edits.live().next().unwrap().identity.id.clone();
    assert!(other.edits.move_by(&id, 1e-5, 0.0).unwrap());
    let refused = other
        .edits
        .accept_note(other.edits.prepare_note(moved_check, pages[0])().unwrap());
    assert_eq!(refused.unwrap_err().code, "changed");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn undo_and_redo_over_a_save_stays_clean_on_letter_14400_and_narrow_crop() {
    let cases: [(&str, String, [f64; 4]); 3] = [
        (
            "undo-redo-letter",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>".into(),
            [40.123_456, 80.654_321, 220.987_654, 130.333_333],
        ),
        (
            "undo-redo-14400",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 14400 14400] /UserUnit 2 /Resources << >> >>"
                .into(),
            [1_000.123_456, 2_000.654_321, 1_400.987_654, 2_120.333_333],
        ),
        (
            "undo-redo-narrow-crop",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20000 20000] /CropBox [10000 0 10100 792] /Resources << >> >>"
                .into(),
            [10_012.000_45, 50.123_456, 10_080.432_1, 85.654_321],
        ),
    ];

    for (name, page_dict, rect) in cases {
        let mut doc = check_pdf(name, |path| {
            write_pdf(
                path,
                vec![
                    "<< /Type /Catalog /Pages 2 0 R >>".into(),
                    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                    page_dict,
                ],
            )
        });
        let pages = boxes(&doc);
        doc.edits
            .free_text(0, pages[0], rect, 14.123456, "Initial")
            .unwrap();
        let id = doc.edits.live().next().unwrap().identity.id.clone();
        let authored_v1 = doc.edits.get(&id).unwrap().clone();
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        assert!(!doc.edits.dirty(), "{name}: clean right after first save");

        // Re-read after first save keeps authored numbers and stays clean.
        let parsed_v1 = PilotEdit::read_annotations(&doc.source).unwrap();
        let rev1 = engine::file_revision(&doc.source).unwrap();
        doc.edits
            .import_with_pages(parsed_v1, &rev1, &pages)
            .unwrap();
        assert!(!doc.edits.dirty(), "{name}: clean after first re-read");
        assert_eq!(
            doc.edits.get(&id).unwrap().fields["rect"],
            authored_v1.fields["rect"],
            "{name}: Border 1 must keep authored rect"
        );
        assert_eq!(
            doc.edits.get(&id).unwrap().fields["fontSize"],
            authored_v1.fields["fontSize"],
            "{name}: Border 1 must keep authored fontSize"
        );

        // Edit after save, save again, re-read, then Undo + Redo over the Save.
        assert!(doc.edits.move_by(&id, 0.01, 0.0).unwrap());
        assert!(doc.edits.dirty(), "{name}: dirty after edit");
        doc.edits.save(None, &rev1, &pages).unwrap();
        assert!(!doc.edits.dirty(), "{name}: clean right after second save");
        let parsed_v2 = PilotEdit::read_annotations(&doc.source).unwrap();
        let rev2 = engine::file_revision(&doc.source).unwrap();
        doc.edits
            .import_with_pages(parsed_v2.clone(), &rev2, &pages)
            .unwrap();
        assert!(!doc.edits.dirty(), "{name}: clean after second re-read");

        // Undo over the Save makes it dirty; Redo back returns cleanly to !dirty().
        assert!(doc.edits.undo());
        assert!(doc.edits.dirty(), "{name}: dirty after Undo over Save");
        assert!(doc.edits.redo());
        assert!(
            !doc.edits.dirty(),
            "{name}: Undo + Redo over Save must return cleanly to saved baseline"
        );

        // Edit while dirty, re-read the saved file, then Undo back to saved baseline -> clean.
        assert!(doc.edits.move_by(&id, 0.02, 0.0).unwrap());
        assert!(doc.edits.dirty());
        doc.edits
            .import_with_pages(parsed_v2, &rev2, &pages)
            .unwrap();
        assert!(doc.edits.dirty(), "{name}: dirty edit survives re-read");
        assert!(doc.edits.undo());
        assert!(
            !doc.edits.dirty(),
            "{name}: Undo after dirty re-read must return cleanly to saved baseline"
        );
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn label_write_keeps_the_width_and_direction_of_a_quarter_turned_drag() {
    use super::geometry::{Rect, label_page};
    let mut doc = check("turned-labels", 2);
    let pages = boxes(&doc);
    for (i, rotation) in [270, 90].into_iter().enumerate() {
        let page = pages[i];
        let upright = label_page(page, rotation);
        // Drag 180 points across the top of the turned page. Only the
        // painted rectangle must be inside the page after the turn.
        let displayed = Rect {
            left: 0.05,
            top: 0.05,
            width: 0.9,
            height: 0.12,
        };
        let mut draft =
            super::NoteDraft::label(i as u32, displayed.label_in(upright, page), 18., rotation);
        draft.text = "Turn test".into();
        doc.edits
            .accept_note(doc.edits.prepare_note(draft, page)().unwrap())
            .unwrap();
    }
    let accessible = doc.edits.note_edits(&pages).added;
    assert_eq!(accessible.len(), 2);
    for note in accessible {
        let [l, b, r, t] = note.rect;
        assert!((r - l - 36.).abs() < 0.01 && (t - b - 180.).abs() < 0.01);
    }
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let saved = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(saved.len(), 2);
    for (i, rotation) in [270, 90].into_iter().enumerate() {
        assert_eq!(saved[i].fields["rotation"], rotation);
        assert_eq!(saved[i].fields["fontSize"].as_f64(), Some(18.));
        let frame = super::kinds::bounds(&saved[i])
            .unwrap()
            .label_in(pages[i], label_page(pages[i], rotation));
        assert!((frame.width * 200. - 180.).abs() < 0.01);
        assert!((frame.left - 0.05).abs() < 1e-5 && (frame.top - 0.05).abs() < 1e-5);
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn image_placement_saves_the_free_turn_and_preserves_the_source_size() {
    let mut doc = check("free-turn", 1);
    let pages = boxes(&doc);
    let mut png = Vec::new();
    let pixels = image::RgbaImage::from_fn(120, 60, |x, _| {
        if x < 60 {
            image::Rgba([240, 12, 18, 255])
        } else {
            image::Rgba([0, 24, 240, 255])
        }
    });
    pixels
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let mut draft = PilotEdit::image_draft(0, pages[0], &png).unwrap();
    let frame = super::kinds::handles::Frame::of(&draft, pages[0]).unwrap();
    let (sin, cos) = 32.5_f64.to_radians().sin_cos();
    let end = [0.5 + sin * 40. / 300., 0.5 - cos * 40. / 200.];
    draft
        .fields
        .extend(frame.turn_drag([0.5, 0.3], end, false).unwrap());
    doc.edits.accept_image(draft).unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let saved = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(saved.len(), 1);
    let after = super::kinds::handles::Frame::of(&saved[0], pages[0]).unwrap();
    assert!((after.rotation - 32.5).abs() < 0.001);
    assert!((after.rect.width - frame.rect.width).abs() < 1e-5);
    assert!((after.rect.height - frame.rect.height).abs() < 1e-5);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn image_placement_saves_upright_appearance_for_all_eight_exif_orientations_and_rotated_page() {
    let mut doc = check("exif-orientations", 9);
    // Rotate page 9 by 90° so orientation 6 is verified on a rotated page too.
    run(
        &mut doc,
        PageOp::Rotate {
            pages: vec![8],
            angle: 90,
        },
    )
    .unwrap();
    let pages = boxes(&doc);
    assert_eq!(pages[8].rotation, 90);

    let cases: [(usize, u8); 9] = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 4),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 8),
        (8, 6),
    ];
    for (page_index, orientation) in cases {
        let jpeg = super::tests::exif_oriented_portrait_jpeg(orientation);
        let draft = PilotEdit::image_draft(page_index as u32, pages[page_index], &jpeg).unwrap();
        doc.edits.accept_image(draft).unwrap();
    }
    doc.edits.save(None, &doc.revision, &pages).unwrap();

    for (page_index, orientation) in cases {
        let result = Command::new("pdftoppm")
            .args([
                "-r",
                "144",
                "-f",
                &(page_index + 1).to_string(),
                "-singlefile",
                "-png",
            ])
            .arg(&doc.source)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "pdftoppm failed on page {}",
            page_index + 1
        );
        let rendered = image::load_from_memory(&result.stdout).unwrap().to_rgb8();
        let (w, h) = rendered.dimensions();
        // Find bounding box of saturated colored pixels (ignoring any black page text).
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0u32, 0u32);
        for (x, y, px) in rendered.enumerate_pixels() {
            let [r, g, b] = px.0;
            if r.abs_diff(g) > 40 || g.abs_diff(b) > 40 || r.abs_diff(b) > 40 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        assert!(
            max_x > min_x && max_y > min_y,
            "page {} orientation {orientation}: no rendered image pixels found",
            page_index + 1
        );
        let crop = image::imageops::crop_imm(
            &rendered,
            min_x,
            min_y,
            max_x - min_x + 1,
            max_y - min_y + 1,
        )
        .to_image();
        let (cw, ch) = crop.dimensions();
        assert!(
            ch > cw,
            "page {} orientation {orientation}: saved PDF image must be portrait, got {cw}x{ch}",
            page_index + 1
        );
        let sample = |u: f32, v: f32| {
            crop.get_pixel((cw as f32 * u) as u32, (ch as f32 * v) as u32)
                .0
        };
        let (tl, tr, bl, br) = (
            sample(0.25, 0.25),
            sample(0.75, 0.25),
            sample(0.25, 0.75),
            sample(0.75, 0.75),
        );
        assert!(
            tl[0] > 170 && tl[1] < 90 && tl[2] < 90,
            "page {} orientation {orientation}: TL must be red, got {tl:?}",
            page_index + 1
        );
        assert!(
            tr[1] > 170 && tr[0] < 90 && tr[2] < 90,
            "page {} orientation {orientation}: TR must be green, got {tr:?}",
            page_index + 1
        );
        assert!(
            bl[2] > 170 && bl[0] < 90 && bl[1] < 90,
            "page {} orientation {orientation}: BL must be blue, got {bl:?}",
            page_index + 1
        );
        assert!(
            br[0] > 170 && br[1] > 170 && br[2] < 90,
            "page {} orientation {orientation}: BR must be yellow, got {br:?}",
            page_index + 1
        );
    }
}

/// ED-36: editing a partial inventory must never turn an omission into a deletion.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn unscanned_annotations_survive_edits_save_delete_and_undo() {
    const COUNT: usize = 2280;
    let root = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap());
    let source = root.join("partial.pdf");
    numbered_with_notes(&source, COUNT, None, &[0, COUNT - 1]);
    let store =
        Store::open(&PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("partial"))
            .unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    let (entities, _, inventory, _) =
        super::kinds::read_inventory(&source, COUNT, 1, &crate::jobs::Stop::default(), 1).unwrap();
    assert!(!inventory.complete);
    assert_eq!(entities.len(), 1);
    assert_eq!(entities[0].page_index, 0);
    edits.import(entities, &revision).unwrap();
    let mut check = Check {
        original: fs::read(&source).unwrap(),
        source,
        revision,
        edits,
    };
    let verify = |pdf: &Path, last: usize| {
        let saved = PilotEdit::read_annotations(pdf).unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].fields["contents"], "Edited");
        assert_eq!(saved[1].identity.id, "marker-2279");
        assert_eq!(saved[1].fields["contents"], "Preserve 2279");
        assert_eq!(saved[1].page_index as usize, last - 1);
        let output = Command::new("pdftotext")
            .args(["-f", &last.to_string(), "-l", &last.to_string()])
            .arg(pdf)
            .arg("-")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "Page number 2280"
        );
    };
    check
        .edits
        .update(
            "marker-0",
            [("contents".into(), "Edited".into())].into_iter().collect(),
        )
        .unwrap();
    check
        .edits
        .save(None, &check.revision, &boxes(&check))
        .unwrap();
    verify(&check.source, COUNT);
    fs::copy(&check.source, root.join("saved.pdf")).unwrap();
    run(&mut check, PageOp::Delete { pages: vec![1] }).unwrap();
    verify(&current(&check), COUNT - 1);
    check
        .edits
        .save(None, &check.revision, &boxes(&check))
        .unwrap();
    verify(&check.source, COUNT - 1);
    fs::copy(&check.source, root.join("deleted.pdf")).unwrap();
    assert!(check.edits.undo());
    verify(&current(&check), COUNT);
    check
        .edits
        .save(None, &check.revision, &boxes(&check))
        .unwrap();
    verify(&check.source, COUNT);
}

/// ED-36: a large book with few notes still has a complete editable inventory.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn large_book_includes_notes_after_page_two_thousand() {
    const COUNT: usize = 2280;
    let root = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap());
    let source = root.join("large.pdf");
    numbered_with_notes(&source, COUNT, None, &[0, COUNT - 1]);
    let (entities, _, inventory, _) = super::kinds::read_inventory(
        &source,
        COUNT,
        1,
        &crate::jobs::Stop::default(),
        super::MAX_ANNOTATION_RECORDS,
    )
    .unwrap();
    assert!(inventory.complete, "{inventory:?}");
    assert_eq!(inventory.scanned_page_count, COUNT);
    assert_eq!(entities.len(), 2);
    assert_eq!(entities[1].identity.id, "marker-2279");
    assert_eq!(entities[1].page_index as usize, COUNT - 1);
    assert_eq!(entities[1].fields["contents"], "Preserve 2279");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn label_write_recovers_a_second_edit_before_the_first_save() {
    use crate::store::directory::DocumentDirectory;
    let name = "recover-label";
    let mut doc = check(name, 1);
    let pages = boxes(&doc);
    doc.edits
        .free_text(0, pages[0], [10., 50., 180., 80.], 14., "First")
        .unwrap();
    let first = doc.edits.live().next().unwrap().clone();
    let mut draft = super::NoteDraft::editing(&first).unwrap();
    draft.text = "Second".into();
    draft.restyle_label("fontSize", serde_json::json!(22.));
    draft.restyle_label("color", serde_json::json!("#123456"));
    let permit = Arc::new(());
    doc.edits
        .clone()
        .store_drafts(
            &doc.revision,
            &[("right".into(), draft)].into(),
            &Arc::downgrade(&permit),
        )
        .unwrap();
    let id = doc.edits.directory_id().unwrap();
    drop(doc.edits);

    let store =
        Store::open(&PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join(name)).unwrap();
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (mut edits, notes) =
        PilotEdit::recover(doc.source.clone(), &store, directory, "left", |_| {
            Some(pages[0])
        })
        .unwrap();
    edits
        .import(
            PilotEdit::read_annotations(&doc.source).unwrap(),
            &doc.revision,
        )
        .unwrap();
    edits.regenerate_previews(|_| Some(pages[0]));
    assert_eq!(edits.live().count(), 1);
    assert_eq!(edits.get(&first.identity.id).unwrap().fields, first.fields);
    assert!(edits.preview(&first).is_some());
    assert_eq!(fs::read(&doc.source).unwrap(), doc.original);
    let note = notes
        .for_tab("right")
        .find(|n| n.id() == first.identity.id)
        .unwrap()
        .clone();
    assert_eq!(note.text, "Second");
    assert!(!edits.can_undo());
    edits
        .accept_note(edits.prepare_note(note, pages[0])().unwrap())
        .unwrap();
    edits.save(None, &doc.revision, &pages).unwrap();
    let read = || {
        let mut labels = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(labels.len(), 1);
        let label = labels.remove(0);
        assert_eq!(label.identity.id, first.identity.id);
        label.fields
    };
    let saved = read();
    assert_eq!(saved["text"], "Second");
    assert_eq!(saved["fontSize"].as_f64(), Some(22.));
    assert_eq!(saved["color"], "#123456");
    assert!(edits.undo() && !edits.can_undo());
    edits.save(None, &doc.revision, &pages).unwrap();
    let undone = read();
    assert_eq!(undone["text"], "First");
    assert_eq!(undone["fontSize"].as_f64(), Some(14.));
    assert_eq!(undone["color"], "#111827");
}

/// D49: Make Pages the Same Size commits one undoable edit whose Undo restores
/// original page sizes and Redo reapplies them, saving cleanly to disk.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn equalize_sizes_is_one_undoable_page_operation_with_save() {
    use super::EqualizePage;

    let root = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap());
    let source = root.join("equalize-undo.pdf");
    // Build a 2-page PDF: page 1 is 300x200, page 2 is 2400x1600 (8x same shape).
    let objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [4 0 R 6 0 R] /Count 2 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>".into(),
        "<< /Length 47 >>\nstream\nBT /F1 18 Tf 30 100 Td (Page number 1) Tj ET\nendstream".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 2400 1600] /Resources << /Font << /F1 3 0 R >> >> /Contents 7 0 R >>".into(),
        "<< /Length 50 >>\nstream\nBT /F1 144 Tf 240 800 Td (Page number 2) Tj ET\nendstream".into(),
    ];
    write_pdf(&source, objects);

    let store = Store::open(&PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap())).unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store));
    edits
        .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
        .unwrap();
    let mut check = Check {
        original: fs::read(&source).unwrap(),
        source,
        revision,
        edits,
    };

    let page2_width = |pdf: &Path| engine::read_page_sizes(pdf).unwrap().pages[1].width_points;
    assert!((page2_width(&current(&check)) - 2400.0).abs() < 1e-2);

    let outcome = run(
        &mut check,
        PageOp::EqualizeSizes {
            pages: vec![1],
            instructions: vec![EqualizePage {
                page_index: 1,
                target_width: 300.0,
                target_height: 200.0,
            }],
        },
    )
    .unwrap();
    assert_eq!(
        outcome,
        super::Paged::Equalized {
            changed: true,
            outcome: super::EqualizeOutcome {
                resized: 1,
                skipped: 1,
                skipped_pattern: 0,
            },
        }
    );
    assert!((page2_width(&current(&check)) - 300.0).abs() < 1e-2);

    // Undo restores the original 2400x1600 page 2.
    assert!(check.edits.undo());
    assert!((page2_width(&current(&check)) - 2400.0).abs() < 1e-2);

    // Redo reapplies 300x200 and Save writes it to the source file.
    assert!(check.edits.redo());
    assert!((page2_width(&current(&check)) - 300.0).abs() < 1e-2);
    check
        .edits
        .save(None, &check.revision, &boxes(&check))
        .unwrap();
    assert!((page2_width(&check.source) - 300.0).abs() < 1e-2);
}

fn qpdf_check_strict(pdf: &Path) {
    let out = Command::new("qpdf")
        .arg("--check")
        .arg(pdf)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && !stdout.contains("WARNING") && !stderr.contains("WARNING"),
        "qpdf --check {} failed (status {:?}):\nstdout: {stdout}\nstderr: {stderr}",
        pdf.display(),
        out.status.code()
    );
}

fn qpdf_pages_and_objects(pdf: &Path) -> serde_json::Value {
    let out = Command::new("qpdf")
        .args(["--json=1", "--json-key=pages", "--json-key=objects"])
        .arg(pdf)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "qpdf --json failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn qpdf_page0_annot_count(pdf: &Path) -> usize {
    let parsed = qpdf_pages_and_objects(pdf);
    let page_key = parsed["pages"][0]["object"].as_str().unwrap();
    let page_dict = &parsed["objects"][page_key];
    match page_dict.get("/Annots") {
        Some(serde_json::Value::Array(items)) => items.len(),
        Some(serde_json::Value::String(indirect)) => {
            parsed["objects"][indirect].as_array().map_or(0, Vec::len)
        }
        _ => 0,
    }
}

/// A `page_count`-page PDF (600x800) seeded with `note_count` `/Text` annotations on page 0,
/// optional `/RT /R` replies on chosen note indices, and optional `/Popup` objects on chosen
/// note indices.
fn write_seeded_notes_pdf(
    path: &Path,
    page_count: usize,
    note_count: usize,
    replies_on: &[usize],
    popups_on: &[usize],
) {
    let first_annot_obj = 4 + 2 * page_count;
    let first_reply_obj = first_annot_obj + note_count;
    let first_popup_obj = first_reply_obj + replies_on.len();
    let mut annot_refs: Vec<String> = (0..note_count)
        .map(|i| format!("{} 0 R", first_annot_obj + i))
        .collect();
    for i in 0..replies_on.len() {
        annot_refs.push(format!("{} 0 R", first_reply_obj + i));
    }
    for i in 0..popups_on.len() {
        annot_refs.push(format!("{} 0 R", first_popup_obj + i));
    }

    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {page_count} >>",
            (0..page_count)
                .map(|i| format!("{} 0 R", 4 + 2 * i))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    for i in 0..page_count {
        let content = format!("BT /F1 24 Tf 30 700 Td (Page number {}) Tj ET", i + 1);
        let annots = if i == 0 && !annot_refs.is_empty() {
            format!(" /Annots [{}]", annot_refs.join(" "))
        } else {
            String::new()
        };
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R{annots} >>",
            5 + 2 * i
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    for i in 0..note_count {
        let col = i % 20;
        let row = i / 20;
        let x = 20 + col * 26;
        let y = 20 + (row % 28) * 26;
        let popup_link = popups_on
            .iter()
            .position(|&idx| idx == i)
            .map_or_else(String::new, |pos| {
                format!(" /Popup {} 0 R", first_popup_obj + pos)
            });
        objects.push(format!(
            "<< /Type /Annot /Subtype /Text /Rect [{x} {y} {} {}] /P 4 0 R /NM (seed-note-{i}) \
             /Contents (Seed {i}) /C [1 0.8 0] /CreationDate (D:20260615213400Z) \
             /M (D:20260616213400Z){popup_link} >>",
            x + 20,
            y + 20
        ));
    }
    for &parent_idx in replies_on {
        let parent_obj = first_annot_obj + parent_idx;
        objects.push(format!(
            "<< /Type /Annot /Subtype /Text /Rect [40 130 60 150] /P 4 0 R \
             /NM (seed-reply-{parent_idx}) /Contents (Reply to {parent_idx}) \
             /IRT {parent_obj} 0 R /RT /R /CreationDate (D:20260615213400Z) \
             /M (D:20260616213400Z) >>"
        ));
    }
    for &owner_idx in popups_on {
        let owner_obj = first_annot_obj + owner_idx;
        objects.push(format!(
            "<< /Type /Annot /Subtype /Popup /Rect [200 200 320 260] /P 4 0 R \
             /Parent {owner_obj} 0 R /Open false >>"
        ));
    }
    write_pdf(path, objects);
}

fn tiny_png_bytes(seed: u8) -> Vec<u8> {
    let mut png = Vec::new();
    image::RgbaImage::from_fn(8, 8, |x, y| {
        image::Rgba([seed, (x * 30) as u8, (y * 30) as u8, 255])
    })
    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    .unwrap();
    png
}

fn non_overlapping_highlight_quads(slot: usize, lines: usize) -> Vec<[f64; 8]> {
    let col = (slot % 16) as f64;
    let row = (slot / 16) as f64;
    let x0 = 10. + col * 36.;
    let x1 = x0 + 30.;
    let base_y = 780. - row * 24.;
    (0..lines)
        .map(|line| {
            let top = base_y - line as f64 * 5.;
            let bottom = top - 3.;
            [x0, top, x1, top, x0, bottom, x1, bottom]
        })
        .collect()
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn save_batches_placed_images_across_limit() {
    use crate::history::annotations::Kind;
    for count in [16usize, 17] {
        let mut doc = check_pdf(&format!("batch-images-{count}"), |path| {
            write_seeded_notes_pdf(path, 1, 0, &[], &[])
        });
        let pages = boxes(&doc);
        let mut ids = Vec::with_capacity(count);
        for i in 0..count {
            let png = tiny_png_bytes(i as u8);
            let draft = PilotEdit::image_draft(0, pages[0], &png).unwrap();
            ids.push(doc.edits.accept_image(draft).unwrap());
        }
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        assert!(!doc.edits.dirty());
        qpdf_check_strict(&doc.source);
        let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(reopened.len(), count);
        assert!(reopened.iter().all(|e| e.kind == Kind::PlacedImage));

        // Verify identities returned from every batch are bound and usable in a follow-up save
        // without reopening: move the first image (batch 1) and delete the last (batch 2 for 17).
        if count == 17 {
            let first_ref = doc.edits.get(&ids[0]).unwrap().identity.pdf_ref.clone();
            let last_ref = doc.edits.get(&ids[16]).unwrap().identity.pdf_ref.clone();
            assert!(first_ref.is_some() && last_ref.is_some());
            assert!(doc.edits.move_by(&ids[0], 0.1, 0.05).unwrap());
            doc.edits.remove(&ids[16]).unwrap();
            doc.edits.save(None, &doc.revision, &pages).unwrap();
            qpdf_check_strict(&doc.source);
            let after = PilotEdit::read_annotations(&doc.source).unwrap();
            assert_eq!(after.len(), 16);
            assert!(after.iter().all(|e| e.identity.id != ids[16]));
            let moved = after.iter().find(|e| e.identity.id == ids[0]).unwrap();
            assert_eq!(moved.identity.pdf_ref, first_ref);
        }
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn save_batches_highlight_lines_across_limit() {
    use crate::history::annotations::Kind;
    // 512 lines (128 x 4), 513 lines (128 x 4 + 1 x 1), and 516 lines (129 x 4).
    for (label, four_line_count, extra_one_line) in [
        ("512-lines", 128usize, 0usize),
        ("513-lines", 128, 1),
        ("516-lines", 129, 0),
    ] {
        let mut doc = check_pdf(&format!("batch-highlights-{label}"), |path| {
            write_seeded_notes_pdf(path, 1, 0, &[], &[])
        });
        let pages = boxes(&doc);
        for i in 0..four_line_count {
            let quads = non_overlapping_highlight_quads(i, 4);
            doc.edits
                .markup("Highlight", 0, pages[0], &quads, "#ffdf40", 0.5)
                .unwrap();
        }
        for i in 0..extra_one_line {
            let quads = non_overlapping_highlight_quads(four_line_count + i, 1);
            doc.edits
                .markup("Highlight", 0, pages[0], &quads, "#ffdf40", 0.5)
                .unwrap();
        }
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        assert!(!doc.edits.dirty());
        qpdf_check_strict(&doc.source);
        let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(reopened.len(), four_line_count + extra_one_line);
        assert!(reopened.iter().all(|e| e.kind == Kind::TextMarkup));
        let total_lines: usize = reopened
            .iter()
            .map(|e| e.fields["quadPoints"].as_array().unwrap().len())
            .sum();
        assert_eq!(total_lines, four_line_count * 4 + extra_one_line);
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn save_batches_deletions_across_limit() {
    for delete_count in [256usize, 257] {
        let total_seeded = 260usize;
        // Put a reply and popup on note 256 (deleted in batch 2 for 257, surviving for 256)
        // and a popup on note 0 (deleted in batch 1).
        let mut doc = check_pdf(&format!("batch-deletes-{delete_count}"), |path| {
            write_seeded_notes_pdf(path, 1, total_seeded, &[256], &[0, 256])
        });
        let pages = boxes(&doc);
        // Restyle note 1 then delete it in the same save: must end deleted, not updated.
        doc.edits.recolor("seed-note-1", "#ef4444").unwrap();
        for i in 0..delete_count {
            doc.edits.remove(&format!("seed-note-{i}")).unwrap();
        }
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        assert!(!doc.edits.dirty());
        qpdf_check_strict(&doc.source);
        let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(reopened.len(), total_seeded - delete_count);
        if delete_count == 256 {
            // Note 256 survives with its reply and popup; note 0's popup was removed with note 0.
            let surviving = reopened
                .iter()
                .find(|e| e.identity.id == "seed-note-256")
                .unwrap();
            assert_eq!(surviving.fields["replies"].as_array().unwrap().len(), 1);
            // 4 surviving notes + 1 reply + 1 popup on note 256 = 6 page annots.
            assert_eq!(qpdf_page0_annot_count(&doc.source), 6);
        } else {
            // Note 256 was deleted in batch 2, taking both its reply and popup cleanly.
            assert_eq!(qpdf_page0_annot_count(&doc.source), 3);
        }
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn save_batches_edited_notes_across_limit() {
    for edit_count in [128usize, 129] {
        let total_seeded = 130usize;
        // Put a reply and popup on note 128 (lands in batch 2 when editing 129 notes).
        let mut doc = check_pdf(&format!("batch-edited-notes-{edit_count}"), |path| {
            write_seeded_notes_pdf(path, 1, total_seeded, &[128], &[128])
        });
        let pages = boxes(&doc);
        let original_ref_128 = doc
            .edits
            .get("seed-note-128")
            .unwrap()
            .identity
            .pdf_ref
            .clone();
        for i in 0..edit_count {
            let id = format!("seed-note-{i}");
            doc.edits
                .update(
                    &id,
                    [("contents".into(), format!("Updated {i}").into())]
                        .into_iter()
                        .collect(),
                )
                .unwrap();
            assert!(doc.edits.move_by(&id, 0.01, 0.01).unwrap());
        }
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        assert!(!doc.edits.dirty());
        qpdf_check_strict(&doc.source);
        let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(reopened.len(), total_seeded);
        for i in 0..edit_count {
            let note = reopened
                .iter()
                .find(|e| e.identity.id == format!("seed-note-{i}"))
                .unwrap();
            assert_eq!(note.fields["contents"], format!("Updated {i}"));
        }
        let note_128 = reopened
            .iter()
            .find(|e| e.identity.id == "seed-note-128")
            .unwrap();
        assert_eq!(note_128.identity.pdf_ref, original_ref_128);
        assert_eq!(
            note_128.fields["replies"][0]["contents"],
            serde_json::json!("Reply to 128")
        );
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn save_batches_new_notes_and_text_boxes_across_limit() {
    use crate::history::annotations::Kind;
    for count in [256usize, 257] {
        let mut doc = check_pdf(&format!("batch-new-notes-{count}"), |path| {
            write_seeded_notes_pdf(path, 1, 0, &[], &[])
        });
        let pages = boxes(&doc);
        for i in 0..count {
            let col = (i % 20) as f64;
            let row = (i / 20) as f64;
            doc.edits
                .create(
                    Kind::Note,
                    0,
                    serde_json::json!({
                        "contents": format!("New note {i}"),
                        "color": "#f59e0b",
                        "open": false,
                        "position": {
                            "left": 0.05 + col * 0.04,
                            "top": 0.05 + row * 0.05,
                            "width": 0.03,
                            "height": 0.03,
                        },
                    }),
                )
                .unwrap();
        }
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        assert!(!doc.edits.dirty());
        qpdf_check_strict(&doc.source);
        let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(reopened.len(), count);
        assert!(reopened.iter().all(|e| e.kind == Kind::Note));
    }

    for count in [256usize, 257] {
        let mut doc = check_pdf(&format!("batch-text-boxes-{count}"), |path| {
            write_seeded_notes_pdf(path, 1, 0, &[], &[])
        });
        let pages = boxes(&doc);
        for i in 0..count {
            let col = (i % 10) as f64;
            let row = (i / 10) as f64;
            doc.edits
                .create(
                    Kind::TextBox,
                    0,
                    serde_json::json!({
                        "text": format!("Box {i}"),
                        "fontSize": 12,
                        "color": "#111827",
                        "rotation": 0,
                        "rect": {
                            "left": 0.02 + col * 0.09,
                            "top": 0.02 + (row % 28.) * 0.032,
                            "width": 0.08,
                            "height": 0.025,
                        },
                    }),
                )
                .unwrap();
        }
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        assert!(!doc.edits.dirty());
        qpdf_check_strict(&doc.source);
        let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(reopened.len(), count);
        assert!(reopened.iter().all(|e| e.kind == Kind::TextBox));
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn save_batches_mixed_families_with_page_edit_bookmarks_and_labels() {
    use crate::history::{annotations::Kind, metadata::LabelRange};
    // 390 seeded notes: 0..257 will be deleted, 257..386 (129) will be edited, 386..390 (4) untouched.
    // Replies and popups on 256 (deleted in batch 2) and 385 (edited in batch 2); popup on 0 (deleted in batch 1).
    let mut doc = check_pdf("batch-mixed", |path| {
        write_seeded_notes_pdf(path, 3, 390, &[256, 385], &[0, 256, 385])
    });
    let initial_meta = super::metadata::read(&doc.source, 3).unwrap();
    doc.edits.import_metadata(initial_meta.clone());

    // Page edit first: rotate page 0 by 90 degrees (must end at 90, never applied twice).
    assert!(matches!(
        run(
            &mut doc,
            PageOp::Rotate {
                pages: vec![0],
                angle: 90,
            },
        )
        .unwrap(),
        Paged::Done { losses, .. } if losses.is_empty()
    ));
    let pages = boxes(&doc);

    // Bookmarks, page labels, and opening page in the same save.
    let mut next_meta = doc.edits.metadata().clone();
    next_meta.labels = Some(vec![
        LabelRange {
            start_page: 1,
            style: Some("r".into()),
            prefix: String::new(),
            start_number: 1,
        },
        LabelRange {
            start_page: 2,
            style: Some("D".into()),
            prefix: "P-".into(),
            start_number: 10,
        },
    ]);
    next_meta.bookmarks = Some(vec![serde_json::json!({
        "title": "Section One",
        "pageIndex": 1,
        "pageYRatio": null,
        "namedDest": null,
        "bold": false,
        "italic": false,
        "color": null,
        "items": [],
    })]);
    next_meta.opening = Some(crate::history::metadata::Opening(Some(2)));
    assert!(doc.edits.set_metadata(next_meta).unwrap());

    // 257 deletions (including style-changed-then-deleted note 2 and reply owner 256).
    doc.edits.recolor("seed-note-2", "#22c55e").unwrap();
    for i in 0..257 {
        doc.edits.remove(&format!("seed-note-{i}")).unwrap();
    }
    // 129 edited saved notes (including reply + shared-popup co-owner 385).
    for i in 257..386 {
        let id = format!("seed-note-{i}");
        doc.edits
            .update(
                &id,
                [("contents".into(), format!("Mix edited {i}").into())]
                    .into_iter()
                    .collect(),
            )
            .unwrap();
    }
    // 17 placed images.
    let mut image_ids = Vec::with_capacity(17);
    for i in 0..17 {
        let draft = PilotEdit::image_draft(1, pages[1], &tiny_png_bytes(i as u8)).unwrap();
        image_ids.push(doc.edits.accept_image(draft).unwrap());
    }
    // 129 four-line highlights (516 lines) on page 1 (unrotated).
    for i in 0..129 {
        let quads = non_overlapping_highlight_quads(i, 4);
        doc.edits
            .markup("Highlight", 1, pages[1], &quads, "#ffdf40", 0.5)
            .unwrap();
    }
    // 257 new notes on page 2.
    for i in 0..257 {
        doc.edits
            .create(
                Kind::Note,
                2,
                serde_json::json!({
                    "contents": format!("Mix new note {i}"),
                    "color": "#f59e0b",
                    "open": false,
                    "position": {
                        "left": 0.05 + (i % 20) as f64 * 0.04,
                        "top": 0.05 + (i / 20) as f64 * 0.05,
                        "width": 0.03,
                        "height": 0.03,
                    },
                }),
            )
            .unwrap();
    }
    // 257 new text boxes on page 2.
    let mut box_ids = Vec::with_capacity(257);
    for i in 0..257 {
        box_ids.push(
            doc.edits
                .create(
                    Kind::TextBox,
                    2,
                    serde_json::json!({
                        "text": format!("Mix box {i}"),
                        "fontSize": 12,
                        "color": "#111827",
                        "rotation": 0,
                        "rect": {
                            "left": 0.02 + (i % 10) as f64 * 0.09,
                            "top": 0.02 + ((i / 10) % 28) as f64 * 0.032,
                            "width": 0.08,
                            "height": 0.025,
                        },
                    }),
                )
                .unwrap(),
        );
    }

    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(!doc.edits.dirty());
    qpdf_check_strict(&doc.source);

    // Page rotation applied once (90, not 180).
    assert_eq!(rotations(&doc.source), [90, 0, 0]);
    // Bookmarks, page labels, opening page applied once.
    let saved_catalog = super::metadata::read(&doc.source, 3).unwrap();
    assert_eq!(saved_catalog.bookmarks.as_ref().unwrap().len(), 1);
    assert_eq!(
        saved_catalog.bookmarks.as_ref().unwrap()[0]["title"],
        "Section One"
    );
    assert_eq!(saved_catalog.labels.as_ref().unwrap().len(), 2);
    assert_eq!(saved_catalog.labels.as_ref().unwrap()[1].prefix, "P-");
    assert_eq!(
        saved_catalog.opening,
        Some(crate::history::metadata::Opening(Some(2)))
    );

    // Reopen and count every annotation kind.
    let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
    let count_kind = |k: Kind| reopened.iter().filter(|e| e.kind == k).count();
    assert_eq!(count_kind(Kind::PlacedImage), 17);
    assert_eq!(count_kind(Kind::TextMarkup), 129);
    assert_eq!(count_kind(Kind::TextBox), 257);
    // 133 surviving seeded notes (129 edited + 4 untouched) + 257 new notes = 390.
    assert_eq!(count_kind(Kind::Note), 390);
    let note_385 = reopened
        .iter()
        .find(|e| e.identity.id == "seed-note-385")
        .unwrap();
    assert_eq!(note_385.fields["contents"], "Mix edited 385");
    assert_eq!(
        note_385.fields["replies"][0]["contents"],
        serde_json::json!("Reply to 385")
    );
    // 133 surviving seeded notes + 1 surviving reply (385) + 1 surviving popup (385) = 135.
    assert_eq!(qpdf_page0_annot_count(&doc.source), 135);

    // Follow-up save using bound identities from later batches without reopening.
    let last_img = &image_ids[16];
    let last_box = &box_ids[256];
    assert!(doc.edits.get(last_img).unwrap().identity.pdf_ref.is_some());
    assert!(doc.edits.get(last_box).unwrap().identity.pdf_ref.is_some());
    assert!(doc.edits.move_by(last_img, 0.05, 0.05).unwrap());
    doc.edits
        .update(
            last_box,
            [("text".into(), "Mix box 256 updated".into())]
                .into_iter()
                .collect(),
        )
        .unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    qpdf_check_strict(&doc.source);
    let reopened_after = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(reopened_after.len(), reopened.len());
    let updated_box = reopened_after
        .iter()
        .find(|e| e.identity.id == *last_box)
        .unwrap();
    assert_eq!(updated_box.fields["text"], "Mix box 256 updated");
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn save_batches_forced_failure_in_second_batch_leaves_original_untouched_and_edits_pending() {
    use crate::history::annotations::Kind;
    let mut doc = check_pdf("batch-second-fail", |path| {
        write_seeded_notes_pdf(path, 1, 1, &[], &[])
    });
    let initial_meta = super::metadata::read(&doc.source, 1).unwrap();
    doc.edits.import_metadata(initial_meta);
    let pages = boxes(&doc);

    // Put a deletion + bookmark + 16 valid images in batch 1, and a corrupted 17th image in batch 2
    // so batch 1 succeeds privately and batch 2 is rejected by the real engine.
    doc.edits.remove("seed-note-0").unwrap();
    let mut next_meta = doc.edits.metadata().clone();
    next_meta.bookmarks = Some(vec![serde_json::json!({
        "title": "Batch1 Bookmark",
        "pageIndex": 0,
        "pageYRatio": null,
        "namedDest": null,
        "bold": false,
        "italic": false,
        "color": null,
        "items": [],
    })]);
    assert!(doc.edits.set_metadata(next_meta).unwrap());

    let mut image_ids = Vec::with_capacity(17);
    for i in 0..16 {
        let draft = PilotEdit::image_draft(0, pages[0], &tiny_png_bytes(i as u8)).unwrap();
        image_ids.push(doc.edits.accept_image(draft).unwrap());
    }
    let mut bad_draft = PilotEdit::image_draft(0, pages[0], &tiny_png_bytes(99)).unwrap();
    bad_draft.fields["image"]["sha256"] = serde_json::json!("f".repeat(64));
    let bad_id = doc.edits.accept_image(bad_draft).unwrap();

    let err = doc.edits.save(None, &doc.revision, &pages).unwrap_err();
    assert!(
        !err.message.is_empty(),
        "second batch failure must report an error"
    );

    // Original file on disk is untouched and valid, and all edits remain pending and unbound.
    assert_eq!(fs::read(&doc.source).unwrap(), doc.original);
    qpdf_check_strict(&doc.source);
    let on_disk = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(on_disk.len(), 1);
    assert_eq!(on_disk[0].identity.id, "seed-note-0");
    assert_eq!(
        super::metadata::read(&doc.source, 1)
            .unwrap()
            .bookmarks
            .unwrap()
            .len(),
        0
    );
    assert!(doc.edits.dirty());
    assert!(doc.edits.bookmarks_dirty());
    assert_eq!(doc.edits.live().count(), 17);
    assert!(
        image_ids
            .iter()
            .all(|id| doc.edits.get(id).unwrap().identity.pdf_ref.is_none()),
        "batch 1 bindings must not be committed when batch 2 fails"
    );

    // Fix the bad 17th image and retry Save: everything now commits cleanly.
    doc.edits.remove(&bad_id).unwrap();
    let good_draft = PilotEdit::image_draft(0, pages[0], &tiny_png_bytes(99)).unwrap();
    doc.edits.accept_image(good_draft).unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(!doc.edits.dirty());
    qpdf_check_strict(&doc.source);
    let saved = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(saved.len(), 17);
    assert!(saved.iter().all(|e| e.kind == Kind::PlacedImage));
    assert_eq!(
        super::metadata::read(&doc.source, 1)
            .unwrap()
            .bookmarks
            .unwrap()
            .len(),
        1
    );
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn save_batches_bookmarks_and_page_labels_across_limit() {
    use crate::history::metadata::LabelRange;
    const PAGES: usize = 2_050;
    let mut doc = check_pdf("batch-metadata-split", |path| {
        write_seeded_notes_pdf(path, PAGES, 0, &[], &[])
    });
    let initial_meta = super::metadata::read(&doc.source, PAGES as u32).unwrap();
    doc.edits.import_metadata(initial_meta);
    let pages = boxes(&doc);

    let mut next_meta = doc.edits.metadata().clone();
    // 2,050 distinct ranges (> 2,048 cap) force a pageLabels continuation chunk.
    next_meta.labels = Some(
        (1..=PAGES as u32)
            .map(|p| LabelRange {
                start_page: p,
                style: Some("D".into()),
                prefix: format!("L{p}-"),
                start_number: 1,
            })
            .collect(),
    );
    // 5,005 bookmarks (> 5,000 cap) with a 5,002-child subtree between two root siblings
    // force both shell-parent bookmarkPath continuation chunks and a trailing root chunk.
    let children: Vec<serde_json::Value> = (0..5_002usize)
        .map(|i| {
            serde_json::json!({
                "title": format!("Child {i}"),
                "pageIndex": i % PAGES,
                "pageYRatio": null,
                "namedDest": null,
                "bold": false,
                "italic": false,
                "color": null,
                "items": [],
            })
        })
        .collect();
    next_meta.bookmarks = Some(vec![
        serde_json::json!({
            "title": "Before",
            "pageIndex": 0,
            "pageYRatio": null,
            "namedDest": null,
            "bold": false,
            "italic": false,
            "color": null,
            "items": [],
        }),
        serde_json::json!({
            "title": "Parent",
            "pageIndex": 1,
            "pageYRatio": null,
            "namedDest": null,
            "bold": false,
            "italic": false,
            "color": null,
            "items": children,
        }),
        serde_json::json!({
            "title": "After",
            "pageIndex": 2,
            "pageYRatio": null,
            "namedDest": null,
            "bold": false,
            "italic": false,
            "color": null,
            "items": [],
        }),
    ]);
    assert!(doc.edits.set_metadata(next_meta).unwrap());

    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(!doc.edits.dirty());
    qpdf_check_strict(&doc.source);

    let reopened = super::metadata::read(&doc.source, PAGES as u32).unwrap();
    let labels = reopened.labels.unwrap();
    assert_eq!(labels.len(), PAGES);
    assert_eq!(labels[0].prefix, "L1-");
    assert_eq!(labels[2_047].prefix, "L2048-");
    assert_eq!(labels[2_048].prefix, "L2049-");
    assert_eq!(labels[2_049].prefix, "L2050-");

    let bookmarks = reopened.bookmarks.unwrap();
    assert_eq!(bookmarks.len(), 3);
    assert_eq!(bookmarks[0]["title"], "Before");
    assert_eq!(bookmarks[0]["pageIndex"], 0);
    assert_eq!(bookmarks[1]["title"], "Parent");
    assert_eq!(bookmarks[1]["pageIndex"], 1);
    assert_eq!(bookmarks[2]["title"], "After");
    assert_eq!(bookmarks[2]["pageIndex"], 2);
    let saved_children = bookmarks[1]["items"].as_array().unwrap();
    assert_eq!(saved_children.len(), 5_002);
    assert_eq!(saved_children[0]["title"], "Child 0");
    assert_eq!(saved_children[4_999]["title"], "Child 4999");
    assert_eq!(saved_children[5_000]["title"], "Child 5000");
    assert_eq!(saved_children[5_001]["title"], "Child 5001");
    assert_eq!(saved_children[5_001]["pageIndex"], 5_001 % PAGES);
}

fn cr2_outline_titles(mut items: &[serde_json::Value]) -> Vec<String> {
    let mut titles = Vec::new();
    while !items.is_empty() {
        assert_eq!(items.len(), 1);
        titles.push(items[0]["title"].as_str().unwrap().to_owned());
        items = items[0]["items"].as_array().unwrap();
    }
    titles
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, EVB_NEXT_STORE_DIR and qpdf"]
fn cr2_sixty_four_level_outline_saves_and_reopens_through_real_engine() {
    let mut doc = check("cr2-depth64", 1);
    doc.edits
        .import_metadata(super::metadata::read(&doc.source, 1).unwrap());
    let mut items = Vec::new();
    for level in (0..64).rev() {
        items = vec![
            serde_json::json!({"title":format!("Level {level}"),"pageIndex":0,"pageYRatio":0.0,
            "namedDest":null,"bold":false,"italic":false,"color":null,"items":items}),
        ];
    }
    let expected = cr2_outline_titles(&items);
    let mut next = doc.edits.metadata().clone();
    next.bookmarks = Some(items);
    assert!(doc.edits.set_metadata(next).unwrap());
    let pages = boxes(&doc);
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(!doc.edits.dirty());
    qpdf_check_strict(&doc.source);
    let reopened = super::metadata::read(&doc.source, 1).unwrap();
    assert_eq!(
        cr2_outline_titles(reopened.bookmarks.as_deref().unwrap()),
        expected
    );
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR, EVB_NEXT_STORE_DIR and qpdf"]
fn cr2_existing_eighty_level_outline_survives_unrelated_save() {
    use crate::history::metadata::LabelRange;
    let mut doc = check_pdf("cr2-existing-depth80", |path| {
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /Outlines 6 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>".to_owned(),
            "<< /Length 0 >>\nstream\n\nendstream".to_owned(),
            "<< /Type /Outlines /First 7 0 R /Last 7 0 R /Count 80 >>".to_owned(),
        ];
        for level in 0..80 {
            let id = 7 + level;
            let children = if level + 1 < 80 {
                format!(
                    " /First {} 0 R /Last {} 0 R /Count {}",
                    id + 1,
                    id + 1,
                    79 - level
                )
            } else {
                String::new()
            };
            objects.push(format!(
                "<< /Title (Level {level}) /Parent {} 0 R /Dest [4 0 R /Fit]{children} >>",
                id - 1
            ));
        }
        write_pdf(path, objects);
    });
    qpdf_check_strict(&doc.source);
    let initial = super::metadata::read(&doc.source, 1).unwrap();
    let original_tree = initial.bookmarks.clone().unwrap();
    assert_eq!(
        cr2_outline_titles(&original_tree),
        (0..80).map(|i| format!("Level {i}")).collect::<Vec<_>>()
    );
    doc.edits.import_metadata(initial);
    let mut next = doc.edits.metadata().clone();
    next.labels = Some(vec![LabelRange {
        start_page: 1,
        style: Some("r".into()),
        prefix: "Chapter ".into(),
        start_number: 1,
    }]);
    assert!(doc.edits.set_metadata(next).unwrap());
    assert!(doc.edits.undo());
    assert!(doc.edits.redo());
    assert!(!doc.edits.bookmarks_dirty());
    let pages = boxes(&doc);
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    qpdf_check_strict(&doc.source);
    let reopened = super::metadata::read(&doc.source, 1).unwrap();
    assert_eq!(reopened.bookmarks, Some(original_tree));
    assert_eq!(reopened.labels.as_ref().unwrap()[0].prefix, "Chapter ");
    let mut reduced = reopened;
    let mut branch = reduced.bookmarks.as_mut().unwrap();
    for _ in 1..64 {
        branch = branch[0]["items"].as_array_mut().unwrap();
    }
    branch[0]["items"] = serde_json::json!([]);
    assert!(doc.edits.set_metadata(reduced).unwrap());
    let revision = crate::engine::file_revision(&doc.source).unwrap();
    doc.edits.save(None, &revision, &pages).unwrap();
    qpdf_check_strict(&doc.source);
    let reopened = super::metadata::read(&doc.source, 1).unwrap();
    assert_eq!(
        cr2_outline_titles(reopened.bookmarks.as_deref().unwrap()),
        (0..64).map(|i| format!("Level {i}")).collect::<Vec<_>>()
    );
    let generation = doc.edits.generation();
    let command = doc.edits.last_command_key();
    assert!(
        doc.edits
            .step(crate::history::ledger::Direction::Undo, false)
            .is_err()
    );
    assert_eq!(doc.edits.generation(), generation);
    assert_eq!(doc.edits.last_command_key(), command);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn whiteboard_append_is_one_undo_and_keeps_prior_ink_dirty() {
    let mut check = check_pdf("whiteboard-append", |path| {
        fs::write(path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    });
    let ink = check
        .edits
        .ink(
            0,
            &[vec![[0.1, 0.2], [0.2, 0.3], [0.4, 0.5]]],
            "#1d4ed8",
            2.,
            1.,
        )
        .unwrap();
    assert!(check.edits.dirty());
    let blank = check
        .source
        .parent()
        .unwrap()
        .join("whiteboard-append-blank.pdf");
    fs::write(&blank, crate::whiteboard::build_blank_pdf(1)).unwrap();
    run(
        &mut check,
        PageOp::Insert {
            after: 1,
            sources: vec![blank],
        },
    )
    .unwrap();
    assert_eq!(boxes(&check).len(), 2);
    let saved = PilotEdit::read_annotations(&current(&check)).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].page_index, 0);
    assert!(check.edits.undo());
    assert_eq!(boxes(&check).len(), 1);
    assert_eq!(check.edits.overlays().count(), 1);
    assert_eq!(check.edits.get(&ink).unwrap().page_index, 0);
    assert!(check.edits.dirty());
    assert_eq!(fs::read(&check.source).unwrap(), check.original);
    let pages = boxes(&check);
    check.edits.save(None, &check.revision, &pages).unwrap();
    assert_eq!(
        engine::read_page_sizes(&check.source).unwrap().page_count,
        1
    );
    assert_eq!(PilotEdit::read_annotations(&check.source).unwrap().len(), 1);
    assert!(!check.edits.dirty());
}

const INK_QUAD: [f64; 8] = [30., 125., 250., 125., 30., 95., 250., 95.];

/// Three pages, a link on page 1 to page 3, and a bookmark in another one, page labels and an opening page.
fn linked_book(path: &Path) {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R /Outlines 11 0 R /OpenAction [8 0 R /Fit] \
         /PageLabels << /Nums [0 << /S /r >> 2 << /S /D >>] >> >>"
            .to_owned(),
        "<< /Type /Pages /Kids [4 0 R 6 0 R 8 0 R] /Count 3 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    for page in 1..=3 {
        let links = if page == 1 { " /Annots [10 0 R]" } else { "" };
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R{links} >>",
            3 + 2 * page
        ));
        let content = format!("BT /F1 24 Tf 30 100 Td (Page number {page}) Tj ET");
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    objects.push(
        "<< /Type /Annot /Subtype /Link /Rect [30 20 90 40] /Border [0 0 0] /Dest [8 0 R /Fit] >>"
            .into(),
    );
    objects.push("<< /Type /Outlines /First 12 0 R /Last 12 0 R /Count 2 >>".into());
    objects.push(
        "<< /Title (Third) /Parent 11 0 R /Dest [8 0 R /Fit] /First 13 0 R /Last 13 0 R /Count 1 >>"
            .into(),
    );
    objects.push("<< /Title (Nested) /Parent 12 0 R /Dest [6 0 R /Fit] >>".into());
    write_pdf(path, objects);
}

/// What the views do after a change of the bytes: read the current ones again.
fn reread(check: &mut Check) {
    let path = current(check);
    let count = engine::read_page_sizes(&path).unwrap().page_count;
    let revision = engine::file_revision(&path).unwrap();
    check
        .edits
        .import_with_pages(
            PilotEdit::read_annotations(&path).unwrap(),
            &revision,
            &boxes(check),
        )
        .unwrap();
    check
        .edits
        .import_metadata(super::metadata::read(&path, count).unwrap());
}

fn undo(check: &mut Check) {
    assert!(check.edits.undo());
    reread(check);
}

fn redo(check: &mut Check) {
    assert!(check.edits.redo());
    reread(check);
}

fn save(check: &mut Check) {
    let pages = boxes(check);
    check.edits.save(None, &check.revision, &pages).unwrap();
    assert!(!check.edits.dirty());
    reread(check);
    assert!(!check.edits.dirty());
}

fn highlight(check: &mut Check, page: u32) {
    let pages = boxes(check);
    check
        .edits
        .highlight(page, pages[page as usize], &[INK_QUAD])
        .unwrap();
}

/// The pages with a highlight, as the file itself says.
fn highlighted(pdf: &Path) -> Vec<u32> {
    PilotEdit::read_annotations(pdf)
        .unwrap()
        .iter()
        .filter(|entity| entity.kind == crate::history::annotations::Kind::TextMarkup)
        .map(|entity| entity.page_index)
        .collect()
}

/// Every page change, with and without a highlight and labels added after it, undone and redone across
/// a Save, with another Save on each side.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn page_changes_undo_and_redo_across_a_save() {
    use crate::history::metadata::{LabelRange, replace};
    let insert = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap()).join("across-in.pdf");
    numbered(&insert, 1);
    let operations = [
        (
            "rotate",
            PageOp::Rotate {
                pages: vec![0],
                angle: 90,
            },
        ),
        (
            "blank",
            PageOp::Blank {
                after: 1,
                whiteboard: false,
            },
        ),
        ("delete", PageOp::Delete { pages: vec![1] }),
        (
            "move",
            PageOp::Move {
                pages: vec![2],
                insert_at: 0,
            },
        ),
        (
            "insert",
            PageOp::Insert {
                after: 1,
                sources: vec![insert],
            },
        ),
    ];
    for (name, op) in operations {
        for later in [false, true] {
            let mut check = check_pdf(&format!("across-{name}-{later}"), linked_book);
            reread(&mut check);
            run(&mut check, op.clone()).unwrap();
            reread(&mut check);
            let mut steps = 1;
            if later {
                highlight(&mut check, 1);
                let mut next = check.edits.metadata().clone();
                let count = boxes(&check).len() as u32;
                let plate = LabelRange {
                    start_page: 1,
                    style: Some("D".into()),
                    prefix: "A-".into(),
                    start_number: 1,
                };
                next.labels = Some(replace(count, &next.labels.unwrap(), 1, 1, &plate));
                assert!(check.edits.set_metadata(next).unwrap());
                steps = 3;
            }
            save(&mut check);
            let published = fs::read(&check.source).unwrap();
            let shown = check.edits.metadata().clone();
            assert_eq!(highlighted(&check.source).len(), usize::from(later));

            for _ in 0..steps {
                undo(&mut check);
            }
            assert!(!check.edits.can_undo());
            assert!(check.edits.dirty(), "{name}: the file holds the change");
            assert_eq!(
                fs::read(current(&check)).unwrap(),
                check.original,
                "{name}: links, bookmarks, labels and pages are the original bytes"
            );
            assert_eq!(fs::read(&check.source).unwrap(), published, "{name}");

            for _ in 0..steps {
                redo(&mut check);
            }
            assert!(!check.edits.can_redo());
            assert!(!check.edits.dirty(), "{name}: back to what the file holds");
            assert_eq!(fs::read(current(&check)).unwrap(), published, "{name}");
            assert_eq!(*check.edits.metadata(), shown, "{name}");

            // A Save on the undone side, then Redo and a Save there.
            for _ in 0..steps {
                undo(&mut check);
            }
            save(&mut check);
            assert_eq!(fs::read(&check.source).unwrap(), check.original, "{name}");
            for _ in 0..steps {
                redo(&mut check);
            }
            assert!(check.edits.dirty(), "{name}");
            assert_eq!(*check.edits.metadata(), shown, "{name}");
            save(&mut check);
            assert_eq!(numbers(&check.source).len(), boxes(&check).len(), "{name}");
            assert_eq!(rotations(&check.source), rotations(&current(&check)));
            assert_eq!(
                highlighted(&check.source).len(),
                usize::from(later),
                "{name}"
            );
            assert_eq!(
                catalog(&check.source)["pageLabels"],
                {
                    let bytes = check.source.with_file_name("across-published.pdf");
                    fs::write(&bytes, &published).unwrap();
                    catalog(&bytes)["pageLabels"].clone()
                },
                "{name}"
            );
        }
    }
}

/// Two page changes with highlights before, between and after them, saved between and at the end: every
/// step lands on its own pages, and an edit made before the first change is written again by a Save there.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn edits_between_page_changes_return_on_their_own_pages_across_saves() {
    let mut check = check("across-chain", 4);
    highlight(&mut check, 3);
    run(&mut check, PageOp::Delete { pages: vec![0] }).unwrap();
    reread(&mut check);
    highlight(&mut check, 0);
    save(&mut check);
    run(
        &mut check,
        PageOp::Move {
            pages: vec![2],
            insert_at: 0,
        },
    )
    .unwrap();
    reread(&mut check);
    highlight(&mut check, 2);
    save(&mut check);
    assert_eq!(numbers(&check.source), ["4", "2", "3"]);
    let shown = |check: &Check| {
        let mut pages: Vec<u32> = check.edits.live().map(|entity| entity.page_index).collect();
        pages.sort_unstable();
        pages
    };
    assert_eq!(shown(&check), [0, 1, 2]);
    undo(&mut check);
    assert_eq!(shown(&check), [0, 1]);
    undo(&mut check);
    assert_eq!(numbers(&current(&check)), ["2", "3", "4"]);
    assert_eq!(shown(&check), [0, 2]);
    undo(&mut check);
    assert_eq!(shown(&check), [2]);
    undo(&mut check);
    assert_eq!(numbers(&current(&check)), ["1", "2", "3", "4"]);
    assert_eq!(shown(&check), [3]);
    undo(&mut check);
    assert_eq!(shown(&check), [0; 0]);
    // The published file has this highlight, the bytes here do not: the Save must write it.
    redo(&mut check);
    save(&mut check);
    assert_eq!(numbers(&check.source), ["1", "2", "3", "4"]);
    assert_eq!(highlighted(&check.source), [3]);
    for _ in 0..4 {
        redo(&mut check);
    }
    assert!(!check.edits.can_redo());
    assert_eq!(numbers(&current(&check)), ["4", "2", "3"]);
    assert_eq!(shown(&check), [0, 1, 2]);
    save(&mut check);
    let mut pages = highlighted(&check.source);
    pages.sort_unstable();
    assert_eq!(pages, [0, 1, 2]);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn undo_across_save_as_leaves_both_files_until_the_next_save() {
    let mut check = check("across-save-as", 3);
    run(&mut check, PageOp::Delete { pages: vec![1] }).unwrap();
    reread(&mut check);
    highlight(&mut check, 0);
    let copy = check.source.with_file_name("across-save-as copy.pdf");
    let pages = boxes(&check);
    check
        .edits
        .save(Some(&copy), &check.revision, &pages)
        .unwrap();
    reread(&mut check);
    let published = fs::read(&copy).unwrap();
    undo(&mut check);
    undo(&mut check);
    assert_eq!(numbers(&current(&check)), ["1", "2", "3"]);
    assert_eq!(fs::read(&copy).unwrap(), published);
    save(&mut check);
    assert_eq!(numbers(&copy), ["1", "2", "3"]);
    assert_eq!(fs::read(&check.source).unwrap(), check.original);
}

/// A file another program replaced refuses the step and keeps both its bytes and the timeline; the same
/// bytes under a new date do not. Save As then settles it.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn undo_across_a_save_refuses_a_replaced_file() {
    use crate::history::ledger::Direction;
    let mut check = check("across-replaced", 3);
    run(&mut check, PageOp::Delete { pages: vec![1] }).unwrap();
    reread(&mut check);
    highlight(&mut check, 0);
    save(&mut check);
    fs::File::options()
        .write(true)
        .open(&check.source)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(400_000))
        .unwrap();
    undo(&mut check);
    undo(&mut check);
    redo(&mut check);
    redo(&mut check);
    assert!(!check.edits.dirty());

    let other = check.source.with_file_name("across-replaced-other.pdf");
    numbered(&other, 5);
    fs::copy(&other, &check.source).unwrap();
    undo(&mut check);
    for _ in 0..2 {
        assert_eq!(
            check.edits.step(Direction::Undo, false).unwrap_err().code,
            "file-changed"
        );
    }
    assert!(check.edits.can_undo());
    assert_eq!(numbers(&current(&check)), ["1", "3"]);
    assert_eq!(fs::read(&check.source).unwrap(), fs::read(&other).unwrap());
    let copy = check.source.with_file_name("across-replaced copy.pdf");
    let pages = boxes(&check);
    check
        .edits
        .save(Some(&copy), &check.revision, &pages)
        .unwrap();
    reread(&mut check);
    undo(&mut check);
    assert_eq!(numbers(&current(&check)), ["1", "2", "3"]);
    assert_eq!(fs::read(&check.source).unwrap(), fs::read(&other).unwrap());
}

/// The app dies at each commit point of the step, or right after it: the disk holds one whole side, with
/// what is unsaved over it, and the published file as the Save left it.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_crash_during_undo_across_a_save_leaves_one_whole_side() {
    use crate::history::ledger::Direction;
    use crate::store::directory::DocumentDirectory;
    use crate::store::drill::{Forced, testing};
    // The step writes the drafts file, then the manifest: each is one atomic write, and one that landed
    // counts although its folder did not sync.
    for (point, nth, landed) in [
        ("manifest-temp-written", 1, false),
        ("commit", 1, false),
        ("atomic-directory-sync", 1, true),
        ("atomic-directory-sync", 2, true),
        ("s6-before-release", 1, true),
    ] {
        let mut check = check(&format!("across-crash-{point}-{nth}"), 3);
        highlight(&mut check, 2);
        run(&mut check, PageOp::Delete { pages: vec![1] }).unwrap();
        reread(&mut check);
        highlight(&mut check, 0);
        save(&mut check);
        undo(&mut check);
        let published = fs::read(&check.source).unwrap();
        let store = check.edits.document.store.clone().unwrap();
        let id = check.edits.directory_id().unwrap();
        // What the shared document writes after every change.
        let permit = Arc::new(());
        check
            .edits
            .clone()
            .store_drafts(
                &check.revision,
                &Default::default(),
                &Arc::downgrade(&permit),
            )
            .unwrap();

        let mut seen = 0;
        testing::on(point, move || {
            seen += 1;
            if seen < nth {
                return Ok(());
            }
            Err(std::io::Error::other(Forced))
        });
        let stepped = check.edits.step(Direction::Undo, false);
        testing::clear();
        assert_eq!(stepped.is_ok(), landed, "{point}: {stepped:?}");
        assert!(check.edits.can_undo(), "{point}");
        assert!(check.edits.can_redo(), "{point}");
        let expected: &[&str] = if landed {
            &["1", "2", "3"]
        } else {
            &["1", "3"]
        };
        assert_eq!(numbers(&current(&check)), expected, "{point}");

        // Only the disk speaks from here on.
        let (source, pages) = (check.source.clone(), boxes(&check));
        drop(check);
        assert_eq!(fs::read(&source).unwrap(), published, "{point}");
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let (mut edits, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", |page| {
            pages.get(page as usize).copied()
        })
        .unwrap();
        let revision = engine::file_revision(&source).unwrap();
        let bytes = edits
            .working()
            .map_or_else(|| source.clone(), |lease| lease.path.clone());
        assert_eq!(numbers(&bytes), expected, "{point}");
        edits
            .import(PilotEdit::read_annotations(&bytes).unwrap(), &revision)
            .unwrap();
        assert!(edits.dirty(), "{point}");
        edits.save(None, &revision, &pages).unwrap();
        assert_eq!(numbers(&source), expected, "{point}");
        assert_eq!(
            highlighted(&source),
            if landed { [2] } else { [1] },
            "{point}: the first highlight, once, and not the undone one"
        );
    }
}

/// A Save with later edits took the file's name and then failed, or was done but not recorded. Undo and Redo
/// go on over it. A Discard leaves the version it wrote and, unless the Save was reported as done, the one
/// it replaced.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn an_unfinished_save_then_undo_then_discard_keeps_every_version() {
    use crate::history::ledger::Direction;
    use crate::store::drill::{Forced, testing};
    for (point, done) in [("s4-replaced", false), ("s5-before-acknowledge", true)] {
        for shared in [true, false] {
            crate::store::fsio::NO_CLONE.set(!shared);
            let mut check = check(&format!("unfinished-{done}-{shared}"), 3);
            run(&mut check, PageOp::Delete { pages: vec![1] }).unwrap();
            reread(&mut check);
            highlight(&mut check, 1);
            let pages = boxes(&check);
            testing::on(point, || Err(std::io::Error::other(Forced)));
            let saved = check.edits.save(None, &check.revision, &pages);
            testing::clear();
            crate::store::fsio::NO_CLONE.set(false);
            if done {
                assert_eq!(saved.unwrap(), super::Saved::Unacknowledged);
            } else {
                assert_eq!(saved.unwrap_err().code, "publication");
            }
            assert_eq!(numbers(&check.source), ["1", "3"]);
            assert_eq!(highlighted(&check.source), [1]);
            reread(&mut check);

            // The highlight, then the deletion.
            while check.edits.can_undo() {
                assert!(check.edits.step(Direction::Undo, false).unwrap());
            }
            assert_eq!(fs::read(current(&check)).unwrap(), check.original);
            assert!(check.edits.dirty());
            assert!(check.edits.step(Direction::Redo, false).unwrap());
            assert_eq!(numbers(&current(&check)), ["1", "3"]);
            assert!(check.edits.step(Direction::Undo, false).unwrap());

            let written = fs::read(&check.source).unwrap();
            check.edits.retire(true).unwrap();
            assert_eq!(fs::read(&check.source).unwrap(), written);
            let name = check.source.file_stem().unwrap().to_str().unwrap();
            let kept = check
                .source
                .with_file_name(format!("{name} (original).pdf"));
            let expected = (!done).then(|| check.original.clone());
            assert_eq!(fs::read(kept).ok(), expected);
        }
    }
}

fn store_drafts(check: &Check) {
    let permit = Arc::new(());
    check
        .edits
        .clone()
        .store_drafts(
            &check.revision,
            &Default::default(),
            &Arc::downgrade(&permit),
        )
        .unwrap();
}

fn recover_same_name_notes(case: &str, left: &str) {
    use crate::store::directory::DocumentDirectory;
    let mut check = check_pdf(case, |path| {
        write_pdf(path, vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [5 0 R] >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [6 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Text /P 3 0 R /Rect [20 20 40 40] /NM (N) /C [1 1 0] /Contents (first) >>".into(),
            format!("<< /Type /Annot /Subtype /Text /P 4 0 R /Rect [{left} 40 80 60] /NM (N) /C [1 1 0] /Contents (second) >>"),
            "60".into(),
        ]);
    });
    assert_eq!(check.edits.live().count(), 2);
    let pages = boxes(&check);
    check.edits.remove("N").unwrap();
    check.edits.save(None, &check.revision, &pages).unwrap();
    check.revision = engine::file_revision(&check.source).unwrap();
    assert!(check.edits.undo());
    store_drafts(&check);
    let store = check.edits.document.store.clone().unwrap();
    let id = check.edits.directory_id().unwrap();
    let source = check.source.clone();
    drop(check);

    let directory = DocumentDirectory::open(&store, &id).unwrap();
    let (mut restored, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", |page| {
        pages.get(page as usize).copied()
    })
    .unwrap();
    let revision = engine::file_revision(&source).unwrap();
    let read = PilotEdit::read_annotations(&source).unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].identity.id, "N");
    restored.import_with_pages(read, &revision, &pages).unwrap();
    restored.save(None, &revision, &pages).unwrap();
    let notes = PilotEdit::read_annotations(&source).unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0].page_index, 0);
    assert_eq!(notes[0].fields["contents"], "first");
    assert_eq!(notes[1].page_index, 1);
    assert_eq!(notes[1].fields["contents"], "second");
    assert_eq!(notes[1].identity.pdf_ref.as_deref(), Some("6 0 R"));
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_keep_both_pages_after_save() {
    recover_same_name_notes("same-name", "60");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_keep_a_survivor_with_an_indirect_coordinate() {
    recover_same_name_notes("same-name-indirect", "7 0 R");
}

/// The Save published an edit that the bytes an Undo brings back lack. The live state equals the
/// published file there, so only the drafts can carry the edit over a crash.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_crash_after_undo_across_a_save_keeps_what_the_undone_bytes_lack() {
    use crate::store::directory::DocumentDirectory;
    for deletion in [true, false] {
        // What wrote the drafts last: the step itself, the writer after it, or an OCR result.
        for writer in ["step", "drafts", "ocr"] {
            let case = format!("across-lack-{deletion}-{writer}");
            let mut check = check_pdf(&case, |path| numbered_with_notes(path, 3, None, &[0]));
            reread(&mut check);
            if deletion {
                check.edits.remove("marker-0").unwrap();
            } else {
                highlight(&mut check, 1);
            }
            run(
                &mut check,
                PageOp::Rotate {
                    pages: vec![2],
                    angle: 90,
                },
            )
            .unwrap();
            reread(&mut check);
            save(&mut check);
            assert!(check.edits.undo());
            match writer {
                "drafts" => store_drafts(&check),
                "ocr" => {
                    let basis = check.edits.ocr_basis().unwrap();
                    let candidate = check.source.with_file_name(format!("{case}-ocr.pdf"));
                    fs::copy(&basis.input, &candidate).unwrap();
                    check
                        .edits
                        .adopt_ocr(
                            &basis,
                            &check.revision,
                            &candidate,
                            &Default::default(),
                            &|| false,
                        )
                        .unwrap();
                }
                _ => {}
            }

            let store = check.edits.document.store.clone().unwrap();
            let id = check.edits.directory_id().unwrap();
            let (source, pages) = (check.source.clone(), boxes(&check));
            drop(check);
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            let drafts = directory.drafts().unwrap();
            assert!(drafts.is_some(), "{case}: the disk names the pending edit");
            let (mut edits, _) =
                PilotEdit::recover(source.clone(), &store, directory, "tab", |page| {
                    pages.get(page as usize).copied()
                })
                .unwrap();
            let revision = engine::file_revision(&source).unwrap();
            let bytes = edits.working().unwrap().path.clone();
            assert_eq!(rotations(&bytes), [0, 0, 0], "{case}");
            edits
                .import(PilotEdit::read_annotations(&bytes).unwrap(), &revision)
                .unwrap();
            assert_eq!(edits.live().count(), if deletion { 0 } else { 2 }, "{case}");
            edits.save(None, &revision, &pages).unwrap();
            assert_eq!(rotations(&source), [0, 0, 0], "{case}");
            assert_eq!(
                PilotEdit::read_annotations(&source).unwrap().len(),
                if deletion { 0 } else { 2 },
                "{case}"
            );
        }
    }
}

/// Bookmarks, page labels and the opening page nobody changed stay out of the draft of other work, and
/// the file saved after the crash has all of them.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn untouched_bookmarks_labels_and_opening_page_survive_a_crash_and_the_save() {
    use crate::{history::metadata::Opening, store::directory::DocumentDirectory};
    let read = |path: &Path| super::metadata::read(path, 3).unwrap();
    for case in ["nothing", "highlight", "highlight-after-a-page-change"] {
        let mut check = check_pdf(&format!("untouched-metadata-{case}"), linked_book);
        reread(&mut check);
        let book = check.edits.metadata().clone();
        let bookmarks = book.bookmarks.as_ref().unwrap();
        assert_eq!(bookmarks[0]["title"], "Third");
        assert_eq!(bookmarks[0]["items"][0]["title"], "Nested");
        assert_eq!(book.labels.as_ref().unwrap().len(), 2);
        assert_eq!(book.opening, Some(Opening(Some(2))));

        if case == "nothing" {
            store_drafts(&check);
            assert!(check.edits.directory_id().is_none());
            let copy = check.source.with_file_name("untouched-metadata-copy.pdf");
            let pages = boxes(&check);
            check
                .edits
                .save(Some(&copy), &check.revision, &pages)
                .unwrap();
            assert_eq!(fs::read(&check.source).unwrap(), check.original);
            assert_eq!(read(&copy), book);
            continue;
        }
        if case == "highlight-after-a-page-change" {
            run(
                &mut check,
                PageOp::Rotate {
                    pages: vec![1],
                    angle: 90,
                },
            )
            .unwrap();
            reread(&mut check);
        }
        highlight(&mut check, 0);
        store_drafts(&check);

        let store = check.edits.document.store.clone().unwrap();
        let id = check.edits.directory_id().unwrap();
        let (source, pages) = (check.source.clone(), boxes(&check));
        drop(check);
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let drafts = directory.drafts().unwrap().unwrap();
        assert_eq!(
            drafts["annotationRecovery"]["payload"]["metadata"],
            serde_json::json!({}),
            "{case}"
        );
        let (mut edits, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", |page| {
            pages.get(page as usize).copied()
        })
        .unwrap();
        let revision = engine::file_revision(&source).unwrap();
        let bytes = edits
            .working()
            .map_or_else(|| source.clone(), |lease| lease.path.clone());
        edits
            .import(PilotEdit::read_annotations(&bytes).unwrap(), &revision)
            .unwrap();
        edits.import_metadata(read(&bytes));
        assert_eq!(*edits.metadata(), book, "{case}");
        edits.save(None, &revision, &pages).unwrap();
        assert_eq!(read(&source), book, "{case}");
        assert_eq!(highlighted(&source), [0], "{case}");
    }
}

/// A page change writes an unsaved bookmark, label or opening page into the working bytes. Set back to the
/// saved value after it, nothing differs from the saved file, and only the drafts can carry that over a crash.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_value_set_back_after_a_page_move_survives_a_crash() {
    use crate::{history::metadata::Opening, store::directory::DocumentDirectory};
    let read = |path: &Path| super::metadata::read(path, 3).unwrap();
    for case in ["bookmarks", "labels", "opening"] {
        let mut check = check_pdf(&format!("set-back-{case}"), linked_book);
        reread(&mut check);
        let book = check.edits.metadata().clone();
        let mut changed = book.clone();
        match case {
            "bookmarks" => {
                changed.bookmarks.as_mut().unwrap()[0]["title"] = serde_json::json!("Renamed");
            }
            "labels" => changed.labels.as_mut().unwrap()[1].prefix = "A-".into(),
            _ => changed.opening = Some(Opening(Some(0))),
        }
        assert!(check.edits.set_metadata(changed).unwrap());
        run(
            &mut check,
            PageOp::Move {
                pages: vec![1],
                insert_at: 0,
            },
        )
        .unwrap();
        reread(&mut check);
        assert!(check.edits.set_metadata(book.clone()).unwrap());
        assert!(!check.edits.history.dirty(), "{case}: as the saved file");
        store_drafts(&check);

        let store = check.edits.document.store.clone().unwrap();
        let id = check.edits.directory_id().unwrap();
        let (source, pages) = (check.source.clone(), boxes(&check));
        drop(check);
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let (mut edits, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", |page| {
            pages.get(page as usize).copied()
        })
        .unwrap();
        let revision = engine::file_revision(&source).unwrap();
        let bytes = edits.working().unwrap().path.clone();
        edits
            .import(PilotEdit::read_annotations(&bytes).unwrap(), &revision)
            .unwrap();
        edits.import_metadata(read(&bytes));
        let is_book = |found: &crate::history::metadata::Metadata, when: &str| {
            assert_eq!(found.labels, book.labels, "{case} {when}");
            assert_eq!(found.opening, book.opening, "{case} {when}");
            let titles = |of: &crate::history::metadata::Metadata| {
                cr2_outline_titles(of.bookmarks.as_deref().unwrap())
            };
            assert_eq!(titles(found), titles(&book), "{case} {when}");
        };
        is_book(edits.metadata(), "recovered");
        edits.save(None, &revision, &pages).unwrap();
        is_book(&read(&source), "saved");
        assert_eq!(numbers(&source), ["2", "1", "3"], "{case}");
    }
}

/// A bookmark, label or opening page changed twice, once under a page change and once over it, and then a
/// Save that fails or is cut at each of its points, or an undo past it. Whichever bytes the next start
/// opens, the drafts over them hold the rest. `EVB_ALL_CUT_SAVES` runs all 150 cases instead of 15.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn changed_bookmarks_labels_and_opening_page_survive_a_cut_save_and_an_undo_past_it() {
    use crate::{
        history::{
            ledger::Direction,
            metadata::{Metadata, Opening},
        },
        store::{
            directory::DocumentDirectory,
            drill::{Forced, testing},
        },
    };
    let read = |path: &Path| super::metadata::read(path, 3).unwrap();
    let shown = |of: &Metadata| {
        (
            cr2_outline_titles(of.bookmarks.as_deref().unwrap()),
            of.labels.clone(),
            of.opening,
        )
    };
    let alter = |of: &Metadata, part: &str, round: usize| {
        let mut next = of.clone();
        match part {
            "bookmarks" => {
                next.bookmarks.as_mut().unwrap()[0]["title"] =
                    serde_json::json!(["Renamed", "Third"][round]);
            }
            "labels" => next.labels.as_mut().unwrap()[1].prefix = ["A-", "B-"][round].into(),
            _ => next.opening = Some(Opening([Some(1), None][round])),
        }
        next
    };
    let points = [
        "none",
        "s2-drafts-written",
        "s2-revision-written",
        "commit",
        "s2a-committed",
        "s3-reserved",
        "s3-staged",
        "s4-checked",
        "s4-replaced",
        "s5-before-acknowledge",
    ];
    let ends = [
        ("cut", 0),
        ("failed", 0),
        ("failed", 1),
        ("failed", 2),
        ("failed", 3),
    ];
    let all = std::env::var_os("EVB_ALL_CUT_SAVES").is_some();
    // What the next start opens, by the revision its drafts were written over.
    let mut opened = std::collections::BTreeMap::<(bool, bool), u32>::new();
    let mut failures = Vec::new();
    let mut runs = 0;
    for (nth_part, part) in ["bookmarks", "labels", "opening"].into_iter().enumerate() {
        for (nth_point, point) in points.into_iter().enumerate() {
            for (nth_end, (end, steps)) in ends.into_iter().enumerate() {
                // Every part with every end, and every point at least once.
                if !all && nth_point != (5 + 3 * nth_part + 4 * nth_end) % points.len() {
                    continue;
                }
                let case = format!("cut-save-{part}-{point}-{end}-{steps}");
                let mut check = check_pdf(&case, linked_book);
                reread(&mut check);
                let first = alter(check.edits.metadata(), part, 0);
                assert!(check.edits.set_metadata(first).unwrap());
                run(
                    &mut check,
                    PageOp::Rotate {
                        pages: vec![1],
                        angle: 90,
                    },
                )
                .unwrap();
                reread(&mut check);
                let second = alter(check.edits.metadata(), part, 1);
                assert!(check.edits.set_metadata(second).unwrap());
                store_drafts(&check);

                let pages = boxes(&check);
                let ticket = check
                    .edits
                    .begin_save(None, &check.revision, pages.clone(), false)
                    .unwrap();
                if end == "cut" {
                    // Nothing after the point runs, as after a kill.
                    testing::on(point, || std::panic::resume_unwind(Box::new(Forced)));
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
                    testing::clear();
                } else {
                    testing::on(point, || Err(std::io::Error::other(Forced)));
                    let done = ticket.run();
                    testing::clear();
                    let _ = check.edits.finish_save(done);
                    store_drafts(&check);
                    // The second change, the page change, the first change.
                    for _ in 0..steps {
                        assert!(check.edits.step(Direction::Undo, false).unwrap(), "{case}");
                    }
                    if steps != 2 {
                        store_drafts(&check);
                    }
                }
                let wanted = shown(check.edits.metadata());

                let store = check.edits.document.store.clone().unwrap();
                let id = {
                    let slot = check.edits.document.directory.lock();
                    let slot = slot.unwrap_or_else(std::sync::PoisonError::into_inner);
                    slot.as_ref().unwrap().id().to_owned()
                };
                let source = check.source.clone();
                drop(check);
                let directory = DocumentDirectory::open(&store, &id).unwrap();
                let drafts = directory.drafts().unwrap().is_some();
                let (mut edits, _) =
                    PilotEdit::recover(source.clone(), &store, directory, "tab", |page| {
                        pages.get(page as usize).copied()
                    })
                    .unwrap();
                let working = edits.working().map(|lease| lease.path.clone());
                *opened.entry((working.is_some(), drafts)).or_default() += 1;
                let bytes = working.unwrap_or_else(|| source.clone());
                let revision = engine::file_revision(&source).unwrap();
                edits
                    .import(PilotEdit::read_annotations(&bytes).unwrap(), &revision)
                    .unwrap();
                edits.import_metadata(read(&bytes));
                runs += 1;
                if shown(edits.metadata()) != wanted {
                    failures.push(format!("{case}: recovered {:?}", shown(edits.metadata())));
                }
                if edits.dirty() {
                    edits.save(None, &revision, &pages).unwrap();
                }
                if shown(&read(&source)) != wanted {
                    failures.push(format!("{case}: saved {:?}", shown(&read(&source))));
                }
            }
        }
    }
    println!(
        "CUT {runs} runs, (store copy, drafts) {opened:?}, {} lost",
        failures.len()
    );
    assert!(failures.is_empty(), "{failures:#?}");
    assert_eq!(opened.len(), 4, "a start with and without each");
}

/// The notes open in the document's editors, as the shared document hands them to a Save and goes on typing.
fn carry_notes(during: &super::DuringSave, edits: &PilotEdit, notes: &super::NoteDrafts) {
    let _ = during.update(edits.clone(), notes.clone());
    let _ = during.write();
}

/// The Save has settled which revision it makes, and the reader types on. The app dies when the disk has the
/// first write of these words and the new revision, and nothing after that.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn later_words_on_the_disk_outlive_a_cut_right_after_the_new_revision() {
    use crate::store::{
        directory::DocumentDirectory,
        drill::{Forced, testing},
    };
    let mut check = check_pdf("later-words", |path| numbered(path, 2));
    let pages = boxes(&check);
    let mut written = super::NoteDraft::sticky(0, pages[0], [80., 700.], "#ffd400").unwrap();
    written.text = "Saved".into();
    check.edits.accept_sticky(written).unwrap();
    let mut note = super::NoteDraft::sticky(1, pages[1], [80., 600.], "#ffd400").unwrap();
    note.text = "First words".into();
    let mut notes = super::NoteDrafts::from([("tab".to_owned(), note)]);
    let ticket = check
        .edits
        .begin_save(None, &check.revision, pages.clone(), false)
        .unwrap();
    let during = ticket.during();
    carry_notes(&during, &check.edits, &notes);

    let writes = std::rc::Rc::new(std::cell::Cell::new(None));
    let counted = writes.clone();
    testing::on("manifest-temp-written", move || match counted.get() {
        None => Ok(()),
        Some(count) => {
            counted.set(Some(count + 1));
            if count == 0 {
                Ok(())
            } else {
                Err(std::io::Error::other(Forced))
            }
        }
    });
    notes.0[0].1.text = "Later words".into();
    let (edits, counted) = (check.edits.clone(), writes.clone());
    testing::on("s2-revision-written", move || {
        counted.set(Some(0));
        carry_notes(&during, &edits, &notes);
        assert!(counted.take().is_some_and(|count| count > 0));
        Ok(())
    });
    testing::on("s2a-committed", || {
        std::panic::resume_unwind(Box::new(Forced))
    });
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
    testing::clear();
    assert!(ended.is_err(), "the Save never came there");

    let store = check.edits.document.store.clone().unwrap();
    let id = {
        let slot = check.edits.document.directory.lock();
        let slot = slot.unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.as_ref().unwrap().id().to_owned()
    };
    let source = check.source.clone();
    drop(check);
    let directory = DocumentDirectory::open(&store, &id).unwrap();
    assert!(directory.snapshot().current.is_some(), "the new revision");
    let (_, open) = PilotEdit::recover(source, &store, directory, "tab", |page| {
        pages.get(page as usize).copied()
    })
    .unwrap();
    assert_eq!(open.for_tab("tab").next().unwrap().text, "Later words");
}

/// A note is open in an editor while a Save runs, begun in that view or in another one, and the reader types
/// on and draws a mark. The Save is cut at each of its points, or fails there, or ends. The next start has the
/// last words and the mark.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn an_open_note_survives_a_save_that_is_cut_at_any_point() {
    use crate::store::{
        directory::DocumentDirectory,
        drill::{Forced, testing},
    };
    use crate::workspace::checkpoint::Checkpoints;
    let points = [
        "none",
        "s2-drafts-written",
        "s2-revision-written",
        "s2a-committed",
        "s3-reserved",
        "s3-staged",
        "s4-checked",
        "s4-replaced",
        "s5-before-acknowledge",
    ];
    let mut lost = Vec::new();
    let mut runs = 0;
    // The editor of a note no Save has seen, and one of a note this very Save writes.
    for editor in ["new", "written"] {
        for (nth, point) in points.into_iter().enumerate() {
            // Typed before the Save alone, and once more at the point before the cut.
            for typed in [None, (nth > 1).then(|| nth - 1)] {
                for end in ["cut", "failed"] {
                    if typed.is_none() && nth == 0 && end == "failed" {
                        continue;
                    }
                    let case = format!("open-note-{editor}-{point}-{typed:?}-{end}");
                    let mut check = check_pdf(&case, |path| numbered(path, 2));
                    let pages = boxes(&check);
                    // What the Save writes: the mark of the other view, or the note itself.
                    let mut written =
                        super::NoteDraft::sticky(0, pages[0], [80., 700.], "#ffd400").unwrap();
                    written.text = "Saved".into();
                    let id = written.id().to_owned();
                    check.edits.accept_sticky(written).unwrap();
                    let mut note = if editor == "new" {
                        super::NoteDraft::sticky(1, pages[1], [80., 600.], "#ffd400").unwrap()
                    } else {
                        super::NoteDraft::editing(check.edits.get(&id).unwrap()).unwrap()
                    };
                    note.text = "A sentence".into();
                    let mut notes = super::NoteDrafts::from([("tab".to_owned(), note)]);
                    let permit = Arc::new(());
                    let store = |edits: &PilotEdit, notes: &super::NoteDrafts| {
                        let permit = Arc::downgrade(&permit);
                        let edits = edits.clone();
                        edits.store_drafts(&check.revision, notes, &permit).unwrap();
                    };
                    store(&check.edits, &notes);
                    // One document that a window names, and one that none does.
                    let folder = check.edits.document.store.clone().unwrap();
                    let checkpoints = Checkpoints::new(folder.clone());
                    if editor == "new" {
                        let claimed = checkpoints.plan_claim().unwrap();
                        checkpoints.write("w-1", &claimed.windows[0]).unwrap();
                    }

                    let ticket = check
                        .edits
                        .begin_save(None, &check.revision, pages.clone(), false)
                        .unwrap();
                    let during = ticket.during();
                    carry_notes(&during, &check.edits, &notes);
                    if let Some(at) = typed {
                        notes.0[0].1.text = "A sentence, typed on".into();
                        check.edits.highlight(1, pages[1], &[INK_QUAD]).unwrap();
                        let (edits, notes) = (check.edits.clone(), notes.clone());
                        testing::on(points[at], move || {
                            carry_notes(&during, &edits, &notes);
                            Ok(())
                        });
                    }
                    if end == "cut" {
                        // Nothing after the point runs, as after a kill.
                        testing::on(point, || std::panic::resume_unwind(Box::new(Forced)));
                        let _ =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
                    } else {
                        testing::on(point, || Err(std::io::Error::other(Forced)));
                        let done = ticket.run();
                        let _ = check.edits.finish_save(done);
                        // The reader types once more, and the drafts are written as always.
                        notes.0[0].1.text = "The end".into();
                        store(&check.edits, &notes);
                    }
                    testing::clear();

                    let wanted = notes.0[0].1.text.clone();
                    let directory = {
                        let slot = check.edits.document.directory.lock();
                        let slot = slot.unwrap_or_else(std::sync::PoisonError::into_inner);
                        slot.as_ref().unwrap().id().to_owned()
                    };
                    let source = check.source.clone();
                    drop(check);
                    // The start decides what comes back and what goes before it opens the document.
                    let claimed = checkpoints.plan_claim().unwrap();
                    checkpoints.remove_leftovers();
                    if !(claimed.windows.iter())
                        .any(|window| window.directories.values().any(|id| *id == directory))
                    {
                        lost.push(format!("{case}: does not come back"));
                        continue;
                    }
                    let directory = DocumentDirectory::open(&folder, &directory).unwrap();
                    let path = directory.path("");
                    let (mut edits, open) =
                        PilotEdit::recover(source.clone(), &folder, directory, "tab", |page| {
                            pages.get(page as usize).copied()
                        })
                        .unwrap();
                    // Only a successful replay can retire the previous drafts and the Save record.
                    let left: Vec<_> = fs::read_dir(path)
                        .unwrap()
                        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                        .filter(|name| name.starts_with("drafts-"))
                        .collect();
                    runs += 1;
                    let found = open
                        .for_tab("tab")
                        .find(|n| n.id() == notes.0[0].1.id())
                        .map(|note| note.text.clone());
                    if found.as_deref() != Some(&wanted) || left.len() != 1 {
                        lost.push(format!("{case}: {found:?}, wanted {wanted:?}, {left:?}"));
                        continue;
                    }
                    let drawn = |edits: &PilotEdit| {
                        let marks = edits.live().filter(|mark| mark.page_index == 1);
                        marks.count()
                    };
                    if drawn(&edits) != usize::from(typed.is_some()) {
                        lost.push(format!("{case}: {} marks drawn meanwhile", drawn(&edits)));
                    }
                    // The mark of the Save is there once, in the bytes or in the drafts.
                    let bytes = edits
                        .working()
                        .map_or_else(|| source.clone(), |lease| lease.path.clone());
                    let revision = engine::file_revision(&source).unwrap();
                    edits
                        .import(PilotEdit::read_annotations(&bytes).unwrap(), &revision)
                        .unwrap();
                    let marks = edits.live().filter(|mark| mark.page_index == 0).count();
                    if marks != 1 {
                        lost.push(format!("{case}: {marks} saved notes"));
                    }
                }
            }
        }
    }
    println!("OPEN NOTE {runs} runs, {} lost", lost.len());
    assert!(lost.is_empty(), "{lost:#?}");
}

/// A note grows past what a draft can hold, and the Save goes on without it. Cut right after its revision, or
/// not, it leaves the earlier text on the disk, and the reader is told where.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_save_keeps_the_earlier_text_of_a_note_too_long_for_a_draft() {
    use crate::store::{
        directory::DocumentDirectory,
        drill::{Forced, testing},
        installed::left_out,
    };
    /// Where the disk has the earlier text.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Earlier {
        Drafts,
        FailedSave,
        Nowhere,
    }
    const EARLIER: &str = "The earlier text";
    let mut lost = Vec::new();
    for earlier in [Earlier::Drafts, Earlier::FailedSave, Earlier::Nowhere] {
        for is_cut in [true, false] {
            let case = format!("outgrown-{earlier:?}-{is_cut}");
            let mut check = check_pdf(&case, |path| numbered(path, 2));
            let pages = boxes(&check);
            check.edits.highlight(0, pages[0], &[INK_QUAD]).unwrap();
            let note = super::NoteDraft::sticky(1, pages[1], [80., 600.], "#ffd400").unwrap();
            let mut notes = super::NoteDrafts::from([("tab".to_owned(), note)]);
            let mut type_text = |text: &str| {
                notes.0[0].1.text = text.to_owned();
                notes.clone()
            };
            let permit = Arc::new(());
            let store = |edits: &PilotEdit, notes: &super::NoteDrafts| {
                let permit = Arc::downgrade(&permit);
                let edits = edits.clone();
                edits.store_drafts(&check.revision, notes, &permit).unwrap();
            };
            let begin = |edits: &mut PilotEdit, notes: &super::NoteDrafts| {
                let ticket = edits
                    .begin_save(None, &check.revision, pages.clone(), false)
                    .unwrap();
                carry_notes(&ticket.during(), edits, notes);
                ticket
            };
            let folder = check.edits.document.store.clone().unwrap();
            let is_told = || !left_out::untold(folder.root()).is_empty();
            let first = match earlier {
                Earlier::Drafts => type_text(EARLIER),
                Earlier::FailedSave => type_text("Older still"),
                Earlier::Nowhere => super::NoteDrafts::new(),
            };
            store(&check.edits, &first);
            if earlier == Earlier::FailedSave {
                let ticket = begin(&mut check.edits, &type_text(EARLIER));
                testing::on("commit", || Err(std::io::Error::other(Forced)));
                let done = ticket.run();
                testing::clear();
                check.edits.finish_save(done).unwrap_err();
            }
            let long = type_text(&"x".repeat(1_000_001));
            let ticket = begin(&mut check.edits, &long);
            if is_cut {
                testing::on("s2a-committed", || {
                    std::panic::resume_unwind(Box::new(Forced))
                });
            }
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
            testing::clear();
            assert_eq!(done.is_err(), is_cut, "{case}");
            let named = done.ok().map(|mut done| {
                let named = std::mem::take(&mut done.left_out);
                check.edits.finish_save(done).unwrap();
                named
            });

            let directory = {
                let slot = check.edits.document.directory.lock();
                let slot = slot.unwrap_or_else(std::sync::PoisonError::into_inner);
                slot.as_ref().unwrap().id().to_owned()
            };
            drop(check);
            DocumentDirectory::open(&folder, &directory).unwrap();
            let kept: Vec<_> = fs::read_dir(folder.root().join("left-out"))
                .into_iter()
                .flatten()
                .map(|entry| entry.unwrap().path())
                .filter(|path| fs::read_to_string(path).unwrap().contains(EARLIER))
                .collect();
            let wanted = usize::from(earlier != Earlier::Nowhere);
            if kept.len() != wanted || is_told() != (wanted == 1) {
                lost.push(format!("{case}: {kept:?}, told: {}", is_told()));
            }
            if !is_cut && named.as_ref() != Some(&kept) {
                lost.push(format!("{case}: the Save names {named:?}"));
            }
        }
    }
    assert!(lost.is_empty(), "{lost:#?}");
}

fn pdf_with_third_page_notes(source: &Path, list: &str, extra: &str) {
    let sheet = |rest: &str| {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >>{rest} >>")
    };
    write_pdf(
        source,
        vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".into(),
            sheet(""),
            sheet(""),
            sheet(&format!(" /Annots [{list}]")),
            format!(
                "<< /Type /Annot /Subtype /Text /Rect [40 130 60 150] /Contents (Own) {extra} >>"
            ),
        ],
    );
}

/// An oversized list skips only its page. Save must leave it intact and publish the new mark.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn new_annotations_survive_a_partial_inventory() {
    let root = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap());
    let source = root.join("partial-list.pdf");
    let list = "6 0 R ".repeat(100_001);
    pdf_with_third_page_notes(&source, &list, "");
    let original = fs::read(&source).unwrap();
    let read = || {
        let (entities, _, inventory, metadata) = super::kinds::read_inventory(
            &source,
            3,
            1,
            &crate::jobs::Stop::default(),
            super::MAX_ANNOTATION_RECORDS,
        )
        .unwrap();
        assert!(!inventory.complete);
        assert_eq!(
            inventory.omissions,
            [super::InventoryOmission::UnreadablePages]
        );
        assert_eq!(inventory.unreadable_pages, [2]);
        assert_eq!(inventory.scanned_page_count, 2);
        (entities, inventory, metadata)
    };
    let (entities, inventory, metadata) = read();
    assert!(entities.is_empty());
    let revision = engine::file_revision(&source).unwrap();
    let store = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("partial-list");
    let mut edits = PilotEdit::new(source.clone(), Some(Store::open(&store).unwrap()));
    let page = PageBox {
        view_box: [0., 0., 300., 200.],
        rotation: 0,
        user_unit: 1.,
    };
    edits
        .import_with_pages(entities, &revision, &[page; 3])
        .unwrap();
    edits.import_metadata(metadata);
    edits.set_inventory(inventory);
    edits.highlight(0, page, &[INK_QUAD]).unwrap();
    let id = edits.live().next().unwrap().identity.id.clone();
    edits.save(None, &revision, &[page; 3]).unwrap();
    assert!(!edits.dirty());
    assert!(fs::read(&source).unwrap().starts_with(&original));
    let (saved, _, _) = read();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].page_index, 0);
    assert_eq!(saved[0].identity.id, id);
}

/// An annotation object over the value ceiling fails the entire read. Recovered additions
/// can still be appended without replacing any bytes of the original.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn new_annotations_are_saved_into_a_file_whose_own_cannot_be_read() {
    let root = PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap());
    let source = root.join("unreadable.pdf");
    let list = "6 0 R ";
    let extra = format!("/Vendor [{}]", "1 ".repeat(2_000_001));
    pdf_with_third_page_notes(&source, list, &extra);
    let original = fs::read(&source).unwrap();
    assert_eq!(
        PilotEdit::read_annotations(&source).unwrap_err().code,
        "too-large"
    );

    let revision = engine::file_revision(&source).unwrap();
    let store = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join("unreadable");
    let store = Store::open(&store).unwrap();
    let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
    let page = PageBox {
        view_box: [0., 0., 300., 200.],
        rotation: 0,
        user_unit: 1.,
    };
    // What a reader finds once the list is empty.
    let marks = |path: &Path| {
        let mut bytes = fs::read(path).unwrap();
        assert!(bytes.starts_with(&original), "the file's own bytes stay");
        let mut parts = bytes.windows(list.len());
        let at = parts.position(|part| part == list.as_bytes()).unwrap();
        bytes[at..at + list.len()].fill(b' ');
        let readable = root.join("unreadable-checked.pdf");
        fs::write(&readable, bytes).unwrap();
        let read = PilotEdit::read_annotations(&readable).unwrap();
        read.iter().map(|mark| mark.page_index).collect::<Vec<_>>()
    };

    edits.highlight(0, page, &[INK_QUAD]).unwrap();
    assert!(!edits.needs_import_for_save());
    // A crash before the Save: the recovered mark waits for the read until that has failed.
    let permit = Arc::new(());
    let directory = edits
        .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
        .unwrap()
        .unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(&store, &directory).unwrap();
    let (mut edits, _) =
        PilotEdit::recover(source.clone(), &store, directory, "tab", |_| Some(page)).unwrap();
    assert!(edits.needs_import_for_save());
    edits.go_on_without_read();
    assert!(!edits.needs_import_for_save());
    edits.save(None, &revision, &[page; 3]).unwrap();
    assert!(!edits.dirty());
    assert_eq!(marks(&source), [0]);
    edits.highlight(1, page, &[INK_QUAD]).unwrap();
    assert!(!edits.needs_import_for_save());
    let copy = root.join("unreadable copy.pdf");
    edits.save(Some(&copy), &revision, &[page; 3]).unwrap();
    assert_eq!(marks(&copy), [0, 1]);
    assert_eq!(marks(&source), [0]);

    // A change of what a file holds waits for the read.
    let saved = edits.live().next().unwrap().identity.id.clone();
    edits
        .update(
            &saved,
            [("contents".into(), "Later".into())].into_iter().collect(),
        )
        .unwrap();
    assert!(edits.needs_import_for_save());
}

/// One session edits, saves, undoes, saves as a copy and saves again. Each Save must reach the file, on every
/// kind of volume the documents' folder can be on, and leave nothing beside it. Someone else holds each
/// version of the file open, as a second window or another program does.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn saves_of_one_session_follow_each_other_on_this_volume() {
    let mut check = check("one-session", 6);
    let folder = check.source.parent().unwrap().to_owned();
    let copy = check.source.with_file_name("one-session copy.pdf");
    let (mut failed, mut held, mut wanted) = (Vec::new(), Vec::new(), Vec::new());
    for step in [
        "first",
        "second",
        "third",
        "undo",
        "save as",
        "after save as",
    ] {
        let on_copy = step.ends_with("save as");
        let target = if on_copy { &copy } else { &check.source }.clone();
        if step == "undo" {
            assert!(check.edits.undo());
            wanted.pop();
        } else {
            highlight(&mut check, wanted.len() as u32);
            wanted.push(wanted.len() as u32);
        }
        held.extend(fs::File::open(&target));
        let pages = boxes(&check);
        let to = (step == "save as").then_some(copy.as_path());
        let saved = check.edits.save(to, &check.revision, &pages);
        let answer = match &saved {
            Ok(saved) => format!("{saved:?}"),
            Err(error) => format!("REFUSED [{}] {}", error.code, error.message),
        };
        let found = target.exists().then(|| highlighted(&target));
        let mut beside: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !["one-session.pdf", "one-session copy.pdf"].contains(&name.as_str()))
            .collect();
        beside.sort();
        println!("VOLUME SAVE {step}: {answer}, marks {found:?}, beside {beside:?}");
        if saved.is_err() || found.as_ref() != Some(&wanted) {
            failed.push(step);
        }
        if saved.is_ok() {
            reread(&mut check);
        }
    }
    drop((check, held));
    let mut left: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    println!("VOLUME SAVE after the session: {left:?}, refused {failed:?}");
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(left, ["one-session copy.pdf", "one-session.pdf"]);
}

/// A draft as the released Electron app leaves it, saved here into the real file: what the reader changed or
/// removed there is changed or gone, and every other part is as the file had it.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_draft_of_the_predecessor_saves_only_the_parts_changed_there() {
    use crate::{
        history::metadata::{LabelRange, Opening},
        store::directory::{DocumentDirectory, Init, Name},
    };
    use serde_json::{Value, json};
    let range = |start_page, style: &str, prefix: &str| LabelRange {
        start_page,
        style: Some(style.into()),
        prefix: prefix.into(),
        start_number: 1,
    };
    let read = |path: &Path| super::metadata::read(path, 3).unwrap();
    for case in [
        "highlight-only",
        "bookmark-renamed",
        "bookmarks-removed",
        "labels-changed",
        "labels-removed",
        "opening-changed",
        "opening-removed",
    ] {
        let check = check_pdf(&format!("predecessor-{case}"), linked_book);
        let book = read(&check.source);
        let mut expected = book.clone();
        let mut metadata = json!({});
        match case {
            "highlight-only" => {}
            "bookmark-renamed" | "bookmarks-removed" => {
                let mut items = Vec::new();
                if case == "bookmark-renamed" {
                    items.clone_from(book.bookmarks.as_ref().unwrap());
                    items[0]["items"][0]["title"] = json!("Renamed");
                }
                metadata["bookmarks"] = json!({"revision": 2, "dirty": true, "items": items});
                expected.bookmarks = Some(items);
            }
            "labels-changed" | "labels-removed" => {
                let labels = if case == "labels-changed" {
                    vec![range(1, "r", ""), range(2, "D", "A-")]
                } else {
                    vec![range(1, "D", "")]
                };
                metadata["pageLabels"] = json!({"revision": 2, "dirty": true, "ranges": labels});
                expected.labels = Some(labels);
            }
            _ => {
                let page = (case == "opening-changed").then_some(3_u32);
                metadata["openingPage"] = json!({"revision": 2, "dirty": true, "page": page});
                expected.opening = Some(Opening(page.map(|page| page - 1)));
            }
        }

        let store = check.edits.document.store.clone().unwrap();
        let (source, pages) = (check.source.clone(), boxes(&check));
        drop(check);
        let mut directory = DocumentDirectory::create(
            &store,
            Name::File("book.pdf"),
            None,
            Init::Destination(&source),
        )
        .unwrap();
        // The predecessor's own capture, reduced to its highlight and bound to this document.
        let mut record: Value =
            serde_json::from_str(include_str!("recovery/electron.json")).unwrap();
        let envelope = &mut record["annotationRecovery"];
        envelope["workingCopyRef"] = json!(directory.path("document.pdf"));
        envelope["workingByteRevision"] = json!("1");
        let payload = &mut envelope["payload"];
        payload["annotationReadRevision"] = json!("1");
        payload["metadata"] = metadata;
        payload["drafts"] = json!([]);
        payload["entities"]
            .as_array_mut()
            .unwrap()
            .retain(|entity| entity["identity"]["id"] == "new-mark");
        payload["changedFields"]
            .as_object_mut()
            .unwrap()
            .retain(|id, _| id == "new-mark");
        directory
            .set_drafts(None, Some(record), Default::default())
            .unwrap();
        let id = directory.id().to_owned();
        drop(directory);

        let directory = DocumentDirectory::open(&store, &id).unwrap();
        let (mut edits, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", |page| {
            pages.get(page as usize).copied()
        })
        .unwrap();
        let revision = engine::file_revision(&source).unwrap();
        edits
            .import(PilotEdit::read_annotations(&source).unwrap(), &revision)
            .unwrap();
        edits.import_metadata(book);
        edits.save(None, &revision, &pages).unwrap();
        let saved = read(&source);
        assert_eq!(saved.labels, expected.labels, "{case}");
        assert_eq!(saved.opening, expected.opening, "{case}");
        let (saved, expected) = (saved.bookmarks.unwrap(), expected.bookmarks.unwrap());
        assert_eq!(cr2_outline_titles(&saved), cr2_outline_titles(&expected));
        assert_eq!(saved.len(), expected.len(), "{case}");
        for (saved, expected) in saved.iter().zip(&expected) {
            assert_eq!(saved["pageIndex"], expected["pageIndex"], "{case}");
            let nested = |entry: &Value| entry["items"][0]["pageIndex"].clone();
            assert_eq!(nested(saved), nested(expected), "{case}");
        }
        assert_eq!(highlighted(&source), [0], "{case}");
    }
}

/// Another program's change of `path` that keeps the size, the time and the file id.
fn change_unseen(path: &Path) -> Vec<u8> {
    use std::io::Write;
    let fact = crate::store::witness::path_fact(path).unwrap();
    let mut bytes = fs::read(path).unwrap();
    let at = bytes
        .windows(11)
        .position(|part| part == b"Page number")
        .unwrap();
    bytes[at] = b'p';
    let mut file = fs::File::options().write(true).open(path).unwrap();
    let modified = file.metadata().unwrap().modified().unwrap();
    file.write_all(&bytes).unwrap();
    file.set_modified(modified).unwrap();
    drop(file);
    assert_eq!(crate::store::witness::path_fact(path).unwrap(), fact);
    bytes
}

/// A step compares the file's bytes, not its date, before it takes the file for the document's own.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_step_refuses_a_file_changed_under_the_same_metadata() {
    use crate::history::ledger::Direction;
    for (saved, cloned) in [(true, true), (true, false), (false, true), (false, false)] {
        crate::store::fsio::NO_CLONE.set(!cloned);
        let case = format!("across-unseen-{saved}-{cloned}");
        let mut check = check(&case, 3);
        run(&mut check, PageOp::Delete { pages: vec![1] }).unwrap();
        reread(&mut check);
        if saved {
            save(&mut check);
        }
        // The same bytes let the step through.
        undo(&mut check);
        redo(&mut check);
        let found = change_unseen(&check.source);
        for _ in 0..2 {
            let error = check.edits.step(Direction::Undo, false).unwrap_err();
            assert_eq!(error.code, "file-changed", "{case}");
        }
        crate::store::fsio::NO_CLONE.set(false);
        assert!(check.edits.can_undo(), "{case}");
        assert_eq!(numbers(&current(&check)), ["1", "3"], "{case}");
        assert_eq!(fs::read(&check.source).unwrap(), found, "{case}");
    }
}

/// Where the disk shares no blocks, the Save makes the copy of the opened version Undo needs. When the
/// file changed unseen before that, Save refuses, keeps the other version and the reader's own changes.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_save_never_keeps_another_programs_version_as_the_opened_one() {
    for ocr in [false, true] {
        for changed in [false, true] {
            crate::store::fsio::NO_CLONE.set(true);
            let case = format!("across-original-{ocr}-{changed}");
            let mut check = check(&case, 3);
            if ocr {
                let basis = check.edits.ocr_basis().unwrap();
                let candidate = check.source.with_file_name(format!("{case}-ocr.pdf"));
                numbered(&candidate, 2);
                let adopted = check
                    .edits
                    .adopt_ocr(
                        &basis,
                        &check.revision,
                        &candidate,
                        &Default::default(),
                        &|| false,
                    )
                    .unwrap();
                check.edits.ocr_adopted(adopted);
            } else {
                run(&mut check, PageOp::Delete { pages: vec![2] }).unwrap();
            }
            reread(&mut check);
            if changed {
                // The bytes tell the other version under the same numbers, so Save leaves it alone.
                let foreign = change_unseen(&check.source);
                let pages = boxes(&check);
                let error = check.edits.save(None, &check.revision, &pages).unwrap_err();
                crate::store::fsio::NO_CLONE.set(false);
                assert_eq!(error.code, "conflict", "{case}");
                assert_eq!(fs::read(&check.source).unwrap(), foreign, "{case}");
                assert!(check.edits.dirty(), "{case}");
                assert_eq!(numbers(&current(&check)), ["1", "2"], "{case}");
                continue;
            }
            save(&mut check);
            crate::store::fsio::NO_CLONE.set(false);
            undo(&mut check);
            assert_eq!(fs::read(current(&check)).unwrap(), check.original, "{case}");
        }
    }
}

/// Without a private copy of the opened version, another program revises the file while the app is away.
/// The sizes of the pages stay, so only what a page paints tells whether it is the one with the note.
#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn recovered_edits_show_only_on_the_page_they_were_made_on() {
    use super::{NoteDraft, Unrecovered, recovery};
    use crate::store::directory::DocumentDirectory;
    /// The pages another program left, and whether the edits still show.
    type Revision<'a> = (&'a [usize], bool);
    // Pages begin alike, as scans do. `own` gives each place a size of its own.
    let book = |order: &[usize], own: bool| {
        let mut objects = vec![
            "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
            format!(
                "<</Type/Pages/Kids[{}]/Count {}>>",
                (0..order.len())
                    .map(|index| format!("{} 0 R ", index * 2 + 3))
                    .collect::<String>(),
                order.len()
            ),
        ];
        for (index, page) in order.iter().enumerate() {
            let height = 792 + if own { index } else { 0 };
            objects.push(format!(
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 {height}]/Contents {} 0 R>>",
                index * 2 + 4
            ));
            let paint = format!("{}{page} 0 0 rg 10 10 50 50 re f", " ".repeat(4096));
            objects.push(format!(
                "<</Length {}>>\nstream\n{paint}\nendstream",
                paint.len()
            ));
        }
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for (index, body) in objects.iter().enumerate() {
            table += &format!("{:010} 00000 n \n", bytes.len());
            bytes.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
        }
        let start = bytes.len();
        table += &format!(
            "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n",
            objects.len() + 1
        );
        bytes.extend_from_slice(table.as_bytes());
        bytes
    };
    let cases: [(&[usize], bool, u32, &[Revision]); 3] = [
        // The only page of a file has a size no other page has.
        (&[0], false, 0, &[(&[1], false)]),
        (
            &[0, 1, 2],
            true,
            1,
            &[(&[0, 7, 2], false), (&[0, 1, 7], true)],
        ),
        (
            &[0, 1, 2],
            false,
            1,
            &[
                (&[0, 7, 2], false),
                (&[1, 0, 2], false),
                // Two pages look alike now: which of them has the note's place is not known.
                (&[0, 1, 1], false),
                (&[0, 1, 7], true),
            ],
        ),
    ];
    // With an ordinary draft alone, and with one more note drawn during a Save that is cut.
    for ((opened, own, note_on, revisions), is_cut) in cases
        .into_iter()
        .flat_map(|case| [(case, false), (case, true)])
    {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("book.pdf");
        fs::write(&source, book(opened, own)).unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        let revision = engine::file_revision(&source).unwrap();
        edits.import(vec![], &revision).unwrap();
        let page = recovery::pages(&source)(note_on).unwrap();
        let mut note = NoteDraft::sticky(note_on, page, [80., 700.], "#ffd400").unwrap();
        note.text = "On its page".into();
        edits.accept_sticky(note).unwrap();
        let permit = Arc::new(());
        crate::store::fsio::NO_CLONE.set(true);
        edits
            .clone()
            .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
            .unwrap();
        edits.keep_copy_with(
            &mut Default::default(),
            |_, _| false,
            recovery::pages(&source),
        );
        crate::store::fsio::NO_CLONE.set(false);
        if is_cut {
            super::tests::draw_during_a_save(&edits, note_on, page);
        }
        let count = if is_cut { 2 } else { 1 };
        let id = edits.directory_id().unwrap();
        drop(edits);
        let later = |seconds| {
            let time = std::time::SystemTime::now() + std::time::Duration::from_secs(seconds);
            let file = fs::File::options().write(true).open(&source).unwrap();
            file.set_modified(time).unwrap();
        };
        let recover = || {
            let directory = DocumentDirectory::open(&store, &id).unwrap();
            let snapshot = directory.snapshot();
            assert!(snapshot.current.is_none() && snapshot.opened_marks().is_some());
            PilotEdit::recover(
                source.clone(),
                &store,
                directory,
                "tab",
                recovery::pages(&source),
            )
            .map(|(edits, _)| {
                assert!(edits.pending().all(|note| note.page_index == note_on));
                (edits.pending().count(), edits.changed_since_crash())
            })
        };
        for (revised, shown) in revisions {
            fs::write(&source, book(revised, own)).unwrap();
            later(60);
            let expected = if *shown {
                Ok((count, true))
            } else {
                Err(Unrecovered::OtherPages)
            };
            // The second start says the same.
            for _ in 0..2 {
                assert_eq!(
                    recover(),
                    expected,
                    "{opened:?} -> {revised:?}, own size {own}, cut {is_cut}"
                );
            }
        }
        // The kept draft returns with the opened bytes, whatever their time.
        fs::write(&source, book(opened, own)).unwrap();
        later(120);
        assert_eq!(
            recover(),
            Ok((count, false)),
            "{opened:?}, own size {own}, cut {is_cut}"
        );
    }
}

/// A06.03: the engine of an extraction is one of the supervisor's jobs, so Quit and Cancel reach it.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn an_extraction_waits_its_turn_and_a_stop_leaves_no_file() {
    use crate::jobs::{self, Stop};
    let check = check("extract-supervised", 3);
    let chosen = check.source.with_file_name("extract-supervised-out.pdf");
    let supervisor = jobs::app().unwrap();
    // A quitting supervisor admits nothing: an extraction outside it would still write.
    assert!(supervisor.stop_all(false, std::time::Instant::now()));
    let extract = || {
        let source = output_source(&check);
        let copy = source.choose_copy(
            std::time::SystemTime::now(),
            chosen.clone(),
            &Default::default(),
        )?;
        source.extract(
            vec![0],
            crate::output::ExtractOptions::default(),
            copy,
            &Default::default(),
            &Stop::default(),
        )
    };
    assert_eq!(extract().unwrap_err().code, "shutting-down");
    assert!(!chosen.exists());
    supervisor.reopen();
    extract().unwrap();
    assert_eq!(engine::read_page_sizes(&chosen).unwrap().page_count, 1);
    assert_eq!(supervisor.running(), 0);
}

/// An extraction over a file that another program changed meanwhile keeps that file, and says so to the end.
#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn an_extraction_that_left_another_file_behind_is_uncertain() {
    let check = check("extract-uncertain", 3);
    let folder = check.source.parent().unwrap().join("extract-uncertain-out");
    fs::create_dir_all(&folder).unwrap();
    for (is_kept, named) in [(true, "kept (original).pdf"), (false, "hidden.pdf")] {
        let chosen = folder.join(if is_kept { "kept.pdf" } else { "hidden.pdf" });
        fs::write(&chosen, b"old-bytes").unwrap();
        let source = output_source(&check);
        let copy = source
            .choose_copy(std::time::SystemTime::now(), chosen, &Default::default())
            .unwrap();
        crate::output::pdf_copy::disturb_next_write(&folder, is_kept);
        let error = source
            .extract(
                vec![0],
                crate::output::ExtractOptions::default(),
                copy,
                &Default::default(),
                &Default::default(),
            )
            .unwrap_err();
        crate::store::drill::testing::clear();
        let uncertain = engine::UserReason::PublicationUncertain;
        assert_eq!(
            (&*error.code, error.user_reason),
            ("destination", Some(uncertain))
        );
        assert!(error.message.contains(named), "{}", error.message);
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn mirrored_crop_writes_visual_gutters_and_undo_restores_the_sheets() {
    let mut check = check("crop-mixed-turns", 4);
    for i in 1..4 {
        run(
            &mut check,
            PageOp::Rotate {
                pages: vec![i],
                angle: (i * 90) as u16,
            },
        )
        .unwrap();
        reread(&mut check);
    }
    let before = boxes(&check);
    run(
        &mut check,
        PageOp::Crop {
            pages: vec![0, 1, 2, 3],
            margins: Margins {
                top: 15.,
                right: 10.,
                bottom: 25.,
                left: 60.,
            },
            mirror_from: Some(0),
        },
    )
    .unwrap();
    reread(&mut check);
    let cropped = boxes(&check);
    // Left, bottom, right, top in PDF space. The displayed gutter alternates sides.
    assert_eq!(cropped[0].view_box, [60., 25., 290., 185.]);
    assert_eq!(cropped[1].view_box, [15., 10., 275., 140.]);
    assert_eq!(cropped[2].view_box, [10., 15., 240., 175.]);
    assert_eq!(cropped[3].view_box, [25., 60., 285., 190.]);
    undo(&mut check);
    assert_eq!(boxes(&check), before);
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn page_changes_keep_the_note_highlight_bookmark_and_link_on_the_same_sheet() {
    for (name, op, target) in [
        (
            "blank",
            PageOp::Blank {
                after: 1,
                whiteboard: false,
            },
            3,
        ),
        ("delete", PageOp::Delete { pages: vec![1] }, 1),
        (
            "move",
            PageOp::Move {
                pages: vec![2],
                insert_at: 1,
            },
            1,
        ),
        (
            "rotate",
            PageOp::Rotate {
                pages: vec![2],
                angle: 90,
            },
            2,
        ),
        (
            "crop",
            PageOp::Crop {
                pages: vec![0, 1, 2],
                margins: Margins {
                    top: 5.,
                    bottom: 10.,
                    left: 20.,
                    right: 5.,
                },
                mirror_from: Some(0),
            },
            2,
        ),
    ] {
        let mut check = check_pdf(&format!("identity-{name}"), linked_book);
        reread(&mut check);
        let mut note =
            super::NoteDraft::sticky(2, boxes(&check)[2], [100., 130.], "#ffd400").unwrap();
        note.text = "Third sheet".into();
        check.edits.accept_sticky(note).unwrap();
        highlight(&mut check, 2);
        run(&mut check, op).unwrap();
        let path = current(&check);
        assert_eq!(numbers(&path)[target], "3", "{name}");
        let read = catalog(&path);
        assert_eq!(read["bookmarks"][0]["pageIndex"], target, "{name}");
        assert_eq!(read["openingPageIndex"], target, "{name}");
        assert_eq!(highlighted(&path), [target as u32], "{name}");
        let marks = PilotEdit::read_annotations(&path).unwrap();
        let notes: Vec<_> = marks
            .iter()
            .filter(|mark| {
                mark.fields
                    .get("contents")
                    .is_some_and(|text| text == "Third sheet")
            })
            .map(|mark| mark.page_index)
            .collect();
        assert_eq!(notes, [target as u32], "{name}");
        let parsed = qpdf_pages_and_objects(&path);
        let objects = &parsed["objects"];
        let resolve = |value: &serde_json::Value| {
            value
                .as_str()
                .map_or_else(|| value.clone(), |key| objects[key].clone())
        };
        let first = resolve(&parsed["pages"][0]["object"]);
        let link = resolve(&resolve(&first["/Annots"])[0]);
        assert_eq!(link["/Subtype"], "/Link", "{name}");
        assert_eq!(
            resolve(&link["/Dest"])[0],
            parsed["pages"][target]["object"],
            "{name}"
        );
        assert!(check.edits.undo());
        assert_eq!(fs::read(current(&check)).unwrap(), check.original, "{name}");
        let pending: Vec<_> = check.edits.overlays().map(|mark| mark.page_index).collect();
        assert_eq!(pending, [2, 2], "{name}");
        assert!(check.edits.live().any(|mark| {
            mark.fields
                .get("contents")
                .is_some_and(|text| text == "Third sheet")
        }));
        assert_eq!(
            check.edits.metadata().bookmarks.as_ref().unwrap()[0]["pageIndex"],
            2
        );
    }
}

/// Use the same full annotation read as the workspace, including reply locks.
fn read_thread(edits: &mut PilotEdit, source: &Path, page: PageBox) {
    let (entities, locks, inventory, metadata) = super::kinds::read_inventory(
        source,
        1,
        1,
        &crate::jobs::Stop::default(),
        super::MAX_ANNOTATION_RECORDS,
    )
    .unwrap();
    edits.set_locked_reply_refs(locks);
    edits
        .import_with_pages(entities, &engine::file_revision(source).unwrap(), &[page])
        .unwrap();
    edits.import_metadata(metadata);
    edits.set_inventory(inventory);
}

fn thread_pdf(source: &Path, replies: &str, extra: Option<&str>) {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [5 0 R {replies}] >>"
        ),
        "<< /Length 0 >>\nstream\nendstream".into(),
        "<< /Type /Annot /Subtype /Text /Rect [40 40 60 60] /NM (A) /Contents (parent) >>".into(),
    ];
    if let Some(extra) = extra {
        objects.push(extra.into());
    }
    write_pdf(source, objects);
}

fn add_sticky(edits: &mut PilotEdit, page: PageBox, x: f64, text: &str) {
    let mut note = super::NoteDraft::sticky(0, page, [x, 400.], "#ffd400").unwrap();
    note.text = text.into();
    edits.accept_sticky(note).unwrap();
}

fn restart_with_thread(edits: PilotEdit, source: &Path, store: &Store, page: PageBox) -> PilotEdit {
    let permit = Arc::new(());
    let revision = engine::file_revision(source).unwrap();
    let id = edits
        .store_drafts(&revision, &Default::default(), &Arc::downgrade(&permit))
        .unwrap()
        .unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(store, &id).unwrap();
    let (mut recovered, _) =
        PilotEdit::recover(source.to_owned(), store, directory, "tab", |_| Some(page)).unwrap();
    read_thread(&mut recovered, source, page);
    recovered
}

const THREAD_PAGE: PageBox = PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn inline_reply_allows_saving_an_unrelated_undo_or_recovered_deletion() {
    let inline =
        "<< /Type /Annot /Subtype /Text /Rect [80 80 100 100] /IRT 5 0 R /Contents (reply) >>";
    for (recover, save_as) in [(false, false), (false, true), (true, false), (true, true)] {
        let name = format!("inline-{recover}-{save_as}");
        let source =
            PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap()).join(format!("{name}.pdf"));
        let store =
            Store::open(&PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join(name))
                .unwrap();
        if recover {
            thread_pdf(
                &source,
                &format!("{inline} 6 0 R"),
                Some(
                    "<< /Type /Annot /Subtype /Text /Rect [140 140 160 160] /NM (B) /Contents (B) >>",
                ),
            );
        } else {
            thread_pdf(&source, inline, None);
        }
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        read_thread(&mut edits, &source, THREAD_PAGE);
        if recover {
            assert!(
                edits
                    .change_selection([("B", super::AnnotationEdit::Delete)])
                    .unwrap()
            );
        } else {
            add_sticky(&mut edits, THREAD_PAGE, 140., "B");
            edits
                .save(
                    None,
                    &engine::file_revision(&source).unwrap(),
                    &[THREAD_PAGE],
                )
                .unwrap();
            read_thread(&mut edits, &source, THREAD_PAGE);
            assert!(edits.undo());
        }
        add_sticky(&mut edits, THREAD_PAGE, 240., "C");
        if recover {
            edits = restart_with_thread(edits, &source, &store, THREAD_PAGE);
        }
        let copy = source.with_extension("copy.pdf");
        let dest = save_as.then_some(copy.as_path());
        let original = fs::read(&source).unwrap();
        edits
            .save(
                dest,
                &engine::file_revision(&source).unwrap(),
                &[THREAD_PAGE],
            )
            .unwrap();
        assert!(!edits.dirty());
        if save_as {
            assert_eq!(fs::read(&source).unwrap(), original);
        }
        let output = dest.unwrap_or(&source);
        let (saved, locks, inventory) =
            super::kinds::read_with_inventory(output, 1, &crate::jobs::Stop::default()).unwrap();
        assert!(inventory.complete);
        assert_eq!(saved.len(), 2);
        assert!(saved.iter().any(|e| e.fields["contents"] == "C"));
        let parent = saved
            .iter()
            .find(|e| e.fields["contents"] == "parent")
            .unwrap();
        assert!(locks.contains("5 0 R"));
        assert_eq!(parent.identity.id, "A");
        assert!(edits.check_delete("A").is_err());
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn locked_reply_recovery_keeps_the_thread_and_saves_the_new_note() {
    for save_as in [false, true] {
        let name = format!("locked-{save_as}");
        let source =
            PathBuf::from(env::var_os("EVB_PAGES_CHECK_DIR").unwrap()).join(format!("{name}.pdf"));
        let store =
            Store::open(&PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap()).join(name))
                .unwrap();
        thread_pdf(
            &source,
            "6 0 R",
            Some(
                "<< /Type /Annot /Subtype /Text /Rect [80 80 100 100] /IRT 5 0 R /F 128 /NM (R) /Contents (locked reply) >>",
            ),
        );
        let mut edits = PilotEdit::new(source.clone(), Some(store.clone()));
        // 0.2.0 imported these notes without the reply lock.
        let revision = engine::file_revision(&source).unwrap();
        edits
            .import_with_pages(
                PilotEdit::read_annotations(&source).unwrap(),
                &revision,
                &[THREAD_PAGE],
            )
            .unwrap();
        assert!(
            edits
                .change_selection([("A", super::AnnotationEdit::Delete)])
                .unwrap()
        );
        add_sticky(&mut edits, THREAD_PAGE, 240., "C");
        let mut recovered = restart_with_thread(edits, &source, &store, THREAD_PAGE);
        assert!(recovered.get("A").is_some());
        assert!(recovered.check_delete("A").is_err());
        assert!(recovered.removed().next().is_none());
        // A second crash must not put the forbidden deletion back into the draft.
        recovered = restart_with_thread(recovered, &source, &store, THREAD_PAGE);
        let original = fs::read(&source).unwrap();
        let copy = source.with_extension("copy.pdf");
        let dest = save_as.then_some(copy.as_path());
        recovered.save(dest, &revision, &[THREAD_PAGE]).unwrap();
        assert!(!recovered.dirty());
        if save_as {
            assert_eq!(fs::read(&source).unwrap(), original);
        }
        let output = dest.unwrap_or(&source);
        let (saved, locks, _) =
            super::kinds::read_with_inventory(output, 1, &crate::jobs::Stop::default()).unwrap();
        assert_eq!(saved.len(), 2);
        assert!(saved.iter().any(|e| e.fields["contents"] == "C"));
        let parent = saved
            .iter()
            .find(|e| e.fields["contents"] == "parent")
            .unwrap();
        assert_eq!(parent.fields["replies"][0]["contents"], "locked reply");
        assert!(locks.contains("5 0 R"));
    }
}

fn reopen_note_drafts(check: &mut Check, pages: &[PageBox]) {
    let store = check.edits.document.store.clone().unwrap();
    let id = check.edits.directory_id().unwrap();
    let directory = crate::store::directory::DocumentDirectory::open(&store, &id).unwrap();
    let (recovered, notes) =
        PilotEdit::recover(check.source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
    assert!(notes.is_empty());
    check.edits = recovered;
    check.revision = engine::file_revision(&check.source).unwrap();
}

fn same_page_notes(case: &str, name: &str) -> Check {
    check_pdf(case, |path| {
        write_pdf(path, vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R 5 0 R 6 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Text /Rect [30 20 50 40] /NM (N) /C [1 1 0] /Contents (first) >>".into(),
            format!("<< /Type /Annot /Subtype /Text /Rect [90 80 110 100] /NM ({name}) /C [1 1 0] /Contents (second) >>"),
            "<< /Type /Annot /Subtype /Text /Rect [120 80 140 100] /NM (reply) /IRT 5 0 R /RT /R /Contents (answer) >>".into(),
        ]);
    })
}

#[test]
#[ignore = "requires evb-engine, pdftoppm and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_and_original_label_paint_cross_a_failed_save() {
    use crate::store::{directory::DocumentDirectory, drill::testing};

    for (point, landed) in [
        ("manifest-temp-written", false),
        ("atomic-directory-sync", true),
    ] {
        let mut doc = check_pdf(&format!("joined-undo-{point}"), |path| {
            let ink = "0 0 1 rg 10 10 30 20 re f";
            write_pdf(path, vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R 5 0 R 6 0 R 7 0 R] >>".into(),
                "<< /Type /Annot /Subtype /Text /Rect [30 20 50 40] /NM (N) /Contents (first) >>".into(),
                "<< /Type /Annot /Subtype /Text /Rect [90 80 110 100] /NM (N) /Contents (second) >>".into(),
                "<< /Type /Annot /Subtype /Text /Rect [120 80 140 100] /NM (reply) /IRT 5 0 R /RT /R /Contents (answer) >>".into(),
                "<< /Type /Annot /Subtype /FreeText /P 3 0 R /NM (foreign) /Contents <FEFF4E2D> /Rect [20 100 180 140] /DA (/Helv 16 Tf 0 g) /AP << /N 8 0 R >> >>".into(),
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 160 40] /Resources << >> /Length {} >>\nstream\n{ink}\nendstream", ink.len()),
            ]);
        });
        let original = inline_label_ink(&doc.source);
        assert!(original.windows(3).any(|rgb| rgb == [0, 0, 255]));
        let pages = boxes(&doc);
        let label = doc.edits.get("foreign").unwrap();
        assert!(label.fields.contains_key("recoveryData"));
        let mut draft = super::NoteDraft::editing(label).unwrap();
        draft.text = "Latin".into();
        doc.edits
            .accept_note(doc.edits.prepare_note(draft, pages[0])().unwrap())
            .unwrap();
        doc.edits.remove("N").unwrap();
        doc.edits.save(None, &doc.revision, &pages).unwrap();
        assert!(inline_label_ink(&doc.source) != original, "{point}");
        let published = fs::read(&doc.source).unwrap();
        doc.revision = engine::file_revision(&doc.source).unwrap();
        assert!(doc.edits.undo()); // Restore the namesake, not the surviving reply's parent.
        assert!(doc.edits.undo()); // Restore the foreign paint, not a rendering of its text.
        store_drafts(&doc);

        let source = doc.source.clone();
        let root = doc.edits.document.store.as_ref().unwrap().root().to_owned();
        let id = doc.edits.directory_id().unwrap();
        let expected_id = doc.edits.document.hold().as_ref().unwrap().snapshot().next;
        let ticket = doc
            .edits
            .begin_save(None, &doc.revision, pages.clone(), false)
            .unwrap();
        // Earlier atomic writes are drafts, not the revision's commit point. Arm the cut only
        // for the manifest written by this mutation, on the two sides of its rename.
        testing::on("s2-revision-written", move || {
            testing::on("commit", move || {
                testing::on(point, move || std::panic::resume_unwind(Box::new(point)));
                Ok(())
            });
            Ok(())
        });
        let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
        testing::clear();
        let reached = cut.err().and_then(|e| e.downcast::<&str>().ok());
        assert_eq!(reached.as_deref(), Some(&point));
        drop(doc);
        assert!(
            fs::read(&source).unwrap() == published,
            "{point}: Save published too early"
        );

        let store = Store::open(&root).unwrap();
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert_eq!(
            directory.snapshot().current.as_ref().unwrap().id == expected_id,
            landed,
            "{point}: wrong side of the manifest replacement"
        );
        let (mut edits, open) = PilotEdit::recover(source.clone(), &store, directory, "tab", |i| {
            pages.get(i as usize).copied()
        })
        .unwrap();
        assert!(open.is_empty());
        let path = edits
            .working()
            .map_or_else(|| source.clone(), |lease| lease.path.clone());
        let revision = engine::file_revision(&path).unwrap();
        edits
            .import_with_pages(
                PilotEdit::read_annotations(&path).unwrap(),
                &revision,
                &pages,
            )
            .unwrap();
        assert_eq!(edits.live().count(), 3, "{point}");
        edits.save(None, &revision, &pages).unwrap();

        let saved = PilotEdit::read_annotations(&source).unwrap();
        assert_eq!(saved.len(), 3, "{point}");
        let first = saved
            .iter()
            .find(|e| e.fields.get("contents").is_some_and(|v| v == "first"))
            .unwrap();
        let second = saved
            .iter()
            .find(|e| e.identity.pdf_ref.as_deref() == Some("5 0 R"))
            .unwrap();
        let label = saved.iter().find(|e| e.identity.id == "foreign").unwrap();
        assert!(first.identity.pdf_ref.is_some());
        assert_ne!(first.identity.pdf_ref, second.identity.pdf_ref);
        assert!(
            first
                .fields
                .get("replies")
                .and_then(|v| v.as_array())
                .is_none_or(Vec::is_empty)
        );
        assert_eq!(second.fields["contents"], "second");
        assert_eq!(second.fields["replies"].as_array().unwrap().len(), 1);
        assert_eq!(second.fields["replies"][0]["contents"], "answer");
        assert_eq!(label.fields["text"], "中");
        assert!(
            inline_label_ink(&source) == original,
            "{point}: original paint lost"
        );
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_on_one_page_keep_the_reply_and_bindings() {
    for (name, case) in [("N", "same-page"), ("evb-note:N", "legacy-page")] {
        let mut check = same_page_notes(case, name);
        let pages = boxes(&check);
        let before = PilotEdit::read_annotations(&check.source).unwrap();
        assert_eq!(before.len(), 2);
        check.edits.remove("N").unwrap();
        check.edits.save(None, &check.revision, &pages).unwrap();
        check.revision = engine::file_revision(&check.source).unwrap();
        assert!(check.edits.undo());
        store_drafts(&check);
        reopen_note_drafts(&mut check, &pages);
        reread(&mut check);
        assert_eq!(check.edits.live().count(), 2);
        check.edits.save(None, &check.revision, &pages).unwrap();
        let first_ref = check
            .edits
            .get("N")
            .unwrap()
            .identity
            .pdf_ref
            .clone()
            .unwrap();
        assert_ne!(first_ref, "5 0 R");
        reread(&mut check);
        assert_eq!(
            check.edits.get("N").unwrap().identity.pdf_ref.as_ref(),
            Some(&first_ref)
        );
        let saved = PilotEdit::read_annotations(&check.source).unwrap();
        assert_eq!(saved.len(), 2);
        let first = saved
            .iter()
            .find(|e| e.identity.pdf_ref.as_ref() == Some(&first_ref))
            .unwrap();
        let second = saved
            .iter()
            .find(|e| e.identity.pdf_ref.as_deref() == Some("5 0 R"))
            .unwrap();
        assert_eq!(first.fields["contents"], "first");
        assert_eq!(second.fields["contents"], "second");
        assert_eq!(second.fields["replies"][0]["contents"], "answer");
        for (old, new) in before.iter().zip([first, second]) {
            assert_eq!(old.fields["position"], new.fields["position"]);
        }
        let mut edit = super::NoteDraft::editing(check.edits.get("N").unwrap()).unwrap();
        edit.text = "first again".into();
        check.edits.accept_sticky(edit).unwrap();
        assert_eq!(first.identity.id, "N-1");
        check.revision = engine::file_revision(&check.source).unwrap();
        store_drafts(&check);
        reopen_note_drafts(&mut check, &pages);
        assert!(
            check
                .edits
                .document
                .hold()
                .as_ref()
                .unwrap()
                .snapshot()
                .current
                .is_some()
        );
        reread(&mut check);
        save(&mut check);
        let saved = PilotEdit::read_annotations(&check.source).unwrap();
        assert_eq!(saved.len(), 2);
        assert!(
            saved
                .iter()
                .any(|e| e.identity.pdf_ref.as_ref() == Some(&first_ref)
                    && e.fields["contents"] == "first again")
        );
        assert!(
            saved
                .iter()
                .any(|e| e.identity.pdf_ref.as_deref() == Some("5 0 R")
                    && e.fields["contents"] == "second"
                    && e.fields["replies"][0]["contents"] == "answer")
        );

        let selected = check.edits.get("N").unwrap();
        assert_eq!(selected.fields["contents"], "first again");
        assert_eq!(selected.identity.pdf_ref.as_ref(), Some(&first_ref));
        check.edits.remove("N").unwrap();
        check.revision = engine::file_revision(&check.source).unwrap();
        store_drafts(&check);
        reopen_note_drafts(&mut check, &pages);
        assert!(
            check
                .edits
                .document
                .hold()
                .as_ref()
                .unwrap()
                .snapshot()
                .current
                .is_some()
        );
        reread(&mut check);
        assert_eq!(
            check.edits.removed().collect::<Vec<_>>(),
            [(0, super::compact_reference(&first_ref).unwrap())]
        );
        save(&mut check);
        let saved = PilotEdit::read_annotations(&check.source).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].identity.pdf_ref.as_deref(), Some("5 0 R"));
        assert_eq!(saved[0].fields["contents"], "second");
        assert_eq!(saved[0].fields["replies"][0]["contents"], "answer");
    }
}

fn remove_restored_note_without_restart(save_as: bool) {
    let mut check = same_page_notes(&format!("direct-sticky-{save_as}"), "N");
    let pages = boxes(&check);
    check.edits.remove("N").unwrap();
    check.edits.save(None, &check.revision, &pages).unwrap();
    check.revision = engine::file_revision(&check.source).unwrap();
    assert!(check.edits.undo());
    save(&mut check);
    let saved = PilotEdit::read_annotations(&check.source).unwrap();
    assert_eq!(saved.len(), 2);
    let first = saved.iter().find(|e| e.identity.id == "N-1").unwrap();
    let selected = check.edits.get("N").unwrap();
    assert_eq!(selected.fields["contents"], "first");
    assert_eq!(selected.identity.pdf_ref, first.identity.pdf_ref);
    assert!(first.identity.pdf_ref.is_some());
    assert_ne!(first.identity.pdf_ref.as_deref(), Some("5 0 R"));
    check.edits.remove("N").unwrap();
    check.revision = engine::file_revision(&check.source).unwrap();
    let copy = check.source.with_extension("copy.pdf");
    check
        .edits
        .save(save_as.then_some(copy.as_path()), &check.revision, &pages)
        .unwrap();
    let output = if save_as {
        assert_eq!(PilotEdit::read_annotations(&check.source).unwrap().len(), 2);
        &copy
    } else {
        &check.source
    };
    let saved = PilotEdit::read_annotations(output).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].identity.pdf_ref.as_deref(), Some("5 0 R"));
    assert_eq!(saved[0].fields["contents"], "second");
    assert_eq!(saved[0].fields["replies"][0]["contents"], "answer");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_delete_the_restored_object_without_restart() {
    remove_restored_note_without_restart(false);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_delete_the_restored_object_in_save_as() {
    remove_restored_note_without_restart(true);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_withhold_only_the_unproven_deletion() {
    for proven in [false, true] {
        let mut check = check_pdf(&format!("note-delete-{proven}"), |path| {
            numbered_with_notes(path, 2, None, &[1]);
        });
        if proven {
            run(
                &mut check,
                PageOp::Move {
                    pages: vec![1],
                    insert_at: 0,
                },
            )
            .unwrap();
            assert_eq!(check.edits.get("marker-1").unwrap().page_index, 0);
        } else {
            // What the draft knew before this object was reused on another page.
            let mut old = PilotEdit::read_annotations(&check.source).unwrap();
            old[0].page_index = 0;
            check.edits.import(old, &check.revision).unwrap();
        }
        let pages = boxes(&check);
        check.edits.remove("marker-1").unwrap();
        add_sticky(&mut check.edits, pages[0], 160., "other edit");
        store_drafts(&check);
        reopen_note_drafts(&mut check, &pages);
        let read = PilotEdit::read_annotations(&current(&check)).unwrap();
        let notice = check
            .edits
            .import_with_pages(read, &check.revision, &pages)
            .unwrap();
        assert_eq!(notice.unmatched, !proven);
        assert_eq!(check.edits.removed().count(), usize::from(proven));
        save(&mut check);
        let saved = PilotEdit::read_annotations(&check.source).unwrap();
        assert_eq!(saved.len(), if proven { 1 } else { 2 });
        assert!(saved.iter().any(|e| e.fields["contents"] == "other edit"));
        assert_eq!(
            saved
                .iter()
                .any(|e| e.page_index == 1 && e.fields["contents"] == "Preserve 1"),
            !proven
        );
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_keep_one_new_note_edited_during_save() {
    let mut check = check("one-note-during-save", 1);
    let pages = boxes(&check);
    add_sticky(&mut check.edits, pages[0], 120., "first");
    let ticket = check
        .edits
        .begin_save(None, &check.revision, pages.clone(), false)
        .unwrap();
    let mut edit = super::NoteDraft::editing(check.edits.live().next().unwrap()).unwrap();
    edit.text = "later".into();
    check.edits.accept_sticky(edit).unwrap();
    carry_notes(&ticket.during(), &check.edits, &Default::default());
    check.edits.finish_save(ticket.run()).unwrap();
    let written = PilotEdit::read_annotations(&check.source).unwrap();
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].fields["contents"], "first");
    reopen_note_drafts(&mut check, &pages);
    reread(&mut check);
    assert_eq!(check.edits.live().count(), 1);
    save(&mut check);
    let saved = PilotEdit::read_annotations(&check.source).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].identity.pdf_ref, written[0].identity.pdf_ref);
    assert_eq!(saved[0].fields["contents"], "later");
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn a_recovered_label_saves_beside_the_replacement_with_the_same_pdf_name() {
    for count in [1, 2] {
        let write = |path: &Path, text: &str| {
            let kids = if count == 1 { "3 0 R" } else { "3 0 R 4 0 R" };
            let mut objects = vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                format!("<< /Type /Pages /Kids [{kids}] /Count {count} >>"),
            ];
            for i in 0..count {
                objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [{} 0 R] /Contents {} 0 R >>", 3 + count + 2*i, 4 + count + 2*i));
            }
            for i in 0..count {
                let contents = if i == 0 { text } else { "Other page" };
                objects.push(format!("<< /Type /Annot /Subtype /FreeText /P {} 0 R /NM (N) /Contents ({contents}) /Rect [20 100 180 140] /DA (/Helv 16 Tf 0 g) >>", 3 + i));
                let paint = format!("0 0 0 rg {} 10 20 20 re f", 10 + 50 * i);
                objects.push(format!(
                    "<< /Length {} >>\nstream\n{paint}\nendstream",
                    paint.len()
                ));
            }
            write_pdf(path, objects);
        };
        let mut doc = check_pdf(&format!("replaced-label-{count}"), |path| {
            write(path, "Alpha")
        });
        let pages = boxes(&doc);
        let mut draft = super::NoteDraft::editing(doc.edits.get("N").unwrap()).unwrap();
        draft.text = "Alpha!".into();
        doc.edits
            .accept_note(doc.edits.prepare_note(draft, pages[0])().unwrap())
            .unwrap();
        crate::store::fsio::NO_CLONE.set(true);
        store_drafts(&doc);
        doc.edits.keep_copy_with(
            &mut Default::default(),
            |_, _| false,
            super::recovery::pages(&doc.source),
        );
        crate::store::fsio::NO_CLONE.set(false);
        let replacement = doc.source.with_extension("replacement.pdf");
        write(&replacement, "Beta");
        fs::rename(replacement, &doc.source).unwrap();
        reopen_note_drafts(&mut doc, &pages);
        assert!(doc.edits.changed_since_crash());
        reread(&mut doc);
        if count == 2 {
            let id = doc.edits.pending().next().unwrap().identity.id.clone();
            assert!(doc.edits.recolor(&id, "#ef4444").unwrap());
            assert!(doc.edits.undo() && doc.edits.redo());
            store_drafts(&doc);
            reopen_note_drafts(&mut doc, &pages);
            reread(&mut doc);
        }
        let output = doc.source.with_extension("recovered.pdf");
        let revision = engine::file_revision(&current(&doc)).unwrap();
        doc.edits.save(Some(&output), &revision, &pages).unwrap();
        let saved = PilotEdit::read_annotations(&output).unwrap();
        let mut labels: Vec<_> = saved
            .iter()
            .map(|e| (e.page_index, e.fields["text"].as_str().unwrap()))
            .collect();
        labels.sort_unstable();
        let mut expected = vec![(0, "Alpha!"), (0, "Beta")];
        if count == 2 {
            expected.push((1, "Other page"));
        }
        assert_eq!(labels, expected);
    }
}

fn write_note_pair(path: &Path, exchanged: bool, named: bool) {
    let name = if named { "/NM (A)" } else { "" };
    let a = format!(
        "<< /Type /Annot /Subtype /Text /Rect [40 40 60 60] {name} /C [1 1 0] /Contents (alpha) >>"
    );
    let a = a.as_str();
    let b = "<< /Type /Annot /Subtype /Text /Rect [80 80 100 100] /NM (B) /C [1 1 0] /Contents (beta) >>";
    let (order, fifth, sixth) = if exchanged {
        ("6 0 R 5 0 R", b, a)
    } else {
        ("5 0 R 6 0 R", a, b)
    };
    let paint = "0 0 0 rg 10 10 20 20 re f";
    write_pdf(
        path,
        vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Contents 4 0 R /Annots [{order}] >>"
            ),
            format!("<< /Length {} >>\nstream\n{paint}\nendstream", paint.len()),
            fifth.into(),
            sixth.into(),
        ],
    );
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_never_follow_exchanged_objects_after_an_external_rewrite() {
    use super::recovery;
    use crate::store::directory::DocumentDirectory;
    for (delete, change) in [
        (false, "none"),
        (true, "none"),
        (false, "rewrite"),
        (false, "remove"),
    ] {
        let case = format!("swapped-notes-{delete}-{change}");
        let mut doc = check_pdf(&case, |path| write_note_pair(path, false, true));
        let pages = boxes(&doc);
        let original = doc.edits.get("A").unwrap();
        assert_eq!(original.identity.pdf_ref.as_deref(), Some("5 0 R"));
        if delete {
            doc.edits.remove("A").unwrap();
            add_sticky(&mut doc.edits, pages[0], 155., "independent");
        } else {
            let mut edit = super::NoteDraft::editing(original).unwrap();
            edit.text = "new alpha".into();
            doc.edits.accept_sticky(edit).unwrap();
        }
        crate::store::fsio::NO_CLONE.set(true);
        store_drafts(&doc);
        doc.edits.keep_copy_with(
            &mut Default::default(),
            |_, _| false,
            recovery::pages(&doc.source),
        );
        crate::store::fsio::NO_CLONE.set(false);
        let store = doc.edits.document.store.clone().unwrap();
        let id = doc.edits.directory_id().unwrap();
        let source = doc.source.clone();
        drop(doc);
        let replacement = source.with_extension("replacement.pdf");
        write_note_pair(&replacement, true, true);
        fs::rename(replacement, &source).unwrap();
        let directory = DocumentDirectory::open(&store, &id).unwrap();
        assert!(directory.snapshot().current.is_none());
        assert!(directory.snapshot().opened_marks().is_some());
        let (mut recovered, _) = PilotEdit::recover(
            source.clone(),
            &store,
            directory,
            "tab",
            recovery::pages(&source),
        )
        .unwrap();
        assert!(recovered.changed_since_crash());
        let input = recovered.working().unwrap();
        let revision = engine::file_revision(&input.path).unwrap();
        if change == "rewrite" {
            let modified = source.metadata().unwrap().modified().unwrap();
            write_note_pair(&source, false, true);
            fs::File::options()
                .write(true)
                .open(&source)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            assert_eq!(engine::file_revision(&source).unwrap(), revision);
        } else if change == "remove" {
            fs::remove_file(&source).unwrap();
        }
        let foreign = fs::read(&source).ok();
        let read = PilotEdit::read_annotations(&input.path).unwrap();
        let notice = recovered
            .import_with_pages(read, &revision, &pages)
            .unwrap();
        if change == "none" {
            assert_eq!(
                recovered.save(None, &revision, &pages).unwrap_err().code,
                "conflict"
            );
        }
        let folder = source.with_extension("elsewhere");
        fs::create_dir(&folder).unwrap();
        let output = folder.join("copy.pdf");
        recovered.save(Some(&output), &revision, &pages).unwrap();
        assert_eq!(fs::read(&source).ok(), foreign);
        let saved = PilotEdit::read_annotations(&output).unwrap();
        assert!(
            saved
                .iter()
                .any(|e| e.identity.pdf_ref.as_deref() == Some("5 0 R")
                    && e.fields["contents"] == "beta")
        );
        assert!(
            saved
                .iter()
                .any(|e| e.identity.pdf_ref.as_deref() == Some("6 0 R")
                    && e.fields["contents"] == "alpha")
        );
        let wanted = if delete { "independent" } else { "new alpha" };
        assert_eq!(
            saved
                .iter()
                .filter(|e| e.fields["contents"] == wanted)
                .count(),
            1
        );
        assert_eq!(saved.len(), 3);
        assert_eq!(notice.unmatched, delete);
    }
}

fn recover_with_metadata_only(exchanged: bool, delete: bool) {
    use crate::store::{
        directory::{DocumentDirectory, Init, Name},
        publication::Destination,
        witness,
    };
    let mut doc = check_pdf(&format!("metadata-note-{exchanged}-{delete}"), |path| {
        write_note_pair(path, false, exchanged)
    });
    let pages = boxes(&doc);
    let id = doc
        .edits
        .live()
        .find(|e| e.identity.pdf_ref.as_deref() == Some("5 0 R"))
        .unwrap()
        .identity
        .id
        .clone();
    if delete {
        doc.edits.remove(&id).unwrap();
        add_sticky(&mut doc.edits, pages[0], 155., "independent");
    } else {
        let mut edit = super::NoteDraft::editing(doc.edits.get(&id).unwrap()).unwrap();
        edit.text = "new alpha".into();
        doc.edits.accept_sticky(edit).unwrap();
    }
    // The same manifest as a first draft for which the drive did not answer.
    let fact = witness::path_fact(&doc.source).unwrap().unwrap();
    let store = doc.edits.document.store.clone().unwrap();
    let directory = DocumentDirectory::create(
        &store,
        Name::File("book.pdf"),
        None,
        Init::Opened(&doc.source, fact.clone(), None),
    )
    .unwrap();
    *doc.edits.document.hold() = Some(directory);
    store_drafts(&doc);
    let key = doc.edits.directory_id().unwrap();
    let source = doc.source.clone();
    drop(doc);
    if exchanged {
        let modified = fs::metadata(&source).unwrap().modified().unwrap();
        write_note_pair(&source, true, true);
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }
    assert_eq!(witness::path_fact(&source).unwrap().as_ref(), Some(&fact));
    let directory = DocumentDirectory::open(&store, &key).unwrap();
    assert!(directory.snapshot().current.is_none());
    assert!(directory.snapshot().opened_content().is_none());
    assert!(witness::content_fact(directory.snapshot().baseline.as_deref().unwrap()).is_none());
    let (judged, _, metadata_only) = directory.judge_destination_to_show().unwrap();
    assert_eq!(judged, Destination::Same(fact));
    assert!(metadata_only);
    let (mut recovered, _) = PilotEdit::recover(source.clone(), &store, directory, "tab", |i| {
        pages.get(i as usize).copied()
    })
    .unwrap();
    assert!(!recovered.changed_since_crash());
    let revision = engine::file_revision(&source).unwrap();
    let notice = recovered
        .import_with_pages(
            PilotEdit::read_annotations(&source).unwrap(),
            &revision,
            &pages,
        )
        .unwrap();
    assert_eq!(notice.unmatched, exchanged && delete);
    recovered.save(None, &revision, &pages).unwrap();
    let saved = PilotEdit::read_annotations(&source).unwrap();
    let at = |reference: &str, text: &str| {
        saved.iter().any(|e| {
            e.identity.pdf_ref.as_deref() == Some(reference) && e.fields["contents"] == text
        })
    };
    assert_eq!(saved.len(), if exchanged { 3 } else { 2 });
    if exchanged {
        assert!(at("5 0 R", "beta") && at("6 0 R", "alpha"));
    } else {
        assert!(at("6 0 R", "beta"));
        if !delete {
            assert!(at("5 0 R", "new alpha"));
        }
    }
    let expected = if delete { "independent" } else { "new alpha" };
    assert_eq!(
        saved
            .iter()
            .filter(|e| e.fields["contents"] == expected)
            .count(),
        1
    );
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_metadata_only_exchange_keeps_the_other_text() {
    recover_with_metadata_only(true, false);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_metadata_only_exchange_withholds_the_delete() {
    recover_with_metadata_only(true, true);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn recovered_same_name_notes_metadata_only_unnamed_note_keeps_its_object() {
    recover_with_metadata_only(false, false);
    recover_with_metadata_only(false, true);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn joining_highlights_preserves_replies_and_undo_restores_both_marks() {
    for (case, year, other) in [
        ("newer", 2022, false),
        ("older", 2020, false),
        ("both", 2022, true),
    ] {
        let mut doc = check_pdf(case, |path| {
            let extra = if other { "7 0 R" } else { "" };
            write_pdf(path, vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R 5 0 R 6 0 R {extra}] >>"),
                "<< /Type /Annot /Subtype /Highlight /P 3 0 R /NM (a) /CreationDate (D:20210101000000Z) /Rect [30 120 90 140] /QuadPoints [30 140 90 140 30 120 90 120] /C [1 0.87451 0.25098] /Contents (First) >>".into(),
                format!("<< /Type /Annot /Subtype /Highlight /P 3 0 R /NM (b) /CreationDate (D:{year}0101000000Z) /Rect [120 120 180 140] /QuadPoints [120 140 180 140 120 120 180 120] /C [1 0.87451 0.25098] /Contents (Second) >>"),
                "<< /Type /Annot /Subtype /Text /P 3 0 R /IRT 5 0 R /Rect [120 120 140 140] /Contents (Short answer) >>".into(),
                "<< /Type /Annot /Subtype /Text /P 3 0 R /IRT 4 0 R /Rect [30 120 50 140] /Contents (Another) >>".into(),
            ]);
        });
        let page = boxes(&doc)[0];
        let across = [30., 140., 180., 140., 30., 120., 180., 120.];
        doc.edits.highlight(0, page, &[across]).unwrap();
        for restored in [false, true] {
            if restored {
                doc.revision = engine::file_revision(&doc.source).unwrap();
                assert!(doc.edits.undo());
            }
            save(&mut doc);
            let marks = PilotEdit::read_annotations(&doc.source).unwrap();
            let mark = |id: &str| &marks.iter().find(|e| e.identity.id == id).unwrap().fields;
            assert_eq!(mark("b")["replies"][0]["contents"], "Short answer");
            if other {
                assert_eq!(mark("a")["replies"][0]["contents"], "Another");
            }
            if restored || other {
                assert_eq!(mark("a")["contents"], "First");
                assert_eq!(mark("b")["contents"], "Second");
            } else {
                assert_eq!(mark("b")["contents"], "Second\n\nFirst");
            }
            let count = if other { 3 } else { 1 };
            assert_eq!(marks.len(), if restored { 2 } else { count });
            let width: f64 = marks
                .iter()
                .map(|e| e.fields["quadPoints"][0]["width"].as_f64().unwrap())
                .sum();
            assert!((width - if restored { 0.4 } else { 0.5 }).abs() < 1e-5);
        }
        doc.edits.retire(true).unwrap();
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn comment_thread_reopens_with_both_replies_after_undoing_a_saved_deletion() {
    let mut doc = check_pdf("markup-thread", |path| {
        write_pdf(path, vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R 5 0 R 6 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Highlight /P 3 0 R /NM (mark) /Rect [30 120 180 140] /C [1 1 0] /Contents (Passage) >>".into(),
            "<< /Type /Annot /Subtype /Text /P 3 0 R /IRT 4 0 R /Rect [30 120 50 140] /T (Reviewer) /Contents (First) >>".into(),
            "<< /Type /Annot /Subtype /Text /P 3 0 R /IRT 5 0 R /Rect [40 120 60 140] /T (Editor) /Contents (Nested) /AP << /N 7 0 R >> >>".into(),
            "<< /Type /XObject /Subtype /Form /BBox [0 0 20 20] /Length 3 >>\nstream\nq Q\nendstream".into(),
        ]);
    });
    let pages = boxes(&doc);
    doc.edits.remove("mark").unwrap();
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    assert!(PilotEdit::read_annotations(&doc.source).unwrap().is_empty());
    doc.revision = engine::file_revision(&doc.source).unwrap();
    assert!(doc.edits.undo());
    let check_replies = |entity: &super::Entity| {
        let replies = &entity.fields["replies"];
        assert_eq!(replies.as_array().unwrap().len(), 2);
        assert_eq!(replies[0]["author"], "Reviewer");
        assert_eq!(replies[0]["contents"], "First");
        assert_eq!(replies[1]["author"], "Editor");
        assert_eq!(replies[1]["contents"], "Nested");
    };
    check_replies(doc.edits.get("mark").unwrap());
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    let reopened = PilotEdit::read_annotations(&doc.source).unwrap();
    assert_eq!(reopened.len(), 1);
    check_replies(&reopened[0]);
    doc.edits.retire(true).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn comment_thread_namesakes_survive_saved_deletion_and_a_drafted_undo() {
    for cross in [false, true] {
        for restart in [false, true] {
            for identical in [false, true] {
                let case = format!("markup-twins-{cross}-{restart}-{identical}");
                let mut doc = check_pdf(&case, |path| {
                    let (first, second, page) = if cross {
                        ("5 0 R 6 0 R", "7 0 R 8 0 R", 4)
                    } else {
                        ("5 0 R 6 0 R 7 0 R 8 0 R", "", 3)
                    };
                    let other = if identical { "First" } else { "Other" };
                    write_pdf(path, vec![
                        "<< /Type /Catalog /Pages 2 0 R >>".into(),
                        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
                        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [{first}] >>"),
                        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [{second}] >>"),
                        "<< /Type /Annot /Subtype /Highlight /P 3 0 R /NM (N) /Rect [30 120 180 140] /Contents (First) >>".into(),
                        "<< /Type /Annot /Subtype /Text /P 3 0 R /IRT 5 0 R /Rect [30 120 50 140] /Contents (A) >>".into(),
                        format!("<< /Type /Annot /Subtype /Highlight /P {page} 0 R /NM (N) /Rect [30 120 180 140] /Contents ({other}) >>"),
                        format!("<< /Type /Annot /Subtype /Text /P {page} 0 R /IRT 7 0 R /Rect [30 120 50 140] /Contents (B) >>"),
                    ]);
                });
                let pages = boxes(&doc);
                doc.edits.remove("N").unwrap();
                doc.edits.save(None, &doc.revision, &pages).unwrap();
                doc.revision = engine::file_revision(&doc.source).unwrap();
                assert!(doc.edits.undo());
                if restart {
                    store_drafts(&doc);
                    reopen_note_drafts(&mut doc, &pages);
                    reread(&mut doc);
                }
                assert!(
                    doc.edits.get("N").unwrap().identity.pdf_ref.is_none(),
                    "{case}"
                );
                doc.edits.save(None, &doc.revision, &pages).unwrap();
                let bound = doc
                    .edits
                    .get("N")
                    .unwrap()
                    .identity
                    .pdf_ref
                    .clone()
                    .unwrap();
                assert_ne!(bound, "7 0 R");
                let saved = PilotEdit::read_annotations(&doc.source).unwrap();
                assert_eq!(saved.len(), 2, "{case}");
                for (id, reply) in [(bound.as_str(), "A"), ("7 0 R", "B")] {
                    let mark = saved
                        .iter()
                        .find(|e| e.identity.pdf_ref.as_deref() == Some(id))
                        .unwrap();
                    assert_eq!(mark.fields["replies"][0]["contents"], reply, "{case}");
                }
                reread(&mut doc);
                doc.edits
                    .update(
                        "N",
                        [("contents".into(), "Edited".into())].into_iter().collect(),
                    )
                    .unwrap();
                doc.revision = engine::file_revision(&doc.source).unwrap();
                doc.edits.save(None, &doc.revision, &pages).unwrap();
                let edited = PilotEdit::read_annotations(&doc.source).unwrap();
                assert_eq!(edited.len(), 2);
                for (id, reply, text) in [
                    (bound.as_str(), "A", "Edited"),
                    ("7 0 R", "B", if identical { "First" } else { "Other" }),
                ] {
                    let mark = edited
                        .iter()
                        .find(|e| e.identity.pdf_ref.as_deref() == Some(id))
                        .unwrap();
                    assert_eq!(mark.fields["contents"], text, "{case}");
                    assert_eq!(mark.fields["replies"][0]["contents"], reply, "{case}");
                }
                reread(&mut doc);
                doc.edits.remove("N").unwrap();
                doc.revision = engine::file_revision(&doc.source).unwrap();
                doc.edits.save(None, &doc.revision, &pages).unwrap();
                let saved = PilotEdit::read_annotations(&doc.source).unwrap();
                assert_eq!(saved.len(), 1);
                assert_eq!(saved[0].fields["replies"][0]["contents"], "B");
                doc.edits.retire(true).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn reply_free_markup_creation_edit_and_undo_stay_on_one_object() {
    let mut doc = check("ordinary-markup", 1);
    highlight(&mut doc, 0);
    let id = doc.edits.live().next().unwrap().identity.id.clone();
    save(&mut doc);
    let original = doc
        .edits
        .get(&id)
        .unwrap()
        .identity
        .pdf_ref
        .clone()
        .unwrap();
    doc.edits
        .update(
            &id,
            [("contents".into(), "Edited".into())].into_iter().collect(),
        )
        .unwrap();
    for text in ["Edited", ""] {
        if text.is_empty() {
            assert!(doc.edits.undo());
        }
        doc.revision = engine::file_revision(&doc.source).unwrap();
        save(&mut doc);
        let saved = PilotEdit::read_annotations(&doc.source).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].identity.pdf_ref.as_ref(), Some(&original));
        assert_eq!(saved[0].fields["contents"], text);
    }
    doc.edits.retire(true).unwrap();
}

#[test]
#[ignore = "requires evb-engine beside the test executable and EVB_PAGES_CHECK_DIR"]
fn reply_free_namesakes_survive_undo_and_external_renumbering() {
    let write = |path: &Path, refs: &str| {
        // Recovery identifies the page by its paint, independently of the replaced annotation.
        let paint = "0 0 0 rg 10 10 20 20 re f";
        let mark = |text: &str| {
            format!(
                "<< /Type /Annot /Subtype /Highlight /NM (M) /Rect [30 120 180 140] /Contents ({text}) >>"
            )
        };
        write_pdf(
            path,
            vec![
                "<< /Type /Catalog /Pages 2 0 R >>".into(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Contents 6 0 R /Annots [{refs}] >>"
                ),
                mark("Original"),
                mark("Survivor"),
                format!("<< /Length {} >>\nstream\n{paint}\nendstream", paint.len()),
            ],
        );
    };
    for (external, copy) in [(false, false), (true, false), (true, true)] {
        let mut doc = check_pdf(&format!("plain-mark-{external}-{copy}"), |path| {
            write(path, if external { "4 0 R" } else { "4 0 R 5 0 R" })
        });
        let pages = boxes(&doc);
        if external {
            doc.edits
                .update(
                    "M",
                    [("contents".into(), "Edited".into())].into_iter().collect(),
                )
                .unwrap();
            crate::store::fsio::NO_CLONE.set(true);
            store_drafts(&doc);
            doc.edits.keep_copy_with(
                &mut Default::default(),
                |_, _| false,
                super::recovery::pages(&doc.source),
            );
            crate::store::fsio::NO_CLONE.set(false);
            let replacement = doc.source.with_extension("replacement.pdf");
            write(&replacement, "5 0 R");
            fs::rename(replacement, &doc.source).unwrap();
            reopen_note_drafts(&mut doc, &pages);
            reread(&mut doc);
        } else {
            doc.edits.remove("M").unwrap();
            save(&mut doc);
            assert!(doc.edits.undo());
        }
        assert!(doc.edits.get("M").unwrap().identity.pdf_ref.is_none());
        doc.revision = engine::file_revision(&doc.source).unwrap();
        let output = doc.source.with_extension("copy.pdf");
        let result = doc
            .edits
            .save(copy.then_some(output.as_path()), &doc.revision, &pages);
        let path = match result {
            Ok(_) if !copy => &doc.source,
            Ok(_) => &output,
            Err(error) if external && !copy && error.code == "conflict" => {
                doc.edits
                    .save(Some(&output), &doc.revision, &pages)
                    .unwrap();
                &output
            }
            Err(error) => panic!("{error}"),
        };
        let saved = PilotEdit::read_annotations(path).unwrap();
        assert_eq!(saved.len(), 2);
        assert!(
            saved
                .iter()
                .any(|m| m.identity.pdf_ref.as_deref() == Some("5 0 R")
                    && m.fields["contents"] == "Survivor")
        );
        let wanted = if external { "Edited" } else { "Original" };
        assert!(saved.iter().any(|m| m.fields["contents"] == wanted));
        doc.edits.retire(true).unwrap();
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and qpdf"]
fn undo_insert_restores_the_original_outline_and_form() {
    let book = |path: &Path, name: &str| {
        write_pdf(path, vec![
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> /Outlines 5 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << >> /Annots [4 0 R] >>".into(),
            format!("<< /Type /Annot /Subtype 7 0 R /FT /Tx /P 3 0 R /Rect [20 20 80 40] /T ({name}) /V ({name}) >>"),
            "<< /Type /Outlines /First 6 0 R /Last 6 0 R /Count 1 >>".into(),
            format!("<< /Title ({name}) /Parent 5 0 R /Dest [3 0 R /Fit] >>"),
            "/Widget".into(),
        ]);
    };
    let mut doc = check_pdf("insert-outline-form", |path| book(path, "Original"));
    reread(&mut doc);
    let chapter = doc.source.with_file_name("chapter-form.pdf");
    book(&chapter, "Chapter");
    let inspect = |doc: &Check, expected: &[&str]| {
        let path = current(doc);
        let read = catalog(&path);
        let bookmarks = read["bookmarks"].as_array().unwrap();
        assert_eq!(bookmarks.len(), expected.len());
        let pdf = qpdf_pages_and_objects(&path);
        let objects = &pdf["objects"];
        let root = &objects[objects["trailer"]["/Root"].as_str().unwrap()];
        let fields = root["/AcroForm"]["/Fields"].as_array().unwrap();
        assert_eq!(fields.len(), expected.len());
        for (i, &name) in expected.iter().enumerate() {
            assert_eq!(bookmarks[i]["title"], name);
            assert_eq!(bookmarks[i]["pageIndex"], i);
            assert_eq!(objects[fields[i].as_str().unwrap()]["/V"], name);
        }
    };
    inspect(&doc, &["Original"]);
    run(
        &mut doc,
        PageOp::Insert {
            after: 1,
            sources: vec![chapter],
        },
    )
    .unwrap();
    inspect(&doc, &["Original", "Chapter"]);
    undo(&mut doc);
    inspect(&doc, &["Original"]);
    assert_eq!(fs::read(current(&doc)).unwrap(), doc.original);
}

/// Recognition stands in: page N reads "wordN". Every other job goes to the real engine. The third
/// new page is the last one unless `go` exists. The first write fails while `refuse` exists.
#[cfg(unix)]
const RECOGNIZER: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time
here = os.path.dirname(os.path.abspath(__file__))
line = sys.stdin.readline()
request = json.loads(line)
job = request["job"]
def emit(event):
    print(json.dumps(event), flush=True)
def result(outcome):
    emit({"type": "result", "result": {"output": None, "kind": job["kind"], "report": {"outcome": outcome, "requestedPages": 6}}})
    sys.exit(0)
if job["kind"] == "ocr":
    result("selected")
if job["kind"] == "ocr-pages":
    folder = os.path.join(request["scratch"], "job")
    os.makedirs(folder, exist_ok=True)
    for page in range(1, 7):
        path = os.path.join(folder, "page-%d.json" % page)
        if not os.path.exists(path):
            if page == 4 and not os.path.exists(os.path.join(here, "go")):
                time.sleep(600)
            box = [30, 20, 230, 60]
            word = {"text": "word%d" % page, "bbox": box, "direction": "ltr", "spaceAfter": False}
            text = {"bbox": box, "direction": "ltr", "words": [word]}
            layer = {"rasterWidthPx": 300, "rasterHeightPx": 200, "blocks": [{"lines": [text]}]}
            with open(path + ".part", "w") as f:
                json.dump({"version": 1, "recognizer": 0, "pageNumber": page, "text": "", "layer": layer}, f)
            os.rename(path + ".part", path)
            with open(os.path.join(here, "read"), "a") as f:
                f.write("%d " % page)
        emit({"type": "progress", "completed": page, "total": 6})
    result("recognized")
if job["kind"] == "ocr-write" and os.path.exists(os.path.join(here, "refuse")):
    os.remove(os.path.join(here, "refuse"))
    sys.exit(3)
sys.exit(subprocess.run([ENGINE, "run"], input=line, text=True).returncode)
"#;

#[cfg(unix)]
struct Recognizer {
    folder: tempfile::TempDir,
    supervisor: crate::jobs::Supervisor,
}

#[cfg(unix)]
impl Recognizer {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("recognizer");
        let engine = serde_json::to_string(&engine::engine_path().unwrap()).unwrap();
        crate::test_exec::write_script(&script, &RECOGNIZER.replace("ENGINE", &engine));
        Self {
            supervisor: crate::jobs::Supervisor::new(crate::jobs::Config {
                engine: script,
                root: folder.path().join("jobs"),
                max_running: 1,
                inactivity_timeout: std::time::Duration::from_secs(60),
            }),
            folder,
        }
    }

    fn mark(&self, name: &str) {
        fs::write(self.folder.path().join(name), "").unwrap();
    }

    /// Reads the six pages of `doc`; `stop` presses Stop after the third.
    fn run(&self, doc: &Check, stop: bool) -> (Arc<super::OcrBasis>, crate::ocr::run::Finish) {
        self.run_until(doc, |handle| {
            if stop {
                handle.finish()
            }
        })
    }

    fn run_until(
        &self,
        doc: &Check,
        third: impl Fn(&crate::ocr::run::Handle),
    ) -> (Arc<super::OcrBasis>, crate::ocr::run::Finish) {
        use crate::ocr::{chooser::Pages, models::Models, run};
        let basis = Arc::new(doc.edits.ocr_basis().unwrap());
        let (tx, events) = std::sync::mpsc::channel();
        let handle = run::start(
            run::Request {
                basis: basis.clone(),
                pages: Pages::All { count: 6 },
                settings: Default::default(),
                owner: 1,
            },
            Models::new(self.folder.path().join("models")),
            self.supervisor.clone(),
            move |event| {
                let _ = tx.send(event);
            },
        )
        .unwrap();
        loop {
            match events
                .recv_timeout(std::time::Duration::from_secs(60))
                .unwrap()
            {
                run::Event::Phase(run::Phase::Processing { done: 3, .. }) => third(&handle),
                run::Event::Phase(_) => {}
                run::Event::Finished(finish) => return (basis, finish),
            }
        }
    }
}

#[cfg(unix)]
fn adopt(doc: &mut Check, basis: &super::OcrBasis, candidate: &crate::ocr::run::Candidate) {
    let adopted = doc
        .edits
        .adopt_ocr(
            basis,
            &doc.revision,
            candidate.path(),
            &Default::default(),
            &|| false,
        )
        .unwrap();
    doc.edits.ocr_adopted(adopted);
}

/// Which word each page got.
#[cfg(unix)]
fn words(pdf: &Path) -> Vec<String> {
    texts(pdf)
        .iter()
        .map(|text| {
            text.split_whitespace()
                .filter(|word| word.starts_with("word"))
                .collect()
        })
        .collect()
}

#[cfg(unix)]
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and pdftotext"]
fn stopping_recognition_adds_exactly_the_finished_pages_as_one_step() {
    use crate::ocr::run::Finish;
    let mut doc = check("ocr-stop", 6);
    let recognizer = Recognizer::new();
    let (basis, finish) = recognizer.run(&doc, true);
    let Finish::Written(candidate, outline) = finish else {
        panic!("the finished pages were lost");
    };
    let stopped = outline.stopped.unwrap();
    assert_eq!(outline.read.unwrap(), [1, 2, 3]);
    assert_eq!((stopped.with_text, stopped.total), (3, 6));
    assert_eq!(stopped.left, [4, 5, 6]);
    adopt(&mut doc, &basis, &candidate);
    assert_eq!(
        words(&current(&doc)),
        ["word1", "word2", "word3", "", "", ""]
    );
    assert!(doc.edits.undo());
    assert!(!doc.edits.dirty() && doc.edits.working().is_none());
}

#[cfg(unix)]
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and pdftotext"]
fn a_failed_write_keeps_the_pages_for_the_next_try() {
    use crate::ocr::run::Finish;
    let mut doc = check("ocr-retry", 6);
    let recognizer = Recognizer::new();
    recognizer.mark("refuse");
    let (_, finish) = recognizer.run(&doc, true);
    assert!(matches!(finish, Finish::Failed { code, .. } if code == "engine"));
    assert!(!doc.edits.dirty() && doc.edits.working().is_none());
    recognizer.mark("go");
    let (basis, finish) = recognizer.run(&doc, false);
    let Finish::Written(candidate, _) = finish else {
        panic!("the second try wrote nothing");
    };
    adopt(&mut doc, &basis, &candidate);
    assert_eq!(
        words(&current(&doc)),
        ["word1", "word2", "word3", "word4", "word5", "word6"]
    );
    let read = fs::read_to_string(recognizer.folder.path().join("read")).unwrap();
    assert_eq!(read, "1 2 3 4 5 6 ", "no page is read twice");
}

/// A closed tab cancels the run. A quit ends every job of the process.
#[cfg(unix)]
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and pdftotext"]
fn a_close_or_quit_during_recognition_keeps_the_pages_for_the_next_run() {
    use crate::ocr::run::Finish;
    for quit in [false, true] {
        let doc = check(&format!("ocr-closed-{quit}"), 6);
        let recognizer = Recognizer::new();
        let (_, finish) = recognizer.run_until(&doc, |handle| {
            if quit {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                assert!(recognizer.supervisor.stop_all(true, until));
            } else {
                handle.cancel();
            }
        });
        assert!(!matches!(finish, Finish::Written(..)));
        recognizer.supervisor.reopen();
        recognizer.mark("go");
        let (_, finish) = recognizer.run(&doc, false);
        assert!(matches!(finish, Finish::Written(..)));
        let read = fs::read_to_string(recognizer.folder.path().join("read")).unwrap();
        assert_eq!(read, "1 2 3 4 5 6 ", "no page is read twice, quit: {quit}");
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and pdftotext"]
fn text_follows_its_pages_and_a_turned_page_gets_none() {
    use crate::{history::pages::PageMap, ocr::run as ocr};
    let mut doc = check("ocr-follow", 6);
    let recognizer = Recognizer::new();
    recognizer.mark("go");
    let (_, finish) = recognizer.run(&doc, false);
    let ocr::Finish::Written(mut candidate, outline) = finish else {
        panic!("nothing was written");
    };
    let mut follow = |doc: &Check, moved: &PageMap| {
        let basis = Arc::new(doc.edits.ocr_basis().unwrap());
        let request = ocr::Request {
            basis: basis.clone(),
            pages: crate::ocr::chooser::Pages::All { count: 6 },
            settings: Default::default(),
            owner: 1,
        };
        let (jobs, stop) = (&recognizer.supervisor, Default::default());
        let Ok(now) = ocr::follow(&mut candidate, &outline, &request, moved, jobs, &stop) else {
            panic!("the text did not follow");
        };
        (basis, now.changed, words(candidate.path()))
    };
    // Page 2 goes, and comes back while the text is written again: the opened file stands again.
    run(&mut doc, PageOp::Delete { pages: vec![1] }).unwrap();
    let deleted = PageMap::delete(6, &[1]).unwrap();
    let all = ["word1", "word2", "word3", "word4", "word5", "word6"];
    assert_eq!(follow(&doc, &deleted).2, [&all[..1], &all[2..]].concat());
    undo(&mut doc);
    let (basis, _, text) = follow(&doc, &PageMap::identity(6));
    assert!(basis.lease.is_none());
    assert_eq!(text, all);
    // It goes again and is saved, then page 6 comes first, and page 4 is turned where it stands.
    redo(&mut doc);
    save(&mut doc);
    doc.revision = engine::file_revision(&doc.source).unwrap();
    assert_eq!(follow(&doc, &deleted).2, [&all[..1], &all[2..]].concat());
    let (pages, insert_at) = (vec![4], 0);
    run(&mut doc, PageOp::Move { pages, insert_at }).unwrap();
    let (pages, angle) = (vec![3], 90);
    run(&mut doc, PageOp::Rotate { pages, angle }).unwrap();
    let moved = deleted
        .then(&PageMap::move_pages(5, &[4], 0).unwrap())
        .then(&PageMap::touch(5, &[3]).unwrap());
    let (basis, changed, _) = follow(&doc, &moved);
    assert_eq!(changed, [4]);
    adopt(&mut doc, &basis, &candidate);
    let now = current(&doc);
    assert_eq!(words(&now), ["word6", "word1", "word3", "", "word5"]);
    for (text, page) in texts(&now).iter().zip([6, 1, 3, 4, 5]) {
        assert!(text.contains(&format!("Page number {page}")), "{text}");
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires evb-engine beside the test executable, EVB_PAGES_CHECK_DIR and pdftotext"]
fn an_undone_page_change_gives_the_opened_file_its_text() {
    use crate::{history::pages::PageMap, ocr::run as ocr};
    let mut doc = check("ocr-undone", 6);
    let recognizer = Recognizer::new();
    let (_, finish) = recognizer.run(&doc, true);
    let ocr::Finish::Written(mut candidate, outline) = finish else {
        panic!("nothing was written");
    };
    let request = |doc: &Check| ocr::Request {
        basis: Arc::new(doc.edits.ocr_basis().unwrap()),
        pages: crate::ocr::chooser::Pages::All { count: 6 },
        settings: Default::default(),
        owner: 1,
    };
    let (jobs, stop) = (&recognizer.supervisor, Default::default());
    // Neither half of a split page gets the text of the whole, and both are named. After the Stop
    // at page 3 they are left to read, as both halves of page 5 are.
    let (pages, direction) = (vec![1, 4], crate::output::Direction::Ltr);
    run(&mut doc, PageOp::Split { pages, direction }).unwrap();
    let halves = PageMap::split(6, &[1, 4]).unwrap();
    let split = request(&doc);
    let now = ocr::follow(&mut candidate, &outline, &split, &halves, jobs, &stop);
    let now = now.unwrap_or_else(|_| panic!("no text"));
    assert_eq!(now.changed, [2, 3]);
    let left: std::collections::BTreeSet<u32> = now.stopped.unwrap().left.into_iter().collect();
    assert_eq!(left, [2, 3, 5, 6, 7, 8].into());
    let text = ["word1", "", "", "word3", "", "", "", ""];
    assert_eq!(words(candidate.path()), text);
    undo(&mut doc);
    let (request, same) = (request(&doc), PageMap::identity(6));
    assert!(ocr::follow(&mut candidate, &outline, &request, &same, jobs, &stop).is_ok());
    adopt(&mut doc, &request.basis, &candidate);
    let read = ["word1", "word2", "word3", "", "", ""];
    assert_eq!(words(&current(&doc)), read);
}
