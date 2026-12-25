//! Run with the pilot modules and the real evb-engine next to this test
//! executable. Point PILOT_EDIT_DIR at a fresh directory for readback.py, and
//! EVB_NEXT_STORE_DIR at a fresh absolute document-store folder. The tests write
//! their source files themselves.
use crate::{
    engine,
    layout::PageBox,
    pilot_edit::{PilotEdit, Saved},
    store::Store,
};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

const NOTE: &str = "ܫܠܳܡܳܐ · שלום · café";

fn folder(variable: &str) -> PathBuf {
    let path = PathBuf::from(
        env::var_os(variable)
            .unwrap_or_else(|| panic!("set {variable} to a fresh absolute folder")),
    );
    assert!(path.is_absolute(), "{variable} is not absolute");
    fs::create_dir_all(&path).unwrap();
    path
}

fn fixture_store() -> Store {
    Store::open(&folder("EVB_NEXT_STORE_DIR")).unwrap()
}

/// Writes `objects`, numbered from 1, as a PDF whose catalog is object 1.
fn write_pdf(path: &Path, objects: &[String]) {
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (index, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", bytes.len());
        bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let start = bytes.len();
    table += &format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
        objects.len() + 1
    );
    bytes.extend(table.bytes());
    fs::write(path, bytes).unwrap();
}

fn stream(entries: &str, content: &str) -> String {
    format!(
        "<< {entries} /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    )
}

/// Two pages of 200 by 200 points, a filled text field on each.
fn write_original(path: &Path) {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 8 0 R] \
         /DA (/Helv 12 Tf 0 g) /DR << /Font << /Helv 12 0 R >> >> >> >>"
            .to_owned(),
        "<< /Type /Pages /Kids [3 0 R 7 0 R] /Count 2 >>".to_owned(),
    ];
    for (page, name, value) in [(3, "first", "One"), (7, "second", "Two")] {
        let (field, widget, appearance) = (page + 1, page + 2, page + 3);
        objects.extend([
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> \
                 /Contents 11 0 R /Annots [{widget} 0 R] >>"
            ),
            format!("<< /FT /Tx /T ({name}) /V ({value}) /Kids [{widget} 0 R] >>"),
            format!(
                "<< /Type /Annot /Subtype /Widget /Parent {field} 0 R /P {page} 0 R /F 4 \
                 /Rect [20 20 120 40] /DA (/Helv 12 Tf 0 g) /AP << /N {appearance} 0 R >> >>"
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 20] \
                 /Resources << /Font << /Helv 12 0 R >> >>",
                &format!("BT /Helv 12 Tf 2 5 Td ({value}) Tj ET"),
            ),
        ]);
    }
    objects.push(stream("", "0.9 g 0 0 200 10 re f"));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned());
    write_pdf(path, &objects);
}

/// One page of 300 by 300 points with a square and a note, a reply to each. The note is object 8.
fn write_replies(path: &Path) {
    let annotation = |entries: &str| format!("<< /Type /Annot /P 3 0 R /F 4 {entries} >>");
    write_pdf(
        path,
        &[
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << >> \
             /Contents 4 0 R /Annots [5 0 R 7 0 R 8 0 R 9 0 R] >>"
                .to_owned(),
            stream("", "0.9 g 0 0 300 10 re f"),
            annotation(
                "/Subtype /Square /NM (lane-square) /Rect [40 40 100 90] /C [1 0 0] \
                 /BS << /W 2 >> /Contents (square) /T (Bob) /AP << /N 6 0 R >>",
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [40 40 100 90]",
                "1 0 0 RG 2 w 41 41 58 48 re S",
            ),
            annotation(
                "/Subtype /Text /NM (lane-square-reply) /Rect [40 40 60 60] /IRT 5 0 R /RT /R \
                 /Contents (Reply to the square) /T (Carol)",
            ),
            annotation(
                "/Subtype /Text /NM (lane-parent-note) /Rect [150 200 170 220] /C [1 0.8 0] \
                 /Name /Comment /Contents (Parent note) /T (Bob)",
            ),
            annotation(
                "/Subtype /Text /NM (lane-reply) /Rect [150 200 170 220] /IRT 8 0 R /RT /R \
                 /Contents (First reply) /T (Carol)",
            ),
        ],
    );
}

#[test]
#[ignore = "requires evb-engine beside the test executable and a fresh PILOT_EDIT_DIR"]
fn wrapped_label_keeps_its_type_size_in_the_appearance() {
    let root = folder("PILOT_EDIT_DIR");
    let mut session = PilotEdit::new(root.join("label.pdf"), None);
    let page = PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let lines = (1..=7)
        .map(|i| format!("body row {i} for the tall annotation"))
        .collect::<Vec<_>>()
        .join("\n");
    let preview = session
        .free_text(0, page, [80., 520., 350., 616.], 22., &lines)
        .unwrap();
    let path = root.join("wrapped.pdf");
    fs::write(&path, preview).unwrap();
    let notes = PilotEdit::read_annotations(&path).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].fields["fontSize"], 22.);
    let rect = &notes[0].fields["rect"];
    assert!((rect["width"].as_f64().unwrap() * 612. - 270.).abs() < 0.01);
    assert!(rect["height"].as_f64().unwrap() * 792. > 200.);
}

#[test]
#[ignore = "requires evb-engine beside the test executable and a fresh PILOT_EDIT_DIR"]
fn saved_undo_and_redo() {
    let root = folder("PILOT_EDIT_DIR");
    let source = root.join("original.pdf");
    write_original(&source);
    let original = fs::read(&source).unwrap();
    let page = PageBox {
        view_box: [0., 0., 200., 200.],
        rotation: 0,
        user_unit: 1.,
    };
    let mut session = PilotEdit::new(source.clone(), Some(fixture_store()));
    session
        .highlight(
            0,
            page,
            &[
                [20., 180., 100., 180., 20., 166., 100., 166.],
                [20., 160., 130., 160., 20., 146., 130., 146.],
            ],
        )
        .unwrap();
    let rect = [10., 60., 190., 135.];
    let draft = "ܫܠܳܡܳܐ 日本語".to_owned();
    let refusal = session.free_text(0, page, rect, 14., &draft).unwrap_err();
    assert!(refusal.message.contains("draft was kept"), "{refusal}");
    assert!(refusal.message.contains("U+65E5"), "{refusal}");
    assert_eq!(draft, "ܫܠܳܡܳܐ 日本語");
    let preview = session.free_text(0, page, rect, 14., NOTE).unwrap();
    fs::write(root.join("preview.pdf"), preview).unwrap();
    assert!(session.dirty());
    assert_eq!(session.displays(None, &|_| true).count(), 1);
    let changed = root.join("changed.pdf");
    assert_eq!(
        session
            .save(Some(&changed), "stale", &[page])
            .unwrap_err()
            .code,
        "revision"
    );
    assert!(!changed.exists());
    assert_eq!(fs::read(&source).unwrap(), original);

    let mut previous = source.clone();
    for (step, highlights, notes) in [
        ("edit", 1, 1),
        ("undo", 1, 0),
        ("redo", 1, 1),
        ("clear", 0, 0),
        ("restore", 1, 1),
    ] {
        match step {
            "undo" => assert!(session.undo()),
            "redo" => assert!(session.redo()),
            "clear" => assert!(session.undo() && session.undo()),
            "restore" => assert!(session.redo() && session.redo()),
            _ => {}
        }
        let before = fs::read(&previous).unwrap();
        let output = root.join(format!("{step}.pdf"));
        assert!(session.dirty());
        assert_eq!(session.source(), previous);
        session
            .save(
                Some(&output),
                &engine::file_revision(&previous).unwrap(),
                &[page],
            )
            .unwrap();
        assert!(!session.dirty());
        assert!(session.appearances().is_empty());
        assert_eq!(session.overlays().count(), 0);
        assert_eq!(session.displays(None, &|_| true).count(), 0);
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read(&previous).unwrap(), before);
        let bytes = fs::read(&output).unwrap();
        assert!(bytes.starts_with(&before) && bytes.len() > before.len());
        let scratch = engine::Scratch::create().unwrap();
        let reply = engine::run(
            &[&output],
            &scratch,
            json!({
                "kind": "pdf-operation", "options": {"operation": "parseAnnotationsToSink"}
            }),
        )
        .unwrap();
        assert_eq!(reply.report["pageCount"], 2);
        let mut entries = Vec::new();
        for line in fs::read_to_string(reply.output.unwrap())
            .unwrap()
            .lines()
            .skip(1)
        {
            let chunk: Value = serde_json::from_str(line).unwrap();
            entries.extend(chunk["entries"].as_array().unwrap().iter().cloned());
        }
        assert_eq!(
            entries.iter().filter(|e| e["kind"] == "highlight").count(),
            highlights
        );
        let boxes: Vec<_> = entries.iter().filter(|e| e["kind"] == "text-box").collect();
        assert_eq!(boxes.len(), notes);
        for entry in boxes {
            assert_eq!(entry["text"], NOTE);
        }
        println!(
            "{step}: {} bytes, {highlights} highlight, {notes} FreeText",
            bytes.len()
        );
        previous = output;
    }
    let unchanged = root.join("unchanged.pdf");
    assert_eq!(
        session
            .save(
                Some(&unchanged),
                &engine::file_revision(&previous).unwrap(),
                &[page]
            )
            .unwrap_err()
            .code,
        "unchanged"
    );
    assert!(!unchanged.exists());

    // In place: Save writes the destination itself, after its bytes.
    let in_place = root.join("in-place.pdf");
    assert!(session.undo());
    let restored = fs::read(&previous).unwrap();
    session.save(Some(&in_place), "unused", &[page]).unwrap();
    assert_eq!(fs::read(&previous).unwrap(), restored);
    let before = fs::read(&in_place).unwrap();
    assert!(session.redo());
    assert_eq!(session.save(None, "unused", &[page]).unwrap(), Saved::Done);
    let after = fs::read(&in_place).unwrap();
    assert!(after.starts_with(&before) && after.len() > before.len());
    assert!(!session.dirty());
    let previous = in_place;

    // A20: another program changes the file after an edit. Save refuses, both versions stay.
    assert!(session.undo());
    let outside = [after.as_slice(), b"% changed elsewhere\n"].concat();
    fs::write(&previous, &outside).unwrap();
    assert_eq!(
        session.save(None, "unused", &[page]).unwrap_err().code,
        "conflict"
    );
    assert_eq!(fs::read(&previous).unwrap(), outside);
    assert!(session.dirty());
    // S2a: the refused Save left the edit in the working revision; Save As publishes it once.
    let elsewhere = root.join("elsewhere.pdf");
    assert_eq!(
        session.save(Some(&elsewhere), "unused", &[page]).unwrap(),
        Saved::Done
    );
    assert!(!session.dirty());
    assert_eq!(fs::read(&previous).unwrap(), outside);
    let published = fs::read(&elsewhere).unwrap();
    assert!(published.starts_with(&after) && published.len() > after.len());
    assert_eq!(fs::read(&source).unwrap(), original);
}

fn page() -> PageBox {
    PageBox {
        view_box: [10., 20., 210., 120.],
        rotation: 0,
        user_unit: 2.,
    }
}

#[test]
#[ignore = "requires evb-engine beside the test executable"]
fn refused_drafts_leave_history_and_redo_intact() {
    let mut session = PilotEdit::new("unused.pdf".into(), None);
    let rect = [10., 20., 100., 70.];
    session
        .free_text(0, page(), rect, 12., "ܫܠܳܡܳܐ · שלום · café")
        .unwrap();
    assert!(session.undo());
    for (input, code) in [
        ("にほんご", "306B"),
        ("日本語", "65E5"),
        ("a\0b", "0000"),
        ("ܫܠܳܡܳܐ🦀", "1F980"),
    ] {
        let draft = input.to_owned();
        let err = session.free_text(0, page(), rect, 12., &draft).unwrap_err();
        assert!(err.message.contains("draft was kept"), "{err}");
        assert!(err.message.contains(&format!("U+{code}")), "{err}");
        assert_eq!(draft, input);
        assert!(!session.undo());
    }
    assert!(session.redo());
    assert!(session.undo());
    session
        .highlight(0, page(), &[[30., 100., 110., 100., 30., 90., 110., 90.]])
        .unwrap();
    assert!(!session.redo());
}

/// The NTFS case through the app's Save: another process holds the destination open without delete
/// sharing (read, then read-write). Save fails, the file keeps its bytes, nothing stays beside it, and the
/// edit stays unsaved. Once the holder lets go, the next Save publishes the edit once.
#[cfg(windows)]
#[test]
#[ignore = "requires evb-engine beside the test executable, a fresh PILOT_EDIT_DIR and EVB_NEXT_STORE_DIR"]
fn a_held_destination_refuses_save_and_saves_after_release() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let root = folder("PILOT_EDIT_DIR");
    let book = root.join("held").join("Book.pdf");
    fs::create_dir_all(book.parent().unwrap()).unwrap();
    write_original(&book);
    let original = fs::read(&book).unwrap();
    let revision = engine::file_revision(&book).unwrap();
    let beside = || {
        let mut names: Vec<_> = fs::read_dir(book.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let mut session = PilotEdit::new(book.clone(), Some(fixture_store()));
    session
        .highlight(0, page(), &[[30., 100., 110., 100., 30., 90., 110., 90.]])
        .unwrap();
    let markers = root.join("markers");
    fs::create_dir_all(&markers).unwrap();
    for share in ["read", "read-write"] {
        let marker = markers.join(share);
        let mut holder = Command::new(env::current_exe().unwrap())
            .args([
                "store::tests::hold_child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("EVB_STORE_HOLD_FILE", &book)
            .env("EVB_STORE_HOLD_SHARE", share)
            .env("EVB_STORE_HOLD_MARKER", &marker)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(120);
        while !marker.exists() {
            assert!(holder.try_wait().unwrap().is_none(), "the holder exited");
            assert!(Instant::now() < deadline, "the holder never held the file");
            std::thread::sleep(Duration::from_millis(20));
        }
        let refused = session.save(None, &revision, &[page()]).unwrap_err();
        println!("{share}: {} {}", refused.code, refused.message);
        assert_eq!(fs::read(&book).unwrap(), original, "{share}");
        assert_eq!(beside(), ["Book.pdf"], "{share}");
        assert!(session.dirty(), "{share}");
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert_eq!(refused.code, "file-busy", "{share}");
    }
    assert_eq!(
        session.save(None, &revision, &[page()]).unwrap(),
        Saved::Done
    );
    let saved = fs::read(&book).unwrap();
    assert!(saved.starts_with(&original) && saved.len() > original.len());
    assert_eq!(beside(), ["Book.pdf"]);
    assert!(!session.dirty());
    println!("released: saved {} bytes", saved.len());
}

/// Every annotation the engine's parse reads from `path`, recovery graphs left out.
fn parsed(path: &std::path::Path) -> Vec<Value> {
    let scratch = engine::Scratch::create().unwrap();
    let job = json!({"kind": "pdf-operation", "options": {"operation": "parseAnnotationsToSink"}});
    let reply = engine::run(&[path], &scratch, job).unwrap();
    fs::read_to_string(reply.output.unwrap())
        .unwrap()
        .lines()
        .skip(1)
        .flat_map(|line| {
            let chunk: Value = serde_json::from_str(line).unwrap();
            chunk["entries"].as_array().unwrap().clone()
        })
        .map(|mut entry| {
            entry.as_object_mut().unwrap().remove("recoveryData");
            entry
        })
        .collect()
}

/// The form fields' widgets, foreign to the editors, and the annotations the editors read.
fn split(entries: &[Value]) -> (usize, usize) {
    let foreign = entries.iter().filter(|e| e["kind"] == "foreign").count();
    (foreign, entries.len() - foreign)
}

fn named<'a>(entries: &'a [Value], name: &str) -> Vec<&'a Value> {
    entries.iter().filter(|e| e["name"] == name).collect()
}

/// M17: one session creates every kind and saves it; a new session reads it back, moves, recolours,
/// rewrites and deletes saved annotations in place, and deletes one of three saved inks after reopen
/// (INK2). Each object is in the file once, edits keep their objects, the deleted ink is gone and the
/// form field beside them is untouched.
#[test]
#[ignore = "requires evb-engine beside the test executable, a fresh PILOT_EDIT_DIR and EVB_NEXT_STORE_DIR"]
fn every_kind_saves_once_and_edits_in_place_after_reopen() {
    use crate::history::annotations::Kind;
    let root = folder("PILOT_EDIT_DIR");
    let source = root.join("kinds-original.pdf");
    write_original(&source);
    let original = fs::read(&source).unwrap();
    let page = crate::pilot_edit::recovery::pages(&source)(0).unwrap();
    let pages = [
        page,
        crate::pilot_edit::recovery::pages(&source)(1).unwrap(),
    ];
    let mut session = PilotEdit::new(source.clone(), Some(fixture_store()));
    session.set_author(Some("Alice Reader".into()));
    session
        .import(PilotEdit::read_annotations(&source).unwrap(), "0")
        .unwrap();
    let underline = session
        .markup(
            "Underline",
            0,
            page,
            &[[20., 180., 100., 180., 20., 166., 100., 166.]],
            "#00aa00",
            1.,
        )
        .unwrap();
    let note = session
        .create(
            Kind::Note,
            0,
            json!({"contents": "ܫܠܡܐ · שלום · café", "color": "#ffcc00", "open": false,
                "position": {"left": 0.8, "top": 0.1, "width": 0.1, "height": 0.1}}),
        )
        .unwrap();
    let square = session
        .create(
            Kind::Shape,
            0,
            json!({"tool": "rectangle", "strokeColor": "#ff0000", "strokeWidth": 2, "fill": null,
                "opacity": 1, "rect": {"left": 0.1, "top": 0.4, "width": 0.3, "height": 0.2}}),
        )
        .unwrap();
    let inks: Vec<String> = (0..3)
        .map(|i| {
            let y = 0.7 + 0.08 * f64::from(i);
            session
                .create(
                    Kind::Shape,
                    0,
                    json!({"tool": "draw", "strokeColor": "#0000ff", "strokeWidth": 3, "fill": null,
                        "opacity": 1, "rect": {"left": 0.5, "top": y, "width": 0.4, "height": 0.02},
                        "strokes": [[{"x": 0.5, "y": y}, {"x": 0.7, "y": y + 0.02}, {"x": 0.9, "y": y}]]}),
                )
                .unwrap()
        })
        .collect();
    // A tap of the pen: a path far shorter than its width.
    let dot = session
        .ink(0, &[vec![[0.3, 0.85], [0.3002, 0.85]]], "#0000ff", 3., 1.)
        .unwrap();
    session
        .free_text(1, pages[1], [30., 60., 170., 120.], 14., NOTE)
        .unwrap();
    let first = root.join("kinds-first.pdf");
    let revision = engine::file_revision(&source).unwrap();
    assert_eq!(
        session.save(Some(&first), &revision, &pages).unwrap(),
        Saved::Done
    );
    assert!(!session.dirty());
    assert_eq!(fs::read(&source).unwrap(), original);
    let saved = parsed(&first);
    for id in [&underline, &note, &square].into_iter().chain(inks.iter()) {
        assert_eq!(named(&saved, id).len(), 1, "{id} once");
        assert_eq!(
            named(&saved, id)[0]["author"].as_str(),
            Some("Alice Reader"),
            "{id} author read back from saved PDF (W25)"
        );
    }
    let text_boxes: Vec<&Value> = saved.iter().filter(|e| e["kind"] == "text-box").collect();
    assert_eq!(text_boxes.len(), 1);
    assert_eq!(
        text_boxes[0]["author"].as_str(),
        Some("Alice Reader"),
        "text-box author read back from saved PDF (W25)"
    );
    assert_eq!(split(&saved), (2, 8), "{saved:#?}");
    let path = named(&saved, &dot)[0]["strokes"][0].as_array().unwrap();
    assert_eq!(path.len(), 2, "the dot reads back: {path:?}");
    let object = |entries: &[Value], id: &str| named(entries, id)[0]["objectNumber"].clone();

    // A fresh session on the saved file: everything reads back as saved, nothing is dirty.
    let mut reopened = PilotEdit::new(first.clone(), Some(fixture_store()));
    reopened
        .import(PilotEdit::read_annotations(&first).unwrap(), "1")
        .unwrap();
    assert!(!reopened.dirty());
    assert!(reopened.move_by(&square, 0.1, 0.1).unwrap());
    let mut patch = serde_json::Map::new();
    patch.insert("color".into(), json!("#aa0000"));
    reopened.update(&underline, patch).unwrap();
    let mut patch = serde_json::Map::new();
    patch.insert("contents".into(), json!("edited after reopen"));
    reopened.update(&note, patch).unwrap();
    assert!(reopened.move_by(&note, -0.2, 0.).unwrap());
    reopened.remove(&inks[1]).unwrap();
    let second = root.join("kinds-second.pdf");
    let revision = engine::file_revision(&first).unwrap();
    assert_eq!(
        reopened.save(Some(&second), &revision, &pages).unwrap(),
        Saved::Done
    );
    let edited = parsed(&second);
    assert!(
        named(&edited, &inks[1]).is_empty(),
        "the deleted ink is gone"
    );
    for id in [&underline, &note, &square, &inks[0], &inks[2]] {
        assert_eq!(named(&edited, id).len(), 1, "{id} once");
        assert_eq!(object(&edited, id), object(&saved, id), "{id} in place");
    }
    assert_eq!(named(&edited, &dot).len(), 1, "the dot stays");
    assert_eq!(split(&edited), (2, 7));
    let square_read = named(&edited, &square)[0];
    assert!((square_read["x"].as_f64().unwrap() - 0.2).abs() < 1e-6);
    assert!((square_read["y"].as_f64().unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(named(&edited, &underline)[0]["color"], "#aa0000");
    let note_read = named(&edited, &note)[0];
    assert_eq!(note_read["contents"], "edited after reopen");
    let before = named(&saved, &note)[0]["position"]["left"]
        .as_f64()
        .unwrap();
    assert!((note_read["position"]["left"].as_f64().unwrap() - (before - 0.2)).abs() < 1e-3);
    assert!(
        fs::read(&second)
            .unwrap()
            .starts_with(&fs::read(&first).unwrap())
    );

    // Undo of the saved deletion writes the ink again under its identity.
    assert!(reopened.undo());
    let third = root.join("kinds-third.pdf");
    let revision = engine::file_revision(&second).unwrap();
    reopened.save(Some(&third), &revision, &pages).unwrap();
    let restored = parsed(&third);
    assert_eq!(named(&restored, &inks[1]).len(), 1);
    assert_eq!(split(&restored), (2, 8));
    println!(
        "kinds: {} then {} then {} bytes",
        fs::metadata(&first).unwrap().len(),
        fs::metadata(&second).unwrap().len(),
        fs::metadata(&third).unwrap().len()
    );
}

/// M17 piece C: shapes of every tool and a placed PNG save once; after reopen the image moves in place
/// with its stored image, and a shape's line ending survives.
#[test]
#[ignore = "requires evb-engine beside the test executable, a fresh PILOT_EDIT_DIR and EVB_NEXT_STORE_DIR"]
fn shapes_and_a_placed_image_save_once_and_move_after_reopen() {
    use crate::history::annotations::Kind;
    let root = folder("PILOT_EDIT_DIR");
    let source = root.join("figures-original.pdf");
    write_original(&source);
    let page = crate::pilot_edit::recovery::pages(&source)(0).unwrap();
    let pages = [
        page,
        crate::pilot_edit::recovery::pages(&source)(1).unwrap(),
    ];
    let mut session = PilotEdit::new(source.clone(), Some(fixture_store()));
    session.set_author(Some("Alice Reader".into()));
    session
        .import(PilotEdit::read_annotations(&source).unwrap(), "0")
        .unwrap();
    let mut png = Vec::new();
    image::RgbaImage::from_fn(40, 20, |x, _| image::Rgba([(x * 6) as u8, 80, 200, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let draft = PilotEdit::image_draft(0, page, &png).unwrap();
    let placed = session.accept_image(draft).unwrap();
    let mut shapes = Vec::new();
    for (tool, extra) in [
        ("rectangle", json!({})),
        ("circle", json!({"fill": "#22c55e"})),
        (
            "line",
            json!({"points": [{"x": 0.1, "y": 0.8}, {"x": 0.4, "y": 0.9}]}),
        ),
        (
            "arrow",
            json!({"points": [{"x": 0.5, "y": 0.8}, {"x": 0.9, "y": 0.9}]}),
        ),
    ] {
        let mut fields = json!({"tool": tool, "strokeColor": "#2563eb", "strokeWidth": 2, "fill": null,
            "opacity": 1, "rect": {"left": 0.1, "top": 0.1, "width": 0.3, "height": 0.2}});
        if tool == "line" || tool == "arrow" {
            fields["rect"] = json!({"left": if tool == "line" { 0.1 } else { 0.5 }, "top": 0.8,
                "width": if tool == "line" { 0.3 } else { 0.4 }, "height": 0.1});
        }
        for (key, value) in extra.as_object().unwrap() {
            fields[key] = value.clone();
        }
        shapes.push(session.create(Kind::Shape, 0, fields).unwrap());
    }
    let first = root.join("figures-first.pdf");
    let revision = engine::file_revision(&source).unwrap();
    assert_eq!(
        session.save(Some(&first), &revision, &pages).unwrap(),
        Saved::Done
    );
    let saved = parsed(&first);
    let stamp = named(&saved, &placed);
    assert_eq!(stamp.len(), 1, "{saved:#?}");
    assert_eq!(stamp[0]["kind"], "stamp");
    let digest: String = {
        use sha2::{Digest, Sha256};
        Sha256::digest(&png)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    assert_eq!(stamp[0]["image"]["sha256"], digest);
    for id in &shapes {
        assert_eq!(named(&saved, id).len(), 1, "{id} once");
    }
    let arrow = named(&saved, &shapes[3])[0];
    assert_eq!(arrow["pdfSubtype"], "Line");
    assert_eq!(arrow["lineEndStyle"], "closedArrow");
    assert_eq!(named(&saved, &shapes[1])[0]["fillColor"], "#22c55e");
    assert_eq!(split(&saved), (2, 5));

    // Reopened, the image moves in place; it keeps its stored image.
    let mut reopened = PilotEdit::new(first.clone(), Some(fixture_store()));
    reopened
        .import(PilotEdit::read_annotations(&first).unwrap(), "1")
        .unwrap();
    assert!(reopened.move_by(&placed, 0.1, 0.05).unwrap());
    let second = root.join("figures-second.pdf");
    let revision = engine::file_revision(&first).unwrap();
    reopened.save(Some(&second), &revision, &pages).unwrap();
    let moved = parsed(&second);
    let stamp2 = named(&moved, &placed);
    assert_eq!(stamp2.len(), 1);
    assert_eq!(stamp2[0]["objectNumber"], stamp[0]["objectNumber"]);
    assert_eq!(stamp2[0]["image"]["sha256"], digest);
    assert!(
        (stamp2[0]["rect"]["left"].as_f64().unwrap()
            - stamp[0]["rect"]["left"].as_f64().unwrap()
            - 0.1)
            .abs()
            < 1e-3
    );
    assert_eq!(split(&moved), (2, 5));
}

#[test]
#[ignore = "requires evb-engine beside the test executable, a fresh PILOT_EDIT_DIR and EVB_NEXT_STORE_DIR"]
fn a_note_with_a_reply_changes_in_place_and_a_square_goes_with_its_reply() {
    let root = folder("PILOT_EDIT_DIR");
    let source = root.join("replies.pdf");
    write_replies(&source);
    let pages = [crate::pilot_edit::recovery::pages(&source)(0).unwrap()];
    let mut session = PilotEdit::new(source.clone(), Some(fixture_store()));
    session.set_author(Some("Alice Reader".into()));
    session
        .import(PilotEdit::read_annotations(&source).unwrap(), "0")
        .unwrap();
    let mut patch = serde_json::Map::new();
    patch.insert("contents".into(), json!("changed parent"));
    session.update("lane-parent-note", patch).unwrap();
    assert!(session.move_by("lane-parent-note", 10. / 300., 0.).unwrap());
    session.remove("lane-square").unwrap();
    let saved_path = root.join("replies-saved.pdf");
    let revision = engine::file_revision(&source).unwrap();
    assert_eq!(
        session.save(Some(&saved_path), &revision, &pages).unwrap(),
        Saved::Done
    );
    let saved = parsed(&saved_path);
    let note = named(&saved, "lane-parent-note");
    assert_eq!(note.len(), 1, "{saved:#?}");
    assert_eq!(note[0]["contents"], "changed parent");
    assert_eq!(note[0]["objectNumber"], 8);
    assert_eq!(note[0]["replies"][0]["contents"], "First reply");
    assert!(named(&saved, "lane-square").is_empty(), "{saved:#?}");

    // Undo after the save brings the square back; the next save writes it once under its identity.
    assert!(session.undo());
    assert!(
        session.live().any(|e| e.identity.id == "lane-square"),
        "{:#?}",
        session.live().map(|e| &e.identity.id).collect::<Vec<_>>()
    );
    let again = root.join("replies-again.pdf");
    let revision = engine::file_revision(&saved_path).unwrap();
    assert_eq!(
        session.save(Some(&again), &revision, &pages).unwrap(),
        Saved::Done
    );
    let saved = parsed(&again);
    // Written again under its shape key, as the predecessor writes it (`toLegacyShapeStableKey`).
    let squares = saved.iter().filter(|e| e["kind"] == "shape").count();
    assert_eq!(squares, 1, "{saved:#?}");
    assert_eq!(
        named(&saved, "lane-square").len() + named(&saved, "evb-shape:lane-square").len(),
        1,
        "{saved:#?}"
    );
    assert_eq!(named(&saved, "lane-parent-note").len(), 1, "{saved:#?}");
}
