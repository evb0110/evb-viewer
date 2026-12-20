//! Run with the pilot modules and the real evb-engine next to this test
//! executable. Point PILOT_EDIT_DIR at a fresh directory for readback.py, and
//! EVB_NEXT_STORE_DIR at a fresh absolute document-store folder.
use crate::{
    engine,
    layout::PageBox,
    pilot_edit::{PilotEdit, Saved},
    store::Store,
};
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf};

const NOTE: &str = "ܫܠܳܡܳܐ · שלום · café";

fn fixture_store() -> Store {
    let path = PathBuf::from(env::var_os("EVB_NEXT_STORE_DIR").unwrap());
    assert!(path.is_absolute());
    Store::open(&path).unwrap()
}

#[test]
#[ignore = "requires evb-engine beside the test executable and a fresh PILOT_EDIT_DIR with original.pdf"]
fn saved_undo_and_redo() {
    let root = PathBuf::from(env::var_os("PILOT_EDIT_DIR").unwrap());
    let source = root.join("original.pdf");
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
    assert_eq!(session.displays().count(), 1);
    let changed = root.join("changed.pdf");
    assert_eq!(
        session.save(Some(&changed), "stale").unwrap_err().code,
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
            .save(Some(&output), &engine::file_revision(&previous).unwrap())
            .unwrap();
        assert!(!session.dirty());
        assert!(session.appearance().is_none());
        assert!(session.highlight_overlay().is_none());
        assert_eq!(session.displays().count(), 0);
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
            .save(Some(&unchanged), &engine::file_revision(&previous).unwrap())
            .unwrap_err()
            .code,
        "unchanged"
    );
    assert!(!unchanged.exists());

    // In place: Save writes the destination itself, after its bytes.
    let in_place = root.join("in-place.pdf");
    assert!(session.undo());
    let restored = fs::read(&previous).unwrap();
    session.save(Some(&in_place), "unused").unwrap();
    assert_eq!(fs::read(&previous).unwrap(), restored);
    let before = fs::read(&in_place).unwrap();
    assert!(session.redo());
    assert_eq!(session.save(None, "unused").unwrap(), Saved::Done);
    let after = fs::read(&in_place).unwrap();
    assert!(after.starts_with(&before) && after.len() > before.len());
    assert!(!session.dirty());
    let previous = in_place;

    // A20: another program changes the file after an edit. Save refuses, both versions stay.
    assert!(session.undo());
    let outside = [after.as_slice(), b"% changed elsewhere\n"].concat();
    fs::write(&previous, &outside).unwrap();
    assert_eq!(session.save(None, "unused").unwrap_err().code, "conflict");
    assert_eq!(fs::read(&previous).unwrap(), outside);
    assert!(session.dirty());
    // S2a: the refused Save left the edit in the working revision; Save As publishes it once.
    let elsewhere = root.join("elsewhere.pdf");
    assert_eq!(
        session.save(Some(&elsewhere), "unused").unwrap(),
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
#[ignore = "requires evb-engine beside the test executable, a fresh PILOT_EDIT_DIR with original.pdf and EVB_NEXT_STORE_DIR"]
fn a_held_destination_refuses_save_and_saves_after_release() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let root = PathBuf::from(env::var_os("PILOT_EDIT_DIR").unwrap());
    let book = root.join("held").join("Book.pdf");
    fs::create_dir_all(book.parent().unwrap()).unwrap();
    fs::copy(root.join("original.pdf"), &book).unwrap();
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
        let refused = session.save(None, &revision).unwrap_err();
        println!("{share}: {} {}", refused.code, refused.message);
        assert_eq!(fs::read(&book).unwrap(), original, "{share}");
        assert_eq!(beside(), ["Book.pdf"], "{share}");
        assert!(session.dirty(), "{share}");
        holder.kill().unwrap();
        holder.wait().unwrap();
    }
    assert_eq!(session.save(None, &revision).unwrap(), Saved::Done);
    let saved = fs::read(&book).unwrap();
    assert!(saved.starts_with(&original) && saved.len() > original.len());
    assert_eq!(beside(), ["Book.pdf"]);
    assert!(!session.dirty());
    println!("released: saved {} bytes", saved.len());
}
