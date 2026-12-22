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

fn write_pdf(path: &Path, mut objects: Vec<String>) {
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
            &path,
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
            unavailable: vec![]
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
    fs::write(root.join("occupied.pdf"), b"not approved").unwrap();
    assert!(
        output_source(&check)
            .extract(vec![0], root.join("occupied"), &Default::default())
            .is_err()
    );
    assert_eq!(
        fs::read(root.join("occupied.pdf")).unwrap(),
        b"not approved"
    );
    for (pages, name, expected) in [
        (vec![0], "first.pdf", vec!["1"]),
        (vec![2], "last", vec!["3"]),
        (vec![2, 0], "both.pdf", vec!["1", "3"]),
    ] {
        let written = output_source(&check)
            .extract(pages, root.join(name), &Default::default())
            .unwrap();
        assert_eq!(written.extension().unwrap(), "pdf");
        assert_eq!(numbers(&written), expected);
    }
    assert_eq!(rotations(&current(&check)), [90, 0, 270]);
    // The document itself cannot be the extraction's destination.
    assert!(
        output_source(&check)
            .extract(vec![0], check.source.clone(), &Default::default())
            .is_err()
    );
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

fn catalog(pdf: &Path) -> serde_json::Value {
    let scratch = engine::Scratch::create().unwrap();
    let job = serde_json::json!({"kind": "pdf-operation", "options": {"operation": "readCatalog"}});
    engine::run(&[pdf], &scratch, job).unwrap().report["data"].clone()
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
fn painted_labels(path: &Path) {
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
        objects.push(format!("<< /Type /Annot /Subtype /FreeText /P {} 0 R /NM (label-{i}) /Contents (Original label) /Rect [30 60 230 115] /DA (/F 18 Tf 0 g) /AP << /N 7 0 R >> >>", 3 + i));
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

#[test]
#[ignore = "requires evb-engine, pdftoppm and EVB_PAGES_CHECK_DIR"]
fn label_write_restores_both_painted_forms_after_edit_save_undo_save() {
    let mut doc = check_pdf("painted-labels", painted_labels);
    let pages = boxes(&doc);
    let render = |page: usize| {
        let result = Command::new("pdftoppm")
            .args(["-r", "72", "-f", &page.to_string(), "-singlefile"])
            .arg(&doc.source)
            .output()
            .unwrap();
        assert!(result.status.success() && result.stdout.starts_with(b"P6"));
        result.stdout
    };
    let originals = [render(1), render(2)];
    for (i, page) in pages.iter().enumerate() {
        let entity = doc.edits.get(&format!("label-{i}")).unwrap();
        assert_eq!(entity.fields.contains_key("recoveryData"), i == 0);
        let mut draft = super::NoteDraft::editing(entity).unwrap();
        draft.text = "Changed label".into();
        doc.edits
            .accept_note(PilotEdit::prepare_note(draft, *page).unwrap())
            .unwrap();
    }
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    for (i, original) in originals.iter().enumerate() {
        assert!(&render(i + 1) != original, "edit on page {}", i + 1);
    }
    assert!(doc.edits.undo() && doc.edits.undo());
    doc.edits.save(None, &doc.revision, &pages).unwrap();
    for (i, original) in originals.iter().enumerate() {
        assert!(
            &render(i + 1) == original,
            "original appearance on page {}",
            i + 1
        );
    }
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
        .accept_note(PilotEdit::prepare_note(draft, pages[0]).unwrap())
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
    let prepared = PilotEdit::prepare_note(draft, page).unwrap();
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
        .accept_note(PilotEdit::prepare_note(draft, pages[0]).unwrap())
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
            .accept_note(PilotEdit::prepare_note(draft, page).unwrap())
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
    let (entities, inventory, _) =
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
    let (entities, inventory, _) = super::kinds::read_inventory(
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
    let (mut edits, mut notes) =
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
    let note = notes.remove("right").unwrap();
    assert_eq!(note.text, "Second");
    assert!(!edits.can_undo());
    edits
        .accept_note(PilotEdit::prepare_note(note, pages[0]).unwrap())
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
